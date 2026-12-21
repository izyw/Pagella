use super::*;

// ---------------------------------------------------------------------------
// WebAuthn（安全密钥）：注册 / 删除 / 登录第二步
// ---------------------------------------------------------------------------
// 命名空间 /admin/webauthn*；核心逻辑在 crate::webauthn（RP 构造、校验、落库）。
// 注册与删除需已登录会话 + CSRF（dispatch 已对非认证 POST 统一校验）。
// 登录第二步走独立 cookie（WA_COOKIE）绑定 uid，挑战状态只在进程内存。

pub(crate) fn wa_json_resp(a: &Actx, status: StatusCode, v: &serde_json::Value) -> Response {
    a.with_cookies(json_response(status, v))
}

pub(crate) fn wa_err(a: &Actx, status: StatusCode, msg: &str) -> Response {
    wa_json_resp(a, status, &json!({"error": msg, "ok": false}))
}

pub(crate) async fn webauthn_register_begin(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "未登录");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return wa_err(a, StatusCode::SERVICE_UNAVAILABLE, "服务繁忙，请稍后再试");
    };
    if !ok {
        return wa_err(a, StatusCode::FORBIDDEN, "密码不正确");
    }
    match crate::webauthn::register_begin(a, user.id).await {
        Ok(v) => wa_json_resp(a, StatusCode::OK, &v),
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

pub(crate) async fn webauthn_register_finish(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "未登录");
    };
    let form = a.form();
    let label = a.f(&form, "label");
    let raw = a.f(&form, "credential");
    let cred: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return wa_err(a, StatusCode::BAD_REQUEST, &format!("凭据 JSON 解析失败：{e}")),
    };
    match crate::webauthn::register_finish(a, user.id, &label, &cred).await {
        Ok(cid) => {
            a.audit("user.webauthn.register", &user.name, &format!("cred={cid}")).await;
            wa_json_resp(a, StatusCode::OK, &json!({"ok": true, "cred_id": cid}))
        }
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

pub(crate) async fn webauthn_delete_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let id = a.f(&form, "id").parse::<i64>().unwrap_or(0);
    if id > 0 && crate::webauthn::delete_credential(a, user.id, id).await {
        a.audit("user.webauthn.delete", &user.name, &format!("cred_row={id}")).await;
    }
    a.redirect("/admin/profile#sec-webauthn")
}

pub(crate) fn webauthn_login_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">安全密钥验证失败或已过期，请确认密钥与账号匹配后重试。</p>",
        _ => "",
    };
    let body = format!(
        concat!(
            "{err}<p class=\"muted\">请触碰你的安全密钥（YubiKey）或使用指纹 / 面容。若浏览器没有弹出，请确认已在个人资料页绑定过安全密钥，并使用 https 站点地址访问。</p>",
            "<form id=\"wa-login-form\" class=\"form stack\" method=\"post\" action=\"/admin/webauthn/finish\">",
            "{csrf}",
            "<button class=\"btn primary\" type=\"submit\" id=\"wa-login-btn\">使用安全密钥登录</button></form>",
            "<p class=\"muted small\" id=\"wa-login-msg\" role=\"status\"></p>",
            "<p class=\"muted small\"><a href=\"/admin/login\">返回密码登录</a></p>",
            "<script nonce=\"{nonce}\">",
            "document.getElementById('wa-login-form').addEventListener('submit', async (ev) => {{",
            "  ev.preventDefault();",
            "  const msg = document.getElementById('wa-login-msg'); const btn = document.getElementById('wa-login-btn');",
            "  msg.textContent = '正在调起安全密钥…'; btn.disabled = true;",
            "  try {{",
            "    const r = await fetch('/admin/webauthn/begin'); const opts = await r.json();",
            "    if (!r.ok) throw new Error(opts.error || '获取挑战失败');",
            "    const b64d2 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(s.length / 4) * 4, '=')), (c) => c.charCodeAt(0));",
            "    const b64e2 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/[+]/g, '-').replace(/[/]/g, '_').replace(/=+$/, '');",
            "    if (opts.challenge) opts.challenge = b64d2(opts.challenge);",
            "    (opts.allowCredentials || []).forEach((c) => {{ if (c.id) c.id = b64d2(c.id); }});",
            "    const assertion = await navigator.credentials.get({{publicKey: opts}});",
            "    const assertionJson = {{ id: assertion.id, rawId: b64e2(assertion.rawId), type: assertion.type, response: {{ authenticatorData: b64e2(assertion.response.authenticatorData), clientDataJSON: b64e2(assertion.response.clientDataJSON), signature: b64e2(assertion.response.signature), userHandle: assertion.response.userHandle ? b64e2(assertion.response.userHandle) : null }} }};",
            "    const fd = new FormData(ev.target); fd.set('assertion', JSON.stringify(assertionJson));",
            "    const rf = await fetch('/admin/webauthn/finish', {{method:'POST', body: fd}});",
            "    const out = await rf.json().catch(() => ({{}}));",
            "    if (rf.redirected) {{ location.href = rf.url; return; }}",
            "    if (!rf.ok) throw new Error(out.error || '验证失败');",
            "    location.href = '/admin';",
            "  }} catch (err2) {{ msg.textContent = '验证失败：' + err2.message; btn.disabled = false; }}",
            "}});",
            "</script>",
        ),
        err = err,
        csrf = a.form_hidden(),
        nonce = a.nonce,
    );
    a.auth_page("安全密钥登录", &body)
}

