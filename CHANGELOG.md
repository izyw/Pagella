# 更新日志

本文件格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

**backup-mail 再完善：一次备份只发一封邮件（单附件）**

- **单封合并附件**：此前每卷单独发一封（当前站 5 卷 = 5 封），现在每次备份只调用一次邮件发送：生成一个 `pagella-backup-<stamp>.zip` 合并附件（数据库快照 + 媒体原图（跳过 `-320/-640/...` 等上传尺寸档位）+ `program/config` + `program/resources`），一封邮件发给每个收件人；程序二进制与上传尺寸档位仍完整保存在本机分卷 `var/backups/backup-mail/<stamp>/`（不丢数据）。
- **25MiB 兜底**：Cloudflare Email Sending 单封 25MiB（base64 后体积约 4/3）；合并附件 zip 原始大小超过 18MiB 时自动退化为不含媒体的精简附件，仍保持一封邮件；再极端超限则发一封无附件通知（完整备份仍在本机）。
- **测试/文档**：新增 `backup_mail::tests::single_mail_zip_merges_one_attachment`；插件页/plugin.toml/README/plugin-dev 文案同步“每次备份一封邮件”。

**backup-mail 完善：本机留存 + Cloudflare Email Sending，不再依赖外部 SMTP**

- **两层交付**：分卷先保存到站点数据目录 `var/backups/backup-mail/<时间戳>/`（目录 0700、文件 0600；插件设置 `keep_runs` 默认保留最近 3 次、范围 1–30，自动清理更旧目录），随后在邮件通道可用时逐卷发送；未配置邮件通道或收件人为空时只保留本机备份并把任务记为成功，不再让每日备份因 SMTP 缺失而失败。结果/最近记录会显示 `local_dir` 与 `mail_sent`。
- **Cloudflare Email Sending（core）**：`MailConfig` 新增 `provider`（`smtp` 默认 / `cloudflare`）、`cf_account_id`、`cf_api_token`、`cf_api_base`、`from`；`mail::is_configured()` / `mail::hint()` 统一判断/展示；`send()` 与 `send_with_attachments()` 在 `provider = "cloudflare"` 时调用 Cloudflare Email Sending REST API（`POST /accounts/{id}/email/sending/send`，附件 JSON base64，单封 25MiB 上限），仍复用系统 curl 作为 HTTP 传输，不再需要 SMTP 服务器；SMTP 通道保持兼容。`backup-mail` 分卷上限由 50MB 收紧为 16MB（base64 后不超 25MiB）。
- **后台/认证同步**：扩展页显示邮件通道类型/提示、本机备份目录、保留次数、上次运行的本机目录与邮件状态；登录邮箱验证码、找回密码与评论通知判断邮件能力统一走 `mail::is_configured()`。
- **验证**：新增 `mail::tests::cloudflare_provider_and_payload` / `cloudflare_payload_rejects_bad_input` 与 `backup_mail::tests::prune_local_backups_keeps_latest`；`cargo clippy -p pagella-web --all-targets -- -D warnings`、`cargo test -p pagella-core -p pagella-plugin --lib`、`cargo test -p pagella-web --lib` 全过；线上实际备份 5 卷/38.5MB 已本机留存并经 Cloudflare Email Sending 发送成功。

**新增内置插件 `backup-mail`（备份邮件）：每日定时把站点备份发送到指定邮箱**

- **每日备份**：启用后每天站点时区 03:00 之后自动执行一次（`action.cron.daily` + `cron` 权限），把站点备份打包为若干**独立可解压**的 zip 分卷，先存入本机再经 Cloudflare Email Sending 或 SMTP 作为附件发送到插件设置里的收件邮箱（留空发给管理员邮箱）；后台扩展页可查看最近 10 次记录并点「立即备份并发送」。原生内置（Rust，进程内），与其它内置插件一样默认不启用、不可删除。
- **备份范围**：数据库（`VACUUM INTO` 一致性快照，zip 内 `db/blog.db`）、媒体（`var/media`）、程序文件（安装根 `bin/`、`config/`、`resources/`）。不包含可重建的静态页、派生图（`derived`）、缓存、证书与旧 `var/backups` 快照。插件设置可分别开关三项、调整「每个分卷的上限（MB）」（默认 12，范围 1–16）与本机保留次数（默认 3）。
- **分卷与压缩**：按文件原始字节之和分卷（单个超限的文件独占一卷），已压缩格式（jpg/png/webp/mp4/zip…）用 zip Stored 直存，其余 Deflate；同一时刻只允许一个备份任务（进程级单飞闸）。每卷一封邮件（`[站点名] 站点备份 YYYY-MM-DD（i/n）`），附件 base64（Cloudflare API JSON / SMTP multipart），正文列本卷文件、备份范围与恢复步骤。
- **附件发信（core）**：`crates/core/src/mail.rs` 新增 `Attachment`、`write_multipart_file`、`curl_config_timeout`、`send_with_attachments` 与 Cloudflare Email Sending 分支；SMTP 复用 `[mail]` 的 SMTPS / STARTTLS / 明文配置与系统 curl。
- **宿主接口**：`pagella-plugin-sdk` 的 `HostApi` 新增仅原生插件实现的 `data_dir()`、`db()`、`mail_config()`（进程插件不受影响）；`admin.page` 入参新增 `csrf`（当前会话 CSRF 令牌），后台插件详情页嵌入的扩展片段与 `/admin/ext/<id>/` 同构传入，便于扩展页自带表单（POST 仍由宿主中间件统一校验 `csrf_token`）。
- **测试**：`mail` 与 `backup_mail` 单测（分卷、打包解压校验、设置解析、Cloudflare payload、本机留存清理）；e2e 新增本机极简 SMTP 收信桩（`scripts/mock-smtp.py`）、附件校验脚本（`scripts/check-backup-eml.py`）与 backup-mail 全链路断言（启用 → 设置 → 立即备份 → 收到带 zip 附件的邮件 → 记录成功 → 停用）。

**图片管线优化（第一批）：libwebp 编码 + 正文响应式 srcset + lazy 优先级修正**

- **WebP 编码器改用 libwebp**：`crates/web/src/media.rs` 的 `encode_webp_lossy` 与新增 `encode_webp_lossless` 直接调用 `libwebp-sys`（有损 `quality=q`、`method=6`、`use_sharp_yuv=1`；无损预设 9 档），替换纯 Rust `image-webp` 精简有损编码器（固定 DC 预测、无模式搜索/去块滤波，同质量体积约大 2 倍）。实测 1600×900 PNG Q90：193,194 B → 88,794 B（−54%）；720×405 封面 Q90：57,316 B → 约 32 KB（−44%）；无损档同样更紧凑（与 `cwebp -lossless -z 9` 同口径）。派生签名升代际为 `derived-v2|…`（旧签名 URL 一律 403；升级后需 `pagella cache rebuild`、清旧 `var/derived/` 孤儿缓存并清 CF）。
- **正文图片响应式 `srcset`/`sizes`**：`media::rewrite_content_imgs` 为文章/页面正文站内图片生成 `480/768/1024/1280/1600/2048w`（只取 ≤ 原宽，末档补原宽封顶 4096）+ 正文列宽 `sizes`；Feed 仍保持单图 URL。实测 1600×900 信息图正文图：线上单档 1600w 193 KB → 768w Q90 约 31 KB（与 libwebp 合计 **−84%**），桌面/移动常用屏宽直接省 3/4 以上图片流量；`ammonia` 白名单已含 `srcset`/`sizes`。
- **修正 lazy/fetchpriority 冲突**：`crates/render/src/lib.rs` 不再给 `loading="lazy"` 的正文首图追加 `fetchpriority="high"`（封面/首屏 LCP 由主题 `preload` 负责）；宽度/高度防 CLS 与 `decoding="async"` 保持。
- 测试：新增 libwebp 有损/无损（VP8/VP8L、可解码）与 `content_srcset_dims` 单元测试；e2e 新增 srcset/sizes 档位、768w 体积小于 1200w、lazy 图无 fetchpriority 等断言（本地 `PASS=604 FAIL=0`）。

**图片管线优化（第二批）：后台资源内容指纹 + `pagella derived gc`**

- **后台 `admin.css` / `admin.js` 改用内容指纹**：`builtin::admin_asset_version` 对内嵌资源取 sha256 前 8 位，后台布局（含登录页）URL 改为 `?v=<sha8>`（不再用 `APP_VERSION`）；`serve_admin_asset` 缓存键改用内容指纹，且 `v=` 与当前指纹一致时返回 `public, max-age=31536000, immutable`（不带 `v=` 的裸 URL 仍走 1 小时回访）。同版本热修后台 CSS/JS 不再被浏览器旧缓存挡住。
- **`pagella derived gc` 清理孤儿派生缓存**：新增 `media::gc_derived` 与 CLI 子命令 `pagella derived gc [--dry-run] [--keep-days N]`：扫描静态页收集 16 位派生签名，保留被引用文件与最近 N 天内修改的孤儿（`.tmp-*` 不受保护），删除其余；`--dry-run` 只统计不动盘；静态页目录缺失或为空时拒绝清理（避免误删全部）。派生图只是缓存，删掉后下次访问会按原图重新生成。
- 测试：`media::tests::gc_derived_removes_only_unreferenced_orphans`；e2e 新增后台 CSS 指纹 8 位 hex + immutable / 裸 URL 1h、`derived gc --dry-run` 不删、实际清理删孤儿且保留静态页引用的 768w 缓存等断言（本地 `PASS=617 FAIL=0`）。

## [0.9.28] - 2026-12-27

**站点设置：图片压缩档位列出四档（原图 / 无损 / Q90 / Q80）并说明压缩比与效果**

- **后台「媒体与图片」改为四档下拉**：新增站点选项 `media_image_mode`，可选 `original`（原图，不压缩/不派生/不生成上传档位）、`lossless`（无损 WebP：封面派生 + 正文 PNG 无损，JPEG/WebP 正文保留原图避免重编码变大）、`q90`（有损 WebP q90）、`q80`（有损 WebP q80，即原「微损压缩」）；下拉选项及下方说明直接列出各档压缩比参考与画质效果（含 720×405 封面实测 无损 134KB → Q90 28KB → Q80 18.5KB）。
- **默认与兼容**：新站点默认 `lossless`（对应旧开关默认关）；`media_micro_lossy` 旧布尔键保留，读写均双向同步（旧开=Q80、旧关=lossless），`/api/v1/options` 仍接受旧键并映射，也可直接 PUT/POST 新键 `media_image_mode`（非法值 400）。生产环境原本 `media_micro_lossy=1` 的站点升级后自动继续为 Q80，无需迁移。
- **渲染行为**：`media::derived_url` 按档位输出 `ml` 与固定质量（Q90→`q=90&ml=1`、Q80→`q=80&ml=1`、无损→`ml=0`、原图→原 `/media/…` URL）；正文改写：原图不变、无损仅改写 PNG、Q90/Q80 全部非 SVG/GIF；上传尺寸档位：原图不生成、无损 VP8L、有损按档位质量；主题 `image()` 返回 `derived:false` 时 Paper 2 不输出 `srcset/sizes` 与 `imagesrcset`（仅预加载单个原图 URL）。
- **测试**：`media::tests::image_mode_parse_and_effective` 覆盖档位解析与旧键回退；e2e 新增四档 UI 选项/说明、无损正文与档位编码、Q90 派生 URL/VP8、原图不派生/无上传档位、旧键兼容同步断言（本地 572 项全过）。

**后台两步验证（TOTP）绑定页显示二维码**

- `crates/web/src/admin/profile.rs`：待绑定（已输入密码开始启用、尚未确认）时用纯 Rust `qrcode` 把 `otpauth://` URI 编码成**内联 SVG 二维码**（4 模块静区、白底黑模块、无脚本/无外部图片/无第三方服务），直接显示在绑定页；编码失败自动退回原文字密钥流程。
- `crates/web/assets/admin.css`（并重压 `admin.min.css`）：新增 `.totp-setup / .totp-qrbox / .totp-qr / .totp-qrcap / .totp-manual` 两栏布局——桌面二维码在左、说明/密钥/验证码在右，≤639px 改为上下堆叠居中。
- **修复 `otpauth://` 长串撑出横向滚动条**：`.code-line { white-space: pre }` 覆盖了 `.break` 的换行，现补 `.code-line.break { white-space: pre-wrap; overflow-wrap: anywhere; word-break: break-all }`，密钥/otpauth 行在桌面与移动端都落在栏内换行。
- 手动输入方式不变：原有的「密钥」、`otpauth://` 链接和 6 位验证码表单保留在同一区域；API `/api/v1/profile/2fa/enable` 仍返回 `secret` 与 `otpauth_url`，由客户端自行决定是否渲染二维码。

**Paper 2 2.4.3：封面图响应式 `srcset` 与预加载对齐**

- **封面图按视口选图**：`partials/post_card.html` 文章卡片封面输出 `320w/480w/640w/720w` 四档 `srcset` + `sizes="(max-width: 533px) calc(100vw - 32px), (max-width: 765px) 94vw, 640px"`——桌面端按提示最低选 `640w`（不再落到 320/480w，保持清晰度），移动端保留小档省流量；`post.html` 文章页封面输出 `480w/640w/768w/960w` 四档 `srcset`（含桌面双栏 736px 断点）；视觉与裁切规则不变。`image()` 返回 `derived:false`（原图档 / SVG）时不输出 `srcset`/`sizes`，预加载也只保留单个原图 URL。
- **预加载与 `srcset` 对齐**：`partials/head.html` 首页首图/文章封面 `preload as="image"` 同步输出 `imagesrcset` 与 `imagesizes`，避免 preload 固定 720/960w 而 `<img>` 选到别的档位造成重复下载；`sizes` 按 `.page-main`/`.main` 的容器断点（719px 卡片堆叠、1048px 双栏）计算。

**裸机运行环境微优化：现代 HTTP/2 语法、QUIC GSO 与 TLS 后量子混合组**

- `deploy/native/install.sh`：按 Nginx 版本生成 `snippets/pagella-https-listen.conf`——≥1.25.1 使用 `listen 443 ssl; http2 on;`（消除 Nginx 1.26 的 deprecated `listen ... http2` 告警），旧版回退 `listen 443 ssl http2;`；HTTP/3 snippet 在二进制含 `quic_gso` 时追加 `quic_gso on;`；OpenSSL 提供 `X25519MLKEM768` 时生成 `snippets/pagella-tls-curves.conf`（`ssl_ecdh_curve X25519MLKEM768:X25519:P-256;`），否则写注释回退默认曲线。
- `deploy/nginx/nginx-native-https.conf.tmpl`：443 监听改为 include `pagella-https-listen.conf`，并在 `ssl_prefer_server_ciphers off;` 后 include `pagella-tls-curves.conf`；不写死版本相关指令，兼容 Ubuntu 24.04 / Debian 12 / 13。
- 说明：Cloudflare 侧 HSTS（`security_header`）与 `nosniff` 已启用（1 年 / includeSubDomains / preload=false），无需变更。

## [0.9.27] - 2026-12-27

**裸机运行环境：Brotli 与 HTTP/3 自动启用（机制化）**

- `deploy/native/install.sh`：自动检测/安装软件源提供的 `libnginx-mod-http-brotli-filter` / `libnginx-mod-http-brotli-static` 动态模块（缺包或安装失败时回退 gzip）；探测 Nginx 是否带 `--with-http_v3_module`；生成 `/etc/nginx/snippets/pagella-brotli.conf`、`pagella-http3-listen.conf`（`listen 443 quic reuseport;`）与 `pagella-http3-alt-svc.conf`（`Alt-Svc: h3=":443"`），ufw 激活时同步放行 `443/udp`。
- `deploy/nginx/nginx-native.conf.tmpl` / `nginx-native-https.conf.tmpl`：通过 snippets include 使用可选的 Brotli 与 HTTP/3，不写死模块能力，系统没有模块时自动退回 gzip / 无 QUIC；云安全组与本机防火墙需放行 UDP 443 才可公网直连源站用 HTTP/3。
- README 补充裸机模式 Brotli / HTTP/3 支持说明（站点在 Cloudflare 后时浏览器 HTTP/3 由边缘节点提供）。

## [0.9.26] - 2026-12-27

**裸机一键安装：修复路径/权限 bug、正式支持 Debian 13**

- 修复 `deploy/native/install.sh` 的 `SRC_DIR` 在发布包内少回退两级、预检在 `deploy/native/bin/pagella` 找不到程序的问题；版本号改为从发布包目录名/程序 `--version` 自动读取（不再写死显示 0.9.6）。
- 修复 `deploy/native/pagella.service` 的 `ReadWritePaths=/opt/pagella/usr` 与安装脚本实际使用的 `/opt/pagella/resources` 不一致导致的 systemd `226/NAMESPACE` 启动失败；同步清理 `deploy/nginx/nginx.conf.example` 里旧的 `/opt/pagella/usr` 示例路径。
- 裸机安装预检白名单加入 Debian 13（`Ubuntu 24.04 / Debian 12 / 13`）；`deploy/native/get-native.sh` 的默认兜底版本由发布脚本自动同步（本版 0.9.26）。

**修复后台保存文章 / 页面后仍弹「离开此网站？」确认**

- **保存后不再弹 beforeunload 确认**：编辑器此前只在带 `data-confirm` 的表单确认流程里清 `dirty`；点「保存」提交普通编辑表单时 `dirty` 仍为 true，跳转到 `?m=saved` 被浏览器的 `beforeunload` 拦成「离开此网站？系统可能不会保存您所做的更改」。现任何已放行的 `submit`（`#edit-form` 或带 `data-draft-key` 的表单）都会清本地草稿与 `dirty`，取消二次确认时不清；保存成功后正常跳转无弹窗。
- **后台静态资源加版本指纹**：后台布局的 `admin.css` / `admin.js` 链接加上 `?v=<版本>`，避免 `Cache-Control: max-age=3600` 让更新后浏览器仍用缓存旧脚本。

**后台媒体库列表视图改为账本式表格（真列式列表）**

- **列表视图**：`/admin/media?view=list` 从横向网格行改为真正的 `<table class="table media-table">` 列表——左侧固定 32px 小图标，后面按 `图标 / 文件 / 类型 / 尺寸 / 大小 / 操作` 逐列对齐；文件列完整显示路径，大小列右对齐等宽数字，未来非图片媒体在图标位显示类型占位。
- **操作与元数据编辑**：操作列提供「复制 URL / 复制 Markdown / 编辑元数据 / 删除」；点击「编辑元数据」在下一行展开三字段表单（admin.js 切换 active 行并更新 `aria-expanded`），批量模式下使用表头全选复选框（不再重复批量条全选）。
- **窄屏**：列表表格置于 `.table-wrap`，≤899px 在容器内横向滚动，不撑宽页面。e2e 断言更新为表格结构，并修正 `llms.txt` 异步重建等待只检查文件存在导致的竞态（改为等待内容包含 `/hugo-e2e-new/`）。
- **Paper 2 2.4.2：站点图标改为「乱」字印章 Logo**：`themes/paper2/favicon.svg` 换成与顶栏 `logo.svg` 同款的朱砂方底（`#bc2823`，定稿去圆角）+ 纸白「乱」字 + 口底墨黑粗横（原纸白 P + 墨黑底条弃用）；`partials/head.html` 的默认 favicon 链接保持 `{{ 'favicon.svg'|theme_asset }}`（输出 `?v=<sha8>` 内容哈希，换图即换 URL，避免一年 `immutable` 缓存与子主题继承路径问题）。
- **测试：PJAX URL 分类行为回归**：新增 `scripts/check-theme-pjax.mjs`，从两款内置主题的 `theme.js` 与 `theme.min.js` 原样提取 `pjaxUsable` 与 `PJAX_EXCLUDE`，对首页 / 归档 / `.html` / `.htm` / 大写后缀 / 静态文件（JS、图片、svg、txt、xml、sw、manifest 等）/ 排除前缀（admin、search、comment、feed 等）/ 跨站地址共 28 条夹具逐一断言；`scripts/e2e.sh` 自动调用（无 node 的环境跳过，CI 运行）。以后扩展页面后缀或排除前缀必须同步主题守卫与本回归。

**Paper 2 顶栏品牌区放大定稿（36px 直角印章 Logo / 23px 站名）**

- **品牌区与导航层级重排**：`masthead-in` 高 64→68px；`.brand` 20→23px、行高 1.3、`letter-spacing: .015em`、与 Logo 间距 8→12px；`.brand-logo` 30→36px（`header.html` 的 `width`/`height` 同步为 36）；品牌到主导航间距 28→36px；主导航 17→16px、项间距 6→4px、固定胶囊高 34px（`height:34px; padding:0 12px; line-height:1.2`）。配套 `side-sticky top` 80→84px / `max-height: calc(100vh - 100px)`、正文标题锚点 `scroll-margin-top` 84→88px。
- **Logo / favicon 改直角正方形**：`themes/paper2/logo.svg` 与 `favicon.svg` 去掉朱砂底的 `rx="14"`，由圆角方块改为 90° 直角正方形（`#bc2823` 底、白色宋体「乱」与口底墨黑横不变）；重新压缩 `paper.min.css`。

**Paper 2 顶栏站点 Logo 与搜索页精简**

- **顶栏站点 Logo / 自定义品牌 Logo 设置**：`themes/paper2` 顶栏品牌位新增站点 Logo（定稿 36×36，见下文品牌区定稿；新增内置 `logo.svg` 朱砂「乱」字印章图标，默认显示在站点名左侧；字形取 Noto Serif CJK Bold 轮廓，口底墨黑横条加粗至 6 单位（独立平直矩形覆盖，不再用 clip 裁切字形，去掉两侧竖画被染黑形成的突起）——26px 显示约 2.4px，原 1.45 单位仅约 0.6px 几乎看不清；`favicon.svg` 同图）；`theme.toml` 新增图片类设置 `brand_logo`「顶部站点 Logo 地址」（站内路径或完整 URL，留空用内置图标）；`.brand` 改 inline-flex + 8px 间距，`.brand-logo` 尺寸样式同步进 `paper.css` / `paper.min.css`。
- **搜索落地页精简**：`/search/` 无关键词时去掉副标题「大浪淘沙始见金」、说明段落（站内搜索引擎说明与示例链接）及「你也可以在下面的标签中试试运气」标签云区块，仅保留标题 + 搜索框（设置热门搜索时仍显示热词）；对应 `.search-help` 等 CSS 从 `paper.css` / `paper.min.css` 删除。

**Paper 2 2.4.2：整体字号上调（导航 / 侧栏 / 正文）**

- **界面字体普遍放大 1–2px**：`tokens.css` 基准 `body` 14→15px；顶栏品牌 16→18px、主导航 13→15px、移动导航 15→17px、主题菜单 13→14.5px、页脚 12.5→13.5px；配套 `masthead-in` 高 56→60px、品牌 Logo 26→28px、图标按钮 30→32px（svg 16→18px）、导航间距 2→4px / 左距 20→24px / 链接内边距 6px 11px、主题菜单宽 148→160px / 行高 30→32px；`side-sticky top` 72→76px、正文标题锚点 `scroll-margin-top` 76→80px。
- **侧栏**：作者名 16→17px、头像首字 18→19px、简介 12.5→14px、统计数字 16→17px / 标签 12→13px、RSS 与按钮 13→14px（高 34→36px）、区标题 12→13px、近期文章 13→15px / 日期 12→13px、分类 13→15px（行高 30→34px）/ 计数 12→13px、侧栏搜索 13→14.5px（输入与按钮高 34→36px）、目录标题 12→13px / 目录项 13→14.5px。
- **正文与列表**：文章卡片标题 18→19px（加 `text-wrap: balance` 防单字孤行）、摘要 13→14.5px、元信息 12.5→13.5px；文章页标题 32→34px、正文 `.prose` 16→17px（h2 22→24、h3 18→20、h4 16→17.5、h5/h6 14→15.5、pre 13→14、figcaption 13→14）；标签 13→14px（高 30→32px）、分页按钮 13→14px（高 30→32px）、归档（年标题 22→24、行标题 14→15、日期/计数 12→13）、搜索（输入 15→16、结果摘要 13→14、空结果标题 18→20）、评论（作者 13→14、正文 14→15、表单输入 13→14、标签 12→13）、404 / 空状态 / 授权卡等同步放大 1–1.5px，按钮、输入框、标签、分页等高度相应 +2px；`paper.min.css`、`tokens.min.css` 重新压缩（gzip 预算仍达标）。

