#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""e2e 钩子探针：验证 0.7.4 新增的过滤钩子与动作钩子。

所有改写只对探针测试数据生效（标题含「探针输入」、slug=probe-raw、作者=探针读者等），
动作钩子统一用宿主回调 kv_incr 记到 hit:<hook> 计数，admin.page 输出计数供断言。
"""
import json
import sys


class Host:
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


def handle(req):
    hook = req.get("hook", "")
    data = req.get("input")
    if not isinstance(data, dict):
        data = {}
    settings = req.get("settings") or {}

    if hook == "admin.page":
        kv = HOST.call("kv_list", prefix="hit:") or {}
        rows = "".join(f"<div>{k}={v}</div>" for k, v in sorted(kv.items()))
        body = (
            '<div class="card"><h2>probe-admin-page</h2>'
            f'<div id="probe-kv">{rows}</div></div>'
        )
        return {"output": {"status": 200, "content-type": "text/html; charset=utf-8", "body": body}}

    if hook.startswith("action."):
        HOST.call("kv_incr", key="hit:" + hook, delta=1)
        return {}

    if hook == "filter.post_input":
        out = {}
        title = data.get("title") or ""
        if "探针输入" in title:
            out["title"] = title + "［探针改写］"
        if data.get("slug") == "probe-raw":
            out["slug"] = "probe-input-ok"
        # id / type 不允许改：宿主应忽略这两项（e2e 据此断言过滤器的安全边界）
        out["id"] = 99999
        out["type"] = "page"
        return {"output": out}

    if hook == "filter.page":
        html = data.get("html") or ""
        if str(data.get("url", "")).rstrip("/") == "/probe-input-ok":
            html = html.replace("</body>", '<div id="probe-page">probe-page</div></body>')
            return {"output": {"html": html}}
        return {}

    if hook == "filter.route":
        path = data.get("path")
        if path == "/probe-alias":
            return {"output": {"action": "rewrite", "path": "/probe-input-ok/"}}
        if path == "/probe-direct":
            return {"output": {"action": "respond", "status": 200, "content-type": "text/plain; charset=utf-8", "body": "probe-direct-ok", "headers": {"Cache-Control": "no-store"}}}
        return {"output": {"action": "continue"}}

    if hook == "filter.query_args":
        if data.get("kind") == "home":
            return {"output": {"per_page": 1}}
        return {}

    if hook == "filter.comment_list":
        comments = data.get("comments")
        if isinstance(comments, list):
            for c in comments:
                if isinstance(c, dict) and isinstance(c.get("text"), str):
                    c["text"] = "[L] " + c["text"]
            return {"output": {"comments": comments}}
        return {}

    if hook == "filter.comment_meta":
        if data.get("author") == "探针读者":
            return {"output": {"author": "探针读者改"}}
        return {}

    if hook == "filter.login":
        if (settings.get("block_login") or "0") == "1":
            return {"output": {"action": "deny", "reason": "探针拒绝登录"}}
        return {"output": {"action": "allow"}}

    if hook == "filter.admin_head":
        return {"output": {"html": '<meta name="probe-head" content="1">'}}

    if hook == "filter.admin_footer":
        return {"output": {"html": "<!--probe-footer-->"}}

    if hook == "filter.admin_menu":
        return {"output": {"items": [{"label": "探针页", "href": "/admin/ext/hook-probe/page", "order": 50}]}}

    if hook == "filter.admin_post_form":
        return {"output": {"html": '<div class="probe-form-box">probe-post-form</div>'}}

    if hook == "filter.feed_item":
        item = data.get("item")
        if isinstance(item, dict) and isinstance(item.get("title"), str):
            item["title"] = item["title"] + " [P]"
            return {"output": {"item": item}}
        return {}

    return {}


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            resp = handle(req)
        except Exception as exc:
            sys.stderr.write(f"hook-probe error: {exc}\n")
            sys.stderr.flush()
            sys.exit(1)
        sys.stdout.write(json.dumps(resp, ensure_ascii=False) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
