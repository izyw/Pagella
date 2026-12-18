# 插件开发与 WordPress / Typecho 插件移植指南

适用版本：Pagella 0.7.2（插件 API `api = 1`）。插件清单与钩子协议以 `wit/pagella-plugin.wit` 与 `crates/plugin/src/` 为准。

## 1. 两种执行后端

| 后端 | 适用对象 | 入口 | 单次超时 |
| --- | --- | --- | --- |
| 原生内置 `native` | `share/plugins/` 下的内置插件（read-count / comment-notify / code-copy） | Rust 代码，`entry = ""` | 50ms |
| 外部进程 `process` | 第三方上传的插件，任意语言 | `entry` 指向 `.py` / `.js` / `.php` / `.sh` / 可执行文件 | 默认 2000ms，清单 `timeout_ms` 可在 100–5000 之间调整 |
| WASM 组件 `wasm` | 预留 | `runtime = "wasm"` 或 `entry = "*.wasm"` | 当前版本未接入 wasmtime，插件会被列出但 `runnable = false` |

进程插件：宿主**每次钩子调用启动一次子进程**，经 stdin 写入一个 JSON 请求，从 stdout 读取一个 JSON 响应。无状态、无需 SDK、无需编译；同一份 `plugin.toml` 内置插件不能重复安装（id 冲突会被拒绝）。

安全提示：进程插件以 Pagella 服务进程的用户权限运行，**没有沙箱**，只安装可信来源的插件。超时、退出码非零、输出超限都会记入插件日志并计入熔断（连续 10 次失败熔断 60 秒）。

## 2. 目录与 `plugin.toml`

```
demo-ext-link/
├─ plugin.toml
└─ plugin.py
```

```toml
id = "demo-ext-link"          # 必填，[a-z0-9_-]{1,48}；不能与内置插件同 id
name = "外链新窗口（Python 示例）"
version = "0.1.0"
api = 1                       # 必须为 1
author = "你"
description = "一句话说明"
entry = "plugin.py"           # 进程插件：相对插件目录的入口文件，禁止 .. 与绝对路径
runtime = "process"           # 可省略；非内置插件默认按进程后端加载
timeout_ms = 1500             # 可省略，默认 2000，范围 100–5000
hooks = ["filter.content", "action.post.view", "admin.page"]
capabilities = ["kv", "admin_page"]

[[settings]]
key = "note"
type = "text"                 # text / textarea / bool / select / number
label = "后台备注文字"
default = "示例插件已启用"
description = "演示 settings 如何传给插件"
```

支持的入口后缀与解释器（宿主按 PATH 查找，缺解释器时插件被标记不可执行并给出原因）：

| 后缀 | 解释器 |
| --- | --- |
| `.py` | `python`，找不到再试 `python3` |
| `.js` / `.mjs` / `.cjs` | `node` |
| `.php` | `php` |
| `.sh` | `sh`，再试 `bash`（Windows 不支持，请用 `.py` / `.js` / `.exe`） |
| `.ps1` | `powershell`，再试 `pwsh` |
| `.exe` / `.cmd` / `.bat` 或无后缀 | 直接执行（Linux 上需可执行权限；zip 解压不保留权限位，跨平台建议用脚本入口） |

## 3. 进程协议（api = 1）

### 请求（stdin，一个 JSON 对象）

```json
{
  "api": 1,
  "plugin_id": "demo-lazy-img",
  "hook": "filter.content",
  "input": { "post_id": 1, "html": "<p><img src=\"/a.png\"></p>" },
  "settings": { "loading": "lazy" },
  "site": { "site_name": "…", "site_url": "…", "admin_mail": "…", "version": "0.1.4", "theme": "default" },
  "kv": { "views:1": "7" }
}
```

- `input`：原钩子入参。能解析为 JSON 就传解析后的值，否则传字符串（例如 `filter.footer` 的 `{}` 是对象，`action.cron.daily` 的 `{"ts":…}` 是对象）。
- `settings`：清单默认值 + 后台保存值合并后的全部设置（字符串值）。
- `kv`：**仅当** `capabilities` 含 `kv` 时提供，是当前插件 KV 的全量快照（最多 500 条）。
- 环境变量另提供 `PAGELLA_PLUGIN_ID`、`PAGELLA_PLUGIN_DIR`；工作目录为插件目录。

