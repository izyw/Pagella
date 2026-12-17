# Pagella Web

Pagella 的反向代理镜像：基于官方 `nginx:1.28.0-bookworm`，内置编好的 ngx_brotli 动态模块，负责 HTTPS、brotli / gzip 压缩，以及把静态页直接发给访客（请求不进应用进程）。

它不是完整的博客程序，要和 `izyw/pagella` 配套使用；单独启动没有任何可看的内容。

- 源码与完整文档：<https://github.com/izyw/pagella>
- 配套应用镜像：`izyw/pagella:0.6.6`

## 镜像里有什么

- Nginx 1.28.0，动态加载 `ngx_http_brotli_filter_module.so` 与 `ngx_http_brotli_static_module.so`
- HTTPS 模板开启 HTTP/2 与 HTTP/3（`listen 443 quic`）
- 配置把请求转给 `127.0.0.1:8787` 上的 Pagella；模板通过环境变量 `DOMAIN` 渲染，不需要改镜像

## 怎么用

下面是一套只用 Docker 的部署方式，以 `~/pagella` 为工作目录、`blog.example.com` 为域名，按需替换。

**1. 拉取镜像**

```bash
docker pull izyw/pagella:0.6.6
docker pull izyw/pagella-web:0.6.6
```

**2. 准备要挂载的配置与资源**

`pagella-web` 只装了 Nginx 和 brotli 模块，配置模板和 `share/` 资源在应用镜像里，用 `docker cp` 拷出来：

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

**4. 启动 pagella-web（先 HTTP）**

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

先用 certbot 的 webroot 模式签证书：

```bash
docker run --rm --network host \
  -v ~/pagella/certbot/conf:/etc/letsencrypt \
  -v ~/pagella/certbot/www:/var/www/certbot \
  certbot/certbot certonly --webroot -w /var/www/certbot \
  -d blog.example.com --email you@example.com --agree-tos --non-interactive
```

再把 `pagella-web` 容器删掉，模板换成 `nginx-https.conf.tmpl` 重新 `docker run`（只需把上面 `-v` 里 `nginx.conf.tmpl` 改成 `nginx-https.conf.tmpl`，其余参数不变）。HTTPS 模板同时监听 80（只做 ACME 验证并 301 跳转）和 443（HTTP/2、HTTP/3）。

## 挂载与变量说明

| 挂载/变量 | 作用 |
| --- | --- |
| `~/pagella/deploy/nginx-main.conf:/etc/nginx/nginx.conf:ro` | Nginx 主配置，加载 brotli 模块与限流区 |
| `~/pagella/deploy/nginx.conf.tmpl:/etc/nginx/templates/default.conf.template:ro` | HTTP server 模板（80 端口）；换 `nginx-https.conf.tmpl` 即 HTTPS |
| `~/pagella/share:/opt/pagella/share:ro` | 主题与后台静态资源 |
| `pagella_data:/var/lib/pagella:ro` | 静态页与上传的图片（只读） |
| `~/pagella/certbot/conf`、`~/pagella/certbot/www` | Let's Encrypt 证书与 ACME 验证目录 |
| `DOMAIN` | 站点域名，渲染进 server 模板 |
| `NGINX_ENVSUBST_FILTER='^(DOMAIN)$'` | 让官方入口只替换 `${DOMAIN}`，不动 Nginx 自己的变量 |

容器用 `--network host`，和 app 通过回环 `127.0.0.1:8787` 通信；它对公网只提供 80 / 443，8787 不对外。

**用 Compose 的话**：源码仓库的 Release 包里有一份 `docker-compose.yml`，把 app / web / certbot 三个服务写好了（另含每日备份与 Caddy 降级档），下载解压后 `docker compose --profile nginx up -d` 即可，步骤见 <https://github.com/izyw/pagella#安装>。

## 标签

仓库只推送带版本号的标签，当前为 `0.6.6`（另有 `0.6.1`、`0.6.2`、`0.6.3`、`0.6.4`、`0.6.5` 五个旧版本），不提供 `latest`，请固定版本号使用。

## 许可

GNU General Public License v3.0（GPL-3.0-only），全文见 <https://github.com/izyw/pagella/blob/main/LICENSE>。
