#!/usr/bin/env python3
"""Pagella 常驻进程插件示例（Python 3，仅用标准库）。

清单写 stream = true 时，宿主不再为每次钩子调用启动新进程，而是复用常驻工作进程
（空闲 120 秒回收，最多 4 个并发进程），双方逐行 JSON 收发：

  宿主 → 插件：一行请求 JSON {"api", "plugin_id", "hook", "input", "settings", "site", "stream": true}
  插件 → 宿主：一行 {"call": {"id": 1, "op": "kv_incr", "key": "views:12", "delta": 1}}
  宿主 → 插件：一行 {"call_result": {"id": 1, "ok": true, "value": 3}}
  插件 → 宿主：一行最终响应 JSON（output / kv_set / kv_incr / kv_delete / log）

说明：
  - 每行必须完整且以换行结尾，处理完一条请求后再读下一条（不要把多个请求并发处理）。
  - 宿主回调（call）只在常驻模式可用，op 有 kv_get / kv_set / kv_incr / kv_delete /
    kv_list / http_get / http_post / mail_send，受插件 capabilities 限制，单次调用最多 32 个。
  - 不走回调也能直接写结果：响应里带 "kv_incr": {"键": 增量}，由宿主原子自增，并发下不丢计数。
  - 出错写 stderr 并以非零码退出，宿主会记入插件日志并触发熔断；常驻进程退出后下次调用会自动重建。
"""
import json
import re
import sys


class Host:
    """常驻模式下向宿主发起回调（按 id 匹配，跳过无关行）。"""

    def __init__(self):
        self.seq = 0

    def call(self, op, **args):
        self.seq += 1
        cid = self.seq
        msg = {"call": {"id": cid, "op": op}}
        msg["call"].update(args)
        sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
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


def view_counts(kv):
    """kv 快照中 views:<id> 键的计数，按次数降序。"""
    rows = []
    for k, v in kv.items():
        if k.startswith("views:"):
            try:
                n = int(v)
            except ValueError:
                n = 0
            rows.append((k[len("views:"):], n))
    rows.sort(key=lambda x: -x[1])
    return rows


def handle(req):
    hook = req.get("hook", "")
    data = req.get("input")
    settings = req.get("settings") or {}
    kv = req.get("kv") or {}

    if hook == "filter.content" and isinstance(data, dict):
        html = data.get("html") or ""
        # 给指向外部站点、且还没有 target 属性的 <a> 补 target="_blank"
        def fix(m):
            tag = m.group(0)
            if "target=" in tag:
                return tag
            return '<a target="_blank" ' + tag[3:]

        out = re.sub(r"<a\s[^>]*href=\"https?://[^\"]*\"[^>]*>", fix, html)
        return {"output": {"html": out}}

    if hook == "action.post.view":
        pid = data.get("id") if isinstance(data, dict) else None
        if pid is None:
            return {}
        key = f"views:{pid}"
        # 回调宿主做原子自增：并发浏览同一篇文章也不会丢计数
        n = HOST.call("kv_incr", key=key, delta=1)
        return {"log": [{"level": "info", "message": f"post {pid} 访问计数 -> {n}"}]}

    if hook == "admin.page":
        rows = view_counts(kv)
        body_rows = "".join(
            f"<tr><td>{pid}</td><td>{n}</td></tr>" for pid, n in rows[:20]
        ) or '<tr><td colspan="2" class="muted">暂无访问记录</td></tr>'
        html = (
            "<div class=\"card\"><h2>示例插件 · 外链新窗口</h2>"
            f"<p class=\"muted small\">{settings.get('note', '')}</p>"
            "<table class=\"table\"><thead><tr><th>文章 ID</th><th>浏览次数</th></tr></thead>"
            f"<tbody>{body_rows}</tbody></table></div>"
        )
        return {"output": {"status": 200, "content-type": "text/html; charset=utf-8", "body": html}}

    # 未处理的钩子：输出空对象 = 不改写、不报错
    return {}


def main():
    # 常驻模式：逐行读取请求，逐行写回响应，直到 stdin 关闭
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            resp = handle(req)
        except Exception as exc:  # 出错写 stderr 并以非零码退出
            sys.stderr.write(f"demo-ext-link error: {exc}\n")
            sys.stderr.flush()
            sys.exit(1)
        sys.stdout.write(json.dumps(resp, ensure_ascii=False) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
