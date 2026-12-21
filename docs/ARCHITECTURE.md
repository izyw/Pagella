# 架构总览（ARCHITECTURE）

本文件给想在 Pagella 上做开发或排查问题的人一张地图：代码在哪、一次请求怎么走、数据怎么存、主题/插件怎么被装载、怎么构建发布。更细的接口说明见 `docs/theme-dev.md`、`docs/plugin-dev.md`、`docs/api-dev.md`。

## 设计原则

- **单二进制、单进程**：一个 `pagella` 可执行文件同时是 CLI、HTTP 服务、后台与内置资源仓库；默认主题、后台皮肤、内置插件在编译期内嵌，首次启动释放到 `resources/`。
- **只依赖 SQLite**：内容、会话、选项、RUM 采样都在 `var/blog.db`（WAL 模式，FTS5 trigram 全文搜索）；没有 Redis/MQ/外部搜索。
- **服务端渲染、零前端构建**：页面由 MiniJinja 主题模板在服务端拼好；主题的 CSS/JS 手写并压缩为 `.min.*` 产出，无 Node 构建链。
- **性能靠缓存分层**：静态页直出（Tier 0）→ 进程内 HTML 缓存 + Brotli 预压缩（Tier 1）→ 动态渲染；主题侧再加 PJAX 预取换页。
- **扩展靠沙箱与进程边界**：主题只用白名单数据函数（`theme_op`）；第三方插件以独立进程运行，宿主只经 JSON 行协议 / 回调与它交互（进程插件无沙箱，见 `docs/plugin-dev.md`「安全模型与权限边界」）。

## 工作区（7 个 crate）

| crate | 职责 | 主要文件 |
| --- | --- | --- |
| `core` | 配置加载（`config.rs`，默认值 + `config.toml` + `PAGELLA__SECTION__KEY` 环境变量）、SQLite 连接/迁移/备份（`db.rs`）、数据访问（`repo.rs`）、版本与 schema 常量（`version.rs`）、工具（`util.rs`）、SMTP 发信（`mail.rs`，经系统 `curl`） | `crates/core/src/` |
| `render` | Markdown → HTML 管线：pulldown-cmark 渲染、ammonia 白名单清洗、syntect 代码高亮、短代码展开、渲染钩子（`markup/render-*.html`）、TOC 与图片属性后处理 | `crates/render/src/{lib,ext}.rs` |
| `theme` | 主题引擎：`ThemeManifest`/`ThemeManifest::parse`、`ThemeEngine`（清单、`dirs_for` 父主题链缓存、`merged_settings` 设置合并、`validate_for_activation`、`discover`）、`ThemeRuntime`（MiniJinja 环境 + 白名单数据函数 + 安全渲染）、`resolve_theme_asset` | `crates/theme/src/lib.rs` |
| `plugin` / `plugin-sdk` | 插件清单、进程协议（逐行 JSON，`stream` 常驻模式）、宿主回调（kv/http_get/http_post）、能力声明、内置插件（`comment_guard`、`httpc` 等）、SDK | `crates/plugin/src/`、`crates/plugin-sdk/src/` |
| `web` | HTTP 层（axum）：公开路由与静态资源（`public.rs`）、页面路由与上下文构建（`render_public.rs`）、静态页生成（`static_pages.rs`）、进程缓存（`cache.rs`）、内嵌资源（`builtin.rs`）、JSON API（`api.rs` / `api_admin.rs` / `api_ext.rs`）、后台（`admin/`）、内容写入管线（`content_write.rs`）、媒体（`media.rs`）、导入（`import.rs`）、WebAuthn（`webauthn.rs`）、评论通知（`notify.rs`）、模板数据函数桥（`site_ext.rs`） | `crates/web/src/` |
| `cli` | 子命令入口：`install` / `migrate` / `serve` / `config` / `check-links` / `post` / `backup` / `cache` / `seed` / `user` / `theme` / `plugin` / `token` / `import` / `health` / `version` | `crates/cli/src/main.rs` |

