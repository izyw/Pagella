#!/usr/bin/env bash
# Pagella 一键部署脚本（版本 0.9.6，规格见设计方案 v11 第 23.7 / 23.8 节）
#
# 在全新 Ubuntu 24.04 / Debian 12 / Debian 13 上把「装 Docker → 生成配置 → 取镜像（单镜像：应用 + Nginx 反代合一）→
# 起应用与反代（默认 80/443，可用 --http-port / --https-port 改成其他端口）→ 证书与 HTTPS（--no-cert 可跳过）→ 安全加固 → cron → 收尾」压成一条命令。
#
# 退出码：0 成功；1 环境/参数/应用未起来；2 站点已起但证书或 HTTPS 验证失败（HTTP 仍可用）；
#         3 镜像拉取（且本地构建）失败。任何失败都不删除已生成的 .env、卷与数据，重跑可续做。

set -euo pipefail

VERSION="0.9.6"
PROG="$(basename "$0")"

# ---------------------------------------------------------------------------
# 默认值
# ---------------------------------------------------------------------------
ASSUME_YES=0
DOMAIN=""
EMAIL=""
SITE_NAME=""
SITE_DESC=""
SITE_DESC_SET=0
ADMIN_USER="admin"
ADMIN_PASS=""
ADMIN_PASS_GENERATED=0
TZ_NAME="Asia/Shanghai"
HTTP_ONLY=0
ACME_STAGING=0
MIRROR=""
SKIP_DOCKER_INSTALL=0
RECONFIGURE=0
TEST_MODE="${PAGELLA_TEST:-0}"
HTTP_PORT=80
HTTPS_PORT=443
PUBLIC_URL_OVERRIDE=""
PORT_FLAG_SET=0
CERT_FLAG_SET=0
EXPLICIT_FLAGS=0

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
ENV_FILE="${APP_DIR}/.env"

# 已有 .env 时沿用其中的端口作为默认值（--reconfigure/重跑时不悄悄改回 80/443）
ENV_HTTP_PORT=""
ENV_HTTPS_PORT=""
if [ -f "$ENV_FILE" ]; then
    ENV_HTTP_PORT="$(grep -m1 '^HTTP_PORT=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
    ENV_HTTPS_PORT="$(grep -m1 '^HTTPS_PORT=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
    case "$ENV_HTTP_PORT" in ''|*[!0-9]*) ENV_HTTP_PORT="" ;; esac
    case "$ENV_HTTPS_PORT" in ''|*[!0-9]*) ENV_HTTPS_PORT="" ;; esac
    [ -n "$ENV_HTTP_PORT" ] && HTTP_PORT="$ENV_HTTP_PORT"
    [ -n "$ENV_HTTPS_PORT" ] && HTTPS_PORT="$ENV_HTTPS_PORT"
fi

log()  { printf '[pagella] %s\n' "$*"; }
warn() { printf '[pagella][WARN] %s\n' "$*" >&2; }
err()  { printf '[pagella][ERROR] %s\n' "$*" >&2; }
step() { printf '\n[%s/8] %s\n' "$1" "$2"; }

usage() {
    cat <<EOF
Pagella ${VERSION} 一键部署脚本

用法：
  sudo bash deploy/docker/setup.sh [选项]

选项：
  --yes                  非交互；所有未给参数取默认或报错（非 --http-only 时 --domain 与 --email 必给）
  --domain <fqdn>        站点域名（必给，除非 --http-only 且用 IP）
  --email <mail>         ACME 证书邮箱（申请证书时必给）
  --site-name <name>     站点名（默认「我的博客」）
  --site-description <text> 站点描述（分享卡片与 RSS 用，可不填）
  --admin-user <name>    管理员用户名（默认 admin）
  --admin-pass <pass>    管理员密码（缺省自动生成 24 位；<12 位或弱密码拒绝）
  --timezone <iana>      站点时区（默认 Asia/Shanghai）
  --cert                 申请 Let's Encrypt 证书并启用 HTTPS（默认行为，交互模式下会询问）
  --no-cert              不申请证书，只起 HTTP（同 --http-only）
  --http-only            只起 HTTP、不申请证书（内网/无域名/先验证）
  --http-port <port>     Nginx HTTP 监听端口（默认 80；80 被占用时可改 8080 等，由外部反代转发）
  --https-port <port>    Nginx HTTPS 监听端口（默认 443；申请证书时才会监听）
  --public-url <url>     站点对外地址 PUBLIC_URL（默认按域名与端口拼接；做外部反代时可填 https://域名）
  --acme-staging         用 Let's Encrypt staging 试跑证书流程
  --mirror cn            安装 Docker / 拉镜像走国内镜像（需同时提供环境变量
                         DOCKER_APT_MIRROR 与/或 DOCKER_REGISTRY_MIRROR，未提供则报错退出，脚本不猜来源）
  --skip-docker-install  已有 docker + compose v2 时跳过安装
  --reconfigure          保留数据卷，只重写 .env/模板并重启（不动 pagella_config / pagella_resources / pagella_data）
  -h | --help            打印本说明（含「脚本不做的事」）

脚本不做的事：
  - 不修改 DNS 解析、不修改云安全组（请自行放行 80/443，且不要放行 8787）
  - 不取 80/443：默认占用 80/443，被占用会报错并打印占用进程；可用 --http-port / --https-port 换空闲端口
  - 不删除任何 Docker 卷或数据（不使用 down -v）
  - 不替你设置 ufw 开机自启（仅在 ufw 已激活时追加放行规则）
  - 不安装 fail2ban、不做 SSH 加固与宿主机补丁
  - 不替你猜国内镜像源地址（--mirror cn 需要你显式提供镜像地址环境变量）

环境变量：
  PAGELLA_TEST=1        冒烟测试模式：放宽内存/磁盘/系统白名单检查，允许 --domain localhost
EOF
}

