//! JSON API v1（`/api/v1/...`）：Bearer 应用令牌认证，令牌权限等同所属账号。
//!
//! - 认证：`Authorization: Bearer pgl_<64 hex>`；库里只存 sha256 哈希，校验通过后按 60 秒节流更新 `last_used_at`；
//! - 限流：每令牌每分钟 300 次（固定窗口内存限频），超限 429；
//! - 权限：admin/editor 可读写全部；author 只能读写自己的内容；visitor（未激活/不可登录后台）与未激活账号一律 403；所有可用角色均可读自己的 `/me`；
//! - 写路径与后台保存共用 `content_write`（过滤器、渲染、摘要、slug 去重、链接冲突校验、缓存/静态页失效一致）；
//! - 错误统一 `{"error":{"code":"…","message":"…"}}`。

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use pagella_core::models::{ApiToken, Comment, Content, ContentField, ContentRevision, Media, Meta, User};
use pagella_core::repo;
use pagella_core::util::{now, sha256_hex};
use pagella_core::version::APP_VERSION;

use crate::content_write::{content_write, restore_revision, ContentDraft, WriteError};
use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, peer_ip_of_parts, AppState};

/// 每令牌每分钟请求上限。
const API_RATE_LIMIT_PER_MIN: usize = 300;

struct Actor {
    user: User,
    token: ApiToken,
}

struct Ctx {
    st: Arc<AppState>,
    actor: Actor,
    ip: String,
    query: HashMap<String, String>,
    body: Bytes,
    headers: HeaderMap,
}

