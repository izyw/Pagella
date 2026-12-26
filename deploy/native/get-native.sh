#!/usr/bin/env bash
# Pagella 裸机在线一键安装脚本（版本 0.9.26；不使用 Docker）
#
# 用法（一条命令，运行后在终端逐项询问域名、邮箱、管理员账号密码等）：
#   curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
#
# 说明：
#   - 自动完成：查询最新 Release → 下载 Linux x86_64 发布包（优先体积更小的 .tar.xz，本机没有 xz 或
#     旧版本只有 .tar.gz 时自动回退）→ 校验 SHA256 → 解压到临时目录 → 执行包内的 deploy/native/install.sh，
#     在裸机（systemd + 系统 Nginx + Certbot）上完成安装：
#     装 Nginx/Certbot、安装程序到 /opt/pagella、初始化配置与管理员、申请 Let's Encrypt 证书、
#     启用 443 HTTPS、配置每日备份与证书续期、输出访问地址与管理员初始密码。
#   - 无需 Docker；不需要手动下载、解压或上传任何文件。
#   - 想跳过交互预填？在 -- 后追加 deploy/native/install.sh 选项（--domain / --email / --yes / --site-name /
#     --admin-user / --admin-pass / --timezone / --http-only / --acme-staging / --reconfigure，见 -h）。
#
# 环境变量（可选）：
#   PAGELLA_VERSION=0.9.26          指定版本；不设则取 GitHub 最新 Release，取不到时用脚本内置默认版本
#   PAGELLA_DRY_RUN=1              只下载、校验、解压并打印结果，不执行安装
#   PAGELLA_BASE_URL=...           覆盖下载基地址（默认 https://github.com/izyw/pagella/releases/download/v<ver>）
#   PAGELLA_SHA256=<hex>           直接指定发布包的 SHA256（优先于 SHA256SUMS，测试用）
#   PAGELLA_ALLOW_UNVERIFIED=1     找不到校验文件时允许跳过校验（不推荐）
#   PAGELLA_TEST=1                 冒烟测试模式（透传给 deploy/native/install.sh，允许 localhost、放宽检查）

set -euo pipefail

REPO="izyw/pagella"
DEFAULT_VERSION="0.9.26"
RAW_BASE="https://raw.githubusercontent.com/${REPO}/main"
API_LATEST="https://api.github.com/repos/${REPO}/releases/latest"

log() { printf '[get-pagella-native] %s\n' "$*"; }
warn() { printf '[get-pagella-native][WARN] %s\n' "$*" >&2; }
die() { printf '[get-pagella-native][ERROR] %s\n' "$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Pagella 裸机在线一键安装脚本（不使用 Docker）

用法：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash

不带参数运行即可：下载并校验发布包后，脚本会在终端逐项询问站点域名、ACME 证书邮箱、站点名称、
管理员用户名与密码、时区（直接回车取默认值），随后自动安装 Nginx/Certbot、安装 Pagella、
申请证书并启用 HTTPS 443、配置备份与续期任务，最后打印访问地址与管理员初始密码。

需要预填或无人值守时，在命令末尾加「--」后跟选项：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash -s -- --domain blog.example.com --email you@example.com --yes

常用 deploy/native/install.sh 选项：
  --domain <fqdn>        站点域名（已解析到本机；仅 HTTP 时也可填服务器 IP）
  --email <mail>         ACME 证书邮箱（同时作为管理员邮箱）
  --yes                  非交互，未指定项取默认值
  --site-name <name>     站点名
  --admin-user <name>    管理员用户名（默认 admin）
  --admin-pass <pass>    管理员密码（至少 12 位；缺省自动生成 24 位并只打印一次）
  --timezone <iana>      站点时区（默认 Asia/Shanghai）
  --http-only            只部署 HTTP 80，暂不申请证书
  --acme-staging         用 Let's Encrypt staging 测试环境试跑证书
  --reconfigure          保留已有数据与配置，仅重新生成 Nginx 配置并检查证书
  -h, --help             显示本帮助并退出

环境变量：
  PAGELLA_VERSION        指定要安装的版本（默认取最新 Release，其次内置默认值）
  PAGELLA_DRY_RUN=1      只下载、校验、解压，不执行安装

发布包：优先下载 pagella-<版本>-linux-x86_64.tar.xz（体积约小 28%，需 xz）；本机没有 xz 或
旧版本只有 .tar.gz 时自动改用 .tar.gz。
EOF
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    usage
    exit 0
fi

command -v tar >/dev/null 2>&1 || die "缺少 tar 命令"
command -v sha256sum >/dev/null 2>&1 || die "缺少 sha256sum 命令（coreutils），无法校验安装包"

if command -v curl >/dev/null 2>&1; then
    FETCH_TOOL="curl"
elif command -v wget >/dev/null 2>&1; then
    FETCH_TOOL="wget"
else
    die "需要 curl 或 wget 以下载发布包"
fi

fetch() { # fetch <url> <outfile>
    local url="$1" out="$2"
    if [ "$FETCH_TOOL" = "curl" ]; then
        curl -fsSL --retry 2 --connect-timeout 15 -o "$out" "$url"
    else
        wget -q -T 15 -O "$out" "$url"
    fi
}

fetch_stdout() { # fetch_stdout <url>
    local url="$1"
    if [ "$FETCH_TOOL" = "curl" ]; then
        curl -fsSL --retry 1 --connect-timeout 10 --max-time 20 "$url"
    else
        wget -q -T 10 -O - "$url"
    fi
}

sha256_of() {
    sha256sum "$1" | awk '{print $1}'
}

# ---------------------------------------------------------------------------
# 1) 平台与版本
# ---------------------------------------------------------------------------
ARCH_RAW="$(uname -m 2>/dev/null || echo unknown)"
case "$ARCH_RAW" in
    x86_64|amd64) ARCH="x86_64" ;;
    *) die "当前仅支持 Linux x86_64（检测到 $ARCH_RAW）" ;;
