//! 后台内容类模块：文章/页面、分类标签、评论、媒体、用户、主题、插件、设置、工具。

use super::*;

use pagella_core::util::slugify_ascii;
use pagella_render::{excerpt_from_html, html_hash, render_markdown, sanitize};

/// 内容类型的权限分区：post 归 posts，page 归 pages，自定义类型归 posts。
pub(crate) fn kind_section(kind: &str) -> &'static str {
    if kind == "page" {
        "pages"
    } else {
        "posts"
    }
}

/// 内容类型的后台基路径：post→/admin/posts，page→/admin/pages，自定义类型→/admin/contents/<kind>。
fn kind_base(kind: &str) -> String {
    match kind {
        "post" => "/admin/posts".to_string(),
        "page" => "/admin/pages".to_string(),
        other => format!("/admin/contents/{other}"),
    }
}

/// 内容类型的中文标签（内置文章/页面或插件注册类型的 label）。
fn kind_label(kind: &str) -> String {
    match kind {
        "post" => "文章".to_string(),
        "page" => "页面".to_string(),
        other => crate::site_ext::type_def(other)
            .map(|t| t.label_or_name())
            .unwrap_or_else(|| other.to_string()),
    }
}

/// 注册类型字段 → 后台表单控件（`tf_<key>`；布尔为复选框，其余按类型选控件）。
fn type_field_html(f: &pagella_plugin::registry::FieldDef, val: &str) -> String {
    let ctrl = format!("tf_{}", f.key);
    let name = esc(&ctrl);
    let req = if f.required { " required" } else { "" };
    let mark = if f.required { " *" } else { "" };
    let hint = if f.description.trim().is_empty() {
        String::new()
    } else {
        format!("<span class=\"muted small\">{}</span>", esc(&f.description))
    };
    if f.field_type == "bool" {
        let checked = if matches!(val.trim(), "1" | "true" | "yes" | "on") { " checked" } else { "" };
        return format!(
            "<label class=\"row\"><input type=\"checkbox\" name=\"{name}\" value=\"1\"{checked}> {label}{mark}</label>{hint}",
            label = esc(&f.label_or_key()),
        );
    }
    let label = esc(&f.label_or_key());
    if f.field_type == "textarea" {
        return format!(
            "<label>{label}{mark}<textarea name=\"{name}\" rows=\"3\"{req}>{val}</textarea></label>{hint}",
            val = esc(val)
        );
    }
    if f.field_type == "select" {
        let opts: String = f
            .options
            .iter()
            .map(|o| format!("<option value=\"{o}\"{}>{o}</option>", sel(o == val.trim()), o = esc(o)))
            .collect();
        return format!("<label>{label}{mark}<select name=\"{name}\">{opts}</select></label>{hint}");
    }
    let input_type = match f.field_type.as_str() {
        "number" => "number",
        "date" => "date",
        "url" => "url",
        _ => "text",
    };
    let step = if input_type == "number" { " step=\"any\"" } else { "" };
    format!(
        "<label>{label}{mark}<input type=\"{input_type}\" name=\"{name}\" value=\"{val}\"{step}{req}></label>{hint}",
        val = esc(val)
    )
}

// ---------------------------------------------------------------------------
// 文章 / 页面
// ---------------------------------------------------------------------------

async fn render_editor_list(a: &Actx, kind: &str) -> Response {
    let section = kind_section(kind);
    if !a.can(section) {
        return a.forbidden("当前角色无权管理内容");
    }
    let status = a.query.get("status").cloned().filter(|s| !s.is_empty());
    let q = a.query.get("q").cloned().filter(|s| !s.is_empty());
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let limit = 20i64;
    let (rows, total) = repo::admin_list_contents(&a.st.db, kind, status.as_deref(), q.as_deref(), limit, (page - 1) * limit)
        .await
        .unwrap_or_default();
    let counts = repo::content_status_counts(&a.st.db, kind).await.unwrap_or_default();
    let all_count: i64 = counts.values().sum();
    let site = a.st.site_opts();
    let tz = a.tz();
    let base = kind_base(kind);
    let row_ids: Vec<i64> = rows.iter().map(|c| c.id).collect();
    let row_cats = repo::first_category_slugs(&a.st.db, &row_ids).await.unwrap_or_default();
    let mut trs = String::new();
    for c in &rows {
        let url = render_public::permalink(c, &site, row_cats.get(&c.id).map(String::as_str).unwrap_or(""));
        let view = if c.status == "publish" {
            format!("<a class=\"btn btn--ghost btn--sm\" href=\"{}\" target=\"_blank\" rel=\"noopener\">查看</a>", esc(&url))
        } else {
            String::new()
        };
        trs.push_str(&format!(
            "<tr><td><a class=\"ttl\" href=\"{base}/{id}\">{title}</a><span class=\"sub\">{url}</span></td><td><span class=\"badge badge--{badge}\">{label}</span></td><td class=\"num\">{cm}</td><td class=\"col-date\">{cat}</td><td class=\"col-date\">{mod}</td><td class=\"col-ops\"><span class=\"ops\">{view}<a class=\"btn btn--ghost btn--sm\" href=\"{base}/{id}\">编辑</a><button class=\"btn btn--ghost btn--sm del\" type=\"submit\" form=\"del-{id}\" data-confirm=\"确认删除《{title}》？\">删除</button></span></td></tr>",
            base = base,
            id = c.id,
            title = esc(&c.title),
            url = esc(&url),
            badge = badge_cls(&c.status),
            label = esc(status_label(&c.status)),
            cm = c.comments_num,
            cat = esc(&fmt_dt(c.created_at, &tz, "%Y-%m-%d %H:%M")),
            mod = esc(&fmt_dt(c.modified_at, &tz, "%m-%d %H:%M")),
            view = view,
        ));
    }
    if trs.is_empty() {
        trs.push_str("<tr><td colspan=\"6\" class=\"muted\">暂无内容</td></tr>");
    }
    // 外部删除表单
    let mut del_forms = String::new();
    for c in &rows {
        del_forms.push_str(&format!(
            "<form id=\"del-{id}\" method=\"post\" action=\"{base}/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = c.id,
            base = base,
            csrf = a.form_hidden()
        ));
    }
    let total_pages = ((total + limit - 1) / limit).max(1);
    let extra: Vec<(&str, &str)> = vec![
        ("status", status.as_deref().unwrap_or("")),
        ("q", q.as_deref().unwrap_or("")),
    ];
    let pager = pager_html(&base, page, total_pages, extra);
    let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
    let tab = |label: &str, st: &str, n: i64| -> String {
        let mut href = if st.is_empty() {
            base.to_string()
        } else {
            format!("{base}?status={st}")
        };
        if let Some(qv) = q.as_deref() {
            href.push_str(if st.is_empty() { "?" } else { "&" });
            href.push_str(&format!("q={}", enc(qv)));
        }
        let cur = if status.as_deref().unwrap_or("") == st {
            " aria-current=\"true\""
        } else {
            ""
        };
        format!(
            "<a href=\"{}\"{cur}>{}<span class=\"n\">{}</span></a>",
            esc(&href),
            esc(label),
            n
        )
    };
    let tabs = format!(
        "{}{}{}{}{}{}",
        tab("全部", "", all_count),
        tab("已发布", "publish", *counts.get("publish").unwrap_or(&0)),
        tab("草稿", "draft", *counts.get("draft").unwrap_or(&0)),
        tab("隐藏", "hidden", *counts.get("hidden").unwrap_or(&0)),
        tab("待审", "waiting", *counts.get("waiting").unwrap_or(&0)),
        tab("定时", "scheduled", *counts.get("scheduled").unwrap_or(&0)),
    );
    let hidden_status = match status.as_deref() {
        Some(s) if !s.is_empty() => format!("<input type=\"hidden\" name=\"status\" value=\"{}\">", esc(s)),
        _ => String::new(),
    };
    let search = format!(
        "<form method=\"get\" action=\"{base}\" class=\"inline-form\" role=\"search\">{hidden_status}<input class=\"q\" type=\"search\" name=\"q\" value=\"{q}\" placeholder=\"搜索标题或正文…\" aria-label=\"搜索标题或正文\"><button class=\"btn btn--sm\" type=\"submit\">搜索</button></form>",
        base = base,
        hidden_status = hidden_status,
        q = esc(q.as_deref().unwrap_or("")),
    );
    let title = kind_label(kind);
    let body = format!(
        "<div class=\"toolbar\"><div class=\"tabs\" role=\"tablist\" aria-label=\"按状态筛选\">{tabs}</div>{search}</div><div class=\"table-wrap\"><table class=\"table\"><caption class=\"sr\">{title}列表，共 {total} 条，当前第 {page} 页</caption><thead><tr><th scope=\"col\">标题</th><th scope=\"col\">状态</th><th scope=\"col\" class=\"num\">评论</th><th scope=\"col\">发布时间</th><th scope=\"col\">修改</th><th scope=\"col\" class=\"col-ops\">操作</th></tr></thead><tbody>{trs}</tbody></table></div>{pager}{del_forms}",
        tabs = tabs,
        search = search,
        title = esc(&title),
        total = total,
        page = page,
        trs = trs,
        pager = pager,
        del_forms = del_forms,
    );
    a.admin_page(&title, section, &body)
}

pub(super) async fn posts_list(a: &Actx, kind: &str) -> Response {
    render_editor_list(a, kind).await
}

fn status_label(s: &str) -> &'static str {
    match s {
        "publish" => "已发布",
        "draft" => "草稿",
        "hidden" => "隐藏",
        "waiting" => "待审",
        "scheduled" => "定时",
        "spam" => "垃圾",
        "trash" => "回收站",
        "approved" => "已通过",
        _ => "未知",
    }
}

/// 状态 → 纸墨 v2 徽标修饰类（`badge--pub` 等，见 admin.css）。
fn badge_cls(s: &str) -> &'static str {
    match s {
        "publish" | "approved" => "pub",
        "draft" => "draft",
        "hidden" => "hidden",
        "waiting" | "pending" | "scheduled" => "pending",
        "spam" => "spam",
        "trash" => "trash",
        "private" => "private",
        _ => "draft",
    }
}

fn sel(cond: bool) -> &'static str {
    if cond {
        " selected"
    } else {
        ""
    }
}

fn status_options(kind: &str, current: &str) -> String {
    let list: &[&str] = if kind == "page" {
        &["publish", "draft", "hidden"]
    } else {
        &["publish", "draft", "hidden", "waiting", "scheduled"]
    };
    list.iter()
        .map(|s| {
            format!(
                "<option value=\"{s}\"{}>{}</option>",
                if *s == current { " selected" } else { "" },
                status_label(s)
            )
        })
        .collect()
}