fn api_err(status: StatusCode, code: &str, msg: &str) -> Response {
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

fn not_found() -> Response {
    api_err(StatusCode::NOT_FOUND, "not_found", "接口或资源不存在")
}

fn method_not_allowed() -> Response {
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

/// 令牌明文格式：`pgl_` + 64 位十六进制（共 68 字符）。
fn valid_token_format(t: &str) -> bool {
    t.len() == 68 && t.starts_with("pgl_") && t[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

async fn authenticate(st: &AppState, headers: &HeaderMap) -> Result<Actor, Response> {
    let Some(raw) = bearer_token(headers) else {
        return Err(api_err(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少 Authorization: Bearer <令牌> 请求头",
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
        return Err(api_err(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "令牌已过期，请重新创建",
        ));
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

fn can_write(role: &str) -> bool {
    matches!(role, "admin" | "editor" | "author")
}

fn is_elevated(role: &str) -> bool {
    matches!(role, "admin" | "editor")
}

fn can_view(c: &Ctx, row: &Content) -> bool {
    match c.actor.user.role.as_str() {
        "admin" | "editor" => true,
        "author" => row.author_id == c.actor.user.id,
        _ => false,
    }
}

/// API 统一入口（只处理 /api 与 /api/*）。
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
    if !st.rate_limit(&format!("api:{}", actor.token.id), API_RATE_LIMIT_PER_MIN, 60) {
        return api_err(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "请求过于频繁，请稍后再试（每令牌每分钟 300 次）",
        );
    }
    let body = if matches!(method, Method::POST | Method::PATCH | Method::PUT) {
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
    // segs[0] 必为 "api"
    let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
    let ctx = Ctx { st, actor, ip, query, body, headers };
    route(&method, &rest, &ctx).await
}

async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
    match rest {
        ["v1", "me"] => match method.as_str() {
            "GET" => me(c),
            _ => method_not_allowed(),
        },
        ["v1", "rum", "summary"] => match method.as_str() {
            "GET" => rum_summary(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "posts"] => match method.as_str() {
            "GET" => posts_list(c).await,
            "POST" => posts_create(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "posts", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => post_get(c, id).await,
                "PATCH" | "PUT" => post_update(c, id).await,
                "DELETE" => post_delete(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "posts", id, "revisions"] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => post_revisions_get(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "posts", id, "revisions", rid, "restore"] => {
            let (Ok(id), Ok(rid)) = (id.parse::<i64>(), rid.parse::<i64>()) else { return not_found() };
            if id <= 0 || rid <= 0 {
                return not_found();
            }
            match method.as_str() {
                "POST" => post_revision_restore(c, id, rid).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "posts", id, "revisions", rid] => {
            let (Ok(id), Ok(rid)) = (id.parse::<i64>(), rid.parse::<i64>()) else { return not_found() };
            if id <= 0 || rid <= 0 {
                return not_found();
            }
            match method.as_str() {
                "DELETE" => crate::api_admin::revision_delete_handler(&c.st, &c.actor.user.role, c.actor.user.id, &c.ip, id, rid).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "metas"] => match method.as_str() {
            "GET" => metas_list(c).await,
            "POST" => metas_create(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "metas", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => meta_get_api(c, id).await,
                "PATCH" | "PUT" => meta_update_api(c, id).await,
                "DELETE" => meta_delete_api(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "comments"] => match method.as_str() {
            "GET" => comments_list(c).await,
            "POST" => comments_create(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "comments", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => comment_get(c, id).await,
                "PATCH" | "PUT" => comment_update(c, id).await,
                "DELETE" => comment_delete_api(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "media"] => match method.as_str() {
            "GET" => media_list_api(c).await,
            "POST" => media_upload_api(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "media", id] => {
            let Ok(id) = id.parse::<i64>() else { return not_found() };
            if id <= 0 {
                return not_found();
            }
            match method.as_str() {
                "GET" => media_get_api(c, id).await,
                "PATCH" | "PUT" => media_update_api(c, id).await,
                "DELETE" => media_delete_api(c, id).await,
                _ => method_not_allowed(),
            }
        }
        ["v1", "users"] => match method.as_str() {
            "GET" => users_list(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "options"] => match method.as_str() {
            "GET" => options_get(c).await,
            "PUT" | "PATCH" | "POST" => options_put(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "types"] => match method.as_str() {
            "GET" => types_list(c).await,
            _ => method_not_allowed(),
        },
        ["v1", "ext", pid, rest @ ..] => {
            if pid.is_empty() {
                not_found()
            } else {
                ext_proxy(c, pid, rest, method).await
            }
        }
        _ => {
            if rest.first() == Some(&"v1") {
                not_found()
            } else {
                api_err(StatusCode::NOT_FOUND, "not_found", "接口不存在（当前仅提供 /api/v1）")
            }
        }
    }
}

fn me(c: &Ctx) -> Response {
    let u = &c.actor.user;
    json_response(
        StatusCode::OK,
        &json!({
            "user": {
                "id": u.id, "name": u.name, "screen_name": u.screen_name, "mail": u.mail,
                "role": u.role, "timezone": u.timezone,
            },
            "token": {
                "id": c.actor.token.id, "name": c.actor.token.name, "prefix": c.actor.token.prefix,
                "expires_at": c.actor.token.expires_at,
            },
            "version": APP_VERSION,
        }),
    )
}

/// 自定义字段列表 → JSON 对象（名称→值）。
fn fields_value(fields: &[ContentField]) -> Value {
    let mut m = serde_json::Map::new();
    for f in fields {
        m.insert(f.name.clone(), Value::String(f.value.clone()));
    }
    Value::Object(m)
}

fn content_json(st: &AppState, c: &Content, rels: &[Meta], fields: &[ContentField]) -> Value {
    let site = st.site_opts();
    let url = render_public::permalink(c, &site, render_public::first_category_slug(rels));
    let cats: Vec<&str> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.as_str()).collect();
    let tags: Vec<&str> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.as_str()).collect();
    json!({
        "id": c.id,
        "type": c.r#type,
        "title": c.title,
        "slug": c.slug,
        "status": c.status,
        "url": url,
        "text": c.text,
        "excerpt": c.excerpt,
        "author_id": c.author_id,
        "created_at": c.created_at,
        "modified_at": c.modified_at,
        "allow_comment": c.allow_comment != 0,
        "template": c.template,
        "sort_order": c.sort_order,
        "sticky": c.sticky != 0,
        "url_path": c.url_path,
        "cover_media_id": c.cover_media_id,
        "categories": cats,
        "tags": tags,
        "fields": fields_value(fields),
        "comments_num": c.comments_num,
        "views": c.views,
        "password_protected": !c.password.is_empty(),
    })
}

async fn item_response(st: &Arc<AppState>, id: i64, status: StatusCode) -> Response {
    let Some(row) = repo::content_by_id(&st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    let rels = repo::rels_for_content(&st.db, id).await.unwrap_or_default();
    let fields = repo::fields_for_content(&st.db, id).await.unwrap_or_default();
    json_response(status, &json!({"item": content_json(st, &row, &rels, &fields)}))
}

fn json_body(c: &Ctx) -> Result<Value, Response> {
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

fn get_str(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn get_i64(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64())
}

fn get_bool(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(|x| x.as_bool())
}

/// 解析请求体里的 `fields`（自定义字段）：对象 `{"name":"value"}`；数字/布尔转成字符串，null 跳过。
/// 未提供该键返回 `Ok(None)`；提供 null 视为清空；其它类型报错。
fn parse_fields(v: &Value) -> Result<Option<Vec<(String, String)>>, String> {
    match v.get("fields") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Vec::new())),
        Some(Value::Object(map)) => {
            let mut out: Vec<(String, String)> = Vec::new();
            for (k, val) in map {
                let s = match val {
                    Value::String(s) => s.clone(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                out.push((k.clone(), s));
            }
            Ok(Some(out))
        }
        Some(_) => Err("字段 fields 必须是对象（自定义字段名 → 字符串值）".to_string()),
    }
}

fn fields_from_pairs(pairs: Vec<(String, String)>) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in pairs {
        m.insert(k, Value::String(v));
    }
    Value::Object(m)
}

/// 修订快照 → API JSON（含正文与自定义字段，便于外部自行恢复）。
fn revision_json(r: &ContentRevision) -> Value {
    json!({
        "id": r.id,
        "cid": r.cid,
        "title": r.title,
        "title_raw": r.title_raw,
        "slug": r.slug,
        "status": r.status,
        "text": r.text,
        "excerpt": r.excerpt,
        "template": r.template,
        "url_path": r.url_path,
        "fields": fields_from_pairs(repo::fields_from_json(&r.fields_json)),
        "note": r.note,
        "editor_id": r.editor_id,
        "created_at": r.created_at,
    })
}

/// 字符串数组；也接受逗号/分号分隔的字符串（与后台表单一致）。
fn get_str_list(v: &Value, k: &str) -> Result<Option<Vec<String>>, String> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out: Vec<String> = Vec::new();
            for x in arr {
                let Some(s) = x.as_str() else {
                    return Err(format!("字段 {k} 必须是字符串数组"));
                };
                let t = s.trim();
                if !t.is_empty() && !out.iter().any(|e| e == t) {
                    out.push(t.to_string());
                }
                if out.len() >= 50 {
                    break;
                }
            }
            Ok(Some(out))
        }
        Some(Value::String(s)) => Ok(Some(
            s.split(|ch| ch == ',' || ch == '，' || ch == ';' || ch == '；')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .take(50)
                .collect(),
        )),
        _ => Err(format!("字段 {k} 必须是字符串数组")),
    }
}

fn write_err_to_api(e: WriteError) -> Response {
    match e {
        WriteError::NotFound => api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在"),
        WriteError::Forbidden(m) => api_err(StatusCode::FORBIDDEN, "forbidden", &m),
        WriteError::Invalid(m) => api_err(StatusCode::BAD_REQUEST, "invalid", &m),
        WriteError::Db(m) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &m),
    }
}

fn valid_status(s: &str) -> bool {
    matches!(s, "publish" | "draft" | "hidden" | "waiting" | "scheduled")
}

async fn posts_list(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    let qtype = c
        .query
        .get("type")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty() && crate::site_ext::is_registered_type(s));
    let status = c.query.get("status").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let author_filter = if role == "author" { Some(c.actor.user.id) } else { None };
    let (rows, total) = match repo::api_list_contents(&c.st.db, qtype, status, author_filter, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let ids: Vec<i64> = rows.iter().map(|x| x.id).collect();
    let rels = repo::rels_for_contents(&c.st.db, &ids).await.unwrap_or_default();
    let fields_map = repo::fields_for_contents(&c.st.db, &ids).await.unwrap_or_default();
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            content_json(
                &c.st,
                r,
                rels.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[]),
                fields_map.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[]),
            )
        })
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit, "offset": offset}))
}

async fn posts_create(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let kind_owned = match get_str(&v, "type") {
        Some(t) if crate::site_ext::is_registered_type(&t) => t,
        Some(_) => {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 只能是 post、page 或已注册的自定义类型")
        }
        None => "post".to_string(),
    };
    let kind = kind_owned.as_str();
    let Some(title) = get_str(&v, "title") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 title");
    };
    if title.trim().is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "title 不能为空");
    }
    let status = get_str(&v, "status").unwrap_or_else(|| "draft".to_string());
    if !valid_status(&status) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting / scheduled");
    }
    let categories = match get_str_list(&v, "categories") {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let tags = match get_str_list(&v, "tags") {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let fields = match parse_fields(&v) {
        Ok(x) => x.unwrap_or_default(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let draft = ContentDraft {
        id: 0,
        kind: kind.to_string(),
        title,
        slug: get_str(&v, "slug").unwrap_or_default(),
        text: get_str(&v, "text").unwrap_or_default(),
        status,
        created_at: get_i64(&v, "created_at").filter(|t| *t > 0),
        allow_comment: get_bool(&v, "allow_comment").map(|b| if b { 1 } else { 0 }).unwrap_or(1),
        password: get_str(&v, "password").unwrap_or_default(),
        template: get_str(&v, "template").unwrap_or_default(),
        sort_order: get_i64(&v, "sort_order").unwrap_or(0),
        cover_media_id: get_i64(&v, "cover_media_id"),
        sticky: get_bool(&v, "sticky").unwrap_or(false),
        url_path: get_str(&v, "url_path").unwrap_or_default(),
        categories,
        tags,
        fields,
        author_id: c.actor.user.id,
        modified_at: now(),
        lang: get_str(&v, "lang").unwrap_or_default(),
        translation_key: get_str(&v, "translation_key").unwrap_or_default(),
        aliases: get_str_list(&v, "aliases").ok().flatten().unwrap_or_default(),
    };
    match content_write(&c.st, role, c.actor.user.id, draft).await {
        Ok(ok) => {
            let verb = if kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.create"),
                &ok.slug,
                &c.ip,
                &format!("id={} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::CREATED).await
        }
        Err(e) => write_err_to_api(e),
    }
}

async fn post_get(c: &Ctx, id: i64) -> Response {
    let Some(row) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if !can_view(c, &row) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问该作者的内容");
    }
    let rels = repo::rels_for_content(&c.st.db, id).await.unwrap_or_default();
    let fields = repo::fields_for_content(&c.st.db, id).await.unwrap_or_default();
    json_response(StatusCode::OK, &json!({"item": content_json(&c.st, &row, &rels, &fields)}))
}

async fn post_update(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能编辑自己的文章");
    }
    if let Some(t) = get_str(&v, "type") {
        if t != ex.r#type {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 不能通过 PATCH 修改");
        }
    }
    let status = match get_str(&v, "status") {
        Some(s) => {
            if !valid_status(&s) {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting / scheduled");
            }
            s
        }
        None => ex.status.clone(),
    };
    let ex_rels = repo::rels_for_content(&c.st.db, id).await.unwrap_or_default();
    let categories = match get_str_list(&v, "categories") {
        Ok(Some(x)) => x,
        Ok(None) => ex_rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let tags = match get_str_list(&v, "tags") {
        Ok(Some(x)) => x,
        Ok(None) => ex_rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let fields = match parse_fields(&v) {
        Ok(Some(x)) => x,
        Ok(None) => repo::fields_for_content(&c.st.db, id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect(),
        Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
    };
    let draft = ContentDraft {
        id,
        kind: ex.r#type.clone(),
        title: get_str(&v, "title").unwrap_or_else(|| ex.title_raw.clone()),
        slug: get_str(&v, "slug").unwrap_or_else(|| ex.slug.clone()),
        text: get_str(&v, "text").unwrap_or_else(|| ex.text.clone()),
        status,
        created_at: None,
        allow_comment: get_bool(&v, "allow_comment")
            .map(|b| if b { 1 } else { 0 })
            .unwrap_or(ex.allow_comment),
        password: get_str(&v, "password").unwrap_or_else(|| ex.password.clone()),
        template: get_str(&v, "template").unwrap_or_else(|| ex.template.clone()),
        sort_order: get_i64(&v, "sort_order").unwrap_or(ex.sort_order),
        cover_media_id: match v.get("cover_media_id") {
            None => ex.cover_media_id,
            Some(Value::Null) => None,
            Some(x) => x.as_i64(),
        },
        sticky: get_bool(&v, "sticky").unwrap_or(ex.sticky != 0),
        url_path: get_str(&v, "url_path").unwrap_or_else(|| ex.url_path.clone()),
        categories,
        tags,
        fields,
        author_id: ex.author_id,
        modified_at: now(),
        lang: get_str(&v, "lang").unwrap_or_else(|| ex.lang.clone()),
        translation_key: get_str(&v, "translation_key").unwrap_or_else(|| ex.translation_key.clone()),
        aliases: match v.get("aliases") {
            None => repo::redirects_for_content(&c.st.db, id).await.unwrap_or_default(),
            Some(_) => match get_str_list(&v, "aliases") {
                Ok(x) => x.unwrap_or_default(),
                Err(m) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &m),
            },
        },
    };
    match content_write(&c.st, role, c.actor.user.id, draft).await {
        Ok(ok) => {
            let verb = if ok.kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.update"),
                &ok.slug,
                &c.ip,
                &format!("id={} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::OK).await
        }
        Err(e) => write_err_to_api(e),
    }
}

async fn post_delete(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能删除自己的文章");
    }
    if let Err(e) = repo::content_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::meta_recount_all(&c.st.db).await;
    let _ = c.st.bump_epoch().await;
    if ex.status == "publish" {
        // 已发布内容被删除：轮换静态目录，避免已删页面继续由静态文件直出。
        let _ = crate::static_pages::rotate_to_old(&c.st);
    }
    c.st.plugins
        .run_action(
            "action.post.deleted",
            &c.st.db,
            &json!({"post_id": id, "id": id, "slug": ex.slug, "title": ex.title}).to_string(),
        )
        .await;
    let verb = if ex.r#type == "page" { "page" } else { "post" };
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        &format!("api.{verb}.delete"),
        &ex.slug,
        &c.ip,
        &format!("id={id} title={}", ex.title),
    )
    .await;
    c.st.spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}

/// GET /api/v1/posts/{id}/revisions：修订历史（新的在前，最多 100 条）。
async fn post_revisions_get(c: &Ctx, id: i64) -> Response {
    let Some(row) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if !can_view(c, &row) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问该作者的内容");
    }
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(50).clamp(1, 100);
    let rows = match repo::revisions_for_content(&c.st.db, id, limit).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询修订失败：{e}")),
    };
    let total = repo::revisions_count(&c.st.db, id).await.unwrap_or(rows.len() as i64);
    let items: Vec<Value> = rows.iter().map(revision_json).collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": total, "limit": limit}))
}

/// POST /api/v1/posts/{id}/revisions/{rid}/restore：回滚到指定修订（回滚前的当前版本自动进入修订历史）。
async fn post_revision_restore(c: &Ctx, id: i64, rid: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无写入权限");
    }
    let Some(ex) = repo::content_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if role == "author" && ex.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能编辑自己的文章");
    }
    if repo::revision_by_id(&c.st.db, id, rid).await.ok().flatten().is_none() {
        return api_err(StatusCode::NOT_FOUND, "not_found", "修订版本不存在");
    }
    match restore_revision(&c.st, role, c.actor.user.id, id, rid).await {
        Ok(ok) => {
            let verb = if ok.kind == "page" { "page" } else { "post" };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                &format!("api.{verb}.revision.restore"),
                &ok.slug,
                &c.ip,
                &format!("id={} revision={rid} status={}", ok.id, ok.status),
            )
            .await;
            item_response(&c.st, ok.id, StatusCode::OK).await
        }
        Err(e) => write_err_to_api(e),
    }
}

