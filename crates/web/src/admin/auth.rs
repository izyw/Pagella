use super::*;

// ---------------------------------------------------------------------------
// 认证
// ---------------------------------------------------------------------------

pub(crate) fn login_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">用户名或密码错误。</p>",
        "2" => "<p class=\"flash err\">失败次数过多，已临时锁定 15 分钟。</p>",
        "3" => "<p class=\"flash err\">表单校验失败，请重试。</p>",
        "4" => "<p class=\"flash err\">服务繁忙，请稍后再试。</p>",
        "5" => "<p class=\"flash err\">登录第二步不可用：本站要求邮箱验证码登录，但未配置 SMTP 或账号未填邮箱。请联系管理员处理。</p>",
        "denied" => {
            let r = a.query.get("r").map(|s| s.as_str()).unwrap_or("").trim().chars().take(100).collect::<String>();
            if r.is_empty() {
                "<p class=\"flash err\">登录被拒绝。</p>"
            } else {
                return login_denied_page(a, &r);
            }
        }
        _ => "",
    };
    let body = format!(
        "{err}<form method=\"post\" action=\"/admin/login\" class=\"form stack\">{csrf}<label>用户名或邮箱<input name=\"username\" autocomplete=\"username\" placeholder=\"用户名或邮箱\" required autofocus></label><label>密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" placeholder=\"密码\" required></label><button class=\"btn primary\" type=\"submit\">登录</button></form><div class=\"auth-alt\"><a href=\"/admin/forgot\">忘记密码？</a><a href=\"/admin/webauthn\">使用安全密钥登录</a></div><p class=\"auth-note\">安全密钥登录无需密码，仅适用于已绑定安全密钥的账号。</p>"
    ,
        err = err,
        csrf = a.form_hidden(),
    );
    a.auth_page("登录", &body)
}

