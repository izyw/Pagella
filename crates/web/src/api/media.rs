use super::*;

pub(crate) fn media_json(m: &Media) -> Value {
    json!({
        "id": m.id,
        "path": m.path,
        "url": format!("/media/{}", m.path),
        "mime": m.mime,
        "width": m.width,
        "height": m.height,
        "bytes": m.bytes,
        "author_id": m.author_id,
        "created_at": m.created_at,
        "title": m.title,
        "alt": m.alt,
        "caption": m.caption,
        "variants": serde_json::from_str::<Value>(&m.variants).unwrap_or(Value::Array(Vec::new())),
    })
}

pub(crate) async fn media_list_api(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权访问媒体库");
    }
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let (rows, total) = match repo::media_list(&c.st.db, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let (items, total) = if role == "author" {
        let mine: Vec<Value> = rows.iter().filter(|m| m.author_id == c.actor.user.id).map(media_json).collect();
        let n = mine.len() as i64;
        (mine, n)
    } else {
        (rows.iter().map(media_json).collect::<Vec<Value>>(), total)
    };
    json_response(
        StatusCode::OK,
        &json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    )
}

pub(crate) async fn media_get_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权访问媒体库");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能访问自己上传的媒体");
    }
    json_response(StatusCode::OK, &json!({"item": media_json(&m)}))
}

pub(crate) async fn media_upload_api(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无媒体上传权限");
    }
    if !c.st.rate_limit(&format!("upload:{}", c.actor.user.id), 60, 3600) {
        return api_err(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "上传过于频繁（每小时最多 60 次）");
    }
    let ct = c
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let data: Vec<u8> = if ct.starts_with("multipart/form-data") {
        let parts = match crate::admin::parse_multipart(&c.headers, &c.body) {
            Ok(p) => p,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_multipart", &e),
        };
        match parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) {
            Some(f) => f.data,
            None => return api_err(StatusCode::BAD_REQUEST, "missing_field", "multipart 缺少 file 文件字段"),
        }
    } else {
        let v = match json_body(c) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let Some(b64) = get_str(&v, "data") else {
            return api_err(
                StatusCode::BAD_REQUEST,
                "missing_field",
                "需要 multipart 文件（字段 file）或 JSON 字段 data（base64 编码的图片）",
            );
        };
        use base64::Engine as _;
        match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
            Ok(d) => d,
            Err(_) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "data 不是合法的 base64"),
        }
    };
    match crate::media::store_upload(&c.st, data, c.actor.user.id).await {
        Ok(id) => {
            let m = repo::media_by_id(&c.st.db, id).await.ok().flatten();
            let (path, mime, w, h) = match &m {
                Some(m) => (m.path.clone(), m.mime.clone(), m.width, m.height),
                None => (String::new(), String::new(), 0, 0),
            };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                "api.media.upload",
                &path,
                &c.ip,
                &format!("id={id} {w}x{h} {mime}"),
            )
            .await;
            if c.st.plugins.has_hook("action.media.uploaded") {
                let ev = json!({"media_id": id, "id": id, "path": path, "mime": mime, "width": w, "height": h});
                c.st.plugins.run_action("action.media.uploaded", &c.st.db, &ev.to_string()).await;
            }
            match &m {
                Some(m) => json_response(
                    StatusCode::CREATED,
                    &json!({"item": media_json(m), "id": id, "url": format!("/media/{}", m.path)}),
                ),
                None => json_response(StatusCode::CREATED, &json!({"id": id})),
            }
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "invalid_file", &format!("{e:#}")),
    }
}

pub(crate) fn take_meta_str(v: &Value, key: &str, max: usize) -> Result<Option<String>, String> {
    match v.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(String::new())),
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            if t.chars().count() > max {
                return Err(format!("{key} 过长（最多 {max} 字）"));
            }
            Ok(Some(t))
        }
        Some(_) => Err(format!("{key} 必须是字符串")),
    }
}

pub(crate) async fn media_update_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权修改媒体");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能修改自己上传的媒体");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let title = match take_meta_str(&v, "title", 200) {
        Ok(Some(x)) => x,
        Ok(None) => m.title.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    let alt = match take_meta_str(&v, "alt", 300) {
        Ok(Some(x)) => x,
        Ok(None) => m.alt.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    let caption = match take_meta_str(&v, "caption", 500) {
        Ok(Some(x)) => x,
        Ok(None) => m.caption.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    if v.get("title").is_none() && v.get("alt").is_none() && v.get("caption").is_none() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少可更新字段（title / alt / caption）");
    }
    if let Err(e) = repo::media_update_meta(&c.st.db, id, &title, &alt, &caption).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.media.update", &m.path, &c.ip, &format!("id={id}")).await;
    match repo::media_by_id(&c.st.db, id).await.ok().flatten() {
        Some(x) => json_response(StatusCode::OK, &json!({"item": media_json(&x)})),
        None => json_response(StatusCode::OK, &json!({"item": {"id": id}})),
    }
}

pub(crate) async fn media_delete_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权删除媒体");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能删除自己上传的媒体");
    }
    crate::media::remove_files(&c.st, &m.path, &m.variants);
    if let Err(e) = repo::media_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.media.delete", &m.path, &c.ip, &format!("id={id}")).await;
    if c.st.plugins.has_hook("action.media.deleted") {
        let ev = json!({"media_id": id, "path": m.path});
        c.st.plugins.run_action("action.media.deleted", &c.st.db, &ev.to_string()).await;
    }
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}
