#!/usr/bin/env bash
# Pagella 裸机一键安装脚本（版本号随发布包自动识别）
#
# 两种用法（等价，第二条是远程在线一键）：
#   1) 在解压后的发布包根目录：sudo bash deploy/native/install.sh
#   2) 在线：curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
#
# 面向全新 Linux VPS（Ubuntu 24.04 / Debian 12 / 13，x86_64），不用 Docker：
#   1) 预检系统、资源与端口
#   2) 逐项询问域名、证书邮箱、站点名、管理员账号密码、时区（回车取默认）
#   3) 自动安装 Nginx、Certbot、cron 等系统组件
#   4) 创建 pagella 系统用户，安装程序到 /opt/pagella，初始化配置、数据库与管理员
#   5) 启动 systemd 服务 pagella（监听 127.0.0.1:8787）
#   6) 生成 /etc/nginx/conf.d/pagella.conf，先 HTTP 验证，再申请 Let's Encrypt 证书并切到 443 HTTPS
#   7) 配置权限、每日备份 cron、证书续期 cron、ufw（已激活时）与内核网络调优
#   8) 自检并输出访问地址、后台地址、管理员账号与初始密码
#
# 退出码：0 成功；1 预检/安装/应用未就绪；2 站点 HTTP 已可用但证书或 HTTPS 验证失败（HTTP 仍可访问）。
# 幂等：重复执行保留已有 /opt/pagella/{config,resources,var} 数据与管理员账号，只更新程序与 Nginx/证书配置。

set -euo pipefail

VERSION=""
PREFIX="/opt/pagella"
DATA_DIR="${PREFIX}/var"
CONF_DIR="${PREFIX}/config"
USR_DIR="${PREFIX}/resources"
CONFIG_PATH="${CONF_DIR}/config.toml"
BIN="${PREFIX}/bin/pagella"
UNIT_PATH="/etc/systemd/system/pagella.service"
NGINX_CONF="/etc/nginx/conf.d/pagella.conf"
ACME_DIR="${DATA_DIR}/acme"
SERVICE_USER="pagella"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -f "${SCRIPT_DIR}/../../bin/pagella" ] || [ -d "${SCRIPT_DIR}/../../deploy/nginx" ]; then
    SRC_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
else
    SRC_DIR="${SCRIPT_DIR}"
fi
if [ -z "$VERSION" ]; then
    VERSION="$(basename "$SRC_DIR" | sed -n 's/^pagella-\([0-9][^-]*\)-linux-.*/\1/p')"
    if [ -z "$VERSION" ]; then
        VERSION="$("${SRC_DIR}/bin/pagella" --version 2>/dev/null | awk '{print $2}' | head -n 1 || true)"
    fi
    VERSION="${VERSION:-unknown}"
fi

ASSUME_YES=0
DOMAIN=""
EMAIL=""
SITE_NAME=""
SITE_DESC=""
SITE_DESC_SET=0
ADMIN_USER=""
ADMIN_PASS=""
ADMIN_PASS_GENERATED=0
TZ_NAME=""
HTTP_ONLY=0
ACME_STAGING=0
RECONFIGURE=0
TEST_MODE="${PAGELLA_TEST:-0}"

log()  { printf '[pagella] %s\n' "$*"; }
warn() { printf '[pagella][WARN] %s\n' "$*" >&2; }
err()  { printf '[pagella][ERROR] %s\n' "$*" >&2; }
step() { printf '\n[%s/8] %s\n' "$1" "$2"; }

usage() {
    cat <<EOF
Pagella ${VERSION} 裸机一键安装脚本（不使用 Docker）

用法：
  sudo bash install.sh [选项]
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash

不带选项运行：脚本会在终端逐项询问站点域名、证书邮箱、站点名称、管理员用户名与密码、时区
（直接回车取默认值），然后自动安装 Nginx/Certbot、安装程序到 /opt/pagella、申请证书并启用 HTTPS。

选项：
  --yes                  非交互；未提供的项使用默认值（非 --http-only 时 --domain 与 --email 必给）
  --domain <fqdn>        站点域名（已解析到本机；仅 HTTP 时也可填服务器 IP）
  --email <mail>         ACME 证书邮箱（同时作为管理员邮箱；--http-only 时可留空）
  --site-name <name>     站点名称（默认「我的博客」）
  --site-description <text> 站点描述（分享卡片与 RSS 用，可不填）
  --admin-user <name>    管理员用户名（默认 admin）
  --admin-pass <pass>    管理员密码（至少 12 位；未给则自动生成 24 位并只打印一次）
  --timezone <iana>      站点时区（默认 Asia/Shanghai）
  --http-only            只部署 HTTP（80），不申请证书（内网 / 暂无域名 / 先验证）
  --acme-staging         使用 Let's Encrypt staging 试跑证书（签发的是测试环境证书）
  --reconfigure          保留已有数据与配置，仅按本次参数重新生成 Nginx 配置并检查证书
  -h, --help             打印本说明

环境变量：
  PAGELLA_TEST=1         冒烟测试模式：跳过部分资源/占用检查，允许 localhost
EOF
}

# ---------------------------------------------------------------------------
# 参数解析
# ---------------------------------------------------------------------------
while [ "$#" -gt 0 ]; do
    case "$1" in
        --yes|-y) ASSUME_YES=1 ;;
        --domain) DOMAIN="${2:-}"; shift ;;
        --email) EMAIL="${2:-}"; shift ;;
        --site-name) SITE_NAME="${2:-}"; shift ;;
        --site-description) SITE_DESC="${2:-}"; SITE_DESC_SET=1; shift ;;
        --admin-user) ADMIN_USER="${2:-}"; shift ;;
        --admin-pass) ADMIN_PASS="${2:-}"; shift ;;
        --timezone) TZ_NAME="${2:-}"; shift ;;
        --http-only) HTTP_ONLY=1 ;;
        --acme-staging) ACME_STAGING=1 ;;
        --reconfigure) RECONFIGURE=1 ;;
        -h|--help) usage; exit 0 ;;
        *) err "未知参数：$1（用 --help 查看用法）"; exit 1 ;;
    esac
    shift
