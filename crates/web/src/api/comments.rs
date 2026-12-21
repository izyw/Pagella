use super::*;

// ---------------------------------------------------------------------------
// 0.8.1：评论 / 媒体 / 用户 / 选项 / 注册类型 / 分类法（层级 + 自定义）/ 插件扩展 API
// ---------------------------------------------------------------------------

pub(crate) fn comment_json(m: &Comment) -> Value {
    json!({
        "id": m.id,
        "post_id": m.cid,
        "cid": m.cid,
        "parent_id": m.parent_id,
        "author_id": m.author_id,
        "author": m.author,
        "mail": m.mail,
        "url": m.url,
        "text": m.text,
        "status": m.status,
        "created_at": m.created_at,
    })
}

pub(crate) async fn comments_list(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let status = c.query.get("status").map(|s| s.as_str()).filter(|s| !s.is_empty());
    if let Some(st) = status {
        if !["approved", "waiting", "spam"].contains(&st) {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
        }
    }
    let cid = match c.query.get("post_id").map(|s| s.as_str()).filter(|s| !s.is_empty()) {
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n > 0 => Some(n),
            _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "post_id 必须是正整数"),
        },
        None => None,
    };
    let q = c.query.get("q").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let (rows, total) = match repo::comments_admin(&c.st.db, status, cid, q, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows.iter().map(comment_json).collect();
    json_response(
        StatusCode::OK,
        &json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    )
}

pub(crate) async fn comment_get(c: &Ctx, id: i64) -> Response {
    if !is_elevated(c.actor.user.role.as_str()) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    match repo::comment_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": comment_json(&m)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在"),
    }
}

pub(crate) async fn comments_create(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权创建评论");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cid = get_i64(&v, "post_id").or_else(|| get_i64(&v, "cid")).unwrap_or(0);
    if cid <= 0 {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 post_id（正整数内容 ID）");
    }
    let Some(content) = repo::content_by_id(&c.st.db, cid).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if content.allow_comment == 0 {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "该内容已关闭评论");
    }
    let Some(text) = get_str(&v, "text").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 text");
    };
    if text.chars().count() > 5000 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "text 过长（最多 5000 字）");
    }
    let status_in = get_str(&v, "status").unwrap_or_else(|| "approved".to_string());
    if !["approved", "waiting", "spam"].contains(&status_in.as_str()) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
    }
    if status_in == "spam" && !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "只有管理员或编辑可以把评论标记为 spam");
    }
    let u = &c.actor.user;
    let default_author = if !u.screen_name.trim().is_empty() {
        u.screen_name.clone()
    } else {
        u.name.clone()
    };
    let author = get_str(&v, "author")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_author);
    if author.chars().count() > 60 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "author 过长（最多 60 字）");
    }
    let mail = get_str(&v, "mail")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| u.mail.clone());
    if !mail.is_empty()
        && (mail.chars().count() > 200 || !mail.contains('@') || mail.contains([' ', '\r', '\n']))
    {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "mail 不是合法的邮箱地址");
    }
    let url = get_str(&v, "url")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| u.url.clone());
    if url.chars().count() > 300 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "url 过长（最多 300 字符）");
    }
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with('/')) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "url 需以 http://、https:// 或 / 开头");
    }
    let mut parent_id = get_i64(&v, "parent_id").unwrap_or(0);
    if parent_id < 0 {
        parent_id = 0;
    }
    if parent_id > 0 {
        match repo::comment_by_id(&c.st.db, parent_id).await.ok().flatten() {
            Some(p) if p.cid == cid && p.status == "approved" => {}
            _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "父评论不存在、未通过审核或不属于同一内容"),
        }
    }
    let input = repo::CommentInput {
        cid,
        parent_id,
        author_id: u.id,
        author: author.clone(),
        mail: mail.clone(),
        url: url.clone(),
        ip_prefix: c.ip.clone(),
        agent: "api".to_string(),
        text: text.clone(),
        status: status_in.clone(),
    };
    let new_id = match c.st.submit_comment(input).await {
        Ok(id) => id,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("评论入库失败：{e}")),
    };
    let rels = repo::rels_for_content(&c.st.db, cid).await.unwrap_or_default();
    let site = c.st.site_opts();
    let back = render_public::permalink(&content, &site, render_public::first_category_slug(&rels));
    let p_mail = if parent_id > 0 {
        repo::comment_by_id(&c.st.db, parent_id).await.ok().flatten().map(|p| p.mail)
    } else {
        None
    };
    crate::notify::comment_submitted(
        &c.st, &content.title, &back, &author, &mail, &text, &status_in, parent_id, p_mail,
    )
    .await;
    if c.st.plugins.has_hook("action.comment.created") || c.st.plugins.has_hook("action.comment.approved") {
        let payload = json!({
            "id": new_id, "post_id": cid, "cid": cid, "parent": parent_id,
            "author": author, "mail": mail, "url": url, "text": text, "status": status_in,
            "created_at": now(), "post_title": content.title, "post_url": back, "via": "api",
        })
        .to_string();
        if c.st.plugins.has_hook("action.comment.created") {
            c.st.plugins.run_action("action.comment.created", &c.st.db, &payload).await;
        }
        if status_in == "approved" && c.st.plugins.has_hook("action.comment.approved") {
            c.st.plugins.run_action("action.comment.approved", &c.st.db, &payload).await;
        }
    }
    crate::public::invalidate_after_comment_change(&c.st, cid).await;
    let _ = repo::audit(
        &c.st.db,
        u.id,
        "api.comment.create",
        &format!("comment#{new_id}"),
        &c.ip,
        &format!("post={cid} status={status_in}"),
    )
    .await;
    match repo::comment_by_id(&c.st.db, new_id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::CREATED, &json!({"item": comment_json(&m)})),
        None => json_response(StatusCode::CREATED, &json!({"item": {"id": new_id}})),
    }
}