pub(super) async fn post_edit(a: &Actx, kind: &str, id: i64) -> Response {
    let section = kind_section(kind);
    if !a.can(section) {
        return a.forbidden("当前角色无权编辑内容");
    }
    let site = a.st.site_opts();
    let tz = a.tz();
    let existing = if id > 0 {
        match repo::content_by_id(&a.st.db, id).await.ok().flatten() {
            Some(c) if c.r#type == kind => Some(c),
            _ => return not_found(a),
        }
    } else {
        None
    };
    if let Some(c) = &existing {
        if a.role() == "author" && c.author_id != a.uid() {
            return a.forbidden("作者只能编辑自己的文章");
        }
    }
    let rels_existing = match &existing {
        Some(c) => repo::rels_for_content(&a.st.db, c.id).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let cat_slug_existing = render_public::first_category_slug(&rels_existing).to_string();
    let (title, slug, status, text, allow_comment, password, template, sort_order, cover, created, cats, tags, url_path) = match &existing {
        Some(c) => {
            let cats: Vec<String> = rels_existing.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
            let tags: Vec<String> = rels_existing.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
            (
                if c.title_raw.is_empty() { c.title.clone() } else { c.title_raw.clone() },
                c.slug.clone(),
                c.status.clone(),
                c.text.clone(),
                c.allow_comment != 0,
                c.password.clone(),
                c.template.clone(),
                c.sort_order,
                c.cover_media_id.map(|v| v.to_string()).unwrap_or_default(),
                c.created_at,
                cats.join(", "),
                tags.join(", "),
                c.url_path.clone(),
            )
        }
        None => (
            String::new(),
            String::new(),
            "draft".to_string(),
            String::new(),
            true,
            String::new(),
            String::new(),
            0i64,
            String::new(),
            now(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    let sticky = existing.as_ref().map(|c| c.sticky != 0).unwrap_or(false);
    let permalink_rule = site.get_or("permalink_pattern", "/{slug}/");
    let effective_url = match &existing {
        Some(c) => render_public::permalink(c, &site, &cat_slug_existing),
        None => "保存后按站点规则生成".to_string(),
    };
    let created_str = fmt_dt(created, &tz, "%Y-%m-%dT%H:%M");
    let id_val = existing.as_ref().map(|c| c.id).unwrap_or(0);
    let draft_key = if id_val > 0 { format!("pagella.blog.draft.{id_val}") } else { "pagella.blog.draft.new".to_string() };
    let md_toolbar = [
        ("bold", "B", "加粗", "**", "**"),
        ("italic", "I", "斜体", "*", "*"),
        ("h2", "H2", "二级标题", "\n## ", "\n"),
        ("h3", "H3", "三级标题", "\n### ", "\n"),
        ("link", "链接", "链接", "[", "](https://)"),
        ("quote", "引用", "引用", "\n> ", "\n"),
        ("code", "代码块", "代码块", "\n```\n", "\n```\n"),
        ("ul", "列表", "无序列表", "\n- ", "\n"),
        ("ol", "编号", "有序列表", "\n1. ", "\n"),
        ("hr", "分割线", "分割线", "\n---\n", "\n"),
        ("image", "图片", "上传图片并插入", "", ""),
        ("preview", "预览", "刷新预览", "", ""),
    ]
    .iter()
    .map(|(act, label, tip, before, after)| {
        format!(
            "<button type=\"button\" class=\"tool-btn\" data-md=\"{act}\" data-before=\"{b}\" data-after=\"{af}\" title=\"{tip}\">{label}</button>",
            act = act,
            b = esc(before),
            af = esc(after),
            tip = esc(tip),
            label = esc(label)
        )
    })
    .collect::<String>();
    let view_link = match &existing {
        Some(c) if c.status == "publish" => {
            let url = render_public::permalink(c, &site, &cat_slug_existing);
            format!("<a class=\"btn btn--ghost btn--sm\" href=\"{}\" target=\"_blank\" rel=\"noopener\">查看</a>", esc(&url))
        }
        _ => String::new(),
    };
    let delete_btn = if id_val > 0 {
        "<button class=\"btn btn--danger btn--sm\" type=\"submit\" form=\"del-form\" data-confirm=\"确认删除这篇内容？\">删除</button>".to_string()
    } else {
        String::new()
    };
    let del_form = if id_val > 0 {
        format!(
            "<form id=\"del-form\" method=\"post\" action=\"{base}/{id}/delete\" class=\"hidden\">{csrf}</form>",
            base = kind_base(kind),
            id = id_val,
            csrf = a.form_hidden()
        )
    } else {
        String::new()
    };
    // 自定义字段行：已保存的字段各占一行（fkey_N / fval_N），没有字段时给一行空白；admin.js 的「添加字段」按钮追加新行。
    let mut field_src: Vec<(String, String)> = match &existing {
        Some(c) => repo::fields_for_content(&a.st.db, c.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect(),
        None => Vec::new(),
    };
    if field_src.is_empty() {
        field_src.push((String::new(), String::new()));
    }
    let mut existing_field_map: std::collections::HashMap<String, String> = field_src.iter().cloned().collect();
    let type_def = crate::site_ext::type_def(kind);
    if let Some(def) = &type_def {
        field_src.retain(|(n, _)| !def.fields.iter().any(|f| f.key == n.trim()));
        if field_src.is_empty() {
            field_src.push((String::new(), String::new()));
        }
    }
    let type_fields = match &type_def {
        Some(def) if !def.fields.is_empty() => {
            let mut html = String::from("<details class=\"rail-sec\" open><summary>类型字段</summary><div class=\"rail-body\">");
            for f in &def.fields {
                let cur = existing_field_map
                    .remove(&f.key)
                    .unwrap_or_else(|| f.default.clone());
                html.push_str(&type_field_html(f, &cur));
            }
            html.push_str("</div></details>");
            html
        }
        _ => String::new(),
    };
    let field_rows: String = field_src
        .iter()
        .enumerate()
        .map(|(i, (name, value))| {
            format!(
                "<div class=\"field-row\"><input name=\"fkey_{i}\" value=\"{}\" placeholder=\"名称\" maxlength=\"64\" aria-label=\"字段名\"><input name=\"fval_{i}\" value=\"{}\" placeholder=\"值\" aria-label=\"字段值\"><button type=\"button\" class=\"btn ghost btn--sm\" data-del-field title=\"删除此字段\" aria-label=\"删除此字段\">×</button></div>",
                esc(name),
                esc(value)
            )
        })
        .collect();
    let rev_count = match &existing {
        Some(c) => repo::revisions_count(&a.st.db, c.id).await.unwrap_or(0),
        None => 0,
    };
    let rev_link = if id_val > 0 {
        format!(
            "<a class=\"btn btn--ghost btn--sm\" href=\"{base}/{id}/revisions\">历史版本（{rev_count}）</a>",
            base = kind_base(kind),
            id = id_val,
        )
    } else {
        String::new()
    };
    let klabel = kind_label(kind);
    let heading = if id_val > 0 {
        format!("编辑{klabel}：{}", title)
    } else {
        format!("新建{klabel}")
    };
    // 插件编辑页表单区：filter.admin_post_form，输出过 ammonia 清洗、≤32KB。
    let mut form_panels = String::new();
    if a.st.plugins.has_hook("filter.admin_post_form") {
        let flds: Vec<serde_json::Value> = field_src
            .iter()
            .filter(|(n, _)| !n.trim().is_empty())
            .map(|(n, v)| json!({"name": n, "value": v}))
            .collect();
        let in_json = json!({"kind": kind, "content_id": id_val, "status": &status, "fields": flds}).to_string();
        let out = a.st.plugins.run_filter("filter.admin_post_form", &a.st.db, &in_json).await;
        if out != in_json {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
                if let Some(html) = v.get("html").and_then(|x| x.as_str()) {
                    if !html.trim().is_empty() && html.len() <= 32768 {
                        let clean = pagella_render::sanitize(html);
                        if !clean.trim().is_empty() {
                            form_panels = format!(
                                "<details class=\"rail-sec card\"><summary>扩展</summary><div class=\"rail-body\">{clean}</div></details>"
                            );
                        }
                    }
                }
            }
        }
    }
    // B3/A4：语言 / 翻译关联键 / 旧链接
    let lang_val = existing.as_ref().map(|c| c.lang.clone()).unwrap_or_default();
    let tkey_val = existing.as_ref().map(|c| c.translation_key.clone()).unwrap_or_default();
    let aliases_val = if id_val > 0 {
        repo::redirects_for_content(&a.st.db, id_val).await.unwrap_or_default().join("\n")
    } else {
        String::new()
    };
    let body = format!(
        concat!(
            "<form id=\"edit-form\" method=\"post\" action=\"/admin/posts/save\" class=\"editor-form\" data-draft-key=\"{dkey}\">",
            "{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><input type=\"hidden\" name=\"type\" value=\"{kind}\">",
            "<div class=\"edit-bar\">",
            "<div class=\"edit-state\"><span class=\"eid\">#{id}</span><span class=\"badge badge--{status_cls}\">{status_label}</span></div>",
            "<div class=\"edit-spacer\"></div>",
            "<button class=\"btn btn--primary btn--sm\" type=\"submit\">保存</button>",
            "{view}{rev_link}{delete_btn}<a class=\"btn btn--ghost btn--sm\" href=\"{base}\">返回列表</a>",
            "</div>",
            "<div class=\"edit-grid\">",
            "<div class=\"edit-main\">",
            "<div class=\"title-wrap\"><label class=\"sr\" for=\"post-title\">标题</label><input id=\"post-title\" class=\"title-input\" name=\"title\" value=\"{title}\" placeholder=\"标题\" required maxlength=\"200\"></div>",
            "<div class=\"writer\"><div class=\"md-bar\" role=\"toolbar\" aria-label=\"格式\">{toolbar}</div>",
            "<textarea id=\"editor\" name=\"text\" rows=\"24\" spellcheck=\"false\" data-id=\"{id}\" placeholder=\"用 Markdown 写作……\">{text}</textarea></div>",
            "<div class=\"editor-status\"><span id=\"word-count\" class=\"muted small\"></span><span id=\"draft-status\" class=\"muted small\"></span></div>",
            "<div class=\"preview-sec\"><div class=\"preview-head\"><p class=\"preview-label\">分屏预览</p><span class=\"muted small\">防抖 300ms，与前台同一套清洗管线</span></div>",
            "<div id=\"preview\" class=\"preview markdown-body\"></div></div>",
            "</div>",
            "<aside class=\"edit-rail\">",
            "<details class=\"rail-sec\" open><summary>发布</summary><div class=\"rail-body\">",
            "<label class=\"field\"><span class=\"fl\">状态</span><select name=\"status\">{status_opts}</select></label>",
            "<label class=\"field\"><span class=\"fl\">时间（站点时区 {tz}）</span><input type=\"datetime-local\" name=\"created_at\" value=\"{created}\"></label>",
            "<label class=\"field\"><span class=\"fl\">网址别名 slug</span><input name=\"slug\" value=\"{slug}\" placeholder=\"留空自动生成\"></label>",
            "<label class=\"field\"><span class=\"fl\">自定义链接（留空按规则自动生成）</span><input name=\"url_path\" value=\"{upath}\" placeholder=\"如 /notes/hello.html\"></label>",
            "<div class=\"url-now\"><span>当前访问地址</span><code>{eff}</code></div><p class=\"url-rule\">文章链接规则：<code>{rule}</code></p>",
            "<label class=\"check\"><input type=\"checkbox\" name=\"allow_comment\" value=\"1\"{ac}><span>允许评论</span></label>",
            "<label class=\"field\"><span class=\"fl\">访问密码（留空公开）</span><input name=\"password\" value=\"{pwd}\"></label>",
            "<label class=\"field\"><span class=\"fl\">模板（可选，如 post.html）</span><input name=\"template\" value=\"{tpl}\"></label>",
            "<label class=\"field\"><span class=\"fl\">语言（如 zh-CN，留空跟随站点）</span><input name=\"lang\" value=\"{lang}\"></label>",
            "<label class=\"field\"><span class=\"fl\">翻译关联键（同键不同语言互为译文）</span><input name=\"translation_key\" value=\"{tkey}\"></label>",
            "<label class=\"field\"><span class=\"fl\">旧链接（每行一个，301 跳到当前地址）</span><textarea name=\"aliases\" rows=\"2\">{aliases}</textarea></label>",
            "<label class=\"field\"><span class=\"fl\">排序（数字，越小越前）</span><input name=\"sort_order\" value=\"{so}\" inputmode=\"numeric\"></label>",
            "<label class=\"field\"><span class=\"fl\">封面媒体 ID</span><input name=\"cover_media_id\" value=\"{cover}\"></label>",
            "<label class=\"check\"><input type=\"checkbox\" name=\"sticky\" value=\"1\"{sticky_chk}><span>置顶（首页与列表优先展示）</span></label>",
            "</div></details>",
            "<details class=\"rail-sec\" open><summary>分类与标签</summary><div class=\"rail-body\">",
            "<label class=\"field\"><span class=\"fl\">分类（逗号分隔）</span><input name=\"categories\" value=\"{cats}\" placeholder=\"技术, 随笔\"></label>",
            "<label class=\"field\"><span class=\"fl\">标签（逗号分隔）</span><input name=\"tags\" value=\"{tags}\" placeholder=\"Rust, SQLite\"></label>",
            "</div></details>",
            "{type_fields}",
            "<details class=\"rail-sec\" open><summary>自定义字段</summary><div class=\"rail-body\">",
            "<div id=\"field-rows\">{field_rows}</div>",
            "<button type=\"button\" class=\"btn btn--ghost btn--sm\" data-add-field>＋ 添加字段</button>",
            "<p class=\"hint\">名称不能含空白；前台模板用 <code>post.fields[\"名称\"]</code> 读取（纯字母名称也可写 <code>post.fields.名称</code>）。</p>",
            "</div></details>",
            "{form_panels}",
            "</aside></div></form>{del_form}",
        ),
        csrf = a.form_hidden(),
        id = id_val,
        kind = kind,
        status_cls = badge_cls(&status),
        status_label = status_label(&status),
        status_opts = status_options(kind, &status),
        title = esc(&title),
        toolbar = md_toolbar,
        text = esc(&text),
        tz = esc(&tz),
        created = esc(&created_str),
        slug = esc(&slug),
        upath = esc(&url_path),
        eff = esc(&effective_url),
        rule = esc(&permalink_rule),
        ac = if allow_comment { " checked" } else { "" },
        pwd = esc(&password),
        tpl = esc(&template),
        so = sort_order,
        cover = esc(&cover),
        cats = esc(&cats),
        tags = esc(&tags),
        view = view_link,
        delete_btn = delete_btn,
        base = kind_base(kind),
        dkey = esc(&draft_key),
        field_rows = field_rows,
        rev_link = rev_link,
        del_form = del_form,
        form_panels = form_panels,
        sticky_chk = if sticky { " checked" } else { "" },
        type_fields = type_fields,
        lang = esc(&lang_val),
        tkey = esc(&tkey_val),
        aliases = esc(&aliases_val),
    );
    a.admin_page(&heading, section, &body)
}

fn split_names(s: &str) -> Vec<String> {
    s.split([',', '，', ';', '；'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .take(50)
        .collect()
}

/// 从编辑表单收集自定义字段行：`fkey_N` 为名称、`fval_N` 为值，按 N 排序；空名称行丢弃，校验交给 `content_write`。
fn parse_field_rows(form: &std::collections::HashMap<String, String>) -> Vec<(String, String)> {
    let mut idxs: Vec<usize> = Vec::new();
    for k in form.keys() {
        if let Some(suf) = k.strip_prefix("fkey_") {
            if let Ok(n) = suf.parse::<usize>() {
                if !idxs.contains(&n) {
                    idxs.push(n);
                }
            }
        }
    }
    idxs.sort_unstable();
    idxs.into_iter()
        .map(|n| {
            let name = form.get(&format!("fkey_{n}")).cloned().unwrap_or_default();
            let value = form.get(&format!("fval_{n}")).cloned().unwrap_or_default();
            (name, value)
        })
        .collect()
}

pub(super) async fn post_save(a: &mut Actx) -> Response {
    let form = a.form();
    let kind_raw = a.f(&form, "type");
    let kind_s: String = if kind_raw == "page" {
        "page".to_string()
    } else if kind_raw.is_empty() || kind_raw == "post" {
        "post".to_string()
    } else if crate::site_ext::is_registered_type(&kind_raw) {
        kind_raw.clone()
    } else {
        return a.message_page("保存失败", "未知的内容类型（插件未启用或类型名不合法）。");
    };
    let kind = kind_s.as_str();
    if !a.can(kind_section(kind)) {
        return a.forbidden("当前角色无权保存内容");
    }
    let id: i64 = a.f(&form, "id").trim().parse().unwrap_or(0);
    let tz = a.tz();
    let status_in = a.f(&form, "status");
    let mut fields_vec = parse_field_rows(&form);
    // 已注册自定义类型字段（控件名 tf_<key>）
    if let Some(def) = crate::site_ext::type_def(kind) {
        for f in &def.fields {
            if f.key.is_empty() {
                continue;
            }
            let ctrl = format!("tf_{}", f.key);
            let val = if f.field_type == "bool" {
                if form.contains_key(&ctrl) { "1".to_string() } else { "0".to_string() }
            } else {
                form.get(&ctrl).cloned().unwrap_or_default()
            };
            fields_vec.retain(|(n, _)| n.trim() != f.key);
            fields_vec.push((f.key.clone(), val));
        }
    }
    // 插件元盒字段（filter.admin_post_save）：以已提交字段为底，合并插件返回的字段
    let base_map: std::collections::HashMap<String, String> = fields_vec
        .iter()
        .map(|(k, v)| (k.trim().to_string(), v.clone()))
        .collect();
    let merged = a.st.plugins.admin_post_save_fields(&a.st.db, id, kind, &status_in, &base_map).await;
    for (k, v) in merged {
        if let Some(slot) = fields_vec.iter_mut().find(|(n, _)| n.trim() == k) {
            slot.1 = v;
        } else {
            fields_vec.push((k, v));
        }
    }
    let draft = crate::content_write::ContentDraft {
        id,
        kind: kind.to_string(),
        title: a.f(&form, "title"),
        slug: a.f(&form, "slug"),
        text: a.f(&form, "text"),
        status: status_in,
        created_at: parse_datetime_local(&a.f(&form, "created_at"), &tz),
        allow_comment: if form.contains_key("allow_comment") { 1 } else { 0 },
        password: a.f(&form, "password"),
        template: a.f(&form, "template"),
        sort_order: a.f(&form, "sort_order").trim().parse().unwrap_or(0),
        cover_media_id: a.f(&form, "cover_media_id").trim().parse::<i64>().ok(),
        sticky: form.contains_key("sticky"),
        url_path: a.f(&form, "url_path"),
        categories: split_names(&a.f(&form, "categories")),
        tags: split_names(&a.f(&form, "tags")),
        fields: fields_vec,
        author_id: a.uid(),
        modified_at: now(),
        lang: a.f(&form, "lang").trim().to_string(),
        translation_key: a.f(&form, "translation_key").trim().to_string(),
        aliases: a.f(&form, "aliases").lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect(),
    };
    // 校验、过滤器、slug 去重、链接冲突、落库、关联、缓存与静态页失效统一在 content_write 完成（与 JSON API 共用）。
    let ok = match crate::content_write::content_write(&a.st, a.role(), a.uid(), draft).await {
        Ok(ok) => ok,
        Err(crate::content_write::WriteError::NotFound) => return not_found(a),
        Err(crate::content_write::WriteError::Forbidden(m)) => return a.forbidden(&m),
        Err(crate::content_write::WriteError::Invalid(m)) | Err(crate::content_write::WriteError::Db(m)) => {
            return a.message_page("保存失败", &m)
        }
    };
    if ok.created {
        a.audit("content.create", &ok.slug, &format!("id={} status={}", ok.id, ok.status)).await;
    } else {
        a.audit("content.update", &ok.slug, &format!("id={} status={}", ok.id, ok.status)).await;
    }
    let base = kind_base(kind);
    a.redirect(&format!("{base}/{}?m=saved", ok.id))
}

pub(super) async fn post_delete(a: &mut Actx, id: i64) -> Response {
    let form = a.form();
    let Some(c) = repo::content_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let section = kind_section(&c.r#type);
    if !a.can(section) {
        return a.forbidden("当前角色无权删除内容");
    }
    if a.role() == "author" && c.author_id != a.uid() {
        return a.forbidden("作者只能删除自己的文章");
    }
    let _ = form;
    let _ = repo::content_delete(&a.st.db, id).await;
    let _ = repo::meta_recount_all(&a.st.db).await;
    let _ = a.st.bump_epoch().await;
    if c.status == "publish" {
        // 已发布内容被删除：轮换静态目录，避免已删页面继续由静态文件直出。
        let _ = crate::static_pages::rotate_to_old(&a.st);
    }
    a.audit("content.delete", &c.slug, &format!("id={id} title={}", c.title)).await;
    a.st
        .plugins
        .run_action(
            "action.post.deleted",
            &a.st.db,
            &json!({"post_id": id, "id": id, "slug": c.slug, "title": c.title}).to_string(),
        )
        .await;
    a.st.spawn_static_rebuild();
    let _ = section;
    a.redirect(&format!("{}?m=deleted", kind_base(&c.r#type)))
}

// ---------------------------------------------------------------------------
// 修订历史
// ---------------------------------------------------------------------------

/// 内容存在 + 类型匹配 + 当前角色可操作（作者只能动自己的）。
async fn revision_guard(a: &Actx, kind: &str, id: i64) -> Result<(pagella_core::models::Content, String), Response> {
    if !a.can(kind_section(kind)) {
        return Err(a.forbidden("当前角色无权操作该内容"));
    }
    let Some(c) = repo::content_by_id(&a.st.db, id).await.ok().flatten() else {
        return Err(not_found(a));
    };
    if c.r#type != kind {
        return Err(not_found(a));
    }
    if a.role() == "author" && c.author_id != a.uid() {
        return Err(a.forbidden("作者只能操作自己的文章"));
    }
    Ok((c, kind_base(kind)))
}

pub(super) async fn post_revisions(a: &Actx, kind: &str, id: i64) -> Response {
    let (c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let section = kind_section(kind);
    let tz = a.tz();
    let revs = repo::revisions_for_content(&a.st.db, id, 100).await.unwrap_or_default();
    let uname: std::collections::HashMap<i64, String> = repo::user_list(&a.st.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|u| (u.id, if u.screen_name.trim().is_empty() { u.name } else { u.screen_name }))
        .collect();
    let mut rows = String::new();
    for (i, r) in revs.iter().enumerate() {
        let when = fmt_dt(r.created_at, &tz, "%Y-%m-%d %H:%M:%S");
        let editor = uname.get(&r.editor_id).cloned().unwrap_or_else(|| "—".to_string());
        let fields: Vec<String> = repo::fields_from_json(&r.fields_json)
            .into_iter()
            .map(|(k, v)| format!("{}={}", esc(&k), esc(&v)))
            .collect();
        let preview: String = r.excerpt.chars().take(60).collect();
        let rev_title = if r.title_raw.is_empty() { &r.title } else { &r.title_raw };
        rows.push_str(&format!(
            "<tr><td><code>#{rid}</code>{cur}</td><td class=\"col-date\">{when}</td><td>{editor}</td><td>{status}</td><td>{title}</td><td class=\"small\">{preview}</td><td class=\"small\">{fields}</td><td class=\"col-ops\"><div class=\"actions\"><form method=\"post\" action=\"{base}/{id}/revisions/{rid}/restore\" data-confirm=\"确认把内容回滚到这个版本？当前版本会先存入历史。\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">回滚到此版本</button></form><form method=\"post\" action=\"{base}/{id}/revisions/{rid}/delete\" data-confirm=\"确认删除这条历史版本？\">{csrf}<button class=\"btn btn--ghost btn--sm\" type=\"submit\">删除</button></form></div></td></tr>",
            rid = r.id,
            cur = if i == 0 { " <span class=\"muted small\">最近</span>" } else { "" },
            when = esc(&when),
            editor = esc(&editor),
            status = esc(status_label(&r.status)),
            title = esc(rev_title),
            preview = esc(&preview),
            fields = fields.join(" · "),
            base = base,
            id = id,
            csrf = a.form_hidden(),
        ));
    }
    if revs.is_empty() {
        rows.push_str("<tr><td colspan=\"8\" class=\"empty-cell\">还没有历史版本：内容第一次被修改前，旧版本会自动保存到这里。</td></tr>");
    }
    let title_now = if c.title_raw.is_empty() { c.title.clone() } else { c.title_raw.clone() };
    let body = format!(
        concat!(
            "<div class=\"toolbar\"><p class=\"sec-desc\">当前版本：{title_now}（{status}，{modified}）。每次保存前旧版本自动存入这里，最多保留 50 条；回滚前也会先把当前版本存进来。</p><span class=\"result-meta\"><a class=\"btn btn--ghost btn--sm\" href=\"{base}/{id}\">返回编辑</a></span></div>",
            "<div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>版本</th><th class=\"col-date\">时间</th><th>修改人</th><th>状态</th><th>标题</th><th>摘要</th><th>自定义字段</th><th class=\"col-ops\">操作</th></tr></thead><tbody>{rows}</tbody></table></div></div>",
        ),
        base = base,
        id = id,
        title_now = esc(&title_now),
        status = esc(status_label(&c.status)),
        modified = esc(&fmt_dt(c.modified_at, &tz, "%Y-%m-%d %H:%M:%S")),
        rows = rows,
    );
    a.admin_page(&format!("修订历史 · {}", title_now), section, &body)
}

pub(super) async fn revision_restore(a: &mut Actx, kind: &str, id: i64, rid: i64) -> Response {
    let (_c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if repo::revision_by_id(&a.st.db, id, rid).await.ok().flatten().is_none() {
        return a.message_page("回滚失败", "修订版本不存在或已删除。");
    }
    let ok = match crate::content_write::restore_revision(&a.st, a.role(), a.uid(), id, rid).await {
        Ok(ok) => ok,
        Err(crate::content_write::WriteError::NotFound) => return not_found(a),
        Err(crate::content_write::WriteError::Forbidden(m)) => return a.forbidden(&m),
        Err(crate::content_write::WriteError::Invalid(m)) | Err(crate::content_write::WriteError::Db(m)) => {
            return a.message_page("回滚失败", &m)
        }
    };
    a.audit("content.revision.restore", &ok.slug, &format!("id={} revision={rid} status={}", ok.id, ok.status)).await;
    a.redirect(&format!("{base}/{id}?m=revision_restored"))
}

pub(super) async fn revision_delete(a: &mut Actx, kind: &str, id: i64, rid: i64) -> Response {
    let (c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _ = repo::revision_delete(&a.st.db, id, rid).await;
    a.audit("content.revision.delete", &c.slug, &format!("id={id} revision={rid}")).await;
    a.redirect(&format!("{base}/{id}/revisions?m=revision_deleted"))
}

// ---------------------------------------------------------------------------
// 分类与标签
// ---------------------------------------------------------------------------

pub(super) async fn metas_page(a: &Actx) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let mut tax_list: Vec<(String, String, bool)> = vec![
        ("category".to_string(), "分类".to_string(), true),
        ("tag".to_string(), "标签".to_string(), false),
    ];
    for t in crate::site_ext::regs().taxonomies.iter() {
        tax_list.push((t.name.clone(), t.label_or_name(), t.hierarchical));
    }
    let mut del_forms = String::new();
    let mut jump = String::new();
    let mut body = String::new();
    for (mtype, label, hierarchical) in &tax_list {
        let list = repo::meta_list(&a.st.db, mtype).await.unwrap_or_default();
        jump.push_str(&format!(
            "<a href=\"#tax-{mtype}\">{label}<span class=\"n mono\">{n}</span></a>",
            label = esc(label),
            n = list.len(),
        ));
        let mut terms = String::new();
        for m in list.iter() {
            let parent_ctrl = if *hierarchical {
                let mut opts = String::from("<option value=\"0\">无（顶级）</option>");
                for p in list.iter().filter(|p| p.id != m.id) {
                    opts.push_str(&format!(
                        "<option value=\"{}\"{}>{}</option>",
                        p.id,
                        if p.id == m.parent_id { " selected" } else { "" },
                        esc(&p.name)
                    ));
                }
                format!(
                    "<label class=\"field\"><span class=\"fl\">父级</span><select name=\"parent_id\" aria-label=\"父级\">{opts}</select></label>"
                )
            } else {
                String::new()
            };
            let desc_line = if m.description.trim().is_empty() {
                String::new()
            } else {
                format!("<span class=\"term-desc-line\">{}</span>", esc(&m.description))
            };
            terms.push_str(&format!(
                concat!(
                    "<details class=\"term\" id=\"term-{id}\"><summary>",
                    "<span class=\"term-name\">{name}</span><span class=\"term-slug mono\">{slug}</span>",
                    "<span class=\"term-meta\"><span class=\"cnt mono\">{cnt} 篇</span>{desc_line}</span></summary>",
                    "<div class=\"term-body\"><form id=\"mf-{id}\" method=\"post\" action=\"/admin/metas/save\" class=\"form term-form\">",
                    "{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><input type=\"hidden\" name=\"type\" value=\"{mtype}\">",
                    "<div class=\"field-grid\">",
                    "<label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" value=\"{name}\" required></label>",
                    "<label class=\"field\"><span class=\"fl\">slug</span><input name=\"slug\" value=\"{slug}\" placeholder=\"slug\"></label>",
                    "<label class=\"field span2\"><span class=\"fl\">描述</span><input name=\"description\" value=\"{desc}\" placeholder=\"一句话描述（可选）\"></label>",
                    "<label class=\"field\"><span class=\"fl\">排序</span><input name=\"sort_order\" value=\"{so}\" class=\"w60\" inputmode=\"numeric\"></label>",
                    "{parent_ctrl}",
                    "</div>",
                    "<div class=\"form-actions\"><button class=\"btn btn--primary btn--sm\" type=\"submit\">保存</button>",
                    "<button class=\"link danger\" type=\"submit\" form=\"md-{id}\" data-confirm=\"确认删除{mtype_label}「{name}」？关联关系会一并解除。\">删除</button></div>",
                    "</form></div></details>",
                ),
                id = m.id,
                csrf = a.form_hidden(),
                mtype = mtype,
                mtype_label = esc(label),
                name = esc(&m.name),
                slug = esc(&m.slug),
                desc = esc(&m.description),
                desc_line = desc_line,
                so = m.sort_order,
                parent_ctrl = parent_ctrl,
                cnt = m.count,
            ));
            del_forms.push_str(&format!(
                "<form id=\"md-{id}\" method=\"post\" action=\"/admin/metas/{id}/delete\" class=\"hidden\">{csrf}</form>",
                id = m.id,
                csrf = a.form_hidden()
            ));
        }
        if terms.is_empty() {
            terms.push_str(&format!("<p class=\"term-empty\">还没有{label}，在右侧新建一个。</p>", label = esc(label)));
        }
        let parent_new = if *hierarchical {
            let mut opts = String::from("<option value=\"0\">无（顶级）</option>");
            for p in list.iter() {
                opts.push_str(&format!("<option value=\"{}\">{}</option>", p.id, esc(&p.name)));
            }
            format!("<label class=\"field\"><span class=\"fl\">父级</span><select name=\"parent_id\">{opts}</select></label>")
        } else {
            String::new()
        };
        body.push_str(&format!(
            concat!(
                "<section class=\"sec\" id=\"tax-{mtype}\" aria-labelledby=\"h-{mtype}\">",
                "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-{mtype}\"><span class=\"sec-no\">{no}</span>{label} <span class=\"mono muted small\">{mtype}</span></h2>",
                "<p class=\"sec-desc\">展开条目可直接改名、改 slug 与描述；删除{label}会同时解除它与内容的关联。</p></div></div>",
                "<div class=\"tax-layout\">",
                "<div class=\"tax-list\">{terms}</div>",
                "<aside class=\"create-box\"><p class=\"ttl\">新增{label}</p>",
                "<form method=\"post\" action=\"/admin/metas/save\" class=\"form\">{csrf}",
                "<input type=\"hidden\" name=\"id\" value=\"0\"><input type=\"hidden\" name=\"type\" value=\"{mtype}\">",
                "<label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" required placeholder=\"新{label}名称\"></label>",
                "<label class=\"field\"><span class=\"fl\">slug</span><input name=\"slug\" placeholder=\"留空自动生成\"></label>",
                "<label class=\"field\"><span class=\"fl\">描述</span><input name=\"description\" placeholder=\"可选\"></label>",
                "{parent_new}",
                "<label class=\"field\"><span class=\"fl\">排序</span><input name=\"sort_order\" value=\"0\" class=\"w60\" inputmode=\"numeric\"></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--primary btn--sm\" type=\"submit\">新增{label}</button></div>",
                "</form></aside></div></section>",
            ),
            no = if *mtype == "category" { "01" } else if *mtype == "tag" { "02" } else { "03" },
            mtype = mtype,
            label = esc(label),
            csrf = a.form_hidden(),
            parent_new = parent_new,
            terms = terms,
        ));
    }
    let body = format!(
        "<nav class=\"tax-jump\" aria-label=\"类型\"><span class=\"lbl\">类型</span>{jump}</nav>{body}{del_forms}",
        jump = jump,
        body = body,
        del_forms = del_forms,
    );
    a.admin_page("分类与标签", "metas", &body)
}

pub(super) async fn meta_save(a: &mut Actx) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let form = a.form();
    let id: i64 = a.f(&form, "id").trim().parse().unwrap_or(0);
    let mtype_in = a.f(&form, "type");
    let mtype: String = if mtype_in == "category" || mtype_in == "tag" || crate::site_ext::tax_def(&mtype_in).is_some() {
        mtype_in
    } else {
        "category".to_string()
    };
    let name = a.f(&form, "name").trim().to_string();
    if name.is_empty() {
        return a.message_page("保存失败", "名称不能为空。");
    }
    let slug_in = a.f(&form, "slug");
    let slug = if slug_in.trim().is_empty() {
        String::new()
    } else {
        slugify_ascii(&slug_in)
    };
    let description = a.f(&form, "description").trim().to_string();
    let sort_order: i64 = a.f(&form, "sort_order").trim().parse().unwrap_or(0);
    let parent_raw: i64 = a.f(&form, "parent_id").trim().parse().unwrap_or(0);
    let parent_id: i64 = if parent_raw <= 0 || parent_raw == id {
        0
    } else {
        match repo::meta_by_id(&a.st.db, parent_raw).await.ok().flatten() {
            Some(p) if p.r#type == mtype => {
                if id > 0 {
                    let desc = repo::meta_descendant_ids(&a.st.db, &mtype, id).await.unwrap_or_default();
                    if desc.contains(&parent_raw) {
                        return a.message_page("保存失败", "父级不能选择当前术语的下级。");
                    }
                }
                parent_raw
            }
            _ => return a.message_page("保存失败", "父级术语不存在或不属于同一分类法。"),
        }
    };
    let old = if id > 0 { repo::meta_by_id(&a.st.db, id).await.ok().flatten() } else { None };
    let mut meta_changed: Vec<&'static str> = Vec::new();
    let new_id = if id > 0 {
        let slug_final = if slug.is_empty() {
            old.as_ref().map(|x| x.slug.clone()).unwrap_or_default()
        } else {
            slug.clone()
        };
        if let Some(o) = &old {
            if o.name != name {
                meta_changed.push("name");
            }
            if o.slug != slug_final {
                meta_changed.push("slug");
            }
            if o.description != description {
                meta_changed.push("description");
            }
            if o.sort_order != sort_order {
                meta_changed.push("sort_order");
            }
            if o.parent_id != parent_id {
                meta_changed.push("parent_id");
            }
        }
        if let Err(e) = repo::meta_update_full(&a.st.db, id, &name, &slug_final, &description, sort_order, parent_id).await {
            return a.message_page("保存失败", &format!("{e:#}"));
        }
        id
    } else {
        match repo::meta_create_full(&a.st.db, &name, &slug, &mtype, &description, sort_order, parent_id).await {
            Ok(nid) => nid,
            Err(e) => return a.message_page("保存失败", &format!("{e:#}")),
        }
    };
    if id > 0 {
        if !meta_changed.is_empty() && a.st.plugins.has_hook("action.meta.updated") {
            let ev = json!({"type": mtype.as_str(), "id": id, "changed": meta_changed});
            a.st.plugins.run_action("action.meta.updated", &a.st.db, &ev.to_string()).await;
        }
    } else if a.st.plugins.has_hook("action.meta.created") {
        let ev = json!({"type": mtype.as_str(), "id": new_id, "name": name, "slug": slug, "parent_id": parent_id});
        a.st.plugins.run_action("action.meta.created", &a.st.db, &ev.to_string()).await;
    }
    let _ = a.st.bump_epoch().await;
    a.audit("meta.update", &name, &format!("type={mtype} id={id}")).await;
    a.st.spawn_static_rebuild();
    a.redirect("/admin/metas?m=saved")
}

pub(super) async fn meta_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let Some(m) = repo::meta_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::meta_delete(&a.st.db, id).await;
    let _ = a.st.bump_epoch().await;
    a.audit("meta.delete", &m.name, &format!("type={} id={id}", m.r#type)).await;
    if a.st.plugins.has_hook("action.meta.deleted") {
        let ev = json!({"type": m.r#type, "id": m.id, "name": m.name});
        a.st.plugins.run_action("action.meta.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.st.spawn_static_rebuild();
    a.redirect("/admin/metas?m=deleted")
}

// ---------------------------------------------------------------------------
// 评论
// ---------------------------------------------------------------------------

pub(super) async fn comments_page(a: &Actx) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let status = a.query.get("status").cloned().filter(|s| !s.is_empty());
    let status = match status.as_deref() {
        Some("approved") | Some("waiting") | Some("spam") => status,
        _ => None,
    };
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let limit = 30i64;
    let (rows, total) = repo::comments_admin(&a.st.db, status.as_deref(), None, None, limit, (page - 1) * limit)
        .await
        .unwrap_or_default();
    let tz = a.tz();
    let mut items = String::new();
    let mut del_forms = String::new();
    for c in &rows {
        let mut ops = String::new();
        for (st, label) in [("approved", "通过"), ("waiting", "待审"), ("spam", "垃圾")] {
            if c.status != st {
                ops.push_str(&format!(
                    "<form method=\"post\" action=\"/admin/comments/{id}/status\" class=\"inline\">{csrf}<input type=\"hidden\" name=\"status\" value=\"{st}\"><button class=\"link\" type=\"submit\">{label}</button></form>",
                    id = c.id,
                    csrf = a.form_hidden(),
                    st = st,
                    label = label
                ));
            }
        }
        ops.push_str(&format!(
            "<button class=\"link danger\" type=\"submit\" form=\"cd-{id}\" data-confirm=\"确认删除该评论及其回复？\">删除</button>",
            id = c.id
        ));
        let url_line = if c.url.trim().is_empty() {
            String::new()
        } else {
            format!("<span class=\"line mono\">{}</span>", esc(&c.url))
        };
        let more = format!(
            concat!(
                "<details class=\"cm-more\"><summary>编辑 / 回复</summary>",
                "<div class=\"cm-forms\">",
                "<form method=\"post\" action=\"/admin/comments/{id}/edit\" class=\"cm-form\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">",
                "<label><span class=\"fl\">评论正文</span><textarea name=\"text\" rows=\"3\" required>{text}</textarea></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--sm\" type=\"submit\">保存正文</button></div></form>",
                "<form method=\"post\" action=\"/admin/comments/{id}/reply\" class=\"cm-form\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">",
                "<label><span class=\"fl\">管理员回复</span><textarea name=\"text\" rows=\"2\" placeholder=\"以管理员身份回复 {author}…\" required></textarea></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--sm\" type=\"submit\">发表回复</button></div></form>",
                "</div></details>",
            ),
            id = c.id,
            csrf = a.csrf.as_str(),
            text = esc(&c.text),
            author = esc(&c.author),
        );
        del_forms.push_str(&format!(
            "<form id=\"cd-{id}\" method=\"post\" action=\"/admin/comments/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = c.id,
            csrf = a.form_hidden()
        ));
        items.push_str(&format!(
            concat!(
                "<article class=\"cm-item is-{st_cls}\">",
                "<div class=\"cm-who\"><strong class=\"cm-author\">{author}</strong>",
                "<span class=\"line mono\">{mail}</span>{url_line}",
                "<div class=\"cm-tagrow\"><span class=\"tag st-{st}\">{st_label}</span><span class=\"mono\">#{id}</span><span class=\"mono\">{time}</span><span class=\"mono\">{ip}</span></div>",
                "</div>",
                "<div class=\"cm-body\"><p class=\"cm-text\">{text}</p>",
                "<p class=\"cm-ctx\"><a href=\"/admin/posts/{cid}\">文章 #{cid}</a></p>",
                "<div class=\"cm-ops\">{ops}<span class=\"spacer\"></span></div>",
                "{more}",
                "</div></article>",
            ),
            id = c.id,
            st = esc(&c.status),
            st_cls = if c.status == "waiting" { "waiting" } else if c.status == "spam" { "spam" } else { "ok" },
            st_label = esc(status_label(&c.status)),
            author = esc(&c.author),
            mail = esc(&c.mail),
            url_line = url_line,
            time = esc(&fmt_dt(c.created_at, &tz, "%m-%d %H:%M")),
            ip = esc(&c.ip_prefix),
            text = esc(&pagella_core::util::take_chars(&c.text, 160)),
            cid = c.cid,
            ops = ops,
            more = more,
        ));
    }
    if items.is_empty() {
        items.push_str("<p class=\"term-empty\">暂无评论</p>");
    }
    let cur = status.as_deref().unwrap_or("");
    let tabs = [("", "全部"), ("waiting", "待审"), ("approved", "已通过"), ("spam", "垃圾")]
        .iter()
        .map(|(v, label)| {
            format!(
                "<a href=\"/admin/comments{qs}\"{cur}>{label}</a>",
                qs = if v.is_empty() { String::new() } else { format!("?status={v}") },
                cur = if *v == cur { " aria-current=\"true\"" } else { "" },
                label = label
            )
        })
        .collect::<String>();
    let total_pages = ((total + limit - 1) / limit).max(1);
    let pager = pager_html("/admin/comments", page, total_pages, status.as_deref().map(|s| vec![("status", s)]).unwrap_or_default());
    let body = format!(
        "<div class=\"toolbar\"><nav class=\"tabs\" aria-label=\"按状态筛选\">{tabs}</nav><span class=\"result-meta muted small\">共 {total} 条</span></div><div class=\"panel\"><div class=\"cm-list\">{items}</div></div>{pager}{del_forms}",
        tabs = tabs,
        total = total,
        items = items,
        pager = pager,
        del_forms = del_forms
    );
    a.admin_page("评论", "comments", &body)
}

pub(super) async fn comment_status(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let st_new = a.f(&form, "status");
    if !["approved", "waiting", "spam"].contains(&st_new.as_str()) {
        return a.message_page("操作失败", "非法的评论状态。");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::comment_set_status(&a.st.db, id, &st_new).await;
    let _ = repo::recompute_comments_num(&a.st.db, c.cid).await;
    a.audit("comment.status", &format!("comment#{id}"), &format!("{} → {st_new}", c.status)).await;
    if c.status != st_new && a.st.plugins.has_hook("action.comment.status_changed") {
        let ev = json!({"comment_id": id, "post_id": c.cid, "from": c.status, "to": st_new});
        a.st.plugins.run_action("action.comment.status_changed", &a.st.db, &ev.to_string()).await;
    }
    if st_new == "approved" {
        a.st
            .plugins
            .run_action(
                "action.comment.approved",
                &a.st.db,
                &json!({
                    "id": id, "post_id": c.cid, "author": c.author, "mail": c.mail,
                    "text": c.text, "created_at": c.created_at,
                }).to_string(),
            )
            .await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=saved")
}

pub(super) async fn comment_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::comment_delete(&a.st.db, id).await;
    let _ = repo::recompute_comments_num(&a.st.db, c.cid).await;
    a.audit("comment.delete", &format!("comment#{id}"), &format!("cid={}", c.cid)).await;
    if a.st.plugins.has_hook("action.comment.deleted") {
        let ev = json!({"comment_id": id, "post_id": c.cid, "parent_id": c.parent_id});
        a.st.plugins.run_action("action.comment.deleted", &a.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=deleted")
}

pub(super) async fn comment_edit(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let text = a.f(&form, "text").trim().to_string();
    if text.is_empty() || text.chars().count() > 5000 {
        return a.message_page("保存失败", "评论内容需为 1–5000 个字符。");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if let Err(e) = repo::comment_set_text(&a.st.db, id, &text).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    a.audit("comment.edit", &format!("comment#{id}"), &format!("cid={}", c.cid)).await;
    if a.st.plugins.has_hook("action.comment.updated") {
        let ev = json!({"comment_id": id, "post_id": c.cid});
        a.st.plugins.run_action("action.comment.updated", &a.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=saved")
}

pub(super) async fn comment_reply(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let text = a.f(&form, "text").trim().to_string();
    if text.is_empty() || text.chars().count() > 5000 {
        return a.message_page("回复失败", "回复内容需为 1–5000 个字符。");
    }
    let Some(parent) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let Some(u) = a.user().cloned() else {
        return a.forbidden("需要登录");
    };
    let uname = {
        let s = u.screen_name.trim();
        if s.is_empty() { u.name.clone() } else { s.to_string() }
    };
    let input = repo::CommentInput {
        cid: parent.cid,
        parent_id: id,
        author_id: u.id,
        author: uname.clone(),
        mail: u.mail.clone(),
        url: u.url.clone(),
        ip_prefix: a.ip.clone(),
        agent: "admin-reply".to_string(),
        text: text.clone(),
        status: "approved".to_string(),
    };
    let new_id = match a.st.submit_comment(input).await {
        Ok(v) => v,
        Err(e) => return a.message_page("回复失败", &e),
    };
    a.audit("comment.reply", &format!("comment#{new_id}"), &format!("parent={id} cid={}", parent.cid)).await;
    let site = a.st.site_opts();
    let content = repo::content_by_id(&a.st.db, parent.cid).await.ok().flatten();
    let (ptitle, purl) = match &content {
        Some(c) => {
            let rels = repo::rels_for_content(&a.st.db, c.id).await.unwrap_or_default();
            (c.title.clone(), render_public::permalink(c, &site, render_public::first_category_slug(&rels)))
        }
        None => (String::new(), String::new()),
    };
    crate::notify::comment_submitted(
        &a.st, &ptitle, &purl, &uname, &u.mail, &text, "approved", id, Some(parent.mail.clone()),
    )
    .await;
    if a.st.plugins.has_hook("action.comment.created") || a.st.plugins.has_hook("action.comment.approved") {
        let payload = json!({
            "id": new_id, "post_id": parent.cid, "cid": parent.cid, "parent": id,
            "author": uname, "mail": u.mail, "url": u.url, "text": text, "status": "approved",
            "created_at": now(), "post_title": ptitle, "post_url": purl, "admin_reply": true,
        })
        .to_string();
        if a.st.plugins.has_hook("action.comment.created") {
            a.st.plugins.run_action("action.comment.created", &a.st.db, &payload).await;
        }
        if a.st.plugins.has_hook("action.comment.approved") {
            a.st.plugins.run_action("action.comment.approved", &a.st.db, &payload).await;
        }
    }
    crate::public::invalidate_after_comment_change(&a.st, parent.cid).await;
    a.redirect("/admin/comments?m=saved")
}

// ---------------------------------------------------------------------------
// 媒体
// ---------------------------------------------------------------------------

pub(super) async fn media_page(a: &Actx) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let limit = 24i64;
    let (rows, total) = repo::media_list(&a.st.db, limit, (page - 1) * limit).await.unwrap_or_default();
    let tz = a.tz();
    let mut cards = String::new();
    for m in &rows {
        let url = format!("/media/{}", m.path);
        let img_alt = if m.alt.trim().is_empty() {
            pagella_core::util::take_chars(&m.path, 24)
        } else {
            m.alt.clone()
        };
        cards.push_str(&format!(
            "<figure class=\"media-item\"><a href=\"{url}\" target=\"_blank\" rel=\"noopener\"><img src=\"{url}\" alt=\"{alt}\" loading=\"lazy\"></a><figcaption><span class=\"mono small break\">{path}</span><span class=\"muted small\">{w}×{h} · {kb:.0} KB</span><span class=\"ops\"><button class=\"link\" type=\"button\" data-copy=\"{url}\">复制 URL</button><button class=\"link\" type=\"button\" data-copy=\"![](/media/{path})\">复制 Markdown</button><button class=\"link danger\" type=\"submit\" form=\"mdel-{id}\" data-confirm=\"确认删除该媒体及其所有尺寸变体？\">删除</button></span><details><summary class=\"small\">标题 / 替代文本 / 说明</summary><form method=\"post\" action=\"/admin/media/{id}/meta\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\"><label>标题<input name=\"title\" value=\"{title}\"></label><label>替代文本<input name=\"alt\" value=\"{altv}\"></label><label>说明<input name=\"caption\" value=\"{caption}\"></label><button class=\"btn btn--sm\" type=\"submit\">保存元数据</button></form></details></figcaption></figure>",
            url = esc(&url),
            alt = esc(&img_alt),
            path = esc(&m.path),
            w = m.width,
            h = m.height,
            kb = m.bytes as f64 / 1024.0,
            id = m.id,
            csrf = a.csrf.as_str(),
            title = esc(&m.title),
            altv = esc(&m.alt),
            caption = esc(&m.caption),
        ));
    }
    if cards.is_empty() {
        cards.push_str("<div class=\"empty\"><p class=\"empty-title\">还没有上传任何媒体</p><p class=\"empty-hint\">选择图片上传后会在这里以缩略图网格展示。</p></div>");
    }
    let mut del_forms = String::new();
    for m in &rows {
        del_forms.push_str(&format!(
            "<form id=\"mdel-{id}\" method=\"post\" action=\"/admin/media/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = m.id,
            csrf = a.form_hidden()
        ));
    }
    let total_pages = ((total + limit - 1) / limit).max(1);
    let pager = pager_html("/admin/media", page, total_pages, vec![]);
    let body = format!(
        "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传图片</p><p class=\"d\">允许 JPEG / PNG / WebP / GIF，单张不超过 {maxmb}MB；非 GIF 会重编码以剥离 EXIF；自动生成 320/640/960/1280/1920 档位（小于原宽的档位）。当前版本不产出 AVIF。</p></div><form method=\"post\" action=\"/admin/media/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\"image/jpeg,image/png,image/webp,image/gif\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传</button></form></div><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>媒体库</h2></div></div><div class=\"media-grid\">{cards}</div>{pager}{del_forms}",
        maxmb = a.st.cfg.media.max_upload_mb,
        csrf = a.form_hidden(),
        total = total,
        cards = cards,
        pager = pager,
        del_forms = del_forms,
    );
    let _ = tz;
    a.admin_page("媒体", "media", &body)
}

pub(super) async fn media_upload(a: &mut Actx) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权上传媒体");
    }
    let want_json = a.query.get("ajax").map(|s| s.as_str()) == Some("1");
    if !a.st.rate_limit(&format!("upload:{}", a.uid()), 60, 3600) {
        if want_json {
            return json_response(StatusCode::TOO_MANY_REQUESTS, &json!({"ok": false, "error": "上传过于频繁（每小时最多 60 次）"}));
        }
        return a.message_page("上传失败", "上传过于频繁（每小时最多 60 次）。");
    }
    let parts = match parse_multipart(&a.headers, &a.body) {
        Ok(p) => p,
        Err(e) => {
            if want_json {
                return json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": e}));
            }
            return a.message_page("上传失败", &e);
        }
    };
    let Some(file) = parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) else {
        if want_json {
            return json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "缺少 file 字段"}));
        }
        return a.message_page("上传失败", "缺少文件字段。");
    };
    match crate::media::store_upload(&a.st, file.data, a.uid()).await {
        Ok(id) => {
            let m = repo::media_by_id(&a.st.db, id).await.ok().flatten();
            let (path, mime, w, h) = match &m {
                Some(m) => (m.path.clone(), m.mime.clone(), m.width, m.height),
                None => (String::new(), String::new(), 0, 0),
            };
            a.audit("media.upload", &path, &format!("id={id} {w}x{h} {mime}")).await;
            a.st
                .plugins
                .run_action(
                    "action.media.uploaded",
                    &a.st.db,
                    &json!({"media_id": id, "id": id, "path": path, "mime": mime, "width": w, "height": h}).to_string(),
                )
                .await;
            if want_json {
                json_response(
                    StatusCode::OK,
                    &json!({"ok": true, "id": id, "url": format!("/media/{path}"), "markdown": format!("![](/media/{path})"), "path": path}),
                )
            } else {
                a.redirect("/admin/media?m=uploaded")
            }
        }
        Err(e) => {
            if want_json {
                return json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": format!("{e:#}")}));
            }
            a.message_page("上传失败", &format!("{e:#}"))
        }
    }
}

pub(super) async fn media_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let Some(m) = repo::media_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if a.role() == "author" && m.author_id != a.uid() {
        return a.forbidden("作者只能删除自己上传的媒体");
    }
    crate::media::remove_files(&a.st, &m.path, &m.variants);
    let _ = repo::media_delete(&a.st.db, id).await;
    a.audit("media.delete", &m.path, &format!("id={id}")).await;
    if a.st.plugins.has_hook("action.media.deleted") {
        let ev = json!({"media_id": id, "path": m.path});
        a.st.plugins.run_action("action.media.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.redirect("/admin/media?m=deleted")
}

pub(super) async fn media_meta_save(a: &mut Actx, id: i64) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let Some(m) = repo::media_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if a.role() == "author" && m.author_id != a.uid() {
        return a.forbidden("作者只能编辑自己上传的媒体");
    }
    let form = a.form();
    let title = pagella_core::util::take_chars(a.f(&form, "title").trim(), 200);
    let alt = pagella_core::util::take_chars(a.f(&form, "alt").trim(), 300);
    let caption = pagella_core::util::take_chars(a.f(&form, "caption").trim(), 500);
    if let Err(e) = repo::media_update_meta(&a.st.db, id, &title, &alt, &caption).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    a.audit("media.meta", &m.path, &format!("id={id}")).await;
    a.redirect("/admin/media?m=saved")
}

// ---------------------------------------------------------------------------
// 用户
// ---------------------------------------------------------------------------

pub(super) async fn users_page(a: &Actx) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let users = repo::user_list(&a.st.db).await.unwrap_or_default();
    let tz = a.tz();
    let mut trs = String::new();
    let mut del_forms = String::new();
    for u in &users {
        trs.push_str(&format!(
            "<tr><td class=\"mono\">{id}</td><td><b>{name}</b><br><span class=\"muted small\">{sn}</span></td><td>{mail}</td><td><span class=\"tag\">{role}</span></td><td>{act}</td><td class=\"mono\">{created}</td><td class=\"ops\"><a href=\"/admin/users/{id}\">编辑</a>{del}</td></tr>",
            id = u.id,
            name = esc(&u.name),
            sn = esc(&u.screen_name),
            mail = esc(&u.mail),
            role = esc(&u.role),
            act = if u.activated != 0 { "正常" } else { "停用" },
            created = esc(&fmt_dt(u.created_at, &tz, "%Y-%m-%d")),
            del = if u.id != a.uid() {
                format!("<button class=\"link danger\" type=\"submit\" form=\"udel-{id}\" data-confirm=\"确认删除用户 {name}？\">删除</button>", id = u.id, name = esc(&u.name))
            } else {
                String::new()
            }
        ));
        if u.id != a.uid() {
            del_forms.push_str(&format!(
                "<form id=\"udel-{id}\" method=\"post\" action=\"/admin/users/{id}/delete\" class=\"hidden\">{csrf}</form>",
                id = u.id,
                csrf = a.form_hidden()
            ));
        }
    }
    let body = format!(
        "<div class=\"toolbar\"><p class=\"muted small\">角色：admin 全部权限；editor 内容与评论；author 仅自己的文章；visitor 不可登录后台。</p><span class=\"result-meta\"><a class=\"btn btn--primary btn--sm\" href=\"/admin/users/new\">新建用户</a></span></div><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>ID</th><th>登录名 / 显示名</th><th>邮箱</th><th>角色</th><th>状态</th><th>创建</th><th></th></tr></thead><tbody>{trs}</tbody></table></div></div>{del_forms}",
        trs = trs,
        del_forms = del_forms
    );
    a.admin_page("用户", "users", &body)
}

pub(super) async fn user_edit(a: &Actx, id: i64) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let existing = if id > 0 {
        match repo::user_by_id(&a.st.db, id).await.ok().flatten() {
            Some(u) => Some(u),
            None => return not_found(a),
        }
    } else {
        None
    };
    let (name, sn, mail, url, role, tz_user, activated) = match &existing {
        Some(u) => (
            u.name.clone(),
            u.screen_name.clone(),
            u.mail.clone(),
            u.url.clone(),
            u.role.clone(),
            u.timezone.clone(),
            u.activated != 0,
        ),
        None => (String::new(), String::new(), String::new(), String::new(), "author".to_string(), a.tz(), true),
    };
    let roles = ["admin", "editor", "author", "visitor"]
        .iter()
        .map(|r| format!("<option value=\"{r}\"{}>{r}</option>", if *r == role { " selected" } else { "" }))
        .collect::<String>();
    let heading = if id > 0 { format!("编辑用户：{}", name) } else { "新建用户".to_string() };
    let body = format!(
        "<div class=\"set-single\"><form method=\"post\" action=\"/admin/users/save\" class=\"form\">{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><div class=\"field-grid\"><label class=\"field\"><span class=\"fl\">登录名（字母数字，不可改）</span><input name=\"name\" value=\"{name}\" {dis} required></label><label class=\"field\"><span class=\"fl\">显示名</span><input name=\"screen_name\" value=\"{sn}\"></label><label class=\"field\"><span class=\"fl\">邮箱</span><input type=\"email\" name=\"mail\" value=\"{mail}\" required></label><label class=\"field\"><span class=\"fl\">个人网址</span><input name=\"url\" value=\"{url}\"></label><label class=\"field\"><span class=\"fl\">角色</span><select name=\"role\">{roles}</select></label><label class=\"field\"><span class=\"fl\">时区（IANA）</span><input name=\"timezone\" value=\"{utz}\"></label><label class=\"field span2\"><span class=\"fl\">{pwd_label}</span><input type=\"password\" name=\"password\" autocomplete=\"new-password\" {pwd_req}></label><label class=\"check span2\"><input type=\"checkbox\" name=\"activated\" value=\"1\"{act}><span>启用账号</span></label></div><div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存</button><a class=\"btn btn--ghost\" href=\"/admin/users\">返回列表</a></div></form></div>",
        csrf = a.form_hidden(),
        id = id,
        name = esc(&name),
        dis = if id > 0 { "disabled" } else { "" },
        sn = esc(&sn),
        mail = esc(&mail),
        url = esc(&url),
        roles = roles,
        utz = esc(&tz_user),
        pwd_label = if id > 0 { "重置密码（留空则不修改）" } else { "初始密码（至少 10 位）" },
        pwd_req = if id > 0 { "" } else { "required minlength=\"10\"" },
        act = if activated { " checked" } else { "" },
    );
    a.admin_page(&heading, "users", &body)
}

async fn hash_password(st: &AppState, pw: String) -> Result<String, String> {
    let sec = st.cfg.security.clone();
    tokio::task::spawn_blocking(move || {
        password_hash(&pw, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

pub(super) async fn user_save(a: &mut Actx) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let form = a.form();
    let id: i64 = a.f(&form, "id").trim().parse().unwrap_or(0);
    let name = a.f(&form, "name").trim().to_string();
    let screen_name = a.f(&form, "screen_name").trim().to_string();
    let mail = a.f(&form, "mail").trim().to_string();
    let url = a.f(&form, "url").trim().to_string();
    let role = a.f(&form, "role");
    let role = if ["admin", "editor", "author", "visitor"].contains(&role.as_str()) { role } else { "author".to_string() };
    let tz = a.f(&form, "timezone").trim().to_string();
    let tz = if tz.is_empty() || tz_parse(&tz).is_ok() { if tz.is_empty() { a.tz() } else { tz } } else { return a.message_page("保存失败", "时区非法。") };
    let pw = a.f(&form, "password");
    let activated = form.contains_key("activated");
    if mail.is_empty() || !mail.contains('@') {
        return a.message_page("保存失败", "邮箱格式不正确。");
    }
    if id == 0 {
        if name.len() < 2 || name.len() > 32 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return a.message_page("保存失败", "登录名需为 2–32 位字母数字（可含 _ -）。");
        }
        if repo::user_by_login(&a.st.db, &name).await.ok().flatten().is_some() {
            return a.message_page("保存失败", "登录名已存在。");
        }
        if pw.len() < 10 || password_is_weak(&pw) {
            return a.message_page("保存失败", "初始密码至少 10 位且不能是弱口令。");
        }
        let Ok(hash) = hash_password(&a.st, pw).await else {
            return a.message_page("保存失败", "密码哈希失败。");
        };
        let slug = slugify_ascii(&name);
        let Ok(uid) = repo::user_create(&a.st.db, &name, &slug, &mail, &hash, &role, &tz).await else {
            return a.message_page("保存失败", "创建用户失败。");
        };
        let _ = repo::user_update(&a.st.db, uid, &screen_name, &mail, &url, &tz, &role).await;
        let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?").bind(if activated { 1i64 } else { 0 }).bind(uid).execute(&a.st.db.pool).await;
        a.audit("user.create", &name, &format!("uid={uid} role={role}")).await;
        if a.st.plugins.has_hook("action.user.created") {
            let ev = json!({"user_id": uid, "name": name, "role": role, "by_admin": true, "actor_id": a.uid()});
            a.st.plugins.run_action("action.user.created", &a.st.db, &ev.to_string()).await;
        }
        a.redirect("/admin/users?m=created")
    } else {
        let Some(target) = repo::user_by_id(&a.st.db, id).await.ok().flatten() else {
            return not_found(a);
        };
        if id == a.uid() && (role != target.role || !activated) {
            return a.message_page("保存失败", "不能修改自己的角色或停用自己。");
        }
        if target.role == "admin" && role != "admin" {
            let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND activated = 1")
                .fetch_one(&a.st.db.pool)
                .await
                .unwrap_or(1);
            if n <= 1 {
                return a.message_page("保存失败", "至少保留一名启用的管理员。");
            }
        }
        let _ = repo::user_update(&a.st.db, id, &screen_name, &mail, &url, &tz, &role).await;
        let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?").bind(if activated { 1i64 } else { 0 }).bind(id).execute(&a.st.db.pool).await;
        let mut detail = format!("uid={id} role={role}");
        let mut changed: Vec<&str> = Vec::new();
        if target.role != role {
            changed.push("role");
        }
        if target.mail != mail {
            changed.push("email");
        }
        if target.screen_name != screen_name || target.url != url || target.timezone != tz {
            changed.push("profile");
        }
        if !pw.trim().is_empty() {
            if pw.len() < 10 || password_is_weak(&pw) {
                return a.message_page("保存失败", "新密码至少 10 位且不能是弱口令。");
            }
            let Ok(hash) = hash_password(&a.st, pw).await else {
                return a.message_page("保存失败", "密码哈希失败。");
            };
            let _ = repo::user_set_password(&a.st.db, id, &hash).await;
            let except = if id == a.uid() { a.sid_hash.clone() } else { None };
            let _ = repo::session_delete_user(&a.st.db, id, except.as_deref()).await;
            a.audit("user.password", &target.name, "管理员重置密码").await;
            detail.push_str(" + 重置密码");
            changed.push("password");
        }
        a.audit("user.update", &target.name, &detail).await;
        emit_user_updated(a, id, &changed).await;
        a.redirect("/admin/users?m=saved")
    }
}

pub(super) async fn user_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    if id == a.uid() {
        return a.message_page("操作失败", "不能删除当前登录的账号。");
    }
    let Some(target) = repo::user_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if target.role == "admin" {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND activated = 1")
            .fetch_one(&a.st.db.pool)
            .await
            .unwrap_or(1);
        if n <= 1 {
            return a.message_page("操作失败", "至少保留一名启用的管理员。");
        }
    }
    let _ = repo::user_delete(&a.st.db, id).await;
    let _ = repo::session_delete_user(&a.st.db, id, None).await;
    a.audit("user.delete", &target.name, &format!("uid={id}")).await;
    if a.st.plugins.has_hook("action.user.deleted") {
        let ev = json!({"user_id": id, "name": target.name, "actor_id": a.uid()});
        a.st.plugins.run_action("action.user.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.redirect("/admin/users?m=deleted")
}

// ---------------------------------------------------------------------------
// 主题
// ---------------------------------------------------------------------------

pub(super) async fn themes_page(a: &Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let site = a.st.site_opts();
    let active = site.theme();
    let list = a.st.themes.discover(&active);
    let total = list.len();
    let mut items = String::new();
    for t in &list {
        let badges = format!(
            "{}{}{}",
            if t.active { "<span class=\"tag ok\">当前启用</span>" } else { "" },
            if t.builtin { "<span class=\"tag\">内置</span>" } else { "<span class=\"tag\">用户上传</span>" },
            t.parent.as_ref().map(|p| format!("<span class=\"tag\">父主题 {}</span>", esc(p))).unwrap_or_default()
        );
        let mut ops = String::new();
        if !t.active {
            ops.push_str(&format!(
                "<form method=\"post\" action=\"/admin/themes/{slug}/activate\">{csrf}<button class=\"btn btn--primary btn--sm\" type=\"submit\">激活</button></form>",
                slug = esc(&t.slug),
                csrf = a.form_hidden()
            ));
        }
        ops.push_str(&format!(
            "<a class=\"btn btn--sm\" href=\"/admin/themes/{slug}/files\">编辑文件</a><a class=\"btn btn--sm\" href=\"/admin/themes/{slug}/settings\">主题设置</a>",
            slug = esc(&t.slug)
        ));
        if !t.builtin && !t.active && t.slug != "default" {
            ops.push_str(&format!(
                "<form method=\"post\" action=\"/admin/themes/{slug}/delete\">{csrf}<button class=\"btn btn--danger btn--sm\" type=\"submit\" data-confirm=\"确认删除主题 {name}？\">删除</button></form>",
                slug = esc(&t.slug),
                csrf = a.form_hidden(),
                name = esc(&t.name)
            ));
        }
        items.push_str(&format!(
            concat!(
                "<article class=\"theme-item{act}\">",
                "<div class=\"theme-mark\" aria-hidden=\"true\">{mark}</div>",
                "<div class=\"theme-main\"><h2 class=\"theme-name\">{name} <span class=\"slug\">{slug}</span></h2>",
                "<div class=\"theme-tags\">{badges}</div>",
                "<p class=\"theme-desc\">{desc}</p>",
                "<p class=\"theme-meta\">v{ver} · api {api} · {author}</p></div>",
                "<div class=\"theme-ops\">{ops}</div>",
                "</article>",
            ),
            act = if t.active { " is-active" } else { "" },
            mark = esc(&t.name.chars().next().map(|c| c.to_string()).unwrap_or_else(|| "T".to_string())),
            name = esc(&t.name),
            slug = esc(&t.slug),
            badges = badges,
            desc = if t.description.is_empty() { "（无描述）".to_string() } else { esc(&t.description) },
            ver = esc(&t.version),
            api = t.api,
            author = if t.author.is_empty() { "未署名".to_string() } else { esc(&t.author) },
            ops = ops
        ));
    }
    if items.is_empty() {
        items.push_str("<div class=\"empty\"><p class=\"empty-title\">还没有安装任何主题</p><p class=\"empty-hint\">在下方上传主题 zip，或确认 resources/themes/ 目录存在。</p></div>");
    }
    let body = format!(
        concat!(
            "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传主题（zip）</p>",
            "<p class=\"d\">zip 需在根目录或唯一子目录内包含 theme.toml；独立主题需含全部必需模板，子主题在 theme.toml 写 parent = \"父主题 slug\" 可只放差异文件（父主题需已安装，只允许一层继承）；上限 20MB、2000 个文件；拒绝符号链接与路径穿越。上传后位于 resources/themes/&lt;slug&gt;（安装根下），不会自动激活。</p></div>",
            "<form method=\"post\" action=\"/admin/themes/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\".zip,application/zip\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传主题</button></form></div>",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>已安装主题</h2><p class=\"sec-desc\">左侧色条标记当前启用主题；点「编辑文件」可在线改模板与静态资源，点「主题设置」修改主题声明在 theme.toml 里的可配置项。</p></div></div>",
            "<div class=\"index-list\">{items}</div>",
        ),
        csrf = a.form_hidden(),
        total = total,
        items = items,
    );
    a.admin_page("主题", "themes", &body)
}

async fn activate_theme(a: &mut Actx, slug: &str) -> Result<(), String> {
    a.st.themes.validate_for_activation(slug).map_err(|e| format!("{e:#}"))?;
    repo::opt_set(&a.st.db, "theme", slug).await.map_err(|e| e.to_string())?;
    let _ = a.st.bump_epoch().await;
    a.st.reload_theme().map_err(|e| format!("{e:#}"))?;
    Ok(())
}

pub(super) async fn theme_activate(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    if let Err(e) = activate_theme(a, slug).await {
        return a.message_page("激活失败", &e);
    }
    a.audit("theme.activate", slug, "激活主题并重建静态页").await;
    a.st
        .plugins
        .run_action("action.theme.activated", &a.st.db, &json!({"slug": slug}).to_string())
        .await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/themes?m=activated")
}

pub(super) async fn theme_delete(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let active = a.st.site_opts().theme();
    match a.st.themes.delete_theme(slug, &active) {
        Ok(()) => {
            a.audit("theme.delete", slug, "删除用户主题").await;
            if a.st.plugins.has_hook("action.theme.deleted") {
                let ev = json!({"slug": slug});
                a.st.plugins.run_action("action.theme.deleted", &a.st.db, &ev.to_string()).await;
            }
            a.redirect("/admin/themes?m=deleted")
        }
        Err(e) => a.message_page("删除失败", &format!("{e:#}")),
    }
}

pub(super) async fn theme_upload(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let parts = match parse_multipart(&a.headers, &a.body) {
        Ok(p) => p,
        Err(e) => return a.message_page("上传失败", &e),
    };
    let Some(file) = parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) else {
        return a.message_page("上传失败", "缺少 file 字段。");
    };
    match a.st.themes.import_zip(&file.data) {
        Ok(slug) => {
            a.audit("theme.upload", &slug, "zip 导入").await;
            if a.st.plugins.has_hook("action.theme.installed") {
                let version = a.st.themes.read_manifest(&slug).map(|m| m.version).unwrap_or_default();
                let ev = json!({"slug": slug, "version": version, "source": "upload"});
                a.st.plugins.run_action("action.theme.installed", &a.st.db, &ev.to_string()).await;
            }
            a.redirect("/admin/themes?m=uploaded_theme")
        }
        Err(e) => a.message_page("上传失败", &format!("{e:#}")),
    }
}

pub(super) async fn theme_files_page(a: &Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    if !a.st.themes.exists(slug) {
        return not_found(a);
    }
    let files = a.st.themes.list_files(slug).unwrap_or_default();
    let editable: Vec<_> = files.iter().filter(|f| f.editable).collect();
    let current = a
        .query
        .get("f")
        .cloned()
        .filter(|f| editable.iter().any(|x| &x.path == f))
        .or_else(|| {
            editable
                .iter()
                .find(|f| f.path == "layout.html")
                .or_else(|| editable.first())
                .map(|f| f.path.clone())
        })
        .unwrap_or_default();
    let content = if current.is_empty() {
        String::new()
    } else {
        a.st.themes.read_file(slug, &current).unwrap_or_default()
    };
    let mut list = String::new();
    for f in &editable {
        let cls = if f.path == current { "file-item active" } else { "file-item" };
        list.push_str(&format!(
            "<a class=\"{cls}\" href=\"/admin/themes/{slug}/files?f={furl}\"><span>{fname}</span><span class=\"muted small\">{kb:.1}KB</span></a>",
            cls = cls,
            slug = esc(slug),
            furl = esc(&percent_encoding::utf8_percent_encode(&f.path, percent_encoding::NON_ALPHANUMERIC).to_string()),
            fname = esc(&f.path),
            kb = f.size as f64 / 1024.0
        ));
    }
    let body = format!(
        concat!(
            "<div class=\"toolbar\"><p class=\"sec-desc\">主题 <code>{slug}</code>：白名单后缀 .html/.j2/.css/.js/.json/.svg，单文件 ≤256KB；保存前自动备份到 var/backups/theme/&lt;slug&gt;/&lt;时间戳&gt;/；内置主题与用户主题同在 resources/themes/，升级时保留你改过的文件。</p></div>",
            "<div class=\"file-editor\"><aside class=\"file-list\"><div class=\"file-list-head\">可编辑文件 · {count}</div>{list}</aside>",
            "<div class=\"file-main\"><form method=\"post\" action=\"/admin/themes/{slug}/files/save\">{csrf}<input type=\"hidden\" name=\"path\" value=\"{cur}\">",
            "<div class=\"file-bar\"><b class=\"mono\">{cur}</b><button class=\"btn btn--primary btn--sm\" type=\"submit\">保存文件</button></div>",
            "<textarea name=\"content\" class=\"code-editor\" rows=\"28\" spellcheck=\"false\">{content}</textarea></form></div></div>",
        ),
        slug = esc(slug),
        count = editable.len(),
        list = list,
        csrf = a.form_hidden(),
        cur = esc(&current),
        content = esc(&content),
    );
    a.admin_page(&format!("主题文件：{slug}"), "themes", &body)
}

pub(super) async fn theme_files_save(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let form = a.form();
    let path = a.f(&form, "path");
    let content = a.f(&form, "content");
    if let Err(e) = a.st.themes.save_file(slug, &path, &content) {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let active = a.st.site_opts().theme();
    if slug == &*active {
        let _ = a.st.reload_theme();
        let _ = a.st.bump_epoch().await;
        crate::static_pages::notify_dep_changed(&a.st, &format!("template:{path}"));
    }
    a.audit("theme.file.save", &format!("{slug}/{path}"), "在线保存模板/资源").await;
    let enc = percent_encoding::utf8_percent_encode(&path, percent_encoding::NON_ALPHANUMERIC).to_string();
    a.redirect(&format!("/admin/themes/{slug}/files?f={enc}&m=saved"))
}

fn theme_setting_input(key: &str, s: &pagella_theme::SettingDef, value: &str) -> String {
    let name = format!("s_{key}");
    let hint = if s.description.is_empty() {
        String::new()
    } else {
        format!("<span class=\"hint\">{}</span>", esc(&s.description))
    };
    let control = match s.kind.as_str() {
        "textarea" => format!("<textarea name=\"{name}\" rows=\"4\">{}</textarea>", esc(value)),
        "bool" => format!(
            "<select name=\"{name}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>",
            sel(value == "1" || value == "true"),
            sel(!(value == "1" || value == "true"))
        ),
        "select" => {
            let opts = s
                .options
                .iter()
                .map(|o| format!("<option value=\"{}\"{}>{}</option>", esc(&o.value), sel(o.value == value), esc(&o.label)))
                .collect::<String>();
            format!("<select name=\"{name}\">{opts}</select>")
        }
        "number" => format!("<input type=\"number\" name=\"{name}\" value=\"{}\">", esc(value)),
        "color" => format!("<input type=\"color\" name=\"{name}\" value=\"{}\">", esc(if value.is_empty() { "#000000" } else { value })),
        "url" => format!("<input type=\"url\" name=\"{name}\" value=\"{}\">", esc(value)),
        "image" => format!("<input name=\"{name}\" value=\"{}\" placeholder=\"/media/...\">", esc(value)),
        "order" => {
            // 多选 + 拖拽排序：value 存逗号分隔的已选值（按顺序）；已选项按保存顺序排前，其余未选项随后。
            let vals: Vec<String> = value
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            let mut ordered: Vec<&pagella_theme::SettingOption> = Vec::new();
            for v in &vals {
                if let Some(o) = s.options.iter().find(|o| &o.value == v) {
                    if !ordered.iter().any(|x| x.value == o.value) {
                        ordered.push(o);
                    }
                }
            }
            for o in &s.options {
                if !ordered.iter().any(|x| x.value == o.value) {
                    ordered.push(o);
                }
            }
            let mut rows = String::new();
            for o in ordered {
                let checked = vals.iter().any(|v| v == &o.value);
                rows.push_str(&format!(
                    "<div class=\"order-item\" draggable=\"true\" data-val=\"{v}\"><span class=\"order-grip\" aria-hidden=\"true\">⋮⋮</span><label><input type=\"checkbox\" value=\"{v}\"{ck}><span>{l}</span></label></div>",
                    v = esc(&o.value),
                    l = esc(&o.label),
                    ck = if checked { " checked" } else { "" }
                ));
            }
            format!(
                "<div class=\"order-list\" data-order-list><span class=\"hint\">勾选要显示的项；按住左侧「⋮⋮」拖动可调整顺序。</span><input type=\"hidden\" name=\"{name}\" value=\"{val}\" data-order-input>{rows}</div>",
                val = esc(&vals.join(","))
            )
        }
        _ => format!("<input name=\"{name}\" value=\"{}\">", esc(value)),
    };
    if s.kind == "order" {
        return format!("<div class=\"field\"><span class=\"fl\">{label}</span>{control}{hint}</div>", label = esc(&s.label), control = control, hint = hint);
    }
    format!("<label class=\"field\"><span class=\"fl\">{label}</span>{control}{hint}</label>", label = esc(&s.label), control = control, hint = hint)
}

pub(super) async fn theme_settings_page(a: &Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let manifest = match a.st.themes.read_manifest(slug) {
        Ok(m) => m,
        Err(e) => return a.message_page("无法读取主题", &format!("{e:#}")),
    };
    let site = a.st.site_opts();
    // 设置项沿目录链合并（父主题全部 + 子主题新增 / 同名覆盖）：子主题激活后也能调父主题的设置
    let defaults = a.st.themes.merged_setting_defaults(slug);
    let merged = a.st.themes.merged_settings(slug);
    let mut fields = String::new();
    for s in &merged {
        let opt_key = format!("theme.{slug}.{}", s.key);
        let val = site.map.get(&opt_key).cloned().unwrap_or_else(|| defaults.get(&s.key).cloned().unwrap_or_default());
        fields.push_str(&theme_setting_input(&s.key, s, &val));
    }
    let empty = fields.is_empty();
    if empty {
        fields.push_str("<div class=\"empty\"><p class=\"empty-title\">该主题没有可配置项</p><p class=\"empty-hint\">在 theme.toml 里声明 settings 后，这里会出现对应表单。</p></div>");
    }
    let actions = if empty {
        String::new()
    } else {
        "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存主题设置</button></div>".to_string()
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">{name} <span class=\"mono muted small\">{slug}</span></h2>",
            "<p class=\"sec-desc\">主题声明在 theme.toml 中的可配置项；保存后立即生效并重建静态页。</p></div></div>",
            "<form method=\"post\" action=\"/admin/themes/{slug}/settings/save\" class=\"form\">{csrf}<div class=\"field-grid\">{fields}</div>{actions}</form></div>",
        ),
        name = esc(&manifest.name),
        slug = esc(slug),
        csrf = a.form_hidden(),
        fields = fields,
        actions = actions,
    );
    a.admin_page(&format!("主题设置：{slug}"), "themes", &body)
}

pub(super) async fn theme_settings_save(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let _manifest = match a.st.themes.read_manifest(slug) {
        Ok(m) => m,
        Err(e) => return a.message_page("保存失败", &format!("{e:#}")),
    };
    let form = a.form();
    let merged = a.st.themes.merged_settings(slug);
    let mut pairs: Vec<(String, String)> = Vec::new();
    for s in &merged {
        let key = format!("s_{}", s.key);
        let val = form.get(&key).cloned().unwrap_or_else(|| {
            if s.kind == "bool" { "0".to_string() } else { String::new() }
        });
        pairs.push((format!("theme.{slug}.{}", s.key), val));
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    if slug == &*a.st.site_opts().theme() {
        let _ = a.st.reload_theme();
    }
    a.audit("theme.file.save", slug, "保存主题设置").await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect(&format!("/admin/themes/{slug}/settings?m=saved"))
}

// ---------------------------------------------------------------------------
// 插件
// ---------------------------------------------------------------------------

pub(super) async fn plugins_page(a: &Actx) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let list = a.st.plugins.list();
    let mut items = String::new();
    for p in &list {
        let runtime_tag = if p.runtime == "process" {
            if p.stream { "进程插件·常驻" } else { "进程插件" }
        } else {
            "原生内置"
        };
        let reason_tag = if p.runnable {
            String::new()
        } else {
            format!(
                "<span class=\"tag danger\" title=\"{}\">不可执行：{}</span>",
                esc(&p.reason),
                esc(&p.reason)
            )
        };
        let runtime_badge = format!("<span class=\"tag\">{runtime_tag}</span>");
        let badges = format!(
            "{}{}{}{}",
            if p.enabled && p.runnable { "<span class=\"tag ok\">已启用</span>" } else if p.enabled { "<span class=\"tag warn\">已启用但不可执行</span>" } else { "<span class=\"tag\">未启用</span>" },
            if p.builtin { "<span class=\"tag\">内置</span>" } else { "<span class=\"tag\">用户安装</span>" },
            runtime_badge,
            reason_tag
        );
        let hooks = if p.hooks.is_empty() {
            "<span class=\"mono small muted\">无</span>".to_string()
        } else {
            p.hooks.iter().map(|h| format!("<span class=\"chip\">{}</span>", esc(h))).collect::<Vec<_>>().join("")
        };
        let caps = if p.capabilities.is_empty() {
            "<span class=\"mono small muted\">无</span>".to_string()
        } else {
            p.capabilities.iter().map(|c| format!("<span class=\"chip\">{}</span>", esc(c))).collect::<Vec<_>>().join("")
        };
        let btn = if p.enabled { "停用" } else { "启用" };
        let cls = if p.enabled { " btn--danger" } else { " btn--primary" };
        let toggle = format!(
            "<form method=\"post\" action=\"/admin/plugins/{id}/toggle\">{csrf}<button class=\"btn btn--sm{cls}\" type=\"submit\">{btn}</button></form>",
            id = esc(&p.id),
            csrf = a.form_hidden(),
            btn = btn,
            cls = cls
        );
        let del = if p.builtin {
            String::new()
        } else {
            format!(
                "<form method=\"post\" action=\"/admin/plugins/{id}/delete\">{csrf}<button class=\"btn btn--ghost btn--sm\" type=\"submit\" data-confirm=\"确认删除插件 {name}？插件目录会被移除，设置保留在 options 中。\">删除</button></form>",
                id = esc(&p.id),
                name = esc(&p.name),
                csrf = a.form_hidden()
            )
        };
        items.push_str(&format!(
            concat!(
                "<article class=\"plugin-item{on}\">",
                "<div class=\"pi-head\"><h2>{name} <span class=\"mono\">{id} v{ver}</span></h2><div>{badges}</div></div>",
                "<p class=\"pi-desc\">{desc}<span class=\"pi-author\">作者：{author}</span></p>",
                "<dl class=\"chips\"><dt>钩子</dt><dd>{hooks}</dd><dt>权限</dt><dd>{caps}</dd></dl>",
                "<div class=\"pi-ops\">{toggle}<a class=\"btn btn--sm\" href=\"/admin/plugins/{id}\">设置 / 日志 / 扩展页</a>{del}</div>",
                "</article>",
            ),
            on = if p.enabled && p.runnable { " is-on" } else { "" },
            name = esc(&p.name),
            id = esc(&p.id),
            ver = esc(&p.version),
            badges = badges,
            desc = if p.description.is_empty() { "（无描述）".to_string() } else { esc(&p.description) },
            author = if p.author.is_empty() { "未署名".to_string() } else { esc(&p.author) },
            hooks = hooks,
            caps = caps,
            toggle = toggle,
            del = del,
        ));
    }
    if items.is_empty() {
        items.push_str("<div class=\"empty\"><p class=\"empty-title\">未发现插件</p><p class=\"empty-hint\">内置插件与用户插件均位于 resources/plugins/。</p></div>");
    }
    let body = format!(
        concat!(
            "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传插件（zip）</p>",
            "<p class=\"d\">zip 需在根目录或唯一子目录内包含 plugin.toml；禁止与内置插件同 id；不覆盖已安装插件。上传后位于 resources/plugins/&lt;id&gt;，不自动启用。第三方插件使用外部进程运行时：entry 为 .py / .js / .php / .sh / 可执行文件（服务器需装对应运行时），按 JSON 协议（见 docs/plugin-dev.md）与宿主通信，默认 2000ms 超时。清单写 stream = true 时使用常驻工作进程（逐行 JSON 复用进程，可回调宿主 kv/http/mail，空闲 120 秒回收，最多 4 个并发进程）；缺省则每次钩子调用启动一次子进程。entry 为 .wasm 或 runtime=\"wasm\" 的插件会被列出但不可执行。注意：进程插件以服务器用户权限运行，无沙箱，仅安装可信来源的插件。</p></div>",
            "<form method=\"post\" action=\"/admin/plugins/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\".zip,application/zip\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传插件</button></form></div>",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>已安装插件</h2><p class=\"sec-desc\">左侧色条标记已启用的可执行插件；启停或改设置后会自动重放内容并重建静态页。</p></div></div>",
            "<div class=\"index-list\">{items}</div>",
        ),
        csrf = a.form_hidden(),
        total = list.len(),
        items = items,
    );
    a.admin_page("插件", "plugins", &body)
}

pub(super) async fn plugin_upload(a: &mut Actx) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let parts = match parse_multipart(&a.headers, &a.body) {
        Ok(p) => p,
        Err(e) => return a.message_page("上传失败", &e),
    };
    let Some(file) = parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) else {
        return a.message_page("上传失败", "缺少 file 字段。");
    };
    match a.st.plugins.import_zip(&file.data) {
        Ok(id) => {
            a.audit("plugin.upload", &id, "zip 导入").await;
            let _ = a.st.reload_plugins().await;
            let _ = a.st.bump_epoch().await;
            a.redirect("/admin/plugins?m=plugin_uploaded")
        }
        Err(e) => a.message_page("上传失败", &format!("{e:#}")),
    }
}

pub(super) async fn plugin_delete(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    if p.builtin {
        return a.message_page("删除失败", "内置插件不可删除。");
    }
    let write_before = has_write_path_filter(&a.st);
    match a.st.plugins.uninstall_plugin(id, &a.st.db).await {
        Ok(()) => {
            let _ = a.st.reload_plugins().await;
            let _ = a.st.bump_epoch().await;
            a.audit("plugin.uninstall", id, "卸载用户插件（生命周期钩子 / 任务取消 / 设置清理）").await;
            if write_before || has_write_path_filter(&a.st) {
                spawn_plugin_change_rebuild(&a.st);
            } else {
                let _ = crate::static_pages::rotate_to_old(&a.st);
                a.st.spawn_static_rebuild();
            }
            a.redirect("/admin/plugins?m=deleted")
        }
        Err(e) => a.message_page("删除失败", &format!("{e:#}")),
    }
}

/// 插件扩展页路由：`/admin/ext/{plugin_id}/{path}`（`admin.page` 钩子）。
/// 输入 `{method, path, query, body, user_id}`；插件返回 `{status, content-type, body}` 或直接返回 HTML。
pub(super) async fn plugin_admin_ext(a: &mut Actx, id: &str, rest: &[&str]) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权访问插件扩展页");
    }
    let path = format!("/{}", rest.join("/"));
    let query: serde_json::Map<String, serde_json::Value> = a
        .query
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    let input = json!({
        "method": a.method.as_str(),
        "path": path,
        "query": query,
        "body": String::from_utf8_lossy(&a.body).to_string(),
        "user_id": a.uid(),
    })
    .to_string();
    let Some(out) = a.st.plugins.admin_page(id, &a.st.db, &input).await else {
        return a.message_page(
            "插件扩展页",
            "插件不存在、未启用、未声明 admin_page 权限，或没有返回内容。",
        );
    };
    if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(&out) {
        if let Some(loc) = m.get("redirect").and_then(|v| v.as_str()) {
            if loc.starts_with("/admin/") && !loc.contains("//") && !loc.contains('\\') {
                return a.redirect(loc);
            }
        }
    }
    let (status, ct, body) = match serde_json::from_str::<serde_json::Value>(&out) {
        Ok(serde_json::Value::Object(m)) => {
            let status = m.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
            let ct = m
                .get("content-type")
                .and_then(|v| v.as_str())
                .unwrap_or("text/html; charset=utf-8")
                .to_string();
            let body = m
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            (StatusCode::from_u16(status).unwrap_or(StatusCode::OK), ct, body)
        }
        _ => (
            StatusCode::OK,
            "text/html; charset=utf-8".to_string(),
            out,
        ),
    };
    let resp = axum::response::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, "no-store")
        .header("content-security-policy", crate::http_util::csp_with_nonce(&a.nonce))
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(super) async fn plugin_detail_page(a: &Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let saved = repo::opt_all(&a.st.db).await.unwrap_or_default();
    let mut fields = String::new();
    for s in &p.settings {
        let k = esc(&s.key);
        let cur = saved
            .get(&format!("plugin.{id}.setting.{}", s.key))
            .cloned()
            .unwrap_or_else(|| s.default_string());
        let control = match s.kind.as_str() {
            "textarea" => format!("<textarea name=\"s_{k}\" rows=\"3\">{}</textarea>", esc(&cur)),
            "bool" => format!("<select name=\"s_{k}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>", sel(cur == "1"), sel(cur != "1")),
            "select" => {
                let opts = s.options.iter().map(|o| format!("<option value=\"{}\"{}>{}</option>", esc(&o.value), sel(o.value == cur), esc(&o.label))).collect::<String>();
                format!("<select name=\"s_{k}\">{opts}</select>")
            }
            "number" => format!("<input type=\"number\" name=\"s_{k}\" value=\"{}\">", esc(&cur)),
            _ => format!("<input name=\"s_{k}\" value=\"{}\">", esc(&cur)),
        };
        fields.push_str(&format!(
            "<label class=\"field\"><span class=\"fl\">{label}</span>{control}</label>",
            label = esc(&s.label),
            control = control
        ));
    }
    let settings_form = if p.settings.is_empty() {
        "<div class=\"empty\"><p class=\"empty-title\">该插件没有可配置项</p><p class=\"empty-hint\">插件清单中没有声明 settings。</p></div>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"/admin/plugins/{id}/settings/save\" class=\"form\">{csrf}<div class=\"field-grid\">{fields}</div><div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存插件设置</button></div></form>",
            id = esc(&p.id),
            csrf = a.form_hidden(),
            fields = fields
        )
    };
    // admin.page 扩展片段
    let admin_html = if p.hooks.iter().any(|h| h == "admin.page") {
        if p.enabled && p.runnable {
            a.st
                .plugins
                .admin_page(&p.id, &a.st.db, "")
                .await
                .unwrap_or_else(|| "<p class=\"hint\">插件未返回内容。</p>".to_string())
        } else {
            "<p class=\"hint\">插件未启用或不可执行。</p>".to_string()
        }
    } else {
        String::new()
    };
    // 日志尾部
    let log_path = a.st.plugins.log_path(&p.id);
    let log = std::fs::read_to_string(&log_path)
        .map(|s| {
            let lines: Vec<&str> = s.lines().collect();
            let start = lines.len().saturating_sub(50);
            lines[start..].join("\n")
        })
        .unwrap_or_default();
    let log_show = if log.trim().is_empty() {
        "<p class=\"hint\">暂无日志输出。</p>".to_string()
    } else {
        format!("<pre class=\"log-codes\">{}</pre>", esc(&log))
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\">",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">{name} <span class=\"mono muted small\">{id}</span></h2>",
            "<p class=\"sec-desc\">{desc}</p></div></div>",
            "<dl class=\"kv\"><dt>目录</dt><dd>{dir}</dd><dt>入口</dt><dd>{entry}</dd><dt>可执行</dt><dd>{run}</dd></dl>{admin_html}</section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">插件设置</h2></div></div>{settings_form}</section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">插件日志（最近 50 行）</h2>",
            "<p class=\"sec-desc\">日志文件：<code>{logp}</code>（环形 {ring} 行）</p></div></div>{log_show}</section>",
            "</div>",
        ),
        name = esc(&p.name),
        id = esc(&p.id),
        desc = if p.description.is_empty() { "（无描述）".to_string() } else { esc(&p.description) },
        dir = esc(&p.dir),
        entry = esc(if p.entry.is_empty() { "（无）" } else { &p.entry }),
        run = if p.runnable {
            if p.runtime == "process" {
                if p.stream {
                    "是（外部进程·常驻：stream = true，逐行 JSON 复用工作进程，可回调宿主）".to_string()
                } else {
                    "是（外部进程：每次钩子调用启动一次子进程；清单写 stream = true 可改用常驻进程）".to_string()
                }
            } else {
                "是（内置原生处理器，进程内调用，零子进程开销）".to_string()
            }
        } else {
            format!("否（{}：{}）", if p.runtime == "native" { "原生" } else { "进程" }, p.reason)
        },
        admin_html = admin_html,
        settings_form = settings_form,
        logp = esc(&log_path.display().to_string()),
        ring = pagella_plugin::LOG_RING,
        log_show = log_show,
    );
    a.admin_page(&format!("插件：{}", p.name), "plugins", &body)
}

// ---------------------------------------------------------------------------
// 写路径过滤器重放（插件启停 / 设置保存 / 删除后的统一收尾）
// ---------------------------------------------------------------------------

/// 当前启用插件里是否存在写路径过滤器（filter.title / filter.content / filter.excerpt）。
pub(crate) fn has_write_path_filter(st: &AppState) -> bool {
    st.plugins.list().iter().any(|p| {
        p.enabled
            && p.hooks
                .iter()
                .any(|h| matches!(h.as_str(), "filter.title" | "filter.content" | "filter.excerpt"))
    })
}

/// 按当前启用插件链重放写路径过滤器，写回 contents 的派生列（title/html/html_hash/excerpt），
/// 不改 modified_at / text / title_raw。title 输入始终取 title_raw（缺省回退 title），避免二次过滤叠加。
/// 返回已更新的内容条数。
async fn rerender_all_contents(st: &Arc<AppState>) -> usize {
    let rows = match repo::content_all_for_rebuild(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("写路径过滤器重放：读取内容失败：{e:#}");
            return 0;
        }
    };
    let plugin_ids = st.plugins.content_filter_ids();
    let mut n = 0usize;
    for r in rows {
        let title_src = if r.title_raw.is_empty() { r.title.clone() } else { r.title_raw.clone() };
        let title_arg = json!({"post_id": r.id, "title": title_src}).to_string();
        let title_out = st.plugins.run_filter("filter.title", &st.db, &title_arg).await;
        let title = pagella_plugin::filter_field(&title_out, "title").unwrap_or_else(|| title_src.clone());
        let rendered = render_markdown(&r.text);
        let content_arg = json!({"post_id": r.id, "html": rendered.html}).to_string();
        let content_out = st.plugins.run_filter("filter.content", &st.db, &content_arg).await;
        // 审计 #6 补漏：重放路径与保存路径一致，插件输出写回前二次清洗。
        let html = sanitize(&pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone()));
        let excerpt_raw = excerpt_from_html(&html, 150);
        let excerpt_arg = json!({"post_id": r.id, "excerpt": excerpt_raw}).to_string();
        let excerpt_out = st.plugins.run_filter("filter.excerpt", &st.db, &excerpt_arg).await;
        let excerpt = pagella_plugin::filter_field(&excerpt_out, "excerpt").unwrap_or(excerpt_raw);
        let hh = html_hash(&r.text, &plugin_ids);
        match repo::content_update_derived(&st.db, r.id, &title, &html, &hh, &excerpt).await {
            Ok(()) => n += 1,
            Err(e) => tracing::warn!("写路径过滤器重放：写入内容 {} 失败：{e:#}", r.id),
        }
    }
    n
}

/// 插件变更后的统一收尾（后台）：重放写路径过滤器 → 失效页面缓存 → 静态页重建。
/// 顺序固定：静态页必须落在内容更新之后，否则会落盘旧内容。
/// 审计 #7：重建尾段走静态队列（`spawn_static_rebuild` 独立线程 + 防抖），
/// 不再在 async 任务里直跑 `rebuild_all` 占住 runtime worker 做全量渲染/压缩。
pub(crate) fn spawn_plugin_change_rebuild(st: &Arc<AppState>) {
    let st = st.clone();
    tokio::spawn(async move {
        let n = rerender_all_contents(&st).await;
        if n > 0 {
            tracing::info!("写路径过滤器重放完成：{n} 条内容");
            let _ = st.bump_epoch().await;
        }
        let _ = crate::static_pages::rotate_to_old(&st);
        st.spawn_static_rebuild();
    });
}

pub(super) async fn plugin_toggle(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let write_before = has_write_path_filter(&a.st);
    let new_val = if p.enabled { "0" } else { "1" };
    let key = format!("plugin.{id}.enabled");
    if new_val == "0" {
        // 先触发 lifecycle.deactivate（此刻插件仍启用），再写停用标记并重载
        let _ = a
            .st
            .plugins
            .run_action("lifecycle.deactivate", &a.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if let Err(e) = repo::opt_set(&a.st.db, &key, new_val).await {
        return a.message_page("操作失败", &format!("{e:#}"));
    }
    let _ = a.st.reload_plugins().await;
    let _ = a.st.bump_epoch().await;
    a.audit(if new_val == "1" { "plugin.enable" } else { "plugin.disable" }, id, "").await;
    if new_val == "1" {
        let _ = a
            .st
            .plugins
            .run_action("lifecycle.activate", &a.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if write_before || has_write_path_filter(&a.st) {
        // 涉及内容过滤器：后台按当前启用链重放全部内容，再重建静态页（启用/停用即对已有文章生效）
        spawn_plugin_change_rebuild(&a.st);
    } else {
        let _ = crate::static_pages::rotate_to_old(&a.st);
        a.st.spawn_static_rebuild();
    }
    a.redirect(&format!("/admin/plugins?m={}", if new_val == "1" { "enabled" } else { "disabled" }))
}

pub(super) async fn plugin_settings_save(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let form = a.form();
    let mut pairs: Vec<(String, String)> = Vec::new();
    for s in &p.settings {
        let key = format!("s_{}", s.key);
        let val = form.get(&key).cloned().unwrap_or_else(|| if s.kind == "bool" { "0".to_string() } else { String::new() });
        pairs.push((format!("plugin.{id}.setting.{}", s.key), val));
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.reload_plugins().await;
    let _ = a.st.bump_epoch().await;
    a.audit("plugin.settings", id, "更新插件设置").await;
    if has_write_path_filter(&a.st) {
        // 设置可能改变过滤行为：后台重放写路径过滤器并重建静态页
        spawn_plugin_change_rebuild(&a.st);
    }
    a.redirect(&format!("/admin/plugins/{id}?m=saved"))
}

// ---------------------------------------------------------------------------
// 站点设置
// ---------------------------------------------------------------------------

pub(super) async fn options_page(a: &Actx) -> Response {
    if !a.can("options") {
        return a.forbidden("当前角色无权修改站点设置");
    }
    let s = a.st.site_opts();
    let perma_val = s.get_or("permalink_pattern", "/{slug}/");
    let perma_presets: String = pagella_core::permalink::PATTERN_PRESETS
        .iter()
        .map(|p| format!("<option value=\"{p}\"></option>"))
        .collect();
    let yn = |name: &str, val: bool| -> String {
        format!(
            "<select name=\"{name}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>",
            sel(val),
            sel(!val)
        )
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\"><form method=\"post\" action=\"/admin/options/save\" class=\"form\">{csrf}",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">01</span>站点身份</h2>",
            "<p class=\"sec-desc\">站点名称、地址与基础元信息，用于页面标题、Feed、Sitemap 与绝对链接。</p></div></div>",
            "<div class=\"field-grid\">",
            "<label class=\"field\"><span class=\"fl\">站点名称</span><input name=\"site_name\" value=\"{sn}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">站点 URL</span><input name=\"site_url\" value=\"{su}\" placeholder=\"https://example.com\"><span class=\"hint\">用于 Feed / Sitemap / 绝对链接</span></label>",
            "<label class=\"field span2\"><span class=\"fl\">站点描述</span><input name=\"site_description\" value=\"{sd}\"></label>",
            "<label class=\"field span2\"><span class=\"fl\">副标题（tagline）</span><input name=\"site_tagline\" value=\"{st}\" placeholder=\"分享卡片与 RSS 在站点描述为空时的回退；留空则沿用站点描述\"></label>",
            "<label class=\"field span2\"><span class=\"fl\">关键词</span><input name=\"site_keywords\" value=\"{sk}\"><span class=\"hint\">逗号分隔</span></label>",
            "<label class=\"field\"><span class=\"fl\">站点时区（IANA）</span><input name=\"site_timezone\" value=\"{tz}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">语言 locale</span><input name=\"locale\" value=\"{loc}\"><span class=\"hint\">固定值：zh-CN / en</span></label>",
            "</div></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">02</span>内容与评论</h2>",
            "<p class=\"sec-desc\">永久链接模板、分页与评论审核策略。</p></div></div>",
            "<div class=\"field-grid\">",
            "<label class=\"field span2\"><span class=\"fl\">文章永久链接规则</span><input name=\"permalink_pattern\" value=\"{perma}\" list=\"perma-presets\" required autocomplete=\"off\"><datalist id=\"perma-presets\">{perma_presets}</datalist><span class=\"hint\">可用变量 {{slug}}、{{id}}、{{year}} / {{month}} / {{day}}、{{category}}；须以 / 或 .html 结尾，且至少含 {{slug}} 或 {{id}}</span></label>",
            "<label class=\"field\"><span class=\"fl\">每页文章数</span><input type=\"number\" name=\"posts_per_page\" min=\"1\" max=\"100\" value=\"{ppp}\"></label>",
            "<label class=\"field\"><span class=\"fl\">每页评论数</span><input type=\"number\" name=\"comments_per_page\" min=\"1\" max=\"200\" value=\"{cpp}\"></label>",
            "<label class=\"field\"><span class=\"fl\">评论需要审核</span>{ynr}</label>",
            "<label class=\"field\"><span class=\"fl\">评论间隔（秒）</span><input type=\"number\" name=\"comment_interval_sec\" min=\"0\" max=\"3600\" value=\"{ci}\"></label>",
            "<label class=\"field\"><span class=\"fl\">单条评论最多链接数</span><input type=\"number\" name=\"comment_link_limit\" min=\"0\" max=\"100\" value=\"{cll}\"></label>",
            "<label class=\"field\"><span class=\"fl\">搜索最小长度</span><input type=\"number\" name=\"search_min_len\" min=\"1\" max=\"10\" value=\"{sml}\"></label>",
            "<label class=\"field\"><span class=\"fl\">Feed 条数</span><input type=\"number\" name=\"rss_items\" min=\"1\" max=\"100\" value=\"{rss}\"></label>",
            "<label class=\"field\"><span class=\"fl\">Sitemap</span>{yns}</label>",
            "<label class=\"field\"><span class=\"fl\">维护模式</span>{ynm}</label>",
            "</div></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">03</span>说明</h2></div></div>",
            "<p class=\"hint\">勾选「维护模式」后公开站点返回 503 维护页；静态落盘目录会被改名为 <code>static.off.&lt;时间戳&gt;</code>，关闭后恢复并重建。语言固定值：<code>zh-CN</code> / <code>en</code>。</p>",
            "<p class=\"hint\">永久链接模板须以 <code>/</code> 结尾（目录式，如 <code>/2026/03/hello/</code>）或以 <code>.html</code> 结尾（文件式，如 <code>/tech/hello.html</code>）；首段不能占用保留前缀（<code>admin</code>、<code>assets</code>、<code>category</code>、<code>tag</code>、<code>page</code>、<code>archives</code> 等）。页面（page）不受模板影响，固定为 <code>/别名/</code>；单篇内容可在编辑页填「自定义链接」覆盖模板与规则。</p>",
            "</section>",
            "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存设置</button></div></form></div>",
        ),
        csrf = a.form_hidden(),
        sn = esc(&s.get_or("site_name", "Pagella")),
        su = esc(&s.get_or("site_url", &a.st.cfg.server.public_url)),
        sd = esc(&s.get_or("site_description", "")),
        st = esc(&s.get_or("site_tagline", "")),
        sk = esc(&s.get_or("site_keywords", "")),
        tz = esc(&s.tz_name()),
        loc = esc(&s.get_or("locale", "zh-CN")),
        perma = esc(&perma_val),
        perma_presets = perma_presets,
        ppp = s.int("posts_per_page", 10),
        cpp = s.int("comments_per_page", 20),
        ynr = yn("comment_need_review", s.bool("comment_need_review", false)).replace("{name}", "comment_need_review"),
        ci = s.int("comment_interval_sec", 30),
        cll = s.int("comment_link_limit", 5),
        sml = s.int("search_min_len", 2),
        rss = s.int("rss_items", 20),
        yns = yn("sitemap_enabled", s.bool("sitemap_enabled", true)).replace("{name}", "sitemap_enabled"),
        ynm = yn("maintenance_mode", s.bool("maintenance_mode", false)).replace("{name}", "maintenance_mode"),
    );
    a.admin_page("站点设置", "options", &body)
}

pub(super) async fn options_save(a: &mut Actx) -> Response {
    if !a.can("options") {
        return a.forbidden("当前角色无权修改站点设置");
    }
    let form = a.form();
    let old = a.st.site_opts();
    let tz = a.f(&form, "site_timezone").trim().to_string();
    if tz_parse(&tz).is_err() {
        return a.message_page("保存失败", "站点时区非法：需要 IANA 名称，如 Asia/Shanghai。");
    }
    let url = a.f(&form, "site_url").trim().trim_end_matches('/').to_string();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        return a.message_page("保存失败", "站点 URL 需以 http:// 或 https:// 开头。");
    }
    let perma_in = a.f(&form, "permalink_pattern");
    let perma = if perma_in.trim().is_empty() {
        "/{slug}/".to_string()
    } else {
        match pagella_core::permalink::validate_permalink_pattern(&perma_in) {
            Ok(v) => v,
            Err(e) => return a.message_page("保存失败", &format!("永久链接模板不合法：{e}")),
        }
    };
    let int_in = |key: &str, def: i64, min: i64, max: i64| -> i64 {
        form.get(key).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(def).clamp(min, max)
    };
    let yn = |key: &str| -> String { if form.get(key).map(|s| s.as_str()) == Some("1") { "1".to_string() } else { "0".to_string() } };
    let pairs: Vec<(String, String)> = vec![
        ("site_name".into(), a.f(&form, "site_name").trim().to_string()),
        ("site_url".into(), url),
        ("site_description".into(), a.f(&form, "site_description").trim().to_string()),
        ("site_tagline".into(), a.f(&form, "site_tagline").trim().to_string()),
        ("site_keywords".into(), a.f(&form, "site_keywords").trim().to_string()),
        ("site_timezone".into(), tz),
        ("locale".into(), if a.f(&form, "locale").trim().is_empty() { "zh-CN".into() } else { a.f(&form, "locale").trim().to_string() }),
        ("permalink_pattern".into(), perma),
        ("posts_per_page".into(), int_in("posts_per_page", 10, 1, 100).to_string()),
        ("comments_per_page".into(), int_in("comments_per_page", 20, 1, 200).to_string()),
        ("comment_need_review".into(), yn("comment_need_review")),
        ("comment_interval_sec".into(), int_in("comment_interval_sec", 30, 0, 3600).to_string()),
        ("comment_link_limit".into(), int_in("comment_link_limit", 5, 0, 100).to_string()),
        ("search_min_len".into(), int_in("search_min_len", 2, 1, 10).to_string()),
        ("rss_items".into(), int_in("rss_items", 20, 1, 100).to_string()),
        ("sitemap_enabled".into(), yn("sitemap_enabled")),
        ("maintenance_mode".into(), yn("maintenance_mode")),
    ];
    if pairs[0].1.is_empty() {
        return a.message_page("保存失败", "站点名称不能为空。");
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    let new = a.st.refresh_site().await.unwrap_or_else(|_| (*old).clone());
    a.audit("options.update", "options", "保存站点设置").await;
    let was_maint = old.bool("maintenance_mode", false);
    let is_maint = new.bool("maintenance_mode", false);
    if is_maint && !was_maint {
        if let Err(e) = crate::static_pages::rotate_to_off(&a.st) {
            tracing::warn!("维护模式切换静态目录失败: {e:#}");
        }
    } else if !is_maint {
        if was_maint {
            crate::static_pages::remove_off(&a.st);
        }
        let _ = crate::static_pages::rotate_to_old(&a.st);
        a.st.spawn_static_rebuild();
    }
    a.redirect("/admin/options?m=saved")
}

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

pub(crate) fn list_backups(st: &AppState) -> Vec<(String, u64, i64)> {
    let mut v: Vec<(String, u64, i64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&st.backups_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("db") {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let meta = ent.metadata().ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let mtime = meta
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    v.push((name.to_string(), size, mtime));
                }
            }
        }
    }
    v.sort_by_key(|x| std::cmp::Reverse(x.2));
    v
}

pub(crate) fn valid_backup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name.ends_with(".db")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        && !name.contains("..")
}

pub(super) async fn tools_page(a: &Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let backups = list_backups(&a.st);
    let tz = a.tz();
    let mut rows = String::new();
    for (idx, (name, size, mtime)) in backups.iter().enumerate() {
        let dl = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
        rows.push_str(&format!(
            "<tr><td class=\"mono\">{name}</td><td class=\"mono\">{kb:.0} KB</td><td class=\"mono\">{time}</td><td class=\"col-ops\"><div class=\"actions\"><a class=\"btn btn--ghost btn--sm\" href=\"/admin/tools/backup/{dl}\">下载</a><button class=\"link\" type=\"submit\" form=\"rs-{idx}\">恢复此备份</button></div></td></tr>",
            name = esc(name),
            kb = *size as f64 / 1024.0,
            time = esc(&fmt_dt(*mtime, &tz, "%Y-%m-%d %H:%M:%S")),
            dl = dl,
            idx = idx,
        ));
    }
    // 恢复表单（独立、非嵌套）
    let mut forms = String::new();
    for (idx, (name, _, _)) in backups.iter().enumerate() {
        forms.push_str(&format!(
            "<form id=\"rs-{idx}\" method=\"post\" action=\"/admin/tools/restore\" class=\"hidden\">{csrf}<input type=\"hidden\" name=\"name\" value=\"{name}\"></form>",
            csrf = a.form_hidden(),
            name = esc(name)
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"4\" class=\"empty-cell\">暂无备份</td></tr>");
    }
    let static_info = {
        let parent = a.st.static_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut names: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&parent) {
            for e in rd.flatten() {
                if let Ok(n) = e.file_name().into_string() {
                    if n.starts_with("static") {
                        names.push(n);
                    }
                }
            }
        }
        names.sort();
        names.join("、")
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\">",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">01</span>备份与恢复</h2>",
            "<p class=\"sec-desc\">备份使用 SQLite <code>VACUUM INTO</code>（一致性快照）。恢复前会自动再备份当前库为 <code>pre-restore-*.db</code>；恢复后在事务内整表覆盖并清空全部会话（当前会话保留）。</p></div></div>",
            "<div class=\"task-list\">",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">立即备份</p><p class=\"task-desc\">生成一份数据库快照，保存到数据目录的 backups/。</p></div><form method=\"post\" action=\"/admin/tools/backup\">{csrf}<button class=\"btn btn--primary btn--sm\" type=\"submit\">立即备份</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">导出 JSON</p><p class=\"task-desc\">把全部内容、分类、评论与设置导出为一个 JSON 文件，可再次导入。</p></div><a class=\"btn btn--sm\" href=\"/admin/tools/export\">导出 JSON</a></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">清缓存并重建静态页</p><p class=\"task-desc\">若启用了写路径过滤器插件（filter.title/content/excerpt），先按当前插件链重放全部内容，再重建静态页。</p></div><form method=\"post\" action=\"/admin/tools/rebuild\">{csrf}<button class=\"btn btn--sm\" type=\"submit\" title=\"若启用了写路径过滤器插件（filter.title/content/excerpt），先按当前插件链重放全部内容，再重建静态页\">清缓存并重建静态页</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">仅清缓存</p><p class=\"task-desc\">只清空内存缓存，不重建静态页。</p></div><form method=\"post\" action=\"/admin/tools/flush\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">仅清缓存</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">检查更新</p><p class=\"task-desc\">查询最新发布版本并与当前版本对比。</p></div><form method=\"post\" action=\"/admin/tools/check-update\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">检查更新</button></form></div>",
            "</div>",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{bc}</span>现有备份</h2></div></div>",
            "<div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>文件名</th><th>大小</th><th>时间</th><th class=\"col-ops\">操作</th></tr></thead><tbody>{rows}</tbody></table></div></div>",
            "<p class=\"hint\">数据目录下的 static 相关目录：{si}</p></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">02</span>导入内容</h2>",
            "<p class=\"sec-desc\">上传文件或粘贴文本，系统会自动识别来源：<b>Pagella 导出 JSON</b>、<b>WordPress WXR（.xml）</b>、<b>Typecho .dat 备份</b>或 <b>Markdown（带 front-matter）</b>。内容按 (类型, slug) 去重跳过；正文用当前渲染管线重新渲染；分类/标签按名称合并；评论按文章映射并保留回复层级。单次上限 {maxmb} MB；命令行批量导入（目录/文件）请用 <code>pagella import &lt;路径&gt;</code>。</p></div></div>",
            "<form method=\"post\" action=\"/admin/tools/import\" enctype=\"multipart/form-data\" class=\"import-form\">{csrf}",
            "<label class=\"field\"><span class=\"fl\">选择文件</span><span class=\"hint\">.json / .xml / .dat / .md / .txt</span><input type=\"file\" name=\"file\" accept=\".json,.xml,.dat,.md,.markdown,.txt,application/json,text/xml,text/markdown\"></label>",
            "<div class=\"or-line\">或粘贴文本（选了文件时以文件为准）</div>",
            "<textarea name=\"data\" rows=\"10\" class=\"code-editor\" placeholder=\"粘贴 Pagella JSON / WordPress WXR / Typecho .dat / Markdown 文本\"></textarea>",
            "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\" data-confirm=\"确认导入？已存在的同 slug 内容会被跳过。\">导入</button></div></form>",
            "</section></div>{forms}",
        ),
        csrf = a.form_hidden(),
        bc = backups.len(),
        rows = rows,
        si = esc(&static_info),
        forms = forms,
        maxmb = a.st.cfg.server.max_body_mb,
    );
    a.admin_page("工具", "tools", &body)
}

pub(super) async fn tools_backup(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let path = a.st.backups_dir.join(format!("blog-{}.db", now()));
    match a.st.db.backup_to(&path).await {
        Ok(()) => {
            a.audit("backup.create", path.file_name().and_then(|s| s.to_str()).unwrap_or(""), "VACUUM INTO").await;
            let _ = pagella_core::util::prune_backups(&a.st.backups_dir, 14);
            a.redirect("/admin/tools?m=backup")
        }
        Err(e) => a.message_page("备份失败", &format!("{e:#}")),
    }
}

pub(super) async fn tools_download(a: &Actx, name: &str) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权下载备份");
    }
    if !valid_backup_name(name) {
        return not_found(a);
    }
    let path = a.st.backups_dir.join(name);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return not_found(a);
    };
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(crate) async fn restore_from(st: &AppState, src: &std::path::Path) -> Result<(), String> {
    let _guard = st.db.write().await;
    let mut conn = st.db.pool.acquire().await.map_err(|e| e.to_string())?;
    let src_str = src.display().to_string();
    sqlx::query("ATTACH DATABASE ? AS bak")
        .bind(&src_str)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("附加备份库失败：{e}"))?;
    // 旧版备份缺新表时跳过对应表的拷贝（现有表已随下面 DELETE 清空）：
    // schema ≤ 3 无 api_tokens；schema ≤ 4 无 content_fields / content_revisions。
    let bak_has_tokens = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'api_tokens'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    let bak_has_fields = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'content_fields'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    let bak_has_revisions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'content_revisions'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("开启事务失败：{e}"))?;
    let mut res: Result<(), String> = Ok(());
    for t in [
        "content_fields",
        "content_revisions",
        "comments",
        "relationships",
        "contents",
        "metas",
        "user_recovery_codes",
        "sessions",
        "audit_log",
        "plugin_kv",
        "media",
        "api_tokens",
        "users",
        "options",
    ] {
        if let Err(e) = sqlx::query(&format!("DELETE FROM {t}")).execute(&mut *conn).await {
            res = Err(format!("清空 {t} 失败：{e}"));
            break;
        }
    }
    if res.is_ok() {
        for t in [
            "users",
            "user_recovery_codes",
            "contents",
            "metas",
            "relationships",
            "comments",
            "media",
            "options",
            "audit_log",
            "plugin_kv",
        ] {
            if let Err(e) = sqlx::query(&format!("INSERT INTO {t} SELECT * FROM bak.{t}")).execute(&mut *conn).await {
                res = Err(format!("恢复 {t} 失败：{e}"));
                break;
            }
        }
    }
    if res.is_ok() && bak_has_tokens {
        if let Err(e) = sqlx::query("INSERT INTO api_tokens SELECT * FROM bak.api_tokens").execute(&mut *conn).await {
            res = Err(format!("恢复 api_tokens 失败：{e}"));
        }
    }
    if res.is_ok() && bak_has_fields {
        if let Err(e) = sqlx::query("INSERT INTO content_fields SELECT * FROM bak.content_fields").execute(&mut *conn).await {
            res = Err(format!("恢复 content_fields 失败：{e}"));
        }
    }
    if res.is_ok() && bak_has_revisions {
        if let Err(e) = sqlx::query("INSERT INTO content_revisions SELECT * FROM bak.content_revisions").execute(&mut *conn).await {
            res = Err(format!("恢复 content_revisions 失败：{e}"));
        }
    }
    match res {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await.map_err(|e| format!("提交失败：{e}"))?;
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            let _ = sqlx::query("DETACH DATABASE bak").execute(&mut *conn).await;
            return Err(e);
        }
    }
    let _ = sqlx::query("DETACH DATABASE bak").execute(&mut *conn).await;
    drop(conn);
    // 恢复后清空全部会话
    let _ = sqlx::query("DELETE FROM sessions").execute(&st.db.pool).await;
    Ok(())
}