done

if [ "$(id -u)" -ne 0 ]; then
    err "请以 root 运行：sudo bash install.sh（或在线一键：curl ... | sudo bash）"
    exit 1
fi

# ---------------------------------------------------------------------------
# 辅助函数
# ---------------------------------------------------------------------------
ask() {
    local label="$1" default="${2:-}" ans=""
    if [ -n "$default" ]; then
        read -r -p "${label} [${default}]: " ans || true
        printf '%s' "${ans:-$default}"
    else
        read -r -p "${label}: " ans || true
        printf '%s' "$ans"
    fi
}

gen_pass() {
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -hex 16 | cut -c1-24
    else
        od -An -N16 -tx1 /dev/urandom | tr -d ' \n' | cut -c1-24
    fi
}

systemd_running() {
    [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1
}

detect_nginx_user() {
    local u=""
    if command -v nginx >/dev/null 2>&1; then
        u="$(nginx -V 2>&1 | sed -n 's/.*--user=\([^ ]*\).*/\1/p' | head -n 1)"
    fi
    [ -n "$u" ] || u="www-data"
    printf '%s' "$u"
}

wait_app() {
    local n=0
    while [ "$n" -lt 30 ]; do
        if curl -fsS --max-time 2 http://127.0.0.1:8787/healthz >/dev/null 2>&1; then
            return 0
        fi
        n=$((n + 1))
        sleep 1
    done
    return 1
}

# wait_http <url> <tries> <port>
wait_http() {
    local url="$1" tries="$2" port="$3" n=0
    while [ "$n" -lt "$tries" ]; do
        if curl -fsS -k --max-time 3 --connect-timeout 2 \
            --resolve "${DOMAIN}:${port}:127.0.0.1" "$url" >/dev/null 2>&1; then
            return 0
        fi
        n=$((n + 1))
        sleep 1
    done
    return 1
}

render_conf() {
    local tmpl="$1" out="$2"
    if [ ! -f "$tmpl" ]; then
        err "缺少 Nginx 模板：$tmpl（请在完整发布包内执行）"
        exit 1
    fi
    sed "s|\${DOMAIN}|${DOMAIN}|g" "$tmpl" > "${out}.tmp"
    chmod 0644 "${out}.tmp"
    mv "${out}.tmp" "$out"
}

nginx_restart() {
    if systemd_running; then
        systemctl enable nginx >/dev/null 2>&1 || true
        systemctl restart nginx
    else
        if pgrep -x nginx >/dev/null 2>&1; then
            nginx -s reload
        else
            nginx
        fi
    fi
}

nginx_reload() {
    if systemd_running; then
        if systemctl is-active --quiet nginx; then
            systemctl reload nginx
        else
            systemctl start nginx
        fi
    else
        nginx -s reload 2>/dev/null || nginx
    fi
}

# ---------------------------------------------------------------------------
# [1/8] 预检
# ---------------------------------------------------------------------------
step 1 "预检：系统、资源与目录"

if [ "$(uname -s 2>/dev/null || echo unknown)" != "Linux" ]; then
    err "本脚本面向 Linux 服务器（检测到 $(uname -s 2>/dev/null || echo unknown)）"
    exit 1
fi
ARCH="$(uname -m)"
if [ "$ARCH" != "x86_64" ]; then
    err "当前仅提供 x86_64 构建（检测到 ${ARCH}）"
    exit 1
fi

OS_ID="unknown"; OS_VER="unknown"; OS_PRETTY="unknown"
if [ -r /etc/os-release ]; then
    OS_ID="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${ID:-unknown}")"
    OS_VER="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${VERSION_ID:-unknown}")"
    OS_PRETTY="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${PRETTY_NAME:-unknown}")"
fi
case "${OS_ID}:${OS_VER}" in
    ubuntu:24.04|debian:12|debian:13) log "系统：${OS_PRETTY}（受支持）" ;;
    *)
        if [ "$ASSUME_YES" -eq 1 ] || [ "$TEST_MODE" = "1" ]; then
            warn "系统 ${OS_ID} ${OS_VER} 不在白名单（推荐 Ubuntu 24.04 / Debian 12 / 13），继续执行"
        else
            warn "系统 ${OS_ID} ${OS_VER} 不在白名单（推荐 Ubuntu 24.04 / Debian 12 / 13）"
            ans="$(ask '仍要继续？输入 yes 继续' 'no')"
            [ "$ans" = "yes" ] || { err "已取消"; exit 1; }
        fi
        ;;
esac

for need_file in bin/pagella deploy/nginx/nginx-native.conf.tmpl deploy/nginx/nginx-native-https.conf.tmpl; do
    if [ ! -f "${SRC_DIR}/${need_file}" ]; then
        err "缺少 ${SRC_DIR}/${need_file}，请在解压后的发布包根目录执行本脚本"
        exit 1
    fi
done
[ -x "${SRC_DIR}/bin/pagella" ] || chmod +x "${SRC_DIR}/bin/pagella" 2>/dev/null || true