**Paper 2 2.4.2：顶栏与侧栏当前项改用「朱砂批注」**

- **顶栏导航**：未选中项由 `--muted` 提深为 `--fg2`、字重 400→500（hover 仍浅底色）；当前项 `aria-current="page"` 由浅灰底胶囊改为朱砂文字 + 600 字重 + 2px 朱砂下划线（`::after`，无底色，悬停不覆盖）；品牌与导航间新增 1px 竖分隔线 `.mast-sep`（≤767px 随主导航隐藏），主导航 `margin-left` 36→18px（含竖线后总间距约 31px）；移动菜单当前项同步改为朱砂文字。
- **侧栏分类 / 页面**：模板为当前分类（`widgets.categories`）与当前页面（`side-pages`）输出 `aria-current="page"`；当前项极浅朱砂底（`color-mix(in srgb, var(--accent) 10%, var(--surface))`，回退 `--surface2`）+ 朱砂文字 600 + 朱砂计数，无边框无徽章，hover 仍浅灰底；`paper.min.css` 重压。
- **修复 PJAX 换页后顶栏高亮不跟随**：`themes/paper2/theme.js` 的 `swapPage()` 之前只替换 `main#main` / 侧栏 / 标题等，页头常驻不重绘，导致点其他顶栏菜单后 `aria-current` 仍留在旧项（第二次点击因同路径回退整页刷新才更新）；现按新文档 `.mainnav a[aria-current], .mobile-nav a[aria-current]` 同步当前项的 `aria-current` 并清理旧项（与纸墨主题既有做法一致），`theme.min.js` 重压（gzip 4825B ≤5KB）；浏览器实测点击 归档 / 标签 / 首页 高亮即时跟随、无整页刷新（`window.__pjaxMarker` 保留）。

## [0.9.25] - 2026-12-22

**后台媒体库：新增列表视图与批量管理**

- **后台媒体库列表视图**：`/admin/media` 新增卡片 / 列表视图切换（`?view=list`，默认仍为卡片；切换与翻页保留 `view`）。列表每行展示统一比例缩略图、完整路径（按目录 `/` 保留换行点，完整路径进 `title`）、文件类型 / 尺寸 / 大小，以及复制 URL / 复制 Markdown / 删除操作，并可展开「标题 / 替代文本 / 说明」元数据表单直接保存。非图片媒体（未来的视频或其他文件）回退为类型文字占位（`media-fileicon`）而不是破图；≤899px 操作行折到信息列下方，≤719px/≤479px 元数据表单逐级收窄，390px 实测无横向溢出。
- **后台媒体库批量管理**：工具栏「批量操作」进入 `?batch=1`（默认隐藏勾选框与批量条，和文章 / 评论一致）。卡片视图在缩略图左上角叠加复选框并用选中边框高亮，列表视图首列复选框与选中行底色；支持全选本页（三态）、取消选择、已选计数、默认禁用执行按钮。动作：`clear_meta` 清空所选媒体的标题 / 替代文本 / 说明；`delete` 删除媒体记录、原图与全部派生尺寸并清空内容封面引用，触发 `action.media.deleted`。单次上限 200 项、CSRF 校验、作者只能操作自己上传的媒体（其他项跳过并计入审计），成功后写 `media.batch` 审计；上传 / 元数据保存 / 单条删除 / 批量操作均保留当前 `view` 与 `page`，删除后页码自动夹回有效页。e2e 新增列表渲染、批量清空 / 删除、文件清理、页码夹回与审计断言。

**修复 `.html` / `.htm` 固定链接下 PJAX 预取与客户端换页失效（Paper 2 2.4.1 / 纸墨 1.3.1）**

- **PJAX 固定链接识别**：两内置主题的 `pjaxUsable()` 此前一律拒绝带扩展名的路径；当站点把 `permalink_pattern` 设为 `/{year}/{month}/{slug}.html` 时，文章页与独立页面链接全部被跳过：不自动预取、悬停不预取、点击走整页刷新（实测首页只预取 2 个分类链接，文章链接 hover 无请求，点击后页面内标记丢失并触发整页导航；分类/归档等非 `.html` 链接仍正常 PJAX）。现改为仅对非 `.html` / `.htm` 的带扩展名路径跳过，静态文件仍走整页导航。修复后首页自动预取 2 个分类 + 2 篇文章链接，点击文章保留页面上下文且无整页导航，归档链接控制组正常。e2e 新增两条放行断言。

## [0.9.24] - 2026-12-22

**微损压缩：派生图编码模式纳入签名与缓存键**

- **微损压缩编码模式纳入派生图签名与缓存键**：`/media/derived/...` 派生 URL 新增 `ml=0|1` 参数（1=微损有损 WebP，0=无损 VP8L；非 WebP 恒 0），签名原料改为 `derived|path|w|h|mode|anchor|fm|q|ml=<0|1>`；`render_derived` 按已验签 URL 的 `ml` 编码，不再读站点开关。开启/关闭 `media_micro_lossy` 时分属不同签名与 `data/derived/<sig>.<ext>` 缓存文件、互不串用（修复关闭期间生成的封面无损缓存，在重新开启后仍被命中导致封面一直不压缩的问题）。**旧签名派生 URL（缺少 `ml`、按旧原料签名）一律 403**：部署后需执行 `pagella cache rebuild` 重建静态页，使页面改用新签名 URL；旧 `data/derived/` 缓存文件成为孤儿可清理（新 URL 首次访问按需重新生成）。

## [0.9.23] - 2026-12-22

**微损压缩（WebP q=80）与派生图缓存落盘修复**

- **派生图缓存落盘修复**：`render_derived` 之前把结果写到随机临时名（`<sig>.<时间>.tmp-<随机>`）后 `atomic_write(&tmp, …)`，没有 rename 回 `cache_path`——正式缓存永不落盘，每次回源都重新解码/缩放/编码，还留下 `.tmp-*` 垃圾。改为直接 `atomic_write(cache_path, …)`（自带唯一 tmp + fsync + rename）。
- **微损压缩（站点设置开关，默认关）**：站点设置新增「媒体与图片 → 微损压缩（WebP q80）」（option `media_micro_lossy`，默认 **关**；`/api/v1/options` 的 PUT 白名单同步）。**开启后**：`/media/derived` 的 `fm=webp` 改为有损 WebP（`image-webp::WebPEncoder` + `EncoderParams { use_lossy: true, lossy_quality: q }`，与 `cwebp -q` 同档；此前 `image` facade 只能输出无损 VP8L、URL 的 `q` 无效）；正文站内图片（`<img src="/media/…">`）在页面与 Feed 渲染时改写为 `fm=webp&q=<media.webp_quality>`（按原尺寸 `fit`）的签名派生 URL；上传档位（`-320/-640/…`）改用 `media.webp_quality` 有损编码。**关闭（默认）**全部保持旧的无损行为。`media.webp_quality` 默认值 75 → 80（仅开启时生效）。原图继续原样存档（作为派生母版）。

**媒体库支持 SVG 上传（静态安全校验 + 沙箱 CSP）**

- **SVG 上传**：媒体库 / 上传 API 新增支持 `image/svg+xml`（按根元素 `<svg>` 识别，兼容 BOM、XML 声明、注释与 DOCTYPE，不依赖扩展名）；原文件存储、不重编码、不生成位图档位。尺寸优先取 `width`/`height`（支持无单位与 `px`），缺失时按 `viewBox` 补齐，供正文 `img` 宽高预留与后台媒体库展示；主题 `image()` 遇到 SVG 直接返回原图 URL（不走派生管线）。上传时拒绝 `<script>`、`<foreignObject>`、事件属性（`on*`）、`javascript:`/`vbscript:` URL（含数字字符引用混淆）、`<!ENTITY>` 与 `<?xml-stylesheet?>` 等主动内容；`/media/*.svg` 响应追加 `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; sandbox`（应用、四份 Nginx 模板与 nginx.conf.example 同步），后台文件选择器与上传说明已更新。e2e 新增 10 项断言，并修复 `need()` 断言辅助函数在 `pipefail` 下因 `grep -q` 提前退出触发 SIGPIPE 的偶发误报（改用 Bash 原生子串比较）。

**Paper 2 主题设置扩展（顶栏 / 侧栏 / 页脚可选项）与页面壳断点修复**

- **Paper 2 2.4.0 主题设置扩展**：顶部导航新增「页面（自动展开全部已发布页面标题）」「RSS 订阅」「自定义链接」，页脚右侧新增「页面」「归档」「标签」「搜索」「自定义链接」；首页 / 文章页侧栏新增「标签云」「页面」「归档」「搜索框」「自定义链接」区块，文章页侧栏另可选「最近文章」。新增 `nav_custom_links` / `sidebar_custom_links` / `footer_custom_links` 三个多行文本设置（每行 `显示文字 | 链接地址`），自定义链接仅接受 `/` 站内路径与 `http(s)://`，外链自动 `target="_blank" rel="noopener"`，文字自动转义；所有选项继续用勾选 + 拖拽排序，旧 `sidebar_blocks` 仍向后兼容，页脚左侧版权行与固定 `Powered by Pagella`（带 `app_version`）不可关闭。页面列表通过模板 `query_posts` 读取已发布独立页面，无需新增程序层设置类型。
- **Paper 2 页面壳断点修复**：`.page-main` 自身作为查询容器时无法命中自己的 `@container`（此前桌面双栏实际靠侧栏隐式列宽，侧栏内容变宽会把主列挤成 0；顶栏折叠规则也因缺少祖先容器不生效）。页面壳双栏 / 侧栏吸顶 / 顶栏折叠改用视口媒体查询（≥1048px 双栏、≤767px 折叠），`.main` 内部文章卡片继续按其容器宽度 719px 响应；不给 `.page` 开容器以免困住 sticky。e2e 新增 Paper 2 扩展设置与断点断言。

**Nginx 模板补全 `/media/derived/` 派生图反向代理**

- **四份 Nginx 模板补齐派生图路由**：`deploy/nginx/nginx.conf.tmpl`、`nginx-https.conf.tmpl`、`nginx-native.conf.tmpl`、`nginx-native-https.conf.tmpl` 在 `location /media/` 前新增 `location ^~ /media/derived/` 并反向代理到 `http://pagella`（此前派生图请求落入 `/media/` 静态 alias 返回 404，首页/文章封面按需派生图裂图）。

## [0.9.22] - 2026-12-21

**后台管理界面逐页打磨、批量操作按需进入与主题健壮性（无数据库迁移：schema 保持 11）**

- **后台管理界面逐页打磨**：统一控件高度与层级——工具栏搜索 / 批量 / 每页控件 32px，表单控件与上传按钮 36px，表格行内操作 28px，文件选择按钮统一为站点控件样式；中文段落使用 `text-wrap: pretty` 避免孤字与生硬折行，标题平衡换行；表格统一表头字重、列宽策略、操作列右对齐并改为描边按钮（用户 / 备份 / 修订）；文章与页面编辑页去掉顶栏标题与发布工具条之间的双分割线、缩短页头标题（「编辑文章」「编辑页面」），顶栏「＋ 新建」只在文章 / 页面列表出现并区分「新建文章 / 新建页面」；修订历史表格合并标题 / 摘要 / 字段列、摘要补省略号、操作按钮并排；分类与标签页条目 slug 截断、排序字段与新增表单对齐；个人资料分节重排为 01–05（两步验证 / 安全密钥 / API 令牌），修改密码改为当前密码整行 + 新密码 / 确认新密码双列；登录页底部入口改为两端对齐链接行与说明；仪表盘右栏首块与左栏齐平、评论趋势图加参考线；统一只读 / 禁用 / 复选框 / 焦点状态，更新用户表列宽并为当前登录账号显示禁用态删除按钮。

- **后台批量操作改为按需进入（文章 / 评论）**：默认列表恢复干净布局——不再显示勾选列与批量操作条；工具栏右侧仅留一个低调的文字链接「批量操作」，点击进入 `?batch=1` 批量模式（保留当前 `status`/`q`/`per_page` 筛选），此时才出现勾选列、批量条与「退出批量」链接；退出、翻页、切换标签或提交后回到普通列表。评论列表默认保持原两列作者+正文栅格，仅 `.cm-list.is-batch` 启用三列批量栅格。e2e 断言同步改为「默认干净 + 批量模式可用」并新增筛选保留校验。

- **Paper 2 2.3.1 归档页精简**：归档（`/archives/`、年/月归档）去掉每条文章右侧的缩略图/生成占位封面，`.yg-row` 改为「日期 + 标题」两列紧凑列表（模板、CSS 与图片骨架脚本清理 `yg-thumb`/`yg-gen`），页面明显变短。e2e 新增 2 项断言。

- **PJAX 健壮性（Paper 2 2.3.0 / 纸墨 1.3.0）**：① 点击未命中缓存时页面顶部显示 2px 加载指示条（`html.pjax-loading`，`prefers-reduced-motion` 下静态显示）；② `fetchPage` 加 `AbortController` + 8s 超时（超时/中止自动回退整页导航）；③ 导航代次 `navSeq`：快速连点多个链接时后点优先，旧请求晚到/失败不再改页或跳转（含 `popstate` 后退）；④ 自动预取在 `navigator.connection.saveData` 或 `2g` / `slow-2g` 时跳过（悬停/聚焦/触摸按需预取保留）；⑤ Paper 2 页脚「Powered by Pagella」带上程序版本号（与纸墨主题一致的 `app_version`）；⑥ Paper 2 侧栏作者卡头像由圆形改为 10px 圆角方形。两主题 `theme.min.js` gzip 仍在 ≤5KB 预算内；e2e 新增 10 项断言。

- **后台批量操作 UI/UX 重做（文章 / 评论）**：批量条改为贴近列表的紧凑圆角条（`--surface-2` 底 + 边框，选中后 `is-active` 强调）——空闲态提示「勾选左侧复选框后可批量操作」，执行按钮禁用、取消选择隐藏；勾选后实时「已选 N 项」、执行启用、取消选择出现、勾选行 `is-selected` 高亮、表头全选支持半选；右侧分组下拉（状态 / 排序 / 危险，默认占位「批量操作…」防误触）+「执行」；提交先校验是否勾选/是否选择动作，再弹确认；无 JS 提交由服务端返回「请先选择要执行的批量操作。」；修复批量脚本误嵌在主题排序 IIFE 内导致未初始化的问题（作用域移回外层并关闭排序 IIFE）；表格勾选框改为 28px 点击热区（`.chk`）；修复评论列表三列栅格被勾选列挤乱的问题（`.cm-item` 三列 + 窄屏勾选列与正文同列对齐）；搜索 / 每页条数收进工具栏右侧 `.toolbar-tools` 分组，每页下拉不再撑满整行，「每页显示」缩为「每页」。e2e 新增 11 项断言。

## [0.9.21] - 2026-12-21

**超大文件纯移动拆分（无行为变化、无数据库迁移：schema 保持 11）**

- 拆分 5 个千行以上单文件为职责子模块，全部纯移动（项数 1:1 核对、clippy 0 警告、全仓测试与 E2E 399 项不变）：
  - `crates/web/src/public.rs`（1498 行）→ 入口 387 行（请求令牌/路由过滤/分发）+ `public/pages.rs`（Feed/站点地图/搜索分面/跳转，190 行）+ `public/assets.rs`（主题/分享/媒体/后台资源，513 行）+ `public/comments.rs`（评论判定与提交，432 行）；删除全仓零调用的死函数 `is_post`（58→57 项）。
  - `crates/plugin/src/lib.rs`（1453 行）→ 入口 407 行（宿主上下文/测试）+ `builtin_impl.rs`（官方内置插件，216 行）+ `engine.rs`（插件引擎生命周期与调用，838 行）。
  - `crates/web/src/content_write.rs`（1322 行）→ 入口 668 行（输入类型与主写路径）+ `content_write/helpers.rs`（A3/A4/B4/B5 扩展辅助，662 行）。
  - `crates/plugin/src/process.rs`（1252 行）→ 入口 600 行（单次进程模式与出站校验）+ `process/stream.rs`（常驻工作进程池与回调，490 行）。
  - `crates/render/src/ext.rs`（1035 行）→ 入口 85 行（RenderHooks/类型）+ `ext/shortcodes.rs`（短代码扫描展开，442 行）+ `ext/events.rs`（事件流钩子，160 行）+ `ext/post.rs`（后处理钩子与分块，367 行）。

## [0.9.20] - 2026-12-21

**Paper 2 侧栏两段式吸顶与双套排序、正文图宽高修复（无数据库迁移：schema 保持 11）**

- **正文图宽高修复（渲染层）**：媒体尺寸此前经 thread-local 传入渲染，而渲染跑在 async 请求协程上、跨 await 会换线程，导致查表落空——已发布的站内图没有 `width`/`height`。改为显式经 `RenderHooks.media_size` 传入 `post_process` / `rewrite_imgs`（thread-local 仅作兜底），写入路径（`content_write.rs`、`import.rs`）统一注入；新增渲染层单测 `media_dims_via_hooks_not_threadlocal`。
- **Paper 2 侧栏两段式吸顶**：作者卡静态随滚消失，下方模块整段 `sticky`（top 72px）停住、段内超高内部滚动（隐藏滚动条）；吸顶段用 `overflow-x: hidden` 防横向裁剪。容器查询移到 `.page-main`（`.page` 开 inline-size 容器会困住 sticky），侧栏网格项恢复满行高给 sticky 留滑行程。
- **侧栏排序拆两套（设置页）**：新增 `home_sidebar_blocks`（首页：作者卡、最近文章、分类）与 `post_sidebar_blocks`（文章页：作者卡、目录、相关文章、分类）两个 `order` 控件（勾选 + 拖拽），与旧 `sidebar_blocks` 兼容读取（新键为空时回退旧值）；首页与文章页模块顺序按各自语义渲染，不再共用一套顺序。目录当前项与 `aria-current="location"` 在同一路径切换。
- **目录轨道与竖条**：轨道线用 `--line`，当前项用链接自带左边框 + 负边距盖住轨道（强调色竖条），与属性同步；分类条目去掉负边距外扩，避免撑出吸顶段横向滚动。
- **表格满宽**：`.prose table` 改为 `display: table; table-layout: fixed; width: 100%`（此前块级表格按内容收缩靠左留白）；超宽横滚由 `.table-wrap` 负责；表头用强调色淡底与数据行区分；单元格允许任意位置换行防溢出。
- **首页卡片间隙**：双栏时 `.main` 加 16px 右内边距，封面右缘与侧栏左缘之间留可见间隙（不再 0px 贴死）；卡片与文字区加 `max-width: 100%` 防撑出列宽压侧栏；移动端内边距归零。
- **E2E 预算**：交互 JS gzip 上限 4KB → 5KB（合计 6KB）；新增 Paper 2 同口径断言（CSS gzip 合计、theme.min.js、tokens、字体跳过说明），双主题参数化护栏（`scripts/e2e.sh`，现行 PASS 399 项）。

## [0.9.19] - 2026-12-21

**后台批量操作与列表每页条数、主题预取节流、代码结构整理（无数据库迁移：schema 保持 11）**

- **后台批量操作**：文章 / 页面 / 自定义类型列表新增多选复选框与批量操作（发布 / 改为草稿 / 隐藏 / 待审 / 定时 / 置顶 / 取消置顶 / 删除；页面仅支持发布 / 草稿 / 隐藏），评论列表新增批量通过 / 待审 / 垃圾 / 删除。`Actx::form_multi()` + `parse_pairs_multi()` 支持同名多值字段；`admin.js` 增加全选与未选拦截；服务端校验权限（作者仅可操作自己的内容）、单次上限 200 项、CSRF、审计（`content.batch` / `comment.batch`）、缓存 epoch 与静态页轮换/重建；e2e 新增 27 项断言。

- **后台列表「每页显示 X 条」**：文章 / 页面 / 自定义类型列表（10/20/50/100，默认 20）与评论列表（10/30/50/100，默认 30）工具栏新增 `per_page` 下拉（`data-auto-submit` 改变即提交，保留「应用」按钮兜底）；翻页与状态标签链接自动保留 `per_page`，非法值回退默认值。

- **主题预取节流（Paper 2 2.2.0 / 纸墨 1.2.0）**：PJAX 自动预取改为「只观察正文区 `main` 内进入视口的链接 + 预算 6 个 + `requestIdleCallback` 延迟启动（空档后再预取）」，不再在页面加载后立刻并发预取 13 个链接（约 65 KB）；悬停 / 聚焦 / 触摸的按需预取不变。主题 CSS 再用 clean-css `-O2` 压一道（paper.min.css 28,949 → 28,856 B、tokens.min.css 4,383 → 4,364 B）。

- **全自动发版与 CI 增强**：`scripts/release.sh <版本> --ci`（本地只做版本 bump + CHANGELOG 检查 + commit + tag，然后 `git push origin HEAD v<版本>`；测试、构建、打包、GitHub Release 与镜像全部由 GitHub Actions `release.yml` 完成）。`release.yml` 镜像构建后推 **GHCR**（`ghcr.io/izyw/pagella:<版本>` 与 `latest`，用内置 `GITHUB_TOKEN`，零配置）；配置 `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` secrets 时同时推 Docker Hub（版本 + `latest`）；`scripts/docker-build.sh` 推送时同步 `latest`；`ci.yml` 支持手动 `workflow_dispatch`。

- **代码结构整理（纯移动重构，行为不变）**：把历史超大单文件按职责拆成子模块——`repo.rs`（3,821 行）、`admin/content.rs`（3,222 行）、`admin/mod.rs`、`render_public.rs`、`web/lib.rs`、`api.rs`、`api_admin.rs`、`import.rs`、`theme/lib.rs`、`cli/main.rs` 等；并抽取 `content_write()`（611 → 367 行）与 `ThemeEngine::build_runtime()`（537 → 49 行）的阶段助手。公开 API / 数据库 / 主题接口均无变化；`cargo clippy --all-targets -- -D warnings` 保持 0 警告，e2e 基线 395 项全过。

## [0.9.18] - 2026-12-21

**工程化与主题生态收尾（数据库迁移 schema 10 → 11：新增 search_stats 表）**

