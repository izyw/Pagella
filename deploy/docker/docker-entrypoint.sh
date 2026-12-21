#!/bin/sh
# Pagella 容器入口脚本（单镜像：Pagella 应用 + Nginx 反代）
#
# 容器以 root 启动（nginx master 需要绑 80/443）；Pagella 子进程一律降权到 uid 1000（pagella）运行。
# 顺序固定、整体幂等：
#   0) 非 serve 子命令（如 docker compose run --rm app pagella backup）降权后直接透传；
#   1) 按 NGINX_CONF 选模板（nginx.conf.tmpl / nginx-https.conf.tmpl），envsubst 只替换
#      DOMAIN / HTTP_PORT / HTTPS_PORT / HTTPS_PORT_SUFFIX / PUBLIC_HTTPS_PORT，渲染到 /etc/nginx/conf.d/default.conf；nginx -t 预检，失败即退出并打印原因；
#   2) /opt/pagella/config/config.toml 不存在时：PAGELLA_INIT=1 则非交互 install（pagella 用户执行），否则提示并 exit 1；
#   3) pagella migrate（幂等；schema 低于代码则升级，高于代码 exit 1 并打印降级提示）；
#   4) 后台启动 pagella serve（uid 1000），等健康检查通过后启动 nginx（root master，daemon off）；
#   5) 任一进程退出即整体退出；SIGTERM/SIGINT 优雅停止两者（nginx QUIT → pagella TERM）。
set -eu

BIN="${PAGELLA_BIN:-pagella}"
CONFIG_PATH="${PAGELLA_CONFIG:-/opt/pagella/config/config.toml}"
NGINX_CONF="${NGINX_CONF:-nginx.conf.tmpl}"
NGINX_TMPL_DIR="${NGINX_TMPL_DIR:-/etc/nginx/templates}"
DOMAIN="${DOMAIN:-localhost}"
HTTP_PORT="${HTTP_PORT:-80}"
HTTPS_PORT="${HTTPS_PORT:-443}"
# 对外 HTTPS 端口（Alt-Svc 用）：默认与监听端口一致；前置 SNI 分流/反代终结到其他公网端口时可单独设置
PUBLIC_HTTPS_PORT="${PUBLIC_HTTPS_PORT:-$HTTPS_PORT}"
PAGELLA_UID="${PAGELLA_UID:-1000}"
PAGELLA_GID="${PAGELLA_GID:-1000}"

# 端口校验（防止 .env 写错导致 nginx -t 报含糊错误）
case "$HTTP_PORT" in ''|*[!0-9]*) echo "[pagella] HTTP_PORT 不合法：${HTTP_PORT}" >&2; exit 1 ;; esac
case "$HTTPS_PORT" in ''|*[!0-9]*) echo "[pagella] HTTPS_PORT 不合法：${HTTPS_PORT}" >&2; exit 1 ;; esac
case "$PUBLIC_HTTPS_PORT" in ''|*[!0-9]*) echo "[pagella] PUBLIC_HTTPS_PORT 不合法：${PUBLIC_HTTPS_PORT}" >&2; exit 1 ;; esac
if [ "$HTTP_PORT" -lt 1 ] || [ "$HTTP_PORT" -gt 65535 ] || [ "$HTTPS_PORT" -lt 1 ] || [ "$HTTPS_PORT" -gt 65535 ] || [ "$PUBLIC_HTTPS_PORT" -lt 1 ] || [ "$PUBLIC_HTTPS_PORT" -gt 65535 ]; then
    echo "[pagella] HTTP_PORT=${HTTP_PORT} / HTTPS_PORT=${HTTPS_PORT} / PUBLIC_HTTPS_PORT=${PUBLIC_HTTPS_PORT} 超出 1-65535" >&2
    exit 1
