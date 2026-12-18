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
    let app = build_router(st.clone());

    // 1) /healthz
    let req = Request::builder().uri("/healthz").body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).unwrap_or("").contains("no-store"));
    let txt = body_text(resp).await;
    let ver_key = format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION"));
    for key in ["\"status\":\"ok\"", "\"db\":\"ok\"", "\"schema\":4", ver_key.as_str(), "\"theme\"", "\"cache_entries\"", "\"uptime_sec\""] {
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
    //    落盘/压缩由独立静态重建线程执行（不在 HTTP 请求路径同步做 q=11 压缩），这里直接触发同一重建流程验证。
    pagella_web::static_pages::rebuild_all(&st).await.expect("重建静态页失败");
    let static_index = tmp.0.join("data").join("static").join("index.html");
    let static_br = tmp.0.join("data").join("static").join("index.html.br");
    assert!(static_index.is_file(), "Tier 0 未落盘：{}", static_index.display());
    assert!(static_br.is_file(), "Tier 0 未落盘 .br：{}", static_br.display());
    let saved = std::fs::read(&static_index).unwrap();
    assert!(saved.len() > 500 && String::from_utf8_lossy(&saved).contains("<html"), "static/index.html 内容异常");
}

#[tokio::test]
async fn permalink_templates_custom_urls_and_file_style_static() {
    use pagella_core::repo;
    let tmp = TempDir::new("perma");
    let cfg = test_config(&tmp.0);
    let st = AppState::bootstrap(cfg, share_dir()).await.expect("bootstrap");
    let app = build_router(st.clone());

    let opt = |k: &str, v: &str| (k.to_string(), v.to_string());
    repo::opt_set_many(&st.db, &[opt("site_timezone", "UTC")]).await.unwrap();
    st.bump_epoch().await.unwrap();

    let cat = repo::meta_find_or_create(&st.db, "category", "Tech").await.unwrap();
    let author = repo::user_create(&st.db, "Tester", "tester", "tester@example.com", "x", "admin", "UTC")
        .await
        .unwrap();
    let created_at = 1767225600i64; // 2026-01-01T00:00:00Z
    let mk_input = |slug: &str, title: &str, url_path: &str| pagella_core::repo::ContentInput {
        title: title.to_string(),
        title_raw: title.to_string(),
        slug: slug.to_string(),
        r#type: "post".to_string(),
        status: "publish".to_string(),
        author_id: author,
        created_at,
        modified_at: created_at,
        text: "# hi".to_string(),
        html: "<h1>hi</h1>".to_string(),
        html_hash: "hh".to_string(),
        excerpt: "hi".to_string(),
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: url_path.to_string(),
    };
    let cid1 = repo::content_create(&st.db, &mk_input("hello", "Hello Permalink", "")).await.unwrap();
    repo::set_rels(&st.db, cid1, &[cat]).await.unwrap();

    // 1) 日期式模板 /{year}/{month}/{slug}/
    repo::opt_set_many(&st.db, &[opt("permalink_pattern", "/{year}/{month}/{slug}/")]).await.unwrap();
    st.bump_epoch().await.unwrap();
    let resp = send(&app, Request::builder().uri("/2026/01/hello/").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body_text(resp).await.contains("Hello Permalink"));
    // 旧单段链接 301 到新的规范链接
    let resp = send(&app, Request::builder().uri("/hello/").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()), Some("/2026/01/hello/"));

    // 2) 分类 + .html 后缀模板 /{category}/{slug}.html
    repo::opt_set_many(&st.db, &[opt("permalink_pattern", "/{category}/{slug}.html")]).await.unwrap();
    st.bump_epoch().await.unwrap();
    let resp = send(&app, Request::builder().uri("/tech/hello.html").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body_text(resp).await.contains("Hello Permalink"));
    // 模板切换后旧地址不再解析
    let resp = send(&app, Request::builder().uri("/2026/01/hello/").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 3) 单篇自定义链接优先于模板
    sqlx::query("UPDATE contents SET url_path = ? WHERE id = ?")
        .bind("/notes/go.html")
        .bind(cid1)
        .execute(&st.db.pool)
        .await
        .unwrap();
    st.bump_epoch().await.unwrap();
    let resp = send(&app, Request::builder().uri("/notes/go.html").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body_text(resp).await.contains("Hello Permalink"));
    let resp = send(&app, Request::builder().uri("/tech/hello.html").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = send(&app, Request::builder().uri("/hello/").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()), Some("/notes/go.html"));

    // 4) 文件式静态落盘：/tech/post-two.html → static/tech/post-two.html(.br)；自定义 /notes/go.html 同理
    let cid2 = repo::content_create(&st.db, &mk_input("post-two", "Post Two", "")).await.unwrap();
    repo::set_rels(&st.db, cid2, &[cat]).await.unwrap();
    st.bump_epoch().await.unwrap();
    let built = pagella_web::static_pages::rebuild_all(&st).await.expect("静态重建");
    assert!(built >= 3, "静态页数量异常：{built}");
    let sd = tmp.0.join("data").join("static");
    assert!(sd.join("tech").join("post-two.html").is_file(), "未落盘文件式静态页");
    assert!(sd.join("tech").join("post-two.html.br").is_file(), "未落盘文件式 .br");
    assert!(sd.join("notes").join("go.html").is_file(), "未落盘自定义链接静态页");
    assert!(sd.join("notes").join("go.html.br").is_file(), "未落盘自定义链接 .br");
    assert!(!sd.join("tech").join("post-two.html").join("index.html").exists(), "文件式链接不应再拼 index.html");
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


