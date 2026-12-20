# Pagella JSON API 开发指南

> 面向其他开发者：用应用令牌调用博客功能（自动发文、评论管理、用户管理、站点设置等），
> 或免登录只读公开内容做聚合、客户端、小程序等只读场景。
> 所有路径都以站点根为前缀，例如 `https://blog.example.com/api/v1/...`。

## 1. 两种接入方式

| 方式 | 路径 | 是否要令牌 | 能做什么 |
|---|---|---|---|
| 鉴权 API | `/api/v1/...` | 是：`Authorization: Bearer *** ` | 读写文章/评论/媒体/分类/设置/用户（按角色） |
| 公开只读 | `/api/v1/public/...` | 否 | 只读已发布内容、已通过评论、分类标签、站点公开信息 |

令牌在后台「个人资料 → API 令牌」创建（要输当前密码，可设有效天数，0 表示不过期），
或命令行：`pagella token create --user admin --name 我的脚本`。
令牌是 `pgl_` 开头加 64 位十六进制，**明文只在创建时显示一次**，数据库里只存哈希；
忘了或怀疑泄露，到后台点撤销、执行 `pagella token revoke <编号>`，或用自助接口 `DELETE /api/v1/tokens/{id}`。
每人最多 50 个令牌。权限跟账号角色一致：管理员/编辑可读写全部，作者只能读写自己的内容，
未激活账号与访客不能用鉴权接口。

限流：鉴权接口每令牌每分钟 300 次；公开接口每 IP 每分钟 300 次；超限返回 `429`（带 `Retry-After: 60`）。
请求体上限为配置里的 `max_body_mb` 再加 1MB。
出错统一返回 `{"error":{"code":"…","message":"…"}}`，常见码：`unauthorized`、`token_expired`、
`forbidden`、`not_found`、`method_not_allowed`、`invalid_json`、`missing_field`、`invalid_field`、
`conflict`、`payload_too_large`、`rate_limited`、`busy`、`internal_error`。

> 安全提示：令牌等同账号权限，泄露即等于账号被接管。请走 HTTPS、妥善保管，不要写进前端代码或公开仓库。

## 2. 鉴权 API 接口表

### 2.1 当前账号

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/me` | 当前账号 + 所用令牌摘要 + 版本 |

```bash
curl -H "Authorization: Bearer ***" https://blog.example.com/api/v1/me
```

### 2.2 文章 / 页面 / 自定义类型（写路径与后台保存共用同一套校验、过滤器、渲染与静态重建）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/posts?type=&status=&limit=&offset=` | 列表（`type` 只接受 post/page/已注册类型；作者只能看自己的） |
| POST | `/api/v1/posts` | 新建（`title` 必填；`status` 为 publish/draft/hidden/waiting/scheduled） |
| GET | `/api/v1/posts/{id}` | 单篇（返回 Markdown 正文，不含渲染后 HTML） |
| PATCH / PUT | `/api/v1/posts/{id}` | 修改（`fields` 传对象整体替换、传 `null` 清空、不传保持） |
| DELETE | `/api/v1/posts/{id}` | 删除（管理员/编辑可删任意，作者只能删自己的） |
| GET | `/api/v1/posts/{id}/revisions` | 修订历史 |
| POST | `/api/v1/posts/{id}/revisions/{rid}/restore` | 回滚到指定修订 |

新建/修改正文的常用字段：`title`、`text`（Markdown）、`slug`、`status`、`type`（默认 post）、
`categories` / `tags`（字符串数组，也可传逗号分隔字符串）、`fields`（自定义字段对象）、
`allow_comment`、`sticky`、`sort_order`、`template`、`url_path`、`cover_media_id`、
`password`（设访问密码）、`created_at`（补历史时间，正数）、`lang`、`translation_key`、`aliases`。

```bash
# 自动发布（管理员令牌）
curl -X POST -H "Authorization: Bearer ***" -H "Content-Type: application/json" \
  -d '{"title":"新文章","text":"# 你好\n\n正文","status":"publish","tags":["新闻"]}' \
  https://blog.example.com/api/v1/posts
```

### 2.3 评论管理

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/comments?status=&post_id=&q=&limit=&offset=` | 列表（仅管理员/编辑；`status` 为 approved/waiting/spam） |
| POST | `/api/v1/comments` | 提交评论（可写角色；触发通知） |
| GET | `/api/v1/comments/{id}` | 单条（仅管理员/编辑） |
| PATCH / PUT | `/api/v1/comments/{id}` | 改状态与正文（仅管理员/编辑） |
| DELETE | `/api/v1/comments/{id}` | 删除（仅管理员/编辑） |

### 2.4 媒体库

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/media?limit=&offset=` | 列表 |
| POST | `/api/v1/media` | 上传：`multipart` 字段 `file`，或 JSON `{"data":"<base64>"}` |
| GET | `/api/v1/media/{id}` | 单条 |
| PATCH / PUT | `/api/v1/media/{id}` | 改 `title / alt / caption` |
| DELETE | `/api/v1/media/{id}` | 删除 |

