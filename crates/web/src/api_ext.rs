//! API v1 扩展：用户完整管理、公开只读接口、令牌自助管理。
//!
//! - 用户管理（仅管理员）：创建/读取/更新/改密/启用禁用/删除，复用后台
//!   `admin::content::user_save`/`user_delete` 的全部校验（登录名规则、
//!   密码强度、至少保留一名启用管理员、不能删自己/不能改自己角色或停用自己）；
//!   改密/停用/删用户后踢下线并撤销其全部令牌（self 模式除外需当前令牌密码复验）。
//! - 公开只读（免登录）：只暴露已发布且未设访问密码的内容、已通过评论、
//!   分类标签与站点公开信息；草稿/定时/隐藏/密码保护内容一律 404；
//!   评论不回邮箱/IP/UA；已发布内容返回渲染后 HTML（免登录开发者最常用）。
//! - 令牌自助（需当前令牌）：列出/创建/撤销自己的令牌；创建需带当前账号密码
//!   复验（与后台一致），新令牌明文只返回一次；删除自己令牌可直接撤销当前令牌。
//!
//! 错误格式与主模块一致：`{"error":{"code":"…","message":"…"}}`。

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use pagella_core::models::{ApiToken, Comment, Content, Meta, User};
use pagella_core::repo;
use pagella_core::util::{
    now, password_hash, password_is_weak, password_verify, random_hex, sha256_hex, slugify_ascii, tz_parse,
};
use pagella_core::version::APP_VERSION;

use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, peer_ip_of_parts, AppState};

const PUBLIC_RATE_LIMIT_PER_MIN: usize = 300;
const ROLES: [&str; 4] = ["admin", "editor", "author", "visitor"];

pub(crate) struct Actor {
    pub(crate) user: User,
    pub(crate) token: ApiToken,
}

pub(crate) struct Ctx {
    pub(crate) st: Arc<AppState>,
    pub(crate) actor: Actor,
    pub(crate) ip: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) body: Bytes,
}

pub(crate) fn api_err(status: StatusCode, code: &str, msg: &str) -> Response {
    let mut resp = json_response(status, &json!({"error": {"code": code, "message": msg}}));
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"pagella\""));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    }
    resp
}

pub(crate) fn not_found() -> Response {
    api_err(StatusCode::NOT_FOUND, "not_found", "接口或资源不存在")
}

pub(crate) fn method_not_allowed() -> Response {
    api_err(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "该接口不支持此 HTTP 方法")
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let mut it = v.splitn(2, ' ');
    let scheme = it.next()?;
    let rest = it.next()?.trim();
    if !scheme.eq_ignore_ascii_case("bearer") || rest.is_empty() {
        return None;
    }
    Some(rest.to_string())
}

fn valid_token_format(t: &str) -> bool {
    t.len() == 68 && t.starts_with("pgl_") && t[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) async fn authenticate(st: &AppState, headers: &HeaderMap) -> Result<Actor, Response> {
    let Some(raw) = bearer_token(headers) else {
        return Err(api_err(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少 Authorization: Bearer *** 请求头",
        ));
    };
    if !valid_token_format(&raw) {
        return Err(api_err(StatusCode::UNAUTHORIZED, "unauthorized", "令牌格式不正确"));
    }
    let hash = sha256_hex(raw.as_bytes());
    let tok = match repo::api_token_by_hash(&st.db, &hash).await {
        Ok(Some(t)) => t,
        Ok(None) => return Err(api_err(StatusCode::UNAUTHORIZED, "unauthorized", "令牌无效或已撤销")),
        Err(_) => return Err(api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "数据库错误")),
    };
    let t = now();
    if tok.expires_at != 0 && t >= tok.expires_at {
        return Err(api_err(StatusCode::UNAUTHORIZED, "token_expired", "令牌已过期，请重新创建"));
    }
    let user = match repo::user_by_id(&st.db, tok.user_id).await {
        Ok(Some(u)) => u,
        Ok(None) => return Err(api_err(StatusCode::UNAUTHORIZED, "unauthorized", "令牌所属账号不存在")),
        Err(_) => return Err(api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "数据库错误")),
    };
    if user.activated == 0 || user.role == "visitor" {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "账号未激活或已被禁用"));
    }
    let _ = repo::api_token_touch(&st.db, tok.id, tok.last_used_at).await;
    Ok(Actor { user, token: tok })
}