// ---------------------------------------------------------------------------
// 0.8.1：评论 / 媒体 / 用户 / 选项 / 注册类型 / 分类法（层级 + 自定义）/ 插件扩展 API
// ---------------------------------------------------------------------------

fn comment_json(m: &Comment) -> Value {
    json!({
        "id": m.id,
        "post_id": m.cid,
        "cid": m.cid,
        "parent_id": m.parent_id,
        "author_id": m.author_id,
        "author": m.author,
        "mail": m.mail,
        "url": m.url,
        "text": m.text,
        "status": m.status,
        "created_at": m.created_at,
    })
}

async fn comments_list(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let status = c.query.get("status").map(|s| s.as_str()).filter(|s| !s.is_empty());
    if let Some(st) = status {
        if !["approved", "waiting", "spam"].contains(&st) {
            return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
        }
    }
    let cid = match c.query.get("post_id").map(|s| s.as_str()).filter(|s| !s.is_empty()) {
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n > 0 => Some(n),
            _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "post_id 必须是正整数"),
        },
        None => None,
    };
    let q = c.query.get("q").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let (rows, total) = match repo::comments_admin(&c.st.db, status, cid, q, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows.iter().map(comment_json).collect();
    json_response(
        StatusCode::OK,
        &json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    )
}

