use super::*;

use std::collections::HashMap;

// ---------------------------------------------------------------------------
// 媒体
// ---------------------------------------------------------------------------

const MEDIA_LIMIT: i64 = 24;

fn media_view(raw: Option<&String>) -> &'static str {
    match raw.map(String::as_str) {
        Some("list") => "list",
        _ => "grid",
    }
}

fn media_href(view: &str, page: i64, batch: bool, msg: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if view == "list" {
        parts.push("view=list".to_string());
    }
    if page > 1 {
        parts.push(format!("page={page}"));
    }
    if batch {
        parts.push("batch=1".to_string());
    }
    if !msg.is_empty() {
        parts.push(format!("m={msg}"));
    }
    if parts.is_empty() {
        "/admin/media".to_string()
    } else {
        format!("/admin/media?{}", parts.join("&"))
    }
}

fn media_nav_inputs(view: &str, page: i64) -> String {
    let mut out = String::new();
    if view == "list" {
        out.push_str("<input type=\"hidden\" name=\"view\" value=\"list\">");
    }
    if page > 1 {
        out.push_str(&format!(
            "<input type=\"hidden\" name=\"page\" value=\"{}\">",
            page
        ));
    }
    out
}

fn media_nav_from_form(a: &Actx, form: &HashMap<String, String>) -> (&'static str, i64) {
    let view = if a.f(form, "view").trim() == "list" {
        "list"
    } else {
        "grid"
    };
    let page = a
        .f(form, "page")
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 1)
        .unwrap_or(1);
    (view, page)
}

fn media_kind(mime: &str) -> String {
    let label = match mime {
        "image/jpeg" | "image/jpg" => "JPEG".to_string(),
        "image/png" => "PNG".to_string(),
        "image/webp" => "WebP".to_string(),
        "image/gif" => "GIF".to_string(),
        "image/svg+xml" => "SVG".to_string(),
        other => other
            .split('/')
            .next_back()
            .unwrap_or("")
            .chars()
            .take(8)
            .collect::<String>()
            .to_uppercase(),
    };
    if label.is_empty() {
        "FILE".to_string()
    } else {
        label
    }
}

fn media_preview(url: &str, alt: &str, kind: &str, m: &pagella_core::models::Media) -> String {
    if m.mime.starts_with("image/") {
        format!(
            "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
            esc(url),
            esc(alt)
        )
    } else {
        format!(
            "<span class=\"media-fileicon\" aria-hidden=\"true\">{}</span>",
            esc(kind)
        )
    }
}

/// 路径显示：转义每一段并在 `/` 后加 `<wbr>`，窄屏/卡片里优先在目录分隔处换行，避免把扩展名拆成孤行。
fn media_path_html(path: &str) -> String {
    let mut out = String::new();
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push_str("/<wbr>");
        }
        out.push_str(&esc(seg));
    }
    out
}

fn media_ops_html(url: &str, path: &str, id: i64) -> String {
    format!(
        "<span class=\"ops\"><button class=\"link\" type=\"button\" data-copy=\"{url}\">复制 URL</button><button class=\"link\" type=\"button\" data-copy=\"![](/media/{path})\">复制 Markdown</button><button class=\"link danger\" type=\"submit\" form=\"mdel-{id}\" data-confirm=\"确认删除该媒体及其所有尺寸变体？\">删除</button></span>",
        url = esc(url),
        path = esc(path),
        id = id,
    )
}

fn media_meta_form_html(csrf: &str, nav: &str, id: i64, m: &pagella_core::models::Media) -> String {
    format!(
        "<form class=\"media-meta-form\" method=\"post\" action=\"/admin/media/{id}/meta\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">{nav}<label>标题<input name=\"title\" value=\"{title}\"></label><label>替代文本<input name=\"alt\" value=\"{alt}\"></label><label>说明<input name=\"caption\" value=\"{caption}\"></label><button class=\"btn btn--sm\" type=\"submit\">保存元数据</button></form>",
        id = id,
        csrf = esc(csrf),
        nav = nav,
        title = esc(&m.title),
        alt = esc(&m.alt),
        caption = esc(&m.caption),
    )
}

