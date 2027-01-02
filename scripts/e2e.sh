#!/usr/bin/env bash
# Pagella 端到端冒烟：起真实进程 + curl 断言（不依赖 Docker）。
#
# 用法：
#   bash scripts/e2e.sh            # 本机进程冒烟（需已构建 pagella 或设置 PAGELLA_BIN）
#   bash scripts/e2e.sh --docker   # 额外做 Docker 冒烟（需 docker + compose v2）
#   bash scripts/e2e.sh --oneclick # 额外做一键脚本冒烟（需 root + docker；会设 PAGELLA_TEST=1）
#
# 退出码：0 全部通过；1 有断言失败；77 依赖缺失被跳过（--docker/--oneclick 分支）。
# 环境变量：PAGELLA_BIN 指定二进制；PAGELLA_E2E_PORT 指定端口（默认 18787）；
#           PAGELLA_E2E_KEEP=1 保留临时目录便于排查。
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
MODE_LOCAL=1
MODE_DOCKER=0
MODE_ONECLICK=0
for arg in "$@"; do
  case "$arg" in
    --docker) MODE_DOCKER=1 ;;
    --oneclick) MODE_ONECLICK=1 ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "未知参数：$arg" >&2; exit 2 ;;
  esac
done

PASS=0
FAIL=0
SKIP=0
ok()   { PASS=$((PASS + 1)); printf '  \033[32mPASS\033[0m %s\n' "$1"; }
bad()  { FAIL=$((FAIL + 1)); printf '  \033[31mFAIL\033[0m %s\n' "$1"; }
skip() { SKIP=$((SKIP + 1)); printf '  \033[33mSKIP\033[0m %s\n' "$1"; }
need() { # need <描述> <实际值> <子串>
  # 用 Bash 原生子串比较：避免 printf | grep -q 在 pipefail 下因 grep 提前退出触发 SIGPIPE 误报
  if [[ "$2" == *"$3"* ]]; then
    ok "$1"
  else
    local got="${2:0:240}"
    bad "$1（期望含「$3」，实际：${got//$'\n'/ }）"
  fi
}

VER=$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$ROOT/Cargo.toml")
echo "== Pagella e2e 版本 $VER =="

find_bin() {
  if [ -n "${PAGELLA_BIN:-}" ] && [ -x "${PAGELLA_BIN}" ]; then echo "${PAGELLA_BIN}"; return 0; fi
  local c
  for c in "$ROOT/target/release/pagella" "$ROOT/target/debug/pagella" "$ROOT/target/release/pagella.exe" "$ROOT/target/debug/pagella.exe" "$ROOT/bin/pagella"; do
    if [ -f "$c" ] && [ -x "$c" ]; then echo "$c"; return 0; fi
  done
  return 1
}

BIN=$(find_bin) || true
if [ -z "${BIN:-}" ]; then
  echo "找不到 pagella 二进制：请先 cargo build --release（或设置 PAGELLA_BIN）" >&2
  exit 1
fi
echo "二进制：$BIN"

TMP=$(mktemp -d 2>/dev/null || mktemp -d -t pagella-e2e)
PORT=${PAGELLA_E2E_PORT:-18787}
BASE="http://127.0.0.1:$PORT"
SERVER_PID=""
cleanup() {
  if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; fi
  if [ -n "${MOCK_PID:-}" ]; then kill "$MOCK_PID" 2>/dev/null || true; fi
  if [ "${PAGELLA_E2E_KEEP:-0}" = "1" ]; then echo "保留临时目录：$TMP"; else rm -rf "$TMP"; fi
}
trap cleanup EXIT

api() { # api <method> <path> [curl args...]  → 把响应体写到 $TMP/body，头写到 $TMP/head，打印状态码
  : > "$TMP/body"; : > "$TMP/head"
  curl -sS -m 15 -o "$TMP/body" -D "$TMP/head" -w '%{http_code}' -X "$1" "$BASE$2" "${@:3}" 2>/dev/null || echo "000"
}
hdr() { grep -i "^$1:" "$TMP/head" | head -1 | tr -d '\r' | sed "s/^[^:]*: *//"; }
body() { cat "$TMP/body"; }

echo "[1/3] 非交互 install"
if "$BIN" --config "$TMP/config.toml" install --non-interactive \
  --data-dir "$TMP/data" --site-name "端到端测试" --site-url "$BASE" \
  --admin-user admin --admin-mail admin@example.com \
  --admin-pass 'E2e-Test-Pass-2026' --timezone Asia/Shanghai > "$TMP/install.log" 2>&1; then
  ok "install --non-interactive 成功"
  need "install 输出含数据库就绪" "$(cat "$TMP/install.log")" "数据库就绪"
else
  bad "install --non-interactive 失败：$(tail -5 "$TMP/install.log" | tr '\n' ' ')"
  echo "install 日志：$TMP/install.log"; exit 1
fi

echo "[2/3] 启动 serve（127.0.0.1:$PORT）"
# 备份邮件插件（backup-mail）的 e2e：本机起一个极简 SMTP 收信桩，serve 用环境变量把 [mail] 指过去。
# 没有 python 时跳过该测试段（与其它 python 相关断言一样）。
MOCK_PID=""
SMTP_PORT=$((PORT + 1000))
PY_SMTP=""
if command -v python3 >/dev/null 2>&1; then PY_SMTP=python3; elif command -v python >/dev/null 2>&1; then PY_SMTP=python; fi
if [ -n "$PY_SMTP" ]; then
  "$PY_SMTP" "$ROOT/scripts/mock-smtp.py" "$SMTP_PORT" "$TMP/smtp" > "$TMP/mock-smtp.log" 2>&1 &
  MOCK_PID=$!
fi
PAGELLA__MAIL__SMTP_HOST=127.0.0.1 PAGELLA__MAIL__SMTP_PORT="$SMTP_PORT" PAGELLA__MAIL__TLS=none PAGELLA__MAIL__FROM="backup@example.test" \
"$BIN" --config "$TMP/config.toml" serve --bind "127.0.0.1:$PORT" > "$TMP/serve.log" 2>&1 &
SERVER_PID=$!
UP=0
for _ in $(seq 1 60); do
  if curl -sS -m 2 -o /dev/null "$BASE/healthz" 2>/dev/null; then UP=1; break; fi
  sleep 0.25
done
if [ "$UP" != "1" ]; then
  bad "服务 15 秒内未就绪"; tail -20 "$TMP/serve.log"; exit 1
fi
ok "服务已就绪"

echo "[3/3] HTTP 断言"
C=$(api GET /healthz); need "GET /healthz → 200" "$C" "200"
B=$(body); need "healthz status=ok" "$B" '"status":"ok"'; need "healthz db=ok" "$B" '"db":"ok"'; need "healthz version=$VER" "$B" "\"version\":\"$VER\""
need "healthz 含 schema/theme/cache_entries/uptime_sec" "$B" '"schema":'

C=$(api GET /); need "GET / → 200" "$C" "200"
H_ETAG=$(hdr etag); H_CC=$(hdr cache-control); H_VARY=$(hdr vary)
[ -n "$H_ETAG" ] && ok "首页带 ETag（$H_ETAG）" || bad "首页缺 ETag"
need "首页 Cache-Control" "$H_CC" "public, max-age=60, stale-while-revalidate=600"
need "首页 Vary" "$H_VARY" "Accept-Encoding"
need "安全头 nosniff" "$(hdr x-content-type-options)" "nosniff"
need "安全头 CSP" "$(hdr content-security-policy)" "default-src 'self'"
need "安全头 HSTS" "$(hdr strict-transport-security)" "max-age=31536000"
need "首页是 HTML" "$(body)" "<!DOCTYPE html>"
need "首页注册 Service Worker（/sw.js）" "$(body)" 'navigator.serviceWorker.register("/sw.js")'
C=$(api GET /sw.js); need "GET /sw.js → 200" "$C" "200"
need "/sw.js content-type javascript" "$(hdr content-type)" "text/javascript"
need "/sw.js Cache-Control no-cache" "$(hdr cache-control)" "no-cache"
need "/sw.js 内容含缓存仓名 pagella-shell-v2" "$(body)" "pagella-shell-v2"
SW_ETAG=$(hdr etag)
C=$(api GET /sw.js -H "If-None-Match: $SW_ETAG"); need "/sw.js 条件请求 → 304" "$C" "304"

C=$(api GET / -H "If-None-Match: $H_ETAG"); need "If-None-Match → 304" "$C" "304"
need "304 保留页面缓存头" "$(hdr cache-control)" "public, max-age=60, stale-while-revalidate=600"
[ ! -s "$TMP/body" ] && ok "304 无正文" || bad "304 带正文"

C=$(api GET / -H "Accept-Encoding: br"); need "Accept-Encoding: br → 200" "$C" "200"
need "br 响应 content-encoding" "$(hdr content-encoding)" "br"

T0_OK=0
for i in $(seq 1 20); do
  if [ -f "$TMP/data/static/index.html" ] && [ -f "$TMP/data/static/index.html.br" ]; then T0_OK=1; break; fi
  sleep 0.5
done
if [ "$T0_OK" = 1 ]; then
  ok "Tier 0 静态页已落盘（index.html + index.html.br）"
else
  bad "Tier 0 静态页未落盘"
fi

# ---------- 纸墨性能口径（设计方案 v12 §27.8 / §27.9） ----------
echo "[3/3+] 纸墨性能口径（内联 ≤4KB / 异步与 JS gzip 预算 / 字体 ≤60KB / 资产压缩）"
TD="$ROOT/themes/default"
CRIT_BYTES=$(wc -c < "$TD/critical.css" | tr -d ' ')
if [ "$CRIT_BYTES" -le 4096 ]; then ok "关键 CSS critical.css ≤4096B（$CRIT_BYTES）"; else bad "关键 CSS critical.css 超限（$CRIT_BYTES > 4096）"; fi
C=$(api GET /)
need "首页 200（性能复核）" "$C" "200"
HOME_HTML=$(body)
need "首页内联 <style nonce>" "$HOME_HTML" '<style nonce="'
if printf '%s' "$HOME_HTML" | grep -q 'media="print" onload'; then bad "首页残留异步 CSS（media=print onload）"; else ok "首页 CSS 无异步残留（阻塞加载）"; fi
need "预加载 Fraunces woff2（font/woff2 + crossorigin）" "$HOME_HTML" 'fraunces-latin-wght.woff2" as="font" type="font/woff2" crossorigin'
PAPER_REFS=$(printf '%s' "$HOME_HTML" | grep -o 'paper\.css' | wc -l | tr -d ' ')
if [ "$PAPER_REFS" -le 1 ]; then ok "paper.css 引用不重复（$PAPER_REFS 次）"; else bad "paper.css 引用重复（$PAPER_REFS 次，应 <=1）"; fi
if grep -q 'font-display: swap' "$TD/paper.css"; then ok "字体带 font-display: swap"; else bad "字体缺少 font-display: swap"; fi
need "主题脚本预加载（theme.min.js）" "$HOME_HTML" 'theme.min.js'
if printf '%s' "$HOME_HTML" | grep -q 'speculationrules'; then bad "首页残留 Speculation Rules（已由 PJAX 客户端路由取代）"; else ok "首页无 Speculation Rules（PJAX 客户端路由 + 预取接管）"; fi
CSP=$(hdr content-security-policy)
need "CSP 样式哈希保留（阻塞加载后无害兼容）" "$CSP" "'unsafe-hashes'"
if printf '%s' "$CSP" | grep -q "'unsafe-inline'"; then bad "CSP 不应包含 'unsafe-inline'"; else ok "CSP 不含 'unsafe-inline'"; fi
C=$(api GET /assets/themes/default/paper.css -H "Accept-Encoding: br")
need "paper.css → 200" "$C" "200"
need "paper.css br 压缩" "$(hdr content-encoding)" "br"
need "paper.css Vary: Accept-Encoding" "$(hdr vary)" "Accept-Encoding"
need "paper.css Cache-Control max-age=3600" "$(hdr cache-control)" "max-age=3600"
P_ETAG=$(hdr etag)
C=$(api GET /assets/themes/default/paper.css -H "Accept-Encoding: br" -H "If-None-Match: $P_ETAG")
need "paper.css 条件请求 → 304" "$C" "304"
C=$(api GET /assets/themes/default/post.css -H "Accept-Encoding: br")
need "post.css → 200" "$C" "200"
need "post.css br 压缩" "$(hdr content-encoding)" "br"
C=$(api GET /assets/themes/default/theme.js -H "Accept-Encoding: br")
need "theme.js → 200" "$C" "200"
C=$(api GET /assets/themes/default/theme.min.js -H "Accept-Encoding: br")
need "theme.min.js → 200" "$C" "200"
need "theme.min.js br 压缩" "$(hdr content-encoding)" "br"
C=$(api GET /assets/themes/default/theme.min.js)
need "theme.min.js 含 PJAX 加载指示钩子" "$(body)" "pjax-loading"
need "theme.min.js 含 fetch 超时中止" "$(body)" "AbortController"
need "theme.min.js 含 saveData 预取降级" "$(body)" "saveData"
need "theme.min.js PJAX 放行 .html/.htm 固定链接" "$(body)" "html?$/i.test"
need "默认主题 paper.css 含 PJAX 加载指示条" "$(cat "$TD/paper.css")" "pjax-loading"
G_PAPER=$(gzip -9 -c "$TD/paper.css" | wc -c | tr -d ' ')
G_POST=$(gzip -9 -c "$TD/post.css" | wc -c | tr -d ' ')
if [ $((G_PAPER + G_POST)) -le 12288 ]; then ok "异步 CSS gzip 合计 ≤12KB（$((G_PAPER + G_POST))B）"; else bad "异步 CSS gzip 合计超 12KB（$((G_PAPER + G_POST))B）"; fi
G_THEME=$(gzip -9 -c "$TD/theme.min.js" | wc -c | tr -d ' ')
G_POSTJS=$(gzip -9 -c "$TD/post.js" | wc -c | tr -d ' ')
if [ "$G_THEME" -le 5120 ]; then ok "theme.min.js gzip ≤5KB（${G_THEME}B）"; else bad "theme.min.js gzip 超 5KB（${G_THEME}B）"; fi
if [ "$G_POSTJS" -le 1024 ]; then ok "post.js gzip ≤1KB（${G_POSTJS}B）"; else bad "post.js gzip 超 1KB（${G_POSTJS}B）"; fi
if [ $((G_THEME + G_POSTJS)) -le 6144 ]; then ok "交互脚本 gzip 合计 ≤6KB（$((G_THEME + G_POSTJS))B）"; else bad "交互脚本 gzip 合计超 6KB（$((G_THEME + G_POSTJS))B）"; fi
FONT_BYTES=$(cat "$TD/assets/fonts/"*.woff2 | wc -c | tr -d ' ')
if [ "$FONT_BYTES" -le 61440 ]; then ok "自托管字体合计 ≤60KB（${FONT_BYTES}B）"; else bad "自托管字体合计超 60KB（${FONT_BYTES}B）"; fi