### 响应（stdout，一个 JSON 对象）

```json
{
  "output": { "html": "<p><img loading=\"lazy\" src=\"/a.png\"></p>" },
  "kv_set": { "views:1": "8" },
  "kv_delete": ["old-key"],
  "log": [{ "level": "info", "message": "已处理文章 1" }]
}
```

- `output`：过滤钩子的改写结果。字符串直接使用；对象会序列化回传给宿主（`filter.content` 认 `html`，`filter.title` 认 `title`，`filter.excerpt` 认 `excerpt`，`admin.page` 认 `{status, content-type, body}`）。动作钩子忽略 `output`。
- `kv_set` / `kv_delete`：写回插件 KV，仅在声明 `kv` 时生效。
- `log`：写入插件日志（后台插件详情页显示最近 50 行，全量环形 200 行）。
- 输出 `{}` 或空 stdout：表示不修改。过滤钩子也可直接输出裸文本（等价于字符串 `output`），或输出 `{"html": "..."}` 这类不含 `output` 的载荷对象。
- 退出码非 0：stderr 前 500 字符记入插件日志，本次调用视为失败。
- 限制：stdout 超过 2MB 视为失败；超时由宿主杀进程并计失败。

## 4. 钩子表

过滤钩子（`filter.*`）：按插件 id 字典序链式调用，上一环的输出是下一环的输入。返回空/不修改则保持原值。

**执行时机**：`filter.content`、`filter.title`、`filter.excerpt` 在**写路径**执行——后台保存/更新文章、导入 JSON、编辑器预览各执行一次，结果写入数据库；公开渲染直接读取数据库中的 `html` / `title` / `excerpt`，不再调用（这是相对 WordPress `the_content` 等渲染时过滤的性能取舍：等于把每篇文章的过滤结果预计算并缓存）。

为避免「启用插件后旧文章不生效」：**插件启用/停用、插件设置保存、插件删除**后，后台自动按当前启用插件链对**全部内容**（含草稿/隐藏/页面）重放三个过滤器，只更新 `title` / `html` / `html_hash` / `excerpt` 派生列，不改 `text`（原文）、`title_raw`（`filter.title` 的原始输入）与 `modified_at`；重放完成后失效页面缓存并重建 Tier 0 静态页。`filter.title` 重放始终以 `title_raw` 为输入，不会二次过滤叠加。因此启用/修改/停用内容过滤插件**无需重新保存文章**，稍候（后台任务执行期间）即对已发布文章生效；文章越多耗时越长（每篇至多三次钩子调用）。

`filter.head`、`filter.footer` 在渲染缓存未命中时执行；`filter.feed` 在生成 feed XML 后执行。后台「工具 → 清缓存并重建静态页」（`POST /admin/tools/rebuild`）在启用了写路径过滤器插件时同样先重放全部内容再重建（直接改插件脚本文件后可用它生效）。

| 钩子 | 入参 `input` | 期望 `output` |
| --- | --- | --- |
| `filter.content` | `{"post_id": 1, "html": "…"}` | `{"html": "…"}` 或字符串 |
| `filter.title` | `{"post_id": 1, "title": "…"}` | `{"title": "…"}` |
| `filter.excerpt` | `{"post_id": 1, "excerpt": "…"}` | `{"excerpt": "…"}` |
| `filter.comment_text` | `{"post_id": 1, "comment_id": 0, "text": "…"}` | `{"text": "…"}` |
| `filter.comment` | `{"post_id": 1, "comment_id": 0, "author": "…", "mail": "…", "url": "…", "text": "…", "ip_prefix": "…", "user_agent": "…"}` | `{"action": "allow\|review\|reject", "reason": "…", "text": "改写后的正文（可选）"}`（字段都可省略；`review` 转待审、`reject` 拒绝提交并返回 400、缺省按 `allow`） |
| `filter.head` | `{"page_type": "home\|post\|page\|category\|tag\|archive\|search\|404", "url": "/…"}` | `{"html": "…"}`（注入 `<head>`） |
| `filter.footer` | `{}` | `{"html": "…"}`（注入页脚） |
| `filter.feed` | `{"xml": "…"}` | `{"xml": "…"}` |