fi
# HTTPS 模板里 80→HTTPS 的 301 跳转要带上对外 HTTPS 端口；默认 443 时留空不加端口
HTTPS_PORT_SUFFIX=""
[ "$PUBLIC_HTTPS_PORT" != "443" ] && HTTPS_PORT_SUFFIX=":${PUBLIC_HTTPS_PORT}"

export PAGELLA_CONFIG="$CONFIG_PATH"
export DOMAIN HTTP_PORT HTTPS_PORT HTTPS_PORT_SUFFIX PUBLIC_HTTPS_PORT
# 审计 #6：信任代理白名单默认回环（同容器 nginx 经 127.0.0.1:8787 反代）；用户已显式设置时尊重其值
export PAGELLA__SERVER__TRUSTED_PROXIES="${PAGELLA__SERVER__TRUSTED_PROXIES:-127.0.0.1,::1}"

# 以 pagella 用户跑一条命令（已是非 root 时直接执行，便于本地调试）
as_pagella() {
    if [ "$(id -u)" = "0" ] && [ "$PAGELLA_UID" != "0" ]; then
        setpriv --reuid="$PAGELLA_UID" --regid="$PAGELLA_GID" --clear-groups "$@"
    else
        "$@"
    fi
}

# 0) 透传非 serve 子命令（不触发初始化/迁移/nginx；便于手动 `docker compose run --rm app install`；
#    也兼容 `docker compose run --rm app pagella backup` 这种把二进制名写进命令的写法）
if [ "$#" -gt 0 ]; then
    first="$1"
    [ "$first" = "pagella" ] && shift
    case "${1:-}" in
        serve) shift ;;
        *)
            as_pagella "$BIN" "$@"
            exit $?
            ;;
    esac
fi

# 1) 渲染 nginx server 配置并预检
case "$DOMAIN" in
    *[!a-zA-Z0-9.-]*|"")
        echo "[pagella] DOMAIN 不合法或为空：${DOMAIN}" >&2
        exit 1
        ;;
esac

TMPL="${NGINX_TMPL_DIR}/${NGINX_CONF}"
if [ ! -f "$TMPL" ]; then
    echo "[pagella] 找不到 nginx 模板：${TMPL}（NGINX_CONF 可选 nginx.conf.tmpl / nginx-https.conf.tmpl）" >&2
    exit 1
fi
# 仅替换部署变量，$host / $scheme 等 nginx 变量原样保留（等价原官方入口的 NGINX_ENVSUBST_FILTER）
envsubst '${DOMAIN} ${HTTP_PORT} ${HTTPS_PORT} ${HTTPS_PORT_SUFFIX} ${PUBLIC_HTTPS_PORT}' < "$TMPL" > /etc/nginx/conf.d/default.conf

# tmpfs 挂载的 /var/cache/nginx 属主为 root，nginx worker（nginx 用户）需要读写权限
mkdir -p /var/cache/nginx/client_temp /var/cache/nginx/proxy_temp /var/cache/nginx/fastcgi_temp \
         /var/cache/nginx/uwsgi_temp /var/cache/nginx/scgi_temp
chown -R nginx:nginx /var/cache/nginx 2>/dev/null || true

if ! nginx -t; then
    echo "[pagella] nginx 配置预检失败（若使用 HTTPS 模板，请确认证书已签发到 /etc/letsencrypt/live/${DOMAIN}/）" >&2
    exit 1
fi