if [ "$TEST_MODE" != "1" ]; then
    MEM_MB="$(awk '/MemTotal/ {printf "%d", $2/1024}' /proc/meminfo 2>/dev/null || echo 0)"
    if [ "${MEM_MB:-0}" -lt 512 ]; then
        err "内存不足：${MEM_MB}MB < 512MB，无法运行"
        exit 1
    elif [ "${MEM_MB:-0}" -lt 768 ]; then
        warn "内存 ${MEM_MB}MB < 768MB，媒体转码时可能吃紧"
    fi
    AVAIL_KB="$(df -Pk /opt 2>/dev/null | awk 'NR==2 {print $4}' || true)"
    [ -n "${AVAIL_KB:-}" ] || AVAIL_KB="$(df -Pk / 2>/dev/null | awk 'NR==2 {print $4}' || echo 0)"
    AVAIL_MB=$(( ${AVAIL_KB:-0} / 1024 ))
    if [ "$AVAIL_MB" -lt 2048 ]; then
        err "可用磁盘不足：${AVAIL_MB}MB < 2GB（安装目录所在分区）"
        exit 1
    fi
fi

if command -v ss >/dev/null 2>&1 && [ "$TEST_MODE" != "1" ]; then
    for port in 80 443; do
        HOLDERS="$(ss -ltnpH "sport = :${port}" 2>/dev/null || true)"
        if [ -n "$HOLDERS" ] && ! printf '%s' "$HOLDERS" | grep -q 'nginx'; then
            err "端口 ${port} 已被其他进程占用（不是 Nginx）："
            printf '%s\n' "$HOLDERS" >&2
            err "请先停止占用进程后重试（脚本不会强制杀掉已有服务）"
            exit 1
        fi
    done
fi
log "预检通过"

# ---------------------------------------------------------------------------
# [2/8] 站点信息
# ---------------------------------------------------------------------------
step 2 "站点信息"

EXISTING=0
EXISTING_DOMAIN=""
if [ -f "$CONFIG_PATH" ]; then
    EXISTING=1
    EXISTING_PUBLIC_URL="$(sed -n 's/^public_url *= *"\([^"]*\)".*/\1/p' "$CONFIG_PATH" | head -n 1)"
    EXISTING_DOMAIN="$(printf '%s' "$EXISTING_PUBLIC_URL" | sed -E 's#^https?://##; s#/.*$##')"
    log "检测到已有安装：${CONFIG_PATH}（域名：${EXISTING_DOMAIN:-未知}）"
fi

if [ "$EXISTING" -eq 1 ] && [ -n "$DOMAIN" ] && [ -n "$EXISTING_DOMAIN" ] && [ "$DOMAIN" != "$EXISTING_DOMAIN" ]; then
    err "已安装站点域名为 ${EXISTING_DOMAIN}，本次不能直接改为 ${DOMAIN}。"
    err "更换域名请先备份，修改 ${CONFIG_PATH} 的 public_url 与后台站点 URL，或卸载后重装。"
    exit 1
fi

if [ "$EXISTING" -eq 1 ]; then
    [ -z "$DOMAIN" ] && DOMAIN="$EXISTING_DOMAIN"
    if [ -z "$DOMAIN" ]; then
        err "已有配置里读不到域名：请显式传 --domain"
        exit 1
    fi
    if [ "$ASSUME_YES" -eq 0 ] && [ "$RECONFIGURE" -eq 0 ]; then
        log "将保留已有站点设置、数据与管理员账号（不重置密码、不改站点名）；仅更新程序并校验 Nginx/证书"
    fi
else
    if [ "$ASSUME_YES" -eq 0 ]; then
        [ -z "$DOMAIN" ] && DOMAIN="$(ask '站点域名（已解析到本机的域名，如 blog.example.com；仅 HTTP 可填服务器 IP）')"
        if [ -z "$EMAIL" ]; then
            if [ "$HTTP_ONLY" -eq 0 ]; then
                EMAIL="$(ask "ACME 证书邮箱（用于申请 Let's Encrypt 免费证书）")"
            else
                EMAIL="$(ask '管理员邮箱（可留空，默认 admin@域名）' "admin@${DOMAIN:-example.com}")"
            fi
        fi
        [ -z "$SITE_NAME" ] && SITE_NAME="$(ask '站点名称' '我的博客')"
        if [ "$SITE_DESC_SET" -eq 0 ]; then SITE_DESC="$(ask '站点描述（分享卡片与 RSS 用，可留空直接回车）' '')"; fi
        [ -z "$ADMIN_USER" ] && ADMIN_USER="$(ask '管理员用户名' 'admin')"
        if [ -z "$ADMIN_PASS" ]; then
            printf '管理员密码（至少 12 位，回车自动生成 24 位）: ' >&2
            read -r -s ADMIN_PASS || true
            printf '\n' >&2
        fi
        [ -z "$TZ_NAME" ] && TZ_NAME="$(ask '站点时区（IANA，如 Asia/Shanghai、UTC）' 'Asia/Shanghai')"
    fi

    [ -n "$DOMAIN" ] || { err "缺少站点域名（--domain）"; exit 1; }
    [ -n "$SITE_NAME" ] || SITE_NAME="我的博客"
    [ -n "$ADMIN_USER" ] || ADMIN_USER="admin"
    [ -n "$TZ_NAME" ] || TZ_NAME="Asia/Shanghai"
fi

if [ -z "$DOMAIN" ]; then
    err "缺少站点域名（--domain）"
    exit 1
fi
case "$DOMAIN" in
    *[!a-zA-Z0-9.-]*)
        err "域名格式不合法：${DOMAIN}（只允许字母、数字、点和连字符，不含协议与路径）"
        exit 1
        ;;
esac
if [ "$HTTP_ONLY" -eq 0 ]; then
    if printf '%s' "$DOMAIN" | grep -Eq '^[0-9]+(\.[0-9]+){3}$'; then
        err "申请证书需要域名而不是 IP（${DOMAIN}）；仅用 IP 访问请加 --http-only"
        exit 1
    fi
    if [ "$DOMAIN" = "localhost" ] && [ "$TEST_MODE" != "1" ]; then
        err "localhost 无法申请证书，请加 --http-only"
        exit 1
    fi
fi

CERT_FILE="/etc/letsencrypt/live/${DOMAIN}/fullchain.pem"
NEED_CERT=0
if [ "$HTTP_ONLY" -eq 0 ]; then
    if [ -f "$CERT_FILE" ]; then
        log "检测到已有证书：${CERT_FILE}（跳过申请）"
    else
        NEED_CERT=1
    fi
fi

if [ "$NEED_CERT" -eq 1 ] && [ -z "$EMAIL" ]; then
    if [ "$ASSUME_YES" -eq 1 ]; then
        err "申请证书需要 --email（或加 --http-only 只部署 HTTP）"
        exit 1
    fi
    EMAIL="$(ask "ACME 证书邮箱（用于申请 Let's Encrypt 免费证书）")"
fi
if [ -n "$EMAIL" ]; then
    case "$EMAIL" in
        *@*.*) ;;
        *) err "邮箱格式不正确：${EMAIL}"; exit 1 ;;
    esac
