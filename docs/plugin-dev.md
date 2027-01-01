# 插件开发与 WordPress / Typecho 插件移植指南

适用版本：Pagella 0.9.6（插件 API `api = 1`，56 个钩子：23 个 filter、26 个 action、`admin.page`、`api.route` 与 5 个生命周期：activate / deactivate / install / upgrade / uninstall）。插件清单与钩子协议以 `wit/pagella-plugin.wit` 与 `crates/plugin/src/` 为准。

## 1. 执行后端

| 后端 | 适用对象 | 入口 | 单次超时 |
| --- | --- | --- | --- |
| 原生内置 `native` | `resources/plugins/` 下的内置插件（read-count / comment-notify / code-copy / comment-guard / backup-mail） | Rust 代码，`entry = ""` | 50ms |
| 外部进程 `process`（单次） | 第三方上传的插件，任意语言；清单不写 `stream` 或 `stream = false` | `entry` 指向 `.py` / `.js` / `.php` / `.sh` / 可执行文件 | 默认 2000ms，清单 `timeout_ms` 可在 100–5000 之间调整 |
| 外部进程 `process`（常驻） | 同上，清单写 `stream = true` | 同上 | 同上 |
| WASM 组件 `wasm` | 预留（当前版本未接入 wasmtime） | `runtime = "wasm"` 或 `entry = "*.wasm"` | 插件会被列出但 `runnable = false`，原因写明「WASM」 |

### 单次模式（默认，兼容旧插件）

宿主**每次钩子调用启动一次子进程**：stdin 写入一个 JSON 请求，stdout 读取一个 JSON 响应。无状态、无需 SDK、无需编译；每次调用都要付一次解释器启动成本（Python 约 0.2–0.3 秒，Node 更长）。新插件建议改用常驻模式。

### 常驻模式（`stream = true`，0.7.3 起）

宿主不再每次调用都起进程，而是维护一个**工作进程池**：

- 最多 4 个并发工作进程，按需增长；调用结束归还池中供下次复用（后进先出）。
- 空闲超过 120 秒的工作进程会被回收；进程崩溃、超时或输出非法时，宿主杀掉它并在下次调用自动重建。
- 收发协议为**逐行 JSON**：宿主写一行请求，插件写一行响应（或回调请求），直到 stdin 关闭。
- 可在处理请求期间**双向回调宿主**（KV / HTTP / 邮件等，见 §3「宿主回调」），单次调用最多 32 次回调。
- 同一工作进程同时只处理一个请求；插件脚本按顺序逐行处理即可，不要并发读 stdin。

单次模式与常驻模式共用同一份钩子入参、`settings`、`kv` 快照与响应字段；插件清单只需加一行 `stream = true`，脚本改为循环逐行读写。

安全提示：进程插件以 Pagella 服务进程的用户权限运行，**没有沙箱**，只安装可信来源的插件。超时、退出码非零、输出超限都会记入插件日志并计入熔断（连续 10 次失败熔断 60 秒）。常驻进程超时会被杀进程重建，同样计入失败次数。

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
stream = true                 # 可省略，默认 false（每次调用起子进程）；true = 常驻工作进程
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
| `.sh` | `sh`，再试 `bash`（Windows 不支持，请用 `.py` / `.js` / `.php` / `.exe`） |
| `.ps1` | `powershell`，再试 `pwsh` |
| `.exe` / `.cmd` / `.bat` 或无后缀 | 直接执行（Linux 上需可执行权限；zip 解压不保留权限位，跨平台建议用脚本入口） |

所以插件语言不限于 Python / Rust：Node.js、PHP、Shell、PowerShell 以及编译成可执行文件的任何语言（Go / Rust / C 等）都可以写进程插件；Rust 额外的优势只是可以随程序内置为原生插件（零子进程开销）。

## 3. 进程协议（api = 1）

### 请求（宿主 → 插件，一行 JSON）

```json
{
  "api": 1,
  "plugin_id": "demo-ext-link",
  "hook": "filter.content",
  "input": { "post_id": 1, "html": "<p><a href=\"https://a.example\">x</a></p>" },
  "settings": { "note": "示例插件已启用" },
  "site": { "site_name": "…", "site_url": "…", "admin_mail": "…", "version": "0.9.6", "theme": "default", "timezone": "Asia/Shanghai" },
  "kv": { "views:1": "7" },
  "stream": true
}
```

- `input`：原钩子入参。能解析为 JSON 就传解析后的值，否则传字符串（例如 `filter.footer` 的 `{}` 是对象，`action.cron.daily` 的 `{"ts":…}` 是对象）。
- `settings`：清单默认值 + 后台保存值合并后的全部设置（字符串值）。
- `kv`：**仅当** `capabilities` 含 `kv` 时提供，是当前插件 KV 的全量快照（最多 500 条）；单次模式在每次请求开始时刷新，常驻模式在每条请求开始时随请求发送。
- `site.timezone`：站点 IANA 时区名（如 `Asia/Shanghai`），需要本地时间时用它换算，不要假设服务器时区。
- `stream`：常驻模式恒为 `true`，单次模式为 `false`。
- 环境变量另提供 `PAGELLA_PLUGIN_ID`、`PAGELLA_PLUGIN_DIR`，常驻模式另有 `PAGELLA_PLUGIN_STREAM=1`；工作目录为插件目录。

### 响应（插件 → 宿主，一行 JSON；单次模式不需要换行）

```json
{
  "output": { "html": "<p>…</p>" },
  "kv_set": { "views:1": "8" },
  "kv_incr": { "stat:blocked": 1 },
  "kv_delete": ["old-key"],
  "log": [{ "level": "info", "message": "已处理文章 1" }]
}
```