/// 签发会话；`stage` = "password"（密码通过后）或 "twofa"（二次验证通过后）。
/// filter.login 可拒绝登录（返回 Err(reason)），拒绝时不写会话；钩子未挂载时行为不变。
pub(crate) async fn issue_session(
    st: &AppState,
    uid: i64,
    ip: &str,
    ua: &str,
    stage: &str,
) -> Result<(String, String), String> {
    if st.plugins.has_hook("filter.login") {
        let u = repo::user_by_id(&st.db, uid).await.ok().flatten();
        let name = u.as_ref().map(|x| x.name.clone()).unwrap_or_default();
        let role = u.as_ref().map(|x| x.role.clone()).unwrap_or_default();
        let twofa = u.as_ref().map(|x| x.totp_enabled != 0).unwrap_or(false);
        let input = json!({
            "user_id": uid, "name": name, "role": role, "ip_prefix": ip,
            "twofa_enabled": twofa, "stage": stage,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.login", &st.db, &input).await;
        if out != input {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
                if v.get("action").and_then(|x| x.as_str()) == Some("deny") {
                    let reason: String = v
                        .get("reason")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(100)
                        .collect();
                    return Err(reason);
                }
            }
        }
    }
    let sid = random_hex(32);
    let id_hash = sha256_hex(sid.as_bytes());
    let ttl_days = st.cfg.security.session_ttl_days.max(1) as i64;
    let expires = now() + ttl_days * 86400;
    let ua_short: String = ua.chars().take(200).collect();
    let _ = repo::session_insert(&st.db, &id_hash, uid, expires, ip, &ua_short).await;
    let cookie = set_cookie(SID_COOKIE, &sid, Some(ttl_days * 86400), true);
    Ok((id_hash, cookie))
}

/// 登录被 filter.login 拒绝时的提示页（错误原因按纯文本转义）。
pub(crate) fn login_denied_page(a: &Actx, reason: &str) -> Response {
    let body = format!(
        "<p class=\"flash err\">登录被拒绝：{}</p><p><a class=\"btn\" href=\"/admin/login\">返回登录</a></p>",
        esc(reason)
    );
    a.auth_page("登录被拒绝", &body)
}

pub(crate) async fn emit_login_failed(a: &Actx, name: &str, reason: &str) {
    if a.st.plugins.has_hook("action.user.login_failed") {
        let ev = json!({"name": name, "ip_prefix": a.ip, "reason": reason});
        a.st.plugins.run_action("action.user.login_failed", &a.st.db, &ev.to_string()).await;
    }
}

pub(crate) async fn emit_user_updated(a: &Actx, uid: i64, changed: &[&str]) {
    if changed.is_empty() || !a.st.plugins.has_hook("action.user.updated") {
        return;
    }
    let ev = json!({"user_id": uid, "changed": changed, "actor_id": a.uid()});
    a.st.plugins.run_action("action.user.updated", &a.st.db, &ev.to_string()).await;
}

/// 求值后台界面类钩子并暂存到 Actx（无对应钩子时零开销直接返回）。
pub(crate) async fn inject_admin_chrome(a: &mut Actx) {
    let st = a.st.clone();
    let has_head = st.plugins.has_hook("filter.admin_head");
    let has_foot = st.plugins.has_hook("filter.admin_footer");
    let has_menu = st.plugins.has_hook("filter.admin_menu");
    if !has_head && !has_foot && !has_menu {
        return;
    }
    let uid = a.uid();
    let role = a.role().to_string();
    if has_head {
        let input = json!({"path": a.path, "user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_head", &st.db, &input).await;
        if let Some(h) = pagella_plugin::filter_field(&out, "html") {
            if h.len() <= 128 * 1024 {
                a.plugin_head = h;
            }
        }
    }
    if has_foot {
        let input = json!({"path": a.path, "user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_footer", &st.db, &input).await;
        if let Some(h) = pagella_plugin::filter_field(&out, "html") {
            if h.len() <= 128 * 1024 {
                a.plugin_footer = h;
            }
        }
    }
    if has_menu {
        let input = json!({"user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_menu", &st.db, &input).await;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
            if let Some(items) = v.get("items").and_then(|x| x.as_array()) {
                let mut list: Vec<(i64, String, String)> = Vec::new();
                for it in items {
                    let label: String = it
                        .get("label")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(20)
                        .collect();
                    let href = it.get("href").and_then(|x| x.as_str()).unwrap_or("");
                    let order = it.get("order").and_then(|x| x.as_i64()).unwrap_or(100);
                    let Some(rest) = href.strip_prefix("/admin/ext/") else { continue };
                    let Some((pid, tail)) = rest.split_once('/') else { continue };
                    if label.is_empty() || !pagella_plugin::is_valid_id(pid) || tail.is_empty() {
                        continue;
                    }
                    if href.chars().any(|c| matches!(c, '"' | '\'' | '<' | '>' | ' ')) {
                        continue;
                    }
                    list.push((order, label, href.to_string()));
                }
                list.sort_by_key(|x| x.0);
                list.truncate(10);
                let mut html = String::new();
                for (_, label, href) in list {
                    html.push_str(&format!("<a href=\"{}\">{}</a>", esc(&href), esc(&label)));
                }
                a.plugin_menu = html;
            }
        }
    }
}

/// 用户名全局维度的登录失败锁定阈值（防多 IP 换着打同一个账号；单 IP 维度仍为 5 次）。
pub(crate) const LOGIN_USER_FAIL_MAX: u32 = 20;

/// 时序抹平时用的固定假口令哈希（审计 #6）：一条合法格式的 Argon2id PHC 串
/// （参数与默认配置同口径：m=65536,t=3,p=4），登录查无此人时拿它走一次 password_verify，
/// 使不存在分支耗时与真实用户密码错分支对齐。假哈希内容不对应任何已知口令，verify 必失败。
pub(crate) const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQAAAAAAAAAAA$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";


/// 在全局 argon2 并发上限（`security.argon2_max_concurrency`）内执行一次口令校验/哈希。
/// 拿不到许可立即返回 `None`，由调用方提示「服务繁忙」，避免大量并发登录/改密把 CPU 与内存打爆。
pub(crate) async fn argon2_run<T, F>(st: &AppState, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let Ok(_permit) = st.pw_sem.clone().try_acquire_owned() else {
        return None;
    };
    // 口令校验的 argon2 内存在此阻塞线程上分配（单次可达数十 MB）。
    // 结束时立即在该线程归还页，避免阻塞池线程堆长期滞留大块缓冲。
    tokio::task::spawn_blocking(move || {
        let out = f();
        unsafe { libmimalloc_sys::mi_collect(true) };
        out
    })
    .await
    .ok()
}

pub(crate) async fn login_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/login?e=3");
    }
    let username = form.get("username").map(|s| s.trim().to_string()).unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    if username.is_empty() || password.is_empty() {
        return a.redirect("/admin/login?e=1");
    }
    let uname_lower = username.to_lowercase();
    let key = format!("login:{}:{}", a.ip, uname_lower);
    let user_key = format!("login_user:{}", uname_lower);
    if a.st.login_is_locked(&key) || a.st.login_is_locked_max(&user_key, LOGIN_USER_FAIL_MAX) {
        emit_login_failed(a, &username, "locked").await;
        return a.redirect("/admin/login?e=2");
    }
    if !a.st.rate_limit(&format!("login_ip:{}", a.ip), 30, 900) {
        emit_login_failed(a, &username, "locked").await;
        return a.redirect("/admin/login?e=2");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let user = match repo::user_by_login(&a.st.db, &username).await {
        Ok(Some(u)) => u,
        _ => {
            // 时序抹平（审计 #6）：用户不存在分支也走一次真实 Argon2 verify（固定假哈希），
            // 与「用户存在但密码错」分支耗时对齐，防枚举账号。走同一 argon2_run 闸门；
            // 服务繁忙拿不到许可时同样按不存在处理（不回显差异）。
            let dummy_hash = DUMMY_PASSWORD_HASH.to_string();
            let pw_dummy = password.clone();
            let _ = argon2_run(&a.st, move || password_verify(&dummy_hash, &pw_dummy)).await;
            a.st.login_record_fail(&key);
            a.st.login_record_fail(&user_key);
            let _ = repo::audit(&a.st.db, 0, "login.failed", &username, &a.ip, "用户不存在").await;
            emit_login_failed(a, &username, "bad_password").await;
            return a.redirect("/admin/login?e=1");
        }
    };
    let hash = user.password_hash.clone();
    let pw = password.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.redirect("/admin/login?e=4");
    };
    if !ok {
        let n = a.st.login_record_fail(&key);
        let nu = a.st.login_record_fail(&user_key);
        let _ = repo::audit(&a.st.db, user.id, "login.failed", &username, &a.ip, "密码错误").await;
        if n >= 5 {
            let _ = repo::audit(&a.st.db, user.id, "login.locked", &username, &a.ip, "15 分钟内 5 次失败").await;
            emit_login_failed(a, &user.name, "locked").await;
            return a.redirect("/admin/login?e=2");
        }
        if nu >= LOGIN_USER_FAIL_MAX {
            let _ = repo::audit(&a.st.db, user.id, "login.locked", &username, &a.ip, "15 分钟内多来源累计失败，账号临时锁定").await;
            emit_login_failed(a, &user.name, "locked").await;
            return a.redirect("/admin/login?e=2");
        }
        emit_login_failed(a, &user.name, "bad_password").await;
        return a.redirect("/admin/login?e=1");
    }
    if user.activated == 0 || user.role == "visitor" {
        let _ = repo::audit(&a.st.db, user.id, "login.failed", &username, &a.ip, "账号未激活或无后台权限").await;
        emit_login_failed(a, &user.name, "denied").await;
        return a.redirect("/admin/login?e=1");
    }
    a.st.login_clear(&key);
    a.st.login_clear(&user_key);
    if user.totp_enabled != 0 {
        let ticket = make_2fa_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(TWOFA_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/2fa");
    }
    if crate::webauthn::user_has_credentials(&a.st, user.id).await {
        // 已绑定安全密钥：先做 WebAuthn 第二步（页面 /admin/webauthn 经 JS 取挑战）。
        // 用独立 cookie（WA_COOKIE）+ 专用票据（webauthn: 前缀）记住“密码已通过”的 uid（5 分钟），
        // 与 TOTP/邮箱验证码票据载荷隔离、不可互相冒充。
        let ticket = make_webauthn_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(crate::webauthn::WA_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/webauthn");
    }
    if a.st.cfg.security.login_email_code {
        // 邮箱验证码第二步：密码已通过。失败关闭——邮箱为空或 SMTP 未配置直接拒绝，
        // 不降级为仅密码登录，也不把验证码显示在页面上（那等于没有第二步）。
        let mail_ok = !user.mail.trim().is_empty()
            && user.mail.contains('@')
            && !a.st.cfg.mail.smtp_host.trim().is_empty();
        if !mail_ok {
            let _ = repo::audit(&a.st.db, user.id, "login.failed", &user.name, &a.ip, "邮箱验证码不可用（邮箱为空或 SMTP 未配置）").await;
            emit_login_failed(a, &user.name, "email_code_unavailable").await;
            return a.redirect("/admin/login?e=5");
        }
        // 重发冷却：60 秒内只允许签发一次（以现有记录的签发时间为准），防邮件轰炸。
        let (limited, code) = {
            let t = now();
            let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
            let limited = g
                .pending_email_codes
                .get(&user.id)
                .map(|(_, issued, _, _)| t - *issued < 60)
                .unwrap_or(false);
            if limited {
                (true, String::new())
            } else {
                let b = random_bytes(4);
                let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) % 1_000_000;
                let code = format!("{n:06}");
                let hash = email_code_hash(&a.st.cfg.security.secret_key, user.id, &code);
                g.pending_email_codes.insert(user.id, (hash, t, t + 600, 0));
                (false, code)
            }
        };
        if limited {
            return a.redirect("/admin/email-code?e=2");
        }
        let site_name = a.st.site_opts().get_or("site_name", "Pagella");
        let subject = format!("[{site_name}] 登录验证码");
        let body_text = format!(
            "你好 {}：\n\n你的登录验证码是：{code}\n\n10 分钟内有效。如非本人操作，请立即修改密码并检查账号安全。\n",
            user.name
        );
        if let Err(e) = pagella_core::mail::send(&a.st.cfg.mail, &user.mail, &subject, &body_text).await {
            a.st.mem.lock().unwrap_or_else(|e| e.into_inner()).pending_email_codes.remove(&user.id);
            tracing::warn!("发送登录验证码失败：{e}");
            let _ = repo::audit(&a.st.db, user.id, "login.failed", &user.name, &a.ip, "邮箱验证码发送失败").await;
            emit_login_failed(a, &user.name, "email_code_send_failed").await;
            return a.redirect("/admin/login?e=5");
        }
        let _ = repo::audit(&a.st.db, user.id, "login.email_code_issued", &user.name, &a.ip, "已发送邮箱验证码").await;
        let ticket = make_email_code_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(EMAIL_CODE_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/email-code");
    }
    let (_id_hash, cookie) = match issue_session(&a.st, user.id, &a.ip, &ua, "password").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, user.id, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    let _ = repo::user_touch_login(&a.st.db, user.id).await;
    a.audit("login.success", &user.name, "密码登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": user.id, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

pub(crate) fn twofa_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = if e == "1" {
        "<p class=\"flash err\">验证码不正确或已过期。</p>"
    } else {
        ""
    };
    let body = format!(
        "{err}<p class=\"muted\">请输入身份验证器里的 6 位动态码，或任一恢复码。</p><form method=\"post\" action=\"/admin/2fa\" class=\"form stack\">{csrf}<label>验证码<input name=\"code\" autocomplete=\"one-time-code\" required autofocus></label><button class=\"btn primary\" type=\"submit\">验证</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("两步验证", &body)
}

pub(crate) async fn twofa_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/2fa?e=1");
    }
    let Some(ticket) = cookie_value(&a.headers, TWOFA_COOKIE) else {
        return a.redirect("/admin/login");
    };
    let Some(uid) = verify_2fa_ticket(&a.st.cfg.security.secret_key, &ticket, now()) else {
        return a.redirect("/admin/login");
    };
    if !a.st.rate_limit(&format!("2fa:{uid}"), 10, 900) {
        return a.redirect("/admin/login?e=2");
    }
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.redirect("/admin/login");
    };
    let code = form.get("code").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut ok = false;
    let mut totp_hit_step: Option<i64> = None;
    if code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) {
        // 审计 #6：先解密库内 secret（v1 加密/旧明文双兼容），命中步号后原子认领防重放；
        // 认领失败（影响 0 行）同验证码二次提交，按失败处理。
        let master = a.st.cfg.security.secret_key.as_bytes();
        if let Some(plain) = totp_secret_decrypt(master, &user.totp_secret) {
            if let Some(secret_bytes) = base32_decode(&plain) {
                if let Some(step) = totp_verify_step(&secret_bytes, &code, now()) {
                    if repo::totp_claim_step(&a.st.db, uid, step).await.unwrap_or(false) {
                        ok = true;
                        totp_hit_step = Some(step);
                        // 惰性升级：旧明文验证成功后改写为 v1 加密格式（一个版本窗口）。
                        if totp_secret_needs_upgrade(&user.totp_secret) {
                            let _ = repo::totp_secret_upgrade(&a.st.db, master, uid, &plain).await;
                        }
                    }
                }
            }
        }
        let _ = totp_hit_step;
    } else if code.len() >= 6 {
        let h = sha256_hex(code.to_uppercase().as_bytes());
        ok = repo::recovery_code_consume(&a.st.db, uid, &h).await.unwrap_or(false);
    }
    if !ok {
        let _ = repo::audit(&a.st.db, uid, "login.failed", &user.name, &a.ip, "2FA 验证失败").await;
        emit_login_failed(a, &user.name, "twofa_failed").await;
        return a.redirect("/admin/2fa?e=1");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "twofa").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, uid, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    a.set_cookies.push(clear_cookie(TWOFA_COOKIE));
    let _ = repo::user_touch_login(&a.st.db, uid).await;
    let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "2FA 登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

pub(crate) fn email_code_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">验证码不正确或已过期。</p>",
        "2" => "<p class=\"flash err\">验证码发送太频繁，请等待 60 秒后再重新登录获取新码。</p>",
        _ => "",
    };
    let body = format!(
        "{err}<p class=\"muted\">验证码已发送到你的邮箱，10 分钟内有效。请输入邮件中的 6 位验证码。</p><form method=\"post\" action=\"/admin/email-code\" class=\"form stack\">{csrf}<label>验证码<input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required autofocus></label><button class=\"btn primary\" type=\"submit\">验证并登录</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("邮箱验证码", &body)
}

pub(crate) async fn email_code_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/email-code?e=1");
    }
    let Some(ticket) = cookie_value(&a.headers, EMAIL_CODE_COOKIE) else {
        return a.redirect("/admin/login");
    };
    let Some(uid) = verify_email_code_ticket(&a.st.cfg.security.secret_key, &ticket, now()) else {
        return a.redirect("/admin/login");
    };
    if !a.st.rate_limit(&format!("email-code:{uid}"), 10, 900) {
        return a.redirect("/admin/login?e=2");
    }
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.redirect("/admin/login");
    };
    if user.activated == 0 || user.role == "visitor" || user.totp_enabled != 0 {
        return a.redirect("/admin/login");
    }
    let code = form.get("code").map(|s| s.trim().to_string()).unwrap_or_default();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return a.redirect("/admin/email-code?e=1");
    }
    let expect = email_code_hash(&a.st.cfg.security.secret_key, uid, &code);
    // 在锁内完成比对、计数与作废：错满 5 次烧毁本码；对则一次性移除（防重放）。
    let outcome = {
        let t = now();
        let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.pending_email_codes.get_mut(&uid) {
            None => 0u8, // 无待验证记录（已过期被清理/未签发）
            Some((hash, _, exp, tries)) => {
                if *exp <= t {
                    g.pending_email_codes.remove(&uid);
                    0
                } else if constant_time_eq(hash.as_bytes(), expect.as_bytes()) {
                    g.pending_email_codes.remove(&uid);
                    2 // 成功（用后即焚后置位在锁外处理，见下方 remove 幂等）
                } else {
                    *tries += 1;
                    if *tries >= 5 {
                        g.pending_email_codes.remove(&uid);
                        0
                    } else {
                        1
                    }
                }
            }
        }
    };
    if outcome != 2 {
        let _ = repo::audit(&a.st.db, uid, "login.failed", &user.name, &a.ip, "邮箱验证码验证失败").await;
        emit_login_failed(a, &user.name, "email_code_failed").await;
        return a.redirect("/admin/email-code?e=1");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "email_code").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, uid, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    a.set_cookies.push(clear_cookie(EMAIL_CODE_COOKIE));
    let _ = repo::user_touch_login(&a.st.db, uid).await;
    let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "邮箱验证码登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

