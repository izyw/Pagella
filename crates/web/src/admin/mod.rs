//! 后台（§9.3 / §18）：认证、会话、CSRF、权限矩阵、布局与核心模块。
//!
//! 后台所有响应 `Cache-Control: no-store`，CSP 带每请求 nonce，全部经过 6 环
//! （安全头 → 会话校验 → 权限 → CSRF → 业务 → 审计）。

pub(crate) mod content;
pub(crate) mod site;

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::json;
use pagella_core::models::User;
use pagella_core::repo;
use pagella_core::util::{
    base32_decode, constant_time_eq, fmt_local, now, password_hash, password_is_weak, password_verify, random_bytes,
    random_hex, sha256_hex, totp_new_secret, totp_otpauth_url, totp_secret_decrypt, totp_secret_needs_upgrade,
    totp_verify, totp_verify_step, tz_parse,
};
use pagella_core::version::APP_VERSION;

use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, current_admin_user, peer_ip_of_parts, AppState};

mod audit;
mod auth;
mod dashboard;
mod layout;
mod preview;
mod profile;
mod security;
mod dispatch;
pub use dispatch::dispatch;
pub(crate) use audit::*;
pub(crate) use auth::*;
pub(crate) use dashboard::*;
pub(crate) use layout::*;
pub(crate) use preview::*;
pub(crate) use profile::*;
pub(crate) use security::*;
pub(crate) use dispatch::not_found;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dummy_hash_is_wellformed_and_rejects() {
        // 审计 #6 时序抹平：假哈希必须是合法 PHC 串（verify 走完整 Argon2 计算而非解析失败短路），
        // 且对任意口令都判失败。
        assert!(DUMMY_PASSWORD_HASH.starts_with("$argon2id$v=19$"));
        assert!(!password_verify(DUMMY_PASSWORD_HASH, "anything-123"));
        assert!(!password_verify(DUMMY_PASSWORD_HASH, ""));
    }

    #[test]
    fn multipart_parser_extracts_file() {
        let boundary = "XBOUND";
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nhello\r\n").as_bytes());
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes());
        body.extend_from_slice(&[1u8, 2, 3, 4]);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}").parse().unwrap());
        let parts = parse_multipart(&h, &body).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "title");
        assert_eq!(parts[0].data, b"hello");
        assert_eq!(parts[1].filename.as_deref(), Some("a.png"));
        assert_eq!(parts[1].data, vec![1u8, 2, 3, 4]);
    }

    #[test]
    fn permission_matrix() {
        assert!(can("admin", "options"));
        assert!(can("editor", "comments"));
        assert!(!can("editor", "users"));
        assert!(can("author", "posts"));
        assert!(!can("author", "metas"));
        assert!(!can("visitor", "dashboard"));
    }

    #[test]
    fn datetime_local_roundtrip() {
        let ts = parse_datetime_local("2026-03-08T12:00", "Asia/Shanghai").unwrap();
        assert_eq!(fmt_dt(ts, "Asia/Shanghai", "%Y-%m-%dT%H:%M"), "2026-03-08T12:00");
        assert!(parse_datetime_local("bad", "Asia/Shanghai").is_none());
    }
}
