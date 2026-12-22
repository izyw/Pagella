# Pagella

Pagella 是一个开源的博客引擎：一个 Rust 程序 + 一个 SQLite 数据库，单机就能跑起完整的博客站点，前后台、评论、搜索、RSS 都在里面。

- 源码与完整文档：<https://github.com/izyw/pagella>
- 更新记录：<https://github.com/izyw/pagella/blob/main/CHANGELOG.md>

## 这个镜像里有什么

一个镜像就是完整站点，不用再单独拉反代镜像：

- `/usr/local/bin/pagella`：前台、后台、命令行三合一的应用二进制
- Nginx 1.28.0 + ngx_brotli 动态模块 + HTTP/3：负责 HTTPS、压缩与静态页直出（普通访客命中静态页不进 Pagella 进程）
- 安装根 `/opt/pagella`：`bin/pagella` 程序本体（默认主题「纸墨」、后台资源与 4 个内置插件 `read-count`、`comment-notify`、`code-copy`、`comment-guard` 均嵌在二进制里，先启动释放到 `usr/`，插件默认都不启用）
- `/etc/nginx/templates/`：Nginx 主配置与 HTTP / HTTPS 两份 server 模板（由容器入口脚本按 `NGINX_CONF` 自动渲染）
- 配置目录 `/opt/pagella/config`（`config.toml`），**数据目录 `/opt/pagella/var`**（`blog.db`、`static/`、`media/`、`backups/`），`/opt/pagella/resources` 放主题与插件
- Pagella 只监听 `127.0.0.1:8787`（回环），对外由同容器内的 Nginx 监听 80 / 443

> 0.6.7 之前另有配套反代镜像 `izyw/pagella-web`，已并入本镜像并删除（不再提供）；请从 0.6.7 起的单镜像部署。

## 快速试跑：一个容器（HTTP，映射到 8080）

```bash
docker pull izyw/pagella:0.9.25

docker run -d --name pagella --restart unless-stopped \
  -p 8080:80 \
  -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8080 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.9.25
```

第一次启动会自动建库、建管理员（用户名 `admin`）。浏览器打开 <http://127.0.0.1:8080>，后台在 `/admin`。

`PAGELLA_INIT=1` 只在 `/opt/pagella/config/config.toml` 还不存在时生效；没有它，首次启动会提示未初始化并退出，不会悄悄用默认配置跑起来。

## 正式部署：HTTPS

下面以 `~/pagella` 为工作目录、`blog.example.com` 为域名（域名已解析到本机、80/443 可公网访问），换成你自己的即可。

**1. 准备目录**

```bash
mkdir -p ~/pagella/certbot/conf ~/pagella/certbot/www
chmod 700 ~/pagella/certbot/conf && chmod 755 ~/pagella/certbot/www
```

**2. 先以 HTTP 启动**（80 端口同时承载 ACME 验证）

```bash
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var \
  -v ~/pagella/certbot/conf:/etc/letsencrypt:ro \
  -v ~/pagella/certbot/www:/var/www/certbot:ro \
  -e DOMAIN=blog.example.com \
  -e NGINX_CONF=nginx.conf.tmpl \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=https://blog.example.com \
  -e PAGELLA__SERVER__TRUST_PROXY=true \
  -e PAGELLA__SERVER__TRUSTED_PROXIES=127.0.0.1,::1 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  --tmpfs /var/cache/nginx:size=64m \
  izyw/pagella:0.9.25
curl -I http://blog.example.com/healthz   # 期望 200
```

**3. 用 certbot 的 webroot 模式签证书**

```bash
docker run --rm --network host \
  -v ~/pagella/certbot/conf:/etc/letsencrypt \
  -v ~/pagella/certbot/www:/var/www/certbot \
  certbot/certbot certonly --webroot -w /var/www/certbot \
  -d blog.example.com --email you@example.com --agree-tos --non-interactive
```

**4. 切到 HTTPS 模板**（删掉容器，只把 `NGINX_CONF` 换成 `nginx-https.conf.tmpl` 重跑第 2 步那条命令）

```bash
docker rm -f pagella
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var \
  -v ~/pagella/certbot/conf:/etc/letsencrypt:ro \
  -v ~/pagella/certbot/www:/var/www/certbot:ro \
  -e DOMAIN=blog.example.com \
  -e NGINX_CONF=nginx-https.conf.tmpl \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=https://blog.example.com \
  -e PAGELLA__SERVER__TRUST_PROXY=true \
  -e PAGELLA__SERVER__TRUSTED_PROXIES=127.0.0.1,::1 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  --tmpfs /var/cache/nginx:size=64m \
  izyw/pagella:0.9.25
```