pub(crate) async fn logout(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.html(StatusCode::FORBIDDEN, auth_layout(&a.nonce, "CSRF 校验失败", "<p>请返回重试。</p>"));
    }
    if let Some(h) = &a.sid_hash {
        let _ = repo::session_delete(&a.st.db, h).await;
    }
    let uid = a.uid();
    if uid > 0 && a.st.plugins.has_hook("action.user.logout") {
        a.st.plugins
            .run_action("action.user.logout", &a.st.db, &json!({"user_id": uid}).to_string())
            .await;
    }
    a.set_cookies.push(clear_cookie(SID_COOKIE));
    a.redirect("/admin/login?m=loggedout")
}

pub(crate) fn forgot_page(a: &Actx) -> Response {
    let sent = a.query.get("m").map(|s| s.as_str()) == Some("sent");
    let msg = if sent {
        "<p class=\"flash\">如果该邮箱存在，重置说明已生成。</p>"
    } else {
        ""
    };
    let body = format!(
        "{msg}<form method=\"post\" action=\"/admin/forgot\" class=\"form stack\">{csrf}<label>账号邮箱<input type=\"email\" name=\"email\" required autofocus></label><button class=\"btn primary\" type=\"submit\">发送重置链接</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("忘记密码", &body)
}

pub(crate) async fn forgot_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/forgot");
    }
    if !a.st.rate_limit(&format!("forgot:{}", a.ip), 3, 3600) {
        return a.html(
            StatusCode::TOO_MANY_REQUESTS,
            auth_layout(&a.nonce, "请求过于频繁", "<p class=\"flash err\">每小时最多 3 次找回请求，请稍后再试。</p>"),
        );
    }
    let email = form.get("email").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut link_html = String::new();
    if let Ok(Some(user)) = repo::user_by_login(&a.st.db, &email).await {
        if user.activated != 0 {
            let token = make_reset_token(&a.st.cfg.security.secret_key, user.id, &user.password_hash, now());
            let site = a.st.site_opts();
            let base = site.get_or("site_url", &a.st.cfg.server.public_url).trim_end_matches('/').to_string();
            let link = format!(
                "{base}/admin/reset?uid={}&token={}",
                user.id,
                percent_encoding::utf8_percent_encode(&token, percent_encoding::NON_ALPHANUMERIC)
            );
            if a.st.cfg.mail.smtp_host.trim().is_empty() || user.mail.trim().is_empty() {
                // 未配置 SMTP 或用户没有邮箱：直接把链接显示出来（仅自建/开发环境合适），便于无邮件通道时完成重置
                link_html = format!(
                    "<div class=\"card\"><p class=\"muted\">站点尚未配置 SMTP 邮件服务（或该账号未填邮箱），以下为重置链接（30 分钟内有效）：</p><p class=\"code-line break\"><a href=\"{l}\">{l}</a></p></div>",
                    l = esc(&link)
                );
            } else {
                // 0.8.1：配置了 SMTP 时发重置邮件（标题带站点名，正文含 30 分钟有效的重置链接）
                let subject = format!("[{site_name}] 重置密码", site_name = site.get_or("site_name", "Pagella"));
                let mail_body = format!(
                    "你好 {name}：\n\n请在 30 分钟内打开以下链接重置密码：\n{link}\n\n如非本人操作，请忽略此邮件。\n",
                    name = user.name,
                    link = link
                );
                if let Err(e) = pagella_core::mail::send(&a.st.cfg.mail, &user.mail, &subject, &mail_body).await {
                    tracing::warn!("发送重置密码邮件失败：{e}");
                    link_html = format!(
                        "<div class=\"card\"><p class=\"muted\">重置邮件发送失败（{err}），以下为重置链接（30 分钟内有效）：</p><p class=\"code-line break\"><a href=\"{l}\">{l}</a></p></div>",
                        err = esc(&e),
                        l = esc(&link)
                    );
                }
            }
        }
    }
    if !link_html.is_empty() {
        let body = format!("{link_html}<p><a class=\"btn\" href=\"/admin/login\">返回登录</a></p>");
        return a.auth_page("重置链接", &body);
    }
    a.redirect("/admin/forgot?m=sent")
}