- `output`：过滤钩子的改写结果。字符串直接使用；对象会序列化回传给宿主（`filter.content` 认 `html`，`filter.title` 认 `title`，`filter.excerpt` 认 `excerpt`，`filter.comment` 认 `action` / `reason` / `text`，`admin.page` 认 `{status, content-type, body}`）。动作钩子忽略 `output`。
- `kv_set` / `kv_delete`：写回插件 KV，仅在声明 `kv` 时生效。
- `kv_incr`：`{"键": 增量}`，在宿主单写通道内**原子自增**（旧值缺失或非整数按 0 计，结果为 64 位饱和整数），并发下不丢计数；增量可为负数。适合统计类场景，不用「读快照 → 加一 → 写回」。仅在声明 `kv` 时生效。
- `log`：写入插件日志（后台插件详情页显示最近 50 行，全量环形 200 行）。
- 输出 `{}` 或空 stdout：表示不修改。过滤钩子也可直接输出裸文本（等价于字符串 `output`），或输出 `{"html": "..."}` 这类不含 `output` 的载荷对象。
- 退出码非 0：stderr 前 500 字符记入插件日志，本次调用视为失败。
- 限制：单行 stdout 超过 2MB 视为失败；超时由宿主杀进程并计失败。

### 宿主回调（仅常驻模式，`stream = true`）

插件在处理某个钩子请求期间，可以写一行回调请求并等待宿主回一行结果：

```json
{"call": {"id": 1, "op": "kv_incr", "key": "stat:blocked", "delta": 1}}
```

插件读回（跳过空行与无关行，直到 `id` 匹配）：

```json
{"call_result": {"id": 1, "ok": true, "value": 5}}
```

失败时 `ok` 为 `false` 且带 `error` 字段。收到 `call_result` 后可以继续发下一个回调或输出最终响应；一条钩子响应之前最多 32 次回调。

支持的 `op`（全部按插件 `capabilities` 鉴权，缺权限返回 `ok = false`）：

| `op` | 参数 | `value` | 需要权限 |
| --- | --- | --- | --- |
| `kv_get` | `key` | 字符串，键不存在为 `null` | `kv` |
| `kv_set` | `key`, `value` | `null` | `kv` |
| `kv_incr` | `key`, `delta`（缺省 1） | 自增后的整数 | `kv` |
| `kv_delete` | `key` | `null` | `kv` |
| `kv_list` | `prefix`（可空） | `{键: 值}` 对象 | `kv` |
| `http_get` | `url` | 响应体文本 | `http` |
| `http_post` | `url`, `body` | 响应体文本 | `http` |
| `mail_send` | `to`, `subject`, `body` | `null` | `mail` |

说明：单次模式（`stream = false`）无法回调，只能通过响应里的 `kv_set` / `kv_incr` / `kv_delete` / `log` 写结果。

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
| `filter.post_input` | `{id, type, title, text, slug, status, allow_comment, category_ids, tag_ids, fields}` | 同构对象，只采纳出现的键（`id`/`type` 不可改；`status` 仅接受合法值；`fields` 整体替换；`category_ids`/`tag_ids` 追加已有分类/标签） |
| `filter.page` | `{page_type, url, status, html}` | `{"html": "…"}`（≤2MB；仅 `text/html` 公开页；结果随页面入缓存与静态页） |
| `filter.route` | `{method, path, query}` | `{"action":"continue"}` / `{"action":"rewrite","path":"/…"}` / `{"action":"respond","status":200,"content-type":"…","body":"…","headers":{…}}`（裁决型 fail-open；`respond` 不进缓存，默认 `Cache-Control: no-store`，头仅允许 `Location`/`Cache-Control`/`Vary`，content-type 白名单 `text/html`、`text/plain`、`application/json`、`application/xml`、`text/xml`） |
| `filter.query_args` | `{kind, page, per_page, sort, include_ids, exclude_ids, category_id, tag_id, year, month, q}` | 同构对象，只采纳出现的键：`page≥1`、`per_page` 1–50、`sort` 仅 `newest\|oldest\|views`、两个 id 列表各 ≤200；`q` 不可改 |
| `filter.comment_list` | `{post_id, comments:[{id,parent,depth,author,url,created_at,text}]}` | `{"comments":[…同构…]}`（id 须在原列表内且不重复，`parent` 为 0 或列表内 id，≤500 条；可重排/删减/改写 author 与 text） |
| `filter.comment_meta` | `{post_id, parent_id, author, mail, url, ip_prefix, user_agent}` | `{"author":"…","mail":"…","url":"…"}`（可只回部分键；之后仍走格式校验） |
| `filter.login` | `{user_id, name, role, ip_prefix, twofa_enabled, stage:"password"\|"twofa"}` | `{"action":"allow"}`（默认）/ `{"action":"deny","reason":"…"}`（≤100 字，显示在登录页；裁决型 fail-open） |
| `filter.admin_head` | `{path, user_id, role}` | `{"html":"…"}`（≤128KB，原样注入后台 `</head>` 前，不过 ammonia；需 `admin_page` 权限） |
| `filter.admin_footer` | `{path, user_id, role}` | `{"html":"…"}`（≤128KB，原样注入后台 `</body>` 前；需 `admin_page` 权限） |
| `filter.admin_menu` | `{user_id, role}` | `{"items":[{"label":"…","href":"/admin/ext/<plugin_id>/…","order":50}]}`（≤10 项，label ≤20 字，href 须指向 `/admin/ext/<插件 id>/…`；需 `admin_page` 权限） |
| `filter.admin_post_form` | `{kind, content_id, status, fields:[{name,value}]}` | `{"html":"…"}`（≤32KB，过 ammonia 清洗，以折叠面板插在编辑页「自定义字段」之后；需 `admin_page` 权限） |
| `filter.feed_item` | `{feed:"rss"\|"atom", kind, item:{title,url,published,updated,author,summary}}` | `{"item":{…同构…}}`（只采纳出现的键；title ≤500、summary ≤20000 字；url 须为 `/…` 或 `http(s)://…`） |
| `filter.register` | `{}`（空对象；站点信息仍在随行的 `site` 字段） | `{"content_types":[{name,label,base,description,fields:[{key,label,type,required,options,default,description}]}],"taxonomies":[{name,label,base,hierarchical,content_types}],"crons":[{name,interval_sec}]}`（声明式注册表，启用/重载时调用一次，字段都可省略；详见下文「0.8.1 扩展能力」） |
| `filter.theme_region` | `{"name": "区域名", "args": {…}}`（主题 `theme_region()` 触发；小工具区插件扩展为 `widget_area:<区域>`） | `{"html": "…"}`（≤64KB，按插件 id 顺序拼接进模板） |
| `filter.admin_post_save` | `{"post_id": 1, "type": "post", "status": "publish", "fields": {"键": "值"}}`（后台编辑页保存时，需 `admin_page` 权限） | `{"fields": {"键": "值"}}`（合并写入该内容的自定义字段；可不改任何字段） |