- **CI 门禁（新增 `.github/workflows/`）**：`ci.yml` 在 push main / PR 上跑 `cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、构建 release 二进制并跑 `scripts/e2e.sh`；`release.yml` 在推送 `v*` tag（或手动 workflow_dispatch）时构建 x86_64 二进制、打包源码/二进制包、生成 Release notes 并创建/更新 GitHub Release，若配置了 `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` secrets 则额外构建推送 Docker 镜像。
- **`scripts/release.sh` 增强**：版本号一处同步（Cargo.toml + Cargo.lock + README.md + deploy/docker/dockerhub-pagella.md）；非 x86_64 开发机自动用 Docker 容器（rust:1-bookworm + cross sysroot）交叉编译；打包后自动生成 `dist/RELEASE_NOTES-v<版本>.md`（新增 `--notes <版本>` 独立模式）；新增 `--gh-release` 选项创建/更新 GitHub Release；`UPGRADE.md` 缺新版本段时提示；`release.sh` 不再经 `pack.sh` 隐式构建 Docker 镜像（改用 `--docker` 显式触发）。
- **clippy 全量清零**：清掉 25 个文件的 ~120 条 clippy 警告（自动修复 + 手工处理 `too_many_arguments` / 私有接口 / 文档缩进 / 冗余调用等，另删除两个未使用的死函数 `render::post_process` 与 `render::ext::char_at`）；`cargo clippy --workspace --all-targets -- -D warnings` 现在零警告。
- **备份轮转**：`pagella backup --keep N` 只保留最近 N 份 `blog-*.db` 备份（按修改时间；`pre-migrate-*` / `pre-restore-*` 手工留底不动）；后台「立即备份」同样保留最近 14 份；两个一键安装脚本的每日定时任务改为 `backup --keep 14`。新增 `core::util::prune_backups` 与单测。
- **站点描述与副标题**：`pagella install` / 一键安装脚本（native 与 Docker `.env` 的 `PAGELLA_INIT_SITE_DESCRIPTION`）新增站点描述可选项与交互提问；新增独立的「副标题（tagline）」设置（后台 → 设置 → 「副标题（tagline）」，option `site_tagline`）——模板上下文 `site.tagline` 优先取它、未设置时沿用站点描述（兼容旧行为）；两内置主题的 `og:description` / `meta description` 与 RSS 频道 `<description>` 在站点描述为空时回退到 `site.tagline`。
- **设置 API 改为 PATCH 语义**：`PUT/PATCH/POST /api/v1/themes/{slug}/settings` 只更新请求体里出现的键，未出现的键保持原值（旧行为会清空缺省键）；`null` 清空（bool 置 `"0"`）、支持 `s_<key>` 前缀、未知键忽略并在响应 `ignored` 返回；响应含 `updated`；`docs/api-dev.md` 已更新。
- **主题资产热路径缓存**：`ThemeEngine` 按 slug 缓存父主题名（`parent_of`），`/assets/themes/<slug>/…` 改走 `ThemeEngine::asset_path()`（不再每请求读 theme.toml）。
- **开源工程文件**：新增英文 `README.en.md`（中文 README 顶部互链）、`CONTRIBUTING.md`、`SECURITY.md`（漏洞私下报告流程与范围）。
- **页面缓存可配**：页面 HTML 的 `Cache-Control` 的 `max-age` 可通过 `[cache] page_max_age_secs` 配置（默认 60，`0` = `no-cache`；环境变量 `PAGELLA__CACHE__PAGE_MAX_AGE_SECS` 亦可），用于缩短新发布 / 新评论在 CDN 边缘（如 Cloudflare）的可见性延迟；`config.example.toml` 已加说明。
- **后台资源精简**：后台 `admin.css` / `admin.js` 改为内嵌压缩产物（`admin.min.css` / `admin.min.js`；源文件保留，页面 URL 不变）。
- **文档补全**：`docs/plugin-dev.md` 新增「安全模型与权限边界」（进程插件无沙箱、宿主施加的边界与运维建议）；新增 `docs/ARCHITECTURE.md` 架构总览；修正 `docs/theme-dev.md` 里过时的 `theme_version` 提法。
- **搜索热词统计**：新增迁移 `0011_search_stats.sql`（`search_stats` 表；**数据库 schema 10 → 11**，启动自动迁移）——搜索页在服务端渲染时累计搜索词（空词 / 超过 64 字符不记；缓存命中与静态页不重复计），后台**仪表盘新增「搜索热词 Top 10」**区块（`repo::search_stats_record` / `repo::search_stats_top`）。主题的「热搜词」设置仍可手填覆盖显示。

## [0.9.17] - 2026-12-21

**主题开发生态完善：子主题资源沿父主题目录链查找、`[[settings]]` 沿目录链合并、`theme new` 修复、`slug` 必须与主题目录名一致（无数据库迁移：schema 仍为 10）**

- **子主题资源继承**：`/assets/themes/<slug>/…` 现在先在子主题目录找，找不到再沿父主题目录链查找（`crates/theme/src/lib.rs` 新增 `resolve_theme_asset()`，拒绝 `..`、绝对路径、空段与非法 slug）。子主题无需复制父主题的 CSS / JS / 字体 / 图标，在子主题目录放同名文件即覆盖（`?v=` 版本哈希随子主题文件变化）。
- **子主题设置合并**：新增 `ThemeEngine::merged_settings(slug)` / `merged_setting_defaults(slug)`——沿目录链「先父后子」合并 `[[settings]]`，同名 `key` 由子主题定义覆盖（留在父主题原位置），子主题新增项追加在后。`build_runtime` 的默认值、后台「主题设置」页与保存 handler、模板里的 `settings()` / `has_setting()`、设置 API（`GET/POST /api/v1/themes/{slug}/settings`）全部改用合并结果：激活子主题后父主题的设置项正常展示与保存（值存各自命名空间 `theme.<slug>.<key>`，继承的是声明与默认值，父主题已保存的覆盖值不自动带入）。
- **`theme new` 修复**：生成的 `theme.toml` 之前漏改顶层 `slug`（新建主题仍写 `slug = "default"`，与默认主题在 `theme list` / 后台里撞名）；现在同时改写 `slug` / `name` / `description`，并按等号前的键名精确匹配，不会误改 `settings` 区里 `key = "slug"` 之类的行。
- **`slug` 校验**：`theme check` / `theme activate` 新增「`theme.toml` 的顶层 `slug` 必须等于主题目录名」校验，不一致直接报错并提示改法；`theme list`、`discover()` 与 `GET /api/v1/themes/{slug}` 的 `slug` 一律取目录名，清单写错也不会撞名或指向错误主题。
- **主题文档补全（`docs/theme-dev.md`）**：新增「从脚手架开始（推荐）」小节（`theme new` / `theme check` / `theme activate` 三步）；子主题段落补「资源继承」「`slug` 规则」「设置合并」；新增**可选模板 `tags.html`** 说明（提供它 `/tags/` 才渲染标签云页，写明 `tags[]` / `tag_total` / `page.kind="tags"` 等完整上下文，未提供时 `/tags/` 返回 404）；`order` 设置类型补模板循环示例；第 5/6 节明确 `examples/theme-mini` 是独立最小样板（`parent = ""`、不依赖内置主题），照文档从零写 11 个必需模板也可行、`parent` 非必填。
- **`examples/theme-mini`**：新增最小 `tags.html`（标签云），示例主题在 `/tags/` 不再 404。
- **测试**：新增 4 个单元测试——`pagella-theme` 的子主题资产沿父链解析与越界拒绝、`slug` 不一致校验 + `discover` 按目录名、子主题设置合并顺序/覆盖/默认值与模板渲染；`pagella-cli` 的 `theme new` 清单改写。

## [0.9.16] - 2026-12-21

**两个内置主题统一上「预取 + 客户端路由（PJAX）」；Paper 2 图片与配色收尾；主题设置新增勾选 + 拖拽排序控件（无数据库迁移：schema 仍为 10）**

- **客户端路由换页（两内置主题）**：`theme.js` 新增 PJAX——页面加载后视口 180px 内、悬停/聚焦/触摸的站内链接提前 `fetch` 成 HTML 进内存缓存（预算 30、LRU 30 条）；点击站内链接不再整页重载，只替换内容容器、同步 `<title>` / canonical / og:url / 导航当前项，`pushState` 改地址栏、`popstate` 还原并恢复滚动；排除 `/admin` `/comment` `/search` `/feed` `/api` `/assets` `/media`、带查询参数与外链，取页失败自动退回整页导航。两主题的 `<script type="speculationrules">` 已移除（点击被 JS 接管后原生预取只会重复下载）。
- **默认主题「纸墨」1.1.0**：`theme.min.js`（9.6KB / gzip 3.7KB）承载主题切换 + PJAX + RUM + 原 `post.js` 的页面级功能（代码块复制、评论表单校验、`_ts`、`reply_to`、正文图片淡入，换页后幂等重跑；`post.js` 留兼容占位不再被引用）；换页时自动补挂目标页额外的 `post.css` 并用构造样式表（`adoptedStyleSheets`）应用 `post-critical.css`；`sw.js` 升 `pagella-shell-v2`，带 `X-Requested-With: pjax` 的请求不经过 Service Worker；新增设置项「站点图标（favicon）」「收集真实用户性能样本（RUM，默认开）」。
- **Paper 2 2.1.0**：
  - 配色对齐纸墨（颜色令牌、代码高亮 `--hl-*`、favicon、`theme-color`、`THEME_COLORS`），与后台界面统一；新增设置「强调色覆盖」`accent_color`；
  - **无封面文章的自动预览图**：首页卡片与归档页按 `post.id % 6` 取 6 种纸墨色调渲染内联 SVG 首字封面（零请求、亮暗自适应；设了真实封面 `cover_media_id` 时仍优先真图）；
  - **侧栏 sticky**：≥1000px 时首页与文章页整个侧栏固定在顶部 72px（超高时内部滚动、隐藏滚动条）；
  - 修复：`/search/`（无关键词）500——模板误用字符串方法 `hots.split` 与不存在的 `urlencode` 过滤器（改用 `split` 过滤器与直出文本，搜索表单与链接统一 `/search/?q=`）；TOC 滚动高亮改为按滚动位置计算（锚点跳转 / 滚到底 / 短文章都准），轨道线用 `--line2`；翻页条贴住最后一张卡片分割线（`.pagination` 加 `margin-top: 24px`）；后台主题设置页新增「站点图标（favicon）」设置；旧版同名设置键（`theme.paper2.show_author` 等）残留值会覆盖新默认值的问题（新设置键改名避开，旧键自动忽略）。
- **主题设置新控件类型 `order`（勾选 + 拖拽排序）**：`theme.toml` 里 `type = "order"` + `options = [{ value, label }]`，后台渲染成可勾选的列表、按住「⋮⋮」拖动排序，保存为逗号分隔的已选值（顺序即显示顺序）；`crates/theme` 白名单、后台表单渲染、`admin.js` 拖拽/同步与 `admin.css` 同步更新。
- **Paper 2 主题设置扩充**：`nav_items`（顶部导航显示的项与顺序）、`sidebar_blocks`（侧边栏区块与顺序：作者卡 / 最近文章 / 分类 / 目录 / 相关文章，首页与文章页按各自适用项渲染）、`footer_items`（页脚右侧链接项与顺序）三处勾选 + 拖拽；保留卡片级开关（封面 / 摘要 / 字数）、强调色覆盖、favicon、许可、赞助、热搜词等。
- **后台精简「导航与小工具」**：启用 Paper 2 时后台侧栏隐藏该入口，直接访问 `/admin/layout` 会提示到主题设置里配置；默认主题「纸墨」仍保留该模块。
- 其它：移除源码注释与文档中的第三方站点字样；`scripts/e2e.sh` 断言随新口径更新（`theme.min.js` gzip ≤4KB、无 `speculationrules` 残留、`theme.min.js` 200 / br 压缩）。

## [0.9.15] - 2026-12-21

**Paper 2 全新主题（现代双栏文章流）+ HTML 压缩 + RUM 性能观测（数据库迁移 schema 9 → 10）**

- **Paper 2 完全重做**：新模板、样式与脚本。设计语言与版式如下（米白纸面 / 近黑暗色双主题、系统字体零外部请求、容器查询断点 1000/719px、双栏文章流 + 悬浮侧栏 + 作者卡 + 目录/相关文章、归档时间线、标签云总览页 `/tags/` 支持按数量/按名称排序、搜索页热词与标签云、404、评论区与表单）；主题设置项重写（作者名/签名/头像/外链按钮/许可协议/版权声明/热搜词/赞助文案/`rum_enabled`）。
- **首屏与加载策略**：tokens/paper 两枚 CSS 经 clean-css 压缩（min 后 gzip 约 1.6KB + 5.3KB；源文件保留）、`theme.min.js`（esbuild）；脚本用 `preload as=script` + 动态插入 `async` 加载；首图 `preload` + `fetchpriority=high`；图片骨架宽高比容器 + 灰底，`load` 后等 `decode()` 完成才撤（不透明淡入、不推迟 LCP）。
- **CLS 防护**：主内容布局改用 CSS Grid 固定列 + 0 高占位项 `.sb-hold`，避免浏览器分片解析 HTML 时主列先铺满整行再回缩。
- **HTML 压缩**：模板渲染出口统一走保守档压缩（折叠普通文本节点空白、删注释；`pre/textarea/script/style/code/kbd/samp` 字节级原样保留，`a <b>` 行内间距不粘连）。
- **RUM 真实用户性能监测**：公开端点 `POST /_rum`（每 IP 120/分、≤2KB、非法静默 204，只存路径与毫秒数）；`GET /api/v1/rum/summary?days=7`（管理员令牌）返回 TTFB/FCP/DCL/Load 的 count/p50/p75/p95 与 top_paths。主题设置 `rum_enabled`（默认开）控制前端 `sendBeacon` 上报；样本保留 30 天。
- **主题数据与路由补齐**：`site_stats` 主题函数（文章/分类/标签/总字数）、`theme_card` 增加 `cover`/`cover_url`/`word_count`、全站标签页路由 `/tags/`（`Route::Tags`，主题提供 `tags.html` 时启用）、分页 `first_url`/`last_url`（模板可渲染 `1 … N`）。
- **修复**：`chunk_story` 在写路径被重复调用时（`content_write.rs` / `import.rs` 先拆旧包裹的写法有误）每块多输出一个 `</div>`，解析后 `</article>` 提前关闭导致文章页 DOM 错位（桌面侧栏掉出主容器、页面偏宽 8px）。新增 `unwrap_story()` 按 div 嵌套配对拆包并让 `chunk_story` 幂等，附回归测试 `story_chunking_is_idempotent`。
- **数据库**：schema 10，新增 `rum_samples` 表（只增不改，启动时自动迁移）。

## [0.9.14] - 2026-12-20

**页脚署名收归程序所有（无数据库迁移：schema 仍为 9）**

- **删除可改的署名设置**：两个内置主题（`default` 纸墨、`paper2`）的 `theme.toml` 不再有 `footer_text`（页脚文字）选项，后台主题设置页里该项消失，站长无法再改写或删掉软件署名。此前存量设置值直接失效忽略。
- **署名固定为完整程序名 + 版本号**：页脚统一显示「由 Pagella X.Y.Z 驱动」（链接到开源仓库），版本号由程序在渲染时注入（模板变量 `app_version`，只读、随二进制走），与 `--version` 同源，升级即自动更新，不会再显示过期版本。
- **注意**：自定义子主题若覆盖了 `partials/footer.html`，请同步改成固定署名、不要读取 `footer_text`（该键已不存在，继续读取会得到空值）。

## [0.9.13] - 2026-12-20

**导航预取 + 第二代皮肤 Paper 2（骨架）+ 脚本加载策略（无数据库迁移：schema 仍为 9；内置主题渲染标记变化，升级后请重建静态页）**

- **列表页预取**：内置主题的 Speculation Rules 新增一条 `prefetch`（`eagerness: conservative`：浏览器空闲时预加载列表页链接指向的页面资源），与既有 `prerender: moderate`（悬停预渲染整页）并存。未赶上悬停预渲染的点击也更快；排除 `/admin/*`、`/comment/*`、`/search*`、`/feed/*` 不变。预取按悬停触发，落点仍是浏览器原生规则，不引入框架软导航。
- **第二代皮肤 Paper 2（骨架）**：新增内置主题 `paper2`（仓库根 `themes/paper2/`，与默认主题 `default` 并存、互不影响）。设计取向：简约大气、纸与墨；以单栏/双栏可切换为骨架（主题设置 `layout_mode`：单栏居中 / 双栏含侧栏），高度可自定义（强调色、版心宽度、正文字号、行高、暗色开关、页脚文字等设置）；首屏内联关键样式 + 阻塞外链全文、图片宽高与骨架、长文分块、悬停预渲染 + 空闲预取、Service Worker 回访秒开。与默认主题同一套加载口径，仅视觉与布局骨架不同，方便第三方在此地基上换肤。
- **脚本加载策略**：内置脚本统一改 `async`——`theme.js`、`post.js`（内置主题）与内置插件 `code-copy` 都是单一作者统一维护、无顺序依赖，异步执行省去顺序等待。第三方插件/脚本保持 `defer`（按文档顺序执行，避免未知的顺序依赖竞态）。判定标准：谁维护谁负责——内置组件按 async 统一管理，外来脚本默认 defer 保安全。
- **测试**：E2E 新增断言（预取规则存在、内置脚本 async、第三方 defer 模板不变、Paper 2 关键资源可访问）；全仓测试与官方 E2E 全过后发版。

## [0.9.12] - 2026-12-20

**首屏体验优化第二轮（五篇性能文实践落地；无数据库迁移：schema 仍为 9；`RENDERER_VERSION` 0.1.5 → 0.1.6 触发存量重渲）**

- **去掉重复样式引用**：主题 `paper.css` 此前既被 `preload` 预加载、又被正式阻塞引用（同一文件在 HTML 里出现 2 次）。本版删掉预加载那条，只留一份阻塞引用。首屏少一轮重复解析与可能的闪跳。
- **长文分块跳过屏外布局**：渲染层按 `h2` 把正文切成 `<div class="story">` 块，主题给 `.story` 加 `content-visibility: auto; contain-intrinsic-size: auto 800px`。屏外区块不计算样式与布局，长文首屏少等一截；不支持的浏览器自动忽略。
- **图片骨架占位**：正文图片容器加骨架灰底，图片 `load/decode` 完成后淡入（`post.js` 渐入 + CSS 1.2 秒兜底动画，无 JS 也能显示）。与 0.9.11 的宽高属性叠加：宽高预留高度防跳动，骨架灰消除白块观感。
- **字体收尾**：核对两处 `@font-face` 均已带 `font-display: swap`（本版予以确认）；继续保持子集字体合计 ≤60KB 的预算。
- **静态页空白压缩**：Tier 0 落盘时合并标签间空白，`<pre>/<code>/<script>/<style>/<textarea>` 内部原样保留。动态渲染路径不受影响。
- **明确不采用的做法**：HTTP/2 Server Push（浏览器已弃用）、零内联全外链（作者本人后来已加回内联关键样式）、PJAX 软导航（需双套渲染，与本程序架构冲突；已有预渲染 + SW 覆盖同类收益）。
- **测试**：新增单测覆盖分块、空白压缩与脚本保留；E2E 新增断言（paper.css 不重复、字体 swap、分块与懒加载）；全仓测试与官方 E2E 全过后发版。

## [0.9.11] - 2026-12-20

**修复 0.9.10 目录调整遗留：主题/插件静态资源 404（评论区无样式）+ 首屏体验优化（无数据库迁移：schema 仍为 9；`RENDERER_VERSION` 0.1.4 → 0.1.5 触发存量文章重渲）**

- **评论区无样式修复（P0）**：0.9.10 把运行目录 `usr/` 改名为 `resources/` 后，Nginx 四份模板（`deploy/nginx/*.tmpl`）的主题/插件 `alias` 仍指向 `/opt/pagella/usr/...`，导致 `paper.css`、`post.css`、`theme.js`、`post.js` 与插件资源全部 404。文章正文靠内联关键 CSS 顶着、评论区样式全在外部文件里，所以评论表单裸奔。本版把四份模板的 alias 全部改到 `/opt/pagella/resources/...`，并同步后台提示文案与源码注释里的旧路径表述。回归保障：E2E 已有“应用直连”静态断言，本版另在发版验证中加经 Nginx（18443）直测 CSS/JS 200。
- **CSS 改阻塞加载（“无内联、双文件阻塞”取舍）**：原 `media="print" onload` 异步写法首屏靠内联关键 CSS 顶着、完整样式晚到就闪变/裸奔。本版把主题 `paper.css`/`post.css` 与内置 `code-copy.css` 全部改为普通阻塞加载（gzip 后分别约 4.4KB / 1.9KB / 0.3KB，阻塞成本可忽略），去掉重复引用；内联关键 CSS 保留作首帧兜底。
- **图片宽高预留**：Markdown 渲染时按站内媒体路径预查尺寸表，给缺宽高的 `<img>` 自动补 `width`/`height`（媒体宽高在上传时已入库），浏览器据此计算 `aspect-ratio` 预留高度，消除图片晚到时的布局跳动（CLS）。外链图片、已手动写宽高的图片不受影响；覆盖后台保存与导入两条写路径，`RENDERER_VERSION` 升级后存量文章在下次静态重建时统一补齐。
- **测试**：`cargo test --locked --workspace` 全过（含新增图片宽高回归）；`scripts/e2e.sh` 同步断言无异步 CSS 残留；发版时另验博客机经 Nginx 的主题 CSS/JS 全部 200。

## [0.9.10] - 2026-12-20

**目录结构调整（无数据库迁移：schema 仍为 9；运行目录 `usr/` 改名 `resources/`，仓库布局重组）**

- **运行目录**：安装根的 `usr/` 改名为 `resources/`，内部分层不变（`resources/themes/` 全部主题母文件夹、`resources/plugins/` 全部插件母文件夹，默认主题仍在 `resources/themes/default/`）。旧版 `usr/` 在首次启动时自动搬入 `resources/`（同名保留新版），空旧目录自动删除；数据库中主题 slug `default` 不变。Docker 数据卷同步改名 `pagella_resources`（旧卷数据可用容器 `cp -a` 一次性拷贝，详见 `UPGRADE.md`）。
- **仓库/发布包布局**：根目录只留文档与清单（`README.md`、`CHANGELOG.md`、`UPGRADE.md`、`LICENSE`、`Cargo.toml`/`Cargo.lock`、`Dockerfile`、`docker-compose.yml`）；部署脚本收口到 `deploy/docker/`（Docker 一键安装、镜像说明、入口脚本）、`deploy/native/`（裸机 install/uninstall/get-native、示例配置、systemd 单元）、`deploy/nginx/`（全部 Nginx 模板与示例）；源码根 `usr/` 拆为顶层 `themes/`（默认主题）与 `plugins/`（内置插件清单），编译时一起嵌进二进制，发布包内同步保留 `themes/`、`plugins/` 与源码对照。一键命令同步更新：`deploy/docker/get.sh`、`deploy/native/get-native.sh`。
- **风险处置**：二进制内嵌改为双根收集（`themes/`、`plugins/` 分别加前缀），生成清单仍按 `themes/...`、`plugins/...` 释放；`pack.sh` 两套打包清单（源码包与二进制包）同步更新并实测解包冒烟；Docker 构建上下文新增 `.dockerignore` 只收源码；旧 0.7.3 数据目录与 0.9.x `usr/` 两条老路径都保留自动搬家；写死路径的脚本（打包、发布、E2E、一键安装）全部同步并逐一语法检查。
- **测试**：`cargo test --locked --workspace` 全过（含主题/插件释放与保留用户修改的回归路径）；发布包构建冒烟通过（目录结构、校验和、Nginx 模板路径齐备）。

## [0.9.9] - 2026-12-20

**WebAuthn / 通行密钥登录（YubiKey、Windows Hello、手机通行密钥；数据库迁移 schema 8 → 9，新增独立依赖 webauthn-rs 0.6.3）**

- **安全密钥绑定**：在「个人资料 → 安全密钥」绑定 YubiKey / 平台认证器 / 同步通行密钥（须当前密码复验，每人最多 10 枚）。凭据存入新表 `webauthn_credentials`（迁移 `0009_webauthn.sql`，启动自动执行并留迁移前副本）；同一凭据不能绑两个账号，删除用户级联清除其凭据。注册/登录状态只存在进程内存（5 分钟过期），重启失效需重新完成半路仪式（已绑定凭据不受影响）。
- **登录第二步**：优先级 TOTP → WebAuthn → 邮箱验证码。已绑定凭据的账号密码通过后跳 `/admin/webauthn`，浏览器调起密钥完成断言才发会话；未绑定账号行为完全不变。断言票据用独立 cookie（`__Host-webauthn`）+ 专用签名载荷（`webauthn:` 前缀），与 TOTP/邮箱验证码票据互不可冒充；登录挑战限频 10 次/15 分钟，状态一次性作废防重放，计数器推进按 webauthn-rs 的 `update_credential` 回写。WebAuthn 要求安全上下文：必须以 https 站点地址访问（RP ID/Origin 取站点网址 `site_url`，其次 `server.public_url`）。
- **API**：`GET /api/v1/profile/webauthn` 列表、`POST /api/v1/profile/webauthn/register-begin`（须密码，返回浏览器 options）、`POST /api/v1/profile/webauthn/register-finish`（`credential` 为 attestation 的 JSON）、`POST|DELETE /api/v1/profile/webauthn/{id}/delete` 删除自己的凭据。begin 返回的 options 里 challenge/user.id 等为 base64url 串，前端脚本负责转成 Uint8Array 并把 attestation/assertion 转回 JSON（页面已内置该转换）。
- **文档**：`docs/api-dev.md` 第 6 节把 YubiKey/WebAuthn 段更新为已落地说明（含 https 前置、优先级与票据隔离）。
- **测试**：`cargo test --locked --workspace` 全过（含新票据互不可冒充断言）；隔离站用 Chromium 虚拟平台认证器实测全流程通过：密码直登 → 个人页绑定 → 退出后密码登录跳安全密钥页 → 虚拟认证器断言登录成功 → 删除凭据 → 密码直登恢复。实体 YubiKey 真机验证仍建议上线前做一轮（USB/NFC 与主流浏览器）。

## [0.9.8] - 2026-12-20

**API 管理面全量补齐 + 邮箱验证码登录（无数据库迁移：schema 仍为 8；`security.login_email_code` 默认关闭）**

- **API 管理面（第二轮）**：新增模块 `crates/web/src/api_admin.rs` 并在统一分发处按路径接管。`GET /api/v1/dashboard`、`GET /api/v1/audit`、`GET /api/v1/search`、`GET /api/v1/health`；主题 `themes` 全套（列表/上传 zip（base64）/详情/激活/删除/文件读写/设置读写）；插件全套（列表/上传/启停/设置/卸载/扩展页 `ext`）；`layout/menu` + `layout/widgets`；工具 `tools`（备份列表/摘要/下载/恢复（须密码复验、恢复前留底失败中止）、导出、导入（`data_base64`/`data`）、重建、清缓存、检查更新）；个人安全 `profile`（资料读写、自助改密须旧密码、TOTP 开启/确认/关闭（开启与关闭须密码复验、确认返回恢复码））；`DELETE /api/v1/posts/{id}/revisions/{rid}` 删除历史修订。全部复用后台原校验与副作用（生命周期钩子、写路径过滤器重放、备份恢复事务、导入解析），管理员一把 key 即可永不打开后台完成全部操作。
- **邮箱验证码登录**：新增站点级开关 `config.security.login_email_code`（默认关闭）。未启用 TOTP 的账号密码通过后向账号邮箱发 6 位码（10 分钟有效、错 5 次烧毁、重发冷却 60 秒、验证限频），只存 HMAC 哈希（进程内存、与 TOTP 票据隔离）；邮箱为空/SMTP 未配/发送失败时失败关闭（拒绝登录并审计，不在网页显示验证码、不降级为仅密码）；开关关闭时保持原密码直登行为。TOTP 路径不变且优先级最高。
- **文档**：`docs/api-dev.md` 新增 2.10 管理面全量接口表与登录安全一节（含 YubiKey/WebAuthn 前置条件与验证清单：WebAuthn 整套能力约下一版真机验证后上线，避免未验证锁死管理员）。
- **测试**：`cargo test --locked --workspace` 全过；隔离实测第二轮 API 44 项（权限分段、密码复验、主题/插件启停、布局保存、备份恢复、导入导出往返、个人改密、TOTP 全流程、修订删除、未登录 401）全过；既有邮箱验证码隔离实测 6 项全过。

## [0.9.7] - 2026-12-20

**JSON API 全面开放：用户完整管理、免登录公开只读、令牌自助管理（无数据库迁移：schema 仍为 8，主题接口 1 / 插件接口 1 不变，原鉴权接口行为完全不变）**

- **用户完整管理（仅管理员）**：新增 `GET/POST /api/v1/users`、`GET/PATCH|PUT/DELETE /api/v1/users/{id}`、`POST /api/v1/users/{id}/password`，与后台页面共用全部校验（登录名规则、弱口令拒绝、邮箱查重、至少保留一名启用管理员、不能改自己角色/停用或删除自己）与插件事件；改密/停用/删除即踢该用户全部会话并撤销其令牌（自己改密保留当前令牌）。列表与详情不回密码哈希与 TOTP 密钥。
- **免登录公开只读接口**：新增 `/api/v1/public/site|posts|posts/{id}|posts/{id}/comments|metas|metas/{id}`（每 IP 每分钟 300 次）。只暴露已发布且未设访问密码的内容（含渲染后 `html` 与 Markdown `text`）、已通过评论（不回邮箱/IP/UA）与站点公开信息；草稿/隐藏/定时/密码保护内容一律 404。方便聚合客户端、小程序与第三方程序免登录读取。
- **令牌自助管理**：新增 `GET/POST /api/v1/tokens`、`DELETE /api/v1/tokens/{id}`（需当前令牌；新建须带当前账号密码复验，明文只返回一次）。脚本可自助轮换、分离权限。
- **文档**：新增开发者指南 `docs/api-dev.md`（两套接口的令牌获取、限流与错误码、全部端点表、curl 与 Python 标准库示例、常见问题），README 的 JSON 接口一节同步更新并挂链接。
- **实现说明**：新接口走独立模块 `crates/web/src/api_ext.rs`，按路径在统一分发处判定归属，posts/comments/media/metas/options/types/ext/me 仍走原主模块，行为与限流/鉴权不变。
- **测试**：`cargo test --locked --workspace` 全过；隔离实测 32 项（公开读取/草稿 404/评论脱敏/用户 CRUD 与守卫/令牌自助与撤销立即失效）全过；仓库端到端回归 `scripts/e2e.sh` **PASS=351 FAIL=0 SKIP=0**。

## [0.9.6] - 2026-12-20

**安全与可靠性审计修复全量落地：插件出站隔离、图片预检、保存不再吞错、原子落盘、TOTP 防重放、性能批量化与增量重建（数据库迁移 schema 7 → 8；新增配置 `server.trusted_proxies` 与 `database.write_lock_timeout_ms`；删除从未生效的 `security.csrf` 死配置）**

- **安全**：插件宿主回调三条出站路径统一过白名单并在解析后钉死 IP 连接，默认拒绝私网/回环/链路本地/云元数据（显式把域名写入 `plugin.http_allow` 可作本地例外）；`filter.content` 输出在保存、导入、重放三条写路径上统一强制二次清洗（`a` 标签允许 `target` 属性以保留官方示例插件的外链新窗口行为）；TOTP 增加时间步原子认领防重放，密钥改 `v1:` 加密格式存储（旧明文一个版本周期内兼容读、登录成功后惰性升级）；`trust_proxy` 改为可信对端白名单（名单为空且开启 `trust_proxy` 时保持旧行为并在启动时告警，官方 Docker 部署默认回环名单）；图片解码前只读头部预检（单边 ≤20000、总像素 ≤5000 万，GIF 同样预检），派生图中间尺寸设硬顶；管理端搜索 LIKE 转义、重置令牌改绑完整哈希、派生图签名改 HMAC、登录不存在分支补假哈希校验抹时序。
- **可靠性**：内容保存关键步骤（关联、内部链接、分节索引、相关内容、跳转登记、缓存版本）失败明确报错，非关键项至少告警留痕；恢复前自动留底失败直接中止恢复；配置/主题/媒体改临时文件+`fsync`+原子重命名（配置全程 0640），主题备份失败即中止保存；迁移执行前用 `VACUUM INTO` 留一致性副本，`serve`/`migrate` 共用迁移互斥；`panic` 改 `unwind`，单写锁等待加超时（新配置 `database.write_lock_timeout_ms`），curl/openssl 子进程统一超时回收，优雅停机增加 30 秒硬上限。
- **性能**：文章页相关内容与翻译改为批量查询；普通正文修改只增量重建受影响的静态页（链接/可见性变化仍整站轮换）；epoch 变更不再整表清空缓存；主题 `date` 过滤器时区解析进程内缓存；插件钩子查询改原子位图；插件切换与工具页重建统一走静态重建队列。
- **依赖**：`zip` 2.6.1 → 9.10.0，清除 6 条 RUSTSEC 公告；`sqlx` 仍在 0.8 线（`libsqlite3-sys` 升级需 sqlx 0.9 迁移，后续单独立项）。
- **测试**：`cargo test --locked --workspace` 全过；仓库端到端回归 `scripts/e2e.sh` **PASS=351 FAIL=0 SKIP=0**。

## [0.9.5] - 2026-12-20

**后台内置皮肤与前台主题解耦；后台左上角品牌改为程序名 Pagella（无数据库迁移：schema 仍为 7，主题接口 1 / 插件接口 1 不变；前台页面与接口零变化）**

- **皮肤相互独立**：后台页面根元素新增 `data-admin-skin="zhimo"`（`crates/web/src/admin/mod.rs`），`crates/web/assets/admin.css` 的全部 token 与亮/暗色覆盖由 `:root` 收拢到 `:root[data-admin-skin="zhimo"]` 与 `:root[data-admin-skin="zhimo"][data-theme="…"]`——后台皮肤内嵌于程序、只作用于后台页面，不读取 `usr/themes/*` 的前台主题文件与主题设置，前台主题的 CSS / 主题设置也不会影响后台；前台公开页不加载 `admin.css`、不带该属性。`crates/web/src/builtin.rs` 与 `admin.css` 顶部注记补充该约定。
- **左上角品牌**：后台侧栏 `.side-brand` 由「纸墨 / Pagella 0.9.x」改为「Pagella / v0.9.x」——皮肤名「纸墨」不再作为程序名出现，程序名固定为 Pagella；默认后台皮肤仍是现用的这套「纸墨 v3 · 编务台」，外观其余不变。
- **测试**：`crates/web/tests/router_smoke.rs` 登录页断言增加 `data-admin-skin="zhimo"` 与「后台页不引用 `/assets/themes/`」；`scripts/e2e.sh` 增加登录页 / 后台页皮肤标识、左上角品牌为 Pagella 且不含 `<span class="bn">纸墨</span>`、后台不引用前台主题资源、前台首页不混入后台皮肤资源共 7 项断言。`cargo test --workspace --offline` 99 项全过；e2e **PASS=351 FAIL=0 SKIP=0**（日志 `E:/test/tmp/e2e095.log`）。

## [0.9.4] - 2026-12-20

**后台管理界面整体重设计「纸墨 v3 · 编务台」（无数据库迁移：schema 仍为 7，主题接口 1 / 插件接口 1 不变；前台页面与接口零变化）**

- **样式总纲**：重写 `crates/web/assets/admin.css`（约 4375 行），沿用纸墨 token（`light-dark(oklch)`、朱砂强调、宋体标题、细线分隔、无阴影/渐变/霓虹、字号 ≥13px），以「每页有主次」为原则重排全部后台界面：侧栏分组导航 + 顶部报头（面包屑、视图切换、主题切换、用户菜单）+ 正文按「分节序号 + 宋体节标题 + 说明 + 细线」平面排版；表单统一 `.field`（`.fl` 标签 + 控件 + `.hint` 说明）与 `field-grid` 两列/三列网格，表格包 `.panel > .table-wrap`，筛选条 `.toolbar`，空态 `.empty`（标题 + 提示），按钮 `.btn` 及 `--primary / --ghost / --danger / --sm` 变体；响应式断点 1180 / 1080 / 1023 / 899 / 719 / 639，1024 以下单列、390 宽无横向溢出。后台页面不使用 `style=""` 内联属性，CSP nonce 机制不变。
- **仪表盘**：待审评论主卡（有待审时朱砂序号并展示前 5 条 + 「审核评论」入口，无待审/无数据时自动切空态样式与文案）、近 7 天评论趋势柱图（柱高以 120px 为基准按最大值归一，合计与逐日数值标注）、7 项台账（文章 / 页面 / 评论 / 待审 / 媒体 / 用户 / 数据库，待审为 0 之外的数值高亮）、最近审计 + 快捷操作 + 系统信息三栏；无审计权限角色自动隐藏审计栏并改单栏布局。
- **文章编辑页**：双栏「稿纸 + 文稿设置」——墨线报头（状态、文章 ID、保存/查看/历史版本/删除/返回列表）、大字宋体标题输入、Markdown 工具条（`#editor` 内 textarea 与分屏预览保持不变）、右侧折叠设置（发布、URL 规则实时提示、分类与标签、自定义字段），`<details open>` 类型字段；1080px 以下收起为单列。
- **列表与治理页**：文章 / 页面列表（状态页签 + 搜索 + 表格 + 分页 + 空态）、分类与标签（顶部类型跳转 + 左侧可展开术语条目 + 右侧新建盒）、评论（作者列与正文列双栏条目、待审/垃圾左边条高亮、折叠「编辑 / 回复」双表单、状态页签筛选）、媒体（虚线上传条 + 缩略图网格 + 元数据折叠 + 空态铺满整行）、用户与新建用户（两列字段网格 + 跨列密码/启用项）、审计日志（动作筛选 + 条数 + 表格）。
- **外观与系统页**：主题（索引式行条目、当前启用朱砂左边条、首字方章、激活/编辑文件/主题设置/删除操作与上传条）、主题文件（左侧可编辑文件列表 `.file-list` + 右侧 `file-bar` 文件名与保存按钮 + 等宽编辑器）、主题设置（`set-single` 单列、字段网格、颜色/下拉/布尔/文本域控件与字段说明）、插件（索引式条目 `.plugin-item`、启用绿边条、钩子与权限 chip 列表、启停/详情/删除操作与上传条）、站点设置（站点身份 / 内容与评论 / 说明三节，字段带说明与永久链接变量提示）、导航与小工具（`nav-head` 表头 + 行编辑器 `ml_i`/`mu_i` + 添加下拉；三个小工具位 `check-grid` 勾选 + 自定义 HTML 文本域）、工具（任务清单式操作：备份 / 导出 JSON / 清缓存并重建 / 仅清缓存 / 检查更新；备份表格；导入表单 + 「或粘贴文本」分隔线）、个人资料（基本资料 / 修改密码 / 两步验证 / API 令牌四节 + 右栏名片卡与本页目录）。
- **修复**：`/admin/themes/<slug>/files` 文件列表曾把 URL 百分号编码结果当显示文本（如 `404%2Ehtml`），现显示原始路径、仅链接参数编码，长文件名单行省略；媒体空态在网格中铺满整行；主题设置颜色选择器宽度统一为 64px；文章编辑页 1024–1080px 宽改单列消除 45px 横向溢出。
- **认证页**：登录 / 两步验证 / 忘记密码 / 重置密码沿用 `auth-card` 纸墨卡片（顶部墨线、方章品牌行、全宽主按钮），错误与成功提示条样式统一。
- **测试**：`scripts/e2e.sh` 更新插件条目徽标抽取正则以匹配新列表结构（`.pi-head`），其余断言未改；`cargo test --workspace --offline` 99 项全过；Windows release e2e **PASS=344 FAIL=0 SKIP=0**。逐页截图自查 21 页（浅色 / 深色，1440 / 1024 / 768 / 720 / 390 宽）：无 JS 报错、无横向溢出。

## [0.9.3] - 2026-12-19

**回访秒开版：默认主题 Service Worker + 消除首屏阻塞样式往返（无数据库迁移：schema 仍为 7，主题接口 1 / 插件接口 1 不变）**

- **默认主题 Service Worker（回访秒开）**：新增 `usr/themes/default/sw.js`，`layout.html` 在页面 `load` 后注册根作用域 `/sw.js`（失败静默）。同源 GET 的公开页面与静态资源改为「先回本地副本、同时后台发真实请求刷新副本」（cache-first + 后台更新）：访客第二次访问起，首页/文章页打开不再等服务器 RTT；发布新文章后后台刷新完成的下一次访问即为新版。后台、API、评论、搜索、Feed、`/sitemap.xml`、`/robots.txt`、`/healthz`、`/media/`、`/assets/admin/`、跨域与带 `Range` 的请求一律不接管；缓存仓名为 `pagella-shell-v1`，最多保留 120 条、激活时清理旧 `pagella-` 仓并 `clients.claim()`。
- **`/sw.js` 路由**：公开分发新增固定路径 `/sw.js`，读取活动主题目录下的 `sw.js` 原样返回（`text/javascript; charset=utf-8`、`Cache-Control: no-cache` + ETag，条件请求回 304）；活动主题不提供该文件时返回 404，前端注册静默失败，不影响页面。Nginx 模板无需改动：`/sw.js` 无静态页产物，按现有 `location /` 回源到应用。
- **`code-copy` 内置插件样式改非阻塞**：`filter.head` 输出的样式表链接由阻塞式改为 `media="print" onload="this.media='all'"`（与主题异步样式同一写法，复用 CSP `'unsafe-hashes'` 已放行的内联处理器哈希，CSP 无需放宽）。文章页复制按钮的首屏样式由 `post-critical.css` 内联承担；首页/列表页首屏不再为一个 349B 的阻塞样式表多等一次往返。
- **HTTP/3 与 0-RTT**：`UPGRADE.md` 补充外层 OpenResty / Nginx 开启 TLS 1.3 早数据（`ssl_early_data on;`）的配置说明与验证方法；程序与模板不默认写入该指令（未编 QUIC 的 Nginx 会因未知指令拒启）。
- **测试**：`crates/web/tests/router_smoke.rs` 增加 `/sw.js`（200、`text/javascript`、`no-cache`、ETag → 304）与首页注册脚本断言；`scripts/e2e.sh` 增加 `/sw.js` 全链路断言，以及临时启用内置 `code-copy` 插件验证 `head` 仅含非阻塞样式链接、随后停用恢复。

## [0.9.2] - 2026-12-19

**公开页面短缓存 + stale-while-revalidate（无数据库迁移：schema 仍为 7，主题接口 1 / 插件接口 1 不变）**

- **公开 HTML 页缓存头调整**：首页、文章页、独立页面、分类/标签/归档/作者/自定义类型列表页等公开页面（含 Tier 0 直出静态页）的 `Cache-Control` 由 `public, max-age=0, must-revalidate` 改为 `public, max-age=60, stale-while-revalidate=600`。60 秒内回访直接命中本地缓存、不发条件请求；60 秒后到 660 秒内先用旧副本立即打开，同时后台带 `If-None-Match` 校验，内容未变回 304、有更新则下次访问即为新版。搜索页、404、后台与健康检查仍为 `no-store`，feed/sitemap 仍为 `public, max-age=300`，资源指纹与媒体缓存策略不变。
- **同步范围**：`crates/web/src/render_public.rs` 的 `CC_PAGE` 常量、4 份 Nginx 模板（`deploy/nginx.conf.tmpl`、`deploy/nginx-https.conf.tmpl`、`deploy/nginx-native.conf.tmpl`、`deploy/nginx-native-https.conf.tmpl`）与 `etc/nginx.conf.example` 的 `/static/` 块缓存头、冒烟与端到端测试断言（含 304 响应保留页面缓存头的校验）。
- **同时包含 0.9.1 之后主线的后台体验修复**：导航菜单与小工具改为勾选式交互并合并入口、工具页「导入内容」支持上传备份文件、侧边栏移除「内容类型」与「扩展市场」、首页「由 Pagella 驱动」链接指向 <https://github.com/izyw/Pagella>。

## [0.9.1] - 2026-12-19

**Docker 一键部署与反代端口可配版（无数据库迁移：schema 仍为 7，主题接口 1 / 插件接口 1 不变，应用二进制功能与 0.9.0 相同）**

### 一键脚本（deploy/get.sh、deploy/setup.sh）
- **填错/中断后原样重跑**：`get.sh` 检测到安装目录已有 Pagella 安装文件时不再报错退出，而是跳过下载，直接进入该目录执行 `deploy/setup.sh` 续做或重新配置。交互模式已有 `.env` 时询问沿用 / 备份后覆盖 / 退出；`--yes` 且显式带了参数时先备份旧 `.env`（`.env.bak.<时间戳>`）再重写；未指定 `--admin-pass` 时沿用旧密码。
- **系统支持**：白名单新增 Debian 13（现为 Ubuntu 24.04 / Debian 12 / Debian 13）；白名单外系统在交互模式仍可确认继续。
- **端口可选**：新增 `--http-port <端口>`、`--https-port <端口>`（默认 80 / 443；拒绝内部回环端口 8787，也拒绝两者相同）。交互模式逐项询问，填写的端口先用 `ss` 检查占用，被占用时打印占用进程并重新询问，直接回车取默认值；80 被其他程序占用不再直接退出。
- **证书可选**：新增 `--cert` / `--no-cert`（`--http-only` 保留为同义词）。交互模式询问是否申请 Let's Encrypt 证书；选不申请则只起 HTTP，`PUBLIC_URL` 自动带端口写成 `http://域名[:端口]`。新增 `--public-url <地址>` 覆盖站点对外地址。证书开启且 HTTP 端口不是 80 时明确提醒：HTTP-01 验证仍要求公网 80 能访问 `/.well-known/acme-challenge/`，需要外部反代把域名 80 转到该端口。

### 反代模板与镜像
- `deploy/nginx.conf.tmpl` / `deploy/nginx-https.conf.tmpl` 的 `listen` 端口、HTTPS 301 跳转目标与 `Alt-Svc` 全部参数化（`${HTTP_PORT}` / `${HTTPS_PORT}` / `${HTTPS_PORT_SUFFIX}`）；`deploy/docker-entrypoint.sh` 渲染时替换 `DOMAIN`、`HTTP_PORT`、`HTTPS_PORT`、`HTTPS_PORT_SUFFIX`，并校验端口范围与互斥。
- `docker-compose.yml` 向容器传递 `HTTP_PORT` / `HTTPS_PORT`；`deploy/.env.example` 新增 `HTTP_PORT=80`、`HTTPS_PORT=443`；`Dockerfile` 与 `scripts/docker-build.sh` 的构建期模板渲染断言同步支持自定义端口。
- `deploy/get.sh` 帮助与提示文本同步（续跑说明、端口与证书选项）。

### 文档
- `README.md` 更新安装前提（Docker 方式支持 Debian 13、自定义端口）、重跑续做说明、端口/证书选项表与外部反代说明。

## [0.9.0] - 2026-12-19

**Hugo 借鉴能力版（数据库迁移 schema 6 → 7，含 0.8.3 基础扩展与 0.9 内容能力；主题接口 1 / 插件接口 1 兼容）**：按《Hugo 源码借鉴调研》A/B/C 清单落地短代码、渲染钩子、内部引用、别名 301、资源指纹与依赖增量重建、按需派生图与 EXIF 旋转、搜索分面/权重/片段/分节定位、i18n 文案与译文关联、附件归属、相关内容、模板查找链与数据文件、默认字段与 archetype、`index.md`/`index.json`/`llms.txt` 等能力。

### 写路径扩展（0.8.3：A1–A5、B7）
- **短代码（A1）**：`{{< name args k=v >}}…{{< /name >}}`（原样 HTML）与 `{{% name %}}`（按 Markdown 再解析）；主题可在 `shortcodes/<name>.html` 自定义模板（上下文 `name/args/kwargs/inner/depth`），否则走内置 `ref/relref`、`callout`、`details`、`figure`、`video`、`youtube`、`param`；每篇上限 200 个、嵌套 4 层；围栏代码块与行内代码内不展开；`{{</* … */>}}` 转义为字面。清洗白名单补充 `details/summary/video/source/track/iframe` 及对应属性与内置类（`callout*`/`details*`/`figure`/`video-embed`）。
- **渲染钩子（A2）**：主题提供 `markup/render-image.html` / `render-link.html` / `render-heading.html` / `render-codeblock.html` / `render-blockquote.html` / `render-table.html` 即替代默认产出；图片/链接事件流拦截，标题/代码块/引用/表格后处理拦截。
- **内部引用（A3）**：`[文字](ref:<id|slug>)`、`relref:` 与 `{{< ref >}}` 在保存时解析为规范 URL；未命中输出 `.missing-ref` 标记并写入保存警告；引用关系落 `content_links`。新增 `pagella check-links [--json]` 扫描静态页站内链接（疑似 404 / 已登记跳转）。
- **任意别名与旧链接 301（A4）**：改 slug 自动登记旧地址，后台表单与 JSON API 支持 `aliases`（每行一个）；前台未命中时按 `content_redirects` 301 到当前规范地址；静态重建为每条跳转写 `redirect_html` 页面（canonical + meta refresh + noindex）。
- **资源指纹与依赖增量重建（A5）**：默认主题 CSS/JS 改用 `asset` 过滤器输出 `?v=<sha8>`；带指纹的资源响应 `Cache-Control: public, max-age=31536000, immutable`，未带指纹仍 1 小时回访。模板渲染记录 `template:/data:/i18n:/menu:/widget:` 依赖写入 `page_deps`；主题文件、菜单、小工具保存只重建受影响页面（无受影响或失败时回退全站重建）。新增 `serve --watch` 轮询 `usr/` 变更并按依赖局部重建；`cache rebuild --stats` 输出写入页数、耗时、静态文件数/字节、依赖行/分节/跳转页数量。
- **插件运行环境最小化与域名白名单（B7）**：插件子进程启动时清空环境，仅保留 `PATH/HOME/TMPDIR/LANG/TZ/LC_ALL/USER`（Windows 另加 `SYSTEMROOT/SystemRoot/PATHEXT/TEMP/TMP/USERPROFILE/COMPUTERNAME`）与 `PAGELLA_PLUGIN_ID/DIR/STREAM`，强制 Python UTF-8；新增配置 `[plugin] env_allow` 放行额外环境变量、`[plugin] http_allow` 限制常驻回调 `http_get/http_post` 目标主机（含子域）；`PAGELLA_CONFIG_STRICT=1` 时未知配置键报错，否则仅告警。`pagella config show [--json]` 查看配置与来源（env/文件/默认）。

### 内容与检索（0.9：B1–B6、B8、B9）
- **按需派生图与 EXIF 旋转（B1）**：模板 `image(...)` 生成签名 URL `/media/derived/<rel>?w=&h=&mode=&anchor=&fm=&q=&s=`；首次访问同步解码并应用 EXIF 方向，按 `fit|fill`、锚点、`webp|jpg|jpeg|png`、质量生成落盘 `data/derived/` 缓存；签名不匹配 403；响应长缓存 immutable。上传处理非 GIF 图片同样按 EXIF 方向纠正。
- **搜索增强（B2）**：新增 `content_sections` 与 `section_fts`（trigram），保存时按 h2/h3 切节入库并写入 `post_fts` 的 `excerpt` 列；FTS5 按字段权重（标题 5 / 摘要 2 / 正文 1）`bm25` 排序，输出片段与命中分节锚点；支持 `category|cat`、`tag`、`year` 过滤与分面统计（`facets`、`active_filters` 上下文）。
- **国际化（B3）**：内容新增 `lang`、`translation_key`（后台表单与 API 可写）；同组译文在内容页上下文提供 `translations` 与 `alternates`，`head.html` 输出 `hreflang`；模板函数 `t(key, args?)` 读取主题 `i18n/<lang>.toml`（回退 zh-CN → en），支持 `{name}` / `{0}` 插值；默认主题新增 `i18n/zh-CN.toml`、`i18n/en.toml`。
- **附件归属（B5）**：媒体新增 `owner_content_id`；保存正文时相对图片引用 `./name` 改写到已上传媒体并登记归属；内容页上下文提供 `attachments`。
- **相关内容（B4）**：保存时按标签交集 ×3、同分类 ×2、正文 trigram 相似 ×4 并结合时间衰减打分取前 10 写入 `content_related`；内容页上下文 `related` 与模板函数 `related_posts(...)` 读取（限制 `related_limit`，默认 6）。
- **模板查找链与数据/缓存（B9）**：内容模板按 `c.template` > `post-<type>.html` > `post-<分类 slug>.html` > `single_<type>.html` > `post.html`（page 默认 `page.html`）查找；主题 `data/<name>` 通过 `theme_data(name)` 读取；`partial_cached(name, key, args?)` 缓存局部模板；`store_set/store_get` 提供主题级 KV；新增过滤器 `sha256/base64/urlize/anchorize/time_format/truncate/title/uniq/merge/slice/group_by/where` 与 `fingerprint`（输出 `{url,hash,integrity}`）。
- **默认字段与 archetype（B6）**：新建内容合并 `options.content_defaults`（JSON，按内容分组）默认字段与 `options.archetype.<kind>` 正文骨架。
- **机器可读输出（B8）**：静态重建为每篇 post/page 额外写 `index.md`（YAML 头 + 原文）、`index.json`（元数据 + 正文）及 `.br` 压缩版，站点根写 `llms.txt` 与 `llms-full.txt`。
- **CLI**：`config show [--json]`、`post list [--status] [--type]`、`check-links [--json]`、`theme new <slug>`、`serve --watch`、`cache rebuild --stats`。
- **配置**：新增 `[plugin] env_allow = []`、`[plugin] http_allow = []`。

### 实测与回归
- 数据库 schema 7：`cargo test --workspace --offline` 全过（99 项：core 16 / plugin 15+3 / render 14 / theme 4 / web 40 / router_smoke 7），含新增短代码/钩子/ref/分节单测；旧库升级自动迁移并保留 `blog.db.bak`。
- e2e：`scripts/e2e.sh` 由 299 项扩至 **331 项全过**（新增短代码与围栏不展开、ref 解析、中文锚点与 TOC、译文 `hreflang`、旧 slug/别名 301、搜索关键词/年份/分类过滤、`llms.txt`/`index.md`/`index.json` 落盘、`config show`/`post list`/`check-links`/`cache rebuild --stats` 断言）。
- 兼容性说明：主题接口 1、插件接口 1 未变；旧主题无需修改即可运行（不提供短代码模板/钩子模板时走内置或默认渲染）。

## [0.8.2] - 2026-12-19

**内存与缓存命中优化版（无数据库迁移：schema 仍为 6，主题接口 1 / 插件接口 1 不变）**：针对 0.8.1 实测暴露的两处短板——高并发下峰值内存偏高、列表页与搜索缓存命中率偏低——做针对性优化，并补齐 `/healthz` 分桶观测。

### 内存
- 分配器（mimalloc）启动时设 `purge_delay = 0`、`arena_eager_commit = 0`：空闲页尽快归还系统。服务空闲约 30 秒时由维护循环触发一次全工作线程堆回收（`mi_collect(true)`，经代际计数通知各工作线程与日志线程自检）；持续有流量时每 60 秒回收工作线程堆。
- 缓存正文按实际长度存放：`CachedResponse` 入缓存前对超出实际长度 12.5% 以上的缓冲 `shrink_to_fit`（String / Vec\<u8\> / Bytes 三类）；原文与 br 压缩体按实际字节计重（旧版按 `raw / 2 + 32` 预留，126KB 文章页 br 实际 15.6KB 却占 63.4KB）。
- br 压缩输出缓冲起始容量从 `raw / 2 + 32` 改为 `raw / 8`（夹在 64B..32KB），压缩完成后再 `shrink_to_fit`。
- 渲染并发信号量不再固定 32：默认 = 工作线程数（`server.workers`，自动时为 CPU 核数）× 2，夹在 2..=16；新增可选配置 `[cache] render_max_concurrency`（默认 `0` = 自动，显式值 1..=256）可手动限制同时渲染的页数。

### 缓存命中
- 列表页（首页 / 分类 / 标签 / 作者 / 自定义类型与分类法归档 / 年月归档）缓存键从 5 秒时间桶改为事件驱动版本号 `l{list_ver}`：评论 / 浏览计数落盘（按 2 秒去抖合并）以及后台内容、设置变更推进 `list_ver`，低频站点的列表页持续命中，不再每 5 秒整批换键重渲染。
- 搜索缓存取消 30 秒固定过期：改由结果键中的内容 epoch 决定有效期（内容变更即换键并清空旧结果），容量 16MB 按权重淘汰。
- 评论版本与列表版本推进时主动失效旧缓存：渲染入缓存时按「内容 id / 列表组」登记键（`KeyRegistry`，最多 1.6 万键），版本生效后异步移除对应旧键；旧键不再滞留内存直到容量淘汰，也不会被读到过期内容。

### 可观测（/healthz）
- 新增原始计数：`cache_hits / cache_misses / cache_waits / cache_bypass / cache_evictions / cache_expired`（`evictions` 只统计容量淘汰，`expired` 只统计过期）。
- 新增分桶：`cache_post / cache_list / cache_search`，各含 `entries / weighted_bytes / hits / misses / waits / evictions / expired`；新增 `list_ver`。原有 `cache_entries / cache_hit_rate / cache_waits / cache_weighted_bytes / search_entries / comment_vers` 等字段保留。

### 实测
- 同机同库 A/B（Windows release，五场景各四轮交替取均值，0.8.1 → 0.8.2）：
  - 首页 400 并发：38,912 → 39,682 rps（+2%，中位数 −1%），峰值内存 36→31MB（−12%），p50 9.6→9.2ms。
  - 文章页 1000 并发：31,259 → 31,692 rps（+1.4%），p99 66.7→58.3ms（**−13%**），峰值内存 160→110MB（**−31%**）。
  - 搜索 1000 并发：38,262 → 37,201 rps（−2.8%，在轮间波动内），峰值内存 74→60MB（**−19%**）。
  - 评论提交 500 并发：8,591 → 8,801 rps（+2.4%），p99 206→159ms（**−23%**），峰值内存 70→59MB（**−15%**）。
  - 混合 1000 并发：23,556 → 23,560 rps（持平），p99 266→219ms（**−18%**），峰值内存 317→230MB（**−27%**）。
  - 结论：吞吐持平略升（波动 ±3% 内），**高并发峰值内存降 12%–31%**，尾部延迟（p99）多场景降 13%–23%。
- 内存回落（WSL 2 同库，mixed 250×4 维持 15 秒后空闲）：五场景峰值 RSS：首页 93→72、文章页 363→213、搜索 237→167、评论 196→158、mixed 513→367MB；mixed 结束后空闲 20 秒 RSS 289→153MB；100 秒空闲窗口内为 157–192MB（0.8.1 同窗口 273–298MB）。
- 命中行为（`/healthz` 实测）：首页首次 miss 后后续命中，等待 6.5 秒再访问仍命中（旧版每 5 秒换键必 miss）；搜索结果等待 31 秒后仍命中（旧版 30 秒过期）；评论写入后对应文章页与列表页旧键被主动移除并重建，无 5xx、无 WARN/ERROR。
- 六阶段长稳（Windows，同库同脚本，各 1000 并发 + 40 秒空闲；0.8.1 单次、0.8.2 两次）：
  - 吞吐：文章页 30.6k vs 33.2k rps、搜索 37.8k vs 38.9k、评论 8.8k vs 9.2k、混合 24.3k vs 24.1k、混合长稳 25.6k vs 25.3k，均在轮间波动内（0.8.2 两次分别为 27.6k / 33.6k 文章页，可见本机单次偏差可达 ±20%，故以四轮 A/B 均值为主）。
  - 进程内存峰值 RSS：文章页 175→125MB（**−28%**）、搜索 171→119MB（**−30%**）、滥用请求 125→99MB（−21%）、混合 298→240MB（−19%）、评论 276→151MB（**−45%**）、混合长稳 321→166MB（**−48%**）；40 秒空闲段峰值 270→154MB，空闲末值 110→106MB。
  - 全程无 5xx（`abuse` / `mixed` 的报错均为脚本预期的 4xx/3xx 校验请求），服务端日志 0 条 WARN/ERROR。
- 回归：`cargo test --workspace --offline` 全过（core 16 / plugin 15+3 / render 9+4 / web 38 / router_smoke 7）；e2e 299 项全过；Docker 镜像冒烟与一键安装回归通过。

## [0.8.1] - 2026-12-19

**性能优化版（无数据库迁移：schema 仍为 6，主题接口 1 / 插件接口 1 不变）**：面向「缓存命中热路径、缓存未命中渲染、评论写路径、访问日志与运行时」做系统性减负，全部为内部实现优化，页面、API、钩子与配置保持兼容。

### 性能（缓存命中热路径）
- 缓存键改用栈上 `KeyBuf`（常见键零堆分配）并改为先 `peek` 一次：命中即返回，不再克隆 `Route` / `RenderCtx` / `AppState` 或构造单飞闭包；未命中仍走原单飞合并（hit / miss / wait 口径不变）。
- 匿名公开页按天派生的 nonce / CSRF 缓存在 `AppState`（同一天内零 HMAC 计算与字符串分配）；命中路径不再提前构造 `RenderCtx`，仅未命中真正渲染时才取按天令牌与时区。
- 站点选项预解析热字段（`epoch / theme / tz / permalink_pattern / site_url / site_name / 描述 / locale / site_json / 菜单 / 小工具配置 / 维护模式`），免去每请求 HashMap 查找与 JSON 构造；菜单与小工具区域按选项版本预解析，内置小工具 HTML 按 epoch 缓存（`widgets_cache` / `widget_html`）。
- 引入线程本地热快照：站点选项按「刷新代数」校验、访问路径索引按内容 epoch 校验，稳态命中路径只做一次原子读 + 线程本地借用（免每请求全局 RwLock 与 Arc 引用计数操作）；路径 → 内容 id 查询零锁。恢复备份等即使 epoch 未变的选项刷新也会使线程本地快照失效。
- 内容页稳定数据（分类/标签、自定义字段、上一篇/下一篇、作者名、SEO/JSON-LD、评论开关等）按「内容 epoch + `modified_at`」缓存为 `ContentBundle`，重渲染免重复查询 rels 与拼装 JSON；评论提交用轻量 `CommentPostInfo` 缓存文章标题/跳转/是否可评论/静态路径，不再查正文与分类表。
- `CachedResponse` 响应头在入缓存时一次性解析为 `HeaderName / HeaderValue`（含预生成 Content-Type、ETag 头值）；`respond_cached` 直接组装 `HeaderMap`，安全头与 CSP 兜底随缓存响应一并写入并标记，中间件不再逐响应 6 次 `contains_key`。`request_id` 改为栈上格式化（不再 `format!` 分配）。
- `dispatch` 直接借用请求 Uri 的路径/查询串（仅插件 rewrite 时拥有 `String`）；`percent_decode_plus` 单遍扫描；`parse_search_query` 只取 `q` 与 `page` 且 `page` 免解码分配；`parse_pairs` 复用；`client_ip_prefix` 借用请求头；`now()` / `ip_prefix` 减少分配；`maintenance_mode`、`has_custom_routes` 走预解析/布尔快路径。

### 性能（评论、访问日志与运行时）
- 评论组提交：请求侧投递队列由写者线程合并批量入库（单写锁 / 单事务，多值 `INSERT ... RETURNING` + 按内容聚合更新 `comments_num`）；评论表单改为单遍解析 8 个已知字段（不建 HashMap、不为键分配）；限频键在栈上拼装，不再每请求 `format!`。
- 访问日志（JSON 模式）直写：热路径自行拼装与 tracing JSON 层一致的日志行并投递到异步日志队列，绕过 tracing 事件分发与逐字段序列化；实测访问日志开销从约 8–10% 降到约 2.5%。
- `server.workers` 配置真正生效（0=自动取 CPU 核数，>0 按配置构建 tokio 工作线程）；监听连接 accept 后设置 `TCP_NODELAY`；未启用 `cache.static_pages` 时评论/写路径不再入静态重建队列或唤醒静态线程；缓存清理同时清空搜索缓存（按 epoch 失效）。

### 实测（同机同库 A/B 压测：0.8.0 vs 0.8.1，HTTP 1.1 keep-alive，多进程多连接）
- 评论提交（POST /comment/<cid>，500 并发）：约 6,800–7,135 → 8,906–9,155 rps（**+28%~31%**），p50 75.2→58.3ms，p99 156→91–125ms，服务端 CPU 1.84→1.68 核。
- 混合场景（页面/搜索/评论/资源/Feed/健康检查/滥用请求）：约 19.0k–20.0k → 22.6k–23.3k rps（**+9%~22%**，压测机后台波动较大），内存峰值 343–371MB→307–323MB。
- 文章页（1000 并发）：约 29.0k–31.1k → 31.0k–33.2k rps（**+2.7%~7%**），p50 29.4→27.5ms，p99 78.5→52.4ms。
- 搜索（1000 并发）：约 36.6k–37.0k → 37.3k–37.6k rps（**+0.4%~1%**），服务端 CPU 3.58→3.47 核（−3%）。
- 首页（400 并发）：约 40.4k → 40.8k rps（**+0.8%~1%**，接近压测客户端上限）。
- 以上数字受同机 Node 压测进程与系统后台负载影响，测试机 16 核上服务端约 3.5 核、客户端与内核各占约 4 核与 9 核；服务端 CPU 降幅（评论 −9%、搜索 −3%）在高并发下更稳定。
- 回归：`cargo test --workspace --offline`（core/plugin/render/theme/web 单测 + router_smoke 7 项）与 e2e 全过；无 5xx、无 WARN/ERROR。

## [0.8.0] - 2026-12-19

**扩展能力大版本（数据库 schema 6）**：在坚持「单二进制、无 PHP、不牺牲缓存与静态页性能」的前提下，用受控接口补齐 WordPress / Typecho 式的主题与插件扩展能力，并完成内容、媒体、SEO、评论、JSON API 五项功能缺口；新增简易扩展市场（目录索引 + 校验/验签 + 更新检查）。国际化为下一版本待办，多站点与商业插件生态不做。

### 数据库（schema 5 → 6，启动自动备份后迁移）
- 迁移 `0006_extension_model.sql`：`contents` 去掉 `type` 的 CHECK 限制（允许插件注册的自定义内容类型）、`status` 允许 `scheduled`、新增 `sticky` 列与索引；`metas` 去掉 `type` 限制并启用 `parent_id` 层级索引；新增 `entity_meta`（术语 / 用户 / 评论的扩展键值）与 `plugin_tasks`（插件定时任务）表；`media` 新增 `title` / `alt` / `caption`。

### 内容
- **定时发布**：`status = scheduled`（文章与自定义类型；页面不支持），5 秒维护循环到期后自动转为 `publish`，触发 `action.post.published` 并轮换、重建静态页；后台编辑页与 API 均可设置。
- **置顶**：内容 `sticky` 标记（后台编辑页复选框、API 字段），首页 / 列表与 `query_posts` 默认优先展示，API 与主题对象返回 `sticky`。
- **作者归档** `/author/<slug>/`（分页、可静态化、进 sitemap）。
- **分类层级**：分类与声明为层级的自定义分类法支持 `parent_id` 父子结构；后台「分类与标签」可选父级并阻止成环；分类页 / 术语归档聚合后代术语的文章并递归汇总计数；API 与主题数据函数同步返回 `parent_id` 与层级 URL。
- **自定义内容类型与字段**：插件经 `filter.register` 声明 `content_types`（`name/label/base/description/fields`）；字段支持 `text / textarea / number / date / url / bool / select`，带标签、必填、默认值、选项与说明，保存与 API 走同一套校验。后台 `/admin/contents/<kind>` 列表 / 新建 / 编辑 / 删除 / 修订与 `/admin/types` 只读总览；前台 `/<base>/` 类型归档与 `/<base>/<slug>/` 单篇（可配自定义链接与模板，回退 `post.html`），进入 sitemap 与 `/healthz`。
- **自定义分类法**：`taxonomies`（`name/label/base/hierarchical/content_types`）自动获得术语归档 `/<base>/<slug>/`、后台管理、API `/metas` 与主题数据函数支持。
- **公开查询** `query_posts / get_post / query_terms / get_user` 作为受控接口同时提供给主题模板与插件回调（只返回公开 `publish` 内容；列表卡片不含正文大字段）。

### 主题扩展（受控接口，无 PHP）
- 模板数据函数：`query_posts(args)`（`type/types`、`category/tag/taxonomy+term`、`meta_ids`、`author`、`order=newest|oldest|views|sticky`、`limit`、`offset`）、`get_post(id/slug/type)`、`query_terms(type, args)`、`get_terms`（别名）、`get_user(id/slug)`、`menu(name)`、`theme_region(name, args)`、`widget_area(area)`。
- 内容页模板变量增强：`page.description / page.image / page.lang / page.published_time / page.modified_time / page.author_name / page.json_ld / page.content_type`。
- **主题区域**：主题用 `theme_region("名称", 可选参数)` 声明插槽，插件以 `filter.theme_region` 按名称注入 HTML。
- **小工具**：后台「外观 → 小工具」（`/admin/widgets`）为 `sidebar / footer / home_top / home_bottom` 勾选内置小工具（搜索、最新文章、分类、标签、归档）、附加自定义 HTML 或由插件扩展；主题用 `widget_area("sidebar")` 输出，插件区域为 `widget_area:<区域>`。
- **菜单**：后台「外观 → 菜单」（`/admin/menu`）编辑 `main / footer / sidebar` 菜单（每行 `标签 | 链接`）；主题用 `menu('main')` 读取，未配置时回退原有导航设置。
- **默认主题**：接入 `menu('main')` 与 `widget_area`，`<head>` 输出 Open Graph / Twitter Card / JSON-LD，描述优先页面摘要；新增 `.widget` 样式。

### SEO
- 默认主题输出 `og:site_name / og:title / og:description / og:type / og:url / og:locale / og:image`、`twitter:card` 与 schema.org JSON-LD（文章 `BlogPosting`、插件注册的自定义类型 `Article`、页面 `WebPage`，自定义类型单篇页与 `og:type=article` 按文章处理），canonical 与描述按页面取值。
- `sitemap.xml` 增补自定义内容类型归档与单篇、自定义分类法术语归档、作者归档；`/healthz` 增加 `content_types` / `taxonomies` 列表。

### 媒体
- 媒体元数据：标题 `title`、替代文本 `alt`、说明 `caption`。后台媒体页可展开编辑，`<img alt>` 优先使用 `alt`；API 读写同一字段。同一张图片在同月重复上传按内容哈希复用已有记录。

### 评论与通知
- 后台评论管理新增「编辑 / 回复」：可修改评论正文（`POST /admin/comments/{id}/edit`），或以管理员身份直接回复（`POST /admin/comments/{id}/reply`，自动通过审核、触发通知与 `action.comment.created/approved`，事件带 `admin_reply: true`）。
- **SMTP 发信**（`[mail]`）：基于系统 `curl` 的无依赖 SMTP 发信（SMTPS / STARTTLS，RFC 2047 头部编码，base64 正文）；`notify_admin`（新评论通知管理员）与 `notify_commenter`（回复通知被回复者）开关，失败只记日志；后台「忘记密码」在配置 SMTP 且账号有邮箱时直接发重置邮件，否则仍回显重置链接。
- 插件 `mail_send` 回调：配置 SMTP 时真实投递，否则继续写 KV `outbox`。

### JSON API（`/api/v1`）
- `posts`：`type` 支持已注册自定义类型与列表过滤，新增 `sticky`、`status=scheduled`，条目含 `sticky`。
- 新增 `comments`：`GET`（管理员 / 编辑，支持 `status / post_id / q / limit / offset`）、`POST`（可写角色，支持 `parent_id / author / mail / url / status`，走通知与 `action.comment.*`）、`GET/PATCH/DELETE /comments/{id}`（改状态 / 正文、删除并刷新计数与缓存）。
- 新增 `media`：`GET` 列表（作者仅见自己）、`POST` 上传（`multipart` 字段 `file`，或 JSON `{"data":"<base64>"}`，每小时 60 次限流，走同一套重编码 / 缩略图 / 事件）、`GET/PATCH/DELETE /media/{id}`（元数据与删除，作者仅限自己的媒体）。
- 新增 `users`（仅管理员，列表不含口令等敏感字段）、`options`（仅管理员：`GET` 隐藏敏感键名；`PUT` 仅允许后台设置页同款 16 个选项并做同一套校验，维护模式切换同步切换静态目录）、`types`（已注册内容类型 / 分类法 / 周期任务）。
- `metas`：`type` 支持 `category / tag /` 自定义分类法；支持 `slug / description / sort_order / parent_id`（层级校验、防成环、同类型重名 409）；新增 `GET/PATCH/DELETE /metas/{id}`。
- 新增插件扩展路由 `ANY /api/v1/ext/<plugin_id>/<path>`：需 Bearer 令牌且插件声明 `api` 能力与 `api.route` 钩子；宿主透传 `{method, path, query, body, user}`，插件返回 JSON 即响应体（`{"status": n, "body": …}` 可自定义状态码）。

### 插件扩展与生命周期
- 新钩子：`filter.register`、`filter.theme_region`、`filter.admin_post_save`、`action.cron.task`、`api.route`、`lifecycle.install / upgrade / uninstall`；钩子总数 56（23 个 filter、26 个 action、`admin.page`、`api.route` 与 5 个生命周期）。
- 新能力 `api`；新增宿主回调 / 扩展操作（逐项按能力校验）：`query_posts / get_post / list_terms / get_user / entity_meta_get|set|delete / post_fields_set / task_schedule / task_cancel / http_request`（`get_post` 参数用 `post_id` 或 `slug`，`get_user` 用 `user_id` 或 `slug`——回调信封的 `id` 是配对数，不混入操作参数）。
- 插件计划任务：`plugin_tasks` 表记录到期时间与周期；任务经 `filter.register` 声明（`crons: [{name, interval_sec}]`，60–2592000 秒）或运行期 `task_schedule` 动态安排，由 5 秒维护循环触发 `action.cron.task`；停用 / 卸载自动清理。
- 生命周期：首次启用触发 `lifecycle.install`，版本变化触发 `lifecycle.upgrade`（记录 `plugin.<id>.version`）；后台删除插件走 `uninstall_plugin`（`lifecycle.uninstall` → 删目录 → 清理任务与 `plugin.<id>.*` 选项）；扩展页表单处理后可返回 `{"redirect": "/admin/…"}` 让宿主跳转。
- `filter.admin_post_save`：后台保存内容时调用已启用插件，输入 `{post_id, type, status, fields}`，输出的 `fields` 合并进自定义字段。
- HTTPS：`http` 能力与宿主下载改用系统 `curl` 支持 `https://`（不再限于明文 http；服务器需安装 `curl`）。

