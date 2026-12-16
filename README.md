# Pagella

## 介绍

Pagella 是一个面向自托管场景的博客引擎：**一个可执行文件 + 一个 SQLite 文件**，即可运行完整的个人站点。

性能是 Pagella 的核心设计目标。512MB 内存的入门 VPS 可以流畅运行；在持续高并发与突发流量下，单机同样能够保持稳定的吞吐与低延迟。匿名读者访问的页面由反向代理直接返回预压缩的静态文件，请求无需进入应用进程；进入进程的请求则由字节计权的内存缓存与预计算管线承接。系统不依赖 PHP-FPM、Redis 或模板热编译，运行时只需一个进程与一个数据库文件。

在性能之外，Pagella 也提供完整的博客能力：Markdown 写作与发布、评论互动、媒体管理、主题切换、插件扩展，以及 15 个模块的网页后台，全部由同一个二进制提供。

- 源码仓库：<https://github.com/izyw/pagella>
- 容器镜像：`izyw/pagella`（应用）、`izyw/pagella-web`（Nginx + brotli 反向代理），发布于 Docker Hub
- 当前版本：`0.6.1`（数据库 schema 2，主题接口 1，插件接口 1）
- 许可：GPL-3.0-only，见 [版权声明](#版权声明)

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

### 一键安装

服务器具备 root 权限与解析到本机的域名即可。支持 Debian / Ubuntu x86_64（推荐 Ubuntu 24.04）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

直接复制运行，无需修改命令或预先传参。脚本下载并校验发布包后，会在终端逐项询问：

1. 站点域名（如 `blog.example.com`）
2. ACME 证书邮箱（用于申请 Let's Encrypt 证书）
3. 站点名称（默认「我的博客」）
4. 管理员用户名（默认 `admin`）与密码（直接回车自动生成 24 位随机密码）
5. 站点时区（默认 `Asia/Shanghai`）

除域名与邮箱外，其余各项可直接回车采用方括号内的默认值。随后脚本自动完成：下载最新发布包并校验 SHA256 → 解压到 `/opt/pagella-docker` → 安装 Docker → 拉取 `izyw/pagella:0.6.1` 与 `izyw/pagella-web:0.6.1` 镜像 → 启动应用并等待健康检查通过 → 启动 Nginx 反向代理并申请 Let's Encrypt 证书 → 配置安全加固、每日备份与证书续期定时任务 → 输出访问地址与初始管理员密码。

脚本支持重复执行：任一步骤失败时已生成的数据都会保留，重新运行即可继续。

**可选参数**（需要预填或无人值守时写在 `--` 之后，例如 `... | sudo bash -s -- --domain blog.example.com --email you@example.com --yes`）：

| 选项 | 作用 |
| --- | --- |
| `--yes` | 未指定项取默认值，全程不交互 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号密码、时区 |
| `--profile nginx` / `--profile simple` | 反向代理方案：Nginx（默认）或 Caddy（降级档） |
| `--http-only` | 先不申请证书，仅部署 HTTP，之后再补 |
| `--acme-staging` | 使用 Let's Encrypt 测试环境演练，避免触发签发频率限制 |
| `--mirror cn` | 安装 Docker 与拉取镜像走国内源 |
| `--reconfigure` | 重新配置已有目录（不动数据卷） |

**环境变量**（写在 `sudo` 之后）：

| 变量 | 作用 |
| --- | --- |
| `PAGELLA_VERSION=0.6.1` | 指定安装版本；默认取最新 Release，无法获取时使用脚本内置版本 |
| `PAGELLA_INSTALL_DIR=/opt/xxx` | 安装目录，放置 `docker-compose.yml`、`.env` 与定时任务，需长期保留 |
| `PAGELLA_DRY_RUN=1` | 仅下载、校验、解压并打印结果，不落位也不执行安装 |

安装脚本退出码：`0` 成功；`1` 环境、参数、校验或应用未就绪；`2` 站点已启动但证书或 HTTPS 验证失败（HTTP 可用）；`3` 镜像拉取与本地构建均失败。

> 升级与重配置：进入安装目录（默认 `/opt/pagella-docker`）执行 `sudo bash deploy/setup.sh --reconfigure`，或使用新版本重新运行安装脚本；数据迁移说明见 [UPGRADE.md](UPGRADE.md)。

### 其他部署方式

如需自行控制部署细节，可手动使用 Docker Compose 或裸机安装（发布包内已包含全部文件）。

**手动 Docker Compose**：

```bash
cp deploy/.env.example .env
# 编辑 .env：DOMAIN / PUBLIC_URL / ACME_EMAIL / ADMIN_PASS（至少 12 位，勿用常见口令）
chmod 600 .env
docker compose --profile nginx pull app web    # 拉取失败时自动回退本地构建
docker compose up -d app
docker compose exec -T app pagella health
docker compose run --rm certbot                # 申请证书
# 签发成功后把 .env 中的 NGINX_CONF 改为 nginx-https.conf.tmpl
docker compose up -d web
```

**裸机安装**（不使用 Docker，需自备 Nginx）：

```bash
sudo bash install.sh                              # 建 pagella 用户、拷贝到 /opt/pagella、装 systemd 服务
sudo -u pagella /opt/pagella/bin/pagella install # 交互式生成 /etc/pagella/config.toml，建库并创建管理员
sudo systemctl enable --now pagella
curl -fsS http://127.0.0.1:8787/healthz
sudo nginx -t && sudo systemctl reload nginx      # 先核对 /etc/nginx/conf.d/pagella.conf
```

卸载执行 `sudo bash uninstall.sh`，默认保留 `/var/lib/pagella` 与 `/etc/pagella`，加 `--purge` 才会一并删除数据。裸机部署时，Nginx 运行用户（`www-data`）需加入 `pagella` 组，否则 `/media/` 与静态页会返回 403：

```bash
sudo usermod -aG pagella www-data && sudo systemctl restart nginx
```

### 目录与配置

| 位置 | 内容 |
| --- | --- |
| `/etc/pagella/config.toml` | 主配置；可用 `--config` 或 `PAGELLA_CONFIG` 指定其他路径 |
| `/var/lib/pagella/blog.db` | SQLite 数据库（正文、评论、用户、选项、全文索引） |
| `/var/lib/pagella/static/` | Tier 0 静态页（`index.html` 与预压缩的 `.html.br`） |
| `/var/lib/pagella/media/` | 上传的图片与缩略图 |
| `/var/lib/pagella/backup/` | `pagella backup` 生成的备份 |
| `/opt/pagella/share/` | 主题、后台资源、内置插件（可用 `PAGELLA_SHARE_DIR` 覆盖） |

配置项均可用 `PAGELLA__<SECTION>__<KEY>` 形式的环境变量覆盖，例如 `PAGELLA__SERVER__TRUST_PROXY=true`；优先级为环境变量 > 配置文件 > 默认值。

### 命令行速查

Web 服务与全部管理命令都在同一个 `pagella` 可执行文件中：

| 命令 | 作用 |
| --- | --- |
| `pagella --version` | 版本号及 schema / theme-api / plugin-api 版本 |
| `pagella install` | 生成配置、建库、创建管理员（支持 `--non-interactive`） |
| `pagella migrate` | 幂等执行数据库迁移，迁移前自动备份 |
| `pagella serve [--bind ADDR]` | 启动 HTTP 服务 |
| `pagella health` | 请求 `/healthz` 探活 |
| `pagella backup [--out DIR]` | 通过 `VACUUM INTO` 生成一致性备份 |
| `pagella cache rebuild` | 清空进程内缓存并重建全部静态页 |
| `pagella user add \| passwd \| list` | 管理员维护 |
| `pagella theme list \| check \| activate` | 主题校验与切换 |
| `pagella plugin list \| enable \| disable` | 插件启停 |
| `pagella seed [--posts 1000 --comments 50000]` | 生成压测数据 |

## 特点与优点

- **多级读路径。** 三级缓存依次生效：反向代理直接返回预压缩的 brotli 静态文件，应用进程不参与；需要回源的请求由进程内字节计权缓存兜底；浏览器的重复访问通过强 ETag 得到 304 响应。绝大多数读请求在到达应用之前即已完成。
- **现代技术栈与面向性能的构建配置。** Rust 发布档启用全量 LTO、单代码生成单元、符号剥离与 `panic = "abort"`，使用 mimalloc 分配器；Tokio 多线程运行时配合 Axum 0.8；SQLite 使用 WAL 模式与 FTS5 trigram 分词；静态页在写入时以 brotli q=11 预压缩。无 PHP-FPM、无 Redis 往返、无前端框架与 Node 构建链。
- **单二进制与单文件。** 部署只需拷贝一个可执行文件，备份只需复制一个数据库文件，迁移时两者一并带走；无运行时与扩展依赖，512MB 的 VPS 与更大内存的机器运行同一套代码。
- **写作与阅读体验。** 支持 Markdown 写作、代码块语法高亮与一键复制，HTML 经白名单清洗；支持草稿、定时发布、私密文章、置顶、标签与分类；自动生成 RSS、Atom、sitemap 与 robots.txt。默认主题「纸墨」适配深浅色与移动端，关键 CSS 内联、其余样式异步加载，字体子集化后自托管，全站不请求外部资源。
- **中文站内搜索。** FTS5 全文索引采用 trigram 分词，中英文均可按子串命中，无需额外的搜索服务。
- **功能完备的后台。** 仪表盘、文章、评论、媒体、分类标签、主题、插件、用户、设置、备份、导入导出、审计、个人设置与两步验证共 15 个模块；评论支持审核、回复、嵌套、反垃圾与通知；内置阅读计数。
- **默认安全基线。** Argon2id 口令哈希、`__Host-` 前缀会话 Cookie（Secure / HttpOnly / SameSite=Lax）、后台 CSRF 防护、TOTP 两步验证与恢复码、登录限速与锁定、带 nonce 的整站 CSP、HSTS、nosniff；容器以非 root 运行，移除全部 capabilities 并禁止提权；Nginx 层对搜索、登录、评论分别限流。
- **部署与运维。** 一条命令完成从安装 Docker 到签发证书的全部流程；内置每日备份、证书续期、健康检查、JSON 日志、自动迁移以及升级前自动备份。

### 当前限制

- 定位为单机单站个人博客，不提供多用户博客、S3 等对象存储与主题市场。
- 媒体处理由纯 Rust 的 `image` 库完成缩放与 WebP 输出，暂不支持 AVIF。
- 插件运行时包含内置原生插件与外部进程插件；WASM 插件接口（`wit/pagella-plugin.wit`）已预留，当前版本尚未接入执行引擎。
- 部署脚本提供 `simple` 档（Caddy，自动 HTTPS），但属于降级选项：不具备 Nginx 档的静态页内部重写守卫与三限流区，生产环境建议使用默认的 Nginx 档。
- 发布档二进制启用 `panic = "abort"`，进程异常即退出，由 systemd 或容器重启策略拉起；调试档保持 unwind。

## 实现方式与原理

整体架构围绕「读多写少」的访问特征设计：公开页面在写入时完成预渲染，命中时由反向代理直接返回；需要动态处理的请求才进入应用进程。三级缓存、Nginx 三条守卫、写路径的三步预计算与单进程双角色，均由此推导而来。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

### 读路径：三级缓存

一次匿名访问按以下顺序逐层命中，越靠前资源开销越低：

1. **Tier 0：磁盘静态页（默认开启）。** 发布文章、修改设置或切换主题后，应用将每个公开页面渲染为完整 HTML 写入 `static/<路径>/index.html`，同时以 brotli 最高质量 q=11 预压缩一份 `index.html.br`。HTTP 压缩的 CPU 开销只在写路径发生一次；此后每次访问由 Nginx 的 `brotli_static` / `gzip_static` 直接发送现成文件，应用进程不接收请求。
2. **Tier 1：进程内缓存。** 需要回源的请求进入应用后，先查询 moka 页面缓存：HTML 原文与 brotli 字节两份一起存储，按真实字节数计权；强 ETag（内容哈希）支持 `If-None-Match`，浏览器再次访问通常返回 304。静态资源与 8MB 以内的媒体文件另有进程内缓存（容量 16MB / 64MB），命中后直接共享内存字节切片返回，避免读盘与重复压缩。
3. **Tier 2：Nginx 直出与防护。** 反向代理负责 TLS 与 HTTP/2、HTTP/3，负责 `brotli_static` / `gzip_static` 直出，通过 `limit_req` 对搜索、登录、评论三个入口限流，并统一附加 HSTS、CSP 等响应头；主题资源与媒体文件也由它直接提供。

决定请求是否回源的，是 Nginx `location /` 中的三条守卫（顺序不可调整）：

1. **带 `__Host-sid` Cookie → 回源。** 登录用户（尤其是管理员）需要看到包含后台入口等动态内容的页面，不能读取静止的静态页。
2. **带查询串 → 回源。** 分页、搜索词、`?utm` 等参数需要应用处理；静态页只对应不带参数的规范路径。
3. **静态页存在 → 内部重写直出；否则回源。** 未生成静态页的地址（后台、登录页、404 等）由应用渲染。

维护或重建期间，将 `static/` 目录改名即可让全部请求回源，重建完成后再改回；`pagella cache rebuild` 会清空进程内缓存并重建全部静态页。

### 写路径：保存时完成预计算

发布、编辑、修改设置、切换主题或启停插件时，应用在写路径一次完成三件事：

1. **渲染管线：** Markdown 解析 → 代码语法高亮 → HTML 白名单清洗 → 生成摘要与内容哈希，产出可直接嵌入主题模板的安全 HTML；
2. **写入 SQLite：** 正文、渲染后的 HTML、摘要与 FTS5 全文索引在同一事务中更新；
3. **落盘 Tier 0：** 将受影响页面的 `index.html` 与 `.html.br` 写入静态页目录。

插件对标题、正文与摘要的过滤属于写路径钩子：保存时执行一次并将结果入库，公开访问直接读取结果而不调用插件。也就是说，**过滤在写入时完成一次，而不是每次读取时重复执行**，插件因此不占用读路径。插件启用、停用或设置变化时，后台按当前插件链重放全部内容（保留原始标题以避免重复叠加），再重建静态页，无需逐篇重新保存。

![文章页：Markdown 渲染、代码高亮与复制按钮](docs/images/post.png)

### 前端与资源加载

- **首屏不阻塞：** 文章页关键 CSS（版心、三列网格、标题与正文排版）内联进 HTML 首包，完整样式表以非阻塞方式异步加载。
- **字体零外部请求：** 默认主题自托管两支 woff2（Fraunces 衬线、JetBrains Mono 等宽），按常用字符子集瘦身至合计不到 29KB。
- **无多余脚本：** 前台仅包含主题交互所需的少量原生 JavaScript，没有框架、第三方统计或任何外部域名请求。

### 内容、主题与插件

- **内容模型：** 文章、独立页面、分类、标签、评论各有数据表，状态包括草稿、定时、公开、私密；每条内容同时保存 Markdown 原文与渲染结果。
- **主题：** 主题是 `share/themes/<名称>/` 下的资源包（`theme.toml` 清单、MiniJinja 模板、CSS / JS、字体与图标），负责页面、feed、sitemap 与 robots；可打包为 zip 上传，校验后切换。
- **插件：** 内置插件（阅读计数、评论通知、代码复制）以原生方式与应用同进程执行；第三方插件以外部进程方式运行，每次调用钩子时启动子进程，经标准输入输出交换一个 JSON 请求与响应，默认 2000ms 超时，连续失败时熔断。任何能读写 stdin/stdout 的语言均可编写插件，无需编译。

### 安全设计

- **账号与会话：** 口令使用 Argon2id 哈希并校验弱口令表；会话 Cookie 统一为 `__Host-sid`（Secure + Path=/ + HttpOnly + SameSite=Lax，不带 Domain）；后台请求校验 CSRF 令牌；支持 TOTP 两步验证与恢复码；登录失败按账号与来源限速并锁定。
- **页面与响应头：** 整站 CSP 通过一次性 nonce 放行主题脚本，其余外源脚本一律禁止；同时启用 HSTS、`X-Content-Type-Options: nosniff`、Referrer-Policy，并允许隐藏 `X-Powered-By`；用户提交的 HTML 经白名单清洗后才输出。
- **部署隔离：** 应用容器以非 root 运行，移除全部 Linux capabilities、禁止提权（`no-new-privileges`），内存上限 512MB，仅通过回环地址向反向代理暴露端口；Nginx 模板对静态页目录设置 `internal`，禁止外部直接访问。
- **数据安全：** SQLite 使用 WAL 模式，备份通过 `VACUUM INTO` 生成一致性快照；升级迁移前自动备份，失败可回滚。

## 所采用的技术方案

| 层面 | 选型 | 说明 |
| --- | --- | --- |
| 语言与构建 | Rust 2021 工作区，7 个 crate（`core`、`render`、`theme`、`plugin`、`plugin-sdk`、`web`、`cli`） | 发布档：全量 LTO、单代码生成单元、符号剥离、`panic = "abort"`；mimalloc 分配器 |
| 异步运行时 | Tokio 1 | 多线程运行时：网络、定时维护、子进程插件与文件读写 |
| Web 框架 | Axum 0.8 + Tower 0.5 | 前后台路由、Multipart 上传、中间件链（会话、CSRF、安全响应头） |
| 存储 | SQLite 3（经 sqlx 0.8 访问） | WAL 模式、FTS5 `trigram` 全文索引、外键与约束、版本化 SQL 迁移（`migrations/`）、`VACUUM INTO` 一致性备份 |
| 内容渲染 | pulldown-cmark 0.12、syntect 5、ammonia 4 | CommonMark 解析、语法高亮、HTML 白名单清洗；SHA-256 内容哈希 |
| 模板与主题 | MiniJinja 2 | 兼容 Jinja2 语法的模板引擎；主题为资源包，负责页面、feed、sitemap 与 robots |
| 缓存与压缩 | moka 0.12、brotli 8、flate2 | 进程内字节计权缓存（HTML 与 br 双份、强 ETag / 304）、静态页 brotli q=11 预压缩、动态响应 br / gzip 压缩 |
| 安全与密码学 | argon2 0.5、sha2、hmac、sha1、rand、base64、hex | Argon2id 口令哈希、TOTP 两步验证、会话与 CSRF 令牌所需的哈希与编码 |
| 媒体与打包 | image 0.25、zip 2 | 解码 JPEG / PNG / GIF / WebP，缩略图与 WebP 输出；主题 zip 解压校验 |
| 后台前端 | 服务端渲染 HTML + 原生 CSS / JavaScript | 零构建链、零框架；主题字体自托管（Fraunces、JetBrains Mono woff2） |
| 命令行与日志 | clap 4、tracing / tracing-subscriber、serde / serde_json / toml、chrono / chrono-tz | 单二进制承载服务与 CLI；stdout 结构化 JSON 日志；带时区的日期处理 |
| 反向代理 | Nginx 1.28 + ngx_brotli 动态模块（默认档）；Caddy 2（`simple` 档） | Nginx 档提供 HTTP/2 + HTTP/3、三限流区、HSTS / CSP / brotli 与 gzip 静态压缩以及静态页直出 |
| 镜像与发布 | 多阶段 Dockerfile（`rust:1-bookworm` → `debian:bookworm-slim`）；`Dockerfile.web`（`nginx:1.28.0-bookworm` + 源码编译 ngx_brotli，固定版本与校验和） | `izyw/pagella` 与 `izyw/pagella-web` 两个镜像；出包脚本构建、断言并推送 |
| 安装与部署 | `deploy/get.sh`（在线一键安装）+ `deploy/setup.sh`（8 步部署）；`install.sh` + systemd 裸机安装 | 一条命令完成下载、SHA256 校验、装 Docker、起服务、证书、备份与续期 |

## 版权声明

Copyright (c) 2026 Zime

本项目以 **GNU General Public License v3.0（GPL-3.0-only）** 发布，完整条款见仓库根目录的 `LICENSE` 文件（GNU GPL v3 官方英文全文）。

- 可自由使用、研究、修改与分发本软件，包括商业用途。
- 分发本软件或其修改版本时，须以相同的 GPLv3 许可开源，提供对应源代码，并保留版权与许可声明。
- 本软件按「现状」提供，不附带任何明示或默示的担保。

个人自托管使用不增加额外义务；对外分发基于 Pagella 的修改版或衍生发行版时，请遵守 GPLv3 的开源与源码提供要求。

## 致谢所使用的开源软件

Pagella 的实现与部署依赖以下开源项目（排名不分先后）：

- **语言与运行时：** Rust、Tokio、Tower、hyper
- **Web 与数据访问：** Axum、sqlx、SQLite（含 FTS5 扩展）
- **渲染与模板：** pulldown-cmark、syntect、ammonia、MiniJinja
- **缓存与压缩：** moka、brotli、flate2
- **密码学与安全：** argon2、RustCrypto（sha2、hmac、sha1）、rand、base64、hex
- **通用工具库：** clap、serde、serde_json、toml、tracing、tracing-subscriber、chrono、chrono-tz、image、zip、anyhow、thiserror、percent-encoding、mimalloc
- **基础设施：** Nginx、ngx_brotli、Caddy、Docker、Debian（基础镜像）、Let's Encrypt 与 Certbot（证书签发）
- **字体：** Fraunces（Undercase Type）、JetBrains Mono（JetBrains），均以 SIL Open Font License 1.1 授权，随默认主题「纸墨」自托管分发
- **以及 `Cargo.lock` 中列出的所有间接依赖的作者与维护者**

感谢这些项目的贡献者将成果开放给所有人使用。
