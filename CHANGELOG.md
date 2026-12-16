# 更新日志

本文件格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [0.1.6] - 2026-12-16

更名后的首个发布包：项目由 ZimeBlog 更名为 Pagella（二进制、crate、环境变量前缀、默认路径、systemd 单元、WIT、日志 target、主题/插件作者、镜像标签全部同步）；数据库 schema 仍为 2（无迁移，PATCH 升级直接替换二进制）。

### Changed

- **项目更名：ZimeBlog → Pagella**（2026-12-16，面向公开发布 GitHub / Docker Hub）：二进制 `pagella`、crate `pagella-*`、环境变量前缀 `PAGELLA__`（如 `PAGELLA_CONFIG`、`PAGELLA_SHARE_DIR`）、默认配置/数据目录 `/etc/pagella` 与 `/var/lib/pagella`、systemd 单元 `etc/pagella.service`（用户/组 `pagella`）、WIT `wit/pagella-plugin.wit`（`package pagella:plugin@1.0.0`）、日志 target `pagella::*`、主题/插件作者 `Pagella`、镜像与标签同步更名。历史版本（≤0.1.5）的 `dist/` 包与 CHANGELOG 旧节仍为旧名；本版起 `dist/` 包名（`pagella-0.1.6-*.tar.gz`）与包内二进制均为 `pagella`；0.1.5 及更早的旧名包保留在 `dist/`。

## [0.1.5] - 2026-12-16

纸墨版心 680 → 1020px，文章页首屏去阻塞，字体子集 41,796 → 28,948B，静态资源与 Nginx 响应头继续收紧；`serve_media_file` 进程内缓存。数据库 schema 仍为 2（无迁移，PATCH 升级直接替换二进制）。

### Changed

- 纸墨版心加宽 50%：`--measure` 680px → 1020px（`--gutter` 仍另加），文章页三列对称网格断点 1184px → 1536px（`= 1020 + 2×48 gap + 2×210 侧列`）。
- 文章页 / 独立页首屏：新增 `post-critical.css` 内联（随 HTML 首包到达，br 约 +0.5KB），覆盖 `.article-layout` 版心与三列网格、标题、元信息、目录、`.prose` 排版尺寸；`post.css` 改为 `media="print" onload="this.media='all'"` 非阻塞加载（br 3,974 → 2,007B，Nginx 直出实测），由 `partials/defer_css.html` 统一「内联关键 + 异步补充」。4G 节流（150ms RTT / 1.6Mbps / 冷缓存）文章页 FCP 中位 544ms → 388ms（CLS 0.0001 不变）。

### Added

- `crates/web/src/public.rs::serve_share_file`：进程内 moka 缓存（key = 相对路径 + mtime + 字节数 + 编码，容量上限 16MB），`/assets/*` 命中后免读盘、免重复 brotli/gzip、零拷贝共享 `Bytes`；304 响应补 `x-content-type-options: nosniff`；直连渲染进程的 `Cache-Control` 加 `stale-while-revalidate=604800`。直连 8787 实测：paper.css 1.32 → 0.62ms、admin.css 1.45 → 0.61ms。
- `crates/web/src/public.rs::serve_media_file`：同款进程内 moka 缓存（仅 ≤8MB 小文件，key = 相对路径 + mtime + 字节数，容量上限 64MB），命中后整文件 200 与 Range 206 都从内存 `Bytes::slice` 返回，免 `tokio::fs::read` / `seek`；>8MB 仍走读盘。直连 8787 实测：4096B 首请求 200、命中 200、`If-None-Match` → 304、`Range: bytes=100-199` → 206（100B 切片正确）、追加字节后 ETag 变更且旧 ETag 返回 200；1MB 文件 20 次直连中位 0.784ms。直连 `Cache-Control` 由 `public, max-age=2592000` 改为 `public, max-age=2592000, immutable`，与三份 Nginx 模板的 `/media/` 一致。
- 字体子集瘦身：两支 woff2 仍保留 `wght` 变量轴，只裁 `cmap` 到 ASCII + 常用标点（`U+0020–007E`、`U+00A0`、`U+00B7`、`U+00D7`、`U+2013/2014`、`U+2018–201A`、`U+201C/201D`、`U+2026`）：`fraunces-latin-wght.woff2` 29,340 → 20,492B、`jetbrains-mono-latin-400.woff2` 12,456 → 8,456B，合计 41,796 → 28,948B（-30.7%，字形 225 → 116/支）；带音标拉丁字母与货币符号改落系统后继字体。曾试静态单实例（Fraunces 700 15,912B、JetBrains 400 7,572B），但 Fraunces 在 `.prose blockquote` 用 400、5 处组件用 600，单实例会回退 700 或合成加粗，双实例（400+700 = 31,788B）反超变量字体，故放弃静态化。