pub(crate) async fn comment_update(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let Some(old) = repo::comment_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在");
    };
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let new_status = match get_str(&v, "status") {
        Some(s) => {
            if !["approved", "waiting", "spam"].contains(&s.as_str()) {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
            }
            s
        }
        None => old.status.clone(),
    };
    let new_text = match get_str(&v, "text") {
        Some(s) => {
            let t = s.trim().to_string();
            if t.is_empty() || t.chars().count() > 5000 {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "text 需为 1–5000 个字符");
            }
            t
        }
        None => old.text.clone(),
    };
    if get_str(&v, "status").is_none() && get_str(&v, "text").is_none() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少可更新字段（status / text）");
    }
    if new_text != old.text {
        if let Err(e) = repo::comment_set_text(&c.st.db, id, &new_text).await {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
        }
    }
    let status_changed = new_status != old.status;
    if status_changed {
        if let Err(e) = repo::comment_set_status(&c.st.db, id, &new_status).await {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
        }
        let _ = repo::recompute_comments_num(&c.st.db, old.cid).await;
    }
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.comment.update",
        &format!("comment#{id}"),
        &c.ip,
        &format!("status={} text_changed={}", new_status, new_text != old.text),
    )
    .await;
    if status_changed {
        if c.st.plugins.has_hook("action.comment.status_changed") {
            let ev = json!({"comment_id": id, "post_id": old.cid, "from": old.status, "to": new_status});
            c.st.plugins.run_action("action.comment.status_changed", &c.st.db, &ev.to_string()).await;
        }
        if new_status == "approved" && c.st.plugins.has_hook("action.comment.approved") {
            let ev = json!({
                "id": id, "post_id": old.cid, "author": old.author, "mail": old.mail,
                "text": new_text, "created_at": old.created_at, "via": "api",
            });
            c.st.plugins.run_action("action.comment.approved", &c.st.db, &ev.to_string()).await;
        }
    }
    crate::public::invalidate_after_comment_change(&c.st, old.cid).await;
    match repo::comment_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": comment_json(&m)})),
        None => json_response(StatusCode::OK, &json!({"item": {"id": id}})),
    }
}

pub(crate) async fn comment_delete_api(c: &Ctx, id: i64) -> Response {
    if !is_elevated(c.actor.user.role.as_str()) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let Some(m) = repo::comment_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在");
    };
    if let Err(e) = repo::comment_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::recompute_comments_num(&c.st.db, m.cid).await;
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.comment.delete",
        &format!("comment#{id}"),
        &c.ip,
        &format!("post={}", m.cid),
    )
    .await;
    if c.st.plugins.has_hook("action.comment.deleted") {
        let ev = json!({"comment_id": id, "post_id": m.cid, "parent_id": m.parent_id});
        c.st.plugins.run_action("action.comment.deleted", &c.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&c.st, m.cid).await;
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}
