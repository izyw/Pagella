# Pagella Web

Pagella 的反向代理镜像：基于官方 `nginx:1.28.0-bookworm`，内置编好的 ngx_brotli 动态模块，负责 HTTPS、brotli / gzip 压缩，以及把静态页直接发给访客（请求不进应用进程）。

它不是完整的博客程序，要和 `izyw/pagella` 配套使用；单独启动没有任何可看的内容。

- 源码与完整文档：<https://github.com/izyw/pagella>
- 配套应用镜像：`izyw/pagella:0.6.3`

## 镜像里有什么

- Nginx 1.28.0，动态加载 `ngx_http_brotli_filter_module.so` 与 `ngx_http_brotli_static_module.so`
- HTTPS 模板开启 HTTP/2 与 HTTP/3（`listen 443 quic`）
- 默认配置把请求转给 `127.0.0.1:8787` 上的 Pagella；模板通过环境变量 `DOMAIN` 渲染，不需要改镜像

## 怎么用

正常部署不用单独 `docker run`，用发布包里的 Compose 编排即可（app、web 用 `network_mode: host`，通过回环地址通信）。推荐用一键脚本，Docker、域名、证书、每日备份和证书续期一次配好：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

脚本解压出来的发布包里，`docker-compose.yml` 已经写好 `web` 服务需要的全部挂载：

| 挂载/变量 | 作用 |
| --- | --- |
| `./deploy/nginx-main.conf:/etc/nginx/nginx.conf:ro` | Nginx 主配置，加载 brotli 模块与限流区 |
| `./deploy/${NGINX_CONF}:/etc/nginx/templates/default.conf.template:ro` | server 模板：`NGINX_CONF` 默认 `nginx.conf.tmpl`（HTTP，80 端口）；证书就绪后改为 `nginx-https.conf.tmpl`（HTTPS，443 端口） |
| `./share:/opt/pagella/share:ro` | 主题静态资源 |
| `pagella_data:/var/lib/pagella:ro` | 静态页与上传的图片（只读） |
| `./certbot/conf`、`./certbot/www` | Let's Encrypt 证书与 ACME 验证目录 |
| `DOMAIN` | 站点域名，渲染进 server 模板 |
| `PAGELLA_WEB_IMAGE` | 可覆盖使用的镜像标签，默认 `docker.io/izyw/pagella-web:0.6.3` |

`web` 服务依赖 `app` 的健康检查通过后才会启动；它监听 80 / 443 端口，不对外暴露 8787（8787 只在 `127.0.0.1` 上由 app 监听）。

完整的手动 Compose 步骤（含 certbot 签发与切换 HTTPS 模板）与静态页守卫的说明见源码仓库 README：<https://github.com/izyw/pagella#安装>

## 标签

仓库只推送带版本号的标签，当前为 `0.6.3`（另有 `0.6.1`、`0.6.2` 两个旧版本），不提供 `latest`，请固定版本号使用。

## 许可

GNU General Public License v3.0（GPL-3.0-only），全文见 <https://github.com/izyw/pagella/blob/main/LICENSE>。
