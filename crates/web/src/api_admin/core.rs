use super::*;

// ================= 共用小助手 =================

pub(crate) async fn need_password(c: &Ctx, v: &Value) -> Result<(), Response> {
    let Some(pw) = get_str(v, "password") else {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "missing_field",
            "缺少 password（危险操作需复验当前账号密码）",
        ));
    };
    if !verify_password_blocking(&c.st, c.actor.user.password_hash.clone(), pw).await {
        return Err(api_err(StatusCode::FORBIDDEN, "password_mismatch", "当前密码不正确"));
    }
    Ok(())
}

pub(crate) fn json_body_opt(c: &Ctx) -> Value {
    if c.body.is_empty() {
        return json!({});
    }
    serde_json::from_slice(&c.body).unwrap_or_else(|_| json!({}))
}

pub(crate) fn decode_base64(s: &str) -> Result<Vec<u8>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let s2: String = s.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    STANDARD.decode(s2.as_bytes()).map_err(|e| e.to_string())
}

pub(crate) fn bytes_from_zip_value(v: &Value) -> Result<Vec<u8>, Response> {
    let Some(s) = get_str(v, "zip_base64") else {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "missing_field",
            "缺少 zip_base64（主题/插件 zip 的 base64 内容）",
        ));
    };
    decode_base64(&s).map_err(|e| {
        api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("zip_base64 解码失败：{e}"))
    })
}

pub(crate) async fn audit(c: &Ctx, action: &str, target: &str, detail: &str) {
    let _ = repo::audit(&c.st.db, c.actor.user.id, action, target, &c.ip, detail).await;
}

pub(crate) async fn emit_user_updated(c: &Ctx, uid: i64, changed: &[&str]) {
    if changed.is_empty() || !c.st.plugins.has_hook("action.user.updated") {
        return;
    }
    let ev = json!({"user_id": uid, "changed": changed, "actor_id": c.actor.user.id});
    c.st.plugins.run_action("action.user.updated", &c.st.db, &ev.to_string()).await;
}

// ================= 分发入口 =================

/// 本模块负责的路径判定（在 consume Request 前由 lib.rs 调用）。
pub fn claims(path: &str) -> bool {
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
    matches!(
        rest.as_slice(),
        ["v1", "dashboard"]
            | ["v1", "audit"]
            | ["v1", "search"]
            | ["v1", "health"]
            | ["v1", "themes"]
            | ["v1", "themes", _]
            | ["v1", "themes", _, "activate"]
            | ["v1", "themes", _, "files"]
            | ["v1", "themes", _, "files", _]
            | ["v1", "themes", _, "settings"]
            | ["v1", "plugins"]
            | ["v1", "plugins", _]
            | ["v1", "plugins", _, "toggle"]
            | ["v1", "plugins", _, "settings"]
            | ["v1", "plugins", _, "ext", _]
            | ["v1", "plugins", _, "ext", _, _]
            | ["v1", "layout", "menu", _]
            | ["v1", "layout", "widgets", _]
            | ["v1", "tools", "backups"]
            | ["v1", "tools", "backups", _]
            | ["v1", "tools", "backups", _, "restore"]
            | ["v1", "tools", "backups", _, "download"]
            | ["v1", "tools", "export"]
            | ["v1", "tools", "import"]
            | ["v1", "tools", "rebuild"]
            | ["v1", "tools", "flush"]
            | ["v1", "tools", "check-update"]
            | ["v1", "profile"]
            | ["v1", "profile", "password"]
            | ["v1", "profile", "2fa", "enable"]
            | ["v1", "profile", "2fa", "confirm"]
            | ["v1", "profile", "2fa", "disable"]
            | ["v1", "profile", "webauthn"]
            | ["v1", "profile", "webauthn", "register-begin"]
            | ["v1", "profile", "webauthn", "register-finish"]
            | ["v1", "profile", "webauthn", _, "delete"]
    )
}