### 扩展市场（简易）
- 后台「外观 → 扩展市场」（`/admin/market`）：读取 `[market] index_url`（默认仓库 `catalog/index.json`），列出主题 / 插件条目与最新版本、显示当前是否有更新；支持按地址安装 zip（≤64MB）——有 `sha256` 必须一致，配置 `[market] public_key`（PEM 公钥路径）时要求 `signature_url` 并用系统 `openssl dgst -sha256 -verify` 验签，既无公钥又无 sha256 时拒绝；安装沿用主题 / 插件校验流程并记审计 `market.install`。
- 仓库新增 `catalog/index.json`（索引格式 `{"pagella":{"latest":"0.8.0"},"themes":[…],"plugins":[…]}`，条目字段 `id/name/version/description/url/sha256/signature_url`）。

### 取舍与限制
- 保持无 PHP 与受控接口：模板与插件不能直接操作数据库或执行 SQL，只能调用白名单数据函数 / 回调；查询只暴露公开 `publish` 内容，列表不返回正文大字段；缓存与静态页失效规则不变。
- 不做多站点 / 多租户与商业插件市场；国际化（i18n）列入下一版本待办，待明确要求后再实施。
- SMTP、HTTPS 请求与市场验签依赖系统 `curl` / `openssl`；Docker 运行时镜像已加入这两个命令，裸机 Debian / Ubuntu 一般自带。

