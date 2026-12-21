//! API v1 第二轮管理面：主题、插件、导航布局、备份恢复导入导出、
//! 仪表盘统计、审计列表、个人安全、搜索、健康检查、修订删除。
//!
//! 目标：第三方软件用一个管理员 API key 即可完成所有后台操作、永不打开
//! 管理界面。全部接口复用后台原校验与副作用（不写第二份业务逻辑）：
//! 主题走 `ThemeEngine`、插件走 `PluginEngine`、布局走后台菜单校验、
//! 备份恢复走后台 `restore_from`（恢复前留底失败即中止）、导入走
//! `import::parse_bytes` + `run_import`。
//!
//! 权限按后台权限矩阵分段：themes/plugins/tools/audit 只管理员；
//! profile（个人资料/两步验证）登录即可、只能管自己；dashboard 任意
//! 登录角色；search/health 任意登录角色（按后台 `can` 复用 `admin::can`）。
//! 危险操作（恢复备份、关闭两步验证、开启两步验证、改自己密码）另加当
//! 前账号密码复验，与后台一致。
//!
//! zip 类上传（主题/插件/导入文件）用 base64，普通 JSON 客户端可发。

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use pagella_core::models::Content;
use pagella_core::repo;
use pagella_core::util::{
    now, password_is_weak, random_hex, sha256_hex, totp_new_secret, totp_otpauth_url,
    totp_verify, tz_parse,
};
use pagella_core::version::APP_VERSION;

use crate::admin::can;
use crate::api_ext::{
    api_err, get_str, json_body, method_not_allowed, not_found, parse_pagination, user_json,
    verify_password_blocking, Ctx,
};
use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, peer_ip_of_parts, AppState};

// ================= 共用小助手 =================

async fn need_password(c: &Ctx, v: &Value) -> Result<(), Response> {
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

fn json_body_opt(c: &Ctx) -> Value {
    if c.body.is_empty() {
        return json!({});
    }
    serde_json::from_slice(&c.body).unwrap_or_else(|_| json!({}))
}

fn decode_base64(s: &str) -> Result<Vec<u8>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let s2: String = s.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    STANDARD.decode(s2.as_bytes()).map_err(|e| e.to_string())
}

fn bytes_from_zip_value(v: &Value) -> Result<Vec<u8>, Response> {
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

async fn audit(c: &Ctx, action: &str, target: &str, detail: &str) {
    let _ = repo::audit(&c.st.db, c.actor.user.id, action, target, &c.ip, detail).await;
}

async fn emit_user_updated(c: &Ctx, uid: i64, changed: &[&str]) {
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

async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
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

// ================= 仪表盘 / 审计 / 搜索 / 健康 =================

async fn dashboard(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "dashboard") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问仪表盘");
    }
    let st = repo::stats(&c.st.db).await.unwrap_or(repo::Stats {
        posts: 0,
        pages: 0,
        comments: 0,
        pending: 0,
        media: 0,
        users: 0,
        db_bytes: 0,
    });
    let audits = repo::audit_list(&c.st.db, None, 8, 0).await.ok().map(|x| x.0).unwrap_or_default();
    let recent_comments = repo::comments_admin(&c.st.db, Some("waiting"), None, None, 5, 0)
        .await
        .ok()
        .map(|x| x.0)
        .unwrap_or_default();
    let since = now() - 7 * 86400;
    let ts = repo::comment_timestamps_since(&c.st.db, since).await.unwrap_or_default();
    let mut days: Vec<(i64, i64)> = Vec::new();
    for i in (0..7).rev() {
        let day = since + i * 86400 - (since % 86400);
        let cnt = ts.iter().filter(|&&t| t >= day && t < day + 86400).count() as i64;
        days.push((day, cnt));
    }
    json_response(
        StatusCode::OK,
        &json!({
            "stats": {
                "posts": st.posts, "pages": st.pages, "comments": st.comments,
                "pending_comments": st.pending, "media": st.media, "users": st.users,
                "db_bytes": st.db_bytes,
            },
            "recent_audit": audits.iter().map(|r| json!({
                "id": r.id, "created_at": r.created_at, "user_id": r.user_id,
                "action": r.action, "target": r.target, "ip_prefix": r.ip_prefix, "detail": r.detail,
            })).collect::<Vec<_>>(),
            "recent_pending_comments": recent_comments.iter().map(|x| json!({
                "id": x.id, "cid": x.cid, "author": x.author, "text": x.text,
                "status": x.status, "created_at": x.created_at,
            })).collect::<Vec<_>>(),
            "comments_last_7d": days.iter().map(|(d, n)| json!({"t": d, "count": n})).collect::<Vec<_>>(),
            "version": APP_VERSION,
        }),
    )
}

