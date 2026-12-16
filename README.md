# Pagella

单机极致性能的动态博客：**一个二进制 + 一个 SQLite 文件**。功能集合对标 Typecho，面向一台小内存 VPS 上的个人站点。

- 版本：`0.1.6`（schema 2 / theme-api 1 / plugin-api 1）
- 规格书：`pagella-设计方案-v11.md`（本仓库实现依据）
- 许可：MIT

## 特性

- **单二进制**：Rust / Tokio / Axum 0.8，mimalloc 分配器，`[profile.release]` 全量 LTO + strip
- **一个 SQLite 文件**：WAL + FTS5 全文搜索，`pagella backup` 用 `VACUUM INTO` 出一致性快照
- **三级缓存**：Tier 0 发布时静态页落盘（`static/<路径>/index.html` + `.html.br`，**默认开**）→ Tier 1 进程内 moka 字节计权缓存（HTML + br 双份，ETag/304）→ Tier 2 Nginx `brotli_static` / `gzip_static` 直出
- **内容**：Markdown（pulldown-cmark + syntect 高亮 + ammonia 白名单清洗）、草稿/发布/定时/私密、标签/分类、置顶、归档、RSS/Atom、sitemap、robots
- **互动**：评论（审核/回复/反垃圾/嵌套）、评论通知、阅读计数
- **后台**：15 个模块（仪表盘、文章、评论、媒体、分类标签、主题、插件、用户、设置、备份、导入导出、审计、个人、2FA）
- **安全**：Argon2id 口令、会话 Cookie `__Host-sid`（Secure/HttpOnly/SameSite=Lax）、后台 CSRF、2FA（TOTP + 恢复码）、登录限速与锁定、全站 CSP（带 nonce）、HSTS、nosniff、X-Powered-By 可关
- **反代**：Nginx（默认档，HTTP/2 + HTTP/3 + brotli + `limit_req` 三区）或 Caddy（simple 档）

## 快速开始（推荐：一键脚本，Docker）

要求：Debian/Ubuntu x86_64，root，1 核 512MB 起（建议 ≥1.5GB 内存），≥5GB 磁盘，域名 A 记录已指向本机。

```bash
tar xzf pagella-0.1.6-linux-x86_64.tar.gz
cd pagella-0.1.6-linux-x86_64
sudo bash deploy/setup.sh --domain blog.example.com --email you@example.com
```

脚本 8 步：预检 → 装 Docker → 生成 `.env`（0600）→ 取镜像 → 起 `app` 并等待 `health` → 起反代并申请证书 → 安全加固 + cron + 响应头断言 → 打印访问地址与初始管理员密码。退出码：`0` 成功 / `1` 应用未就绪或端口暴露 / `2` 证书或反代失败 / `3` 镜像拉取与构建均失败。

常用参数：`--yes`（全默认非交互）、`--site-name`、`--admin-user`、`--admin-pass`、`--timezone`、`--profile nginx|simple`、`--http-only`（先不申请证书）、`--acme-staging`（先用 Let's Encrypt 测试环境）、`--mirror cn`（国内源）、`--reconfigure`、`-h`。`PAGELLA_TEST=1` 为冒烟模式（不装 Docker、不真申证书）。

> simple 档（Caddy，`--profile simple`）是降级选项：静态页直出由 Caddy `file_server` 承担，**没有** `internal` 守卫、没有 `limit_req` 三区、Tier 0 命中判定不精确。生产默认用 nginx 档。

## 手动 Docker 步骤

```bash
cp deploy/.env.example .env
# 编辑 .env：DOMAIN / PUBLIC_URL / ACME_EMAIL / ADMIN_PASS（≥12 位，勿用常见口令）
chmod 600 .env
docker compose --profile nginx pull app web     # 或 --profile simple pull app caddy；拉不到会回退 build
docker compose up -d app
docker compose exec -T app pagella health
docker compose run --rm certbot                # 需要 certbot profile
# 申请成功后把 .env 里 NGINX_CONF 改为 nginx-https.conf.tmpl
docker compose up -d web
```

镜像由 `Dockerfile`（应用）与 `Dockerfile.web`（Nginx 1.28.0 + ngx_brotli 动态模块）构建；源码包内不含预构建镜像，`docker compose build` 可从本仓库直接构建。`docker-compose.yml` 中 `app` 使用 `network_mode: host`、`mem_limit: 512m`、`init: true`、`stop_grace_period: 15s`、`cap_drop: [ALL]`、`no-new-privileges`。

## 裸机安装（不用 Docker）

