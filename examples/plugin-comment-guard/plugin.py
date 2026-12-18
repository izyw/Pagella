#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Pagella 常驻进程插件示例：评论广告过滤（仅用 Python 3 标准库）。

说明：同款功能已内置为原生插件 comment-guard（share/plugins/comment-guard，默认不启用，
零子进程开销）。本目录保留为「用 Python 写同类插件」的参考实现：清单写 stream = true，
宿主复用常驻工作进程，统计通过回调宿主 kv_incr 原子自增，并发下不丢计数。
安装本示例请先把 id 改成不与内置冲突的名字（默认 id = "comment-guard-demo"）。

钩子：
  filter.comment  评论提交前判定。输入含 author / mail / url / text / ip_prefix / user_agent，
                  输出 {"action": "allow" | "review" | "reject", "reason": "..."}；
                  命中任意规则返回 reject 或 review（由设置 action 决定），否则放行（allow）。
  admin.page      后台扩展页 /admin/ext/comment-guard-demo/：拦截统计与最近被拦评论。

判定规则（任一命中即拦）：
  1. 正文链接数超过 max_links；
  2. 正文或网址栏含黑名单域名（短链/广告站）；
  3. 正文 / 昵称 / 网址含黑名单关键词（全角转半角、去空格符号、忽略大小写后匹配）；
  4. 含疑似手机号（11 位大陆手机号）；
  5. 灌水：同一字符连续重复 6 次以上。

持久化：仅声明 kv 权限。统计（stat:blocked、stat:review）用宿主回调 kv_incr 原子自增，
最近记录（recent）用 kv_set 写回。协议细节见 docs/plugin-dev.md。
"""
import html
import json
import re
import sys
import time
import unicodedata

RECENT_KEY = "recent"
RECENT_MAX = 20

LINK_RE = re.compile(r"(?:https?://|www\.)[^\s<>\"'，。；、）】]+", re.IGNORECASE)
HOST_RE = re.compile(r"^(?:https?://)?(?:www\.)?([^/?#\s:]+)", re.IGNORECASE)
PHONE_RE = re.compile(r"(?<!\d)1[3-9]\d{9}(?!\d)")
FLOOD_RE = re.compile(r"(.)\1{5,}", re.DOTALL)
ZERO_WIDTH_RE = re.compile(r"[\u200b-\u200f\u202a-\u202e\u2060\ufeff]")
COMPACT_RE = re.compile(r"[^0-9a-z\u4e00-\u9fff]+")


class Host:
    """常驻模式下向宿主发起回调（按 id 匹配，跳过无关行）。"""

    def __init__(self):
        self.seq = 0

    def call(self, op, **args):
        self.seq += 1
        cid = self.seq
        msg = {"call": {"id": cid, "op": op}}
        msg["call"].update(args)
        sys.stdout.write(json.dumps(msg, ensure_ascii=True) + "\n")
        sys.stdout.flush()
        while True:
            line = sys.stdin.readline()
            if not line:
                raise EOFError("宿主已关闭连接")
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            res = obj.get("call_result")
            if isinstance(res, dict) and res.get("id") == cid:
                if not res.get("ok"):
                    raise RuntimeError(res.get("error") or "宿主回调失败")
                return res.get("value")


HOST = Host()


def norm(s):
    """NFKC 归一、去零宽字符、转小写。"""
    s = unicodedata.normalize("NFKC", s or "")
    s = ZERO_WIDTH_RE.sub("", s)
    return s.lower()


def compact(s):
    """去掉空格、标点与符号，用于识别关键词的简单变体（加 微 信 / 加-微-信）。"""
    return COMPACT_RE.sub("", norm(s))


def parse_list(raw):
    """把 textarea 设置拆成列表：支持换行、英文逗号、中文逗号、顿号，忽略 # 开头的注释行。"""
    items = []
    for part in re.split(r"[\n\r,，、;；]+", raw or ""):
        s = part.strip()
        if not s or s.startswith("#"):
            continue
        items.append(s)
    return items


def parse_int(raw, default=1, lo=0, hi=100):
    try:
        n = int(str(raw).strip())
    except (TypeError, ValueError):
        return default
    return max(lo, min(hi, n))


def parse_bool(raw):
    return str(raw).strip().lower() in ("1", "true", "yes", "on")


def rule_hit(text, author, url, settings):
    """返回命中原因 or None。"""
    act = norm(text)
    cm_text = compact(text)
    check_author = parse_bool(settings.get("check_author"))
    cm_author = compact(author) if check_author else ""

    # 1) 链接数量
    max_links = parse_int(settings.get("max_links"), 1, 0, 100)
    links = LINK_RE.findall(norm(text))
    if len(links) > max_links:
        return f"评论含 {len(links)} 个链接，超过上限 {max_links}"

    # 2) 黑名单域名（正文链接 + 网址栏）
    domains = [d.lower().lstrip(".") for d in parse_list(settings.get("blocked_domains"))]
    if domains:
        candidates = []
        for u in links:
            m = HOST_RE.match(u.strip())
            if m:
                candidates.append(m.group(1).lower())
        if check_author and url.strip():
            m = HOST_RE.match(url.strip())
            if m:
                candidates.append(m.group(1).lower())
        for host in candidates:
            for d in domains:
                if host == d or host.endswith("." + d):
                    return f"含黑名单域名 {d}"
        # 评论常直接写不带 http:// 的裸域名（如 t.cn/abc），按词边界再扫一遍正文
        for d in domains:
            pat = r"(?<![a-z0-9.-])" + re.escape(d) + r"(?![a-z0-9-])"
            if re.search(pat, act):
                return f"含黑名单域名 {d}"

    # 3) 关键词（正文 + 可选昵称；网址栏也检查）
    haystacks = [cm_text]
    if check_author:
        haystacks.append(cm_author)
        if url.strip():
            haystacks.append(compact(url))
    for kw in parse_list(settings.get("keywords")):
        ck = compact(kw)
        if not ck:
            continue
        if any(ck in h for h in haystacks):
            return f"含广告关键词「{kw}」"

    # 4) 疑似手机号
    if PHONE_RE.search(norm(text)) or (check_author and PHONE_RE.search(norm(author + " " + url))):
        return "含疑似手机号"

    # 5) 灌水：同一字符连续重复 6 次以上
    m = FLOOD_RE.search(text)
    if m:
        return f"疑似灌水（字符「{m.group(1)}」连续重复）"

    return None