**0.7.4 新增过滤钩子要点**：`filter.post_input` 是写路径入口（后台保存、`/api/v1/posts` 新建与更新、修订回滚、导入器落库前都经过它），之后仍走全部校验，校验失败按原错误返回。`filter.page` 在整页 HTML 渲染完、写缓存与静态页之前调用一次（含 404 与搜索页）。`filter.route` 只在公开 GET/HEAD 上触发（`/admin`、`/api`、`/assets`、`/media`、`/static`、`/healthz` 不走）；`rewrite` 后按正常路由继续，`respond` 由宿主直接返回。`filter.query_args` 在首页/分类/标签/归档/搜索查询之前触发，生效参数进页面缓存键（改参数不会串页）。`filter.login` 在密码（或 2FA）通过后、签发会话前裁决；拒绝时不写会话、记审计 `login.denied` 并回登录页显示原因；超时或非法输出按 `allow` 放行。`filter.comment_meta` 改写评论者 author/mail/url 后仍走原有格式校验；`filter.comment_list` 改写在评论列表渲染前、结果进页面缓存。

`filter.comment`（反垃圾 / 反广告判定，0.7.2 起）：公开评论提交时在写库前调用，入参含评论者与正文的全部可见信息。插件返回 `allow` 不改行为、`review` 把评论置为待审（等同后台「待审」）、`reject` 直接拒绝提交（评论者收到 400 与 `reason`，最多展示 100 字符；不入库）；可选 `text` 字段可顺带改写正文（改写后会重新校验 1–5000 字符并重新统计链接数）。无插件挂载该钩子时零开销跳过；插件超时/出错/输出非法 JSON 一律按放行处理（与其它过滤钩子一致，不阻断评论）。`filter.comment_text` 与 `filter.comment` 同时存在时先跑 `filter.comment_text`。内置插件 `comment-guard` 已实现完整的广告过滤（默认不启用）；Python 常驻版参考实现见 `examples/plugin-comment-guard/`。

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
| `action.cron.daily` | `{ts}`（站点时区每日 03:00 后首次满足时触发，`options.cron.last_daily` 去重；需同时声明 `cron` 权限，否则不触发） |
| `action.cron.hourly` | `{ts}`（距上次触发满 3600 秒一次，`options.cron.last_hourly` 去重；需 `cron` 权限） |
| `action.post.status_changed` | `{post_id, type, from, to, actor_id, actor_role}`（新建非 `publish` 时 `from="none"`；新建即发布仍只发 `action.post.published`） |
| `action.comment.deleted` | `{comment_id, post_id, parent_id}`（删文章级联删评论不逐条发） |
| `action.comment.status_changed` | `{comment_id, post_id, from, to}`（后台审核变更；公开提交被判 `waiting` 时 `from="none"`） |
| `action.user.login_failed` | `{name, ip_prefix, reason:"bad_password"\|"locked"\|"denied"\|"twofa_failed"}` |
| `action.user.logout` | `{user_id}` |
| `action.user.created` | `{user_id, name, role, by_admin, actor_id}`（后台新建与 CLI `user add`） |
| `action.user.updated` | `{user_id, changed:["profile"\|"email"\|"password"\|"role"\|"twofa"], actor_id}`（`changed` 为空不触发；不回传密码） |
| `action.user.deleted` | `{user_id, name, actor_id}` |
| `action.meta.created` | `{type:"category"\|"tag", id, name, slug, parent_id}`（后台保存、API、导入器、写文章时自动新建的分类/标签） |
| `action.meta.updated` | `{type, id, changed:["name"\|"slug"\|"description"\|"sort_order"]}` |
| `action.meta.deleted` | `{type, id, name}` |
| `action.media.deleted` | `{media_id, path}` |
| `action.theme.installed` | `{slug, version, source:"upload"}` |
| `action.theme.deleted` | `{slug}` |
| `admin.page` | `{method, path, query, body, user_id, csrf}` → `{"status": 200, "content-type": "text/html; charset=utf-8", "body": "<…>"}`，页面挂在 `/admin/ext/<插件 id>/<path>`（需声明 `admin_page` 权限）；`csrf` 是当前会话的 CSRF 令牌，插件在此页渲染的表单（POST 到 `/admin/ext/<id>/<path>`）须带隐藏字段 `csrf_token`（值即 `csrf`），宿主后台中间件统一校验 |
| `lifecycle.activate` / `lifecycle.deactivate` | `{"plugin_id": "…"}`（后台启用/停用时触发） |
| `action.cron.task` | `{name, registered: true\|false, payload, due_at, interval_sec}`（`plugin_tasks` 到期触发；需 `cron` 权限；注册任务名带 `reg:` 前缀） |
| `api.route` | `{method, path, query, body, user: {id, name, role}}`（`/api/v1/ext/<plugin_id>/<path>` 转发；需 `api` 权限；输出直接作为 JSON 响应体，或 `{status, body}` 自定义状态码） |
| `lifecycle.install` / `lifecycle.upgrade` / `lifecycle.uninstall` | `{"plugin_id": "…"}`；`upgrade` 另带 `{from, to}` 版本号（启用首次安装 / 已启用插件版本变化 / 后台删除前；`uninstall` 触发时插件仍启用） |

