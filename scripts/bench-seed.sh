#!/usr/bin/env bash
# 压测造数：调用 `pagella seed` 写入示例文章与评论（默认 1000 篇 / 50000 条）。
#
# 用法：
#   bash scripts/bench-seed.sh                                  # 裸机：默认读 /opt/pagella/config/config.toml
#   PAGELLA_CONFIG=/tmp/bench/config.toml bash scripts/bench-seed.sh --posts 1000 --comments 50000
#   bash scripts/bench-seed.sh --docker                         # 容器内：docker compose exec -T app pagella seed
#
# 注意：seed 是幂等追加（slug 形如 seed-0001），重复执行会新增而不是覆盖。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DOCKER=0
POSTS=1000
COMMENTS=50000
AUTHOR=""
while [ $# -gt 0 ]; do
  case "$1" in
    --docker) DOCKER=1; shift ;;
    --posts) POSTS="$2"; shift 2 ;;
    --comments) COMMENTS="$2"; shift 2 ;;
    --author) AUTHOR="$2"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done

if [ "$DOCKER" = "1" ]; then
  if ! command -v docker >/dev/null 2>&1; then echo "未安装 docker（退出码 77）" >&2; exit 77; fi
  cd "$ROOT"
  echo "== 容器内造数：posts=$POSTS comments=$COMMENTS =="
  exec docker compose exec -T app pagella seed --posts "$POSTS" --comments "$COMMENTS"
fi

BIN="${PAGELLA_BIN:-}"
if [ -z "$BIN" ]; then
  for c in "$ROOT/target/release/pagella" "$ROOT/bin/pagella" /opt/pagella/bin/pagella; do
    if [ -x "$c" ]; then BIN="$c"; break; fi
  done
fi
if [ -z "$BIN" ]; then echo "找不到 pagella 二进制，请设置 PAGELLA_BIN" >&2; exit 1; fi

ARGS=(seed --posts "$POSTS" --comments "$COMMENTS")
if [ -n "$AUTHOR" ]; then ARGS+=(--author "$AUTHOR"); fi
if [ -n "${PAGELLA_CONFIG:-}" ]; then
  echo "== 造数：$BIN --config $PAGELLA_CONFIG ${ARGS[*]} =="
  exec "$BIN" --config "$PAGELLA_CONFIG" "${ARGS[@]}"
else
  echo "== 造数：$BIN ${ARGS[*]} =="
  exec "$BIN" "${ARGS[@]}"
fi
