//! 公开站点渲染：路由解析、模板上下文、缓存键、Feed/Sitemap/Robots/Healthz。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use pagella_core::models::{Comment, Content, Meta, SearchHit, User};
use pagella_core::repo;
use pagella_core::util::{fmt_rfc3339, fmt_rss, ip_prefix, now, tz_parse};
use pagella_core::version::{APP_VERSION, RENDERER_VERSION};
use pagella_theme::ThemeRuntime;

use crate::cache::{CacheBucket, CacheOutcome, CachedResponse, KeyBuf, LIST_GROUP};
use crate::http_util::csp_with_nonce;
use crate::site_ext;
use crate::AppState;

// 公开 HTML 页（含 Tier 0 静态页，Nginx 模板需与此保持一致）：
// 60 秒内直接复用本地缓存（回访零请求）；过期后 600 秒内先用旧副本秒开、后台带 ETag 条件请求刷新。
const CC_PAGE_DEFAULT: &str = "public, max-age=60, stale-while-revalidate=600";
static CC_PAGE_OVERRIDE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 设置页面 HTML 的 Cache-Control（启动时按 `[cache] page_max_age_secs` 调用；0 → `no-cache`）。
pub fn set_page_cache_control(max_age_secs: u64) {
    let v = if max_age_secs == 0 {
        "no-cache".to_string()
    } else {
        format!("public, max-age={max_age_secs}, stale-while-revalidate=600")
    };
    let _ = CC_PAGE_OVERRIDE.set(v);
}

/// 页面 HTML 的 Cache-Control（默认 60 秒 + SWR 600；可用 `[cache] page_max_age_secs` 覆盖）。
pub fn page_cc() -> &'static str {
    CC_PAGE_OVERRIDE.get().map(String::as_str).unwrap_or(CC_PAGE_DEFAULT)
}
pub const CC_FEED: &str = "public, max-age=300";
/// 搜索词最大长度（字符）：超过直接 400 快速失败，不进渲染队列、不做 FTS/LIKE 查询。
pub const SEARCH_Q_MAX_CHARS: usize = 64;

mod context;
mod cards;
mod pipeline;
mod page;
mod query;
mod listing;
mod content;
mod feed;
mod site;