HTTPS 模板同时监听 80（只做 ACME 验证并 301 跳转）和 443（HTTP/2、HTTP/3），并且需要 `--network host` 才能绑定宿主机的 80/443 与 UDP 443。

**用 Compose 的话**：源码仓库的 Release 包里有一份 `docker-compose.yml`（服务只有 `app` 与按需调用的 `certbot`），下载解压后按 `.env.example` 填好 `.env`，`docker compose up -d app` 即可，步骤见 <https://github.com/izyw/pagella#安装>；也可以直接用一键脚本 `deploy/docker/get.sh`（自动装 Docker、申请证书、配每日备份与续期 cron）。

**不想用 Docker？** 裸机一键安装（单二进制 + 系统 Nginx + certbot + systemd + 定时备份/续期，自带交互引导）：`curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash`，详见 <https://github.com/izyw/pagella#安装>。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `DOMAIN` | 站点域名，渲染进 Nginx server 模板（默认 `localhost`） |
| `NGINX_CONF` | `nginx.conf.tmpl`（HTTP / ACME 阶段）或 `nginx-https.conf.tmpl`（HTTPS + HTTP/3） |
| `PAGELLA_INIT=1` | 首次启动时自动初始化（生成配置、建库、建管理员） |
| `PAGELLA_INIT_ADMIN_PASS` | 初始管理员密码，至少 12 位，必须替换示例值 |
| `PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL` / `PAGELLA_INIT_SITE_NAME` / `PAGELLA_INIT_TIMEZONE` | 初始管理员用户名、邮箱、站点名、时区 |
| `PAGELLA__SERVER__PUBLIC_URL` | 对外访问地址（如 `https://blog.example.com`） |
| `PAGELLA__SERVER__TRUST_PROXY=true` | 位于同容器 Nginx 后面时打开（Compose 已默认设置） |
| `PAGELLA__SERVER__TRUSTED_PROXIES=127.0.0.1,::1` | 审计 #6：可信代理白名单（精确 IP/CIDR，逗号分隔）；仅名单内对端连接才读转发头。入口脚本默认回环名单 |
| `PAGELLA__<SECTION>__<KEY>` | 覆盖 `config.toml` 里任意一项，如 `PAGELLA__LOG__JSON=true` |

优先级：环境变量 > 配置文件 > 默认值。

## 数据卷与目录

| 挂载点 | 内容 |
| --- | --- |
| `/opt/pagella/var` | `blog.db`、静态页 `static/`、图片 `media/`、备份 `backups/` |
| `/opt/pagella/config` | `config.toml` |
| `/opt/pagella/resources` | 主题 `themes/` 与插件 `plugins/`（内置版首次启动释放） |
| `/etc/letsencrypt`（只读） | 证书（由 certbot 写入宿主目录后挂入） |
| `/var/www/certbot`（只读） | ACME HTTP-01 验证目录 |

备份：`docker exec pagella pagella backup`（或起一个临时容器 `docker run --rm -v pagella_config:/opt/pagella/config -v pagella_resources:/opt/pagella/resources -v pagella_data:/opt/pagella/var izyw/pagella:0.9.25 pagella backup`），只备 `blog.db`，一致性副本写到卷里的 `/opt/pagella/var/backups/`。

## 标签

本仓库每次发布推送带版本号的标签（当前为 `0.9.25`），并同时让 `latest` 指向最新上传的那一版，方便直接 `docker pull izyw/pagella` 拉到最新；正式部署建议固定版本号（如 `izyw/pagella:0.9.25`），历史版本的源码与二进制见 <https://github.com/izyw/pagella/releases>。升级步骤与回滚见 <https://github.com/izyw/pagella/blob/main/UPGRADE.md>。

## 定位与限制

- 面向个人自托管的单机单站博客，不做多站点、多租户与对象存储
- 图片处理暂不支持 AVIF
- 第三方插件以外部进程运行，没有沙箱，只装可信来源的插件
- 数据库文件不加密，数据保护依赖磁盘或数据卷加密

## 许可

GNU General Public License v3.0（GPL-3.0-only），全文见 <https://github.com/izyw/pagella/blob/main/LICENSE>。