pub(crate) fn json_body(c: &Ctx) -> Result<Value, Response> {
    if c.body.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "invalid_json", "请求体为空，需要 JSON 对象"));
    }
    let v: Value = match serde_json::from_slice(&c.body) {
        Ok(v) => v,
        Err(e) => return Err(api_err(StatusCode::BAD_REQUEST, "invalid_json", &format!("JSON 解析失败：{e}"))),
    };
    if !v.is_object() {
        return Err(api_err(StatusCode::BAD_REQUEST, "invalid_json", "请求体必须是 JSON 对象"));
    }
    Ok(v)
}

pub(crate) fn get_str(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(|s| s.to_string())
}

pub(crate) fn get_i64(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64())
}

pub(crate) fn get_bool(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(|x| x.as_bool())
}

pub(crate) fn parse_pagination(c: &Ctx) -> (i64, i64) {
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    (limit, offset)
}

pub(crate) async fn hash_password_blocking(st: &AppState, pw: String) -> Result<String, Response> {
    // 与后台同一 Argon2 并发闸门，避免 API 绕过限流打满哈希资源。
    let Ok(_permit) = st.pw_sem.clone().try_acquire_owned() else {
        return Err(api_err(StatusCode::SERVICE_UNAVAILABLE, "busy", "服务繁忙，请稍后再试"));
    };
    let sec = st.cfg.security.clone();
    tokio::task::spawn_blocking(move || {
        password_hash(&pw, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    .map_err(|_| api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "密码哈希失败"))?
    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("密码哈希失败：{e}")))
}

pub(crate) async fn verify_password_blocking(st: &AppState, hash: String, pw: String) -> bool {
    // 与后台同一 Argon2 并发闸门，避免 API 绕过限流打满哈希资源。
    let Ok(_permit) = st.pw_sem.clone().try_acquire_owned() else {
        return false;
    };
    tokio::task::spawn_blocking(move || password_verify(&hash, &pw)).await.unwrap_or(false)
}

async fn count_enabled_admins(db: &pagella_core::db::Db) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND activated = 1")
        .fetch_one(&db.pool)
        .await
        .unwrap_or(1)
}

fn require_admin(c: &Ctx) -> Result<(), Response> {
    if c.actor.user.role != "admin" {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可执行此操作"));
    }
    Ok(())
}

async fn revoke_all_tokens_of(st: &AppState, user_id: i64, except_id: i64) {
    if let Ok(toks) = repo::api_token_list(&st.db, user_id).await {
        for t in toks {
            if t.id != except_id {
                let _ = repo::api_token_delete_any(&st.db, t.id).await;
            }
        }
    }
}

pub(crate) fn user_json(u: &User) -> Value {
    json!({
        "id": u.id,
        "name": u.name,
        "slug": u.slug,
        "mail": u.mail,
        "url": u.url,
        "screen_name": u.screen_name,
        "role": u.role,
        "timezone": u.timezone,
        "activated": u.activated != 0,
        "totp_enabled": u.totp_enabled != 0,
        "created_at": u.created_at,
        "logged_at": u.logged_at,
    })
}

/// 由已存用户拼 PATCH 后的目标字段（未传字段保持原值）。
struct UserPatch {
    screen_name: String,
    mail: String,
    url: String,
    timezone: String,
    role: String,
    activated: bool,
    password: Option<String>,
}

fn valid_mail(m: &str) -> bool {
    !m.is_empty() && m.contains('@') && !m.chars().any(|c| c.is_whitespace())
}

fn valid_role(r: &str) -> bool {
    ROLES.contains(&r)
}

// ================= 公开只读（免登录）=================