async fn audit_list(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "audit") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权查看审计");
    }
    let (limit, offset) = parse_pagination(c);
    let action = c.query.get("action").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match repo::audit_list(&c.st.db, action.as_deref(), limit, offset).await {
        Ok((rows, total)) => json_response(
            StatusCode::OK,
            &json!({
                "items": rows.iter().map(|r| json!({
                    "id": r.id, "created_at": r.created_at, "user_id": r.user_id,
                    "action": r.action, "target": r.target, "ip_prefix": r.ip_prefix, "detail": r.detail,
                })).collect::<Vec<_>>(),
                "total": total, "limit": limit, "offset": offset,
            }),
        ),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    }
}

async fn search(c: &Ctx) -> Response {
    // 任意已登录角色（与后台搜索要求一致：需登录）；只搜已发布内容。
    let q = c.query.get("q").cloned().unwrap_or_default();
    let q = q.trim();
    if q.is_empty() {
        return json_response(StatusCode::OK, &json!({"items": [], "total": 0}));
    }
    let (limit, offset) = parse_pagination(c);
    let args = repo::QueryArgs::default();
    match repo::search_args(&c.st.db, q, &args, limit, offset).await {
        Ok((rows, total)) => json_response(
            StatusCode::OK,
            &json!({
                "items": rows.iter().map(|r| json!({
                    "id": r.id, "title": r.title, "slug": r.slug, "created_at": r.created_at,
                    "excerpt": r.excerpt, "comments_num": r.comments_num,
                    "snippet": r.snippet, "anchor": r.anchor, "section": r.section,
                })).collect::<Vec<_>>(),
                "total": total, "limit": limit, "offset": offset,
            }),
        ),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("检索失败：{e}")),
    }
}

async fn health(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "dashboard") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问健康信息");
    }
    let v = render_public::render_healthz(&c.st).await;
    json_response(StatusCode::OK, &v)
}

// ================= 主题 =================

fn ensure_themes(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "themes") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理主题"));
    }
    Ok(())
}

fn theme_list_item(c: &Ctx, t: &pagella_theme::ThemeInfo) -> Value {
    let site = c.st.site_opts();
    let _ = site;
    json!({
        "slug": t.slug, "name": t.name, "version": t.version, "api": t.api,
        "author": t.author, "description": t.description, "parent": t.parent,
        "builtin": t.builtin, "active": t.active, "editable": t.editable,
    })
}