权限 `capabilities`（取值：`kv`、`http`、`assets`、`admin_page`、`cron`、`mail`、`content`、`content_write`、`api`），对进程插件的钩子与回调逐项检查：`action.cron.*`（含 `action.cron.task`）与任务调度需 `cron`；`admin.page` 与后台界面钩子（含 `filter.admin_post_save`）需 `admin_page`；`api.route` 需 `api`；其余宿主回调按下方操作表逐项校验，未声明即返回错误并记日志。

- `kv`：KV 读写。单次模式用响应里的 `kv_set` / `kv_incr` / `kv_delete`；常驻模式另可回调 `kv_get` / `kv_set` / `kv_incr` / `kv_delete` / `kv_list`，以及 `entity_meta_*`（术语 / 用户 / 评论扩展键值）。
- `http`：HTTP(S) 客户端（常驻模式回调 `http_get` / `http_post`，以及通用的 `http_request`）。0.8.1 起同时支持 `http://` 与 `https://`：单次请求超时 5 秒（`http_request` 可指定 1–30 秒）、响应体上限 1MB、不跟随重定向（3xx 按错误返回并提示 `Location`），由宿主调用系统 `curl` 完成（服务器需安装 `curl`；Docker 镜像已内置）。
- `assets`：静态资源。内置与用户插件同在 `resources/plugins/<id>/assets/`，通过 `/assets/plugins/<id>/<文件名>` 访问；**仅当插件已启用且声明 `assets` 时**对外提供（带 br/gzip 压缩、ETag、`Cache-Control: public, max-age=3600`）。
- `admin_page`：`admin.page` 钩子、`/admin/ext/<id>/…` 扩展页，以及后台界面钩子 `filter.admin_head` / `filter.admin_footer` / `filter.admin_menu` / `filter.admin_post_form` / `filter.admin_post_save`；未声明则不触发。
- `cron`：`action.cron.daily`（每日）、`action.cron.hourly`（每小时）、`action.cron.task`（插件计划任务），以及回调 `task_schedule` / `task_cancel`；未声明则不触发 / 拒绝（与 `admin_page` 同一规则）。
- `mail`：常驻模式回调 `mail_send`。宿主支持 SMTP（基于系统 `curl`，SMTPS / STARTTLS）与 Cloudflare Email Sending REST API（`[mail] provider = "cloudflare"`，需要 `cf_account_id` / `cf_api_token` / `from`）；`mail::is_configured()` 为真时真实投递，发送失败回退写入插件 KV 的 `outbox`（JSONL，保留最近 50 封）并记一条日志；未配置邮件通道时只写 `outbox`。
- `content`：只读查询回调 `query_posts` / `get_post` / `list_terms` / `get_user`（只返回已发布的公开内容，列表不含正文大字段）。
- `content_write`：写入内容自定义字段回调 `post_fields_set`（只改 `fields`，不改状态、模板、缓存与 `modified_at`）。
- `api`：开放插件自有 JSON API：`/api/v1/ext/<plugin_id>/<path>` 与 `api.route` 钩子。

### 0.8.1 扩展能力：注册表、宿主回调、插件 API 与生命周期

**`filter.register`（声明内容类型 / 分类法 / 周期任务）**：在 `plugin.toml` 的 `hooks` 里加上 `filter.register`，宿主在插件加载 / 启用 / 重载时以空对象 `{}` 调用一次，插件返回 JSON 对象（字段都可省略；合并进宿主注册表，同名项不覆盖已有声明）：

```json
{
  "content_types": [
    {
      "name": "book",
      "label": "图书",
      "base": "books",
      "description": "书目条目",
      "fields": [
        {"key": "isbn", "label": "ISBN", "type": "text", "required": true, "description": "13 位书号"},
        {"key": "price", "label": "定价", "type": "number"},
        {"key": "status", "label": "状态", "type": "select", "options": ["在读", "已读"], "default": "在读"}
      ]
    }
  ],
  "taxonomies": [
    {"name": "genre", "label": "体裁", "base": "genre", "hierarchical": false, "content_types": ["book"]}
  ],
  "crons": [
    {"name": "sync", "interval_sec": 3600}
  ]
}
```

