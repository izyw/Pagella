# 主题开发与 WordPress / Typecho 主题移植指南

适用版本：Pagella 0.9.6（主题 API `api = 1`）。模板引擎为 minijinja（语法接近 Jinja2 / Twig），自动转义默认开启，输出 HTML 时加 `|safe`。

## 1. 目录结构与 `theme.toml`

主题放在安装根的 `resources/themes/<slug>/`（内置主题 `default` 与用户上传主题同处此目录；内置版由二进制在首次启动时释放，改过的文件升级时保留），最小结构：

```
my-theme/
├─ theme.toml
├─ layout.html
├─ index.html
├─ post.html
├─ page.html
├─ 404.html
└─ partials/
   ├─ head.html  header.html  footer.html  pagination.html
   ├─ comment_form.html  comment_list.html
```

`theme.toml` 字段：

```toml
slug = "my-theme"          # 必填，[a-z0-9-]
name = "我的主题"
version = "1.0.0"
api = 1                    # 必须为 1
author = "你"
description = "一句话说明"
parent = ""                # 子主题填父主题 slug（只允许一层继承）

[[settings]]
key = "accent"
type = "color"             # text / textarea / bool / select / number / color / url / image / order
label = "强调色"
default = "#bc2823"
description = "说明（可选）"
```

**`order` 类型（勾选 + 拖拽排序）**：设置 `type = "order"` 并列出 `options = [{ value = "a", label = "A" }, …]`，`default` 为逗号分隔的已选值（顺序即显示顺序）。后台渲染成可勾选的列表，按住「⋮⋮」拖动排序；保存的值形如 `"a,c"`，模板里用 `settings('key')|split(',')` 逐个判断即可。例如：

```jinja
{% for raw in (settings('nav_items') or 'home,search')|split(',') %}{% set id = raw|trim %}
  {% if id == 'home' %}<a href="/">首页</a>{% elif id == 'search' %}<a href="/search/">搜索</a>{% endif %}
{% endfor %}
```

必需模板（11 个）：`layout.html`、`index.html`、`post.html`、`page.html`、`404.html`、`partials/{head,header,footer,pagination,comment_form,comment_list}.html`。

**可选模板**：`tags.html`——主题提供它时，`/tags/` 渲染为标签云页（未提供则 `/tags/` 返回 404）。上下文：`page.kind = "tags"`、`page.title = "标签"`、`page.base_url = "/tags/"`；`tags[]` 每项含 `id`、`name`、`slug`、`count`（文章数）、`description`、`url`，按文章数降序（同数按名称升序）；`tag_total` 为有文章的标签数；`posts` / `archive_groups` / `metas` 均为空数组，`query` 为空串，`pagination` 为 `page=1, total_pages=1` 的占位对象。

**子主题**：只写 `parent = "父主题 slug"`，可以只放差异模板（例如只改 `index.html` 与 `partials/header.html`），校验时沿「子主题目录 → 父主题目录」的目录链检查必需模板；父主题必须已安装、`api = 1`、不能再指定 `parent`（只允许一层）。

- **资源继承**：子主题无需复制父主题的 CSS / JS / 字体 / 图标——模板里 `theme_asset` 输出的 `/assets/themes/<子主题 slug>/<文件>` 会先找子主题目录，找不到再沿父主题目录链查找；子主题目录放同名文件即覆盖（`?v=` 哈希也随之变为子主题文件的哈希）。
- `theme.toml` 的顶层 `slug` 必须与主题目录名完全一致，`theme check` / `theme activate` 会校验（不一致直接报错）；用下方脚手架创建会自动写好。
- **设置合并**：`[[settings]]` 沿目录链合并——先父主题、后子主题，同名 `key` 由子主题定义覆盖（留在父主题原位置），子主题新增项追加在后；后台「主题设置」页、模板里的 `settings('key')` / `has_setting('key')`、设置 API 都按合并结果工作。设置值按主题 slug 分命名空间存放（`theme.<slug>.<key>`），子主题继承的是父主题的声明与默认值，父主题下已保存的覆盖值不会自动带到子主题。