# ---------------------------------------------------------------------------
# 参数解析
# ---------------------------------------------------------------------------
while [ "$#" -gt 0 ]; do
    case "$1" in
        --yes) ASSUME_YES=1 ;;
        --domain) DOMAIN="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --email) EMAIL="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --site-name) SITE_NAME="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --site-description) SITE_DESC="${2:-}"; SITE_DESC_SET=1; shift; EXPLICIT_FLAGS=1 ;;
        --admin-user) ADMIN_USER="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --admin-pass) ADMIN_PASS="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --timezone) TZ_NAME="${2:-}"; shift; EXPLICIT_FLAGS=1 ;;
        --cert) HTTP_ONLY=0; CERT_FLAG_SET=1; EXPLICIT_FLAGS=1 ;;
        --no-cert) HTTP_ONLY=1; CERT_FLAG_SET=1; EXPLICIT_FLAGS=1 ;;
        --http-only) HTTP_ONLY=1; CERT_FLAG_SET=1; EXPLICIT_FLAGS=1 ;;
        --http-port) HTTP_PORT="${2:-}"; PORT_FLAG_SET=1; EXPLICIT_FLAGS=1; shift ;;
        --https-port) HTTPS_PORT="${2:-}"; PORT_FLAG_SET=1; EXPLICIT_FLAGS=1; shift ;;
        --public-url) PUBLIC_URL_OVERRIDE="${2:-}"; EXPLICIT_FLAGS=1; shift ;;
        --acme-staging) ACME_STAGING=1; EXPLICIT_FLAGS=1 ;;
        --mirror) MIRROR="${2:-}"; shift ;;
        --skip-docker-install) SKIP_DOCKER_INSTALL=1 ;;
        --reconfigure) RECONFIGURE=1 ;;
        -h|--help) usage; exit 0 ;;
        *) err "未知参数：$1（用 --help 查看用法）"; exit 1 ;;
    esac
    shift
done

if [ "$(id -u)" -ne 0 ]; then
    err "请以 root 运行：sudo bash deploy/docker/setup.sh"
    exit 1
fi

if [ "$ASSUME_YES" -eq 1 ]; then
    if [ -z "$DOMAIN" ]; then
        err "非交互模式（--yes）必须提供 --domain"
        exit 1
    fi
    if [ "$HTTP_ONLY" -eq 0 ] && [ -z "$EMAIL" ] && [ "$RECONFIGURE" -eq 0 ]; then
        err "非交互模式（--yes）申请证书时必须提供 --email（不需要证书请加 --no-cert / --http-only）"
        exit 1
    fi
fi

# 交互模式补问（仅问缺失项）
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

valid_port() {
    case "${1:-}" in ''|*[!0-9]*) return 1 ;; esac
    [ "$1" -ge 1 ] && [ "$1" -le 65535 ]
}

# 该端口是否被「非本项目」的进程占用（本项目已运行的 app 容器占着旧端口时可用于沿用）
port_used_by_other() {
    local port="$1" holders="" cur_http cur_https
    command -v ss >/dev/null 2>&1 || return 1
    holders="$(ss -ltnpH "sport = :${port}" 2>/dev/null || true)"
    [ -n "$holders" ] || return 1
    cur_http="${ENV_HTTP_PORT:-80}"
    cur_https="${ENV_HTTPS_PORT:-443}"
    if [ -f "$ENV_FILE" ] && command -v docker >/dev/null 2>&1 \
        && (cd "$APP_DIR" && docker compose ps --status running --services 2>/dev/null | grep -qx app) \
        && { [ "$port" = "$cur_http" ] || [ "$port" = "$cur_https" ]; }; then
        return 1
    fi
    return 0
}

ask_port() {
    local label="$1" def="${2:-80}" cur="" prompt=""
    while :; do
        prompt="${label}（1-65535，回车用 ${def}）"
        if ! read -r -p "${prompt}: " cur; then
            # 输入已结束（EOF，如管道提前读完）：默认端口可用就取默认，否则明确报错，避免死循环
            if valid_port "$def" && [ "$def" != "8787" ] && ! port_used_by_other "$def"; then
                printf '%s' "$def"
                return 0
            fi
            err "输入已结束，且端口 ${def} 不可用；请重跑并用 --http-port / --https-port 指定空闲端口"
            exit 1
        fi
        [ -z "$cur" ] && cur="$def"
        if ! valid_port "$cur"; then
            warn "端口必须是 1-65535 之间的整数：${cur}"
            continue
        fi
        if [ "$cur" = "8787" ]; then
            warn "8787 是 Pagella 应用内部回环端口，请换一个（如 8080 / 8443）"
            continue
        fi
        if port_used_by_other "$cur"; then
            warn "端口 ${cur} 已被占用：$(ss -ltnpH "sport = :${cur}" 2>/dev/null | head -n 2 | tr '\n' ' ')"
            warn "请换一个空闲端口（或先停掉占用进程）"
            continue
        fi
        printf '%s' "$cur"
        return 0
    done
}

# 交互模式且已有 .env：先决定沿用还是重填，避免先问完一堆参数再选「沿用」导致新输入白填
ENV_DECISION=""
if [ "$ASSUME_YES" -eq 0 ] && [ "$RECONFIGURE" -eq 0 ] && [ -f "$ENV_FILE" ]; then
    ans="$(ask "检测到已有配置 ${ENV_FILE}：沿用(k) / 重填并覆盖(o，旧文件会备份为 .env.bak.<ts>) / 退出(q)" 'k')"
    case "$ans" in
        k|K|沿用) ENV_DECISION="reuse" ;;
        o|O|覆盖) ENV_DECISION="overwrite" ;;
        *) err "已取消"; exit 1 ;;
    esac
fi

if [ "$ENV_DECISION" = "reuse" ]; then
    _ev() { grep -m1 "^$1=" "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true; }
    DOMAIN="$(_ev DOMAIN)"
    EMAIL="$(_ev ACME_EMAIL)"
    SITE_NAME="$(_ev PAGELLA_INIT_SITE_NAME)"
    SITE_DESC="$(_ev PAGELLA_INIT_SITE_DESCRIPTION)"
    ADMIN_USER="$(_ev PAGELLA_INIT_ADMIN_USER)"; ADMIN_USER="${ADMIN_USER:-admin}"
    TZ_NAME="$(_ev PAGELLA_INIT_TIMEZONE)"; TZ_NAME="${TZ_NAME:-Asia/Shanghai}"
    # 证书/HTTPS 状态以已有 .env 的 NGINX_CONF 为准：https 模板 → 需要 HTTPS；否则保持仅 HTTP
    case "$(_ev NGINX_CONF)" in
        nginx-https.conf.tmpl) HTTP_ONLY=0 ;;
        nginx.conf.tmpl) HTTP_ONLY=1 ;;
        *)
            if [ -f "${APP_DIR}/certbot/conf/live/${DOMAIN}/fullchain.pem" ]; then
                HTTP_ONLY=0
            else
                HTTP_ONLY=1
            fi
            ;;
    esac
    # 0.9.1 之前的 .env 没有记录端口：沿用这类配置时现场确认端口（默认端口被占会自动重问）
    _evp="$(_ev HTTP_PORT)"
    if valid_port "$_evp"; then
        HTTP_PORT="$_evp"
    else
        HTTP_PORT="$(ask_port 'Nginx HTTP 访问端口（旧 .env 未记录端口，请确认）' "$HTTP_PORT")"
    fi
    _evp="$(_ev HTTPS_PORT)"
    if valid_port "$_evp"; then
        HTTPS_PORT="$_evp"
    elif [ "$HTTP_ONLY" -eq 0 ]; then
        HTTPS_PORT="$(ask_port 'Nginx HTTPS 访问端口（旧 .env 未记录端口，请确认）' "$HTTPS_PORT")"
        while [ "$HTTPS_PORT" = "$HTTP_PORT" ]; do
            warn "HTTPS 端口不能与 HTTP 端口（${HTTP_PORT}）相同"
            HTTPS_PORT="$(ask_port 'Nginx HTTPS 访问端口' "$HTTPS_PORT")"
        done
    else
        HTTPS_PORT=443
    fi
    log "沿用 .env：域名 ${DOMAIN:-<未填写>}、HTTP 端口 ${HTTP_PORT}、HTTPS 端口 ${HTTPS_PORT}、$([ "$HTTP_ONLY" -eq 1 ] && echo '仅 HTTP' || echo 'HTTPS')"
    log "如需修改域名、证书或端口，请重跑并选「覆盖(o)」"