- `name` / `base`：小写字母开头，只含小写字母、数字、`_`、`-`；`name` 不能与 `post` / `page` 或已注册项重名，`base` 不能与已有路由前缀 / 保留词冲突（`admin`、`api`、`assets`、`media`、`static`、`search`、`feed`、`sitemap`、`archives`、`category`、`tag`、`author`、`page` 等）；非法或冲突的声明会被忽略并记日志，不影响其它项。
- 字段 `type`：`text` / `textarea` / `number` / `date`（`YYYY-MM-DD`）/ `url`（`http(s)://` 或站内 `/` 路径）/ `bool`（`"1"` / `"0"`）/ `select`（必须给 `options` 数组）；`required: true` 时为空会拒绝保存；每个类型最多 30 个字段。后台编辑页按定义渲染「类型字段」区，保存与 `/api/v1/posts` 走同一套 `validate_value` 校验。
- 注册类型自动获得：前台 `/<base>/`（类型归档）与 `/<base>/<slug>/`（单篇，可被 `url_path` 覆盖为自定义链接）、后台 `/admin/contents/<kind>` 完整内容管理（与文章同一套编辑、修订、置顶、定时发布）、`/admin/types` 只读总览、`/api/v1/posts?type=<kind>`、`/api/v1/metas?type=<分类法名>`、sitemap 与 `/healthz`，以及主题数据函数 `query_posts({"type": "book"})`。单篇模板可选 `single_<kind>.html`，不存在时回退 `post.html`（也可在编辑页 `template` 指定）。
- `crons`：注册为周期任务（内部名 `reg:<name>`，`interval_sec` 60–2592000），到期由宿主 5 秒维护循环调用 `action.cron.task`。
- 插件停用 / 卸载后注册表立即重建：已注册的类型与分类法在后台、API、公开路由与主题函数中不再可见；数据仍保留在数据库，重新启用后恢复。

**`filter.theme_region`（主题区域）**：主题调用 `{{ theme_region("after_post") }}` 或 `{{ theme_region("banner", {"slot": "top"}) }}` 时，宿主按插件 id 字典序调用挂了该钩子的启用插件，入参 `{"name": "区域名", "args": {…}}`，每个插件返回 `{"html": "…"}`（≤64KB），宿主拼接后注入模板（结果随页面进入缓存 / 静态页）；单个插件失败或超时跳过。小工具区的插件插入区域为 `widget_area:<区域名>`（如 `widget_area:sidebar`）。

**`filter.admin_post_save`（后台保存时补充字段，需 `admin_page`）**：后台编辑页保存内容时（新建或更新；JSON API 与导入不触发），宿主对所有声明 `admin_page` 且挂载该钩子的启用插件依次调用，入参 `{"post_id": 1, "type": "post", "status": "publish", "fields": {"键": "值"}}`（`fields` 是本次提交的普通自定义字段 + 注册类型字段），插件返回的 `{"fields": {...}}` 合并写入该内容的自定义字段（与普通自定义字段同一存储，模板用 `post.fields` 读取）。

**`action.cron.task`（插件计划任务）**：

- 声明式：`filter.register` 的 `crons`；动态式（常驻模式回调）：`{"call": {"id": 1, "op": "task_schedule", "name": "sync", "delay_sec": 30, "interval_sec": 3600, "payload": "任意字符串"}}`（`interval_sec` 0 = 单次；`delay_sec` 缺省为 `interval_sec` 或 60；同名覆盖）。取消用 `task_cancel`（带 `name` 取消单个，`name` 为空取消该插件全部任务）。
- 到期后宿主调用 `action.cron.task`，入参 `{"name": "任务名（注册任务带 reg: 前缀）", "registered": true|false, "payload": "…", "due_at": 时间戳, "interval_sec": 3600}`；周期任务执行后自动按 `interval_sec` 排下一次（失败也继续排期）；插件停用 / 卸载会自动清理任务，重新启用后按当前 `filter.register` 结果重建注册任务。

**`api.route`（插件自有 JSON API，需 `api` 权限）**：外部脚本用与其它接口相同的 Bearer 令牌访问 `ANY /api/v1/ext/<plugin_id>/<path>`（`<path>` 可多段）。宿主把请求打包为：

```json
{"method": "POST", "path": "items/42", "query": {"a": "1"}, "body": {"…": "JSON 或纯字符串"}, "user": {"id": 1, "name": "admin", "role": "admin"}}
```

以 `api.route` 钩子调用插件（`input` 即上述 JSON，`site` 仍随行给出）；插件返回的 JSON 直接作为响应体（HTTP 200，`Content-Type: application/json`）；若返回 `{"status": 201, "body": {…}}`，宿主用 `status` 作状态码、`body` 作响应体（`status` 100–599）。返回非法 JSON 时宿主回 502；插件未启用 / 未声明 `api` / 未挂该钩子一律 404。令牌身份由宿主校验，插件内部请按 `user.role` 做细粒度授权。

**插件生命周期与卸载**：

- 启用（后台或命令行）：先写启用标记并重载插件，再触发 `lifecycle.activate`；若 `options` 中还没有 `plugin.<id>.installed`，随后触发 `lifecycle.install`（入参 `{"plugin_id": "…"}`），并记录 `plugin.<id>.installed`（时间戳）与 `plugin.<id>.version`（清单 `version`）。
- 已启用插件重载 / 重新安装且清单 `version` 变化：触发 `lifecycle.upgrade`（入参 `{"plugin_id": "…", "from": "旧版本", "to": "新版本"}`），然后更新记录。
- 后台删除插件：先触发 `lifecycle.uninstall`（此刻插件仍启用，便于清理自己的数据），再删除 `resources/plugins/<id>/` 目录、清理 `plugin_tasks` 与 `plugin.<id>.*` 选项并重载。
- 扩展页（`admin.page`）处理表单后，输出对象可带 `"redirect": "/admin/…"`（必须以 `/admin/` 开头且不含连续斜杠），宿主 303 跳转到该地址；否则按原有规则渲染 `body`。

