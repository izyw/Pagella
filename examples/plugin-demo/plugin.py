#!/usr/bin/env python3
"""Pagella 进程插件示例（Python 3，仅用标准库）。

协议：宿主每次钩子调用启动一次本脚本，stdin 传入一个 JSON 请求，stdout 输出一个 JSON 响应。

请求字段：
  api, plugin_id, hook, input, settings, site, kv（仅声明 capabilities=["kv"] 时提供）

响应字段（都可选）：
  output      过滤钩子的改写结果；字符串直接使用，对象按字段读取（如 {"html": "..."}）
  kv_set      {key: value}，写回插件 KV（需 kv 权限）
  kv_delete   [key, ...]，删除插件 KV（需 kv 权限）
  log         [{"level": "info", "message": "..."}]，写入插件日志
"""
import json
import re
import sys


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
        try:
            prev = int(kv.get(key) or 0)
        except ValueError:
            prev = 0
        return {
            "kv_set": {key: str(prev + 1)},
            "log": [{"level": "info", "message": f"post {pid} 访问计数 -> {prev + 1}"}],
        }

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
    try:
        req = json.load(sys.stdin)
        resp = handle(req)
    except Exception as exc:  # 出错写 stderr 并以非零码退出，宿主会记入插件日志并触发熔断
        sys.stderr.write(f"demo-ext-link error: {exc}\n")
        sys.exit(1)
    json.dump(resp, sys.stdout, ensure_ascii=False)


if __name__ == "__main__":
    main()