## [0.7.6] - 2026-12-19

安装包压缩升级：默认改用 **xz**，二进制发布包从约 7.3MB 降到约 5.3MB（**-28%**），功能、性能与二进制本体均无变化；无数据库/目录/配置/钩子接口变更。

### 变更
- **发布包默认 `.tar.xz`**：`pagella-<ver>-linux-x86_64.tar.xz`（约 5.3MB）为默认下载，同时保留同内容的 `pagella-<ver>-linux-x86_64.tar.gz`（约 7.3MB，给没有 `xz` 的旧系统）；源码包同样同时提供 `.tar.xz` 与 `.tar.gz`。
- `scripts/pack.sh`：新增 `write_pkg_archives`，用 `xz -6` 与 `gzip` 各压一份，两条 SHA256 都追加进 `dist/SHA256SUMS`；需要 `xz` 命令（`xz-utils`）。`scripts/release.sh` 的产物校验同步改 `.tar.xz`（`tar -tJf`）。
- `deploy/get-native.sh`、`deploy/get.sh`：优先下载 `.tar.xz`，按格式用 `tar -xJf` / `-xzf` 解压；本机没有 `xz` 命令，或目标版本只提供 `.tar.gz`（0.7.5 及更早）时自动回退 `.tar.gz`，不用手动改参数。
- `README.md`：下载解压示例改 `curl … .tar.xz` + `tar xJf`，说明两种格式的体积与自动回退；版本号同步到 `0.7.6`（Cargo、Dockerfile、Compose、部署脚本、示例配置、文档、`pagella --version`）。