### 从脚手架开始（推荐）

```bash
pagella theme new my-skin        # 复制默认主题到 resources/themes/my-skin，并改写 theme.toml 的 slug / name / description
pagella theme check my-skin      # 校验必需模板、api、slug 与目录名一致、设置项类型等
pagella theme activate my-skin   # 激活；重启服务或执行 pagella cache rebuild 后生效
```

也可以不动默认主题，直接新建 `resources/themes/<slug>/theme.toml` 写 `parent = "paper2"`（或 `default`）搭子主题，只放想改的模板/样式/脚本。

## 2. 模板输出

- `{{ 标题|e }}` 或默认自动转义；`{{ post.html|safe }}` 输出已清洗的正文 HTML。
- 主题 CSS/JS 放 `assets/`，用 `{{ 'style.css'|theme_asset }}` 取 URL；站点级资源用 `{{ 'style.css'|asset }}`；路径拼接用 `{{ '/about/'|url }}` 或 `{{ site_url('/about/') }}`；主题根 URL 用 `{{ theme_url() }}`。
- 主题设置：`{{ settings('accent') }}`（无值时返回空/默认值）与 `{% if has_setting('show_toc') %}`；全部设置也可读 `theme_settings.accent`。

### 过滤器

| 过滤器 | 用法 | 作用 |
| --- | --- | --- |
| `date` | `{{ ts|date("%Y-%m-%d") }}` 或 `{{ ts|date("%Y-%m-%d %H:%M", timezone) }}` | Unix 时间戳按站点时区格式化 |
| `excerpt` | `{{ text|excerpt(120) }}` | 截取摘要长度 |
| `strip_html` | `{{ html|strip_html }}` | 去标签得纯文本 |
| `markdown` | `{{ text|markdown }}` | Markdown 渲染为 HTML（`\|safe` 输出） |
| `asset` | `{{ 'app.css'|asset }}` | 站点 `/assets/themes/<当前主题>/` 资源 URL |
| `theme_asset` | `{{ 'css/x.css'|theme_asset }}` | 当前主题 `assets/` 资源 URL（自动带版本参数防缓存） |
| `url` | `{{ '/tag/rust/'|url }}` | 拼站点 URL |
| `json` | `{{ data|json }}` | 序列化为 JSON |

函数：`theme_url()`、`site_url(path)`、`settings(key)`、`has_setting(key)`，以及 0.8.1 的受控数据函数 / 菜单 / 小工具 / 主题区域（见下）。

### 数据函数、菜单、小工具与主题区域（0.8.1）

模板内可直接调用下列只读数据函数（只返回已发布的公开内容；列表卡片不含正文大字段；结果随页面缓存 / 静态页缓存复用）：

| 函数 | 用法示例 | 返回 |
| --- | --- | --- |
| `query_posts(args)` | `query_posts({"type": "post", "limit": 5, "order": "views"})` | 内容数组；`args` 支持 `type` / `types: […]`、`category` / `tag` / `taxonomy`+`term`（按名称或 slug）、`meta_ids: […]`、`author`（slug 或 id）、`author_id`、`order`（`newest` / `oldest` / `views` / `sticky`）、`sticky_only`、`search`、`exclude: […]`、`limit`（1–50，默认 10）、`offset`（或 `page` + `per_page`）；每项含 `id/type/title/slug/url/excerpt/created_at/modified_at/author_id/comments_num/views/sticky/cover_url/fields` 等 |
| `get_post(id 或 slug)` | `get_post(42)`、`get_post("hello")` 或 `get_post({"slug": "my-book", "type": "book"})` | 单条内容对象或 `null`（含 `url`、`excerpt`、`fields` 等；不含正文 HTML） |
| `query_terms(type, args?)` | `query_terms("category", {"hide_empty": true, "order": "count"})` | 术语数组；`args` 支持 `hide_empty`、`parent`、`child_of`、`order: "count"`；每项 `id/name/slug/type/description/count/parent_id/url` |
| `get_terms(type, args?)` | 与 `query_terms` 等价的别名 | 同上 |
| `get_user(id 或 slug)` | `get_user("admin")`、`get_user({"id": 1})` | `{id, name, slug, screen_name, url, role, created_at}` 或 `null` |
| `menu(name)` | `menu('main')`、`menu('footer')`、`menu('sidebar')` | 菜单项数组 `[{label, title, url}]`；在后台「外观 → 菜单」编辑，未配置时 `main` 回退主题 `nav_links` 设置 |
| `theme_region(name, args?)` | `theme_region("after_post")`、`theme_region("banner", {"slot": "top"})` | 已启用插件经 `filter.theme_region` 注入的 HTML 字符串（用 `\|safe` 输出；无插件时为空串） |
| `widget_area(area)` | `widget_area("sidebar")` | 后台「外观 → 小工具」为 `sidebar / footer / home_top / home_bottom` 配置的小工具 HTML（用 `\|safe` 输出；未配置时为空串；插件扩展区域为 `widget_area:<area>`） |

