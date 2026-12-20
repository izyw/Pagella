#!/usr/bin/env bash
# Pagella 裸机卸载脚本（版本 0.9.6）
#
# 用法：sudo bash uninstall.sh [--purge] [--yes]
#   --purge  同时删除整个安装根 /opt/pagella（含 config、resources、var 里的数据库/媒体/备份与 resources 里的主题插件，不可恢复！默认保留）
#   --yes    非交互模式（不询问确认；--purge 时请务必确认已自行备份）
#
# 默认行为（安全）：
#   - 停止并禁用 systemd 服务、删除 unit 文件并 daemon-reload
#   - 删除 /opt/pagella/bin（程序本体）
#   - 删除 /etc/nginx/conf.d/pagella.conf（若存在）
#   - **保留** /opt/pagella/var（数据库、媒体、静态页、缓存、备份）、/opt/pagella/resources（主题与插件）
#     与 /opt/pagella/config（配置）
#   - 不删除 pagella 系统用户（避免影响保留文件的属主）

set -euo pipefail

PREFIX="/opt/pagella"
DATA_DIR="${PREFIX}/var"
USR_DIR="${PREFIX}/resources"
CONF_DIR="${PREFIX}/config"
UNIT_PATH="/etc/systemd/system/pagella.service"
NGINX_CONF="/etc/nginx/conf.d/pagella.conf"
CRON_BACKUP="/etc/cron.d/pagella-backup"
CRON_CERTBOT="/etc/cron.d/pagella-certbot"
SYSCTL_FILE="/etc/sysctl.d/99-pagella.conf"
SERVICE_USER="pagella"

PURGE=0
ASSUME_YES=0
for arg in "$@"; do
    case "$arg" in
        --purge) PURGE=1 ;;
        --yes|-y) ASSUME_YES=1 ;;
        -h|--help)
            sed -n '2,14p' "$0"
            exit 0
            ;;
        *)
            echo "[uninstall] 未知参数：$arg" >&2
            exit 1
            ;;
    esac
done

log()  { printf '[uninstall] %s\n' "$*"; }
warn() { printf '[uninstall][WARN] %s\n' "$*" >&2; }
err()  { printf '[uninstall][ERROR] %s\n' "$*" >&2; }

if [ "$(id -u)" -ne 0 ]; then
    err "请以 root 运行：sudo bash uninstall.sh"
    exit 1
fi

if [ "$PURGE" -eq 1 ] && [ "$ASSUME_YES" -eq 0 ]; then
    printf '⚠ --purge 将删除整个 %s（程序、config、usr 主题与插件、var 数据库/媒体/备份/静态页，全部不可恢复）。\n' "$PREFIX"
    printf '先自行备份（例如：sudo /opt/pagella/bin/pagella backup 或 cp -a /opt/pagella/var /your/backup），再输入 yes 继续：'
    read -r ans || true
    if [ "$ans" != "yes" ]; then
        err "已取消"
        exit 1
    fi
fi

DOMAIN_HINT=""
if [ -f "${CONF_DIR}/config.toml" ]; then
    DOMAIN_HINT="$(sed -n 's/^public_url *= *"\([^"]*\)".*/\1/p' "${CONF_DIR}/config.toml" | head -n 1 | sed -E 's#^https?://##; s#/.*$##')"
fi

# 1) 停止并禁用服务
if command -v systemctl >/dev/null 2>&1; then
    if systemctl list-unit-files 2>/dev/null | grep -q '^pagella\.service'; then
        systemctl disable --now pagella >/dev/null 2>&1 || warn "停止 pagella 服务失败（可能未在运行）"
        log "已停止并禁用 pagella 服务"
    fi
    rm -f "$UNIT_PATH"
    systemctl daemon-reload || true
    systemctl reset-failed pagella >/dev/null 2>&1 || true
    log "已移除 systemd unit：${UNIT_PATH}"
else
    warn "系统没有 systemctl，跳过服务停止"
fi

# 2) 程序本体 / 整个安装根
if [ "$PURGE" -eq 1 ]; then
    if [ -d "$PREFIX" ]; then
        rm -rf "$PREFIX"
        log "已按 --purge 删除整个安装根 ${PREFIX}（含 config / usr / var / bin）"
    fi
else
    if [ -d "${PREFIX}/bin" ]; then
        rm -rf "${PREFIX}/bin"
        log "已删除程序目录 ${PREFIX}/bin"
    fi
    rmdir "$PREFIX" 2>/dev/null || true
fi
if [ -L /usr/local/bin/pagella ]; then
    rm -f /usr/local/bin/pagella
    log "已移除符号链接 /usr/local/bin/pagella"
fi

# 3) Nginx 配置与相关系统文件
if [ -f "$NGINX_CONF" ]; then
    rm -f "$NGINX_CONF"
    log "已删除 ${NGINX_CONF}"
    if command -v nginx >/dev/null 2>&1; then
        if nginx -t >/dev/null 2>&1; then
            if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
                systemctl reload nginx >/dev/null 2>&1 || true
            else
                nginx -s reload >/dev/null 2>&1 || true
            fi
            log "已重载 Nginx（站点配置已移除）"
        fi
    fi
fi
for f in "$CRON_BACKUP" "$CRON_CERTBOT"; do
    if [ -f "$f" ]; then
        rm -f "$f"
        log "已删除计划任务 ${f}"
    fi
done
if [ -f "$SYSCTL_FILE" ]; then
    rm -f "$SYSCTL_FILE"
    log "已删除内核调优配置 ${SYSCTL_FILE}（已生效的内核参数在重启后恢复默认）"
fi

# 4) 数据与配置提示
if [ "$PURGE" -eq 1 ]; then
    if id -u "$SERVICE_USER" >/dev/null 2>&1; then
        userdel "$SERVICE_USER" >/dev/null 2>&1 || warn "删除用户 ${SERVICE_USER} 失败（可能有进程仍在运行）"
    fi
    if getent group "$SERVICE_USER" >/dev/null 2>&1; then
        groupdel "$SERVICE_USER" >/dev/null 2>&1 || true
    fi
else
    log "已保留数据目录 ${DATA_DIR}、主题插件目录 ${USR_DIR} 与配置目录 ${CONF_DIR}（如需彻底删除请重跑并加 --purge）"
fi

if [ -n "$DOMAIN_HINT" ] && [ -d "/etc/letsencrypt/live/${DOMAIN_HINT}" ]; then
    log "Let's Encrypt 证书记录仍保留在 /etc/letsencrypt/live/${DOMAIN_HINT}/；如需删除：sudo certbot delete --cert-name ${DOMAIN_HINT}"
fi
log "卸载完成"
