# Pagella

Pagella 是一个开源自托管的博客引擎：一个 Rust 可执行文件 `pagella`（公开站点、后台管理与命令行都在其中）、一个 SQLite 数据库 `blog.db`、一份装着默认主题、后台资源与内置插件的 `share/` 目录，自带主题与插件系统，默认以 Docker 两镜像（应用 + Nginx）交付。

| 项目 | 值 |
| --- | --- |
| 源码 | <https://github.com/izyw/pagella> |
| 镜像 | `izyw/pagella:0.6.3`（应用） · `izyw/pagella-web:0.6.3`（Nginx 1.28 + ngx_brotli） |
| 版本 | `0.6.3`（数据库 schema 3 · 主题接口 1 · 插件接口 1） |
| 许可 | GPL-3.0-only，见[版权与致谢](#版权与致谢) |

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

它会什么：Markdown 写作（草稿 / 定时 / 公开 / 私密、置顶、分类与标签）、自定义永久链接（自由模板 + 单篇自定义链接）、FTS5 trigram 中文站内搜索、RSS / Atom / sitemap、评论审核与嵌套、图片五档缩略图与 WebP；后台与前台同一进程、服务端渲染、无前端构建链，支持 TOTP 两步验证与三档角色；默认主题「纸墨」适配深浅色与移动端、字体自托管、零外部请求；主题为 MiniJinja 沙箱模板，插件内置 3 个，第三方插件以外部进程运行、任意语言可写。

## 为什么性能强

博客的访问形态固定：读远多于写，同一篇公开文章对所有未登录读者是同一份 HTML。Pagella 的性能来自一个决定——凡是能提前算好的，都在写入时算完；读路径只负责返回。

**写的时候算完。** 发布、编辑、改设置、切主题、启停插件都走同一条写路径：Markdown 解析 → 代码高亮（syntect）→ HTML 白名单清洗（ammonia）→ 摘要与内容哈希，在同一个事务里写入 SQLite（正文、渲染结果、摘要、FTS5 索引），并把受影响页面落盘为静态文件：目录式链接（如 `/2026/03/hello/`）写 `static/<路径>/index.html`，`.html` 结尾的文件式链接（如 `/tech/hello.html`）直接写 `static/tech/hello.html`，各带一份 brotli q=11 预压缩的同名 `.br`。请求期只读渲染好的结果，不跑高亮与清洗。

**匿名访问不碰应用。** Nginx 的 `location /` 过三条顺序固定的守卫：带 `__Host-sid` Cookie 的请求回源、带查询串的请求回源、其余请求先探 `static$uri/index.html`，不存在再探 `static$uri` 本身，命中则内部重写直出，由 `brotli_static` / `gzip_static` 发送现成的压缩文件。命中静态页的请求不进入应用进程，不产生压缩 CPU 开销，也不出现在应用访问日志里。落盘的是匿名可见、无会话变体、无 query 的规范页：文章页、独立页面、`/`、分类、标签、归档第 1 页；翻页 `n ≥ 2`、搜索、feed、后台与带 query 的请求回源。

**回源也快。** 进入应用的请求先查 moka 进程内缓存：HTML 原文与 br 字节双份存储，按真实字节计权（默认上限 64MB），响应带内容哈希强 ETag，`If-None-Match` 命中返回 304。静态资源与 8MB 以内媒体另有内存缓存（16MB / 64MB），命中后共享内存字节切片返回。仍未命中也只做两件事：读 SQLite、用常驻内存的模板字节码渲染。

**静态页是派生数据。** 单篇只改内容、链接不变时，重建该文章页与受影响的列表首页（≤ 6 页）；链接变化（改 slug、改自定义链接、切换永久链接模板）、发布状态变化或删除已发布内容时走全站级流程——先把 `static/` 整体改名移走，后台重建新目录后删除，旧链接的静态页（含 `.br`）不会残留；评论变动防抖 5 秒合并；主题切换、设置变更、插件启停或 `cache rebuild` 同属全站级。静态页缺失或单页生成失败只会回源，不会 404 或 500；`pagella backup` 只备 `blog.db`。

**插件也挂在写路径。** 内容过滤钩子（`filter.title` / `filter.content` / `filter.excerpt`）在保存时执行一次、结果入库，公开访问不调用插件；启停插件或改设置时，后台按当前启用链重放全部内容（保留原始标题，避免二次叠加）再重建静态页。

**设计目标**（同机、Docker 默认档、1000 篇文章 / 5 万评论数据集的设计口径，不是对任意环境的承诺）：命中静态页 TTFB < 0.5ms 且不进入应用访问日志；进程内缓存命中 P99 < 1ms；回源渲染 P99 < 10ms / 单核；常驻内存约 112MB；冷启动 < 100ms；请求路径上的高亮 / 清洗调用 0 次。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

## 使用说明书

### 安装

前置：x86_64 Linux（一键脚本支持 Ubuntu 24.04 / Debian 12）、域名已解析到本机、放行 80 / 443 端口（不要对外放行 8787）。

**一键在线安装（推荐）**，不带参数运行，随后在终端逐项询问：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

它会查询最新 Release → 下载并校验 SHA256 → 解压到 `/opt/pagella-docker` → 安装 Docker（已有则跳过）→ 询问站点域名、ACME 证书邮箱、站点名、管理员账号与密码、时区 → 生成 `.env` → 拉取两镜像 → 起应用并等健康检查 → 起 Nginx 并申请 Let's Encrypt 证书 → 写入每日备份与续期定时任务 → 打印访问地址与初始密码。每步可重跑，中途失败不丢已生成数据。

预填或无人值守时，在 `--` 后追加选项：

| 选项 | 作用 |
| --- | --- |
| `--domain` / `--email` | 域名与 ACME 证书邮箱 |
| `--yes` | 非交互，未指定项取默认值 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号密码、时区 |
| `--profile nginx` / `--profile simple` | Nginx 极致档（默认）/ Caddy 降级档（自动 HTTPS） |
| `--http-only` | 只部署 HTTP，之后再补证书 |
| `--acme-staging` | 用 Let's Encrypt 测试环境演练，避免触发签发频率限制 |
| `--mirror cn` | 走国内源，须同时提供 `DOCKER_APT_MIRROR` / `DOCKER_REGISTRY_MIRROR` |
| `--skip-docker-install` | 已有 docker 与 compose v2 时跳过装 Docker |
| `--reconfigure` | 重配已有目录，不动数据卷 |
| `--help` | 完整选项与脚本明确不做的事（DNS、安全组、数据删除等） |

环境变量（写在 `sudo` 之后）：`PAGELLA_VERSION` 指定版本；`PAGELLA_INSTALL_DIR` 指定安装目录（默认 `/opt/pagella-docker`）；`PAGELLA_DRY_RUN=1` 只下载、校验、解压并打印，不落位不安装。退出码：`0` 成功；`1` 环境、参数、校验或应用未就绪；`2` 站点已启动但证书或 HTTPS 验证失败（HTTP 可用）；`3` 镜像拉取失败。升级或重配：在安装目录执行 `sudo bash deploy/setup.sh --reconfigure`。数据迁移见 [UPGRADE.md](UPGRADE.md)。

**已有 Docker**：`…get.sh | sudo bash -s -- --skip-docker-install`，跳过装 Docker，其余照常执行。

**只想先看看：单容器**（无 Nginx、无 HTTPS、无静态直出）：

```bash
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8787 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.6.3
```

首次启动自动建库并创建管理员（用户名 `admin`）；打开 <http://127.0.0.1:8787>，后台在 `/admin`。

**手动 Compose**（应用 + `pagella-web`，命令在解压出的发布包目录内执行）：

```bash
curl -fsSLO https://github.com/izyw/pagella/releases/download/v0.6.3/pagella-0.6.3-linux-x86_64.tar.gz
tar xzf pagella-0.6.3-linux-x86_64.tar.gz && cd pagella-0.6.3-linux-x86_64
cp deploy/.env.example .env && chmod 600 .env
# 编辑 .env：DOMAIN、PUBLIC_URL、ACME_EMAIL、PAGELLA_INIT_ADMIN_PASS（必须替换示例值，至少 12 位）
docker compose --profile nginx up -d        # 起 app 与 web，Nginx 先以 HTTP 在 80 端口服务
docker compose exec -T app pagella health   # 期望 {"status":"ok",...}
# 需要 HTTPS（域名已解析到本机、80 端口可公网访问）：
docker compose --profile certbot run --rm certbot
sed -i 's|^NGINX_CONF=.*|NGINX_CONF=nginx-https.conf.tmpl|' .env
docker compose --profile nginx up -d web
```

其他 `.env` 项：`PAGELLA_INIT_SITE_NAME`、`PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL`、`PAGELLA_INIT_TIMEZONE`；初始化只在首次启动且 `/etc/pagella/config.toml` 不存在时发生。

**裸机安装**（不使用 Docker，自备 Nginx），在解压出的包根目录执行：

```bash
sudo bash install.sh                              # 建 pagella 用户、装到 /opt/pagella、装 systemd 服务
sudo -u pagella /opt/pagella/bin/pagella install # 交互式生成配置、建库、建管理员
sudo systemctl enable --now pagella
curl -fsS http://127.0.0.1:8787/healthz
sudo usermod -aG pagella www-data && sudo systemctl restart nginx  # 否则 /media/ 与静态页 403
```

先核对 `/etc/nginx/conf.d/pagella.conf`，再 `nginx -t && systemctl reload nginx`。

**卸载**：`sudo bash uninstall.sh`（默认保留 `/var/lib/pagella` 与 `/etc/pagella`，加 `--purge` 一并删除）；Docker 部署在安装目录执行 `docker compose --profile nginx down`（加 `-v` 连数据卷一起删除）。

### 配置与路径

| 位置 | 内容 |
| --- | --- |
| `/etc/pagella/config.toml` | 主配置（`--config` 或 `PAGELLA_CONFIG` 可改路径） |
| `/var/lib/pagella/blog.db` | SQLite：正文、评论、用户、选项、全文索引 |
| `/var/lib/pagella/static/` | 静态页：目录式为 `<路径>/index.html`，文件式为 `<路径>/<名称>.html`，各带 `.br` |
| `/var/lib/pagella/media/` | 上传图片与缩略图 |
| `/var/lib/pagella/backup/` | `pagella backup` 输出 |
| `/opt/pagella/share/` | 主题、后台资源、内置插件（`PAGELLA_SHARE_DIR` 可覆盖） |

配置项可用 `PAGELLA__<SECTION>__<KEY>` 环境变量覆盖（如 `PAGELLA__SERVER__TRUST_PROXY=true`），优先级为环境变量 > 配置文件 > 默认值；默认只监听 `127.0.0.1:8787`，供反向代理访问。

### 永久链接

后台「设置」里填写文章链接模板：可用 `{slug}`（别名）、`{id}`、`{year}` / `{month}` / `{day}`（站点时区）、`{category}`（首个分类，无分类取 `uncategorized`）；模板以 `/` 结尾为目录式（如 `/{year}/{month}/{slug}/`），以 `.html` 结尾为文件式（如 `/{category}/{slug}.html`）。单篇可在编辑页填「自定义链接」覆盖模板，页面固定为 `/<别名>/`；地址改动后旧链接自动 301 到新地址。

### 命令行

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

### 备份、重建与升级

`pagella backup` 用 `VACUUM INTO` 生成 `blog.db` 一致性副本，写入 `/var/lib/pagella/backup/`（一键脚本已写入每日定时任务）。`pagella cache rebuild` 清进程内缓存并重建全部静态页，`cache flush` 只清缓存；修改 `share/` 下的模板或静态资源后执行一次即生效。

升级：Docker 部署改镜像标签后执行 `docker compose pull app web && docker compose up -d app web`；裸机部署替换二进制后执行 `pagella migrate`（幂等，迁移前自动备份为 `blog.db.bak`）。回滚步骤与旧卷名迁移见 [UPGRADE.md](UPGRADE.md)，版本记录见 [CHANGELOG.md](CHANGELOG.md)。

### 主题与插件

主题是 `share/themes/<名称>/` 下的资源包（`theme.toml` + MiniJinja 模板 + 静态资源），可 zip 上传；`theme.toml` 的 settings 自动生成后台设置页，支持子主题继承。

插件是 `share/plugins/<id>/`，以 `plugin.toml` 声明钩子；内置 `read-count`、`comment-notify`、`code-copy` 与应用同进程运行，第三方插件以外部进程运行（每次钩子启动一次子进程，经 stdin/stdout 交换一个 JSON，默认超时 2000ms，连续失败熔断），任意语言可写、无需编译。进程插件没有沙箱，只安装可信来源的插件；WASM 接口（`wit/pagella-plugin.wit`）已定义，尚未接入执行引擎。

开发与从 WordPress / Typecho 移植的对照见 [docs/theme-dev.md](docs/theme-dev.md)、[docs/plugin-dev.md](docs/plugin-dev.md)；最小示例在 `examples/theme-mini`、`examples/plugin-demo`。

### 构建与测试

Rust 2021 工作区，7 个 crate：`core`、`render`、`theme`、`plugin`、`plugin-sdk`、`web`、`cli`。在仓库根目录：

```bash
cargo build --release --bin pagella   # 产物 target/release/pagella
cargo test --workspace                # 单元测试
bash scripts/e2e.sh                   # 端到端冒烟：起真实进程 + curl 断言
```

`e2e.sh` 需先构建二进制，也可用 `PAGELLA_BIN` 指定路径、`PAGELLA_E2E_PORT` 指定端口（默认 18787）；加 `--docker` 或 `--oneclick` 追加对应冒烟分支。

### 限制

- 单机单站个人博客，不做多站点、多租户、对象存储与主题 / 插件市场。
- 媒体用纯 Rust 的 `image` 库，暂不支持 AVIF；进程插件无沙箱，WASM 尚未接入。
- `simple`（Caddy）档没有静态页守卫与三限流区，生产环境建议用默认 Nginx 档。
- 静态页里的评论数由后台防抖重建，评论变动后最多滞后约 5 秒。
- 发布档启用 `panic = "abort"`，进程异常即退出，由 systemd 或容器重启策略拉起。
- 数据库文件不加密，静态数据保护依赖磁盘或卷加密。

## 版权与致谢

Copyright (c) 2026 Zime。本项目以 GNU General Public License v3.0（GPL-3.0-only，全文见 `LICENSE`）发布：可自由使用、研究、修改与分发（含商业用途）；对外分发本软件或其修改版须以相同许可开源、提供对应源代码并保留版权与许可声明；按「现状」提供，不附带任何明示或默示的担保。

主要依赖：Rust、Tokio、Axum、Tower、sqlx、SQLite（FTS5）、pulldown-cmark、syntect、ammonia、MiniJinja、moka、brotli、RustCrypto、image、zip、clap、serde、tracing、mimalloc，以及 Nginx、ngx_brotli、Caddy、Docker、Debian、Let's Encrypt 与 Certbot。默认主题「纸墨」自托管的两支字体 Fraunces 与 JetBrains Mono 以 SIL Open Font License 1.1 授权。完整依赖见 `Cargo.lock`。