async fn comment_get(c: &Ctx, id: i64) -> Response {
    if !is_elevated(c.actor.user.role.as_str()) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    match repo::comment_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": comment_json(&m)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在"),
    }
}

async fn comments_create(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权创建评论");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cid = get_i64(&v, "post_id").or_else(|| get_i64(&v, "cid")).unwrap_or(0);
    if cid <= 0 {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 post_id（正整数内容 ID）");
    }
    let Some(content) = repo::content_by_id(&c.st.db, cid).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    if content.allow_comment == 0 {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "该内容已关闭评论");
    }
    let Some(text) = get_str(&v, "text").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 text");
    };
    if text.chars().count() > 5000 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "text 过长（最多 5000 字）");
    }
    let status_in = get_str(&v, "status").unwrap_or_else(|| "approved".to_string());
    if !["approved", "waiting", "spam"].contains(&status_in.as_str()) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
    }
    if status_in == "spam" && !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "只有管理员或编辑可以把评论标记为 spam");
    }
    let u = &c.actor.user;
    let default_author = if !u.screen_name.trim().is_empty() {
        u.screen_name.clone()
    } else {
        u.name.clone()
    };
    let author = get_str(&v, "author")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_author);
    if author.chars().count() > 60 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "author 过长（最多 60 字）");
    }
    let mail = get_str(&v, "mail")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| u.mail.clone());
    if !mail.is_empty()
        && (mail.chars().count() > 200 || !mail.contains('@') || mail.contains([' ', '\r', '\n']))
    {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "mail 不是合法的邮箱地址");
    }
    let url = get_str(&v, "url")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| u.url.clone());
    if url.chars().count() > 300 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "url 过长（最多 300 字符）");
    }
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with('/')) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "url 需以 http://、https:// 或 / 开头");
    }
    let mut parent_id = get_i64(&v, "parent_id").unwrap_or(0);
    if parent_id < 0 {
        parent_id = 0;
    }
    if parent_id > 0 {
        match repo::comment_by_id(&c.st.db, parent_id).await.ok().flatten() {
            Some(p) if p.cid == cid && p.status == "approved" => {}
            _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "父评论不存在、未通过审核或不属于同一内容"),
        }
    }
    let input = repo::CommentInput {
        cid,
        parent_id,
        author_id: u.id,
        author: author.clone(),
        mail: mail.clone(),
        url: url.clone(),
        ip_prefix: c.ip.clone(),
        agent: "api".to_string(),
        text: text.clone(),
        status: status_in.clone(),
    };
    let new_id = match c.st.submit_comment(input).await {
        Ok(id) => id,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("评论入库失败：{e}")),
    };
    let rels = repo::rels_for_content(&c.st.db, cid).await.unwrap_or_default();
    let site = c.st.site_opts();
    let back = render_public::permalink(&content, &site, render_public::first_category_slug(&rels));
    let p_mail = if parent_id > 0 {
        repo::comment_by_id(&c.st.db, parent_id).await.ok().flatten().map(|p| p.mail)
    } else {
        None
    };
    crate::notify::comment_submitted(
        &c.st, &content.title, &back, &author, &mail, &text, &status_in, parent_id, p_mail,
    )
    .await;
    if c.st.plugins.has_hook("action.comment.created") || c.st.plugins.has_hook("action.comment.approved") {
        let payload = json!({
            "id": new_id, "post_id": cid, "cid": cid, "parent": parent_id,
            "author": author, "mail": mail, "url": url, "text": text, "status": status_in,
            "created_at": now(), "post_title": content.title, "post_url": back, "via": "api",
        })
        .to_string();
        if c.st.plugins.has_hook("action.comment.created") {
            c.st.plugins.run_action("action.comment.created", &c.st.db, &payload).await;
        }
        if status_in == "approved" && c.st.plugins.has_hook("action.comment.approved") {
            c.st.plugins.run_action("action.comment.approved", &c.st.db, &payload).await;
        }
    }
    crate::public::invalidate_after_comment_change(&c.st, cid).await;
    let _ = repo::audit(
        &c.st.db,
        u.id,
        "api.comment.create",
        &format!("comment#{new_id}"),
        &c.ip,
        &format!("post={cid} status={status_in}"),
    )
    .await;
    match repo::comment_by_id(&c.st.db, new_id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::CREATED, &json!({"item": comment_json(&m)})),
        None => json_response(StatusCode::CREATED, &json!({"item": {"id": new_id}})),
    }
}