```jinja
{# 首页侧栏：最近访问最多的 5 篇文章 #}
{% set hot = query_posts({"limit": 5, "order": "views"}) %}
<ol>{% for p in hot %}<li><a href="{{ p.url }}">{{ p.title }}</a></li>{% endfor %}</ol>

{# 插件注册的自定义类型（kind=book）最新条目及其自定义字段 #}
{% for b in query_posts({"type": "book", "limit": 3}) %}
  <p>{{ b.title }} · {{ b.fields.get("isbn", "") }}</p>
{% endfor %}

{# 主题区域 + 小工具区 #}
{{ theme_region("after_post")|safe }}
{% set ws = widget_area("sidebar") %}{% if ws %}<aside class="widgets-area">{{ ws|safe }}</aside>{% endif %}
```

内容页 `page` 变量另提供 `description`、`image`（封面 URL）、`lang`、`published_time`、`modified_time`、`author_name`、`content_type` 与 `json_ld`（schema.org JSON-LD 字符串：文章为 `BlogPosting`、插件注册的自定义类型为 `Article`、普通页面为 `WebPage`，默认主题用 `<script type="application/ld+json">` 输出）；列表卡片 `posts[]` 新增 `sticky` 布尔字段。

## 3. 模板上下文

所有页面通用：

| 变量 | 说明 |
| --- | --- |
| `site` | `name`、`title`、`tagline`、`description`、`url`、`home_url`、`keywords`、`locale`、`language`、`charset`、`theme`、`initial`、`rss_items` |
| `page` | `kind`（`home/post/page/category/tag/search/archive/archives/404`；插件注册的自定义内容类型单篇页按 `post` 处理，另有 `content_type` 给原始类型名）、`title`、`base_url`、`canonical`、`description`、`page_no`，以及条件布尔：`is_home`、`is_post`、`is_page`、`is_category`、`is_tag`、`is_search`、`is_archive`、`is_404` |
| `timezone` / `now_ts` / `current_year` | 站点时区名、当前 Unix 时间戳、当前年份 |
| `csp_nonce` / `csrf_token` | CSP nonce（内联 `<style nonce="{{ csp_nonce }}">`）、评论等表单 CSRF 令牌 |
| `theme_settings` / `settings()` | 主题设置 |
| `widgets` | `recent_posts[]`（`id/title/url/created_at/excerpt`）、`categories[]`、`tags[]`（`id/name/slug/type/description/url`） |
| `user` | `logged_in`、`id`、`name`、`screen_name`、`mail`、`role`、`is_admin` |
| `plugin_head` / `plugin_footer` | `filter.head` / `filter.footer` 钩子注入的 HTML（在 `partials/head.html` 末尾与页脚用 `{% if plugin_head %}{{ plugin_head|safe }}{% endif %}` 输出） |

列表页（`index.html`，含首页/分类/标签/归档/搜索）：

