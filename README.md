# Pagella

Pagella 是一个开源自托管的博客引擎。它由三部分组成：一个 Rust 可执行文件 `pagella`（公开站点、后台管理与命令行都在里面）、一个 SQLite 数据库 `blog.db`，以及一份装着默认主题与后台静态资源的 `share/` 目录。公开页面在保存文章时就生成好 HTML 并预压缩落盘，匿名访问由 Nginx 直接返回，请求不进入应用进程；512MB 内存的入门 VPS 就能流畅运行。

- 源码仓库：<https://github.com/izyw/pagella>
- 容器镜像：`izyw/pagella:0.6.2`（应用）、`izyw/pagella-web:0.6.2`（Nginx + brotli 反向代理）
- 当前版本：`0.6.2`（数据库 schema 2、主题接口 1、插件接口 1）
- 许可：GPL-3.0-only，见[版权声明](#版权声明)

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

## 快速开始

以下任选其一，正式上线推荐第一条。

### 一键部署（推荐）

适用于 Ubuntu 24.04 / Debian 12（x86_64，其他版本会先提示确认），需要 root 权限与解析到本机的域名。一条命令完成全部安装，无需传参：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

执行过程：下载发布包并校验 SHA256 → 解压到 `/opt/pagella-docker` → 安装 Docker（已有则跳过）→ 在终端逐项询问站点域名、ACME 证书邮箱、站点名称（默认「我的博客」）、管理员用户名（默认 `admin`）与密码（直接回车自动生成 24 位随机密码）、站点时区（默认 `Asia/Shanghai`）→ 生成 `.env` → 拉取 `izyw/pagella:0.6.2` 与 `izyw/pagella-web:0.6.2` 镜像 → 启动应用并等待健康检查 → 启动 Nginx 并申请 Let's Encrypt 证书 → 写入每日备份与证书续期定时任务 → 执行安全断言 → 打印访问地址与初始管理员密码。每一步都可重复执行，中途失败时已生成的数据保留，重跑即可继续。

预填或无人值守时，在 `--` 后追加选项，例如：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash -s -- --domain blog.example.com --email you@example.com --yes
```

| 选项 | 作用 |
| --- | --- |
| `--domain` / `--email` | 站点域名与 ACME 证书邮箱 |
| `--yes` | 非交互，未指定项取默认值 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号与密码、站点时区 |
| `--profile nginx` / `--profile simple` | 反向代理档：Nginx（默认）或 Caddy（降级档，自动 HTTPS） |
| `--http-only` | 先不申请证书，只部署 HTTP，之后再补 |
| `--acme-staging` | 使用 Let's Encrypt 测试环境演练，避免触发签发频率限制 |
| `--mirror cn` | 安装 Docker 与拉取镜像走国内源，须同时提供 `DOCKER_APT_MIRROR` / `DOCKER_REGISTRY_MIRROR`，脚本不猜地址 |
| `--skip-docker-install` | 已安装 docker 与 compose v2 时跳过装 Docker 这一步 |
| `--reconfigure` | 重新配置已有目录，不动数据卷 |
| `--help` | 查看完整选项与脚本明确不做的事（DNS、安全组、数据删除等） |

可用环境变量（写在 `sudo` 之后）：`PAGELLA_VERSION` 指定安装版本（默认取最新 Release，取不到时用脚本内置版本）；`PAGELLA_INSTALL_DIR` 指定安装目录（默认 `/opt/pagella-docker`）；`PAGELLA_DRY_RUN=1` 只下载、校验、解压并打印结果，不落位不安装。脚本退出码：`0` 成功；`1` 环境、参数、校验或应用未就绪；`2` 站点已启动但证书或 HTTPS 验证失败（HTTP 可用）；`3` 镜像拉取失败。

升级或重配置：进入安装目录（默认 `/opt/pagella-docker`）执行 `sudo bash deploy/setup.sh --reconfigure`，或用新版本重跑安装脚本；数据迁移说明见 [UPGRADE.md](UPGRADE.md)。

### 已有 Docker：一条命令起全套

机器上已有 Docker 与 Docker Compose v2 时，让一键脚本跳过「安装 Docker」这一步，其余照常执行：拉取两个镜像、启动应用与 Nginx、申请证书、写入备份定时任务；未指定的项仍在终端逐项询问：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash -s -- --skip-docker-install
```

### 只想先看看效果：单容器

只想看看界面、不申请证书也不起 Nginx，可以只运行应用容器。Pagella 的应用镜像 `izyw/pagella:0.6.2` 里只有 `pagella` 进程本身（监听 `127.0.0.1:8787`）；反向代理 Nginx 在另一个镜像 `izyw/pagella-web:0.6.2` 里，所以下面这条命令不含 HTTPS、静态页直出与限流，要这些请用上一节的一键命令，或按下面的 Compose 步骤把 `pagella-web` 一起启动：

```bash
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8787 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.6.2
```

首次启动自动建库并创建管理员（用户名 `admin`，密码取 `PAGELLA_INIT_ADMIN_PASS`），浏览器打开 <http://127.0.0.1:8787>，后台在 `/admin`。

### 手动 Docker Compose（应用 + `pagella-web` 反向代理）

发布包自带 `docker-compose.yml`、Nginx 模板与 `share/` 资源，解压后按步骤执行即可（以下命令都在解压出的 `pagella-0.6.2-linux-x86_64/` 目录里运行）：

```bash
curl -fsSLO https://github.com/izyw/pagella/releases/download/v0.6.2/pagella-0.6.2-linux-x86_64.tar.gz
tar xzf pagella-0.6.2-linux-x86_64.tar.gz && cd pagella-0.6.2-linux-x86_64

cp deploy/.env.example .env && chmod 600 .env
# 编辑 .env：
#   DOMAIN            站点域名（如 blog.example.com）
#   PUBLIC_URL        对外地址（如 https://blog.example.com；只走 HTTP 试验则写 http://localhost）
#   ACME_EMAIL        申请证书的邮箱
#   PAGELLA_INIT_ADMIN_PASS  管理员初始密码，必须替换示例值（至少 12 位）

docker compose --profile nginx up -d          # 拉取镜像并启动 app 与 web
docker compose exec -T app pagella health     # 期望输出 {"status":"ok",...}
```

此时站点已经由 Nginx 在 80 端口提供服务（先用 HTTP 模板），`docker compose ps` 应看到 `app`（healthy）与 `web` 两个容器。需要 HTTPS 时再执行两步（要求域名已解析到本机、80 端口可从公网访问）：

```bash
docker compose --profile certbot run --rm certbot
sed -i 's|^NGINX_CONF=.*|NGINX_CONF=nginx-https.conf.tmpl|' .env
docker compose --profile nginx up -d web      # 以 HTTPS 模板重启 Nginx
```

其他 `.env` 项：`PAGELLA_INIT_SITE_NAME`（站点名）、`PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL`（管理员账号与邮箱）、`PAGELLA_INIT_TIMEZONE`（时区）。初始化只在首次启动、`/etc/pagella/config.toml` 还不存在时发生。

这一节的步骤也可以由上一节 `--skip-docker-install` 的命令自动完成；手动步骤适合需要逐项自己控制 `.env` 与证书时使用。

### 裸机安装（不使用 Docker）

发布包里的 `bin/pagella` 即上述可执行文件（x86_64 Linux，约 16 MB），另含 `share/`、`etc/`（配置示例、systemd 单元、Nginx 示例）、`install.sh` 与 `uninstall.sh`。在解压后的包根目录执行，需自备 Nginx：

```bash
sudo bash install.sh                              # 建 pagella 用户、安装到 /opt/pagella、装 systemd 服务
sudo -u pagella /opt/pagella/bin/pagella install # 交互式生成 /etc/pagella/config.toml，建库并创建管理员
sudo systemctl enable --now pagella
curl -fsS http://127.0.0.1:8787/healthz
sudo nginx -t && sudo systemctl reload nginx      # 先核对 /etc/nginx/conf.d/pagella.conf
```

Nginx 运行用户（`www-data`）需加入 `pagella` 组，否则 `/media/` 与静态页会返回 403：

```bash
sudo usermod -aG pagella www-data && sudo systemctl restart nginx
```

### 卸载

执行 `sudo bash uninstall.sh`。默认保留 `/var/lib/pagella` 与 `/etc/pagella`，加 `--purge` 才会一并删除数据。Docker 部署则在安装目录执行 `docker compose --profile nginx down`（加 `-v` 会连同数据卷一起删除）。

## 功能

写作是 Markdown 优先的：文章可设为草稿、定时、公开或私密，支持置顶、分类与标签；代码块带语法高亮与一键复制，输出的 HTML 经白名单清洗。RSS、Atom、sitemap 与 robots.txt 自动生成；站内搜索基于 FTS5 的 trigram 分词，中英文都按子串命中，不依赖额外的搜索服务。

读者互动由评论与媒体两块组成。评论支持审核、回复、嵌套、反垃圾与通知；上传的图片经 Rust `image` 库处理，输出 320 至 1920 五档缩略图与 WebP。默认主题「纸墨」是纸墨风格的双栏布局，适配深浅色与移动端：关键 CSS 内联进首包，其余样式异步加载；Fraunces 与 JetBrains Mono 两支字体子集化后自托管（woff2 合计 28,948 字节），全站不请求任何外部资源，前台只包含主题交互所需的少量原生 JavaScript。

后台与前台由同一个进程提供，采用服务端渲染 HTML + 原生 CSS / JavaScript，没有前端构建链。侧栏覆盖仪表盘、文章、页面、分类与标签、评论、媒体、主题、插件、用户、设置、工具、审计与个人资料；工具页承担备份、恢复、导入导出、重建静态页、清缓存与检查更新。账号可开启基于 TOTP 的两步验证并生成恢复码。

插件分两种运行后端。内置插件（阅读计数 `read-count`、评论通知 `comment-notify`、代码复制 `code-copy`）以原生方式与应用同进程执行；第三方插件以外部进程运行，每次调用钩子启动一次子进程，经 stdin/stdout 交换一个 JSON 请求与响应，默认超时 2000ms，连续失败时熔断。任何能读写 stdin/stdout 的语言（Python、Node.js、PHP、Shell 等）都可以写插件，无需编译。WASM 插件接口（`wit/pagella-plugin.wit`）已定义，当前版本尚未接入执行引擎。

![文章页：Markdown 渲染、代码高亮与复制按钮](docs/images/post.png)

## 设计主线：把计算放在写路径

博客的访问形态非常固定：读远多于写，而且同一篇公开文章对所有未登录读者是同一份内容。Pagella 由此只做一个决定——凡是能提前算好的，都在写入时算完，读路径不做重复劳动。后面的缓存层级、静态页、插件模型，以及让同一进程兼任 Web 服务与命令行的取舍，都是这个决定的推论。

**写入时一次算完。** 发布或编辑文章、修改设置、切换主题、启停插件，都会触发同一套写路径：Markdown 解析 → 代码语法高亮（syntect）→ HTML 白名单清洗（ammonia）→ 生成摘要与内容哈希 → 在同一个事务里写入 SQLite 的正文、渲染结果、摘要与 FTS5 trigram 全文索引 → 把受影响页面写成 `static/<路径>/index.html`，并以 brotli 最高质量 q=11 预压缩一份 `.html.br`。插件对标题、正文与摘要的过滤也挂在这条路径上：保存时执行一次、结果入库，公开访问直接读取结果而不调用插件。插件启停或配置变化时，后台按当前启用链重放全部内容（保留原始标题，避免重复叠加）再重建静态页，无需逐篇重新保存。

**读取时尽量不进入进程。** Nginx 的 `location /` 用三条顺序固定的守卫判断请求是否回源：带 `__Host-sid` Cookie 的请求回源（登录用户要看到后台入口等动态内容）；带查询串的请求回源（分页、搜索词、`?utm` 不属于静态页对应的规范路径）；静态页存在则内部重写直出，否则回源。命中静态页时，`brotli_static` / `gzip_static` 直接发送磁盘上现成的压缩文件，应用进程不参与，也不产生压缩 CPU 开销。

**回源的请求也很快。** 进入应用的请求先查进程内 moka 缓存：HTML 原文与 br 字节两份一起存储，按真实字节数计权（默认上限 64MB）；响应带基于内容哈希的强 ETag，`If-None-Match` 命中即返回 304。静态资源与 8MB 以内的媒体文件另有内存缓存（16MB / 64MB），命中后共享内存字节切片返回，省掉读盘与重复压缩。Nginx 一侧负责 TLS（HTTP/2、HTTP/3）、对搜索、登录、评论三个入口分别限流，并统一附加 HSTS、CSP 等安全响应头。

**运维也沿着同一条路径。** `pagella cache rebuild` 清空进程内缓存并重建全部静态页；临时改掉 `static/` 目录名即可让全部请求回源，重建完成后再改回；数据只有 `blog.db` 一个 SQLite 文件，`pagella backup` 用 `VACUUM INTO` 从中生成一致性副本。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

## 路径与配置

| 位置 | 内容 |
| --- | --- |
| `/etc/pagella/config.toml` | 主配置；可用 `--config` 或 `PAGELLA_CONFIG` 指定其他路径 |
| `/var/lib/pagella/blog.db` | SQLite 数据库（正文、评论、用户、选项、全文索引） |
| `/var/lib/pagella/static/` | 静态页（`index.html` 与预压缩的 `.html.br`） |
| `/var/lib/pagella/media/` | 上传的图片与缩略图 |
| `/var/lib/pagella/backup/` | `pagella backup` 生成的备份 |
| `/opt/pagella/share/` | 主题、后台资源、内置插件（可用 `PAGELLA_SHARE_DIR` 覆盖） |

所有配置项都可用 `PAGELLA__<SECTION>__<KEY>` 形式的环境变量覆盖，例如 `PAGELLA__SERVER__TRUST_PROXY=true`；优先级为环境变量 > 配置文件 > 默认值。默认监听 `127.0.0.1:8787`，只供反向代理访问。

## 命令行

服务与全部管理命令都在同一个 `pagella` 可执行文件里：

| 命令 | 作用 |
| --- | --- |
| `pagella --version` | 版本号及 schema / theme-api / plugin-api 版本 |
| `pagella install` | 生成配置、建库、创建管理员（支持 `--non-interactive`） |
| `pagella migrate` | 幂等执行数据库迁移，迁移前自动备份 |
| `pagella serve [--bind ADDR]` | 启动 HTTP 服务 |
| `pagella health` | 请求 `/healthz` 探活 |
| `pagella backup` | 通过 `VACUUM INTO` 生成一致性备份 |
| `pagella cache rebuild \| flush` | 重建全部静态页并预热 / 仅清空进程内缓存 |
| `pagella user add \| passwd \| list` | 管理员维护 |
| `pagella theme list \| check \| activate` | 主题校验与切换 |
| `pagella plugin list \| enable \| disable` | 插件启停 |
| `pagella seed [--posts 1000 --comments 50000]` | 生成压测数据 |

## 主题与插件开发

主题是 `share/themes/<名称>/` 下的资源包：`theme.toml` 清单、MiniJinja 模板、CSS / JS、字体与图标，负责页面、feed、sitemap 与 robots；可打包为 zip 上传，校验后切换。开发与从 WordPress / Typecho 移植见 [docs/theme-dev.md](docs/theme-dev.md)。

插件是 `share/plugins/<id>/` 下的目录，以 `plugin.toml` 声明清单与钩子。第三方进程插件的协议、钩子表与从 WordPress / Typecho 移植的对照见 [docs/plugin-dev.md](docs/plugin-dev.md)，仓库内附最小示例 `examples/plugin-demo` 与 `examples/theme-mini`。

## 安全

账号层面的基线是 Argon2id 口令哈希与弱口令表、统一的 `__Host-sid` 会话 Cookie（Secure、Path=/、HttpOnly、SameSite=Lax，不带 Domain）、后台 CSRF 校验、TOTP 两步验证与恢复码，以及按账号与来源的登录失败限速与锁定。页面输出层，整站 CSP 通过一次性 nonce 放行主题脚本、其余外源脚本一律禁止，同时启用 HSTS、`X-Content-Type-Options: nosniff`、Referrer-Policy、Permissions-Policy，用户提交的 HTML 经白名单清洗后才输出。部署层，应用容器以非 root 运行、移除全部 Linux capabilities、禁止提权（`no-new-privileges`）、内存上限 512MB、仅通过回环地址暴露给反向代理，Nginx 模板对静态页目录设置 `internal` 禁止外部直接访问；上传文件做类型与魔数校验，ZIP 解压防路径穿越。数据层使用 WAL 模式，备份通过 `VACUUM INTO` 生成一致性快照，迁移前自动备份，失败可回滚。

## 当前限制

- 定位为单机单站个人博客，不提供多用户博客、S3 等对象存储与主题市场。
- 媒体处理由纯 Rust 的 `image` 库完成缩放与 WebP 输出，暂不支持 AVIF。
- 插件运行时包含内置原生插件与外部进程插件；WASM 接口（`wit/pagella-plugin.wit`）已预留，尚未接入执行引擎。
- 部署脚本提供 `simple` 档（Caddy，自动 HTTPS），但属于降级选项：不具备 Nginx 档的静态页内部重写守卫与三限流区，生产环境建议使用默认的 Nginx 档。
- 发布档二进制启用 `panic = "abort"`，进程异常即退出，由 systemd 或容器重启策略拉起；调试档保持 unwind。

## 技术选型

| 层面 | 选型 |
| --- | --- |
| 语言与构建 | Rust 2021 工作区，7 个 crate（`core`、`render`、`theme`、`plugin`、`plugin-sdk`、`web`、`cli`）；发布档全量 LTO、单代码生成单元、符号剥离、`panic = "abort"`，mimalloc 分配器 |
| 运行时与 Web | Tokio 1 多线程运行时；Axum 0.8 + Tower 0.5（路由、Multipart 上传、中间件链） |
| 存储 | SQLite 3（sqlx 0.8）：WAL、FTS5 trigram 全文索引、外键与约束、版本化 SQL 迁移（`migrations/`）、`VACUUM INTO` 一致性备份 |
| 渲染与模板 | pulldown-cmark 0.12（CommonMark）、syntect 5（语法高亮）、ammonia 4（白名单清洗）、SHA-256 内容哈希；MiniJinja 2 主题模板引擎 |
| 缓存与压缩 | moka 0.12 进程内字节计权缓存（HTML 与 br 双份、强 ETag / 304）；brotli 8 静态页 q=11 预压缩与动态响应压缩；flate2 |
| 安全与密码学 | argon2 0.5（Argon2id）、RustCrypto（sha2、hmac、sha1）、rand、base64、hex |
| 媒体与打包 | image 0.25（JPEG / PNG / GIF / WebP，缩略图与 WebP 输出）、zip 2（主题包解压校验） |
| 界面与工具 | 服务端渲染 HTML + 原生 CSS / JavaScript，零框架、零构建链；主题字体自托管；clap 4、serde / serde_json / toml、tracing（结构化 JSON 日志）、chrono / chrono-tz |
| 部署与镜像 | 多阶段 Dockerfile（`rust:1-bookworm` → `debian:bookworm-slim`）；`Dockerfile.web`（`nginx:1.28.0-bookworm` + 源码编译 ngx_brotli，固定版本与校验和）；`deploy/get.sh` + `deploy/setup.sh`（Nginx 1.28 默认档 / Caddy `simple` 档）；`install.sh` + systemd 裸机安装 |

## 版权声明

Copyright (c) 2026 Zime

本项目以 **GNU General Public License v3.0（GPL-3.0-only）** 发布，完整条款见仓库根目录的 `LICENSE` 文件。可自由使用、研究、修改与分发（含商业用途）；对外分发本软件或其修改版时，须以相同的 GPLv3 许可开源、提供对应源代码，并保留版权与许可声明。本软件按「现状」提供，不附带任何明示或默示的担保。个人自托管使用不增加额外义务。

## 致谢

Pagella 建立在开源软件之上，主要依赖包括 Rust、Tokio、Tower、hyper、Axum、sqlx 与 SQLite（FTS5）、pulldown-cmark、syntect、ammonia、MiniJinja、moka、brotli、flate2、RustCrypto 系列、clap、serde、tracing、chrono、image、zip、anyhow、thiserror、mimalloc，以及基础设施 Nginx、ngx_brotli、Caddy、Docker、Debian、Let's Encrypt 与 Certbot。默认主题「纸墨」自托管的两支字体 Fraunces（Undercase Type）与 JetBrains Mono（JetBrains）均以 SIL Open Font License 1.1 授权。完整依赖见 `Cargo.lock`，感谢以上所有项目的作者与维护者。
