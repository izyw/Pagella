use super::*;

pub(crate) fn is_auth_route(method: &Method, rest: &[String]) -> bool {
    let r: Vec<&str> = rest.iter().map(|s| s.as_str()).collect();
    matches!(
        (method.as_str(), r.as_slice()),
        (_, ["login"])
            | (_, ["2fa"])
            | (_, ["email-code"])
            | (_, ["forgot"])
            | (_, ["reset"])
            | (_, ["webauthn"])
            | (_, ["webauthn", "begin"])
            | (_, ["webauthn", "finish"])
    )
}

/// 后台统一入口（只处理 /admin 与 /admin/*）。
pub async fn dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = parse_pairs(req.uri().query().unwrap_or(""));
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let limit = (st.cfg.server.max_body_mb.max(1) as usize) * 1024 * 1024 + 1024 * 1024;
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(b) => b,
        Err(_) => return text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大"),
    };
    let headers = parts.headers;
    let nonce = random_hex(16);
    let mut set_cookies: Vec<String> = Vec::new();
    let csrf_cookie = match cookie_value(&headers, CSRF_COOKIE) {
        Some(c) => c,
        None => {
            let c = random_hex(16);
            set_cookies.push(set_cookie(CSRF_COOKIE, &c, Some(86400), false));
            c
        }
    };
    let csrf = make_csrf(&st.cfg.security.secret_key, &csrf_cookie, now());
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let rest: Vec<String> = segs.into_iter().skip(1).collect();

    let auth_route = is_auth_route(&method, &rest);
    let (user, sid_hash) = if auth_route {
        (None, None)
    } else {
        match current_admin_user(&st, &headers).await {
            Some((u, h)) => (Some(u), Some(h)),
            None => {
                if method == Method::POST {
                    return text_response(StatusCode::UNAUTHORIZED, "未登录或会话已过期，请刷新页面重新登录");
                }
                return crate::http_util::redirect("/admin/login");
            }
        }
    };

    let mut a = Actx {
        st,
        method: method.clone(),
        path,
        rest: rest.clone(),
        query,
        headers,
        body,
        nonce,
        ip,
        user,
        sid_hash,
        csrf,
        csrf_cookie,
        set_cookies,
        plugin_head: String::new(),
        plugin_footer: String::new(),
        plugin_menu: String::new(),
    };

    // 非认证类 POST：统一校验 CSRF
    if method == Method::POST && !auth_route {
        let form = a.form();
        if !a.verify_post_csrf(&form) {
            return a.html(
                StatusCode::FORBIDDEN,
                auth_layout(&a.nonce, "CSRF 校验失败", "<p class=\"flash err\">表单已过期或校验失败，请返回并刷新页面后重试。</p><p><a class=\"btn\" href=\"/admin\">返回后台</a></p>"),
            );
        }
    }

    // 后台界面类钩子（filter.admin_head / admin_footer / admin_menu）：仅已登录会话求值一次
    if a.user.is_some() {
        inject_admin_chrome(&mut a).await;
    }
    let r: Vec<&str> = rest.iter().map(|s| s.as_str()).collect();
    // 插件扩展页：/admin/ext/{plugin_id}/{path...}（admin.page 钩子）
    if r.first() == Some(&"ext") && r.len() >= 2 {
        return content::plugin_admin_ext(&mut a, r[1], &r[2..]).await;
    }
    match (method.as_str(), r.as_slice()) {
        // ---- 认证 ----
        ("GET", ["login"]) => login_page(&a),
        ("POST", ["login"]) => login_submit(&mut a).await,
        ("GET", ["2fa"]) => twofa_page(&a),
        ("POST", ["2fa"]) => twofa_submit(&mut a).await,
        ("GET", ["email-code"]) => email_code_page(&a),
        ("POST", ["email-code"]) => email_code_submit(&mut a).await,
        ("GET", ["webauthn"]) => webauthn_login_page(&a),
        ("GET", ["webauthn", "begin"]) => webauthn_login_begin(&mut a).await,
        ("POST", ["webauthn", "finish"]) => webauthn_login_finish(&mut a).await,
        ("GET", ["forgot"]) => forgot_page(&a),
        ("POST", ["forgot"]) => forgot_submit(&mut a).await,
        ("GET", ["reset"]) => reset_page(&a),
        ("POST", ["reset"]) => reset_submit(&mut a).await,
        ("POST", ["logout"]) => logout(&mut a).await,
        // ---- 仪表盘 ----
        ("GET", []) => dashboard(&a).await,
        // ---- 文章 / 页面 ----
        ("GET", ["posts"]) => content::posts_list(&a, "post").await,
        ("GET", ["pages"]) => content::posts_list(&a, "page").await,
        ("GET", ["posts", "new"]) => content::post_edit(&a, "post", 0).await,
        ("GET", ["posts", id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, "post", n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["pages", "new"]) => content::post_edit(&a, "page", 0).await,
        ("GET", ["pages", id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, "page", n).await,
            Err(_) => not_found(&a),
        },
        // ---- 自定义内容类型（插件 filter.register 注册，后台地址 /admin/contents/<kind>）----
        ("GET", ["contents", kind]) => content::posts_list(&a, kind).await,
        ("GET", ["contents", kind, "new"]) => content::post_edit(&a, kind, 0).await,
        ("GET", ["contents", kind, id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, kind, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["contents", _kind, id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["contents", kind, id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, kind, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["contents", kind, id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, kind, n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["contents", kind, id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, kind, n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["posts", "save"]) => content::post_save(&mut a).await,
        ("POST", ["posts", "batch"]) => content::post_batch(&mut a, "post").await,
        ("POST", ["pages", "batch"]) => content::post_batch(&mut a, "page").await,
        ("POST", ["contents", kind, "batch"]) => content::post_batch(&mut a, kind).await,
        ("POST", ["posts", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["pages", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 修订历史 ----
        ("GET", ["posts", id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, "post", n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["pages", id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, "page", n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["posts", id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, "post", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["pages", id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, "page", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["posts", id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, "post", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["pages", id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, "page", n, r).await,
            _ => not_found(&a),
        },
        // ---- 分类与标签 ----
        ("GET", ["metas"]) => content::metas_page(&a).await,
        ("POST", ["metas", "save"]) => content::meta_save(&mut a).await,
        ("POST", ["metas", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::meta_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 评论 ----
        ("GET", ["comments"]) => content::comments_page(&a).await,
        ("POST", ["comments", "batch"]) => content::comment_batch(&mut a).await,
        ("POST", ["comments", id, "status"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_status(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "edit"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_edit(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "reply"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_reply(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 媒体 ----
        ("GET", ["media"]) => content::media_page(&a).await,
        ("POST", ["media", "upload"]) => content::media_upload(&mut a).await,
        ("POST", ["media", "batch"]) => content::media_batch(&mut a).await,
        ("POST", ["media", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::media_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["media", id, "meta"]) => match id.parse::<i64>() {
            Ok(n) => content::media_meta_save(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 用户 ----
        ("GET", ["users"]) => content::users_page(&a).await,
        ("GET", ["users", "new"]) => content::user_edit(&a, 0).await,
        ("GET", ["users", id]) => match id.parse::<i64>() {
            Ok(n) => content::user_edit(&a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["users", "save"]) => content::user_save(&mut a).await,
        ("POST", ["users", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::user_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 主题 ----
        ("GET", ["themes"]) => content::themes_page(&a).await,
        ("POST", ["themes", "upload"]) => content::theme_upload(&mut a).await,
        ("POST", ["themes", slug, "activate"]) => content::theme_activate(&mut a, slug).await,
        ("POST", ["themes", slug, "delete"]) => content::theme_delete(&mut a, slug).await,
        ("GET", ["themes", slug, "files"]) => content::theme_files_page(&a, slug).await,
        ("POST", ["themes", slug, "files", "save"]) => content::theme_files_save(&mut a, slug).await,
        ("GET", ["themes", slug, "settings"]) => content::theme_settings_page(&a, slug).await,
        ("POST", ["themes", slug, "settings", "save"]) => {
            content::theme_settings_save(&mut a, slug).await
        }
        // ---- 插件 ----
        ("GET", ["plugins"]) => content::plugins_page(&a).await,
        ("POST", ["plugins", "upload"]) => content::plugin_upload(&mut a).await,
        ("GET", ["plugins", id]) => content::plugin_detail_page(&a, id).await,
        ("POST", ["plugins", id, "toggle"]) => content::plugin_toggle(&mut a, id).await,
        ("POST", ["plugins", id, "delete"]) => content::plugin_delete(&mut a, id).await,
        ("POST", ["plugins", id, "settings", "save"]) => content::plugin_settings_save(&mut a, id).await,
        // ---- 导航与小工具（合并原「菜单」「小工具」两页；旧地址跳转到新页）----
        ("GET", ["layout"]) => site::layout_page(&a).await,
        ("POST", ["layout", "menu"]) => site::menu_save(&mut a).await,
        ("POST", ["layout", "widgets"]) => site::widgets_save(&mut a).await,
        ("GET", ["menu"]) | ("GET", ["widgets"]) => crate::http_util::redirect("/admin/layout"),
        ("POST", ["menu", "save"]) => site::menu_save(&mut a).await,
        ("POST", ["widgets", "save"]) => site::widgets_save(&mut a).await,
        // ---- 设置 ----
        ("GET", ["options"]) => content::options_page(&a).await,
        ("POST", ["options", "save"]) => content::options_save(&mut a).await,
        // ---- 工具 ----
        ("GET", ["tools"]) => content::tools_page(&a).await,
        ("GET", ["tools", "export"]) => content::tools_export(&a).await,
        ("GET", ["tools", "backup", name]) => content::tools_download(&a, name).await,
        ("POST", ["tools", "backup"]) => content::tools_backup(&mut a).await,
        ("POST", ["tools", "restore"]) => content::tools_restore(&mut a).await,
        ("POST", ["tools", "import"]) => content::tools_import(&mut a).await,
        ("POST", ["tools", "rebuild"]) => content::tools_rebuild(&mut a).await,
        ("POST", ["tools", "flush"]) => content::tools_flush(&mut a).await,
        ("POST", ["tools", "check-update"]) => content::tools_check_update(&mut a).await,
        // ---- 审计 ----
        ("GET", ["audit"]) => audit_page(&a).await,
        // ---- 个人资料 ----
        ("GET", ["profile"]) => profile_page(&a, None, None).await,
        ("POST", ["profile", "save"]) => profile_save(&mut a).await,
        ("POST", ["profile", "password"]) => profile_password(&mut a).await,
        ("POST", ["profile", "tokens", "create"]) => token_create_post(&mut a).await,
        ("POST", ["profile", "tokens", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => token_revoke_post(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["profile", "webauthn", "register-begin"]) => webauthn_register_begin(&mut a).await,
        ("POST", ["profile", "webauthn", "register-finish"]) => webauthn_register_finish(&mut a).await,
        ("POST", ["profile", "webauthn", "delete"]) => webauthn_delete_post(&mut a).await,
        ("POST", ["2fa", "enable"]) => twofa_enable_post(&mut a).await,
        ("POST", ["2fa", "confirm"]) => twofa_confirm_post(&mut a).await,
        ("POST", ["2fa", "disable"]) => twofa_disable_post(&mut a).await,
        // ---- 预览 ----
        ("POST", ["preview"]) => preview(&mut a).await,
        _ => not_found(&a),
    }
}

pub(crate) fn not_found(a: &Actx) -> Response {
    a.message_page("页面不存在", "请求的后台页面不存在。")
}