# Paper 2 同口径预算（tokens+paper CSS gzip / theme.min.js gzip；无自托管字体则跳过字体项）
TD2="$ROOT/themes/paper2"
need "Paper2 paper.min.css 含 PJAX 加载指示条" "$(cat "$TD2/paper.min.css")" "pjax-loading"
if grep -q "yg-thumb\|yg-gen" "$TD2/index.html" "$TD2/paper.css" "$TD2/theme.js"; then bad "Paper2 归档仍含缩略图残留"; else ok "Paper2 归档已去除缩略图（模板/CSS/JS 无 yg-thumb/yg-gen）"; fi
need "Paper2 归档行两列布局" "$(cat "$TD2/paper.css")" "grid-template-columns: 42px minmax(0, 1fr);"
need "Paper2 页脚含 app_version（版本号署名）" "$(cat "$TD2/partials/footer.html")" "Pagella {{ app_version }}"
need "Paper2 2.4.0 设置含顶部自定义链接" "$(cat "$TD2/theme.toml")" 'key = "nav_custom_links"'
need "Paper2 2.4.0 设置含侧栏自动列页面区块" "$(cat "$TD2/theme.toml")" 'value = "pages", label = "页面"'
need "Paper2 2.4.0 设置含页脚/侧栏自定义链接" "$(cat "$TD2/theme.toml")" 'key = "footer_custom_links"'
need "Paper2 模板按已发布页面自动展开（query_posts type=page）" "$(cat "$TD2/partials/header.html")" 'query_posts({"type": "page"'
need "Paper2 自定义链接宏存在（协议过滤 + 转义）" "$(cat "$TD2/partials/macros.html")" "custom_nav_links"
need "Paper2 扩展侧栏样式已压进 paper.min.css" "$(cat "$TD2/paper.min.css")" ".side-search-form{display:flex"
need "Paper2 页面壳双栏用媒体查询（避开 .page-main 自查询）" "$(cat "$TD2/paper.css")" "@media (min-width: 1048px)"
need "Paper2 卡片封面响应式 srcset" "$(cat "$TD2/partials/post_card.html")" "srcset="
need "Paper2 卡片封面 sizes 断点" "$(cat "$TD2/partials/post_card.html")" "(max-width: 765px) 94vw, 640px"
need "Paper2 文章封面响应式 srcset" "$(cat "$TD2/post.html")" "srcset="
need "Paper2 首图 preload 同步 imagesrcset" "$(cat "$TD2/partials/head.html")" "imagesrcset="
need "Paper2 样式表仍外链（tokens）" "$(cat "$TD2/partials/head.html")" "tokens.min.css'|theme_asset"
need "Paper2 样式表仍外链（paper）" "$(cat "$TD2/partials/head.html")" "paper.min.css'|theme_asset"
C=$(api GET /assets/themes/paper2/theme.min.js -H "Accept-Encoding: br")
need "Paper2 theme.min.js → 200" "$C" "200"
C=$(api GET /assets/themes/paper2/theme.min.js)
need "Paper2 theme.min.js 含 PJAX 加载指示钩子" "$(body)" "pjax-loading"
need "Paper2 theme.min.js 含 fetch 超时中止" "$(body)" "AbortController"
need "Paper2 theme.min.js 含 saveData 预取降级" "$(body)" "saveData"
need "Paper2 theme.min.js PJAX 放行 .html/.htm 固定链接" "$(body)" "html?$/i.test"
G_P2_CSS=$(( $(gzip -9 -c "$TD2/tokens.min.css" | wc -c | tr -d ' ') + $(gzip -9 -c "$TD2/paper.min.css" | wc -c | tr -d ' ') ))
if [ "$G_P2_CSS" -le 12288 ]; then ok "Paper2 CSS gzip 合计 ≤12KB（${G_P2_CSS}B）"; else bad "Paper2 CSS gzip 合计超 12KB（${G_P2_CSS}B）"; fi
G_P2_JS=$(gzip -9 -c "$TD2/theme.min.js" | wc -c | tr -d ' ')
if [ "$G_P2_JS" -le 5120 ]; then ok "Paper2 theme.min.js gzip ≤5KB（${G_P2_JS}B）"; else bad "Paper2 theme.min.js gzip 超 5KB（${G_P2_JS}B）"; fi
if compgen -G "$TD2/assets/fonts/*.woff2" > /dev/null; then
  FONT2_BYTES=$(cat "$TD2/assets/fonts/"*.woff2 | wc -c | tr -d ' ')
  if [ "$FONT2_BYTES" -le 61440 ]; then ok "Paper2 自托管字体合计 ≤60KB（${FONT2_BYTES}B）"; else bad "Paper2 自托管字体合计超 60KB（${FONT2_BYTES}B）"; fi
else
  ok "Paper2 无自托管字体（系统字体栈，跳过字体预算）"
fi
GP2_TOKENS_MIN=$(wc -c < "$TD2/tokens.min.css" | tr -d ' ')
if [ "$GP2_TOKENS_MIN" -le 6144 ]; then ok "Paper2 tokens.min.css ≤6KB（${GP2_TOKENS_MIN}B）"; else bad "Paper2 tokens.min.css 超 6KB（${GP2_TOKENS_MIN}B）"; fi

C=$(api GET /admin/login); need "GET /admin/login → 200" "$C" "200"
need "登录页 Cache-Control: no-store" "$(hdr cache-control)" "no-store"
need "登录页下发 __Host-csrf" "$(hdr set-cookie)" "__Host-csrf="
need "登录页含 csrf_token 字段" "$(body)" 'name="csrf_token"'
need "登录页带后台独立皮肤标识" "$(body)" 'data-admin-skin="zhimo"'
need "登录页后台资源带版本指纹（突破浏览器缓存）" "$(body)" '/assets/admin/admin.js?v='
need "admin.js 提交时清除 dirty（保存后不再弹「离开此网站」）" "$(cat "$ROOT/crates/web/assets/admin.js")" "if (form === editForm || key) dirty = false;"
C=$(api GET /assets/admin/admin.js); need "GET /assets/admin/admin.js → 200" "$C" "200"
need "admin.js 内容含提交清理逻辑" "$(body)" "data-draft-key"

C=$(api GET /admin); need "未登录 /admin → 303" "$C" "303"
need "未登录跳转登录页" "$(hdr location)" "/admin/login"

# 登录（带 Cookie jar 与 CSRF）
JAR="$TMP/jar.txt"; rm -f "$JAR"
curl -sS -m 15 -c "$JAR" -o "$TMP/login.html" "$BASE/admin/login" 2>/dev/null
TOKEN=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/login.html" | head -1 | sed 's/.*value="//;s/"$//')
if [ -z "$TOKEN" ]; then bad "登录页未取到 csrf_token"; else ok "取到登录页 csrf_token"; fi
C=$(api POST /admin/login -b "$JAR" -c "$JAR" --data-urlencode "csrf_token=$TOKEN" --data-urlencode "username=admin" --data-urlencode "password=E2e-Test-Pass-2026")
need "登录 POST → 303" "$C" "303"
need "登录成功跳转 /admin" "$(hdr location)" "/admin"
SID_LINE=$(grep -i 'set-cookie: __Host-sid=' "$TMP/head" | head -1 || true)
if [ -n "$SID_LINE" ]; then ok "登录下发 __Host-sid"; else bad "登录未下发 __Host-sid"; fi

C=$(api GET /admin -b "$JAR"); need "登录后 /admin → 200" "$C" "200"
need "后台页标题" "$(body)" "仪表盘"
need "后台页带独立皮肤标识 data-admin-skin" "$(body)" 'data-admin-skin="zhimo"'
need "后台左上角品牌为程序名 Pagella" "$(body)" '<span class="bn">Pagella</span>'
if printf '%s' "$(body)" | grep -q '<span class="bn">纸墨</span>'; then bad "后台左上角仍把皮肤名当程序名"; else ok "后台左上角不显示皮肤名"; fi
if printf '%s' "$(body)" | grep -q '/assets/themes/'; then bad "后台页面混入了前台主题资源"; else ok "后台页面不引用前台主题资源"; fi

# 已登录 POST /admin/preview：取后台页中 csrf_token，验证 Markdown 渲染 + XSS 清洗
TOKEN2=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
if [ -z "$TOKEN2" ]; then
  skip "后台页未找到 csrf_token 表单字段，跳过预览断言"
else
  C=$(api POST /admin/preview -b "$JAR" -H "Content-Type: application/x-www-form-urlencoded" \
    --data-urlencode "csrf_token=$TOKEN2" --data-urlencode $'text=<script>alert(1)</script>\n\n**hi**')
  need "POST /admin/preview → 200" "$C" "200"
  need "预览输出 <strong>hi</strong>" "$(body)" "<strong>hi</strong>"
  if printf '%s' "$(body)" | grep -q '<script'; then bad "预览未清洗 <script>"; else ok "预览已清洗 <script>"; fi
fi

# 0.9.6：后台皮肤与前台主题相互独立——前台首页不加载后台皮肤、不带后台皮肤作用域标识
C=$(api GET /); need "独立性回归：前台首页 → 200" "$C" "200"
if printf '%s' "$(body)" | grep -q 'data-admin-skin\|/assets/admin/admin.css'; then bad "前台页面混入了后台皮肤"; else ok "前台页面不加载后台皮肤"; fi

# ---------- 第三方主题/插件接入（0.1.4）：上传 → 启用 → 生效 → 停用 → 删除 ----------
echo "[3/3++] 第三方主题与插件接入"
# 后台页每次打开的 csrf_token（与 __Host-csrf cookie 绑定；POST 统一校验）
C=$(api GET /admin -b "$JAR"); need "取后台 csrf_token（接入测试）" "$C" "200"
TOK=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
[ -n "$TOK" ] && ok "取到后台表单 csrf_token" || bad "未取到后台表单 csrf_token"

