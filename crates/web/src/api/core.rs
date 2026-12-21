use super::*;

/// 每令牌每分钟请求上限。
pub(crate) const API_RATE_LIMIT_PER_MIN: usize = 300;

pub(crate) struct Actor {
    pub(crate) user: User,
    token: ApiToken,
}

pub(crate) struct Ctx {
    pub(crate) st: Arc<AppState>,
    pub(crate) actor: Actor,
    pub(crate) ip: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) body: Bytes,
    pub(crate) headers: HeaderMap,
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

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<String> {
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
pub(crate) fn valid_token_format(t: &str) -> bool {
    t.len() == 68 && t.starts_with("pgl_") && t[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) async fn authenticate(st: &AppState, headers: &HeaderMap) -> Result<Actor, Response> {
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

pub(crate) fn can_write(role: &str) -> bool {
    matches!(role, "admin" | "editor" | "author")
}

pub(crate) fn is_elevated(role: &str) -> bool {
    matches!(role, "admin" | "editor")
}

pub(crate) fn can_view(c: &Ctx, row: &Content) -> bool {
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

pub(crate) async fn route(method: &Method, rest: &[&str], c: &Ctx) -> Response {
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

pub(crate) fn me(c: &Ctx) -> Response {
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
pub(crate) fn fields_value(fields: &[ContentField]) -> Value {
    let mut m = serde_json::Map::new();
    for f in fields {
        m.insert(f.name.clone(), Value::String(f.value.clone()));
    }
    Value::Object(m)
}

pub(crate) fn content_json(st: &AppState, c: &Content, rels: &[Meta], fields: &[ContentField]) -> Value {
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

pub(crate) async fn item_response(st: &Arc<AppState>, id: i64, status: StatusCode) -> Response {
    let Some(row) = repo::content_by_id(&st.db, id).await.ok().flatten() else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在");
    };
    let rels = repo::rels_for_content(&st.db, id).await.unwrap_or_default();
    let fields = repo::fields_for_content(&st.db, id).await.unwrap_or_default();
    json_response(status, &json!({"item": content_json(st, &row, &rels, &fields)}))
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

/// 解析请求体里的 `fields`（自定义字段）：对象 `{"name":"value"}`；数字/布尔转成字符串，null 跳过。
/// 未提供该键返回 `Ok(None)`；提供 null 视为清空；其它类型报错。
pub(crate) fn parse_fields(v: &Value) -> Result<Option<Vec<(String, String)>>, String> {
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

pub(crate) fn fields_from_pairs(pairs: Vec<(String, String)>) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in pairs {
        m.insert(k, Value::String(v));
    }
    Value::Object(m)
}

/// 修订快照 → API JSON（含正文与自定义字段，便于外部自行恢复）。
pub(crate) fn revision_json(r: &ContentRevision) -> Value {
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
pub(crate) fn get_str_list(v: &Value, k: &str) -> Result<Option<Vec<String>>, String> {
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
            s.split([',', '，', ';', '；'])
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .take(50)
                .collect(),
        )),
        _ => Err(format!("字段 {k} 必须是字符串数组")),
    }
}

pub(crate) fn write_err_to_api(e: WriteError) -> Response {
    match e {
        WriteError::NotFound => api_err(StatusCode::NOT_FOUND, "not_found", "内容不存在"),
        WriteError::Forbidden(m) => api_err(StatusCode::FORBIDDEN, "forbidden", &m),
        WriteError::Invalid(m) => api_err(StatusCode::BAD_REQUEST, "invalid", &m),
        WriteError::Db(m) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &m),
    }
}

pub(crate) fn valid_status(s: &str) -> bool {
    matches!(s, "publish" | "draft" | "hidden" | "waiting" | "scheduled")
}
