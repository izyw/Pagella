//! 路由层集成冒烟（不启真实端口，直接 `tower::ServiceExt::oneshot` 打进 `build_router`）。
//!
//! 每个用例独立临时目录 + 独立 SQLite 文件；覆盖：
//! - `/healthz` 字段齐全；
//! - 公开页 `ETag` + `Vary: Accept-Encoding` + `If-None-Match` → 304；
//! - `Accept-Encoding: br` 返回 `content-encoding: br`；
//! - 安全头（nosniff / CSP / HSTS）；
//! - Tier 0 静态页落盘（`static/index.html` 与 `index.html.br`）；
//! - `/admin/login`：`Cache-Control: no-store`、下发 `__Host-csrf`、表单含令牌；
//! - 未登录访问 `/admin` → 303 到登录页；
//! - 登录 POST 缺 CSRF 令牌 → 303 `?e=3`（不泄露其它错误）。

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use std::path::PathBuf;
use tower::ServiceExt;
use pagella_core::Config;
use pagella_web::{build_router, AppState};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!("pagella-it-{}-{}-{}", tag, std::process::id(), nanos));
        std::fs::create_dir_all(&p).expect("创建临时目录");
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_config(root: &std::path::Path) -> Config {
    let mut cfg = Config::default();
    cfg.server.public_url = "http://127.0.0.1:18787".to_string();
    cfg.database.path = root.join("data").join("blog.db").to_string_lossy().into_owned();
    cfg.cache.static_dir = root.join("data").join("static").to_string_lossy().into_owned();
    cfg.media.dir = root.join("data").join("media").to_string_lossy().into_owned();
    cfg.cache.static_pages = true;
    cfg.security.secret_key = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".to_string();
    cfg.log.level = "warn".to_string();
    cfg
}

fn share_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("share")
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.expect("读取响应体").to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn send(app: &axum::Router, req: Request<Body>) -> axum::response::Response {
    app.clone().oneshot(req).await.expect("oneshot 请求失败")
}

#[tokio::test]
async fn public_routes_etag_304_br_and_tier0_static() {
    let tmp = TempDir::new("pub");
    let cfg = test_config(&tmp.0);
    let st = AppState::bootstrap(cfg.clone(), share_dir()).await.expect("bootstrap");
    let app = build_router(st);

    // 1) /healthz
    let req = Request::builder().uri("/healthz").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).unwrap_or("").contains("no-store"));
    let txt = body_text(resp).await;
    for key in ["\"status\":\"ok\"", "\"db\":\"ok\"", "\"schema\":2", "\"version\":\"0.1.6\"", "\"theme\"", "\"cache_entries\"", "\"uptime_sec\""] {
        assert!(txt.contains(key), "healthz 缺字段 {key}：{txt}");
    }

    // 2) 首页：ETag + Vary + 安全头
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    let etag = h.get(header::ETAG).and_then(|v| v.to_str().ok()).expect("首页必须带 ETag").to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"') && etag.len() == 34, "ETag 应为 16 字节 hex 加引号：{etag}");
    assert_eq!(h.get(header::VARY).and_then(|v| v.to_str().ok()), Some("Accept-Encoding"));
    assert_eq!(
        h.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("public, max-age=0, must-revalidate")
    );
    assert_eq!(h.get("x-content-type-options").and_then(|v| v.to_str().ok()), Some("nosniff"));
    let csp = h.get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()).unwrap_or("");
    assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"), "CSP 异常：{csp}");
    assert!(h.get("strict-transport-security").is_some(), "缺少 HSTS");
    let html = body_text(resp).await;
    assert!(html.contains("<!DOCTYPE html>") && html.contains("<html"), "首页不是 HTML");

    // 3) If-None-Match → 304 且无正文
    let req = Request::builder()
        .uri("/")
        .header(header::IF_NONE_MATCH, &etag)
        .body(Body::empty())
        .unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(resp.headers().get(header::ETAG).and_then(|v| v.to_str().ok()), Some(etag.as_str()));
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.is_empty(), "304 不应带正文");

    // 4) Accept-Encoding: br → content-encoding: br
    let req = Request::builder()
        .uri("/")
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .body(Body::empty())
        .unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("br"));
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.len() > 16 && bytes.len() < html.len(), "br 响应体应显著小于原文");

    // 5) Tier 0 静态页落盘：static/index.html 与 index.html.br
    let static_index = tmp.0.join("data").join("static").join("index.html");
    let static_br = tmp.0.join("data").join("static").join("index.html.br");
    assert!(static_index.is_file(), "Tier 0 未落盘：{}", static_index.display());
    assert!(static_br.is_file(), "Tier 0 未落盘 .br：{}", static_br.display());
    let saved = std::fs::read(&static_index).unwrap();
    assert!(saved.len() > 500 && String::from_utf8_lossy(&saved).contains("<html"), "static/index.html 内容异常");
}

#[tokio::test]
async fn admin_login_page_and_csrf_gate() {
    let tmp = TempDir::new("adm");
    let cfg = test_config(&tmp.0);
    let st = AppState::bootstrap(cfg, share_dir()).await.expect("bootstrap");
    let app = build_router(st);

    // 1) 未登录访问后台 → 303 /admin/login
    let req = Request::builder().uri("/admin").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()), Some("/admin/login"));

    // 2) 登录页：no-store + 下发 __Host-csrf + 表单含令牌
    let req = Request::builder().uri("/admin/login").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
    let cookie = resp.headers().get(header::SET_COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert!(cookie.starts_with("__Host-csrf="), "登录页应下发 __Host-csrf：{cookie}");
    assert!(cookie.contains("Path=/") && cookie.contains("Secure") && cookie.contains("SameSite=Lax"), "Cookie 属性异常：{cookie}");
    let html = body_text(resp).await;
    assert!(html.contains("name=\"csrf_token\""), "登录表单缺 csrf_token");
    assert!(html.contains("name=\"username\"") && html.contains("name=\"password\""), "登录表单字段异常");
    assert!(html.contains("/assets/admin/admin.css"), "登录页未引用后台样式");

    // 3) 缺 CSRF 的登录 POST → 303 ?e=3
    let req = Request::builder()
        .method("POST")
        .uri("/admin/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("username=admin&password=whatever-123456"))
        .unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()), Some("/admin/login?e=3"));

    // 4) 后台静态资源可读
    let req = Request::builder().uri("/assets/admin/admin.css").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    assert!(ct.starts_with("text/css"), "admin.css Content-Type 异常：{ct}");
}