async fn themes_list(c: &Ctx) -> Response {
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

async fn themes_upload(c: &Ctx) -> Response {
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

async fn theme_get(c: &Ctx, slug: &str) -> Response {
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

async fn theme_activate(c: &Ctx, slug: &str) -> Response {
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

async fn theme_delete(c: &Ctx, slug: &str) -> Response {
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

async fn theme_files(c: &Ctx, slug: &str) -> Response {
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

async fn theme_file_save(c: &Ctx, slug: &str, file: &str) -> Response {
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

async fn theme_file_delete(c: &Ctx, slug: &str, _file: &str) -> Response {
    // 主题引擎没有单文件删除 API：删除整主题走 DELETE /themes/{slug}。
    let _ = (c, slug);
    api_err(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "主题文件不能单独删除；如需删除主题请用 DELETE /api/v1/themes/{slug}",
    )
}

async fn theme_settings_get(c: &Ctx, slug: &str) -> Response {
    theme_get(c, slug).await
}

async fn theme_settings_save(c: &Ctx, slug: &str) -> Response {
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

// ================= 插件 =================

fn ensure_plugins(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "plugins") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理插件"));
    }
    Ok(())
}

fn plugin_setting_json(s: &pagella_plugin::manifest::SettingDef) -> Value {
    json!({
        "key": s.key, "type": s.kind, "label": s.label, "description": s.description,
        "options": s.options.iter().map(|o| json!({"value": o.value, "label": o.label})).collect::<Vec<_>>(),
        "default": s.default_string(),
    })
}

async fn plugins_list(c: &Ctx) -> Response {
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

async fn plugins_upload(c: &Ctx) -> Response {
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

fn find_plugin(c: &Ctx, id: &str) -> Option<pagella_plugin::PluginInfo> {
    c.st.plugins.list().into_iter().find(|x| x.id == id)
}

async fn plugin_get(c: &Ctx, id: &str) -> Response {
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

async fn plugin_toggle(c: &Ctx, id: &str) -> Response {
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

async fn plugin_settings_get(c: &Ctx, id: &str) -> Response {
    plugin_get(c, id).await
}

async fn plugin_settings_save(c: &Ctx, id: &str) -> Response {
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

async fn plugin_delete(c: &Ctx, id: &str) -> Response {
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

async fn plugin_admin_ext(c: &Ctx, id: &str, rest: &[&str]) -> Response {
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

// ================= 导航与小工具 =================

fn ensure_themes_layout(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "themes") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理导航与小工具"));
    }
    Ok(())
}

const MENU_NAMES_API: [&str; 3] = ["main", "footer", "sidebar"];

async fn layout_menu_get(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !MENU_NAMES_API.contains(&name) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的菜单名");
    }
    let saved = repo::opt_all(&c.st.db).await.unwrap_or_default();
    let cur = saved.get(&format!("menu.{name}")).cloned().unwrap_or_default();
    let rows = crate::admin::site::read_rows(&cur);
    let items: Vec<Value> = rows
        .iter()
        .map(|(label, url)| json!({"label": label, "url": url}))
        .collect();
    json_response(StatusCode::OK, &json!({"name": name, "items": items, "content": cur}))
}

async fn layout_menu_save(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    let name = if name.is_empty() { "main".to_string() } else { name.to_string() };
    if !MENU_NAMES_API.contains(&name.as_str()) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的菜单名");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // 三种入参：content（「文字 | 链接」多行文本）、items（[{label,url}]）、
    // rows（后台表单 ml_/mu_ 兼容文本，JSON 侧很少用）。
    let content = if let Some(raw) = get_str(&v, "content") {
        match crate::admin::site::parse_menu(&raw) {
            Ok(s) => s,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &e),
        }
    } else if let Some(arr) = v.get("items").and_then(|x| x.as_array()) {
        let mut lines: Vec<String> = Vec::new();
        for it in arr {
            let label = it.get("label").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let url = it.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if label.is_empty() && url.is_empty() {
                continue;
            }
            lines.push(format!("{label} | {url}"));
        }
        if lines.is_empty() {
            String::new()
        } else {
            match crate::admin::site::parse_menu(&lines.join("\n")) {
                Ok(s) => s,
                Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &e),
            }
        }
    } else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 content 或 items");
    };
    if let Err(e) = repo::opt_set(&c.st.db, &format!("menu.{name}"), &content).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.bump_epoch().await;
    audit(c, "menu.save", &format!("menu.{name}"), &format!("{} 项", content.lines().count())).await;
    crate::static_pages::notify_dep_changed(&c.st, &format!("menu:{name}"));
    json_response(StatusCode::OK, &json!({"name": name, "items_count": content.lines().count()}))
}

async fn layout_widgets_get(c: &Ctx, area: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !crate::site_ext::valid_widget_area(area) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的小工具区域");
    }
    let saved = repo::opt_all(&c.st.db).await.unwrap_or_default();
    let ids = saved
        .get(&format!("widgets.{area}"))
        .cloned()
        .unwrap_or_default();
    let html = saved.get(&format!("widget_html.{area}")).cloned().unwrap_or_default();
    let id_list: Vec<&str> = ids.split(',').filter(|s| !s.trim().is_empty()).collect();
    json_response(
        StatusCode::OK,
        &json!({
            "area": area,
            "widget_ids": id_list,
            "available": crate::site_ext::WIDGET_IDS.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "html": html,
        }),
    )
}

async fn layout_widgets_save(c: &Ctx, area: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !crate::site_ext::valid_widget_area(area) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的小工具区域");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(arr) = v.get("widget_ids").and_then(|x| x.as_array()) {
        for it in arr {
            if let Some(s) = it.as_str() {
                if crate::site_ext::WIDGET_IDS.iter().any(|(wid, _)| *wid == s) {
                    ids.push(s.to_string());
                }
            }
        }
    } else if let Some(s) = get_str(&v, "widgets") {
        // 兼容逗号串
        for part in s.split(',') {
            let p = part.trim();
            if crate::site_ext::WIDGET_IDS.iter().any(|(wid, _)| *wid == p) {
                ids.push(p.to_string());
            }
        }
    }
    let html_in = get_str(&v, "html").unwrap_or_default();
    if html_in.len() > 65536 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "自定义 HTML 过长（最多 64KB）");
    }
    let pairs = vec![
        (format!("widgets.{area}"), ids.join(",")),
        (format!("widget_html.{area}"), html_in),
    ];
    if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.bump_epoch().await;
    audit(c, "widgets.save", &format!("widgets.{area}"), &format!("内置：{}", ids.join(","))).await;
    crate::static_pages::notify_dep_changed(&c.st, &format!("widget:{area}"));
    json_response(StatusCode::OK, &json!({"area": area, "widget_ids": ids}))
}

// ================= 工具：备份 / 恢复 / 导入导出 / 重建 =================

fn ensure_tools(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "tools") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权使用工具"));
    }
    Ok(())
}

async fn tools_backups_list(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let rows = crate::admin::content::list_backups(&c.st);
    let items: Vec<Value> = rows
        .iter()
        .map(|(name, size, mtime)| json!({"name": name, "size": size, "mtime": mtime}))
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64}))
}