/// 恢复前留底：包住 `backup_to`，任何失败原样上抛，调用方据此中止恢复。
pub(crate) async fn pre_restore_backup(db: &pagella_core::db::Db, pre: &std::path::Path) -> anyhow::Result<()> {
    db.backup_to(pre).await
}

pub(super) async fn tools_restore(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let form = a.form();
    let name = a.f(&form, "name");
    if !valid_backup_name(&name) {
        return a.message_page("恢复失败", "备份文件名非法。");
    }
    let src = a.st.backups_dir.join(&name);
    if !src.is_file() {
        return a.message_page("恢复失败", "备份文件不存在。");
    }
    // 恢复前自动备份当前库：留底失败先中止恢复（当前库原样保留），不要在没有回退副本时覆盖。
    let pre = a.st.backups_dir.join(format!("pre-restore-{}.db", now()));
    if let Err(e) = pre_restore_backup(&a.st.db, &pre).await {
        return a.message_page(
            "恢复失败",
            &format!("恢复前自动备份失败，已中止恢复（当前数据库未改动）：{e:#}。请先处理磁盘空间或备份目录权限问题后再重试。"),
        );
    }
    if let Err(e) = restore_from(&a.st, &src).await {
        return a.message_page("恢复失败", &e);
    }
    // 恢复后：重新读取选项、主题、插件、清缓存、重建
    let _ = a.st.refresh_site().await;
    let _ = a.st.reload_theme();
    let _ = a.st.reload_plugins().await;
    a.st.cache.clear();
    // 恢复后备份里的选项可能覆盖了会话表，但当前会话已在 sessions 里被清空——为当前管理员补发新会话
    if let Some(user) = a.user().cloned() {
        let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if let Ok((_h, cookie)) = issue_session(&a.st, user.id, &a.ip, &ua, "restore").await { a.set_cookies.push(cookie) }
        let _ = repo::audit(&a.st.db, user.id, "backup.restore", &name, &a.ip, "恢复备份并清空会话").await;
    }
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/tools?m=restored")
}

