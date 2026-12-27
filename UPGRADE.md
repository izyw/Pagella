# 升级指南（UPGRADE）

Pagella 的版本号遵循语义化版本：`MAJOR.MINOR.PATCH`。数据库结构版本记在 `schema`（SQLite `user_version` 与 `options.db_schema` 镜像），代码声明自己支持的 schema。

| 升级类型 | 示例 | 数据库迁移 | 操作 |
| --- | --- | --- | --- |
| PATCH | 0.6.1 → 0.6.2 | 通常无结构变化，启动时自动校验 | 替换二进制重启 |
| MINOR | 0.6.x → 0.7.0 | 自动执行 `migrations/` 中新增脚本 | 先自动备份，再重启 |
| MAJOR | 0.x → 1.0 | 可能有不兼容变更 | 阅读本文件对应章节，按手工步骤执行 |

## 通用原则

1. **先备份再升级**：
   - 容器：`docker compose exec -T app pagella backup`
   - 裸机：`pagella backup`
   - 备份文件为 `VACUUM INTO` 生成的独立 SQLite 文件，可直接作为回滚数据。
2. **迁移前自动留副本**：`pagella migrate` 在已有数据库上执行迁移前，会用 `VACUUM INTO` 在 `var/backups/` 生成一致性副本 `pre-migrate-<当前 schema>-<时间戳>.db` 并校验完整后再执行迁移。`pagella serve` 与 `pagella migrate` 共用同一把迁移互斥（`var/.migrate.lock`），避免双实例并发迁移。
3. **迁移幂等**：重复执行 `migrate` 不会重复建表或改表。
4. **降级拒启**：当数据库的 `db_schema` 高于当前二进制支持的 schema 时，`serve` 与 `migrate` 都会拒绝启动并提示：
   `数据库由更新版本创建（db_schema=N > 代码支持 M），拒绝启动；请使用更新版本的 pagella`。
   此时要么换回新版二进制，要么从升级前的备份恢复数据库。
5. **配置向后兼容**：`config.toml` 新增字段带默认值；未知字段只警告不报错。少量必须的新字段（例如 `security.secret_key`）在缺失时拒绝启动，`pagella install` 会补齐。

## PATCH 升级（例如 0.6.1 → 0.6.2）

1. 备份：`pagella backup`（容器内同）。
2. 替换二进制 / 拉取新镜像：
   - 容器：把 `docker-compose.yml` 里的镜像标签改为新版本（或 `.env` 的 `PAGELLA_IMAGE`），`docker compose pull app && docker compose up -d app`（单容器内含 Pagella + Nginx）。
   - 裸机：解包新包，`sudo bash deploy/native/install.sh`（替换 `/opt/pagella/bin/pagella`；保留 `/opt/pagella` 下的 `config/`、`resources/`、`var/`），`sudo systemctl restart pagella`。
3. 验证：`curl -fsS http://127.0.0.1:8787/healthz`，确认 `version` 为新版本、`status=ok`。
4. 回滚：换回旧二进制重启；若数据结构有变化，用升级前备份覆盖 `blog.db`（先停服务）。

## 0.9.27 → 0.9.28：图片压缩四档、两步验证二维码与 Paper 2 响应式封面（无数据库迁移，schema 保持 11）

本节对应 0.9.28（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容；内含 Paper 2 2.4.3；不改 `config.toml` 结构，旧配置可直接用）。

- **图片压缩档位（新增站点选项 `media_image_mode`）**：后台「设置 → 媒体与图片」由原来的「微损压缩开关」改为四档下拉——`original`（原图，不派生、不上传档位、正文不改写）、`lossless`（无损 WebP：封面派生 + 正文 PNG 无损；JPEG/WebP 正文保留原图）、`q90`（有损 WebP q90）、`q80`（有损 WebP q80，即原微损压缩），页面直接列出各档压缩比参考与画质效果。新站点默认 `lossless`（等价旧开关默认关）；旧 `media_micro_lossy` 选项保留兼容：原本开启（`1`）的站点升级后自动继续为 Q80，关闭（`0`）为 `lossless`；`/api/v1/options` 仍接受旧键并双向同步，也可直接读写上述新键。切换档位会自动重建静态页，但不会清 Cloudflare 缓存或旧派生文件（旧派生文件可留作切回时命中）。
- **Paper 2 2.4.3 封面响应式选图**：卡片封面 `srcset` 为 320/480/640/720w、文章页封面 480/640/768/960w，`sizes` 按容器断点计算（桌面卡片最低 640w 保持清晰、移动端保留小档省流量）；`preload` 的 `imagesrcset`/`imagesizes` 与 `<img>` 对齐；`original` 档或 SVG 封面（`image()` 返回 `derived:false`）不输出 `srcset/sizes`，只预加载单个原图 URL。
- **后台两步验证绑定页**：待绑定状态直接显示纯内联 SVG 二维码（`otpauth://`），用验证器 App 扫码即可；原手动输入密钥与 otpauth 链接保留；同时修复 otpauth 长串撑出横向滚动条。
- **裸机 Nginx 片段与 TLS/QUIC 细节**：`deploy/native/install.sh` 生成的模板改为 include 版本自适应片段（`listen 443 ssl; http2 on;` 兼容 Nginx 1.25.1+、Brotli、HTTP/3、`quic_gso`、OpenSSL 后量子混合组 `X25519MLKEM768` 可用时启用）；无数据库或配置字段变更。用旧安装脚本装好的机器升级 0.9.28 可按常规替换二进制即可（无需重跑 `install.sh`；如需这些新片段，再执行 `sudo bash deploy/native/install.sh --domain <域名> --reconfigure` 并按原流程补回自定义 CF AOP 配置）。
- **升级步骤**：① 备份：`pagella backup`（容器内 `docker compose exec -T app pagella backup`）；② 裸机：下载 0.9.28 包后替换 `/opt/pagella/bin/pagella` 并 `systemctl restart pagella`（或重跑 `get-native.sh` / `install.sh`），建议同时把仓库 `themes/paper2`、`themes/default` 同步到 `/opt/pagella/resources/themes/` 后 `pagella theme check paper2`；Docker：把 `.env` 的 `PAGELLA_IMAGE` 改为 `izyw/pagella:0.9.28` 后 `docker compose pull app && docker compose up -d app`；③ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.28`、`schema` 仍为 `11`；④ 执行 `pagella cache rebuild` 重建静态页；⑤ 若站点在 Cloudflare 后，清一次缓存让访客拿到新 HTML 与新主题资源；⑥ 打开后台「设置 → 媒体与图片」确认四档下拉与说明正常，原 Q80 站点应选中「有损 Q80」；打开两步验证绑定页确认二维码显示。
- **回退**：裸机换回 0.9.27 二进制并重启（数据库 schema 未变，可直接回退）；Docker 把 `PAGELLA_IMAGE` 改回 `izyw/pagella:0.9.27` 后 `docker compose up -d app`。回退后旧版只识别 `media_micro_lossy`：0.9.28 保存 Q90/Q80 时已同步旧键为 `1`（旧版按 Q80 处理）、原图/无损同步为 `0`（旧版按无损处理），无需改数据。

## 0.9.26 → 0.9.27：裸机安装自动启用 Brotli 与 HTTP/3（无数据库迁移，schema 保持 11）

本节对应 0.9.27（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容；仅安装脚本、Nginx 模板与文档变化，Rust 程序行为不变）。

- **自动 Brotli**：`deploy/native/install.sh` 在 Debian / Ubuntu 源提供 `libnginx-mod-http-brotli-filter` / `libnginx-mod-http-brotli-static` 时自动安装并生成 `/etc/nginx/snippets/pagella-brotli.conf`（`brotli on; brotli_static on; brotli_comp_level 4;`）；源里没有或安装失败则回退 gzip。
- **自动 HTTP/3**：`install.sh` 检测 `nginx -V` 是否带 `--with-http_v3_module`；带则生成 `/etc/nginx/snippets/pagella-http3-listen.conf`（`listen 443 quic reuseport;`）与 `pagella-http3-alt-svc.conf`（`Alt-Svc: h3=":443"; ma=2592000`），由原生 Nginx 模板 include；不带则写入注释占位，不启用 QUIC。ufw 激活时额外放行 `443/udp`。
- **防火墙 / 云安全组**：使用 nftables 或云安全组时请自行放行 UDP 443，公网才能直连源站用 HTTP/3；站点经 Cloudflare 代理时浏览器 HTTP/3 由 Cloudflare 边缘提供，不影响访问。
- 升级步骤：裸机运行 `sudo bash deploy/native/install.sh --domain heguluan.com --reconfigure`（或重跑 `get-native.sh`）生成新模板与 snippets；注意安装会重写 `conf.d/pagella.conf`，自定义的 Cloudflare AOP 等配置需按原流程重新加回（heguluan.com 使用 `/usr/local/sbin/pagella-nginx-reapply.sh`）。Docker 部署改 `PAGELLA_IMAGE=izyw/pagella:0.9.27` 后 `docker compose pull app && docker compose up -d app`。
- 回退：裸机换回 0.9.26 二进制并重启 `pagella`（`snippets` 可保留）；Docker 改回 0.9.26 镜像。

## 0.9.25 → 0.9.26：裸机安装脚本修复与 Debian 13 支持（无数据库迁移，schema 保持 11）

本节对应 0.9.26（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容；主题与后台改动见 CHANGELOG）。

- **裸机安装修复**：`deploy/native/install.sh` 在发布包内把 `SRC_DIR` 误算成 `deploy/native/`（少回退两级）导致预检报缺 `bin/pagella`，现按包根定位并自动读取真实版本号；`deploy/native/pagella.service` 的 `ReadWritePaths` 由 `/opt/pagella/usr` 改为实际目录 `/opt/pagella/resources`，解决 systemd `226/NAMESPACE` 启动失败；`deploy/nginx/nginx.conf.example` 同步清掉旧 `/opt/pagella/usr` 示例路径。
- **Debian 13**：加入裸机安装预检白名单（与 Ubuntu 24.04 / Debian 12 同级支持）；`get-native.sh` 默认兜底版本随发布同步为 `0.9.26`。
- 升级步骤（裸机）：备份 `sudo runuser -u pagella -- /opt/pagella/bin/pagella --config /opt/pagella/config/config.toml backup`；下载 0.9.26 发布包后执行 `sudo bash deploy/native/install.sh --domain heguluan.com --reconfigure`（或重跑 `get-native.sh`），保留 `/opt/pagella/{config,resources,var}`；确认 `systemctl is-active pagella`、`curl -fsS http://127.0.0.1:8787/healthz` 的 `version=0.9.26`、`schema=11`。Docker 部署：改 `PAGELLA_IMAGE=izyw/pagella:0.9.26` 后 `docker compose pull app && docker compose up -d app`。
- 回退：裸机换回旧二进制并重启 `pagella`；Docker 改回 0.9.25 镜像标签。

## 0.9.24 → 0.9.25：后台媒体库列表视图与批量管理、PJAX `.html` 固定链接修复（无数据库迁移，schema 保持 11）

本节对应 0.9.25（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容；内含 Paper 2 2.4.1 / 纸墨 1.3.1）。