fi

if [ "$HTTP_ONLY" -eq 1 ]; then
    SCHEME="http"
else
    SCHEME="https"
fi
PUBLIC_URL="${SCHEME}://${DOMAIN}"

if [ "$EXISTING" -eq 0 ]; then
    if [ -z "$ADMIN_PASS" ]; then
        ADMIN_PASS="$(gen_pass)"
        ADMIN_PASS_GENERATED=1
    fi
    if [ "${#ADMIN_PASS}" -lt 12 ]; then
        err "管理员密码至少 12 位（收到 ${#ADMIN_PASS} 位）"
        exit 1
    fi
    if [ "${#ADMIN_USER}" -lt 2 ] || [ "${#ADMIN_USER}" -gt 32 ]; then
        err "管理员用户名长度需在 2–32 之间"
        exit 1
    fi
    if [ -n "$EMAIL" ]; then
        ADMIN_MAIL="$EMAIL"
    else
        ADMIN_MAIL="admin@${DOMAIN}"
    fi
fi

log "站点地址：${PUBLIC_URL}$([ "$HTTP_ONLY" -eq 1 ] && echo '（仅 HTTP，不申请证书）')"
if [ "$EXISTING" -eq 1 ]; then
    log "站点名/管理员/时区：沿用已有配置（数据与密码保持不变）"
else
    log "站点名：${SITE_NAME}；管理员：${ADMIN_USER}；时区：${TZ_NAME}"
fi

# ---------------------------------------------------------------------------
# [3/8] 安装运行环境（Nginx / Certbot / curl / cron）
# ---------------------------------------------------------------------------
step 3 "安装运行环境：Nginx、Certbot、curl、cron（可选 Brotli 模块）"

PKGS=()
command -v nginx >/dev/null 2>&1 || PKGS+=(nginx)
command -v certbot >/dev/null 2>&1 || PKGS+=(certbot)
command -v curl >/dev/null 2>&1 || PKGS+=(curl)
{ command -v cron >/dev/null 2>&1 || command -v crond >/dev/null 2>&1; } || PKGS+=(cron)

# Nginx Brotli 动态模块（Debian/Ubuntu 仓库提供时自动装上；缺失则模板回退 gzip）
BROTLI_MISSING=()
for _mod in libnginx-mod-http-brotli-filter libnginx-mod-http-brotli-static; do
    dpkg -s "$_mod" >/dev/null 2>&1 || BROTLI_MISSING+=("$_mod")
done

if [ "${#PKGS[@]}" -gt 0 ] || [ "${#BROTLI_MISSING[@]}" -gt 0 ]; then
    if ! command -v apt-get >/dev/null 2>&1; then
        err "缺少 ${PKGS[*]}，且系统没有 apt-get；本脚本目前只支持 Ubuntu 24.04 / Debian 12 / 13"
        exit 1
    fi
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -y
    if [ "${#PKGS[@]}" -gt 0 ]; then
        log "安装系统组件：${PKGS[*]}（apt-get）"
        apt-get install -y --no-install-recommends "${PKGS[@]}"
    else
        log "Nginx / Certbot / curl / cron 已安装，跳过"
    fi
    if [ "${#BROTLI_MISSING[@]}" -gt 0 ]; then
        BROTLI_AVAILABLE=()
        for _mod in "${BROTLI_MISSING[@]}"; do
            apt-cache show "$_mod" >/dev/null 2>&1 && BROTLI_AVAILABLE+=("$_mod")
        done
        if [ "${#BROTLI_AVAILABLE[@]}" -gt 0 ]; then
            log "安装 Nginx Brotli 动态模块：${BROTLI_AVAILABLE[*]}"
            if ! apt-get install -y --no-install-recommends "${BROTLI_AVAILABLE[@]}"; then
                warn "Nginx Brotli 动态模块安装失败，保留 gzip 兜底"
            fi
        else
            log "系统软件源未提供 Nginx Brotli 模块，保留 gzip 兜底"
        fi
    fi
else
    log "Nginx / Certbot / curl / cron / Brotli 模块已安装，跳过"
fi
command -v nginx >/dev/null 2>&1 || { err "nginx 安装失败"; exit 1; }
command -v certbot >/dev/null 2>&1 || { err "certbot 安装失败"; exit 1; }
log "Nginx：$(nginx -v 2>&1)；Certbot：$(certbot --version 2>&1 | head -n 1)"

# ---------------------------------------------------------------------------
# [4/8] 安装程序并初始化站点
# ---------------------------------------------------------------------------
step 4 "安装 Pagella 到 ${PREFIX} 并初始化"

if ! getent group "$SERVICE_USER" >/dev/null 2>&1; then
    groupadd --system "$SERVICE_USER"
    log "已创建用户组 ${SERVICE_USER}"