```bash
sudo bash install.sh          # 建 pagella 用户、拷到 /opt/pagella、装 systemd unit、放 nginx 示例
sudo -u pagella /opt/pagella/bin/pagella install   # 交互式生成 /etc/pagella/config.toml 并建库建管理员
sudo systemctl enable --now pagella
curl -fsS http://127.0.0.1:8787/healthz
# 把 /etc/nginx/conf.d/pagella.conf 的 upstream/静态路径核对后：
sudo nginx -t && sudo systemctl reload nginx
```

卸载：`sudo bash uninstall.sh`（默认保留 `/var/lib/pagella` 与 `/etc/pagella`；`--purge` 连数据一起删，需 `--yes` 或输入 `yes` 确认）。

> 数据目录 `/var/lib/pagella` 为 `0750 pagella:pagella`（数据库 0640）。Nginx 运行用户（Debian/Ubuntu 为 `www-data`）必须加入 `pagella` 组，否则 `/media/` 与 Tier 0 静态页会 403（静默退化为回源）。`install.sh` 检测到已装 Nginx 时会自动加组；若先装 Pagella 后装 Nginx，手工执行一次：
>
> ```bash
> sudo usermod -aG pagella www-data && sudo systemctl restart nginx
> ```

## 包内容

```
bin/pagella                     单一可执行文件
share/themes/default/            默认主题「纸墨」（critical.css 关键内联 + paper.css / post.css、theme.js / post.js、自托管 woff2 字体、feed/sitemap/robots 模板）
share/admin-assets/              后台样式与脚本（admin.css / admin.js）
share/plugins/{read-count,comment-notify,code-copy}/   3 个内置原生插件
share/weak-passwords.txt         弱口令表（install/user add 校验）
etc/config.example.toml          全字段配置示例（中文注释）
etc/pagella.service             systemd unit（沙箱化）
etc/nginx.conf.example           裸机 Nginx 站点示例（放 /etc/nginx/conf.d/pagella.conf）
deploy/setup.sh                  一键部署脚本
deploy/docker-entrypoint.sh      容器入口（首启自动 install、之后 migrate + serve）
deploy/nginx-main.conf           Nginx 主配置（加载 brotli 模块、三限流区、map）
deploy/nginx.conf.tmpl           HTTP 站点模板（${DOMAIN} 占位）
deploy/nginx-https.conf.tmpl     HTTPS 站点模板（HTTP/2 + HTTP/3、ACME、301）
deploy/Caddyfile                 simple 档配置
deploy/.env.example              环境变量样例
migrations/0001_init.sql         初始建表脚本
scripts/pack.sh                  打包脚本（--source 出源码包）
scripts/e2e.sh                   端到端冒烟（curl 对真实进程）
scripts/bench-seed.sh / bench-run.sh   压测造数与跑分
docs/theme-dev.md                 主题开发与 WordPress/Typecho 主题移植指南
docs/plugin-dev.md                插件开发（进程协议、钩子表）与 WordPress/Typecho 插件移植指南
examples/theme-mini/              最小可用示例主题（可直接打 zip 上传）
examples/plugin-demo/             Python 示例进程插件（filter/action/admin.page + kv）
wit/pagella-plugin.wit          WASM 插件 ABI 接口定义（预留后端，当前未接入）
SHA256SUMS                       包内文件校验
```

## 命令行

```
pagella --version                     # pagella 0.1.6（含 schema / theme-api / plugin-api 版本）
pagella install [--non-interactive ...]   生成配置、建库、建管理员
pagella migrate                      幂等迁移（先备份 pre-migrate-{ver}.db）
pagella serve [--bind ADDR]          启动服务（默认读 /etc/pagella/config.toml）
pagella health                       探活（调用 /healthz）
pagella backup [--out DIR]           VACUUM INTO 一致性备份
pagella user add|passwd|list         管理员维护
pagella theme list|check|activate    主题校验与切换
pagella plugin list|enable|disable   插件启停
pagella cache rebuild               清空进程内缓存并重建全部 Tier 0 静态页
pagella seed [--posts 1000 --comments 50000]   压测数据
```

全局参数：`--config PATH`（或环境变量 `PAGELLA_CONFIG`）；资源目录：`PAGELLA_SHARE_DIR`（默认 `/opt/pagella/share`）。

## Tier 0 静态页与 Nginx 的不可省项

发布/改设置后，应用把每篇公开页面写入 `cache.static_dir`（默认 `/var/lib/pagella/static`），同时写 `.html.br`。Nginx 的 `location ^~ /static/` 必须保持 `internal;`，`location /` 的三条 `if` 守卫顺序不可调整：