# 2) 首次启动初始化
if [ ! -f "$CONFIG_PATH" ]; then
    if [ "${PAGELLA_INIT:-0}" = "1" ]; then
        PUBLIC="${PAGELLA__SERVER__PUBLIC_URL:-${PUBLIC_URL:-}}"
        SITE_NAME="${PAGELLA_INIT_SITE_NAME:-我的博客}"
        SITE_DESC="${PAGELLA_INIT_SITE_DESCRIPTION:-}"
        TZ_NAME="${PAGELLA_INIT_TIMEZONE:-Asia/Shanghai}"
        ADMIN_USER="${PAGELLA_INIT_ADMIN_USER:-admin}"
        ADMIN_MAIL="${PAGELLA_INIT_ADMIN_MAIL:-admin@example.com}"
        ADMIN_PASS="${PAGELLA_INIT_ADMIN_PASS:-}"
        if [ -z "$PUBLIC" ] || [ -z "$ADMIN_PASS" ]; then
            echo "[pagella] 未初始化：缺少 PAGELLA__SERVER__PUBLIC_URL(PUBLIC_URL) 或 PAGELLA_INIT_ADMIN_PASS。" >&2
            echo "[pagella] 请设置 PAGELLA_INIT=1 与管理员变量，或先执行：docker compose run --rm app install" >&2
            exit 1
        fi
        echo "[pagella] 首次启动：执行非交互初始化 ……"
        as_pagella "$BIN" install \
            --site-name "$SITE_NAME" \
            --site-description "$SITE_DESC" \
            --site-url "$PUBLIC" \
            --admin-user "$ADMIN_USER" \
            --admin-mail "$ADMIN_MAIL" \
            --admin-pass "$ADMIN_PASS" \
            --timezone "$TZ_NAME" \
            --non-interactive
        echo "[pagella] 初始化完成：${PUBLIC%/}/admin ，请立即登录并修改初始密码"
    else
        echo "[pagella] 未初始化：设置 PAGELLA_INIT=1 与管理员变量，或先执行 docker compose run --rm app install" >&2
        exit 1
    fi
fi

# 3) 幂等迁移
as_pagella "$BIN" migrate

# 4) 启动两个进程：pagella（uid 1000）与 nginx（root master，worker 为 nginx 用户）
PAGELLA_PID=""
NGINX_PID=""

cleanup() {
    trap - TERM INT QUIT
    if [ -n "$NGINX_PID" ]; then
        kill -QUIT "$NGINX_PID" 2>/dev/null || true
    fi
    if [ -n "$PAGELLA_PID" ]; then
        kill -TERM "$PAGELLA_PID" 2>/dev/null || true
    fi
    [ -n "$PAGELLA_PID" ] && wait "$PAGELLA_PID" 2>/dev/null || true
    [ -n "$NGINX_PID" ] && wait "$NGINX_PID" 2>/dev/null || true
    exit 0
}
trap cleanup TERM INT QUIT

# 注意：后台启动不要走 as_pagella 函数——那样 $! 只是子 shell 的 PID，信号到不了真正的 pagella 进程
if [ "$(id -u)" = "0" ] && [ "$PAGELLA_UID" != "0" ]; then
    setpriv --reuid="$PAGELLA_UID" --regid="$PAGELLA_GID" --clear-groups "$BIN" serve "$@" &
else
    "$BIN" serve "$@" &
fi
PAGELLA_PID=$!

# 等应用就绪（最多约 30s）再放 nginx 流量，避免启动瞬间大量 502
READY=0
i=0
while [ "$i" -lt 60 ]; do
    if ! kill -0 "$PAGELLA_PID" 2>/dev/null; then
        echo "[pagella] 主程序启动失败并已退出，停止容器" >&2
        wait "$PAGELLA_PID" || true
        exit 1
    fi
    if as_pagella "$BIN" health >/dev/null 2>&1; then
        READY=1
        break
    fi
    i=$((i + 1))
    sleep 0.5
done
if [ "$READY" -ne 1 ]; then
    echo "[pagella] 主程序在 30s 内未通过健康检查，停止容器" >&2
    cleanup
fi

nginx -g 'daemon off;' &
NGINX_PID=$!

while :; do
    if ! kill -0 "$PAGELLA_PID" 2>/dev/null; then
        echo "[pagella] 主程序已退出，停止容器" >&2
        cleanup
    fi
    if ! kill -0 "$NGINX_PID" 2>/dev/null; then
        echo "[pagella] nginx 已退出，停止容器" >&2
        cleanup
    fi
    sleep 1
done