pub(super) async fn tools_export(a: &Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权导出");
    }
    let contents: Vec<pagella_core::models::Content> =
        sqlx::query_as("SELECT * FROM contents ORDER BY id").fetch_all(&a.st.db.pool).await.unwrap_or_default();
    let mut metas: Vec<pagella_core::models::Meta> = repo::meta_list(&a.st.db, "category").await.unwrap_or_default();
    metas.extend(repo::meta_list(&a.st.db, "tag").await.unwrap_or_default());
    let rels: Vec<(i64, i64)> = sqlx::query_as("SELECT cid, mid FROM relationships ORDER BY cid, mid")
        .fetch_all(&a.st.db.pool)
        .await
        .unwrap_or_default();
    let comments: Vec<pagella_core::models::Comment> =
        sqlx::query_as("SELECT * FROM comments ORDER BY id").fetch_all(&a.st.db.pool).await.unwrap_or_default();
    // 自定义字段随导出带走；修订历史只随数据库备份（工具页「立即备份」）保存，不进入 JSON 导出。
    let fields_rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT cid, name, value FROM content_fields ORDER BY cid, name")
            .fetch_all(&a.st.db.pool)
            .await
            .unwrap_or_default();
    let fields: Vec<serde_json::Value> = fields_rows
        .into_iter()
        .map(|(cid, name, value)| json!({"cid": cid, "name": name, "value": value}))
        .collect();
    let out = json!({
        "version": APP_VERSION,
        "exported_at": now(),
        "contents": contents,
        "metas": metas,
        "relationships": rels,
        "comments": comments,
        "fields": fields,
    });
    a.audit("export.run", "json", &format!("contents={} comments={}", out["contents"].as_array().map(|v| v.len()).unwrap_or(0), out["comments"].as_array().map(|v| v.len()).unwrap_or(0))).await;
    let body = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string());
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"pagella-export-{}.json\"", now()))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(super) async fn tools_import(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权导入");
    }
    // 输入来源：multipart 上传的 file 优先；没有文件时取表单里的 data 文本（粘贴或纯 urlencoded 提交）。
    let is_multipart = a
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("multipart/form-data"));
    let mut upload_name: Option<String> = None;
    let data: Vec<u8> = if is_multipart {
        match parse_multipart(&a.headers, &a.body) {
            Ok(parts) => {
                let mut picked: Option<MpPart> = None;
                for p in parts {
                    if p.name == "file" && p.filename.is_some() && !p.data.is_empty() {
                        picked = Some(p);
                        break;
                    }
                }
                match picked {
                    Some(f) => {
                        upload_name = f.filename;
                        f.data
                    }
                    None => a.f(&a.form(), "data").into_bytes(),
                }
            }
            Err(e) => return a.message_page("导入失败", &format!("上传内容解析失败：{e}")),
        }
    } else {
        a.f(&a.form(), "data").into_bytes()
    };
    if data.iter().all(|b| b.is_ascii_whitespace()) {
        return a.message_page(
            "导入失败",
            "请选择要导入的文件，或粘贴要导入的内容（Pagella JSON 导出 / WordPress WXR / Typecho .dat 备份 / Markdown）。",
        );
    }
    // Markdown 上传时用文件名（去扩展名）作 slug 回退；其它格式不看 stem。
    let stem = upload_name
        .as_deref()
        .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(n))
        .and_then(|n| n.rsplit_once('.').map(|(s, _)| s.to_string()))
        .unwrap_or_default();
    let tz = tz_parse(&a.tz()).unwrap_or(chrono_tz::UTC);
    let bundle = match crate::import::parse_bytes(&data, &stem, tz) {
        Ok(b) => b,
        Err(e) => return a.message_page("导入失败", &format!("{e:#}")),
    };
    match crate::import::run_import(&a.st, &bundle, a.uid(), &a.ip, false).await {
        Ok(_rep) => a.redirect("/admin/tools?m=imported"),
        Err(e) => a.message_page("导入失败", &format!("{e:#}")),
    }
}

