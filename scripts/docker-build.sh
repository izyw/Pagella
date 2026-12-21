#!/usr/bin/env bash
# Pagella Docker 镜像构建脚本
#
# 用法：bash scripts/docker-build.sh [--no-push]
#
# 作用：读取 Cargo.toml 的版本号，用仓库的 Dockerfile 构建单镜像 pagella:<ver>
#       （Pagella 应用 + Nginx 反代合一），构建后断言
#       （pagella --version 含版本号、镜像内 nginx -t 通过、version 标签），
#       再打 tag 并推送到 Docker Hub：<owner>/pagella:<ver>。
#       owner 默认 izyw，可用 PAGELLA_DOCKER_OWNER 覆盖；--no-push 或 PAGELLA_DOCKER_PUSH=0 只建不推。
# 由 scripts/pack.sh（二进制包模式，默认开启）与 scripts/release.sh --docker 调用；
# 出包流程里默认重建并推送，避免「出了包、镜像还是旧版 / 远端没更新」。
# 推送需要事先 `docker login -u <owner>`（凭据存于 ~/.docker/config.json）；推送失败脚本报错退出。
#
# 环境说明（WSL2 + Docker 29 实测）：
#   - 该 Docker 缺少 buildx 组件，BuildKit 开启会直接报错，故默认 DOCKER_BUILDKIT=0 走传统 builder；
#     可用 PAGELLA_DOCKER_BUILDKIT=1 覆盖。
#   - docker daemon 的 HTTP(S) Proxy 只作用于 pull，传统 builder 的 RUN 步骤不继承；
#     脚本依次取 PAGELLA_BUILD_PROXY → HTTPS_PROXY/https_proxy/HTTP_PROXY/http_proxy →
#     docker info 里的 HTTP Proxy，作为 build-arg 透传进构建（http_proxy/https_proxy/HTTP_PROXY/HTTPS_PROXY/no_proxy）。
#   - 构建上下文用干净的临时副本：排除 target/dist/.git/.cargo/根目录 .env* 与 certbot/，
#     不污染工作区，也不会把本机密钥或证书带进上下文。
#   - 无 docker 时报错退出（要求重建镜像）；确实没有 Docker 的环境可给 pack.sh 传 --no-docker。

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

log() { printf '[docker] %s\n' "$*"; }
die() { printf '[docker] 错误：%s\n' "$*" >&2; exit 1; }

DO_PUSH="${PAGELLA_DOCKER_PUSH:-1}"
for arg in "$@"; do
  case "$arg" in
    --no-push) DO_PUSH=0 ;;
    -h|--help) awk 'NR>1 && /^$/{exit} NR>1{print}' "$0"; exit 0 ;;
    *) printf '用法：bash scripts/docker-build.sh [--no-push]\n' >&2; exit 1 ;;
  esac
done
OWNER="${PAGELLA_DOCKER_OWNER:-izyw}"

VERSION="$(awk -F'"' '/^version *=/ {print $2; exit}' Cargo.toml)"
[ -n "$VERSION" ] || die "无法从 Cargo.toml 读取版本号"

command -v docker >/dev/null 2>&1 || die "未找到 docker 命令（出包需要重建镜像；无 Docker 环境请用 pack.sh --no-docker 显式跳过）"
docker info >/dev/null 2>&1 || die "docker daemon 不可用（请先启动 Docker）"

# 传统 builder：该机 docker 29 缺 buildx，BuildKit 开启即报错
export DOCKER_BUILDKIT="${PAGELLA_DOCKER_BUILDKIT:-0}"
log "DOCKER_BUILDKIT=$DOCKER_BUILDKIT"

GIT_SHA="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
[ -n "$GIT_SHA" ] || GIT_SHA="unknown"

# 代理：显式覆盖 → 环境变量 → docker daemon 配置
PROXY="${PAGELLA_BUILD_PROXY:-${HTTPS_PROXY:-${https_proxy:-${HTTP_PROXY:-${http_proxy:-}}}}}"
if [ -z "$PROXY" ]; then
  PROXY="$(docker info 2>/dev/null | awk -F': ' '/HTTP Proxy:/{print $2; exit}' | tr -d '\r' || true)"
  [ "$PROXY" = "<no value>" ] && PROXY=""
fi
PROXY_ARGS=()
if [ -n "$PROXY" ]; then
  log "构建期代理：$PROXY（以 build-arg 透传给 RUN 步骤）"
  PROXY_ARGS=(
    --build-arg "http_proxy=$PROXY"
    --build-arg "https_proxy=$PROXY"
    --build-arg "HTTP_PROXY=$PROXY"
    --build-arg "HTTPS_PROXY=$PROXY"
    --build-arg "no_proxy=localhost,127.0.0.1,::1"
    --build-arg "NO_PROXY=localhost,127.0.0.1,::1"
  )
