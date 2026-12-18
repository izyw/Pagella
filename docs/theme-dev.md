# 主题开发与 WordPress / Typecho 主题移植指南

适用版本：Pagella 0.7.4（主题 API `api = 1`）。模板引擎为 minijinja（语法接近 Jinja2 / Twig），自动转义默认开启，输出 HTML 时加 `|safe`。

## 1. 目录结构与 `theme.toml`

主题放在安装根的 `usr/themes/<slug>/`（内置主题 `default` 与用户上传主题同处此目录；内置版由二进制在首次启动时释放，改过的文件升级时保留），最小结构：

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
type = "color"             # text / textarea / bool / select / number / color
label = "强调色"
default = "#bc2823"
description = "说明（可选）"
```

必需模板（11 个）：`layout.html`、`index.html`、`post.html`、`page.html`、`404.html`、`partials/{head,header,footer,pagination,comment_form,comment_list}.html`。

**子主题**：只写 `parent = "父主题 slug"`，可以只放差异模板（例如只改 `index.html` 与 `partials/header.html`），校验时沿「子主题目录 → 父主题目录」的目录链检查必需模板；父主题必须已安装、`api = 1`、不能再指定 `parent`（只允许一层）。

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

函数：`theme_url()`、`site_url(path)`、`settings(key)`、`has_setting(key)`。

## 3. 模板上下文

所有页面通用：

| 变量 | 说明 |
| --- | --- |
| `site` | `name`、`title`、`tagline`、`description`、`url`、`home_url`、`keywords`、`locale`、`language`、`charset`、`theme`、`initial`、`rss_items` |
| `page` | `kind`（`home/post/page/category/tag/search/archive/archives/404`）、`title`、`base_url`、`canonical`、`description`、`page_no`，以及条件布尔：`is_home`、`is_post`、`is_page`、`is_category`、`is_tag`、`is_search`、`is_archive`、`is_404` |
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
2. 复制 `examples/theme-mini/` 作为骨架（它已包含全部必需模板与可用的评论表单字段）。
3. 先把静态外壳（`layout.html` + `partials/head.html`）改好，CSS/JS 放 `assets/`，引用统一走 `theme_asset`。
4. 逐个替换内容区：列表 → `index.html`（循环 `posts`），文章/页面 → `post.html` / `page.html`；按上表把 WP/Typecho 字段名替换为别名（多数可直接保留原字段名）。
5. 条件判断改用 `page.is_*`；站点信息改用 `site.*`。
6. 校验与上传：
   - 本地校验：把主题目录放到数据目录的 `themes/<slug>/` 下（与后台安装位置一致），执行 `pagella theme check <slug>`，通过后 `pagella theme activate <slug>` 可在命令行启用。
   - 后台：外观 → 主题 → 上传 zip（根目录或唯一子目录内含 `theme.toml`）→ 启用。
   - 子主题：只放差异文件 + `parent = "父主题 slug"`，父主题需已安装。
7. 在线编辑：后台主题文件页只允许改 `html/j2/css/js/json/svg`，单文件上限 256KB，保存前自动备份到 `data/backups/theme/<slug>/`。

## 6. 参考

- 完整示例主题：`examples/theme-mini/`（演示别名、条件标签、`widgets`、`theme_version` 注入点）。
- 内置主题：`usr/themes/default/`（纸墨，展示样式与脚本接入方式）。
- 插件注入点与钩子见 `docs/plugin-dev.md`。