**宿主回调（常驻模式 `stream = true`，`{"call": {"id": 1, "op": "…", ...}}`）**：除既有 `kv_*` / `http_get` / `http_post` / `mail_send` 外，0.8.1 新增统一经宿主扩展接口执行的操作（逐项按能力校验；响应为 `{"call_result": {"id": 1, "ok": true, "value": …}}` 或 `ok: false, error`）：

| op | 参数 | 需要能力 | 返回值 `value` |
| --- | --- | --- | --- |
| `query_posts` | `{type}` 或 `{types: […]}`、`category` / `tag` / `taxonomy`+`term`、`meta_ids: […]`、`author`（slug 或 id）、`author_id`、`order: newest\|oldest\|views\|sticky`、`sticky_only`、`search`、`exclude`、`limit`（1–50）、`offset` / `page` | `content` | 已发布内容数组（与主题 `query_posts` 同构，含 `fields`） |
| `get_post` | `{post_id}` 或 `{slug, type?}`（信封顶层 `id` 是回调序号，不能当参数用） | `content` | 单条内容对象或 `null` |
| `list_terms` | `{type}` 或 `{taxonomy}`，可选 `{parent_id}` | `content` | 术语数组 `[{id, name, slug, type, description, count, parent_id, sort_order, url}]` |
| `get_user` | `{user_id}` 或 `{slug}`（信封顶层 `id` 是回调序号，不能当参数用） | `content` | `{id, name, slug, screen_name, url, role, created_at}` 或 `null` |
| `entity_meta_get` | `{kind: "term"\|"user"\|"comment", owner_id, name?}` | `kv` | 指定 `name` 返回值字符串；不带 `name` 返回该对象的全部键值对象 |
| `entity_meta_set` | `{kind, owner_id, name, value}` | `kv` | `{"ok": true}` |
| `entity_meta_delete` | `{kind, owner_id, name?}` | `kv` | 删除数量 |
| `post_fields_set` | `{post_id, fields: {名: 值}}` | `content_write` | 更新后的字段对象（值 `null` 删除该字段；不改 `modified_at`） |
| `task_schedule` | `{name, delay_sec?, interval_sec?, payload?}` | `cron` | 任务信息（含 `name` / `due_at` / `interval_sec`） |
| `task_cancel` | `{name?}` | `cron` | `{"cancelled": 1}` 或 `{"cancelled": "all"}` |
| `http_request` | `{method?, url, headers?, body?, timeout_secs?}`（仅 `http://` / `https://`，超时 1–30 秒，响应 ≤1MB，不跟随重定向） | `http` | `{status, body}`（`body` 为 UTF-8 文本） |

读操作只返回已发布公开内容；`entity_meta_*` 的 `kind` 仅限 `term` / `user` / `comment`（`owner_id` 必须是对应对象的有效 ID）；`post_fields_set` 只改自定义字段（字段名 ≤64 字符、值 ≤10000 字符、每篇 ≤30 个）。

## 5. 内置插件

内置插件位于 `resources/plugins/<id>/plugin.toml`（随二进制分发，首次启动释放到安装根 `resources/plugins/`）；在后台「插件」页与用户插件同列展示（标「内置」「原生内置」），默认均不启用，可启用/停用/改设置，不可删除，CLI 与后台均拒绝重复安装同 id。

| id | 钩子 | 权限 | 作用 |
| --- | --- | --- | --- |
| `read-count` | `action.post.view`、`admin.page` | `kv`、`admin_page` | 文章浏览次数（原子自增，高并发不丢计数），后台扩展页查看排行 |
| `comment-notify` | `action.comment.created` | `mail` | 新评论通知：写站内 outbox 与日志 |
| `code-copy` | `filter.content`、`filter.head`、`filter.footer` | `assets` | 代码块一键复制（注入 `assets/code-copy.css` / `code-copy.js`） |
| `comment-guard` | `filter.comment`、`admin.page` | `kv`、`admin_page` | 评论广告过滤（类似 Akismet / SmartSpam）：链接数、短链域名、关键词变体、手机号、灌水五类规则；可拒绝或转待审；后台扩展页看拦截统计与最近记录 |
| `backup-mail` | `action.cron.daily`、`admin.page` | `cron`、`admin_page`、`kv`、`mail` | 每日定时把站点备份（数据库一致性快照、媒体 `var/media` 与程序文件 `bin/config/resources`）打包为若干独立可解压的 zip 分卷，先保存本机 `var/backups/backup-mail/`（按 `keep_runs` 保留最近 N 次）；有邮件通道时每次备份只发一封邮件（单个合并附件 zip，超大自动退化），未配置时仅本机备份；后台扩展页查看最近记录并手动「立即备份并发送」 |

启用内置 `comment-guard`：后台「插件」页找到「评论广告过滤（comment-guard）」点「启用」，或命令行 `pagella plugin enable comment-guard`（重启服务后生效）。规则与关键词在插件详情页设置；命中统计用原子自增写入插件 KV，并发下不丢计数；「最近记录」列表在极高并发下可能少记一条（不影响拦截与计数）。