fi

if [ "$ASSUME_YES" -eq 0 ] && [ "$ENV_DECISION" != "reuse" ]; then
    [ -z "$DOMAIN" ] && DOMAIN="$(ask '站点域名（如 blog.example.com）')"
    if [ "$CERT_FLAG_SET" -eq 0 ]; then
        ans="$(ask "是否申请 Let's Encrypt 证书并启用 HTTPS？（y=申请 / n=只部署 HTTP）" 'y')"
        case "$ans" in
            n|N|no|NO|否) HTTP_ONLY=1 ;;
            *) HTTP_ONLY=0 ;;
        esac
        CERT_FLAG_SET=1
    fi
    if [ "$PORT_FLAG_SET" -eq 0 ]; then
        HTTP_PORT="$(ask_port 'Nginx HTTP 访问端口' "$HTTP_PORT")"
        if [ "$HTTP_ONLY" -eq 0 ]; then
            HTTPS_PORT="$(ask_port 'Nginx HTTPS 访问端口' "$HTTPS_PORT")"
            while [ "$HTTPS_PORT" = "$HTTP_PORT" ]; do
                warn "HTTPS 端口不能与 HTTP 端口（${HTTP_PORT}）相同"
                HTTPS_PORT="$(ask_port 'Nginx HTTPS 访问端口' "$HTTPS_PORT")"
            done
        fi
        PORT_FLAG_SET=1
    fi
    if [ -z "$EMAIL" ]; then
        if [ "$HTTP_ONLY" -eq 0 ]; then
            EMAIL="$(ask 'ACME 证书邮箱')"
        else
            EMAIL="$(ask '管理员邮箱（同时作为 ACME 邮箱，可留空）' "admin@${DOMAIN:-example.com}")"
        fi
    fi
    [ -z "$SITE_NAME" ] && SITE_NAME="$(ask '站点名称' '我的博客')"
    if [ "$SITE_DESC_SET" -eq 0 ]; then SITE_DESC="$(ask '站点描述（分享卡片与 RSS 用，可留空直接回车）' '')"; fi
    [ -z "$ADMIN_USER" ] && ADMIN_USER="$(ask '管理员用户名' 'admin')"
    if [ -z "$ADMIN_PASS" ]; then
        if [ -f "$ENV_FILE" ] && grep -q '^PAGELLA_INIT_ADMIN_PASS=' "$ENV_FILE"; then
            ADMIN_PASS="$(ask '管理员密码（回车沿用现有密码）')"
        else
            ADMIN_PASS="$(ask '管理员密码（回车自动生成 24 位）')"
        fi
    fi
    [ -z "$TZ_NAME" ] && TZ_NAME="$(ask '站点时区（IANA）' 'Asia/Shanghai')"
fi

if [ -z "$DOMAIN" ]; then
    err "缺少站点域名（--domain）"
    exit 1
fi
if [ "$HTTP_ONLY" -eq 0 ] && [ -z "$EMAIL" ]; then
    err "申请证书需要 --email；不需要 HTTPS 请加 --no-cert（或 --http-only）"
    exit 1
fi

# 端口合法性（交互模式已在 ask_port 里校验，这里兜底 CLI 传入与端口冲突）
if ! valid_port "$HTTP_PORT"; then
    err "--http-port 必须是 1-65535 的整数：${HTTP_PORT}"
    exit 1
fi
if [ "$HTTP_PORT" = "8787" ]; then
    err "HTTP 端口不能是 8787（Pagella 应用内部回环端口），请换一个（如 8080）"
    exit 1
fi
if ! valid_port "$HTTPS_PORT"; then
    err "--https-port 必须是 1-65535 的整数：${HTTPS_PORT}"
    exit 1
fi
if [ "$HTTPS_PORT" = "8787" ]; then
    err "HTTPS 端口不能是 8787（Pagella 应用内部回环端口），请换一个（如 8443）"
    exit 1
fi
if [ "$HTTP_ONLY" -eq 0 ] && [ "$HTTPS_PORT" = "$HTTP_PORT" ]; then
    err "HTTP 端口与 HTTPS 端口不能相同（都是 ${HTTP_PORT}）"
    exit 1
fi

# 只允许合法域名字符（TEST 模式下允许 localhost）
case "$DOMAIN" in
    *[!a-zA-Z0-9.-]*)
        err "域名格式不合法：${DOMAIN}"
        exit 1
        ;;
esac
if [ "$DOMAIN" = "localhost" ] && [ "$TEST_MODE" != "1" ] && [ "$HTTP_ONLY" -eq 0 ]; then
    err "localhost 无法申请证书，请加 --no-cert / --http-only"
    exit 1
fi

# 密码：已有 .env 且本次没给 --admin-pass 时沿用旧密码（避免重配后打印出实际未生效的新密码）
if [ -z "$ADMIN_PASS" ] && [ -f "$ENV_FILE" ]; then
    ADMIN_PASS="$(grep -m1 '^PAGELLA_INIT_ADMIN_PASS=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
fi
# 缺省自动生成 24 位（只含字母数字，避免 shell 特殊字符），最后只打印一次
if [ -z "$ADMIN_PASS" ]; then
    ADMIN_PASS="$(openssl rand -base64 48 | tr -dc 'A-Za-z0-9' | head -c 24)"
    ADMIN_PASS_GENERATED=1