1. 带 `__Host-sid` Cookie（`$zime_has_sid`）→ 回源（登录态不读静态页）
2. 带查询串（`$is_args`）→ 回源（`?utm` 等参数由应用处理）
3. `-f $document_root/static$uri/index.html` → 内部重写到静态页

维护/重建期间把 `static/` 改名（如 `static.off.<ts>`）即可整体回源，重建完成后再换回。

## 运维

- **备份**：`docker compose exec -T app pagella backup` 或裸机 `pagella backup`；setup.sh 会装 `/etc/cron.d/pagella-backup`（每日 02:30）与 `/etc/cron.d/pagella-certbot`（每月 1 日续期）
- **升级**：见 `UPGRADE.md`（0.1.x 自动迁移 + 自动备份 + 失败可回滚）
- **日志**：stdout 结构化 JSON（`log.json = true`），`docker compose logs -f app` 或 `journalctl -u pagella -f`
- **健康检查**：`GET /healthz` 返回 `status / db / schema / version / theme / plugins / cache_entries / cache_hit_rate / uptime_sec`
- **压测**：`bash scripts/bench-seed.sh` 造 1000 篇 / 50000 评论，`bash scripts/bench-run.sh` 出 markdown 报告

## 0.1.6 已知偏差与限制（如实声明）

1. **媒体处理未链接 libvips**：`crates/web/src/media.rs` 用纯 Rust `image` crate 完成解码、缩放与 WebP 输出，不产出 AVIF（请求 AVIF 时返回明确错误「AVIF 暂不支持（0.1.6 未链接 libvips/ravif）」）。`Dockerfile` 仍按规格安装 `libvips42`，但当前二进制不依赖它。
2. **WASM 插件不可执行（第三方插件改走进程运行时）**：二进制未链接 wasmtime，`entry = "*.wasm"` 或 `runtime = "wasm"` 的插件仍会被列出但标为「不可执行」，`enable` 会报出原因。第三方插件现在使用**外部进程运行时**：`plugin.toml` 的 `entry` 指向 `.py` / `.js` / `.php` / `.sh` / 可执行文件，每次钩子调用按 JSON 协议启动一次子进程（默认 2000ms 超时、连续失败熔断），无需编译、无沙箱（以服务用户权限运行，仅装可信插件）。`filter.title` / `filter.content` / `filter.excerpt` 属写路径钩子：后台保存、导入、预览时执行并把结果入库；插件启用/停用、设置保存或删除后，后台自动按当前启用插件链重放全部内容（`title_raw` 为 `filter.title` 原始输入，不会二次过滤叠加），无需重新保存已有文章，随后重建静态页。详见 `docs/plugin-dev.md`；主题开发与移植见 `docs/theme-dev.md`。
3. **依赖版本为离线解析结果**：部分 crate 版本与设计稿列举的版本号不同（如 ammonia 4、zip 2、brotli 8），以 `Cargo.lock` 为准。
4. **`NGX_BROTLI_COMMIT` 已联网核实，部署形态已实机验证**：`Dockerfile.web` 固定 `NGINX_VERSION=1.28.0`（源码 tar.gz 的 sha256 已核对）与 ngx_brotli `53e0fb55f250f48fe80c0ddbf6c0f7103cdbaae1`（已联网核实）。在 Windows 11 + WSL2（Ubuntu 24.04）+ Docker 29.1.3 上实机构建并运行：`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、nginx HTTP 与 HTTPS 模板、`deploy/Caddyfile`、`deploy/setup.sh`（nginx 档与 simple 档，含 `--http-only` 与幂等重跑）、裸机 `install.sh` + systemd unit + `etc/nginx.conf.example`。**未验证**：真实 Let's Encrypt 签发（测试用自签证书、本地 registry 模拟 ghcr）、HTTP/3 端到端（客户端无 h3 支持，仅确认 `listen 443 quic` 与 `Alt-Svc` 生效）。
5. **`panic = "abort"`**：发布档 panic 即退出，由 systemd / compose `restart` 拉起；调试档仍为 unwind。
6. **不提供 S3/对象存储、多用户博客、主题市场**：单机单站定位，见设计稿非目标章节。

## 开发与测试

```bash
cargo test --workspace                 # 单测 + crates/web/tests/router_smoke.rs
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/e2e.sh                    # 端到端（本机起真实进程 + curl）
bash scripts/pack.sh --source          # 产出 dist/pagella-0.1.6-src.tar.gz 与 SHA256SUMS
```

## 许可

MIT，见 `LICENSE`。