pub use context::*;
pub(crate) use cards::*;
pub use pipeline::*;
pub(crate) use page::*;
pub(crate) use query::*;
pub(crate) use listing::*;
pub use content::*;
pub use feed::*;
pub use site::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_parsing_and_canonical() {
        assert_eq!(Route::parse_path("/"), Some(Route::Home { page: 1 }));
        assert_eq!(Route::parse_path("/page/2/"), Some(Route::Home { page: 2 }));
        assert_eq!(
            Route::parse_path("/archives/2026/"),
            Some(Route::Year { year: 2026, page: 1 })
        );
        assert_eq!(
            Route::parse_path("/archives/2026/03/"),
            Some(Route::Month { year: 2026, month: 3, page: 1 })
        );
        assert_eq!(
            Route::parse_path("/archives/12/hello/"),
            Some(Route::PostById { id: 12, slug: Some("hello".into()) })
        );
        assert_eq!(
            Route::parse_path("/category/tech/page/2/"),
            Some(Route::Category { slug: "tech".into(), page: 2 })
        );
        assert_eq!(Route::parse_path("/hello/"), Some(Route::BySlug { slug: "hello".into() }));
        // 日期式 / 文件式 / 自定义多段路径统一落到 ByPath，由 path_index 解析为内容 id
        assert_eq!(
            Route::parse_path("/2026/03/hello/"),
            Some(Route::ByPath { path: "/2026/03/hello/".into(), id: 0 })
        );
        assert_eq!(
            Route::parse_path("/hello.html"),
            Some(Route::ByPath { path: "/hello.html".into(), id: 0 })
        );
        assert_eq!(
            Route::parse_path("/tech/hello.html"),
            Some(Route::ByPath { path: "/tech/hello.html".into(), id: 0 })
        );
        let bp = Route::parse_path("/2026/03/hello.html").unwrap();
        assert_eq!(bp.canonical_path(), "/2026/03/hello.html");
        assert!(bp.is_static_eligible() && bp.is_cacheable());
        let _ = &bp;
        assert_eq!(Route::parse_path("/robots.txt"), None);
        let r = Route::parse_path("/category/tech/page/2/").unwrap();
        assert_eq!(r.canonical_path(), "/category/tech/page/2/");
        assert!(Route::Home { page: 1 }.is_static_eligible());
        assert!(!Route::Home { page: 2 }.is_static_eligible());
        assert!(!Route::Search { q: "a".into(), page: 1, cat: String::new(), tag: String::new(), year: 0 }.is_static_eligible());
        assert!(Route::Month { year: 2026, month: 5, page: 1 }.is_static_eligible());
        assert_eq!(Route::Home { page: 2 }.canonical_path(), "/page/2/");
        assert_eq!(Route::Month { year: 2026, month: 3, page: 1 }.canonical_path(), "/archives/2026/03/");
    }

    #[test]
    fn toc_extraction_and_snippet_escaping() {
        let html = "<h1 id=\"a\">A</h1><h2 id=\"b\">B <em>c</em></h2><h3 id=\"d\">D</h3><h4 id=\"e\">E</h4>";
        let toc = extract_toc(html);
        assert_eq!(toc.len(), 2);
        assert_eq!(toc[0]["id"], "b");
        assert_eq!(toc[0]["text"], "B c");
        let site = crate::SiteOptions::default();
        let hit = SearchHit {
            anchor: String::new(),
            section: String::new(),
            id: 1,
            title: "t".into(),
            slug: "s".into(),
            created_at: 0,
            excerpt: String::new(),
            snippet: "<mark>x</mark><script>alert(1)</script>".into(),
            comments_num: 0,
        };
        let c = search_card(&hit, &site, "");
        let s = c["snippet_html"].as_str().unwrap();
        assert!(s.contains("<mark>x</mark>"));
        assert!(!s.contains("<script>"));
    }

    fn mk_content(id: i64, status: &str) -> Content {
        Content {
            id,
            title: format!("t{id}"),
            title_raw: format!("t{id}"),
            slug: format!("s{id}"),
            r#type: "post".to_string(),
            status: status.to_string(),
            author_id: 1,
            created_at: 100 + id,
            modified_at: 200 + id,
            text: String::new(),
            html: String::new(),
            html_hash: String::new(),
            excerpt: String::new(),
            comments_num: 0,
            views: 0,
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
            sticky: 0,
            lang: String::new(),
            translation_key: String::new(),
        }
    }

    /// related 批量拼装的顺序/过滤与旧逐个查一致：保序、跳过缺失与非 publish。
    #[test]
    fn ordered_published_preserves_order_and_filters() {
        let mut by_id: HashMap<i64, Content> = HashMap::new();
        by_id.insert(3, mk_content(3, "publish"));
        by_id.insert(1, mk_content(1, "publish"));
        by_id.insert(2, mk_content(2, "draft"));
        by_id.insert(5, mk_content(5, "publish"));
        // 4 缺失（已删除）、2 是草稿：应跳过；顺序按入参 [5,2,4,3,1]
        let ids = [5i64, 2, 4, 3, 1];
        let got: Vec<i64> = ordered_published_contents(&ids, &by_id).iter().map(|c| c.id).collect();
        assert_eq!(got, vec![5, 3, 1]);
        // 空输入 / 全缺失
        assert!(ordered_published_contents(&[], &by_id).is_empty());
        assert!(ordered_published_contents(&[9, 8], &by_id).is_empty());
        // 重复 id 保持出现次数（与旧循环逐条 push 的行为一致）
        let dup: Vec<i64> = ordered_published_contents(&[1, 1], &by_id).iter().map(|c| c.id).collect();
        assert_eq!(dup, vec![1, 1]);
    }
}