/// 公开分发入口：只处理 /api/v1/public/*（调用方已按路径判定归属）。
pub async fn public_dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = parse_pairs(req.uri().query().unwrap_or(""));
    let (parts, _body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let headers = parts.headers;
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    if method.as_str() != "GET" && method.as_str() != "HEAD" {
        return method_not_allowed();
    }
    if !st.rate_limit(&format!("api-public:{ip}"), PUBLIC_RATE_LIMIT_PER_MIN, 60) {
        return api_err(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "请求过于频繁，请稍后再试（每 IP 每分钟 300 次）",
        );
    }
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    // 期望 api / v1 / public / ...
    if segs.len() < 3 || segs[0] != "api" || segs[1] != "v1" || segs[2] != "public" {
        return not_found();
    }
    let rest: Vec<&str> = segs.iter().skip(3).map(String::as_str).collect();
    let ctx = Ctx {
        st: st.clone(),
        actor: Actor {
            user: User {
                id: 0,
                name: String::new(),
                slug: String::new(),
                mail: String::new(),
                password_hash: String::new(),
                url: String::new(),
                screen_name: String::new(),
                role: "visitor".to_string(),
                timezone: String::new(),
                totp_secret: String::new(),
                totp_enabled: 0,
                totp_last_step: 0,
                created_at: 0,
                activated: 0,
                logged_at: 0,
            },
            token: ApiToken {
                id: 0,
                user_id: 0,
                name: String::new(),
                token_hash: String::new(),
                prefix: String::new(),
                created_at: 0,
                last_used_at: 0,
                expires_at: 0,
            },
        },
        ip,
        query,
        body: Bytes::new(),
    };
    public_route(&method, &rest, &ctx).await
}

async fn public_route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
    match rest {
        [] | ["site"] => public_site(c).await,
        ["posts"] => public_posts_list(c).await,
        ["posts", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            public_post_get(c, id).await
        }
        ["posts", id, "comments"] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            public_comments_list(c, id).await
        }
        ["metas"] => public_metas_list(c).await,
        ["metas", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            public_meta_get(c, id).await
        }
        _ => {
            let _ = method;
            not_found()
        }
    }
}

fn public_content_json(st: &AppState, row: &Content, rels: &[Meta]) -> Value {
    let site = st.site_opts();
    let url = render_public::permalink(row, &site, render_public::first_category_slug(rels));
    let cats: Vec<&str> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.as_str()).collect();
    let tags: Vec<&str> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.as_str()).collect();
    json!({
        "id": row.id,
        "type": row.r#type,
        "title": row.title,
        "slug": row.slug,
        "url": url,
        "html": row.html,
        "text": row.text,
        "excerpt": row.excerpt,
        "author_id": row.author_id,
        "created_at": row.created_at,
        "modified_at": row.modified_at,
        "allow_comment": row.allow_comment != 0,
        "categories": cats,
        "tags": tags,
        "comments_num": row.comments_num,
        "views": row.views,
        "cover_media_id": row.cover_media_id,
    })
}

fn public_comment_json(m: &Comment) -> Value {
    json!({
        "id": m.id,
        "post_id": m.cid,
        "parent_id": m.parent_id,
        "author": m.author,
        "url": m.url,
        "author_id": m.author_id,
        "text": m.text,
        "created_at": m.created_at,
    })
}

fn meta_json_pub(m: &Meta) -> Value {
    json!({
        "id": m.id,
        "name": m.name,
        "slug": m.slug,
        "type": m.r#type,
        "description": m.description,
        "count": m.count,
        "sort_order": m.sort_order,
        "parent_id": m.parent_id,
    })
}

async fn public_site(c: &Ctx) -> Response {
    let site = c.st.site_opts();
    json_response(
        StatusCode::OK,
        &json!({
            "site_name": site.site_name(),
            "site_url": site.site_url_trimmed(),
            "site_description": site.site_desc(),
            "locale": site.locale(),
            "theme": site.theme_str(),
            "timezone": site.tz_name_str(),
            "permalink_pattern": site.permalink_pattern(),
            "version": APP_VERSION,
        }),
    )
}

async fn public_posts_list(c: &Ctx) -> Response {
    let qtype = c
        .query
        .get("type")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty() && crate::site_ext::is_registered_type(s))
        .unwrap_or("post")
        .to_string();
    let (limit, offset) = parse_pagination(c);
    let qa = pagella_core::repo::QueryArgs {
        sticky_first: true,
        ..Default::default()
    };
    let rows = match repo::list_published_q(&c.st.db, &qtype, &qa, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let total = repo::count_published_q(&c.st.db, &qtype, &qa).await.unwrap_or(0);
    let ids: Vec<i64> = rows.iter().map(|x| x.id).collect();
    let rels_map = repo::rels_for_contents(&c.st.db, &ids).await.unwrap_or_default();
    let items: Vec<Value> = rows
        .iter()
        .map(|r| public_content_json(&c.st, r, rels_map.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[])))
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit, "offset": offset}))
}

