# Pagella Web（已合并，停止更新）

本镜像已废弃：自 Pagella 0.6.7 起，Nginx 反向代理（ngx_brotli、HTTP/3、静态页直出）已与应用合并进单镜像 **`izyw/pagella`**。

- 只需要拉一个镜像：`docker pull izyw/pagella:<版本号>`，应用和 Nginx 都在里面。
- 旧的 `izyw/pagella-web` 标签保留供历史版本使用，不再推送新版本，也不需要再单独部署。
- 部署说明见 <https://github.com/izyw/pagella> 与 `izyw/pagella` 镜像页。