启用内置 `backup-mail`：后台「插件」页找到「备份邮件（backup-mail）」点「启用」，或命令行 `pagella plugin enable backup-mail`（重启服务后生效）。在插件详情页把「收件邮箱」填成目标邮箱（留空发给管理员邮箱），按需调整「每个分卷的上限（MB）」（默认 12，范围 1–16）、「本机保留最近几次备份」（默认 3，范围 1–30）与三项备份开关（数据库 / 媒体 / 程序）。邮件通道使用 `config.toml` 的 `[mail]`：推荐 `provider = "cloudflare"` + `cf_account_id` + `cf_api_token` + `from`（Cloudflare Email Sending REST API，无需 SMTP 服务器；也可保留旧版 SMTP 配置）；未配置邮件通道或收件人为空时只保存本机备份，不再失败。每天站点时区 03:00 后自动执行一次（`action.cron.daily`），也可在扩展页点「立即备份并发送」（表单自带 CSRF 字段 `csrf_token`）。备份按文件原始大小分卷，每卷是一个可独立解压的 zip，单个超限文件独占一卷；分卷先保存到 `<data_dir>/backups/backup-mail/<时间戳>/`（目录 0700、文件 0600）；有邮件通道时**每次备份只发一封邮件**（单个合并附件 `pagella-backup-<日期>.zip`：数据库 + 媒体原图 + 程序配置/资源，不含程序二进制/上传档位，完整内容仍在本机分卷），超过 18MiB 自动退化为不含媒体的精简附件或仅通知；更旧的本机备份按 `keep_runs` 自动清理。结果（最近 10 次，含 `local_dir` 与 `mail_sent`）存在插件 KV 并显示在扩展页。备份包含 `config.toml`（含邮件/Cloudflare Token 与密钥），请确保本机权限与收件邮箱可信。

## 6. 示例

完整可运行示例：`examples/plugin-demo/`（Python 3 标准库，无第三方依赖，`stream = true` 常驻模式）。它演示：

1. `filter.content`：给正文里的外部链接 `<a href="https://…">` 补 `target="_blank"`；
2. `action.post.view`：回调宿主 `kv_incr` 原子累加文章访问次数并写日志；
3. `admin.page`：在后台 `/admin/ext/demo-ext-link/` 输出访问计数页面（顶部显示设置 `note`）。

`examples/plugin-comment-guard/` 是内置 `comment-guard` 的 Python 常驻版参考实现（id 为 `comment-guard-demo`，`filter.comment` + `admin.page` + 回调 `kv_incr`），演示「用脚本语言写完整功能插件」的最小结构。日常使用直接启用内置 `comment-guard` 即可。

单次模式（不写 `stream`）的 Node.js 最小示例（`plugin.js` + 同一份 `plugin.toml` 把 `entry` 改为 `plugin.js`）：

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

PHP 最小示例（`plugin.php`，需要服务器装有 `php` 命令行，manifest `entry = "plugin.php"`）：

```php
<?php
$req = json_decode(stream_get_contents(STDIN), true);
$hook = $req['hook'] ?? '';
$out = new stdClass();
if ($hook === 'filter.title') {
    $title = $req['input']['title'] ?? '';
    $out = ['output' => ['title' => '【推荐】' . $title]];
}
echo json_encode($out, JSON_UNESCAPED_UNICODE), "\n";
```

常驻模式的 Python 骨架与 `examples/plugin-demo/plugin.py` 同构：循环 `sys.stdin.readline()` 读一行请求，处理后写一行响应并 `flush()`；需要回调宿主时写一行 `{"call": {...}}` 再读回 `{"call_result": {...}}`。单次模式则是 `json.load(sys.stdin)` 读一个请求、`json.dump(响应, sys.stdout)` 写回；出错写 stderr 并 `exit(1)`。

## 7. 安装、启用与排错

1. 把插件目录打 zip（根目录或唯一子目录内含 `plugin.toml`）。
2. 后台上传：后台「插件」→「上传插件」上传，上传后默认未启用，在插件卡片点「启用」。
3. 命令行：
   - `pagella plugin install <zip>`：从 zip 安装（与后台上传等价，安装后默认未启用）；
   - `pagella plugin list`：列出插件，末列标注类型：`内置原生` / `进程·常驻` / `进程`；
   - `pagella plugin enable <id>` / `pagella plugin disable <id>`：启用 / 停用（重启服务后生效）；
   - `pagella plugin remove <id>`（别名 `uninstall`）：删除用户安装的插件（内置插件不可删除）。
4. 排错顺序：
   - 插件卡片显示「不可执行：原因」→ 缺解释器、入口文件缺失、或写了 `.wasm`/`runtime="wasm"`；
   - 后台插件详情页查看「插件日志（最近 50 行）」（含超时、退出码、stderr 摘要、熔断提示、常驻进程意外退出提示）；
   - 页面仍无变化：确认钩子在 `hooks` 中声明、插件已启用；`filter.content` 结果进缓存键，改插件后请在后台「系统 → 清缓存并重建静态页」或重启服务。