- `posts[]`：每项含 `id`、`ID`、`cid`、`title`、`post_title`、`slug`、`post_name`、`url`、`permalink`、`created_at`、`post_date`、`excerpt`、`post_excerpt`、`comments_num`、`comment_count`、`commentsNum`、`views`、`allow_comment`、`categories[]`、`tags[]`。
- `pagination`：`page`、`total_pages`、`total`、`base`、`prev_url`、`next_url`、`items[]`（`n/url/current`）。
- `archive_groups[]`（归档页/年/月）：`title`、`year`、`count`、`posts[]`。
- `metas[]`（分类页/标签页当前元数据）、`query`（搜索词）。

内容页（`post.html` / `page.html`）：

- `post`（别名 `page_content`）：`id/ID/cid`、`title/post_title`、`slug/post_name`、`url/permalink`、`created_at/post_date`、`modified_at`、`html`、`content`（同 `html`）、`excerpt/post_excerpt`、`comments_num/comment_count/commentsNum`、`views`、`allow_comment`、`has_password`、`author{name,initial,url}`、`metas[]`、`categories[]`、`tags[]`、`toc[]`、`fields`（自定义字段，名称到字符串值的对象；也作为顶层变量 `fields` 暴露）。
- 自定义字段在后台上是「名称 → 值」的键值对，每篇最多 30 个，名称不能含空白或控制字符（最多 64 字），值最多 10000 字。模板里纯字母名称写 `{{ post.fields.subtitle }}`；中文、带连字符或其它非标识符字符的名称用方括号：`{{ post.fields["副标题"] }}`、`{{ post.fields["x-y"] }}`。未设置的字段取到的是空值，可用 `{% if post.fields.subtitle %}` 判断。列表页的 `posts[]` 不包含 `fields`，需要时在内容页读取。
- `prev` / `next`：`{title, url}` 或空。
- `comments[]`：`id`、`parent`、`depth`、`author`、`initial`、`url`、`text`、`created_at`、`is_author`。
- `comment_open`、`comment_cid`（评论区表单需要）。

## 4. WordPress / Typecho 对照

模板上下文已内置下列别名，旧模板里的字段名大多可以不改直接用。

### 字段对照

| WordPress / Typecho 写法 | Pagella 写法 | 说明 |
| --- | --- | --- |
| `the_ID()` / `$post->cid` | `post.ID` / `post.cid` / `post.id` | 三个别名等价 |
| `the_title()` / `$this->title` | `post.post_title` / `post.title` | |
| `the_permalink()` / `$this->permalink` | `post.permalink` / `post.url` | 已是绝对或站点路径（由 `site.url` 决定） |
| `the_date()` / `$this->date` | `post.post_date` / `post.created_at` | 过滤：`{{ post.post_date\|date("%Y-%m-%d") }}` |
| `the_content()` / `$this->content` | `post.html\|safe` / `post.content\|safe` | 正文已渲染并清洗 |
| `the_excerpt()` | `post.post_excerpt` / `post.excerpt` | |
| `comments_number()` / `$this->commentsNum` | `post.comment_count` / `post.commentsNum` | |
| `get_the_category()` / `$this->categories` | `post.categories[]` | 每项 `{id,name,slug,type,description,url}` |
| `get_the_tags()` | `post.tags[]` | |
| `get_post_meta($post->ID, 'subtitle', true)`（WordPress） / `$this->fields->subtitle`（Typecho） | `post.fields.subtitle` / `post.fields["subtitle"]` | 自定义字段；名称含中文、连字符等非标识符字符时用方括号写法 |
| `bloginfo('name')` | `site.title` / `site.name` | |
| `bloginfo('description')` | `site.tagline` / `site.description` | |
| `home_url('/')` | `site.home_url` / `site_url('/')` | |
| `get_template_directory_uri()` | `theme_url()` | |
| `get_stylesheet_directory_uri()`（子主题） | `theme_url()` | 子主题生效时返回子主题目录 |
| `wp_head()` | `{% include "partials/head.html" %}` + `{{ plugin_head\|safe }}` | 插件 `filter.head` 注入点 |
| `wp_footer()` | `{{ plugin_footer\|safe }}` | 插件 `filter.footer` 注入点 |
| `if (have_posts()) : while (have_posts()) : the_post();` | `{% for post in posts %}` | 列表页 |
| `is_home()` / `is_front_page()` | `page.is_home` | |
| `is_single()` / `is_singular('post')` | `page.is_post` | |
| `is_page()` | `page.is_page` | |
| `is_category()` / `is_tag()` / `is_search()` / `is_archive()` / `is_404()` | `page.is_category` / `page.is_tag` / `page.is_search` / `page.is_archive` / `page.is_404` | 布尔值 |
| `$this->options->themeUrl(...)`（Typecho） | `{{ theme_url() }}/...` 或 `{{ '...'\|theme_asset }}` | |
| `$this->need('header.php')`（Typecho） | `{% include "partials/header.html" %}` | |
| `comments_template()` | `{% include "partials/comment_list.html" %}` 与 `{% include "partials/comment_form.html" %}` | 表单字段需用 Pagella 的 `csrf_token` / `comment_cid`，见示例主题 |