esac
if [ "$(uname -s 2>/dev/null || echo unknown)" != "Linux" ]; then
    die "本脚本面向 Linux 服务器（检测到 $(uname -s 2>/dev/null || echo unknown)）"
fi

VERSION="${PAGELLA_VERSION:-}"
if [ -z "$VERSION" ]; then
    log "查询最新版本：$API_LATEST"
    API_JSON="$(fetch_stdout "$API_LATEST" 2>/dev/null || true)"
    VERSION="$(printf '%s' "$API_JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"v\{0,1\}\([0-9][^"]*\)".*/\1/p' | head -n 1 || true)"
    if [ -z "$VERSION" ]; then
        VERSION="$DEFAULT_VERSION"
        log "未能查询到最新 Release（可能是网络受限或 API 限流），使用内置版本 $VERSION"
    fi
fi
log "目标版本：$VERSION"

INTERACTIVE=0
if [ -r /dev/tty ] && ( : < /dev/tty ) 2>/dev/null; then
    INTERACTIVE=1
fi
if [ "$#" -eq 0 ] && [ "$INTERACTIVE" = "0" ]; then
    die "当前没有可交互终端，无法询问站点域名与邮箱；请改用非交互方式：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash -s -- --yes --domain blog.example.com --email you@example.com"
fi

BASE_URL="${PAGELLA_BASE_URL:-https://github.com/${REPO}/releases/download/v${VERSION}}"
# 优先 .tar.xz（约小 28%）；没有 xz 命令时直接用 .tar.gz；xz 下载失败（如旧版本只发了 gz）也回退 gz
if command -v xz >/dev/null 2>&1; then
    TARBALL="pagella-${VERSION}-linux-${ARCH}.tar.xz"
    TAR_EXTRACT="-xJf"
    TARBALL_FALLBACK="pagella-${VERSION}-linux-${ARCH}.tar.gz"
else
    TARBALL="pagella-${VERSION}-linux-${ARCH}.tar.gz"
    TAR_EXTRACT="-xzf"
    TARBALL_FALLBACK=""
fi

# ---------------------------------------------------------------------------
# 2) 下载并校验到临时目录
# ---------------------------------------------------------------------------
TMP="$(mktemp -d)"
cleanup() { rm -rf "$TMP"; }
trap cleanup EXIT

log "下载：${BASE_URL}/${TARBALL}"
if ! fetch "${BASE_URL}/${TARBALL}" "$TMP/$TARBALL" 2>/dev/null; then
    if [ -n "$TARBALL_FALLBACK" ]; then
        warn "${TARBALL} 下载失败（旧版本可能只提供 .tar.gz），改试 ${TARBALL_FALLBACK}"
        TARBALL="$TARBALL_FALLBACK"
        TAR_EXTRACT="-xzf"
        log "下载：${BASE_URL}/${TARBALL}"
        fetch "${BASE_URL}/${TARBALL}" "$TMP/$TARBALL" || die "下载失败：${BASE_URL}/${TARBALL}
  请确认版本 $VERSION 存在（https://github.com/${REPO}/releases），或检查网络（可用 PAGELLA_VERSION 指定版本）"
    else
        die "下载失败：${BASE_URL}/${TARBALL}
  请确认版本 $VERSION 存在（https://github.com/${REPO}/releases），或检查网络（可用 PAGELLA_VERSION 指定版本）"
    fi
