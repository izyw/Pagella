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
        _ => render_public::page_cc(),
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
    
    cached_to_response_with_cc(&cached, &req, status, cc)
}


pub(crate) mod pages;
pub(crate) mod assets;
pub(crate) mod comments;

pub use assets::{maintain_media_cache, maintain_share_cache};
pub use comments::comment_verdict;
pub use comments::CommentVerdict;
pub(crate) use assets::serve_media_file;
pub(crate) use assets::serve_share_file;
pub(crate) use assets::serve_theme_sw;
pub(crate) use comments::comment_post;
pub(crate) use comments::invalidate_after_comment_change;
pub(crate) use pages::cached_to_response;
pub(crate) use pages::parse_search_facets;
pub(crate) use pages::redirect_target;
pub(crate) use pages::cached_to_response_with_cc;
pub(crate) use pages::serve_feed;
pub(crate) use pages::serve_robots;
pub(crate) use pages::serve_sitemap;

#[cfg(test)]
mod tests {
    use super::*;
    use super::comments::count_links;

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