fi
if [ "${#ADMIN_PASS}" -lt 12 ]; then
    err "管理员密码至少 12 位"
    exit 1
fi
SITE_NAME="${SITE_NAME:-我的博客}"

# 对外地址：默认按协议 + 域名 + 非默认端口拼接；自定义外部反代可用 --public-url 覆盖
if [ "$HTTP_ONLY" -eq 1 ]; then
    DEFAULT_SCHEME="http"
    DEFAULT_PORT_SUFFIX=""
    [ "$HTTP_PORT" != "80" ] && DEFAULT_PORT_SUFFIX=":${HTTP_PORT}"
else
    DEFAULT_SCHEME="https"
    DEFAULT_PORT_SUFFIX=""
    [ "$HTTPS_PORT" != "443" ] && DEFAULT_PORT_SUFFIX=":${HTTPS_PORT}"
fi
PUBLIC_URL="${PUBLIC_URL_OVERRIDE:-${DEFAULT_SCHEME}://${DOMAIN}${DEFAULT_PORT_SUFFIX}}"
case "$PUBLIC_URL" in
    http://*|https://*) ;;
    *) err "--public-url 必须是 http:// 或 https:// 开头的完整地址：${PUBLIC_URL}"; exit 1 ;;
esac

if [ "$MIRROR" = "cn" ]; then
    if [ -z "${DOCKER_APT_MIRROR:-}" ] && [ -z "${DOCKER_REGISTRY_MIRROR:-}" ]; then
        err "--mirror cn 需要同时提供环境变量 DOCKER_APT_MIRROR 与/或 DOCKER_REGISTRY_MIRROR（脚本不猜镜像来源）"
        exit 1
    fi
fi

# ---------------------------------------------------------------------------
# [1/8] 预检
# ---------------------------------------------------------------------------
step 1 "预检：系统、资源、目录与端口"

ARCH="$(uname -m)"
case "$ARCH" in
    x86_64|aarch64) ;;
    *) err "不支持的架构：${ARCH}（仅支持 x86_64 / aarch64）"; exit 1 ;;
esac

OS_ID="unknown"; OS_VER="unknown"; OS_PRETTY="unknown"
if [ -r /etc/os-release ]; then
    # 在子 shell 里读取 /etc/os-release：其中 VERSION 会覆盖本脚本的 VERSION（Pagella 版本号）
    OS_ID="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${ID:-unknown}")"
    OS_VER="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${VERSION_ID:-unknown}")"
    OS_PRETTY="$(. /etc/os-release >/dev/null 2>&1; printf '%s' "${PRETTY_NAME:-unknown}")"
fi
case "${OS_ID}:${OS_VER}" in
    ubuntu:24.04|debian:12|debian:13) log "系统：${OS_PRETTY}（受支持）" ;;
    *)
        if [ "$ASSUME_YES" -eq 1 ] || [ "$TEST_MODE" = "1" ]; then
            warn "系统 ${OS_ID} ${OS_VER} 不在白名单（Ubuntu 24.04 / Debian 12 / Debian 13），继续执行"
        else
            warn "系统 ${OS_ID} ${OS_VER} 不在白名单（推荐 Ubuntu 24.04 / Debian 12 / Debian 13）"
            ans="$(ask '仍要继续？输入 yes 继续' 'no')"
            if [ "$ans" != "yes" ]; then
                err "已取消"
                exit 1
            fi
        fi
        ;;
esac

if [ "$TEST_MODE" != "1" ]; then
    MEM_MB="$(awk '/MemTotal/ {printf "%d", $2/1024}' /proc/meminfo 2>/dev/null || echo 0)"
    if [ "${MEM_MB:-0}" -lt 768 ]; then
        err "内存不足：${MEM_MB}MB < 768MB，无法运行"
        exit 1
    elif [ "${MEM_MB:-0}" -lt 1536 ]; then
        warn "内存 ${MEM_MB}MB < 1.5GB，构建镜像或图片转码时可能吃紧"
    fi
    AVAIL_KB="$(df -Pk /var 2>/dev/null | awk 'NR==2 {print $4}')"
    AVAIL_GB=$(( ${AVAIL_KB:-0} / 1024 / 1024 ))
    if [ "$AVAIL_GB" -lt 5 ]; then
        err "可用磁盘不足：${AVAIL_GB}GB < 5GB（/var 所在分区）"
        exit 1
    fi
fi

for need_file in deploy/docker/setup.sh docker-compose.yml deploy/docker/.env.example; do
    if [ ! -e "${APP_DIR}/${need_file}" ]; then
        err "缺少 ${APP_DIR}/${need_file}，请在完整的发布包/仓库目录内执行"
        exit 1
    fi
done

# Docker 数据目录文件系统检查（SQLite WAL 在 overlay 上 fsync 与文件锁有风险）
if [ "$TEST_MODE" != "1" ]; then
    DOCKER_FS_TARGET="/var/lib/docker"
    [ -d "$DOCKER_FS_TARGET" ] || DOCKER_FS_TARGET="/var/lib"
    FS_TYPE="$(df -PT "$DOCKER_FS_TARGET" 2>/dev/null | awk 'NR==2 {print $2}' || echo unknown)"
    case "$FS_TYPE" in
        ext4|xfs|btrfs) log "数据盘文件系统：${FS_TYPE}（推荐）" ;;
        *)
            warn "数据盘文件系统为 ${FS_TYPE}：SQLite WAL 在 overlay 上 fsync 与文件锁有风险"
            if [ "$ASSUME_YES" -eq 0 ]; then
                ans="$(ask '仍要继续？输入 yes 继续' 'no')"
                [ "$ans" = "yes" ] || { err "已取消"; exit 1; }
            fi
            ;;
    esac
fi

# Nginx 监听端口占用检查（默认 80/443，或 --http-port / --https-port 指定的端口；非本 compose 项目占用则拒绝）
if command -v ss >/dev/null 2>&1 && [ "$TEST_MODE" != "1" ]; then
    CHECK_PORTS="${HTTP_PORT}"
    [ "$HTTP_ONLY" -eq 0 ] && CHECK_PORTS="${HTTP_PORT} ${HTTPS_PORT}"
    for port in $CHECK_PORTS; do
        HOLDERS="$(ss -ltnpH "sport = :${port}" 2>/dev/null || true)"
        if [ -n "$HOLDERS" ]; then
            if port_used_by_other "$port"; then
                err "端口 ${port} 已被其他进程占用："
                printf '%s\n' "$HOLDERS" >&2
                err "可换空闲端口重跑（例如加 --http-port 8080 --https-port 8443），或先停止占用进程，再由外部反代转发到新端口"
                exit 1
            else
                log "端口 ${port} 已由本项目的 app 容器持有，沿用"
            fi
        fi
    done