## 8. WordPress / Typecho 插件对照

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
| `wp_enqueue_script` / `wp_enqueue_style` | 声明 `assets` 权限，文件放插件目录 `assets/`，用 `/assets/plugins/<id>/<文件>` 引用 |
| `add_management_page(…)` 后台页面 | `hooks = ["admin.page"]`，返回 `{"output": {"status":200,"content-type":"text/html; charset=utf-8","body":"…"}}`，访问 `/admin/ext/<id>/<path>` |
| Typecho `Plugin::activate()` / `deactivate()` | `hooks = ["lifecycle.activate"]` / `["lifecycle.deactivate"]` |
| `get_option('x')` / `update_option('x', v)` | 请求里 `settings["x"]` 读配置；跨请求状态用 `kv["x"]` 读、`"kv_set": {"x": "v"}` 写；计数用 `"kv_incr": {"x": 1}` 或回调 `kv_incr` |
| `register_activation_hook` 建表 | 无建表能力；持久化用 KV（`kv_set` / `kv_incr`），或写插件目录下文件（不随备份） |
| 定时任务 `wp_cron` | 声明 `action.cron.daily` + `cron` 权限（每日 03:00 后一次） |
| 邮件 `wp_mail` | 常驻模式回调 `mail_send`（当前仅写 outbox 与日志）；真实发信在插件进程内自带库完成 |
| `wp_remote_get()` / `wp_remote_post()` | 常驻模式回调 `http_get` / `http_post`（仅 `http://`，5 秒超时，1MB 上限）；HTTPS 在进程内自带库完成 |
| `wp_insert_post_data` / Typecho `write` | `hooks = ["filter.post_input"]`（入库前整条草稿改写） |
| `template_redirect`（输出阶段） | `hooks = ["filter.page"]`（整页 HTML 渲染后、进缓存前） |
| `parse_request` / Typecho `index.php begin` | `hooks = ["filter.route"]`（改写路径或直接响应，可做短链/自定义路由） |
| `pre_get_posts` | `hooks = ["filter.query_args"]`（列表/搜索查询参数改写） |
| `transition_post_status` | `action.post.status_changed` |
| `pre_comment_author_*` / Typecho 评论者字段 | `hooks = ["filter.comment_meta"]` |
| `comments_array` / Typecho `listComments` | `hooks = ["filter.comment_list"]` |
| `deleted_comment` | `action.comment.deleted` |
| `wp_set_comment_status` | `action.comment.status_changed` |
| `authenticate` 后段 / Typecho `Widget_User::login` | `hooks = ["filter.login"]`（放行/拒绝登录） |
| `wp_login_failed` / `wp_logout` | `action.user.login_failed` / `action.user.logout` |
| `user_register` / `profile_update` / `deleted_user` | `action.user.created` / `action.user.updated` / `action.user.deleted` |
| `created_term` / `edited_term` / `delete_term` | `action.meta.created` / `action.meta.updated` / `action.meta.deleted` |
| `delete_attachment` | `action.media.deleted` |
| `admin_head` / `admin_footer` / `admin_menu` | `hooks = ["filter.admin_head"]` / `filter.admin_footer` / `filter.admin_menu`（需 `admin_page` 权限） |
| `add_meta_box`（展示位） | `hooks = ["filter.admin_post_form"]`（需 `admin_page` 权限） |
| `wp_schedule_event('hourly')` | `action.cron.hourly` + `cron` 权限 |
| `upgrader_process_complete`（主题）/ `delete_theme` | `action.theme.installed` / `action.theme.deleted` |
| `rss2_item` / `the_content_feed` | `hooks = ["filter.feed_item"]` |

移植建议：WP/Typecho 插件里的 PHP 代码不必逐行翻译，把「钩子点 + 输入输出」抽出来即可——每个钩子就是一个 `hook → 请求 → 响应` 函数，用 Python/Node/PHP 十几行即可接上。完整协议见 `crates/plugin/src/process.rs` 顶部注释。

## 安全模型与权限边界（务必先读）

- **进程插件没有沙箱**：外部进程插件（`runtime = "process"`）以 Pagella 服务进程的用户身份运行，能读取该用户可读的任何文件、访问网络并消耗 CPU / 内存——它与宿主是同一信任级别。只安装你信任的插件；后台插件管理需要相应权限，不要开放给不相关的账号。
- **宿主施加的边界**：子进程环境变量最小化（白名单见下节）；`timeout_ms` 单次调用超时；stdout 单行超 2 MB 视为失败；回调外呼可配 `[plugin] http_allow` 域名白名单；`capabilities` 声明会在后台展示，宿主只向插件暴露它声明的能力（`kv`、`admin_page` 等）。
- **运维建议**：用独立的低权限系统用户运行 Pagella（一键安装脚本默认创建 `pagella` 用户）；只启用需要的插件；来源不可信的插件（尤其是 `stream = true` 的常驻进程）上生产前，先在隔离环境审查其代码与网络访问。
- **尚未提供**：WASM 沙箱与细粒度的文件 / 网络隔离仍在路线图上（见 README「限制」）；在此之前，请把进程插件视同直接运行在你的服务器上的程序。

## 运行环境隔离与域名白名单（0.9 起）

- **环境变量最小化**：插件子进程启动时不再继承宿主环境，仅透传 `PATH / HOME / TMPDIR / LANG / TZ / LC_ALL / USER`（Windows 额外 `SYSTEMROOT / SystemRoot / PATHEXT / TEMP / TMP / USERPROFILE / COMPUTERNAME`）与 `PAGELLA_PLUGIN_ID / PAGELLA_PLUGIN_DIR / PAGELLA_PLUGIN_STREAM`；同时强制设置 `PYTHONUTF8=1`、`PYTHONIOENCODING=utf-8`。插件若需要额外环境变量（如 API Key），在 `config.toml` 配置：
  ```toml
  [plugin]
  env_allow = ["MY_API_KEY", "TZ_EXTRA"]
  ```
  变量名仅接受合法环境变量名（字母/数字/下划线，首字符非数字），其余忽略。
- **回调外呼白名单**：常驻模式回调 `http_get` / `http_post` 的 `url` 目标主机受 `[plugin] http_allow`（默认空列表 = 不限制）约束；非空时仅允许精确匹配或子域匹配（大小写不敏感），被拒返回错误并记录日志。
- **配置严格模式**：`PAGELLA_CONFIG_STRICT=1` 时 `config.toml` 出现未知键会拒绝启动（默认只告警并在 `pagella config show` 中可见）。
- **调试**：`pagella config show --json` 查看每个配置项的值、来源（环境变量 `PAGELLA__SECTION__KEY` > 配置文件 > 默认值）与脱敏后的敏感字段。
