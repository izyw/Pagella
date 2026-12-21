//! 公开站点分发：页面、Feed、静态资源、媒体、评论提交。

use std::sync::{Arc, OnceLock};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::Response;
use pagella_core::models::Content;
use pagella_core::repo;
use pagella_core::version::RENDERER_VERSION;
use pagella_core::util::{now, random_hex};

use crate::cache::CachedResponse;
use crate::http_util::*;
use crate::render_public::{self, RenderCtx, Route};
use crate::{client_ip_prefix, peer_ip_of, peer_ip_of_parts, AppState, CommentPostInfo};

/// 搜索限频：每个客户端 IP 在窗口内最多允许的搜索请求数。
/// 2 字及以下查询走 `LIKE %q%` 全表扫，且不同查询词不会被结果缓存命中，高频刷会打满 CPU。
const SEARCH_RATE_MAX: usize = 60;
const SEARCH_RATE_WINDOW_SECS: i64 = 60;

/// 为一次 HTML 渲染准备 (nonce, csrf_token, 需要新下发的 csrf Set-Cookie)。
pub fn request_tokens(
    st: &AppState,
    headers: &HeaderMap,
    is_admin: bool,
) -> (Arc<str>, Arc<str>, Option<String>) {
    if is_admin {
        return (Arc::from(random_hex(16)), Arc::from(""), None);
    }
    let _ = headers;
    // 公开页使用无状态令牌（不绑 Cookie），使页面可安全进入 moka / Tier 0 静态页；
    // 时间戳按天取整：同一天内重复渲染字节一致，ETag 不随 5 秒缓存桶/重建抖动（跨天由 365 天 TTL 兼容）。
    // CSP nonce 同样按天由密钥派生（与静态落盘共用），避免内联脚本的 nonce 逐次渲染变化导致 ETag 抖动。
    // 派生结果按天缓存在 AppState（见 public_day_tokens），热路径只做读锁 + 两次引用计数克隆。
    let (nonce, csrf) = st.public_day_tokens();
    (nonce, csrf, None)
}

/// 匿名公开页渲染上下文：只在实际需要渲染（缓存未命中 / filter.page 等）时构造；
/// 按天令牌本身缓存在 AppState，时区从线程本地站点快照借用后转 Arc。
pub fn anonymous_render_ctx(st: &AppState) -> RenderCtx {
    let (nonce, csrf) = st.public_day_tokens();
    let tz = st.with_site(|site| site.tz_name());
    RenderCtx::anonymous(nonce, csrf, tz)
}

pub fn attach_set_cookie(mut resp: Response, cookie: Option<String>) -> Response {
    if let Some(c) = cookie {
        if let Ok(v) = header::HeaderValue::from_str(&c) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    resp
}

fn html_cache_control(route: &Route) -> &'static str {
    match route {
        Route::Search { .. } | Route::NotFound => "no-store",
        _ => render_public::CC_PAGE,
    }
}

enum RouteDecision {
    Continue,
    Rewrite(String),
    Respond(Response),
}

/// `filter.route`：裁决型 filter（fail-open）。输出 `continue`（缺省）/ `rewrite`/`respond`。
async fn run_route_filter(st: &Arc<AppState>, method: &Method, path: &str, query: &str) -> RouteDecision {
    let input = serde_json::json!({"method": method.as_str(), "path": path, "query": query}).to_string();
    let out = st.plugins.run_filter("filter.route", &st.db, &input).await;
    if out == input || out.is_empty() {
        return RouteDecision::Continue;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return RouteDecision::Continue;
    };
    match v.get("action").and_then(|x| x.as_str()).unwrap_or("continue") {
        "rewrite" => {
            if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                if p.starts_with('/')
                    && !p.starts_with("//")
                    && !p.contains("..")
                    && p.len() <= 2048
                    && !p.chars().any(|c| c.is_control())
                {
                    let clean = p.split(['?', '#']).next().unwrap_or(p);
                    if !clean.is_empty() {
                        return RouteDecision::Rewrite(clean.to_string());
                    }
                }
            }
            RouteDecision::Continue
        }
        "respond" => {
            let status = v.get("status").and_then(|x| x.as_u64()).unwrap_or(200);
            if !(100..=599).contains(&status) {
                return RouteDecision::Continue;
            }
            let ct = v
                .get("content-type")
                .and_then(|x| x.as_str())
                .unwrap_or("text/plain; charset=utf-8");
            let base_ct = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if !["text/html", "text/plain", "application/json", "application/xml", "text/xml"].contains(&base_ct.as_str()) {
                return RouteDecision::Continue;
            }
            let body = v.get("body").and_then(|x| x.as_str()).unwrap_or("");
            if body.len() > 2 * 1024 * 1024 {
                return RouteDecision::Continue;
            }
            let ct_clean: String = ct.chars().filter(|c| !c.is_control()).take(100).collect();
            let mut builder = Response::builder()
                .status(status as u16)
                .header(header::CONTENT_TYPE, ct_clean);
            let mut has_cc = false;
            if let Some(hs) = v.get("headers").and_then(|x| x.as_object()) {
                for (k, val) in hs {
                    let Some(sv) = val.as_str() else { continue };
                    if sv.contains('\r') || sv.contains('\n') || sv.len() > 2048 {
                        continue;
                    }
                    match k.to_ascii_lowercase().as_str() {
                        "location" => {
                            builder = builder.header(header::LOCATION, sv);
                        }
                        "cache-control" => {
                            builder = builder.header(header::CACHE_CONTROL, sv);
                            has_cc = true;
                        }
                        "vary" => {
                            builder = builder.header(header::VARY, sv);
                        }
                        _ => {}
                    }
                }
            }
            if !has_cc {
                builder = builder.header(header::CACHE_CONTROL, "no-store");
            }
            let body_bytes: Vec<u8> = if *method == Method::HEAD { Vec::new() } else { body.as_bytes().to_vec() };
            match builder.body(Body::from(body_bytes)) {
                Ok(r) => RouteDecision::Respond(r),
                Err(_) => RouteDecision::Continue,
            }
        }
        _ => RouteDecision::Continue,
    }
}