async fn load_public_post(c: &Ctx, id: i64) -> Result<(Content, Vec<Meta>), Response> {
    let Some(row) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return Err(api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在"));
    };
    // 公开只读：只认已发布且未设访问密码的；草稿/隐藏/定时/密码保护一律当不存在（不泄露存在性）。
    if row.status != "publish" || !row.password.is_empty() {
        return Err(api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在"));
    }
    let rels = repo::rels_for_content(&c.st.db, id).await.unwrap_or_default();
    Ok((row, rels))
}

async fn public_post_get(c: &Ctx, id: i64) -> Response {
    match load_public_post(c, id).await {
        Ok((row, rels)) => json_response(StatusCode::OK, &json!({"item": public_content_json(&c.st, &row, &rels)})),
        Err(r) => r,
    }
}

async fn public_comments_list(c: &Ctx, post_id: i64) -> Response {
    if let Err(r) = load_public_post(c, post_id).await {
        return r;
    }
    let (limit, offset) = parse_pagination(c);
    let rows = match repo::comments_approved(&c.st.db, post_id, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let total = repo::comments_count_status(&c.st.db, post_id, Some("approved")).await.unwrap_or(0);
    let items: Vec<Value> = rows.iter().map(public_comment_json).collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit, "offset": offset}))
}

async fn public_metas_list(c: &Ctx) -> Response {
    let qtype = c.query.get("type").map(|s| s.as_str()).filter(|s| !s.is_empty()).unwrap_or("category").to_string();
    let rows = match repo::meta_list(&c.st.db, &qtype).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows.iter().map(meta_json_pub).collect();
    let total = items.len() as i64;
    json_response(StatusCode::OK, &json!({"items": items, "total": total}))
}

async fn public_meta_get(c: &Ctx, id: i64) -> Response {
    match repo::meta_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": meta_json_pub(&m)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "分类不存在"),
    }
}

// ================= 需令牌：用户管理（仅管理员）=================

/// 扩展分发入口：只处理 users 完整管理与 tokens 自助（调用方已按路径判定归属，
/// 其余路径走原主模块，保证 posts/comments/media/metas/options/types/ext 行为不变、
/// 且不重复鉴权/限流）。
pub async fn dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = parse_pairs(req.uri().query().unwrap_or(""));
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let headers = parts.headers;
    let actor = match authenticate(&st, &headers).await {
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
    let ctx = Ctx { st, actor, ip, query, body };
    route(&method, &rest, &ctx).await
}

async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
    match rest {
        ["v1", "tokens"] => match method.as_str() {
            "GET" => tokens_list(c).await,
            "POST" => tokens_create(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "tokens", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "DELETE" => tokens_delete(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "users"] => match method.as_str() {
            "GET" => users_list_ext(c).await,
            "POST" => users_create_ext(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "users", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => user_get_ext(c, id).await,
                "PATCH" | "PUT" => user_update_ext(c, id).await,
                "DELETE" => user_delete_ext(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "users", id, "password"] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "POST" => user_password_ext(c, id).await,
                _ => method_not_allowed(),
            }
        }
        _ => not_found(),
    }
}

fn token_json(t: &ApiToken) -> Value {
    json!({
        "id": t.id,
        "name": t.name,
        "prefix": t.prefix,
        "created_at": t.created_at,
        "last_used_at": t.last_used_at,
        "expires_at": t.expires_at,
        "current": false,
    })
}

async fn tokens_list(c: &Ctx) -> Response {
    let rows = match repo::api_token_list(&c.st.db, c.actor.user.id).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|t| {
            let mut v = token_json(t);
            v["current"] = json!(t.id == c.actor.token.id);
            v
        })
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64}))
}

