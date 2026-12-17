# 更新日志

本文件格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [0.6.4] - 2026-12-17

性能与稳定性修复：针对极限压力测试暴露的问题逐项收敛，数据 schema 3、主题接口 1、插件接口 1 均不变。

### Fixed

- **保存含 `&` 的中文文章导致进程崩溃**：`unescape_html` 的 12 字节窗口末端可能落在多字节字符中间并触发 panic；窗口末端现回退到字符边界，补齐回归单测。
- **评论写路径全站雪崩**：评论提交 / 审核 / 删除不再 `bump_epoch` 全站缓存、不再触发全站 126 页重建；改为只让该内容页的 moka 缓存键失效（评论版本号），受影响的静态页（文章页 + 可能展示评论数的首页 / 归档 / 年月 / 所属分类与标签第 1 页）入队攒 5 秒做局部增量重建，队列去重、防抖并由独立后台线程单飞执行。
- **并发静态页重建竞态**：原子写的临时文件名改为 `{文件}.tmp-{pid}-{序号}`（进程内自增），`rename` 失败时有限重试，消除并发写同目标时的撞名与 `os error 2/3` 警告。
- **搜索并发瓶颈**：搜索路由接入独立的 moka 短期结果缓存（30 秒 TTL、16MB 上限、同键单飞），响应启用 brotli 预压缩。
- **登录接口可被用来打满 CPU**：argon2 校验 / 哈希统一经并发信号量限流（新配置 `security.argon2_max_concurrency`，默认 2，拿不到许可直接提示「服务繁忙」）；同一用户名跨 IP 累计失败达 20 次同样临时锁定 15 分钟（单 IP 维度仍为 5 次）；已过期的登录失败记录定期清理。
- **访问日志拖慢高并发**：日志写入改为独立线程异步批量落盘（队列有界，满时丢弃不阻塞请求）；新增配置 `log.access`（默认 `true`）可关闭逐请求访问日志。
- **静态页产物逐秒抖动**：模板输出只转义 `< > & " '`，不再把 `/` 转成 `&#x2f;`；公开页 CSRF 无状态令牌、评论表单 `_ts` 与 CSP nonce（按天由 `secret_key` 派生，匿名渲染与静态落盘共用）均按天取整，使同一天内重复渲染逐字节一致，Etag 与 304 不再随缓存桶或重建抖动。
- 版本号 `0.6.4` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

### Added

- `etc/config.example.toml`：`[security] argon2_max_concurrency`、`[log] access`。

## [0.6.3] - 2026-12-17

永久链接可自定义：自由模板、日期式与 `.html` 后缀、单篇自定义链接。数据 schema 由 2 升到 3（新增 `contents.url_path` 列与部分唯一索引，旧库打开时自动迁移）；主题接口 1、插件接口 1 不变。

### Added

- **自由链接模板**：站点设置「文章永久链接规则」由固定三选一下拉改为可自由填写的文本输入（带预设候选），支持变量 `{slug}`、`{id}`、`{year}`、`{month}`、`{day}`、`{category}`（首个分类别名，无分类取 `uncategorized`，日期按站点时区）。模板须以 `/` 结尾（目录式，如 `/{year}/{month}/{slug}/`、`/{year}/{month}/{day}/{slug}/`）或 `.html` 结尾（文件式，如 `/{category}/{slug}.html`），至少含 `{slug}` 或 `{id}`，首段不得占用保留前缀（`admin`、`assets`、`media`、`static`、`category`、`tag`、`archives`、`page`、`search`、`feed`、`atom`、`comment`、`healthz`、`__404`、`well-known`、`sitemap.xml`、`robots.txt`）；旧内置模板 `/archives/{id}/`、`/archives/{id}/{slug}/` 仍合法。
- **单篇自定义链接**：每篇文章 / 页面编辑页新增「自定义链接」输入框（留空按模板自动生成），保存时校验格式（≤200 字符，仅 ASCII 字母数字与 `- _ . ~ /`，目录式自动补尾 `/`，文件式只允许 `.html` / `.htm`）并与其它内容的有效链接查重，冲突时提示占用者；编辑页同时显示「当前访问地址」与「文章链接规则」。
- **新路由形态**：`Route::ByPath` 统一承载日期式、`.html` 后缀、自定义与任意多段路径，由按 `content_epoch` 缓存的内存索引（`AppState::path_index`）解析为内容 id；旧单段地址 `/{slug}/` 若已不是规范链接，301 到新地址。
- **文件式静态落盘**：末段含 `.` 的链接写到 `static/<路径>` 文件本身（如 `/tech/hello.html` → `static/tech/hello.html`），压缩文件同名追加 `.br`；三处 Nginx 配置模板新增 `if (-f $document_root/static$uri) { rewrite ^ /static$uri last; }` 守卫，`brotli_static` 自动选 `.html.br`。
- **数据库迁移 `migrations/0003_url_path.sql`**（schema 3）：`contents` 增加 `url_path` 列（默认空串）与部分唯一索引 `uq_contents_url_path`。