async fn comment_update(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !is_elevated(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let Some(old) = repo::comment_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在");
    };
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let new_status = match get_str(&v, "status") {
        Some(s) => {
            if !["approved", "waiting", "spam"].contains(&s.as_str()) {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 approved / waiting / spam");
            }
            s
        }
        None => old.status.clone(),
    };
    let new_text = match get_str(&v, "text") {
        Some(s) => {
            let t = s.trim().to_string();
            if t.is_empty() || t.chars().count() > 5000 {
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "text 需为 1–5000 个字符");
            }
            t
        }
        None => old.text.clone(),
    };
    if get_str(&v, "status").is_none() && get_str(&v, "text").is_none() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少可更新字段（status / text）");
    }
    if new_text != old.text {
        if let Err(e) = repo::comment_set_text(&c.st.db, id, &new_text).await {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
        }
    }
    let status_changed = new_status != old.status;
    if status_changed {
        if let Err(e) = repo::comment_set_status(&c.st.db, id, &new_status).await {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
        }
        let _ = repo::recompute_comments_num(&c.st.db, old.cid).await;
    }
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.comment.update",
        &format!("comment#{id}"),
        &c.ip,
        &format!("status={} text_changed={}", new_status, new_text != old.text),
    )
    .await;
    if status_changed {
        if c.st.plugins.has_hook("action.comment.status_changed") {
            let ev = json!({"comment_id": id, "post_id": old.cid, "from": old.status, "to": new_status});
            c.st.plugins.run_action("action.comment.status_changed", &c.st.db, &ev.to_string()).await;
        }
        if new_status == "approved" && c.st.plugins.has_hook("action.comment.approved") {
            let ev = json!({
                "id": id, "post_id": old.cid, "author": old.author, "mail": old.mail,
                "text": new_text, "created_at": old.created_at, "via": "api",
            });
            c.st.plugins.run_action("action.comment.approved", &c.st.db, &ev.to_string()).await;
        }
    }
    crate::public::invalidate_after_comment_change(&c.st, old.cid).await;
    match repo::comment_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": comment_json(&m)})),
        None => json_response(StatusCode::OK, &json!({"item": {"id": id}})),
    }
}

async fn comment_delete_api(c: &Ctx, id: i64) -> Response {
    if !is_elevated(c.actor.user.role.as_str()) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "评论管理需要管理员或编辑权限");
    }
    let Some(m) = repo::comment_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "评论不存在");
    };
    if let Err(e) = repo::comment_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::recompute_comments_num(&c.st.db, m.cid).await;
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.comment.delete",
        &format!("comment#{id}"),
        &c.ip,
        &format!("post={}", m.cid),
    )
    .await;
    if c.st.plugins.has_hook("action.comment.deleted") {
        let ev = json!({"comment_id": id, "post_id": m.cid, "parent_id": m.parent_id});
        c.st.plugins.run_action("action.comment.deleted", &c.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&c.st, m.cid).await;
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}

