#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Pagella 进程插件：comment-guard 评论广告过滤（仅用 Python 3 标准库）。

钩子：
  filter.comment  评论提交前判定。输入含 author / mail / url / text / ip_prefix / user_agent，
                  输出 {"action": "allow" | "review" | "reject", "reason": "..."}；
                  命中任意规则返回 reject 或 review（由设置 action 决定），否则放行（allow）。
  admin.page      后台扩展页 /admin/ext/comment-guard/：拦截统计与最近被拦评论。

判定规则（任一命中即拦）：
  1. 正文链接数超过 max_links；
  2. 正文或网址栏含黑名单域名（短链/广告站）；
  3. 正文 / 昵称 / 网址含黑名单关键词（全角转半角、去空格符号、忽略大小写后匹配）；
  4. 含疑似手机号（11 位大陆手机号）；
  5. 灌水：同一字符连续重复 6 次以上。

持久化：仅声明 kv 权限。统计与最近记录存在插件 KV（stat:blocked、stat:review、recent）。
注意：进程插件每次调用启动一个子进程，KV 快照在请求开始时读取；高并发同时命中时
计数可能有少量丢失（不影响拦截本身），后台统计按「近似值」看待即可。

协议细节见 docs/plugin-dev.md。stdout 用 ensure_ascii 输出纯 ASCII，避免 Windows
与 Linux 管道编码差异；stdin 按 UTF-8 字节读取。
"""
import html
import json
import re
import sys
import time
import unicodedata

RECENT_KEY = "recent"
RECENT_MAX = 20
REASON_MAX = 80

LINK_RE = re.compile(r"(?:https?://|www\.)[^\s<>\"'，。；、）】]+", re.IGNORECASE)
HOST_RE = re.compile(r"^(?:https?://)?(?:www\.)?([^/?#\s:]+)", re.IGNORECASE)
PHONE_RE = re.compile(r"(?<!\d)1[3-9]\d{9}(?!\d)")
FLOOD_RE = re.compile(r"(.)\1{5,}", re.DOTALL)
ZERO_WIDTH_RE = re.compile(r"[\u200b-\u200f\u202a-\u202e\u2060\ufeff]")
COMPACT_RE = re.compile(r"[^0-9a-z\u4e00-\u9fff]+")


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
    """返回 (命中原因 or None)。"""
    act = norm(text)
    cm_text = compact(text)
    cm_author = compact(author) if parse_bool(settings.get("check_author")) else ""
    check_author = parse_bool(settings.get("check_author"))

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

    # 统计与最近记录（仅拦截时写 KV，避免给每条正常评论增加一次写入）
    kv = req.get("kv") or {}
    blocked = parse_int(kv.get("stat:blocked"), 0, 0, 10 ** 9) + 1
    review = parse_int(kv.get("stat:review"), 0, 0, 10 ** 9) + (1 if action == "review" else 0)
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
        "kv_set": {
            "stat:blocked": str(blocked),
            "stat:review": str(review),
            RECENT_KEY: json.dumps(recent, ensure_ascii=True),
        },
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
        "<p class=\"muted small\">规则与关键词在上方「插件设置」中修改；统计保存在插件 KV，高并发同时命中时计数可能有少量丢失。</p></div>"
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
    try:
        raw = sys.stdin.buffer.read().decode("utf-8", "replace")
        req = json.loads(raw or "{}")
        resp = handle(req)
    except Exception as exc:  # 出错退出码非 0：宿主记插件日志并计入熔断
        sys.stderr.buffer.write(("comment-guard error: %s\n" % exc).encode("utf-8"))
        sys.stderr.buffer.flush()
        sys.exit(1)
    # ensure_ascii=True：输出纯 ASCII，规避不同系统管道编码差异
    sys.stdout.buffer.write(json.dumps(resp, ensure_ascii=True).encode("utf-8"))
    sys.stdout.buffer.flush()


if __name__ == "__main__":
    main()