### Changed

- 默认模板仍为 `/{slug}/`，升级后既有链接不变。
- 列表页、文章页、上 / 下一篇、评论回跳、Feed、Sitemap 与搜索结果的链接统一由模板引擎计算（分类取首个分类别名）；页面（page）固定 `/<别名>/`，不受文章模板影响。
- 有效链接或发布状态变化、删除已发布内容时轮换 `static/`（同全站级流程），旧链接的静态文件（含 `.br`）随之退休，不再被 Nginx 直出。
- 导入 JSON 支持 `url_path` 字段；导出天然包含该字段。
- 版本号 `0.6.3` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

## [0.6.2] - 2026-12-17

文档与安装说明修订，无新增功能；数据 schema 2、主题接口 1、插件接口 1 均不变。

### Changed

- `README.md` 按主流自托管项目结构重排：一句话定位 → 截图 → 快速开始（一键部署 / 已有 Docker 单容器 / 手动 Docker Compose / 裸机安装 / 卸载）→ 功能 → 设计主线 → 路径与配置 → 命令行 → 主题与插件开发 → 安全 → 当前限制 → 技术选型。
- 开篇给出具体组成清单：可执行文件 `pagella`、SQLite 数据库 `blog.db`、`share/` 资源目录，并注明每种运行形态下可执行文件的出处。
- 新增「已有 Docker：先用一个容器跑起来」单容器 `docker run` 命令；补全手动 Docker Compose 的完整步骤（`.env` 配置 → 一条命令起 app + web → 健康检查 → HTTPS 证书两步）。
- 修正手动 Docker Compose 说明中的两处错误：管理员初始密码变量为 `PAGELLA_INIT_ADMIN_PASS`（原写作 `ADMIN_PASS`，照做会用 `.env.example` 中的公开默认密码建站）；申请证书前需先启动 `web` 服务（80 端口已监听）。
- 版本号 `0.6.2` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

## [0.6.1] - 2026-12-17

首个公开发布版本：一个可执行文件 + 一个 SQLite 文件的自托管博客引擎。读路径三级缓存、写路径预计算，单机即可承载高吞吐访问。

### Added

- **读路径三级缓存**：
  - Tier 0 磁盘静态页（默认开启）：发布、改设置或切主题后，将公开页面渲染为 `static/<路径>/index.html`，并以 brotli q=11 预压缩一份 `.html.br`；Nginx 的 `brotli_static` / `gzip_static` 直接直出，请求不进入应用进程。
  - Tier 1 进程内缓存：moka 按 `raw + br` 真实字节计权（默认 64MB），强 ETag（响应体 SHA-256 前 16 字节十六进制）配合 `If-None-Match` 返回 304；静态资源（16MB）与 ≤8MB 媒体文件（64MB）分别缓存，命中后共享内存字节切片返回。
  - Tier 2 反代直出与保护：Nginx 1.28 + ngx_brotli 动态模块，HTTP/2 + HTTP/3，`limit_req` 三限流区（搜索 30r/m、登录 10r/m、评论 12r/m），HSTS、CSP、nosniff 等安全响应头。
  - Nginx `location /` 三条守卫：带 `__Host-sid` Cookie 回源、带查询串回源、静态页存在则内部重写直出。
