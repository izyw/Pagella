# Pagella

简体中文 | [English](README.en.md)

Pagella 是一个开源的博客引擎，装在自己的服务器上，就能写文章、发文章，别人打开就是一个完整的博客站点。

所有东西都在一个安装目录 `/opt/pagella` 里：`bin/pagella` 是程序本体（一个 Rust 写的文件，前台、后台、命令行都在里面，默认主题、后台资源和内置插件也一并嵌在二进制里，首次启动释放到 `resources/`）；`var/blog.db` 是 SQLite 数据库（文章、评论、用户、选项）；`var/` 里还放静态页、媒体和备份；`resources/` 里是主题与插件（内置版和用户上传的都在同一处）；`config/config.toml` 是配置。主题和插件都能自己写。用 Docker 部署时只有一个镜像 `izyw/pagella`：里面同时带着博客程序和 Nginx 反代（HTTPS、Brotli 压缩、静态页直出），一条命令就能起完整站点。

| 项目 | 值 |
| --- | --- |
| 源码 | <https://github.com/izyw/pagella> |
| 镜像 | `izyw/pagella:0.9.22`（应用 + Nginx 1.28 + ngx_brotli + HTTP/3 合一；另有 `latest` 指向同版） |
| 版本 | `0.9.22`（数据库 schema 11 · 主题接口 1 · 插件接口 1） |
| 许可 | GPL-3.0-only，见[版权与致谢](#版权与致谢) |

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

它能做的事大概这些：用 Markdown 写文章，支持草稿、定时发布、私密、置顶、分类和标签，还能给每篇内容加自定义字段（名称到值的键值对，主题模板里用 `post.fields` 读取），每次修改自动留一份修订版本，可以回滚到任意一版（每篇最多保留 50 条）；文章链接可以自己定，既能设一整站的链接模板，也能给某一篇单独指定；站内搜索对中文友好（用 SQLite FTS5 的 trigram 分词，也就是按连续的三个字符来切词）；自动输出 RSS、Atom 和 sitemap；评论要审核，可以嵌套回复；上传的图片自动生成五档缩略图，还能转成 WebP（GIF 与 SVG 保留原文件，SVG 不生成缩略图）。前台和后台在同一个进程里，页面在服务端直接拼好，没有前端构建这一步。后台的文章 / 页面 / 自定义类型与评论列表支持按需开启的批量操作（工具栏「批量操作」进入，可改状态、置顶、删除等）和「每页 X 条」切换；后台还支持 TOTP 两步验证与 WebAuthn 安全密钥（YubiKey、Windows Hello、手机通行密钥；密码通过后先验证密钥才进后台），账号分管理员、编辑、作者、访客四种角色；也能用应用令牌走 JSON 接口发文章，或从 WordPress、Typecho、Markdown 导入已有内容。默认主题「纸墨」跟着系统的深浅色走，手机上也能看，字体文件都放在本地，打开页面不会请求任何外部服务。主题是 MiniJinja 模板（跑在沙箱里，只能做模板该做的事）；插件内置 4 个，第三方插件用任何语言都能写，Pagella 把它当外部进程来调用。

## 为什么性能强

博客有一个特点：看的人多，写的人少，而且一篇公开文章在所有人眼里都是同一页。Pagella 就顺着这个特点来设计：能提前算好的，写的时候一次算完；有人来看，只管把结果递出去。

**发布的时候就把活干完。** 你发布或修改文章、改设置、换主题、开关插件，后台走的都是同一套流程：把 Markdown 解析成 HTML，用 syntect 给代码上色，用 ammonia 把不安全的标签滤掉，再生成摘要和内容哈希。这些结果连同正文、FTS5 搜索索引，在同一个数据库事务里写进 SQLite。同时把受影响的页面顺手写成静态文件：链接以 `/` 结尾（比如 `/2026/03/hello/`）就写 `static/2026/03/hello/index.html`；链接以 `.html` 结尾（比如 `/tech/hello.html`）就写 `static/tech/hello.html`。每份文件旁边再放一份提前用 brotli 质量 11 压好的同名 `.br` 文件。等到有访客来，读的就是算好的结果，不用再解析、上色、过滤。

**普通访客来了，根本不用惊动 Pagella。** Nginx 的 `location /` 按固定顺序做三件事：请求带了 `__Host-sid` Cookie，转给 Pagella；带了查询参数（`?` 后面有东西），转给 Pagella；剩下的先看 `static$uri/index.html` 有没有，没有再看 `static$uri` 本身，有就直接内部重写，把这个文件返回去，压缩文件交给 `brotli_static` / `gzip_static` 发送。所以只要命中静态页，请求就不会进 Pagella 进程，不花压缩的 CPU，也不会出现在 Pagella 的访问日志里。能写成静态页的是那些谁来看都一样的页面：文章页、独立页面、首页、分类页、标签页、归档第一页。带查询参数的请求、搜索、feed、翻页第 2 页以后（`n ≥ 2`）以及后台，仍然交给 Pagella 处理。

**进了 Pagella 也不慢。** 落到 Pagella 的请求，先查进程内的 moka 缓存（进程活着期间一直在内存里的缓存）。缓存里同时放 HTML 原文和 br 压缩后的字节，按真实字节数算容量，默认最多 64MB；响应带一个由内容哈希算出的强 ETag，访客带着 `If-None-Match` 来问，内容没变就回 304，省掉重新传。公开页面（包括 Nginx 直出的静态页）统一带 `Cache-Control: public, max-age=60, stale-while-revalidate=600`：访客 60 秒内回访直接用本地缓存、一个请求都不发；过了 60 秒到 10 分钟内先用本地旧副本立即打开，同时后台带 ETag 条件请求校验，内容没变就续期、有更新则下次访问拿到新版。搜索页、404 和后台仍是 `no-store`。默认主题还带一个 Service Worker（`/sw.js`）：访客第二次访问起，公开页面与静态资源直接从浏览器本地副本出（同时后台静默刷新），不用等任何网络往返，离线也能打开看过的页面；后台、搜索、评论、Feed 与媒体不在它的接管范围。静态资源和 8MB 以内的媒体文件另外有内存缓存（16MB 和 64MB），命中后直接共享内存里的那段字节，不用拷贝。万一缓存里也没有，那就只剩两件事：从 SQLite 读，用常驻内存的模板字节码渲染。

**静态页只是顺手生成的副本。** 真正算数的数据在数据库里，静态页丢了、旧了都不怕。只改了文章内容、链接没变的时候，后台只重建这篇文章的页面和受影响的列表页（最多 6 页）。要是链接变了（改 slug、改自定义链接、切换永久链接模板）、发布状态变了，或者删掉了已发布的内容，就走全站级流程：先把 `static/` 整个改名挪走，后台重建好新目录后再把旧的删掉，这样旧链接的静态页（连同 `.br`）不会留在那儿。评论变动会攒 5 秒再处理，避免每来一条评论就重建一次。换主题、改设置、开关插件、执行 `cache rebuild` 也都算全站级。单个静态页没了，或者某一页生成失败，顶多是这次请求回源，不会给访客 404 或 500。`pagella backup` 只备份 `blog.db`。

**插件也不拖慢访问。** 内容过滤钩子（`filter.title` / `filter.content` / `filter.excerpt`）只在保存时跑一次，结果直接存进数据库，访客看文章时不会调用任何插件。开关插件或修改设置时，后台会按当前启用的插件把全部内容重新过滤一遍（原始标题单独存着，不会被反复套娃），然后重建静态页。

**设计目标。** 下面这些是我们在固定环境里给自己定的目标（同一台机器、Docker 默认配置、1000 篇文章加 5 万条评论的数据），换个环境不保证，参考着看就好：命中静态页时首字节时间（TTFB）小于 0.5ms，且请求不进应用访问日志；进程内缓存命中 P99 小于 1ms；回源渲染 P99 小于 10ms（单核）；常驻内存约 112MB；冷启动小于 100ms；请求处理过程中代码高亮和清洗调用 0 次。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

## 使用说明书

### 安装

动手之前要准备好：一台 x86_64 的 Linux VPS（Docker 方式支持 Ubuntu 24.04、Debian 12 / 13），域名已经解析到这台机器，默认要放行 80 和 443 端口（8787 不要对外开放；80/443 已被其他程序占用时可改用自定义端口，见方式二）。三种方式任选其一：

| 方式 | 需要 Docker？ | 一条命令入口 | 适合谁 |
| --- | --- | --- | --- |
| 方式一：裸机一键安装 | 不需要 | `deploy/native/get-native.sh` | 全新 VPS、新手首选：脚本自动装 Nginx/Certbot、申请证书、启用 443 |
| 方式二：Docker 一键安装 | 脚本会自动装 | `deploy/docker/get.sh` | 想跑在 Docker 里：一个镜像内含应用 + Nginx |
| 方式三：已有 Docker 手动运行 | 需要已有 Docker | `docker run` / `docker compose` | 已经装好 Docker，想直接拉官方镜像 |

**方式一：裸机一键安装（不使用 Docker，推荐新手）**

在全新 VPS 的终端里执行一条命令，接下来脚本会一项一项地问你（直接回车取默认值）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
```

脚本依次完成：查最新 Release → 下载发布包（优先体积更小的 `.tar.xz`，本机没有 `xz` 时自动改用 `.tar.gz`）并校验 SHA256 → 询问站点域名、ACME 证书邮箱、站点名、管理员用户名与密码、时区 → 安装系统组件（Nginx、Certbot、cron）→ 创建 `pagella` 用户、把程序安装到 `/opt/pagella`、初始化配置/数据库/管理员 → 启动 systemd 服务 `pagella`（只监听 `127.0.0.1:8787`）→ 写 Nginx 配置 `/etc/nginx/conf.d/pagella.conf` 并先以 HTTP 80 验证 → 用 certbot webroot 自动申请 Let's Encrypt 证书 → 切到 443 HTTPS（80 自动跳转 443）→ 配置每日备份、证书自动续期、ufw（已激活时）与内核网络调优 → 自检并打印访问地址、后台地址、管理员账号与初始密码。全程不需要 Docker，也不需要手工装 Nginx 或改配置。

想提前填好或无人值守，在 `--` 后面加选项：

| 选项 | 作用 |
| --- | --- |
| `--domain` / `--email` | 域名与 ACME 证书邮箱（非 `--http-only` 时必给） |
| `--yes` | 非交互，没指定的项用默认值 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号密码、时区 |
| `--http-only` | 只部署 HTTP 80，不申请证书（仅用 IP / 内网验证；之后再重跑可补证书） |
| `--acme-staging` | 用 Let's Encrypt 测试环境演练证书，免得触发签发频率限制 |
| `--reconfigure` | 保留已有数据与配置，只重新生成 Nginx 配置并检查证书 |
| `--help` | 完整选项说明 |

想直接给域名为 `blog.example.com` 的服务器装好（自动生成 24 位密码并打印一次），可以：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash -s -- --domain blog.example.com --email you@example.com --yes
```

环境变量写在 `sudo` 后面：`PAGELLA_VERSION` 指定版本；`PAGELLA_DRY_RUN=1` 只下载、校验、解压并打印，不真正安装。退出码：`0` 成功；`1` 预检/安装/应用未就绪；`2` 站点 HTTP 已可用但证书或 HTTPS 验证失败（这时 `http://域名/` 仍可访问，确认 DNS 与 80 端口后重跑即可，数据不会丢）。重复执行是幂等的：保留已有 `/opt/pagella/{config,usr,var}` 数据与管理员账号。

也可以把发布包下载解压后，在包根目录执行 `sudo bash deploy/native/install.sh`，效果完全一样。发布页同时提供 `pagella-<版本>-linux-x86_64.tar.xz`（约 5.3MB，推荐）与 `.tar.gz`（约 7.3MB，给没有 `xz` 的极老系统），解压命令分别是 `tar xJf` 与 `tar xzf`。

**方式二：Docker 一键安装（脚本会自动装 Docker）**

同样是一条命令，终端逐项询问站点域名、是否申请证书、HTTP/HTTPS 端口、ACME 证书邮箱、站点名、管理员账号密码、时区（每项都有方括号默认值，直接回车即可）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/docker/get.sh | sudo bash
```

脚本会依次：查最新的 Release → 下载发布包（优先 `.tar.xz`，无 `xz` 时自动改用 `.tar.gz`）并校验 SHA256 → 解压到 `/opt/pagella-docker` → 装 Docker（已经有了就跳过）→ 询问站点域名、是否申请证书、端口、邮箱、站点名、管理员账号密码、时区 → 生成 `.env` → 拉取镜像 `izyw/pagella`（应用与 Nginx 在同一个镜像里）→ 启动容器并等健康检查通过 → 申请 Let's Encrypt 证书并切到 HTTPS（选 `n` 不申请证书则只起 HTTP）→ 加上每日备份和证书续期的定时任务 → 打印访问地址和初始密码。

中途某一步填错或失败了，**原样重跑同一条命令**即可：脚本检测到已有 `/opt/pagella-docker` 会重新下载目标版本，把 `deploy/` 脚本、Nginx 模板与 `docker-compose.yml` 更新进目录（保留 `.env`、`certbot/` 与数据卷），再继续执行。终端会先问已有 `.env` 是**沿用(k)** 还是**重填并覆盖(o，旧文件备份为 `.env.bak.<时间戳>`)**；选沿用且旧 `.env` 没记录端口（0.9.1 之前的版本）时，会现场确认 HTTP/HTTPS 端口，默认端口被占用会自动重问。

**80/443 已被占用（例如机器上已有 1Panel 的 OpenResty）**：交互询问端口时直接填空闲端口，或在命令行指定：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/docker/get.sh | sudo bash -s -- --http-port 8080 --https-port 8443 --no-cert
```

之后由你自己的外部反代转发到 `127.0.0.1:8080`。若要申请 Let's Encrypt 证书，HTTP-01 验证仍要求公网 80 能访问 `/.well-known/acme-challenge/`，即外部反代需把域名 80 的 ACME 路径转到 `HTTP_PORT`，并在申请成功时把 HTTPS 转发到 `HTTPS_PORT`；做外部反代时可用 `--public-url https://你的域名` 覆盖站点对外地址。

想提前填好，或者完全无人值守，就在 `--` 后面加上选项：

| 选项 | 作用 |
| --- | --- |
| `--domain` / `--email` | 域名与 ACME 证书邮箱 |
| `--yes` | 非交互，没指定的项用默认值 |
| `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` | 站点名、管理员账号密码、时区 |
| `--cert` / `--no-cert`（同 `--http-only`） | 申请证书启用 HTTPS（默认）/ 不申请证书只部署 HTTP |
| `--http-port` / `--https-port` | Nginx 监听端口，默认 80 / 443；可改 8080 / 8443 配合外部反代 |
| `--public-url` | 站点对外地址 `PUBLIC_URL`（外部反代时填 `https://域名`，默认按域名与端口拼接） |
| `--acme-staging` | 用 Let's Encrypt 的测试环境演练，免得触发签发频率限制 |
| `--mirror cn` | 走国内源，必须同时提供 `DOCKER_APT_MIRROR` / `DOCKER_REGISTRY_MIRROR` |
| `--skip-docker-install` | 机器上已有 docker 和 compose v2，跳过装 Docker |
| `--reconfigure` | 重新配置已有的安装目录，不动数据卷 |
| `--help` | 完整选项，以及脚本明确不做的事（DNS、安全组、删数据之类） |

环境变量写在 `sudo` 后面：`PAGELLA_VERSION` 指定版本；`PAGELLA_INSTALL_DIR` 指定安装目录（默认 `/opt/pagella-docker`）；`PAGELLA_DRY_RUN=1` 只做下载、校验、解压和打印，不落位也不安装。退出码：`0` 成功；`1` 环境、参数、校验没过，或者应用没就绪；`2` 站点起来了，但证书或 HTTPS 验证失败（这时 HTTP 能访问）；`3` 镜像拉取失败。以后想升级或改配置，到安装目录执行 `sudo bash deploy/setup.sh --reconfigure`。数据迁移看 [UPGRADE.md](UPGRADE.md)。

**机器上已经有 Docker**：`…get.sh | sudo bash -s -- --skip-docker-install`，跳过装 Docker，其余照常。

**方式三：已经装好 Docker，直接拉官方镜像**

只想先看看效果：一个容器（应用和 Nginx 都在里面，映射到 8080，不占 80 端口也不申请证书）：

```bash
docker run -d --name pagella --restart unless-stopped \
  -p 8080:80 \
  -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8080 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.9.22
```

第一次启动会自动建库、建好管理员（用户名 `admin`）。浏览器打开 <http://127.0.0.1:8080>，后台在 `/admin`。

正式 HTTPS 站点用 Compose（一个 `app` 容器 = Pagella + Nginx，在解压出来的发布包目录里执行）：

```bash
curl -fsSLO https://github.com/izyw/pagella/releases/download/v0.9.22/pagella-0.9.22-linux-x86_64.tar.xz
tar xJf pagella-0.9.22-linux-x86_64.tar.xz && cd pagella-0.9.22-linux-x86_64
cp deploy/.env.example .env && chmod 600 .env
# 编辑 .env：DOMAIN、PUBLIC_URL、ACME_EMAIL、PAGELLA_INIT_ADMIN_PASS（必须替换示例值，至少 12 位）
docker compose up -d app                    # 起容器（Pagella + Nginx），Nginx 先以 HTTP 在 80 端口服务
docker compose exec -T app pagella health   # 期望 {"status":"ok",...}
# 需要 HTTPS（域名已解析到本机、80 端口可公网访问）：
docker compose --profile certbot run --rm certbot
sed -i 's|^NGINX_CONF=.*|NGINX_CONF=nginx-https.conf.tmpl|' .env
docker compose up -d app
```

`.env` 里还能填这些：`PAGELLA_INIT_SITE_NAME`、`PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL`、`PAGELLA_INIT_TIMEZONE`。初始化只做一次：第一次启动、而且 `/opt/pagella/config/config.toml` 还不存在的时候。

**卸载**：裸机安装执行 `sudo /opt/pagella/bin/uninstall.sh`（默认只删程序 `/opt/pagella/bin`，保留 `/opt/pagella` 下的 `config/`、`resources/`、`var/`；加 `--purge` 连同整个安装根一起删）；Docker 部署就在安装目录执行 `docker compose down`（加 `-v` 连数据卷一起删）。

### 配置与路径

| 位置 | 内容 |
| --- | --- |
| `/opt/pagella/bin/pagella` | 程序本体（内置主题/插件/后台资源已嵌入） |
| `/opt/pagella/config/config.toml` | 主配置（`--config` 或 `PAGELLA_CONFIG` 可以改路径） |
| `/opt/pagella/resources/themes/`、`/opt/pagella/resources/plugins/` | 主题与插件：内置版首次启动释放到这里，用户上传与修改也在同一目录（升级保留改过的文件） |
| `/opt/pagella/var/blog.db` | SQLite：正文、评论、用户、选项、全文索引 |
| `/opt/pagella/var/static/` | 静态页：目录式是 `<路径>/index.html`，文件式是 `<路径>/<名称>.html`，各带一份 `.br` |
| `/opt/pagella/var/media/` | 上传的图片和缩略图 |
| `/opt/pagella/var/backups/` | `pagella backup` 的输出（主题文件修改前的备份在其下 `theme/`） |

不想动配置文件的话，大部分配置项都能用 `PAGELLA__<SECTION>__<KEY>` 这样的环境变量覆盖（比如 `PAGELLA__SERVER__TRUST_PROXY=true`）。三者优先级从高到低是：环境变量、配置文件、默认值。Pagella 默认只监听 `127.0.0.1:8787`，本来就是留给反向代理转发用的。

### 永久链接

在后台「设置」里可以改文章链接的模板，能用的变量有：`{slug}`（文章别名）、`{id}`、`{year}` / `{month}` / `{day}`（按站点时区）、`{category}`（第一个分类，没有分类就用 `uncategorized`）。模板以 `/` 结尾是目录式，比如 `/{year}/{month}/{slug}/`；以 `.html` 结尾是文件式，比如 `/{category}/{slug}.html`。某篇文章想用别的链接，在编辑页填「自定义链接」就能盖过模板；独立页面固定是 `/<别名>/`。改了地址之后，旧链接会自动 301 跳到新地址，不用自己配跳转。

### 命令行

| 命令 | 作用 |
| --- | --- |
| `pagella --version` | 版本号，以及 schema / theme-api / plugin-api 的版本 |
| `pagella install` | 生成配置、建库、创建管理员（支持 `--non-interactive`） |
| `pagella migrate` | 执行数据库迁移，可重复跑，迁移前自动备份 |
| `pagella serve [--bind ADDR]` | 启动 HTTP 服务 |
| `pagella health` | 请求 `/healthz` 探活 |
| `pagella backup [--keep N]` | 用 `VACUUM INTO` 生成一致性备份；`--keep N` 只保留最近 N 份 `blog-*.db` 备份（`pre-migrate-*` / `pre-restore-*` 手工留底不动）；一键脚本的每日定时任务带 `--keep 14` |
| `pagella cache rebuild \| flush` | 重建全部静态页并预热 / 只清空进程内缓存 |
| `pagella user add \| passwd \| list` | 维护管理员账号 |
| `pagella theme list \| check \| activate` | 检查、列出和切换主题 |
| `pagella plugin list \| enable \| disable \| install \| remove` | 插件的查看、启停、从 zip 安装与删除（内置插件不可删除） |
| `pagella seed [--posts 1000 --comments 50000]` | 生成压测数据 |
| `pagella token create \| list \| revoke` | 管理 JSON 接口用的应用令牌（明文只在创建时显示一次） |
| `pagella import <路径> [--dry-run] [--author 登录名]` | 导入内容：自动识别 Pagella JSON、WordPress WXR、Typecho .dat、Markdown 文件或目录 |

### JSON 接口与导入

想从脚本、手机客户端或自动化流程发文章、管评论和用户、改站点设置，或者给别的程序提供免登录的只读数据，用 `/api/v1` 这组 JSON 接口，完整参考见 [docs/api-dev.md](docs/api-dev.md)。调用时带一个应用令牌：在后台「个人资料 → API 令牌」创建（要输当前密码确认，可设有效天数，0 表示不过期），或者命令行 `pagella token create --user admin --name 我的脚本`，也可以用现有令牌通过 `POST /api/v1/tokens` 自助再签一枚（同样要带当前密码复验），`GET /api/v1/tokens` 列出自己的令牌、`DELETE /api/v1/tokens/{id}` 撤销。令牌是 `pgl_` 开头加 64 位十六进制，**明文只在创建时显示一次**，数据库里只存哈希；忘了或怀疑泄露，到后台点撤销，或者执行 `pagella token revoke <编号>`，撤销后立刻失效。权限跟账号角色一致：管理员和编辑能读写全部内容，作者只能读写自己的文章，访客和未激活账号不能用；每个令牌每分钟最多 300 次请求，超了返回 429。目前接口包括：当前账号（`GET /api/v1/me`）；文章、页面与已注册自定义类型（`/api/v1/posts`，支持 `type` 过滤、`sticky`、`status=scheduled`）及修订历史（`GET /api/v1/posts/{id}/revisions`、`POST /api/v1/posts/{id}/revisions/{rid}/restore`）；评论（`/api/v1/comments`：管理员 / 编辑可列表、改状态与正文、删除，可写角色可提交并触发通知）；媒体（`/api/v1/media`：multipart 字段 `file` 或 JSON `{"data":"<base64>"}` 上传，可改 `title / alt / caption` 与删除）；分类、标签与自定义分类法（`/api/v1/metas` 支持 `parent_id` 层级与 `GET/PATCH/DELETE /api/v1/metas/{id}`）；注册表（`GET /api/v1/types`）；用户管理（`/api/v1/users` 完整 CRUD + `POST /api/v1/users/{id}/password` 改密，仅管理员，与后台共用全部校验与守卫：至少保留一名启用管理员、不能改自己角色/停用或删除自己，改密/停用/删除即踢会话并撤销其令牌）；站点选项（`/api/v1/options`，仅管理员，只暴露 / 只允许修改后台设置页同款白名单且 `GET` 隐藏敏感键）；免登录只读公开接口（`/api/v1/public/site|posts|posts/{id}|posts/{id}/comments|metas`，只给已发布未设密码的内容、已通过评论且不回邮箱/IP/UA，草稿/密码保护一律 404，含渲染后 `html`，每 IP 每分钟 300 次）；以及插件扩展路由（`/api/v1/ext/<plugin_id>/<path>`，插件声明 `api` 能力并挂 `api.route` 钩子即可响应）；鉴权文章正文存 Markdown，返回的 JSON 里不含渲染好的 HTML（公开只读接口则同时给 `html`）；自定义字段在条目里是 `fields` 对象（名称到字符串值，创建和修改时传入 `fields` 会整体替换，传 `null` 清空，不传则保持原值）；出错时统一返回 `{"error":{"code":"…","message":"…"}}`。；0.9.8 起另有管理面全量接口（以管理员为主）：仪表盘/审计/搜索/健康、主题与插件全套（zip 用 `zip_base64`）、导航小工具、备份恢复（须密码复验）与导入导出、个人安全（改密与两步验证开关须密码复验）、修订删除，细节见 [docs/api-dev.md](docs/api-dev.md) 2.10 节；0.9.9 起个人安全另有 WebAuthn 安全密钥绑定（`GET /api/v1/profile/webauthn`、注册两步须密码复验、删除自己的凭据），见该文档 2.11 节。

搬站用 `pagella import <路径>`：它会自己认出是哪种备份——Pagella 自己导出的 JSON、WordPress 导出的 WXR（`.xml`）、Typecho 的 `.dat` 备份、带 front-matter 的 Markdown 文件或整个目录。建议先用 `--dry-run` 看会导入多少条、跳过多少条，不写库；正式导入可加 `--author` 指定作者（默认第一位管理员）。已经有同 slug 文章会跳过不覆盖，同一份备份导两遍也不会出重复内容，评论的回复关系会保留。后台「工具」页也有导入框，粘贴同样几种格式的文本即可。WordPress 的图片等附件不会自动下载，需要另搬。Pagella 自己导出的 JSON 会带上自定义字段（`fields` 数组），导入时一并还原；修订历史只随数据库备份（`pagella backup` 或后台「立即备份」）保存，不进入 JSON 导出。

### 备份、重建与升级

`pagella backup` 用 `VACUUM INTO` 给 `blog.db` 做一份一致的副本，写到 `/opt/pagella/var/backups/`（一键脚本已经把它加进每日定时任务）。`pagella cache rebuild` 会清空进程内缓存，再把所有静态页重新生成一遍；`cache flush` 只清缓存。改了 `resources/` 里的模板或静态资源，执行一次 rebuild 就生效。

升级：Docker 部署把镜像标签换成新版本，再执行 `docker compose pull app && docker compose up -d app`；裸机部署替换二进制后执行 `pagella migrate`（可以重复跑，迁移前会自动备份成 `blog.db.bak`）。回滚步骤和旧卷名的迁移方法见 [UPGRADE.md](UPGRADE.md)，每个版本改了什么见 [CHANGELOG.md](CHANGELOG.md)。

### 主题与插件

主题就是 `resources/themes/<名称>/` 这个文件夹：一个 `theme.toml`，加上一些 MiniJinja 模板和静态资源，打成 zip 也能直接在后台上传。`theme.toml` 里定义的 settings 会自动变成后台的设置项，主题之间也能继承（子主题）。

插件放在 `resources/plugins/<id>/`，靠 `plugin.toml` 声明要挂哪些钩子。内置的 `read-count`、`comment-notify`、`code-copy`、`comment-guard` 跟 Pagella 在同一个进程里跑，默认都不启用，在后台插件页（或 `pagella plugin enable <id>`）启用即可，不可删除。第三方插件是外部进程，用 Python、Node.js、PHP、Shell 或任意可执行文件都能写：清单里写 `stream = true` 就启用常驻工作进程并复用（逐行 JSON 往返，空闲 120 秒回收，最多 4 个并发），不再每次调用都起进程，还能在处理请求时回调宿主的 KV / HTTP / 邮件接口；不写 `stream` 则保持旧行为——钩子每触发一次起一个子进程，单次一个 JSON，默认超时 2000ms，连续失败会熔断（连续失败就先停掉，不再往下调）。要注意进程插件没有沙箱，跑起来和普通程序权限一样，只装信得过的插件。WASM 插件的接口（`wit/pagella-plugin.wit`）已经定好了，但执行引擎还没接上。

0.8.1 把主题和插件扩展能力补齐了一块（仍然是单二进制、无 PHP，模板与插件只能通过受控接口访问数据）：

- **主题**：模板里新增 `query_posts` / `get_post` / `query_terms` / `get_terms` / `get_user` / `menu` / `theme_region` / `widget_area` 数据函数；后台「外观」多了「菜单」「小工具」「内容类型」页——菜单按行填「标签 | 链接」，小工具可给首页顶部 / 底部、侧栏、页脚勾选搜索、最新文章、分类、标签、归档或自定义 HTML；插件还能通过 `filter.theme_region` 往主题插槽里注入内容。默认主题已接上菜单、小工具，并在 `<head>` 输出 Open Graph / Twitter Card / JSON-LD。
- **插件**：新增 `filter.register`（声明自定义内容类型、字段、自定义分类法与周期任务）、`filter.admin_post_save`、`filter.theme_region`、`action.cron.task`、`api.route` 与 `lifecycle.install / upgrade / uninstall`，共 56 个钩子；新增 `api` 能力；常驻插件可回调宿主查询内容 / 术语 / 用户、读写术语与评论的扩展键值、安排计划任务以及发起 HTTPS 请求；卸载插件会先触发清理生命周期并删除其任务与选项。要让插件给内容加自定义类型，后台会自动出现「内容 → <类型名>」和 `/<base>/` 前台归档与单篇页。
- **内容与互动**：文章支持**定时发布**（`scheduled`，到点自动上线并重建静态页）和**置顶**；分类支持父子层级（分类页聚合后代文章）；新增作者归档 `/author/<slug>/`；后台评论可以改正文、以管理员身份回复（自动发通知邮件）；媒体可填标题 / 替代文本 / 说明；`[mail]` 支持配置 SMTP 真实发信（基于系统 `curl`，`notify_admin` / `notify_commenter` 两个开关，忘记密码也能发重置邮件）。
- **扩展市场**：后台「外观 → 扩展市场」读取 `[market] index_url`（默认仓库里的 `catalog/index.json`），列出可装的主题 / 插件、检查版本更新，并支持按地址安装 zip（校验 `sha256`，配置 `[market] public_key` 后还用 `openssl` 验证签名，缺校验一律拒绝）。这里只做签名 + 目录 + 更新提示，不是商业插件生态。
- **仍然不做**：多站点 / 多租户、商业插件市场、PHP 主题/插件直接执行；国际化（i18n）放在下一版本待办。

写主题、写插件，或者想从 WordPress / Typecho 搬过来，可以看 [docs/theme-dev.md](docs/theme-dev.md)、[docs/plugin-dev.md](docs/plugin-dev.md) 和 [docs/api-dev.md](docs/api-dev.md)（JSON 接口调用指南），里面有对照说明；最小的例子在 `examples/theme-mini` 和 `examples/plugin-demo`（常驻进程 + 回调示例）。评论广告过滤（对标 Akismet / SmartSpam）已内置为 `comment-guard`，启用即用；`examples/plugin-comment-guard` 是它的 Python 常驻写法参考。

### 构建与测试

项目是 Rust 2021 的工作区，一共 7 个 crate：`core`、`render`、`theme`、`plugin`、`plugin-sdk`、`web`、`cli`。在仓库根目录：

```bash
cargo build --release --bin pagella   # 编译出来的程序在 target/release/pagella
cargo test --workspace                # 跑单元测试
cargo clippy --workspace --all-targets -- -D warnings   # 静态检查（CI 同款）
bash scripts/e2e.sh                   # 端到端冒烟：起一个真实进程，用 curl 一项项验证
```

跑 `e2e.sh` 之前要先编译好二进制；也可以用 `PAGELLA_BIN` 指定程序路径、`PAGELLA_E2E_PORT` 指定端口（默认 18787）。加上 `--docker` 或 `--oneclick`，会多跑对应的部署冒烟测试。

### 限制

- 定位就是给个人用的单机单站博客，不做多站点、多租户、不接对象存储，也不做商业插件市场（「扩展市场」只是仓库里的 `catalog/index.json` 目录索引 + sha256 / 公钥验签 + 更新检查）；国际化尚未实现，列入待办。
- 图片处理用的是纯 Rust 的 `image` 库，暂时不支持 AVIF。进程插件没有沙箱，WASM 也还没接上。
- 静态页里的评论数是后台等 5 秒再重建的，刚发完评论，页面上的数字最多晚 5 秒左右才变。
- 发布版编译时开了 `panic = "abort"`，程序一出异常就退出，靠 systemd 或容器的重启策略拉起来。
- 数据库文件本身没加密，要保护数据得靠磁盘或数据卷加密。

## 版权与致谢

Copyright (c) 2026 Zime。本项目采用 GNU General Public License v3.0（GPL-3.0-only，全文见 `LICENSE`）：你可以自由使用、研究、修改和分发（包括商用）；如果对外分发本软件或修改版，需要以同样的许可开源、提供对应源代码，并保留版权和许可声明；软件按「现状」提供，不带任何明示或默示的担保。

用到的开源项目：Rust、Tokio、Axum、Tower、sqlx、SQLite（FTS5）、pulldown-cmark、syntect、ammonia、MiniJinja、moka、brotli、RustCrypto、image、zip、clap、serde、tracing、mimalloc，以及 Nginx、ngx_brotli、Docker、Debian、Let's Encrypt 和 Certbot。默认主题「纸墨」自带的两款字体 Fraunces 和 JetBrains Mono 使用 SIL Open Font License 1.1 授权。完整依赖列表见 `Cargo.lock`。
