use super::*;

pub(crate) async fn types_list(_c: &Ctx) -> Response {
    let regs = crate::site_ext::regs();
    json_response(
        StatusCode::OK,
        &json!({
            "content_types": regs.content_types,
            "taxonomies": regs.taxonomies,
            "crons": regs.crons,
        }),
    )
}

pub(crate) fn meta_json(m: &Meta) -> Value {
    json!({
        "id": m.id,
        "type": m.r#type,
        "name": m.name,
        "slug": m.slug,
        "description": m.description,
        "count": m.count,
        "sort_order": m.sort_order,
        "parent_id": m.parent_id,
        "url": crate::site_ext::term_url(m),
    })
}

pub(crate) fn valid_tax_type(t: &str) -> bool {
    t == "category" || t == "tag" || crate::site_ext::tax_def(t).is_some()
}

pub(crate) async fn metas_list(c: &Ctx) -> Response {
    let filter = c.query.get("type").map(|s| s.as_str()).filter(|s| !s.is_empty());
    if let Some(f) = filter {
        if !valid_tax_type(f) {
            return api_err(
                StatusCode::BAD_REQUEST,
                "invalid_field",
                "type 只能是 category、tag 或已注册的自定义分类法",
            );
        }
    }
    let mut types: Vec<String> = Vec::new();
    match filter {
        Some(f) => types.push(f.to_string()),
        None => {
            types.push("category".to_string());
            types.push("tag".to_string());
            for t in crate::site_ext::regs().taxonomies.iter() {
                types.push(t.name.clone());
            }
        }
    }
    let mut items: Vec<Value> = Vec::new();
    for t in &types {
        for m in repo::meta_list(&c.st.db, t).await.unwrap_or_default() {
            items.push(meta_json(&m));
        }
    }
    json_response(StatusCode::OK, &json!({"items": items}))
}

pub(crate) async fn metas_create(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "只有管理员或编辑可以创建分类/标签");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mtype = get_str(&v, "type").unwrap_or_else(|| "category".to_string());
    if !valid_tax_type(&mtype) {
        return api_err(
            StatusCode::BAD_REQUEST,
            "invalid_field",
            "type 只能是 category、tag 或已注册的自定义分类法",
        );
    }
    let Some(name) = get_str(&v, "name").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 name");
    };
    if name.chars().count() > 64 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "name 过长（最多 64 字）");
    }
    let slug = get_str(&v, "slug")
        .map(|s| pagella_core::util::slugify_ascii(&s))
        .unwrap_or_default();
    let description = get_str(&v, "description")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if description.chars().count() > 200 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "description 过长（最多 200 字）");
    }
    let sort_order = get_i64(&v, "sort_order").unwrap_or(0);
    let parent_raw = get_i64(&v, "parent_id").unwrap_or(0);
    let parent_id: i64 = if parent_raw <= 0 {
        0
    } else {
        match repo::meta_by_id(&c.st.db, parent_raw).await.ok().flatten() {
            Some(p) if p.r#type == mtype => parent_raw,
            _ => {
                return api_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_field",
                    "父级术语不存在或不属于同一分类法",
                )
            }
        }
    };
    if repo::meta_list(&c.st.db, &mtype)
        .await
        .unwrap_or_default()
        .iter()
        .any(|m| m.name == name)
    {
        return api_err(StatusCode::CONFLICT, "conflict", "同一分类法下已存在同名术语");
    }
    match repo::meta_create_full(&c.st.db, &name, &slug, &mtype, &description, sort_order, parent_id).await {
        Ok(id) => {
            let _ = repo::meta_recount(&c.st.db, id).await;
            if c.st.plugins.has_hook("action.meta.created") {
                let ev = json!({"type": mtype, "id": id, "name": name, "slug": slug, "parent_id": parent_id});
                c.st.plugins.run_action("action.meta.created", &c.st.db, &ev.to_string()).await;
            }
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                "api.meta.create",
                &name,
                &c.ip,
                &format!("type={mtype} id={id}"),
            )
            .await;
            let _ = c.st.bump_epoch().await;
            c.st.spawn_static_rebuild();
            match repo::meta_by_id(&c.st.db, id).await.ok().flatten() {
                Some(m) => json_response(StatusCode::CREATED, &json!({"item": meta_json(&m)})),
                None => json_response(StatusCode::CREATED, &json!({"item": {"id": id}})),
            }
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("创建失败：{e}")),
    }
}

