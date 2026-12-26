#!/usr/bin/env bash
# 发布脚本：校验 → 升版本（同步全仓版本文档）→ 打 tag → 构建 Linux 二进制 → 打包 → 生成 Release notes → 可选发布 GitHub Release / Docker 镜像。
#
# 用法：
#   bash scripts/release.sh patch            # 0.9.17 → 0.9.18
#   bash scripts/release.sh minor            # 0.9.17 → 0.10.0
#   bash scripts/release.sh major            # 0.9.17 → 1.0.0
#   bash scripts/release.sh 0.9.18           # 直接指定版本
#   bash scripts/release.sh --notes 0.9.17   # 只从 CHANGELOG 生成 dist/RELEASE_NOTES-v0.9.17.md（不改任何文件）
#   bash scripts/release.sh 0.9.19 --ci      # 全自动：本地只 bump+commit+tag+push，其余交给 GitHub Actions
#
# 选项：--skip-tests 跳过测试与 clippy；--no-tag 不打 git tag；--docker 额外构建、断言并推送镜像；
#       --src 同时产出源码包；--gh-release 打包后用 gh 创建/更新 GitHub Release（需已 push tag 或本地 tag 存在）；
#       --ci 全自动发版：提交并打 tag 后推送 main 与 tag，测试/构建/打包/GitHub Release/镜像全部由
#            GitHub Actions（.github/workflows/release.yml）完成，本地不做测试与构建。
#
# 环境要求：cargo、git；Linux x86_64 直接本地构建，其它架构（arm64 开发机等）自动用 Docker + rust:1-bookworm
#           容器交叉编译（需要网络拉 apt 包与 rust-std）；Docker 镜像步骤见 scripts/docker-build.sh。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

BUMP=""
SKIP_TESTS=0
NO_TAG=0
WITH_DOCKER=0
WITH_SRC=0
WITH_GH=0
WITH_CI=0
NOTES_ONLY=""
while [ $# -gt 0 ]; do
  arg="$1"; shift || true
  case "$arg" in
    --skip-tests) SKIP_TESTS=1 ;;
    --no-tag) NO_TAG=1 ;;
    --docker) WITH_DOCKER=1 ;;
    --src) WITH_SRC=1 ;;
    --gh-release) WITH_GH=1 ;;
    --ci) WITH_CI=1 ;;
    --notes) NOTES_ONLY="${1:-}"; shift || true ;;
    -h|--help) awk 'NR==1{next} /^$/{exit} {sub(/^# ?/, ""); print}' "$0"; exit 0 ;;
    major|minor|patch) BUMP="$arg" ;;
    [0-9]*.[0-9]*.[0-9]*) BUMP="$arg" ;;
    *) echo "未知参数：$arg" >&2; exit 2 ;;
  esac
done