pub(super) async fn tools_rebuild(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    a.st.cache.clear();
    if has_write_path_filter(&a.st) {
        // 启用了写路径过滤器插件：后台按当前插件链重放全部内容（改过插件脚本文件也可借此生效），再重建静态页
        spawn_plugin_change_rebuild(&a.st);
        a.audit("cache.flush", "static", "重放写路径过滤器并重建（后台）").await;
        return a.redirect("/admin/tools?m=rebuilt");
    }
    // 审计 #7：不再在请求内 await 全量 rebuild_all（大站可达数十秒、占住请求连接）；
    // 改走静态队列（独立线程 + 防抖），完成页数见日志/静态页状态提示。
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.audit("cache.flush", "static", "触发全量静态重建（后台队列）").await;
    a.redirect("/admin/tools?m=rebuilt")
}

pub(super) async fn tools_flush(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    a.st.cache.clear();
    a.audit("cache.flush", "moka", "手动清空页面缓存").await;
    a.redirect("/admin/tools?m=flushed")
}

pub(super) async fn tools_check_update(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let cfg = &a.st.cfg.update;
    let msg = if cfg.enabled {
        format!(
            "当前版本 {}。更新检查已启用（feed_url={}），但当前构建未链接 HTTP 客户端，无法联网查询；请手工访问发布页比对版本。",
            APP_VERSION, cfg.feed_url
        )
    } else {
        format!(
            "当前版本 {}。更新检查未启用（config.toml [update].enabled=false）。",
            APP_VERSION
        )
    };
    a.admin_page("检查更新", "tools", &format!("<div class=\"card\"><h2>检查更新</h2><p>{}</p><p><a class=\"btn\" href=\"/admin/tools\">返回工具</a></p></div>", esc(&msg)))
}

