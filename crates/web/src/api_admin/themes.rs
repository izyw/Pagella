use super::*;

// ================= 主题 =================

pub(crate) fn ensure_themes(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "themes") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理主题"));
    }
    Ok(())
}

pub(crate) fn theme_list_item(c: &Ctx, t: &pagella_theme::ThemeInfo) -> Value {
    let site = c.st.site_opts();
    let _ = site;
    json!({
        "slug": t.slug, "name": t.name, "version": t.version, "api": t.api,
        "author": t.author, "description": t.description, "parent": t.parent,
        "builtin": t.builtin, "active": t.active, "editable": t.editable,
    })
}

pub(crate) async fn themes_list(c: &Ctx) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    let active = c.st.site_opts().theme();
    let items: Vec<Value> = c
        .st
        .themes
        .discover(&active)
        .iter()
        .map(|t| theme_list_item(c, t))
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64, "active": active.to_string()}))
}

pub(crate) async fn themes_upload(c: &Ctx) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let bytes = match bytes_from_zip_value(&v) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match c.st.themes.import_zip(&bytes) {
        Ok(slug) => {
            audit(c, "theme.upload", &slug, "zip 导入").await;
            if c.st.plugins.has_hook("action.theme.installed") {
                let version = c.st.themes.read_manifest(&slug).map(|m| m.version).unwrap_or_default();
                let ev = json!({"slug": slug, "version": version, "source": "upload"});
                c.st.plugins.run_action("action.theme.installed", &c.st.db, &ev.to_string()).await;
            }
            let m = c.st.themes.read_manifest(&slug).ok();
            json_response(
                StatusCode::CREATED,
                &json!({"slug": slug, "name": m.as_ref().map(|x| x.name.clone()).unwrap_or_default(), "version": m.as_ref().map(|x| x.version.clone()).unwrap_or_default()}),
            )
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    }
}

pub(crate) async fn theme_get(c: &Ctx, slug: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    if !c.st.themes.exists(slug) {
        return not_found();
    }
    let m = match c.st.themes.read_manifest(slug) {
        Ok(m) => m,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e:#}")),
    };
    let active = c.st.site_opts().theme();
    let files = c.st.themes.list_files(slug).unwrap_or_default();
    let defaults = c.st.themes.merged_setting_defaults(slug);
    let merged = c.st.themes.merged_settings(slug);
    let site = c.st.site_opts();
    let settings: Vec<Value> = merged
        .iter()
        .map(|s| {
            let key = format!("theme.{slug}.{}", s.key);
            let val = site.map.get(&key).cloned().unwrap_or_else(|| defaults.get(&s.key).cloned().unwrap_or_default());
            json!({
                "key": s.key, "type": s.kind, "label": s.label, "description": s.description,
                "options": s.options.iter().map(|o| json!({"value": o.value, "label": o.label})).collect::<Vec<_>>(),
                "value": val, "default": defaults.get(&s.key).cloned().unwrap_or_default(),
            })
        })
        .collect();
    json_response(
        StatusCode::OK,
        &json!({
            "slug": slug, "name": m.name, "version": m.version, "api": m.api,
            "author": m.author, "description": m.description, "parent": m.parent,
            "active": active.as_ref() == slug, "settings": settings,
            "files": files.iter().map(|f| json!({"path": f.path, "size": f.size, "editable": f.editable})).collect::<Vec<_>>(),
        }),
    )
}

pub(crate) async fn theme_activate(c: &Ctx, slug: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    let _ = json_body_opt(c);
    let validate = c.st.themes.validate_for_activation(slug);
    match validate {
        Ok(_) => {}
        Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_theme", &format!("{e:#}")),
    }
    if let Err(e) = repo::opt_set(&c.st.db, "theme", slug).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.bump_epoch().await;
    if let Err(e) = c.st.reload_theme() {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e:#}"));
    }
    audit(c, "theme.activate", slug, "激活主题并重建静态页").await;
    c.st.plugins
        .run_action("action.theme.activated", &c.st.db, &json!({"slug": slug}).to_string())
        .await;
    let _ = crate::static_pages::rotate_to_old(&c.st);
    Arc::clone(&c.st).spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"slug": slug, "active": true}))
}

