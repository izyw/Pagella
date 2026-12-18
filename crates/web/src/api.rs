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

use pagella_core::models::{ApiToken, Content, ContentField, ContentRevision, Meta, User};
use pagella_core::repo;
use pagella_core::util::{now, sha256_hex};
use pagella_core::version::APP_VERSION;

use crate::content_write::{content_write, restore_revision, ContentDraft, WriteError};
use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, AppState};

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
    let ip = client_ip_prefix(&st, &headers);
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    // segs[0] 必为 "api"
    let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
    let ctx = Ctx { st, actor, ip, query, body };
    route(&method, &rest, &ctx).await
}

async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
    match rest {
        ["v1", "me"] => match method.as_str() {
            "GET" => me(c),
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
        ["v1", "metas"] => match method.as_str() {
            "GET" => metas_list(c).await,
            "POST" => metas_create(c).await,
            _ => method_not_allowed(),
        },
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
    matches!(s, "publish" | "draft" | "hidden" | "waiting")
}

async fn posts_list(c: &Ctx) -> Response {
    let role = c.actor.user.role.as_str();
    let qtype = c.query.get("type").map(|s| s.as_str()).filter(|s| *s == "post" || *s == "page");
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
    let kind = match get_str(&v, "type").as_deref() {
        Some("page") => "page",
        Some("post") | None => "post",
        Some(_) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 只能是 post 或 page"),
    };
    let Some(title) = get_str(&v, "title") else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 title");
    };
    if title.trim().is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "title 不能为空");
    }
    let status = get_str(&v, "status").unwrap_or_else(|| "draft".to_string());
    if !valid_status(&status) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting");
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
        url_path: get_str(&v, "url_path").unwrap_or_default(),
        categories,
        tags,
        fields,
        author_id: c.actor.user.id,
        modified_at: now(),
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
                return api_err(StatusCode::BAD_REQUEST, "invalid_field", "status 只能是 publish / draft / hidden / waiting");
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
        url_path: get_str(&v, "url_path").unwrap_or_else(|| ex.url_path.clone()),
        categories,
        tags,
        fields,
        author_id: ex.author_id,
        modified_at: now(),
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

async fn metas_list(c: &Ctx) -> Response {
    let filter = c.query.get("type").map(|s| s.as_str()).filter(|s| *s == "category" || *s == "tag");
    let mut items: Vec<Value> = Vec::new();
    for t in ["category", "tag"] {
        if let Some(f) = filter {
            if f != t {
                continue;
            }
        }
        for m in repo::meta_list(&c.st.db, t).await.unwrap_or_default() {
            items.push(json!({"id": m.id, "type": m.r#type, "name": m.name, "slug": m.slug, "count": m.count}));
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
    if mtype != "category" && mtype != "tag" {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "type 只能是 category 或 tag");
    }
    let Some(name) = get_str(&v, "name").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 name");
    };
    if name.chars().count() > 64 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "name 过长（最多 64 字）");
    }
    match repo::meta_find_or_create_ex(&c.st.db, &mtype, &name).await {
        Ok((id, created)) => {
            let _ = repo::meta_recount(&c.st.db, id).await;
            let m = repo::meta_by_id(&c.st.db, id).await.ok().flatten();
            if created && c.st.plugins.has_hook("action.meta.created") {
                let ev = json!({
                    "type": mtype, "id": id,
                    "name": m.as_ref().map(|x| x.name.clone()).unwrap_or_else(|| name.clone()),
                    "slug": m.as_ref().map(|x| x.slug.clone()).unwrap_or_default(),
                    "parent_id": 0,
                });
                c.st.plugins.run_action("action.meta.created", &c.st.db, &ev.to_string()).await;
            }
            let item = match &m {
                Some(x) => json!({"id": x.id, "type": x.r#type, "name": x.name, "slug": x.slug, "count": x.count}),
                None => json!({"id": id}),
            };
            json_response(StatusCode::CREATED, &json!({"item": item}))
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("创建失败：{e}")),
    }
}