- **后台媒体库列表视图**：`/admin/media` 支持卡片 / 列表切换（默认卡片，`?view=list` 列表）；列表每行显示缩略图、类型 / 尺寸 / 大小、完整路径、复制 URL / Markdown、删除及可展开的元数据编辑表单；非图片媒体采用类型占位。上传、保存元数据、删除与批量操作的重定向保留 `view` / `page`。
- **后台媒体库批量管理**：工具栏「批量操作」进入 `?batch=1`，卡片与列表均可多选、全选本页、取消选择并显示计数；`clear_meta` 清空标题 / 替代文本 / 说明，`delete` 删除媒体记录、原图与全部派生尺寸并清空内容封面引用（触发 `action.media.deleted`）。单次上限 200 项，CSRF 校验，作者仅能操作自己上传的媒体，记录 `media.batch` 审计；删除后页码自动夹回有效页。
- **PJAX 固定链接**：Paper 2 2.4.1 / 纸墨 1.3.1 的 `pjaxUsable()` 放行 `.html` / `.htm`，修复默认 `.html` 固定链接下文章与页面不预取、点击整页刷新；静态文件仍走整页导航。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② 部署前把仓库 `themes/paper2`、`themes/default` 全量同步到主题卷（`chown -R 1000:1000`）；③ `.env` 的 `PAGELLA_IMAGE` 改为 `izyw/pagella:0.9.25` 后 `docker compose pull app && docker compose up -d app`；④ 验证 `/healthz` 的 `version` 为 `0.9.25`、`schema` 仍为 `11`；⑤ 执行 `pagella cache rebuild` 重建静态页；⑥ 验 `/admin/media` 默认卡片与 `?view=list` 列表、`?batch=1` 批量条，以及 `.html` 文章点击是否走 PJAX（无整页刷新）。
- 回退：`.env` 改回 `izyw/pagella:0.9.24` 后 `docker compose up -d app`。

## 0.9.23 → 0.9.24：微损压缩编码模式纳入派生图签名与缓存键（无数据库迁移，schema 保持 11）

本节对应 0.9.24（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容）。