pub(crate) fn wa_bound_uid(a: &Actx) -> Option<i64> {
    let ticket = cookie_value(&a.headers, crate::webauthn::WA_COOKIE)?;
    verify_webauthn_ticket(&a.st.cfg.security.secret_key, &ticket, now())
}

pub(crate) async fn webauthn_login_begin(a: &mut Actx) -> Response {
    // 绑定 uid 来自密码通过后签发的 WA_COOKIE；无票据则按“无密码直接登录”处理：
    // 当前版本要求先有票据（即先输密码），未绑定者返回明确错误，避免枚举。
    let Some(uid) = wa_bound_uid(a) else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "请先用密码登录，再验证安全密钥；或在个人资料页绑定安全密钥");
    };
    if !a.st.rate_limit(&format!("wa-login:{uid}"), 10, 900) {
        return wa_err(a, StatusCode::TOO_MANY_REQUESTS, "尝试过于频繁，请稍后再试");
    }
    match crate::webauthn::auth_begin(a, Some(uid)).await {
        Ok((v, sid)) => {
            a.set_cookies.push(set_cookie(crate::webauthn::WA_COOKIE, &sid, Some(300), true));
            wa_json_resp(a, StatusCode::OK, &v)
        }
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

pub(crate) async fn webauthn_login_finish(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return wa_err(a, StatusCode::FORBIDDEN, "表单校验失败，请返回并刷新页面后重试");
    }
    let Some(sid) = cookie_value(&a.headers, crate::webauthn::WA_COOKIE) else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "安全密钥验证已过期，请重新登录");
    };
    let raw = a.f(&form, "assertion");
    let assertion: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return wa_err(a, StatusCode::BAD_REQUEST, &format!("断言 JSON 解析失败：{e}")),
    };
    match crate::webauthn::auth_finish(a, &sid, &assertion).await {
        Ok((uid, _row_id)) => {
            let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
                return wa_err(a, StatusCode::UNAUTHORIZED, "账号不存在");
            };
            if user.activated == 0 || user.role == "visitor" {
                return wa_err(a, StatusCode::FORBIDDEN, "账号未激活或无后台权限");
            }
            let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "webauthn").await {
                Ok(v) => v,
                Err(reason) => return wa_err(a, StatusCode::FORBIDDEN, &reason),
            };
            a.set_cookies.push(cookie);
            a.set_cookies.push(clear_cookie(crate::webauthn::WA_COOKIE));
            let _ = repo::user_touch_login(&a.st.db, uid).await;
            let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "安全密钥登录").await;
            a.st.plugins
                .run_action(
                    "action.user.login",
                    &a.st.db,
                    &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
                )
                .await;
            // fetch 跟随重定向后页面 JS 跳 /admin；此处给 JSON 兜底。
            wa_json_resp(a, StatusCode::OK, &json!({"ok": true, "redirect": "/admin"}))
        }
        Err(e) => {
            let _ = repo::audit(&a.st.db, 0, "login.failed", "webauthn", &a.ip, &e).await;
            wa_err(a, StatusCode::UNAUTHORIZED, &e)
        }
    }
}

pub(crate) async fn twofa_enable_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("操作失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("操作失败", "密码不正确。");
    }
    let secret = totp_new_secret();
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .insert(user.id, secret);
    a.redirect("/admin/profile")
}