async fn tokens_create(c: &Ctx) -> Response {
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(name) = get_str(&v, "name") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 name");
    };
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "name 不能为空，且不超过 64 个字符");
    }
    let days = get_i64(&v, "days").unwrap_or(0);
    if !(0..=36500).contains(&days) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "days 需在 0–36500 之间（0 表示永不过期）");
    }
    let Some(pw) = get_str(&v, "password") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 password（需当前账号密码复验）");
    };
    if !verify_password_blocking(&c.st, c.actor.user.password_hash.clone(), pw).await {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前密码不正确");
    }
    if repo::api_token_count(&c.st.db, c.actor.user.id).await.unwrap_or(0) >= 50 {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "每人最多 50 个令牌，请先撤销不用的再创建");
    }
    let secret = random_hex(32);
    let token = format!("pgl_{secret}");
    let prefix = format!("pgl_{}", &secret[..8]);
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at = if days > 0 { now() + days * 86_400 } else { 0 };
    let id = match repo::api_token_create(&c.st.db, c.actor.user.id, &name, &prefix, &token_hash, expires_at).await {
        Ok(id) => id,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("创建令牌失败：{e}")),
    };
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.token.create", &name, &c.ip, &format!("id={id} prefix={prefix}")).await;
    json_response(
        StatusCode::CREATED,
        &json!({
            "token": token,
            "item": {
                "id": id,
                "name": name,
                "prefix": prefix,
                "created_at": now(),
                "last_used_at": 0,
                "expires_at": expires_at,
                "current": false,
            }
        }),
    )
}

async fn tokens_delete(c: &Ctx, id: i64) -> Response {
    match repo::api_token_delete(&c.st.db, id, c.actor.user.id).await {
        Ok(true) => {
            let _ = repo::audit(&c.st.db, c.actor.user.id, "api.token.revoke", &format!("id={id}"), &c.ip, "").await;
            json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
        }
        Ok(false) => api_err(StatusCode::NOT_FOUND, "not_found", "令牌不存在或不属于当前账号"),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("撤销失败：{e}")),
    }
}

async fn users_list_ext(c: &Ctx) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    let rows = match repo::user_list(&c.st.db).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows.iter().map(user_json).collect();
    let total = items.len() as i64;
    json_response(StatusCode::OK, &json!({"items": items, "total": total}))
}

async fn user_get_ext(c: &Ctx, id: i64) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    match repo::user_by_id(&c.st.db, id).await.ok().flatten() {
        Some(u) => json_response(StatusCode::OK, &json!({"item": user_json(&u)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "用户不存在"),
    }
}

async fn users_create_ext(c: &Ctx) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(name_raw) = get_str(&v, "name") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 name");
    };
    let name = name_raw.trim().to_string();
    if name.len() < 2 || name.len() > 32 || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "登录名需为 2–32 位字母数字（可含 _ -）");
    }
    let Some(mail_raw) = get_str(&v, "mail") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 mail");
    };
    let mail = mail_raw.trim().to_string();
    if !valid_mail(&mail) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "邮箱格式不正确");
    }
    let role = get_str(&v, "role").unwrap_or_else(|| "author".to_string());
    if !valid_role(&role) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "role 只能是 admin / editor / author / visitor");
    }
    let tz_in = get_str(&v, "timezone").unwrap_or_default();
    let tz = if tz_in.trim().is_empty() {
        c.st.site_opts().tz_name_str().to_string()
    } else if tz_parse(tz_in.trim()).is_ok() {
        tz_in.trim().to_string()
    } else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "timezone 非法：需要 IANA 名称，如 Asia/Shanghai");
    };
    let Some(pw) = get_str(&v, "password") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 password");
    };
    if pw.len() < 10 || password_is_weak(&pw) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "初始密码至少 10 位且不能是弱口令");
    }
    if repo::user_by_login(&c.st.db, &name).await.ok().flatten().is_some() {
        return api_err(StatusCode::CONFLICT, "conflict", "登录名已存在");
    }
    if repo::user_by_login(&c.st.db, &mail).await.ok().flatten().is_some() {
        return api_err(StatusCode::CONFLICT, "conflict", "邮箱已被占用");
    }
    let hash = match hash_password_blocking(&c.st, pw).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let slug = slugify_ascii(&name);
    let uid = match repo::user_create(&c.st.db, &name, &slug, &mail, &hash, &role, &tz).await {
        Ok(id) => id,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("创建用户失败：{e}")),
    };
    let screen_name = get_str(&v, "screen_name").unwrap_or_default();
    let url = get_str(&v, "url").unwrap_or_default();
    let _ = repo::user_update(&c.st.db, uid, &screen_name, &mail, &url, &tz, &role).await;
    let activated = get_bool(&v, "activated").unwrap_or(true);
    let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?")
        .bind(if activated { 1i64 } else { 0 })
        .bind(uid)
        .execute(&c.st.db.pool)
        .await;
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.user.create", &name, &c.ip, &format!("uid={uid} role={role}")).await;
    if c.st.plugins.has_hook("action.user.created") {
        let ev = json!({"user_id": uid, "name": name, "role": role, "by_admin": true, "actor_id": c.actor.user.id});
        c.st.plugins.run_action("action.user.created", &c.st.db, &ev.to_string()).await;
    }
    match repo::user_by_id(&c.st.db, uid).await.ok().flatten() {
        Some(u) => json_response(StatusCode::CREATED, &json!({"item": user_json(&u)})),
        None => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "创建后读取用户失败"),
    }
}