# 从 CHANGELOG 的 `## [X.Y.Z]` 段 + dist/SHA256SUMS 生成 Release notes（markdown）。
gen_notes() {
  local ver="$1"
  local out="dist/RELEASE_NOTES-v${ver}.md"
  local body
  mkdir -p dist
  if ! grep -q "^## \[${ver}\]" CHANGELOG.md; then
    echo "CHANGELOG.md 缺少 [${ver}] 段" >&2
    return 1
  fi
  body=$(awk -v v="$ver" '
    index($0, "## [" v "]") == 1 { on = 1; next }
    on && substr($0, 1, 4) == "## [" { exit }
    on { print }
  ' CHANGELOG.md | sed -e '/^[[:space:]]*$/d')
  {
    printf '%s\n\n' "$body"
    cat <<EOF
### 一条命令安装（推荐）
\`\`\`bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
\`\`\`

### 下载
- \`pagella-${ver}-linux-x86_64.tar.xz\`：Linux x86_64 二进制发布包（默认，xz 压缩）
- \`pagella-${ver}-linux-x86_64.tar.gz\`：Linux x86_64 二进制发布包（gzip 兼容）
- \`pagella-${ver}-src.tar.xz\`：完整源码包（xz）
- \`pagella-${ver}-src.tar.gz\`：完整源码包（gzip）
- \`SHA256SUMS\`：校验和

### Docker 镜像
- \`docker.io/izyw/pagella:${ver}\`
- \`docker.io/izyw/pagella:latest\`（与 ${ver} 同一份镜像）

### SHA256
\`\`\`text
$(grep -E "pagella-${ver}-" dist/SHA256SUMS 2>/dev/null || echo "（打包完成后重新运行 --notes 填入）")
\`\`\`
EOF
  } > "$out"
  echo "已生成 Release notes：$out"
}

if [ -n "$NOTES_ONLY" ]; then
  gen_notes "${NOTES_ONLY#v}"
  exit 0
fi

[ -n "$BUMP" ] || { echo "缺少版本参数（major|minor|patch|X.Y.Z；或 --notes <版本> 只生成 Release notes）" >&2; exit 2; }
if [ "$WITH_CI" = "1" ] && [ "$NO_TAG" = "1" ]; then
  echo "--ci 与 --no-tag 不能同时使用" >&2
  exit 2
fi

CUR=$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$ROOT/Cargo.toml")
IFS=. read -r MJ MN PT <<< "$CUR"
case "$BUMP" in
  major) NEW="$((MJ + 1)).0.0" ;;
  minor) NEW="$MJ.$((MN + 1)).0" ;;
  patch) NEW="$MJ.$MN.$((PT + 1))" ;;
  *) NEW="$BUMP" ;;
esac
echo "== 发布 $CUR → $NEW =="

# 1) 工作区必须干净（--no-tag 已打过 tag 的场景除外）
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
if [ "$WITH_CI" = "1" ]; then
  echo "[1/6] --ci：测试、clippy、构建、打包与发布交给 GitHub Actions（release.yml）"
elif [ "$SKIP_TESTS" != "1" ]; then
  echo "[1/6] cargo test / clippy"
  cargo test --workspace
  cargo clippy --workspace --all-targets -- -D warnings
else
  echo "[1/6] 跳过测试与 clippy（--skip-tests）"
fi

# 3) 升版本（Cargo.toml + Cargo.lock 工作区成员），并同步 README.md / dockerhub 页里的当前版本号串
echo "[2/6] 版本号 $CUR → $NEW（同步 README.md / deploy/docker/dockerhub-pagella.md）"
sed -i "0,/^version[[:space:]]*=[[:space:]]*\"$CUR\"/s//version = \"$NEW\"/" Cargo.toml
cargo update --workspace >/dev/null 2>&1 || true
grep -q "^version = \"$NEW\"" Cargo.toml || { echo "Cargo.toml 版本改写失败" >&2; exit 1; }
for f in README.md deploy/docker/dockerhub-pagella.md; do
  if [ -f "$f" ] && grep -q "$CUR" "$f"; then
    sed -i "s/${CUR}/${NEW}/g" "$f"
    echo "  已同步 $f"
  fi
done
if [ -f deploy/native/get-native.sh ] && grep -q '^DEFAULT_VERSION=' deploy/native/get-native.sh; then
  sed -i "s/^DEFAULT_VERSION=.*/DEFAULT_VERSION=\"${NEW}\"/" deploy/native/get-native.sh
  echo "  已同步 deploy/native/get-native.sh（DEFAULT_VERSION=${NEW}）"
fi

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
  echo "已在 CHANGELOG.md 顶部插入 $NEW 占位段，请补全后提交再重跑（或提交后重跑）" >&2
  exit 1
fi
echo "[3/6] CHANGELOG.md 已有 [$NEW] 段落"
if ! grep -qE "^## .*→ *$NEW" UPGRADE.md 2>/dev/null; then
  echo "  提示：UPGRADE.md 未见 ${NEW} 的升级说明段（无数据库迁移也建议补一段）"
fi

# 5) 打 tag
if [ "$NO_TAG" != "1" ] && command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "[4/6] 提交版本变更并打 tag v$NEW"
  git add Cargo.toml Cargo.lock CHANGELOG.md README.md deploy/docker/dockerhub-pagella.md deploy/native/get-native.sh
  git -c user.name="${GIT_AUTHOR_NAME:-Zime}" -c user.email="${GIT_AUTHOR_EMAIL:-zime@example.invalid}" commit -m "release: v$NEW"
  git tag -a "v$NEW" -m "Pagella v$NEW"
else
  echo "[4/6] 跳过 git tag"
fi

if [ "$WITH_CI" = "1" ]; then
  echo "[ci] 推送 main 与 tag v$NEW，交给 GitHub Actions Release workflow…"
  git push origin HEAD "v$NEW"
  echo "== 已推送 v$NEW：release.yml 将自动完成 测试→构建→打包→GitHub Release→镜像（GHCR；配了 Docker Hub secrets 时也推 Docker Hub）=="
  echo "查看进度：gh run list --workflow=release.yml -L 3"
  exit 0
fi

# 6) 构建与打包
echo "[5/6] 构建 Linux x86_64 二进制并打包"
TARGET=x86_64-unknown-linux-gnu
if [ "$(uname -s)" = "Linux" ] && [ "$(uname -m)" = "x86_64" ]; then
  cargo build --release --locked --offline --bin pagella --target "$TARGET" 2>/dev/null \
    || cargo build --release --locked --bin pagella --target "$TARGET"
elif command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  echo "  主机 $(uname -m) 非 x86_64：用 Docker 容器（rust:1-bookworm + Debian bookworm cross sysroot）交叉编译…"
  docker run --rm --network host -v "$ROOT":/src \
    -e CARGO_TARGET_DIR=/src/target -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    -e CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    -e CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    -e AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
    -w /src rust:1-bookworm bash -c '
set -e
apt-get update -qq >/dev/null 2>&1
apt-get install -y -qq --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross >/dev/null 2>&1
rustup target add x86_64-unknown-linux-gnu >/dev/null 2>&1
cargo build --release --locked --bin pagella --target x86_64-unknown-linux-gnu 2>&1 | tail -4
'
else
  echo "非 x86_64 主机且没有可用的 Docker：无法交叉构建 x86_64 产物" >&2
  exit 1
fi
PAGELLA_BIN="$ROOT/target/$TARGET/release/pagella" bash scripts/pack.sh --no-docker
if [ "$WITH_SRC" = "1" ] || [ "$WITH_GH" = "1" ]; then
  PAGELLA_BIN="$ROOT/target/$TARGET/release/pagella" bash scripts/pack.sh --no-docker --source
fi

echo "[6/6] 校验产物并生成 Release notes"
[ -f "dist/pagella-$NEW-linux-x86_64.tar.xz" ] || { echo "未找到 dist/pagella-$NEW-linux-x86_64.tar.xz" >&2; exit 1; }
if [ "$(uname -s)" = "Linux" ] && [ "$(uname -m)" = "x86_64" ]; then
  OUTV="$(target/$TARGET/release/pagella --version 2>&1 || true)"
  case "$OUTV" in
    *"$NEW"*) echo "  --version 断言通过：$OUTV" ;;
    *) echo "  --version 断言失败：期望含 $NEW，实际：$OUTV" >&2; exit 1 ;;
  esac
else
  # 交叉环境无法直接执行 ELF：断言文件名、SHA256SUMS 与 tar 内容
  echo "  当前主机无法直接执行 Linux ELF，改为核对打包产物与校验和"
fi
(cd dist && sha256sum -c SHA256SUMS 2>/dev/null | grep "pagella-$NEW-linux-x86_64.tar.xz" || true)
tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz" >/dev/null && echo "  tar.xz 完整性通过"
grep -q "bin/pagella" <(tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz") && echo "  包内含 bin/pagella"
grep -q "deploy/native/config.example.toml" <(tar -tJf "dist/pagella-$NEW-linux-x86_64.tar.xz") && echo "  包内含示例配置"
echo "  包校验和："
grep "pagella-$NEW-linux-x86_64.tar" dist/SHA256SUMS || true

bash "$ROOT/scripts/release.sh" --notes "$NEW"

if [ "$WITH_DOCKER" = "1" ]; then
  echo "[docker] 构建镜像、断言版本并推送到 Docker Hub（scripts/docker-build.sh）"
  bash scripts/docker-build.sh
fi

if [ "$WITH_GH" = "1" ]; then
  echo "[gh] 创建/更新 GitHub Release v$NEW"
  FILES=(
    "dist/pagella-$NEW-linux-x86_64.tar.xz"
    "dist/pagella-$NEW-linux-x86_64.tar.gz"
    "dist/pagella-$NEW-src.tar.xz"
    "dist/pagella-$NEW-src.tar.gz"
    "dist/SHA256SUMS"
  )
  for f in "${FILES[@]}"; do [ -f "$f" ] || { echo "缺少发布资产 $f（--gh-release 需要源包；请加 --src）" >&2; exit 1; }; done
  if command -v gh >/dev/null 2>&1; then
    if gh release view "v$NEW" >/dev/null 2>&1; then
      gh release upload "v$NEW" "${FILES[@]}" --clobber
      gh release edit "v$NEW" --notes-file "dist/RELEASE_NOTES-v$NEW.md"
    else
      gh release create "v$NEW" --title "v$NEW" --notes-file "dist/RELEASE_NOTES-v$NEW.md" "${FILES[@]}"
    fi
    echo "  已发布 GitHub Release：v$NEW"
  else
    echo "  未找到 gh 命令，跳过 GitHub Release（请手动上传 dist/ 与 RELEASE_NOTES-v$NEW.md）" >&2
  fi
fi

echo "== 完成：v$NEW =="
echo "产物：dist/pagella-$NEW-linux-x86_64.tar.xz（默认）/ .tar.gz（兼容）与 dist/SHA256SUMS；Release notes：dist/RELEASE_NOTES-v$NEW.md"
echo "下一步：git push origin main v$NEW（如已打 tag）；GitHub Release / 镜像见 --gh-release / --docker 或 .github/workflows/release.yml。"