#[cfg(test)]
mod pre_restore_backup_tests {
    use super::pre_restore_backup;

    /// 恢复前留底失败必须上抛（handler 据此中止恢复）：目标路径父级是普通文件，
    /// `backup_to` 的 create_dir_all / VACUUM INTO 必然失败。
    #[tokio::test]
    async fn pre_restore_backup_failure_aborts_via_error() {
        let base = std::env::temp_dir().join(format!("pagella-prerestore-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("live.db");
        let db = pagella_core::db::Db::connect(&db_path, 5000).await.unwrap();
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let pre = blocker.join("pre-restore.db");
        let err = pre_restore_backup(&db, &pre).await.expect_err("留底失败必须以 Err 返回，handler 才能中止恢复");
        assert!(!err.to_string().is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 正常路径：留底成功生成可打开的副本文件（防止判定抽取把正常备份弄坏）。
    #[tokio::test]
    async fn pre_restore_backup_success_creates_file() {
        let base = std::env::temp_dir().join(format!("pagella-prerestore-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("live.db");
        let db = pagella_core::db::Db::connect(&db_path, 5000).await.unwrap();
        let pre = base.join("pre-restore.db");
        pre_restore_backup(&db, &pre).await.unwrap();
        assert!(pre.is_file(), "留底成功应生成副本文件");
        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod order_setting_tests {
    use super::theme_setting_input;
    use pagella_theme::{SettingDef, SettingOption};

    fn def() -> SettingDef {
        SettingDef {
            key: "nav_items".into(),
            kind: "order".into(),
            label: "顶部导航".into(),
            default: None,
            options: vec![
                SettingOption { value: "home".into(), label: "首页".into() },
                SettingOption { value: "archives".into(), label: "归档".into() },
                SettingOption { value: "tags".into(), label: "标签".into() },
            ],
            description: String::new(),
        }
    }

    #[test]
    fn order_control_keeps_saved_order_and_checks() {
        let html = theme_setting_input("nav_items", &def(), "tags,home");
        assert!(html.contains("data-order-list"));
        assert!(html.contains("name=\"s_nav_items\" value=\"tags,home\""));
        let i_tags = html.find("data-val=\"tags\"").unwrap();
        let i_home = html.find("data-val=\"home\"").unwrap();
        let i_arch = html.find("data-val=\"archives\"").unwrap();
        assert!(i_tags < i_home && i_home < i_arch, "已选顺序在前，未选随后");
        let seg = |i: usize| -> &str { &html[i..html.len().min(i + 220)] };
        assert!(seg(i_tags).contains(" checked>"));
        assert!(seg(i_home).contains(" checked>"));
        assert!(!seg(i_arch).contains(" checked>"));
        assert!(html.contains("<div class=\"field\">"), "外层不能用 label 包住 checkbox 列表");
    }
}