fi
# 8787 占用检查（app 用 host 网络）：宿主机裸机安装的 pagella 服务会抢占该端口，
# 表现为 compose 里 app 容器反复重启、日志 Address already in use，这里提前给出明确原因。
if command -v ss >/dev/null 2>&1 && [ "$TEST_MODE" != "1" ]; then
    HOLDERS="$(ss -ltnpH "sport = :8787" 2>/dev/null || true)"
    if [ -n "$HOLDERS" ]; then
        if [ -f "$ENV_FILE" ] && (cd "$APP_DIR" && docker compose ps --status running --services 2>/dev/null | grep -qx app); then
            log "端口 8787 已由本项目的 app 容器持有，沿用"
        else
            err "端口 8787 已被占用（通常是宿主机裸机安装的 pagella 服务）："
            printf '%s\n' "$HOLDERS" >&2
            err "请先停止占用进程（sudo systemctl stop pagella）后重试"
            exit 1
        fi
    fi
fi
log "预检通过：架构 ${ARCH}，域名 ${DOMAIN}，对外地址 ${PUBLIC_URL}$([ "$HTTP_ONLY" -eq 1 ] && echo '（仅 HTTP）')"

# ---------------------------------------------------------------------------
# [2/8] 安装 Docker（已有或 --skip-docker-install 则跳过）
# ---------------------------------------------------------------------------
step 2 "Docker 与 Compose v2"

compose_ok() {
    docker compose version >/dev/null 2>&1
}

if [ "$SKIP_DOCKER_INSTALL" -eq 1 ] || command -v docker >/dev/null 2>&1; then
    if command -v docker >/dev/null 2>&1 && compose_ok; then
        log "Docker 已安装：$(docker --version)，$(docker compose version)"
    elif [ "$SKIP_DOCKER_INSTALL" -eq 1 ]; then
        err "指定了 --skip-docker-install，但没有可用的 docker + compose v2"
        exit 1
    else
        log "检测到 docker 但缺少 compose v2，尝试通过官方脚本补装"
        SKIP_DOCKER_INSTALL=0
    fi
fi

if ! command -v docker >/dev/null 2>&1 || ! compose_ok; then
    if [ "${MIRROR:-}" = "cn" ] && [ -n "${DOCKER_APT_MIRROR:-}" ]; then
        log "通过国内镜像源安装 Docker：${DOCKER_APT_MIRROR}"
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -y
        apt-get install -y --no-install-recommends ca-certificates curl gnupg
        install -m 0755 -d /etc/apt/keyrings
        if [ "${OS_ID}" = "ubuntu" ]; then
            OS_REPO="ubuntu"
        else
            OS_REPO="debian"
        fi
        curl -fsSL "${DOCKER_APT_MIRROR}/gpg" | gpg --dearmor -o /etc/apt/keyrings/docker.gpg
        chmod a+r /etc/apt/keyrings/docker.gpg
        printf 'deb [arch=%s signed-by=/etc/apt/keyrings/docker.gpg] %s %s %s\n' \
            "$(dpkg --print-architecture)" "${DOCKER_APT_MIRROR}" "${OS_REPO}" \
            "$( [ "${OS_REPO}" = "ubuntu" ] && echo "${VERSION_CODENAME:-noble}" || echo "${VERSION_CODENAME:-bookworm}" )" \
            > /etc/apt/sources.list.d/docker.list
        apt-get update -y
        apt-get install -y --no-install-recommends docker-ce docker-ce-cli containerd.io docker-compose-plugin
    else
        log "通过 get.docker.com 安装 Docker"
        if ! curl -fsSL https://get.docker.com | sh; then
            err "Docker 安装失败：请检查网络，或改用 --mirror cn 并设置 DOCKER_APT_MIRROR"
            exit 1
        fi
    fi
    if ! compose_ok; then
        err "已安装 docker，但缺少 compose v2（docker compose version 失败）"
        exit 1
    fi
fi

if ! docker info >/dev/null 2>&1; then
    log "启动 Docker 服务"
    systemctl enable --now docker >/dev/null 2>&1 || true
    sleep 2
fi
if ! docker info >/dev/null 2>&1; then
    err "Docker 守护进程未运行：systemctl status docker 查看原因"
    exit 1
fi

if [ -n "${DOCKER_REGISTRY_MIRROR:-}" ]; then
    mkdir -p /etc/docker
    if [ ! -f /etc/docker/daemon.json ]; then
        printf '{\n  "registry-mirrors": ["%s"]\n}\n' "${DOCKER_REGISTRY_MIRROR}" > /etc/docker/daemon.json
        systemctl restart docker >/dev/null 2>&1 || true
        sleep 2
    else
        log "已存在 /etc/docker/daemon.json，不改写（如需镜像加速请手工合并 registry-mirrors）"
    fi
fi

# ---------------------------------------------------------------------------
# [3/8] 生成 .env
# ---------------------------------------------------------------------------
step 3 "生成配置 .env（0600）"

ENV_WRITE=1
if [ -f "$ENV_FILE" ] && [ "$RECONFIGURE" -eq 0 ]; then
    if [ "$ASSUME_YES" -eq 1 ]; then
        if [ "$EXPLICIT_FLAGS" -eq 1 ]; then
            ENV_WRITE=1
            log "已有 .env，但本次显式指定了配置参数：按新参数重写 .env（旧文件会备份为 .env.bak.<ts>）"
        else
            ENV_WRITE=0
            log ".env 已存在且未指定新的配置参数：沿用现有 .env（如需覆盖请加 --reconfigure）"
        fi
    elif [ "$ENV_DECISION" = "reuse" ]; then
        ENV_WRITE=0
        log "沿用现有 .env（不动其中的域名、邮箱、管理员密码）"
    elif [ "$ENV_DECISION" = "overwrite" ]; then
        ENV_WRITE=1
    else
        # 兜底：交互模式但前面没问过（正常不会走到）
        ans="$(ask '.env 已存在：沿用(k) / 覆盖旧文件并备份为 .env.bak.<ts>(o) / 退出(q)' 'k')"
        case "$ans" in
            k|K|沿用) ENV_WRITE=0 ;;
            o|O|覆盖) ENV_WRITE=1 ;;
            *) err "已取消"; exit 1 ;;
        esac
    fi