### Fixed

- `main.article-layout` 缺基础版心公式（`<1536px` 时无 `max-width`/`padding-inline`，正文贴边）：`post.css` 的 `.article-layout` 补全 `max-width: calc(var(--measure) + var(--gutter) * 2); margin-inline: auto; padding-inline: var(--gutter)`，并补齐 `--gutter` token。
- 三份 Nginx 配置（`deploy/nginx.conf.tmpl`、`deploy/nginx-https.conf.tmpl`、`etc/nginx.conf.example`）：`/assets*`、`/media/` 去掉 `expires`，改为单一 `Cache-Control: public, max-age=…, immutable`（消除双 Cache-Control 与冗余 Expires）；去掉显式 `Vary`（`gzip_vary on` 已自动输出，消除双 Vary）。
- `/static/` 加 `charset utf-8;`：Tier 0 直出 HTML 响应头变为 `Content-Type: text/html; charset=utf-8`（此前缺 charset）。

### 验证

- `scripts/e2e.sh` 本地模式 88/88 通过（含自托管字体合计 ≤60KB，实测 28,948B）；`cargo test --workspace --offline` 37 项通过；`assert_design_doc.py` 48/48 通过。
- WSL2 Docker 实机复测：首页 FCP/LCP 408ms、CLS 0；文章页 FCP/LCP 388ms、CLS 0.0001（改前 540–568ms）。字体子集与媒体缓存上线后复测：首页 404ms / CLS 0、文章页 400ms / CLS 0.0001（`font-display: swap` 不改 FCP，差异在中位噪声内）；文章页 1440 截图与改前字节相同（视觉零回归）；Nginx 下发两支字体 `Content-Length` 20,492 / 8,456B、`Cache-Control: public, max-age=31536000, immutable`、`Content-Type: font/woff2`。

## [0.1.4] - 2026-12-16

内容过滤插件启用 / 改设置 / 停用后自动对已有文章生效（无需重存）；schema 升 v2。

### Added

- `contents.title_raw`（schema v2，`migrations/0002_title_raw.sql`）：保存 `filter.title` 的原始输入（作者填写的标题）；`title` 列仍存过滤后的结果（前台显示 / 搜索）。迁移自动回填旧数据（`title_raw = title`）。后台编辑页回显原始标题，避免再次保存时二次过滤叠加。
- `repo::content_update_derived` / `repo::content_all_for_rebuild`：写路径重放只更新派生列（`title` / `html` / `html_hash` / `excerpt`），不改 `text`、`title_raw`、`modified_at`。

### Changed

- **插件启停 / 设置变更 / 删除后自动重放写路径过滤器**：`plugin_toggle`、`plugin_settings_save`、`plugin_delete` 在插件状态变化涉及 `filter.title` / `filter.content` / `filter.excerpt` 时，后台按当前启用插件链对全部内容重放（markdown → `filter.content` → 摘要 → `filter.excerpt`；标题以 `title_raw` 为输入重放 `filter.title`），重放完成后失效页面缓存并重建 Tier 0 静态页。启用 / 修改 / 停用内容过滤插件不再需要重新保存文章（对齐 WordPress `the_content` / Typecho 渲染时钩子的「启用即生效」体验，仍保持写路径预计算）。
- 后台「工具 → 清缓存并重建静态页」（`POST /admin/tools/rebuild`）：启用写路径过滤器插件时改为后台先重放全部内容再重建静态页（直接修改插件脚本后借此生效）；未启用时保持同步重建。
- JSON 导入同样执行 `filter.title` 与 `filter.excerpt`（此前只执行 `filter.content`），与后台保存路径一致。
- 版本号 0.1.4；`SCHEMA_VERSION` 1 → 2（`RENDERER_VERSION` 不变，渲染逻辑无变化）。
- 文档：`docs/plugin-dev.md` 写清写路径执行时机、自动重放与 `title_raw` 语义；README 限制说明与 `UPGRADE.md` 补充 schema v2 自动迁移。