fn media_json(m: &Media) -> Value {
    json!({
        "id": m.id,
        "path": m.path,
        "url": format!("/media/{}", m.path),
        "mime": m.mime,
        "width": m.width,
        "height": m.height,
        "bytes": m.bytes,
        "author_id": m.author_id,
        "created_at": m.created_at,
        "title": m.title,
        "alt": m.alt,
        "caption": m.caption,
        "variants": serde_json::from_str::<Value>(&m.variants).unwrap_or(Value::Array(Vec::new())),
    })
}

async fn media_list_api(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权访问媒体库");
    }
    let limit = c.query.get("limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(20).clamp(1, 100);
    let offset = c.query.get("offset").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0);
    let (rows, total) = match repo::media_list(&c.st.db, limit, offset).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let (items, total) = if role == "author" {
        let mine: Vec<Value> = rows.iter().filter(|m| m.author_id == c.actor.user.id).map(media_json).collect();
        let n = mine.len() as i64;
        (mine, n)
    } else {
        (rows.iter().map(media_json).collect::<Vec<Value>>(), total)
    };
    json_response(
        StatusCode::OK,
        &json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    )
}

async fn media_get_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权访问媒体库");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能访问自己上传的媒体");
    }
    json_response(StatusCode::OK, &json!({"item": media_json(&m)}))
}

async fn media_upload_api(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无媒体上传权限");
    }
    if !c.st.rate_limit(&format!("upload:{}", c.actor.user.id), 60, 3600) {
        return api_err(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "上传过于频繁（每小时最多 60 次）");
    }
    let ct = c
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let data: Vec<u8> = if ct.starts_with("multipart/form-data") {
        let parts = match crate::admin::parse_multipart(&c.headers, &c.body) {
            Ok(p) => p,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_multipart", &e),
        };
        match parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) {
            Some(f) => f.data,
            None => return api_err(StatusCode::BAD_REQUEST, "missing_field", "multipart 缺少 file 文件字段"),
        }
    } else {
        let v = match json_body(c) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let Some(b64) = get_str(&v, "data") else {
            return api_err(
                StatusCode::BAD_REQUEST,
                "missing_field",
                "需要 multipart 文件（字段 file）或 JSON 字段 data（base64 编码的图片）",
            );
        };
        use base64::Engine as _;
        match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
            Ok(d) => d,
            Err(_) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "data 不是合法的 base64"),
        }
    };
    match crate::media::store_upload(&c.st, data, c.actor.user.id).await {
        Ok(id) => {
            let m = repo::media_by_id(&c.st.db, id).await.ok().flatten();
            let (path, mime, w, h) = match &m {
                Some(m) => (m.path.clone(), m.mime.clone(), m.width, m.height),
                None => (String::new(), String::new(), 0, 0),
            };
            let _ = repo::audit(
                &c.st.db,
                c.actor.user.id,
                "api.media.upload",
                &path,
                &c.ip,
                &format!("id={id} {w}x{h} {mime}"),
            )
            .await;
            if c.st.plugins.has_hook("action.media.uploaded") {
                let ev = json!({"media_id": id, "id": id, "path": path, "mime": mime, "width": w, "height": h});
                c.st.plugins.run_action("action.media.uploaded", &c.st.db, &ev.to_string()).await;
            }
            match &m {
                Some(m) => json_response(
                    StatusCode::CREATED,
                    &json!({"item": media_json(m), "id": id, "url": format!("/media/{}", m.path)}),
                ),
                None => json_response(StatusCode::CREATED, &json!({"id": id})),
            }
        }
        Err(e) => api_err(StatusCode::BAD_REQUEST, "invalid_file", &format!("{e:#}")),
    }
}

fn take_meta_str(v: &Value, key: &str, max: usize) -> Result<Option<String>, String> {
    match v.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(String::new())),
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            if t.chars().count() > max {
                return Err(format!("{key} 过长（最多 {max} 字）"));
            }
            Ok(Some(t))
        }
        Some(_) => Err(format!("{key} 必须是字符串")),
    }
}

async fn media_update_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权修改媒体");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能修改自己上传的媒体");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let title = match take_meta_str(&v, "title", 200) {
        Ok(Some(x)) => x,
        Ok(None) => m.title.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    let alt = match take_meta_str(&v, "alt", 300) {
        Ok(Some(x)) => x,
        Ok(None) => m.alt.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    let caption = match take_meta_str(&v, "caption", 500) {
        Ok(Some(x)) => x,
        Ok(None) => m.caption.clone(),
        Err(msg) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &msg),
    };
    if v.get("title").is_none() && v.get("alt").is_none() && v.get("caption").is_none() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少可更新字段（title / alt / caption）");
    }
    if let Err(e) = repo::media_update_meta(&c.st.db, id, &title, &alt, &caption).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.media.update", &m.path, &c.ip, &format!("id={id}")).await;
    match repo::media_by_id(&c.st.db, id).await.ok().flatten() {
        Some(x) => json_response(StatusCode::OK, &json!({"item": media_json(&x)})),
        None => json_response(StatusCode::OK, &json!({"item": {"id": id}})),
    }
}