### 说明
- 体积收益来自压缩算法而非裁剪程序：17.5MB 的 release 二进制里 `.text` 约 11MB、`.rodata` 2.4MB、`.data.rel.ro` 1.7MB、动态重定位表 1.6MB；`gzip -9` 只能压到约 7.11MB，`xz -6` 约 5.16MB，整体包 5.26MB（解压约 0.26s，gzip 约 0.10s，安装一次可忽略）。
- 二进制侧已启用无损优化（`opt-level=3`、fat LTO、`codegen-units=1`、`panic=abort`、`strip="symbols"`）；继续压 17.5MB 本体需要裁功能依赖（图片解码、语法高亮、时区库、SQLite 等）或改用非 PIE / UPX 等牺牲安全或性能的方案，不做。
- 兼容性：`.tar.xz`（xz 工具，2009 年起所有主流 Linux 自带 `xz-utils`）；极老/精简系统可用 `.tar.gz` 包或一键脚本的自动回退。

## [0.7.5] - 2026-12-18

### 新增
- **裸机一键安装**（不使用 Docker）：新增 `deploy/get-native.sh`，重写根目录 `install.sh`。在全新 Linux VPS（Ubuntu 24.04 / Debian 12，x86_64）上执行一条命令
  `curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get-native.sh | sudo bash`：终端逐项询问域名、ACME 证书邮箱、站点名、管理员账号密码、时区；自动 `apt` 安装 Nginx / Certbot / cron，安装程序到 `/opt/pagella`，初始化配置/数据库/管理员，启动 systemd 服务 `pagella`（仅 `127.0.0.1:8787`），写 `/etc/nginx/conf.d/pagella.conf`（先 HTTP 验证），`certbot --webroot` 申请 Let's Encrypt 证书后切 443 HTTPS（80 跳转 443），配置每日备份 cron、证书续期 cron、ufw（已激活时）与内核网络调优，最后打印访问地址、后台入口、管理员账号与初始密码。
  - 选项与 Docker 版一致：`--domain` / `--email` / `--yes` / `--site-name` / `--admin-user` / `--admin-pass` / `--timezone` / `--http-only` / `--acme-staging` / `--reconfigure` / `--help`；退出码 `0` 成功、`1` 预检/应用未就绪、`2` HTTP 已可用但证书或 HTTPS 失败；幂等重跑保留已有 `/opt/pagella/{config,usr,var}` 与管理员。
  - 新增裸机 Nginx 模板 `deploy/nginx-native.conf.tmpl`（HTTP）与 `deploy/nginx-native-https.conf.tmpl`（HTTPS，只用内建 gzip/gzip_static 与标准 ssl/http2，兼容系统 Nginx，不依赖 ngx_brotli / HTTP3）。
- `uninstall.sh` 同步清理 `/etc/cron.d/pagella-backup`、`/etc/cron.d/pagella-certbot`、`/etc/sysctl.d/99-pagella.conf`，删除 Nginx 站点配置后自动校验并重载（可行时），并提示 Let's Encrypt 证书记录位置。

### 变更
- `README.md` 安装章节重构为三种方式：① 裸机一键安装（推荐新手，`deploy/get-native.sh`）② Docker 一键安装（`deploy/get.sh`，自动装 Docker）③ 已有 Docker 直接 `docker run` / `docker compose`；并补充裸机脚本选项与退出码说明。
- `etc/nginx.conf.example` ACME webroot 改为 `/opt/pagella/var/acme` 并注明与 `install.sh` 模板的关系；`pagella install` 的下一步提示不再要求手工复制示例配置；`deploy/get.sh` 明确为 Docker 一键安装脚本。
- `deploy/setup.sh`、Dockerfile、Compose、systemd unit、示例配置与文档版本号同步到 `0.7.5`（二进制功能与 0.7.4 相同；无数据库/目录/钩子接口变更）。

## [0.7.4] - 2026-12-18

两件事一起发：**安装布局收敛为单一安装根 `/opt/pagella`**（默认主题与内置插件内嵌进二进制，首次启动释放到 `usr/`），以及**一次补齐 27 个 P0 插件钩子**（12 个 filter、15 个 action；全部钩子从 21 增至 48，其中 filter 20、action 25、`admin.page` 1、生命周期 2）。数据库 schema 仍为 5、插件接口仍为 1（无数据库迁移），但旧安装升级必须先搬目录，步骤见 `UPGRADE.md`。

### Added — 27 个插件钩子

- **写路径与呈现**：`filter.post_input`（入库前整条草稿：`title/slug/text/status/allow_comment/fields/category_ids/tag_ids` 可改写，`id`/`type` 不可改；后台保存、`/api/v1/posts` 新建与更新、修订回滚、导入器落库前都经过）、`filter.page`（整页 HTML 渲染后、进缓存与写静态页之前；≤2MB；含 404 与搜索页）、`filter.route`（公开 GET/HEAD 路由裁决：`rewrite` 路径或直接 `respond`；`respond` 不进缓存、默认 `Cache-Control: no-store`，头仅允许 `Location`/`Cache-Control`/`Vary`；裁决型 fail-open）、`filter.query_args`（首页/分类/标签/归档/年份/月份/搜索的查询参数：`page`、`per_page` 1–50、`sort` 仅 `newest|oldest|views`、`include_ids`/`exclude_ids` 各 ≤200；生效参数进页面缓存键，不串页）、`filter.feed_item`（RSS/Atom 单条目 `title/url/published/updated/author/summary` 改写）。
- **评论**：`filter.comment_meta`（提交时改写评论者 `author`/`mail`/`url`，之后仍走原格式校验）、`filter.comment_list`（渲染前重排/删减/改写评论列表，结果进页面缓存）。
- **登录**：`filter.login`（密码或 2FA 通过后、签发会话前裁决 `allow`/`deny`；拒绝不写会话、审计 `login.denied`、登录页显示原因 ≤100 字；裁决型 fail-open）。
- **后台界面（需声明 `admin_page` 权限，否则不触发）**：`filter.admin_head` / `filter.admin_footer`（≤128KB，原样注入后台 `</head>` / `</body>` 前，不过 ammonia）、`filter.admin_menu`（后台侧栏菜单项 ≤10 项，`href` 必须指向 `/admin/ext/<插件 id>/…`）、`filter.admin_post_form`（文章/页面编辑页表单区折叠面板，过 ammonia，≤32KB）。
- **动作**：`action.post.status_changed`（`from`/`to`、`actor_id`/`actor_role`）、`action.comment.deleted`、`action.comment.status_changed`、`action.user.login_failed`（`bad_password`/`locked`/`denied`/`twofa_failed`）、`action.user.logout`、`action.user.created`、`action.user.updated`（`changed` 列 `profile`/`email`/`password`/`role`/`twofa`，不回传密码）、`action.user.deleted`、`action.meta.created`、`action.meta.updated`、`action.meta.deleted`、`action.media.deleted`、`action.theme.installed`、`action.theme.deleted`、`action.cron.hourly`（需 `cron` 权限；`options.cron.last_hourly` 去重）。
- `crates/plugin-sdk` 新增对应 `HOOK_*` 常量并加入 `HOOKS` 列表；`docs/plugin-dev.md` 钩子表、入参/返回、权限规则与 WordPress / Typecho 对照表补全。

### Changed — 单一安装根 `/opt/pagella`

- 目录：`bin/pagella`（程序本体）、`config/config.toml`（原 `/etc/pagella/config.toml`）、`usr/themes/` 与 `usr/plugins/`（内置与用户同在 `usr/`）、`var/{blog.db,static,media,cache,backups}`（原 `/var/lib/pagella`；备份目录由 `backup/` 统一为 `backups/`）。
- 默认主题 `default`、4 个内置插件与后台资源 `admin.css`/`admin.js` 改由二进制内嵌（`crates/web/src/builtin.rs`），首次启动释放到 `usr/`；按 `usr/.builtin.sha256` 判断用户是否改过文件——没改过升级时覆盖为新版，改过则保留用户版本。旧布局 `<数据目录>/themes|plugins` 启动时自动迁入 `usr/`（同 id 以 `usr/` 现有版本优先）。
- 默认路径与配置迁移：`database.path` → `/opt/pagella/var/blog.db`，`cache.static_dir` → `/opt/pagella/var/static`，`media.dir` → `/opt/pagella/var/media`；`PAGELLA_SHARE_DIR` 移除（不再有外置 share 目录）；`/assets/admin/*` 由内嵌资源直接提供。
- 部署脚本同步：`install.sh`/`uninstall.sh`（默认只删 `bin/`，`--purge` 才删整个安装根）、`Dockerfile`（单镜像只留 `/opt/pagella`，`PATH=/opt/pagella/bin`）、`docker-compose.yml`（卷挂载点改为 `/opt/pagella/config`、`/opt/pagella/usr`、`/opt/pagella/var`，新增卷 `pagella_usr`）、`deploy/setup.sh`、`etc/pagella.service`、`etc/nginx.conf.example` 与 `deploy/nginx*.tmpl`（插件与主题资源指向 `/opt/pagella/usr/`）。
- `scripts/pack.sh`：二进制包不再带 `share/`、不再预压缩 `.br`（内置资源随二进制释放，动态压缩仍可用）；源码包带 `usr/` 取代 `share/`。
- 文档：`README.md`（安装、路径表、卸载说明）、`UPGRADE.md`（新增 `0.7.3 → 0.7.4` 裸机与 Docker 两套搬目录步骤）、`docs/plugin-dev.md`、`docs/theme-dev.md`、`etc/config.example.toml`、`deploy/dockerhub-pagella.md`、`docs/images/architecture.svg` 同步新路径。

### Notes 与已知边界

- 新增 27 个钩子的验收：`scripts/e2e.sh` 新增 73 项断言（`tests/e2e-hook-probe/` 探针插件覆盖 12 个 filter、14 个 action 的生效与计数，以及探针插件上传/启用/停用/删除全流程）；`action.cron.hourly` 与 `filter.admin_*` 的「无 `admin_page` 权限不触发」权限门未做 e2e，按实现与文档为准。
- `action.post.pinned` **未实现**（内容表没有置顶字段，置顶是主题/插件自定义能力）；P0 草案 28 个钩子本次落地 27 个。
- `filter.admin_head` / `filter.admin_footer` 是管理员可见面，输出原样注入不过 ammonia（需 `admin_page` 权限，等同管理员信任边界）。
- `filter.login` 是裁决点（放行/拒绝），不是 WP `authenticate` 那样能改写认证结果。
- 旧安装升级前必须按 `UPGRADE.md` 搬目录；直接换二进制不会自动找到旧位置。
- 其余边界沿用 0.7.3：WASM 插件未接、宿主 `http` 仅明文 `http://`、`mail_send` 只写 outbox 无 SMTP、进程插件无沙箱。
- WSL 下 `cargo test --workspace --offline` 全部通过；`scripts/e2e.sh` **PASS=299 FAIL=0 SKIP=0**（0.7.3 为 226 项，新增 73 项）。

## [0.7.3] - 2026-12-18

补齐插件系统短板：进程插件支持常驻工作进程与宿主回调（性能与能力不再「长短脚」），KV 新增原子自增，`http` / `assets` / `cron` / `mail` 权限全部落地，命令新增 `plugin install` / `plugin remove`，并把评论广告过滤做成内置原生插件 `comment-guard`（默认不启用，零进程开销）。无 schema 迁移；插件接口仍为 1，旧插件不改清单行为完全不变。

### Added

- **常驻进程模式 `stream = true`**（`crates/plugin/src/process.rs`）：清单加一行 `stream = true` 即启用工作进程池——最多 4 个并发进程、按需增长、调用完归还复用（后进先出）、空闲 120 秒回收、超时/崩溃/非法输出杀进程并在下次调用自动重建；协议改为逐行 JSON（宿主一行请求 ↔ 插件一行响应），`handle_output` 支持多行响应中的最终结果。不再为每次钩子调用启动一次解释器。
- **宿主回调（仅常驻模式）**：插件处理请求期间可写一行 `{"call":{"id":1,"op":"kv_incr","key":"…","delta":1}}`，宿主按 `capabilities` 鉴权执行后回一行 `{"call_result":{"id":1,"ok":true,"value":…}}`。支持 `kv_get` / `kv_set` / `kv_incr` / `kv_delete` / `kv_list` / `http_get` / `http_post` / `mail_send`，单次调用最多 32 次回调。
- **KV 原子自增**：`repo::kv_incr`（单写通道内读旧值 + 写新值，饱和 `i64`，旧值缺失或非整数按 0 计）；`HostApi` 新增 `kv_incr`；进程响应新增 `"kv_incr": {"键": 增量}`（单次与常驻模式均可直接写结果）；内置 `read-count` 改用原子自增，高并发浏览同一篇文章不再丢计数。
- **`http` 权限真正生效**：宿主内置最小 HTTP/1.1 客户端 `crates/plugin/src/httpc.rs`（cookie 无、仅明文 `http://`，单次超时 5 秒，响应体上限 1MB，支持 chunked 与 IPv6，不跟随重定向；`https://` 明确报错并提示在插件进程内自行请求），常驻插件通过回调 `http_get` / `http_post` 使用。
- **`assets` 权限真正生效**：内置插件 `share/plugins/<id>/assets/`、用户插件 `<data_dir>/plugins/<id>/assets/`，经 `/assets/plugins/<id>/<文件>` 访问，仅当插件已启用且声明 `assets` 时提供（压缩/ETag/缓存头沿用原有静态资源链路）。
- **`cron` 权限真正生效**：`action.cron.daily` 现在要求插件同时声明 `cron` 权限（与 `admin.page` 需 `admin_page` 同一规则），未声明不触发。
- **内置插件 `comment-guard`（评论广告过滤，默认不启用，不可删除）**：Rust 原生实现（`crates/plugin/src/comment_guard.rs` + `share/plugins/comment-guard/plugin.toml`），五类规则（链接数上限、短链/广告域名黑名单、关键词变体、疑似手机号、灌水）与 `reject` / `review` 两种处理方式，`admin.page` 后台扩展页展示累计拦截数、其中待审数、当前规则概要与最近 20 条拦截记录（统计用 `kv_incr` 原子自增，并发不丢计数；时间按站点时区）。后台插件页启用即可，无需上传、零子进程开销；同 id 不可重复安装，CLI 与后台均拒绝删除。
- **命令行插件管理**：`pagella plugin install <zip>`（与后台上传等价，安装后默认未启用）、`pagella plugin remove <id>`（别名 `uninstall`，内置插件不可删除）、`pagella plugin list` 增加类型列（`内置原生` / `进程·常驻` / `进程`）。
- **示例与文档**：`examples/plugin-demo` 升级为 `stream = true` 常驻模式并用回调 `kv_incr` 统计访问；`examples/plugin-comment-guard` 改为 Python 常驻写法参考（id 改为 `comment-guard-demo`，避免与内置冲突）；`docs/plugin-dev.md` 重写常驻模式、回调协议、`kv_incr`、权限现状、内置插件表、CLI 与 PHP / Node 示例；插件详情页与上传说明同步标注「进程插件·常驻」。
- **测试**：`kv_incr` 50 并发自增断言；`process_plugin` 新增常驻插件复用同一进程（n=1→2）、回调 `kv_incr` 累加、超时杀进程后重建、并发两调用扩展池；`httpc` URL 解析与 chunked 解码；`comment_guard` 五规则变体与 MockHost 端到端；e2e 改为断言内置 `comment-guard` 默认未启用 → 启用拦截 → 统计 → 待审 → 停用 → 不可删除，并覆盖 CLI `install` / `remove` / 内置不可删与常驻插件回调计数。

### Changed

- 插件列表 `PluginInfo` 新增 `stream` 字段；`site_json` 新增 `site.timezone`；进程请求新增 `"stream"` 字段与 `PAGELLA_PLUGIN_STREAM` 环境变量（仅常驻模式）。
- 后台插件列表「进程插件」徽标区分「进程插件·常驻」与「进程插件」；插件详情页「可运行」说明写明当前为常驻还是每次起子进程。

### Notes

- 无数据库迁移（schema 仍为 5），替换二进制或镜像重启即可；旧插件不写 `stream` 时行为与 0.7.2 完全一致。
- 如实的边界：WASM 执行引擎仍未接入（`wit/pagella-plugin.wit` 接口已定，插件会被标为不可执行）；宿主内置 `http` 客户端未链接 TLS，仅支持明文 `http://`，HTTPS 请在插件进程内用脚本语言自带库；宿主 `mail_send` 仍只写插件 KV `outbox` 与日志，没有内置 SMTP 发信实现；单次模式（不写 `stream`）的旧插件仍每次调用起子进程，改成 `stream = true` 并循环逐行读写即可获得常驻复用。
- 推荐：新写进程插件一律加 `stream = true`（示例 `examples/plugin-demo/plugin.py`）；评论过滤直接用内置 `comment-guard`。
- WSL 下 `cargo test --workspace --offline` 全部通过；`scripts/e2e.sh` 全部通过（PASS=226 FAIL=0 SKIP=0）。

## [0.7.2] - 2026-12-18

新增评论整条判定钩子 `filter.comment`，并附带示例插件「评论广告过滤（comment-guard）」，功能对标 WordPress Akismet / Typecho SmartSpam。无 schema 迁移；插件接口仍为 1，仅新增钩子（旧插件不受影响）。

### Added

- **插件钩子 `filter.comment`**：评论提交热路径中、写库之前调用（在 `filter.comment_text` 之后），入参 `{"post_id","comment_id","author","mail","url","text","ip_prefix","user_agent"}`，约定输出 `{"action":"allow|review|reject","reason":"…","text":"…"}`（字段均可省略）：
  - `reject`：评论不入库，向评论者返回 400 与「评论未能提交：<reason>」（`reason` 取前 100 字符、换行压为空格；为空时用默认提示「评论未能提交：疑似广告或垃圾内容」）；
  - `review`：评论入库为待审（`waiting`），后台「评论 → 待审」可见；
  - `text`：可选改写正文；改写后重新校验长度 1–5000，并按改写后的文本重算链接数（仍受站点设置「单条评论最多链接数」约束）；
  - 按插件 id 字典序链式执行；无插件挂该钩子时零开销（预计算 `has_hook` O(1) 跳过）；插件超时、报错或输出非 JSON 对象一律放行。