/// 非后台路径统一入口。
pub async fn dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();

    // 1) 评论提交（POST /comment/{cid}）
    if method == Method::POST {
        if let Some(rest) = req.uri().path().strip_prefix("/comment/") {
            let cid_str = rest.trim_matches('/');
            if let Ok(cid) = cid_str.parse::<i64>() {
                return comment_post(st, req, cid).await;
            }
        }
        // RUM 样本上报（主题用 sendBeacon 在 pagehide 时发一次；端点永远 204）
        if req.uri().path() == "/_rum" {
            return crate::rum::rum_post(st, req).await;
        }
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "405 Method Not Allowed");
    }
    if method != Method::GET && method != Method::HEAD {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "405 Method Not Allowed");
    }
    // 0.8.1：路径/查询串直接借用请求 Uri（零分配）；仅插件 rewrite 时才拥有 String。
    let raw_path = req.uri().path();
    let raw_query = req.uri().query().unwrap_or("");

    // 2) 特殊路径
    match raw_path {
        "/healthz" => {
            let v = render_public::render_healthz(&st).await;
            return json_response(StatusCode::OK, &v);
        }
        "/feed" | "/feed/" => return serve_feed(&st, false, req.headers()).await,
        "/feed/atom" | "/feed/atom/" | "/atom/" | "/atom" => return serve_feed(&st, true, req.headers()).await,
        "/sitemap.xml" => return serve_sitemap(&st, req.headers()).await,
        "/robots.txt" => return serve_robots(&st, req.headers()).await,
        "/sw.js" => return serve_theme_sw(&st, req.headers()).await,
        _ => {}
    }

    // 3) 静态资源与媒体
    if let Some(rel) = raw_path.strip_prefix("/assets/") {
        return serve_share_file(&st, rel, req.headers(), raw_query).await;
    }
    if let Some(rel) = raw_path.strip_prefix("/media/") {
        return serve_media_file(&st, rel, req.headers(), raw_query).await;
    }

    // 3.5) 插件路由裁决（filter.route）：非 /admin /api /assets /media /static /healthz
    let rewritten: Option<String> = if st.plugins.has_hook("filter.route") {
        match run_route_filter(&st, &method, raw_path, raw_query).await {
            RouteDecision::Continue => None,
            RouteDecision::Rewrite(p2) => Some(p2),
            RouteDecision::Respond(resp) => return resp,
        }
    } else {
        None
    };
    let path: &str = rewritten.as_deref().unwrap_or(raw_path);

    // 4) 维护模式
    if st.with_site(|site| site.maintenance_mode()) {
        let nonce = random_hex(16);
        let c = render_public::render_maintenance(&st, &nonce);
        let resp = cached_to_response(&c, &req, "bypass");
        return resp;
    }

    // 5) 尾斜杠规范化（看起来像文件的路径除外）
    if path != "/" && !path.ends_with('/') {
        let last = path.rsplit('/').next().unwrap_or("");
        if !last.contains('.') {
            let mut loc = String::with_capacity(path.len() + 1 + raw_query.len() + 1);
            loc.push_str(path);
            loc.push('/');
            if !raw_query.is_empty() {
                loc.push('?');
                loc.push_str(raw_query);
            }
            return redirect_301(&loc);
        }
    }

    // 6) 路由解析（仅 /search 需要查询串；其余 GET 不再无条件解析 query 分配 HashMap）
    let route = if path == "/search" || path == "/search/" {
        // 搜索限频（按客户端 IP 每 60 秒最多 SEARCH_RATE_MAX 次）：2 字查询走 LIKE 全表扫，不同查询词不会命中结果缓存。
        let peer = peer_ip_of(&req);
        let ip = client_ip_prefix(&st, req.headers(), peer.as_deref());
        if !st.rate_limit_with("search:", &ip, SEARCH_RATE_MAX, SEARCH_RATE_WINDOW_SECS) {
            return text_response(StatusCode::TOO_MANY_REQUESTS, "搜索太频繁，请稍后再试");
        }
        let (q, page) = parse_search_query(raw_query);
        // 超长搜索词快速失败：既不进搜索缓存/渲染闸门，也不做 FTS/LIKE 查询（攻击性超长 q 的唯一开销就是这一次长度检查）
        if q.trim().chars().count() > render_public::SEARCH_Q_MAX_CHARS {
            return text_response(
                StatusCode::BAD_REQUEST,
                &format!("搜索词过长（最多 {} 个字符）", render_public::SEARCH_Q_MAX_CHARS),
            );
        }
        let (cat, tag, year) = parse_search_facets(raw_query);
        Route::Search { q, page, cat, tag, year }
    } else {
        match Route::parse_path(path) {
            // 插件注册的自定义类型/分类法路由（`/<base>/…`）在解析后统一裁决；无注册时直接跳过查表。
            Some(r) => {
                if crate::site_ext::has_custom_routes() {
                    render_public::resolve_registered_route(r)
                } else {
                    r
                }
            }
            None => Route::NotFound,
        }
    };
    // /page/1/ → 301 到 /
    if let Route::Home { page: 1 } = route {
        if path == "/page/1/" || path == "/page/1" {
            return redirect_301("/");
        }
    }
    // 链接解析：任意路径按 url_path/模板生成的索引反查；单段 slug 路径兼容旧链接并 301 到规范链接
    let route = match route {
        Route::ByPath { path, .. } => match st.lookup_path(&path).await {
            Some(cid) => Route::ByPath { path, id: cid },
            None => Route::NotFound,
        },
        Route::BySlug { slug } => {
            let p = format!("/{slug}/");
            if let Some(cid) = st.lookup_path(&p).await {
                Route::ByPath { path: p, id: cid }
            } else {
                let found = match repo::content_by_slug(&st.db, "post", &slug).await {
                    Ok(Some(c)) if c.status == "publish" => Some(c),
                    _ => match repo::content_by_slug(&st.db, "page", &slug).await {
                        Ok(Some(c)) if c.status == "publish" => Some(c),
                        _ => None,
                    },
                };
                match found {
                    Some(c) => {
                        let metas = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
                        let site = st.site_opts();
                        let target = render_public::permalink(&c, &site, render_public::first_category_slug(&metas));
                        if target != p {
                            return redirect_301(&target);
                        }
                        Route::BySlug { slug }
                    }
                    // 已确认不存在：直接归入共享负缓存路由，不再交给渲染层重复查两次 content_by_slug
                    None => Route::NotFound,
                }
            }
        }
        r => r,
    };

    // A4：旧链接 301 —— 路由未命中时查 content_redirects，跳到目标当前规范地址
    if matches!(route, Route::NotFound) {
        if let Some(target) = redirect_target(&st, path).await {
            return redirect_301(&target);
        }
    }
    // 0.8.1：命中路径不提前派生 nonce/CSRF/RenderCtx（render_route_anon 仅在未命中需要渲染时构造）。
    let (cached, status) = match render_public::render_route_anon(&st, &route, true).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("渲染失败 {path}: {e:#}");
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "500 Internal Server Error");
        }
    };
    let cc = html_cache_control(&route);
    let resp = cached_to_response_with_cc(&cached, &req, status, cc);
    resp
}