fi
if ! id -u "$SERVICE_USER" >/dev/null 2>&1; then
    useradd --system --gid "$SERVICE_USER" --home-dir "$PREFIX" --shell /usr/sbin/nologin "$SERVICE_USER"
    log "已创建系统用户 ${SERVICE_USER}"
fi

if systemd_running && systemctl is-active --quiet pagella 2>/dev/null; then
    systemctl stop pagella
    log "已停止旧的 pagella 服务（更新程序文件）"
fi

install -d -m 0755 "$PREFIX" "$PREFIX/bin"
install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$CONF_DIR" "$USR_DIR"
install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$DATA_DIR" \
    "$DATA_DIR/media" "$DATA_DIR/cache" "$DATA_DIR/backups" "$DATA_DIR/backups/theme" \
    "$DATA_DIR/static" "$DATA_DIR/acme"

install -m 0755 "${SRC_DIR}/bin/pagella" "$BIN"
if [ -f "${SRC_DIR}/deploy/native/config.example.toml" ]; then
    install -m 0640 -o "$SERVICE_USER" -g "$SERVICE_USER" "${SRC_DIR}/deploy/native/config.example.toml" \
        "${CONF_DIR}/config.example.toml"
fi
if [ -f "${SRC_DIR}/deploy/native/pagella.service" ]; then
    install -d -m 0755 /etc/systemd/system
    install -m 0644 "${SRC_DIR}/deploy/native/pagella.service" "$UNIT_PATH"
fi
if [ -f "${SRC_DIR}/uninstall.sh" ]; then
    install -m 0755 "${SRC_DIR}/uninstall.sh" "${PREFIX}/bin/uninstall.sh"
fi

# Nginx 运行用户需要加入 pagella 组，才能读取 var/ 下的静态页与媒体（目录 0750、文件 0640）
NGINX_USER="$(detect_nginx_user)"
if id -u "$NGINX_USER" >/dev/null 2>&1; then
    if ! id -nG "$NGINX_USER" 2>/dev/null | tr ' ' '\n' | grep -qx "$SERVICE_USER"; then
        usermod -aG "$SERVICE_USER" "$NGINX_USER"
        log "已把 Nginx 运行用户 ${NGINX_USER} 加入 ${SERVICE_USER} 组"
    fi
else
    warn "未找到 Nginx 运行用户 ${NGINX_USER}，如 /media/ 或静态页 403 请手工把 Nginx 用户加入 ${SERVICE_USER} 组"
fi

if [ "$EXISTING" -eq 0 ]; then
    log "初始化配置、数据库与管理员（${ADMIN_USER}）..."
    runuser -u "$SERVICE_USER" -- "$BIN" --config "$CONFIG_PATH" install --non-interactive \
        --site-name "$SITE_NAME" --site-url "$PUBLIC_URL" \
        --site-description "$SITE_DESC" \
        --admin-user "$ADMIN_USER" --admin-mail "$ADMIN_MAIL" \
        --admin-pass "$ADMIN_PASS" --timezone "$TZ_NAME"
else
    log "已存在 ${CONFIG_PATH}：跳过初始化（保留现有数据库、管理员账号与站点设置）"
fi

chown -R root:root "${PREFIX}/bin"
chown -R "${SERVICE_USER}:${SERVICE_USER}" "$CONF_DIR" "$USR_DIR" "$DATA_DIR"
# 数据目录 0750、文件 0640（属组含 Nginx 运行用户）；数据库仅属主可写
find "$DATA_DIR" -type d -exec chmod 0750 {} + 2>/dev/null || true
find "$DATA_DIR" -type f -exec chmod 0640 {} + 2>/dev/null || true
chmod 0640 "$CONFIG_PATH" 2>/dev/null || true

# 启动应用
if systemd_running; then
    systemctl daemon-reload
    systemctl enable pagella >/dev/null 2>&1 || true
    if ! systemctl restart pagella; then
        err "启动 pagella 服务失败，最近日志："
        journalctl -u pagella -n 40 --no-pager >&2 || true
        exit 1
    fi
else
    warn "系统未运行 systemd：改为后台直接启动 pagella（建议在生产 VPS 使用 systemd 启动脚本）"
    nohup runuser -u "$SERVICE_USER" -- "$BIN" --config "$CONFIG_PATH" serve >/var/log/pagella.log 2>&1 &
fi

if ! wait_app; then
    err "Pagella 应用未在 30s 内就绪（http://127.0.0.1:8787/healthz 无响应），最近日志："
    if systemd_running; then
        journalctl -u pagella -n 40 --no-pager >&2 || true
    else
        tail -n 40 /var/log/pagella.log >&2 || true
    fi
    exit 1
fi
log "Pagella 应用已就绪：监听 127.0.0.1:8787（仅回环，由 Nginx 反代对外）"

# ---------------------------------------------------------------------------
# [5/8] Nginx 配置与健康检查
# ---------------------------------------------------------------------------
step 5 "配置 Nginx 反向代理"

mkdir -p /etc/nginx/conf.d
if [ -f "$NGINX_CONF" ]; then
    CONF_BAK="${NGINX_CONF}.bak.$(date +%Y%m%d%H%M%S)"
    cp -p "$NGINX_CONF" "$CONF_BAK"
    log "已备份旧 Nginx 配置到 ${CONF_BAK}"
fi
# 新装 Ubuntu/Debian 的默认站点也监听 80，停用它以免与本站点抢默认请求（只删启用符号链接）
if [ -e /etc/nginx/sites-enabled/default ] || [ -L /etc/nginx/sites-enabled/default ]; then
    rm -f /etc/nginx/sites-enabled/default
    log "已停用 Nginx 默认站点 /etc/nginx/sites-enabled/default"
fi

