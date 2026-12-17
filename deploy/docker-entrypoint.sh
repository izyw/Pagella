#!/bin/sh
# Pagella 容器入口脚本（0.6.4，规格见设计方案 v11 第 23.5.2 节）
# 顺序固定、整体幂等：
#   0) 非 serve 子命令（如 docker compose run --rm app pagella backup）直接透传；
#   1) /etc/pagella/config.toml 不存在时：PAGELLA_INIT=1 则非交互 install，否则提示并 exit 1；
#   2) pagella migrate（幂等；schema 低于代码则升级，高于代码 exit 1 并打印降级提示）；
#   3) exec pagella serve "$@"（让 pagella 接管进程，SIGTERM 直达，stop_grace_period 15s）。
set -eu

BIN="${PAGELLA_BIN:-pagella}"
CONFIG_PATH="${PAGELLA_CONFIG:-/etc/pagella/config.toml}"
SHARE_DIR="${PAGELLA_SHARE_DIR:-/opt/pagella/share}"

# 0) 透传非 serve 子命令（不触发初始化/迁移，便于手动 `docker compose run --rm app install`；
#    也兼容 `docker compose run --rm app pagella backup` 这种把二进制名写进命令的写法）
if [ "$#" -gt 0 ]; then
    first="$1"
    [ "$first" = "pagella" ] && shift
    case "${1:-}" in
        serve) shift ;;
        *)
            export PAGELLA_CONFIG="$CONFIG_PATH"
            export PAGELLA_SHARE_DIR="$SHARE_DIR"
            exec "$BIN" "$@"
            ;;
    esac
fi

export PAGELLA_CONFIG="$CONFIG_PATH"
export PAGELLA_SHARE_DIR="$SHARE_DIR"

# 1) 首次启动初始化
if [ ! -f "$CONFIG_PATH" ]; then
    if [ "${PAGELLA_INIT:-0}" = "1" ]; then
        PUBLIC="${PAGELLA__SERVER__PUBLIC_URL:-${PUBLIC_URL:-}}"
        SITE_NAME="${PAGELLA_INIT_SITE_NAME:-我的博客}"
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
        "$BIN" install \
            --site-name "$SITE_NAME" \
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

# 2) 幂等迁移
"$BIN" migrate

# 3) 接管进程
exec "$BIN" serve "$@"
