#!/usr/bin/env bash
# Pagella Docker 一键安装脚本（脚本会自动安装 Docker 并运行单镜像 izyw/pagella；不使用 Docker 的裸机安装请用 deploy/get-native.sh）
#
# 用法（一条命令，不带任何参数；运行后会在终端交互询问域名、邮箱等）：
#   curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
#
# 说明：
#   - 自动完成：下载发布包（优先体积更小的 .tar.xz，无 xz 或旧版本回退 .tar.gz）→ 校验 SHA256 → 解压到安装目录 → 执行 deploy/setup.sh。
#   - 未提供的项由 deploy/setup.sh 在终端逐项询问（站点域名、是否申请证书、HTTP/HTTPS 端口、证书邮箱、
#     站点名、管理员用户名与密码、时区），直接回车使用方括号内的默认值；无需手动编辑脚本或修改命令。
#   - 需要预填或无人值守时，可在命令末尾追加 -- 后跟 setup.sh 选项（--domain / --email / --yes /
#     --site-name / --admin-pass / --no-cert / --http-only / --http-port 8080 / --https-port 8443 /
#     --public-url / --acme-staging / --mirror cn / --reconfigure 等，见 setup.sh -h）。
#   - 中途失败或填错后，原样重跑同一条命令即可：检测到已有安装目录时，会重新下载目标版本并把
#     脚本、Nginx 模板与 compose 文件更新进目录（保留 .env、certbot/ 与 Docker 数据卷），再执行 setup.sh。
#   - 安装脚本会装 Docker、拉取 Docker Hub 单镜像 izyw/pagella:<ver>（应用 + Nginx 反代合一）并启动，
#     无需手动下载、解压或上传任何文件。
#
# 环境变量（可选）：
#   PAGELLA_VERSION=0.9.6          指定版本；不设则取 GitHub 最新 Release，取不到时用脚本内置默认版本
#   PAGELLA_INSTALL_DIR=/opt/pagella-docker   安装目录（存放 docker-compose.yml 与 .env，需长期保留）
#   PAGELLA_DRY_RUN=1              只下载、校验、解压并打印结果，不移动目录、不执行 setup.sh
#   PAGELLA_BASE_URL=...           覆盖下载基地址（默认 https://github.com/izyw/pagella/releases/download/v<ver>；测试用）
#   PAGELLA_RAW_BASE=...           覆盖 main 分支 raw 基地址（默认 https://raw.githubusercontent.com/izyw/pagella/main；测试用）
#   PAGELLA_SHA256=<hex>           直接指定二进制包的 SHA256（优先于 SHA256SUMS，测试用）
#   PAGELLA_ALLOW_UNVERIFIED=1     找不到校验文件时允许跳过校验（不推荐）

set -euo pipefail

REPO="izyw/pagella"
DEFAULT_VERSION="0.9.6"
RAW_BASE="${PAGELLA_RAW_BASE:-https://raw.githubusercontent.com/${REPO}/main}"
DEFAULT_INSTALL_DIR="/opt/pagella-docker"
API_LATEST="https://api.github.com/repos/${REPO}/releases/latest"

log() { printf '[get-pagella] %s\n' "$*"; }
warn() { printf '[get-pagella][WARN] %s\n' "$*" >&2; }
die() { printf '[get-pagella][ERROR] %s\n' "$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Pagella Docker 一键安装脚本（自动安装 Docker）

用法：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash

不用 Docker 的裸机一键安装见 deploy/get-native.sh：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get-native.sh | sudo bash

不带参数运行即可：下载并校验发布包后，脚本会在终端逐项询问站点域名、是否申请证书、HTTP/HTTPS 端口、
ACME 证书邮箱、站点名称、管理员用户名与密码、时区（直接回车取默认值），随后自动完成部署（安装 Docker、
拉镜像、起服务、申请证书、定时备份）。中途失败或填错后，原样重跑本命令即可续做：会先把最新脚本与模板
同步进安装目录（保留 .env、certbot 与数据卷），再继续执行。

需要预填或无人值守时，在命令末尾加「--」后跟选项：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash -s -- --domain blog.example.com --email you@example.com --yes

常用 setup.sh 选项：
  --domain <fqdn>        站点域名（必给，除非 --http-only）
  --email <mail>         ACME 证书邮箱
  --yes                  非交互，未指定项取默认值
  --site-name <name>     站点名
  --site-description <text> 站点描述（分享卡片与 RSS 用，可不填）
  --admin-user <name>    管理员用户名（默认 admin）
  --admin-pass <pass>    管理员密码（缺省自动生成并打印一次）
  --no-cert / --http-only 不申请证书，只部署 HTTP（之后再重跑可补证书）
  --cert                 申请 Let's Encrypt 证书并启用 HTTPS（默认）
  --http-port <port>     Nginx HTTP 端口（默认 80；被占用时可改 8080 等，由外部反代转发）
  --https-port <port>    Nginx HTTPS 端口（默认 443；申请证书时监听）
  --public-url <url>     站点对外地址 PUBLIC_URL（做外部反代时填外部地址）
  --mirror cn            安装 Docker / 拉镜像走国内镜像
  --reconfigure          对已有安装目录重跑配置（不动数据卷）
  -h, --help             显示本帮助并退出

环境变量：
  PAGELLA_VERSION        指定要安装的版本（默认取最新 Release，其次内置默认值）
  PAGELLA_INSTALL_DIR    安装目录（默认 /opt/pagella-docker）
  PAGELLA_DRY_RUN=1      只下载、校验、解压，不执行安装

发布包：优先下载 pagella-<版本>-linux-x86_64.tar.xz（体积约小 28%，需 xz）；本机没有 xz 或
旧版本只有 .tar.gz 时自动改用 .tar.gz。
EOF
}