def handle_filter_comment(req):
    data = req.get("input")
    if not isinstance(data, dict):
        return {}
    settings = req.get("settings") or {}
    text = data.get("text") or ""
    author = data.get("author") or ""
    url = data.get("url") or ""
    reason = rule_hit(text, author, url, settings)
    if not reason:
        return {"output": {"action": "allow"}}

    action = str(settings.get("action") or "reject").strip().lower()
    if action not in ("reject", "review"):
        action = "reject"

    # 统计用宿主回调原子自增（仅拦截时写，正常评论零写入）
    HOST.call("kv_incr", key="stat:blocked", delta=1)
    if action == "review":
        HOST.call("kv_incr", key="stat:review", delta=1)

    kv = req.get("kv") or {}
    try:
        recent = json.loads(kv.get(RECENT_KEY) or "[]")
        if not isinstance(recent, list):
            recent = []
    except (ValueError, TypeError):
        recent = []
    recent.insert(
        0,
        {
            "at": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime()),
            "author": author[:40],
            "text": text[:120],
            "reason": reason,
            "action": action,
        },
    )
    recent = recent[:RECENT_MAX]

    return {
        "output": {"action": action, "reason": reason},
        "kv_set": {RECENT_KEY: json.dumps(recent, ensure_ascii=True)},
        "log": [{"level": "info", "message": f"拦截评论（{action}）：{reason} / 昵称={author[:20]}"}],
    }


def handle_admin_page(req):
    kv = req.get("kv") or {}
    settings = req.get("settings") or {}
    blocked = parse_int(kv.get("stat:blocked"), 0, 0, 10 ** 9)
    review = parse_int(kv.get("stat:review"), 0, 0, 10 ** 9)
    try:
        recent = json.loads(kv.get(RECENT_KEY) or "[]")
        if not isinstance(recent, list):
            recent = []
    except (ValueError, TypeError):
        recent = []

    kw_n = len(parse_list(settings.get("keywords")))
    domain_n = len(parse_list(settings.get("blocked_domains")))
    max_links = parse_int(settings.get("max_links"), 1, 0, 100)
    action = str(settings.get("action") or "reject").strip().lower()
    action_label = "转入待审" if action == "review" else "直接拒绝"

    rows = []
    for r in recent[:RECENT_MAX]:
        if not isinstance(r, dict):
            continue
        rows.append(
            "<tr><td class=\"mono\">{at}</td><td>{author}</td><td>{text}</td><td>{reason}</td><td>{act}</td></tr>".format(
                at=html.escape(str(r.get("at", ""))),
                author=html.escape(str(r.get("author", ""))),
                text=html.escape(str(r.get("text", ""))[:120]),
                reason=html.escape(str(r.get("reason", ""))),
                act="待审" if r.get("action") == "review" else "拒绝",
            )
        )
    if not rows:
        rows.append('<tr><td colspan="5" class="muted">暂无拦截记录</td></tr>')

    body = (
        "<div class=\"card\"><h2>评论广告过滤 · 拦截统计</h2>"
        f"<p class=\"small\">已拦截 <b>{blocked}</b> 条（其中转入待审 {review} 条）。"
        f"当前规则：关键词 {kw_n} 个 · 黑名单域名 {domain_n} 个 · 单条最多 {max_links} 个链接 · 命中后{action_label}。</p>"
        "<table class=\"table\"><thead><tr><th>时间</th><th>昵称</th><th>内容片段</th><th>命中原因</th><th>处理</th></tr></thead>"
        f"<tbody>{''.join(rows)}</tbody></table>"
        "<p class=\"muted small\">规则与关键词在上方「插件设置」中修改；统计用宿主原子自增（kv_incr）保存在插件 KV，并发下不丢计数。</p></div>"
    )
    return {
        "output": {"status": 200, "content-type": "text/html; charset=utf-8", "body": body}
    }


def handle(req):
    hook = req.get("hook", "")
    if hook == "filter.comment":
        return handle_filter_comment(req)
    if hook == "admin.page":
        return handle_admin_page(req)
    return {}


def main():
    # 常驻模式：逐行读取请求，逐行写回响应，直到 stdin 关闭
    while True:
        line = sys.stdin.readline()
        if not line:
            break
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            resp = handle(req)
        except Exception as exc:  # 出错退出码非 0：宿主记插件日志并计入熔断
            sys.stderr.write("comment-guard-demo error: %s\n" % exc)
            sys.stderr.flush()
            sys.exit(1)
        # ensure_ascii=True：输出纯 ASCII，规避不同系统管道编码差异
        sys.stdout.write(json.dumps(resp, ensure_ascii=True) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