fn patch_from(v: &Value, cur: &User, tz_default: &str) -> Result<UserPatch, Response> {
    let screen_name = get_str(v, "screen_name").unwrap_or_else(|| cur.screen_name.clone());
    let mail = get_str(v, "mail").unwrap_or_else(|| cur.mail.clone()).trim().to_string();
    if !valid_mail(&mail) {
        return Err(api_err(StatusCode::BAD_REQUEST, "invalid_field", "邮箱格式不正确"));
    }
    let url = get_str(v, "url").unwrap_or_else(|| cur.url.clone());
    let timezone = match get_str(v, "timezone") {
        None => cur.timezone.clone(),
        Some(t) if t.trim().is_empty() => tz_default.to_string(),
        Some(t) => {
            if tz_parse(t.trim()).is_ok() {
                t.trim().to_string()
            } else {
                return Err(api_err(StatusCode::BAD_REQUEST, "invalid_field", "timezone 非法：需要 IANA 名称，如 Asia/Shanghai"));
            }
        }
    };
    let role = get_str(v, "role").unwrap_or_else(|| cur.role.clone());
    if !valid_role(&role) {
        return Err(api_err(StatusCode::BAD_REQUEST, "invalid_field", "role 只能是 admin / editor / author / visitor"));
    }
    let activated = get_bool(v, "activated").unwrap_or(cur.activated != 0);
    let _ = tz_default;
    Ok(UserPatch {
        screen_name,
        mail,
        url,
        timezone,
        role,
        activated,
        password: get_str(v, "password").filter(|s| !s.trim().is_empty()),
    })
}

async fn apply_user_patch(c: &Ctx, id: i64, cur: &User, p: &UserPatch, audit_action: &str) -> Result<User, Response> {
    // 与后台 user_save 完全一致的守卫：不能改自己角色/停用自己；至少保留一名启用管理员。
    if id == c.actor.user.id && (p.role != cur.role || !p.activated) {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "不能修改自己的角色或停用自己"));
    }
    if cur.role == "admin" && p.role != "admin" && count_enabled_admins(&c.st.db).await <= 1 {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "至少保留一名启用的管理员"));
    }
    if cur.role == "admin" && p.role == "admin" && cur.activated != 0 && !p.activated && count_enabled_admins(&c.st.db).await <= 1 {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "至少保留一名启用的管理员"));
    }
    // 邮箱查重（不含自己）。
    if p.mail != cur.mail {
        if let Some(other) = repo::user_by_login(&c.st.db, &p.mail).await.ok().flatten() {
            if other.id != id {
                return Err(api_err(StatusCode::CONFLICT, "conflict", "邮箱已被占用"));
            }
        }
    }
    repo::user_update(&c.st.db, id, &p.screen_name, &p.mail, &p.url, &p.timezone, &p.role)
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("更新失败：{e}")))?;
    let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?")
        .bind(if p.activated { 1i64 } else { 0 })
        .bind(id)
        .execute(&c.st.db.pool)
        .await;
    if let Some(pw) = &p.password {
        if pw.len() < 10 || password_is_weak(pw) {
            return Err(api_err(StatusCode::BAD_REQUEST, "invalid_field", "新密码至少 10 位且不能是弱口令"));
        }
        let hash = hash_password_blocking(&c.st, pw.clone()).await?;
        repo::user_set_password(&c.st.db, id, &hash)
            .await
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("重置密码失败：{e}")))?;
        let _ = repo::session_delete_user(&c.st.db, id, None).await;
        revoke_all_tokens_of(&c.st, id, if id == c.actor.user.id { c.actor.token.id } else { -1 }).await;
    } else if !p.activated && cur.activated != 0 {
        // 停用：踢会话并撤销全部令牌（防禁用后旧令牌继续能用——鉴权已查 activated，但双保险）。
        let _ = repo::session_delete_user(&c.st.db, id, None).await;
        revoke_all_tokens_of(&c.st, id, -1).await;
    }
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        audit_action,
        &cur.name,
        &c.ip,
        &format!("uid={id} role={} activated={}", p.role, p.activated),
    )
    .await;
    repo::user_by_id(&c.st.db, id)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "更新后读取用户失败"))
}