pub(crate) fn reset_page(a: &Actx) -> Response {
    let uid = a.query.get("uid").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let token = a.query.get("token").cloned().unwrap_or_default();
    let user = futures_block_user(&a.st, uid);
    let _ = user;
    let body = if uid <= 0 || token.is_empty() {
        "<p class=\"flash err\">重置链接不完整。</p>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"/admin/reset\" class=\"form stack\">{csrf}<input type=\"hidden\" name=\"uid\" value=\"{uid}\"><input type=\"hidden\" name=\"token\" value=\"{tok}\"><label>新密码（至少 10 位，不在弱口令表中）<input type=\"password\" name=\"password\" autocomplete=\"new-password\" minlength=\"10\" required autofocus></label><label>确认新密码<input type=\"password\" name=\"password2\" autocomplete=\"new-password\" minlength=\"10\" required></label><button class=\"btn primary\" type=\"submit\">重置密码</button></form>",
            csrf = a.form_hidden(),
            uid = uid,
            tok = esc(&token)
        )
    };
    a.auth_page("重置密码", &body)
}

/// 同步读取用户（供页面渲染时校验 token 绑定）；在 async 上下文里用 block_in_place 兜底。
pub(crate) fn futures_block_user(st: &AppState, uid: i64) -> Option<User> {
    if uid <= 0 {
        return None;
    }
    let db = st.db.clone();
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move { repo::user_by_id(&db, uid).await.ok().flatten() })
    })
}

