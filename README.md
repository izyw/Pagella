# Pagella

## 介绍

Pagella 是一个把「快」刻进骨子里的自托管博客引擎：**一个可执行文件 + 一个 SQLite 文件**，就是一个功能完整的个人站点。

它不拿「小内存 VPS 也能跑」当终点——512MB 内存的入门机器上轻松运行只是底线。真正的目标是：**把每一次读请求压到物理极限，让单机在极高吞吐、突发流量和持续高并发面前依然从容。** 匿名读者访问的页面由反向代理直接送出预压缩好的静态文件，请求连应用进程都不用进；进入进程的每一次渲染、每一字节缓存、每一条 SQL 都按「读多写少」反复调校过。没有 PHP-FPM，没有 Redis 往返，没有模板热编译，也没有任何一层是随手拼来的。

与此同时，它是个完整、踏实的博客系统：Markdown 写作与发布、评论互动、媒体管理、主题换肤、插件扩展，以及 15 个模块的网页后台——都由同一个二进制提供。

- 源码仓库：<https://github.com/izyw/pagella>
- 容器镜像：`izyw/pagella`（应用）、`izyw/pagella-web`（Nginx + brotli 反代），发布在 Docker Hub
- 当前版本：`0.6.1`（数据库 schema 2，主题接口 1，插件接口 1）
- 许可：GPL-3.0-only，见 [版权声明](#版权声明)

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

### 一键安装

服务器上只要有 root 权限、一个解析到本机的域名，剩下的交给一条命令（Debian / Ubuntu x86_64，推荐 Ubuntu 24.04）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

**直接复制运行即可，不需要改命令里的任何内容，也不需要预先准备参数。** 脚本下载并校验发布包后，会在终端里逐项询问：

1. 站点域名（如 `blog.example.com`）
2. ACME 证书邮箱（申请 Let's Encrypt 证书用）
3. 站点名称（默认「我的博客」）
4. 管理员用户名（默认 `admin`）与密码（直接回车自动生成 24 位随机密码）
5. 站点时区（默认 `Asia/Shanghai`）

除域名与邮箱外，其余各项直接回车取方括号里的默认值即可。随后脚本自动完成：下载最新发布包并校验 SHA256 → 解压到 `/opt/pagella-docker` → 安装 Docker → 拉取 `izyw/pagella:0.6.1` 与 `izyw/pagella-web:0.6.1` 镜像 → 启动应用并等待健康检查通过 → 启动 Nginx 反向代理并申请 Let's Encrypt 证书 → 安全加固、每日备份与证书续期定时任务 → 打印访问地址和初始管理员密码。

脚本对重复执行友好：任何一步失败都会保留已生成的数据，重跑即可续做。

**可选参数**（需要预填或无人值守时，写在 `--` 之后，例如 `... | sudo bash -s -- --domain blog.example.com --email you@example.com --yes`）：

| 选项 | 作用 |
| --- | --- |
| `--yes` | 未指定项取默认值，全程不交互 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号密码、时区 |
| `--profile nginx` / `--profile simple` | 反代方案：Nginx（默认）或 Caddy（降级档） |
| `--http-only` | 先不申请证书，只部署 HTTP，之后再补 |
| `--acme-staging` | 用 Let's Encrypt 测试环境演练，避免触发签发频率限制 |
| `--mirror cn` | 安装 Docker 与拉镜像走国内源 |
| `--reconfigure` | 重新配置已有目录（不动数据卷） |

**环境变量**（写在 `sudo` 之后）：

| 变量 | 作用 |
| --- | --- |
| `PAGELLA_VERSION=0.6.1` | 指定要安装的版本；默认取最新 Release，取不到时用脚本内置默认版本 |
| `PAGELLA_INSTALL_DIR=/opt/xxx` | 安装目录，脚本所引用的 `docker-compose.yml`、`.env` 与定时任务都在这里，需长期保留 |
| `PAGELLA_DRY_RUN=1` | 只下载、校验、解压并打印结果，不落位也不执行安装 |

安装脚本退出码：`0` 成功；`1` 环境、参数、校验或应用未就绪；`2` 站点已启动但证书或 HTTPS 验证失败（HTTP 可用）；`3` 镜像拉取与本地构建均失败。

> 升级与重配置：进入安装目录（默认 `/opt/pagella-docker`）执行 `sudo bash deploy/setup.sh --reconfigure`，或换用新版本重跑；数据迁移说明见 [UPGRADE.md](UPGRADE.md)。

### 其他部署方式

想自己掌控每一步时，也可以手动 Docker 部署或裸机安装（发布包内已含全部文件）。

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

**裸机安装**（不用 Docker，需自备 Nginx）：

```bash
sudo bash install.sh                              # 建 pagella 用户、拷贝到 /opt/pagella、装 systemd 服务
sudo -u pagella /opt/pagella/bin/pagella install # 交互式生成 /etc/pagella/config.toml，建库并创建管理员
sudo systemctl enable --now pagella
curl -fsS http://127.0.0.1:8787/healthz
sudo nginx -t && sudo systemctl reload nginx      # 先核对 /etc/nginx/conf.d/pagella.conf
```

卸载执行 `sudo bash uninstall.sh`，默认保留 `/var/lib/pagella` 与 `/etc/pagella`；加 `--purge` 才连数据一起删除。裸机部署时，Nginx 运行用户（`www-data`）需要加入 `pagella` 组，否则 `/media/` 与静态页会返回 403：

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

Web 服务和所有管理命令都在同一个名为 `pagella` 的可执行文件里：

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

- **快，是每个请求的默认结局。** 三级缓存层层设防：读请求的第一选择是反向代理直接吐出预压缩好的 brotli 静态文件，应用进程零唤醒、CPU 零渲染、内存零分配；只有登录态、带参数或未预渲染的请求才回到进程，而进程里还有按字节计权的内存缓存兜底。绝大部分流量在到达应用之前就已经结束了。
- **每一个零件都用当下最硬的选型，并且往死里调。** Rust 发布档开启全量 LTO、单代码生成单元、符号剥离与 `panic = "abort"`，配 mimalloc 分配器；Tokio 多线程运行时加 Axum 0.8；SQLite 跑 WAL + FTS5 三元组分词；moka 缓存同时缓存原文与 brotli 两份字节并带强 ETag，命中即 304；静态页以 brotli 最高档 q=11 在写路径预压缩，读的时候不用再算一个字节。没有 PHP-FPM、没有 Redis 往返、没有前端框架和 Node 构建链——每个请求少绕的每一圈，都是实打实的延迟和吞吐。
- **单二进制 + 单文件，极致之后仍然极简。** 部署是拷一个文件，备份是拷一个数据库，迁移是两个文件一起带走；没有运行时、没有扩展、没有额外服务，一个 512MB 的 VPS 和一台大内存机器跑的是同一套代码。
- **写作与阅读体验不打折。** Markdown 写作，代码块语法高亮并带一键复制，HTML 经白名单清洗；草稿、定时发布、私密文章、置顶、标签与分类；自动生成 RSS、Atom、sitemap 与 robots.txt。默认主题「纸墨」深浅色自适应、适配移动端，关键 CSS 内联、其余样式异步加载，字体子集化后随主题自托管，全站不请求任何外部资源。
- **中文可用的站内搜索。** FTS5 全文索引采用 trigram 分词，中文、英文都能按子串命中，不需要额外的搜索服务。
- **后台功能一站齐全。** 仪表盘、文章、评论、媒体、分类标签、主题、插件、用户、设置、备份、导入导出、审计、个人设置与两步验证，共 15 个模块；评论支持审核、回复、嵌套、反垃圾与通知；内置阅读计数。
- **默认开启的安全基线。** Argon2id 口令哈希、`__Host-` 前缀会话 Cookie（Secure / HttpOnly / SameSite=Lax）、后台 CSRF 防护、TOTP 两步验证与恢复码、登录限速与锁定、带 nonce 的整站 CSP、HSTS、nosniff；容器内非 root、去掉全部 capabilities 并禁止提权；Nginx 层对搜索、登录、评论分别限流。
- **部署与运维几乎不用动脑。** 一条命令从装 Docker 到签发证书全部做完；每日备份、证书续期、健康检查、JSON 日志、自动迁移与升级前自动备份都是现成的。

### 当前限制

- 定位是单机单站个人博客，不提供多用户博客、S3 等对象存储和主题市场。
- 媒体处理由纯 Rust 的 `image` 库完成缩放与 WebP 输出，暂不支持 AVIF。
- 插件运行时为内置原生插件与外部进程插件；WASM 插件接口（`wit/pagella-plugin.wit`）已预留，当前版本尚未接入执行引擎。
- 部署脚本提供 `simple` 档（Caddy，自动 HTTPS），但它是降级选项：没有 Nginx 档的静态页内部重写守卫与三限流区，生产环境建议使用默认的 Nginx 档。
- 发布档二进制设置 `panic = "abort"`，进程异常即退出，由 systemd 或容器重启策略拉起；调试档仍为 unwind。

## 实现方式与原理

这套架构没有一处是碰巧凑出来的。三级缓存、三条守卫、写路径三步、单进程双角色——每一处都是围绕「读多写少、单机极限吞吐」反复推敲后的结果。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

### 读路径：三级缓存，把请求拦在应用进程之外

一次匿名访问按以下顺序逐层命中，越靠前越省资源：

1. **Tier 0：磁盘静态页（默认开启）。** 发布文章、修改设置或切换主题后，应用把每个公开页面渲染成完整 HTML 写入 `static/<路径>/index.html`，同时用 brotli 最高质量 q=11 预压缩一份 `index.html.br`。HTTP 压缩最耗 CPU，而它在写路径只算一次；之后的每次访问，Nginx 的 `brotli_static` / `gzip_static` 直接把现成文件送出去，应用进程连请求都收不到。
2. **Tier 1：进程内缓存。** 需要回源的请求进入应用后，先查 moka 页面缓存：HTML 原文与 brotli 字节两份一起存，按真实字节数计权；强 ETag（内容哈希）支持 `If-None-Match`，浏览器第二次访问通常只换回一个 304。静态资源与 8MB 以内的媒体文件另有进程内缓存（容量 16MB / 64MB），命中后直接共享内存字节切片返回，连读盘、重复压缩都省了。
3. **Tier 2：Nginx 直出与保护。** 反向代理负责 TLS 与 HTTP/2、HTTP/3，负责 `brotli_static` / `gzip_static` 直出，`limit_req` 对搜索、登录、评论三个入口限流，并统一附加 HSTS、CSP 等响应头；主题资源与媒体文件也由它直接服务。

哪些请求必须回到应用？这决定了 Nginx `location /` 中三条守卫的规则与顺序（顺序不可调整）：

1. **带 `__Host-sid` Cookie → 回源。** 登录用户（尤其是管理员）需要看到含后台入口等动态内容的页面，不能读静止的静态页。
2. **带查询串 → 回源。** 分页、搜索词、`?utm` 等参数需要应用处理；静态页只对应不带参数的规范路径。
3. **静态页存在 → 内部重写直出；否则回源。** 未生成静态页的地址（后台、登录页、404 等）由应用渲染。

维护或重建期间，把 `static/` 目录改个名字即可让所有请求整体回源，重建完成后再换回来；`pagella cache rebuild` 会清空进程内缓存并重建全部静态页。

### 写路径：所有重活都在保存时干完

发布、编辑、修改设置、切换主题或启停插件时，应用在写路径一次完成三件事：

1. **渲染管线：** Markdown 解析 → 代码语法高亮 → HTML 白名单清洗 → 生成摘要与内容哈希，产出可直接嵌入主题模板的安全 HTML；
2. **写入 SQLite：** 正文、渲染后的 HTML、摘要与 FTS5 全文索引在同一事务中更新；
3. **落盘 Tier 0：** 把受影响页面的 `index.html` 与 `.html.br` 写入静态页目录。

插件对标题、正文、摘要的过滤属于写路径钩子：保存时执行一次并把结果入库，公开访问直接读结果、不再调用插件。也就是说，**过滤在写时做一次，而不是在每次读时做一遍**——这一刀把插件从热路径上彻底摘了出去。插件启用、停用或设置变化时，后台按当前插件链重放全部内容（保留原始标题避免重复叠加），再重建静态页，无需逐篇重新保存。

![文章页：Markdown 渲染、代码高亮与复制按钮](docs/images/post.png)

### 前端与资源的精心调教

- **首屏不阻塞：** 文章页关键 CSS（版心、三列网格、标题与正文排版）内联进 HTML 首包，完整样式表以非阻塞方式异步加载。
- **字体零外部请求：** 默认主题自托管两支 woff2（Fraunces 衬线、JetBrains Mono 等宽），按常用字符子集瘦身到合计不到 29KB。
- **没有多余脚本：** 前台只有主题交互所需的少量原生 JavaScript，没有框架、没有第三方统计、没有任何外部域名请求。

### 内容、主题与插件

- **内容模型：** 文章、独立页面、分类、标签、评论各有数据表，状态包括草稿、定时、公开、私密；每条内容同时保存 Markdown 原文与渲染结果。
- **主题：** 主题是 `share/themes/<名称>/` 下的资源包（`theme.toml` 清单、MiniJinja 模板、CSS / JS、字体与图标），并负责 feed、sitemap 与 robots；可打包为 zip 上传、校验后切换。
- **插件：** 内置插件（阅读计数、评论通知、代码复制）与应用同进程原生执行；第三方插件以外部进程方式运行——每次调用钩子时启动子进程，经标准输入输出交换一个 JSON 请求与响应，默认 2000ms 超时、连续失败熔断。任何能读写 stdin/stdout 的语言都能写插件，无需编译。

### 安全设计

- **账号与会话：** 口令用 Argon2id 哈希并校验弱口令表；会话 Cookie 统一使用 `__Host-sid`（Secure + Path=/ + HttpOnly + SameSite=Lax，不带 Domain）；后台请求校验 CSRF 令牌；支持 TOTP 两步验证与恢复码；登录失败按账号与来源限速并锁定。
- **页面与响应头：** 整站 CSP 使用一次性 nonce 放行主题脚本，其余外源脚本一律禁止；同时开启 HSTS、`X-Content-Type-Options: nosniff`、Referrer-Policy，并允许隐藏 `X-Powered-By`；用户提交的 HTML 经白名单清洗后才会输出。
- **部署隔离：** 应用容器以非 root 运行，丢弃全部 Linux capabilities、禁止提权（`no-new-privileges`），内存上限 512MB，只通过回环地址向反向代理暴露端口；Nginx 模板对静态页目录设置 `internal`，禁止外部直接访问。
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

- 你可以自由地使用、研究、修改和分发本软件，包括商用。
- 分发本软件或其修改版本时，必须以同样的 GPLv3 许可开源，提供对应源码，并保留版权与许可声明。
- 本软件按「现状」提供，不附带任何明示或默示的担保。

个人自托管使用不会给你增加额外义务；对外分发基于 Pagella 的修改版或衍生发行版时，请遵守 GPLv3 的开源与源码提供要求。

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