# 原样透传 -h/--help；在没有参数时也打印帮助（避免误执行交互安装）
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
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        die "缺少 sha256sum / shasum，无法校验安装包"
    fi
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
    die "本脚本面向 Linux 服务器（检测到 $(uname -s 2>/dev/null || echo unknown)）；本地体验请参考 README 的开发说明"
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

INSTALL_DIR="${PAGELLA_INSTALL_DIR:-$DEFAULT_INSTALL_DIR}"
UPGRADE_EXISTING=0

# 已有安装目录（上次中途失败、或重复执行一键命令）：下载目标版本发布包，把脚本/模板/compose 同步进目录
# （发布包不含 .env，也不含 certbot/ 与数据卷，故不会覆盖现有配置与数据），再执行 setup.sh 续做/重配。
if [ "${PAGELLA_DRY_RUN:-0}" != "1" ] && [ -d "$INSTALL_DIR" ] && [ -n "$(ls -A "$INSTALL_DIR" 2>/dev/null || true)" ]; then
    if [ -f "$INSTALL_DIR/deploy/setup.sh" ] && [ -f "$INSTALL_DIR/docker-compose.yml" ]; then
        UPGRADE_EXISTING=1
        log "检测到已有安装目录：$INSTALL_DIR（将更新脚本与模板到 ${VERSION}，保留 .env、certbot/ 与数据卷）"
    else
        die "安装目录已存在且非空，但不是 Pagella Docker 安装目录（缺少 deploy/setup.sh 或 docker-compose.yml）：$INSTALL_DIR
  请换一个安装目录：sudo PAGELLA_INSTALL_DIR=/opt/pagella-docker-2 bash ...；或确认后清空该目录再重跑。"
    fi
fi

# 无参数且没有可交互终端时，提前给出明确的非交互用法（避免下载完才在 setup.sh 报缺域名）
INTERACTIVE=0
if [ -r /dev/tty ] && ( : < /dev/tty ) 2>/dev/null; then
    INTERACTIVE=1
fi
if [ "$#" -eq 0 ] && [ "$INTERACTIVE" = "0" ]; then
    die "当前没有可交互终端，无法询问站点域名与邮箱；请改用非交互方式：
  curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash -s -- --yes --domain blog.example.com --email you@example.com"
fi
if [ "$INTERACTIVE" = "1" ]; then
    log "安装过程将在终端逐项询问站点域名、证书邮箱、站点名称、管理员账号密码与时区（回车取默认值）"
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
# 2) 下载到临时目录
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

# ---------------------------------------------------------------------------
# 3) 校验 SHA256（防传输损坏 / 篡改）
#   优先 PAGELLA_SHA256（测试用）→ Release 资产 SHA256SUMS → 仓库 dist/SHA256SUMS
# ---------------------------------------------------------------------------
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
# 4) 解压并核对包结构
# ---------------------------------------------------------------------------
log "解压发布包（$TARBALL）"
tar "$TAR_EXTRACT" "$TMP/$TARBALL" -C "$TMP" || die "解压失败：$TARBALL（.tar.xz 需要 xz 命令 / xz-utils）"
PKG_DIR="$TMP/pagella-${VERSION}-linux-${ARCH}"
[ -d "$PKG_DIR" ] || die "发布包目录不符：期望 pagella-${VERSION}-linux-${ARCH}/"
[ -f "$PKG_DIR/deploy/setup.sh" ] || die "发布包内缺少 deploy/setup.sh"
[ -x "$PKG_DIR/bin/pagella" ] || die "发布包内缺少可执行文件 bin/pagella"

# 包内逐文件校验（安装包自带 SHA256SUMS）
if [ -f "$PKG_DIR/SHA256SUMS" ]; then
    log "校验包内文件（$(grep -c . "$PKG_DIR/SHA256SUMS" || true) 项）"
    ( cd "$PKG_DIR" && sha256sum -c --quiet SHA256SUMS ) || die "包内文件校验失败"
fi