else
  log "未检测到构建期代理（若构建卡在 apt/下载，请设 PAGELLA_BUILD_PROXY）"
fi

# 干净构建上下文
CTX="$(mktemp -d "${TMPDIR:-/tmp}/pagella-docker-ctx.XXXXXX")"
trap 'rm -rf "$CTX"' EXIT
if command -v rsync >/dev/null 2>&1; then
  rsync -a --exclude target --exclude dist --exclude .git --exclude .cargo --exclude '/.env*' --exclude certbot "$ROOT"/ "$CTX"/
else
  ( cd "$ROOT" && tar -cf - --exclude=./target --exclude=./dist --exclude=./.git --exclude=./.cargo --exclude='./.env*' --exclude=./certbot . ) | tar -xf - -C "$CTX"
fi
mkdir -p "$CTX/certbot/conf" "$CTX/certbot/www"
log "构建上下文：$CTX（$(find "$CTX" -type f | wc -l | tr -d ' ') 个文件）"

log "构建 pagella:$VERSION（应用 + Nginx 反代单镜像）"
docker build \
  --build-arg "APP_VERSION=$VERSION" \
  --build-arg "GIT_SHA=$GIT_SHA" \
  ${PROXY_ARGS[@]+"${PROXY_ARGS[@]}"} \
  -f Dockerfile -t "pagella:$VERSION" "$CTX"

# 构建后断言
log "断言镜像"
APP_OUT="$(docker run --rm --entrypoint pagella "pagella:$VERSION" --version 2>&1 | tr -d '\r' || true)"
case "$APP_OUT" in
  *"$VERSION"*) log "  pagella --version：$APP_OUT" ;;
  *) die "镜像 --version 断言失败：期望含 $VERSION，实际：$APP_OUT" ;;
esac
# 镜像内置主配置 + 已渲染的默认模板（构建期断言留下的临时产物已删除，这里手工渲染 HTTP 模板再测）
docker run --rm --entrypoint sh "pagella:$VERSION" -c \
  'DOMAIN=example.com HTTP_PORT=80 HTTPS_PORT=443 HTTPS_PORT_SUFFIX= envsubst "\${DOMAIN} \${HTTP_PORT} \${HTTPS_PORT} \${HTTPS_PORT_SUFFIX}" < /etc/nginx/templates/nginx.conf.tmpl > /etc/nginx/conf.d/default.conf && nginx -t && rm -f /etc/nginx/conf.d/default.conf' >/dev/null 2>&1 \
  || die "镜像内 nginx -t 失败（主配置或模板无法加载）"
log "  nginx -t 通过"
LBL="$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.version"}}' "pagella:$VERSION" 2>/dev/null || true)"
[ "$LBL" = "$VERSION" ] || die "pagella:$VERSION 的版本标签错误：期望 $VERSION，实际 ${LBL:-<空>}"
log "  pagella:$VERSION 版本标签：$LBL"

# 推送：打 tag 到 Docker Hub 并 push（默认开启；--no-push / PAGELLA_DOCKER_PUSH=0 跳过）
if [ "$DO_PUSH" = "1" ]; then
  log "打 tag：$OWNER/pagella:$VERSION"
  docker tag "pagella:$VERSION" "$OWNER/pagella:$VERSION"
  REMOTE="$OWNER/pagella:$VERSION"
  log "推送 $REMOTE"
  PUSH_OUT="$(docker push "$REMOTE" 2>&1)" || {
    printf '%s\n' "$PUSH_OUT" | tail -n 20 >&2
    die "推送失败：$REMOTE（请先 docker login -u $OWNER；只建不推可加 --no-push）"
  }
  printf '%s\n' "$PUSH_OUT" | grep -E 'digest:|Pushed|Mounted' | tail -n 3 | while IFS= read -r line; do log "  $line"; done
  log "打 tag 并推送 latest：$OWNER/pagella:latest"
  docker tag "$OWNER/pagella:$VERSION" "$OWNER/pagella:latest"
  docker push "$OWNER/pagella:latest" >/dev/null 2>&1 || die "推送失败：$OWNER/pagella:latest"
  log "  latest 已推送"
else
  log "已跳过推送（--no-push / PAGELLA_DOCKER_PUSH=0）：仅本地镜像，未推送到 $OWNER"
fi

log "完成："
docker images --format '{{.Repository}}:{{.Tag}} {{.ID}} {{.Size}}' | grep -E "^(pagella|$OWNER/pagella):$VERSION " || true
