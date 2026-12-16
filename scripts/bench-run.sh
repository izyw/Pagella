#!/usr/bin/env bash
# 压测跑分：对指定 URL 集合跑 wrk / hey / ab，输出 markdown 报告。
#
# 用法：
#   bash scripts/bench-run.sh --base https://blog.example.com --out bench-report.md
#   bash scripts/bench-run.sh --base http://127.0.0.1:8787 --bare --duration 15   # 裸机档（直连应用，不经 Nginx）
#
# 依赖：wrk（优先）、hey 或 ab 任一；都没有时打印 SKIP 并以 77 退出。
# 环境变量：PAGELLA_BENCH_THREADS（默认 4）、PAGELLA_BENCH_CONNS（默认 64）。
set -euo pipefail

BASE=""
OUT="bench-report.md"
DURATION=30
TIER="默认档（Nginx + Tier 0）"
URLS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --base) BASE="${2%/}"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --duration) DURATION="$2"; shift 2 ;;
    --bare) TIER="裸机档（直连应用，无 Nginx / 无 Tier 0 静态直出）"; shift ;;
    --url) URLS+=("$2"); shift 2 ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done
if [ -z "$BASE" ]; then echo "缺少 --base" >&2; exit 2; fi

TOOL=""
for t in wrk hey ab; do
  if command -v "$t" >/dev/null 2>&1; then TOOL="$t"; break; fi
done
if [ -z "$TOOL" ]; then
  echo "SKIP：未找到 wrk / hey / ab，无法压测（退出码 77）"; exit 77
fi
echo "压测工具：$TOOL"

if [ "${#URLS[@]}" -eq 0 ]; then
  URLS=("/" "/archives/" "/feed.xml" "/search?q=seed" "/no-such-page-404")
fi
CONNS=${PAGELLA_BENCH_CONNS:-64}
THREADS=${PAGELLA_BENCH_THREADS:-4}

TMP=$(mktemp -d 2>/dev/null || mktemp -d -t pagella-bench)
trap 'rm -rf "$TMP"' EXIT

# 选一个已发布文章 URL 作为样本（首页第一篇文章链接）
POST_PATH=$(curl -sS -m 10 "$BASE/" 2>/dev/null | grep -o 'href="/[0-9]\{4\}/[^"]*"' | head -1 | sed 's/^href="//;s/"$//' || true)
if [ -n "$POST_PATH" ]; then URLS+=("$POST_PATH"); fi

{
  echo "# Pagella 压测报告"
  echo
  echo "- 时间：$(date '+%Y-%m-%d %H:%M:%S %z')"
  echo "- 目标：\`$BASE\`"
  echo "- 档位：$TIER"
  echo "- 工具：$TOOL（时长 ${DURATION}s，并发 ${CONNS}，线程 ${THREADS}）"
  echo "- 说明：每项先做 1 次预热请求（不计入），再连续压测；不同机器的绝对值不可直接比较，只看同一台机器上的相对差异。"
  echo
  echo "| 路径 | RPS | 平均延迟 | p50 | p90 | p99 | 错误 |"
  echo "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"
} > "$OUT"

for u in "${URLS[@]}"; do
  url="$BASE$u"
  raw="$TMP/raw.txt"
  curl -sS -m 10 -o /dev/null "$url" 2>/dev/null || true
  case "$TOOL" in
    wrk)
      wrk -t"$THREADS" -c"$CONNS" -d"${DURATION}s" --latency "$url" > "$raw" 2>&1 || true
      rps=$(grep -oE 'Requests/sec:[[:space:]]+[0-9.]+' "$raw" | awk '{print $2}' | head -1)
      lat=$(grep -oE 'Latency[[:space:]]+[0-9.]+[a-z]+' "$raw" | awk '{print $2}' | head -1)
      p50=$(grep -oE '50%[[:space:]]+[0-9.]+[a-z]+' "$raw" | awk '{print $2}' | head -1)
      p90=$(grep -oE '90%[[:space:]]+[0-9.]+[a-z]+' "$raw" | awk '{print $2}' | head -1)
      p99=$(grep -oE '99%[[:space:]]+[0-9.]+[a-z]+' "$raw" | awk '{print $2}' | head -1)
      err=$(grep -oE 'Non-2xx or 3xx responses:[[:space:]]+[0-9]+' "$raw" | awk '{print $NF}' | head -1)
      ;;
    hey)
      hey -z "${DURATION}s" -c "$CONNS" "$url" > "$raw" 2>&1 || true
      rps=$(grep -oE 'Requests/sec:[[:space:]]+[0-9.]+' "$raw" | awk '{print $2}' | head -1)
      lat=$(grep -oE 'Average:[[:space:]]+[0-9.]+ secs' "$raw" | awk '{print $2" s"}' | head -1)
      p50=$(grep -oE '50% in [0-9.]+ secs' "$raw" | awk '{print $3" s"}' | head -1)
      p90=$(grep -oE '90% in [0-9.]+ secs' "$raw" | awk '{print $3" s"}' | head -1)
      p99=$(grep -oE '99% in [0-9.]+ secs' "$raw" | awk '{print $3" s"}' | head -1)
      err=$(grep -oE '\[[0-9]+\] responses' "$raw" | head -1)
      ;;
    ab)
      ab -n $((CONNS * DURATION)) -c "$CONNS" -k "$url" > "$raw" 2>&1 || true
      rps=$(grep -oE 'Requests per second:[[:space:]]+[0-9.]+' "$raw" | awk '{print $4}' | head -1)
      lat=$(grep -oE 'Time per request:[[:space:]]+[0-9.]+' "$raw" | awk '{print $4" ms"}' | head -1)
      p50=$(grep -oE '50%[[:space:]]+[0-9]+' "$raw" | awk '{print $2" ms"}' | head -1)
      p90=$(grep -oE '90%[[:space:]]+[0-9]+' "$raw" | awk '{print $2" ms"}' | head -1)
      p99=$(grep -oE '99%[[:space:]]+[0-9]+' "$raw" | awk '{print $2" ms"}' | head -1)
      err=$(grep -oE 'Non-2xx responses:[[:space:]]+[0-9]+' "$raw" | awk '{print $NF}' | head -1)
      ;;
  esac
  echo "| \`$u\` | ${rps:-?} | ${lat:-?} | ${p50:-?} | ${p90:-?} | ${p99:-?} | ${err:-0} |" >> "$OUT"
  echo "  完成 $u：RPS=${rps:-?}"
done

{
  echo
  echo "## 附注"
  echo
  echo "- 默认档请同时观察应用日志：Tier 0 命中时应用访问日志条数不应增长（请求由 Nginx 静态直出）。"
  echo "- 关注指标：冷启动首屏、RSS 常驻内存、\`/healthz\` 的 \`cache_hit_rate\`、错误率（429 属限流不算 5xx）。"
  echo "- 复跑：\`bash scripts/bench-run.sh --base … --out …\`；裸机对比加 \`--bare\`。"
} >> "$OUT"

echo "报告已写入：$OUT"