fi

if [ "$ENV_WRITE" -eq 1 ]; then
    if [ -f "$ENV_FILE" ]; then
        cp -p "$ENV_FILE" "${ENV_FILE}.bak.$(date +%Y%m%d%H%M%S)"
        log "已备份旧 .env 为 .env.bak.<ts>"
    fi
    ADMIN_MAIL_FINAL="${EMAIL:-admin@${DOMAIN}}"
    NGINX_CONF_DEFAULT="nginx.conf.tmpl"
    umask 077
    cat > "$ENV_FILE" <<EOF
# 由 deploy/docker/setup.sh 于 $(date '+%Y-%m-%d %H:%M:%S') 生成（Pagella ${VERSION}），权限 0600。
DOMAIN=${DOMAIN}
PUBLIC_URL=${PUBLIC_URL}
ACME_EMAIL=${EMAIL}
HTTP_PORT=${HTTP_PORT}
HTTPS_PORT=${HTTPS_PORT}
NGINX_CONF=${NGINX_CONF_DEFAULT}
PAGELLA_INIT=1
PAGELLA_INIT_SITE_NAME=${SITE_NAME}
PAGELLA_INIT_SITE_DESCRIPTION=${SITE_DESC}
PAGELLA_INIT_TIMEZONE=${TZ_NAME}
PAGELLA_INIT_ADMIN_USER=${ADMIN_USER}
PAGELLA_INIT_ADMIN_MAIL=${ADMIN_MAIL_FINAL}
PAGELLA_INIT_ADMIN_PASS=${ADMIN_PASS}
EOF
    umask 022
    chmod 600 "$ENV_FILE"
    log "已写入 ${ENV_FILE}（0600）"
else
    # 沿用时从 .env 读回真实密码/邮箱，避免收尾输出误导
    ADMIN_PASS=""
    ADMIN_PASS_GENERATED=0
    if grep -q '^PAGELLA_INIT_ADMIN_PASS=' "$ENV_FILE"; then
        ADMIN_PASS="$(grep '^PAGELLA_INIT_ADMIN_PASS=' "$ENV_FILE" | head -n1 | cut -d= -f2-)"
    fi
    if grep -q '^PAGELLA_INIT_ADMIN_USER=' "$ENV_FILE"; then
        ADMIN_USER="$(grep '^PAGELLA_INIT_ADMIN_USER=' "$ENV_FILE" | head -n1 | cut -d= -f2-)"
    fi
    # 端口与对外地址以 .env 为准（避免界面里填的新端口实际没生效却按新端口做健康检查）
    _env_p="$(grep -m1 '^HTTP_PORT=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
    valid_port "$_env_p" && HTTP_PORT="$_env_p"
    _env_p="$(grep -m1 '^HTTPS_PORT=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
    valid_port "$_env_p" && HTTPS_PORT="$_env_p"
    _env_u="$(grep -m1 '^PUBLIC_URL=' "$ENV_FILE" 2>/dev/null | cut -d= -f2- || true)"
    [ -n "$_env_u" ] && PUBLIC_URL="$_env_u"
    # 旧版 .env 可能还没有 HTTP_PORT / HTTPS_PORT / PUBLIC_URL 键，或端口是刚才沿用旧配置时补录的：
    # 把本次实际使用的值写回 .env（已存在则更新、缺键则追加），否则 docker compose 会按默认 80/443
    # 起 Nginx，与交互输入和健康检查端口不一致
    _put_env_kv() {
        if grep -q "^$1=" "$ENV_FILE"; then
            sed -i "s|^$1=.*|$1=$2|" "$ENV_FILE"
        else
            printf '%s=%s\n' "$1" "$2" >> "$ENV_FILE"
        fi
    }
    _put_env_kv HTTP_PORT "$HTTP_PORT"
    _put_env_kv HTTPS_PORT "$HTTPS_PORT"
    _put_env_kv PUBLIC_URL "$PUBLIC_URL"
    chmod 600 "$ENV_FILE"
    log "沿用 .env：HTTP 端口 ${HTTP_PORT}、HTTPS 端口 ${HTTPS_PORT}、对外地址 ${PUBLIC_URL}"
fi

# 后续 compose 命令统一在 APP_DIR 下执行（自动读取 .env）
cd "$APP_DIR"

# ---------------------------------------------------------------------------
# [4/8] 取镜像（单镜像：应用 + Nginx 反代合一；本地已有同版本镜像则直接用）
# ---------------------------------------------------------------------------
step 4 "获取镜像"

IMAGE_REF="docker.io/izyw/pagella:${VERSION}"
log "本次只需 1 个镜像（博客程序与 Nginx 反代已合并在同一镜像内）："
log "  - izyw/pagella:${VERSION}   Pagella 博客 + Nginx（HTTPS、Brotli、HTTP/3、静态页直出）"

if docker image inspect "$IMAGE_REF" >/dev/null 2>&1; then
    log "本地已有镜像 ${IMAGE_REF}，跳过拉取（如需更新请先 docker rmi ${IMAGE_REF}）"
elif docker compose pull app; then
    log "镜像拉取完成（${IMAGE_REF}）"
else
    warn "从镜像仓库拉取失败，尝试本地构建（需要 Dockerfile 与网络/缓存）"
    if docker compose build app; then
        log "本地构建完成"
    else
        err "镜像拉取与本地构建均失败。可选替代："
        err "  1) 配置镜像加速（export DOCKER_REGISTRY_MIRROR=… 后重跑，或改 /etc/docker/daemon.json）；或"
        err "  2) 离线导入：在能联网的机器 docker pull izyw/pagella:${VERSION} && docker save izyw/pagella:${VERSION} | gzip > pagella-image.tgz，"
        err "     scp 到本机后 docker load -i pagella-image.tgz，再重跑本脚本（检测到本地镜像即直接使用）"
        exit 3
    fi
fi

# ---------------------------------------------------------------------------
# [5/8] 起应用（单容器内同时起 Pagella 与 Nginx）
# ---------------------------------------------------------------------------
step 5 "启动容器并等待健康检查（最多 60s）"

docker compose up -d app

APP_READY=0
for i in $(seq 1 30); do
    if docker compose exec -T app pagella health >/dev/null 2>&1; then
        APP_READY=1
        break
    fi
    sleep 2
    if [ $((i % 5)) -eq 0 ]; then
        log "等待应用就绪…（$((i * 2))s）"
    fi
done
if [ "$APP_READY" -ne 1 ]; then
    err "应用在 60s 内未通过健康检查，最近日志："
    docker compose logs --tail=80 app >&2 || true
    exit 1