### Fixed

- 启用 / 修改内容过滤插件后已有文章不生效、必须手工重新保存的问题。
- 标题过滤器在反复保存文章时被二次过滤叠加的问题（现在以 `title_raw` 为输入）。

### 部署实机验证与修复（Windows 11 + WSL2 Ubuntu 24.04 + Docker 29.1.3）

- `docker-compose.yml`：`web.tmpfs` 改短语法 `/var/cache/nginx:size=64m`（Compose v2 不接受长语法对象，此前 `docker compose up` 直接报错）。
- `deploy/docker-entrypoint.sh`：`CMD ["serve"]` 使入口参数重复，容器内执行成 `zimeblog serve serve` 后崩溃重启；现在透传非 `serve` 子命令并去掉二进制名前缀（`docker compose run --rm app backup` 也正确）。
- `deploy/nginx-main.conf` 与站点模板：`map` 正则含分号必须加引号（否则 `invalid number of the map parameters`）；`location ~ "...{1,64}..."` 必须加引号（否则 `pcre2_compile() failed`）。
- `location /` 的守卫：`rewrite` 替换串不支持命名 location，改为 `error_page 418 = @zime` + `return 418`（此前带 `__Host-sid` Cookie 或查询串的请求被 Nginx 直接 404）。
- 补齐 `brotli_types` / `gzip_types` 白名单：此前只压 `text/html`，CSS/JS/JSON/SVG 全部明文返回。
- `deploy/nginx-https.conf.tmpl`：子块写 `add_header` 会屏蔽 server 级 HSTS/Alt-Svc，7 个静态资源 location 各补 `Alt-Svc`。
- `deploy/Caddyfile`：补 `/assets/admin.css` 与 `/assets/admin.js`（此前 404）。
- `deploy/setup.sh`：修正 `/etc/os-release` 的 `VERSION` 覆盖脚本版本号（横幅曾显示「ZimeBlog 24.04.3 LTS」）；simple 档检查 URL 改 https（Caddy 对 `localhost` 强制 HTTPS，http 返回 308）；冒烟模式补 `curl -k`；`SCHEME` 判定；CSP 断言改打到回源页（Tier 0 首页由 Nginx 直出、本就没有 CSP）；`certbot/www` 由 700 改 755（ACME HTTP-01 挑战文件由容器内非 root 的 nginx 用户读取，700 返回 403）。
- 裸机 `etc/nginx.conf.example`：补 `/assets/admin.css` / `/assets/admin.js` 精确 location；禁止 `/assets/weak-passwords.txt` 与 `/assets/migrations/` 下载（Docker 两档模板与 `deploy/Caddyfile` 同步）。
- 裸机权限：数据目录 `0750 zimeblog:zimeblog`，`install.sh` 把 Nginx 运行用户加入 `zimeblog` 组（否则 `/media/` 403、Tier 0 静态页静默不命中）；`etc/zimeblog.service` 加 `UMask=0027`，`install.sh` 把既有文件收敛为 0640（数据库不再 world-readable）。
- `deploy/setup.sh` 预检补 8787 占用检查：宿主机装了裸机版时 app 容器用 host 网络会端口冲突反复重启，现在直接报出原因并提示 `sudo systemctl stop zimeblog`。
- simple 档 `PUBLIC_URL` 固定 `https://`（Caddy 始终自动 HTTPS）；localhost/私有网段用内置 CA 时给自检 `curl` 加 `-k`，避免部署成功却因证书链校验报「90s 内未就绪」；步骤标题与收尾横幅按档位显示「nginx（仅 HTTP，未申请证书）」/「simple（Caddy 自动 HTTPS）」。
- 文档：`Dockerfile.web` 头注与 README「已知限制」第 4 条改为实机验证结论，并如实列出未验证项（真实 ACME 签发、HTTP/3 端到端）。

