# Pagella

Pagella 是一个开源的博客引擎：一个 Rust 程序 + 一个 SQLite 数据库，单机就能跑起完整的博客站点，前后台、评论、搜索、RSS 都在里面。

- 源码与完整文档：<https://github.com/izyw/pagella>
- 更新记录：<https://github.com/izyw/pagella/blob/main/CHANGELOG.md>
- 配套反代镜像：`izyw/pagella-web`（Nginx 1.28 + ngx_brotli，负责 HTTPS、压缩与静态页直出）

## 这个镜像里有什么

- `/usr/local/bin/pagella`：前台、后台、命令行三合一的应用二进制
- `/opt/pagella/share/`：默认主题「纸墨」、后台资源、3 个内置插件（`read-count`、`comment-notify`、`code-copy`）
- `/usr/local/share/pagella/`：配套 Nginx 用的配置与模板（`nginx-main.conf`、`nginx.conf.tmpl`、`nginx-https.conf.tmpl`、`Caddyfile`）
- 默认配置目录 `/etc/pagella`，数据目录 `/var/lib/pagella`（`blog.db`、`static/`、`media/`、`backup/`）
- 应用默认只监听 `127.0.0.1:8787`，不直接对外；对外由反向代理或 `pagella-web` 负责

## 安装方式一：单容器试跑

拉取并启动，不带反代和 HTTPS，先看看效果：

```bash
docker pull izyw/pagella:0.6.6

docker run -d --name pagella-try --restart unless-stopped --network host \
  -v pagella_try_data:/var/lib/pagella -v pagella_try_config:/etc/pagella \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8787 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.6.6
```

第一次启动会自动建库、建管理员（用户名 `admin`）。浏览器打开 <http://127.0.0.1:8787>，后台在 `/admin`。

`PAGELLA_INIT=1` 只在 `/etc/pagella/config.toml` 还不存在时生效；没有它，首次启动会提示未初始化并退出，不会悄悄用默认配置跑起来。

## 安装方式二：应用 + Nginx 反代（正式部署）

再拉一个 `izyw/pagella-web:0.6.6` 做反代。下面以 `~/pagella` 为工作目录、`blog.example.com` 为域名，换成你自己的即可。

**1. 拉取两个镜像**

```bash
docker pull izyw/pagella:0.6.6
docker pull izyw/pagella-web:0.6.6
```

**2. 从应用镜像里取出 Nginx 配置与主题资源**

`pagella-web` 只装了 Nginx 和 brotli 模块，配置模板和 `share/` 资源要挂载进去。它们就在应用镜像里，用 `docker cp` 拷出来就行，不用克隆仓库：

```bash
mkdir -p ~/pagella/deploy ~/pagella/share ~/pagella/certbot/conf ~/pagella/certbot/www
docker create --name pagella-src izyw/pagella:0.6.6
docker cp pagella-src:/opt/pagella/share/. ~/pagella/share/
docker cp pagella-src:/usr/local/share/pagella/nginx-main.conf ~/pagella/deploy/
docker cp pagella-src:/usr/local/share/pagella/nginx.conf.tmpl ~/pagella/deploy/
docker cp pagella-src:/usr/local/share/pagella/nginx-https.conf.tmpl ~/pagella/deploy/
docker rm pagella-src
```

**3. 启动应用**

```bash
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=https://blog.example.com \
  -e PAGELLA__SERVER__TRUST_PROXY=true \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.6.6
docker exec pagella pagella health   # 期望 {"status":"ok",...}
```

**4. 启动 Nginx（先 HTTP）**

```bash
docker run -d --name pagella-web --restart unless-stopped --network host \
  -e DOMAIN=blog.example.com \
  -e NGINX_ENVSUBST_FILTER='^(DOMAIN)$' \
  -v ~/pagella/deploy/nginx-main.conf:/etc/nginx/nginx.conf:ro \
  -v ~/pagella/deploy/nginx.conf.tmpl:/etc/nginx/templates/default.conf.template:ro \
  -v ~/pagella/share:/opt/pagella/share:ro \
  -v pagella_data:/var/lib/pagella:ro \
  -v ~/pagella/certbot/conf:/etc/letsencrypt:ro \
  -v ~/pagella/certbot/www:/var/www/certbot:ro \
  --tmpfs /var/cache/nginx:size=64m \
  izyw/pagella-web:0.6.6
curl -I http://blog.example.com/   # 期望 200
```