async fn user_update_ext(c: &Ctx, id: i64) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    let Some(cur) = repo::user_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "用户不存在");
    };
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let tz_default = c.st.site_opts().tz_name_str().to_string();
    let patch = match patch_from(&v, &cur, &tz_default) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match apply_user_patch(c, id, &cur, &patch, "api.user.update").await {
        Ok(u) => {
            // 与后台一致：结构化变更才发插件事件（role/email/profile/password）。
            let mut changed: Vec<&str> = Vec::new();
            if cur.role != u.role {
                changed.push("role");
            }
            if cur.mail != u.mail {
                changed.push("email");
            }
            if cur.screen_name != u.screen_name || cur.url != u.url || cur.timezone != u.timezone {
                changed.push("profile");
            }
            if patch.password.is_some() {
                changed.push("password");
            }
            if !changed.is_empty() && c.st.plugins.has_hook("action.user.updated") {
                let ev = json!({"user_id": id, "changed": changed, "actor_id": c.actor.user.id});
                c.st.plugins.run_action("action.user.updated", &c.st.db, &ev.to_string()).await;
            }
            json_response(StatusCode::OK, &json!({"item": user_json(&u)}))
        }
        Err(r) => r,
    }
}

async fn user_password_ext(c: &Ctx, id: i64) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    let Some(cur) = repo::user_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "用户不存在");
    };
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(pw) = get_str(&v, "password") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 password");
    };
    if pw.len() < 10 || password_is_weak(&pw) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "新密码至少 10 位且不能是弱口令");
    }
    let hash = match hash_password_blocking(&c.st, pw).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if let Err(e) = repo::user_set_password(&c.st.db, id, &hash).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("重置密码失败：{e}"));
    }
    let _ = repo::session_delete_user(&c.st.db, id, None).await;
    revoke_all_tokens_of(&c.st, id, if id == c.actor.user.id { c.actor.token.id } else { -1 }).await;
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.user.password", &cur.name, &c.ip, &format!("uid={id}")).await;
    if c.st.plugins.has_hook("action.user.updated") {
        let ev = json!({"user_id": id, "changed": ["password"], "actor_id": c.actor.user.id});
        c.st.plugins.run_action("action.user.updated", &c.st.db, &ev.to_string()).await;
    }
    json_response(StatusCode::OK, &json!({"updated": true, "id": id}))
}

async fn user_delete_ext(c: &Ctx, id: i64) -> Response {
    if let Err(r) = require_admin(c) {
        return r;
    }
    if id == c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "不能删除当前登录的账号");
    }
    let Some(target) = repo::user_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "用户不存在");
    };
    if target.role == "admin" && count_enabled_admins(&c.st.db).await <= 1 {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "至少保留一名启用的管理员");
    }
    if let Err(e) = repo::user_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::session_delete_user(&c.st.db, id, None).await;
    revoke_all_tokens_of(&c.st, id, -1).await;
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.user.delete", &target.name, &c.ip, &format!("uid={id}")).await;
    if c.st.plugins.has_hook("action.user.deleted") {
        let ev = json!({"user_id": id, "name": target.name, "actor_id": c.actor.user.id});
        c.st.plugins.run_action("action.user.deleted", &c.st.db, &ev.to_string()).await;
    }
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}