- **示例插件 `examples/plugin-comment-guard/`**（一个 `plugin.toml` + 一个 `plugin.py`，仅 Python 3 标准库，无第三方依赖）：五条规则——单条评论链接数超过上限、黑名单域名（短链/广告站，含正文裸域名）、广告关键词（全角转半角、去空格与符号、忽略大小写，可识别「加 微 信」类变体）、疑似大陆手机号、灌水（同字符连续重复 6 次以上）。命中后按设置 `reject`（默认，直接拒绝）或 `review`（转入待审）；`admin.page` 后台扩展页展示累计拦截数、其中待审数、当前规则概要与最近 20 条拦截记录（存插件 KV）。设置项：`action`、`max_links`、`keywords`、`blocked_domains`、`check_author`。
- **插件开发文档 `docs/plugin-dev.md`**：钩子表与说明新增 `filter.comment`，与 WordPress `pre_comment_approved`（Akismet / Typecho SmartSpam）对照。
- **e2e 新增 comment-guard 全流程断言**：上传 → 启用 → 正常评论通过 → 关键词/多链接/网址栏短链拒绝（400 带原因、不入库）→ 后台扩展页拦截统计 → 切换 review 后广告评论入库待审 → 停用后不再拦截 → 删除还原。

### Notes

- 无数据库迁移（schema 仍为 5），替换二进制或镜像重启即可。
- 进程插件每次钩子调用启动一次子进程：启用 `comment-guard` 后每条评论提交多一次解释器启动开销，停用插件即恢复；评论量大的站点可先观察再决定是否开启。
- 插件 KV 快照在调用开始时读取，高并发同时命中时 `comment-guard` 的统计计数为近似值（不影响拦截判定本身）。
- WSL 下 `cargo test --workspace --offline` 与 `scripts/e2e.sh` 全部通过（PASS=214 FAIL=0 SKIP=0）。

## [0.7.1] - 2026-12-18

修复 0.7.0 搜索限频的一处性能缺陷（无 schema 迁移、无行为语义变化）。

### Fixed

- **限频表清理不再每请求扫全表**：0.7.0 的 `rate_limit` 在限频表键数超过 4096 时，每个请求都会在持锁状态下对整张表做一次 `retain`。正常单一出口 IP 下键数很少不会触发；一旦同时出现大量不同客户端前缀（随机 IP 的扫描/爬虫、分散 IP 压测），搜索吞吐从约 3.5 万 rps 跌到约 1 万、p99 从约 53ms 涨到约 330ms。现在该清理只由原本每 5 秒执行的后台维护任务 `prune_mem_state` 统一负责（它本就负责 1 小时过期清理与超过 8192 键时按最近活跃裁剪到 4096），`rate_limit` 本身不再扫表。修复后同条件压测搜索 3.39–3.47 万 rps、p50 25–26ms、p99 53–59ms，与 0.6.9 持平。
- 限频语义不变：`/search` 仍为每个客户端 IP 前缀每 60 秒最多 60 次，超出 429；评论、登录等其它限频调用点口径不变。

## [0.7.0] - 2026-12-18

性能与防护优化：请求热路径减少重复计算与内存拷贝，搜索合并查询并按 IP 限频，评论批量写入改为多值插入与增量计数，另提供渲染分段耗时诊断开关。数据库 schema 不变（仍为 5），主题接口 1、插件接口 1 不变。

### Added

- **渲染分段耗时诊断**：设置环境变量 `PAGELLA_TRACE_RENDER=1` 后，文章 / 独立页面每次冷渲染输出一条 `target: pagella::trace_render` 的 info 日志（`kind="content"`，字段 `rels_us` / `author_us` / `toc_us` / `prevnext_us` / `comments_us` / `fields_us` / `render_us` / `total_us`）。默认关闭，不设置时无额外日志与开销。
- **搜索按 IP 限频**：公开搜索（`/search`）每个客户端 IP 每 60 秒最多 60 次，超出返回 429 纯文本「搜索太频繁，请稍后再试」。客户端 IP 提法与评论限频一致（`server.trust_proxy = true` 时取 `X-Forwarded-For` 首段）。

### Changed

- **缓存命中不再深拷贝响应**：渲染路由命中页缓存 / 搜索缓存时直接返回共享引用，不再复制响应头、正文与压缩体。
- **日令牌与渲染上下文复用**：Feed / Sitemap / Robots 复用按天派生的 CSP nonce（与页面同源），匿名页面请求少一次签名派生与若干字符串分配。
- **站点设置预解析**：`content_epoch`、`theme`、`site_timezone` 在加载设置时解析并随快照共享；后台保存主题文件或设置仅在主题或主题覆盖项变化时才重载主题。
- **文章页上下文组装减少正文拷贝**：模板上下文改用 `serde_json::Map` 直接组装，`post` / `page_content` 两个变量约定不变，正文整串拷贝由约 6 份降到 3 份；模板变量名与取值与 0.6.12 一致。
- **文章目录（TOC）按 `(id, modified_at)` 缓存**：内容未变时不再重复扫描整篇 HTML（上限 1024 条，超限整体清空）。
- **搜索查询合一**：FTS 命中路径由「COUNT + 取行」两条 SQL 合并为一条（内层窗口计数 + 外层取片段）；只在翻页越过末页且取不到行时补查一次精确总数，分页返回的总数与之前一致。
- **评论批量写入**：组提交批改为多值 INSERT（每块最多 64 行，`RETURNING id` 保持提交顺序），批末按批内通过条数增量更新 `comments_num`；单条路径 `comment_insert_with_count` 同步改为 `+1`。
- **维护任务**：每 5 秒的维护加入媒体缓存淘汰回收（此前 64MB 媒体缓存只进不出）；mimalloc 工作线程堆回收由每 5 秒一次降为每 60 秒一次。
- **杂项**：限频命中路径不再分配键字符串；插件钩子查询改为预计算集合 O(1) 判断；访问日志关闭时中间件不再克隆方法与路径；静态页探测由同步 `exists` 改为异步 `try_exists`。

### Notes

- 无数据库迁移（schema 仍为 5），替换二进制或镜像重启即可。
- 搜索限频对正常访客无感；若站点部署在共享出口 NAT 后（大量用户同一出口 IP）或压测本机直连，60 次/分钟会触发 429。窗口 60 秒、阈值 60 次为代码内常量（`crates/web/src/public.rs` 的 `SEARCH_RATE_MAX`）。
- 评论批写改为增量计数，前提是 `comments_num` 与已通过评论数一致；后台审核、删除与导入路径本就每次重算，存量数据无偏差即可，本版上线前已按不一致校验 SQL 核对。

## [0.6.12] - 2026-12-18

自定义字段与修订版本：每篇内容可附加「名称 → 值」的自定义字段，主题模板里直接读取；每次保存更新前自动把旧版本存入修订历史（每篇最多保留 50 条），可在后台或 JSON 接口里查看并回滚。数据库 schema 4 → 5（新增 `content_fields`、`content_revisions` 两张表，启动时自动迁移）；主题接口 1、插件接口 1 不变。

### Added

- **自定义字段（`content_fields` 表，schema 5）**：`migrations/0005_fields_revisions.sql` 新建 `content_fields(cid, name, value)`（主键 `(cid, name)`）与 `idx_fields_name` 索引，随内容删除一并清理。每篇内容最多 30 个字段；名称去首尾空白后不能为空、不能含空白或控制字符、最多 64 字；值去首尾空白、最多 10000 字；同名后者覆盖前者；保存时整体替换。后台文章 / 页面编辑页新增「自定义字段」面板（增删行、回显已存字段）；JSON 接口的条目返回 `fields` 对象，创建 / 修改接受 `fields` 对象（整体替换，传 `null` 清空，不传保持原值，数字与布尔转成字符串）。
- **主题模板读取 `post.fields`**：内容页（`post.html` / `page.html`）模板上下文新增 `post.fields`（同时作为顶层 `fields` 暴露），纯字母名称写 `{{ post.fields.subtitle }}`，中文或带连字符的名称写 `{{ post.fields["副标题"] }}`；说明见 `docs/theme-dev.md`。
- **修订历史（`content_revisions` 表，schema 5）**：每次保存更新前把旧版本（标题、正文、状态、别名、链接、模板、摘要与当时的自定义字段快照）写入修订历史，与最新一条修订相同则去重，每篇最多保留 50 条、超出删最旧；删除内容时一并清理。后台编辑页新增「历史版本（N）」入口：列表显示时间、修改人、状态、标题、摘要与当时的字段，可一键回滚或删除（审计 `content.revision.restore` / `content.revision.delete`）；回滚以当前内容为底，只覆盖修订里的标题 / 正文 / 状态 / 别名 / 链接 / 模板 / 自定义字段，分类、标签、评论开关、密码、排序、封面保持不变，回滚前的当前版本自动进入历史。
- **JSON 接口修订端点**：`GET /api/v1/posts/{id}/revisions`（新的在前，`limit` 默认 50、上限 100，含正文与字段快照）、`POST /api/v1/posts/{id}/revisions/{rid}/restore`（回滚，审计 `api.post.revision.restore` / `api.page.revision.restore`）；权限与文章写接口一致（admin / editor 可操作全部，author 仅自己的内容）。
- **导出 / 导入带自定义字段**：后台「导出 JSON」顶层新增 `fields` 数组（`{cid, name, value}`，也兼容 `[cid, name, value]` 三元组），`pagella import` 与后台工具页导入 Pagella JSON 时一并还原。修订历史不进 JSON 导出，只随数据库备份保存。

### Changed

- **`SCHEMA_VERSION` 4 → 5**：启动或 `pagella migrate` 时自动执行 `migrations/0005_fields_revisions.sql`（只新增两张表与索引，不改动既有表与数据），迁移前自动留 `blog.db.bak` 的既有流程不变；`/healthz` 的 `schema` 字段输出 `5`。
- **后台「恢复备份」兼容旧结构**：schema ≤ 4 的备份没有 `content_fields` / `content_revisions` 表，恢复后这两张表为空、不尝试从备份拷贝；schema 5 的备份连同字段与修订一起恢复。

### Notes

- 升级到 0.6.12 首次启动会自动迁移到 schema 5（仅新增两张表，不改动既有数据）；升级前建议先 `pagella backup`。
- 修订历史随内容保存在 `blog.db` 里（每篇最多 50 条，含正文全文），数据库体积会随编辑次数增长；`blog.db` 备份已包含全部修订。
- 已删除的修订无法恢复；从 schema ≤ 4 的旧备份恢复后，该备份里没有的自定义字段与修订历史不可找回。

## [0.6.11] - 2026-12-18

修复 Typecho `.dat` 导入的正文处理：此前正文原样入库，`<!--markdown-->` 标记残留、HTML 正文也没有转成 Markdown；现在按 Typecho 规则区分 Markdown 与 HTML 分别处理。数据库 schema 不变（仍为 4），主题接口 1、插件接口 1 不变。

### Fixed

- **Typecho `.dat` 导入剥掉 `<!--markdown-->` 标记**：以该标记开头的正文是 Typecho 1.2+ 的 Markdown 文章，导入时剥掉标记及其所在行（兼容 BOM、前置空行、`\r\n` 换行），正文原样保留，不再把 `<!--markdown-->` 写进数据库或渲染结果。
- **Typecho 的 HTML 正文转为 Markdown**：不带 `<!--markdown-->` 标记的正文按 Typecho 语义是 HTML（老编辑器或手写 HTML 的文章 / 页面 / 草稿），导入时复用与 WordPress WXR 相同的 `html_to_markdown`（标题、加粗斜体、链接、图片、列表、引用、代码、表格等转为 Markdown 语法，`<script>` / `<style>` 剔除），不再把整段 HTML 原样塞进 `contents.text`。

### Notes

- 仅影响之后新导入的内容；用 0.6.10 导入过 Typecho 备份的站点，已有条目的 `contents.text` 不会自动重写（同 slug 重复导入会跳过），需要修正请先删除旧条目或导入到新库后再执行 `pagella import`。
- 升级无需迁移（schema 仍为 4），替换二进制或镜像重启即可。

## [0.6.10] - 2026-12-18

数据导入与 JSON 发布接口：新增应用令牌与 `/api/v1` JSON 接口（文章 / 独立页面 CRUD、分类与标签），新增四种来源的内容导入器（命令行与后台工具页共用同一实现）。数据库 schema 3 → 4（新增 `api_tokens` 表，启动时自动迁移）；主题接口 1、插件接口 1 不变。

### Added

- **应用令牌（`api_tokens` 表，schema 4）**：`migrations/0004_api_tokens.sql` 新建 `api_tokens(id, user_id, name, token_hash, prefix, created_at, last_used_at, expires_at)` 与 `idx_api_tokens_user` 索引；令牌明文为 `pgl_` 加 64 位十六进制，库中只存 SHA-256 哈希与 `pgl_` 前缀，明文只在创建时显示一次；`expires_at = 0` 表示永不过期；每人上限 50 个；`last_used_at` 按 60 秒节流写入；删除用户时令牌级联删除。
- **CLI `pagella token create | list | revoke`**：`create --user <登录名> [--name <名称>] [--days N]` 生成令牌并打印明文与 `curl` 调用示例（只显示一次）；`list [--user <登录名>]` 列出前缀、所属用户、名称、创建时间、最后使用、过期时间，不显示明文；`revoke <编号>` 立即失效。
- **后台个人资料页「API 令牌」卡片**：创建需输入当前账号密码确认，可设名称与有效天数（0 为永不过期）；创建成功后页面显示一次明文与调用示例；列表显示前缀、名称、创建时间、最后使用、过期状态，可逐个撤销（前端二次确认）；记录审计 `token.create` / `token.revoke`。
- **JSON API v1（`/api/v1`）**：Bearer 令牌认证（`Authorization: Bearer pgl_…`），提供 `GET /api/v1/me`、`GET/POST /api/v1/posts`、`GET/PATCH|PUT/DELETE /api/v1/posts/{id}`、`GET/POST /api/v1/metas`。列表支持 `type` / `status` / `limit` / `offset`（`limit` 默认 20、限制在 1–100），返回 `{"items","total","limit","offset"}`；条目字段与后台一致（不含渲染后的 `html`），含 `categories[]`、`tags[]`、`comments_num`、`views`、`url`、`password_protected` 等。PATCH 只改给出的字段（`type` 不可改，`cover_media_id` 传 `null` 清空；分类/标签未给时沿用原值）；独立页面走 `type=page`，同样支持自定义链接 `url_path`、排序 `sort_order`、模板 `template`；分类 / 标签创建仅 admin/editor。权限与后台角色一致：admin/editor 读写全部，author 只能读写自己的内容，`visitor` 或未激活账号一律 403。每个令牌限流 300 次/分钟（超限 429 并带 `Retry-After: 60`）；令牌过期返回 401 `token_expired`，撤销后返回 401 `unauthorized`。错误体统一为 `{"error":{"code","message"}}`，401 带 `WWW-Authenticate: Bearer realm="pagella"`；未知路径 404、不支持的方法 405。记录审计 `api.post.*` / `api.page.*`。
- **公共写入路径 `content_write`**：后台文章保存与 JSON 接口共用同一套保存逻辑（内容过滤钩子、Markdown 渲染、摘要与 html 哈希、slug 规范化去重、链接冲突校验、分类标签关联、评论计数刷新、缓存失效与静态页重建），避免两套写入行为漂移；API 额外写审计。
- **内容导入器（`crates/web/src/import.rs`）**：自动识别四种来源——Pagella JSON 导出、WordPress WXR（文章 / 页面 / 分类标签 / 评论；附件、修订版、菜单等忽略并计数）、Typecho `.dat` 备份（解 PHP 序列化缓冲、按 cid 映射评论与父子关系）、带 front-matter 的 Markdown 目录或单个文件；WordPress 与 Typecho 的 HTML 正文转为 Markdown；评论按旧 id 多轮映射父子关系（父评论缺失时降为顶层）；同 slug 或批内重复的内容整篇跳过并连带跳过其评论，同一份备份重复导入保持幂等；写审计 `import.run`，导入后触发静态页重建。
- **CLI `pagella import <路径> [--dry-run] [--author <登录名>]`**：路径可为导出文件或 Markdown 目录 / 单文件；`--dry-run` 只解析并预估导入 / 跳过条数，不写库；默认作者为第一位管理员，可用 `--author` 指定；输出来源、内容与评论的导入及跳过条数。
- **后台「工具」页导入卡片复用同一导入器**：支持粘贴 Pagella JSON / WordPress WXR / Typecho `.dat` / Markdown 文本，按站点时区解析，成功后跳回工具页并提示。
- **CLI `pagella user add` 角色校验对齐后台**：只接受 `admin` / `editor` / `author` / `visitor`（与数据库约束一致，移除了并不存在的 `contributor` 选项）。

### Changed

- **`SCHEMA_VERSION` 3 → 4**：启动或 `pagella migrate` 时自动执行 `migrations/0004_api_tokens.sql`，迁移前自动留 `blog.db.bak` 的既有流程不变；`/healthz` 的 `schema` 字段输出 `4`。
- **后台「恢复备份」兼容旧结构**：备份库没有 `api_tokens` 表（schema ≤ 3）时，恢复后清空当前令牌、不尝试从备份拷贝；schema 4 的备份则连同令牌一起恢复。
- 后台「工具」页导入说明同步列出四种来源与命令行入口。

### Notes

- 升级到 0.6.10 首次启动会自动迁移到 schema 4（仅新增 `api_tokens` 表，不改动既有表与数据）；升级前建议先 `pagella backup`。
- 令牌等同于账号权限，请当作密码保管：明文只显示一次，遗失只能撤销后重建；怀疑泄露时立即在后台「个人资料 → API 令牌」或 `pagella token revoke <编号>` 撤销。令牌调用不经过两步验证（TOTP）二次确认，请勿在共享或不可信的环境里创建令牌。
- 导入器遇到已有同 slug 的内容采取跳过而非覆盖；需要更新已有文章请走后台编辑或 `PATCH /api/v1/posts/{id}`。WordPress 附件（图片等媒体）不会自动下载，需另行搬运。
- 旧版（schema ≤ 3）备份恢复后，当前账号的 API 令牌会被清空（旧备份里本就没有令牌数据）。

## [0.6.9] - 2026-12-18

响应速度全链路优化：读路径去掉每请求的重复分配/查询与写锁争用，评论写入改为并发组提交。数据 schema 仍为 3，主题接口 1、插件接口 1 不变；无迁移。

### Changed

- **站点选项共享快照**：`AppState.site` 改为 `RwLock<Arc<SiteOptions>>`，`site_opts()` 只做原子引用计数自增（原每请求深拷贝一份 HashMap）；设置变更时整体替换 `Arc`。
- **公开页令牌按天缓存**：新增 `AppState.day_tokens` 缓存当天派生的 `(nonce, csrf_token)`（`public_day_tokens()`），`request_tokens` 改用它，每请求省两次 HMAC-SHA256 与 hex 分配；跨天自动重算。
- **浏览数内存聚合**：`record_view` 只累加内存计数 `views_pending`，文章页渲染显示 `c.views + pending_views(c.id)`（展示值不回退）；维护任务每 5 秒与优雅停机时用 `repo::add_views_batch` 批量落盘（单写锁、单事务、每 500 项一条 `CASE` 批量 `UPDATE`），失败增量回填下次重试。渲染路径不再拿数据库写锁。
- **评论写入组提交**：`comment_post` 改走 `comment_writer_loop`（mpsc 队列 + oneshot 回执）：并发排队时把当前队列合并为一批（单批上限 128 条）交给 `repo::comments_insert_batch` 一次写入——单写锁、单事务、逐条 `INSERT`、事务末尾对批内不同内容 id 各刷新一次 `comments_num`；低并发时队列里只有一条立刻执行，与单条写入同延迟。原 `comment_insert_with_count` 保留。
- **插件热路径快速跳过**：新增 `PluginEngine::has_hook`；`filter.head` / `filter.footer` / `filter.comment_text` / `action.post.view` / `action.comment.created` / `action.comment.approved` 在没有插件挂载对应钩子时不构造 JSON、不调度插件引擎。
- **侧栏小工具数据缓存**：新增 `widgets_snapshot()`，`recent_posts` / `categories` / `tags` 按 `content_epoch` 缓存 30 秒（`widgets_cache`），写路径 bump epoch 即失效；未命中渲染不再每次多做 4 次查询。
- **缓存命中先直查**：`cache::get_or_try_in` 先 `cache.get`，命中即返回（原每命中查询两次 moka）；未命中才走单飞，仍区分 `Miss` / `Wait` 记数。`security_headers()` 改为 `&'static` 切片、新增 `CSP_BASE` 常量与 `csp_base_header()`（`OnceLock<HeaderValue>`）供中间件零分配插入；`/healthz` 用启动快照 `schema_version` 替代每次 `PRAGMA user_version`。

### Fixed

- 空闲串行延迟（Windows 本机回环，0.6.8 → 0.6.9，连续 keep-alive 30 次取 p50）：`/healthz` 0.29→0.13ms、`theme.js` 0.33→0.17ms、`/` 0.16→0.12ms、`/page/2/` 0.22→0.14ms、`paper.css` 0.21→0.17ms；文章页热命中 0.13–0.14ms（与 0.6.8 持平，已是缓存直出）；评论 POST p50 0.82→0.60ms（20 个不同文章各 1 次）、同篇 5 连发 0.82→0.63ms（低并发下合并掉一次写锁与提交）。真实冷路径（全新进程首次访问）：100 篇文章冷渲染 p50 1.16ms、10 个不同搜索词冷搜索 p50 1.19ms（服务端日志 miss 平均 0.31ms / 0.82ms）。错误密码登录 5 次实测 100.26–120.78ms（argon2 口令校验，设计如此，未改动）。
- 1000 并发六阶段（0.6.8 → 0.6.9）：pages 22,227→37,011 rps（p99 78.6→48.2ms）；search 22,932→35,996 rps（p99 93.3→49.9ms）；mixed 8,931→22,324 rps（p99 1,160.9→131.7ms）；comments500（500 并发评论）671.5→5,972.8 rps（p99 773.6→136.6ms）；mixed 60 秒长跑 6,975→23,054 rps（p99 1,375.1→144.3ms）。服务端日志全程无 5xx；混合压测服务端 ≥500ms 慢请求由 33,318 条降为 0 条（0.6.9 日志最大 275ms）。
- 进程内存峰值下降：RSS 390.6→310.8MB、Private 651.2→583.1MB（混合压测阶段，0.6.8 → 0.6.9）。
- 新增 `comment_insert_with_count_and_views_batch`、`comments_insert_batch_groups_counts` 单元测试。

### Notes

- 浏览数入库最多滞后约 5 秒（页面展示实时叠加内存增量，不滞后）；进程异常退出（非优雅停机）可能丢失最后约 5 秒的浏览增量。
- 并发评论合并写入时，若批内任一条失败则整批回滚，该批请求均返回 500「评论提交失败」；单条字段校验等前置错误仍在入队前单独返回，不进批次。
- 侧栏小工具数据（最近文章 / 分类 / 标签）最长缓存 30 秒；文章、分类、标签、设置变更会 bump epoch 立即失效，评论提交不触发该快照刷新。
- 升级只需替换二进制 / 拉取 `0.6.9` 镜像，配置与数据库无需改动。

## [0.6.8] - 2026-12-18

高强度压测暴露的四项瓶颈收口：评论写风暴下的缓存反复失效、单飞等待被误记为命中、404 与超长搜索词占满渲染队列、静态重建占用请求渲染预算。数据 schema 仍为 3，主题接口 1、插件接口 1 不变；无迁移。