**5. 加 HTTPS**（域名已解析到本机、80 端口可公网访问时）

用 certbot 的 webroot 模式签证书：

```bash
docker run --rm --network host \
  -v ~/pagella/certbot/conf:/etc/letsencrypt \
  -v ~/pagella/certbot/www:/var/www/certbot \
  certbot/certbot certonly --webroot -w /var/www/certbot \
  -d blog.example.com --email you@example.com --agree-tos --non-interactive
```

然后删掉 `pagella-web` 容器，把挂载的模板换成 `nginx-https.conf.tmpl` 重跑第 4 步那条 `docker run`（其余参数不变）：

```bash
docker rm -f pagella-web
docker run -d --name pagella-web --restart unless-stopped --network host \
  -e DOMAIN=blog.example.com \
  -e NGINX_ENVSUBST_FILTER='^(DOMAIN)$' \
  -v ~/pagella/deploy/nginx-main.conf:/etc/nginx/nginx.conf:ro \
  -v ~/pagella/deploy/nginx-https.conf.tmpl:/etc/nginx/templates/default.conf.template:ro \
  -v ~/pagella/share:/opt/pagella/share:ro \
  -v pagella_data:/var/lib/pagella:ro \
  -v ~/pagella/certbot/conf:/etc/letsencrypt:ro \
  -v ~/pagella/certbot/www:/var/www/certbot:ro \
  --tmpfs /var/cache/nginx:size=64m \
  izyw/pagella-web:0.6.6
```

HTTPS 模板同时监听 80（只做 ACME 验证并 301 跳转）和 443（HTTP/2、HTTP/3）。

**用 Compose 的话**：源码仓库的 Release 包里有一份 `docker-compose.yml`，把上面 app / web / certbot 三个服务写好了（另含每日备份与 Caddy 降级档），下载解压后 `docker compose --profile nginx up -d` 即可，步骤见 <https://github.com/izyw/pagella#安装>。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `PAGELLA_INIT=1` | 首次启动时自动初始化（生成配置、建库、建管理员） |
| `PAGELLA_INIT_ADMIN_PASS` | 初始管理员密码，至少 12 位，必须替换示例值 |
| `PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL` / `PAGELLA_INIT_SITE_NAME` / `PAGELLA_INIT_TIMEZONE` | 初始管理员用户名、邮箱、站点名、时区 |
| `PAGELLA__SERVER__PUBLIC_URL` | 对外访问地址（如 `https://blog.example.com`） |
| `PAGELLA__SERVER__TRUST_PROXY=true` | 位于反向代理后面时打开 |
| `PAGELLA__<SECTION>__<KEY>` | 覆盖 `config.toml` 里任意一项，如 `PAGELLA__LOG__JSON=true` |

优先级：环境变量 > 配置文件 > 默认值。

## 数据卷

| 挂载点 | 内容 |
| --- | --- |
| `/var/lib/pagella` | `blog.db`、静态页 `static/`、图片 `media/`、备份 `backup/` |
| `/etc/pagella` | `config.toml` |

备份：`docker exec pagella pagella backup`（或起一个临时容器 `docker run --rm -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella izyw/pagella:0.6.6 pagella backup`），只备 `blog.db`，一致性副本写到卷里的 `/var/lib/pagella/backup/`。

## 标签

仓库只推送带版本号的标签，当前为 `0.6.6`（另有 `0.6.1`、`0.6.2`、`0.6.3`、`0.6.4`、`0.6.5` 五个旧版本），不提供 `latest`，请固定版本号使用。升级步骤与回滚见 <https://github.com/izyw/pagella/blob/main/UPGRADE.md>。

## 定位与限制

- 面向个人自托管的单机单站博客，不做多站点、多租户与对象存储
- 图片处理暂不支持 AVIF
- 第三方插件以外部进程运行，没有沙箱，只装可信来源的插件
- 数据库文件不加密，数据保护依赖磁盘或数据卷加密

## 许可

GNU General Public License v3.0（GPL-3.0-only），全文见 <https://github.com/izyw/pagella/blob/main/LICENSE>。