fn media_check_html(m: &pagella_core::models::Media, batch_mode: bool) -> String {
    if !batch_mode {
        return String::new();
    }
    format!(
        "<label class=\"chk media-check\" title=\"选择此媒体\"><input type=\"checkbox\" name=\"ids\" value=\"{id}\" form=\"batch-form\" aria-label=\"选择媒体 {path}\"></label>",
        id = m.id,
        path = esc(&m.path),
    )
}

fn media_card_html(
    a: &Actx,
    m: &pagella_core::models::Media,
    batch_mode: bool,
    nav: &str,
) -> String {
    let url = format!("/media/{}", m.path);
    let img_alt = if m.alt.trim().is_empty() {
        pagella_core::util::take_chars(&m.path, 24)
    } else {
        m.alt.clone()
    };
    let kind = media_kind(&m.mime);
    let dims = if m.width > 0 && m.height > 0 {
        format!("{}×{} · ", m.width, m.height)
    } else {
        String::new()
    };
    let kb = m.bytes as f64 / 1024.0;
    format!(
        "<figure class=\"media-item\">{check}<a href=\"{url}\" target=\"_blank\" rel=\"noopener\">{preview}</a><figcaption><span class=\"mono small break\" title=\"{path_attr}\">{path}</span><span class=\"muted small\">{dims}{kb:.0} KB</span>{ops}<details><summary class=\"small\">标题 / 替代文本 / 说明</summary>{form}</details></figcaption></figure>",
        check = media_check_html(m, batch_mode),
        url = esc(&url),
        preview = media_preview(&url, &img_alt, &kind, m),
        path_attr = esc(&m.path),
        path = media_path_html(&m.path),
        dims = dims,
        kb = kb,
        ops = media_ops_html(&url, &m.path, m.id),
        form = media_meta_form_html(&a.csrf, nav, m.id, m),
    )
}

fn media_table_ops_html(url: &str, path: &str, id: i64) -> String {
    format!(
        "<span class=\"ops\"><button class=\"link\" type=\"button\" data-copy=\"{url}\">复制 URL</button><button class=\"link\" type=\"button\" data-copy=\"![](/media/{path})\">复制 Markdown</button><button class=\"link\" type=\"button\" data-media-meta=\"{id}\" aria-expanded=\"false\" aria-controls=\"media-meta-{id}\">编辑元数据</button><button class=\"link danger\" type=\"submit\" form=\"mdel-{id}\" data-confirm=\"确认删除该媒体及其所有尺寸变体？\">删除</button></span>",
        url = esc(url),
        path = esc(path),
        id = id,
    )
}

fn media_table_html(
    a: &Actx,
    rows: &[pagella_core::models::Media],
    batch_mode: bool,
    page: i64,
    total: i64,
    nav: &str,
) -> String {
    let colspan = if batch_mode { 7 } else { 6 };
    let check_th = if batch_mode {
        "<th scope=\"col\" class=\"col-check\"><label class=\"chk\"><input type=\"checkbox\" data-batch-all=\"batch-form\" aria-label=\"全选本页\"></label></th>"
    } else {
        ""
    };
    let mut trs = String::new();
    for m in rows {
        let url = format!("/media/{}", m.path);
        let img_alt = if m.alt.trim().is_empty() {
            pagella_core::util::take_chars(&m.path, 24)
        } else {
            m.alt.clone()
        };
        let kind = media_kind(&m.mime);
        let dims = if m.width > 0 && m.height > 0 {
            format!("{}×{}", m.width, m.height)
        } else {
            "—".to_string()
        };
        let kb = m.bytes as f64 / 1024.0;
        let check_td = if batch_mode {
            format!("<td class=\"col-check\">{}</td>", media_check_html(m, true))
        } else {
            String::new()
        };
        trs.push_str(&format!(
            "<tr class=\"media-row\">{check_td}<td class=\"col-icon\"><a class=\"media-icon\" href=\"{url}\" target=\"_blank\" rel=\"noopener\" title=\"打开原文件\">{preview}</a></td><td class=\"col-file\"><a class=\"media-file\" href=\"{url}\" target=\"_blank\" rel=\"noopener\" title=\"{path_attr}\">{path}</a></td><td class=\"col-kind\">{kind}</td><td class=\"col-dims\">{dims}</td><td class=\"col-size num\">{kb:.0} KB</td><td class=\"col-ops\">{ops}</td></tr><tr class=\"media-meta-row\" id=\"media-meta-{id}\" hidden><td colspan=\"{colspan}\">{form}</td></tr>",
            check_td = check_td,
            url = esc(&url),
            preview = media_preview(&url, &img_alt, &kind, m),
            path_attr = esc(&m.path),
            path = media_path_html(&m.path),
            kind = esc(&kind),
            dims = dims,
            kb = kb,
            ops = media_table_ops_html(&url, &m.path, m.id),
            id = m.id,
            colspan = colspan,
            form = media_meta_form_html(&a.csrf, nav, m.id, m),
        ));
    }
    format!(
        "<div class=\"table-wrap\"><table class=\"table media-table\"><caption class=\"sr\">媒体库列表，共 {total} 项，当前第 {page} 页</caption><thead><tr>{check_th}<th scope=\"col\" class=\"col-icon\">图标</th><th scope=\"col\" class=\"col-file\">文件</th><th scope=\"col\" class=\"col-kind\">类型</th><th scope=\"col\" class=\"col-dims\">尺寸</th><th scope=\"col\" class=\"col-size num\">大小</th><th scope=\"col\" class=\"col-ops\">操作</th></tr></thead><tbody>{trs}</tbody></table></div>",
        total = total,
        page = page,
        check_th = check_th,
        trs = trs,
    )
}

