//! HTTP 小工具：Cookie / CSRF / 表单解析 / 响应构造 / 安全头。

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use crate::cache::CachedResponse;
use pagella_core::util::{constant_time_eq, hmac_sha256_hex, sign_cookie, verify_cookie};

pub const SID_COOKIE: &str = "__Host-sid";
pub const CSRF_COOKIE: &str = "__Host-csrf";
pub const TWOFA_COOKIE: &str = "__Host-2fa";
/// 邮箱验证码待验证凭据 cookie（与 TOTP 的 `__Host-2fa` 分离，互不通用）。
pub const EMAIL_CODE_COOKIE: &str = "__Host-email-code";

/// 解析 Cookie 请求头。
pub fn cookie_map(headers: &HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for hv in headers.get_all(header::COOKIE).iter() {
        let Ok(s) = hv.to_str() else { continue };
        for part in s.split(';') {
            let part = part.trim();
            if let Some((k, v)) = part.split_once('=') {
                out.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    out
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    cookie_map(headers).remove(name).filter(|v| !v.is_empty())
}

/// 构造 Set-Cookie（统一 `__Host-` 口径：Secure + Path=/ + HttpOnly + SameSite=Lax，无 Domain）。
pub fn set_cookie(name: &str, value: &str, max_age: Option<i64>, http_only: bool) -> String {
    let mut s = format!("{name}={value}; Path=/; Secure; SameSite=Lax");
    if http_only {
        s.push_str("; HttpOnly");
    }
    if let Some(age) = max_age {
        s.push_str(&format!("; Max-Age={age}"));
    }
    s
}

pub fn clear_cookie(name: &str) -> String {
    let mut s = format!("{name}=; Path=/; Secure; SameSite=Lax; Max-Age=0");
    if name.starts_with("__Host-") {
        s.push_str("; HttpOnly");
    }
    s
}

/// percent 解码（`+` 视作空格由调用方处理）。
pub fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 表单/查询串组件解码：`+` → 空格，`%XX` → 字节，非法转义原样保留，非法 UTF-8 用替换符。
/// 0.8.1：单遍扫描，不再先 `replace('+', " ")` 再 percent_decode（每次省两次分配）。
pub fn percent_decode_plus(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.iter().any(|&b| b == b'%' || b == b'+') {
        return s.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h << 4) | l);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    match String::from_utf8(out) {
        Ok(v) => v,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

/// 解析 `a=1&b=2` 形式的 query 或 urlencoded 表单。
pub fn parse_pairs(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in s.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = percent_decode_plus(k);
        let val = percent_decode_plus(v);
        if !key.is_empty() {
            out.insert(key, val);
        }
    }
    out
}

/// 同 `parse_pairs`，但保留重复键的全部值（批量操作的多选复选框 `name="ids"` 等）。
pub fn parse_pairs_multi(s: &str) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for pair in s.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = percent_decode_plus(k);
        let val = percent_decode_plus(v);
        if !key.is_empty() {
            out.entry(key).or_default().push(val);
        }
    }
    out
}

/// 搜索查询串专用解析：只取 `q` 与 `page`，不建 HashMap、不分配 page 字符串（搜索热路径每请求一次）。
pub fn parse_search_query(s: &str) -> (String, u32) {
    let mut q = String::new();
    let mut page: u32 = 1;
    for pair in s.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if k == "q" {
            q = percent_decode_plus(v);
        } else if k == "page" {
            // page 通常是纯数字：无需解码时直接解析，省一次 String 分配（搜索热路径每请求一次）。
            let n = if v.as_bytes().iter().any(|&b| b == b'%' || b == b'+') {
                percent_decode_plus(v).parse::<u32>().ok().unwrap_or(1)
            } else {
                v.parse::<u32>().ok().unwrap_or(1)
            };
            page = n.max(1);
        }
    }
    (q, page)
}

/// 把查询串编码成 `k=v&...`（值做严格 percent 编码）。
pub fn encode_query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                percent_encoding::utf8_percent_encode(k, percent_encoding::NON_ALPHANUMERIC),
                percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