- **派生 URL 新增 `ml`（编码模式）参数**：`/media/derived/<rel>?...&fm=webp&q=80&ml=1&s=<sig>`；`ml=1` 微损有损 WebP、`ml=0` 无损 VP8L（非 WebP 恒 0）。签名原料改为 `derived|rel|w|h|mode|anchor|fm|q|ml=<0|1>`，`render_derived` 按已验签 URL 的 `ml` 编码（不再读站点开关）。开启/关闭「微损压缩」时无损与有损派生签名、缓存文件互不相同，切换开关不再串用旧缓存（修复关闭期间的封面无损缓存被重新开启后命中导致一直不压缩）。
- **旧签名派生 URL 一律 403**（缺少 `ml`、按旧原料签名）。升级后必须执行 `pagella cache rebuild` 重建静态页，让页面改用新签名派生 URL；同时清 Cloudflare 缓存（旧 HTML / 旧派生图可能仍在边缘缓存）。旧 `var/derived/*.webp` 与新签名不再匹配，可按需清理（首次访问按需重新生成）。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② 部署前把仓库 `themes/paper2`、`themes/default` 全量同步到主题卷（`chown -R 1000:1000`）；③ `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.24` 后 `docker compose pull app && docker compose up -d app`；④ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.24`、`schema` 仍为 `11`；⑤ `docker compose exec -T app pagella cache rebuild` 重建静态页；⑥ 清 Cloudflare 缓存并验首页 / 文章页封面与正文图返回 200、派生 URL 带 `ml=1`（开启微损时）。
- 回退：`.env` 改回 `izyw/pagella:0.9.23` 后 `docker compose up -d app`（旧版会回到无 `ml` 的旧签名 URL 与旧派生缓存；`cache rebuild` 重建静态页后可恢复）。

## 0.9.22 → 0.9.23：微损压缩开关、派生缓存修复、SVG 上传与 Paper 2 设置扩展（无数据库迁移，schema 保持 11）

本节对应 0.9.23（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 兼容，新增站点选项 `media_micro_lossy`）。

- **微损压缩（可选，默认关）**：站点设置新增「设置 → 媒体与图片 → 微损压缩（WebP q80）」（option `media_micro_lossy`，默认 **关**；`/api/v1/options` PUT 白名单）。开启后 `fm=webp` 派生图改走有损 q80（URL 的 `q` 生效）、正文 / Feed 站内图片自动改写为 q80 派生 URL（原尺寸 fit）、上传尺寸档位用 `media.webp_quality`（默认 75 → 80）有损编码；关闭时全部保持旧的无损行为。
- **派生图缓存落盘修复**：`render_derived` 改为直接 `atomic_write(cache_path, …)`（此前只写 `.tmp-*` 临时文件、正式缓存永不落盘）；升级后可清 `var/derived/*.tmp-*` 垃圾。
- **SVG 上传**：媒体库支持 `image/svg+xml`（静态安全校验 + `/media/*.svg` 沙箱 CSP），原文件存储、不重编码、不生成位图档位。
- **Paper 2 2.4.0**：顶栏 / 侧栏 / 页脚更多可选项与自定义链接（`nav_custom_links` 等），页面壳断点改用视口媒体查询修复双栏 / 吸顶。
- **Nginx 模板**：四份模板补齐 `location ^~ /media/derived/` 反代到应用。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② 部署前把仓库 `themes/paper2`、`themes/default` 全量同步到主题卷（`chown -R 1000:1000`）；③ `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.23` 后 `docker compose pull app && docker compose up -d app`；④ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.23`、`schema` 仍为 `11`；⑤ `docker compose exec -T app pagella cache rebuild` 重建静态页，确认首页 / 文章页 / 搜索 / 标签页 200。
- 回退：`.env` 改回 `izyw/pagella:0.9.22` 后 `docker compose up -d app`。

## 0.9.21 → 0.9.22：后台管理界面全面打磨与主题健壮性（无数据库迁移，schema 保持 11）

本节对应 0.9.22（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 无破坏性变更）。

- **后台管理界面**：逐页统一控件高度、表格列宽与操作列、段落/标签折行与标题层级；编辑页去掉双分割线并缩短页头标题，顶栏「＋ 新建」仅在文章 / 页面列表显示且区分文章与页面；修订历史表格合并列，用户表当前账号删除按钮为禁用态，个人资料分节重排为 01–05 并调整密码表单布局，登录页底部入口分层，仪表盘与工具栏对齐修正。
- **主题同步（Paper 2 2.3.1 / 纸墨 1.3.0）**：Paper 2 归档页去掉每条缩略图，改为「日期 + 标题」紧凑列表；PJAX 增加 8 秒超时回退、顶部加载条、连点后点优先、saveData/2G 跳过自动预取；Paper 2 页脚署名带程序版本号，侧栏作者头像改为圆角方形。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② 部署前把仓库 `themes/paper2`、`themes/default` 全量同步到主题卷（`chown -R 1000:1000`），避免旧热改文件被 `keep_user` 保留；③ `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.22` 后 `docker compose pull app && docker compose up -d app`；④ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.22`、`schema` 仍为 `11`；⑤ `docker compose exec -T app pagella cache rebuild` 重建静态页，确认首页 / 文章页 / 归档页 / 搜索 / 标签页 200。
- 回退：`.env` 改回 `izyw/pagella:0.9.21` 后 `docker compose up -d app`；若已重建静态页，回退后再执行一次 `pagella cache rebuild`。

## 0.9.20 → 0.9.21：超大文件纯移动拆分（无数据库迁移，schema 保持 11）

本节对应 0.9.21（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 均无破坏性变更；运行时行为与 0.9.20 完全一致）。

- 本版仅拆分 5 个千行以上单文件为职责子模块（`public.rs`、`plugin/src/lib.rs`、`content_write.rs`、`plugin/src/process.rs`、`render/src/ext.rs`），纯移动无逻辑改动；删除 1 个零调用死函数（`public::is_post`）。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.21` 后 `docker compose pull app && docker compose up -d app`；③ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.21`、`schema` 仍为 `11`；④ `docker compose exec -T app pagella cache rebuild` 重建静态页，并确认首页 / 文章页 / 搜索 / 标签页 200。
- 回退：`.env` 改回 `izyw/pagella:0.9.20` 后 `docker compose up -d app`。

## 0.9.19 → 0.9.20：Paper 2 侧栏两段式吸顶与双套排序、正文图宽高修复（无数据库迁移，schema 保持 11）

本节对应 0.9.20（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 均无破坏性变更）。

- **行为变化（Paper 2）**：侧边栏改为两段式——作者卡随滚动离开、其余模块吸顶停住（`top: 72px`）；模块顺序拆为首页（`home_sidebar_blocks`）与文章页（`post_sidebar_blocks`）两套独立设置，旧的合并设置 `sidebar_blocks` 仍兼容读取（新键为空时回退）；正文表格改为满宽固定布局，超宽横滚由外层容器负责；目录当前项竖条与 `aria-current` 同步切换。
- **正文图宽高**：渲染层改为显式传媒体尺寸（不再依赖线程本地），新发布/重渲的站内图会带 `width`/`height`；存量文章在下次保存或全站重建时补上。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.20` 后 `docker compose pull app && docker compose up -d app`；③ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.20`、`schema` 仍为 `11`；④ `docker compose exec -T app pagella cache rebuild` 重建静态页，并确认首页 / 文章页 / 搜索 / 标签页 200。
- 回退：`.env` 改回 `izyw/pagella:0.9.19` 后 `docker compose up -d app`（主题设置新键 `home_sidebar_blocks` / `post_sidebar_blocks` 对旧版无影响，旧版仍按 `sidebar_blocks` 渲染）。

## 0.9.18 → 0.9.19：后台批量操作与列表每页条数、主题预取节流、代码结构整理（无数据库迁移，schema 保持 11）

本节对应 0.9.19（**无数据库迁移**：schema 仍为 **11**；公开 API / 主题接口 1 / 插件接口 1 均无破坏性变更）。启动日志若出现例行「✓ 迁移完成：schema 11」与迁移前留底，是幂等校验，并非发生了结构迁移。

- **后台新功能**：文章 / 页面 / 自定义类型列表加复选框与批量操作（发布 / 改为草稿 / 隐藏 / 待审 / 定时 / 置顶 / 取消置顶 / 删除；页面仅支持发布 / 草稿 / 隐藏）；评论列表加批量通过 / 待审 / 垃圾 / 删除；两处列表工具栏加「每页显示 X 条」下拉（文章类 10/20/50/100，评论 10/30/50/100）。单次批量上限 200 项，作者角色只能操作自己的内容。
- **主题**：Paper 2 2.2.0 / 纸墨 1.2.0——PJAX 自动预取节流（只预取视口内正文链接、预算 6、`requestIdleCallback` 启动）+ CSS 二次压缩。若曾在线上卷热改主题，升级前先把本仓 `themes/paper2`、`themes/default` 全量同步到卷（属主 `1000:1000`），避免启动时内嵌副本与热改文件哈希不一致而保留旧文件。
- **代码结构**：纯移动拆分超大源文件（`repo.rs`、`admin/content.rs`、`admin/mod.rs`、`render_public.rs`、`web/lib.rs`、`api.rs`、`api_admin.rs`、`import.rs`、`theme/lib.rs`、`cli/main.rs`）与 `content_write()` / `build_runtime()` 两个大函数；行为不变。
- 升级步骤：① 备份 `docker compose exec -T app pagella backup`；② `.env` 改 `PAGELLA_IMAGE=izyw/pagella:0.9.19` 后 `docker compose pull app && docker compose up -d app`；③ 验证 `curl -fsS http://127.0.0.1:8787/healthz` 的 `version` 为 `0.9.19`、`schema` 仍为 `11`；④ `docker compose exec -T app pagella cache rebuild` 重建静态页，并确认首页 / 文章页 / 搜索 / 标签页 200。

## 0.9.17 → 0.9.18：工程化与主题生态收尾（数据库迁移 schema 10 → 11：新增 search_stats 表）

本节对应 0.9.18（schema **10 → 11**）。启动时自动迁移：新增 `search_stats` 表（搜索热词统计）与索引；迁移前照常自动留底 `var/backups/pre-migrate-10-*.db`。升级后请**重建一次静态页**（`pagella cache rebuild`）。

- **数据库（schema 11）**：新增 `search_stats(query PRIMARY KEY, hits, last_at)` 及索引；搜索页在服务端渲染时累计词频（空词 / 超过 64 字符忽略；缓存命中与静态页不重复计）；后台**仪表盘新增「搜索热词 Top 10」**区块。如需回滚到 0.9.17，请先恢复迁移前留底的 `pre-migrate-10-*.db`（旧版程序拒绝打开 schema 11 的库）。
- **设置 API 语义变更**：`PUT/PATCH/POST /api/v1/themes/{slug}/settings` 改为 **PATCH 语义**——只更新请求体里出现的键，未出现的键保持原值（旧版会把缺省键清空/置 0）。如果你的脚本依赖旧版「整表覆盖」，请在请求体里显式提交所有要设的键（或传 `null` 清空）；响应新增 `updated` 与 `ignored`。后台表单保存不受影响。
- **新功能**：`pagella backup --keep N`（备份轮转；一键脚本定时任务改 `backup --keep 14`，后台「立即备份」保留最近 14 份）；`pagella install --site-description` 与一键脚本询问站点描述（Docker 用 `PAGELLA_INIT_SITE_DESCRIPTION`）；后台「设置」新增「副标题（tagline）」字段（`site_tagline`），站点描述为空时两内置主题的 meta/og 描述与 RSS 频道描述回退到它；`[cache] page_max_age_secs` 可配页面 `Cache-Control` max-age（默认 60，`0` = `no-cache`）；后台静态资源改为压缩产物。
- **工程化**：新增 GitHub Actions CI（clippy `-D warnings` + 单测 + release 构建 + e2e）与 Release 工作流；`scripts/release.sh` 增强（版本号一处同步 README / 文档、非 x86_64 自动 Docker 交叉、`--notes` / `--gh-release`）；全部 clippy 警告清零；新增 `README.en.md`、`CONTRIBUTING.md`、`SECURITY.md`、`docs/ARCHITECTURE.md`；`docs/plugin-dev.md` 补「安全模型与权限边界」。
- 验收：`curl -fsS http://127.0.0.1:8787/healthz` 里 `schema` 为 `11`、`version` 为 `0.9.18`；`pagella theme check paper2` / `theme check default` 通过；首页 / 搜索 / 标签 / 归档 200。

## 0.9.16 → 0.9.17：主题开发生态完善（子主题资源继承 / 设置合并 / theme new 与 slug 校验，无数据库迁移）

本节对应 0.9.17（schema 仍为 **10**）。**无数据库迁移**；替换二进制或拉取新镜像并重启后，请**重建一次静态页**（`pagella cache rebuild`）。

- **子主题**：资源请求自动沿父主题目录链查找，不必再复制父主题的 CSS / JS / 字体 / 图标；`[[settings]]` 沿目录链合并，子主题激活后后台「主题设置」按合并后的完整列表展示与保存（设置值存在子主题自己的 `theme.<slug>.<key>` 命名空间，父主题下已保存的覆盖值不会自动带入）。升级后可删掉之前为绕过 404 而复制进子主题的父主题资源文件。
- **自己写的独立主题**：`theme.toml` 顶层 `slug` 必须与主题目录名一致（`theme check` / `theme activate` 会报错提示改法）；之前用 `pagella theme new` 建的主题请检查清单首行 `slug` 是否仍是 `default`，改成目录名即可（`theme list` 现在按目录名显示，`theme new` 也已修好）。
- **`/tags/` 页**：需要主题提供可选模板 `tags.html`（内置两主题已带；`docs/theme-dev.md` 已补齐其触发条件与上下文说明）。
- 验收：`pagella theme check paper2` / `pagella theme check default` 通过；公网首页 / 搜索 / 标签 / 归档 200。

## 0.9.15 → 0.9.16：两内置主题 PJAX 预取换页 + Paper 2 2.1.0 / 纸墨 1.1.0（无数据库迁移）

本节对应 0.9.16（schema 仍为 **10**）。**无数据库迁移**；替换二进制或拉取新镜像并重启后，请**重建一次静态页**（`pagella cache rebuild`）。

- **两内置主题改为 PJAX 客户端路由**：点击站内链接局部换页（后台 / 评论 / 搜索 / Feed 与带查询参数链接仍整页），原 Speculation Rules 已移除；Paper 2 侧栏在桌面端粘在页面顶部，无封面文章自动生成首字预览图。
- **后台**：主题设置新增「勾选 + 拖拽排序」类型（`type = "order"`）；启用 Paper 2 时后台侧栏不再显示「导航与小工具」（顶部导航 / 侧边栏区块 / 页脚都在「外观 → 主题 → Paper 2 设置」里配），切回纸墨主题后该入口自动恢复。
- **如果你手动改过 `resources/themes/paper2/` 或 `resources/themes/default/`**：本版内置主题文件已更新，建议用新版覆盖后再执行 `pagella theme check paper2` / `pagella theme check default` 校验。
- 验收：首页与文章页点击站内链接无整页刷新（瞬时换页）、后退 / 前进正常；后台主题设置里可见 Paper 2 的三组排序列表。

## 0.9.14 → 0.9.15：Paper 2 全新主题 + HTML 压缩 + RUM（数据库迁移 schema 9 → 10）

本节对应 0.9.15（schema **9 → 10**）。**有数据库迁移**：启动时自动新建 `rum_samples` 表（只增不改、幂等）；建议升级前先 `pagella backup`。

- **Paper 2 主题完全重做**：新模板、CSS、JS（现代双栏文章流；含 `/tags/` 标签云总览页、归档时间线、三态外观菜单、目录滚动高亮与移动端抽屉）。主题文件随镜像内置更新；**如果你曾把旧 Paper 2 拷到 `resources/themes/paper2/`**，请用新版覆盖，否则资源目录里的旧文件会盖住内置新版（主题设置键已换新，旧键忽略；可用 `pagella theme check paper2` 校验）。
- **HTML 压缩**：渲染出口保守压缩（`pre`/`code`/`script` 等原样保留），首页约省 30% 字节。
- **RUM**：`POST /_rum` + `GET /api/v1/rum/summary?days=7`（管理员）；主题设置 `rum_enabled` 默认开，不想采集可在主题设置关闭。
- **修复**：`chunk_story` 重复调用叠加 `</div>` 导致文章页 DOM 错位的问题（幂等化 + 回归测试）。
- **操作**：替换二进制/拉新镜像并重启 → 确认启动日志 schema 迁移成功 → `pagella cache rebuild` 重建静态页 → 浏览器刷新应看到全新 Paper 2 样式（静态资源 URL 带新 hash）。

## 0.9.13 → 0.9.14：页脚署名固定（无数据库迁移）

本节对应 0.9.14（schema 仍为 **9**）。**无数据库迁移**，替换二进制或拉取新镜像并重启即可；建议重启后重建一次静态页。

- **操作**：替换二进制或拉取新镜像并重启；`pagella --version` 显示 `0.9.14`，再重建静态页。页脚只读显示「由 Pagella 0.9.14 驱动」。
- **改了什么**：删除两个内置主题的 `footer_text` 设置；页脚署名改为程序固定输出并带当前版本号，不可通过后台设置删除或改写。旧的 `theme.*.footer_text` 配置值被忽略（可留存，不影响运行）。
- **自定义主题注意**：若子主题基于旧 `partials/footer.html` 且读取 `settings('footer_text')`，升级后该段会取空——请改用固定署名模板或直接删除该条件块。

## 0.9.12 → 0.9.13：导航预取 + Paper 2 骨架皮肤 + 脚本策略（无数据库迁移）

本节对应 0.9.13（schema 仍为 **9**，主题接口 1 / 插件接口 1 不变）。**无数据库迁移**文件，替换二进制或拉取新镜像并重启即可；内置主题模板有变化，建议重启后重建一次静态页（`pagella cache rebuild` 或后台工具页）。

- **操作**：替换二进制或拉取新镜像并重启；`pagella --version` 显示 `0.9.13`、schema 仍为 `9`，再重建静态页。想启用 Paper 2：在后台「外观/主题」切换到 `paper2`（Paper 2）。
- **改了什么**：内置主题新增空闲预取规则（与悬停预渲染并存）；内置脚本（theme.js / post.js / code-copy）改 `async` 异步执行，第三方插件脚本仍 `defer`；新增骨架皮肤 Paper 2（单/双栏可切换、强调色/版心/字号等可自定义）。
- **自定义皮肤注意**：预取规则在 Paper 2 与默认主题的 `partials/head.html` 里各一份，子主题继承时请保留；脚本 async/defer 的判定标准写在主题与插件开发文档里，第三方脚本默认保留 `defer`。

## 0.9.11 → 0.9.12：首屏体验优化第二轮（无数据库迁移 / `RENDERER_VERSION` 0.1.5 → 0.1.6）

本节对应 0.9.12（schema 仍为 **9**，主题接口 1 / 插件接口 1 不变）。**无数据库迁移**文件，替换二进制或拉取新镜像并重启即可；首次启动会按新 `RENDERER_VERSION` 重建静态页（长文分块、CSS 去重、空白压缩）。

- **操作**：替换二进制或拉取新镜像并重启；`pagella --version` 显示 `0.9.12`、schema 仍为 `9`，重建后抽查一篇长文确认正文出现 `story` 分块、图片带宽高。
- **改了什么**：删掉 `paper.css` 的预加载重复引用（只留阻塞引用）；正文按 `h2` 分块并启用 `content-visibility`；正文图片加骨架灰底与解码后淡入；Tier 0 静态页合并标签间空白（代码块与脚本内容不变）。
- **自定义主题注意**：分块与骨架是默认主题（`default`）与渲染层的具体实现，其他主题不受影响；若自有主题想启用，给正文容器加同样的 `.story` 样式即可，渲染输出的 `<div class="story">` 已在清洗白名单内。

## 0.9.10 → 0.9.11：修复静态资源 404 + 首屏体验优化（无数据库迁移 / `RENDERER_VERSION` 0.1.4 → 0.1.5）

本节对应 0.9.11（schema 仍为 **9**，主题接口 1 / 插件接口 1 不变）。**无数据库迁移**文件，替换二进制或拉取新镜像并重启即可。

- **操作**：替换二进制或拉取新镜像并重启；`pagella --version` 显示 `0.9.11`、schema 仍为 `9`。首次启动会按新 `RENDERER_VERSION` 重新生成静态页（图片补宽高、CSS 改阻塞），主题文件本身无变化。
- **改了什么**：Nginx 四份模板的主题/插件静态 `alias` 由 `/opt/pagella/usr/...` 改到 `/opt/pagella/resources/...`（0.9.10 目录改名时的遗漏修复）；主题 `paper.css`/`post.css` 与插件 `code-copy.css` 由异步（`media="print" onload`）改为阻塞加载；Markdown 图片在渲染时按媒体库尺寸自动补 `width`/`height` 预留宽高比。
- **手工排查（若仍有个别主题样式缺失）**：确认内层 Nginx 已用新模板渲染（`grep -n "alias.*resources" /etc/nginx/conf.d/default.conf`），自定义主题的静态目录须在 `resources/themes/<slug>/` 下。

## 0.9.9 → 0.9.10：目录结构调整（无数据库迁移；运行目录 `usr/` 改名 `resources/`，仓库布局重组）

本节对应 0.9.10（schema 仍为 **9**，主题接口 1 / 插件接口 1 不变）。**无数据库迁移**，替换二进制或拉取新镜像并重启即可。本版是开发期的一次彻底目录调整（尚无真实部署用户），与内容无关的变化为：

- **运行目录改名**：安装根下的 `usr/` 改名为 `resources/`，内部分层不变（`resources/themes/` 全部主题母文件夹、`resources/plugins/` 全部插件母文件夹，默认主题 `default` 仍在 `resources/themes/default/`）。**旧版 `usr/` 目录会在首次启动时自动搬进 `resources/`**（同名文件保留新版已释放的版本，空旧目录自动删除），无需手工操作；数据库中保存的主题 slug `default` 不变。Docker 部署时数据卷同步改名 `pagella_resources`（原 `pagella_usr` 卷内容需拷贝或挂旧卷一次性迁移，见下方手工迁移）。
- **仓库/发布包布局**：根目录只留 `README.md、CHANGELOG.md、UPGRADE.md、LICENSE、Cargo.toml/Cargo.lock、Dockerfile、docker-compose.yml`；部署脚本收口到 `deploy/docker/`（Docker 一键与镜像说明、入口脚本）、`deploy/native/`（裸机 install/uninstall/get-native、示例配置、systemd 单元）、`deploy/nginx/`（全部 Nginx 模板与示例）；源码根 `usr/` 拆为顶层 `themes/`（默认主题）与 `plugins/`（内置插件清单），编译时一起嵌进二进制。一键命令同步更新：`deploy/docker/get.sh`、`deploy/native/get-native.sh`。
- **手工迁移（仅旧版自动搬家未覆盖的场景）**：Docker 旧卷数据可用 `docker run --rm -v <项目>_pagella_usr:/old -v <项目>_pagella_resources:/new alpine cp -a /old/. /new/` 拷贝；裸机把 `/opt/pagella/usr` 改名或复制为 `/opt/pagella/resources` 即可（程序启动会自动完成，但若目录有改过的文件且希望保留原样，先备份）。

## 0.9.8 → 0.9.9：WebAuthn 安全密钥登录（数据库迁移 schema 8 → 9 / 新增依赖 webauthn-rs）

本节对应 0.9.9（schema 升为 **9**，主题接口 1 / 插件接口 1 不变）。首次启动会先用 `VACUUM INTO` 在 `var/backups/` 留 `pre-migrate-8-<时间戳>.db` 副本，再执行 `migrations/0009_webauthn.sql` 新建 `webauthn_credentials` 表（凭据 ID 唯一、用户删除级联删除）。

- **操作**：替换二进制或拉取新镜像并重启即可，迁移自动完成；`pagella --version` 显示 schema `9`。**不可降级**：迁移后旧版二进制会拒绝启动，回滚需用升级前备份恢复数据库或换回新版。
- **怎么启用给用户**：用户在「个人资料 → 安全密钥」自行绑定（须输当前密码确认，可填名称，每人最多 10 枚）。未绑定账号登录行为完全不变；已绑定账号密码通过后先跳安全密钥页完成断言。
- **前置条件**：WebAuthn 只在安全上下文可用——站点必须以 **https** 访问（RP ID/Origin 取后台设置的站点网址，其次 `server.public_url`）。http 部署下绑定按钮会调不起浏览器凭据框；本地调试可用 https://localhost。
- **优先级**：TOTP → WebAuthn → 邮箱验证码。WebAuthn 票据独立（`__Host-webauthn` cookie + `webauthn:` 签名载荷），与 TOTP/邮箱验证码票据互不可冒充；注册/登录进行中的状态只存进程内存，重启后需重新点击开始。
- **实体密钥建议**：上线前请用实体 YubiKey 在你的浏览器（USB/NFC）真机走一遍绑定→登录→删除，确认无误后再让全站推广（本版已用 Chromium 虚拟平台认证器走通全流程）。

## 0.9.7 → 0.9.8：API 管理面全量 + 邮箱验证码登录（无数据库迁移 / 新增可选配置 `security.login_email_code=false`）

本节对应 0.9.8（schema 仍为 **8**，主题接口 1 / 插件接口 1 不变）。无迁移文件，替换二进制或拉取新镜像并重启即可。

- **API 管理面（第二轮）**：`/api/v1/dashboard|audit|search|health`、主题全套（`themes`，文件路径整段 URL 编码、zip 用 `zip_base64`、设置读写）、插件全套（`plugins`，含 `ext` 扩展页两段路径）、`layout/menu|widgets`、工具（`tools/backups` 列表与下载、带密码复验的 `restore`、导出、导入 base64/文本、重建/清缓存/检查更新）、个人安全（`profile`，改密与两步验证开关须密码复验）、修订删除 `DELETE /posts/{id}/revisions/{rid}`。权限按后台矩阵分段（工具/主题/插件/布局/审计仅管理员），危险操作保留密码复验。完整端点表见 `docs/api-dev.md` 2.10 节。
- **邮箱验证码登录（可选，默认关闭）**：在 `config.toml` 的 `[security]` 设 `login_email_code = true` 启用。未启用 TOTP 的账号密码通过后发 6 位码到账号邮箱（10 分钟、错 5 次烧毁、60 秒冷却，只在进程内存存 HMAC 哈希）。**启用前请确认 SMTP 已配置且每名管理员邮箱非空**：任一不满足或发送失败时失败关闭拒绝登录（不降级仅密码、不在网页显示验证码）。TOTP 用户不受影响、优先级不变。
- **YubiKey / WebAuthn**：未纳入本版。后续需新增依赖与凭据存储并用实体密钥真机验证注册/登录/删除/恢复后单独发版，前置与验证清单见 `docs/api-dev.md` 第 6 节。

## 0.9.6 → 0.9.7：JSON API 全面开放（用户完整管理 / 公开只读 / 令牌自助，无数据库迁移 / 配置完全兼容）

本节对应 0.9.7 的 API 扩展发布（schema 仍为 **8**，主题接口 1 / 插件接口 1 不变）。无新配置键、无迁移文件，替换二进制或拉取新镜像并重启即可。

- **操作**：替换二进制或拉取新镜像并重启即可；`pagella --version` 显示 `0.9.7`、schema 仍为 `8`。原有鉴权接口（posts/comments/media/metas/options/types/ext/me）行为、限流与错误码不变。
- **用户管理（仅管理员）**：`GET/POST /api/v1/users`、`GET/PATCH|PUT/DELETE /api/v1/users/{id}`、`POST /api/v1/users/{id}/password`。校验与后台页面一致（登录名 2–32 位、邮箱不重复、密码至少 10 位非弱口令、角色四选一、时区合法）；守卫：不能改自己角色或停用自己、不能删除自己、至少保留一名启用管理员。改密/停用/删除会踢下线该用户会话并撤销其全部令牌（自己改密保留当前令牌）。
- **公开只读（免登录）**：`/api/v1/public/site`、`/api/v1/public/posts`（`?type=&limit=&offset=`）、`/api/v1/public/posts/{id}`、`/api/v1/public/posts/{id}/comments`、`/api/v1/public/metas`、`/api/v1/public/metas/{id}`。只给已发布且未设访问密码的内容（含 `html` 与 `text`）、已通过评论（不回邮箱/IP/UA）；草稿/隐藏/定时/密码保护一律 404。限流每 IP 每分钟 300 次，请自行缓存、勿高频轮询。
- **令牌自助（需当前令牌）**：`GET/POST /api/v1/tokens`、`DELETE /api/v1/tokens/{id}`。新建必须带当前账号密码复验，明文只返回一次，每人最多 50 个。
- **参考**：完整端点表、请求字段、错误码与示例见 `docs/api-dev.md`。

## 0.9.5 → 0.9.6：安全与可靠性审计修复全量落地（数据库迁移 schema 7 → 8 / 新增配置 `server.trusted_proxies` / `database.write_lock_timeout_ms`）

本节对应 0.9.6 的审计修复发布（schema 升为 **8**，主题接口 1 / 插件接口 1 不变）。首次启动（`serve` / `migrate`）会先用 `VACUUM INTO` 在 `var/backups/` 留 `pre-migrate-7-<时间戳>.db` 一致性副本（serve 进程全程持迁移互斥锁），再在一个事务内执行 `migrations/0008_totp_hardening.sql`：为 `users` 增加 `totp_last_step INTEGER NOT NULL DEFAULT 0`。

- **操作**：替换二进制或拉取新镜像并重启即可，迁移自动完成；`pagella --version` 的 schema 显示 `8`。**不可降级**：迁移后旧版二进制会拒绝启动，回滚需用升级前备份恢复数据库。
- **TOTP 防重放与加密存储**：两步验证命中时间步后原子认领（`totp_last_step` 严格递增），同验证码二次提交被拒；`users.totp_secret` 改为 `v1:` 加密格式存储（HMAC-SHA256 流式 XOR + 完整性标签，密钥由 `security.secret_key` 派生），旧明文在下次登录验证成功时惰性升级（兼容窗口一个版本周期）；停用/重新启用会清零步号。恢复码路径不变。
- **filter 二次清洗**：`filter.content` 插件输出入库前强制再过一次 ammonia 白名单清洗（摘要从清洗后重算）。插件输出里的 `<script>`、事件属性等会被剥除——依赖原始 HTML 直通的插件将受影响（暂无 `filter.raw_html` 放行口，后续版本评估）。
- **trusted_proxies 白名单**：新增 `server.trusted_proxies`（精确 IP 或 CIDR，如 `["127.0.0.0/8", "::1"]`）。仅当连接对端命中名单才读 `X-Forwarded-For`/`X-Real-IP`；名单为空且 `trust_proxy=true` 时保持旧行为并在启动时 warn。官方 Docker 部署（同机回环反代）默认名单为 `127.0.0.1,::1`；自建反代的裸机部署建议按反代进程 IP 配置。
- **删 `security.csrf` 死配置**：CSRF 校验全仓无条件执行，该开关从未生效，现删除。旧配置文件含 `csrf = true` 会触发「未知键」告警后忽略，不阻断启动，可择机删行。
- **顺带加固**：管理端搜索 LIKE 转义 `%/_/`；密码重置令牌改绑 `sha256(完整口令哈希)`（在途旧令牌 30 分钟窗口双验）；派生图签名改 HMAC-SHA256（旧签名 URL 失效、自动重签）；登录用户不存在分支补一次假哈希 Argon2 校验抹时序。
- **插件出站隔离**：插件宿主回调（`http_get`/`http_post`/扩展 `http_request`）统一先过域名白名单校验，已解析 IP 钉死连接，默认拒绝私网/回环/链路本地与云元数据段。`plugin.http_allow` 为空时仅允许公网域名；需要访问内网或本机服务的插件必须把域名（如 `localhost`）显式加入白名单。进程插件进程内部自发请求无法拦截，安装插件即等于授予主机完全信任。
- **图片上传预检**：解码前只读头部校验单边 ≤20000、总像素 ≤5000 万（GIF 同样预检），超出直接拒绝，避免声明大尺寸的压缩图片在解码时耗尽内存；派生图中间尺寸设硬顶。媒体文件名哈希由 8 位扩至 16 位，新旧文件并存兼容。
- **可靠性**：内容保存/导入/恢复的关键步骤不再吞错（分类关联、搜索分节、跳转登记、缓存版本递增失败会明确报错；恢复前自动留底失败则中止恢复）；配置、主题文件与媒体文件改为临时文件+`fsync`+原子重命名写入，主题编辑备份失败即中止保存；`panic` 改为 `unwind`（单任务故障不再拖垮整进程）；单写锁等待加超时上限（新配置 `database.write_lock_timeout_ms`，默认 30000）；所有 curl/openssl 子进程超时后会被回收；优雅停机增加 30 秒硬上限排空。
- **性能**：文章页相关内容/翻译改为批量查询（最坏约 60 次串行查询降至约 4 次）；普通正文修改改为增量静态重建（仅重建本篇、首页、归档、分类/标签第一页与相邻篇），链接或可见性变化仍走整站轮换；站点 epoch 变更不再整表清空进程缓存；主题 `date` 过滤器时区解析进程内缓存；插件钩子查询改原子位图；插件切换与工具页重建统一走静态重建队列。
- **依赖**：`zip` 2.6.1 → 9.10.0（清除 6 条 RUSTSEC 公告）；`sqlx`/SQLite 仍在 0.8 线，后续单独立项迁移 sqlx 0.9 后再升级 `libsqlite3-sys`。

## 0.9.4 → 0.9.5：后台皮肤与前台主题解耦、后台左上角品牌改为 Pagella（无数据库迁移 / 配置完全兼容）

`pagella --version` 为 `0.9.5`；数据库 schema 仍为 7，主题接口 1 / 插件接口 1 不变，前台页面与静态页产物零变化。属于普通 PATCH 升级。

1. **操作**：替换二进制或拉取新镜像并重启即可，无需在后台点「重建静态页」。
2. **改了什么**：后台内置皮肤（默认即现用外观「纸墨 v3 · 编务台」，保持不变）与前台用户可自定义的主题完全独立——后台皮肤由程序内嵌、只随带 `data-admin-skin="zhimo"` 的后台页面加载，不读取 `usr/themes/*` 的模板与设置；前台主题的 CSS / 主题设置也不会改变后台外观；前台公开页不加载后台皮肤。后台左上角品牌由皮肤名「纸墨」改为程序名 **Pagella**（右侧小字为版本号 `v0.9.5`），其余外观与布局不变。
3. **缓存**：后台页面 HTML 与 `admin.css` 有改动，升级后若仍看到旧品牌，请对后台强制刷新一次（Ctrl+Shift+R）。
4. **回滚**：换回 0.9.4 二进制或镜像即可，无任何数据变更。

## 0.9.3 → 0.9.4：后台管理界面重设计「纸墨 v3 · 编务台」（无数据库迁移 / 配置完全兼容）

1. **操作**：替换二进制或拉取新镜像并重启即可。schema 仍为 7，无迁移；前台模板、静态页产物与接口零变化，无需在后台点「重建静态页」。
2. **升级后建议**：后台页面 HTML 与内嵌 `admin.css` 已整体重写，请在后台强制刷新一次（Ctrl+Shift+R）刷新浏览器缓存的旧后台样式。若您曾自行添加后台样式覆盖，请按新类名（`.panel` / `.sec` / `.field` / `.index-list` / `.set-layout` 等，见 `crates/web/assets/admin.css`）重新适配。
3. **回滚**：换回 0.9.3 二进制或镜像即可，无任何数据变更。

## 0.9.2 → 0.9.3：默认主题 Service Worker + 非阻塞插件样式（无数据库迁移 / 配置完全兼容）

`pagella --version` 为 `0.9.3`；数据库 schema 仍为 **7**，主题接口 1 / 插件接口 1 不变，无需迁移。属于普通 PATCH 升级。

- **改了什么**：默认主题「纸墨」新增 `sw.js` 并在页面 `load` 后注册 `/sw.js`，回访时公开页面与静态资源先取浏览器本地副本、后台静默刷新（后台、API、评论、搜索、Feed、媒体与 Range 请求不接管）；公开分发新增 `/sw.js`（取活动主题目录下 `sw.js`，`no-cache` + ETag，缺失 404）。内置 `code-copy` 插件注入的样式表链接改为非阻塞（`media="print" onload="this.media='all'"`），首屏少等一次往返。HTTP/2 与 HTTP/1.1 访客同样生效，不依赖 HTTP/3。
- **默认主题自动更新**：`usr/themes/default/` 下未被你改过的文件在启动时自动覆盖为新版（`layout.html` 增加注册脚本、新增 `sw.js`）；若你改过默认主题的 `layout.html`，它会被保留，此时 `sw.js` 会释放但不被注册，页面照常工作（想启用可手动在 `layout.html` 的 `</body>` 前加入：`<script nonce="{{ csp_nonce }}">if("serviceWorker"in navigator)window.addEventListener("load",function(){navigator.serviceWorker.register("/sw.js").catch(function(){})});</script>`）。第三方主题不受影响。
- **Docker 部署升级**：把 `.env` 的 `PAGELLA_IMAGE` 或 `docker-compose.yml` 的镜像标签改为 `izyw/pagella:0.9.3`，执行 `docker compose pull app && docker compose up -d app`。保留现有 `.env`；容器内 Nginx 模板本次无改动，无需调整反代。
- **外层 OpenResty / Nginx 可选加固（HTTP/3 + 0-RTT）**：
  - 确认 `http { http3 on; ... }`（OpenResty 1.21+ / Nginx 1.25+ 开启 HTTP/3 需要；主配置里没有且 `listen 443 quic` 已在站点配置时补上，`openresty -t && openresty -s reload` 或面板重载）。站点 `server` 块保持 `listen 443 ssl;` + `listen 443 quic;`、`ssl_protocols TLSv1.3;`、`add_header Alt-Svc 'h3=":443"; ma=2592000';`。
  - 在站点 `server` 块加一行 `ssl_early_data on;` 开启 TLS 1.3 早数据（0-RTT / QUIC 0-RTT），回访客户端握手与首个请求可并行；纯静态只读站无重放风险，若后方有会改状态的 POST 接入可再按需加 `proxy_set_header Early-Data $ssl_early_data;`。
  - 验证：`curl -sI https://你的域名/ | grep -i alt-svc` 应见 `h3=":443"`；`nginx -V 2>&1 | grep -o with-http_v3_module` 或 `openresty -V` 应有 http_v3；支持 HTTP/3 的客户端（如 `curl --http3-only`、Chrome DevTools Protocol 列）访问协议应为 h3。
- **验证**：`curl -fsS http://127.0.0.1:8787/healthz` 确认 `version` 为 `0.9.3`、`status=ok`；`curl -sI https://你的域名/sw.js` 应 200、`Content-Type: text/javascript; charset=utf-8`、`Cache-Control: no-cache`；首页 HTML 含 `navigator.serviceWorker.register("/sw.js")`。
- **回滚**：换回 0.9.2 二进制/镜像即可（无数据结构变化）。已注册的 `/sw.js` 在 0.9.2 下返回 404，浏览器按规范自动注销该注册，无残留影响。

## 0.9.1 → 0.9.2：公开页面短缓存 + stale-while-revalidate（无数据库迁移 / 配置完全兼容）

`pagella --version` 为 `0.9.2`；数据库 schema 仍为 **7**，主题接口 1 / 插件接口 1 不变，无需迁移。属于普通 PATCH 升级。

- **改了什么**：公开 HTML 页（含 Nginx 直出的 Tier 0 静态页）的 `Cache-Control` 从 `public, max-age=0, must-revalidate` 改为 `public, max-age=60, stale-while-revalidate=600`。访客 60 秒内回访不再发条件请求；60 秒后 10 分钟内先用本地旧副本秒开、后台自动校验刷新。发布新文章后，已缓存访客最迟约 1 分钟后（后台刷新完成的下一次访问）看到新版。搜索页、404、后台仍为 `no-store`。
- **Docker 部署升级**：
  1. 在安装目录（默认 `/opt/pagella-docker`）把 `.env` 的 `PAGELLA_IMAGE` 或 `docker-compose.yml` 的镜像标签改为 `izyw/pagella:0.9.2`，执行 `docker compose pull app && docker compose up -d app`。保留现有 `.env`（自定义 `HTTP_PORT`、`HTTPS_PORT`、`PUBLIC_URL` 等）。
  2. 新镜像自带更新后的 Nginx 模板（容器启动时重新渲染 `/etc/nginx/conf.d/default.conf`），静态页直出的缓存头随镜像生效，无需手工改服务器上的 Nginx / OpenResty 配置；外层反代默认透传上游 `Cache-Control`。
  3. `curl -fsS http://127.0.0.1:8787/healthz` 确认 `version` 为 `0.9.2`、`status=ok`；再对首页执行 `curl -sI https://你的域名/` 确认 `Cache-Control` 含 `max-age=60, stale-while-revalidate=600`。
- **裸机升级**：解包 0.9.2 原生包执行 `sudo bash install.sh`（保留 `/opt/pagella` 下 `config/`、`usr/`、`var/`），并用新包里的 `etc/nginx.conf.example` 同步 `/etc/nginx/conf.d/pagella.conf` 中 `location ^~ /static/` 的 `Cache-Control` 后 `nginx -t && nginx -s reload`。
- **回滚**：换回 0.9.1 二进制/镜像即可（无数据结构变化）。已带 60 秒缓存的访客浏览器最多 1 分钟后自然回到旧策略；如需立即失效可让访客强刷。

## 0.9.0 → 0.9.1：Docker 一键部署与反代端口可配（无数据库迁移 / 配置完全兼容）

`pagella --version` 为 `0.9.1`；数据库 schema 仍为 **7**，主题接口 1 / 插件接口 1 不变，应用二进制功能与 0.9.0 相同（变化在 `deploy/` 脚本、Nginx 模板与容器入口脚本）。属于普通 PATCH 升级，无需重新初始化或迁移。

- **Docker 部署升级**：
  1. 在安装目录（默认 `/opt/pagella-docker`）把 `.env` 的 `PAGELLA_IMAGE` 或 `docker-compose.yml` 的镜像标签改为 `izyw/pagella:0.9.1`，执行 `docker compose pull app && docker compose up -d app`。
  2. 仅当需要自定义端口或重新配置时再执行 `sudo bash deploy/setup.sh --reconfigure`（沿用已有数据卷；新增 `HTTP_PORT` / `HTTPS_PORT`，未写时默认 80 / 443）。
  3. `curl -fsS http://127.0.0.1:8787/healthz` 确认 `version` 为 `0.9.1`、`status=ok`。
- **自定义端口**：在 `.env` 设置 `HTTP_PORT=8080`、`HTTPS_PORT=8443` 后 `docker compose up -d app`，容器内 Nginx 即监听 8080 / 8443，可配外部反代（如 1Panel OpenResty）转发。注意：容器为 `network_mode: host`，端口直接占宿主机端口；申请 Let's Encrypt 证书时 HTTP-01 仍要求公网 80 可达，请用外部反代把域名 80 的 `/.well-known/acme-challenge/` 转到 `HTTP_PORT`，无需证书时加 `--no-cert`。
- **旧镜像留存**：Docker Hub 只保留最新版本标签，发布 0.9.1 后 `0.9.0` 标签会被清理；如需留用 0.9.0 镜像请提前 `docker pull izyw/pagella:0.9.0`。
- **裸机安装**：`install.sh` / `get-native.sh` 仅更新版本号，二进制功能未变，无需强制升级。

## 0.8.2 → 0.9.0：Hugo 借鉴能力版（数据库迁移 schema 6 → 7 / 新增配置 / 插件环境变量默认隔离）

`pagella --version` 为 `0.9.0`，数据库 schema 升为 **7**（主题接口 1、插件接口 1 不变）。首次启动（`serve` / `migrate`）会自动先把 `blog.db` 备份为同目录 `blog.db.bak`，再在一个事务内执行 `migrations/0007_hugo_features.sql`：为 `contents` 增加 `lang`/`translation_key`、为 `media` 增加 `owner_content_id`，新增 `content_links`、`content_redirects`、`page_deps`、`content_related`、`content_sections` 与 `section_fts`，并重建 `post_fts`（增加 `excerpt` 列，保留原有数据回填）。

- **不可降级**：迁移后 `db_schema = 7`，旧版（≤ 0.8.2）二进制会拒绝启动（`db_schema=N > 代码支持 M`）。回滚需换回旧版二进制并用升级前 `blog.db.bak`（或 `pagella backup` 产物）恢复数据库。
- **新增可选配置**（不写即默认值，旧配置原样可用）：
  ```toml
  [plugin]
  env_allow = []    # 插件子进程默认清空环境变量；这里列出需额外透传的变量名
  http_allow = []   # 空 = 不限制；非空时插件回调 http_get/http_post 仅允许这些主机及其子域
  ```
  设置环境变量 `PAGELLA_CONFIG_STRICT=1` 时未知配置键直接报错（默认仅启动告警）。
- **插件兼容性**：插件子进程环境变量改为最小集（`PATH/HOME/TMPDIR/LANG/TZ/LC_ALL/USER` + Windows 系统变量 + `PAGELLA_PLUGIN_*`，并强制 Python UTF-8）。若插件依赖自定义环境变量（如 `OPENAI_API_KEY`），请写入 `[plugin] env_allow` 后重启。
- **默认主题**：CSS/JS 改用 `asset` 过滤器输出 `?v=<hash>`（带指纹资源长缓存 1 年 immutable，其余仍 1 小时）；新增 `i18n/zh-CN.toml` / `en.toml` 与内容页 `hreflang` 输出。基于默认主题修改的自定义主题可对照合并，不合并也能运行。
- **静态产物**：`cache.rebuild` / 静态重建额外写每篇 `index.md` / `index.json`（含 `.br`）与站点根 `llms.txt` / `llms-full.txt`，并为主页/归档/别名生成跳转页；`static/` 体积会略有增长。
- **HTML 清洗白名单**：正文允许 `details/summary/video/source/track/iframe` 及内置短代码所需类名；原有 XSS 清洗策略不变。
- **升级步骤**：
  1. 升级前照例 `pagella backup`。
  2. 容器：把 compose 镜像改为 `izyw/pagella:0.9.0`，`docker compose pull app && docker compose up -d app`；裸机：替换 `/opt/pagella/bin/pagella` 后 `sudo systemctl restart pagella`。
  3. 首启自动迁移并生成 `blog.db.bak`；`curl -fsS http://127.0.0.1:8787/healthz` 确认 `version` 为 `0.9.0`、`status=ok`；需静态页时执行一次 `pagella cache rebuild --stats`。
  4. 如插件使用自定义环境变量或外呼域名，按需补 `[plugin] env_allow` / `http_allow`。

## 0.8.1 → 0.8.2：内存与缓存命中优化（无数据库迁移 / 新增一个可选配置）

数据库 schema 仍为 6、主题接口 1、插件接口 1、目录结构不变；`pagella --version` 为 `0.8.2`。属于普通 PATCH 升级，替换二进制或镜像并重启即可，建议升级前照例 `pagella backup`。

- **无需迁移 / 旧配置原样可用**：首启不会执行新迁移脚本。新增一个可选配置 `[cache] render_max_concurrency = 0`（不写即默认 0）：`0` = 自动（工作线程数（`server.workers`，自动时为 CPU 核数）× 2，夹在 2..=16），也可显式指定 1..=256 限制同时渲染的页数；一般无需设置。
- **内存行为**：
  - 分配器（mimalloc）改为脏页立即归还（`purge_delay = 0`、`arena_eager_commit = 0`）；服务空闲约 30 秒触发一次全工作线程堆回收，持续有流量时每 60 秒回收工作线程堆。这只影响进程的 RSS，不改变任何页面或接口行为。
  - 缓存中的 HTML 与 br 压缩体按实际长度占用（不再按预留容量计重），同样 `cache_max_bytes` 下能装的页面更多、峰值内存更低。
- **缓存行为（会影响观测数字，页面内容不变）**：
  - 列表页（首页、分类、标签、作者、归档等）缓存不再按 5 秒时间桶过期，改为事件驱动：评论写入 / 浏览计数落盘（或后台改内容、改设置）后最多 2 秒内整体失效并重建，期间列表页稳定命中。静态页模式与此无关。
  - 搜索缓存取消 30 秒固定过期，改为随内容 epoch 失效并按容量（16MB）淘汰。
  - 评论 / 列表内容变化时主动移除对应的旧缓存条目（不再等容量淘汰）；因此 `/healthz` 的 `cache_evictions` 只统计容量淘汰，`cache_expired` 只统计过期。
  - `/healthz` 新增原始计数与分桶：`cache_hits / cache_misses / cache_waits / cache_bypass / cache_evictions / cache_expired`、`cache_post / cache_list / cache_search`（各含 `entries / weighted_bytes / hits / misses / waits / evictions / expired`）、`list_ver`；原有 `cache_entries / cache_hit_rate / cache_waits / search_entries / comment_vers` 等字段保留。
- **Docker**：换镜像 `izyw/pagella:0.8.2` 后重建容器即可。
- **裸机**：替换 `/opt/pagella/bin/pagella` 后 `sudo systemctl restart pagella`。

## 0.8.0 → 0.8.1：性能优化版（无数据库迁移 / 无配置变化）

数据库 schema 仍为 6、主题接口 1、插件接口 1、目录结构与配置字段完全不变；`pagella --version` 为 `0.8.1`。属于普通 PATCH 升级，按上文「PATCH 升级」替换二进制或镜像并重启即可，建议升级前照例 `pagella backup`。

- **无需迁移 / 无需改配置**：首启不会执行新迁移脚本；`config.toml` 旧配置原样可用。
- **`server.workers` 现在真正生效**：默认 `0` 仍为自动（CPU 核数），行为与旧版一致；若此前显式写过 `workers > 0`，升级后将按该值创建 tokio 工作线程（旧版忽略了它）。
- **性能与行为**：缓存、页面、API、插件钩子、评论提交与访问日志格式保持不变；评论表单解析、内容页数据包缓存、线程本地站点/路径快照与访问日志直写均为内部实现优化。恢复旧备份后选项快照会自动刷新。
- **Docker**：换镜像 `izyw/pagella:0.8.1` 后重建容器即可。
- **裸机**：替换 `/opt/pagella/bin/pagella` 后 `sudo systemctl restart pagella`。

## 0.7.6 → 0.8.0：扩展能力大版本（schema 6，自动迁移）

数据库 schema 从 5 升到 6：首次启动（Docker）或 `pagella migrate`（裸机）时先把 `blog.db` 备份为 `blog.db.bak`，再执行 `migrations/0006_extension_model.sql`。升级后的库不能被 0.7.6 及更早二进制打开（schema 6 > 5 会拒绝启动），回滚请恢复升级前的 `blog.db.bak`。

- **迁移内容**：`contents` 解除 `type` 限制、`status` 增加 `scheduled`、新增 `sticky` 列与两个索引；`metas` 启用 `parent_id` 层级；新增 `entity_meta`、`plugin_tasks` 表；`media` 新增 `title / alt / caption`。全部为增量变更，既有文章、页面、分类、标签、评论与媒体原样保留（`sticky = 0`、`parent_id = 0`）。
- **配置**：`config.toml` 新增可选段 `[market]`（`index_url`、`public_key`）与 `[mail]` 的 `notify_admin`（默认 `true`）、`notify_commenter`（默认 `false`）；旧配置不写也能启动（可对照 `etc/config.example.toml` 补齐）。
- **系统依赖**：SMTP 发信、HTTPS 请求 / 下载与市场验签通过系统 `curl` / `openssl` 完成，裸机 Debian / Ubuntu 一般自带；日志提示缺少命令时执行 `apt install curl openssl`。Docker 镜像 `izyw/pagella:0.8.0` 已内置。
- **插件**：旧插件完全兼容（`api = 1` 不变）；新钩子与 `api` 权限需在 `plugin.toml` 声明对应能力。升级后进入后台「插件」页重新加载或重启服务，以触发 `filter.register` 与 `lifecycle.install|upgrade`。
- **主题**：旧模板完全兼容。默认主题导航改读 `menu('main')`（未在后台「外观 → 菜单」配置过时自动回退 `nav_links`，行为与之前一致）。已部署站点的 `usr/themes/default/` 不会被安装脚本覆盖，如需新版默认主题的 OG / JSON-LD 与小工具区，可手动覆盖模板或重新上传默认主题 zip。
- **Docker**：换镜像 `izyw/pagella:0.8.0` 后重建容器即可，入口脚本启动时自动迁移。
- **裸机**：替换 `/opt/pagella/bin/pagella` 后执行 `sudo -u pagella /opt/pagella/bin/pagella migrate`（或直接 `systemctl restart pagella`，首启同样自动迁移）。旧版本二进制与 release 包仍可在 GitHub Releases 下载用于回滚。

## 0.7.5 → 0.7.6：安装包压缩改为 xz（无数据库迁移 / 无目录变化）

数据库 schema 仍为 5、插件接口仍为 1、目录结构、配置文件与钩子完全不变；`pagella --version` 为 `0.7.6`。

- **只是发布包变小**：发布页同时提供 `pagella-0.7.6-linux-x86_64.tar.xz`（约 5.3MB，默认）与 `.tar.gz`（约 7.3MB，兼容），内容一致。手动解压：`.tar.xz` 用 `tar xJf`，`.tar.gz` 用 `tar xzf`。
- **一键脚本自动处理**：`deploy/get-native.sh` 与 `deploy/get.sh` 已改为优先下载 `.tar.xz`，没有 `xz` 命令或旧版本只有 `.tar.gz` 时自动回退；命令与之前完全一样。
- **升级已有站点**：与普通 PATCH 相同——裸机 `sudo bash install.sh --yes`（或替换 `/opt/pagella/bin/pagella` 后 `sudo systemctl restart pagella`）；Docker 换镜像 `izyw/pagella:0.7.6` 后 `docker compose up -d`。数据与配置不动。

## 0.7.4 → 0.7.5：裸机一键安装脚本（无数据库迁移 / 无目录变化）

数据库 schema 仍为 5、插件接口仍为 1、目录结构不变；**已运行的站点不需要搬任何文件或改配置**。

- **新增裸机一键安装**：在全新 VPS 上执行
  `curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get-native.sh | sudo bash`
  （或解压发布包后 `sudo bash install.sh`）：自动装 Nginx/Certbot、初始化 `/opt/pagella`、申请 Let's Encrypt 证书、启用 443 HTTPS、配置每日备份与证书续期 cron、输出访问地址与管理员初始密码。
- **升级已有裸机站点**：解压新发布包执行 `sudo bash install.sh --yes`（脚本会识别已有 `/opt/pagella/config/config.toml` 并跳过初始化，保留数据库、管理员密码、站点设置与 `usr/` 里的自定义主题插件，只更新程序并校验/渲染 Nginx 配置与证书）；也可继续按原来的方式只替换 `/opt/pagella/bin/pagella` 后 `sudo systemctl restart pagella`。
- **升级已有 Docker 站点**：`deploy/get.sh` 与 `docker-compose.yml` 逻辑不变，镜像版本改为 `izyw/pagella:0.7.5`；按旧流程 `docker compose pull && docker compose up -d`（或 `deploy/setup.sh --reconfigure`）即可。
- **卸载增强**：`uninstall.sh` 现在会一并删除 `/etc/cron.d/pagella-backup`、`/etc/cron.d/pagella-certbot`、`/etc/sysctl.d/99-pagella.conf`，并提示 Let's Encrypt 证书记录位置（默认不删证书；彻底删除用 `certbot delete --cert-name <域名>`）。

## 0.7.3 → 0.7.4：目录结构大改 + 27 个新插件钩子（无数据库迁移）

数据库结构仍为 schema 5、插件接口仍为 1，但**安装布局从多处改为单一安装根 `/opt/pagella`**，升级时要把旧位置的文件挪进来：

```
/opt/pagella/
├─ bin/pagella             程序本体
├─ config/config.toml      主配置（原 /etc/pagella/config.toml）
├─ usr/themes/             主题（原 /opt/pagella/share/themes + 数据目录/themes）
├─ usr/plugins/            插件（原 /opt/pagella/share/plugins + 数据目录/plugins）
└─ var/                    数据目录
   ├─ blog.db              原 /var/lib/pagella/blog.db
   ├─ static/  media/  cache/  backups/（原 backup/ 改为 backups/）
```

### 裸机升级

```bash
sudo systemctl stop pagella
sudo mkdir -p /opt/pagella/{config,usr,var}
# 数据目录整体搬迁（保留权限与属主）
sudo cp -a /var/lib/pagella/. /opt/pagella/var/
sudo chown -R pagella:pagella /opt/pagella/var
# 0.7.3 里用户上传的主题/插件在数据目录的 themes/、plugins/，挪到 usr/ 下
[ -d /opt/pagella/var/themes ]  && sudo mv /opt/pagella/var/themes/*  /opt/pagella/usr/themes/  2>/dev/null || true
[ -d /opt/pagella/var/plugins ] && sudo mv /opt/pagella/var/plugins/* /opt/pagella/usr/plugins/ 2>/dev/null || true
sudo rm -rf /opt/pagella/var/themes /opt/pagella/var/plugins
# 配置
sudo cp -a /etc/pagella/config.toml /opt/pagella/config/config.toml
sudo chown -R pagella:pagella /opt/pagella/config /opt/pagella/usr
# 旧的内置资源目录与数据/配置旧位置（确认新位置内容无误后再删旧目录）
sudo rm -rf /opt/pagella/share /var/lib/pagella /etc/pagella
# 装新二进制与 unit（新 unit 的 PAGELLA_CONFIG / ReadWritePaths 指向新路径）
sudo bash install.sh && sudo systemctl start pagella
# 如果旧 config.toml 里显式写过 database.path / cache.static_dir / media.dir，改成新路径：
#   /opt/pagella/var/blog.db  /opt/pagella/var/static  /opt/pagella/var/media
```

### Docker / Compose 升级

镜像内不变的是路径规则，变的是卷挂载点：`/opt/pagella/config`、`/opt/pagella/usr`、`/opt/pagella/var`（旧的是 `/etc/pagella`、`/var/lib/pagella`）。先把旧卷内容拷进新卷，再换新 compose：

```bash
cd /opt/pagella-docker        # 你的安装目录（compose 项目）
docker compose down || true
docker volume create pagella_config_new ; docker volume create pagella_usr_new ; docker volume create pagella_data_new
# 旧卷名以实际为准（通常是 <项目名>_pagella_config / _pagella_data）
docker run --rm -v <项目>_pagella_config:/old -v pagella_config_new:/new alpine sh -c 'cp -a /old/. /new/'
docker run --rm -v <项目>_pagella_data:/old   -v pagella_data_new:/new   alpine sh -c 'cp -a /old/. /new/'
# 旧数据卷里用户主题/插件在 themes/、plugins/，挪进 usr 卷
docker run --rm -v pagella_data_new:/var -v pagella_usr_new:/usr/t sh -c '
  [ -d /var/themes ] && cp -a /var/themes/. /usr/t/themes/ ; [ -d /var/plugins ] && cp -a /var/plugins/. /usr/t/plugins/ ;
  rm -rf /var/themes /var/plugins ; mkdir -p /usr/t/themes /usr/t/plugins'
# 用新版 docker-compose.yml（卷挂到 /opt/pagella/{config,usr,var}）并把旧 .env 的 PAGELLA_IMAGE 改到 0.7.4
docker compose up -d app
```

旧的 `PAGELLA_SHARE_DIR` 环境变量、`/opt/pagella/share/` 下的自定义改动（Nginx alias 指向的插件/主题静态文件）不再使用：内置主题与插件已在二进制里，Nginx 模板改为 `/assets/` 回源应用、插件与主题资源指向 `/opt/pagella/usr/`——升级后请用新发布包里的 `deploy/nginx*.tmpl` 与 `etc/nginx.conf.example`。

### 插件作者注意

- 新增 27 个钩子（共 48 个，全部向后兼容）；完整入参/返回见 `docs/plugin-dev.md` §4。
- `action.post.pinned` **未实现**：内容表没有置顶字段，置顶是主题/插件自定义能力，不提供该钩子。
- `filter.admin_head` / `filter.admin_footer` / `filter.admin_menu` / `filter.admin_post_form` 需声明 `admin_page` 权限；`action.cron.hourly` 需声明 `cron` 权限。
- `filter.route`、`filter.login` 是裁决型：超时/非法输出按放行（fail-open），不会让站点 500。

## 0.7.2 → 0.7.3：无迁移（插件系统补齐短板 + 内置 comment-guard）

数据库结构与 0.7.2 相同（schema 5），无需迁移，替换二进制或镜像后重启即可。插件接口仍为 1，旧插件不改清单行为不变。

- **进程插件常驻模式**：清单加 `stream = true`，脚本改为循环逐行读写（每行一个 JSON 请求/响应），宿主复用常驻工作进程（最多 4 个，空闲 120 秒回收，超时/崩溃自动重建），不再每次钩子调用起一次子进程；并可在处理期间回调宿主 KV / HTTP / 邮件接口。
- **权限落地**：`http`（宿主内置 HTTP/1.1 客户端，仅明文 `http://`，5 秒超时，1MB 响应体，不跟随重定向；HTTPS 请在插件进程内自行请求）、`assets`（`/assets/plugins/<id>/…`，已启用且声明才可访问）、`cron`（`action.cron.daily` 需同时声明）、`mail`（回调 `mail_send`，仍只写 outbox 与日志，无 SMTP 发信实现）均对进程插件生效。
- **KV 原子自增**：响应新增 `"kv_incr": {"键": 增量}`，常驻回调另有 `kv_incr`；内置 `read-count` 改用原子自增，高并发浏览不再丢计数。
- **内置插件 `comment-guard`**：默认不启用、不可删除。后台「插件」页点「启用」或执行 `pagella plugin enable comment-guard`（重启服务后生效）即开始过滤评论；设置项与 0.7.2 的示例插件一致（`action` / `max_links` / `keywords` / `blocked_domains` / `check_author`），扩展页为 `/admin/ext/comment-guard/`。此前若已在 0.7.2 上传过同名用户版 `comment-guard`，升级后内置清单同 id 会与之冲突，请在后台删掉用户版再启用内置版（`plugin.comment-guard.*` 设置保留）。
- **命令行**：新增 `pagella plugin install <zip>` 与 `pagella plugin remove <id>`；`pagella plugin list` 增加类型列（`内置原生` / `进程·常驻` / `进程`）。
- `/healthz` 的 `version` 为 `0.7.3`，`schema` 仍为 `5`。

## 0.7.1 → 0.7.2：无迁移（新增评论判定钩子 filter.comment 与示例插件）

数据库结构与 0.7.1 相同（schema 5），无需迁移，替换二进制或镜像后重启即可。

- **新增钩子**：`filter.comment` 让进程插件在评论写库前整条判定（`allow` / `review` 转待审 / `reject` 拒绝并提示原因），无插件挂载时不产生额外开销。
- **示例插件**：后台「插件」页上传 `examples/plugin-comment-guard/` 打包的 zip，启用即在评论提交时生效；可在插件设置里改关键词、黑名单域名、链接上限与命中后的处理方式（直接拒绝 / 转入待审），扩展页查看拦截统计与最近记录。
- **旧插件不受影响**：插件接口仍为 1，未订阅 `filter.comment` 的插件行为不变。
- `/healthz` 的 `version` 为 `0.7.2`，`schema` 仍为 `5`。

## 0.7.0 → 0.7.1：无迁移（修复搜索限频限频表清理的性能退化）

数据库结构与 0.7.0 相同（schema 5），无需迁移，替换二进制或镜像后重启即可。本次只改限频内部清理时机：

- **修复内容**：限频表超过 4096 个键时不再每个请求持锁全表清理，过期键由每 5 秒的后台维护任务统一清理（保留 1 小时过期、超 8192 键按最近活跃裁剪到 4096 的原有上界）。
- **限频口径不变**：`/search` 仍为每个客户端 IP 前缀每 60 秒最多 60 次，超出 429；其它限频调用点不变。
- `/healthz` 的 `version` 为 `0.7.1`，`schema` 仍为 `5`。

## 0.6.12 → 0.7.0：无迁移（性能优化与搜索限频）

数据库结构与 0.6.12 相同（schema 5），无需迁移，按上面 PATCH 流程替换二进制或镜像后重启即可。本次为性能与防护优化，可见变化与注意事项：

- **搜索限频**：`/search` 每个客户端 IP 每 60 秒最多 60 次，超出返回 429 纯文本「搜索太频繁，请稍后再试」。IP 提取规则与评论限频相同（`server.trust_proxy = true` 时取 `X-Forwarded-For` 首段）；共享出口 NAT 后的大量用户会共用一个额度，站点压测本机直连同一出口时也会触发，请按需调整 `crates/web/src/public.rs` 的 `SEARCH_RATE_MAX`。
- **页面输出不变**：模板变量、HTML、ETag、分页总数、评论计数与 0.6.12 同口径；评论计数改为增量维护，规则与原先重算一致。
- **可选诊断**：以 `PAGELLA_TRACE_RENDER=1` 启动后，日志里会多出 `pagella::trace_render` 的文章页冷渲染分段耗时（默认关闭，不设置无影响）。
- `/healthz` 的 `version` 为 `0.7.0`，`schema` 仍为 `5`。

## 0.6.11 → 0.6.12：schema 5 自动迁移（自定义字段与修订版本）

数据库结构从 schema 4 升到 5：新增 `content_fields`（自定义字段）与 `content_revisions`（修订历史）两张表及各自索引，不改动任何既有表与数据。按上面 PATCH 流程替换二进制或镜像后，首次启动（或手工执行 `pagella migrate`）会自动迁移到 schema 5，迁移前仍按既有流程先留一份 `blog.db.bak`；升级前建议先 `pagella backup`。主题接口 1、插件接口 1 不变，配置项无新增必填字段。可见变化与注意事项：

- **后台编辑页新增「自定义字段」与「历史版本」**：文章 / 独立页面编辑页侧栏多出「自定义字段」面板（名称 → 值，每篇最多 30 个）；已保存过的内容底部多出「历史版本（N）」入口，可查看每次保存前的旧版本并回滚或删除。老文章第一次修改后开始累积历史，不会凭空多出一版。
- **主题模板可用 `post.fields`**：内容页模板上下文新增 `post.fields`（名称到字符串值的对象），写法见 `docs/theme-dev.md`。默认主题不显示自定义字段，旧主题不受影响。
- **JSON 接口新增字段与修订端点**：条目的 JSON 多出 `fields` 对象；创建 / 修改同样接受 `fields`（整体替换，`null` 清空）；新增 `GET /api/v1/posts/{id}/revisions` 与 `POST /api/v1/posts/{id}/revisions/{rid}/restore`。
- **恢复备份行为**：从 schema ≤ 4 的旧备份恢复后，`content_fields` 与 `content_revisions` 为空（旧备份里没有这两张表），其余内容照常恢复。
- **导出 / 导入**：后台导出的 JSON 多出顶层 `fields` 数组；不带 `fields` 的旧版导出仍可导入，字段为空。修订历史不进 JSON 导出，只随数据库备份保存。
- `/healthz` 的 `schema` 字段由 4 变为 5；`version` 为 `0.6.12`。

## 0.6.10 → 0.6.11：无迁移（Typecho 导入正文归一）

数据库结构与 0.6.10 相同（schema 4），无需迁移，替换二进制或镜像重启即可。本次仅修正 Typecho `.dat` 导入的正文处理：

- 正文以 `<!--markdown-->` 开头的 Markdown 文章：导入时剥掉该标记（与所在行的空行/换行），正文按 Markdown 原样保存。
- 其余正文按 Typecho 语义作为 HTML，导入时转成 Markdown（与 WordPress WXR 同一套转换规则）。
- 0.6.10 及更早版本导入过的 Typecho 内容不会自动重写（`<!--markdown-->` 仍残留在 `contents.text`、HTML 仍为 HTML）；页面显示与 0.6.10 相同。如需修正，先删除对应条目或换用新库，再重新执行 `pagella import`。
- `/healthz` 的 `version` 为 `0.6.11`，`schema` 仍为 `4`。

## 0.6.9 → 0.6.10：schema 4 自动迁移（应用令牌与 JSON 接口、导入器）

数据库结构从 schema 3 升到 4：新增 `api_tokens` 表，不改动任何既有表与数据。按上面 PATCH 流程替换二进制或镜像后，首次启动（或手工执行 `pagella migrate`）会自动迁移到 schema 4，迁移前仍按既有流程先留一份 `blog.db.bak`；升级前建议先 `pagella backup`。主题接口 1、插件接口 1 不变，配置项无新增必填字段。可见变化与注意事项：

- **新增 `/api/v1` JSON 接口与应用令牌**：0.6.9 不提供 `/api/v1`（请求会得到 404）。令牌在后台「个人资料 → API 令牌」创建（需输入当前账号密码，可设有效期），或命令行 `pagella token create --user <登录名> [--name <名称>] [--days N]`。令牌明文以 `pgl_` 开头，只显示一次、库里只存哈希；撤销立即生效（之后请求返回 401）。权限与后台角色一致：admin / editor 可读写全部，author 只能读写自己的内容，`visitor` 与未激活账号一律 403；每个令牌每分钟 300 次请求上限，超限返回 429 并带 `Retry-After: 60`。令牌不经过两步验证（TOTP）二次确认，请当作密码保管。
- **新增导入器**：`pagella import <路径> [--dry-run] [--author <登录名>]` 自动识别 Pagella JSON 导出、WordPress WXR、Typecho `.dat` 备份、Markdown 文件或目录；后台「工具」页的导入框复用同一导入器，支持粘贴这四种文本。同 slug 的内容整篇跳过（连同其评论），同一份备份重复导入保持幂等；WordPress 附件不自动下载。
- **恢复备份行为变化**：后台从备份恢复时，如果备份来自 schema ≤ 3（没有 `api_tokens` 表），当前账号的 API 令牌会被清空，恢复后需要重新创建；schema 4 的备份则连同令牌一起恢复。
- **`pagella user add` 角色选项对齐**：只接受 `admin / editor / author / visitor`，与数据库约束和后台用户编辑一致。
- `/healthz` 的 `schema` 字段由 3 变为 4；`version` 为 `0.6.10`。

## 0.6.8 → 0.6.9：行为变化（无迁移）

数据结构与配置项均未改动，按上面 PATCH 流程替换二进制或镜像即可。可见行为变化：

- **浏览数改为内存聚合、约每 5 秒批量落库**：文章页显示的浏览数即时计入（含尚未落库的内存增量），但直接读数据库 `contents.views`（外部只读查询 / 导出脚本）最多滞后约 5 秒；进程被强杀或异常崩溃可能丢失最后约 5 秒的浏览增量，优雅停机（`SIGTERM`）会先落盘。
- **评论并发写入组提交**：多条评论同时提交时服务端合并为一个数据库事务批量写入，每条评论仍各自成行并返回自己的 `#comment-<id>`；单批内任一条写入失败会整批回滚并统一返回 500「评论提交失败」。单条提交（无并发）行为不变。
- **侧栏小工具数据 30 秒缓存**：最近文章 / 分类 / 标签列表按内容版本缓存最长 30 秒；后台写内容、分类、标签或设置后立即失效，无需额外操作。

## 0.6.7 → 0.6.8：行为变化（无迁移）

数据结构与配置项均未改动，按上面 PATCH 流程替换二进制或镜像即可。有三处可见行为变化：

- **评论失效去抖 2 秒**：同一篇文章短时间内连续提交评论，文章页的评论数与评论列表最长约 2 秒后才更新；直接刷新评论区块前先等待不超过 2 秒。后台编辑文章、主题与设置变更不受影响，立即生效。
- **搜索词上限 64 字符**：`GET /search/?q=…` 的 `q` 去掉首尾空白后超过 64 个字符直接返回 `400`（此前会进入全文检索并按结果返回）。正常中文关键词远低于该上限；如需长文检索，请改用文章内搜索或缩短关键词。
- **404 页面共享缓存**：服务端对所有不存在的路径复用同一个 404 响应缓存条目（TTL 内有效），响应头不变；对访问者无可见差异。

新增观测项：`/healthz` 返回体多了 `cache_waits`（并发等待单飞渲染的请求计数，属于 `cache_hits` 之外单独的计数，现 `cache_hits` 只统计真正直接命中的请求）。

## 0.6.6 → 0.6.7：双镜像并为单镜像（`izyw/pagella-web` 退役）

从 0.6.7 起只需要一个镜像 `izyw/pagella:<ver>`：Pagella 程序与 Nginx 反代（ngx_brotli、HTTP/3）在同一个容器里，`docker compose` 里只剩 `app` 一个常驻服务，Caddy 降级档（`--profile simple`）已移除。数据卷 `pagella_data` / `pagella_config` 不变，数据库与配置原样沿用。

从 0.6.6 及更早的 Compose 部署升级：

```bash
cd /opt/pagella-docker        # 你的安装目录
sudo bash deploy/setup.sh --reconfigure   # 用新发布包里的文件重建配置与容器（或手工更新下面的文件）
# 手工升级时：
#   docker compose down --remove-orphans    # 先停掉旧的 app + web（旧 web 占着 80/443）
#   docker compose pull app
#   docker compose up -d app
```

注意：
- 旧 `.env` 里的 `COMPOSE_PROFILES=nginx` 可以删掉（留着无害）。
- 旧 `web` 容器如果不先停掉会继续占着 80/443，务必用 `down --remove-orphans` 或手工 `docker rm -f`。
- 镜像内已自带 Nginx 主配置与模板；宿主机上的 `deploy/nginx-main.conf`、`deploy/*.tmpl` 不再被挂载，改它们需要重新构建镜像；模板选择只由 `.env` 的 `NGINX_CONF` 控制。
- 容器以 root 启动入口脚本（为绑 80/443 与降权 Pagella 进程），原 `cap_drop: ALL` / `no-new-privileges` 已移除。

## 旧卷名迁移：`zime_data` / `zime_config` → `pagella_data` / `pagella_config`（仅早期实例需要）

更名前的 Compose 文件曾把卷名写成 `zime_data` / `zime_config`；自 0.6.1 起 `docker-compose.yml` 使用 `pagella_data` / `pagella_config`。如果你的服务器上有按旧版 Compose 起过的实例，升级时按下面任选其一：

1. **保留旧卷**（改动最小）：先把旧卷里的数据拷进新卷，再 `docker compose up -d`：
   ```bash
   docker volume create pagella_pagella_data
   docker volume create pagella_pagella_config
   docker run --rm -v pagella_zime_data:/old -v pagella_pagella_data:/new alpine sh -c 'cp -a /old/. /new/'
   docker run --rm -v pagella_zime_config:/old -v pagella_pagella_config:/new alpine sh -c 'cp -a /old/. /new/'
   ```
   （卷名前缀 `<project>_` 以你实际用的 `docker compose -p` 项目名为准。）
2. **直接改名卷**（Docker 不支持 rename，只能重建拷贝后删旧卷）：按上面拷完核对 `/var/lib/pagella/blog.db` 与 `/etc/pagella/config.toml` 都在，再 `docker volume rm <project>_zime_data <project>_zime_config`。
3. 全新部署无需迁移。

Nginx 配置（`deploy/nginx-main.conf`、`nginx*.conf.tmpl`）里的 `upstream zime` / `@zime` / `zime_*` 限流区 / `$zime_has_sid` 已统一改为 `pagella*`，文件之间必须整套使用同一版本的模板，不要新旧混用。

## MINOR 升级（例如 0.6.x → 0.7.0）

1. 停写或低峰期操作，先备份。
2. 如有新增迁移脚本，`migrations/` 会随包/镜像更新；`serve` 启动会自动迁移。
   想先单独跑迁移：`pagella migrate`（会自动生成 `blog.db.bak`）。
3. 重启应用并核对 `/healthz` 的 `schema` 与 `version`。
4. 若新版本引入新的必填配置项，`install --non-interactive` 的输出会提示；按 `config.example.toml` 中带中文注释的字段补齐。
5. 静态页（Tier 0）：升级后首次请求会按新模板重建 `static/`；如需全量清理，停服务后删除 `static/` 下内容再启动。

## MAJOR 升级（例如 0.x → 1.0）

MAJOR 版本可能包含不兼容变更（配置项改名、模板变量变更、默认主题结构调整等）。每个 MAJOR 版本的发布说明会在本文件追加「从 X 升到 Y」章节，列出：不兼容项清单、手工迁移命令、回滚步骤。**没有对应章节前不要直接升级 MAJOR 版本。**

## 回滚步骤

1. 停止 `app`（`docker compose stop app` / `sudo systemctl stop pagella`）。
2. 恢复数据库：用升级前的备份文件覆盖 `config.database.path` 指向的 `blog.db`，并删除同目录 `blog.db-wal` 与 `blog.db-shm`。
3. 换回旧版本二进制/镜像并启动。
4. `curl -fsS http://127.0.0.1:8787/healthz` 确认 `status=ok`、`schema` 与旧版本一致。
5. 若旧版本不支持新版本写的静态页，可删除 `cache.static_dir` 下全部文件让应用重建。

## 升级后的自检清单

- [ ] `/healthz` 返回 200，`status=ok`，`db=ok`，`version` 为新版本
- [ ] 首页、任一篇已发布文章、归档、RSS（`/feed.xml`）可正常打开
- [ ] 后台可登录，仪表盘无报错
- [ ] 主题与已启用插件在 `pagella theme list` / `pagella plugin list` 中状态正常
- [ ] `static/index.html` 与 `static/index.html.br` 存在且时间戳已更新
- [ ] Nginx 响应头断言：`x-content-type-options: nosniff`、`content-security-policy`、HTTPS 下 `strict-transport-security`