pub(crate) async fn media_page(a: &Actx) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let view = media_view(a.query.get("view"));
    let page: i64 = a
        .query
        .get("page")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
        .max(1);
    let batch_mode = a.query.get("batch").map(|v| v == "1").unwrap_or(false);
    let (rows, total) = repo::media_list(&a.st.db, MEDIA_LIMIT, (page - 1) * MEDIA_LIMIT)
        .await
        .unwrap_or_default();
    let total_pages = ((total + MEDIA_LIMIT - 1) / MEDIA_LIMIT).max(1);
    let nav = media_nav_inputs(view, page);

    let view_block = if rows.is_empty() {
        "<div class=\"empty\"><p class=\"empty-title\">还没有上传任何媒体</p><p class=\"empty-hint\">选择图片上传后会在这里展示。</p></div>".to_string()
    } else if view == "list" {
        media_table_html(a, &rows, batch_mode, page, total, &nav)
    } else {
        let mut cards = String::new();
        for m in &rows {
            cards.push_str(&media_card_html(a, m, batch_mode, &nav));
        }
        format!("<div class=\"media-grid\">{}</div>", cards)
    };

    let mut del_forms = String::new();
    for m in &rows {
        del_forms.push_str(&format!(
            "<form id=\"mdel-{id}\" method=\"post\" action=\"/admin/media/{id}/delete\" class=\"hidden\">{csrf}{nav}</form>",
            id = m.id,
            csrf = a.form_hidden(),
            nav = nav,
        ));
    }

    let mut pager_extra: Vec<(&str, &str)> = Vec::new();
    if view == "list" {
        pager_extra.push(("view", "list"));
    }
    let pager = pager_html("/admin/media", page, total_pages, pager_extra);

    let tabs = format!(
        "<a href=\"{}\"{}>卡片</a><a href=\"{}\"{}>列表</a>",
        esc(&media_href("grid", page, false, "")),
        if view == "grid" {
            " aria-current=\"page\""
        } else {
            ""
        },
        esc(&media_href("list", page, false, "")),
        if view == "list" {
            " aria-current=\"page\""
        } else {
            ""
        },
    );
    let batch_href = esc(&media_href(view, page, !batch_mode, ""));
    let batch_toggle = format!(
        "<a class=\"batch-toggle{}\" href=\"{}\">{}</a>",
        if batch_mode { " is-on" } else { "" },
        batch_href,
        if batch_mode {
            "退出批量"
        } else {
            "批量操作"
        }
    );
    let batch_all = if view == "list" {
        String::new()
    } else {
        "<label class=\"batch-all\"><input type=\"checkbox\" data-batch-all=\"batch-form\"> 全选本页</label>".to_string()
    };
    let batch_form = if batch_mode {
        format!(
            "<form id=\"batch-form\" method=\"post\" action=\"/admin/media/batch\" class=\"batch-form\" data-batch>{csrf}{nav}<div class=\"batch-bar\"><span class=\"batch-info\" data-batch-count data-batch-idle=\"勾选复选框后可批量操作\">勾选复选框后可批量操作</span>{batch_all}<div class=\"batch-actions\"><label class=\"sr\" for=\"batch-action\">批量操作</label><select id=\"batch-action\" name=\"action\" class=\"batch-select\"><option value=\"\">批量操作…</option><optgroup label=\"元数据\"><option value=\"clear_meta\">清空元数据</option></optgroup><optgroup label=\"危险\"><option value=\"delete\">删除</option></optgroup></select><button class=\"btn btn--sm\" type=\"submit\" data-batch-submit data-confirm=\"确认对选中的媒体执行该批量操作？\">执行</button><button class=\"btn btn--ghost btn--sm\" type=\"button\" data-batch-clear>取消选择</button></div></div></form>",
            csrf = a.form_hidden(),
            nav = nav,
            batch_all = batch_all,
        )
    } else {
        String::new()
    };
    let toolbar = format!(
        "<div class=\"toolbar\"><nav class=\"tabs media-view-tabs\" aria-label=\"媒体显示方式\">{tabs}</nav><div class=\"toolbar-tools\">{batch_toggle}</div></div>",
        tabs = tabs,
        batch_toggle = batch_toggle,
    );
    let body = format!(
        "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传图片</p><p class=\"d\">允许 JPEG / PNG / WebP / GIF / SVG，单张不超过 {maxmb}MB。位图会重编码以剥离 EXIF 并自动生成 320/640/960/1280/1920 档位（小于原宽的档位）；GIF 与 SVG 保留原文件、不生成档位，SVG 仅支持静态内容（拒绝脚本、事件属性与 foreignObject）。当前版本不产出 AVIF。</p></div><form method=\"post\" action=\"/admin/media/upload\" enctype=\"multipart/form-data\">{csrf}{nav}<input type=\"file\" name=\"file\" accept=\"image/jpeg,image/png,image/webp,image/gif,image/svg+xml\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传</button></form></div><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>媒体库</h2></div></div>{toolbar}{batch_form}{view_block}{pager}{del_forms}",
        maxmb = a.st.cfg.media.max_upload_mb,
        csrf = a.form_hidden(),
        nav = nav,
        total = total,
        toolbar = toolbar,
        batch_form = batch_form,
        view_block = view_block,
        pager = pager,
        del_forms = del_forms,
    );
    a.admin_page("媒体", "media", &body)
}