pub(crate) async fn twofa_confirm_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let code = a.f(&form, "code");
    let pending = a
        .st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .get(&user.id)
        .cloned();
    let Some(secret) = pending else {
        return a.message_page("操作失败", "没有待确认的 2FA 绑定，请重新开始。");
    };
    if !totp_verify(&secret, code.trim(), now()) {
        return a.message_page("操作失败", "验证码不正确，请检查身份验证器时间后重试。");
    }
    let _ = repo::user_set_totp_encrypted(&a.st.db, a.st.cfg.security.secret_key.as_bytes(), user.id, &secret, true).await;
    let mut codes: Vec<String> = Vec::new();
    let mut hashes: Vec<String> = Vec::new();
    for _ in 0..10 {
        let c = random_hex(5).to_uppercase();
        hashes.push(sha256_hex(c.as_bytes()));
        codes.push(c);
    }
    let _ = repo::recovery_codes_replace(&a.st.db, user.id, &hashes).await;
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .remove(&user.id);
    emit_user_updated(a, user.id, &["twofa"]).await;
    a.audit("user.2fa.enable", &user.name, "启用 TOTP").await;
    // 重新读取用户后展示恢复码
    let fresh = repo::user_by_id(&a.st.db, user.id).await.ok().flatten();
    let mut a2 = Actx {
        st: a.st.clone(),
        method: a.method.clone(),
        path: a.path.clone(),
        rest: a.rest.clone(),
        query: a.query.clone(),
        headers: a.headers.clone(),
        body: a.body.clone(),
        nonce: a.nonce.clone(),
        ip: a.ip.clone(),
        user: fresh,
        sid_hash: a.sid_hash.clone(),
        csrf: a.csrf.clone(),
        csrf_cookie: a.csrf_cookie.clone(),
        set_cookies: std::mem::take(&mut a.set_cookies),
        plugin_head: a.plugin_head.clone(),
        plugin_footer: a.plugin_footer.clone(),
        plugin_menu: a.plugin_menu.clone(),
    };
    let resp = profile_page(&a2, Some(&codes), None).await;
    a.set_cookies = std::mem::take(&mut a2.set_cookies);
    resp
}

pub(crate) async fn token_create_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let name = a.f(&form, "name").trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return a.message_page("创建失败", "令牌名称不能为空，且不超过 64 个字符。");
    }
    let days_txt = a.f(&form, "days");
    let days_txt = days_txt.trim();
    let days: i64 = if days_txt.is_empty() {
        0
    } else {
        match days_txt.parse::<i64>() {
            Ok(d) => d,
            Err(_) => return a.message_page("创建失败", "有效期天数必须是整数（0 表示永不过期）。"),
        }
    };
    if !(0..=36500).contains(&days) {
        return a.message_page("创建失败", "有效期天数须在 0–36500 之间（0 表示永不过期）。");
    }
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("创建失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("创建失败", "当前密码不正确。");
    }
    if repo::api_token_count(&a.st.db, user.id).await.unwrap_or(0) >= 50 {
        return a.message_page("创建失败", "每人最多 50 个令牌，请先撤销不用的令牌。");
    }
    let secret = random_hex(32);
    let token = format!("pgl_{secret}");
    let prefix = format!("pgl_{}", &secret[..8]);
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at = if days > 0 { now() + days * 86400 } else { 0 };
    if let Err(e) = repo::api_token_create(&a.st.db, user.id, &name, &prefix, &token_hash, expires_at).await {
        return a.message_page("创建失败", &format!("写入数据库失败：{e}"));
    }
    a.audit("token.create", &name, &format!("prefix={prefix} expires_at={expires_at}")).await;
    // 重新读取用户后只展示一次明文
    let fresh = repo::user_by_id(&a.st.db, user.id).await.ok().flatten();
    let mut a2 = Actx {
        st: a.st.clone(),
        method: a.method.clone(),
        path: a.path.clone(),
        rest: a.rest.clone(),
        query: a.query.clone(),
        headers: a.headers.clone(),
        body: a.body.clone(),
        nonce: a.nonce.clone(),
        ip: a.ip.clone(),
        user: fresh,
        sid_hash: a.sid_hash.clone(),
        csrf: a.csrf.clone(),
        csrf_cookie: a.csrf_cookie.clone(),
        set_cookies: std::mem::take(&mut a.set_cookies),
        plugin_head: a.plugin_head.clone(),
        plugin_footer: a.plugin_footer.clone(),
        plugin_menu: a.plugin_menu.clone(),
    };
    let resp = profile_page(&a2, None, Some(&token)).await;
    a.set_cookies = std::mem::take(&mut a2.set_cookies);
    resp
}

pub(crate) async fn token_revoke_post(a: &mut Actx, id: i64) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    match repo::api_token_delete(&a.st.db, id, user.id).await {
        Ok(true) => {
            a.audit("token.revoke", &format!("id={id}"), &format!("user={}", user.name)).await;
            a.redirect("/admin/profile?m=token_revoked")
        }
        Ok(false) => a.message_page("撤销失败", "找不到该令牌，或它不属于当前账号。"),
        Err(e) => a.message_page("撤销失败", &format!("{e}")),
    }
}

pub(crate) async fn twofa_disable_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("操作失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("操作失败", "密码不正确。");
    }
    let _ = repo::user_set_totp(&a.st.db, user.id, "", false).await;
    let _ = repo::recovery_codes_replace(&a.st.db, user.id, &[]).await;
    emit_user_updated(a, user.id, &["twofa"]).await;
    a.audit("user.2fa.disable", &user.name, "停用 TOTP").await;
    a.redirect("/admin/profile?m=disabled")
}