# 探测 Nginx 能力并生成 snippets（模板只 include；缺失时写入注释，自动回退 gzip / 无 HTTP3）
SNIPPET_DIR=/etc/nginx/snippets
install -d -m 0755 "$SNIPPET_DIR"
if [ -f /usr/lib/nginx/modules/ngx_http_brotli_filter_module.so ] && [ -f /usr/lib/nginx/modules/ngx_http_brotli_static_module.so ]; then
    cat > "${SNIPPET_DIR}/pagella-brotli.conf" <<'SNIPPET'
    brotli on;
    brotli_static on;
    brotli_comp_level 4;
    brotli_min_length 256;
    brotli_types text/plain text/css text/xml text/javascript application/javascript application/json application/xml application/rss+xml application/atom+xml image/svg+xml application/manifest+json;
SNIPPET
    log "Nginx Brotli 已启用：动态模块 + ${SNIPPET_DIR}/pagella-brotli.conf"
else
    cat > "${SNIPPET_DIR}/pagella-brotli.conf" <<'SNIPPET'
    # 未安装 ngx_brotli 动态模块：继续使用 gzip / gzip_static 兜底
SNIPPET
    log "未检测到 Nginx Brotli 动态模块，保留 gzip 兜底"
fi
if nginx -V 2>&1 | grep -q -- '--with-http_v3_module'; then
    {
        printf '    listen 443 quic reuseport;\n'
        if grep -aq 'quic_gso' "$(command -v nginx)" 2>/dev/null; then
            printf '    quic_gso on;\n'
        fi
    } > "${SNIPPET_DIR}/pagella-http3-listen.conf"
    cat > "${SNIPPET_DIR}/pagella-http3-alt-svc.conf" <<'SNIPPET'
    add_header Alt-Svc 'h3=":443"; ma=2592000' always;
SNIPPET
    log "Nginx 已支持 HTTP/3（QUIC 443）：${SNIPPET_DIR}/pagella-http3-*.conf（云安全组/防火墙需放行 UDP 443）"
else
    printf '    # Nginx 编译时未包含 --with-http_v3_module，未启用 HTTP/3\n' > "${SNIPPET_DIR}/pagella-http3-listen.conf"
    printf '    # Nginx 编译时未包含 --with-http_v3_module，未输出 Alt-Svc\n' > "${SNIPPET_DIR}/pagella-http3-alt-svc.conf"
    log "当前 Nginx 无 HTTP/3 模块，跳过 QUIC 监听"
fi

# HTTP/2 监听写法：Nginx >= 1.25.1 用 `http2 on;`；旧版（如 Ubuntu 24.04 的 1.24、Debian 12 的 1.22）用 listen 参数
NGINX_VER="$(nginx -v 2>&1 | sed -n 's#.*nginx/\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*#\1#p')"
HTTP2_DIRECTIVE=0
if [ -n "$NGINX_VER" ]; then
    _maj="${NGINX_VER%%.*}"; _rest="${NGINX_VER#*.}"; _min="${_rest%%.*}"; _pat="${_rest#*.}"
    if [ "$_maj" -gt 1 ] || { [ "$_maj" -eq 1 ] && { [ "$_min" -gt 25 ] || { [ "$_min" -eq 25 ] && [ "$_pat" -ge 1 ]; }; }; }; then
        HTTP2_DIRECTIVE=1
    fi
fi
if [ "$HTTP2_DIRECTIVE" -eq 1 ]; then
    printf '    listen 443 ssl;\n    http2 on;\n' > "${SNIPPET_DIR}/pagella-https-listen.conf"
    log "Nginx ${NGINX_VER}：使用现代 http2 on 写法"
else
    printf '    listen 443 ssl http2;\n' > "${SNIPPET_DIR}/pagella-https-listen.conf"
    log "Nginx ${NGINX_VER:-unknown}：使用兼容的 listen 443 ssl http2 写法"
fi

# TLS 1.3 后量子混合组：OpenSSL 提供 X25519MLKEM768 时显式优先，保留 X25519/P-256 回退
if openssl list -tls-groups 2>/dev/null | grep -q 'X25519MLKEM768'; then
    printf '    ssl_ecdh_curve X25519MLKEM768:X25519:P-256;\n' > "${SNIPPET_DIR}/pagella-tls-curves.conf"
    log "TLS 1.3 后量子混合组可用：X25519MLKEM768（回退 X25519 / P-256）"
else
    printf '    # OpenSSL 未提供 X25519MLKEM768，使用默认曲线\n' > "${SNIPPET_DIR}/pagella-tls-curves.conf"
fi
chmod 0644 "${SNIPPET_DIR}"/pagella-*.conf

HTTP_TMPL="${SRC_DIR}/deploy/nginx/nginx-native.conf.tmpl"
HTTPS_TMPL="${SRC_DIR}/deploy/nginx/nginx-native-https.conf.tmpl"
render_conf "$HTTP_TMPL" "$NGINX_CONF"
if ! nginx -t >/dev/null 2>"${TMPDIR:-/tmp}/pagella-nginx-t.log"; then
    err "Nginx 配置校验失败："
    cat "${TMPDIR:-/tmp}/pagella-nginx-t.log" >&2 || true
    exit 1
fi
log "Nginx 配置校验通过：${NGINX_CONF}（HTTP 阶段）"

if ! nginx_restart; then
    err "Nginx 启动失败，检查 /var/log/nginx/error.log"
    tail -n 20 /var/log/nginx/error.log >&2 2>/dev/null || true
    exit 2
fi

if ! wait_http "http://${DOMAIN}/healthz" 15 80; then
    err "Nginx 反代 HTTP 检查失败：http://${DOMAIN}/healthz 未返回 200"
    err "排查：nginx -t、/var/log/nginx/error.log、ss -ltnp | grep :80"
    exit 2
fi
log "HTTP 访问正常：http://${DOMAIN}/（→ 127.0.0.1:8787）"