async fn media_delete_api(c: &Ctx, id: i64) -> Response {
    let role = c.actor.user.role.as_str();
    if !can_write(role) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权删除媒体");
    }
    let Some(m) = repo::media_by_id(&c.st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "媒体不存在");
    };
    if role == "author" && m.author_id != c.actor.user.id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能删除自己上传的媒体");
    }
    crate::media::remove_files(&c.st, &m.path, &m.variants);
    if let Err(e) = repo::media_delete(&c.st.db, id).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("删除失败：{e}"));
    }
    let _ = repo::audit(&c.st.db, c.actor.user.id, "api.media.delete", &m.path, &c.ip, &format!("id={id}")).await;
    if c.st.plugins.has_hook("action.media.deleted") {
        let ev = json!({"media_id": id, "path": m.path});
        c.st.plugins.run_action("action.media.deleted", &c.st.db, &ev.to_string()).await;
    }
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id}))
}

async fn users_list(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可列出用户");
    }
    let rows = match repo::user_list(&c.st.db).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|u| {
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
        })
        .collect();
    let total = items.len();
    json_response(StatusCode::OK, &json!({"items": items, "total": total}))
}

fn is_secret_option(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.contains("secret")
        || l.contains("password")
        || l.contains("passwd")
        || l.contains("token")
        || l.contains("cookie")
        || l.contains("private")
        || l.ends_with("_key")
        || l.ends_with("apikey")
        || l == "key"
}

async fn options_get(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可读取站点选项");
    }
    let all = match repo::opt_all(&c.st.db).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let mut keys: Vec<&String> = all.keys().collect();
    keys.sort();
    let mut obj = serde_json::Map::new();
    for k in keys {
        if is_secret_option(k) {
            continue;
        }
        obj.insert(k.clone(), Value::String(all[k].clone()));
    }
    json_response(StatusCode::OK, &json!({"items": Value::Object(obj)}))
}

async fn options_put(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可修改站点选项");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(map) = v.as_object() else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_json", "请求体必须是 JSON 对象");
    };
    const ALLOWED: &[&str] = &[
        "site_name",
        "site_url",
        "site_description",
        "site_keywords",
        "site_timezone",
        "locale",
        "permalink_pattern",
        "posts_per_page",
        "comments_per_page",
        "comment_need_review",
        "comment_interval_sec",
        "comment_link_limit",
        "search_min_len",
        "rss_items",
        "sitemap_enabled",
        "maintenance_mode",
    ];
    if map.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "未提供要修改的选项");
    }
    let old = c.st.site_opts();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for (k, raw) in map {
        if !ALLOWED.contains(&k.as_str()) {
            return api_err(
                StatusCode::BAD_REQUEST,
                "invalid_field",
                &format!("不支持通过 API 修改的选项：{k}"),
            );
        }
        let val: String = match raw {
            Value::String(s) => s.trim().to_string(),
            Value::Bool(b) => {
                if *b {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            Value::Number(n) => n.to_string(),
            _ => {
                return api_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_field",
                    &format!("选项 {k} 的值必须是字符串、数字或布尔"),
                )
            }
        };
        let norm: String = match k.as_str() {
            "site_name" => {
                if val.is_empty() {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", "site_name 不能为空");
                }
                val
            }
            "site_url" => {
                let u = val.trim_end_matches('/').to_string();
                if !u.is_empty() && !(u.starts_with("http://") || u.starts_with("https://")) {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", "site_url 需以 http:// 或 https:// 开头");
                }
                u
            }
            "site_timezone" => {
                if pagella_core::util::tz_parse(&val).is_err() {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_field",
                        "site_timezone 非法：需要 IANA 名称，如 Asia/Shanghai",
                    );
                }
                val
            }
            "permalink_pattern" => {
                if val.is_empty() {
                    "/{slug}/".to_string()
                } else {
                    match pagella_core::permalink::validate_permalink_pattern(&val) {
                        Ok(x) => x,
                        Err(e) => {
                            return api_err(
                                StatusCode::BAD_REQUEST,
                                "invalid_field",
                                &format!("permalink_pattern 不合法：{e}"),
                            )
                        }
                    }
                }
            }
            "locale" => {
                if val.is_empty() {
                    "zh-CN".to_string()
                } else {
                    if val.chars().count() > 20 {
                        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "locale 过长（最多 20 字符）");
                    }
                    val
                }
            }
            "posts_per_page" | "comments_per_page" | "comment_interval_sec" | "comment_link_limit"
            | "search_min_len" | "rss_items" => {
                let (min, max) = match k.as_str() {
                    "posts_per_page" => (1i64, 100i64),
                    "comments_per_page" => (1, 200),
                    "comment_interval_sec" => (0, 3600),
                    "comment_link_limit" => (0, 100),
                    "search_min_len" => (1, 10),
                    _ => (1, 100),
                };
                let n: i64 = match val.parse() {
                    Ok(n) => n,
                    Err(_) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 必须是整数")),
                };
                if n < min || n > max {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 需在 {min}–{max} 之间"));
                }
                n.to_string()
            }
            "comment_need_review" | "sitemap_enabled" | "maintenance_mode" => match val.as_str() {
                "1" | "true" | "yes" | "on" => "1".to_string(),
                "0" | "false" | "no" | "off" | "" => "0".to_string(),
                _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 需为 0/1 或布尔值")),
            },
            _ => val,
        };
        keys.push(k.clone());
        pairs.push((k.clone(), norm));
    }
    if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let _ = c.st.bump_epoch().await;
    let new = c.st.refresh_site().await.unwrap_or_else(|_| (*old).clone());
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.options.update",
        "options",
        &c.ip,
        &keys.join(","),
    )
    .await;
    let was_maint = old.bool("maintenance_mode", false);
    let is_maint = new.bool("maintenance_mode", false);
    if is_maint && !was_maint {
        if let Err(e) = crate::static_pages::rotate_to_off(&c.st) {
            tracing::warn!("维护模式切换静态目录失败: {e:#}");
        }
    } else if !is_maint {
        if was_maint {
            crate::static_pages::remove_off(&c.st);
        }
        let _ = crate::static_pages::rotate_to_old(&c.st);
        c.st.spawn_static_rebuild();
    }
    json_response(StatusCode::OK, &json!({"updated": keys}))
}