/// 解析搜索分面过滤参数（category / tag / year），未知/非法值按不过滤处理。
fn parse_search_facets(query: &str) -> (String, String, i32) {
    let mut cat = String::new();
    let mut tag = String::new();
    let mut year = 0i32;
    for kv in query.split('&') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        let val = percent_decode(v);
        let val = val.trim();
        match k {
            "category" | "cat" => {
                if val.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && val.len() <= 80 {
                    cat = val.to_string();
                }
            }
            "tag" => {
                if val.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && val.len() <= 80 {
                    tag = val.to_string();
                }
            }
            "year" => {
                if let Ok(y) = val.parse::<i32>() {
                    if (1970..=9999).contains(&y) {
                        year = y;
                    }
                }
            }
            _ => {}
        }
    }
    (cat, tag, year)
}

/// 查旧链接跳转表：尝试原样 / 补尾斜杠 / 去尾斜杠三种写法，命中返回目标当前规范 URL。
async fn redirect_target(st: &Arc<AppState>, path: &str) -> Option<String> {
    let mut cands = vec![path.to_string()];
    if path.ends_with('/') && path.len() > 1 {
        cands.push(path.trim_end_matches('/').to_string());
    } else {
        cands.push(format!("{path}/"));
    }
    let mut cid: Option<i64> = None;
    for c in &cands {
        if let Ok(Some(id)) = repo::redirect_lookup(&st.db, c).await {
            cid = Some(id);
            break;
        }
    }
    let cid = cid?;
    let c = repo::content_by_id(&st.db, cid).await.ok().flatten()?;
    if c.status != "publish" && c.status != "hidden" {
        return None;
    }
    let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
    let site = st.site_opts();
    let target = render_public::permalink(&c, &site, render_public::first_category_slug(&rels));
    if target == path {
        return None;
    }
    Some(target)
}

fn cached_to_response(c: &CachedResponse, req: &Request, status: &'static str) -> Response {
    let ae = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let inm = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());
    respond_cached(c, ae, inm, status)
}

fn cached_to_response_with_cc(c: &CachedResponse, req: &Request, status: &'static str, _cc: &str) -> Response {
    cached_to_response(c, req, status)
}