pub async fn dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = parse_pairs(req.uri().query().unwrap_or(""));
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let headers = parts.headers;
    let actor = match crate::api_ext::authenticate(&st, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if !st.rate_limit(&format!("api:{}", actor.token.id), 300, 60) {
        return api_err(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "请求过于频繁，请稍后再试（每令牌每分钟 300 次）",
        );
    }
    let body = if matches!(method, Method::POST | Method::PATCH | Method::PUT | Method::DELETE) {
        let limit = (st.cfg.server.max_body_mb.max(1) as usize) * 1024 * 1024 + 1024 * 1024;
        match axum::body::to_bytes(body, limit).await {
            Ok(b) => b,
            Err(_) => return api_err(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", "请求体过大"),
        }
    } else {
        Bytes::new()
    };
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
    let ctx = Ctx {
        st,
        actor,
        ip,
        query,
        body,
    };
    route(&method, &rest, &ctx).await
}

pub(crate) async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
    match rest {
        ["v1", "dashboard"] => match method.as_str() {
            "GET" => dashboard(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "audit"] => match method.as_str() {
            "GET" => audit_list(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "search"] => match method.as_str() {
            "GET" => search(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "health"] => match method.as_str() {
            "GET" => health(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes"] => match method.as_str() {
            "GET" => themes_list(c).await,
            "POST" => themes_upload(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes", slug, "activate"] => match method.as_str() {
            "POST" => theme_activate(c, slug).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes", slug, "files"] => match method.as_str() {
            "GET" => theme_files(c, slug).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes", slug, "files", file] => match method.as_str() {
            "PUT" | "PATCH" | "POST" => theme_file_save(c, slug, file).await,
            "DELETE" => theme_file_delete(c, slug, file).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes", slug, "settings"] => match method.as_str() {
            "GET" => theme_settings_get(c, slug).await,
            "PUT" | "PATCH" | "POST" => theme_settings_save(c, slug).await,
            _ => method_not_allowed(),
        },
        ["v1", "themes", slug] => match method.as_str() {
            "GET" => theme_get(c, slug).await,
            "DELETE" => theme_delete(c, slug).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins"] => match method.as_str() {
            "GET" => plugins_list(c).await,
            "POST" => plugins_upload(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins", id, "toggle"] => match method.as_str() {
            "POST" => plugin_toggle(c, id).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins", id, "settings"] => match method.as_str() {
            "GET" => plugin_settings_get(c, id).await,
            "PUT" | "PATCH" | "POST" => plugin_settings_save(c, id).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins", id, "ext", sub] => match method.as_str() {
            "GET" | "POST" => plugin_admin_ext(c, id, &[sub]).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins", id, "ext", a, b] => match method.as_str() {
            "GET" | "POST" => plugin_admin_ext(c, id, &[a, b]).await,
            _ => method_not_allowed(),
        },
        ["v1", "plugins", id] => match method.as_str() {
            "GET" => plugin_get(c, id).await,
            "DELETE" => plugin_delete(c, id).await,
            _ => method_not_allowed(),
        },
        ["v1", "layout", "menu", name] => match method.as_str() {
            "GET" => layout_menu_get(c, name).await,
            "PUT" | "PATCH" | "POST" => layout_menu_save(c, name).await,
            _ => method_not_allowed(),
        },
        ["v1", "layout", "widgets", area] => match method.as_str() {
            "GET" => layout_widgets_get(c, area).await,
            "PUT" | "PATCH" | "POST" => layout_widgets_save(c, area).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "backups"] => match method.as_str() {
            "GET" => tools_backups_list(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "backups", name, "restore"] => match method.as_str() {
            "POST" => tools_restore(c, name).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "backups", name, "download"] => match method.as_str() {
            "GET" => tools_download(c, name).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "backups", name] => match method.as_str() {
            "GET" => tools_backup_get(c, name).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "export"] => match method.as_str() {
            "GET" => tools_export(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "import"] => match method.as_str() {
            "POST" => tools_import(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "rebuild"] => match method.as_str() {
            "POST" => tools_rebuild(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "flush"] => match method.as_str() {
            "POST" => tools_flush(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tools", "check-update"] => match method.as_str() {
            "GET" => tools_check_update(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile"] => match method.as_str() {
            "GET" => profile_get(c).await,
            "PUT" | "PATCH" | "POST" => profile_save(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "password"] => match method.as_str() {
            "POST" => profile_password(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "2fa", "enable"] => match method.as_str() {
            "POST" => profile_2fa_enable(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "2fa", "confirm"] => match method.as_str() {
            "POST" => profile_2fa_confirm(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "2fa", "disable"] => match method.as_str() {
            "POST" => profile_2fa_disable(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "webauthn"] => match method.as_str() {
            "GET" => profile_webauthn_list(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "webauthn", "register-begin"] => match method.as_str() {
            "POST" => profile_webauthn_register_begin(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "webauthn", "register-finish"] => match method.as_str() {
            "POST" => profile_webauthn_register_finish(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "profile", "webauthn", id, "delete"] => match method.as_str() {
            "POST" | "DELETE" => profile_webauthn_delete(c, id).await,
            _ => method_not_allowed(),
        },
        _ => not_found(),
    }
}