## [0.1.3] - 2026-12-16

主题与插件接口补齐：第三方插件可用任意语言写进程插件并真正运行；模板上下文补齐 WordPress / Typecho 常用字段；新增开发文档与示例。

### Added

- **第三方插件「外部进程运行时」**：`plugin.toml` 新增 `runtime`（留空自动判定 / `process` / 保留值 `wasm`）与 `timeout_ms`（100–5000，默认 2000）。`entry` 支持 `.py`（python/python3）、`.js`（node）、`.php`（php）、`.sh`（sh/bash）、`.ps1`（powershell/pwsh）与可执行文件；宿主每次钩子调用启动一次子进程，按 JSON 协议收发（详见 `docs/plugin-dev.md` 与 `crates/plugin/src/process.rs`）。不可执行时在后台显示原因（缺解释器、入口缺失、`.wasm` 未启用等）。
- 插件管理路由：`POST /admin/plugins/upload`（zip，上传后重建列表并默认不启用）、`POST /admin/plugins/{id}/delete`、`/admin/ext/{id}/{path}`（`admin.page` 扩展页，返回 `{status, content-type, body}` 或直接 HTML）。
- 插件清单 `[[settings]]` 的默认值与已保存值正确回显；后台插件卡片显示运行时（原生 / 进程）与不可执行原因。
- `HostApi::settings_all`（设置全量下发）。
- `action.cron.daily` 每日钩子接通：后台任务按站点时区在 03:00 后首次触发，`options.cron.last_daily` 去重。
- 模板上下文兼容：列表卡片与文章对象增加 `ID` / `cid` / `post_title` / `post_name` / `permalink` / `post_date` / `post_excerpt` / `comment_count` / `commentsNum` / `categories` / `tags` / `content`；`site` 增加 `title` / `tagline` / `home_url` / `language` / `charset` / `rss_items`；新增 `widgets`（recent_posts / categories / tags）、`user`、`page.canonical` / `page.description` 与条件标签 `page.is_home` / `is_post` / `is_page` / `is_category` / `is_tag` / `is_search` / `is_archive` / `is_404`。
- 开发文档：`docs/theme-dev.md`（主题开发与 WordPress / Typecho 主题移植对照）、`docs/plugin-dev.md`（进程协议、钩子表、插件移植对照）。
- 示例：`examples/theme-mini/`（最小可用主题）、`examples/plugin-demo/`（Python 示例插件：外链新窗口 + 访问计数 + 后台扩展页）。
- `scripts/pack.sh --source` 源码包纳入 `docs/` 与 `examples/`。

### Changed

- 钩子入参与返回值统一为 JSON 协议（由 `plugin::filter_field` 提取字段并兼容裸字符串）：`filter.content` `{post_id, html}`、`filter.title` `{post_id, title}`、`filter.excerpt` `{post_id, excerpt}`、`filter.comment_text` `{post_id, comment_id, text}`、`filter.head` `{page_type, url}`、`filter.footer` `{}`、`filter.feed` `{xml}`、`admin.page` `{method, path, query, body, user_id}`；`action.*` 载荷补齐 `id` / `post_id` / `categories` / `tags` / `created_at` 等字段。
- `filter.head` / `filter.footer` / `filter.feed` 首次接通执行；默认主题 `partials/head.html` 与 `partials/footer.html` 输出 `plugin_head` / `plugin_footer`；`action.post.view` 改为 post-info JSON。
- `lifecycle.activate` / `lifecycle.deactivate` 载荷统一为 `{"plugin_id": id}`，且 `deactivate` 改为在停用前触发；`action.theme.activated` 载荷 `{"slug": slug}`。
- 子主题校验改为目录链：父主题必须已安装且 `api = 1`、只允许一层继承；zip 导入子主题可只含差异文件；模板查找按「子主题目录 → 父主题目录」合并。
- 主题在线编辑备份目录加随机后缀，避免同秒冲突。
- 版本号更新为 0.1.3（`Cargo.toml` / `Cargo.lock` / 部署脚本与配置示例 / README / 测试断言）。