### 2.5 分类 / 标签 / 自定义分类法

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/metas?type=&limit=&offset=` | 列表（`type` 默认 category，支持 parent 层级） |
| POST | `/api/v1/metas` | 新建 |
| GET | `/api/v1/metas/{id}` | 单条 |
| PATCH / PUT | `/api/v1/metas/{id}` | 修改（可带 `parent_id`） |
| DELETE | `/api/v1/metas/{id}` | 删除 |

### 2.6 注册表与插件扩展

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/types` | 已注册内容类型、分类法与定时任务清单 |
| ANY | `/api/v1/ext/{plugin_id}/{path...}` | 转发到插件的 `api.route` 钩子（插件需声明 `api` 能力） |

### 2.7 站点设置（仅管理员）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/options` | 读取站点选项（敏感键自动隐藏） |
| PUT / PATCH / POST | `/api/v1/options` | 修改白名单选项：`site_name`、`site_url`、`site_description`、`site_keywords`、`site_timezone`、`locale`、`permalink_pattern`、`posts_per_page`、`comments_per_page`、`comment_need_review`、`comment_interval_sec`、`comment_link_limit`、`search_min_len`、`rss_items`、`sitemap_enabled`、`maintenance_mode` |

值可传字符串/数字/布尔，服务端会归一化并校验范围。`maintenance_mode` 开关会自动切换维护页并重建静态页。
不在白名单里的键会返回 `400 invalid_field`（避免通过 API 改到密钥类敏感配置）。

### 2.8 用户管理（仅管理员，完整 CRUD）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/users` | 用户列表（不回密码哈希/TOTP 密钥） |
| POST | `/api/v1/users` | 新建用户（`name`、`mail`、`password` 必填；`role` 默认 author） |
| GET | `/api/v1/users/{id}` | 单个用户 |
| PATCH / PUT | `/api/v1/users/{id}` | 改显示名/邮箱/网址/时区/角色/启用状态；带 `password` 即顺带重置 |
| POST | `/api/v1/users/{id}/password` | 只重置密码 `{"password":"…"}` |
| DELETE | `/api/v1/users/{id}` | 删除用户 |

校验与后台页面完全一致：登录名 2–32 位字母数字（可含 `_ -`）；邮箱须含 `@` 且不重复；
初始/新密码至少 10 位且不能是弱口令；`role` 只能是 `admin/editor/author/visitor`；
`timezone` 须为合法 IANA 名称（如 `Asia/Shanghai`）。
守卫：不能修改自己的角色或停用自己、不能删除自己、至少保留一名启用的管理员。
改密、停用、删除会踢下线该用户全部会话并撤销其全部令牌（自己改密时保留当前正在用的这一枚）。

```bash
# 新建编辑并重置其密码（管理员令牌）
curl -X POST -H "Authorization: Bearer ***" -H "Content-Type: application/json" \
  -d '{"name":"editor1","mail":"ed1@example.com","password":"Editor-Pass-2026","role":"editor"}' \
  https://blog.example.com/api/v1/users
curl -X POST -H "Authorization: Bearer ***" -H "Content-Type: application/json" \
  -d '{"password":"Editor-NewPass-2026"}' \
  https://blog.example.com/api/v1/users/2/password
```

### 2.9 令牌自助管理（需当前令牌）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/tokens` | 列出自己的令牌（`current:true` 为当前正在用的这一枚） |
| POST | `/api/v1/tokens` | 新建自己的令牌：`{"name":"…","password":"当前账号密码","days":0}`，明文只返回一次 |
| DELETE | `/api/v1/tokens/{id}` | 撤销自己的令牌（可撤销当前这一枚，撤销后立即 401） |

新建令牌必须带当前账号密码复验（与后台一致）；每人最多 50 个；`days` 为 0 表示永不过期，最多 36500 天。

```bash
# 用现有令牌再签一枚（脚本轮换、分离权限时用）
curl -X POST -H "Authorization: Bearer ***" -H "Content-Type: application/json" \
  -d '{"name":"发布脚本","password":"你的当前密码","days":30}' \
  https://blog.example.com/api/v1/tokens
```

## 3. 公开只读接口（免登录）