async fn tools_backup_get(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return not_found();
    }
    let path = c.st.backups_dir.join(name);
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) => m,
        Err(_) => return not_found(),
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    json_response(StatusCode::OK, &json!({"name": name, "size": meta.len(), "mtime": mtime}))
}

async fn tools_download(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return not_found();
    }
    let path = c.st.backups_dir.join(name);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => return not_found(),
    };
    let mut resp = Response::builder().status(StatusCode::OK);
    resp = resp
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .header(header::CACHE_CONTROL, "no-store");
    resp.body(Body::from(bytes)).unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn tools_restore(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = need_password(c, &v).await {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "备份文件名非法");
    }
    let src = c.st.backups_dir.join(name);
    if !src.is_file() {
        return api_err(StatusCode::NOT_FOUND, "not_found", "备份文件不存在");
    }
    let pre = c.st.backups_dir.join(format!("pre-restore-{}.db", now()));
    if let Err(e) = crate::admin::content::pre_restore_backup(&c.st.db, &pre).await {
        return api_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &format!("恢复前自动备份失败，已中止恢复（当前数据库未改动）：{e:#}"),
        );
    }
    if let Err(e) = crate::admin::content::restore_from(&c.st, &src).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("恢复失败：{e}"));
    }
    let _ = c.st.refresh_site().await;
    let _ = c.st.reload_theme();
    let _ = c.st.reload_plugins().await;
    c.st.cache.clear();
    let _ = repo::audit(&c.st.db, c.actor.user.id, "backup.restore", name, &c.ip, "恢复备份并清空会话").await;
    let _ = crate::static_pages::rotate_to_old(&c.st);
    Arc::clone(&c.st).spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"restored": true, "name": name, "pre_backup": pre.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string()}))
}