// ---------------------------------------------------------------------------
// JSON API v1：令牌认证、增删改查、权限、过期/撤销、限流
// ---------------------------------------------------------------------------

async fn issue_token(db: &pagella_core::Db, uid: i64, name: &str, expires_at: i64) -> (String, i64) {
    let secret = pagella_core::util::random_hex(32);
    let token = format!("pgl_{secret}");
    let prefix = format!("pgl_{}", &secret[..8]);
    let hash = pagella_core::util::sha256_hex(token.as_bytes());
    let id = pagella_core::repo::api_token_create(db, uid, name, &prefix, &hash, expires_at)
        .await
        .expect("创建令牌");
    (token, id)
}

async fn api_send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> axum::response::Response {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    let req = b
        .body(match body {
            Some(s) => Body::from(s.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    send(app, req).await
}

#[tokio::test]
async fn api_v1_token_auth_crud_permissions_and_limits() {
    use pagella_core::repo;
    let tmp = TempDir::new("api");
    let cfg = test_config(&tmp.0);
    let st = AppState::bootstrap(cfg, share_dir()).await.expect("bootstrap");
    let app = build_router(st.clone());
    let admin = repo::user_create(&st.db, "Admin", "admin", "a@example.com", "x", "admin", "UTC").await.unwrap();
    let author = repo::user_create(&st.db, "Writer", "writer", "w@example.com", "x", "author", "UTC").await.unwrap();
    let visitor = repo::user_create(&st.db, "Guest", "guest", "g@example.com", "x", "visitor", "UTC").await.unwrap();

    // 1) 无令牌 / 乱令牌 → 401 + WWW-Authenticate + 统一错误体
    let resp = api_send(&app, "GET", "/api/v1/me", None, None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let www = resp.headers().get(header::WWW_AUTHENTICATE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert!(www.starts_with("Bearer"), "缺少 WWW-Authenticate：{www}");
    let txt = body_text(resp).await;
    assert!(txt.contains("\"error\"") && txt.contains("\"code\":\"unauthorized\""), "{txt}");
    let resp = api_send(&app, "GET", "/api/v1/me", Some("not-a-token"), None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2) 有效令牌 → /me
    let (admin_tok, _admin_tid) = issue_token(&st.db, admin, "测试", 0).await;
    let resp = api_send(&app, "GET", "/api/v1/me", Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"name\":\"Admin\"") && txt.contains("\"role\":\"admin\"") && txt.contains("\"prefix\":\"pgl_"), "{txt}");

    // 3) 创建 → 查询 → 列表 → PATCH
    let resp = api_send(
        &app,
        "POST",
        "/api/v1/posts",
        Some(&admin_tok),
        Some(r##"{"title":"API 第一篇","text":"# 你好\n\n正文段落。","status":"publish","categories":["技术"],"tags":["Rust"],"slug":"api-first"}"##),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let txt = body_text(resp).await;
    let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
    let id = v["item"]["id"].as_i64().unwrap();
    assert_eq!(v["item"]["slug"], "api-first");
    assert_eq!(v["item"]["status"], "publish");
    assert!(v["item"]["categories"].as_array().unwrap().iter().any(|x| x == "技术"), "{txt}");
    assert!(v["item"]["tags"].as_array().unwrap().iter().any(|x| x == "Rust"), "{txt}");
    assert_eq!(v["item"]["allow_comment"], true);
    assert!(v["item"]["html"].is_null(), "接口不应返回 html 字段");

    let resp = api_send(&app, "GET", &format!("/api/v1/posts/{id}"), Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("API 第一篇"), "{txt}");

    let resp = api_send(&app, "GET", "/api/v1/posts?type=post&status=publish&limit=10", Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"total\":1") && txt.contains("API 第一篇"), "{txt}");

    let resp = api_send(&app, "PATCH", &format!("/api/v1/posts/{id}"), Some(&admin_tok), Some(r#"{"title":"改过的标题"}"#)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("改过的标题") && txt.contains("\"slug\":\"api-first\""), "{txt}");
    assert!(txt.contains("\"categories\":[\"技术\"]"), "未给 categories 时应保留原分类：{txt}");

    // 4) 作者：只能看/改自己的
    let (author_tok, _) = issue_token(&st.db, author, "作者", 0).await;
    let resp = api_send(&app, "GET", &format!("/api/v1/posts/{id}"), Some(&author_tok), None).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = api_send(&app, "PATCH", &format!("/api/v1/posts/{id}"), Some(&author_tok), Some(r#"{"title":"越权"}"#)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = api_send(&app, "POST", "/api/v1/posts", Some(&author_tok), Some(r#"{"title":"作者自己的文章","text":"hi","status":"draft"}"#)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = api_send(&app, "GET", "/api/v1/posts", Some(&author_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"total\":1") && txt.contains("作者自己的文章") && !txt.contains("改过的标题"), "{txt}");

    // 5) visitor（不可登录后台的角色）：即便名下有令牌也一律 403
    let (visitor_tok, _) = issue_token(&st.db, visitor, "访客", 0).await;
    let resp = api_send(&app, "GET", "/api/v1/me", Some(&visitor_tok), None).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"forbidden\""), "{txt}");
    let resp = api_send(&app, "GET", "/api/v1/posts", Some(&visitor_tok), None).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 6) 分类/标签：管理员可建，作者不行
    let resp = api_send(&app, "POST", "/api/v1/metas", Some(&admin_tok), Some(r#"{"type":"category","name":"新分类"}"#)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = api_send(&app, "POST", "/api/v1/metas", Some(&author_tok), Some(r#"{"type":"category","name":"越权分类"}"#)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = api_send(&app, "GET", "/api/v1/metas?type=category", Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("新分类") && txt.contains("技术") && !txt.contains("\"type\":\"tag\""), "{txt}");

    // 7) 删除
    let resp = api_send(&app, "DELETE", &format!("/api/v1/posts/{id}"), Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"deleted\":true"), "{txt}");
    let resp = api_send(&app, "GET", &format!("/api/v1/posts/{id}"), Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 8) 未知路径 / 坏 JSON / 缺字段
    let resp = api_send(&app, "GET", "/api/v1/nope", Some(&admin_tok), None).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = api_send(&app, "POST", "/api/v1/posts", Some(&admin_tok), Some("{bad json")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"invalid_json\""), "{txt}");
    let resp = api_send(&app, "POST", "/api/v1/posts", Some(&admin_tok), Some(r#"{"text":"无标题"}"#)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"missing_field\""), "{txt}");

    // 9) 过期 / 撤销
    let (exp_tok, _) = issue_token(&st.db, admin, "过期", pagella_core::util::now() - 10).await;
    let resp = api_send(&app, "GET", "/api/v1/me", Some(&exp_tok), None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"token_expired\""), "{txt}");
    let (rev_tok, rev_id) = issue_token(&st.db, admin, "待撤销", 0).await;
    assert!(repo::api_token_delete_any(&st.db, rev_id).await.unwrap());
    let resp = api_send(&app, "GET", "/api/v1/me", Some(&rev_tok), None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"unauthorized\""), "{txt}");

    // 10) 限流：每令牌每分钟 300 次，第 301 次 → 429 + Retry-After: 60
    let (rl_tok, _) = issue_token(&st.db, admin, "限流", 0).await;
    for i in 0..300 {
        let resp = api_send(&app, "GET", "/api/v1/me", Some(&rl_tok), None).await;
        assert_eq!(resp.status(), StatusCode::OK, "第 {} 次不应被限流", i + 1);
    }
    let resp = api_send(&app, "GET", "/api/v1/me", Some(&rl_tok), None).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()), Some("60"));
    let txt = body_text(resp).await;
    assert!(txt.contains("\"code\":\"rate_limited\""), "{txt}");
}

// ---------------------------------------------------------------------------
// 导入器：WXR 解析 + 试运行不写库 + 正式导入 + 重复导入不重复
// ---------------------------------------------------------------------------

#[tokio::test]
async fn import_wxr_dry_run_dedupe_and_comment_threads() {
    use pagella_core::repo;
    let tmp = TempDir::new("imp");
    let cfg = test_config(&tmp.0);
    let st = AppState::bootstrap(cfg, share_dir()).await.expect("bootstrap");
    let admin = repo::user_create(&st.db, "Admin", "admin", "a@example.com", "x", "admin", "UTC").await.unwrap();

    let wxr = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/" xmlns:wp="http://wordpress.org/export/1.2/">
<channel>
  <item>
    <title>旧站第一篇</title>
    <content:encoded><![CDATA[<p>你好，<strong>世界</strong>。</p><h2>小节</h2>]]></content:encoded>
    <wp:post_id>1</wp:post_id>
    <wp:post_name>old-first</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>post</wp:post_type>
    <wp:post_date_gmt>2020-01-02 03:04:05</wp:post_date_gmt>
    <category domain="category"><![CDATA[技术]]></category>
    <category domain="post_tag"><![CDATA[Rust]]></category>
    <wp:comment>
      <wp:comment_id>11</wp:comment_id>
      <wp:comment_author><![CDATA[张三]]></wp:comment_author>
      <wp:comment_date_gmt>2020-01-02 04:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[沙发]]></wp:comment_content>
      <wp:comment_approved>1</wp:comment_approved>
      <wp:comment_parent>0</wp:comment_parent>
    </wp:comment>
    <wp:comment>
      <wp:comment_id>12</wp:comment_id>
      <wp:comment_author><![CDATA[李四]]></wp:comment_author>
      <wp:comment_date_gmt>2020-01-02 05:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[回复张三]]></wp:comment_content>
      <wp:comment_approved>1</wp:comment_approved>
      <wp:comment_parent>11</wp:comment_parent>
    </wp:comment>
  </item>
  <item>
    <title>关于</title>
    <content:encoded><![CDATA[<p>页面</p>]]></content:encoded>
    <wp:post_id>2</wp:post_id>
    <wp:post_name>about</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>page</wp:post_type>
  </item>
  <item>
    <title>附件图片</title>
    <wp:post_id>3</wp:post_id>
    <wp:post_name>img</wp:post_name>
    <wp:post_type>attachment</wp:post_type>
    <wp:status>inherit</wp:status>
  </item>
</channel>
</rss>"#;
    let tz = pagella_core::util::tz_parse("UTC").unwrap();
    let bundle = pagella_web::import::parse_wxr_str(wxr, tz).expect("解析 WXR");
    assert_eq!(bundle.contents.len(), 2);
    assert_eq!(bundle.ignored_contents, 1);
    assert_eq!(bundle.comments.len(), 2);

    // 试运行：统计正确且不写库
    let rep = pagella_web::import::run_import(&st, &bundle, admin, "test", true).await.unwrap();
    assert!(rep.dry_run);
    assert_eq!(rep.contents_imported, 2);
    assert_eq!(rep.contents_skipped, 0);
    assert_eq!(rep.comments_imported, 2);
    assert!(repo::content_by_slug(&st.db, "post", "old-first").await.unwrap().is_none(), "试运行不应写库");

    // 正式导入
    let rep = pagella_web::import::run_import(&st, &bundle, admin, "test", false).await.unwrap();
    assert_eq!(rep.contents_imported, 2);
    assert_eq!(rep.contents_skipped, 0);
    assert_eq!(rep.comments_imported, 2);
    let post = repo::content_by_slug(&st.db, "post", "old-first").await.unwrap().expect("文章应已导入");
    assert_eq!(post.title, "旧站第一篇");
    assert_eq!(post.status, "publish");
    assert_eq!(post.created_at, 1577934245); // 2020-01-02 03:04:05 UTC
    assert_eq!(post.comments_num, 2);
    assert!(post.html.contains("<strong>世界</strong>"), "HTML 应渲染出 strong：{}", post.html);
    assert!(post.html.contains("<h2"), "HTML 应渲染出 h2：{}", post.html);
    let page = repo::content_by_slug(&st.db, "page", "about").await.unwrap().expect("页面应已导入");
    assert_eq!(page.r#type, "page");
    let rels = repo::rels_for_content(&st.db, post.id).await.unwrap();
    assert!(rels.iter().any(|m| m.r#type == "category" && m.name == "技术"), "缺分类");
    assert!(rels.iter().any(|m| m.r#type == "tag" && m.name == "Rust"), "缺标签");

    // 评论：父子关系保留
    let (cms, total) = repo::comments_admin(&st.db, None, Some(post.id), None, 10, 0).await.unwrap();
    assert_eq!(total, 2);
    let top = cms.iter().find(|c| c.author == "张三").expect("缺张三的评论");
    let reply = cms.iter().find(|c| c.author == "李四").expect("缺李四的评论");
    assert_eq!(top.parent_id, 0);
    assert_eq!(reply.parent_id, top.id, "回复应挂在张三的评论下");

    // 重复导入：内容与评论都跳过，不重复插入
    let rep = pagella_web::import::run_import(&st, &bundle, admin, "test", false).await.unwrap();
    assert_eq!(rep.contents_imported, 0);
    assert_eq!(rep.contents_skipped, 2);
    assert_eq!(rep.comments_imported, 0);
    assert_eq!(rep.comments_skipped, 2);
    let (_, total) = repo::comments_admin(&st.db, None, Some(post.id), None, 10, 0).await.unwrap();
    assert_eq!(total, 2, "重复导入不应增加评论");
}