pub(crate) async fn meta_get_api(c: &Ctx, id: i64) -> Response {
    match repo::meta_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": meta_json(&m)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "分类/标签不存在"),
    }
}

pub(crate) async fn meta_update_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "只有管理员或编辑可以修改分类/标签");
    }
    let Some(old) = repo::meta_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "分类/标签不存在");
    };
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if get_str(&v, "type").is_some() {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 不能通过 PATCH 修改");
    }
    let name = match get_str(&v, "name") {
        Some(s) => {
            let t = s.trim().to_string();
            if t.is_empty() {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "name 不能为空");
            }
            if t.chars().count() > 64 {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "name 过长（最多 64 字）");
            }
            t
        }
        None => old.name.clone(),
    };
    let slug = match get_str(&v, "slug") {
        Some(s) => {
            let t = pagella_core::util::slugify_ascii(&s);
            if t.is_empty() {
                old.slug.clone()
            } else {
                t
            }
        }
        None => old.slug.clone(),
    };
    let description = match get_str(&v, "description") {
        Some(s) => {
            let t = s.trim().to_string();
            if t.chars().count() > 200 {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "description 过长（最多 200 字）");
            }
            t
        }
        None => old.description.clone(),
    };
    let sort_order = get_i64(&v, "sort_order").unwrap_or(old.sort_order);
    let parent_raw = get_i64(&v, "parent_id").unwrap_or(old.parent_id);
    let parent_id: i64 = if parent_raw <= 0 || parent_raw == id {
        0
    } else {
        match repo::meta_by_id(&c.st.db, parent_raw).await.ok().flatten() {
            Some(p) if p.r#type == old.r#type => {
                let desc = repo::meta_descendant_ids(&c.st.db, &old.r#type, id).await.unwrap_or_default();
                if desc.contains(&parent_raw) {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", "父级不能选择当前术语的下级");
                }
                parent_raw
            }
            _ => {
                return api_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_field",
                    "父级术语不存在或不属于同一分类法",
                )
            }
        }
    };
    let mut changed: Vec<&'static str> = Vec::new();
    if old.name != name {
        changed.push("name");
    }
    if old.slug != slug {
        changed.push("slug");
    }
    if old.description != description {
        changed.push("description");
    }
    if old.sort_order != sort_order {
        changed.push("sort_order");
    }
    if old.parent_id != parent_id {
        changed.push("parent_id");
    }
    if changed.is_empty() {
        return json_response(
            StatusCode::OK,
            &json!({"item": meta_json(&old), "changed": Vec::<&str>::new()}),
        );
    }
    if let Err(e) = repo::meta_update_full(&c.st.db, id, &name, &slug, &description, sort_order, parent_id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.meta.update",
        &name,
        &c.ip,
        &format!("id={id} changed={}", changed.join(",")),
    )
    .await;
    if c.st.plugins.has_hook("action.meta.updated") {
        let ev = json!({"type": old.r#type, "id": id, "changed": &changed});
        c.st.plugins.run_action("action.meta.updated", &c.st.db, &ev.to_string()).await;
    }
    let _ = c.st.bump_epoch().await;
    c.st.spawn_static_rebuild();
    match repo::meta_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": meta_json(&m), "changed": changed})),
        None => json_response(StatusCode::OK, &json!({"changed": changed})),
    }
}

pub(crate) async fn meta_delete_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "只有管理员或编辑可以删除分类/标签");
    }
    let Some(m) = repo::meta_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "分类/标签不存在");
    };
    if let Err(e) = repo::meta_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = c.st.bump_epoch().await;
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.meta.delete",
        &m.name,
        &c.ip,
        &format!("type={} id={id}", m.r#type),
    )
    .await;
    if c.st.plugins.has_hook("action.meta.deleted") {
        let ev = json!({"type": m.r#type, "id": m.id, "name": m.name});
        c.st.plugins.run_action("action.meta.deleted", &c.st.db, &ev.to_string()).await;
    }
    c.st.spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}