async fn tools_export(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let contents: Vec<Content> = sqlx::query_as("SELECT * FROM contents ORDER BY id")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let mut metas = repo::meta_list(&c.st.db, "category").await.unwrap_or_default();
    metas.extend(repo::meta_list(&c.st.db, "tag").await.unwrap_or_default());
    let rels: Vec<(i64, i64)> = sqlx::query_as("SELECT cid, mid FROM relationships ORDER BY cid, mid")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let comments: Vec<pagella_core::models::Comment> = sqlx::query_as("SELECT * FROM comments ORDER BY id")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let fields_rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT cid, name, value FROM content_fields ORDER BY cid, name")
            .fetch_all(&c.st.db.pool)
            .await
            .unwrap_or_default();
    let fields: Vec<Value> = fields_rows
        .into_iter()
        .map(|(cid, name, value)| json!({"cid": cid, "name": name, "value": value}))
        .collect();
    let out = json!({
        "version": APP_VERSION,
        "exported_at": now(),
        "contents": contents,
        "metas": metas,
        "relationships": rels,
        "comments": comments,
        "fields": fields,
    });
    audit(
        c,
        "export.run",
        "json",
        &format!(
            "contents={} comments={}",
            out["contents"].as_array().map(|v| v.len()).unwrap_or(0),
            out["comments"].as_array().map(|v| v.len()).unwrap_or(0)
        ),
    )
    .await;
    let body = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string());
    let mut resp = Response::builder().status(StatusCode::OK);
    resp = resp
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"pagella-export-{}.json\"", now()))
        .header(header::CACHE_CONTROL, "no-store");
    resp.body(Body::from(body)).unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn tools_import(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut data: Vec<u8> = Vec::new();
    let mut stem = String::new();
    if let Some(s) = get_str(&v, "data") {
        data = s.into_bytes();
    } else if let Some(b64) = get_str(&v, "data_base64").or_else(|| get_str(&v, "file_base64")) {
        match decode_base64(&b64) {
            Ok(b) => data = b,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("base64 解码失败：{e}")),
        }
    } else if let Some(s) = get_str(&v, "name") {
        // 便捷形态：按文件名取已上传的 stem（Markdown slug 回退）
        stem = s
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&s)
            .rsplit_once('.')
            .map(|(x, _)| x.to_string())
            .unwrap_or_default();
        data = Vec::new();
    }
    if let Some(s) = get_str(&v, "stem") {
        stem = s;
    }
    if data.iter().all(|b| b.is_ascii_whitespace()) {
        return api_err(
            StatusCode::BAD_REQUEST,
            "missing_field",
            "缺少 data / data_base64（Pagella JSON 导出 / WordPress WXR / Typecho .dat / Markdown）",
        );
    }
    let tz_name = c.st.site_opts().tz_name_str().to_string();
    let tz = tz_parse(&tz_name).unwrap_or(chrono_tz::UTC);
    let bundle = match crate::import::parse_bytes(&data, &stem, tz) {
        Ok(b) => b,
        Err(e) => return api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    };
    match crate::import::run_import(&c.st, &bundle, c.actor.user.id, &c.ip, false).await {
        Ok(rep) => json_response(
            StatusCode::OK,
            &json!({
                "source": rep.source, "contents_imported": rep.contents_imported,
                "contents_skipped": rep.contents_skipped, "contents_ignored": rep.contents_ignored,
                "comments_imported": rep.comments_imported, "comments_skipped": rep.comments_skipped,
                "dry_run": rep.dry_run,
            }),
        ),
        Err(e) => api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    }
}