# ---------------------------------------------------------------------------
# [6/8] Let's Encrypt 证书与 HTTPS 443
# ---------------------------------------------------------------------------
step 6 "申请证书并启用 HTTPS 443"

if systemd_running; then
    RELOAD_CMD="systemctl reload nginx"
else
    RELOAD_CMD="nginx -s reload"
fi

if [ "$HTTP_ONLY" -eq 1 ]; then
    log "已指定 --http-only：跳过证书申请，站点仅通过 HTTP 80 提供"
else
    if [ "$NEED_CERT" -eq 1 ]; then
        log "申请 Let's Encrypt 证书：域名 ${DOMAIN}，邮箱 ${EMAIL}，webroot ${ACME_DIR}"
        if [ "$ACME_STAGING" -eq 1 ]; then
            log "使用 Let's Encrypt staging 测试环境（签发的是测试环境证书）"
        fi
        CERT_ARGS=(certonly --webroot -w "$ACME_DIR" -d "$DOMAIN" --email "$EMAIL"
            --agree-tos --non-interactive --deploy-hook "$RELOAD_CMD")
        if [ "$ACME_STAGING" -eq 1 ]; then
            CERT_ARGS+=(--staging)
        fi
        set +e
        certbot "${CERT_ARGS[@]}"
        CERT_RC=$?
        set -e
        if [ "$CERT_RC" -ne 0 ]; then
            err "证书申请失败（站点仍可通过 http://${DOMAIN}/ 访问）"
            err "常见原因：域名 DNS 还没指向本机；云安全组/防火墙没有放行 80 端口；域名拼写错误；Let's Encrypt 频率限制。"
            err "可先用 --acme-staging 试跑，或确认 DNS 与 80 端口后重跑本脚本（数据不会丢）。"
            exit 2
        fi
        if [ ! -f "$CERT_FILE" ]; then
            err "certbot 返回成功，但未找到证书 ${CERT_FILE}"
            exit 2
        fi
        log "证书申请成功：${CERT_FILE}"
    else
        log "跳过证书申请：使用已有证书 ${CERT_FILE}"
    fi

    render_conf "$HTTPS_TMPL" "$NGINX_CONF"
    if ! nginx -t >/dev/null 2>"${TMPDIR:-/tmp}/pagella-nginx-t.log"; then
        err "HTTPS 版 Nginx 配置校验失败："
        cat "${TMPDIR:-/tmp}/pagella-nginx-t.log" >&2 || true
        exit 2
    fi
    if ! nginx_reload; then
        err "Nginx 加载 HTTPS 配置失败"
        exit 2
    fi
    if ! wait_http "https://${DOMAIN}/healthz" 15 443; then
        warn "HTTPS 443 检查未通过，回滚到 HTTP 配置以保持站点可访问"
        render_conf "$HTTP_TMPL" "$NGINX_CONF"
        nginx_reload || true
        err "HTTPS 443 未就绪：请检查证书文件 /etc/letsencrypt/live/${DOMAIN}/ 与 /var/log/nginx/error.log 后重跑"
        exit 2
    fi
    log "HTTPS 访问正常：https://${DOMAIN}/（80 自动跳转 443）"

    if [ "$ACME_STAGING" -eq 0 ]; then
        if ! curl -fsS --max-time 5 --connect-timeout 2 \
            --resolve "${DOMAIN}:443:127.0.0.1" "https://${DOMAIN}/healthz" >/dev/null 2>&1; then
            warn "证书链严格校验未通过（curl 不带 -k 请求失败），请检查系统 CA 证书或域名；站点仍可访问"
        fi
    fi
fi

# ---------------------------------------------------------------------------
# [7/8] 安全加固、计划任务与网络调优
# ---------------------------------------------------------------------------
step 7 "安全加固、每日备份与网络调优"

# 7.1 防火墙：仅在 ufw 已激活时放行，不擅自启用
if command -v ufw >/dev/null 2>&1; then
    UFW_STATE="$(ufw status 2>/dev/null | head -n 1 || true)"
    case "$UFW_STATE" in
        *active*)
            ufw allow 22/tcp >/dev/null 2>&1 || true
            ufw allow 80/tcp >/dev/null 2>&1 || true
            ufw allow 443/tcp >/dev/null 2>&1 || true
            ufw allow 443/udp >/dev/null 2>&1 || true
            log "ufw 已激活：已放行 22/tcp、80/tcp、443/tcp"
            ;;
        *)
            log "ufw 未激活：不擅自启用；请在云安全组放行 80/443（8787 不要对外）"
            ;;
    esac
else
    log "未安装 ufw：请在云安全组放行 80/443（8787 不要对外）"
fi

# 7.2 每日数据库备份（02:30）
install -d -m 0755 /etc/cron.d
cat > /etc/cron.d/pagella-backup <<EOF
# Pagella 每日数据库备份（install.sh 生成；输出写入 /var/log/pagella-backup.log）
SHELL=/bin/sh
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
30 2 * * * root runuser -u ${SERVICE_USER} -- ${BIN} --config ${CONFIG_PATH} backup --keep 14 >/var/log/pagella-backup.log 2>&1
EOF
chmod 0644 /etc/cron.d/pagella-backup
log "已添加每日备份计划任务：/etc/cron.d/pagella-backup（每日 02:30 → /opt/pagella/var/backups/）"

# 7.3 证书自动续期（每日检查，到期才续期；续期后自动 reload Nginx）
if [ -f "$CERT_FILE" ]; then
    cat > /etc/cron.d/pagella-certbot <<EOF
# Pagella 证书自动续期（install.sh 生成；每日检查，到期自动续期并重载 Nginx）
SHELL=/bin/sh
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
17 4 * * * root certbot renew --quiet --deploy-hook "${RELOAD_CMD}" >/dev/null 2>&1
EOF
    chmod 0644 /etc/cron.d/pagella-certbot
    log "已添加证书续期计划任务：/etc/cron.d/pagella-certbot（每日 04:17 检查）"