## 一次页面请求的路径

1. **入口**（`public.rs`）：按路径分支——`/assets/...`（内嵌后台资源 `builtin::admin_asset`、媒体、主题资源）、`/media/...`（媒体，含签名派生图）、`/api/v1/...`（JSON API）、`/admin/...`（后台）、其余交给页面路由。
2. **静态页与缓存**：公开页面优先命中磁盘静态页（`var/static`，由发布/重建流程生成）或进程内 HTML 缓存（`cache.rs`，moka；键含 content_epoch）；命中则直接返回缓存的 HTML / 预压缩 Brotli 字节。
3. **动态渲染**（`render_public.rs`）：把 URL 解析成 `Route`（首页/文章/页面/分类/标签/作者/归档/搜索/404 …）→ 取数据（`repo`）→ 构造基础上下文（`site`/`page`/`widgets`/菜单等）→ `ThemeRuntime::render(模板, ctx)`。模板名选择：`content.template` → `post-<类型>.html` → `post-<首分类>.html` → `single_<类型>.html` → `post.html` / `page.html`；列表统一 `index.html`；`/tags/` 需要主题提供可选模板 `tags.html`，否则 404。
4. **响应**：渲染结果封装为 `CachedResponse`（`Cache-Control` 由 `[cache] page_max_age_secs` 决定，默认 `public, max-age=60, stale-while-revalidate=600`；`0` 为 `no-cache`；开启 `static_br` 时同时缓存 Brotli 版本），带 CSP nonce 等安全头返回。搜索词统计、RUM 采样都发生在这一层。

**写路径**（后台保存、评论提交、主题/设置变更、插件启停）：写库 → `content_epoch` 递增 → 触发静态页重建（全站轮换或按依赖表的增量重建，`static_pages.rs`）→ 主题/插件/站点选项在内存中重建（`reload_theme` / `SiteOptions` 重建）。

## 数据层

- **迁移**：`migrations/NNNN_*.sql`，启动时 `db.migrate()` 按 `user_version` 逐版执行，文件末尾写 `PRAGMA user_version = N;`；代码支持的版本在 `crates/core/src/version.rs` 的 `SCHEMA_VERSION`（高于代码的库拒绝启动）。迁移前自动留底 `var/backups/pre-migrate-*.db`。
- **备份**：`pagella backup` / 后台「立即备份」用 `VACUUM INTO` 写一致副本到 `var/backups/blog-*.db`；`--keep N` 按修改时间轮转（`core::util::prune_backups`，`pre-migrate-*`/`pre-restore-*` 手工留底不动）。
- **搜索**：SQLite FTS5（trigram 分词，对中文友好，`bm25` 排序）。
- **数据目录**（`/opt/pagella` 默认）：`var/blog.db`、`var/static/`（静态页）、`var/media/`、`var/cache/`、`var/backups/`；`resources/`（`themes/`、`plugins/`）；`config/config.toml`。

## 主题系统要点

- 清单 `theme.toml`：`slug`（必须等于目录名）、`api = 1`、`version`、可选 `parent`（**只允许一层**，子主题只放差异文件）；`[[settings]]` 支持 `text/textarea/color/select/bool/number/url/image/order` 九种控件（`order` 是勾选 + 拖拽排序列表，值为逗号分隔顺序串）。
- 必需模板 11 个 + 可选 `tags.html`；模板上下文、过滤器与白名单数据函数（`query_posts`/`get_post`/`query_terms`/`settings`/`image()`/`theme_asset`/`widget_area`/`menu`/…）见 `docs/theme-dev.md`。
- 子主题继承：**模板/资源沿目录链「自身 → 父主题」查找**（`ThemeEngine::dirs_for` 缓存父主题名；`asset_path` 用于 `/assets/themes/<slug>/<file>`）；**设置沿目录链合并**（`merged_settings`：先父后子，同名 `key` 子覆盖父、保留父位置）；后台设置页、保存 handler、设置 API、`build_runtime` 默认值统一走合并结果。
- 性能：两内置主题带 PJAX 预取换页、`theme_asset` 内容哈希 `?v=`、CSS 关键样式内联等（详见 `themes/paper2`、`themes/default`）。