fi
log "容器已就绪：Pagella 127.0.0.1:8787（仅回环）+ Nginx ${HTTP_PORT}"

# ---------------------------------------------------------------------------
# [6/8] 反代模板、证书与 HTTPS
# ---------------------------------------------------------------------------
step 6 "配置反向代理与证书$([ "$HTTP_ONLY" -eq 1 ] && echo '（仅 HTTP）')"

set_env_key() {
    local key="$1" val="$2"
    if grep -q "^${key}=" "$ENV_FILE"; then
        sed -i "s|^${key}=.*|${key}=${val}|" "$ENV_FILE"
    else
        printf '%s=%s\n' "$key" "$val" >> "$ENV_FILE"
    fi
}

wait_http() {
    local url="$1" tries="$2" n=0
    local -a tls_args=()
    # 冒烟模式不校验证书链，否则 curl 直接失败
    if [ "$TEST_MODE" = "1" ]; then tls_args=(-k); fi
    while [ "$n" -lt "$tries" ]; do
        if curl -fsS --max-time 3 "${tls_args[@]}" "${url}" >/dev/null 2>&1; then
            return 0
        fi
        n=$((n + 1))
        sleep 2
    done
    return 1
}

# 健康检查用的访问地址（自定义非默认端口时要带端口）
HTTP_AUTHORITY="${DOMAIN}"
[ "$HTTP_PORT" != "80" ] && HTTP_AUTHORITY="${DOMAIN}:${HTTP_PORT}"
HTTPS_AUTHORITY="${DOMAIN}"
[ "$HTTPS_PORT" != "443" ] && HTTPS_AUTHORITY="${DOMAIN}:${HTTPS_PORT}"

# 先确保服务端模板是 HTTP 版（ACME webroot 走 ${HTTP_PORT}；沿用旧 .env 时可能还停在 https 模板/证书已失效）
set_env_key "NGINX_CONF" "nginx.conf.tmpl"
docker compose up -d app
if [ "$HTTP_ONLY" -eq 1 ]; then
    if wait_http "http://${HTTP_AUTHORITY}/healthz" 30; then
        log "HTTP 站点可用：http://${HTTP_AUTHORITY}/healthz"
    else
        err "HTTP 站点在 60s 内未就绪，最近日志："
        docker compose logs --tail=80 app >&2 || true
        exit 2
    fi
else
    if ! wait_http "http://${HTTP_AUTHORITY}/healthz" 30; then
        warn "HTTP 阶段健康检查未通过，仍尝试申请证书（可能 DNS 未生效）"
    fi
    if [ "$HTTP_PORT" != "80" ]; then
        warn "HTTP 端口为 ${HTTP_PORT}（非 80）：申请 Let's Encrypt 证书仍需公网 80 能访问域名的 /.well-known/acme-challenge/；"
        warn "  请确认已有外部反代把 ${DOMAIN}:80 转发到本机 ${HTTP_PORT}，否则证书申请会失败（可先用 --no-cert 只部署 HTTP）"
    fi
    CERT_FILE="${APP_DIR}/certbot/conf/live/${DOMAIN}/fullchain.pem"
    if [ -f "$CERT_FILE" ]; then
        log "检测到已有证书 ${CERT_FILE}：跳过重复申请（续期见 /etc/cron.d/pagella-certbot 或手动 certbot renew）"
    else
        CERT_ARGS=()
        if [ "$ACME_STAGING" -eq 1 ]; then
            CERT_ARGS=(--staging)
        fi
        set +e
        if [ "${#CERT_ARGS[@]}" -gt 0 ]; then
            docker compose --profile certbot run --rm certbot "${CERT_ARGS[@]}"
        else
            docker compose --profile certbot run --rm certbot
        fi
        CERT_RC=$?
        set -e
        if [ "$CERT_RC" -ne 0 ]; then
            err "证书申请失败（站点仍保持 HTTP 可用，可用 http://${HTTP_AUTHORITY}/ 验证）"
            err "排查要点：域名 DNS 是否已指向本机；云安全组与防火墙是否放行 80；域名是否被拦截；"
            err "若用了自定义 --http-port，外部 80 是否已转发到 ${HTTP_PORT}；"
            err "也可加 --acme-staging 先试跑，或先用 --no-cert / --http-only 只部署 HTTP"
            exit 2
        fi
    fi
    set_env_key "NGINX_CONF" "nginx-https.conf.tmpl"
    docker compose up -d app
    if wait_http "https://${HTTPS_AUTHORITY}/healthz" 15; then
        log "HTTPS 站点可用：https://${HTTPS_AUTHORITY}/healthz"
    else
        warn "HTTPS 验证未通过，回滚到 HTTP 模板"
        set_env_key "NGINX_CONF" "nginx.conf.tmpl"
        docker compose up -d app
        err "HTTPS 未在 30s 内就绪（证书可能尚未生效或 ${HTTPS_PORT} 端口未放行），已回滚为 HTTP 模板；请检查 certbot 日志后重跑"
        exit 2
    fi
fi

# ---------------------------------------------------------------------------
# [7/8] 安全加固（全部幂等）
# ---------------------------------------------------------------------------
step 7 "安全加固与断言"

chmod 600 "$ENV_FILE"
mkdir -p "${APP_DIR}/certbot/conf" "${APP_DIR}/certbot/www"
chmod 700 "${APP_DIR}/certbot/conf" 2>/dev/null || true
# www 必须 755：ACME HTTP-01 挑战文件由 nginx worker（容器内非 root 的 nginx 用户）读取，700 会 403
chmod 755 "${APP_DIR}/certbot/www" 2>/dev/null || true
log ".env 权限 600、certbot/conf 权限 700、certbot/www 权限 755"

# 断言：8787 只监听回环（host 网络下应用直接绑宿主回环）
if command -v ss >/dev/null 2>&1; then
    LISTEN_8787="$(ss -ltnH 'sport = :8787' 2>/dev/null || true)"
    if [ -z "$LISTEN_8787" ]; then
        warn "未发现 8787 监听（应用可能尚未完成启动），跳过端口断言"
    elif printf '%s\n' "$LISTEN_8787" | grep -Eq '(0\.0\.0\.0:8787|\[::\]:8787|\*:8787)'; then
        err "8787 监听在非回环地址上！应用端口不得对外暴露："
        printf '%s\n' "$LISTEN_8787" >&2
        exit 1
    else
        log "端口断言通过：8787 仅监听回环"
    fi