pub(crate) async fn media_upload(a: &mut Actx) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权上传媒体");
    }
    let want_json = a.query.get("ajax").map(|s| s.as_str()) == Some("1");
    if !a.st.rate_limit(&format!("upload:{}", a.uid()), 60, 3600) {
        if want_json {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({"ok": false, "error": "上传过于频繁（每小时最多 60 次）"}),
            );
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
    let mut view = "grid";
    let mut page = 1i64;
    let mut file = None;
    for p in parts {
        if p.filename.is_some() {
            if p.name == "file" && file.is_none() {
                file = Some(p);
            }
            continue;
        }
        if p.name == "view" && p.data.as_slice() == b"list" {
            view = "list";
        } else if p.name == "page" {
            if let Ok(n) = String::from_utf8_lossy(&p.data).trim().parse::<i64>() {
                if n > 1 {
                    page = n;
                }
            }
        }
    }
    let Some(file) = file else {
        if want_json {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "缺少 file 字段"}),
            );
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
            a.audit("media.upload", &path, &format!("id={id} {w}x{h} {mime}"))
                .await;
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
                a.redirect(&media_href(view, page, false, "uploaded"))
            }
        }
        Err(e) => {
            if want_json {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"ok": false, "error": format!("{e:#}")}),
                );
            }
            a.message_page("上传失败", &format!("{e:#}"))
        }
    }
}