### Fixed

- 插件 zip 上传成功后未重载插件列表，导致新插件在后台列表不可见、无法启用。
- 后台插件设置页只显示默认值、不显示已保存的配置。
- 停用 / 删除插件时 `lifecycle.deactivate` 因插件已停用而不会执行。

## [0.1.2] - 2026-12-16

纸墨主题定版、性能口径实测达标、后台按 v2 样张重构。

### Added

- `repo::content_status_counts`：后台文章/页面列表按状态计数（一条 `GROUP BY` 查询）。

### Changed

- **纸墨为唯一内置主题**：`share/themes/default/` 对齐《设计方案 v12》§27；关键 CSS 内联、异步 CSS、三态明暗（自动/亮/暗，存 `zime.theme`）、宋体标题、朱砂印章、`680px` 版心、移动端 `--t-3xl` 站名降档。
- **性能优化与预算固化**：
  - 关键 CSS `critical.css` 4,064 字节（≤4096）内联 `<style nonce>`；异步 CSS `paper.css` 13,696B（gzip 3,998B / br 4,141B）以 `media="print" onload="this.media='all'"` 加载并附 `<noscript>` 回退；文章/独立页另阻塞 `post.css` 12,307B（gzip 3,438B / br 3,431B）；两文件 gzip 合计 7,436B（≤12KB）。
  - 默认 JS 为 0：`theme.js` gzip 394B（≤400B）、`post.js` gzip 871B（≤1KB），合计 1,265B（≤4KB）。
  - 自托管 woff2 仅两支，合计 41,796B（≤60KB），仅 preload Fraunces；`content-visibility` 跳过首屏外区块；Speculation Rules 预取（`eagerness: moderate`，排除 `/admin/*`、`/comment/*`、`/search*`、`/feed/*`）。
  - CSP：`style-src 'self' 'nonce-…'`、`script-src` 含 `'unsafe-hashes'` 放行 `onload`，不含 `'unsafe-inline'`。
  - 实测（4G 节流 + 冷缓存）：LCP 372–608ms、CLS 0、无横向溢出、控制台 0 报错。
- **后台按 `output/ui-samples/v2` 样张重构**：
  - 壳层：`aside.side`（216px，纸墨品牌 + 分组导航「内容 / 外观 / 系统」+ 分隔线与个人资料，当前项 `aria-current="page"`）→ `.admin-main`（56px 顶栏：页面标题、＋ 新建文章、三态主题切换按钮、账户菜单）+ `.content#main`；窄屏（≤899px）侧栏转为顶部横向滚动导航。
  - 仪表盘：`.dash` 两栏 —— 7 项统计（`.stats` / `.stat`，待审数高亮）、近 7 天已通过评论趋势柱状图（站点时区，柱高由 nonce 样式下发，不用内联 `style`）、待审评论通知条、最近审计表；右栏系统信息 `dl.sysinfo` 与快捷操作。
  - 列表页：`.toolbar`（状态页签含计数 + 搜索）、`.table-wrap > .table`（标题 + 永久链接、状态徽标 `.badge`、评论数、时间、行内操作）、新版分页（左「第 x / y 页」，右页码窗 + 省略号 + 上/下一页）。
  - `share/admin-assets/admin.css` 重写为 v2 token（`--paper/--surface/--ink/--rule/--accent` 等，`light-dark()` 双色 + `[data-theme]` 覆盖），同时保留其它后台页面在用的旧类（`.card/btn/tag/form/editor-*/media-*/theme-card` 等）；`admin.js` 增加三态主题切换（`zime.theme`）与账户菜单外点/Esc 关闭。
- `scripts/e2e.sh` 补纸墨性能预算断言（22 项），全套 58 项通过；`cargo test --workspace` 31 项通过。

## [0.1.1] - 2026-12-16