else
    warn "系统没有 ss 命令，无法断言 8787 监听地址（建议安装 iproute2）"
fi

# 防火墙：只在 ufw 已激活时追加放行规则，不擅自 enable
if command -v ufw >/dev/null 2>&1; then
    UFW_STATE="$(ufw status 2>/dev/null | head -n1 || true)"
    case "$UFW_STATE" in
        *active*)
            ufw allow 22/tcp >/dev/null 2>&1 || true
            ufw allow 80/tcp >/dev/null 2>&1 || true
            ufw allow 443/tcp >/dev/null 2>&1 || true
            ufw allow 443/udp >/dev/null 2>&1 || true
            log "ufw 已激活：已放行 22/tcp、80/tcp、443/tcp、443/udp（未改开机自启）"
            ;;
        *)
            log "ufw 未激活：不擅自启用；请在云安全组放行 80/443（不要放行 8787）"
            ;;
    esac
else
    log "没有 ufw：请在云安全组放行 80/443（不要放行 8787）"
fi

# 每日备份 cron（02:30，容器内 VACUUM INTO）
if [ -d /etc/cron.d ]; then
    cat > /etc/cron.d/pagella-backup <<EOF
# Pagella 每日数据库备份（deploy/docker/setup.sh 生成）
SHELL=/bin/sh
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
30 2 * * * root cd ${APP_DIR} && docker compose exec -T app pagella backup --keep 14 >/dev/null 2>&1
EOF
    chmod 644 /etc/cron.d/pagella-backup
    log "已写入 /etc/cron.d/pagella-backup（每日 02:30 备份）"

    if [ -f "${APP_DIR}/certbot/conf/live/${DOMAIN}/fullchain.pem" ]; then
        cat > /etc/cron.d/pagella-certbot <<EOF
# Pagella 证书自动续期（deploy/docker/setup.sh 生成；每月 1 日 04:00）
SHELL=/bin/sh
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
0 4 1 * * root cd ${APP_DIR} && docker compose --profile certbot run --rm --entrypoint certbot certbot renew --quiet && docker compose exec -T app nginx -s reload
EOF
        chmod 644 /etc/cron.d/pagella-certbot
        log "已写入 /etc/cron.d/pagella-certbot（每月续期并热加载）"
    fi
else
    warn "没有 /etc/cron.d，跳过 cron 安装；请自行把 pagella backup 加入计划任务"
fi

# 响应头断言（失败只告警，不阻塞）
check_header() {
    local url="$1" name="$2" pattern="$3"
    local hdrs
    local -a tls_args=()
    # 冒烟模式允许跳过证书链校验
    if [ "$TEST_MODE" = "1" ]; then tls_args=(-k); fi
    hdrs="$(curl -fsSI --max-time 5 "${tls_args[@]}" "$url" 2>/dev/null | tr -d '\r' || true)"
    if [ -z "$hdrs" ]; then
        warn "响应头断言跳过：无法请求 ${url}"
        return 0
    fi
    if printf '%s\n' "$hdrs" | grep -Eiq "^${name}:.*${pattern}"; then
        log "响应头断言通过：${url} → ${name}"
    else
        warn "响应头断言未通过：${url} 缺少 ${name}（期望匹配 ${pattern}）"
    fi
}
SCHEME="https"
# --http-only 或尚未切到 https 模板时是纯 HTTP
if [ "$HTTP_ONLY" -eq 1 ] || ! grep -q '^NGINX_CONF=nginx-https.conf.tmpl' "$ENV_FILE"; then
    SCHEME="http"
    BASE_URL="http://${HTTP_AUTHORITY}"
else
    SCHEME="https"
    BASE_URL="https://${HTTPS_AUTHORITY}"
fi
check_header "${BASE_URL}/healthz" "x-content-type-options" "nosniff"
check_header "${BASE_URL}/healthz" "content-security-policy" "default-src"
# CSP 由应用生成（带逐请求 nonce），Tier 0 静态首页由 Nginx 直出不经过应用、本身没有 CSP，
# 因此页面级 CSP 断言打在回源页面 /admin/login 上（两档都回源）。
check_header "${BASE_URL}/admin/login" "content-security-policy" "default-src"
if [ "$SCHEME" = "https" ]; then
    check_header "${BASE_URL}/" "strict-transport-security" "max-age=31536000"
fi
check_header "${BASE_URL}/admin/login" "cache-control" "no-store"

# ---------------------------------------------------------------------------
# [8/8] 收尾输出
# ---------------------------------------------------------------------------
step 8 "完成"

cat <<EOF

====================================================================
  Pagella ${VERSION} 部署完成
--------------------------------------------------------------------
  访问地址：${BASE_URL}
  后台入口：${BASE_URL}/admin
  管理员：  ${ADMIN_USER}
EOF
if [ "$ADMIN_PASS_GENERATED" -eq 1 ] && [ -n "$ADMIN_PASS" ]; then
    cat <<EOF
  初始密码：${ADMIN_PASS}   （仅本次显示，请立即保存并登录后修改）
EOF
else
    cat <<EOF
  初始密码：见 ${ENV_FILE} 的 PAGELLA_INIT_ADMIN_PASS（若曾修改过管理员密码，以实际为准）
EOF
fi
cat <<EOF
  配置文件：${ENV_FILE}（0600）
  Nginx 端口：HTTP ${HTTP_PORT}$([ "$HTTP_ONLY" -eq 0 ] && echo " / HTTPS ${HTTPS_PORT}")
  部署形态：单镜像单容器（Pagella 应用 + Nginx 反代）$([ "$HTTP_ONLY" -eq 1 ] && echo '，仅 HTTP（未申请证书）')
--------------------------------------------------------------------
  常用命令（在 ${APP_DIR} 下执行）：
    docker compose ps                  查看容器状态（应只有 app 一个常驻容器）
    docker compose logs -f app         查看应用与 Nginx 日志
    docker compose exec -T app pagella backup    立即备份数据库
    docker compose pull && docker compose up -d   升级镜像后重启
    docker compose --profile certbot run --rm --entrypoint certbot certbot renew   手动续期证书
  建议：登录后台后立刻修改初始密码，并在「设置」里配置 SMTP 以便接收评论通知与找回密码邮件。
  宿主可选调优（脚本不自动改）：net.core.somaxconn=4096、net.ipv4.tcp_fastopen=3、
    net.ipv4.tcp_congestion_control=bbr + net.core.default_qdisc=fq，写入 /etc/sysctl.d/99-pagella.conf 后 sysctl --system。
====================================================================
EOF
exit 0