pub(crate) async fn media_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let Some(m) = repo::media_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if a.role() == "author" && m.author_id != a.uid() {
        return a.forbidden("作者只能删除自己上传的媒体");
    }
    let form = a.form();
    let (view, page) = media_nav_from_form(a, &form);
    crate::media::remove_files(&a.st, &m.path, &m.variants);
    let _ = repo::media_delete(&a.st.db, id).await;
    a.audit("media.delete", &m.path, &format!("id={id}")).await;
    if a.st.plugins.has_hook("action.media.deleted") {
        let ev = json!({"media_id": id, "path": m.path});
        a.st.plugins
            .run_action("action.media.deleted", &a.st.db, &ev.to_string())
            .await;
    }
    let back_page = clamp_media_page(a, page).await;
    a.redirect(&media_href(view, back_page, false, "deleted"))
}

async fn clamp_media_page(a: &Actx, page: i64) -> i64 {
    let mut back = page.max(1);
    if let Ok((_, total)) = repo::media_list(&a.st.db, 1, 0).await {
        let total_pages = ((total + MEDIA_LIMIT - 1) / MEDIA_LIMIT).max(1);
        if back > total_pages {
            back = total_pages;
        }
    }
    back
}

pub(crate) async fn media_meta_save(a: &mut Actx, id: i64) -> Response {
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
    let (view, page) = media_nav_from_form(a, &form);
    let title = pagella_core::util::take_chars(a.f(&form, "title").trim(), 200);
    let alt = pagella_core::util::take_chars(a.f(&form, "alt").trim(), 300);
    let caption = pagella_core::util::take_chars(a.f(&form, "caption").trim(), 500);
    if let Err(e) = repo::media_update_meta(&a.st.db, id, &title, &alt, &caption).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    a.audit("media.meta", &m.path, &format!("id={id}")).await;
    a.redirect(&media_href(view, page, false, "saved"))
}

/// 批量管理媒体：`action` 取 `clear_meta`（清空标题/替代文本/说明）或 `delete`（连同全部尺寸变体删除）。
/// `ids` 为卡片/列表复选框的重复表单字段；作者只能操作自己上传的媒体，其余项跳过并汇总审计。
pub(crate) async fn media_batch(a: &mut Actx) -> Response {
    if !a.can("media") {
        return a.forbidden("当前角色无权管理媒体");
    }
    let form = a.form();
    let multi = a.form_multi();
    let (view, page) = media_nav_from_form(a, &form);
    let action = a.f(&form, "action");
    let mut ids: Vec<i64> = multi
        .get("ids")
        .map(|v| {
            v.iter()
                .filter_map(|s| s.trim().parse::<i64>().ok())
                .filter(|id| *id > 0)
                .collect()
        })
        .unwrap_or_default();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return a.redirect(&media_href(view, page, false, "batch_empty"));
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
    if !["clear_meta", "delete"].contains(&action.as_str()) {
        return a.message_page("批量操作", "不支持的批量操作类型。");
    }
    let role = a.role().to_string();
    let uid = a.uid();
    let mut done = 0usize;
    let mut skipped = 0usize;
    for id in &ids {
        let Some(m) = repo::media_by_id(&a.st.db, *id).await.ok().flatten() else {
            skipped += 1;
            continue;
        };
        if role == "author" && m.author_id != uid {
            skipped += 1;
            continue;
        }
        if action == "delete" {
            crate::media::remove_files(&a.st, &m.path, &m.variants);
            if repo::media_delete(&a.st.db, *id).await.is_ok() {
                done += 1;
                if a.st.plugins.has_hook("action.media.deleted") {
                    let ev = json!({"media_id": id, "path": m.path});
                    a.st.plugins
                        .run_action("action.media.deleted", &a.st.db, &ev.to_string())
                        .await;
                }
            } else {
                skipped += 1;
            }
        } else if repo::media_update_meta(&a.st.db, *id, "", "", "")
            .await
            .is_ok()
        {
            done += 1;
        } else {
            skipped += 1;
        }
    }
    if done > 0 {
        a.audit(
            "media.batch",
            &format!("batch:{action}"),
            &format!("done={done} skipped={skipped} ids={ids:?}"),
        )
        .await;
    }
    let back_page = if action == "delete" && done > 0 {
        clamp_media_page(a, page).await
    } else {
        page
    };
    a.redirect(&media_href(view, back_page, false, "batch_done"))
}
