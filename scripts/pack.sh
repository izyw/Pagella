#!/usr/bin/env bash
# Pagella 发布打包脚本（0.9.6，规格见设计方案 v11 第 23.1 节）
#
# 用法：
#   bash scripts/pack.sh              组装二进制发布包 pagella-<ver>-linux-x86_64.tar.xz（同时出 .tar.gz 兼容包），
#                                     并重建单镜像 pagella:<ver>（应用 + Nginx 反代合一），
#                                     再打 tag 推送到 Docker Hub izyw/pagella:<ver>
#                                     （scripts/docker-build.sh；owner 可用 PAGELLA_DOCKER_OWNER 覆盖）
#   bash scripts/pack.sh --no-docker  只打二进制包，跳过镜像重建与推送（无 Docker 环境）
#   bash scripts/pack.sh --no-push    重建镜像但不推送（只更新本地镜像）
#   bash scripts/pack.sh --source     组装源码发布包   pagella-<ver>-src.tar.xz / .tar.gz（不含 target/ 与 dist/）
#
# 压缩格式：默认 xz（-6，单线程；二进制包约小 28%），同时保留 gzip 包给没有 xz 的极老系统。
# 两者内容（解压后的目录）完全一致；SHA256SUMS 两条都追加。
#
# 说明：
#   - 出包默认包含镜像重建与推送（避免「出了包、镜像还是旧版 / 远端没更新」）；镜像构建、断言或推送失败
#     即中止，不产出 tar 包。Docker 不可用又确实不重建镜像时显式传 --no-docker；推送需先 docker login。
#   - 二进制包必须在 Linux 上（或已安装 x86_64-unknown-linux-gnu 工具链的宿主）构建出真实 ELF，
#     脚本会校验 ELF 魔数与架构；可用环境变量 PAGELLA_BIN 指定现成二进制路径。
#   - 包结构（二进制包）：
#       bin/pagella（内置主题/插件/后台资源已嵌入二进制，首次启动释放到安装根 resources/）
#       Dockerfile  docker-compose.yml                      （根目录：与仓库一致）
#       deploy/docker/{setup.sh,get.sh,docker-entrypoint.sh,.env.example,dockerhub-pagella*.md}
#       deploy/native/{install.sh,uninstall.sh,get-native.sh,config.example.toml,pagella.service}
#       deploy/nginx/{nginx-main.conf,nginx.conf.tmpl,nginx-https.conf.tmpl,nginx-native.conf.tmpl,nginx-native-https.conf.tmpl,nginx.conf.example}
#       themes/  plugins/                                    （与仓库一致，便于对照）
#       migrations/  scripts/  tests/  wit/
#       README.md  CHANGELOG.md  UPGRADE.md  LICENSE  SHA256SUMS
#   - 输出到 dist/，并在 dist/SHA256SUMS 里追加该压缩包的 sha256。

set -euo pipefail

MODE="binary"
WITH_DOCKER=1
DOCKER_PUSH=1
for arg in "$@"; do
    case "$arg" in
        --source) MODE="source" ;;
        --no-docker) WITH_DOCKER=0 ;;
        --no-push) DOCKER_PUSH=0 ;;
        -h|--help) awk 'NR>1 && /^$/{exit} NR>1{print}' "$0"; exit 0 ;;
        *)
            echo "用法：bash scripts/pack.sh [--source] [--no-docker] [--no-push]" >&2
            exit 1
            ;;
    esac
done

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^version *=/ {print $2; exit}' Cargo.toml)"
if [ -z "$VERSION" ]; then
    echo "无法从 Cargo.toml 读取版本号" >&2
    exit 1
fi
DIST="$ROOT/dist"
mkdir -p "$DIST"

log() { printf '[pack] %s\n' "$*"; }

# 同一目录同时产出 .tar.xz（默认，体积约小 28%）与 .tar.gz（无 xz 的极老系统兼容），两条都写入 SHA256SUMS
write_pkg_archives() { # write_pkg_archives <stage_dir> <name>
    local stage="$1" name="$2" out_xz out_gz hx hg
    if ! command -v xz >/dev/null 2>&1; then
        echo "[pack] 错误：打包需要 xz 命令（xz-utils），请先安装：apt-get install -y xz-utils" >&2
        exit 1
    fi
    out_xz="$DIST/${name}.tar.xz"
    out_gz="$DIST/${name}.tar.gz"
    tar -c -C "$stage" "$name" | xz -6 -T1 -c > "$out_xz" || { echo "[pack] 错误：xz 压缩失败" >&2; exit 1; }
    tar -czf "$out_gz" -C "$stage" "$name" || { echo "[pack] 错误：gzip 压缩失败" >&2; exit 1; }
    hx="$(sha256sum "$out_xz" | awk '{print $1}')"
    hg="$(sha256sum "$out_gz" | awk '{print $1}')"
    printf '%s  %s\n' "$hx" "$(basename "$out_xz")" >> "$DIST/SHA256SUMS"
    printf '%s  %s\n' "$hg" "$(basename "$out_gz")" >> "$DIST/SHA256SUMS"
    sort -k2 -o "$DIST/SHA256SUMS" "$DIST/SHA256SUMS"
    log "xz 包：$out_xz（$(du -h "$out_xz" | awk '{print $1}')）sha256=$hx"
    log "gz 包：$out_gz（$(du -h "$out_gz" | awk '{print $1}')）sha256=$hg"
    log "校验：cd dist && sha256sum -c SHA256SUMS"
}

