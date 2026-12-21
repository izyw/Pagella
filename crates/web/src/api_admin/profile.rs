use super::*;

// ================= 个人安全 =================

pub(crate) async fn profile_get(c: &Ctx) -> Response {
    let u = &c.actor.user;
    let email_code = c.st.cfg.security.login_email_code;
    let mut v = user_json(u);
    v["email_code_login"] = json!(email_code);
    v["pending_2fa"] = json!(c.st.mem.lock().map(|g| g.pending_2fa.contains_key(&u.id)).unwrap_or(false));
    json_response(StatusCode::OK, &json!({"item": v}))
}

pub(crate) async fn profile_save(c: &Ctx) -> Response {
    let u = c.actor.user.clone();
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let screen_name = get_str(&v, "screen_name").unwrap_or_else(|| u.screen_name.clone());
    let mail = get_str(&v, "mail").unwrap_or_else(|| u.mail.clone());
    let url = get_str(&v, "url").unwrap_or_else(|| u.url.clone());
    let timezone_raw = get_str(&v, "timezone").unwrap_or_else(|| u.timezone.clone());
    let mail_t = mail.trim().to_string();
    if mail_t.is_empty() || !mail_t.contains('@') {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "邮箱格式不正确");
    }
    let timezone = if timezone_raw.trim().is_empty() {
        c.st.site_opts().tz_name_str().to_string()
    } else if tz_parse(&timezone_raw).is_ok() {
        timezone_raw.trim().to_string()
    } else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "时区非法：需要 IANA 名称，如 Asia/Shanghai");
    };
    let mut changed: Vec<&str> = Vec::new();
    if mail_t != u.mail {
        changed.push("email");
    }
    if screen_name != u.screen_name || url != u.url || timezone != u.timezone {
        changed.push("profile");
    }
    if let Err(e) = repo::user_update(&c.st.db, u.id, &screen_name, &mail_t, &url, &timezone, &u.role).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    emit_user_updated(c, u.id, &changed).await;
    audit(c, "user.update", &u.name, "修改个人资料").await;
    match repo::user_by_id(&c.st.db, u.id).await {
        Ok(Some(fresh)) => json_response(StatusCode::OK, &json!({"item": user_json(&fresh)})),
        _ => json_response(StatusCode::OK, &json!({"updated": true, "id": u.id})),
    }
}

pub(crate) async fn profile_password(c: &Ctx) -> Response {
    let u = c.actor.user.clone();
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(old) = get_str(&v, "old_password").or_else(|| get_str(&v, "old")).or_else(|| get_str(&v, "current_password")) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 old_password（当前密码）");
    };
    let Some(new_pw) = get_str(&v, "new_password").or_else(|| get_str(&v, "new")).or_else(|| get_str(&v, "password")) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 new_password（新密码）");
    };
    if !verify_password_blocking(&c.st, u.password_hash.clone(), old.clone()).await {
        return api_err(StatusCode::FORBIDDEN, "password_mismatch", "当前密码不正确");
    }
    if new_pw.len() < 10 || password_is_weak(&new_pw) || new_pw == u.name || new_pw == old {
        return api_err(
            StatusCode::BAD_REQUEST,
            "invalid_field",
            "新密码至少 10 位、不能是弱口令、不能与登录名或旧密码相同",
        );
    }
    let hash = match crate::api_ext::hash_password_blocking(&c.st, new_pw).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if let Err(e) = repo::user_set_password(&c.st.db, u.id, &hash).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    // 与后台一致：保留当前令牌（API 客户端仍可用），踢其他会话。
    let _ = repo::session_delete_user(&c.st.db, u.id, None).await;
    emit_user_updated(c, u.id, &["password"]).await;
    audit(c, "user.password", &u.name, "自行修改密码").await;
    json_response(StatusCode::OK, &json!({"updated": true, "id": u.id}))
}

pub(crate) async fn profile_2fa_enable(c: &Ctx) -> Response {
    let u = c.actor.user.clone();
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = need_password(c, &v).await {
        return r;
    }
    let secret = totp_new_secret();
    c.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .insert(u.id, secret.clone());
    let site = c.st.site_opts();
    let issuer = site.get_or("site_name", "Pagella");
    let url = totp_otpauth_url(&secret, &issuer, &u.mail);
    json_response(
        StatusCode::OK,
        &json!({
            "secret": secret,
            "otpauth_url": url,
            "totp_enabled": u.totp_enabled != 0,
            "next": "用身份验证器扫 otpauth_url 或手动输入 secret，取 6 位验证码调 POST /api/v1/profile/2fa/confirm",
        }),
    )
}