- **写路径预计算**：发布、编辑、改设置、切主题或启停插件时，一次完成 Markdown 解析 → 代码语法高亮（syntect）→ HTML 白名单清洗（ammonia）→ 摘要与内容哈希 → 写入 SQLite（正文、HTML、摘要与 FTS5 全文索引同事务）→ 落盘静态页。插件写路径钩子（`filter.title` / `filter.content` / `filter.excerpt`）在保存时执行一次并把结果入库；插件启停或设置变化后按当前启用链重放内容并重建静态页，无需逐篇重存。
- **内容与互动**：Markdown 写作、草稿 / 定时 / 公开 / 私密、置顶、标签与分类；RSS、Atom、sitemap、robots.txt；评论审核、回复、嵌套、反垃圾与通知；媒体上传、缩略图与 WebP 输出；FTS5 trigram 中文站内搜索。
- **后台 15 个模块**：仪表盘、文章、评论、媒体、分类标签、主题、插件、用户、设置、备份、导入导出、审计、个人设置、两步验证（TOTP + 恢复码）等；服务端渲染 HTML + 原生 CSS / JavaScript，无构建链、无前端框架。
- **默认主题「纸墨」**：纸墨风格双栏布局，深浅色自适应、移动端适配；关键 CSS 内联、其余样式异步加载；自托管 Fraunces 与 JetBrains Mono 字体（woff2 子集合计 28,948B），全站零外部请求。
- **插件**：内置原生插件 `read-count`、`comment-notify`、`code-copy`；第三方插件支持外部进程运行时（Python / Node.js / PHP / Shell / 任意可执行文件，JSON over stdin/stdout，默认 2000ms 超时、连续失败熔断）；WASM 插件接口（`wit/pagella-plugin.wit`）预留。
- **单二进制 CLI**：`install`、`migrate`、`serve`、`health`、`backup`（`VACUUM INTO` 一致性快照）、`user`、`theme`、`plugin`、`cache rebuild|flush`、`seed`。
- **一键部署**：
  - `deploy/get.sh` 在线安装脚本：`curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash`，不带参数即可运行；下载并校验发布包后会在终端逐项询问域名、证书邮箱、站点名、管理员账号密码与时区（回车取默认值），也可用 `--domain` / `--email` / `--yes` 等参数预填或无人值守。
  - `deploy/setup.sh` 8 步部署：预检 → 安装 Docker → 生成 `.env` → 拉取镜像 → 启动应用并等待健康检查 → 启动反代并申请证书 → 安全加固与定时任务（每日备份、证书续期）→ 输出访问地址与初始管理员密码；支持 `--profile nginx|simple`、`--http-only`、`--acme-staging`、`--mirror cn`、`--reconfigure`。
  - 手动 Docker Compose 与裸机 `install.sh` + systemd 两种备选方式；`sudo bash uninstall.sh` 卸载（默认保留数据）。
- **Docker 镜像**：`izyw/pagella:0.6.1`（多阶段构建，非 root 运行）与 `izyw/pagella-web:0.6.1`（Nginx 1.28.0 + 源码编译 ngx_brotli，固定版本与校验和）。

### Changed

- 项目、二进制、crate、环境变量前缀（`PAGELLA__*`、`PAGELLA_CONFIG`、`PAGELLA_SHARE_DIR`）、默认路径（`/etc/pagella`、`/var/lib/pagella`、`/opt/pagella/share`）、systemd 单元与镜像命名统一为 Pagella；Compose 卷名 `pagella_data` / `pagella_config`，Nginx `upstream pagella` 与 `pagella_*` 限流区。
- 许可证变更为 **GPL-3.0-only**（GNU GPL v3 官方全文见 `LICENSE`，`Cargo.toml` 与镜像 label 同步）。
- 出包脚本 `scripts/docker-build.sh` 在构建并断言两镜像后自动 `docker tag` + `docker push`；`scripts/pack.sh` 支持 `--no-docker`、`--no-push`、`--source`。
- 版本号 `0.6.1`；Compose 默认镜像标签、Dockerfile 构建参数、文档与测试断言同步更新。

### Security

- Argon2id 口令哈希与弱口令表校验；会话 Cookie 统一 `__Host-sid`（Secure + Path=/ + HttpOnly + SameSite=Lax）；后台 CSRF 校验；登录失败限速与锁定；2FA（TOTP + 恢复码）。
- 整站 CSP（带 nonce）、HSTS、`X-Content-Type-Options: nosniff`、Referrer-Policy、Permissions-Policy；用户 HTML 经白名单清洗后输出。
- 容器非 root、丢弃全部 capabilities、`no-new-privileges`、内存上限 512MB；上传文件类型与魔数校验、ZIP 解压路径穿越防护。