只暴露已发布且未设访问密码的内容；草稿、隐藏、定时未到、密码保护内容一律返回 404（不泄露其存在性）。
评论只回已通过的，且不回邮箱/IP/UA。列表分页参数同上一节（`limit` 默认 20、上限 100，`offset` 默认 0）。
请自行做缓存，不要高频轮询。

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/public/site` | 站点公开信息（名称、地址、简介、语言、主题、时区、永久链接、版本） |
| GET | `/api/v1/public/posts?type=&limit=&offset=` | 已发布列表（`type` 默认 post；含渲染后 `html`、Markdown `text`、分类/标签名、封面 id） |
| GET | `/api/v1/public/posts/{id}` | 单篇已发布详情（含 `html`） |
| GET | `/api/v1/public/posts/{id}/comments?limit=&offset=` | 该文章已通过评论（仅 id/作者/主页/正文/时间） |
| GET | `/api/v1/public/metas?type=` | 分类/标签列表（`type` 默认 category） |
| GET | `/api/v1/public/metas/{id}` | 单个分类/标签 |

```bash
# 做博客聚合/客户端时免登录拉文章（已发布才有数据）
curl https://blog.example.com/api/v1/public/posts?limit=20
curl https://blog.example.com/api/v1/public/posts/42
curl "https://blog.example.com/api/v1/public/posts/42/comments?limit=50"
```

## 4. 最小可运行示例（Python，只用标准库）

```python
import json, urllib.request

BASE = "https://blog.example.com"
TOKEN = "pgl_…"  # 后台创建，明文只给过你一次

def call(method, path, body=None, token=TOKEN):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=20) as resp:
        return resp.status, json.loads(resp.read().decode())

# 自动发布
status, created = call("POST", "/api/v1/posts",
                       {"title": "自动发布示例", "text": "正文", "status": "publish", "tags": ["自动化"]})
print(status, created["item"]["id"])

# 用户管理（管理员令牌）
status, user = call("POST", "/api/v1/users",
                    {"name": "writer1", "mail": "writer1@example.com",
                     "password": "Writer-Pass-2026", "role": "author"})
print(status, user["item"]["id"])

# 免登录只读（聚合客户端）
status, feed = call("GET", "/api/v1/public/posts?limit=20", token=None)
print(status, feed["total"], [p["title"] for p in feed["items"]])
```

## 5. 常见问题

- **401 未登录/令牌无效**：检查请求头是否为 `Authorization: Bearer *** `（注意空格与大小写不敏感的 Bearer 前缀），令牌是否刚被撤销/过期。
- **403 无权限**：当前角色不够（例如用作者令牌列用户），或建令牌时密码复验不对；换管理员/编辑令牌。
- **404**：公开接口读草稿/密码保护文章、鉴权接口读他人文章（作者视角）、查不存在的 id。
- **409 冲突**：新建用户登录名或邮箱已被占用。
- **429 限流**：每令牌/IP 每分钟 300 次；批量导入请降速或分摊到多枚令牌（注意 300 次是按令牌计）。
- **正文返回的是 Markdown 还是 HTML？** 鉴权文章接口返回 Markdown（`text`）并由你自行渲染；
  公开只读接口同时返回 Markdown 与已渲染的 `html`，方便免登录客户端直接展示。

## 6. 登录安全（第二步验证）

后台登录分两步：先密码，全部账号再按以下优先级追加第二步：

1. **TOTP（优先）**：用户在「个人资料 → 两步验证」启用后，密码通过即跳 `/admin/2fa`，
   输入身份验证器 APP 的 6 位动态码或一次性恢复码。密钥加密存储、步号防重放、限速锁定均已实现。
2. **邮箱验证码（可配）**：站点级开关 `config.security.login_email_code = true` 时，
   未启用 TOTP 的账号在密码通过后会向账号邮箱发送 6 位验证码（10 分钟有效），
   跳 `/admin/email-code` 输入后才签发会话。规则：
   - 默认关闭，升级不改变现有登录行为；
   - 开启后要求用户邮箱非空且 SMTP 已配置；任一不满足或邮件发送失败时**失败关闭**
     （回登录页提示，不降级为仅密码、不在网页上显示验证码）；
   - 服务端只存验证码的 HMAC 哈希（进程内存），不存明文；票据 cookie 与 TOTP 分离、不可互用；
   - 错 5 次烧毁本码，成功后一次性作废；重发冷却 60 秒；验证限频 10 次/15 分钟；
   - 审计只记录签发/成功/失败，不记录验证码原文。

**YubiKey / WebAuthn**：已评估但未纳入当前版本。落地前置条件：新增 WebAuthn 依赖
（注册/断言挑战、凭据表、RP ID 与 Origin 校验、签名计数器、恢复流程）
并用实体 YubiKey 在 USB/NFC 与主流浏览器上真机验证注册、登录、删除与恢复全流程后单独发版，
避免未验证即上线导致管理员被锁。