# 0.9.11：启用内置 code-copy 插件后，head 中的插件样式应为阻塞加载（无 media=print 异步），随后停用恢复
C=$(api POST /admin/plugins/code-copy/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
need "启用内置 code-copy 插件 → 303" "$C" "303"
C=$(api GET /); need "启用 code-copy 后首页 → 200" "$C" "200"
need "code-copy.css 阻塞加载" "$(body)" "href=\"/assets/plugins/code-copy/code-copy.css\""; if printf '%s' "$(body)" | grep -q 'media="print" onload'; then bad "code-copy 残留异步加载"; else ok "code-copy 无异步残留"; fi
C=$(api GET /assets/plugins/code-copy/code-copy.css); need "code-copy.css → 200" "$C" "200"
C=$(api POST /admin/plugins/code-copy/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
need "停用内置 code-copy 插件 → 303" "$C" "303"

# 建一篇含外链与图片的文章
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=插件测试文章" --data-urlencode "slug=plugin-test" \
  --data-urlencode $'text=见 [外链](https://example.org/doc) 与 ![图](/assets/x.png)。' \
  --data-urlencode "status=publish" --data-urlencode "allow_comment=1")
need "新建测试文章 → 303" "$C" "303"
need "新建文章跳转编辑页" "$(hdr location)" "/admin/posts/"
PID=$(hdr location | sed 's#.*/posts/##; s#?.*##')
C=$(api GET /plugin-test/); need "测试文章页 → 200" "$C" "200"
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=分块测试文章" --data-urlencode "slug=chunk-test" --data-urlencode "status=publish" --data-urlencode "allow_comment=1" \
  --data-urlencode $'text=# 标题\n\n引言段落。\n\n## 第一节\n\n节一内容。\n\n## 第二节\n\n节二内容，含图 ![图](/media/none.png)。')
need "新建分块测试文章 → 303" "$C" "303"
C=$(api POST /admin/tools/rebuild -b "$JAR" --data-urlencode "csrf_token=$TOK")
need "分块断言前重建静态页 → 303" "$C" "303"
# 重建是后台队列（全量防抖后落盘），轮询等待静态文件出现 story 分块（最多约 10 秒）
CHUNK_OK=0
for _ in $(seq 1 40); do
  if [ -f "$TMP/data/static/chunk-test/index.html" ] && grep -q '<div class="story">' "$TMP/data/static/chunk-test/index.html" 2>/dev/null; then CHUNK_OK=1; break; fi
  sleep 0.25
done
C=$(api GET /chunk-test/); need "分块测试文章页 → 200" "$C" "200"
CHUNK_HTML=$(body)
if [ "$CHUNK_OK" = "1" ]; then ok "长文按 h2 分块（story）"; else bad "长文缺少 story 分块"; fi
if printf '%s' "$CHUNK_HTML" | grep -q 'loading="lazy"'; then ok "正文图片懒加载"; else bad "正文图片缺少懒加载标记"; fi

PYEXE=""
if command -v python >/dev/null 2>&1; then PYEXE=python; elif command -v python3 >/dev/null 2>&1; then PYEXE=python3; fi
pack_zip() { # pack_zip <输出zip> <目录>：目录内容置于 zip 根
  local out="$1" dir="$2"
  if [ -n "$PYEXE" ]; then
    "$PYEXE" - "$out" "$dir" <<'PY'
import os, sys, zipfile
out, root = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for dp, _, fs in os.walk(root):
        for f in sorted(fs):
            p = os.path.join(dp, f)
            z.write(p, os.path.relpath(p, root).replace(os.sep, "/"))
PY
  elif command -v zip >/dev/null 2>&1; then
    ( cd "$dir" && zip -qr "$out" . )
  else
    return 1
  fi
}

if [ -z "$PYEXE" ]; then
  skip "本机无 python，跳过示例插件（进程插件）上传与执行断言"
else
  if pack_zip "$TMP/plugin-demo.zip" "$ROOT/examples/plugin-demo"; then
    C=$(api POST /admin/plugins/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/plugin-demo.zip")
    need "上传示例插件 zip → 303" "$C" "303"
    need "上传插件跳转列表" "$(hdr location)" "/admin/plugins?m=plugin_uploaded"
    C=$(api GET /admin/plugins -b "$JAR")
    PLIST=$(body)
    need "插件列表出现 demo-ext-link" "$PLIST" "demo-ext-link"
    need "示例插件识别为进程插件" "$PLIST" "进程插件"
    need "示例插件清单 stream = true → 标为常驻" "$PLIST" "进程插件·常驻"
    if printf '%s' "$PLIST" | grep -q '不可执行：'; then
      bad "示例插件被标记不可执行：$(printf '%s' "$PLIST" | grep -o '不可执行：[^<"]*' | head -1)"
    else
      ok "示例插件可执行（未标不可执行）"
    fi
    C=$(api POST /admin/plugins/demo-ext-link/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
    need "启用示例插件 → 303" "$C" "303"
    # filter.content 属写路径过滤器：启用后自动重放全部内容（无需重新保存文章）；后台任务异步完成，轮询等待生效
    A_TAG=""
    for _ in $(seq 1 80); do
      C=$(api GET /plugin-test/)
      A_TAG=$(printf '%s' "$(body)" | grep -o '<a[^>]*href="https://example.org/doc"[^>]*>' | head -1 || true)
      if printf '%s' "$A_TAG" | grep -qF 'target="_blank"'; then break; fi
      sleep 0.25
    done
    need "启用插件后文章页 → 200" "$C" "200"
    need "启用即生效（未重新保存文章）：外链 a 标签带 target=_blank" "$A_TAG" 'target="_blank"'
    C=$(api GET /plugin-test/)
    need "常驻插件启用后文章页 → 200" "$C" "200"
    C=$(api GET /admin/ext/demo-ext-link/ -b "$JAR")
    need "插件扩展页 /admin/ext/… → 200" "$C" "200"
    need "扩展页由插件产出（访问计数）" "$(body)" "浏览次数"
    need "扩展页读到访问计数（常驻进程回调 kv_incr 写入）" "$(body)" "<td>$PID</td>"
    C=$(api POST /admin/plugins/demo-ext-link/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
    need "停用示例插件 → 303" "$C" "303"
    # 停用后同样自动重放：外链恢复为不带 target=_blank
    A_TAG_OFF=""
    for _ in $(seq 1 80); do
      C=$(api GET /plugin-test/)
      A_TAG_OFF=$(printf '%s' "$(body)" | grep -o '<a[^>]*href="https://example.org/doc"[^>]*>' | head -1 || true)
      if [ -n "$A_TAG_OFF" ] && ! printf '%s' "$A_TAG_OFF" | grep -qF 'target="_blank"'; then break; fi
      sleep 0.25
    done
    if [ -n "$A_TAG_OFF" ] && ! printf '%s' "$A_TAG_OFF" | grep -qF 'target="_blank"'; then
      ok "停用即还原（未重新保存文章）：外链 a 标签不再带 target=_blank"
    else
      bad "停用示例插件后文章页仍带 target=_blank（A_TAG_OFF=$A_TAG_OFF）"
    fi
    C=$(api POST /admin/plugins/demo-ext-link/delete -b "$JAR" --data-urlencode "csrf_token=$TOK")
    need "删除示例插件 → 303" "$C" "303"
    C=$(api GET /admin/plugins -b "$JAR")
    if printf '%s' "$(body)" | grep -q 'demo-ext-link'; then bad "删除后插件列表仍出现 demo-ext-link"; else ok "删除后插件列表不含 demo-ext-link"; fi
    # CLI 插件管理（0.7.3）：install / list / remove
    OUT=$("$BIN" --config "$TMP/config.toml" plugin install "$TMP/plugin-demo.zip" 2>&1)
    need "CLI plugin install → 已安装插件 demo-ext-link" "$OUT" "已安装插件 demo-ext-link"
    OUT=$("$BIN" --config "$TMP/config.toml" plugin list 2>&1)
    DEMO_LINE=$(printf '%s\n' "$OUT" | grep 'demo-ext-link' | head -1 || true)
    need "CLI plugin list 标为进程·常驻（stream = true）" "$DEMO_LINE" "进程·常驻"
    if printf '%s' "$DEMO_LINE" | grep -q '^\*'; then bad "CLI 安装的插件不应默认启用"; else ok "CLI 安装的插件默认未启用"; fi
    OUT=$("$BIN" --config "$TMP/config.toml" plugin remove demo-ext-link 2>&1)
    need "CLI plugin remove → 已删除插件 demo-ext-link" "$OUT" "已删除插件 demo-ext-link"
    OUT=$("$BIN" --config "$TMP/config.toml" plugin list 2>&1)
    if printf '%s\n' "$OUT" | grep -q 'demo-ext-link'; then bad "CLI 删除后列表仍含 demo-ext-link"; else ok "CLI 删除后插件列表不含 demo-ext-link"; fi
  else
    bad "打包 examples/plugin-demo 失败"
  fi
fi

# ---------- 0.7.3：内置评论广告过滤插件 comment-guard（filter.comment / admin.page，默认不启用） ----------
echo "[3/3+++] 内置评论广告过滤插件 comment-guard"
if [ -n "$PYEXE" ]; then
    card_of() { # card_of <插件 id>：从 $TMP/body（插件列表页）抽出该插件条目的徽标片段
    "$PYEXE" - "$1" "$TMP/body" <<'PY'
import re, sys
pid, html = sys.argv[1], open(sys.argv[2], encoding="utf-8", errors="replace").read()
m = re.search(r'<div class="pi-head"><h2>[^<]*<span class="mono">' + re.escape(pid) + r' v[^<]*</span></h2><div>(.*?)</div></div>', html, re.S)
print(m.group(1) if m else "")
PY
  }
  C=$(api GET /admin/plugins -b "$JAR")
  need "插件列表出现内置 comment-guard" "$(body)" "comment-guard"
  CARD=$(card_of comment-guard)
  need "内置 comment-guard 默认未启用（未启用 · 内置 · 原生内置）" "$CARD" '<span class="tag">未启用</span><span class="tag">内置</span><span class="tag">原生内置</span>'
  OUT=$("$BIN" --config "$TMP/config.toml" plugin list 2>&1)
  CG_LINE=$(printf '%s\n' "$OUT" | grep 'comment-guard' | head -1 || true)
  need "CLI plugin list 标为内置原生" "$CG_LINE" "内置原生"
  if printf '%s' "$CG_LINE" | grep -q '^\*'; then bad "内置 comment-guard 不应默认启用"; else ok "内置 comment-guard 默认未启用（CLI 列表）"; fi
  OUT=$("$BIN" --config "$TMP/config.toml" plugin remove comment-guard 2>&1); RC=$?
  if [ "$RC" != "0" ] && printf '%s' "$OUT" | grep -qF '内置插件不可删除'; then ok "CLI plugin remove 内置插件被拒"; else bad "CLI plugin remove 内置插件未被拒（rc=$RC，输出：$(printf '%s' "$OUT" | head -c 160)）"; fi

  # 一次测试内要连发多条评论：临时把评论间隔设为 0（其余站点设置保持默认值）
  C=$(api POST /admin/options/save -b "$JAR" \
    --data-urlencode "csrf_token=$TOK" --data-urlencode "site_name=端到端测试" --data-urlencode "site_url=$BASE" \
    --data-urlencode "site_description=" --data-urlencode "site_keywords=" --data-urlencode "site_timezone=Asia/Shanghai" \
    --data-urlencode "locale=zh-CN" --data-urlencode "permalink_pattern=/{slug}/" \
    --data-urlencode "posts_per_page=10" --data-urlencode "comments_per_page=20" \
    --data-urlencode "comment_need_review=0" --data-urlencode "comment_interval_sec=0" \
    --data-urlencode "comment_link_limit=5" --data-urlencode "search_min_len=2" \
    --data-urlencode "rss_items=20" --data-urlencode "sitemap_enabled=1" --data-urlencode "maintenance_mode=0" --data-urlencode "media_image_mode=lossless")
  need "关闭评论间隔（测试用）→ 303" "$C" "303"
  C=$(api GET /admin/options -b "$JAR")
  OPTB=$(body)
  need "站点设置含图片压缩档位选择" "$OPTB" 'name="media_image_mode"'
  need "档位选项列出 原图" "$OPTB" 'value="original"'
  need "档位选项列出 无损" "$OPTB" 'value="lossless"'
  need "档位选项列出 Q90" "$OPTB" 'value="q90"'
  need "档位选项列出 Q80" "$OPTB" 'value="q80"'
  need "档位说明含压缩比与效果" "$OPTB" "约为无损档的 20~40%"
  need "档位说明含实测示例" "$OPTB" "Q80 约 18.5KB（−86%）"
  CSS_URL=$(printf '%s' "$OPTB" | grep -o '/assets/admin/admin.css?v=[a-f0-9]*' | head -1)
  need "后台 CSS URL 带内容指纹" "$CSS_URL" "admin.css?v="
  CSS_HASH=${CSS_URL##*?v=}
  if [[ "$CSS_HASH" =~ ^[0-9a-f]{8}$ ]]; then ok "后台 CSS 指纹为 8 位 hex（$CSS_HASH）"; else bad "后台 CSS 指纹格式异常：$CSS_HASH"; fi
  C=$(api GET "$CSS_URL")
  need "后台 CSS（指纹 URL）→ 200" "$C" "200"
  need "后台 CSS 指纹 URL 长缓存 immutable" "$(hdr cache-control)" "immutable"
  C=$(api GET "/assets/admin/admin.css")
  need "后台 CSS 裸 URL → 200" "$C" "200"
  need "后台 CSS 裸 URL 仍短缓存" "$(hdr cache-control)" "max-age=3600"

  C=$(api POST /admin/plugins/comment-guard/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "启用内置 comment-guard → 303" "$C" "303"
  C=$(api GET /admin/plugins -b "$JAR")
  CARD=$(card_of comment-guard)
  need "启用后卡片显示已启用" "$CARD" '<span class="tag ok">已启用</span>'

  # 公开页评论表单：无状态 CSRF 令牌 + 时间戳（须早于当前 3 秒以上）
  C=$(api GET /plugin-test/)
  CT=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
  TS=$(( $(date +%s) - 10 ))
  [ -n "$CT" ] && ok "取到公开页评论表单 csrf_token" || bad "未取到公开页评论表单 csrf_token"
  comment_post() { # comment_post <author> <mail> <url> <text> → 打印状态码
    api POST "/comment/$PID" \
      --data-urlencode "csrf_token=$CT" --data-urlencode "parent=0" --data-urlencode "_ts=$TS" --data-urlencode "_hp=" \
      --data-urlencode "author=$1" --data-urlencode "mail=$2" --data-urlencode "url=$3" --data-urlencode "text=$4"
  }

  # 1) 正常评论：放行并直接通过
  C=$(comment_post "读者甲" "reader@example.com" "" "写得很清楚，收藏了。")
  need "正常评论 → 303" "$C" "303"
  need "正常评论直接通过（跳转锚点 #comment-）" "$(hdr location)" "#comment-"

  # 2) 广告关键词：拒绝提交（400，带原因，不入库）
  C=$(comment_post "广告号" "ad@example.com" "" "加我微信 abc888 领取福利")
  need "广告关键词评论 → 400" "$C" "400"
  need "拒绝提示带原因" "$(body)" "评论未能提交："
  need "提示原因写明命中关键词" "$(body)" "含广告关键词"
  C=$(api GET "/admin/comments?status=approved" -b "$JAR")
  need "正常评论已入库（已通过列表）" "$(body)" "写得很清楚，收藏了。"
  C=$(api GET "/admin/comments?status=waiting" -b "$JAR")
  if printf '%s' "$(body)" | grep -qF "加我微信"; then bad "被拒评论不应入库（待审列表出现广告内容）"; else ok "被拒评论未入库"; fi

  # 3) 外链数量超限：拒绝
  C=$(comment_post "广告号2" "ad2@example.com" "" "好物推荐 https://a.example/x https://b.example/y")
  need "多条外链评论 → 400" "$C" "400"
  need "提示链接超过上限" "$(body)" "超过上限 1"

  # 4) 网址栏短链域名：拒绝
  C=$(comment_post "短链客" "short@example.com" "https://t.cn/abc" "看这里")
  need "网址栏短链 → 400" "$C" "400"
  need "提示命中黑名单域名" "$(body)" "含黑名单域名 t.cn"

  # 5) 插件扩展页：拦截统计（3 条拒绝）
  C=$(api GET /admin/ext/comment-guard/ -b "$JAR")
  need "comment-guard 扩展页 → 200" "$C" "200"
  need "扩展页含拦截统计标题" "$(body)" "评论广告过滤 · 拦截统计"
  need "扩展页已拦截 3 条" "$(body)" "已拦截 <b>3</b> 条"
  need "扩展页列出最近被拦评论" "$(body)" "含广告关键词"

  # 6) 切换为「转入待审」模式（全量提交设置字段：缺失字段会被存为空串）
  C=$(api POST /admin/plugins/comment-guard/settings/save -b "$JAR" \
    --data-urlencode "csrf_token=$TOK" --data-urlencode "s_action=review" --data-urlencode "s_max_links=1" \
    --data-urlencode "s_keywords=加微信" --data-urlencode "s_blocked_domains=t.cn" --data-urlencode "s_check_author=1")
  need "插件设置切换为 review → 303" "$C" "303"
  C=$(comment_post "待审广告" "wait@example.com" "" "加微信领红包")
  need "review 模式广告评论 → 303" "$C" "303"
  need "review 模式跳转待审提示（comment=waiting）" "$(hdr location)" "comment=waiting"
  C=$(api GET "/admin/comments?status=waiting" -b "$JAR")
  need "review 模式评论进入后台待审列表" "$(body)" "待审广告"
  C=$(api GET /admin/ext/comment-guard/ -b "$JAR")
  need "扩展页累计拦截 4 条" "$(body)" "已拦截 <b>4</b> 条"
  need "扩展页统计转入待审 1 条" "$(body)" "其中转入待审 1 条"

  # 7) 停用后不再拦截（还原验证）
  C=$(api POST /admin/plugins/comment-guard/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "停用 comment-guard → 303" "$C" "303"
  C=$(comment_post "停用后读者" "ok@example.com" "" "加微信 但插件已停用")
  need "停用后同样内容 → 303 放行" "$C" "303"
  need "停用后直接通过（不再转待审）" "$(hdr location)" "#comment-"

  # 8) 内置插件不可删除
  C=$(api POST /admin/plugins/comment-guard/delete -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除内置 comment-guard → 提示不可删除" "$(body)" "内置插件不可删除"
  C=$(api GET /admin/plugins -b "$JAR")
  need "删除被拒后插件列表仍含 comment-guard" "$(body)" "comment-guard"
else
  skip "无 python，跳过内置 comment-guard 断言"
fi

if pack_zip "$TMP/theme-mini.zip" "$ROOT/examples/theme-mini"; then
  C=$(api POST /admin/themes/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/theme-mini.zip")
  need "上传示例主题 zip → 303" "$C" "303"
  need "上传主题跳转列表" "$(hdr location)" "/admin/themes?m=uploaded_theme"
  C=$(api GET /admin/themes -b "$JAR")
  need "主题列表出现示例主题「极简示例」" "$(body)" "极简示例"
  C=$(api POST /admin/themes/mini/activate -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "激活示例主题 mini → 303" "$C" "303"
  C=$(api GET /)
  need "示例主题渲染首页 → 200" "$C" "200"
  need "首页按示例主题渲染（设置 tagline）" "$(body)" "一个能跑起来的最小主题。"
  C=$(api GET /plugin-test/)
  need "示例主题渲染文章页 → 200" "$C" "200"
  need "示例主题文章正文含外链" "$(body)" "example.org/doc"
  C=$(api POST /admin/themes/default/activate -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "切回默认主题 default → 303" "$C" "303"
  C=$(api POST /admin/themes/mini/delete -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除示例主题 mini → 303" "$C" "303"
  C=$(api GET /); need "切回默认主题后首页 → 200" "$C" "200"
else
  skip "无 python/zip，跳过示例主题上传断言"
fi


# ---------- 0.6.10：应用令牌 + JSON API v1 + 导入器 ----------
echo "[3/3++] JSON API v1 / 应用令牌 / 导入器"
C=$(api GET /api/v1/me); need "GET /api/v1/me 无令牌 → 401" "$C" "401"
need "401 带 WWW-Authenticate" "$(hdr www-authenticate)" "Bearer"
need "401 统一错误体" "$(body)" '"code":"unauthorized"'

OUT=$("$BIN" --config "$TMP/config.toml" token create --user admin --name e2e-cli 2>&1)
need "token create 输出明文提示" "$OUT" "只显示这一次"
TOKEN_API=$(printf '%s\n' "$OUT" | grep -o 'pgl_[0-9a-f]\{64\}' | head -1 || true)
if [ -n "$TOKEN_API" ] && [ "${#TOKEN_API}" -eq 68 ]; then ok "取到令牌明文（68 字符）"; else bad "未取到令牌明文：$(printf '%s' "$OUT" | head -c 200)"; fi

C=$(api GET /api/v1/me -H "Authorization: Bearer $TOKEN_API"); need "GET /api/v1/me 带令牌 → 200" "$C" "200"
need "/me 返回账号与角色" "$(body)" '"role":"admin"'

C=$(api POST /api/v1/posts -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"title":"接口创建的文章","text":"# 标题\n\n正文 **加粗**。","status":"publish","slug":"api-e2e","categories":["技术"],"tags":["Rust"]}')
need "POST /api/v1/posts → 201" "$C" "201"
need "创建返回 slug" "$(body)" '"slug":"api-e2e"'
need "创建返回分类" "$(body)" '"categories":["技术"]'
need "创建返回标签" "$(body)" '"tags":["Rust"]'
POST_ID=$(grep -o '"id":[0-9]*' "$TMP/body" | head -1 | cut -d: -f2)

C=$(api GET "/api/v1/posts/$POST_ID" -H "Authorization: Bearer $TOKEN_API"); need "GET /api/v1/posts/{id} → 200" "$C" "200"
need "单篇标题正确" "$(body)" "接口创建的文章"
C=$(api GET "/api/v1/posts?type=post&status=publish&limit=50" -H "Authorization: Bearer $TOKEN_API"); need "GET /api/v1/posts 列表 → 200" "$C" "200"
need "列表含 api-e2e" "$(body)" '"slug":"api-e2e"'
C=$(api PATCH "/api/v1/posts/$POST_ID" -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"title":"接口改过的标题"}'); need "PATCH /api/v1/posts/{id} → 200" "$C" "200"
need "PATCH 生效" "$(body)" "接口改过的标题"
need "PATCH 未给 slug 保持原值" "$(body)" '"slug":"api-e2e"'

C=$(api GET /api-e2e/); need "API 发布的文章公开可访问 → 200" "$C" "200"
need "公开页渲染正文" "$(body)" "加粗"

C=$(api POST /api/v1/metas -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"type":"category","name":"e2e接口分类"}'); need "POST /api/v1/metas → 201" "$C" "201"
need "新建分类写入" "$(body)" "e2e接口分类"

C=$(api DELETE "/api/v1/posts/$POST_ID" -H "Authorization: Bearer $TOKEN_API"); need "DELETE /api/v1/posts/{id} → 200" "$C" "200"
need "删除返回 deleted" "$(body)" '"deleted":true'
C=$(api GET "/api/v1/posts/$POST_ID" -H "Authorization: Bearer $TOKEN_API"); need "删除后 GET → 404" "$C" "404"

# 令牌列表 / 撤销
OUT=$("$BIN" --config "$TMP/config.toml" token create --user admin --name e2e-revoke 2>&1)
TOKEN_REV=$(printf '%s\n' "$OUT" | grep -o 'pgl_[0-9a-f]\{64\}' | head -1 || true)
OUT=$("$BIN" --config "$TMP/config.toml" token list)
need "token list 列出名称" "$OUT" "e2e-revoke"
if printf '%s' "$OUT" | grep -q 'pgl_[0-9a-f]\{64\}'; then bad "token list 泄露了明文"; else ok "token list 不显示明文"; fi
REV_ID=$(printf '%s\n' "$OUT" | awk '$4 == "e2e-revoke" { print $1; exit }')
C=$(api GET /api/v1/me -H "Authorization: Bearer $TOKEN_REV"); need "撤销前令牌可用 → 200" "$C" "200"
if [ -n "$REV_ID" ]; then
  OUT=$("$BIN" --config "$TMP/config.toml" token revoke "$REV_ID" 2>&1)
  need "token revoke 输出已撤销" "$OUT" "已撤销"
else
  bad "未从 token list 解析到 e2e-revoke 的 ID"
fi
C=$(api GET /api/v1/me -H "Authorization: Bearer $TOKEN_REV"); need "撤销后令牌 → 401" "$C" "401"

# 后台个人资料页令牌 UI（创建 → 只显示一次明文 → 列表 → 撤销）
C=$(api POST /admin/profile/tokens/create -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "name=后台-ui" --data-urlencode "days=7" --data-urlencode "password=E2e-Test-Pass-2026")
need "后台创建令牌 → 200" "$C" "200"
need "创建后提示只显示这一次" "$(body)" "只显示这一次"
UI_TOK=$(grep -o 'pgl_[0-9a-f]\{64\}' "$TMP/body" | head -1 || true)
if [ -n "$UI_TOK" ]; then ok "后台页面给出令牌明文"; else bad "后台未给出令牌明文"; fi
C=$(api GET /api/v1/me -H "Authorization: Bearer $UI_TOK"); need "后台创建的令牌可用 → 200" "$C" "200"
C=$(api GET /admin/profile -b "$JAR"); need "GET /admin/profile → 200" "$C" "200"
need "资料页含 API 令牌卡片" "$(body)" "API 令牌"
need "资料页显示令牌前缀" "$(body)" "$(printf '%s' "$UI_TOK" | cut -c1-12)"
# 2FA 待绑定页：内联二维码 + 手动密钥并存
C=$(api POST /admin/2fa/enable -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "password=E2e-Test-Pass-2026")
need "后台开始启用 2FA → 303" "$C" "303"
C=$(api GET /admin/profile -b "$JAR"); need "2FA 待绑定页 → 200" "$C" "200"
need "2FA 待绑定页输出二维码容器" "$(body)" "totp-qr"
need "2FA 二维码为内联 SVG" "$(body)" '<svg xmlns="http://www.w3.org/2000/svg"'
need "2FA 二维码说明与手动信息并存" "$(body)" "用验证器 App 扫码"
need "2FA 手动密钥仍显示" "$(body)" "密钥：<code>"
need "admin.css 含 2FA 二维码样式" "$(cat "$ROOT/crates/web/assets/admin.css")" ".totp-qr"
TK_ID=$(grep -o 'tokens/[0-9]*/delete' "$TMP/body" | head -1 | grep -o '[0-9]*' || true)
if [ -n "$TK_ID" ]; then
  C=$(api POST "/admin/profile/tokens/$TK_ID/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "后台撤销令牌 → 303" "$C" "303"
else
  bad "未从资料页解析到令牌撤销表单"
fi
C=$(api GET /api/v1/me -H "Authorization: Bearer $UI_TOK"); need "后台撤销后令牌 → 401" "$C" "401"

# 导入器：WordPress WXR / Markdown 目录（试运行不写库、正式导入、重复导入不重复）
IMPORT_DIR="$TMP/import"; mkdir -p "$IMPORT_DIR/md"
cat > "$IMPORT_DIR/wxr.xml" <<'XML'
<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/" xmlns:wp="http://wordpress.org/export/1.2/">
<channel>
  <item>
    <title>导入的旧文章</title>
    <content:encoded><![CDATA[<p>来自 WordPress 的 <strong>正文</strong>。</p>]]></content:encoded>
    <wp:post_id>101</wp:post_id>
    <wp:post_name>imported-wxr</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>post</wp:post_type>
    <wp:post_date_gmt>2021-03-04 05:06:07</wp:post_date_gmt>
    <category domain="category"><![CDATA[旧分类]]></category>
    <wp:comment>
      <wp:comment_id>201</wp:comment_id>
      <wp:comment_author><![CDATA[老读者]]></wp:comment_author>
      <wp:comment_date_gmt>2021-03-04 06:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[很有用]]></wp:comment_content>
      <wp:comment_approved>1</wp:comment_approved>
      <wp:comment_parent>0</wp:comment_parent>
    </wp:comment>
  </item>
</channel>
</rss>
XML
printf -- '---\ntitle: "Markdown 导入的一篇"\ndate: 2024-06-01 08:00:00\nslug: imported-md\ntags: [Markdown, 导入]\n---\n\n# 小标题\n\n来自 Markdown 的正文。\n' > "$IMPORT_DIR/md/post.md"

OUT=$("$BIN" --config "$TMP/config.toml" import "$IMPORT_DIR/wxr.xml" --dry-run 2>&1)
need "import WXR 试运行提示" "$OUT" "试运行"
need "试运行识别 WordPress WXR" "$OUT" "WordPress WXR"
need "试运行统计内容 1 条 / 评论 1 条" "$OUT" "内容导入=1 跳过(已存在)=0 忽略=0 评论导入=1 评论跳过=0"
C=$(api GET /imported-wxr/); need "试运行后文章尚未入库 → 404" "$C" "404"

OUT=$("$BIN" --config "$TMP/config.toml" import "$IMPORT_DIR/wxr.xml" 2>&1)
need "import WXR 正式导入成功" "$OUT" "✓ 导入完成"
need "WXR 统计内容=1 评论=1" "$OUT" "内容导入=1 跳过(已存在)=0 忽略=0 评论导入=1 评论跳过=0"
need "WXR 作者的归属提示" "$OUT" "作者：admin"
C=$(api GET /imported-wxr/); need "导入的 WXR 文章可访问 → 200" "$C" "200"
need "WXR 正文已渲染（来自 WordPress 的）" "$(body)" "来自 WordPress 的"
need "WXR 正文保留强调" "$(body)" "正文"
need "WXR 评论已导入并可显示" "$(body)" "很有用"
need "WXR 分类页/文章含分类" "$(body)" "旧分类"

OUT=$("$BIN" --config "$TMP/config.toml" import "$IMPORT_DIR/wxr.xml" 2>&1)
need "重复导入全部跳过（内容与评论不重复）" "$OUT" "内容导入=0 跳过(已存在)=1 忽略=0 评论导入=0 评论跳过=1"

OUT=$("$BIN" --config "$TMP/config.toml" import "$IMPORT_DIR/md" 2>&1)
need "import Markdown 目录成功" "$OUT" "✓ 导入完成"
need "Markdown 识别来源与统计" "$OUT" "来源：Markdown 文件（内容 1 条，评论 0 条"
C=$(api GET /imported-md/); need "Markdown 导入的文章可访问 → 200" "$C" "200"
need "Markdown 正文渲染出小标题" "$(body)" "小标题"
need "Markdown 正文内容在页面上" "$(body)" "来自 Markdown 的正文"

# 后台工具页导入（粘贴 WXR 文本；再次导入应全部跳过）
C=$(api POST /admin/tools/import -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "data@$IMPORT_DIR/wxr.xml")
need "后台工具页导入 → 303" "$C" "303"
need "后台导入跳转工具页" "$(hdr location)" "/admin/tools?m=imported"
C=$(api GET "/admin/tools?m=imported" -b "$JAR"); need "工具页显示导入完成" "$C" "200"; need "工具页导入卡片含四种来源" "$(body)" "Typecho .dat"

# ---------- 0.6.12：自定义字段 + 修订版本 ----------
echo "[3/3++] 自定义字段与修订版本"
# 1) 后台表单新建文章，带两个自定义字段
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=字段测试文章" --data-urlencode "slug=fields-e2e" \
  --data-urlencode "text=第一版正文" --data-urlencode "status=publish" --data-urlencode "allow_comment=1" \
  --data-urlencode "fkey_0=subtitle" --data-urlencode "fval_0=副标题" \
  --data-urlencode "fkey_1=rating" --data-urlencode "fval_1=5")
need "带字段新建文章 → 303" "$C" "303"
need "新建跳转编辑页（字段）" "$(hdr location)" "/admin/posts/"
FID=$(hdr location | sed 's#.*/posts/##; s#?.*##')
C=$(api GET "/admin/posts/$FID" -b "$JAR"); need "编辑页 → 200" "$C" "200"
need "编辑页回显字段名 subtitle" "$(body)" 'name="fkey_'
need "编辑页回显字段值「副标题」" "$(body)" 'value="副标题"'
need "编辑页显示历史版本入口（0 条）" "$(body)" "历史版本（0）"
C=$(api GET "/api/v1/posts/$FID" -H "Authorization: Bearer $TOKEN_API"); need "API 读回字段 → 200" "$C" "200"
need "API 返回 subtitle 字段" "$(body)" '"subtitle":"副标题"'
need "API 返回 rating 字段（字符串）" "$(body)" '"rating":"5"'
C=$(api GET /fields-e2e/); need "带字段文章公开页 → 200" "$C" "200"

# 2) 改标题/正文/字段 → 旧版本进入修订历史
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=$FID" --data-urlencode "type=post" \
  --data-urlencode "title=字段测试文章改" --data-urlencode "slug=fields-e2e" \
  --data-urlencode "text=第二版正文" --data-urlencode "status=publish" --data-urlencode "allow_comment=1" \
  --data-urlencode "fkey_0=subtitle" --data-urlencode "fval_0=新副标题" \
  --data-urlencode "fkey_1=rating" --data-urlencode "fval_1=4")
need "带字段更新文章 → 303" "$C" "303"
C=$(api GET "/admin/posts/$FID" -b "$JAR"); need "编辑页历史版本入口（1 条）" "$(body)" "历史版本（1）"
C=$(api GET "/admin/posts/$FID/revisions" -b "$JAR"); need "修订历史页 → 200" "$C" "200"
need "历史里保留旧标题" "$(body)" "字段测试文章"
need "历史里保留旧字段值" "$(body)" "subtitle=副标题"
REV_ID=$(grep -o "revisions/[0-9]*/restore" "$TMP/body" | head -1 | grep -o '[0-9]*' || true)
if [ -n "$REV_ID" ]; then ok "修订历史页给出回滚表单（#$REV_ID）"; else bad "修订历史页未给出回滚表单"; fi
C=$(api GET "/api/v1/posts/$FID/revisions" -H "Authorization: Bearer $TOKEN_API"); need "API 修订列表 → 200" "$C" "200"
need "API 修订列表 total=1" "$(body)" '"total":1'

# 3) 回滚到第一版：标题/正文/字段还原，回滚前版本入库
C=$(api POST "/admin/posts/$FID/revisions/$REV_ID/restore" -b "$JAR" --data-urlencode "csrf_token=$TOK")
need "回滚 POST → 303" "$C" "303"
need "回滚跳转编辑页" "$(hdr location)" "/admin/posts/$FID?m=revision_restored"
C=$(api GET "/admin/posts/$FID?m=revision_restored" -b "$JAR"); need "回滚后编辑页 → 200" "$C" "200"
need "回滚提示已回滚" "$(body)" "已回滚到所选修订版本"
need "回滚后标题恢复" "$(body)" 'value="字段测试文章"'
need "回滚后字段值恢复" "$(body)" 'value="副标题"'
C=$(api GET "/api/v1/posts/$FID/revisions" -H "Authorization: Bearer $TOKEN_API"); need "回滚前版本已入库（total=2）" "$(body)" '"total":2'

# 4) 删除一条历史版本
C=$(api POST "/admin/posts/$FID/revisions/$REV_ID/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
need "删除修订 → 303" "$C" "303"
C=$(api GET "/api/v1/posts/$FID/revisions" -H "Authorization: Bearer $TOKEN_API"); need "删除后修订 total=1" "$(body)" '"total":1'

# 5) API：字段名非法 → 400；PATCH 整体替换字段、fields:null 清空
C=$(api PATCH "/api/v1/posts/$FID" -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"fields":{"bad name":"x"}}'); need "字段名含空白 → 400" "$C" "400"
need "字段非法返回 invalid" "$(body)" '"code":"invalid"'
C=$(api PATCH "/api/v1/posts/$FID" -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"fields":{"only":"v"}}'); need "PATCH 替换字段 → 200" "$C" "200"
need "替换后只剩新字段" "$(body)" '"only":"v"'
if printf '%s' "$(body)" | grep -q '"subtitle"'; then bad "替换字段后仍残留旧字段"; else ok "替换字段后不残留旧字段"; fi
C=$(api PATCH "/api/v1/posts/$FID" -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" \
  --data-binary '{"fields":null}'); need "fields:null 清空 → 200" "$C" "200"
need "清空后 fields 为空对象" "$(body)" '"fields":{}'

# ---------- 0.7.4：新增过滤与动作钩子（tests/e2e-hook-probe 探针插件） ----------
echo "[3/3++++] 0.7.4 新钩子（post_input/page/route/query_args、comment_list/meta、login、admin_*、feed_item 与 14 个动作）"
if [ -z "$PYEXE" ]; then
  skip "无 python，跳过 0.7.4 新钩子断言"
elif ! pack_zip "$TMP/hook-probe.zip" "$ROOT/tests/e2e-hook-probe"; then
  bad "打包 tests/e2e-hook-probe 失败"
else
  DB="$TMP/data/blog.db"; [ -f "$DB" ] || DB="$TMP/data/var/blog.db"
  db_one() { "$PYEXE" -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchone(); print(r[0] if r else "")' "$DB" "$1"; }
  C=$(api POST /admin/plugins/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/hook-probe.zip")
  need "上传探针插件 hook-probe → 303" "$C" "303"
  C=$(api POST /admin/plugins/hook-probe/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "启用探针插件 → 303" "$C" "303"

  # 1) filter.post_input：保存时改写 title / slug；id / type 不可改
  C=$(api POST /admin/posts/save -b "$JAR" \
    --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
    --data-urlencode "title=探针输入测试" --data-urlencode "slug=probe-raw" \
    --data-urlencode "text=探针正文" --data-urlencode "status=draft" --data-urlencode "allow_comment=1")
  need "探针文章新建草稿 → 303" "$C" "303"
  PRBPID=$(hdr location | sed 's#.*/posts/##; s#?.*##')
  C=$(api GET "/admin/posts/$PRBPID" -b "$JAR")
  need "filter.post_input 改写 title 入库（编辑页可见）" "$(body)" "探针输入测试［探针改写］"
  need "filter.post_input 改写 slug 入库（编辑页可见）" "$(body)" 'value="probe-input-ok"'
  C=$(api POST /admin/posts/save -b "$JAR" \
    --data-urlencode "csrf_token=$TOK" --data-urlencode "id=$PRBPID" --data-urlencode "type=post" \
    --data-urlencode "title=探针输入测试" --data-urlencode "slug=probe-raw" \
    --data-urlencode "text=探针正文" --data-urlencode "status=publish" --data-urlencode "allow_comment=1")
  need "探针文章发布（draft→publish）→ 303" "$C" "303"
  PUB=""; C=""
  for _ in $(seq 1 40); do
    C=$(api GET /probe-input-ok/)
    PUB=$(body)
    if [ "$C" = "200" ] && printf '%s' "$PUB" | grep -qF 'id="probe-page"'; then break; fi
    sleep 0.25
  done
  need "发布后公开页 /probe-input-ok/ → 200" "$C" "200"
  need "filter.post_input 改写后的 slug 可直接访问（含探针正文）" "$PUB" "探针正文"
  need "filter.page 在整页注入（id=probe-page）" "$PUB" 'id="probe-page"'
  need "改写后的标题出现在公开页" "$PUB" "探针输入测试［探针改写］"

  # 2) filter.route：rewrite 与 respond
  C=$(api GET /probe-alias)
  need "filter.route rewrite /probe-alias → 200" "$C" "200"
  need "rewrite 后落到探针文章" "$(body)" "探针正文"
  C=$(api GET /probe-direct)
  need "filter.route respond /probe-direct → 200" "$C" "200"
  need "respond 正文为 probe-direct-ok" "$(body)" "probe-direct-ok"
  need "respond 默认 Cache-Control: no-store" "$(hdr cache-control)" "no-store"

  # 3) filter.query_args：首页 per_page 改为 1 → 重建后首页出现分页（原来 10 篇/页没有分页）
  C=$(api POST /admin/tools/rebuild -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "重建缓存与静态页 → 303" "$C" "303"
  HOME_Q=""
  for _ in $(seq 1 40); do
    C=$(api GET /)
    HOME_Q=$(body)
    if printf '%s' "$HOME_Q" | grep -qF 'class="pagination"'; then break; fi
    sleep 0.25
  done
  need "filter.query_args 把首页 per_page 改成 1（首页出现分页）" "$HOME_Q" 'class="pagination"'
  C=$(api GET '/page/2/')
  need "query_args 生效后第 2 页（/page/2/）→ 200" "$C" "200"
  need "第 2 页分页位置显示「第 2 /」" "$(body)" "第 2 /"

  # 4) filter.comment_meta + filter.comment_list
  C=$(api GET /probe-input-ok/)
  CT=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
  TS=$(( $(date +%s) - 10 ))
  C=$(api POST "/comment/$PRBPID" \
    --data-urlencode "csrf_token=$CT" --data-urlencode "parent=0" --data-urlencode "_ts=$TS" --data-urlencode "_hp=" \
    --data-urlencode "author=探针读者" --data-urlencode "mail=probe@example.com" --data-urlencode "url=" \
    --data-urlencode "text=钩子探针评论")
  need "探针读者评论提交 → 303" "$C" "303"
  CAUTH=$(db_one "select author from comments order by id desc limit 1")
  need "filter.comment_meta 改写评论者 author 入库" "$CAUTH" "探针读者改"
  LHTML=""
  for _ in $(seq 1 40); do
    C=$(api GET /probe-input-ok/)
    LHTML=$(body)
    if printf '%s' "$LHTML" | grep -qF '[L] 钩子探针评论'; then break; fi
    sleep 0.25
  done
  need "filter.comment_list 改写评论列表正文（[L] 前缀）" "$LHTML" "[L] 钩子探针评论"
  need "评论列表显示改写后的作者（探针读者改）" "$LHTML" "探针读者改"

  # 5) filter.login：先错误密码触发 action.user.login_failed，再拒绝登录，再恢复
  JARF="$TMP/jar-fail.txt"; rm -f "$JARF"
  curl -sS -m 15 -c "$JARF" -o "$TMP/loginf.html" "$BASE/admin/login" 2>/dev/null
  TOKF=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/loginf.html" | head -1 | sed 's/.*value="//;s/"$//')
  C=$(api POST /admin/login -b "$JARF" -c "$JARF" --data-urlencode "csrf_token=$TOKF" --data-urlencode "username=admin" --data-urlencode "password=Wrong-Pass-2026")
  need "错误密码登录 → 303 回登录页" "$C" "303"
  C=$(api POST /admin/plugins/hook-probe/settings/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "s_block_login=1")
  need "保存探针设置 block_login=1 → 303" "$C" "303"
  JAR2="$TMP/jar2.txt"; rm -f "$JAR2"
  curl -sS -m 15 -c "$JAR2" -o "$TMP/login2.html" "$BASE/admin/login" 2>/dev/null
  TOKL2=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/login2.html" | head -1 | sed 's/.*value="//;s/"$//')
  C=$(api POST /admin/login -b "$JAR2" -c "$JAR2" --data-urlencode "csrf_token=$TOKL2" --data-urlencode "username=admin" --data-urlencode "password=E2e-Test-Pass-2026")
  need "filter.login 拒绝登录 → 303" "$C" "303"
  need "拒绝后跳转带 e=denied" "$(hdr location)" "e=denied"
  if grep -i 'set-cookie: __Host-sid=' "$TMP/head" >/dev/null 2>&1; then bad "filter.login 拒绝后仍下发了 __Host-sid"; else ok "filter.login 拒绝后未签发会话 cookie"; fi
  DLOC=$(hdr location)
  C=$(api GET "$DLOC")
  need "拒绝页显示插件给出的原因" "$(body)" "探针拒绝登录"
  C=$(api POST /admin/plugins/hook-probe/settings/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "s_block_login=0")
  need "保存探针设置 block_login=0 → 303" "$C" "303"
  JAR3="$TMP/jar3.txt"; rm -f "$JAR3"
  curl -sS -m 15 -c "$JAR3" -o "$TMP/login3.html" "$BASE/admin/login" 2>/dev/null
  TOKL3=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/login3.html" | head -1 | sed 's/.*value="//;s/"$//')
  C=$(api POST /admin/login -b "$JAR3" -c "$JAR3" --data-urlencode "csrf_token=$TOKL3" --data-urlencode "username=admin" --data-urlencode "password=E2e-Test-Pass-2026")
  need "恢复后新会话登录成功 → 303" "$C" "303"
  need "恢复后跳转 /admin" "$(hdr location)" "/admin"
  C=$(api GET /admin -b "$JAR3")
  TOK3=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
  C=$(api POST /admin/logout -b "$JAR3" --data-urlencode "csrf_token=$TOK3")
  need "登出 → 303" "$C" "303"

  # 6) 后台界面钩子（filter.admin_head / admin_footer / admin_menu / admin_post_form）与扩展页
  C=$(api GET /admin -b "$JAR")
  need "filter.admin_head 注入后台 <head>" "$(body)" 'name="probe-head"'
  need "filter.admin_footer 注入后台页脚" "$(body)" "probe-footer"
  need "filter.admin_menu 加菜单项（探针页）" "$(body)" '/admin/ext/hook-probe/page'
  C=$(api GET "/admin/posts/$PRBPID" -b "$JAR")
  need "filter.admin_post_form 注入编辑页表单块（probe-post-form）" "$(body)" "probe-post-form"
  C=$(api GET /admin/ext/hook-probe/page -b "$JAR")
  need "探针扩展页 /admin/ext/hook-probe/page → 200" "$C" "200"
  need "扩展页由 admin.page 输出" "$(body)" "probe-admin-page"

  # 7) filter.feed_item
  C=$(api POST /admin/tools/flush -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "清页面缓存 → 303" "$C" "303"
  C=$(api GET /feed)
  need "RSS /feed → 200" "$C" "200"
  need "filter.feed_item 改写 RSS 条目标题（[P] 后缀）" "$(body)" " [P]"
  C=$(api GET /feed/atom)
  need "Atom /feed/atom → 200" "$C" "200"
  need "filter.feed_item 改写 Atom 条目标题（[P] 后缀）" "$(body)" " [P]"

  # 8) 动作钩子：评论（approved→spam→删除）
  CMID=$(db_one "select max(id) from comments")
  C=$(api POST "/admin/comments/$CMID/status" -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "status=spam")
  need "评论状态改为 spam → 303" "$C" "303"
  C=$(api POST "/admin/comments/$CMID/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除探针评论 → 303" "$C" "303"
  # 用户（created / updated / deleted）
  C=$(api POST /admin/users/save -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "id=0" --data-urlencode "name=probeuser" --data-urlencode "screen_name=探针用户" \
    --data-urlencode "mail=probeuser@example.com" --data-urlencode "url=" --data-urlencode "role=author" \
    --data-urlencode "timezone=Asia/Shanghai" --data-urlencode "password=Probe-User-Pass-2026" --data-urlencode "activated=1")
  need "后台新建用户 probeuser → 303" "$C" "303"
  UID_P=$(db_one "select max(id) from users")
  C=$(api POST /admin/users/save -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "id=$UID_P" --data-urlencode "name=probeuser" --data-urlencode "screen_name=探针用户改" \
    --data-urlencode "mail=probeuser@example.com" --data-urlencode "url=" --data-urlencode "role=author" \
    --data-urlencode "timezone=Asia/Shanghai" --data-urlencode "password=" --data-urlencode "activated=1")
  need "后台修改用户资料 → 303" "$C" "303"
  C=$(api POST "/admin/users/$UID_P/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "后台删除用户 probeuser → 303" "$C" "303"
  # 分类（created / updated / deleted）
  C=$(api POST /admin/metas/save -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "id=0" --data-urlencode "type=category" --data-urlencode "name=探针分类" \
    --data-urlencode "slug=probe-cat" --data-urlencode "description=" --data-urlencode "sort_order=0")
  need "后台新建分类 → 303" "$C" "303"
  MID_P=$(db_one "select max(id) from metas")
  C=$(api POST /admin/metas/save -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "id=$MID_P" --data-urlencode "type=category" --data-urlencode "name=探针分类改" \
    --data-urlencode "slug=probe-cat" --data-urlencode "description=" --data-urlencode "sort_order=0")
  need "后台改名分类 → 303" "$C" "303"
  C=$(api POST "/admin/metas/$MID_P/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "后台删除分类 → 303" "$C" "303"
  # 媒体（上传 → 删除）
  "$PYEXE" -c 'import base64,sys; sys.stdout.buffer.write(base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="))' > "$TMP/probe.png" 2>/dev/null
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe.png;type=image/png")
  need "上传探针 PNG → 303" "$C" "303"
  IMID_P=$(db_one "select max(id) from media")
  C=$(api POST "/admin/media/$IMID_P/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除探针媒体 → 303" "$C" "303"
  # SVG：上传（viewBox 尺寸解析 / CSP 沙箱头）→ 拒绝主动内容 → 删除
  printf '%s\n' '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80"><rect width="120" height="80" fill="#123456"/></svg>' > "$TMP/probe.svg"
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe.svg;type=image/svg+xml")
  need "上传探针 SVG → 303" "$C" "303"
  IMID_S=$(db_one "select max(id) from media where mime='image/svg+xml'")
  need "SVG 尺寸从 viewBox 解析" "$(db_one "select width||'x'||height from media where id=$IMID_S")" "120x80"
  SVGPATH=$(db_one "select path from media where id=$IMID_S")
  C=$(api GET "/media/$SVGPATH")
  need "SVG 媒体直出 → 200" "$C" "200"
  need "SVG Content-Type → image/svg+xml" "$(hdr content-type)" "image/svg+xml"
  need "SVG 响应带沙箱 CSP" "$(hdr content-security-policy)" "sandbox"
  printf '%s\n' '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><rect width="10" height="10"/></svg>' > "$TMP/probe-bad.svg"
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe-bad.svg;type=image/svg+xml")
  need "含事件属性 SVG 被拒（错误页）" "$C" "200"
  need "拒绝原因提到静态 SVG" "$(body)" "静态 SVG"
  C=$(api POST "/admin/media/$IMID_S/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除探针 SVG → 303" "$C" "303"
  C=$(api GET /admin/media -b "$JAR")
  need "后台媒体页说明含 SVG" "$(body)" "JPEG / PNG / WebP / GIF / SVG"
  need "后台文件选择器接受 SVG" "$(body)" 'accept="image/jpeg,image/png,image/webp,image/gif,image/svg+xml"'
  # 媒体后台：列表视图 + 批量管理（清空元数据 / 删除 / 保留 view+page）
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe.png;type=image/png")
  need "上传批量探针 PNG → 303" "$C" "303"
  BMID1=$(db_one "select max(id) from media")
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe.svg;type=image/svg+xml")
  need "上传批量探针 SVG → 303" "$C" "303"
  BMID2=$(db_one "select max(id) from media where mime='image/svg+xml'")
  need "批量探针获得两条媒体记录" "$(db_one "select count(*) from media where id in ($BMID1,$BMID2)")" "2"
  C=$(api POST "/admin/media/$BMID1/meta" -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "title=批量标题" --data-urlencode "alt=批量替代" --data-urlencode "caption=批量说明" \
    --data-urlencode "view=list" --data-urlencode "page=2")
  need "媒体元数据保存（列表视图）→ 303" "$C" "303"
  need "元数据保存重定向保留列表与页码" "$(hdr location)" "/admin/media?view=list&page=2&m=saved"
  need "媒体元数据已保存" "$(db_one "select title||'|'||alt||'|'||caption from media where id=$BMID1")" "批量标题|批量替代|批量说明"
  C=$(api GET "/admin/media?view=list&batch=1" -b "$JAR")
  need "后台媒体列表批量模式 → 200" "$C" "200"
  BODY_ML=$(body)
  need "媒体列表为账本式表格" "$BODY_ML" 'class="table media-table"'
  need "媒体列表表头含图标/文件/类型/尺寸/大小/操作列" "$BODY_ML" '<th scope="col" class="col-icon">图标</th><th scope="col" class="col-file">文件</th><th scope="col" class="col-kind">类型</th><th scope="col" class="col-dims">尺寸</th><th scope="col" class="col-size num">大小</th><th scope="col" class="col-ops">操作</th>'
  need "媒体列表行" "$BODY_ML" 'class="media-row"'
  need "媒体列表左侧小图标" "$BODY_ML" 'class="media-icon"'
  need "媒体列表文件列" "$BODY_ML" 'class="media-file"'
  need "媒体列表展开元数据行" "$BODY_ML" 'class="media-meta-row"'
  need "媒体列表含元数据编辑表单" "$BODY_ML" 'class="media-meta-form"'
  need "媒体列表批量复选框" "$BODY_ML" 'form="batch-form"'
  need "媒体列表表头全选" "$BODY_ML" 'data-batch-all="batch-form"'
  need "媒体列表编辑按钮" "$BODY_ML" 'data-media-meta='
  need "媒体工具栏含视图切换" "$BODY_ML" 'aria-label="媒体显示方式"'
  need "媒体列表编辑表单保留列表视图" "$BODY_ML" 'name="view" value="list"'
  need "批量表单含清空元数据动作" "$BODY_ML" 'value="clear_meta"'
  need "批量表单含删除动作" "$BODY_ML" 'value="delete"'
  C=$(api GET "/admin/media" -b "$JAR")
  need "后台媒体卡片视图默认 → 200" "$C" "200"
  need "媒体卡片工具栏保留批量入口" "$(body)" 'class="batch-toggle"'
  need "媒体卡片视图不再渲染列表行" "$(body)" 'media-grid'
  C=$(api POST /admin/media/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "action=clear_meta" --data-urlencode "ids=$BMID1" --data-urlencode "ids=$BMID2" \
    --data-urlencode "view=list" --data-urlencode "page=2")
  need "媒体批量清空元数据 → 303" "$C" "303"
  need "批量操作重定向保留列表与页码" "$(hdr location)" "/admin/media?view=list&page=2&m=batch_done"
  need "批量清空后标题/替代/说明为空" "$(db_one "select coalesce(title,'')||'|'||coalesce(alt,'')||'|'||coalesce(caption,'') from media where id=$BMID1")" "||"
  C=$(api POST /admin/media/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "action=delete" --data-urlencode "view=list")
  need "媒体批量未选择 → 303" "$C" "303"
  need "未选择提示 batch_empty 且保留列表" "$(hdr location)" "/admin/media?view=list&m=batch_empty"
  BPATH1=$(db_one "select path from media where id=$BMID1")
  C=$(api POST /admin/media/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "action=delete" --data-urlencode "ids=$BMID1" --data-urlencode "ids=$BMID2" \
    --data-urlencode "view=list" --data-urlencode "page=2")
  need "媒体批量删除 → 303" "$C" "303"
  need "批量删除后媒体记录清空" "$(db_one "select count(*) from media where id in ($BMID1,$BMID2)")" "0"
  if [ ! -f "$TMP/data/media/$BPATH1" ]; then ok "批量删除同步清理原图文件"; else bad "批量删除残留原图文件：$BPATH1"; fi
  need "批量删除后页码夹回有效页（page=2→1）" "$(hdr location)" "/admin/media?view=list&m=batch_done"
  need "媒体批量操作写入审计" "$(db_one "select count(*) from audit_log where action='media.batch' and target='batch:delete'")" "1"
  # 图片压缩档位（默认无损）+ 正文图改写 + 派生图缓存落盘（T2.3 / T2.4）
  "$PYEXE" - "$TMP/probe400.png" "$TMP/probe401.png" "$TMP/probe402.png" "$TMP/probe403.png" "$TMP/probe404.png" <<'PY'
import sys, zlib, struct
def make(w, h, path):
    rows = [b"\x00" + b"".join(bytes([(x * 255 // w) & 255, (y * 255 // h) & 255, (x ^ y) & 255]) for x in range(w)) for y in range(h)]
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(png)
make(400, 200, sys.argv[1])
make(401, 200, sys.argv[2])
make(402, 200, sys.argv[3])
make(403, 200, sys.argv[4])
make(1200, 600, sys.argv[5])
PY
  wchunk() { "$PYEXE" -c 'import sys; d=open(sys.argv[1],"rb").read(16); print(d[12:16].decode("latin1") if len(d)>=16 else "")' "$1" 2>/dev/null; }
  first_derived() { printf '%s' "$1" | "$PYEXE" -c 'import sys,re,html; m=re.search(r"src=\"(/media/derived/[^\"]+)\"", sys.stdin.read()); print(html.unescape(m.group(1)) if m else "")'; }
  media_img_tag() { printf '%s' "$1" | "$PYEXE" -c 'import sys,re; m=re.search(r"<img\b[^>]*/media/derived/[^>]*>", sys.stdin.read()); print(m.group(0) if m else "")'; }
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe400.png;type=image/png")
  need "上传 400x200 PNG（无损档默认）→ 303" "$C" "303"
  IMID_M=$(db_one "select max(id) from media")
  MPATH_M=$(db_one "select path from media where id=$IMID_M")
  VS_M=$(db_one "select variants from media where id=$IMID_M")
  VREL_M=$("$PYEXE" -c 'import json,sys; v=json.loads(sys.argv[1]); print(v[0]["path"] if v else "")' "$VS_M")
  need "400x200 PNG 生成 -320 档位" "$VREL_M" "-320.webp"
  need "无损档默认：-320 档位为无损 VP8L" "$(wchunk "$TMP/data/media/$VREL_M")" "VP8L"
  C=$(api POST /admin/posts/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
    --data-urlencode "title=图片压缩档位探针" --data-urlencode "slug=micro-lossy-probe" \
    --data-urlencode "text=![探针](/media/$MPATH_M)" --data-urlencode "status=publish")
  need "建图片压缩档位探针文章 → 303" "$C" "303"
  MPOST_M=$(db_one "select id from posts where slug='micro-lossy-probe'")
  C=$(api GET /micro-lossy-probe/)
  need "压缩探针文章页（无损）→ 200" "$C" "200"
  BODY_OFF=$(body)
  need "无损档：正文 PNG 改写为派生 URL" "$BODY_OFF" "/media/derived/"
  need "无损档：派生 URL 带 ml=0" "$BODY_OFF" "ml=0"
  need "无损档：派生 URL 带 fm=webp" "$BODY_OFF" "fm=webp"
  DOFF=$(first_derived "$BODY_OFF")
  need "无损档：从正文解析出派生 URL" "$DOFF" "/media/derived/"
  C=$(api GET "$DOFF")
  need "无损档正文派生 URL → 200" "$C" "200"
  need "无损档正文派生图为无损 VP8L" "$(wchunk "$TMP/body")" "VP8L"
  # 旧布尔开关兼容：media_micro_lossy=1 → q80（同步 media_image_mode=q80）
  C=$(api PUT /api/v1/options -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" --data-binary '{"media_micro_lossy":"1"}')
  need "API 旧开关打开（兼容映射 Q80）→ 200" "$C" "200"
  need "选项返回含 media_micro_lossy" "$(body)" "media_micro_lossy"
  C=$(api GET /api/v1/options -H "Authorization: Bearer $TOKEN_API")
  need "旧开关打开同步 media_image_mode=q80" "$(body)" '"media_image_mode":"q80"'
  C=$(api GET /micro-lossy-probe/)
  need "压缩探针文章页（Q80）→ 200" "$C" "200"
  BODY_ON=$(body)
  need "开关开：正文图改写为派生 URL" "$BODY_ON" "/media/derived/"
  need "派生 URL 带 fm=webp" "$BODY_ON" "fm=webp"
  need "派生 URL 带 q=80" "$BODY_ON" "q=80"
  DURL=$(printf '%s' "$BODY_ON" | "$PYEXE" -c 'import sys,re,html; m=re.search(r"src=\"(/media/derived/[^\"]+)\"", sys.stdin.read()); print(html.unescape(m.group(1)) if m else "")')
  need "从正文解析出派生 URL" "$DURL" "/media/derived/"
  C=$(api GET "$DURL")
  need "派生 URL 首次 → 200" "$C" "200"
  need "派生图 content-type image/webp" "$(hdr content-type)" "image/webp"
  need "派生图是有损 VP8" "$(wchunk "$TMP/body")" "VP8 "
  DF=$(ls "$TMP/data/derived" 2>/dev/null | grep -c '\.webp$' || true)
  if [ "${DF:-0}" -ge 1 ]; then ok "派生图缓存落盘（derived/*.webp=$DF）"; else bad "派生图缓存未落盘（derived/*.webp=0）"; fi
  TF=$(ls "$TMP/data/derived" 2>/dev/null | grep -c '\.tmp-' || true)
  if [ "${TF:-0}" -eq 0 ]; then ok "derived 目录无 .tmp-* 残留"; else bad "derived 目录残留 .tmp-*：$TF"; fi
  need "开启时正文派生 URL 带 ml=1" "$DURL" "ml=1"
  # 编码模式纳入签名/缓存键（T2.6）：同一图同参数，ml=0 无损 / ml=1 有损，互不串缓存。
  SECRET_E2E=$(awk -F'"' '/^[[:space:]]*secret_key[[:space:]]*=/{print $2; exit}' "$TMP/config.toml")
  SIG_ML0=$(SECRET_E2E="$SECRET_E2E" MPATH_M="$MPATH_M" "$PYEXE" - <<'PY'
import hashlib, hmac, os
raw = f"derived-v2|{os.environ['MPATH_M']}|400|200|fit|center|webp|80|ml=0"
print(hmac.new(os.environ['SECRET_E2E'].encode(), raw.encode(), hashlib.sha256).hexdigest()[:16])
PY
)
  SIG_OLD=$(SECRET_E2E="$SECRET_E2E" MPATH_M="$MPATH_M" "$PYEXE" - <<'PY'
import hashlib, hmac, os
raw = f"derived|{os.environ['MPATH_M']}|400|200|fit|center|webp|80"
print(hmac.new(os.environ['SECRET_E2E'].encode(), raw.encode(), hashlib.sha256).hexdigest()[:16])
PY
)
  DURL_ML0="/media/derived/$MPATH_M?w=400&h=200&mode=fit&anchor=center&fm=webp&q=80&ml=0&s=$SIG_ML0"
  C=$(api GET "$DURL_ML0")
  need "ml=0 派生 URL（微损开时按 URL 编码）→ 200" "$C" "200"
  need "ml=0 派生图为无损 VP8L" "$(wchunk "$TMP/body")" "VP8L"
  C=$(api GET "$DURL_ML0")
  need "ml=0 二次请求 → 200" "$C" "200"
  need "ml=0 二次仍为无损 VP8L" "$(wchunk "$TMP/body")" "VP8L"
  C=$(api GET "$DURL")
  need "ml=1 二次仍为有损 VP8" "$(wchunk "$TMP/body")" "VP8 "
  DF2=$(ls "$TMP/data/derived" 2>/dev/null | grep -c '\.webp$' || true)
  if [ "${DF2:-0}" -ge 2 ]; then ok "ml=0/1 分别落盘两份缓存（derived/*.webp=$DF2）"; else bad "ml=0/1 未分离缓存（derived/*.webp=${DF2:-0}）"; fi
  OLDURL="/media/derived/$MPATH_M?w=400&h=200&mode=fit&anchor=center&fm=webp&q=80&s=$SIG_OLD"
  C=$(api GET "$OLDURL")
  need "旧签名派生 URL（无 ml）→ 403" "$C" "403"
  C=$(api GET "$DURL")
  need "派生 URL 二次（缓存命中）→ 200" "$C" "200"
  need "二次 content-type image/webp" "$(hdr content-type)" "image/webp"
  # 开关开时上传的新图：档位直接是有损 VP8
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe401.png;type=image/png")
  need "上传 401x200 PNG（Q80）→ 303" "$C" "303"
  IMID_M2=$(db_one "select max(id) from media")
  VS_M2=$(db_one "select variants from media where id=$IMID_M2")
  VREL_M2=$("$PYEXE" -c 'import json,sys; v=json.loads(sys.argv[1]); print(v[0]["path"] if v else "")' "$VS_M2")
  need "Q80：新上传档位为有损 VP8" "$(wchunk "$TMP/data/media/$VREL_M2")" "VP8 "
  # 切到有损 Q90：正文派生 URL 应用 q=90&ml=1，派生图有损；上传档位也为有损
  C=$(api PUT /api/v1/options -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" --data-binary '{"media_image_mode":"q90"}')
  need "API 切到有损 Q90 → 200" "$C" "200"
  need "选项返回含 media_image_mode" "$(body)" "media_image_mode"
  C=$(api GET /micro-lossy-probe/)
  need "压缩探针文章页（Q90）→ 200" "$C" "200"
  BODY_Q90=$(body)
  need "Q90：正文派生 URL 带 q=90" "$BODY_Q90" "q=90"
  need "Q90：正文派生 URL 带 ml=1" "$BODY_Q90" "ml=1"
  IMG_Q90=$(media_img_tag "$BODY_Q90")
  if [[ "$IMG_Q90" == *'loading="lazy"'* && "$IMG_Q90" == *'decoding="async"'* ]]; then ok "正文图保留 loading=lazy/decoding=async"; else bad "正文图缺少 lazy/async：$IMG_Q90"; fi
  if [[ "$IMG_Q90" == *'fetchpriority'* ]]; then bad "lazy 正文图仍带 fetchpriority（应移除）"; else ok "lazy 正文图不带冲突的 fetchpriority"; fi
  DURL_Q90=$(first_derived "$BODY_Q90")
  need "Q90：从正文解析出派生 URL" "$DURL_Q90" "/media/derived/"
  C=$(api GET "$DURL_Q90")
  need "Q90 派生 URL → 200" "$C" "200"
  need "Q90 派生图为有损 VP8" "$(wchunk "$TMP/body")" "VP8 "
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe402.png;type=image/png")
  need "上传 402x200 PNG（Q90）→ 303" "$C" "303"
  IMID_M3=$(db_one "select max(id) from media")
  VS_M3=$(db_one "select variants from media where id=$IMID_M3")
  VREL_M3=$("$PYEXE" -c 'import json,sys; v=json.loads(sys.argv[1]); print(v[0]["path"] if v else "")' "$VS_M3")
  need "Q90：新上传档位为有损 VP8" "$(wchunk "$TMP/data/media/$VREL_M3")" "VP8 "
  # 正文响应式图片：1200×600 → srcset 480/768/1024/1200 + sizes
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe404.png;type=image/png")
  need "上传 1200x600 宽图（Q90）→ 303" "$C" "303"
  IMID_M5=$(db_one "select max(id) from media")
  MPATH_M5=$(db_one "select path from media where id=$IMID_M5")
  C=$(api POST /admin/posts/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
    --data-urlencode "title=响应式正文图探针" --data-urlencode "slug=img-srcset-probe" \
    --data-urlencode "text=![宽图](/media/$MPATH_M5)" --data-urlencode "status=publish")
  need "建响应式正文图探针文章 → 303" "$C" "303"
  MPOST_M5=$(db_one "select id from posts where slug='img-srcset-probe'")
  C=$(api GET /img-srcset-probe/)
  need "响应式正文图文章页 → 200" "$C" "200"
  BODY_SS=$(body)
  need "宽正文图输出 srcset" "$BODY_SS" 'srcset="'
  need "srcset 含 480w 档" "$BODY_SS" " 480w,"
  need "srcset 含 768w 档" "$BODY_SS" " 768w,"
  need "srcset 含 1024w 档" "$BODY_SS" " 1024w,"
  need "srcset 含原宽 1200w 档" "$BODY_SS" " 1200w"
  need "宽正文图 sizes 对齐正文列宽" "$BODY_SS" 'sizes="(max-width: 533px) calc(100vw - 32px), (max-width: 765px) 94vw, (max-width: 1047px) calc(100vw - 48px), (max-width: 1119px) calc(100vw - 384px), 736px"'
  need "宽正文图 src 回落原宽 1200" "$BODY_SS" "w=1200&amp;h=600&amp;mode=fit"
  DURL_768=$(printf '%s' "$BODY_SS" | "$PYEXE" -c 'import sys,re,html; s=re.search(r"srcset=\"([^\"]+)\"", sys.stdin.read()); c=html.unescape(s.group(1)) if s else ""; print(next((u for u,w in re.findall(r"([^, ]+) (\d+)w", c) if w=="768"), ""))')
  DURL_WIDE=$(first_derived "$BODY_SS")
  need "从 srcset 解析 768w URL" "$DURL_768" "w=768"
  need "从正文解析 src 回落 URL" "$DURL_WIDE" "w=1200"
  C=$(api GET "$DURL_768"); need "768w 派生 URL → 200" "$C" "200"; need "768w 派生图为有损 VP8" "$(wchunk "$TMP/body")" "VP8 "
  SZ768=$(wc -c < "$TMP/body")
  C=$(api GET "$DURL_WIDE"); need "1200w 派生 URL → 200" "$C" "200"
  SZ1200=$(wc -c < "$TMP/body")
  if [ "$SZ768" -gt 0 ] && [ "$SZ768" -lt "$SZ1200" ]; then ok "768w 体积小于 1200w（$SZ768 B < $SZ1200 B）"; else bad "srcset 档位体积异常：768w=$SZ768 1200w=$SZ1200"; fi
  # derived gc：保留静态页引用的 768w 缓存，删除孤儿与 tmp（先等静态页落盘，避免异步写盘竞态）
  SPAGE="$TMP/data/static/img-srcset-probe/index.html"
  for _ in $(seq 1 40); do
    if [ -f "$SPAGE" ] && grep -q 'srcset=' "$SPAGE"; then break; fi
    sleep 0.25
  done
  if [ -f "$SPAGE" ] && grep -q 'srcset=' "$SPAGE"; then ok "响应式正文图静态页已落盘（含 srcset）"; else bad "响应式正文图静态页未落盘或缺 srcset：$SPAGE"; fi
  SIG768=$(printf '%s' "$DURL_768" | sed -n 's/.*[?&]s=\([a-f0-9]*\).*/\1/p')
  SFILE="$TMP/data/derived/$SIG768.webp"
  if [ -n "$SIG768" ] && [ -f "$SFILE" ]; then ok "768w 派生缓存落盘（$SIG768.webp）"; else bad "768w 派生缓存未落盘：$SFILE"; fi
  printf 'orphan-derived-gc' > "$TMP/data/derived/0123456789abcdef.webp"
  OUT=$("$BIN" --config "$TMP/config.toml" derived gc --dry-run 2>&1)
  need "derived gc --dry-run 输出演练统计" "$OUT" "派生缓存清理演练"
  if [ -f "$TMP/data/derived/0123456789abcdef.webp" ]; then ok "derived gc --dry-run 不删除文件"; else bad "derived gc --dry-run 误删文件"; fi
  OUT=$("$BIN" --config "$TMP/config.toml" derived gc 2>&1)
  need "derived gc 实际清理输出" "$OUT" "派生缓存清理完成"
  if [ ! -f "$TMP/data/derived/0123456789abcdef.webp" ]; then ok "derived gc 删除孤儿文件"; else bad "derived gc 未删除孤儿文件"; fi
  if [ -f "$SFILE" ]; then ok "derived gc 保留静态页引用的 768w 缓存"; else bad "derived gc 误删静态页引用的 768w 缓存"; fi
  # 原图档：不派生、不生成上传档位，正文恢复原图 URL；并把旧开关同步为 0
  C=$(api PUT /api/v1/options -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" --data-binary '{"media_image_mode":"original"}')
  need "API 切到原图档 → 200" "$C" "200"
  C=$(api GET /api/v1/options -H "Authorization: Bearer $TOKEN_API")
  need "原图档同步旧开关 media_micro_lossy=0" "$(body)" '"media_micro_lossy":"0"'
  C=$(api GET /micro-lossy-probe/)
  need "压缩探针文章页（原图档）→ 200" "$C" "200"
  BODY_ORIG=$(body)
  need "原图档：正文使用上传原图 URL" "$BODY_ORIG" "/media/$MPATH_M"
  if [[ "$BODY_ORIG" == *"/media/derived/"* ]]; then bad "原图档正文仍出现派生 URL"; else ok "原图档正文不出现派生 URL"; fi
  C=$(api POST /admin/media/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/probe403.png;type=image/png")
  need "上传 403x200 PNG（原图档）→ 303" "$C" "303"
  IMID_M4=$(db_one "select max(id) from media")
  VS_M4=$(db_one "select variants from media where id=$IMID_M4")
  need "原图档：上传不生成任何尺寸档位" "$VS_M4" "[]"
  # 切回无损档：正文恢复 ml=0 无损派生，旧签名链接仍按各自 ml 缓存编码
  C=$(api PUT /api/v1/options -H "Authorization: Bearer $TOKEN_API" -H "Content-Type: application/json" --data-binary '{"media_image_mode":"lossless"}')
  need "API 切回无损档 → 200" "$C" "200"
  C=$(api GET /micro-lossy-probe/)
  need "压缩探针文章页（无损）→ 200" "$C" "200"
  need "切回无损档：正文派生 URL 带 ml=0" "$(body)" "ml=0"
  need "切回无损档：正文派生 URL 带 fm=webp" "$(body)" "fm=webp"
  C=$(api GET "$DURL_ML0"); need "切回无损档后 ml=0 派生 URL 仍为无损 VP8L" "$(wchunk "$TMP/body")" "VP8L"
  C=$(api GET "$DURL"); need "切回无损档后 ml=1 派生 URL 仍为有损 VP8" "$(wchunk "$TMP/body")" "VP8 "
  for mid in "$IMID_M5" "$IMID_M4" "$IMID_M3" "$IMID_M2" "$IMID_M"; do
    C=$(api POST "/admin/media/$mid/delete" -b "$JAR" --data-urlencode "csrf_token=$TOK")
    need "删除探针媒体 #$mid → 303" "$C" "303"
  done
  C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=delete" --data-urlencode "ids=$MPOST_M,$MPOST_M5")
  need "删除图片探针文章 → 303" "$C" "303"
  # 主题（安装 → 删除）
  if pack_zip "$TMP/theme-probe.zip" "$ROOT/examples/theme-mini"; then
    C=$(api POST /admin/themes/upload -b "$JAR" -F "csrf_token=$TOK" -F "file=@$TMP/theme-probe.zip")
    need "上传示例主题（触发 action.theme.installed）→ 303" "$C" "303"
    C=$(api POST /admin/themes/mini/delete -b "$JAR" --data-urlencode "csrf_token=$TOK")
    need "删除示例主题（触发 action.theme.deleted）→ 303" "$C" "303"
  else
    skip "无 zip，跳过主题安装/删除动作钩子断言"
  fi

  # 9) 动作钩子计数（探针 admin.page 输出 kv_list 的 hit:* 统计）
  C=$(api GET /admin/ext/hook-probe/page -b "$JAR")
  KVD=$(body)
  for hk in action.post.status_changed action.comment.status_changed action.comment.deleted \
            action.user.login_failed action.user.logout action.user.created action.user.updated action.user.deleted \
            action.meta.created action.meta.updated action.meta.deleted action.media.deleted \
            action.theme.installed action.theme.deleted; do
    need "动作钩子命中计数 $hk" "$KVD" "hit:$hk="
  done

  # 10) 清理探针插件
  C=$(api POST /admin/plugins/hook-probe/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "停用探针插件 → 303" "$C" "303"
  C=$(api POST /admin/plugins/hook-probe/delete -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "删除探针插件 → 303" "$C" "303"
  C=$(api GET /admin/plugins -b "$JAR")
  if printf '%s' "$(body)" | grep -q 'hook-probe'; then bad "清理后插件列表仍出现 hook-probe"; else ok "清理后插件列表不含 hook-probe"; fi
fi

echo "[3/3++++] 0.9 Hugo 借鉴能力（短代码 / ref / 重定向 / 译文 / 搜索分节 / 静态产物 / 新 CLI）"
YEAR_NOW=$(date +%Y)
# 1) 目标文章 + 带短代码与 ref 的源文章
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=引用目标" --data-urlencode "slug=ref-target-e2e" \
  --data-urlencode "text=目标正文" --data-urlencode "status=publish")
need "Hugo 引用目标文章新建 → 303" "$C" "303"
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=Hugo 能力文章" --data-urlencode "slug=hugo-e2e" \
  --data-urlencode "status=publish" --data-urlencode "lang=zh-CN" --data-urlencode "translation_key=hugo-e2e" \
  --data-urlencode $'text=## 第一节\n\n{{< callout type="tip" >}}你好短代码{{< /callout >}}\n\n[去目标](ref:ref-target-e2e)\n\n## 第二节\n\n正文含关键词 龙猫观测。\n\n```\n{{< callout >}}代码块里不展开{{< /callout >}}\n```')
need "Hugo 能力文章新建 → 303" "$C" "303"
HID=$(hdr location | sed 's#.*/posts/##; s#?.*##')
C=$(api GET /hugo-e2e/); need "Hugo 能力文章公开页 → 200" "$C" "200"
HB=$(body)
need "内置短代码 callout 输出" "$HB" 'class="callout callout-tip"'
need "短代码正文展开" "$HB" "你好短代码"
need "围栏代码内短代码原样保留" "$HB" "{{&lt; callout &gt;}}"
need "ref: 解析为目标链接" "$HB" 'href="/ref-target-e2e/"'
need "标题带中文锚点 id" "$HB" 'id="第一节"'
need "目录含第二节" "$HB" "第二节"
# 2) 译文关联（同 translation_key）→ hreflang
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" \
  --data-urlencode "title=Hugo Features" --data-urlencode "slug=hugo-e2e-en" \
  --data-urlencode "status=publish" --data-urlencode "lang=en" --data-urlencode "translation_key=hugo-e2e" \
  --data-urlencode "text=English body 龙猫")
need "英文译文新建 → 303" "$C" "303"
C=$(api GET /hugo-e2e-en/); need "英文译文公开页 → 200" "$C" "200"
need "hreflang 指向中文页" "$(body)" 'hreflang="zh-CN"'
need "hreflang 指向英文页" "$(body)" 'hreflang="en"'
# 3) 改 slug → 旧地址 301；aliases → 别名 301
C=$(api POST /admin/posts/save -b "$JAR" \
  --data-urlencode "csrf_token=$TOK" --data-urlencode "id=$HID" --data-urlencode "type=post" \
  --data-urlencode "title=Hugo 能力文章" --data-urlencode "slug=hugo-e2e-new" \
  --data-urlencode "status=publish" --data-urlencode "lang=zh-CN" --data-urlencode "translation_key=hugo-e2e" \
  --data-urlencode "aliases=old-alias-e2e" \
  --data-urlencode $'text=## 第一节\n\n{{< callout type="tip" >}}你好短代码{{< /callout >}}\n\n[去目标](ref:ref-target-e2e)\n\n## 第二节\n\n正文含关键词 龙猫观测。')
need "改 slug 保存 → 303" "$C" "303"
C=$(api GET /hugo-e2e/); need "旧 slug → 301" "$C" "301"
need "旧 slug 301 到新地址" "$(hdr location)" "/hugo-e2e-new/"
C=$(api GET /old-alias-e2e/); need "别名 → 301" "$C" "301"
need "别名 301 到新地址" "$(hdr location)" "/hugo-e2e-new/"
# 4) 搜索：关键词 + 年份分面
C=$(api GET "/search/?q=%E9%BE%99%E7%8C%AB"); need "搜索关键词 → 200" "$C" "200"
need "搜索结果含命中文章" "$(body)" "Hugo 能力文章"
C=$(api GET "/search/?q=%E9%BE%99%E7%8C%AB&year=$YEAR_NOW"); need "搜索年份分面 → 200" "$C" "200"
C=$(api GET "/search/?q=%E9%BE%99%E7%8C%AB&cat=%E6%8A%80%E6%9C%AF"); need "搜索分类过滤 → 200" "$C" "200"
# 5) 静态产物：llms.txt / llms-full.txt / index.md / index.json（等待异步重建落盘）
for _ in $(seq 1 80); do
  if [ -f "$TMP/data/static/hugo-e2e-new/index.json" ] && grep -q "/hugo-e2e-new/" "$TMP/data/static/llms.txt" 2>/dev/null; then break; fi
  sleep 0.25
done
for f in "$TMP/data/static/llms.txt" "$TMP/data/static/llms-full.txt" "$TMP/data/static/hugo-e2e-new/index.md" "$TMP/data/static/hugo-e2e-new/index.json"; do
  [ -f "$f" ] && ok "静态产物 $(basename "$(dirname "$f")")/$(basename "$f")" || bad "缺少静态产物 $f"
done
need "index.json 含标题" "$(cat "$TMP/data/static/hugo-e2e-new/index.json" 2>/dev/null)" '"title":"Hugo 能力文章"'
need "llms.txt 含文章链接" "$(cat "$TMP/data/static/llms.txt" 2>/dev/null)" "/hugo-e2e-new/"
# 6) 新 CLI 子命令
OUT=$("$BIN" --config "$TMP/config.toml" config show --json 2>&1)
need "config show --json 输出" "$OUT" '"config"'
OUT=$("$BIN" --config "$TMP/config.toml" post list 2>&1)
need "post list 列出文章" "$OUT" "hugo-e2e-new"
OUT=$("$BIN" --config "$TMP/config.toml" check-links --json 2>&1)
need "check-links --json 输出" "$OUT" '"checked"'
OUT=$("$BIN" --config "$TMP/config.toml" cache rebuild --stats 2>&1)
need "cache rebuild --stats 输出页数" "$OUT" "静态文件"

echo
echo "[3/3++++] 后台批量操作（文章 / 评论，按需批量模式）"
# 默认列表保持干净：无勾选列/批量条，只在工具栏留一个低调的「批量操作」入口
C=$(api GET /admin/posts -b "$JAR")
H=$(body)
need "文章列表默认含工具栏右侧分组" "$H" 'class="toolbar-tools"'
need "文章列表默认含批量操作入口" "$H" 'class="batch-toggle"'
if printf '%s' "$H" | grep -q 'id="batch-form"\|name="ids"\|class="batch-bar"\|col-check'; then bad "文章列表默认不应出现批量条/勾选列"; else ok "文章列表默认干净（无批量条/勾选列）"; fi
C=$(api GET "/admin/posts?status=publish&per_page=50" -b "$JAR")
need "批量入口保留筛选参数" "$(body)" 'status=publish&amp;per_page=50&amp;batch=1'
C=$(api GET "/admin/posts?batch=1" -b "$JAR")
need "文章批量模式含批量表单" "$(body)" 'id="batch-form"'
need "文章批量模式含多选 ids 复选框" "$(body)" 'name="ids"'
need "文章批量模式含全选控件" "$(body)" 'data-batch-all="batch-form"'
need "文章批量模式含批量条" "$(body)" 'class="batch-bar"'
need "文章批量模式批量下拉默认占位" "$(body)" '<option value="">批量操作…</option>'
need "文章批量模式批量下拉分组" "$(body)" '<optgroup label="状态">'
need "文章批量模式批量执行按钮" "$(body)" 'data-batch-submit'
need "文章批量模式批量取消选择按钮" "$(body)" 'data-batch-clear'
need "文章批量模式含退出链接" "$(body)" '退出批量'
C=$(api GET /admin/comments -b "$JAR")
H=$(body)
need "评论列表默认含批量操作入口" "$H" 'class="batch-toggle"'
if printf '%s' "$H" | grep -q 'action="/admin/comments/batch"\|name="ids"\|class="batch-bar"\|cm-check\|is-batch'; then bad "评论列表默认不应出现批量条/勾选列"; else ok "评论列表默认干净（无批量条/勾选列）"; fi
C=$(api GET "/admin/comments?batch=1" -b "$JAR")
need "评论批量模式含批量表单" "$(body)" 'action="/admin/comments/batch"'
need "评论批量模式含多选 ids 复选框" "$(body)" 'name="ids"'
need "评论批量模式含 batch 栅格" "$(body)" 'class="cm-list is-batch"'
need "评论批量模式含批量条" "$(body)" 'class="batch-bar"'
need "评论批量模式批量下拉分组" "$(body)" '<optgroup label="危险">'
need "评论批量模式批量取消选择按钮" "$(body)" 'data-batch-clear'
need "评论批量模式含退出链接" "$(body)" '退出批量'

# 新建两篇草稿文章后批量发布 / 改草稿 / 置顶 / 删除
C=$(api POST /admin/posts/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" --data-urlencode "title=批量操作甲" --data-urlencode "slug=batch-a" --data-urlencode "text=批量测试正文甲" --data-urlencode "status=draft" --data-urlencode "allow_comment=1")
BID1=$(hdr location | sed 's#.*/posts/##; s#?.*##')
C=$(api POST /admin/posts/save -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "id=0" --data-urlencode "type=post" --data-urlencode "title=批量操作乙" --data-urlencode "slug=batch-b" --data-urlencode "text=批量测试正文乙" --data-urlencode "status=draft" --data-urlencode "allow_comment=1")
BID2=$(hdr location | sed 's#.*/posts/##; s#?.*##')
if [ -n "$BID1" ] && [ -n "$BID2" ]; then ok "创建两篇批量测试文章（$BID1,$BID2）"; else bad "批量测试文章创建失败（$BID1,$BID2）"; fi
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "ids=$BID1")
need "批量未选动作 → 200 提示页" "$C" "200"
need "批量未选动作提示文案" "$(body)" "请先选择要执行的批量操作。"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=publish" --data-urlencode "ids=$BID1" --data-urlencode "ids=$BID2")
need "POST /admin/posts/batch（publish）→ 303" "$C" "303"
need "批量发布跳转列表 batch_done" "$(hdr location)" "/admin/posts?m=batch_done"
C=$(api GET /admin/posts -b "$JAR")
need "批量发布后列表出现「批量操作甲」" "$(body)" "批量操作甲"
need "批量发布后列表出现「批量操作乙」" "$(body)" "批量操作乙"
C=$(api GET /batch-a/)
need "批量发布后前台 /batch-a/ → 200" "$C" "200"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=draft" --data-urlencode "ids=$BID1" --data-urlencode "ids=$BID2")
need "POST /admin/posts/batch（draft）→ 303" "$C" "303"
C=$(api GET /batch-a/)
need "批量改草稿后前台 /batch-a/ → 404" "$C" "404"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=sticky" --data-urlencode "ids=$BID1")
need "POST /admin/posts/batch（sticky）→ 303" "$C" "303"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=unsticky" --data-urlencode "ids=$BID1")
need "POST /admin/posts/batch（unsticky）→ 303" "$C" "303"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=delete")
need "批量空选跳转 batch_empty" "$(hdr location)" "m=batch_empty"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=not-an-action" --data-urlencode "ids=$BID1")
need "批量非法动作 → 200 错误页" "$C" "200"
C=$(api POST /admin/pages/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=waiting" --data-urlencode "ids=1")
need "页面批量 waiting 被拒（200 提示）" "$C" "200"
C=$(api POST /admin/posts/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=delete" --data-urlencode "ids=$BID1" --data-urlencode "ids=$BID2")
need "POST /admin/posts/batch（delete）→ 303" "$C" "303"
C=$(api GET /admin/posts -b "$JAR")
if printf '%s' "$(body)" | grep -q '批量操作甲'; then bad "批量删除后列表仍出现被删文章"; else ok "批量删除后列表不再出现被删文章"; fi

# 评论批量：发两条评论 → 批量待审 → 批量通过 → 批量删除
C=$(api GET /plugin-test/)
CT2=$(grep -o 'name="csrf_token" value="[^"]*"' "$TMP/body" | head -1 | sed 's/.*value="//;s/"$//')
TS2=$(( $(date +%s) - 10 ))
comment_post2() {
  api POST "/comment/$PID" --data-urlencode "csrf_token=$CT2" --data-urlencode "parent=0" --data-urlencode "_ts=$TS2" --data-urlencode "_hp=" \
    --data-urlencode "author=$1" --data-urlencode "mail=$2" --data-urlencode "url=" --data-urlencode "text=$3"
}
C=$(comment_post2 "批量评论甲" "b1@example.com" "批量评论一")
CID1=$(hdr location | sed -n 's/.*#comment-\([0-9]*\).*/\1/p')
C=$(comment_post2 "批量评论乙" "b2@example.com" "批量评论二")
CID2=$(hdr location | sed -n 's/.*#comment-\([0-9]*\).*/\1/p')
if [ -n "$CID1" ] && [ -n "$CID2" ]; then ok "创建两条批量测试评论（$CID1,$CID2）"; else bad "批量测试评论创建失败（$CID1,$CID2）"; fi
C=$(api POST /admin/comments/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=waiting" --data-urlencode "ids=$CID1" --data-urlencode "ids=$CID2")
need "POST /admin/comments/batch（waiting）→ 303" "$C" "303"
need "评论批量跳转 batch_done" "$(hdr location)" "/admin/comments?m=batch_done"
C=$(api GET "/admin/comments?status=waiting" -b "$JAR")
need "评论批量待审后列表含「批量评论甲」" "$(body)" "批量评论甲"
C=$(api POST /admin/comments/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=approved" --data-urlencode "ids=$CID1" --data-urlencode "ids=$CID2")
need "POST /admin/comments/batch（approved）→ 303" "$C" "303"
C=$(api POST /admin/comments/batch -b "$JAR" --data-urlencode "csrf_token=$TOK" --data-urlencode "action=delete" --data-urlencode "ids=$CID1" --data-urlencode "ids=$CID2")
need "POST /admin/comments/batch（delete）→ 303" "$C" "303"
C=$(api GET "/admin/comments?status=approved" -b "$JAR")
if printf '%s' "$(body)" | grep -q '批量评论甲'; then bad "评论批量删除后列表仍出现"; else ok "评论批量删除后列表不再出现"; fi

# 每页显示 X 条：文章/评论列表的下拉筛选
C=$(api GET "/admin/posts?per_page=50" -b "$JAR")
need "文章列表每页条数下拉 → 200" "$C" "200"
need "文章列表每页条数下拉选中 50 条/页" "$(body)" '<option value="50" selected>50 条/页</option>'
need "文章列表每页条数下拉带自动提交标记" "$(body)" 'name="per_page" data-auto-submit'
C=$(api GET "/admin/posts?per_page=99999" -b "$JAR")
need "文章列表非法 per_page 回退默认 20 条/页" "$(body)" '<option value="20" selected>20 条/页</option>'
C=$(api GET "/admin/comments?per_page=10" -b "$JAR")
need "评论列表每页条数下拉 → 200" "$C" "200"
need "评论列表每页条数下拉选中 10 条/页" "$(body)" '<option value="10" selected>10 条/页</option>'
C=$(api GET "/admin/posts?per_page=10&status=draft" -b "$JAR")
need "文章列表 per_page 与状态筛选共存" "$(body)" 'name="per_page" data-auto-submit'
need "文章列表 per_page 保留 hidden status" "$(body)" 'type="hidden" name="status" value="draft"'

echo "[备份邮件插件 backup-mail：备份打包 + SMTP 附件]"
if [ -z "${PY_SMTP:-}" ]; then
  skip "无 python，跳过 backup-mail 邮件附件断言"
else
  # 前面的评论通知测试也可能往本机 SMTP 桩里发过邮件；先清空，只等备份邮件
  rm -f "$TMP"/smtp/msg-*.eml 2>/dev/null || true
  OUT=$("$BIN" --config "$TMP/config.toml" plugin list 2>&1)
  BM_LINE=$(printf '%s\n' "$OUT" | grep -F 'backup-mail' | head -1)
  need "plugin list 含 backup-mail 且标为内置原生" "$BM_LINE" "内置原生"
  C=$(api POST /admin/plugins/backup-mail/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "启用 backup-mail → 303" "$C" "303"
  C=$(api GET /admin/plugins/backup-mail -b "$JAR")
  need "backup-mail 详情页 → 200" "$C" "200"
  need "扩展页含立即备份按钮" "$(body)" "立即备份并发送"
  need "扩展页表单自带 CSRF 隐藏字段" "$(body)" 'name="csrf_token"'
  C=$(api POST /admin/plugins/backup-mail/settings/save -b "$JAR" \
    --data-urlencode "csrf_token=$TOK" \
    --data-urlencode "s_to=backup@example.test" \
    --data-urlencode "s_max_vol_mb=12" \
    --data-urlencode "s_include_db=1" \
    --data-urlencode "s_include_media=1" \
    --data-urlencode "s_include_program=1")
  need "保存 backup-mail 设置 → 303" "$C" "303"
  C=$(api GET /admin/plugins/backup-mail -b "$JAR")
  need "保存后详情页显示收件邮箱" "$(body)" "backup@example.test"
  C=$(api POST /admin/ext/backup-mail/run -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "POST /admin/ext/backup-mail/run → 303" "$C" "303"
  MSG=""
  for _ in $(seq 1 60); do
    MSG=$(ls "$TMP"/smtp/msg-*.eml 2>/dev/null | head -1)
    if [ -n "$MSG" ] && [ -s "$MSG" ]; then break; fi
    MSG=""
    sleep 0.5
  done
  if [ -n "$MSG" ]; then
    ok "本机 mock SMTP 收到备份邮件（$(wc -c < "$MSG" | tr -d ' ') 字节）"
    need "备份邮件为 multipart/mixed" "$(cat "$MSG")" "Content-Type: multipart/mixed"
    if CHK=$("$PY_SMTP" "$ROOT/scripts/check-backup-eml.py" "$MSG" 2>&1); then
      ok "备份附件为合法 zip 且含 db/blog.db 与 program/resources/（$CHK）"
    else
      bad "备份附件校验失败：$CHK"
    fi
  else
    bad "30 秒后 mock SMTP 仍未收到备份邮件"
  fi
  REC_OK=0
  for _ in $(seq 1 30); do
    C=$(api GET /admin/plugins/backup-mail -b "$JAR")
    if [[ "$(body)" == *"成功"* ]]; then REC_OK=1; break; fi
    sleep 0.5
  done
  [ "$REC_OK" = 1 ] && ok "详情页最近记录显示成功" || bad "详情页未显示成功记录"
  C=$(api POST /admin/plugins/backup-mail/toggle -b "$JAR" --data-urlencode "csrf_token=$TOK")
  need "停用 backup-mail → 303" "$C" "303"
fi

# PJAX URL 分类回归：直接从两主题 theme.js / theme.min.js 提取 pjaxUsable 行为断言
# （CI runner 自带 node；本地无 node 时跳过，不误报失败）
echo "[PJAX URL 分类回归]"
if command -v node >/dev/null 2>&1; then
  if node "$ROOT/scripts/check-theme-pjax.mjs" > "$TMP/pjax-url.log" 2>&1; then
    ok "PJAX URL 分类（两主题源码与 theme.min.js：.html/.htm 放行、静态资源与排除前缀不接管）"
  else
    bad "PJAX URL 分类回归失败：$(tail -n 4 "$TMP/pjax-url.log" | tr '\n' ' ')"
  fi
else
  if [ "${CI:-}" = "true" ]; then
    bad "CI 环境缺少 node，无法运行 PJAX URL 分类回归"
  else
    skip "未找到 node，跳过 PJAX URL 分类回归"
  fi
fi

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
[ "$FAIL" -eq 0 ] || exit 1

if [ "$MODE_DOCKER" = "1" ]; then
  echo "[docker] Docker 冒烟"
  if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
    echo "  SKIP 未安装 docker / compose v2，跳过 --docker 分支（退出码 77）"
    exit 77
  fi
  ( cd "$ROOT" && docker compose config -q ) && ok "docker compose config 校验通过" || bad "docker compose config 校验失败"
  ( cd "$ROOT" && docker compose build app ) && ok "docker compose build app 成功" || bad "docker compose build app 失败"
fi

if [ "$MODE_ONECLICK" = "1" ]; then
  echo "[oneclick] setup.sh 冒烟（PAGELLA_TEST=1）"
  if [ "$(id -u)" != "0" ]; then
    echo "  SKIP 需要 root 才能跑一键脚本冒烟"; exit 77
  fi
  if ! command -v docker >/dev/null 2>&1; then
    echo "  SKIP 未安装 docker，跳过 --oneclick 分支（退出码 77）"; exit 77
  fi
  PAGELLA_TEST=1 bash "$ROOT/deploy/docker/setup.sh" --yes --domain localhost --http-only --skip-docker-install > "$TMP/oneclick.log" 2>&1 \
    && ok "setup.sh --yes 冒烟通过" || bad "setup.sh --yes 冒烟失败：$(tail -5 "$TMP/oneclick.log" | tr '\n' ' ')"
fi

exit 0