pub(crate) async fn reset_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/login?e=3");
    }
    let uid = form.get("uid").and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    let token = form.get("token").cloned().unwrap_or_default();
    let pw = form.get("password").cloned().unwrap_or_default();
    let pw2 = form.get("password2").cloned().unwrap_or_default();
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.auth_page("重置密码", "<p class=\"flash err\">链接无效或已过期。</p>");
    };
    if verify_reset_token(&a.st.cfg.security.secret_key, &token, &user.password_hash, now()).is_none() {
        return a.auth_page("重置密码", "<p class=\"flash err\">链接无效或已过期，请重新申请。</p>");
    }
    if pw != pw2 {
        return a.auth_page("重置密码", "<p class=\"flash err\">两次输入的密码不一致。</p>");
    }
    if pw.len() < 10 || password_is_weak(&pw) {
        return a.auth_page("重置密码", "<p class=\"flash err\">密码至少 10 位，且不能是常见弱口令。</p>");
    }
    let sec = a.st.cfg.security.clone();
    let pwc = pw.clone();
    let Some(hashed) = argon2_run(&a.st, move || {
        password_hash(&pwc, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    else {
        return a.auth_page("重置密码", "<p class=\"flash err\">服务繁忙，请稍后再试。</p>");
    };
    let hash = match hashed {
        Ok(h) => h,
        Err(_) => return a.auth_page("重置密码", "<p class=\"flash err\">服务器内部错误。</p>"),
    };
    let _ = repo::user_set_password(&a.st.db, uid, &hash).await;
    let _ = repo::session_delete_user(&a.st.db, uid, None).await;
    let _ = repo::audit(&a.st.db, uid, "user.password", &user.name, &a.ip, "通过重置链接修改").await;
    a.redirect("/admin/login?m=reset_ok")
}