async fn serve_feed(st: &Arc<AppState>, atom: bool, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:{}:{}:{}:{}",
        if atom { "atom" } else { "rss" },
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_feed(&st2, atom, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("Feed 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

async fn serve_sitemap(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:sitemap:{}:{}:{}",
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_sitemap(&st2, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("Sitemap 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

async fn serve_robots(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:robots:{}:{}:{}",
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_robots(&st2, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("robots.txt 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

fn mime_by_ext(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "wasm" => "application/wasm",
        "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 进程内共享静态资源（/assets/*）：按 (相对路径, mtime, 字节数, 编码) 缓存压缩产物与 ETag。
/// 命中后免读盘、免重复 brotli/gzip，直出 Bytes 零拷贝分片。
struct ShareAsset {
    enc: &'static str,
    body: Bytes,
    etag: String,
}

fn share_cache() -> &'static moka::future::Cache<String, Arc<ShareAsset>> {
    static C: OnceLock<moka::future::Cache<String, Arc<ShareAsset>>> = OnceLock::new();
    C.get_or_init(|| {
        moka::future::Cache::builder()
            .weigher(|k: &String, v: &Arc<ShareAsset>| -> u32 {
                (v.body.len() + k.len() + v.etag.len() + v.enc.len() + 128).min(u32::MAX as usize) as u32
            })
            .max_capacity(16 * 1024 * 1024)
            .build()
    })
}

/// 推进静态资源缓存的异步维护（容量淘汰 / 过期回收），由全局维护任务周期调用。
pub async fn maintain_share_cache() {
    share_cache().run_pending_tasks().await;
}

/// 活动主题提供的 Service Worker 脚本（`/sw.js`，作用域为站点根）。
/// 读 `resources/themes/<活动主题>/sw.js`；主题不提供则 404（页面里的注册调用静默失败，不影响浏览）。
/// 用 `no-cache` + ETag：浏览器每次 SW 更新检查都向源站确认，拿到最新脚本或 304。
async fn serve_theme_sw(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let slug = st.themes.runtime().slug.clone();
    let Some(p) = pagella_core::util::safe_join(&st.themes_dir, &format!("{slug}/sw.js")) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(bytes) = tokio::fs::read(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let etag = crate::cache::etag_of(&bytes);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|part| {
            let v = part.trim().trim_start_matches("W/").trim_matches('"');
            v == "*" || v == etag.trim_matches('"')
        }) {
            let b = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, "no-cache")
                .header("x-content-type-options", "nosniff");
            let mut resp = b.body(Body::empty()).unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::ETAG, &etag)
        .header("x-content-type-options", "nosniff");
    let mut resp = b.body(Body::from(bytes)).unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

async fn serve_share_file(st: &Arc<AppState>, rel: &str, headers: &HeaderMap, query: &str) -> Response {
    let rel_raw = percent_decode(rel.trim_start_matches('/'));
    // URL → 位置映射：
    //   /assets/admin/x         → 内嵌后台静态资源（admin.css / admin.js）
    //   /assets/plugins/<id>/x  → resources/plugins/<id>/assets/x
    //                             （仅已启用且声明 assets 权限的插件可访问，否则 404）
    //   /assets/themes/<slug>/x → resources/themes/<slug>/x（默认主题与用户主题同在此目录）
    if let Some(name) = rel_raw.strip_prefix("admin/") {
        return serve_admin_asset(name, headers).await;
    }
    let (rel, p) = if let Some(rest) = rel_raw.strip_prefix("plugins/") {
        let mut it = rest.splitn(2, '/');
        let id = it.next().unwrap_or("");
        let f = it.next().unwrap_or("");
        let Some(base) = st.plugins.asset_dir(id) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        let Some(p) = pagella_core::util::safe_join(&base, f) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        (format!("plugins/{id}/assets/{f}"), p)
    } else if let Some(rest) = rel_raw.strip_prefix("themes/") {
        // <slug>/<文件>：先在主题自身目录找，找不到再沿父主题目录链
        // （子主题继承父主题的 CSS / JS / 字体 / 图标等，无需复制）
        let Some((slug, file)) = rest.split_once('/') else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        let Some(p) = pagella_theme::resolve_theme_asset(&st.themes_dir, slug, file) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        (format!("themes/{rest}"), p)
    } else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(meta) = tokio::fs::metadata(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    if !meta.is_file() {
        return text_response(StatusCode::NOT_FOUND, "404");
    }
    // 文本类静态资源：按 Accept-Encoding 选 br / gzip / 原样，并带 Vary。
    // 预压缩的 woff2/png 等扩展名不在白名单内，原样直出。
    let ext = rel_raw.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let compressible = matches!(ext.as_str(), "css" | "js" | "mjs" | "json" | "svg" | "txt" | "html" | "htm" | "xml" | "map")
        && meta.len() >= 256;
    let ae = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("");
    let enc = if compressible { pick_encoding(ae) } else { "" };
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = format!("{rel}|{mtime_ns}|{}|{enc}", meta.len());
    let p2 = p.clone();
    let asset = share_cache()
        .try_get_with(key, async move {
            let bytes = tokio::fs::read(&p2).await.map_err(|e| e.to_string())?;
            let mut enc_used: &'static str = "";
            let body: Vec<u8> = if enc == "br" {
                let c = crate::cache::compress_br(&bytes, 5);
                if c.is_empty() {
                    bytes
                } else {
                    enc_used = "br";
                    c
                }
            } else if enc == "gzip" {
                let c = gzip_bytes(&bytes);
                if c.is_empty() {
                    bytes
                } else {
                    enc_used = "gzip";
                    c
                }
            } else {
                bytes
            };
            let etag = crate::cache::etag_of(&body);
            Ok::<Arc<ShareAsset>, String>(Arc::new(ShareAsset { enc: enc_used, body: Bytes::from(body), etag }))
        })
        .await;
    match asset {
        Ok(a) => asset_response(&a, &rel_raw, headers, query.split('&').any(|p| p.starts_with("v=") && p.len() > 2)),
        Err(_) => text_response(StatusCode::NOT_FOUND, "404"),
    }
}

/// 内嵌后台静态资源（不读盘）：按名字 + 版本号进缓存，同样做 br/gzip 与 ETag。
async fn serve_admin_asset(name: &str, headers: &HeaderMap) -> Response {
    let Some(bytes) = crate::builtin::admin_asset(name) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let ae = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("");
    let enc = pick_encoding(ae);
    let key = format!("admin/{name}|{}|{enc}", pagella_core::version::APP_VERSION);
    let asset = share_cache()
        .try_get_with(key, async move {
            let mut enc_used: &'static str = "";
            let body: Vec<u8> = if enc == "br" {
                let c = crate::cache::compress_br(bytes, 5);
                if c.is_empty() {
                    bytes.to_vec()
                } else {
                    enc_used = "br";
                    c
                }
            } else if enc == "gzip" {
                let c = gzip_bytes(bytes);
                if c.is_empty() {
                    bytes.to_vec()
                } else {
                    enc_used = "gzip";
                    c
                }
            } else {
                bytes.to_vec()
            };
            let etag = crate::cache::etag_of(&body);
            Ok::<Arc<ShareAsset>, String>(Arc::new(ShareAsset { enc: enc_used, body: Bytes::from(body), etag }))
        })
        .await;
    match asset {
        Ok(a) => asset_response(&a, name, headers, false),
        Err(_) => text_response(StatusCode::NOT_FOUND, "404"),
    }
}

fn asset_response(asset: &ShareAsset, ext_path: &str, headers: &HeaderMap, versioned: bool) -> Response {
    // 主题/插件资源带 A5 资源指纹（?v=<sha8>）时才可安全长缓存；未带指纹的裸 URL 仍走 1 小时回访。
    let cache_ctl = if versioned && (ext_path.starts_with("themes/") || ext_path.starts_with("plugins/")) {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600, stale-while-revalidate=604800"
    };
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|part| {
            let p = part.trim().trim_start_matches("W/").trim_matches('"');
            p == "*" || p == asset.etag.trim_matches('"')
        }) {
            let mut b = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &asset.etag)
                .header("x-content-type-options", "nosniff");
            b = b.header(header::CACHE_CONTROL, cache_ctl).header(header::VARY, "Accept-Encoding");
            let mut resp = b.body(Body::empty()).unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime_by_ext(ext_path))
        .header(header::CACHE_CONTROL, cache_ctl)
        .header(header::ETAG, &asset.etag)
        .header(header::VARY, "Accept-Encoding")
        .header("x-content-type-options", "nosniff");
    if !asset.enc.is_empty() {
        b = b.header(header::CONTENT_ENCODING, asset.enc);
    }
    let mut resp = b.body(Body::from(asset.body.clone())).unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

/// 解析 Accept-Encoding：仅在允许 q>0 时选 `br` / `gzip` / 不压缩。
fn pick_encoding(accept: &str) -> &'static str {
    let mut br = false;
    let mut gz = false;
    for part in accept.split(',') {
        let mut it = part.trim().split(';');
        let name = it.next().unwrap_or("").trim();
        let mut q = 1.0f32;
        for kv in it {
            let kv = kv.trim();
            if let Some(v) = kv.strip_prefix("q=") {
                q = v.trim().parse::<f32>().unwrap_or(0.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        if name.eq_ignore_ascii_case("br") {
            br = true;
        } else if name.eq_ignore_ascii_case("gzip") {
            gz = true;
        }
    }
    if br { "br" } else if gz { "gzip" } else { "" }
}

/// gzip 编码（动态直出兜底；br 不可用时）。
fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(data.len() / 2 + 32), flate2::Compression::new(6));
    if enc.write_all(data).is_err() {
        return Vec::new();
    }
    enc.finish().unwrap_or_default()
}

/// 进程内媒体资源（/media/*）：按 (相对路径, mtime, 字节数) 缓存小文件整文件 Bytes，
/// 命中后整文件与 Range 都免读盘；超过 MEDIA_CACHE_MAX_FILE 的文件不进缓存，仍走原读盘路径。
struct MediaAsset {
    body: Bytes,
}

const MEDIA_CACHE_MAX_FILE: u64 = 8 * 1024 * 1024;

fn media_cache() -> &'static moka::future::Cache<String, Arc<MediaAsset>> {
    static C: OnceLock<moka::future::Cache<String, Arc<MediaAsset>>> = OnceLock::new();
    C.get_or_init(|| {
        moka::future::Cache::builder()
            .weigher(|_k: &String, v: &Arc<MediaAsset>| -> u32 {
                (v.body.len() + 64).min(u32::MAX as usize) as u32
            })
            .max_capacity(64 * 1024 * 1024)
            .build()
    })
}

/// B1：按需派生图端点 `/media/derived/<rel>?w=&h=&mode=&anchor=&fm=&q=&s=`。
/// 必须携带宿主签名，未命中缓存时同步生成并写入 `data/derived/`。
async fn serve_derived_file(st: &Arc<AppState>, rel: &str, query: &str, headers: &HeaderMap) -> Response {
    let mut w = 0u32;
    let mut h = 0u32;
    let mut mode = "fit".to_string();
    let mut anchor = "center".to_string();
    let mut fm = "webp".to_string();
    let mut q = 80u32;
    let mut sig = String::new();
    for kv in query.split('&') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        let v = percent_decode(v);
        match k {
            "w" => w = v.trim().parse::<u32>().unwrap_or(0),
            "h" => h = v.trim().parse::<u32>().unwrap_or(0),
            "mode" => mode = if v.trim() == "fill" { "fill".into() } else { "fit".into() },
            "anchor" => anchor = v.trim().to_string(),
            "fm" => fm = v.trim().to_string(),
            "q" => q = v.trim().parse::<u32>().unwrap_or(80),
            "s" => sig = v.trim().to_string(),
            _ => {}
        }
    }
    if w > crate::media::DERIVED_MAX_DIM || h > crate::media::DERIVED_MAX_DIM {
        return text_response(StatusCode::BAD_REQUEST, "400");
    }
    if !matches!(anchor.as_str(), "center" | "top" | "bottom" | "left" | "right") {
        anchor = "center".to_string();
    }
    if !matches!(fm.as_str(), "webp" | "jpg" | "jpeg" | "png") {
        fm = "webp".to_string();
    }
    q = q.clamp(1, 100);
    let expect = crate::media::derived_sig(&st.cfg.security.secret_key, rel, w, h, &mode, &anchor, &fm, q);
    if sig != expect {
        return text_response(StatusCode::FORBIDDEN, "403");
    }
    let (ext, mime) = crate::media::derived_ext_mime(&fm);
    let cache_path = st.data_dir.join("derived").join(format!("{sig}.{ext}"));
    let st2 = st.clone();
    let rel2 = rel.to_string();
    let mode2 = mode.clone();
    let anchor2 = anchor.clone();
    let fm2 = fm.clone();
    let cp = cache_path.clone();
    let generated = tokio::task::spawn_blocking(move || {
        crate::media::render_derived(&st2, &rel2, w, h, &mode2, &anchor2, &fm2, q, &cp)
    })
    .await;
    let bytes = match generated {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => {
            tracing::warn!("派生图生成失败 {rel}：{e:#}");
            return text_response(StatusCode::NOT_FOUND, "404");
        }
        Err(_) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, "500"),
    };
    let etag = format!("\"{}\"", sig);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|x| x.trim().trim_matches('"') == sig) {
            let mut resp = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, bytes.len().to_string())
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::ETAG, &etag)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

/// 推进媒体资源缓存的异步维护（容量淘汰 / 过期回收），由全局维护任务周期调用。
/// 旧实现漏了这一句，媒体缓存的淘汰任务长期不跑，64MB 预算只进不出。
pub async fn maintain_media_cache() {
    media_cache().run_pending_tasks().await;
}

const MEDIA_CACHE_CTL: &str = "public, max-age=2592000, immutable";

async fn serve_media_file(st: &Arc<AppState>, rel: &str, headers: &HeaderMap, query: &str) -> Response {
    let rel = percent_decode(rel.trim_start_matches('/'));
    if let Some(drest) = rel.strip_prefix("derived/") {
        return serve_derived_file(st, drest, query, headers).await;
    }
    let Some(p) = crate::media::media_abs(&st.media_dir, &rel) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(meta) = tokio::fs::metadata(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    if !meta.is_file() {
        return text_response(StatusCode::NOT_FOUND, "404");
    }
    let total = meta.len();
    let mtime = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
    let mtime_secs = mtime.map(|d| d.as_secs()).unwrap_or(0);
    let mtime_ns = mtime.map(|d| d.as_nanos()).unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", total, mtime_secs);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|x| x.trim().trim_matches('"') == etag.trim_matches('"')) {
            let mut resp = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let ctype = mime_by_ext(&rel);
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| parse_range(r, total));

    // 小文件：整文件进进程内缓存（key 带 mtime/长度，改文件即失效），Range 从内存切片。
    if total <= MEDIA_CACHE_MAX_FILE {
        let key = format!("{rel}|{mtime_ns}|{total}");
        let p2 = p.clone();
        let asset = media_cache()
            .try_get_with(key, async move {
                let bytes = tokio::fs::read(&p2).await.map_err(|e| e.to_string())?;
                Ok::<Arc<MediaAsset>, String>(Arc::new(MediaAsset { body: Bytes::from(bytes) }))
            })
            .await;
        if let Ok(a) = asset {
            let mut b = if let Some((start, end)) = range {
                let len = end - start + 1;
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(a.body.slice(start as usize..=end as usize)))
                    .unwrap_or_else(|_| Response::new(Body::empty()))
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(a.body.clone()))
                    .unwrap_or_else(|_| Response::new(Body::empty()))
            };
            b.extensions_mut().insert(CacheStatus("bypass"));
            return b;
        }
    }

    // 大文件：沿用读盘 + 单区间 Range。
    if let Some((start, end)) = range {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        if let Ok(mut f) = tokio::fs::File::open(&p).await {
            let len = end - start + 1;
            let mut buf = vec![0u8; len as usize];
            if f.seek(std::io::SeekFrom::Start(start)).await.is_ok() && f.read_exact(&mut buf).await.is_ok() {
                let mut resp = Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(buf))
                    .unwrap_or_else(|_| Response::new(Body::empty()));
                resp.extensions_mut().insert(CacheStatus("bypass"));
                return resp;
            }
        }
    }
    let Ok(bytes) = tokio::fs::read(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
        .header(header::ETAG, &etag)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

/// `filter.comment` 插件的判定结果（字段都可省略）。
#[derive(Debug, Default, PartialEq)]
pub struct CommentVerdict {
    /// `allow`（默认）/ `review`（转待审）/ `reject`（拒绝提交）。
    pub action: Option<String>,
    /// 拒绝时展示给评论者的原因（最多 100 字符）。
    pub reason: Option<String>,
    /// 改写后的正文（可选）。
    pub text: Option<String>,
}

/// 解析 `filter.comment` 链的最终输出。约定为 JSON 对象：
/// `{"action": "allow|review|reject", "reason": "…", "text": "改写后的正文"}`；
/// 非对象或解析失败（如插件输出裸文本）按「不改写、放行」处理。
/// 无插件改写时 `out` 为原始入参 JSON（含 `text`，无 `action`/`reason`），
/// 取回的 `text` 即原文，语义等价于未修改。
pub fn comment_verdict(out: &str) -> CommentVerdict {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(out) else {
        return CommentVerdict::default();
    };
    let field = |k: &str| map.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    let action = field("action").map(|a| a.trim().to_ascii_lowercase());
    CommentVerdict { action, reason: field("reason"), text: field("text") }
}

/// 统计文本中的链接数。
fn count_links(text: &str) -> usize {
    let lower = text.to_ascii_lowercase();
    let mut n = 0usize;
    let mut idx = 0usize;
    while let Some(pos) = lower[idx..].find("http") {
        let abs = idx + pos;
        if lower[abs..].starts_with("http://") || lower[abs..].starts_with("https://") {
            n += 1;
        }
        idx = abs + 4;
        if idx >= lower.len() {
            break;
        }
    }
    n
}

/// 评论区变动会影响到的静态页：文章页本身 + 可能展示其评论数的列表页（首页/归档/年月/所属分类与标签第 1 页）。
/// 只列候选项，内容未变的页面由 `write_page` 比对跳过，不会重写/重压缩。
fn comment_static_paths(
    st: &AppState,
    content: &Content,
    metas: &[pagella_core::models::Meta],
    site: &crate::SiteOptions,
) -> Vec<String> {
    if !st.cfg.cache.static_pages {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let cat = render_public::first_category_slug(metas);
    out.push(render_public::permalink(content, site, cat));
    if content.r#type == "post" {
        out.push("/".to_string());
        out.push("/archives/".to_string());
        out.push("/tags/".to_string());
        let tz = site.tz();
        let y = pagella_core::util::fmt_local(content.created_at, tz, "%Y");
        let m = pagella_core::util::fmt_local(content.created_at, tz, "%m");
        out.push(format!("/archives/{y}/"));
        out.push(format!("/archives/{y}/{m}/"));
        for meta in metas {
            match meta.r#type.as_str() {
                "category" => out.push(format!("/category/{}/", meta.slug)),
                "tag" => out.push(format!("/tag/{}/", meta.slug)),
                _ => {}
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 评论提交/后台审核共用的文章信息（按内容 epoch 缓存）：同一篇文章的高频评论提交
/// 不再每请求读取整行正文/HTML 与分类关联，只做一次内存查表。
async fn comment_post_info(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    cid: i64,
) -> Option<Arc<CommentPostInfo>> {
    let epoch = site.epoch();
    {
        let g = st.comment_posts.read().unwrap_or_else(|e| e.into_inner());
        if g.0 == epoch {
            if let Some(v) = g.1.get(&cid) {
                return Some(v.clone());
            }
        }
    }
    let content = repo::content_by_id(&st.db, cid).await.ok().flatten()?;
    let metas = repo::rels_for_content(&st.db, cid).await.unwrap_or_default();
    let back = render_public::permalink(&content, site, render_public::first_category_slug(&metas));
    let info = Arc::new(CommentPostInfo {
        title: content.title.clone(),
        back,
        published: content.status == "publish",
        allow_comment: content.allow_comment != 0,
        static_paths: comment_static_paths(st, &content, &metas, site),
    });
    {
        let mut g = st.comment_posts.write().unwrap_or_else(|e| e.into_inner());
        if epoch >= g.0 {
            if epoch != g.0 {
                g.0 = epoch;
                g.1.clear();
            }
            if g.1.len() >= 8192 {
                g.1.clear();
            }
            g.1.insert(cid, info.clone());
        }
    }
    Some(info)
}

/// 后台评论变动（审核 / 删除）后的局部失效：与公开提交评论（`comment_post`）同口径——
/// 只让该内容页的 moka 缓存键失效，并把受影响的静态页入队攒 5 秒局部更新；
/// 不再 bump 全站 epoch / 全量重建。
pub async fn invalidate_after_comment_change(st: &Arc<AppState>, cid: i64) {
    st.bump_comment_ver(cid);
    let site = st.site_opts();
    match comment_post_info(st, &site, cid).await {
        Some(info) => st.schedule_static_paths(info.static_paths.iter().cloned()),
        None => st.spawn_static_rebuild(),
    }
}

/// 评论表单已知字段（0.8.1）：单遍解析，只对 8 个用到的字段做 percent 解码，
/// 键名不分配、不建 HashMap、未知字段直接跳过（原实现每请求建 HashMap + 十余次 String 分配）。
#[derive(Default)]
struct CommentForm {
    csrf_token: Option<String>,
    ts: Option<String>,
    hp: Option<String>,
    author: Option<String>,
    mail: Option<String>,
    url: Option<String>,
    text: Option<String>,
    parent: Option<String>,
}

impl CommentForm {
    fn parse(raw: &str) -> Self {
        let mut f = CommentForm::default();
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let slot = match k {
                "csrf_token" => &mut f.csrf_token,
                "_ts" => &mut f.ts,
                "_hp" => &mut f.hp,
                "author" => &mut f.author,
                "mail" => &mut f.mail,
                "url" => &mut f.url,
                "text" => &mut f.text,
                "parent" => &mut f.parent,
                _ => continue,
            };
            *slot = Some(percent_decode_plus(v));
        }
        f
    }
}

async fn comment_post(st: Arc<AppState>, req: Request, cid: i64) -> Response {
    // 公开评论表单体积极小：超限时按 Content-Length 直接拒绝并断开连接，
    // 不读取请求体、也不让 keep-alive 连接读缓冲被撑大后长期占用。
    const COMMENT_BODY_MAX: usize = 64 * 1024;
    let too_large = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n > COMMENT_BODY_MAX)
        .unwrap_or(false);
    if too_large {
        let mut resp = text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大");
        resp.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
        return resp;
    }
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let headers = parts.headers;
    let Ok(bytes) = axum::body::to_bytes(body, COMMENT_BODY_MAX).await else {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大");
    };
    let form = CommentForm::parse(&String::from_utf8_lossy(&bytes));

    // 1) CSRF
    let token = form.csrf_token.as_deref().unwrap_or("");
    if !verify_csrf_stateless(&st.cfg.security.secret_key, token, now()) {
        return text_response(StatusCode::FORBIDDEN, "CSRF 校验失败，请刷新页面后重试");
    }

    // 2) 内容校验（轻量缓存：标题 / 跳转地址 / 是否可评论 / 静态重建路径；不读整行正文）
    let site = st.site_opts();
    let Some(info) = comment_post_info(&st, &site, cid).await else {
        return text_response(StatusCode::NOT_FOUND, "文章不存在");
    };
    if !info.published || !info.allow_comment {
        return text_response(StatusCode::FORBIDDEN, "该文章不允许评论");
    }
    let back = &info.back;

    // 3) 蜜罐与时间戳
    let hp = form.hp.as_deref().map(|s| s.trim()).unwrap_or("");
    if !hp.is_empty() {
        return redirect(&back);
    }
    let ts = form.ts.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    let t = now();
    if ts == 0 || t - ts < 3 {
        return text_response(StatusCode::BAD_REQUEST, "提交过快，请稍候几秒再试");
    }
    if t - ts > 7 * 86400 {
        return text_response(StatusCode::BAD_REQUEST, "表单已过期，请刷新页面后重试");
    }

    // 4) 限频：评论间隔
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    let interval = site.int("comment_interval_sec", 30).max(0);
    if interval > 0 {
        if let Ok(Some(last)) = repo::last_comment_time_by_ip(&st.db, &ip).await {
            if t - last < interval {
                return text_response(StatusCode::TOO_MANY_REQUESTS, "评论太频繁，请稍后再试");
            }
        }
        if !st.rate_limit_with("comment:", &ip, 1, interval) {
            return text_response(StatusCode::TOO_MANY_REQUESTS, "评论太频繁，请稍后再试");
        }
    }

    // 5) 字段校验
    let mut author = form.author.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut mail = form.mail.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut url = form.url.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut text = form.text.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    // 5.5) 插件改写评论者信息（filter.comment_meta）：改写后仍走下列格式校验
    if st.plugins.has_hook("filter.comment_meta") {
        let parent_raw = form.parent.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        let meta_in = serde_json::json!({
            "post_id": cid, "parent_id": parent_raw,
            "author": author, "mail": mail, "url": url,
            "ip_prefix": ip, "user_agent": agent,
        })
        .to_string();
        let meta_out = st.plugins.run_filter("filter.comment_meta", &st.db, &meta_in).await;
        if meta_out != meta_in {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&meta_out) {
                if let Some(s) = v.get("author").and_then(|x| x.as_str()) {
                    author = s.trim().to_string();
                }
                if let Some(s) = v.get("mail").and_then(|x| x.as_str()) {
                    mail = s.trim().to_string();
                }
                if let Some(s) = v.get("url").and_then(|x| x.as_str()) {
                    url = s.trim().to_string();
                }
            }
        }
    }
    if author.is_empty() || author.chars().count() > 40 {
        return text_response(StatusCode::BAD_REQUEST, "称呼需为 1–40 个字符");
    }
    if mail.is_empty() || !mail.contains('@') || mail.len() > 120 || mail.contains(' ') {
        return text_response(StatusCode::BAD_REQUEST, "邮箱格式不正确");
    }
    if !url.is_empty() && (!(url.starts_with("http://") || url.starts_with("https://")) || url.len() > 200) {
        return text_response(StatusCode::BAD_REQUEST, "网址需以 http:// 或 https:// 开头且不超过 200 字符");
    }
    let text_len = text.chars().count();
    if text_len == 0 || text_len > 5000 {
        return text_response(StatusCode::BAD_REQUEST, "评论内容需为 1–5000 个字符");
    }
    // 6) 插件过滤评论文本（无插件挂该钩子时直接跳过，省一次插件引擎调度）
    if st.plugins.has_hook("filter.comment_text") {
        let ct_arg = serde_json::json!({"post_id": cid, "comment_id": 0, "text": text}).to_string();
        let ct_out = st.plugins.run_filter("filter.comment_text", &st.db, &ct_arg).await;
        text = pagella_plugin::filter_field(&ct_out, "text").unwrap_or(text);
    }

    // 7) 插件整条判定（filter.comment：反广告/反垃圾）：可改写 text，并可返回
    //    action = allow（默认）/ review（转待审）/ reject（拒绝提交，返回 400）。
    let mut plugin_review = false;
    if st.plugins.has_hook("filter.comment") {
        let arg = serde_json::json!({
            "post_id": cid,
            "comment_id": 0,
            "author": author,
            "mail": mail,
            "url": url,
            "text": text,
            "ip_prefix": ip,
            "user_agent": agent,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.comment", &st.db, &arg).await;
        let verdict = comment_verdict(&out);
        if let Some(t) = verdict.text {
            text = t.trim().to_string();
        }
        match verdict.action.as_deref() {
            Some("reject") => {
                let reason = verdict
                    .reason
                    .as_deref()
                    .map(|r| r.replace(['\r', '\n'], " ").trim().chars().take(100).collect::<String>())
                    .unwrap_or_default();
                let msg = if reason.is_empty() {
                    "评论未能提交：疑似广告或垃圾内容".to_string()
                } else {
                    format!("评论未能提交：{reason}")
                };
                return text_response(StatusCode::BAD_REQUEST, &msg);
            }
            Some("review") => plugin_review = true,
            _ => {}
        }
    }
    // 插件改写/过滤后的正文重新校验并统计链接数
    let text_len = text.chars().count();
    if text_len == 0 || text_len > 5000 {
        return text_response(StatusCode::BAD_REQUEST, "评论内容需为 1–5000 个字符");
    }
    let links = count_links(&text);
    let link_limit = site.int("comment_link_limit", 5).max(0) as usize;

    // 8) 父评论
    let mut parent_id = form.parent.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    if parent_id > 0 {
        match repo::comment_by_id(&st.db, parent_id).await {
            Ok(Some(p)) if p.cid == cid && p.status == "approved" => {}
            _ => parent_id = 0,
        }
    }

    // 9) 审核状态
    let need_review = site.bool("comment_need_review", false);
    let status = if need_review || plugin_review || links > link_limit { "waiting" } else { "approved" };
    let input = repo::CommentInput {
        cid,
        parent_id,
        author_id: 0,
        author: author.clone(),
        mail: mail.clone(),
        url: url.clone(),
        ip_prefix: ip.clone(),
        agent,
        text: text.clone(),
        status: status.to_string(),
    };
    // 交给组提交写者入库：并发提交自动合并为一个写事务（单写锁 / 单事务 / 单次提交），
    // 摊薄写锁与提交开销；低并发时与单条写入同延迟。comments_num 由批量函数在事务末尾刷新。
    let new_id = match st.submit_comment(input).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("评论入库失败: {e}");
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "评论提交失败");
        }
    };
    // 评论写路径不再 bump 全站 epoch / 全量重建：
    // 只让该内容页的 moka 键失效（comment_ver），受影响的静态页入队攒 5 秒局部更新（去重 + 单飞 + 独立线程）。
    st.bump_comment_ver(cid);
    st.schedule_static_paths(info.static_paths.iter().cloned());
    // 0.8.1：配置了 SMTP 时按 [mail] notify_admin / notify_commenter 发通知（失败只记日志）
    let pmail = if parent_id > 0 {
        repo::comment_by_id(&st.db, parent_id).await.ok().flatten().map(|p| p.mail)
    } else {
        None
    };
    crate::notify::comment_submitted(
        &st, &info.title, back, &author, &mail, &text, status, parent_id, pmail,
    )
    .await;
    if st.plugins.has_hook("action.comment.created") || st.plugins.has_hook("action.comment.approved") {
        let payload = serde_json::json!({
            "id": new_id,
            "post_id": cid,
            "cid": cid,
            "parent": parent_id,
            "author": author,
            "mail": mail,
            "url": url,
            "text": text,
            "status": status,
            "created_at": now(),
            "post_title": &info.title,
            "post_url": back,
        })
        .to_string();
        if st.plugins.has_hook("action.comment.created") {
            st.plugins
                .run_action("action.comment.created", &st.db, &payload)
                .await;
        }
        if status == "approved" && st.plugins.has_hook("action.comment.approved") {
            st.plugins
                .run_action("action.comment.approved", &st.db, &payload)
                .await;
        }
    }
    if status == "waiting" && st.plugins.has_hook("action.comment.status_changed") {
        let ev = serde_json::json!({"comment_id": new_id, "post_id": cid, "from": "none", "to": "waiting"});
        st.plugins.run_action("action.comment.status_changed", &st.db, &ev.to_string()).await;
    }
    if status == "approved" {
        redirect(&format!("{back}#comment-{new_id}"))
    } else {
        redirect(&format!("{back}?comment=waiting#respond"))
    }
}

/// 只用于测试：判断 Content 是否为文章。
pub fn is_post(c: &Content) -> bool {
    c.r#type == "post"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_counting() {
        assert_eq!(count_links("hello"), 0);
        assert_eq!(count_links("http://a.com https://b.com HTTP://C.COM"), 3);
        assert_eq!(count_links("httpfoo bar"), 0);
    }

    #[test]
    fn comment_verdict_parsing() {
        // 未命中插件：out 为原始入参 JSON → text 取回原文、无动作
        let raw = r#"{"post_id":1,"author":"a","mail":"a@b.c","url":"","text":"原文","ip_prefix":"0.0.0","user_agent":""}"#;
        let v = comment_verdict(raw);
        assert_eq!(v.action, None);
        assert_eq!(v.reason, None);
        assert_eq!(v.text.as_deref(), Some("原文"));

        // 拒绝 + 原因
        let v = comment_verdict(r#"{"action":" REJECT ","reason":"含广告链接","text":""}"#);
        assert_eq!(v.action.as_deref(), Some("reject"));
        assert_eq!(v.reason.as_deref(), Some("含广告链接"));
        assert_eq!(v.text.as_deref(), Some(""));

        // 转待审、仅改写文本、空对象、裸文本、非 JSON 均不误判
        assert_eq!(comment_verdict(r#"{"action":"review"}"#).action.as_deref(), Some("review"));
        let v = comment_verdict(r#"{"text":"改写后"}"#);
        assert_eq!((v.action, v.text.as_deref()), (None, Some("改写后")));
        assert_eq!(comment_verdict("{}"), CommentVerdict::default());
        assert_eq!(comment_verdict("纯文本回复"), CommentVerdict::default());
        assert_eq!(comment_verdict(""), CommentVerdict::default());
        assert_eq!(comment_verdict("[1,2]"), CommentVerdict::default());
    }
}