## 插件系统要点

- `runtime = "process"`：宿主按 `entry` 启动外部进程，逐行 JSON 调钩子（`filter.*` / `action.*` / `admin.page` 等）；`stream = true` 为常驻工作进程并支持宿主回调（`kv`/`http_get`/`http_post`，可配 `[plugin] http_allow`）。
- 边界：环境变量白名单透传、`timeout_ms`、stdout 单行 ≤ 2 MB、`capabilities` 声明；**无沙箱**（与宿主同权限，见 `docs/plugin-dev.md`「安全模型与权限边界」）。

## 内嵌资源与后台资源

- `builtin.rs`：`include_bytes!` 内嵌后台皮肤与脚本的压缩产物 `assets/admin.min.css`、`assets/admin.min.js`（源文件 `admin.css`/`admin.js` 保留，改完重压生成 `.min` 即可，页面 URL 不变）；`OUT_DIR/builtin_usr.rs` 由构建脚本生成，列出默认主题与内置插件文件，启动时 `ensure_builtin_usr` 释放并按 `.builtin.sha256` 判断用户是否改过（改过保留用户版本）。
- 公开主题资源：`/assets/themes/<slug>/<file>` → `ThemeEngine::asset_path`（缓存父链）。

## 安全基线（摘要）

会话与 CSRF、四种角色（admin/editor/author/guest）、TOTP + WebAuthn 两步、RustCrypto Argon2 口令哈希、上传校验与媒体派生图签名、CSP（每响应 nonce）、HSTS、`X-Content-Type-Options`、`Referrer-Policy`、`Permissions-Policy`、COOP/CORP；漏洞报告流程见 `SECURITY.md`。

## 构建、测试与发布

- `cargo build --release --bin pagella`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`bash scripts/e2e.sh`（真实进程 + curl 冒烟，360 项断言）。
- CI：`.github/workflows/ci.yml`（push main / PR 跑 clippy、单测、release 构建、e2e）；`.github/workflows/release.yml`（推 `v*` tag 或手动触发：测试 → 构建 x86_64 产物 → `pack.sh` 打二进制/源码包 → 生成 Release notes → 创建/更新 GitHub Release；配置 Docker Hub secrets 时构建推镜像）。
- 发版工具：`scripts/release.sh`（一处输版本号：同步 `Cargo.toml`/`Cargo.lock`/`README.md`/`deploy/docker/dockerhub-pagella.md`、检查 `CHANGELOG.md` 段、打 tag；x86_64 主机本地构建，非 x86_64 自动用 `rust:1-bookworm` 容器交叉编译；`pack.sh` 打包；`--notes <版本>` 生成 `dist/RELEASE_NOTES-v<版本>.md`；`--docker` / `--gh-release` 可选；`--ci` 全自动发版——本地只 bump + commit + tag 并 `git push main vX`，其余交给 `release.yml`：测试 → 构建 → 打包 → GitHub Release → GHCR 镜像，配了 Docker Hub secrets 时同时推 Docker Hub）。
- `scripts/pack.sh`：产出 `pagella-<版本>-linux-x86_64.tar.{xz,gz}` 与 `pagella-<版本>-src.tar.{xz,gz}` + `SHA256SUMS`。

## 文档地图

`README.md`（安装/配置/CLI/升级）、`README.en.md`（English overview）、`docs/theme-dev.md`、`docs/plugin-dev.md`、`docs/api-dev.md`、`UPGRADE.md`、`CHANGELOG.md`、`CONTRIBUTING.md`、`SECURITY.md`、本文件。
