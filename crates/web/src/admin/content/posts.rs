use super::*;

// ---------------------------------------------------------------------------
// 文章 / 页面
// ---------------------------------------------------------------------------

pub(crate) async fn render_editor_list(a: &Actx, kind: &str) -> Response {
    let section = kind_section(kind);
    if !a.can(section) {
        return a.forbidden("当前角色无权管理内容");
    }
    let status = a.query.get("status").cloned().filter(|s| !s.is_empty());
    let q = a.query.get("q").cloned().filter(|s| !s.is_empty());
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let per_page_choices: &[i64] = &[10, 20, 50, 100];
    let per_page: i64 = a
        .query
        .get("per_page")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| per_page_choices.contains(n))
        .unwrap_or(20);
    let limit = per_page;
    let batch_mode = a.query.get("batch").map(|v| v == "1").unwrap_or(false);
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
        let check_td = if batch_mode {
            format!(
                "<td class=\"col-check\"><label class=\"chk\"><input type=\"checkbox\" name=\"ids\" value=\"{id}\" form=\"batch-form\" aria-label=\"选择《{title}》\"></label></td>",
                id = c.id,
                title = esc(&c.title)
            )
        } else {
            String::new()
        };
        trs.push_str(&format!(
            "<tr>{check_td}<td><a class=\"ttl\" href=\"{base}/{id}\">{title}</a><span class=\"sub\">{url}</span></td><td><span class=\"badge badge--{badge}\">{label}</span></td><td class=\"num\">{cm}</td><td class=\"col-date\">{cat}</td><td class=\"col-date\">{mod}</td><td class=\"col-ops\"><span class=\"ops\">{view}<a class=\"btn btn--ghost btn--sm\" href=\"{base}/{id}\">编辑</a><button class=\"btn btn--ghost btn--sm del\" type=\"submit\" form=\"del-{id}\" data-confirm=\"确认删除《{title}》？\">删除</button></span></td></tr>",
            base = base,
            id = c.id,
            title = esc(&c.title),
            check_td = check_td,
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
        let colspan = if batch_mode { 7 } else { 6 };
        trs.push_str(&format!(
            "<tr><td colspan=\"{colspan}\" class=\"muted\">暂无内容</td></tr>"
        ));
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
    let per_page_s = per_page.to_string();
    let mut extra: Vec<(&str, &str)> = vec![
        ("status", status.as_deref().unwrap_or("")),
        ("q", q.as_deref().unwrap_or("")),
    ];
    if per_page != 20 {
        extra.push(("per_page", per_page_s.as_str()));
    }
    let pager = pager_html(&base, page, total_pages, extra);
    let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
    let mut filter_parts: Vec<String> = Vec::new();
    if let Some(s) = status.as_deref() {
        filter_parts.push(format!("status={s}"));
    }
    if let Some(qv) = q.as_deref() {
        filter_parts.push(format!("q={}", enc(qv)));
    }
    if per_page != 20 {
        filter_parts.push(format!("per_page={per_page}"));
    }
    let batch_href = {
        let mut parts = filter_parts.clone();
        if !batch_mode {
            parts.push("batch=1".to_string());
        }
        if parts.is_empty() {
            base.to_string()
        } else {
            format!("{}?{}", base, parts.join("&"))
        }
    };
    let batch_toggle = format!(
        "<a class=\"batch-toggle{}\" href=\"{}\">{}</a>",
        if batch_mode { " is-on" } else { "" },
        esc(&batch_href),
        if batch_mode { "退出批量" } else { "批量操作" }
    );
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
        if per_page != 20 {
            href.push_str(if href.contains('?') { "&" } else { "?" });
            href.push_str(&format!("per_page={per_page}"));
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
    let hidden_q = q
        .as_deref()
        .map(|v| format!("<input type=\"hidden\" name=\"q\" value=\"{}\">", esc(v)))
        .unwrap_or_default();
    let perpage_options = per_page_choices
        .iter()
        .map(|n| format!("<option value=\"{n}\"{}>{n} 条/页</option>", if *n == per_page { " selected" } else { "" }))
        .collect::<String>();
    let perpage_form = format!(
        "<form method=\"get\" action=\"{base}\" class=\"inline-form perpage-form\">{hidden_status}{hidden_q}<label class=\"small\" for=\"per-page\">每页</label><select id=\"per-page\" name=\"per_page\" data-auto-submit>{perpage_options}</select><button class=\"btn btn--sm\" type=\"submit\">应用</button></form>",
        base = base,
        hidden_status = hidden_status,
        hidden_q = hidden_q,
        perpage_options = perpage_options,
    );
    let batch_opts = if kind == "page" {
        "<optgroup label=\"状态\"><option value=\"publish\">发布</option><option value=\"draft\">改为草稿</option><option value=\"hidden\">隐藏</option></optgroup>"
    } else {
        "<optgroup label=\"状态\"><option value=\"publish\">发布</option><option value=\"draft\">改为草稿</option><option value=\"hidden\">隐藏</option><option value=\"waiting\">待审</option><option value=\"scheduled\">定时</option></optgroup>"
    };
    let batch_opts = format!(
        "{batch_opts}<optgroup label=\"排序\"><option value=\"sticky\">置顶</option><option value=\"unsticky\">取消置顶</option></optgroup><optgroup label=\"危险\"><option value=\"delete\">删除</option></optgroup>"
    );
    let batch_form = if batch_mode {
        format!(
            "<form id=\"batch-form\" method=\"post\" action=\"{base}/batch\" class=\"batch-form\" data-batch>{csrf}<div class=\"batch-bar\"><span class=\"batch-info\" data-batch-count data-batch-idle=\"勾选左侧复选框后可批量操作\">勾选左侧复选框后可批量操作</span><div class=\"batch-actions\"><label class=\"sr\" for=\"batch-action\">批量操作</label><select id=\"batch-action\" name=\"action\" class=\"batch-select\"><option value=\"\">批量操作…</option>{batch_opts}</select><button class=\"btn btn--sm\" type=\"submit\" data-batch-submit data-confirm=\"确认对选中的内容执行该批量操作？\">执行</button><button class=\"btn btn--ghost btn--sm\" type=\"button\" data-batch-clear>取消选择</button></div></div></form>",
            base = base,
            csrf = a.form_hidden(),
            batch_opts = batch_opts,
        )
    } else {
        String::new()
    };
    let check_th = if batch_mode {
        "<th scope=\"col\" class=\"col-check\"><label class=\"chk\"><input type=\"checkbox\" data-batch-all=\"batch-form\" aria-label=\"全选本页\"></label></th>"
    } else {
        ""
    };
    let body = format!(
        "<div class=\"toolbar\"><div class=\"tabs\" role=\"tablist\" aria-label=\"按状态筛选\">{tabs}</div><div class=\"toolbar-tools\">{batch_toggle}{search}{perpage_form}</div></div>{batch_form}<div class=\"table-wrap\"><table class=\"table\"><caption class=\"sr\">{title}列表，共 {total} 条，当前第 {page} 页</caption><thead><tr>{check_th}<th scope=\"col\">标题</th><th scope=\"col\">状态</th><th scope=\"col\" class=\"num\">评论</th><th scope=\"col\">发布时间</th><th scope=\"col\">修改</th><th scope=\"col\" class=\"col-ops\">操作</th></tr></thead><tbody>{trs}</tbody></table></div>{pager}{del_forms}",
        tabs = tabs,
        batch_toggle = batch_toggle,
        search = search,
        perpage_form = perpage_form,
        batch_form = batch_form,
        title = esc(&title),
        total = total,
        page = page,
        check_th = check_th,
        trs = trs,
        pager = pager,
        del_forms = del_forms,
    );
    a.admin_page(&title, section, &body)
}

pub(crate) async fn posts_list(a: &Actx, kind: &str) -> Response {
    render_editor_list(a, kind).await
}

pub(crate) fn status_label(s: &str) -> &'static str {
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
pub(crate) fn badge_cls(s: &str) -> &'static str {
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

pub(crate) fn sel(cond: bool) -> &'static str {
    if cond {
        " selected"
    } else {
        ""
    }
}

pub(crate) fn status_options(kind: &str, current: &str) -> String {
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

pub(crate) async fn post_edit(a: &Actx, kind: &str, id: i64) -> Response {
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

pub(crate) fn split_names(s: &str) -> Vec<String> {
    s.split([',', '，', ';', '；'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .take(50)
        .collect()
}

/// 从编辑表单收集自定义字段行：`fkey_N` 为名称、`fval_N` 为值，按 N 排序；空名称行丢弃，校验交给 `content_write`。
pub(crate) fn parse_field_rows(form: &std::collections::HashMap<String, String>) -> Vec<(String, String)> {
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

pub(crate) async fn post_save(a: &mut Actx) -> Response {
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

pub(crate) async fn post_delete(a: &mut Actx, id: i64) -> Response {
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

/// 批量操作（文章/页面/自定义类型）：`action` 取 publish/draft/hidden/waiting/scheduled/sticky/unsticky/delete，
/// `ids` 为列表复选框的重复表单字段。逐条校验类型与作者归属，跳过无权/不存在项并汇总审计。
pub(crate) async fn post_batch(a: &mut Actx, kind: &str) -> Response {
    let section = kind_section(kind);
    if !a.can(section) {
        return a.forbidden("当前角色无权管理内容");
    }
    let form = a.form();
    let multi = a.form_multi();
    let base = kind_base(kind);
    let action = a.f(&form, "action");
    let mut ids: Vec<i64> = multi
        .get("ids")
        .map(|v| v.iter().filter_map(|s| s.trim().parse::<i64>().ok()).filter(|id| *id > 0).collect())
        .unwrap_or_default();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return a.redirect(&format!("{base}?m=batch_empty"));
    }
    const MAX_BATCH: usize = 200;
    if ids.len() > MAX_BATCH {
        return a.message_page(
            "批量操作",
            &format!("一次最多批量操作 {MAX_BATCH} 项，请缩小选择范围后重试。"),
        );
    }
    if action.is_empty() {
        return a.message_page("批量操作", "请先选择要执行的批量操作。");
    }
    if !["publish", "draft", "hidden", "waiting", "scheduled", "sticky", "unsticky", "delete"]
        .contains(&action.as_str())
    {
        return a.message_page("批量操作", "不支持的批量操作类型。");
    }
    if kind == "page" && matches!(action.as_str(), "waiting" | "scheduled") {
        return a.message_page("批量操作", "页面不支持待审或定时状态。");
    }
    let role = a.role().to_string();
    let uid = a.uid();
    let mut done = 0usize;
    let mut skipped = 0usize;
    let mut need_rotate = false;
    let mut need_rebuild = false;
    for id in &ids {
        let Some(c) = repo::content_by_id(&a.st.db, *id).await.ok().flatten() else {
            skipped += 1;
            continue;
        };
        if c.r#type != kind || (role == "author" && c.author_id != uid) {
            skipped += 1;
            continue;
        }
        match action.as_str() {
            "delete" => {
                if repo::content_delete(&a.st.db, *id).await.is_ok() {
                    if c.status == "publish" {
                        need_rotate = true;
                    }
                    need_rebuild = true;
                    done += 1;
                    if a.st.plugins.has_hook("action.post.deleted") {
                        let ev = json!({"post_id": id, "id": id, "slug": c.slug, "title": c.title});
                        a.st.plugins
                            .run_action("action.post.deleted", &a.st.db, &ev.to_string())
                            .await;
                    }
                } else {
                    skipped += 1;
                }
            }
            "sticky" | "unsticky" => {
                let sticky = action == "sticky";
                if (c.sticky != 0) != sticky {
                    if repo::content_set_sticky(&a.st.db, *id, sticky).await.is_ok() {
                        need_rebuild = true;
                    } else {
                        skipped += 1;
                        continue;
                    }
                }
                done += 1;
            }
            st_new => {
                if c.status != st_new {
                    if let Err(e) = repo::content_set_status(&a.st.db, *id, st_new).await {
                        tracing::warn!("批量修改内容 {id} 状态失败: {e:#}");
                        skipped += 1;
                        continue;
                    }
                    if (c.status == "publish") != (st_new == "publish") {
                        need_rotate = true;
                        need_rebuild = true;
                    }
                    if a.st.plugins.has_hook("action.post.status_changed") {
                        let ev = json!({
                            "post_id": id, "type": kind, "from": c.status, "to": st_new,
                            "actor_id": uid, "actor_role": role,
                        });
                        a.st.plugins
                            .run_action("action.post.status_changed", &a.st.db, &ev.to_string())
                            .await;
                    }
                }
                done += 1;
            }
        }
    }
    if done > 0 {
        if action == "delete" {
            let _ = repo::meta_recount_all(&a.st.db).await;
        }
        let _ = a.st.bump_epoch().await;
        if need_rotate {
            let _ = crate::static_pages::rotate_to_old(&a.st);
        }
        if need_rebuild {
            a.st.spawn_static_rebuild();
        }
        a.audit(
            "content.batch",
            &format!("{kind}:{action}"),
            &format!("done={done} skipped={skipped} ids={ids:?}"),
        )
        .await;
    }
    a.redirect(&format!("{base}?m=batch_done"))
}