首个可部署版本。按《ZimeBlog 设计方案 v11》实现全部代码、镜像定义、一键脚本与发布包。

### Added

- **Rust 工作区 7 个 crate**：`core`（配置/数据库/迁移/仓储/模型/版本）、`render`（Markdown 管线：pulldown-cmark + syntect + ammonia + 标题锚点 + TOC + 摘要 + 懒加载）、`theme`（主题发现/校验/热加载/设置/备份）、`plugin`（清单校验/三类钩子/3 个内置原生插件）、`plugin-sdk`、`web`（Axum 0.8 路由、moka 字节计权缓存、Tier 0 静态落盘、安全头、公开页、后台 15 模块）、`cli`（`zimeblog` 单二进制）。
- **Tier 0 静态页默认开**：发布时写 `static/<路径>/index.html` 与 `.html.br`（q=11），首页/文章/页面/归档/分类/标签/分页均落盘；`Nginx` 侧 `internal` + 三条 `if` 守卫（`$zime_has_sid` / `$is_args` / `-f static$uri/index.html`）。
- **缓存与压缩**：moka 按 `raw + br` 字节计权（默认 64MB）、单条 >256KB 不缓存、`ETag`（响应体 sha256 前 16 字节 hex）与 `If-None-Match` → 304、`Vary: Accept-Encoding`、`Accept-Encoding: br` 返回预压缩体。
- **后台**：仪表盘、文章（CodeMirror 风格编辑器 + 实时预览 + 本地草稿恢复 + 图片上传）、评论、媒体、分类/标签、主题（上传 zip 校验 + 设置项）、插件、用户、设置、备份、导入导出、审计、个人、2FA（TOTP + 恢复码）。
- **CLI**：`install`（交互/`--non-interactive`）、`migrate`、`serve`、`health`、`backup`、`user add|passwd|list`、`theme list|check|activate`、`plugin list|enable|disable`、`seed`（压测造数）。
- **默认主题「纸墨」** `share/themes/default`：暖纸色系、亮/暗两套变量（`light-dark()` + `color-scheme`）；关键首屏 CSS 内联 `critical.css`（4,064 字节 ≤4KB）、异步 `paper.css`（br 4,141B）、文章/独立页阻塞 `post.css`（br 3,431B），`content-visibility` 跳过首屏外评论区与页脚；`theme.js`（gzip 394B，三态明暗）与 `post.js`（gzip 871B，代码复制 + 回复）全部 `defer`；自托管 `assets/fonts/{fraunces-latin-wght,jetbrains-mono-latin-400}.woff2`（合计 41,796B ≤60KB，`font-display: swap` + 回落度量覆盖，仅 preload Fraunces）；CSP nonce、Speculation Rules（预渲染排除 `/admin/*`、`/comment/*`、`/search*`、`/feed/*`）、评论表单无状态 CSRF、RSS/Atom/sitemap/robots 模板。
- **后台资源** `share/admin-assets/{admin.css,admin.js}`：零依赖脚本（确认弹窗、复制、预览防抖、草稿、工具栏、Tab、Ctrl+S、脏检查）。
- **插件**：`read-count`、`comment-notify`、`code-copy`（含 `assets/`）；`wit/zimeblog-plugin.wit`（`package zimeblog:plugin@1.0.0`）。
- **部署**：`Dockerfile`、`Dockerfile.web`（Nginx 1.28.0 + ngx_brotli 动态模块）、`docker-compose.yml`（app / web / certbot / caddy 四服务，host 网络，`init: true`，`stop_grace_period: 15s`，`mem_limit: 512m`）、`deploy/setup.sh`（8 步一键部署，退出码 0/1/2/3）、`deploy/docker-entrypoint.sh`、`deploy/nginx-main.conf`、`deploy/nginx.conf.tmpl`、`deploy/nginx-https.conf.tmpl`、`deploy/Caddyfile`、`deploy/.env.example`。
- **包与运维**：`scripts/pack.sh`、`scripts/e2e.sh`、`scripts/bench-seed.sh`、`scripts/bench-run.sh`、`install.sh`、`uninstall.sh`、`etc/{config.example.toml,zimeblog.service,nginx.conf.example}`。
- **测试**：29 个单元测试 + `crates/web/tests/router_smoke.rs` 路由集成测试（healthz / ETag / 304 / br / 安全头 / Tier 0 落盘 / 登录页 CSRF）；`scripts/e2e.sh` 端到端 58 项（补纸墨性能预算：关键 CSS ≤4KB、异步 CSS gzip ≤12KB、JS gzip 上限、字体 ≤60KB、资源 br/Vary/304/缓存）。