pub(crate) async fn profile_2fa_confirm(c: &Ctx) -> Response {
    let u = c.actor.user.clone();
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(code) = get_str(&v, "code") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 code（6 位验证码）");
    };
    let pending = c
        .st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .get(&u.id)
        .cloned();
    let Some(secret) = pending else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_state", "没有待确认的 2FA 绑定，请先完成开启");
    };
    if !totp_verify(&secret, code.trim(), now()) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_code", "验证码不正确，请检查身份验证器时间后重试");
    }
    if let Err(e) = repo::user_set_totp_encrypted(
        &c.st.db,
        c.st.cfg.security.secret_key.as_bytes(),
        u.id,
        &secret,
        true,
    )
    .await
    {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let mut codes: Vec<String> = Vec::new();
    let mut hashes: Vec<String> = Vec::new();
    for _ in 0..10 {
        let code = random_hex(5).to_uppercase();
        hashes.push(sha256_hex(code.as_bytes()));
        codes.push(code);
    }
    let _ = repo::recovery_codes_replace(&c.st.db, u.id, &hashes).await;
    c.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .remove(&u.id);
    emit_user_updated(c, u.id, &["twofa"]).await;
    audit(c, "user.2fa.enable", &u.name, "启用 TOTP").await;
    json_response(
        StatusCode::OK,
        &json!({"totp_enabled": true, "recovery_codes": codes, "note": "恢复码仅此一次显示，请妥善保存"}),
    )
}

pub(crate) async fn profile_2fa_disable(c: &Ctx) -> Response {
    let u = c.actor.user.clone();
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = need_password(c, &v).await {
        return r;
    }
    let _ = repo::user_set_totp(&c.st.db, u.id, "", false).await;
    let _ = repo::recovery_codes_replace(&c.st.db, u.id, &[]).await;
    emit_user_updated(c, u.id, &["twofa"]).await;
    audit(c, "user.2fa.disable", &u.name, "停用 TOTP").await;
    json_response(StatusCode::OK, &json!({"totp_enabled": false}))
}

// ---- WebAuthn（安全密钥）API：列表 / 注册两步 / 删除 ----
pub(crate) async fn profile_webauthn_list(c: &Ctx) -> Response {
    // 借用 Actx 只读组装（list 不需要写 cookie）。
    let a = crate::admin::Actx {
        st: c.st.clone(),
        method: axum::http::Method::GET,
        path: "/api/v1/profile/webauthn".to_string(),
        rest: Vec::new(),
        query: c.query.clone(),
        headers: axum::http::HeaderMap::new(),
        body: c.body.clone(),
        nonce: String::new(),
        ip: c.ip.clone(),
        user: Some(c.actor.user.clone()),
        sid_hash: None,
        csrf: String::new(),
        csrf_cookie: String::new(),
        set_cookies: Vec::new(),
        plugin_head: String::new(),
        plugin_footer: String::new(),
        plugin_menu: String::new(),
    };
    let items = crate::webauthn::list_credentials_json(&a, c.actor.user.id).await;
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64}))
}

pub(crate) async fn webauthn_actx(c: &Ctx) -> crate::admin::Actx {
    crate::admin::Actx {
        st: c.st.clone(),
        method: axum::http::Method::POST,
        path: "/api/v1/profile/webauthn".to_string(),
        rest: Vec::new(),
        query: c.query.clone(),
        headers: axum::http::HeaderMap::new(),
        body: c.body.clone(),
        nonce: String::new(),
        ip: c.ip.clone(),
        user: Some(c.actor.user.clone()),
        sid_hash: None,
        csrf: String::new(),
        csrf_cookie: String::new(),
        set_cookies: Vec::new(),
        plugin_head: String::new(),
        plugin_footer: String::new(),
        plugin_menu: String::new(),
    }
}

pub(crate) async fn profile_webauthn_register_begin(c: &Ctx) -> Response {
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = need_password(c, &v).await {
        return r;
    }
    let a = webauthn_actx(c).await;
    match crate::webauthn::register_begin(&a, c.actor.user.id).await {
        Ok(challenge) => json_response(StatusCode::OK, &challenge),
        Err(e) => api_err(StatusCode::BAD_REQUEST, "webauthn_failed", &e),
    }
}

pub(crate) async fn profile_webauthn_register_finish(c: &Ctx) -> Response {
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(cred) = v.get("credential") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 credential（浏览器 attestation 的 toJSON 结果）");
    };
    let label = get_str(&v, "label").unwrap_or_default();
    let a = webauthn_actx(c).await;
    match crate::webauthn::register_finish(&a, c.actor.user.id, &label, cred).await {
        Ok(cid) => {
            audit(c, "user.webauthn.register", &c.actor.user.name, &format!("cred={cid}")).await;
            json_response(StatusCode::OK, &json!({"ok": true, "cred_id": cid}))
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "webauthn_failed", &e),
    }
}

pub(crate) async fn profile_webauthn_delete(c: &Ctx, id: &str) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return not_found();
    };
    let a = webauthn_actx(c).await;
    if crate::webauthn::delete_credential(&a, c.actor.user.id, id).await {
        audit(c, "user.webauthn.delete", &c.actor.user.name, &format!("cred_row={id}")).await;
        json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
    } else {
        not_found()
    }
}