### 函数/标签差异处理

- PHP 的 `<?php if (have_posts()) ?>` 改为 `{% if posts %}`；循环用 `{% for post in posts %}…{% endfor %}`。
- `the_title()` 里的转义由自动转义承担：写 `{{ post.title }}`，不要手写 `htmlspecialchars`。
- `widget`（近期文章/分类/标签）用 `widgets.recent_posts` / `widgets.categories` / `widgets.tags`。
- 分页：`{% include "partials/pagination.html" %}`，读 `pagination.prev_url / next_url / items`。
- WordPress 的 `functions.php` 钩子体系在本系统里由**插件**承担：样式/脚本注入用 `filter.head`、`filter.footer`，正文改写用 `filter.content`；模板侧没有 PHP 执行环境。

## 5. 移植步骤（建议顺序）

1. 新建 `my-theme/`，写 `theme.toml`（`slug`、`api = 1`）。
2. 复制 `examples/theme-mini/` 作为骨架（独立最小主题：`parent = ""`、不依赖任何内置主题，含全部 11 个必需模板、可选 `tags.html` 与可用的评论表单字段）。不想基于任何现成骨架的话，照本文档的「必需模板 + 模板上下文」从零写这 11 个模板也可以——`theme check` 只要求它们齐备且可预编译，`parent` 不是必填项。
3. 先把静态外壳（`layout.html` + `partials/head.html`）改好，CSS/JS 放 `assets/`，引用统一走 `theme_asset`。
4. 逐个替换内容区：列表 → `index.html`（循环 `posts`），文章/页面 → `post.html` / `page.html`；按上表把 WP/Typecho 字段名替换为别名（多数可直接保留原字段名）。
5. 条件判断改用 `page.is_*`；站点信息改用 `site.*`。
6. 校验与上传：
   - 本地校验：把主题目录放到数据目录的 `themes/<slug>/` 下（与后台安装位置一致），执行 `pagella theme check <slug>`，通过后 `pagella theme activate <slug>` 可在命令行启用。
   - 后台：外观 → 主题 → 上传 zip（根目录或唯一子目录内含 `theme.toml`）→ 启用。
   - 子主题：只放差异文件 + `parent = "父主题 slug"`，父主题需已安装。
7. 在线编辑：后台主题文件页只允许改 `html/j2/css/js/json/svg`，单文件上限 256KB，保存前自动备份到 `data/backups/theme/<slug>/`。

## 6. 参考

- 完整示例主题：`examples/theme-mini/`（独立最小样板：约 13 个文件、无 `parent`；演示字段别名、条件标签、`widgets` 与可选 `tags.html`）。
- 内置主题：`resources/themes/default/`（纸墨，展示样式与脚本接入方式）。
- 插件注入点与钩子见 `docs/plugin-dev.md`。

## 7. 0.9 模板能力（短代码 / 钩子 / 函数 / 过滤器）

