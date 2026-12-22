use super::*;

// ---------------------------------------------------------------------------
// 媒体
// ---------------------------------------------------------------------------

pub(crate) async fn media_page(a: &Actx) -> Response {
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
        let dims = if m.width > 0 && m.height > 0 {
            format!("{}×{} · ", m.width, m.height)
        } else {
            String::new()
        };
        cards.push_str(&format!(
            "<figure class=\"media-item\"><a href=\"{url}\" target=\"_blank\" rel=\"noopener\"><img src=\"{url}\" alt=\"{alt}\" loading=\"lazy\"></a><figcaption><span class=\"mono small break\">{path}</span><span class=\"muted small\">{dims}{kb:.0} KB</span><span class=\"ops\"><button class=\"link\" type=\"button\" data-copy=\"{url}\">复制 URL</button><button class=\"link\" type=\"button\" data-copy=\"![](/media/{path})\">复制 Markdown</button><button class=\"link danger\" type=\"submit\" form=\"mdel-{id}\" data-confirm=\"确认删除该媒体及其所有尺寸变体？\">删除</button></span><details><summary class=\"small\">标题 / 替代文本 / 说明</summary><form method=\"post\" action=\"/admin/media/{id}/meta\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\"><label>标题<input name=\"title\" value=\"{title}\"></label><label>替代文本<input name=\"alt\" value=\"{altv}\"></label><label>说明<input name=\"caption\" value=\"{caption}\"></label><button class=\"btn btn--sm\" type=\"submit\">保存元数据</button></form></details></figcaption></figure>",
            url = esc(&url),
            alt = esc(&img_alt),
            path = esc(&m.path),
            dims = dims,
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
        "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传图片</p><p class=\"d\">允许 JPEG / PNG / WebP / GIF / SVG，单张不超过 {maxmb}MB。位图会重编码以剥离 EXIF 并自动生成 320/640/960/1280/1920 档位（小于原宽的档位）；GIF 与 SVG 保留原文件、不生成档位，SVG 仅支持静态内容（拒绝脚本、事件属性与 foreignObject）。当前版本不产出 AVIF。</p></div><form method=\"post\" action=\"/admin/media/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\"image/jpeg,image/png,image/webp,image/gif,image/svg+xml\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传</button></form></div><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>媒体库</h2></div></div><div class=\"media-grid\">{cards}</div>{pager}{del_forms}",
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

pub(crate) async fn media_upload(a: &mut Actx) -> Response {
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
    crate::media::remove_files(&a.st, &m.path, &m.variants);
    let _ = repo::media_delete(&a.st.db, id).await;
    a.audit("media.delete", &m.path, &format!("id={id}")).await;
    if a.st.plugins.has_hook("action.media.deleted") {
        let ev = json!({"media_id": id, "path": m.path});
        a.st.plugins.run_action("action.media.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.redirect("/admin/media?m=deleted")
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
    let title = pagella_core::util::take_chars(a.f(&form, "title").trim(), 200);
    let alt = pagella_core::util::take_chars(a.f(&form, "alt").trim(), 300);
    let caption = pagella_core::util::take_chars(a.f(&form, "caption").trim(), 500);
    if let Err(e) = repo::media_update_meta(&a.st.db, id, &title, &alt, &caption).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    a.audit("media.meta", &m.path, &format!("id={id}")).await;
    a.redirect("/admin/media?m=saved")
}
