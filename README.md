# Pagella

简体中文 | [English](README.en.md)

我写了一个博客程序，叫 Pagella。它是一整套用 Rust 写的程序，开源在 GitHub 上。装在自己的服务器上，用 Markdown 写文章，别人打开就是一个完整的博客站。前台、后台、命令行都在同一套程序里，数据放 SQLite，页面在服务端拼好，没有前端构建这一步。

| 项目 | 值 |
| --- | --- |
| 源码 | <https://github.com/izyw/pagella> |
| 语言 | Rust |
| 镜像 | `izyw/pagella:0.9.28`（应用 + Nginx 1.28 + ngx_brotli + HTTP/3 合一；另外 `latest` 指向同版） |
| 版本 | `0.9.28`（数据库 schema 11 · 主题接口 1 · 插件接口 1） |
| 许可 | GPL-3.0-only，见[版权与致谢](#版权与致谢) |

![Pagella 首页（默认主题「纸墨」，浅色）](docs/images/home.png)

装完以后，东西都在这一个目录里：`/opt/pagella`。

- `bin/pagella` 是程序本体：一整套用 Rust 写的代码最后编成一个文件，前台、后台、命令行都在里面，默认主题、后台资源和内置插件也嵌在里面，第一次启动时释放到 `resources/`。
- `var/blog.db` 是 SQLite 数据库，文章、评论、用户、选项都在里面；`var/` 下面还放静态页、媒体和备份。
- `resources/` 放主题和插件，内置的和自己传的都在同一处。
- `config/config.toml` 是配置。

用 Docker 的话只有一个镜像 `izyw/pagella`，应用和 Nginx 反代都在里面，HTTPS、Brotli 压缩、静态页直出，一条命令起一个完整站点。

## 先说快

Pagella 最在意的事只有一件：快。整套程序是用 Rust 写的，前后端又盯着性能磨了十几轮，所以放在最前面讲。

### 有多快

先看更新日志里的实测。同一台机器、同一份数据，模拟 1000 个人同时刷文章页，每秒能出 37,011 个页面；优化前是 22,227 个。最慢的那 1% 请求，从 78.6 毫秒降到 48.2 毫秒。500 个人同时提交评论，每秒能收 8,906 到 9,155 条；优化前是 6,800 到 7,135 条。还有一轮专治内存：很多人同时刷的时候，峰值内存降了 12% 到 31%，五个场景里最慢那 1% 的请求耗时降了 13% 到 23%。

日常打开一篇文章，我给自己定的目标是：打开的是提前生成好的网页文件时，服务器吐出的第一个字节不到 0.5 毫秒；进了程序、内存里正好存着这份页面的，99% 在 1 毫秒内返回；真要现场生成，99% 在 10 毫秒内出来（单核）；程序平时占约 112 MB 内存，启动一次不到 100 毫秒。

0.5 毫秒是什么概念？人眨一下眼要 0.1 到 0.4 秒，眨眼的工夫，它已经能回应好几百回了。

目标是在自家一台机器上定的（Docker 默认配置、1000 篇文章、5 万条评论），实测也是在这套环境里跑的；不是第三方测评，换个环境不作数。更新日志里有十几个版本都摆着优化前后的对照。

### 为什么这么快

一半靠底子，一半靠设计。

底子是 Rust。它编译成机器码直接跑：不需要 PHP、Python 那样的解释器，也没有垃圾回收在人多的时候突然停一下收内存。内存占得少，平时 112 MB 上下；启动快，不到 100 毫秒；人一多，延迟也不容易抖。从网页、接口、后台到命令行都是这一套程序，不用另装运行时。上面那组 1000 个人同时刷的数据，就是这套 Rust 程序跑出来的。

设计上就一句话：能提前做的事，全提前做了。

博客有个便宜好占：写的人少，看的人多；一篇公开文章，一万个人看到的都是同一页。既然每次都一样，就没必要每来一个人都从头算一遍。

所以 Markdown 转网页、代码高亮、过滤不安全的标签、生成摘要、顺手把搜索要用的索引建好，这些活都在你点发布（或保存）的那一下做完；同时把文章页、首页、分类页、标签页、归档页和独立页面写成现成的网页文件，还提前压好一份。访客来了，门口的 Nginx 直接把这个文件递出去，连 Pagella 程序都不用叫醒。请求根本到不了程序，也就不会拖慢它。

网址后面带问号的、带着登录状态来的、搜索、RSS / Atom 订阅、翻页第二页往后，还有后台，这些请求还是得交给程序。但程序手里也有准备：内存里存着现成的页面和压缩版（默认最多 64 MB），有就直接拿；内容没变就回一句「没变」，浏览器继续用手里那份，不重传；默认主题还会让访客的浏览器留一份本地副本，第二次来，页面直接从本地打开，网络在后台慢慢更新。

真正的数据在数据库里，静态文件只是发布时顺手抄的一份。哪一页的文件丢了、旧了，顶多这一次现场生成，不会让访客看到报错页面。

插件也不拖后腿。内容过滤只在保存时跑一次，结果直接存进数据库；访客看文章时，一个插件都不调用。

浏览器那头也一起抠了：页面要用的样式直接写在页面里，脚本文件压得很小，点链接换页不整页刷新，还没点就先悄悄把下一页取回来；长文分块显示，图片先把宽高占好再加载，页面不会跳来跳去。这些文件服务器内存里也留着一份，不用每次去读硬盘。

### 快了有什么好处

对读者来说最直接：点开就有，手机信号一般也几乎不用等；点下一篇，页面已经先取回来了。回访的文章打开跟本地文件差不多，断网也能看之前翻过的页。

对写博客的人来说，省事也省钱：程序本体就一个文件，不用配 PHP 版本、装一堆扩展；同样的文章和评论量，一台便宜的 VPS 就扛得住，不必为了页面打开快，再去配 Redis、装页面缓存插件、套一层 CDN。文章要是被转发、被搜索引擎一口气抓几千页，或者很多人同时点进来，顶在前面的是现成的网页文件，程序不容易被压垮。

还有一点：快没靠砍功能换。草稿、定时发布、评论、搜索、后台、接口都在，只是把看文章这条最常走的路，单独拎出来做快了。

说到底就一句：打开快，翻页快，人多也快。

![Pagella 架构与一次首页请求](docs/images/architecture.svg)

## 为什么又造一个

轮子确实够多了。博客这两条路我都走过。

一条是 WordPress 这样的动态博客。我第一个博客就是自己装 WordPress 搭的，传到一个便宜虚拟主机上，点几下就能写。这些年它越长越大：PHP、MySQL、一堆插件；嫌慢，装缓存插件；缓存插件不够，上 Redis；还不行，上 CDN。一个没几个人看的个人博客，要伺候一整套东西，说不过去。它还隔一阵爆一个插件漏洞，不升级不行，升了又怕哪个插件不兼容。

另一条是 Hugo、Hexo 这样的静态博客。本地写完 Markdown，跑一条命令生成，传上去。快，便宜，丢哪儿都能跑。但它是个工具，不是个站：没有后台，评论和搜索得另找办法；改个错字，要回电脑上重新生成、重新上传。想在手机上改稿？基本别想。

我想要的是两边的好处：写的时候像动态博客，有人来看的时候像静态站。

## 它能干什么

### 写文章

**1、Markdown 是主格式。** 草稿、定时发布、私密、置顶、分类、标签都有；每篇能加自定义字段（名称到值的键值对，主题模板里用 `post.fields` 读）；每改一次自动留一版修订，能回滚到任意一版，每篇最多保留 50 条。

**2、链接和搜索。** 文章链接既能设整站模板，也能给单篇单独指定，改过地址旧链接自动 301。站内搜索用 SQLite FTS5 的 trigram 分词，就是按连续三个字符切词，对中文友好。RSS、Atom 和 sitemap 自动输出。

**3、评论和图片。** 评论要审核，可以嵌套回复。上传的图片自动生成五档缩略图，还能转 WebP（libwebp 编码）——后台站点设置的「图片压缩档位」可选四档：**原图**（不压缩）、**无损**（WebP 无损）、**有损 Q90**、**有损 Q80**（微损压缩），设置页直接列出各档的压缩比与画质效果说明。原图档封面/正文直接使用上传原图；无损档把 PNG 压为无损 WebP（正文 JPEG/WebP 留原图避免变大）；Q90/Q80 会把缩略图和正文内图片自动改写为对应质量的 WebP 派生 URL，正文图片还会按屏宽输出多档 `srcset` 自动选图；GIF 和 SVG 保留原文件，SVG 不生成缩略图。SVG 上传会先过安全检查，带脚本这类主动内容的直接拒绝。

### 后台、账号和接口

**4、后台。** 前台和后台在同一个进程里，页面服务端直接拼好，没有前端构建。文章、页面、自定义类型、评论和媒体库都支持按需开启的批量操作（工具栏点「批量操作」进入，可改状态、置顶、清空元数据、删除等）；文章、页面、自定义类型和评论列表带「每页 X 条」切换；媒体库可在卡片与列表两种显示方式间切换。

**5、账号和安全。** 账号分管理员、编辑、作者、访客四种角色。登录支持 TOTP 两步验证（后台绑定页直接显示二维码，用验证器 App 扫一扫即可绑定，也保留手动输入密钥）和 WebAuthn 安全密钥（YubiKey、Windows Hello、手机通行密钥；密码过了还要过密钥才进后台）。

**6、接口和搬家。** 用应用令牌走 `/api/v1` 的 JSON 接口，能发文章、管评论、传媒体、改设置。搬站支持 WordPress WXR、Typecho `.dat`、带 front-matter 的 Markdown 和 Pagella 自己导出的 JSON；WordPress 的图片不会自动搬，得自己弄。

### 主题和插件

**7、主题。** 自带两套：「纸墨」是默认，跟着系统的深浅色走，单栏，手机上也能看；Paper 2 是双栏，侧栏吸顶，换页不整页刷新，还支持链接预取，没有封面的文章会自动生成一张，封面图按屏幕宽度自动选合适尺寸（手机省流量、桌面更清晰）。主题就是 `resources/themes/<名称>/` 里一个文件夹，`theme.toml` 加 MiniJinja 模板和静态资源；MiniJinja 跑在沙箱里，只能做模板该做的事。可以写子主题，只放和父主题不一样的文件；打包成 zip 能从后台上传。字体都在本地，打开页面不请求任何外部服务。

**8、插件。** 内置四个：阅读数、评论通知、代码复制、评论过滤，默认都不开。第三方插件可以用任何语言写，Pagella 把它当外部进程调用。

## 安装

动手前备好：一台 x86_64 的 Linux VPS（裸机与 Docker 方式均支持 Ubuntu 24.04、Debian 12 / 13），一个已经解析到它的域名，80 和 443 端口放行（想直连源站用 HTTP/3 还需放行 UDP 443；站点在 Cloudflare 后面时，浏览器 HTTP/3 由边缘节点提供）。8787 不要对外开放。80 / 443 被别的程序占了，可以改用自定义端口，见方式二。

三种方式挑一种：

| 方式 | 要 Docker 吗 | 一条命令 | 适合谁 |
| --- | --- | --- | --- |
| 方式一：裸机一键安装 | 不要 | `deploy/native/get-native.sh` | 全新 VPS、新手首选：脚本自动装 Nginx / Certbot、申请证书、启用 443 |
| 方式二：Docker 一键安装 | 脚本会装 | `deploy/docker/get.sh` | 想跑在 Docker 里：一个镜像里是应用加 Nginx |
| 方式三：已有 Docker 手动运行 | 要已有 Docker | `docker run` / `docker compose` | 已经装好 Docker，想直接拉官方镜像 |

### 方式一：裸机一键安装（不用 Docker，推荐新手）

在全新 VPS 的终端里跑这一条，接下来脚本一项一项问，直接回车取默认值：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
```

脚本做的事：

1. 查最新的 Release，下载发布包（优先体积小的 `.tar.xz`，本机没有 `xz` 就自动换 `.tar.gz`），校验 SHA256；
2. 问站点域名、ACME 证书邮箱、站点名、管理员用户名和密码、时区；
3. 装系统组件（Nginx、Certbot、cron；Debian / Ubuntu 源里提供 Nginx Brotli 动态模块时一并装上，缺包则回退 gzip）；
4. 建 `pagella` 用户，把程序装到 `/opt/pagella`，初始化配置、数据库和管理员；
5. 起 systemd 服务 `pagella`，只监听 `127.0.0.1:8787`；
6. 写 Nginx 配置 `/etc/nginx/conf.d/pagella.conf`，先用 HTTP 80 验证；探测 Nginx 能力生成 `/etc/nginx/snippets/pagella-{brotli,http3-*,https-listen,tls-curves}.conf`：Brotli 可用即启用 Brotli / `.br` 静态直出，编译带 `--with-http_v3_module` 即启用 QUIC 443 + `Alt-Svc`（支持 `quic_gso` 时一并启用 GSO），Nginx ≥1.25.1 使用现代 `http2 on;` 写法，OpenSSL 支持 `X25519MLKEM768` 时显式启用 TLS 1.3 后量子混合组（回退 X25519 / P-256）；
7. 用 certbot webroot 自动申请 Let's Encrypt 证书，切到 443 HTTPS（80 自动跳 443）；
8. 配每日备份、证书自动续期、ufw（激活了才动）和内核网络调优；
9. 自检，打印访问地址、后台地址、管理员账号和初始密码。

全程不用 Docker，也不用自己装 Nginx、改配置。

想提前填好或者无人值守，在 `--` 后面加选项：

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

环境变量写在 `sudo` 后面：`PAGELLA_VERSION` 指定版本；`PAGELLA_DRY_RUN=1` 只下载、校验、解压并打印，不真正安装。退出码：`0` 成功；`1` 预检、安装或应用没就绪；`2` 站点 HTTP 已经能访问但证书或 HTTPS 验证失败（这时 `http://域名/` 仍可访问，确认 DNS 和 80 端口后重跑即可，数据不会丢）。重跑是幂等的：保留已有的 `/opt/pagella/{config,usr,var}` 数据和管理员账号。

也可以把发布包下载解压，在包根目录跑 `sudo bash deploy/native/install.sh`，效果一样。发布页给两个包：`pagella-<版本>-linux-x86_64.tar.xz`（约 5.3 MB，推荐）和 `.tar.gz`（约 7.3 MB，给没有 `xz` 的老系统），解压分别是 `tar xJf` 和 `tar xzf`。

### 方式二：Docker 一键安装（脚本会自己装 Docker）

同样一条命令，终端会逐项问站点域名、是否申请证书、HTTP / HTTPS 端口、ACME 证书邮箱、站点名、管理员账号密码、时区（每项都有方括号默认值，回车就行）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/docker/get.sh | sudo bash
```

脚本依次：查最新 Release → 下载发布包（优先 `.tar.xz`，没 `xz` 就换 `.tar.gz`）并校验 SHA256 → 解压到 `/opt/pagella-docker` → 装 Docker（已经有了就跳过）→ 问域名、是否申请证书、端口、邮箱、站点名、管理员账号密码、时区 → 生成 `.env` → 拉镜像 `izyw/pagella`（应用和 Nginx 在同一个镜像里）→ 起容器，等健康检查过 → 申请 Let's Encrypt 证书并切到 HTTPS（选 `n` 不申请就只起 HTTP）→ 加每日备份和证书续期的定时任务 → 打印访问地址和初始密码。

中途某步填错或者失败了，原样重跑同一条命令。脚本检测到已有 `/opt/pagella-docker`，会重新下载目标版本，把 `deploy/` 脚本、Nginx 模板和 `docker-compose.yml` 更新进去（保留 `.env`、`certbot/` 和数据卷），再继续。终端会先问已有 `.env` 是**沿用(k)** 还是**重填并覆盖(o，旧文件备份为 `.env.bak.<时间戳>`)**；选沿用、而旧 `.env` 没记端口（0.9.1 之前的版本）时，会现场确认端口，默认端口被占了会自动重问。

**80 / 443 被别的程序占了（比如机器上已经有 1Panel 的 OpenResty）**：交互问端口时直接填空闲的，或者在命令行里给：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/docker/get.sh | sudo bash -s -- --http-port 8080 --https-port 8443 --no-cert
```

之后由你自己的外部反代转到 `127.0.0.1:8080`。要申请 Let's Encrypt 证书，HTTP-01 验证仍然要求公网 80 能访问 `/.well-known/acme-challenge/`，也就是外部反代要把域名的 80 上这个 ACME 路径转到 `HTTP_PORT`，申请成功后 HTTPS 转发到 `HTTPS_PORT`。做外部反代时可以用 `--public-url https://你的域名` 覆盖站点对外地址。

想提前填好或者无人值守，在 `--` 后面加：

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

环境变量写在 `sudo` 后面：`PAGELLA_VERSION` 指定版本；`PAGELLA_INSTALL_DIR` 指定安装目录（默认 `/opt/pagella-docker`）；`PAGELLA_DRY_RUN=1` 只下载、校验、解压和打印，不落位也不安装。退出码：`0` 成功；`1` 环境、参数或校验没过，或者应用没就绪；`2` 站点起来了但证书或 HTTPS 验证失败（这时 HTTP 能访问）；`3` 镜像拉取失败。以后想升级或改配置，到安装目录执行 `sudo bash deploy/setup.sh --reconfigure`。数据迁移看 [UPGRADE.md](UPGRADE.md)。

机器上已经有 Docker 了：`…get.sh | sudo bash -s -- --skip-docker-install`，跳过装 Docker，其余照常。

### 方式三：已经装好 Docker，直接拉官方镜像

只想先看看效果：一个容器，应用和 Nginx 都在里面，映射到 8080，不占 80 端口也不申请证书：

```bash
docker run -d --name pagella --restart unless-stopped \
  -p 8080:80 \
  -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8080 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.9.28
```

第一次启动会自动建库、建管理员（用户名 `admin`）。浏览器打开 <http://127.0.0.1:8080>，后台在 `/admin`。

正式 HTTPS 站点用 Compose。在解压出来的发布包目录里：

```bash
curl -fsSLO https://github.com/izyw/pagella/releases/download/v0.9.28/pagella-0.9.28-linux-x86_64.tar.xz
tar xJf pagella-0.9.28-linux-x86_64.tar.xz && cd pagella-0.9.28-linux-x86_64
cp deploy/.env.example .env && chmod 600 .env
# 编辑 .env：DOMAIN、PUBLIC_URL、ACME_EMAIL、PAGELLA_INIT_ADMIN_PASS（必须替换示例值，至少 12 位）
docker compose up -d app                    # 起容器（Pagella + Nginx），Nginx 先以 HTTP 在 80 端口服务
docker compose exec -T app pagella health   # 期望 {"status":"ok",...}
# 需要 HTTPS（域名已解析到本机、80 端口可公网访问）：
docker compose --profile certbot run --rm certbot
sed -i 's|^NGINX_CONF=.*|NGINX_CONF=nginx-https.conf.tmpl|' .env
docker compose up -d app
```

`.env` 里还能填 `PAGELLA_INIT_SITE_NAME`、`PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL`、`PAGELLA_INIT_TIMEZONE`。初始化只做一次：第一次启动，而且 `/opt/pagella/config/config.toml` 还不存在的时候。

**卸载**：裸机安装执行 `sudo /opt/pagella/bin/uninstall.sh`（默认只删程序 `/opt/pagella/bin`，保留 `/opt/pagella` 下的 `config/`、`resources/`、`var/`；加 `--purge` 连整个安装根一起删）；Docker 部署在安装目录执行 `docker compose down`（加 `-v` 连数据卷一起删）。

## 配置与路径

| 位置 | 内容 |
| --- | --- |
| `/opt/pagella/bin/pagella` | 程序本体（内置主题 / 插件 / 后台资源已经嵌进去） |
| `/opt/pagella/config/config.toml` | 主配置（`--config` 或 `PAGELLA_CONFIG` 可以改路径） |
| `/opt/pagella/resources/themes/`、`/opt/pagella/resources/plugins/` | 主题与插件：内置版第一次启动释放到这儿，自己上传和改的也在同一目录（升级会保留改过的文件） |
| `/opt/pagella/var/blog.db` | SQLite：正文、评论、用户、选项、全文索引 |
| `/opt/pagella/var/static/` | 静态页：目录式是 `<路径>/index.html`，文件式是 `<路径>/<名称>.html`，各带一份 `.br` |
| `/opt/pagella/var/media/` | 上传的图片和缩略图 |
| `/opt/pagella/var/backups/` | `pagella backup` 的输出（主题文件修改前的备份在它下面的 `theme/`） |

不想动配置文件的话，大部分配置项都能用 `PAGELLA__<SECTION>__<KEY>` 这样的环境变量覆盖（比如 `PAGELLA__SERVER__TRUST_PROXY=true`）。优先级从高到低：环境变量、配置文件、默认值。Pagella 默认只监听 `127.0.0.1:8787`，本来就是留给反向代理转的。

## 永久链接

后台「设置」里能改文章链接模板。可用的变量：`{slug}`（文章别名）、`{id}`、`{year}` / `{month}` / `{day}`（按站点时区）、`{category}`（第一个分类，没有就用 `uncategorized`）。模板以 `/` 结尾是目录式，比如 `/{year}/{month}/{slug}/`；以 `.html` 结尾是文件式，比如 `/{category}/{slug}.html`。

某篇文章想用别的链接，在编辑页填「自定义链接」就盖过模板。独立页面固定是 `/<别名>/`。改了地址之后，旧链接自动 301 到新地址，不用自己配跳转。

## 命令行

| 命令 | 作用 |
| --- | --- |
| `pagella --version` | 版本号，以及 schema / theme-api / plugin-api 的版本 |
| `pagella install` | 生成配置、建库、创建管理员（支持 `--non-interactive`） |
| `pagella migrate` | 执行数据库迁移，可重复跑，迁移前自动备份 |
| `pagella serve [--bind ADDR]` | 启动 HTTP 服务 |
| `pagella health` | 请求 `/healthz` 探活 |
| `pagella backup [--keep N]` | 用 `VACUUM INTO` 生成一致性备份；`--keep N` 只保留最近 N 份 `blog-*.db` 备份（`pre-migrate-*` / `pre-restore-*` 手工留底不动）；一键脚本的每日定时任务带 `--keep 14` |
| `pagella cache rebuild \| flush` | 重建全部静态页并预热 / 只清空进程内缓存 |
| `pagella derived gc [--dry-run] [--keep-days N]` | 清理未被当前静态页引用的派生图缓存（保留最近 N 天内的孤儿；派生图可按需重生，不影响原图/数据库） |
| `pagella user add \| passwd \| list` | 维护管理员账号 |
| `pagella theme list \| check \| activate` | 检查、列出和切换主题 |
| `pagella plugin list \| enable \| disable \| install \| remove` | 插件的查看、启停、从 zip 安装与删除（内置插件不可删除） |
| `pagella seed [--posts 1000 --comments 50000]` | 生成压测数据 |
| `pagella token create \| list \| revoke` | 管理 JSON 接口用的应用令牌（明文只在创建时显示一次） |
| `pagella import <路径> [--dry-run] [--author 登录名]` | 导入内容：自动识别 Pagella JSON、WordPress WXR、Typecho .dat、Markdown 文件或目录 |

## JSON 接口与导入

想从脚本、手机客户端或者自动化流程发文章、管评论和用户、改站点设置，或者给别的程序提供免登录的只读数据，用 `/api/v1`。完整参考见 [docs/api-dev.md](docs/api-dev.md)。

### 令牌

后台「个人资料 → API 令牌」建一枚（要输当前密码确认，可设有效天数，0 表示不过期），或者命令行 `pagella token create --user admin --name 我的脚本`。也能拿现有令牌调 `POST /api/v1/tokens` 再签一枚，同样要密码复验；`GET /api/v1/tokens` 列出自己的，`DELETE /api/v1/tokens/{id}` 撤销。

令牌是 `pgl_` 开头加 64 位十六进制，**明文只在创建时显示一次**，数据库里只存哈希。忘了或者怀疑泄露，到后台点撤销，或者 `pagella token revoke <编号>`，立刻失效。每个令牌每分钟最多 300 次请求，超了返回 429。

权限跟账号角色一致：管理员和编辑能读写全部内容，作者只能读写自己的文章，访客和未激活账号不能用。

### 接口

- 当前账号：`GET /api/v1/me`。
- 文章、页面和已注册的自定义类型：`/api/v1/posts`（支持 `type` 过滤、`sticky`、`status=scheduled`）；修订历史 `GET /api/v1/posts/{id}/revisions`，回滚 `POST /api/v1/posts/{id}/revisions/{rid}/restore`。
- 评论：`/api/v1/comments`。管理员和编辑能列表、改状态和正文、删除；可写角色能提交并触发通知。
- 媒体：`/api/v1/media`。multipart 字段 `file` 或 JSON `{"data":"<base64>"}` 上传，能改 `title` / `alt` / `caption`、删除。
- 分类、标签和自定义分类法：`/api/v1/metas`，支持 `parent_id` 层级，`GET/PATCH/DELETE /api/v1/metas/{id}`。
- 注册表：`GET /api/v1/types`。
- 用户管理：`/api/v1/users`，完整 CRUD，另有 `POST /api/v1/users/{id}/password` 改密；只有管理员能用。跟后台用同一套校验：至少留一名启用的管理员，不能改自己的角色、停用或删除自己；改密、停用、删除会踢掉会话并撤销令牌。
- 站点选项：`/api/v1/options`，只有管理员，只暴露、也只允许改后台设置页同款的那份白名单，`GET` 会藏掉敏感键。
- 免登录只读公开接口：`/api/v1/public/site|posts|posts/{id}|posts/{id}/comments|metas`。只给已发布、没设密码的内容和审核通过的评论，不回邮箱、IP、UA；草稿和密码保护的一律 404；返回里带渲染好的 `html`；每 IP 每分钟 300 次。
- 插件扩展路由：`/api/v1/ext/<plugin_id>/<path>`，插件声明 `api` 能力并挂上 `api.route` 钩子就能响应。

鉴权接口返回的文章正文还是 Markdown，JSON 里不带渲染后的 HTML（公开只读接口会给 `html`）。自定义字段在条目里叫 `fields`，是名称到字符串值的对象；创建和修改时传 `fields` 会整体替换，传 `null` 清空，不传就保持原值。出错统一回 `{"error":{"code":"…","message":"…"}}`。

0.9.8 把后台管理要用的接口也补全了：仪表盘、审计、搜索、健康检查，主题与插件全套操作（zip 用 `zip_base64`），导航小工具，备份恢复（要密码复验）和导入导出，个人安全（改密、开关两步验证也要密码复验），删除修订。0.9.9 加了 WebAuthn 安全密钥绑定：`GET /api/v1/profile/webauthn`，注册两步要密码复验，能删自己的凭据。细节在 [docs/api-dev.md](docs/api-dev.md) 的 2.10 和 2.11 节。

### 从别的博客搬

`pagella import <路径>` 自己认格式：Pagella 导出的 JSON、WordPress 的 WXR（`.xml`）、Typecho 的 `.dat`、带 front-matter 的 Markdown 文件或目录。先加 `--dry-run` 看会导入多少、跳过多少，不写库；正式导入可以加 `--author` 指定作者（默认第一位管理员）。

已有同 slug 的文章会跳过，不覆盖；同一份备份导两遍也不会出重复内容；评论的回复关系保留。后台「工具」页也有导入框，粘贴同样几种格式的文本就行。WordPress 的图片等附件不会自动下载，要另搬。Pagella 自己导出的 JSON 会带自定义字段（`fields` 数组），导入时一并还原；修订历史只跟数据库备份走（`pagella backup` 或后台「立即备份」），不进 JSON 导出。

## 备份、重建与升级

`pagella backup` 用 `VACUUM INTO` 给 `blog.db` 做一份一致的副本，写到 `/opt/pagella/var/backups/`（一键脚本已经把它放进每日定时任务）。`pagella cache rebuild` 清空进程内缓存，再把所有静态页重新生成一遍；`cache flush` 只清缓存。改了 `resources/` 里的模板或静态资源，跑一次 rebuild 就生效。

升级：Docker 部署把镜像标签换成新版本，再 `docker compose pull app && docker compose up -d app`；裸机部署替换二进制后执行 `pagella migrate`（能重复跑，迁移前自动备份成 `blog.db.bak`）。回滚步骤和旧卷名的迁移方法看 [UPGRADE.md](UPGRADE.md)，每个版本改了什么看 [CHANGELOG.md](CHANGELOG.md)。

## 主题与插件

主题就是 `resources/themes/<名称>/` 里一个文件夹：一个 `theme.toml`，加一些 MiniJinja 模板和静态资源。`theme.toml` 里定义的 settings 会自动变成后台的设置项；主题能继承，子主题只放和父主题不一样的文件。打包成 zip 能直接从后台上传，`pagella theme new` 能生成脚手架。

插件放 `resources/plugins/<id>/`，用 `plugin.toml` 声明要挂哪些钩子。内置五个：`read-count`、`comment-notify`、`code-copy`、`comment-guard`、`backup-mail`（每日定时把数据库 / 媒体 / 程序备份打包分卷，先保留本机 `var/backups/backup-mail/`，再经 Cloudflare Email Sending 或 SMTP 发送，每次备份只发一封邮件；未配置邮件通道也能本机备份），跟 Pagella 在同一个进程里跑，默认都不启用，不能删除；在后台插件页或者 `pagella plugin enable <id>` 启用。

第三方插件是外部进程，Python、Node.js、PHP、Shell 或者任何可执行文件都能写。清单里写 `stream = true` 就起常驻工作进程复用（逐行 JSON 往返，空闲 120 秒回收，最多 4 个并发），还能在请求处理时回调宿主的 KV、HTTP、邮件接口；不写就还是老样子，钩子每触发一次起一个子进程，单次一个 JSON，默认超时 2000 ms，连续失败会熔断，不再往下调。进程插件没有沙箱，权限和普通程序一样，只装信得过的。WASM 插件的接口（`wit/pagella-plugin.wit`）已经定好，执行引擎还没接上。

0.8.1 给主题和插件补了一大块能力（还是单套 Rust 程序，没有 PHP，模板和插件只能通过受控接口拿数据）：

- **主题**：模板里多了 `query_posts`、`get_post`、`query_terms`、`get_terms`、`get_user`、`menu`、`theme_region`、`widget_area` 这些数据函数。后台「外观」多了「菜单」「小工具」「内容类型」页：菜单按行填「标签 | 链接」，小工具能给首页顶部 / 底部、侧栏、页脚勾搜索、最新文章、分类、标签、归档或自定义 HTML。插件还能用 `filter.theme_region` 往主题插槽里塞内容。默认主题接上了菜单和小工具，`<head>` 里输出 Open Graph、Twitter Card 和 JSON-LD。
- **插件**：加了 `filter.register`（声明自定义内容类型、字段、自定义分类法和周期任务）、`filter.admin_post_save`、`filter.theme_region`、`action.cron.task`、`api.route`、`lifecycle.install / upgrade / uninstall`，一共 56 个钩子；新增 `api` 能力。常驻插件能回调宿主查内容、术语、用户，读写术语和评论的扩展键值，排计划任务，发起 HTTPS 请求。卸载时先跑清理生命周期，再删它留下的任务和选项。插件注册的自定义内容类型，后台会自动出现「内容 → <类型名>」，前台也有 `/<base>/` 归档和单篇页。
- **内容和互动**：定时发布（`scheduled`，到点自动上线并重建静态页）、置顶；分类支持父子层级（分类页聚合后代文章）；多了作者归档 `/author/<slug>/`；后台评论能改正文，能以管理员身份回复（自动发通知邮件）；媒体能填标题、替代文本、说明；`[mail]` 配 Cloudflare Email Sending（`provider = "cloudflare"`，无需 SMTP 服务器）或 SMTP 真发信（`notify_admin` / `notify_commenter` 两个开关，忘记密码也能发重置邮件）。
- **扩展市场**：后台「外观 → 扩展市场」读 `[market] index_url`（默认是仓库里的 `catalog/index.json`），列出能装的主题 / 插件、检查更新，能按地址装 zip（校验 `sha256`，配了 `[market] public_key` 还用 `openssl` 验签名，缺校验一律拒绝）。就是个带签名的目录加更新提示，不是商业插件生态。

写主题、写插件，或者想从 WordPress / Typecho 搬过来，看 [docs/theme-dev.md](docs/theme-dev.md)、[docs/plugin-dev.md](docs/plugin-dev.md)、[docs/api-dev.md](docs/api-dev.md)。最小的例子在 `examples/theme-mini` 和 `examples/plugin-demo`（常驻进程加回调）。评论广告过滤（对标 Akismet / SmartSpam）内置成了 `comment-guard`，开了就用；`examples/plugin-comment-guard` 是它的 Python 常驻写法。

## 构建与测试

Rust 2021 的工作区，7 个 crate（153 个 Rust 源文件，约 4.4 万行）：`core`、`render`、`theme`、`plugin`、`plugin-sdk`、`web`、`cli`。在仓库根目录：

```bash
cargo build --release --bin pagella   # 编译好的程序在 target/release/pagella
cargo test --workspace                # 单元测试
cargo clippy --workspace --all-targets -- -D warnings   # 静态检查（CI 同款）
bash scripts/e2e.sh                   # 端到端冒烟：起一个真实进程，用 curl 一项项验证
```

跑 `e2e.sh` 之前先把二进制编译好。可以用 `PAGELLA_BIN` 指定程序路径、`PAGELLA_E2E_PORT` 指定端口（默认 18787）。加 `--docker` 或 `--oneclick` 会多跑对应的部署冒烟。

## 它不做什么

- 定位就是给个人用的单机单站博客。不做多站点、多租户，不接对象存储，不做商业插件市场（「扩展市场」只是个目录索引加验签），也不直接跑 PHP 主题和插件。
- 国际化还没做，放在下一版待办。
- 图片处理用纯 Rust 的 `image` 库，暂时不支持 AVIF。
- 插件没有沙箱；WASM 插件只有接口，引擎还没接上。
- 静态页里的评论数是后台等 5 秒再重建的，刚发完评论，页面上的数字最多晚 5 秒左右才变。
- 发布版编译开了 `panic = "abort"`，程序一出异常就退出，靠 systemd 或容器重启策略拉起来。
- 数据库文件本身不加密，要保护数据只能靠磁盘或数据卷加密。

要是想做多站点、会员付费、几百个插件拼出来的站，WordPress 还在那儿，Pagella 不跟它抢。

## 仓库

仓库是 2026 年 12 月 16 日建的，几天里发了 45 个版本。别学这个手速，是 AI 敲的键盘：我出主意、看结果，它写代码、跑测试。Star 现在是 0 个，也正常；写博客的人本来就少，肯自己买服务器折腾博客的更少。

觉得合适，装一个试试；觉得哪里不对，提 Issue，或者自己改，GPLv3 允许。

## 版权与致谢

Copyright (c) 2026 Zime。本项目用 GPL-3.0-only（GNU General Public License v3.0，全文见 `LICENSE`）：你可以自由使用、研究、修改和分发，包括商用；对外分发本软件或修改版时，要以同样的许可开源、给出对应源代码，并保留版权和许可声明。软件按「现状」提供，不带任何明示或默示的担保。

用到的开源项目：Rust、Tokio、Axum、Tower、sqlx、SQLite（FTS5）、pulldown-cmark、syntect、ammonia、MiniJinja、moka、brotli、RustCrypto、image、zip、clap、serde、tracing、mimalloc，以及 Nginx、ngx_brotli、Docker、Debian、Let's Encrypt 和 Certbot。默认主题「纸墨」自带的两款字体 Fraunces 和 JetBrains Mono 用 SIL Open Font License 1.1 授权。完整依赖列表见 `Cargo.lock`。