fi

EXPECTED="${PAGELLA_SHA256:-}"
if [ -z "$EXPECTED" ]; then
    for SUM_URL in "${BASE_URL}/SHA256SUMS" "${RAW_BASE}/dist/SHA256SUMS"; do
        if fetch "$SUM_URL" "$TMP/SHA256SUMS" 2>/dev/null; then
            EXPECTED="$(awk -v f="$TARBALL" '{ n=$2; sub(/^\*/, "", n); sub(/^\.\//, "", n); if (n == f) print $1 }' "$TMP/SHA256SUMS" | head -n 1 || true)"
            if [ -n "$EXPECTED" ]; then
                log "校验和来源：$SUM_URL"
                break
            fi
        fi
    done
fi
if [ -z "$EXPECTED" ]; then
    if [ "${PAGELLA_ALLOW_UNVERIFIED:-0}" = "1" ]; then
        warn "未找到 $TARBALL 的 SHA256 校验和，按 PAGELLA_ALLOW_UNVERIFIED=1 跳过校验"
    else
        die "未找到 $TARBALL 的 SHA256 校验和（已尝试 ${BASE_URL}/SHA256SUMS 与 ${RAW_BASE}/dist/SHA256SUMS）；确认无误可设 PAGELLA_ALLOW_UNVERIFIED=1 跳过"
    fi
else
    ACTUAL="$(sha256_of "$TMP/$TARBALL")"
    if [ "$(printf '%s' "$ACTUAL" | tr 'A-F' 'a-f')" != "$(printf '%s' "$EXPECTED" | tr 'A-F' 'a-f')" ]; then
        die "SHA256 不匹配，已拒绝安装：期望 $EXPECTED，实际 $ACTUAL"
    fi
    log "SHA256 校验通过：$ACTUAL"
fi

# ---------------------------------------------------------------------------
# 3) 解压并核对包结构
# ---------------------------------------------------------------------------
log "解压发布包（$TARBALL）"
tar "$TAR_EXTRACT" "$TMP/$TARBALL" -C "$TMP" || die "解压失败：$TARBALL（.tar.xz 需要 xz 命令 / xz-utils）"
PKG_DIR="$TMP/pagella-${VERSION}-linux-${ARCH}"
[ -d "$PKG_DIR" ] || die "发布包目录不符：期望 pagella-${VERSION}-linux-${ARCH}/"
[ -f "$PKG_DIR/deploy/native/install.sh" ] || die "发布包内缺少 deploy/native/install.sh"
[ -f "$PKG_DIR/bin/pagella" ] || die "发布包内缺少 bin/pagella"
[ -f "$PKG_DIR/deploy/nginx/nginx-native.conf.tmpl" ] || die "发布包内缺少 deploy/nginx/nginx-native.conf.tmpl（版本低于 0.7.5？）"

if [ -f "$PKG_DIR/SHA256SUMS" ]; then
    log "校验包内文件（$(grep -c . "$PKG_DIR/SHA256SUMS" || true) 项）"
    ( cd "$PKG_DIR" && sha256sum -c --quiet SHA256SUMS ) || die "包内文件校验失败"
fi

if [ "${PAGELLA_DRY_RUN:-0}" = "1" ]; then
    log "DRY-RUN：下载、校验、解压均通过（版本 $VERSION，包目录 $PKG_DIR）"
    log "DRY-RUN：实际安装会执行 bash deploy/native/install.sh $*"
    exit 0
fi

if [ "$(id -u)" -ne 0 ]; then
    die "请以 root 运行：curl -fsSL ... | sudo bash"
fi

# ---------------------------------------------------------------------------
# 4) 交给包内 deploy/native/install.sh 完成裸机安装（交互输入从终端读取，避免管道 stdin 已 EOF）
# ---------------------------------------------------------------------------
log "开始执行 deploy/native/install.sh（未通过参数提供的项将在终端询问）"
if [ -r /dev/tty ] && [ -t 0 ] 2>/dev/null; then
    bash "$PKG_DIR/deploy/native/install.sh" "$@"
elif [ -r /dev/tty ] && ( : < /dev/tty ) 2>/dev/null; then
    bash "$PKG_DIR/deploy/native/install.sh" "$@" < /dev/tty
else
    bash "$PKG_DIR/deploy/native/install.sh" "$@"
fi