### Changed

- 相对设计稿的落地修正：
  - **公开页评论 CSRF 无状态化**：`make_csrf_stateless(secret, now_ts)`（`{ts_hex}.{hmac(secret,"csrf:pub:{ts_hex}")}`，TTL 7 天，`post.js` 刷新 `_ts`），后台仍用 Cookie 绑定令牌。
  - **后台 `Actx::form()` 支持 `multipart/form-data`**：否则主题上传 / 媒体上传 / 导入 JSON 等表单在统一 CSRF 校验处会被误判为空表单。
  - **`zimeblog install` 非交互语义**：`--non-interactive` 下有默认值的字段直接取默认值，不读 stdin；无默认值才报错。
  - **`zimeblog install` 属主修复**：unix 下把配置、数据库、数据目录 chown 给 `zimeblog` 用户（若存在）。
  - **依赖版本**：`Cargo.toml` 中 ammonia 4、zip 2、brotli 8 等为离线解析结果，与设计稿列举版本号不同，以 `Cargo.lock` 为准。

### Fixed

- 正常 200 响应缺少 `ETag` 头（仅 304 分支带 `ETag`）；现在所有缓存响应都带 `ETag` + `Vary: Accept-Encoding`。
- `Actx::form()` 对 multipart 表单解析为空导致后台上传类操作误报 403。
- 登录表单与后台表单的字段名统一（`username` / `password`、`csrf_token`）。
- `server.set_cookie` 统一 `Path=/; Secure; SameSite=Lax; HttpOnly`（`__Host-` 前缀要求）。

### Security

- 全站安全头：`Content-Security-Policy`（带 nonce）、`Strict-Transport-Security`、`X-Content-Type-Options: nosniff`、`Referrer-Policy`、`Permissions-Policy`、`Cross-Origin-Opener-Policy`、`Cross-Origin-Resource-Policy`；`/healthz` 与后台响应 `Cache-Control: no-store`。
- 登录失败计数与锁定（15 分钟 5 次）、IP 级限速、Argon2id 口令、`__Host-` Cookie、后台 CSRF、2FA TOTP + 一次性恢复码。
- Nginx 限流三区：`zime_search` 30r/m burst 10 nodelay、`zime_login` 10r/m burst 5、`zime_comment` 12r/m burst 6，`limit_req_status 429`。
- 上传文件扩展名 + 魔数嗅探、ZIP 解压路径穿越防护（`extract_zip_safe`）。

### Known limitations（0.1.1 如实声明）

- 媒体模块未链接 libvips：使用 `image` crate，**不产出 AVIF**（返回明确错误文案）；`Dockerfile` 仍安装 `libvips42` 但未链接。
- 未链接 wasmtime：WASM 插件标记为「不可执行」，仅 3 个内置原生插件可运行。
- `Dockerfile` / `Dockerfile.web` / `docker-compose.yml` / `deploy/setup.sh` / nginx 与 Caddy 配置：**编写完成但未经实机构建与运行验证**（开发机无 Docker、无 shellcheck）。
- `Dockerfile.web` 中 `NGX_BROTLI_COMMIT` 与基础镜像标签 `nginx:1.28.0-bookworm` 未经联网核实（nginx 源码 tar.gz 的 sha256 已核对）。
- 发布档 `panic = "abort"`：panic 即退出，依赖进程管理器拉起。

[0.1.2]: https://example.invalid/zimeblog/releases/tag/v0.1.2
[0.1.1]: https://example.invalid/zimeblog/releases/tag/v0.1.1