pub fn path_encode_seg(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// CSRF 同步令牌：`{ts_hex}.{hmac(secret, "csrf:{cookie}:{ts_hex}")}`，绑定 `__Host-csrf` 随机值。
pub fn make_csrf(secret: &str, cookie_val: &str, now_ts: i64) -> String {
    let ts = format!("{now_ts:x}");
    let mac = hmac_sha256_hex(
        secret.as_bytes(),
        format!("csrf:{cookie_val}:{ts}").as_bytes(),
    );
    format!("{ts}.{mac}")
}

/// 校验 CSRF 令牌（有效期 4 小时，允许 120 秒时钟偏差）。
pub fn verify_csrf(secret: &str, cookie_val: Option<&str>, token: &str, now_ts: i64) -> bool {
    let Some(cookie_val) = cookie_val.filter(|v| !v.is_empty()) else {
        return false;
    };
    let Some((ts_hex, mac)) = token.split_once('.') else {
        return false;
    };
    let Ok(ts) = i64::from_str_radix(ts_hex, 16) else {
        return false;
    };
    if now_ts - ts > 4 * 3600 || ts - now_ts > 120 {
        return false;
    }
    let expect = hmac_sha256_hex(
        secret.as_bytes(),
        format!("csrf:{cookie_val}:{ts_hex}").as_bytes(),
    );
    constant_time_eq(mac.as_bytes(), expect.as_bytes())
}

/// 公开页（文章评论表单）的无状态 CSRF 令牌：仅绑时间戳，不绑 Cookie，
/// 以便页面可被 moka / Tier 0 静态页全站共享。令牌本身公开且不绑定任何会话（防的是跨站自动提交的表单，
/// 不是身份），因此有效期放宽到 365 天：静态页长期没有重建时评论表单也不会因令牌过期而失效。
pub const PUBLIC_CSRF_TTL_SECS: i64 = 365 * 86400;

pub fn make_csrf_stateless(secret: &str, now_ts: i64) -> String {
    let ts = format!("{now_ts:x}");
    let mac = hmac_sha256_hex(secret.as_bytes(), format!("csrf:pub:{ts}").as_bytes());
    format!("{ts}.{mac}")
}

/// 静态页用无状态令牌：时间戳按天取整，使同一天内的重复重建产物逐字节一致（内容未变可跳过重写与重压缩）。
pub fn make_csrf_stateless_day(secret: &str, now_ts: i64) -> String {
    make_csrf_stateless(secret, now_ts - now_ts.rem_euclid(86400))
}

/// 公开页（匿名渲染与静态落盘共用）的 CSP nonce：按天由密钥派生（16 字节 hex）。
/// 同一天内所有公开页渲染与静态页产物使用同一个值，HTML 逐字节可复现，ETag / 304 与写盘比对不随缓存桶/重建抖动；
/// 对攻击者仍不可预测（依赖 secret_key），跨天自动轮换。
pub fn page_nonce_day(secret: &str, now_ts: i64) -> String {
    let day = now_ts - now_ts.rem_euclid(86400);
    let mac = hmac_sha256_hex(secret.as_bytes(), format!("nonce:pub:{day}").as_bytes());
    mac[..32].to_string()
}

pub fn verify_csrf_stateless(secret: &str, token: &str, now_ts: i64) -> bool {
    let Some((ts_hex, mac)) = token.split_once('.') else {
        return false;
    };
    let Ok(ts) = i64::from_str_radix(ts_hex, 16) else {
        return false;
    };
    if now_ts - ts > PUBLIC_CSRF_TTL_SECS || ts - now_ts > 120 {
        return false;
    }
    let expect = hmac_sha256_hex(secret.as_bytes(), format!("csrf:pub:{ts_hex}").as_bytes());
    constant_time_eq(mac.as_bytes(), expect.as_bytes())
}

/// 2FA 待验证凭据（绑定用户 id，5 分钟有效）。
pub fn make_2fa_ticket(secret: &str, uid: i64, now_ts: i64) -> String {
    sign_cookie(secret, &format!("2fa:{uid}:{now_ts}"))
}

pub fn verify_2fa_ticket(secret: &str, ticket: &str, now_ts: i64) -> Option<i64> {
    let v = verify_cookie(secret, ticket)?;
    let parts: Vec<&str> = v.split(':').collect();
    if parts.len() != 3 || parts[0] != "2fa" {
        return None;
    }
    let uid: i64 = parts[1].parse().ok()?;
    let ts: i64 = parts[2].parse().ok()?;
    if now_ts - ts > 300 || ts - now_ts > 60 {
        return None;
    }
    Some(uid)
}

/// 邮箱验证码待验证凭据（绑定用户 id，5 分钟有效）。
/// 与 TOTP 票据用不同的签名载荷前缀（`emailcode:`），两者不可互相冒充。
pub fn make_email_code_ticket(secret: &str, uid: i64, now_ts: i64) -> String {
    sign_cookie(secret, &format!("emailcode:{uid}:{now_ts}"))
}

pub fn verify_email_code_ticket(secret: &str, ticket: &str, now_ts: i64) -> Option<i64> {
    let v = verify_cookie(secret, ticket)?;
    let parts: Vec<&str> = v.split(':').collect();
    if parts.len() != 3 || parts[0] != "emailcode" {
        return None;
    }
    let uid: i64 = parts[1].parse().ok()?;
    let ts: i64 = parts[2].parse().ok()?;
    if now_ts - ts > 300 || ts - now_ts > 60 {
        return None;
    }
    Some(uid)
}

/// WebAuthn 待验证凭据（绑定用户 id，5 分钟有效）。
/// 与 TOTP（`2fa:`）/邮箱验证码（`emailcode:`）用不同的签名载荷前缀，三者不可互相冒充；
/// WebAuthn 有自己的 cookie（`__Host-webauthn`），密码通过后才签发本票据。
pub fn make_webauthn_ticket(secret: &str, uid: i64, now_ts: i64) -> String {
    sign_cookie(secret, &format!("webauthn:{uid}:{now_ts}"))
}

pub fn verify_webauthn_ticket(secret: &str, ticket: &str, now_ts: i64) -> Option<i64> {
    let v = verify_cookie(secret, ticket)?;
    let parts: Vec<&str> = v.split(':').collect();
    if parts.len() != 3 || parts[0] != "webauthn" {
        return None;
    }
    let uid: i64 = parts[1].parse().ok()?;
    let ts: i64 = parts[2].parse().ok()?;
    if now_ts - ts > 300 || ts - now_ts > 60 {
        return None;
    }
    Some(uid)
}

/// 邮箱验证码的存储哈希：`HMAC(secret_key, "emailcode:{uid}:{code}")` 的 hex。
/// 服务端只存这个哈希，不存明文；验证码本身仅存在于已发送的邮件正文与本次请求的栈上。
pub fn email_code_hash(secret: &str, uid: i64, code: &str) -> String {
    hmac_sha256_hex(secret.as_bytes(), format!("emailcode:{uid}:{code}").as_bytes())
}

/// 重置密码令牌：绑定 `sha256(完整口令哈希)` 摘要（审计 #6：旧版只取前 16 字符——前缀含
/// 算法/参数字面量，同参数下不同口令哈希前缀相同，绑定形同虚设；改密只要参数不变就不会失效）。
/// 兼容窗口：验证端同时接受旧绑定（前 16 字符）一个版本周期，注释标注于此——旧令牌至多活 30 分钟，
/// 下个版本删除旧分支。绑定值经 `:` 分隔嵌入签名载荷；新绑定是 64 位 hex，与旧 16 字符可区分。
fn reset_token_bound(pw_hash: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(pw_hash.as_bytes());
    hex::encode(h.finalize())
}

fn reset_token_bound_legacy(pw_hash: &str) -> String {
    pw_hash[..pw_hash.len().min(16)].to_string()
}

pub fn make_reset_token(secret: &str, uid: i64, pw_hash: &str, now_ts: i64) -> String {
    let bound = format!("reset:{uid}:{now_ts}:{}", reset_token_bound(pw_hash));
    sign_cookie(secret, &bound)
}

pub fn verify_reset_token(secret: &str, token: &str, pw_hash: &str, now_ts: i64) -> Option<i64> {
    let v = verify_cookie(secret, token)?;
    let parts: Vec<&str> = v.split(':').collect();
    if parts.len() != 4 || parts[0] != "reset" {
        return None;
    }
    let uid: i64 = parts[1].parse().ok()?;
    let ts: i64 = parts[2].parse().ok()?;
    let bound = parts[3];
    if now_ts - ts > 1800 || ts - now_ts > 60 {
        return None;
    }
    // 双验窗口（审计 #6，一个版本周期）：新绑定优先，旧前-16-字符绑定兜底在途旧 token。
    if bound == reset_token_bound(pw_hash) || bound == reset_token_bound_legacy(pw_hash) {
        return Some(uid);
    }
    None
}

/// 构建 CSP（带 nonce）。
/// 说明：`'unsafe-hashes'` + 该条 sha256 仅放行异步 CSS 的固定内联处理器
/// `onload="this.media='all'"`（见主题 partials/head.html、defer_css.html），
/// 不开放其它内联脚本；执行内容恒为常量，不接受外部数据。
pub fn csp_with_nonce(nonce: &str) -> String {
    format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}' 'unsafe-hashes' 'sha256-MhtPZXr7+LpJUY5qtMutB+qWfQtMaPccfe7QXtCcEYc='; style-src 'self' 'nonce-{nonce}'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
    )
}