fi

# 7.4 内核网络调优（失败不阻塞；含 BBR 时一并开启）
if [ -d /etc/sysctl.d ] && [ -d /proc/sys/net/ipv4 ]; then
    {
        echo "# Pagella 安装脚本生成（${VERSION}）：连接队列与 TCP Fast Open"
        echo "net.core.somaxconn = 4096"
        echo "net.ipv4.tcp_fastopen = 3"
        if command -v modprobe >/dev/null 2>&1 && modprobe tcp_bbr >/dev/null 2>&1 \
            && grep -qw bbr /proc/sys/net/ipv4/tcp_available_congestion_control 2>/dev/null; then
            echo "net.core.default_qdisc = fq"
            echo "net.ipv4.tcp_congestion_control = bbr"
        fi
    } > /etc/sysctl.d/99-pagella.conf
    if sysctl --system >/dev/null 2>&1 || sysctl -p /etc/sysctl.d/99-pagella.conf >/dev/null 2>&1; then
        log "已应用内核网络调优：/etc/sysctl.d/99-pagella.conf（somaxconn=4096、tcp_fastopen=3，可用时启用 BBR）"
    else
        warn "内核网络调优写入 /etc/sysctl.d/99-pagella.conf 但应用失败（部分虚拟化环境限制，不影响站点）"
    fi
fi

# 7.5 安全断言：8787 只监听回环
if command -v ss >/dev/null 2>&1; then
    L8787="$(ss -ltnH 'sport = :8787' 2>/dev/null || true)"
    if [ -n "$L8787" ] && printf '%s\n' "$L8787" | grep -Eq '(0\.0\.0\.0:8787|\[::\]:8787|\*:8787)'; then
        err "8787 监听在非回环地址上，应用端口不应对外暴露："
        printf '%s\n' "$L8787" >&2
        exit 1
    fi
fi

# ---------------------------------------------------------------------------
# [8/8] 自检与收尾输出
# ---------------------------------------------------------------------------
step 8 "自检并输出访问信息"

if [ "$HTTP_ONLY" -eq 1 ]; then
    BASE_URL="http://${DOMAIN}"
    PORT=80
    SCHEME_FINAL="http"
else
    BASE_URL="https://${DOMAIN}"
    PORT=443
    SCHEME_FINAL="https"
fi

check_ok() { # check_ok <label> <url> <port>
    local label="$1" url="$2" port="$3" code
    code="$(curl -s -k -o /dev/null -w '%{http_code}' --max-time 5 --connect-timeout 2 \
        --resolve "${DOMAIN}:${port}:127.0.0.1" "$url" 2>/dev/null || echo 000)"
    if [ "$code" = "200" ] || [ "$code" = "303" ] || [ "$code" = "302" ]; then
        log "自检通过：${label} → ${code}"
    else
        warn "自检异常：${label} → HTTP ${code}"
    fi
}
check_ok "首页 ${BASE_URL}/" "${BASE_URL}/" "$PORT"
check_ok "后台 ${BASE_URL}/admin/login" "${BASE_URL}/admin/login" "$PORT"

cat <<EOF

====================================================================
  Pagella ${VERSION} 安装完成
--------------------------------------------------------------------
  访问地址：${BASE_URL}
  后台入口：${BASE_URL}/admin
EOF
if [ "$EXISTING" -eq 1 ]; then
    cat <<EOF
  管理员账号与密码：保持原有设置（本次未重置；如忘记密码可在服务器上用 CLI 重置）
EOF
else
    cat <<EOF
  管理员账号：${ADMIN_USER}
EOF
    if [ "$ADMIN_PASS_GENERATED" -eq 1 ]; then
        cat <<EOF
  初始密码：  ${ADMIN_PASS}    （仅本次显示，请立即保存！）
EOF
    else
        cat <<EOF
  管理员密码：你刚才设置的密码（本脚本不回显）
EOF
    fi
fi
cat <<EOF
--------------------------------------------------------------------
  安装根目录：${PREFIX}
    - 程序：  ${PREFIX}/bin/pagella
    - 配置：  ${CONFIG_PATH}
    - 主题与插件：${USR_DIR}/{themes,plugins}
    - 数据：  ${DATA_DIR}（blog.db、static/、media/、cache/、backups/）
  运行方式：systemd 服务 pagella（127.0.0.1:8787）+ 系统 Nginx 反代（${SCHEME_FINAL} 对外）
EOF
if [ "$HTTP_ONLY" -eq 1 ]; then
    cat <<EOF
  证书状态：未申请（--http-only）。以后可直接重跑本脚本并填写邮箱来启用 HTTPS。
EOF
else
    cat <<EOF
  证书状态：Let's Encrypt 证书位于 /etc/letsencrypt/live/${DOMAIN}/，每日 04:17 自动检查续期。
EOF
fi
cat <<EOF
  定时任务：每日 02:30 备份数据库到 ${DATA_DIR}/backups/（/etc/cron.d/pagella-backup）
--------------------------------------------------------------------
  常用命令：
    sudo systemctl status pagella         查看应用状态
    sudo systemctl restart pagella        重启应用
    sudo journalctl -u pagella -f         查看应用日志
    sudo nginx -t && sudo systemctl reload nginx    检查/重载 Nginx
    sudo runuser -u pagella -- ${BIN} backup        立即备份数据库
    sudo ${PREFIX}/bin/uninstall.sh       卸载（默认保留数据；加 --purge 彻底删除）
  建议：立即登录后台修改初始密码，并在「设置」中配置 SMTP 以接收评论通知与找回密码邮件。
====================================================================
EOF
exit 0
