use super::*;

// ================= 插件 =================

pub(crate) fn ensure_plugins(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "plugins") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理插件"));
    }
    Ok(())
}

pub(crate) fn plugin_setting_json(s: &pagella_plugin::manifest::SettingDef) -> Value {
    json!({
        "key": s.key, "type": s.kind, "label": s.label, "description": s.description,
        "options": s.options.iter().map(|o| json!({"value": o.value, "label": o.label})).collect::<Vec<_>>(),
        "default": s.default_string(),
    })
}

pub(crate) async fn plugins_list(c: &Ctx) -> Response {
    if let Err(r) = ensure_plugins(c) {
        return r;
    }
    let items: Vec<Value> = c
        .st
        .plugins
        .list()
        .iter()
        .map(|p| {
            json!({
                "id": p.id, "name": p.name, "version": p.version, "api": p.api,
                "author": p.author, "description": p.description, "hooks": p.hooks,
                "capabilities": p.capabilities, "enabled": p.enabled, "builtin": p.builtin,
                "runnable": p.runnable, "reason": p.reason, "runtime": p.runtime,
                "stream": p.stream, "entry": p.entry,
            })
        })
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64}))
}

pub(crate) async fn plugins_upload(c: &Ctx) -> Response {
    if let Err(r) = ensure_plugins(c) {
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
    match c.st.plugins.import_zip(&bytes) {
        Ok(id) => {
            audit(c, "plugin.upload", &id, "zip 导入").await;
            let _ = c.st.reload_plugins().await;
            let _ = c.st.bump_epoch().await;
            json_response(StatusCode::CREATED, &json!({"id": id}))
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    }
}

pub(crate) fn find_plugin(c: &Ctx, id: &str) -> Option<pagella_plugin::PluginInfo> {
    c.st.plugins.list().into_iter().find(|x| x.id == id)
}

pub(crate) async fn plugin_get(c: &Ctx, id: &str) -> Response {
    if let Err(r) = ensure_plugins(c) {
        return r;
    }
    let Some(p) = find_plugin(c, id) else {
        return not_found();
    };
    let site = c.st.site_opts();
    let settings: Vec<Value> = p
        .settings
        .iter()
        .map(|s| {
            let mut v = plugin_setting_json(s);
            let key = format!("plugin.{id}.setting.{}", s.key);
            v["value"] = json!(site.map.get(&key).cloned().unwrap_or_else(|| s.default_string()));
            v
        })
        .collect();
    json_response(
        StatusCode::OK,
        &json!({
            "id": p.id, "name": p.name, "version": p.version, "api": p.api,
            "author": p.author, "description": p.description, "hooks": p.hooks,
            "capabilities": p.capabilities, "enabled": p.enabled, "builtin": p.builtin,
            "runnable": p.runnable, "reason": p.reason, "runtime": p.runtime,
            "stream": p.stream, "entry": p.entry, "log_path": c.st.plugins.log_path(id).display().to_string(),
            "settings": settings,
        }),
    )
}

pub(crate) async fn plugin_toggle(c: &Ctx, id: &str) -> Response {
    if let Err(r) = ensure_plugins(c) {
        return r;
    }
    let Some(p) = find_plugin(c, id) else {
        return not_found();
    };
    let write_before = crate::admin::content::has_write_path_filter(&c.st);
    let new_val = if p.enabled { "0" } else { "1" };
    let key = format!("plugin.{id}.enabled");
    if new_val == "0" {
        let _ = c
            .st
            .plugins
            .run_action("lifecycle.deactivate", &c.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if let Err(e) = repo::opt_set(&c.st.db, &key, new_val).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.reload_plugins().await;
    let _ = c.st.bump_epoch().await;
    audit(c, if new_val == "1" { "plugin.enable" } else { "plugin.disable" }, id, "").await;
    if new_val == "1" {
        let _ = c
            .st
            .plugins
            .run_action("lifecycle.activate", &c.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if write_before || crate::admin::content::has_write_path_filter(&c.st) {
        crate::admin::content::spawn_plugin_change_rebuild(&c.st);
    } else {
        let _ = crate::static_pages::rotate_to_old(&c.st);
        Arc::clone(&c.st).spawn_static_rebuild();
    }
    json_response(StatusCode::OK, &json!({"id": id, "enabled": new_val == "1"}))
}

pub(crate) async fn plugin_settings_get(c: &Ctx, id: &str) -> Response {
    plugin_get(c, id).await
}

pub(crate) async fn plugin_settings_save(c: &Ctx, id: &str) -> Response {
    if let Err(r) = ensure_plugins(c) {
        return r;
    }
    let Some(p) = find_plugin(c, id) else {
        return not_found();
    };
    let body = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for s in &p.settings {
        let val = match body.get(&s.key) {
            Some(Value::String(x)) => x.clone(),
            Some(Value::Bool(b)) => if *b { "1".into() } else { "0".into() },
            Some(Value::Number(n)) => n.to_string(),
            _ => {
                let alt = body.get(format!("s_{}", s.key));
                match alt {
                    Some(Value::String(x)) => x.clone(),
                    _ => if s.kind == "bool" { "0".to_string() } else { String::new() },
                }
            }
        };
        pairs.push((format!("plugin.{id}.setting.{}", s.key), val));
    }
    if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.reload_plugins().await;
    let _ = c.st.bump_epoch().await;
    audit(c, "plugin.settings", id, "更新插件设置").await;
    if crate::admin::content::has_write_path_filter(&c.st) {
        crate::admin::content::spawn_plugin_change_rebuild(&c.st);
    }
    json_response(StatusCode::OK, &json!({"id": id, "saved": true}))
}

pub(crate) async fn plugin_delete(c: &Ctx, id: &str) -> Response {
    if let Err(r) = ensure_plugins(c) {
        return r;
    }
    let Some(p) = find_plugin(c, id) else {
        return not_found();
    };
    if p.builtin {
        return api_err(StatusCode::BAD_REQUEST, "invalid_plugin", "内置插件不可删除");
    }
    let write_before = crate::admin::content::has_write_path_filter(&c.st);
    match c.st.plugins.uninstall_plugin(id, &c.st.db).await {
        Ok(()) => {
            let _ = c.st.reload_plugins().await;
            let _ = c.st.bump_epoch().await;
            audit(c, "plugin.uninstall", id, "卸载用户插件（生命周期钩子 / 任务取消 / 设置清理）").await;
            if write_before || crate::admin::content::has_write_path_filter(&c.st) {
                crate::admin::content::spawn_plugin_change_rebuild(&c.st);
            } else {
                let _ = crate::static_pages::rotate_to_old(&c.st);
                Arc::clone(&c.st).spawn_static_rebuild();
            }
            json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "delete_failed", &format!("{e:#}")),
    }
}

pub(crate) async fn plugin_admin_ext(c: &Ctx, id: &str, rest: &[&str]) -> Response {
    if !can(&c.actor.user.role, "plugins") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权访问插件扩展页");
    }
    let path = format!("/{}", rest.join("/"));
    let query: serde_json::Map<String, Value> = c
        .query
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let body_text = String::from_utf8_lossy(&c.body).to_string();
    let input = json!({
        "method": "GET",
        "path": path,
        "query": query,
        "body": body_text,
        "user_id": c.actor.user.id,
    })
    .to_string();
    let Some(out) = c.st.plugins.admin_page(id, &c.st.db, &input).await else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "插件不存在、未启用、未声明 admin_page 权限，或没有返回内容");
    };
    // 与后台逻辑一致：插件可返回结构化 {status, content-type, body} 或纯文本。
    if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&out) {
        let status = m.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
        let ct = m
            .get("content-type")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let body = m.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let sc = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
        let mut resp = Response::builder().status(sc);
        if let Some(ct) = ct {
            resp = resp.header(header::CONTENT_TYPE, ct);
        }
        return resp.body(Body::from(body)).unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let mut resp = Response::builder().status(StatusCode::OK);
    resp = resp.header(header::CONTENT_TYPE, "text/html; charset=utf-8");
    resp.body(Body::from(out)).unwrap_or_else(|_| Response::new(Body::empty()))
}