/// 无 nonce 的兜底 CSP（非 HTML 响应）。
pub fn csp_base() -> String {
    CSP_BASE.to_string()
}

/// 兜底 CSP 字符串常量。
pub const CSP_BASE: &str =
    "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// 兜底 CSP 的静态响应头值（每响应直接克隆引用计数，避免重复解析字符串）。
pub fn csp_base_header() -> &'static axum::http::HeaderValue {
    static H: std::sync::OnceLock<axum::http::HeaderValue> = std::sync::OnceLock::new();
    H.get_or_init(|| axum::http::HeaderValue::from_static(CSP_BASE))
}

/// 安全响应头（除 CSP/HSTS 外）：启动时一次性解析为 HeaderName/HeaderValue，
/// 每响应只做引用计数克隆，避免反复校验/拷贝静态字符串。
pub fn security_headers() -> &'static [(axum::http::HeaderName, axum::http::HeaderValue)] {
    static H: std::sync::OnceLock<Vec<(axum::http::HeaderName, axum::http::HeaderValue)>> =
        std::sync::OnceLock::new();
    H.get_or_init(|| {
        [
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "strict-origin-when-cross-origin"),
            ("permissions-policy", "camera=(), microphone=(), geolocation=()"),
            ("cross-origin-opener-policy", "same-origin"),
            ("cross-origin-resource-policy", "same-origin"),
            ("strict-transport-security", "max-age=31536000; includeSubDomains"),
        ]
        .iter()
        .map(|(k, v)| {
            (
                axum::http::HeaderName::from_static(k),
                axum::http::HeaderValue::from_static(v),
            )
        })
        .collect()
    })
}