async fn tools_rebuild(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    c.st.cache.clear();
    if crate::admin::content::has_write_path_filter(&c.st) {
        crate::admin::content::spawn_plugin_change_rebuild(&c.st);
        audit(c, "cache.flush", "static", "重放写路径过滤器并重建（后台）").await;
    } else {
        let _ = crate::static_pages::rotate_to_old(&c.st);
        Arc::clone(&c.st).spawn_static_rebuild();
        audit(c, "cache.flush", "static", "触发全量静态重建（后台队列）").await;
    }
    json_response(StatusCode::OK, &json!({"rebuilt": true}))
}

async fn tools_flush(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    c.st.cache.clear();
    audit(c, "cache.flush", "moka", "手动清空页面缓存").await;
    json_response(StatusCode::OK, &json!({"flushed": true}))
}

async fn tools_check_update(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let cfg = &c.st.cfg.update;
    let msg = if cfg.enabled {
        format!(
            "当前版本 {}。更新检查已启用（feed_url={}），但当前构建未链接 HTTP 客户端，无法联网查询；请手工访问发布页比对版本。",
            APP_VERSION, cfg.feed_url
        )
    } else {
        format!(
            "当前版本 {}。更新检查未启用（config.toml [update].enabled=false）。",
            APP_VERSION
        )
    };
    json_response(StatusCode::OK, &json!({"current_version": APP_VERSION, "enabled": cfg.enabled, "feed_url": cfg.feed_url, "message": msg}))
}

// ================= 个人安全 =================

async fn profile_get(c: &Ctx) -> Response {
    let u = &c.actor.user;
    let email_code = c.st.cfg.security.login_email_code;
    let mut v = user_json(u);
    v["email_code_login"] = json!(email_code);
    v["pending_2fa"] = json!(c.st.mem.lock().map(|g| g.pending_2fa.contains_key(&u.id)).unwrap_or(false));
    json_response(StatusCode::OK, &json!({"item": v}))
}

async fn profile_save(c: &Ctx) -> Response {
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

async fn profile_password(c: &Ctx) -> Response {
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

async fn profile_2fa_enable(c: &Ctx) -> Response {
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

async fn profile_2fa_confirm(c: &Ctx) -> Response {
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

async fn profile_2fa_disable(c: &Ctx) -> Response {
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
async fn profile_webauthn_list(c: &Ctx) -> Response {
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

async fn webauthn_actx(c: &Ctx) -> crate::admin::Actx {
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

async fn profile_webauthn_register_begin(c: &Ctx) -> Response {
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

async fn profile_webauthn_register_finish(c: &Ctx) -> Response {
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

async fn profile_webauthn_delete(c: &Ctx, id: &str) -> Response {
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

// ================= 修订删除（供 api.rs 的 posts 路径加挂同义路由由 lib.rs 转发） =================

pub(crate) async fn revision_delete_handler(
    st: &Arc<AppState>,
    role: &str,
    caller_id: i64,
    ip: &str,
    id: i64,
    rid: i64,
) -> Response {
    // kind 由内容决定：post -> posts 段，page -> pages 段；与后台一致。
    let row = match repo::content_by_id(&st.db, id).await {
        Ok(Some(r)) => r,
        _ => return not_found(),
    };
    let section = if row.r#type == "page" { "pages" } else { "posts" };
    if !can(role, section) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权操作该内容");
    }
    if role == "author" && row.author_id != caller_id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能操作自己的文章");
    }
    if repo::revision_by_id(&st.db, id, rid).await.ok().flatten().is_none() {
        return not_found();
    }
    let _ = repo::revision_delete(&st.db, id, rid).await;
    let _ = repo::audit(
        &st.db,
        caller_id,
        "content.revision.delete",
        &row.slug,
        ip,
        &format!("id={id} revision={rid}"),
    )
    .await;
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id, "revision_id": rid}))
}

// 保留 Content 类型在模块内的可见引用（export 路径已直接用 sqlx::query_as）。
#[allow(dead_code)]
type _ContentAlias = Content;
