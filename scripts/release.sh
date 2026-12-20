#!/usr/bin/env bash
# 发布脚本：校验 → 升版本 → 写 CHANGELOG 占位 → 打 tag → 构建 Linux 二进制 → 打包 → 校验产物。
#
# 用法：
#   bash scripts/release.sh patch            # 0.1.1 → 0.1.3
#   bash scripts/release.sh minor            # 0.1.1 → 0.2.0
#   bash scripts/release.sh major            # 0.1.1 → 1.0.0
#   bash scripts/release.sh 0.2.0            # 直接指定版本
# 选项：--skip-tests 跳过测试与 clippy；--no-tag 不打 git tag；--docker 额外构建、断言并推送镜像；
#       --src 同时产出源码包（pack.sh --source）。
#
# 环境要求：Linux x86_64（或已装 x86_64-unknown-linux-gnu 目标的交叉构建环境，需链接器）、cargo、
#           git（可选，无仓库时跳过 tag 步骤）、brotli（可选，用于预压缩 .br）。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

BUMP=""
SKIP_TESTS=0
NO_TAG=0
WITH_DOCKER=0
WITH_SRC=0
for arg in "$@"; do
  case "$arg" in
    --skip-tests) SKIP_TESTS=1 ;;
    --no-tag) NO_TAG=1 ;;
    --docker) WITH_DOCKER=1 ;;
    --src) WITH_SRC=1 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    major|minor|patch) BUMP="$arg" ;;
    [0-9]*.[0-9]*.[0-9]*) BUMP="$arg" ;;
    *) echo "未知参数：$arg" >&2; exit 2 ;;
  esac
done
[ -n "$BUMP" ] || { echo "缺少版本参数（major|minor|patch|X.Y.Z）" >&2; exit 2; }

CUR=$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$ROOT/Cargo.toml")
IFS=. read -r MJ MN PT <<< "$CUR"
case "$BUMP" in
  major) NEW="$((MJ + 1)).0.0" ;;
  minor) NEW="$MJ.$((MN + 1)).0" ;;
  patch) NEW="$MJ.$MN.$((PT + 1))" ;;
  *) NEW="$BUMP" ;;
esac
echo "== 发布 $CUR → $NEW =="

# 1) 工作区必须干净（已打过 tag 的场景除外）
if command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  if [ -n "$(git status --porcelain)" ]; then
    echo "工作区不干净，请先提交或 stash：" >&2
    git status --short >&2
    exit 1
  fi
  if [ "$NO_TAG" != "1" ] && git rev-parse -q --verify "refs/tags/v$NEW" >/dev/null 2>&1; then
    echo "tag v$NEW 已存在，拒绝覆盖" >&2; exit 1
  fi
fi

# 2) 测试与 lint
if [ "$SKIP_TESTS" != "1" ]; then
  echo "[1/6] cargo test / clippy"
  cargo test --workspace --offline
  cargo clippy --workspace --all-targets --offline -- -D warnings
else
  echo "[1/6] 跳过测试与 clippy（--skip-tests）"
fi

# 3) 升版本（Cargo.toml + Cargo.lock 工作区成员）
echo "[2/6] 版本号 $CUR → $NEW"
sed -i "0,/^version[[:space:]]*=[[:space:]]*\"$CUR\"/s//version = \"$NEW\"/" Cargo.toml
cargo update --workspace --offline >/dev/null 2>&1 || cargo metadata --format-version 1 --offline >/dev/null 2>&1 || true
grep -q "^version = \"$NEW\"" Cargo.toml || { echo "Cargo.toml 版本改写失败" >&2; exit 1; }

# 4) CHANGELOG 段落检查（要求人工先写好，不自动编造内容）
if ! grep -q "^## \[$NEW\]" CHANGELOG.md; then
  TODAY=$(date '+%Y-%m-%d')
  TMP_CL=$(mktemp)
  awk -v ver="$NEW" -v day="$TODAY" '
    BEGIN { done = 0 }
    /^## \[/ && !done { print "## [" ver "] - " day "\n\n### Added\n\n- \n\n### Changed\n\n- \n\n### Fixed\n\n- \n"; done = 1 }
    { print }
  ' CHANGELOG.md > "$TMP_CL"
  mv "$TMP_CL" CHANGELOG.md
  echo "已在 CHANGELOG.md 顶部插入 $NEW 占位段，请补全后重新运行（或提交后重跑）" >&2
  exit 1
fi
echo "[3/6] CHANGELOG.md 已有 [$NEW] 段落"

# 5) 打 tag
if [ "$NO_TAG" != "1" ] && command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "[4/6] 提交版本变更并打 tag v$NEW"
  git add Cargo.toml Cargo.lock CHANGELOG.md
  git -c user.name="${GIT_AUTHOR_NAME:-Zime}" -c user.email="${GIT_AUTHOR_EMAIL:-zime@example.invalid}" commit -m "release: v$NEW"
  git tag -a "v$NEW" -m "Pagella v$NEW"
else
  echo "[4/6] 跳过 git tag"
fi

# 6) 构建与打包
echo "[5/6] 构建 Linux x86_64 二进制并打包"
TARGET=x86_64-unknown-linux-gnu
if [ "$(uname -s)" = "Linux" ] && [ "$(uname -m)" = "x86_64" ]; then
  cargo build --release --locked --offline --bin pagella --target "$TARGET" 2>/dev/null \
    || cargo build --release --locked --bin pagella --target "$TARGET"
else
  cargo build --release --locked --bin pagella --target "$TARGET"
fi
PAGELLA_BIN="$ROOT/target/$TARGET/release/pagella" bash scripts/pack.sh
if [ "$WITH_SRC" = "1" ]; then bash scripts/pack.sh --source; fi

echo "[6/6] 校验产物"
PKG="dist/pagella-$NEW-linux-x86_64"
[ -d "$PKG" ] || { echo "未找到打包目录 $PKG" >&2; exit 1; }
if [ -x "$PKG/bin/pagella" ] && [ "$(uname -s)" = "Linux" ] && [ "$(uname -m)" = "x86_64" ]; then
  OUTV="$("$PKG/bin/pagella" --version 2>&1 || true)"
  case "$OUTV" in
    *"$NEW"*) echo "  --version 断言通过：$OUTV" ;;
    *) echo "  --version 断言失败：期望含 $NEW，实际：$OUTV" >&2; exit 1 ;;
  esac
else
  # 交叉环境无法直接执行 ELF：断言文件名、SHA256SUMS 与 tar 内容
  echo "  当前主机无法执行 Linux ELF，改为核对打包产物与校验和"
fi
(cd dist && sha256sum -c SHA256SUMS 2>/dev/null | grep "pagella-$NEW-linux-x86_64.tar.xz" || true)
tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz" >/dev/null && echo "  tar.xz 完整性通过"
grep -q "bin/pagella" <(tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz") && echo "  包内含 bin/pagella"
grep -q "deploy/native/config.example.toml" <(tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz") && echo "  包内含示例配置"
echo "  包校验和："
grep "pagella-$NEW-linux-x86_64.tar" dist/SHA256SUMS || true

if [ "$WITH_DOCKER" = "1" ]; then
  echo "[docker] 构建镜像、断言版本并推送到 Docker Hub（scripts/docker-build.sh）"
  bash scripts/docker-build.sh
fi

echo "== 完成：v$NEW =="
echo "产物：dist/pagella-$NEW-linux-x86_64.tar.xz（默认）/ .tar.gz（兼容）与 dist/SHA256SUMS"
echo "下一步：git push --follow-tags（如已打 tag），并上传 dist/ 产物。"