/// 解析 Range: bytes=start-end（单区间）。返回 (start, end_inclusive)。
pub fn parse_range(h: &str, total: u64) -> Option<(u64, u64)> {
    let spec = h.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    if a.is_empty() {
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 {
            return None;
        }
        let n = n.min(total);
        Some((total - n, total - 1))
    } else {
        let start: u64 = a.trim().parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if b.trim().is_empty() {
            total - 1
        } else {
            b.trim().parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

pub fn body_response(status: StatusCode, content_type: &str, body: impl Into<Body>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(body.into())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn html_response(status: StatusCode, html: String, nonce: &str, cache_control: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, cache_control)
        .header("content-security-policy", csp_with_nonce(nonce))
        .body(Body::from(html))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn text_response(status: StatusCode, text: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(text.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn json_response(status: StatusCode, v: &serde_json::Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(v.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn redirect(location: &str) -> Response {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, location)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub fn redirect_301(location: &str) -> Response {
    Response::builder()
        .status(StatusCode::MOVED_PERMANENTLY)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// 给缓存响应补齐安全头：缓存响应的头集合固定，构造 HeaderMap 时直接写入，
/// 省去中间件每响应 6 次 `contains_key` 哈希查找。
fn fill_cached_security_headers(hm: &mut HeaderMap) {
    for (k, v) in security_headers() {
        hm.insert(k.clone(), v.clone());
    }
    if !hm.contains_key(header::CONTENT_SECURITY_POLICY) {
        hm.insert(
            header::CONTENT_SECURITY_POLICY,
            csp_base_header().clone(),
        );
    }
}

/// 用 `CachedResponse` 应答：处理 If-None-Match → 304 与 Accept-Encoding: br。
/// 0.8.1：直接组装 `HeaderMap`（预解析的头名/头值引用计数克隆），不走 Response::builder 字符串解析。
pub fn respond_cached(c: &CachedResponse, accept_encoding: &str, if_none_match: Option<&str>, cache_status: &'static str) -> Response {
    let mut etag_matches = false;
    if let Some(inm) = if_none_match {
        let want = c.etag.trim_matches('"');
        for part in inm.split(',') {
            let p = part.trim().trim_start_matches("W/").trim_matches('"');
            if p == "*" || p == want {
                etag_matches = true;
                break;
            }
        }
    }
    if etag_matches {
        let mut hm = HeaderMap::with_capacity(c.headers.len() + 3);
        hm.insert(header::ETAG, c.etag_hv.clone());
        for (k, v) in &c.headers {
            if *k != header::CONTENT_TYPE {
                hm.append(k.clone(), v.clone());
            }
        }
        hm.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        fill_cached_security_headers(&mut hm);
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        *resp.headers_mut() = hm;
        resp.extensions_mut().insert(CacheStatus(cache_status));
        resp.extensions_mut().insert(SecHeadersDone);
        return resp;
    }
    let use_br = !c.body_br.is_empty()
        && accept_encoding
            .split(',')
            .any(|e| e.trim().split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("br"));
    let body = if use_br { c.body_br.clone() } else { c.body_raw.clone() };
    let mut hm = HeaderMap::with_capacity(c.headers.len() + 6);
    hm.insert(header::CONTENT_TYPE, c.content_type_hv.clone());
    hm.insert(header::ETAG, c.etag_hv.clone());
    for (k, v) in &c.headers {
        if *k != header::ETAG {
            hm.append(k.clone(), v.clone());
        }
    }
    if use_br {
        hm.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    hm.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    fill_cached_security_headers(&mut hm);
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::from_u16(c.status).unwrap_or(StatusCode::OK);
    *resp.headers_mut() = hm;
    resp.extensions_mut().insert(CacheStatus(cache_status));
    resp.extensions_mut().insert(SecHeadersDone);
    resp
}

/// 响应扩展：缓存状态（hit / miss / bypass），供访问日志读取。
#[derive(Clone, Copy, Debug)]
pub struct CacheStatus(pub &'static str);

/// 响应扩展标记：安全头（含 CSP 兜底）已由缓存响应构造时写入，中间件无需再补。
#[derive(Clone, Copy, Debug)]
pub struct SecHeadersDone;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrf_roundtrip_and_expiry() {
        let secret = "00112233445566778899aabbccddeeff";
        let now = 1_800_000_000i64;
        let tok = make_csrf(secret, "cookieval", now);
        assert!(verify_csrf(secret, Some("cookieval"), &tok, now + 10));
        assert!(!verify_csrf(secret, Some("other"), &tok, now + 10));
        assert!(!verify_csrf(secret, None, &tok, now + 10));
        assert!(!verify_csrf(secret, Some("cookieval"), &tok, now + 5 * 3600));
        assert!(!verify_csrf(secret, Some("cookieval"), "garbage", now));
    }

    #[test]
    fn form_and_query_parsing() {
        let m = parse_pairs("q=%E4%B8%AD%E6%96%87+a&page=2&empty=");
        assert_eq!(m.get("q").unwrap(), "中文 a");
        assert_eq!(m.get("page").unwrap(), "2");
        assert_eq!(m.get("empty").unwrap(), "");
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
    }

    #[test]
    fn twofa_and_reset_tokens() {
        let secret = "aa";
        let now = 1_800_000_000i64;
        let t = make_2fa_ticket(secret, 7, now);
        assert_eq!(verify_2fa_ticket(secret, &t, now + 10), Some(7));
        assert_eq!(verify_2fa_ticket(secret, &t, now + 1000), None);
        let r = make_reset_token(secret, 7, "$argon2id$v=19$abcdefghijklmnop", now);
        assert_eq!(verify_reset_token(secret, &r, "$argon2id$v=19$abcdefghijklmnop", now + 10), Some(7));
        assert_eq!(verify_reset_token(secret, &r, "$argon2id$v=19$CHANGEDHASHxxxxxx", now + 10), None);
        assert_eq!(verify_reset_token(secret, &r, "$argon2id$v=19$abcdefghijklmnop", now + 4000), None);
    }

    #[test]
    fn reset_token_new_binding_and_legacy_window() {
        // 审计 #6：新绑定绑完整哈希摘要——同前缀不同哈希（改密后盐/哈希变了）必须失效；
        // 在途旧 token（前 16 字符绑定，手工按旧口径签发）窗口期内仍可验（一个版本周期）。
        let secret = "aa";
        let now = 1_800_000_000i64;
        let h1 = "$argon2id$v=19$m=65536$AAAAAAAAAAAAAAAAAAAAAA$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let h2_same_prefix = "$argon2id$v=19$m=65536$CCCCCCCCCCCCCCCCCCCCCC$DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD";
        let r = make_reset_token(secret, 7, h1, now);
        assert_eq!(verify_reset_token(secret, &r, h1, now + 10), Some(7));
        assert_eq!(verify_reset_token(secret, &r, h2_same_prefix, now + 10), None, "新绑定必须对同前缀异哈希失效");
        // 旧口径在途 token：reset:7:now:<前16字符>
        let legacy = sign_cookie(secret, &format!("reset:7:{now}:{}", &h1[..16]));
        assert_eq!(verify_reset_token(secret, &legacy, h1, now + 10), Some(7), "旧 token 窗口内应可验");
        assert_eq!(verify_reset_token(secret, &legacy, h2_same_prefix, now + 10), Some(7), "旧口径窗口期按旧语义（前缀相同即放行）");
    }

    #[test]
    fn email_code_ticket_and_code_hash() {
        let secret = "aa";
        let now = 1_800_000_000i64;
        let t = make_email_code_ticket(secret, 7, now);
        assert_eq!(verify_email_code_ticket(secret, &t, now + 10), Some(7));
        assert_eq!(verify_email_code_ticket(secret, &t, now + 301), None, "5 分钟后应过期");
        // 与 TOTP 票据不可互相冒充
        let t2fa = make_2fa_ticket(secret, 7, now);
        assert_eq!(verify_email_code_ticket(secret, &t2fa, now + 10), None);
        // WebAuthn 票据与另两者互不可冒充
        let twa = make_webauthn_ticket(secret, 7, now);
        assert_eq!(verify_webauthn_ticket(secret, &twa, now + 10), Some(7));
        assert_eq!(verify_webauthn_ticket(secret, &twa, now + 301), None);
        assert_eq!(verify_webauthn_ticket(secret, &t2fa, now + 10), None);
        assert_eq!(verify_2fa_ticket(secret, &twa, now + 10), None);
        assert_eq!(verify_email_code_ticket(secret, &twa, now + 10), None);
        // 验证码哈希：同一验证码+盐可复现，不同验证码/盐不一致；明文不落盘口径不含验证码本身
        let h = email_code_hash(secret, 7, "123456");
        assert_eq!(h.len(), 64);
        assert_eq!(h, email_code_hash(secret, 7, "123456"));
        assert_ne!(h, email_code_hash(secret, 7, "123457"));
        assert_ne!(h, email_code_hash(secret, 8, "123456"));
        assert_ne!(h, email_code_hash("bb", 7, "123456"));
    }

    #[test]
    fn csrf_cookie_format() {
        let c = set_cookie(SID_COOKIE, "abc", Some(60), true);
        assert!(c.contains("Path=/") && c.contains("Secure") && c.contains("HttpOnly") && c.contains("SameSite=Lax") && !c.contains("Domain"));
    }

    #[test]
    fn parse_pairs_multi_keeps_all_values() {
        let m = parse_pairs_multi("csrf_token=t&ids=3&ids=1&ids=2&action=delete");
        assert_eq!(
            m.get("ids").map(Vec::as_slice),
            Some(&[String::from("3"), String::from("1"), String::from("2")][..])
        );
        assert_eq!(m.get("action").map(Vec::as_slice), Some(&[String::from("delete")][..]));
        // 单值解析器保持「后者覆盖」原语义
        assert_eq!(parse_pairs("ids=3&ids=1").get("ids").map(String::as_str), Some("1"));
    }
}