### 7.1 模板查找链
单篇内容按以下顺序选模板：`content.template`（自定义字段 `template`）→ `post-<类型>.html` → `post-<首分类 slug>.html` → `single_<类型>.html` → `post.html`；`page` 类型默认 `page.html`。

### 7.2 短代码
- 语法：`{{< name arg k="v" >}}…{{< /name >}}` 原样输出 HTML；`{{% name %}}…{{% /name %}}` 输出再按 Markdown 解析；`{{</* … */>}}` 转义为字面。
- 自定义：主题放 `shortcodes/<name>.html`，模板可用 `name / args / kwargs / inner / depth`（并继承 `site / page / post / fields` 上下文）；无同名模板时代码内置 `ref / relref / callout / details / figure / video / youtube / param`。
- 限制：每篇最多 200 个短代码、嵌套 4 层；围栏代码块与行内代码内不展开。

### 7.3 渲染钩子
主题提供 `markup/render-<kind>.html` 即替代默认产出，未命中走默认：
`image`（ctx：`kind/destination/src/alt/title/plain_text/is_block`）、`link`（`destination/href/text/plain_text/title`）、`heading`（`level/anchor/id/text/plain_text/html`）、`codeblock`（`lang/code/html`）、`blockquote`、`table`（`text/html`）。钩子输出仍经 HTML 清洗，请使用白名单内的标签/属性/类名（或 `mark`、`title`、`alt`、`id` 等属性）。

### 7.4 内部引用
正文链接目标写 `ref:<内容 id 或 slug>` 或 `relref:<slug>`，保存时解析为规范 URL 并记录到 `content_links`；找不到目标时输出 `<span class="missing-ref">` 并写入保存警告。

### 7.5 模板函数
- `t(key, args?)`：读取 `i18n/<lang>.toml`（键可用点号分组，如 `nav.home`），回退顺序 站点/内容语言 → `zh-CN` → `en`；支持 `{name}` 与 `{0}` 占位替换。
- `theme_data(name)`：读取主题 `data/<name>.json` 或 `.toml`。
- `related_posts(post)` 或 `related_posts({"id": 内容 id, "limit": 4})`：读取写路径算好的相关内容（`limit` 缺省 5，最大 20）。
- `image(post.cover, w=640, h=480, mode="fit|fill", anchor="center|top|bottom|left|right", fm="webp|jpg|jpeg|png", q=80, alt=, class=, sizes=, loading=)`：生成签名派生图 URL（首个位置参数为 `/media/...` 路径或 `{"id": 媒体 id}`；不传宽高时返回原图 URL）。`fm=webp` 为有损 WebP（按 `q`，默认 80）；`jpg` 按 `q`；`png` 无损。
- `partial_cached(name, key, args?)`：按 `name + key + args` 缓存 `partials/<name>.html` 局部模板（最多 512 条）；`store_set(key, value)` / `store_get(key, default?)` 为单次页面渲染内的键值暂存（渲染开始即清空，不跨请求）。
- 资源：`asset` / `theme_asset`（输出 `?v=<sha8>`）；`fingerprint`（输出 `{url, hash, integrity}` 对象）。带 `?v=` 的资源响应为 1 年 immutable，裸 URL 仍 1 小时回访。

### 7.6 新增过滤器
`sha256`、`base64`、`urlize`、`anchorize`、`time_format`、`truncate`、`title`、`uniq`、`merge`、`slice`、`group_by`、`where`。

### 7.7 页面上下文新增
`page.alternates`（自身与同 `translation_key` 译文的 `{lang,url}` 列表）、`page.lang`；内容顶层 `translations`、`attachments`、`related`、`toc`（h3 挂到最近 h2 的树）、`facets` / `active_filters`（搜索页）与 `highlight` / `anchor` / `section`（搜索命中卡片）。主题变更 `data/`、`i18n/`、模板或小工具后，服务端通过依赖表只重建受影响页面；`pagella serve --watch` 可自动监听 `usr/` 变化。
