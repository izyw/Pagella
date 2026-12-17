# 更新日志

本文件格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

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