# 同版本号的脚本修正不一定重新发 Release（例如 0.9.1 发布后对 deploy/setup.sh 的修复）：
# 若 main 分支上的 setup.sh 版本号与本次目标一致且语法检查通过，优先使用 main 的版本；
# 拉取失败或版本不一致时保留发布包内的 setup.sh，不阻塞安装。
sync_setup_from_main() {
    local tmp_main="$TMP/setup.main.sh" main_ver=""
    if fetch_stdout "${RAW_BASE}/deploy/setup.sh" > "$tmp_main" 2>/dev/null && [ -s "$tmp_main" ]; then
        main_ver="$(sed -n 's/^VERSION="\([^"]*\)".*/\1/p' "$tmp_main" | head -n 1)"
        if [ "$main_ver" = "$VERSION" ] && bash -n "$tmp_main" 2>/dev/null; then
            cp "$tmp_main" "$PKG_DIR/deploy/setup.sh"
            chmod 0755 "$PKG_DIR/deploy/setup.sh"
            # 同步更新包内 SHA256SUMS 中 setup.sh 的校验和，保持解压目录自校验一致
            if [ -f "$PKG_DIR/SHA256SUMS" ]; then
                _new_sum="$(sha256sum "$PKG_DIR/deploy/setup.sh" | awk '{print $1}')"
                awk -v s="$_new_sum" '{
                    n = $2; sub(/^\*/, "", n);
                    if (n == "./deploy/setup.sh" || n == "deploy/setup.sh") { print s "  " $2; next }
                    print
                }' "$PKG_DIR/SHA256SUMS" > "$TMP/SHA256SUMS.new" && mv "$TMP/SHA256SUMS.new" "$PKG_DIR/SHA256SUMS"
            fi
            log "已从 main 分支同步 ${VERSION} 的 setup.sh 修正版"
            return 0
        fi
        log "main 分支 setup.sh 版本（${main_ver:-未知}）与目标版本 ${VERSION} 不一致，使用发布包内版本"
    else
        warn "无法读取 main 分支的 setup.sh，使用发布包内版本"
    fi
    return 0
}
sync_setup_from_main

if [ "${PAGELLA_DRY_RUN:-0}" = "1" ]; then
    log "DRY-RUN：下载、校验、解压均通过（版本 $VERSION，包目录 $PKG_DIR）"
    log "DRY-RUN：实际安装会移入 $INSTALL_DIR 并执行 deploy/docker/setup.sh $*"
    exit 0
fi

# ---------------------------------------------------------------------------
# 5) 落位到安装目录（长期保留：compose 项目、.env 与 cron 均引用该目录）
# ---------------------------------------------------------------------------
if [ "$(id -u)" -ne 0 ]; then
    die "请以 root 运行：curl -fsSL ... | sudo bash -s -- ..."
fi
if [ "$UPGRADE_EXISTING" -eq 1 ]; then
    # 发布包内不含 .env / certbot / 数据卷目录；整包同步可保证 setup.sh、entrypoint、Nginx 模板、
    # docker-compose.yml、Dockerfile 与二进制互相匹配，避免旧脚本 + 新镜像混跑
    cp -a "$PKG_DIR/." "$INSTALL_DIR/"
    chmod 0755 "$INSTALL_DIR/deploy/docker/setup.sh" "$INSTALL_DIR/deploy/docker/docker-entrypoint.sh" 2>/dev/null || true
    log "已更新安装目录中的脚本与模板到 ${VERSION}（保留 .env、certbot/ 与数据卷）"
else
    if [ -e "$INSTALL_DIR" ] && [ -n "$(ls -A "$INSTALL_DIR" 2>/dev/null || true)" ]; then
        die "安装目录已存在且非空：$INSTALL_DIR（不是 Pagella Docker 安装目录）
  请换一个安装目录（PAGELLA_INSTALL_DIR），或确认后清空该目录再重跑。"
    fi
    mkdir -p "$(dirname "$INSTALL_DIR")"
    mv "$PKG_DIR" "$INSTALL_DIR"
    chmod 0755 "$INSTALL_DIR/deploy/docker/setup.sh" "$INSTALL_DIR/deploy/docker/docker-entrypoint.sh" 2>/dev/null || true
    log "安装目录：$INSTALL_DIR"
fi

# ---------------------------------------------------------------------------
# 6) 交给 deploy/docker/setup.sh 完成部署（交互提示优先从终端读取，避免管道 stdin 已到 EOF）
# ---------------------------------------------------------------------------
log "开始执行 deploy/docker/setup.sh（未通过参数提供的项将在终端询问）"
cd "$INSTALL_DIR"
if [ -r /dev/tty ] && [ -t 0 ] 2>/dev/null; then
    # stdin 已是终端（直接 sudo bash get.sh 场景）
    bash ./deploy/docker/setup.sh "$@"
elif [ -r /dev/tty ] && ( : < /dev/tty ) 2>/dev/null; then
    bash ./deploy/docker/setup.sh "$@" < /dev/tty
else
    bash ./deploy/docker/setup.sh "$@"
fi