pub(crate) async fn theme_delete(c: &Ctx, slug: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    let active = c.st.site_opts().theme();
    match c.st.themes.delete_theme(slug, &active) {
        Ok(()) => {
            audit(c, "theme.delete", slug, "删除用户主题").await;
            if c.st.plugins.has_hook("action.theme.deleted") {
                let ev = json!({"slug": slug});
                c.st.plugins.run_action("action.theme.deleted", &c.st.db, &ev.to_string()).await;
            }
            json_response(StatusCode::OK, &json!({"deleted": true, "slug": slug}))
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "delete_failed", &format!("{e:#}")),
    }
}

pub(crate) async fn theme_files(c: &Ctx, slug: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    if !c.st.themes.exists(slug) {
        return not_found();
    }
    let files = c.st.themes.list_files(slug).unwrap_or_default();
    let editable: Vec<_> = files.iter().filter(|f| f.editable).collect();
    let want = c.query.get("f").cloned();
    let current = want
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
        c.st.themes.read_file(slug, &current).unwrap_or_default()
    };
    json_response(
        StatusCode::OK,
        &json!({
            "slug": slug,
            "files": editable.iter().map(|f| json!({"path": f.path, "size": f.size})).collect::<Vec<_>>(),
            "current": current, "content": content,
        }),
    )
}

pub(crate) async fn theme_file_save(c: &Ctx, slug: &str, file: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(content) = get_str(&v, "content") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 content");
    };
    let path = get_str(&v, "path").unwrap_or_else(|| file.to_string());
    let path = if path.is_empty() { file.to_string() } else { path };
    match c.st.themes.save_file(slug, &path, &content) {
        Ok(saved) => {
            let active = c.st.site_opts().theme();
            if slug == active.as_ref() {
                let _ = c.st.reload_theme();
                let _ = c.st.bump_epoch().await;
                crate::static_pages::notify_dep_changed(&c.st, &format!("template:{path}"));
            }
            audit(c, "theme.file.save", &format!("{slug}/{path}"), "在线保存模板/资源").await;
            json_response(StatusCode::OK, &json!({"slug": slug, "path": saved.display().to_string()}))
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "save_failed", &format!("{e:#}")),
    }
}

pub(crate) async fn theme_file_delete(c: &Ctx, slug: &str, _file: &str) -> Response {
    // 主题引擎没有单文件删除 API：删除整主题走 DELETE /themes/{slug}。
    let _ = (c, slug);
    api_err(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "主题文件不能单独删除；如需删除主题请用 DELETE /api/v1/themes/{slug}",
    )
}

pub(crate) async fn theme_settings_get(c: &Ctx, slug: &str) -> Response {
    theme_get(c, slug).await
}

pub(crate) async fn theme_settings_save(c: &Ctx, slug: &str) -> Response {
    if let Err(r) = ensure_themes(c) {
        return r;
    }
    if let Err(e) = c.st.themes.read_manifest(slug) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e:#}"));
    }
    let body = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(obj) = body.as_object() else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_body", "请求体必须是 JSON 对象：{\"<设置key>\": <值>}");
    };
    // PATCH 语义：只更新请求体里出现的键，未出现的键保持原值。
    // 值可为字符串、布尔（存 "1"/"0"）、数字或 null（清空为 ""，bool 清为 "0"）；
    // key 也可带 `s_` 前缀（与后台表单字段名一致）。未知 key 忽略并在响应 ignored 中回报。
    let merged = c.st.themes.merged_settings(slug);
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut ignored: Vec<String> = Vec::new();
    for (raw_key, v) in obj {
        let key = raw_key.strip_prefix("s_").unwrap_or(raw_key.as_str());
        let Some(def) = merged.iter().find(|s| s.key == key) else {
            ignored.push(raw_key.clone());
            continue;
        };
        let val = match v {
            Value::String(x) => x.clone(),
            Value::Bool(b) => {
                if *b {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            Value::Number(n) => n.to_string(),
            Value::Null => {
                if def.kind == "bool" {
                    "0".to_string()
                } else {
                    String::new()
                }
            }
            _ => {
                ignored.push(raw_key.clone());
                continue;
            }
        };
        pairs.push((format!("theme.{slug}.{}", def.key), val));
    }
    if !pairs.is_empty() {
        if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
        }
        let _ = c.st.bump_epoch().await;
        if slug == c.st.site_opts().theme().as_ref() {
            let _ = c.st.reload_theme();
        }
        audit(c, "theme.file.save", slug, "保存主题设置").await;
        let _ = crate::static_pages::rotate_to_old(&c.st);
        Arc::clone(&c.st).spawn_static_rebuild();
    }
    json_response(
        StatusCode::OK,
        &json!({"slug": slug, "saved": true, "updated": pairs.len(), "ignored": ignored}),
    )
}
