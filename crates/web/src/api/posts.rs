use super::*;

pub(crate) async fn posts_list(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    let qtype = c
        .query
        .get("type")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty() && crate::site_ext::is_registered_type(s));
    let status = c.query.get("status").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let author_filter = if role == "author" { Some(c.actor.user.id) } else { None };
    let (rows, total) = match repo::api_list_contents(&c.st.db, qtype, status, author_filter, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let ids: Vec<i64> = rows.iter().map(|x| x.id).collect();
    let rels = repo::rels_for_contents(&c.st.db, &ids).await.unwrap_or_default();
    let fields_map = repo::fields_for_contents(&c.st.db, &ids).await.unwrap_or_default();
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            content_json(
                &c.st,
                r,
                rels.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[]),
                fields_map.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[]),
            )
        })
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit, "offset": offset}))
}

pub(crate) async fn posts_create(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let kind_owned = match get_str(&v, "type") {
        Some(t) if crate::site_ext::is_registered_type(&t) => t,
        Some(_) => {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 只能是 post、page 或已注册的自定义类型")
        }
        None => "post".to_string(),
    };
    let kind = kind_owned.as_str();
    let Some(title) = get_str(&v, "title") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 title");
    };
    if title.trim().is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "title 不能为空");
    }
    let status = get_str(&v, "status").unwrap_or_else(|| "draft".to_string());
    if !valid_status(&status) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting / scheduled");
    }
    let categories = match get_str_list(&v, "categories") {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let tags = match get_str_list(&v, "tags") {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let fields = match parse_fields(&v) {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let draft = ContentDraft {
        id: 0,
        kind: kind.to_string(),
        title,
        slug: get_str(&v, "slug").unwrap_or_default(),
        text: get_str(&v, "text").unwrap_or_default(),
        status,
        created_at: get_i64(&v, "created_at").filter(|t| *t > 0),
        allow_comment: get_bool(&v, "allow_comment").map(|b| if b { 1 } else { 0 }).unwrap_or(1),
        password: get_str(&v, "password").unwrap_or_default(),
        template: get_str(&v, "template").unwrap_or_default(),
        sort_order: get_i64(&v, "sort_order").unwrap_or(0),
        cover_media_id: get_i64(&v, "cover_media_id"),
        sticky: get_bool(&v, "sticky").unwrap_or(false),
        url_path: get_str(&v, "url_path").unwrap_or_default(),
        categories,
        tags,
        fields,
        author_id: c.actor.user.id,
        modified_at: now(),
        lang: get_str(&v, "lang").unwrap_or_default(),
        translation_key: get_str(&v, "translation_key").unwrap_or_default(),
        aliases: get_str_list(&v, "aliases").ok().flatten().unwrap_or_default(),
    };
    match content_write(&c.st, role, c.actor.user.id, draft).await {
        Ok(ok) => {
            let verb = if kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.create"),
                &ok.slug,
                &c.ip,
                &format!("id={} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::CREATED).await
        }
        Err(e) => write_err_to_api(e),
    }
}

pub(crate) async fn post_get(c: &Ctx, id: i64) -> Response {
    let Some(row) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if !can_view(c, &row) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问该作者的内容");
    }
    let rels = repo::rels_for_content(&c.st.db, id).await.unwrap_or_default();
    let fields = repo::fields_for_content(&c.st.db, id).await.unwrap_or_default();
    json_response(StatusCode::OK, &json!({"item": content_json(&c.st, &row, &rels, &fields)}))
}

pub(crate) async fn post_update(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能编辑自己的文章");
    }
    if let Some(t) = get_str(&v, "type") {
        if t != ex.r#type {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 不能通过 PATCH 修改");
        }
    }
    let status = match get_str(&v, "status") {
        Some(s) => {
            if !valid_status(&s) {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting / scheduled");
            }
            s
        }
        None => ex.status.clone(),
    };
    let ex_rels = repo::rels_for_content(&c.st.db, id).await.unwrap_or_default();
    let categories = match get_str_list(&v, "categories") {
        Ok(Some(x)) => x,
        Ok(None) => ex_rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let tags = match get_str_list(&v, "tags") {
        Ok(Some(x)) => x,
        Ok(None) => ex_rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let fields = match parse_fields(&v) {
        Ok(Some(x)) => x,
        Ok(None) => repo::fields_for_content(&c.st.db, id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let draft = ContentDraft {
        id,
        kind: ex.r#type.clone(),
        title: get_str(&v, "title").unwrap_or_else(|| ex.title_raw.clone()),
        slug: get_str(&v, "slug").unwrap_or_else(|| ex.slug.clone()),
        text: get_str(&v, "text").unwrap_or_else(|| ex.text.clone()),
        status,
        created_at: None,
        allow_comment: get_bool(&v, "allow_comment")
            .map(|b| if b { 1 } else { 0 })
            .unwrap_or(ex.allow_comment),
        password: get_str(&v, "password").unwrap_or_else(|| ex.password.clone()),
        template: get_str(&v, "template").unwrap_or_else(|| ex.template.clone()),
        sort_order: get_i64(&v, "sort_order").unwrap_or(ex.sort_order),
        cover_media_id: match v.get("cover_media_id") {
            None => ex.cover_media_id,
            Some(Value::Null) => None,
            Some(x) => x.as_i64(),
        },
        sticky: get_bool(&v, "sticky").unwrap_or(ex.sticky != 0),
        url_path: get_str(&v, "url_path").unwrap_or_else(|| ex.url_path.clone()),
        categories,
        tags,
        fields,
        author_id: ex.author_id,
        modified_at: now(),
        lang: get_str(&v, "lang").unwrap_or_else(|| ex.lang.clone()),
        translation_key: get_str(&v, "translation_key").unwrap_or_else(|| ex.translation_key.clone()),
        aliases: match v.get("aliases") {
            None => repo::redirects_for_content(&c.st.db, id).await.unwrap_or_default(),
            Some(_) => match get_str_list(&v, "aliases") {
                Ok(x) => x.unwrap_or_default(),
                Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
            },
        },
    };
    match content_write(&c.st, role, c.actor.user.id, draft).await {
        Ok(ok) => {
            let verb = if ok.kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.update"),
                &ok.slug,
                &c.ip,
                &format!("id={} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::OK).await
        }
        Err(e) => write_err_to_api(e),
    }
}

pub(crate) async fn post_delete(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能删除自己的文章");
    }
    if let Err(e) = repo::content_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::meta_recount_all(&c.st.db).await;
    let _ = c.st.bump_epoch().await;
    if ex.status == "publish" {
        // 已发布内容被删除：轮换静态目录，避免已删页面继续由静态文件直出。
        let _ = crate::static_pages::rotate_to_old(&c.st);
    }
    c.st.plugins
        .run_action(
            "action.post.deleted",
            &c.st.db,
            &json!({"post_id": id, "id": id, "slug": ex.slug, "title": ex.title}).to_string(),
        )
        .await;
    let verb = if ex.r#type == "page" { "page" } else { "post" };
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        &format!("api.{verb}.delete"),
        &ex.slug,
        &c.ip,
        &format!("id={id} title={}", ex.title),
    )
    .await;
    c.st.spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}

/// GET /api/v1/posts/{id}/revisions：修订历史（新的在前，最多 100 条）。
pub(crate) async fn post_revisions_get(c: &Ctx, id: i64) -> Response {
    let Some(row) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if !can_view(c, &row) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问该作者的内容");
    }
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(50).clamp(1, 100);
    let rows = match repo::revisions_for_content(&c.st.db, id, limit).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询修订失败：{e}")),
    };
    let total = repo::revisions_count(&c.st.db, id).await.unwrap_or(rows.len() as i64);
    let items: Vec<Value> = rows.iter().map(revision_json).collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit}))
}

/// POST /api/v1/posts/{id}/revisions/{rid}/restore：回滚到指定修订（回滚前的当前版本自动进入修订历史）。
pub(crate) async fn post_revision_restore(c: &Ctx, id: i64, rid: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能编辑自己的文章");
    }
    if repo::revision_by_id(&c.st.db, id, rid).await.ok().flatten().is_none() {
        return api_err(StatusCode::NOT_FOUND, "not_found", "修订版本不存在");
    }
    match restore_revision(&c.st, role, c.actor.user.id, id, rid).await {
        Ok(ok) => {
            let verb = if ok.kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.revision.restore"),
                &ok.slug,
                &c.ip,
                &format!("id={} revision={rid} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::OK).await
        }
        Err(e) => write_err_to_api(e),
    }
}