`filter.comment`（反垃圾 / 反广告判定，0.7.2 起）：公开评论提交时在写库前调用，入参含评论者与正文的全部可见信息。插件返回 `allow` 不改行为、`review` 把评论置为待审（等同后台「待审」）、`reject` 直接拒绝提交（评论者收到 400 与 `reason`，最多展示 100 字符；不入库）；可选 `text` 字段可顺带改写正文（改写后会重新校验 1–5000 字符并重新统计链接数）。无插件挂载该钩子时零开销跳过；插件超时/出错/输出非法 JSON 一律按放行处理（与其它过滤钩子一致，不阻断评论）。`filter.comment_text` 与 `filter.comment` 同时存在时先跑 `filter.comment_text`。完整示例：`examples/plugin-comment-guard/`（评论广告过滤）。

动作钩子（`action.*`）：忽略返回值，失败只记日志与熔断。

| 钩子 | 入参 |
| --- | --- |
| `action.post.published` / `action.post.updated` | `{id, title, slug, status, author_id, created_at, categories, tags}` |
| `action.post.deleted` | `{post_id, id, slug, title}` |
| `action.post.view` | `{id, title, slug, author_id, created_at, categories, tags}`（缓存未命中的文章页请求触发） |
| `action.comment.created` | `{id, post_id, author, mail, text, created_at}` |
| `action.comment.approved` | `{id, post_id, author, mail, text, created_at}` |
| `action.user.login` | `{user_id, ip_prefix}` |
| `action.media.uploaded` | `{media_id, id, path, mime, width, height}` |
| `action.theme.activated` | `{slug}` |
| `action.cron.daily` | `{ts}`（站点时区每日 03:00 后首次满足时触发，`options.cron.last_daily` 去重） |
| `admin.page` | `{method, path, query, body, user_id}` → `{"status": 200, "content-type": "text/html; charset=utf-8", "body": "<…>"}`，页面挂在 `/admin/ext/<插件 id>/<path>` |
| `lifecycle.activate` / `lifecycle.deactivate` | `{"plugin_id": "…"}`（后台启用/停用时触发） |

权限 `capabilities`（取值：`kv`、`http`、`assets`、`admin_page`、`cron`、`mail`）：

- 进程插件当前真正生效的是 `kv`（KV 读写）与 `admin_page`（后台扩展页）。
- `http`、`assets`、`cron`、`mail` 可以声明（清单校验放行、后续版本开放宿主回调），当前进程插件没有对应的宿主回调；需要发请求请用脚本语言自带库（同样无沙箱限制）。
- 内置原生插件继续按 `HostApi` 执行完整权限校验。

## 5. 示例

完整可运行示例：`examples/plugin-demo/`（Python 3 标准库，无第三方依赖）。它演示三件事：

（评论广告过滤的完整插件见 `examples/plugin-comment-guard/`：`filter.comment` + `admin.page` + `kv` + 5 个设置项，一个 `plugin.toml` 加一个 `plugin.py`，无第三方依赖，可直接打 zip 上传。）

1. `filter.content`：给正文里的外部链接 `<a href="https://…">` 补 `target="_blank"`；
2. `action.post.view`：读取 `kv` 快照计数并通过 `kv_set` 写回；
3. `admin.page`：在后台 `/admin/ext/demo-ext-link/` 输出访问计数页面（顶部显示设置 `note`）。

Node.js 最小示例（`plugin.js` + 同一份 `plugin.toml` 把 `entry` 改为 `plugin.js`）：

```js
let raw = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (c) => (raw += c));
process.stdin.on("end", () => {
  const req = JSON.parse(raw || "{}");
  if (req.hook === "filter.title") {
    const title = (req.input && req.input.title) || "";
    process.stdout.write(JSON.stringify({ output: { title: `【推荐】${title}` } }));
  } else {
    process.stdout.write("{}");
  }
});
```