# ---------------------------------------------------------------------------
# 源码包
# ---------------------------------------------------------------------------
if [ "$MODE" = "source" ]; then
    NAME="pagella-${VERSION}-src"
    STAGE="$(mktemp -d)"
    OUT="$STAGE/$NAME"
    mkdir -p "$OUT"
    cp Cargo.toml Cargo.lock Dockerfile docker-compose.yml \
       README.md CHANGELOG.md UPGRADE.md LICENSE "$OUT/"
    for d in crates migrations themes plugins wit deploy scripts tests examples docs; do
        [ -d "$d" ] && cp -R "$d" "$OUT/"
    done
    # 清掉临时与缓存文件（不打包 target/dist/.git/.workbuddy 等）
    find "$OUT" \( -name '*.log' -o -name '.tmp*' -o -name '.env' -o -name '.env.bak*' -o -name '*.br' \) -type f -delete
    find "$OUT" -name '__pycache__' -type d -prune -exec rm -rf {} + 2>/dev/null || true
    # 不用 xargs（部分环境如 Git Bash 会因环境变量过大而 exec 失败），逐文件计算更稳
    ( cd "$OUT" && find . -type f ! -name SHA256SUMS | LC_ALL=C sort | while IFS= read -r f; do sha256sum "$f"; done > SHA256SUMS )
    write_pkg_archives "$STAGE" "$NAME"
    rm -rf "$STAGE"
    log "源码包完成：$NAME.tar.xz / $NAME.tar.gz（校验和已写入 $DIST/SHA256SUMS）"
    exit 0
fi

# ---------------------------------------------------------------------------
# 二进制包
# ---------------------------------------------------------------------------
ARCH="x86_64"
BIN="${PAGELLA_BIN:-$ROOT/target/x86_64-unknown-linux-gnu/release/pagella}"

if [ ! -f "$BIN" ] && [ "$(uname -s)" = "Linux" ]; then
    log "未找到 $BIN，尝试构建：cargo build --release --locked --target x86_64-unknown-linux-gnu"
    cargo build --release --locked --target x86_64-unknown-linux-gnu
fi
if [ ! -f "$BIN" ]; then
    cat >&2 <<EOF
[pack] 错误：找不到 Linux 二进制 $BIN
      当前宿主：$(uname -s) $(uname -m)。二进制包需要在 Linux 上构建（或先交叉编译出 x86_64-unknown-linux-gnu 产物）。
      可用：PAGELLA_BIN=/path/to/pagella bash scripts/pack.sh
      或仅打源码包：bash scripts/pack.sh --source
EOF
    exit 1
fi

MAGIC="$(od -An -tx1 -N4 "$BIN" | tr -d ' \n')"
if [ "$MAGIC" != "7f454c46" ]; then
    echo "[pack] 错误：$BIN 不是 ELF 可执行文件（魔数 $MAGIC）；二进制包只接受 Linux 产物" >&2
    exit 1
fi
MACHINE="$(od -An -tx1 -j18 -N2 "$BIN" | tr -d ' \n')"
if [ "$MACHINE" != "3e00" ]; then
    echo "[pack] 错误：$BIN 不是 x86-64 ELF（e_machine=$MACHINE）" >&2
    exit 1
fi

# 镜像重建与推送：出包默认包含（避免「出了包、镜像还是旧版 / 远端没更新」）；失败即中止，不产出 tar 包
if [ "$WITH_DOCKER" = "1" ]; then
    if [ "$DOCKER_PUSH" = "1" ]; then
        log "重建并推送 Docker 镜像（scripts/docker-build.sh；跳过重建加 --no-docker，只建不推加 --no-push）"
        bash "$ROOT/scripts/docker-build.sh"
    else
        log "重建 Docker 镜像但不推送（--no-push）"
        bash "$ROOT/scripts/docker-build.sh" --no-push
    fi
else
    log "已按 --no-docker 跳过 Docker 镜像重建与推送（本次出包不含新版镜像）"
fi

NAME="pagella-${VERSION}-linux-${ARCH}"
STAGE="$(mktemp -d)"
PKG="$STAGE/$NAME"
mkdir -p "$PKG"

log "组装 $NAME"
mkdir -p "$PKG/bin"
cp "$BIN" "$PKG/bin/pagella"
for d in themes plugins deploy migrations scripts tests wit; do
    [ -d "$d" ] && cp -R "$d" "$PKG/"
done
cp Dockerfile docker-compose.yml README.md CHANGELOG.md UPGRADE.md LICENSE "$PKG/"
[ -f LICENSES.txt ] && cp LICENSES.txt "$PKG/" || true

chmod 0755 "$PKG/bin/pagella" "$PKG/deploy/native/install.sh" "$PKG/deploy/native/uninstall.sh" "$PKG/deploy/docker/setup.sh" "$PKG/deploy/docker/get.sh" "$PKG/deploy/native/get-native.sh" "$PKG/deploy/docker/docker-entrypoint.sh"
for s in "$PKG"/scripts/*.sh; do chmod 0755 "$s" 2>/dev/null || true; done
# 清理不应入包的临时文件
find "$PKG" \( -name '*.log' -o -name '.tmp*' -o -name '.env' -o -name '.env.bak*' \) -type f -delete

# 包内校验和
( cd "$PKG" && find . -type f ! -name SHA256SUMS | LC_ALL=C sort | while IFS= read -r f; do sha256sum "$f"; done > SHA256SUMS )

write_pkg_archives "$STAGE" "$NAME"
rm -rf "$STAGE"

log "完成：$DIST/${NAME}.tar.xz（默认）与 $DIST/${NAME}.tar.gz（兼容）"