### Changed

- **评论失效 2 秒去抖**：`comment_vers` 由 `HashMap<i64, u64>` 改为 `CommentVers`（`CommentVer { ver, applied_at, pending_at }`）。`bump` 在窗口外立即把版本号 +1，窗口内只记录 `pending_at`；读取方按 `now - applied_at >= COMMENT_VER_DEBOUNCE_SECS (2)` 惰性生效，无后台任务。一篇文章短时间多条评论合并为一次缓存失效，不再逐条清掉文章页缓存。
- **缓存来源改为三态 `CacheOutcome`**：`get_or_try_in` 区分 `Miss`（本次执行了渲染）、`Hit`（直接取到）、`Wait`（未执行渲染，等到了并发的单飞结果）；新增 `Metrics.cache_waits`、`/healthz` 的 `cache_waits` 字段与访问日志 `cache:"wait"`。原先等待者被记作 hit，掩盖了真实未命中量。
- **404 共享负缓存**：`is_cacheable()` 不再排除 `Route::NotFound`，所有 404 共用 `p:.../__404:-:c0` 一个缓存条目（仍受 TTL 约束）；`Route::BySlug` 在路由阶段确认 slug 不存在时直接转 `NotFound`，不再进渲染层重复查两次 `content_by_slug`。
- **搜索词长度上限**：`SEARCH_Q_MAX_CHARS = 64`（`trim` 后按字符计）；超过上限的 `GET /search/?q=…` 在路由阶段直接返回 400「搜索词过长（最多 64 个字符）」，不进渲染闸门、不查 FTS/LIKE、不写搜索缓存。
- **静态重建不占请求渲染预算**：`render_uncached(..., use_permit)`，只有请求路径（含缓存未命中的渲染）申请全局 `render_sem`（32 并发）；`pagella-static` 后台补建线程（`allow_cache=false`）不再占用该预算。
- **动态渲染 br 按体积降档**：`dynamic_br_quality(len)`：≥256KB 用 q=2、≥64KB 用 q=3、其余 q=4。静态重建渲染不再额外压一份 br（`RenderCtx.br=false`，落盘 `.br` 仍由静态写页以 q=11 生成）。

### Fixed

- 1000 并发混合压测中恶意路径（随机 404 / 超长 slug / 超长搜索词 / 超长 POST 路径）把渲染队列占满导致整站卡在 5s 级超时的问题：abuse 阶段由 435.8 升至 9,780.9 rps（约 22 倍），p99 由 4,933.7ms 降到 255.3ms。
- 60 秒长时混合压测吞吐由 2,222.8 升至 6,974.9 rps（约 3.1 倍），p99 由 1,853.7ms 降到 1,375.1ms。
- 新增 `dynamic_br_quality_shifts_by_size`、`single_flight_waiter_is_reported_as_wait`、`comment_vers_debounce_merges_bursts_and_applies_lazily` 单元测试。

### Notes

- 评论提交后文章页（含评论数 / 新版块）最长约 2 秒后才反映新评论，属去抖预期；后台编辑等其它失效路径仍即时生效。
- 404 页由全站共享一个缓存条目，页内按天派生的 CSP nonce 对所有 404 相同（既有匿名渲染设计，未改动）。
- 升级只需替换二进制 / 拉取 `0.6.8` 镜像，配置与数据库无需改动。

## [0.6.7] - 2026-12-17

双镜像并为单镜像：只需拉一个 `izyw/pagella`，Pagella 程序与 Nginx 反代（ngx_brotli、HTTP/3、静态页直出）在同一个容器里；`izyw/pagella-web` 退役，Caddy 降级档（simple）与 `--profile` 一并移除。

### Changed

- **镜像合一**：`Dockerfile` 重写为三段构建（brotli 模块 → Rust 二进制 → `nginx:1.28.0-bookworm` 运行基）；一个镜像同时含 `/usr/local/bin/pagella`、Nginx 主配置与两份 server 模板、`/opt/pagella/share/`；`Dockerfile.web` 删除。
- **容器入口重写**（`deploy/docker-entrypoint.sh`）：root 启动入口脚本（为绑 80/443 与降权 Pagella 进程）；按 `NGINX_CONF` 选模板并用 `envsubst '${DOMAIN}'` 渲染 `/etc/nginx/conf.d/default.conf`（替代原官方入口的模板机制）；修正 tmpfs `/var/cache/nginx` 属主；初始化 / 迁移 / 非 serve 子命令一律降权到 uid 1000 的 `pagella` 用户执行；后台起 pagella serve，等健康检查通过再起 nginx（`daemon off`）；SIGTERM/SIGINT 时 nginx 优雅退出、pagella 收 TERM；任一进程退出即整体退出。
- **Compose 收敛为一个常驻服务**：`docker-compose.yml` 只剩 `app`（+ 按需 `certbot`）；移除 `web`、`caddy` 服务与 `caddy_data` / `caddy_config` 卷；`mem_limit` 由 512m 调为 768m（应用 + nginx 合计）；因 root 入口去掉了 `cap_drop: ALL` 与 `no-new-privileges`；新增 `./certbot/conf`、`./certbot/www` 只读挂载到 `app`，`tmpfs /var/cache/nginx` 移入 `app`。
- **一键脚本去档位**：`deploy/setup.sh` 移除 `--profile nginx|simple`、`--profile` 参数与 `COMPOSE_PROFILES`；第 4 步改为单镜像说明（本地已有同版本镜像时跳过拉取，离线导入只需 `docker save izyw/pagella:<ver>`）；启动、健康检查、证书与 HTTPS 模板切换全部针对 `app` 单容器；证书续期 cron 的 reload 改为 `docker compose exec -T app nginx -s reload`；删除 `deploy/Caddyfile`。
- **构建与打包**：`scripts/docker-build.sh` 只构建/断言/推送 `pagella:<ver>`（断言新增镜像内 `nginx -t`）；`scripts/pack.sh` 不再携带 `Dockerfile.web` 与 `Caddyfile`；`scripts/e2e.sh --oneclick` 去掉 `--profile simple`。
- **文档**：`deploy/dockerhub-pagella.md` 改写为单镜像部署（快速试跑可 `-p 8080:80`，正式部署走 HTTP → certbot → HTTPS 模板）；`deploy/dockerhub-pagella-web.md` 改为已合并通知；`README.md`、`UPGRADE.md`（新增 0.6.6 → 0.6.7 升级说明：先 `docker compose down --remove-orphans` 停旧 web）、`deploy/get.sh`、`deploy/.env.example` 同步更新。

### Notes

- 数据 schema 仍为 3，无迁移；程序代码未改，升级只需换镜像 / 发布包。
- 旧 `app` 容器若曾单独限制 `cap_drop` / `no-new-privileges`，升级时必须使用新版 compose 文件，否则 nginx 无法绑 80/443。
- 宿主机上的 `deploy/nginx-main.conf` 与 `deploy/*.tmpl` 不再被挂载进容器（模板已内置于镜像），修改后需重新构建镜像。

## [0.6.6] - 2026-12-17

部署脚本提示补全：一键脚本在拉取镜像前先讲清楚会拉哪两个镜像、各自是什么，不再让人误以为要逐个安装或运行。

### Changed

- `deploy/setup.sh` 第 4 步先打印本次拉取的镜像清单（nginx 档：`pagella` 应用 + `pagella-web` 反代；simple 档：`pagella` 应用 + `caddy:2` 反代），并注明两者由 `docker compose` 一并调度、不需要分别 `docker run`；拉取完成行标出档位对应的镜像组合。
- Docker Hub 两份说明文档的旧版本清单补全为 `0.6.1`–`0.6.5`（此前漏列 `0.6.4`）。

## [0.6.5] - 2026-12-17

高压内存与响应尾延迟治理：针对 600 并发长时混合压测暴露的内存持续上涨、数秒级响应尖刺与超时，收紧请求路径分配、后台渲染 / 压缩并发与空闲页归还，数据 schema 3、主题接口 1、插件接口 1 均不变。

### Fixed

- **请求路径同步写静态页导致高并发卡顿**：缓存未命中渲染不再在 HTTP 请求线程里同步写 `.html` / `.html.br`（q=11）文件，改为缺失静态页入队由独立 `pagella-static` 线程批量补建，避免请求线程被磁盘与压缩阻塞。
- **brotli 压缩固定 4MB 滑窗导致内存暴涨**：压缩窗口按输入长度自适应（≤64KB 用 lgwin 16，逐级到 ≥1MB 用 22），常见页面压缩内存下降一个数量级，压缩结果仍可被标准 brotli 解码。
- **缓存计权遗漏元数据导致实际占用超过上限**：页面缓存与搜索 / 公开分享缓存的计权公式现计入 key、响应头、ETag、Content-Type 与全部 body，并把结构体 / 容器开销纳入估算，容量上限 64MB 真正生效。
- **清缓存漏清搜索缓存**：全站清缓存（后台编辑、主题/设置变更、`refresh_site` epoch 变化）同时清空搜索缓存，不再残留到 TTL 过期。
- **动态渲染无并发上限**：新增全局渲染闸门（32 并发），文章 / 列表 / 搜索 / 评论页渲染与 Feed / Sitemap / Robots 生成统一受控，避免瞬时高并发把内存与尾延迟打爆。
- **Feed / Sitemap / Robots 每次全量渲染**：改走主 moka 缓存（键含 epoch / 主题 / 渲染器版本），命中直接返回原始体或 br 压缩体。
- **缓存淘汰与内存状态表回收滞后**：后台维护任务改为每 5 秒推进 moka 淘汰与 TTL 回收、清理限频 / 登录失败表，并触发各 tokio 工作线程的 mimalloc 强制回收（`mi_collect(true)`）；`comment_vers` 超过 65,536 项时整体重置并清页面缓存（旧实现 `retain` 永不删项）。
- **静态重建线程 / argon2 阻塞线程的分配器大块滞留**：`pagella-static` 每批完成后、argon2 口令校验结束后在各自线程强制回收空闲页，避免 q=11 压缩缓冲或 64MB 级 argon2 内存在后台线程堆中长期占住提交内存。
- **超大评论请求体被整段读入内存**：评论提交对 `Content-Length > 64KB` 直接返回 413 并 `Connection: close`，不读取请求体，也避免 keep-alive 连接读缓冲被恶意大包撑大后长期占用。
- **SQLite 单连接内存参数偏大**：连接池由 16 降到 8；每连接页缓存由 32MB 降到 4MB、映射上限由 256MB 降到 64MB，临时表改为文件存储，并增加 WAL `journal_size_limit`（64MB）防止日志无限增长。
- **每请求无效分配**：移除观测中间件里未使用的 Accept-Encoding 字符串拷贝与随机字节读取。

### Added

- `/healthz` 增加缓存计权字节、缓存上限、搜索缓存条目 / 计权、内存限频表规模与评论版本数指标，便于在生产环境观察内存压测效果。
- `PageCache` 权重计算、自适应 brotli 窗口、清缓存同步清搜索缓存的单元测试。

## [0.6.4] - 2026-12-17

性能与稳定性修复：针对极限压力测试暴露的问题逐项收敛，数据 schema 3、主题接口 1、插件接口 1 均不变。

### Fixed

- **保存含 `&` 的中文文章导致进程崩溃**：`unescape_html` 的 12 字节窗口末端可能落在多字节字符中间并触发 panic；窗口末端现回退到字符边界，补齐回归单测。
- **评论写路径全站雪崩**：评论提交 / 审核 / 删除不再 `bump_epoch` 全站缓存、不再触发全站 126 页重建；改为只让该内容页的 moka 缓存键失效（评论版本号），受影响的静态页（文章页 + 可能展示评论数的首页 / 归档 / 年月 / 所属分类与标签第 1 页）入队攒 5 秒做局部增量重建，队列去重、防抖并由独立后台线程单飞执行。
- **并发静态页重建竞态**：原子写的临时文件名改为 `{文件}.tmp-{pid}-{序号}`（进程内自增），`rename` 失败时有限重试，消除并发写同目标时的撞名与 `os error 2/3` 警告。
- **搜索并发瓶颈**：搜索路由接入独立的 moka 短期结果缓存（30 秒 TTL、16MB 上限、同键单飞），响应启用 brotli 预压缩。
- **登录接口可被用来打满 CPU**：argon2 校验 / 哈希统一经并发信号量限流（新配置 `security.argon2_max_concurrency`，默认 2，拿不到许可直接提示「服务繁忙」）；同一用户名跨 IP 累计失败达 20 次同样临时锁定 15 分钟（单 IP 维度仍为 5 次）；已过期的登录失败记录定期清理。
- **访问日志拖慢高并发**：日志写入改为独立线程异步批量落盘（队列有界，满时丢弃不阻塞请求）；新增配置 `log.access`（默认 `true`）可关闭逐请求访问日志。
- **静态页产物逐秒抖动**：模板输出只转义 `< > & " '`，不再把 `/` 转成 `&#x2f;`；公开页 CSRF 无状态令牌、评论表单 `_ts` 与 CSP nonce（按天由 `secret_key` 派生，匿名渲染与静态落盘共用）均按天取整，使同一天内重复渲染逐字节一致，Etag 与 304 不再随缓存桶或重建抖动。
- 版本号 `0.6.4` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

### Added

- `etc/config.example.toml`：`[security] argon2_max_concurrency`、`[log] access`。

## [0.6.3] - 2026-12-17

永久链接可自定义：自由模板、日期式与 `.html` 后缀、单篇自定义链接。数据 schema 由 2 升到 3（新增 `contents.url_path` 列与部分唯一索引，旧库打开时自动迁移）；主题接口 1、插件接口 1 不变。

### Added

- **自由链接模板**：站点设置「文章永久链接规则」由固定三选一下拉改为可自由填写的文本输入（带预设候选），支持变量 `{slug}`、`{id}`、`{year}`、`{month}`、`{day}`、`{category}`（首个分类别名，无分类取 `uncategorized`，日期按站点时区）。模板须以 `/` 结尾（目录式，如 `/{year}/{month}/{slug}/`、`/{year}/{month}/{day}/{slug}/`）或 `.html` 结尾（文件式，如 `/{category}/{slug}.html`），至少含 `{slug}` 或 `{id}`，首段不得占用保留前缀（`admin`、`assets`、`media`、`static`、`category`、`tag`、`archives`、`page`、`search`、`feed`、`atom`、`comment`、`healthz`、`__404`、`well-known`、`sitemap.xml`、`robots.txt`）；旧内置模板 `/archives/{id}/`、`/archives/{id}/{slug}/` 仍合法。
- **单篇自定义链接**：每篇文章 / 页面编辑页新增「自定义链接」输入框（留空按模板自动生成），保存时校验格式（≤200 字符，仅 ASCII 字母数字与 `- _ . ~ /`，目录式自动补尾 `/`，文件式只允许 `.html` / `.htm`）并与其它内容的有效链接查重，冲突时提示占用者；编辑页同时显示「当前访问地址」与「文章链接规则」。
- **新路由形态**：`Route::ByPath` 统一承载日期式、`.html` 后缀、自定义与任意多段路径，由按 `content_epoch` 缓存的内存索引（`AppState::path_index`）解析为内容 id；旧单段地址 `/{slug}/` 若已不是规范链接，301 到新地址。
- **文件式静态落盘**：末段含 `.` 的链接写到 `static/<路径>` 文件本身（如 `/tech/hello.html` → `static/tech/hello.html`），压缩文件同名追加 `.br`；三处 Nginx 配置模板新增 `if (-f $document_root/static$uri) { rewrite ^ /static$uri last; }` 守卫，`brotli_static` 自动选 `.html.br`。
- **数据库迁移 `migrations/0003_url_path.sql`**（schema 3）：`contents` 增加 `url_path` 列（默认空串）与部分唯一索引 `uq_contents_url_path`。

### Changed

- 默认模板仍为 `/{slug}/`，升级后既有链接不变。
- 列表页、文章页、上 / 下一篇、评论回跳、Feed、Sitemap 与搜索结果的链接统一由模板引擎计算（分类取首个分类别名）；页面（page）固定 `/<别名>/`，不受文章模板影响。
- 有效链接或发布状态变化、删除已发布内容时轮换 `static/`（同全站级流程），旧链接的静态文件（含 `.br`）随之退休，不再被 Nginx 直出。
- 导入 JSON 支持 `url_path` 字段；导出天然包含该字段。
- 版本号 `0.6.3` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

## [0.6.2] - 2026-12-17

文档与安装说明修订，无新增功能；数据 schema 2、主题接口 1、插件接口 1 均不变。

### Changed

- `README.md` 按主流自托管项目结构重排：一句话定位 → 截图 → 快速开始（一键部署 / 已有 Docker 单容器 / 手动 Docker Compose / 裸机安装 / 卸载）→ 功能 → 设计主线 → 路径与配置 → 命令行 → 主题与插件开发 → 安全 → 当前限制 → 技术选型。
- 开篇给出具体组成清单：可执行文件 `pagella`、SQLite 数据库 `blog.db`、`share/` 资源目录，并注明每种运行形态下可执行文件的出处。
- 新增「已有 Docker：先用一个容器跑起来」单容器 `docker run` 命令；补全手动 Docker Compose 的完整步骤（`.env` 配置 → 一条命令起 app + web → 健康检查 → HTTPS 证书两步）。
- 修正手动 Docker Compose 说明中的两处错误：管理员初始密码变量为 `PAGELLA_INIT_ADMIN_PASS`（原写作 `ADMIN_PASS`，照做会用 `.env.example` 中的公开默认密码建站）；申请证书前需先启动 `web` 服务（80 端口已监听）。
- 版本号 `0.6.2` 同步至 `Cargo.toml`、`Cargo.lock`、`Dockerfile`、`Dockerfile.web`、`docker-compose.yml`、`deploy/*`、`etc/*`、`install.sh`、`uninstall.sh`、`share/admin-assets/admin.js`、`README.md` 与健康检查断言。

## [0.6.1] - 2026-12-17

首个公开发布版本：一个可执行文件 + 一个 SQLite 文件的自托管博客引擎。读路径三级缓存、写路径预计算，单机即可承载高吞吐访问。

### Added

- **读路径三级缓存**：
  - Tier 0 磁盘静态页（默认开启）：发布、改设置或切主题后，将公开页面渲染为 `static/<路径>/index.html`，并以 brotli q=11 预压缩一份 `.html.br`；Nginx 的 `brotli_static` / `gzip_static` 直接直出，请求不进入应用进程。
  - Tier 1 进程内缓存：moka 按 `raw + br` 真实字节计权（默认 64MB），强 ETag（响应体 SHA-256 前 16 字节十六进制）配合 `If-None-Match` 返回 304；静态资源（16MB）与 ≤8MB 媒体文件（64MB）分别缓存，命中后共享内存字节切片返回。
  - Tier 2 反代直出与保护：Nginx 1.28 + ngx_brotli 动态模块，HTTP/2 + HTTP/3，`limit_req` 三限流区（搜索 30r/m、登录 10r/m、评论 12r/m），HSTS、CSP、nosniff 等安全响应头。
  - Nginx `location /` 三条守卫：带 `__Host-sid` Cookie 回源、带查询串回源、静态页存在则内部重写直出。
- **写路径预计算**：发布、编辑、改设置、切主题或启停插件时，一次完成 Markdown 解析 → 代码语法高亮（syntect）→ HTML 白名单清洗（ammonia）→ 摘要与内容哈希 → 写入 SQLite（正文、HTML、摘要与 FTS5 全文索引同事务）→ 落盘静态页。插件写路径钩子（`filter.title` / `filter.content` / `filter.excerpt`）在保存时执行一次并把结果入库；插件启停或设置变化后按当前启用链重放内容并重建静态页，无需逐篇重存。
- **内容与互动**：Markdown 写作、草稿 / 定时 / 公开 / 私密、置顶、标签与分类；RSS、Atom、sitemap、robots.txt；评论审核、回复、嵌套、反垃圾与通知；媒体上传、缩略图与 WebP 输出；FTS5 trigram 中文站内搜索。
- **后台 15 个模块**：仪表盘、文章、评论、媒体、分类标签、主题、插件、用户、设置、备份、导入导出、审计、个人设置、两步验证（TOTP + 恢复码）等；服务端渲染 HTML + 原生 CSS / JavaScript，无构建链、无前端框架。
- **默认主题「纸墨」**：纸墨风格双栏布局，深浅色自适应、移动端适配；关键 CSS 内联、其余样式异步加载；自托管 Fraunces 与 JetBrains Mono 字体（woff2 子集合计 28,948B），全站零外部请求。
- **插件**：内置原生插件 `read-count`、`comment-notify`、`code-copy`；第三方插件支持外部进程运行时（Python / Node.js / PHP / Shell / 任意可执行文件，JSON over stdin/stdout，默认 2000ms 超时、连续失败熔断）；WASM 插件接口（`wit/pagella-plugin.wit`）预留。
- **单二进制 CLI**：`install`、`migrate`、`serve`、`health`、`backup`（`VACUUM INTO` 一致性快照）、`user`、`theme`、`plugin`、`cache rebuild|flush`、`seed`。
- **一键部署**：
  - `deploy/get.sh` 在线安装脚本：`curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash`，不带参数即可运行；下载并校验发布包后会在终端逐项询问域名、证书邮箱、站点名、管理员账号密码与时区（回车取默认值），也可用 `--domain` / `--email` / `--yes` 等参数预填或无人值守。
  - `deploy/setup.sh` 8 步部署：预检 → 安装 Docker → 生成 `.env` → 拉取镜像 → 启动应用并等待健康检查 → 启动反代并申请证书 → 安全加固与定时任务（每日备份、证书续期）→ 输出访问地址与初始管理员密码；支持 `--profile nginx|simple`、`--http-only`、`--acme-staging`、`--mirror cn`、`--reconfigure`。
  - 手动 Docker Compose 与裸机 `install.sh` + systemd 两种备选方式；`sudo bash uninstall.sh` 卸载（默认保留数据）。
- **Docker 镜像**：`izyw/pagella:0.6.1`（多阶段构建，非 root 运行）与 `izyw/pagella-web:0.6.1`（Nginx 1.28.0 + 源码编译 ngx_brotli，固定版本与校验和）。

### Changed

- 项目、二进制、crate、环境变量前缀（`PAGELLA__*`、`PAGELLA_CONFIG`、`PAGELLA_SHARE_DIR`）、默认路径（`/etc/pagella`、`/var/lib/pagella`、`/opt/pagella/share`）、systemd 单元与镜像命名统一为 Pagella；Compose 卷名 `pagella_data` / `pagella_config`，Nginx `upstream pagella` 与 `pagella_*` 限流区。
- 许可证变更为 **GPL-3.0-only**（GNU GPL v3 官方全文见 `LICENSE`，`Cargo.toml` 与镜像 label 同步）。
- 出包脚本 `scripts/docker-build.sh` 在构建并断言两镜像后自动 `docker tag` + `docker push`；`scripts/pack.sh` 支持 `--no-docker`、`--no-push`、`--source`。
- 版本号 `0.6.1`；Compose 默认镜像标签、Dockerfile 构建参数、文档与测试断言同步更新。

### Security

- Argon2id 口令哈希与弱口令表校验；会话 Cookie 统一 `__Host-sid`（Secure + Path=/ + HttpOnly + SameSite=Lax）；后台 CSRF 校验；登录失败限速与锁定；2FA（TOTP + 恢复码）。
- 整站 CSP（带 nonce）、HSTS、`X-Content-Type-Options: nosniff`、Referrer-Policy、Permissions-Policy；用户 HTML 经白名单清洗后输出。
- 容器非 root、丢弃全部 capabilities、`no-new-privileges`、内存上限 512MB；上传文件类型与魔数校验、ZIP 解压路径穿越防护。