Python 3 最小骨架与上面示例同构：`json.load(sys.stdin)` 读请求，`json.dump(响应, sys.stdout)` 写响应；出错时写 stderr 并 `sys.exit(1)`。

## 6. 安装、启用与排错

1. 把插件目录打 zip（根目录或唯一子目录内含 `plugin.toml`）。
2. 后台「插件」→「上传插件」上传；上传后默认未启用，在插件卡片点「启用」。
3. 命令行：`pagella plugin list`、`pagella plugin enable <id>`、`pagella plugin disable <id>`。
4. 排错顺序：
   - 插件卡片显示「不可执行：原因」→ 缺解释器、入口文件缺失、或写了 `.wasm`/`runtime="wasm"`；
   - 后台插件详情页查看「插件日志（最近 50 行）」（含超时、退出码、stderr 摘要、熔断提示）；
   - 页面仍无变化：确认钩子在 `hooks` 中声明、插件已启用；`filter.content` 结果进缓存键，改插件后请在后台「系统 → 清缓存并重建静态页」或重启服务。

## 7. WordPress / Typecho 插件对照

| WordPress / Typecho | Pagella 写法 |
| --- | --- |
| `add_filter('the_content', 'fn')` | `hooks = ["filter.content"]`；读 `input.html`，返回 `{"output": {"html": …}}` |
| `add_filter('the_title', …)` | `hooks = ["filter.title"]`；读 `input.title`，返回 `{"output": {"title": …}}` |
| `add_filter('the_excerpt', …)` | `hooks = ["filter.excerpt"]` |
| `add_filter('comment_text', …)` | `hooks = ["filter.comment_text"]` |
| `add_filter('pre_comment_approved', …)`（Akismet 判定垃圾评论 / SmartSpam 拦截广告） | `hooks = ["filter.comment"]`，返回 `{"action":"reject"\|"review","reason":"…"}` |
| `add_action('wp_head', …)` | `hooks = ["filter.head"]`，返回 `{"output": {"html": "<style>…"}}`（主题需在 `<head>` 输出 `plugin_head`） |
| `add_action('wp_footer', …)` | `hooks = ["filter.footer"]`（主题需输出 `plugin_footer`） |
| `add_filter('bloginfo_rss' / 'the_content_feed')` | `hooks = ["filter.feed"]`，读 `input.xml`，返回 `{"output": {"xml": …}}` |
| `add_action('publish_post', …)` / `save_post` | `hooks = ["action.post.published"]` / `action.post.updated` |
| `add_action('wp', …)` / 内容页统计 | `hooks = ["action.post.view"]` |
| `comment_post` / `wp_set_comment_status` | `action.comment.created` / `action.comment.approved` |
| `wp_login` | `action.user.login` |
| `add_management_page(…)` 后台页面 | `hooks = ["admin.page"]`，返回 `{"output": {"status":200,"content-type":"text/html; charset=utf-8","body":"…"}}`，访问 `/admin/ext/<id>/<path>` |
| Typecho `Plugin::activate()` / `deactivate()` | `hooks = ["lifecycle.activate"]` / `["lifecycle.deactivate"]` |
| `get_option('x')` / `update_option('x', v)` | 请求里 `settings["x"]` 读配置；跨请求状态用 `kv["x"]` 读、`"kv_set": {"x": "v"}` 写 |
| `register_activation_hook` 建表 | 无建表能力；持久化用 KV（`kv_set`），或写插件目录下文件（不随备份） |
| 定时任务 `wp_cron` | 声明 `action.cron.daily`（每日 03:00 后一次） |
| 邮件 `wp_mail` | 目标版本提供宿主回调；当前进程插件可自行调用本机 sendmail/SMTP（无沙箱） |

移植建议：WP/Typecho 插件里的 PHP 代码不必逐行翻译，把「钩子点 + 输入输出」抽出来即可——每个钩子就是一个 `hook → 请求 → 响应` 函数，用 Python/Node 十几行即可接上。完整协议见 `crates/plugin/src/process.rs` 顶部注释。