async fn types_list(_c: &Ctx) -> Response {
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

fn meta_json(m: &Meta) -> Value {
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

fn valid_tax_type(t: &str) -> bool {
    t == "category" || t == "tag" || crate::site_ext::tax_def(t).is_some()
}

async fn metas_list(c: &Ctx) -> Response {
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

async fn metas_create(c: &Ctx) -> Response {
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

async fn meta_get_api(c: &Ctx, id: i64) -> Response {
    match repo::meta_by_id(&c.st.db, id).await.ok().flatten() {
        Some(m) => json_response(StatusCode::OK, &json!({"item": meta_json(&m)})),
        None => api_err(StatusCode::NOT_FOUND, "not_found", "分类/标签不存在"),
    }
}

async fn meta_update_api(c: &Ctx, id: i64) -> Response {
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

async fn meta_delete_api(c: &Ctx, id: i64) -> Response {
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

async fn ext_proxy(c: &Ctx, pid: &str, rest: &[&str], method: &Method) -> Response {
    let path = rest.join("/");
    let mut q = serde_json::Map::new();
    for (k, v) in &c.query {
        q.insert(k.clone(), Value::String(v.clone()));
    }
    let body: Value = if c.body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&c.body) {
            Ok(v) => v,
            Err(_) => Value::String(String::from_utf8_lossy(&c.body).to_string()),
        }
    };
    let input = json!({
        "method": method.as_str(),
        "path": path,
        "query": q,
        "body": body,
        "user": {"id": c.actor.user.id, "name": c.actor.user.name, "role": c.actor.user.role},
    })
    .to_string();
    let Some(out) = c.st.plugins.api_route(pid, &c.st.db, &input).await else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "插件不存在、未启用或未开放 API");
    };
    let parsed: Value = match serde_json::from_str(&out) {
        Ok(v) => v,
        Err(_) => return api_err(StatusCode::BAD_GATEWAY, "bad_gateway", "插件返回的响应不是合法 JSON"),
    };
    if let Some(obj) = parsed.as_object() {
        if obj.contains_key("status") && obj.contains_key("body") {
            let code = obj.get("status").and_then(|x| x.as_u64()).unwrap_or(200) as u16;
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
            let b = obj.get("body").cloned().unwrap_or(Value::Null);
            return json_response(status, &b);
        }
    }
    json_response(StatusCode::OK, &parsed)
}

/// `GET /api/v1/rum/summary?days=7`：真实用户性能样本的分位聚合（仅管理员）。
/// 返回各指标（ttfb / fcp / dcl / load）的 count、p50、p75、p95，以及样本数前 10 的路径。
async fn rum_summary(c: &Ctx) -> Response {
    use sqlx::Row as _;
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "需要管理员权限");
    }
    let days: i64 = c
        .query
        .get("days")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(7)
        .clamp(1, 90);
    let since = pagella_core::util::now() - days * 86_400;
    let rows = match sqlx::query(
        "SELECT created_at, path, nav_type, ttfb, fcp, dcl, load_ms FROM rum_samples WHERE created_at >= ? ORDER BY id DESC LIMIT 200000",
    )
    .bind(since)
    .fetch_all(&c.st.db.pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &format!("查询样本失败：{e}"))
        }
    };
    fn pct(sorted: &[i64], p: f64) -> Option<i64> {
        if sorted.is_empty() {
            return None;
        }
        let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
        Some(sorted[idx.min(sorted.len() - 1)])
    }
    fn metric(v: &mut Vec<i64>) -> serde_json::Value {
        v.sort_unstable();
        json!({
            "count": v.len(),
            "p50": pct(v, 0.50),
            "p75": pct(v, 0.75),
            "p95": pct(v, 0.95),
        })
    }
    let (mut ttfb, mut fcp, mut dcl, mut load): (Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut per_path: std::collections::HashMap<String, (usize, Vec<i64>)> = std::collections::HashMap::new();
    for r in &rows {
        let t: Option<i64> = r.try_get("ttfb").ok().flatten();
        let f: Option<i64> = r.try_get("fcp").ok().flatten();
        let d: Option<i64> = r.try_get("dcl").ok().flatten();
        let l: Option<i64> = r.try_get("load_ms").ok().flatten();
        if let Some(x) = t {
            ttfb.push(x);
        }
        if let Some(x) = f {
            fcp.push(x);
        }
        if let Some(x) = d {
            dcl.push(x);
        }
        if let Some(x) = l {
            load.push(x);
        }
        if let (Some(x), Ok(p)) = (t, r.try_get::<String, _>("path")) {
            let e = per_path.entry(p).or_insert((0usize, Vec::new()));
            e.0 += 1;
            if e.1.len() < 500 {
                e.1.push(x);
            }
        }
    }
    let mut top: Vec<serde_json::Value> = per_path
        .into_iter()
        .map(|(path, (n, mut v))| {
            v.sort_unstable();
            json!({"path": path, "samples": n, "ttfb_p75": pct(&v, 0.75)})
        })
        .collect();
    top.sort_by(|a, b| {
        b.get("samples").and_then(|x| x.as_u64()).unwrap_or(0)
            .cmp(&a.get("samples").and_then(|x| x.as_u64()).unwrap_or(0))
    });
    top.truncate(10);
    json_response(
        StatusCode::OK,
        &json!({
            "days": days,
            "samples": rows.len(),
            "metrics": {
                "ttfb": metric(&mut ttfb),
                "fcp": metric(&mut fcp),
                "dcl": metric(&mut dcl),
                "load": metric(&mut load),
            },
            "top_paths": top,
        }),
    )
}
