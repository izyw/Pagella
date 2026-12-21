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

/// 公开路由（解析后的形态）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home { page: u32 },
    PostById { id: i64, slug: Option<String> },
    BySlug { slug: String },
    /// 任意内容路径（日期式 / `.html` 后缀 / 自定义链接 / 单段自定义路径）：按 path→id 索引反查。
    ByPath { path: String, id: i64 },
    Category { slug: String, page: u32 },
    Tag { slug: String, page: u32 },
    /// 作者归档（`/author/<slug>/`）。
    Author { slug: String, page: u32 },
    /// 自定义内容类型归档（`/<base>/`）。
    TypeArchive { kind: String, page: u32 },
    /// 自定义分类法术语归档（`/<base>/<slug>/`）。
    TaxTerm { tax: String, slug: String, page: u32 },
    /// 自定义内容类型单篇（`/<base>/<slug>/`）。
    Single { kind: String, slug: String },
    Archives { page: u32 },
    /// 全站标签云（`/tags/`；仅当主题提供 `tags.html` 模板时渲染）。
    Tags,
    Year { year: i32, page: u32 },
    Month { year: i32, month: u32, page: u32 },
    Search { q: String, page: u32, cat: String, tag: String, year: i32 },
    NotFound,
}

fn parse_page_no(s: &str) -> Option<u32> {
    let n: u32 = s.parse().ok()?;
    if n == 0 || n > 100_000 {
        return None;
    }
    Some(n)
}

impl Route {
    /// 把路径解析成路由；`/search` 的 q 由调用方另行注入。
    /// 0.8.1：零堆分配实现——不再为分段收集 `Vec<&str>`，按固定最多 5 段匹配。
    pub fn parse_path(path: &str) -> Option<Route> {
        let mut seg_buf = [""; 5];
        let mut n = 0usize;
        let mut overflow = false;
        for s in path.split('/').filter(|s| !s.is_empty()) {
            if n < seg_buf.len() {
                seg_buf[n] = s;
                n += 1;
            } else {
                overflow = true;
                break;
            }
        }
        if overflow {
            // 超过 5 段：走到默认分支（动态路径 / 自定义链接按原路径索引）
            return Some(Route::ByPath {
                path: path.to_string(),
                id: 0,
            });
        }
        let segs = &seg_buf[..n];
        let r = match segs {
            [] => Route::Home { page: 1 },
            ["feed"] | ["feed", "atom"] | ["sitemap.xml"] | ["robots.txt"] | ["healthz"] => return None,
            ["page", n] => Route::Home {
                page: parse_page_no(n)?,
            },
            ["search"] => Route::Search {
                q: String::new(),
                page: 1,
                cat: String::new(),
                tag: String::new(),
                year: 0,
            },
            ["category", slug] => Route::Category {
                slug: (*slug).to_string(),
                page: 1,
            },
            ["category", slug, "page", n] => Route::Category {
                slug: (*slug).to_string(),
                page: parse_page_no(n)?,
            },
            ["tag", slug] => Route::Tag {
                slug: (*slug).to_string(),
                page: 1,
            },
            ["tag", slug, "page", n] => Route::Tag {
                slug: (*slug).to_string(),
                page: parse_page_no(n)?,
            },
            ["author", slug] => Route::Author {
                slug: (*slug).to_string(),
                page: 1,
            },
            ["author", slug, "page", n] => Route::Author {
                slug: (*slug).to_string(),
                page: parse_page_no(n)?,
            },
            ["tags"] => Route::Tags,
            ["archives"] => Route::Archives { page: 1 },
            ["archives", "page", n] => Route::Archives {
                page: parse_page_no(n)?,
            },
            ["archives", a] => {
                if let Some(y) = parse_year(a) {
                    Route::Year { year: y, page: 1 }
                } else {
                    Route::PostById {
                        id: a.parse::<i64>().ok()?,
                        slug: None,
                    }
                }
            }
            ["archives", a, "page", n] => Route::Year {
                year: parse_year(a)?,
                page: parse_page_no(n)?,
            },
            ["archives", a, b] => {
                if let (Some(y), Some(m)) = (parse_year(a), b.parse::<u32>().ok()) {
                    if (1..=12).contains(&m) {
                        Route::Month {
                            year: y,
                            month: m,
                            page: 1,
                        }
                    } else {
                        return Some(Route::NotFound);
                    }
                } else {
                    Route::PostById {
                        id: a.parse::<i64>().ok()?,
                        slug: Some((*b).to_string()),
                    }
                }
            }
            ["archives", a, b, "page", n] => {
                let y = parse_year(a)?;
                let m: u32 = b.parse().ok()?;
                if !(1..=12).contains(&m) {
                    return Some(Route::NotFound);
                }
                Route::Month {
                    year: y,
                    month: m,
                    page: parse_page_no(n)?,
                }
            }
            [slug] => {
                if slug.contains('.') {
                    Route::ByPath {
                        path: path.to_string(),
                        id: 0,
                    }
                } else {
                    Route::BySlug {
                        slug: (*slug).to_string(),
                    }
                }
            }
            _ => Route::ByPath {
                path: path.to_string(),
                id: 0,
            },
        };
        Some(r)
    }

    /// 规范路径直接写入目标缓冲（热路径缓存键构造复用同一缓冲，不再先分配临时 String）。
    pub fn write_canonical_path(&self, out: &mut impl std::fmt::Write) -> std::fmt::Result {
        let page_into = |out: &mut dyn std::fmt::Write, base: &str, page: u32| -> std::fmt::Result {
            if page <= 1 {
                out.write_str(base)
            } else {
                write!(out, "{base}page/{page}/")
            }
        };
        match self {
            Route::Home { page } => {
                if *page <= 1 {
                    out.write_str("/")
                } else {
                    write!(out, "/page/{page}/")
                }
            }
            Route::PostById { id, slug } => match slug {
                Some(s) => write!(out, "/archives/{id}/{s}/"),
                None => write!(out, "/archives/{id}/"),
            },
            Route::BySlug { slug } => write!(out, "/{slug}/"),
            Route::ByPath { path, .. } => out.write_str(path),
            Route::Category { slug, page } => {
                if *page <= 1 {
                    write!(out, "/category/{slug}/")
                } else {
                    write!(out, "/category/{slug}/page/{page}/")
                }
            }
            Route::Tag { slug, page } => {
                if *page <= 1 {
                    write!(out, "/tag/{slug}/")
                } else {
                    write!(out, "/tag/{slug}/page/{page}/")
                }
            }
            Route::Author { slug, page } => {
                if *page <= 1 {
                    write!(out, "/author/{slug}/")
                } else {
                    write!(out, "/author/{slug}/page/{page}/")
                }
            }
            Route::TypeArchive { kind, page } => {
                let base = site_ext::type_base(kind).unwrap_or_else(|| kind.clone());
                page_into(out, &format!("/{base}/"), *page)
            }
            Route::TaxTerm { tax, slug, page } => {
                page_into(out, &format!("/{}/{slug}/", site_ext::tax_base(tax)), *page)
            }
            Route::Single { kind, slug } => {
                let base = site_ext::type_base(kind).unwrap_or_else(|| kind.clone());
                write!(out, "/{base}/{slug}/")
            }
            Route::Tags => out.write_str("/tags/"),
            Route::Archives { page } => {
                if *page <= 1 {
                    out.write_str("/archives/")
                } else {
                    write!(out, "/archives/page/{page}/")
                }
            }
            Route::Year { year, page } => {
                if *page <= 1 {
                    write!(out, "/archives/{year}/")
                } else {
                    write!(out, "/archives/{year}/page/{page}/")
                }
            }
            Route::Month { year, month, page } => {
                if *page <= 1 {
                    write!(out, "/archives/{year}/{month:02}/")
                } else {
                    write!(out, "/archives/{year}/{month:02}/page/{page}/")
                }
            }
            Route::Search { .. } => out.write_str("/search"),
            Route::NotFound => out.write_str("/__404"),
        }
    }

    /// 规范路径（缓存键与静态落盘路径共用，不含 query）。
    pub fn canonical_path(&self) -> String {
        let mut s = String::new();
        let _ = self.write_canonical_path(&mut s);
        s
    }

    /// Tier 0 落盘集合：文章页 / 独立页面 / `/` / 分类 / 标签 / 归档第 1 页。
    pub fn is_static_eligible(&self) -> bool {
        match self {
            Route::Home { page } => *page <= 1,
            Route::PostById { .. } | Route::BySlug { .. } | Route::ByPath { .. } => true,
            Route::Category { page, .. }
            | Route::Tag { page, .. }
            | Route::Author { page, .. }
            | Route::TypeArchive { page, .. }
            | Route::TaxTerm { page, .. } => *page <= 1,
            Route::Single { .. } => true,
            Route::Tags => true,
            Route::Archives { page } | Route::Year { page, .. } | Route::Month { page, .. } => {
                *page <= 1
            }
            Route::Search { .. } | Route::NotFound => false,
        }
    }

    /// 是否进 moka 缓存（search 为 no-store，不进）。
    /// 404 也进缓存：所有未命中路径的 `NotFound` 共享同一个缓存键（`/__404`），
    /// 第一次渲染后其余唯一 404 路径直接命中，不再逐个进入渲染闸门。
    pub fn is_cacheable(&self) -> bool {
        !matches!(self, Route::Search { .. })
    }
}

/// 插件注册的 URL 基础段 → 动态路由（静态路径规则解析之后调用）：
/// `/<base>/` → 类型归档；`/<base>/page/N/` → 类型归档分页；`/<base>/<slug>/` → 自定义类型单篇；
/// 自定义分类法：`/<base>/<slug>/` 与 `/<base>/<slug>/page/N/` → 术语归档。
pub fn resolve_registered_route(route: Route) -> Route {
    match route {
        Route::BySlug { slug } => match site_ext::type_by_base(&slug) {
            Some(t) => Route::TypeArchive { kind: t.name, page: 1 },
            None => Route::BySlug { slug },
        },
        Route::ByPath { path, .. } => {
            let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
            let dynamic = match segs.as_slice() {
                [base, "page", n] => site_ext::type_by_base(base)
                    .and_then(|t| parse_page_no(n).map(|p| Route::TypeArchive { kind: t.name, page: p })),
                [base, slug] => {
                    if let Some(t) = site_ext::type_by_base(base) {
                        Some(Route::Single { kind: t.name, slug: (*slug).to_string() })
                    } else {
                        site_ext::tax_by_base(base).map(|t| Route::TaxTerm {
                            tax: t.name,
                            slug: (*slug).to_string(),
                            page: 1,
                        })
                    }
                }
                [base, slug, "page", n] => site_ext::tax_by_base(base).and_then(|t| {
                    parse_page_no(n).map(|p| Route::TaxTerm {
                        tax: t.name,
                        slug: (*slug).to_string(),
                        page: p,
                    })
                }),
                _ => None,
            };
            dynamic.unwrap_or(Route::ByPath { path, id: 0 })
        }
        other => other,
    }
}

fn parse_year(s: &str) -> Option<i32> {
    if s.len() == 4 && s.chars().all(|c| c.is_ascii_digit()) {
        let y: i32 = s.parse().ok()?;
        if (1970..=2999).contains(&y) {
            return Some(y);
        }
    }
    None
}


/// 渲染上下文（非缓存部分）。令牌与主题时区用 `Arc<str>`：热路径按引用计数克隆，不做字符串分配。
pub struct RenderCtx {
    pub nonce: Arc<str>,
    pub csrf_token: Arc<str>,
    pub tz: Arc<str>,
    pub user: Option<User>,
    pub count_view: bool,
    /// 是否需要生成响应用的 br 压缩体：动态请求页需要；静态重建只用 `body_raw` 写盘
    /// （落盘 `.br` 由 `write_page` 以 q=11 单独压缩），渲染时再压一遍 q=4 纯属浪费 CPU。
    pub br: bool,
    /// 模板变量 `now_ts`（评论表单 `_ts` 隐藏域，防「提交过快/表单过期」）：动态页为渲染时刻；
    /// 静态页按天取整（见 `for_static`），使同一天内重复重建产物逐字节一致、ETag 稳定。
    pub now_ts: i64,
}

impl RenderCtx {
    pub fn anonymous(nonce: Arc<str>, csrf_token: Arc<str>, tz: Arc<str>) -> Self {
        // 与静态页同口径：按天取整再回退 60 秒（满足 `t - now_ts >= 3` 且在 7 天有效期内），
        // 使匿名页同一天内重复渲染字节一致、ETag 稳定，跨 5 秒缓存桶也不抖动。
        let t = now();
        RenderCtx {
            nonce,
            csrf_token,
            tz,
            user: None,
            count_view: true,
            br: true,
            now_ts: t - t.rem_euclid(86400) - 60,
        }
    }

    pub fn for_static(_url_path: &str, tz: &str, csrf_token: &str, nonce: &str) -> Self {
        let t = now();
        // 当天 00:00 UTC 再回退 60 秒：既有 now_ts 在 7 天有效期内、又满足 t - now_ts >= 3（不被判「提交过快」），
        // 且同一天内多次重建值不变（写盘比对可跳过未变页、ETag 不随重建抖动）。
        let now_ts = t - t.rem_euclid(86400) - 60;
        RenderCtx {
            nonce: Arc::from(nonce),
            csrf_token: Arc::from(csrf_token),
            tz: Arc::from(tz),
            user: None,
            count_view: false,
            br: false,
            now_ts,
        }
    }
}

/// 取内容的首个分类 slug（用于 `{category}` 变量；无分类时为空串，模板渲染成 `uncategorized`）。
pub fn first_category_slug(metas: &[Meta]) -> &str {
    metas
        .iter()
        .find(|m| m.r#type == "category")
        .map(|m| m.slug.as_str())
        .unwrap_or("")
}

/// 文章/页面永久链接：自定义链接（`url_path`）优先；页面固定 `/{slug}/`；文章按 `permalink_pattern` 模板渲染。
pub fn permalink(c: &Content, site: &crate::SiteOptions, category_slug: &str) -> String {
    // 自定义内容类型（插件注册）：无自定义链接时固定 `/<base>/<slug>/`
    if c.r#type != "post" && c.r#type != "page" && c.url_path.trim().is_empty() {
        let base = site_ext::type_base(&c.r#type).unwrap_or_else(|| c.r#type.clone());
        return format!("/{}/{}/", base, c.slug.trim_matches('/'));
    }
    // 0.8.1：时区与链接模板用选项快照预解析字段，列表页每张卡片不再重复 tz_parse 与 HashMap 查找。
    let tz = site.tz();
    let spec = pagella_core::permalink::LinkSpec {
        id: c.id,
        r#type: &c.r#type,
        slug: &c.slug,
        url_path: &c.url_path,
        created_at: c.created_at,
    };
    pagella_core::permalink::permalink(&spec, site.permalink_pattern(), tz, category_slug)
}

/// 构建「有效访问路径 → 内容 id」索引（仅已发布内容；同路径先到先得，列表按时间倒序）。
pub async fn build_path_index(st: &AppState) -> HashMap<String, i64> {
    let site = st.site_opts();
    let contents = match repo::all_published_for_static(&st.db).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("构建链接索引失败：{e:#}");
            return HashMap::new();
        }
    };
    let ids: Vec<i64> = contents.iter().map(|c| c.id).collect();
    let cats = repo::first_category_slugs(&st.db, &ids).await.unwrap_or_default();
    let mut map = HashMap::with_capacity(contents.len());
    for c in &contents {
        let cat = cats.get(&c.id).map(String::as_str).unwrap_or("");
        map.entry(permalink(c, &site, cat)).or_insert(c.id);
    }
    map
}

fn meta_url(m: &Meta) -> String {
    site_ext::term_url(m)
}

pub fn meta_json(m: &Meta) -> Value {
    json!({
        "id": m.id,
        "name": m.name,
        "slug": m.slug,
        "type": m.r#type,
        "description": m.description,
        "count": m.count,
        "parent_id": m.parent_id,
        "url": meta_url(m),
    })
}

/// 供站点扩展模块使用的公开包装。
pub fn meta_json_pub(m: &Meta) -> Value {
    meta_json(m)
}

/// 卡片（列表项）。除规范字段外，同时提供 WordPress / Typecho 常见字段别名
/// （`ID`/`cid`/`post_title`/`post_name`/`permalink`/`post_date`/`comment_count`/`commentsNum`/`categories`/`tags`），
/// 便于移植主题时少改字段名。
fn card(c: &Content, metas: &[Meta], site: &crate::SiteOptions) -> Value {
    let url = permalink(c, site, first_category_slug(metas));
    let cats: Vec<Value> = metas
        .iter()
        .filter(|m| m.r#type == "category")
        .map(meta_json)
        .collect();
    let tags: Vec<Value> = metas
        .iter()
        .filter(|m| m.r#type == "tag")
        .map(meta_json)
        .collect();
    json!({
        "id": c.id,
        "ID": c.id,
        "cid": c.id,
        "type": c.r#type,
        "title": c.title,
        "post_title": c.title,
        "slug": c.slug,
        "post_name": c.slug,
        "url": url,
        "permalink": url,
        "created_at": c.created_at,
        "post_date": c.created_at,
        "modified_at": c.modified_at,
        "excerpt": c.excerpt,
        "post_excerpt": c.excerpt,
        "comments_num": c.comments_num,
        "comment_count": c.comments_num,
        "commentsNum": c.comments_num,
        "views": c.views,
        "sticky": c.sticky != 0,
        "allow_comment": c.allow_comment != 0,
        "word_count": crate::site_ext::count_words(&c.text),
        "metas": metas.iter().map(meta_json).collect::<Vec<_>>(),
        "categories": cats,
        "tags": tags,
    })
}

/// 为列表卡片批量补充封面（`cover` / `cover_url`）：一次 IN 查询取齐媒体路径，避免逐卡查库。
/// `card()` 是同步热路径，本身不查库；所有列表出口在拿到卡片数组后调用本函数。
async fn attach_card_covers(
    st: &AppState,
    cards: &mut [Value],
    posts: &[Content],
    site: &crate::SiteOptions,
) {
    if cards.is_empty() {
        return;
    }
    let ids: Vec<i64> = posts
        .iter()
        .filter_map(|p| p.cover_media_id.filter(|i| *i > 0))
        .collect();
    let media = repo::media_paths_by_ids(&st.db, &ids).await.unwrap_or_default();
    let base = site.site_url_trimmed();
    for (cardv, p) in cards.iter_mut().zip(posts.iter()) {
        let Some(obj) = cardv.as_object_mut() else { continue };
        if let Some(mid) = p.cover_media_id.filter(|i| *i > 0) {
            if let Some(path) = media.get(&mid) {
                obj.insert("cover".into(), json!(format!("/media/{path}")));
                obj.insert("cover_url".into(), json!(format!("{base}/media/{path}")));
            }
        }
    }
}

fn pagination(page: u32, per_page: i64, total: i64, base: &str, query_suffix: &str) -> Value {
    let per = per_page.max(1);
    let total_pages = ((total + per - 1) / per).max(1) as u32;
    let url_for = |p: u32| -> String {
        let mut u = if p <= 1 {
            base.to_string()
        } else {
            format!("{}page/{p}/", base)
        };
        if !query_suffix.is_empty() {
            u.push('?');
            u.push_str(query_suffix);
        }
        u
    };
    let mut items: Vec<Value> = Vec::new();
    let start = page.saturating_sub(2).max(1);
    let end = (start + 4).min(total_pages);
    for p in start..=end {
        items.push(json!({"n": p, "url": url_for(p), "current": p == page}));
    }
    json!({
        "page": page,
        "total_pages": total_pages,
        "total": total,
        "base": base,
        "first_url": url_for(1),
        "last_url": url_for(total_pages),
        "prev_url": if page > 1 { Some(url_for(page - 1)) } else { None::<String> },
        "next_url": if page < total_pages { Some(url_for(page + 1)) } else { None::<String> },
        "items": items,
    })
}

/// 取名字首字（英文首字母大写），空串落回 fallback；用于纸墨印章。
fn initial_of(s: &str, fallback: &str) -> String {
    match s.trim().chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => fallback.to_string(),
    }
}


/// 插件 `filter.head` / `filter.footer` 返回值 → 注入 HTML。
/// 约定返回 `{"html": "..."}`；也兼容直接返回 HTML 字符串。未挂钩子（原样返回）时为空串。
fn plugin_inject(out: &str, input: &str) -> String {
    if out == input || out.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(out) {
        Ok(Value::Object(map)) => map
            .get("html")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        Ok(Value::String(s)) => s,
        _ => out.to_string(),
    }
}

/// 给 `page` 补上 canonical/description 与 WordPress 风格条件标签（is_home/is_post/…）。
fn enrich_page(mut page: Value, site_url: &str, site_desc: &str) -> Value {
    if let Some(obj) = page.as_object_mut() {
        let kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let base_url = obj
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("/")
            .to_string();
        obj.insert("canonical".into(), json!(format!("{site_url}{base_url}")));
        if obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            obj.insert("description".into(), json!(site_desc));
        }
        obj.insert("is_home".into(), json!(kind == "home"));
        obj.insert("is_post".into(), json!(kind == "post"));
        obj.insert("is_page".into(), json!(kind == "page"));
        obj.insert("is_category".into(), json!(kind == "category"));
        obj.insert("is_tag".into(), json!(kind == "tag"));
        obj.insert("is_author".into(), json!(kind == "author"));
        obj.insert("is_search".into(), json!(kind == "search"));
        obj.insert(
            "is_archive".into(),
            json!(matches!(kind.as_str(), "archives" | "year" | "month" | "category" | "tag")),
        );
        obj.insert("is_404".into(), json!(kind == "404"));
    }
    page
}

fn flatten_comments(mut list: Vec<Comment>, content_author_id: i64) -> Vec<Value> {
    // 计算深度（按 parent 链；防御环）
    let parents: HashMap<i64, i64> = list.iter().map(|c| (c.id, c.parent_id)).collect();
    list.sort_by_key(|c| (c.created_at, c.id));
    let mut out = Vec::with_capacity(list.len());
    for c in &list {
        let mut depth = 0u32;
        let mut cur = c.parent_id;
        while cur != 0 && depth < 8 {
            depth += 1;
            match parents.get(&cur) {
                Some(p) => cur = *p,
                None => break,
            }
        }
        let is_author = c.author_id != 0 && content_author_id != 0 && c.author_id == content_author_id;
        out.push(json!({
            "id": c.id,
            "parent": c.parent_id,
            "depth": depth,
            "author": c.author,
            "initial": initial_of(&c.author, "客"),
            "url": c.url,
            "text": c.text,
            "created_at": c.created_at,
            "is_author": is_author,
        }));
    }
    out
}

/// 路由所属缓存桶（`/healthz` 分桶统计口径）：
/// 列表页（首页/分类/标签/作者/类型归档/术语归档/归档）→ `List`；
/// 其余（文章/页面/自定义类型单篇/404）→ `Post`；搜索走独立缓存（`Search`）。
pub fn route_cache_bucket(route: &Route) -> CacheBucket {
    match route {
        Route::Home { .. }
        | Route::Category { .. }
        | Route::Tag { .. }
        | Route::Author { .. }
        | Route::TypeArchive { .. }
        | Route::TaxTerm { .. }
        | Route::Tags
        | Route::Archives { .. }
        | Route::Year { .. }
        | Route::Month { .. } => CacheBucket::List,
        _ => CacheBucket::Post,
    }
}

/// 写缓存键的版本后缀并返回该键登记的失效组（内容页=内容 id；列表/单篇/404 共用 `LIST_GROUP`=0）：
/// - 内容页：`c{评论版本}`（按该内容 2 秒去抖；版本推进时主动失效旧键）；
/// - 列表页：`l{列表版本}`（评论写入 / 浏览计数落盘后 2 秒去抖递增；版本推进时清空列表缓存，
///   取代 0.8.1 的 `l{now()/5}` 时间桶——低频站列表页不再每 5 秒换键、命中率不再恒为 0）；
/// - 其它（404、按 slug 的自定义单篇等）：固定 `c0`（随列表版本推进一并失效）。
fn write_cache_variant(st: &AppState, route: &Route, out: &mut impl std::fmt::Write) -> i64 {
    match route {
        Route::ByPath { id, .. } | Route::PostById { id, .. } if *id > 0 => {
            let _ = write!(out, "c{}", st.comment_ver(*id));
            *id
        }
        Route::Home { .. }
        | Route::Category { .. }
        | Route::Tag { .. }
        | Route::Author { .. }
        | Route::TypeArchive { .. }
        | Route::TaxTerm { .. }
        | Route::Tags
        | Route::Archives { .. }
        | Route::Year { .. }
        | Route::Month { .. } => {
            let _ = write!(out, "l{}", st.list_cache_ver());
            LIST_GROUP
        }
        _ => {
            let _ = out.write_str("c0");
            LIST_GROUP
        }
    }
}

fn note_cache_stat(st: &AppState, bucket: CacheBucket, outcome: CacheOutcome) -> &'static str {
    st.cache.stats().note(bucket, outcome)
}

/// 渲染一个公开路由（命中缓存则直接返回 `Arc<CachedResponse>`，零深拷贝）。
/// 搜索走独立结果缓存（容量淘汰、随 epoch 失效 + br，0.8.2 起无固定 TTL）。
pub async fn render_route(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    render_route_inner(st, route, Some(rc), allow_cache).await
}

/// 匿名公开页入口：缓存命中路径不提前构造 nonce/CSRF/时区与 `RenderCtx`，
/// 只有真正未命中需要渲染时才派生（按天令牌 + 时区快照）。
pub async fn render_route_anon(
    st: &Arc<AppState>,
    route: &Route,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    render_route_inner(st, route, None, allow_cache).await
}

fn clone_render_ctx(rc: &RenderCtx) -> RenderCtx {
    RenderCtx {
        nonce: rc.nonce.clone(),
        csrf_token: rc.csrf_token.clone(),
        tz: rc.tz.clone(),
        user: rc.user.clone(),
        count_view: rc.count_view,
        br: rc.br,
        now_ts: rc.now_ts,
    }
}

async fn render_route_inner(
    st: &Arc<AppState>,
    route: &Route,
    rc: Option<&RenderCtx>,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    // 搜索词统计：只在搜索页实际走到渲染时累计（缓存命中 / 静态页不重复计），用于后台「搜索热词」。
    if let Route::Search { q, .. } = route {
        let _ = repo::search_stats_record(&st.db, q).await;
    }
    if allow_cache && st.cfg.cache.html_cache {
        // 0.8.1：缓存键直接写入栈上 KeyBuf（常见键不分配堆内存）；先 `peek` 查一次，
        // 命中立即返回，不再克隆 Route / RenderCtx / AppState 或构造单飞闭包。
        let mut kb = KeyBuf::new();
        if let Route::Search { q, page, cat, tag, year, .. } = route {
            let qn = q.trim();
            let qv = if st.plugins.has_hook("filter.query_args") {
                query_variant(st, route).await
            } else {
                String::new()
            };
            st.with_site(|site| {
                let _ = write!(
                    kb,
                    "s:{}:{}:{}:{}:{}:{}{}:{}:{}:{}",
                    site.epoch(),
                    RENDERER_VERSION,
                    site.theme_str(),
                    page,
                    qn.chars().count(),
                    qn,
                    qv,
                    cat,
                    tag,
                    year
                );
            });
            if let Some(res) = st.cache.peek_search(kb.as_str()).await {
                let status = note_cache_stat(st, CacheBucket::Search, CacheOutcome::Hit);
                return Ok((res, status));
            }
            let rc2 = match rc {
                Some(r) => clone_render_ctx(r),
                None => crate::public::anonymous_render_ctx(st),
            };
            let st2 = st.clone();
            let route2 = route.clone();
            let (res, outcome) = st
                .cache
                .get_or_try_search(kb.as_str(), || async move {
                    let st3 = st2.clone();
                    render_uncached(&st3, &route2, &rc2, true)
                        .await
                        .map_err(|e| format!("{e:#}"))
                })
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let status = note_cache_stat(st, CacheBucket::Search, outcome);
            return Ok((res, status));
        }
        if route.is_cacheable() {
            let bucket = route_cache_bucket(route);
            let prefix = if bucket == CacheBucket::List { 'l' } else { 'p' };
            st.with_site(|site| {
                let _ = write!(kb, "{prefix}:{}:{}:{}:", site.epoch(), RENDERER_VERSION, site.theme_str());
            });
            let _ = route.write_canonical_path(&mut kb);
            let _ = kb.write_str(":-:");
            let group = write_cache_variant(st, route, &mut kb);
            if st.plugins.has_hook("filter.query_args") {
                let qv = query_variant(st, route).await;
                let _ = kb.write_str(&qv);
            }
            if let Some(res) = st.cache.peek(kb.as_str()).await {
                let status = note_cache_stat(st, bucket, CacheOutcome::Hit);
                return Ok((res, status));
            }
            let rc2 = match rc {
                Some(r) => clone_render_ctx(r),
                None => crate::public::anonymous_render_ctx(st),
            };
            let st2 = st.clone();
            let route2 = route.clone();
            let (res, outcome) = st
                .cache
                .get_or_try(kb.as_str(), || async move {
                    let st3 = st2.clone();
                    render_uncached(&st3, &route2, &rc2, true)
                        .await
                        .map_err(|e| format!("{e:#}"))
                })
                .await
                .map_err(|e| anyhow!("{e}"))?;
            if outcome != CacheOutcome::Hit {
                // 新条目登记到失效组：版本推进时精确移除旧键（0.8.2；未命中的等待者不重复登记）。
                st.cache.register_key(group, kb.as_str());
            }
            let status = note_cache_stat(st, bucket, outcome);
            return Ok((res, status));
        }
    }
    let rc_owned;
    let rc_ref: &RenderCtx = match rc {
        Some(r) => r,
        None => {
            rc_owned = crate::public::anonymous_render_ctx(st);
            &rc_owned
        }
    };
    let c = render_uncached(st, route, rc_ref, allow_cache).await?;
    st.cache
        .stats()
        .bypass
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok((Arc::new(c), "bypass"))
}

/// 缓存未命中统一入口：匿名静态候选页若落盘文件缺失，交给独立静态重建线程补建，
/// 绝不在 HTTP 请求线程同步写文件/做 q=11 压缩（0.6.4 压测中这是高并发卡顿数秒的直接原因）。
/// `use_permit`：请求路径的渲染受 `render_sem` 并发闸门约束；静态重建（`allow_cache=false`）
/// 只在独立 `pagella-static` 单线程里串行执行，天然单并发，不再占用请求渲染的并发预算。
async fn render_uncached(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    use_permit: bool,
) -> Result<CachedResponse> {
    // 限制同时进行的动态渲染/压缩数量：600 并发缓存未命中时避免内存随并发线性膨胀。
    let _permit = if use_permit {
        Some(
            st.render_sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| anyhow!("渲染并发闸门已关闭"))?,
        )
    } else {
        None
    };
    let mut c = render_uncached_core(st, route, rc).await?;
    // filter.page：整页 HTML 渲染后、进缓存与静态落盘之前的统一出口（仅 text/html 公开页）
    if c.content_type.starts_with("text/html") && st.plugins.has_hook("filter.page") {
        let page_type = page_type_for(st, route).await;
        let html = String::from_utf8_lossy(&c.body_raw).to_string();
        let input = json!({
            "page_type": page_type,
            "url": route.canonical_path(),
            "status": c.status,
            "html": html,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.page", &st.db, &input).await;
        if out != input {
            if let Some(new_html) = pagella_plugin::filter_field(&out, "html") {
                if new_html != html && new_html.len() <= 2 * 1024 * 1024 {
                    c = CachedResponse::rebuild_body(c.status, &c.content_type, new_html, c.headers.clone(), rc.br && st.cfg.cache.static_br);
                }
            }
        }
    }
    let probe = route.canonical_path();
    if rc.count_view
        && c.status == 200
        && route.is_static_eligible()
        && st.cfg.cache.static_pages
        && !tokio::fs::try_exists(crate::static_pages::file_for(&st.static_dir, &probe))
            .await
            .unwrap_or(false)
    {
        st.schedule_static_paths([probe]);
    }
    Ok(c)
}

/// 侧栏小工具数据（recent_posts / categories / tags）快照：按 `content_epoch` 缓存 30 秒。
/// 原先每次缓存未命中渲染都要做 4 次查询（list_published + first_category_slugs + meta_list×2）
/// 并重新构造 JSON；内容/分类/标签/站点设置的写路径都会 bump epoch 使快照立即失效，
/// 评论增删不改 epoch 且不影响这些数据（卡片不展示评论数），30 秒 TTL 仅作兜底。
const WIDGETS_TTL_SECS: i64 = 30;

async fn widgets_snapshot(st: &Arc<AppState>, site: &crate::SiteOptions) -> Arc<Value> {
    let epoch = site.epoch();
    let t = now();
    {
        let g = st.widgets_cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some((e, at, v)) = g.as_ref() {
            if *e == epoch && t - *at < WIDGETS_TTL_SECS {
                return v.clone();
            }
        }
    }
    let recent = repo::list_published(&st.db, "post", 5, 0).await.unwrap_or_default();
    let recent_ids: Vec<i64> = recent.iter().map(|p| p.id).collect();
    let recent_cats = repo::first_category_slugs(&st.db, &recent_ids).await.unwrap_or_default();
    let widgets = Arc::new(json!({
        "recent_posts": recent.iter().map(|p| json!({
            "id": p.id, "title": p.title,
            "url": permalink(p, site, recent_cats.get(&p.id).map(String::as_str).unwrap_or("")),
            "created_at": p.created_at, "excerpt": p.excerpt,
        })).collect::<Vec<_>>(),
        "categories": repo::meta_list(&st.db, "category").await.unwrap_or_default().iter().map(meta_json).collect::<Vec<_>>(),
        "tags": repo::meta_list(&st.db, "tag").await.unwrap_or_default().iter().map(meta_json).collect::<Vec<_>>(),
    }));
    *st.widgets_cache.write().unwrap_or_else(|e| e.into_inner()) = Some((epoch, t, widgets.clone()));
    widgets
}

async fn render_uncached_core(st: &Arc<AppState>, route: &Route, rc: &RenderCtx) -> Result<CachedResponse> {
    let site = st.site_opts();
    let rt = st.themes.runtime();
    // 站点时区直接用选项快照预解析的 Tz；仅当调用方显式传入不同时区时才解析字符串。
    let tz = if rc.tz.as_ref() == site.tz_name_str() {
        site.tz()
    } else {
        tz_parse(&rc.tz).unwrap_or(chrono_tz::UTC)
    };
    let tz_name = rc.tz.clone();
    let csp = csp_with_nonce(&rc.nonce);
    st.stats
        .render_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let per_page_base = site.int("posts_per_page", 10).max(1);

    // 插件注入点：filter.head / filter.footer（每次未命中渲染求值一次）。
    let route_kind = match route {
        Route::Home { .. } => "home",
        Route::PostById { .. } | Route::BySlug { .. } | Route::ByPath { .. } => "post",
        Route::Category { .. } => "category",
        Route::Tag { .. } => "tag",
        Route::Author { .. } => "author",
        Route::TypeArchive { .. } | Route::TaxTerm { .. } => "archive",
        Route::Archives { .. } | Route::Year { .. } | Route::Month { .. } => "archive",
        Route::Tags => "tags",
        Route::Single { .. } => "post",
        Route::Search { .. } => "search",
        Route::NotFound => "404",
    };
    // 无插件挂载 filter.head/footer 时直接返回空串，跳过插件调度与输入 JSON 构造。
    let mut plugin_head = String::new();
    let mut plugin_footer = String::new();
    if st.plugins.has_hook("filter.head") {
        let head_in = json!({"page_type": route_kind, "url": route.canonical_path()}).to_string();
        let head_out = st.plugins.run_filter("filter.head", &st.db, &head_in).await;
        plugin_head = plugin_inject(&head_out, &head_in);
    }
    if st.plugins.has_hook("filter.footer") {
        let foot_in = "{}";
        let foot_out = st.plugins.run_filter("filter.footer", &st.db, foot_in).await;
        plugin_footer = plugin_inject(&foot_out, foot_in);
    }

    // 0.8.1：widgets 以 Arc 共享（读缓存不再深拷贝）；site / theme_settings 直接复用预解析 JSON；
    // 时区名、站点 URL/描述等全部来自选项快照，不在每次渲染中重复解析字符串或查 HashMap。
    let widgets: Arc<Value> = widgets_snapshot(st, &site).await;
    let user_ctx = match &rc.user {
        Some(u) => json!({
            "logged_in": true, "id": u.id, "name": u.name, "screen_name": u.screen_name,
            "mail": u.mail, "role": u.role, "is_admin": u.role == "admin",
        }),
        None => json!({"logged_in": false, "id": 0, "name": "", "role": "", "is_admin": false}),
    };
    let site_url_trim = site.site_url_trimmed();
    let site_desc = site.site_desc();
    let site_json_val = site.site_json();
    let theme_settings_val = &rt.settings_json;
    let current_year = pagella_core::util::fmt_local(now(), tz, "%Y");

    let base_ctx = |page: Value, extra: Value| -> Value {
        let mut m = serde_json::Map::with_capacity(20);
        m.insert("site".into(), site_json_val.clone());
        m.insert("page".into(), enrich_page(page, site_url_trim, site_desc));
        m.insert("timezone".into(), json!(tz_name.as_ref()));
        m.insert("csp_nonce".into(), json!(rc.nonce.as_ref()));
        m.insert("csrf_token".into(), json!(rc.csrf_token.as_ref()));
        m.insert("theme_settings".into(), theme_settings_val.clone());
        m.insert("current_year".into(), json!(current_year.as_str()));
        m.insert("app_version".into(), json!(APP_VERSION));
        m.insert("now_ts".into(), json!(rc.now_ts));
        m.insert("archive_groups".into(), json!([]));
        m.insert("widgets".into(), (*widgets).clone());
        m.insert("user".into(), user_ctx.clone());
        m.insert("plugin_head".into(), json!(plugin_head));
        m.insert("plugin_footer".into(), json!(plugin_footer));
        // 移动而非逐个 clone：extra 常含文章正文（post / page_content），逐个克隆会整串复制多份。
        if let Value::Object(obj) = extra {
            for (k, v) in obj {
                m.insert(k, v);
            }
        }
        Value::Object(m)
    };

    match route {
        Route::Home { page: _ } => {
            let mut qf = query_filter_for(st, route, per_page_base).await;
            // 置顶：首页列表把 sticky 内容排在最前（仅在按时间排序时生效）
            qf.args.sticky_first = true;
            let page_no = qf.page;
            let per_page = qf.per_page;
            let total = repo::count_published_q(&st.db, "post", &qf.args).await?;
            let offset = (page_no as i64 - 1) * per_page;
            let posts = repo::list_published_q(&st.db, "post", &qf.args, per_page, offset).await?;
            let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
            let rels = repo::rels_for_contents(&st.db, &ids).await?;
            let mut cards: Vec<Value> = posts
                .iter()
                .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), &site))
                .collect();
            attach_card_covers(st, &mut cards, &posts, &site).await;
            let ctx = base_ctx(
                json!({"kind": "home", "title": site.get_or("site_name", "Pagella"), "page_no": page_no, "base_url": "/"}),
                json!({
                    "posts": cards,
                    "pagination": pagination(page_no, per_page, total, "/", ""),
                    "metas": [],
                    "query": "",
                }),
            );
            let html = rt.render("index.html", &ctx)?;
            let c = CachedResponse::html(200, html, page_cc(), Some(&csp), rc.br && st.cfg.cache.static_br);
            Ok(c)
        }
        Route::BySlug { slug } => {
            // 先找文章，再找独立页面（同 slug 不同 type 各自唯一）
            let found = match repo::content_by_slug(&st.db, "post", slug).await? {
                Some(c) if c.status == "publish" => Some(c),
                _ => match repo::content_by_slug(&st.db, "page", slug).await? {
                    Some(c) if c.status == "publish" => Some(c),
                    _ => None,
                },
            };
            match found {
                Some(c) => render_content(st, &c, route, rc, &site, &rt, tz, &csp, &base_ctx).await,
                None => render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
            }
        }
        Route::ByPath { path, id } => {
            let found = if *id > 0 {
                repo::content_by_id(&st.db, *id).await?
            } else {
                let idx = st.path_index().await;
                match idx.get(path) {
                    Some(cid) => repo::content_by_id(&st.db, *cid).await?,
                    None => None,
                }
            };
            match found {
                Some(c) if c.status == "publish" => {
                    render_content(st, &c, route, rc, &site, &rt, tz, &csp, &base_ctx).await
                }
                _ => render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
            }
        }
        Route::PostById { id, slug } => {
            let found = match repo::content_by_id(&st.db, *id).await? {
                Some(c) if c.status == "publish" => c,
                _ => return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
            };
            if let Some(s) = slug {
                if s != &found.slug {
                    return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
                }
            }
            render_content(st, &found, route, rc, &site, &rt, tz, &csp, &base_ctx).await
        }
        Route::Category { slug, page: _ } | Route::Tag { slug, page: _ } | Route::TaxTerm { tax: _, slug, page: _ } => {
            let (tax, builtin_kind) = match route {
                Route::Category { .. } => ("category", Some("category")),
                Route::Tag { .. } => ("tag", Some("tag")),
                Route::TaxTerm { tax, .. } => (tax.as_str(), None),
                // 本分支只应进入三种 taxonomy 路由；防御性回 404，不要 unreachable panic（审计 #5）。
                _ => return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
            };
            let Some(meta) = repo::meta_by_slug(&st.db, tax, slug).await? else {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            };
            let qf = query_filter_for(st, route, per_page_base).await;
            let page_no = qf.page;
            let per_page = qf.per_page;
            let offset = (page_no as i64 - 1) * per_page;
            let types = site_ext::taxonomy_types(tax);
            // 层级分类法（内置分类或插件声明的 hierarchical 分类法）：聚合全部子孙术语
            let meta_ids = repo::meta_descendant_ids(&st.db, tax, meta.id)
                .await
                .unwrap_or_else(|_| vec![meta.id]);
            let total = repo::count_by_metaset_q(&st.db, &types, &meta_ids, &qf.args).await?;
            let posts = repo::list_by_metaset_q(&st.db, &types, &meta_ids, &qf.args, per_page, offset).await?;
            let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
            let rels = repo::rels_for_contents(&st.db, &ids).await?;
            let mut cards: Vec<Value> = posts
                .iter()
                .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), &site))
                .collect();
            attach_card_covers(st, &mut cards, &posts, &site).await;
            let base = format!("/{}/{}/", site_ext::tax_base(tax), meta.slug);
            let kind = builtin_kind.unwrap_or("archive");
            let mut page_val = json!({
                "kind": kind,
                "title": meta.name,
                "page_no": page_no,
                "base_url": base,
                "meta": meta_json(&meta),
                "taxonomy": tax,
            });
            if let Some(o) = page_val.as_object_mut() {
                o.insert("description".into(), json!(meta.description));
            }
            let ctx = base_ctx(
                page_val,
                json!({
                    "posts": cards,
                    "pagination": pagination(page_no, per_page, total, &base, ""),
                    "metas": [meta_json(&meta)],
                    "query": "",
                }),
            );
            let html = rt.render("index.html", &ctx)?;
            let c = CachedResponse::html(200, html, page_cc(), Some(&csp), rc.br && st.cfg.cache.static_br);
            Ok(c)
        }
        Route::Author { slug, page: _ } => {
            let Some(u) = repo::user_by_slug(&st.db, slug).await? else {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            };
            if u.activated == 0 || !matches!(u.role.as_str(), "admin" | "editor" | "author") {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            }
            let qf = query_filter_for(st, route, per_page_base).await;
            let page_no = qf.page;
            let per_page = qf.per_page;
            let offset = (page_no as i64 - 1) * per_page;
            let types: Vec<String> = Vec::new();
            let total = repo::count_by_author_q(&st.db, u.id, &types, &qf.args).await?;
            let posts = repo::list_by_author_q(&st.db, u.id, &types, &qf.args, per_page, offset).await?;
            let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
            let rels = repo::rels_for_contents(&st.db, &ids).await?;
            let mut cards: Vec<Value> = posts
                .iter()
                .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), &site))
                .collect();
            attach_card_covers(st, &mut cards, &posts, &site).await;
            let base = format!("/author/{}/", u.slug);
            let display = if u.screen_name.trim().is_empty() { u.name.clone() } else { u.screen_name.clone() };
            let author_json = json!({
                "id": u.id, "name": u.name, "slug": u.slug, "screen_name": u.screen_name,
                "display_name": display, "url": u.url, "role": u.role,
            });
            let ctx = base_ctx(
                json!({
                    "kind": "author",
                    "title": display,
                    "page_no": page_no,
                    "base_url": base,
                    "author": author_json,
                }),
                json!({
                    "posts": cards,
                    "pagination": pagination(page_no, per_page, total, &base, ""),
                    "metas": [],
                    "query": "",
                    "author": author_json,
                }),
            );
            let html = rt.render("index.html", &ctx)?;
            let c = CachedResponse::html(200, html, page_cc(), Some(&csp), rc.br && st.cfg.cache.static_br);
            Ok(c)
        }
        Route::TypeArchive { kind, page: _ } => {
            let Some(t) = site_ext::type_def(kind) else {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            };
            let qf = query_filter_for(st, route, per_page_base).await;
            let page_no = qf.page;
            let per_page = qf.per_page;
            let offset = (page_no as i64 - 1) * per_page;
            let total = repo::count_published_q(&st.db, &t.name, &qf.args).await?;
            let posts = repo::list_published_q(&st.db, &t.name, &qf.args, per_page, offset).await?;
            let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
            let rels = repo::rels_for_contents(&st.db, &ids).await?;
            let mut cards: Vec<Value> = posts
                .iter()
                .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), &site))
                .collect();
            attach_card_covers(st, &mut cards, &posts, &site).await;
            let base = format!("/{}/", t.base);
            let mut page_val = json!({
                "kind": "archive",
                "title": t.label_or_name(),
                "page_no": page_no,
                "base_url": base,
                "content_type": t.name,
            });
            if let Some(o) = page_val.as_object_mut() {
                o.insert("description".into(), json!(t.description));
            }
            let ctx = base_ctx(
                page_val,
                json!({
                    "posts": cards,
                    "pagination": pagination(page_no, per_page, total, &base, ""),
                    "metas": [],
                    "query": "",
                }),
            );
            let html = rt.render("index.html", &ctx)?;
            let c = CachedResponse::html(200, html, page_cc(), Some(&csp), rc.br && st.cfg.cache.static_br);
            Ok(c)
        }
        Route::Single { kind, slug } => {
            let found = repo::content_by_slug(&st.db, kind, slug).await?;
            match found {
                Some(c) if c.status == "publish" => {
                    render_content(st, &c, route, rc, &site, &rt, tz, &csp, &base_ctx).await
                }
                _ => render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
            }
        }
        Route::Tags => render_tags(st, rc, &site, &rt, &csp, &base_ctx).await,
        Route::Archives { page } => render_listing(
            st,
            route,
            rc,
            &site,
            &rt,
            tz,
            &csp,
            &base_ctx,
            "archives",
            "归档",
            "/archives/",
            None,
            (*page).max(1),
            per_page_base,
        )
        .await,
        Route::Year { year, page } => {
            let Some((start, end)) = pagella_core::util::year_bounds(*year, tz) else {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            };
            let base = format!("/archives/{year}/");
            render_listing(
                st,
                route,
                rc,
                &site,
                &rt,
                tz,
                &csp,
                &base_ctx,
                "year",
                &format!("{year} 年归档"),
                &base,
                Some((start, end)),
                (*page).max(1),
                per_page_base,
            )
            .await
        }
        Route::Month { year, month, page } => {
            let Some((start, end)) = pagella_core::util::month_bounds(*year, *month, tz) else {
                return render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await;
            };
            let base = format!("/archives/{year}/{month:02}/");
            render_listing(
                st,
                route,
                rc,
                &site,
                &rt,
                tz,
                &csp,
                &base_ctx,
                "month",
                &format!("{year} 年 {month} 月归档"),
                &base,
                Some((start, end)),
                (*page).max(1),
                per_page_base,
            )
            .await
        }
        Route::Search { q, cat, tag, year, .. } => {
            let qf = query_filter_for(st, route, per_page_base).await;
            let page_no = qf.page;
            let per_page = qf.per_page;
            let min_len = site.int("search_min_len", 2).max(1) as usize;
            let q_trim = q.trim().to_string();
            let mut posts: Vec<Value> = Vec::new();
            let mut total = 0i64;
            let mut too_short = false;
            let year_offset = {
                use chrono::Offset;
                chrono::Utc::now().with_timezone(&site.tz()).offset().fix().local_minus_utc() as i64
            };
            let filter = repo::SearchFilter { category: cat.clone(), tag: tag.clone(), year: *year, year_offset };
            let mut facets = repo::SearchFacets::default();
            if !q_trim.is_empty() {
                if q_trim.chars().count() < min_len {
                    too_short = true;
                } else {
                    let offset = (page_no as i64 - 1) * per_page;
                    let (hits, cnt) = repo::search_full(&st.db, &q_trim, &qf.args, &filter, per_page, offset).await?;
                    total = cnt;
                    facets = repo::search_facets(&st.db, &q_trim, &qf.args, year_offset).await.unwrap_or_default();
                    let hit_ids: Vec<i64> = hits.iter().map(|h| h.id).collect();
                    let hit_cats = repo::first_category_slugs(&st.db, &hit_ids).await.unwrap_or_default();
                    for h in &hits {
                        let mut cardv = search_card(h, &site, hit_cats.get(&h.id).map(String::as_str).unwrap_or(""));
                        if let Some(obj) = cardv.as_object_mut() {
                            if let Some(u) = obj.get("url").and_then(|x| x.as_str()).map(|x| x.to_string()) {
                                let with_anchor = if !h.anchor.is_empty() { format!("{u}#{}", h.anchor) } else { u };
                                obj.insert("url".into(), json!(with_anchor));
                                obj.insert("permalink".into(), json!(with_anchor));
                                obj.insert("anchor".into(), json!(h.anchor));
                                obj.insert("section".into(), json!(h.section));
                            }
                        }
                        posts.push(cardv);
                    }
                }
            }
            let qs = crate::http_util::encode_query(&[("q", &q_trim)]);
            let ctx = base_ctx(
                json!({
                    "kind": "search",
                    "title": format!("搜索：{q_trim}"),
                    "page_no": page_no,
                    "base_url": "/search",
                }),
                json!({
                    "posts": posts,
                    "pagination": pagination_search(page_no, per_page, total, &q_trim),
                    "metas": [],
                    "query": q_trim,
                    "result_total": total,
                    "too_short": too_short,
                    "min_len": min_len,
                    "search_qs": qs,
                    "facets": facets,
                    "active_filters": {"category": cat, "tag": tag, "year": year},
                }),
            );
            let html = rt.render("index.html", &ctx)?;
            // 浏览器侧 no-store（不落盘）；服务端由 render_route 放进独立的搜索结果缓存（随 epoch 失效），并生成 br 压缩体
            Ok(CachedResponse::html(200, html, "no-store", Some(&csp), rc.br && st.cfg.cache.static_br))
        }
        Route::NotFound => render_not_found(st, rc, &site, &rt, &csp, &base_ctx).await,
    }
}


/// `filter.query_args` 生效后的分页与过滤参数。
struct QFilter {
    page: u32,
    per_page: i64,
    args: repo::QueryArgs,
}

impl QFilter {
    fn variant(&self) -> String {
        let raw = serde_json::to_string(&(&self.page, &self.per_page, &self.args)).unwrap_or_default();
        pagella_core::util::sha256_hex(raw.as_bytes())[..12].to_string()
    }
}

/// 路由 → (kind, page, category_id/tag_id/year/month/q)，仅用于构造 filter.query_args 入参。
async fn query_filter_for(st: &Arc<AppState>, route: &Route, per_page: i64) -> QFilter {
    let base = QFilter { page: 1, per_page: per_page.max(1), args: repo::QueryArgs::default() };
    if !st.plugins.has_hook("filter.query_args") {
        return match route {
            Route::Home { page } | Route::Category { page, .. } | Route::Tag { page, .. }
            | Route::Author { page, .. } | Route::TypeArchive { page, .. }
            | Route::TaxTerm { page, .. } | Route::Archives { page } | Route::Year { page, .. }
            | Route::Month { page, .. } | Route::Search { page, .. } => {
                QFilter { page: (*page).max(1), ..base }
            }
            _ => base,
        };
    }
    let (kind, page, cat_id, tag_id, year, month, q) = match route {
        Route::Home { page } => ("home", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::Author { page, .. } => ("author", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::TypeArchive { page, .. } => ("archive", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::TaxTerm { slug, page, .. } => {
            let id = repo::meta_by_slug(&st.db, "category", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("taxonomy", (*page).max(1), 0, 0, 0, 0, format!("{}:{id}", ""))
        }
        Route::Category { slug, page } => {
            let id = repo::meta_by_slug(&st.db, "category", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("category", (*page).max(1), id, 0, 0, 0, String::new())
        }
        Route::Tag { slug, page } => {
            let id = repo::meta_by_slug(&st.db, "tag", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("tag", (*page).max(1), 0, id, 0, 0, String::new())
        }
        Route::Archives { page } => ("archive", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::Year { year, page } => ("archive", (*page).max(1), 0, 0, *year, 0, String::new()),
        Route::Month { year, month, page } => ("archive", (*page).max(1), 0, 0, *year, *month as i32, String::new()),
        Route::Search { q, page, .. } => ("search", (*page).max(1), 0, 0, 0, 0, q.trim().to_string()),
        _ => return base,
    };
    let input = json!({
        "kind": kind, "page": page, "per_page": base.per_page, "sort": "newest",
        "include_ids": [], "exclude_ids": [],
        "category_id": cat_id, "tag_id": tag_id, "year": year, "month": month, "q": q,
    })
    .to_string();
    let out = st.plugins.run_filter("filter.query_args", &st.db, &input).await;
    let mut qf = QFilter { page, per_page: base.per_page, args: repo::QueryArgs::default() };
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return qf };
    let Some(o) = v.as_object() else { return qf };
    if let Some(p) = o.get("page").and_then(|x| x.as_i64()) {
        if p >= 1 {
            qf.page = p.min(1_000_000) as u32;
        }
    }
    if let Some(pp) = o.get("per_page").and_then(|x| x.as_i64()) {
        qf.per_page = pp.clamp(1, 50);
    }
    if let Some(s) = o.get("sort").and_then(|x| x.as_str()) {
        if matches!(s, "newest" | "oldest" | "views") {
            qf.args.sort = if s == "newest" { String::new() } else { s.to_string() };
        }
    }
    for (key, dst) in [("include_ids", 0), ("exclude_ids", 1)] {
        let Some(arr) = o.get(key).and_then(|x| x.as_array()) else { continue };
        let mut list: Vec<i64> = Vec::new();
        for id in arr.iter().filter_map(|x| x.as_i64()) {
            if id > 0 && !list.contains(&id) {
                list.push(id);
            }
            if list.len() >= 200 {
                break;
            }
        }
        if dst == 0 {
            qf.args.include_ids = list;
        } else {
            qf.args.exclude_ids = list;
        }
    }
    // exclude 优先：同一 id 在两边出现时按排除处理
    qf.args.include_ids.retain(|i| !qf.args.exclude_ids.contains(i));
    qf
}

/// 缓存键中的查询参数变体（未挂载钩子时返回空串，键与历史完全一致）。
async fn query_variant(st: &Arc<AppState>, route: &Route) -> String {
    if !st.plugins.has_hook("filter.query_args") {
        return String::new();
    }
    let per = st.site_opts().int("posts_per_page", 10).max(1);
    let qf = query_filter_for(st, route, per).await;
    format!("|q{}", qf.variant())
}

/// filter.page 的 `page_type`：内容页区分 post / page（仅在钩子挂载时查库）。
async fn page_type_for(st: &Arc<AppState>, route: &Route) -> &'static str {
    match route {
        Route::Home { .. } => "home",
        Route::Category { .. } => "category",
        Route::Tag { .. } => "tag",
        Route::Author { .. } => "author",
        Route::TypeArchive { .. } | Route::TaxTerm { .. } => "archive",
        Route::Archives { .. } | Route::Year { .. } | Route::Month { .. } => "archive",
        Route::Tags => "tags",
        Route::Single { kind, .. } => {
            if kind == "page" {
                "page"
            } else {
                "post"
            }
        }
        Route::Search { .. } => "search",
        Route::NotFound => "404",
        Route::BySlug { slug } => {
            if repo::content_by_slug(&st.db, "post", slug).await.ok().flatten().is_some() {
                "post"
            } else if repo::content_by_slug(&st.db, "page", slug).await.ok().flatten().is_some() {
                "page"
            } else {
                "404"
            }
        }
        Route::ByPath { id, .. } | Route::PostById { id, .. } => {
            if *id > 0 {
                match repo::content_by_id(&st.db, *id).await.ok().flatten() {
                    Some(c) if c.r#type == "page" => "page",
                    _ => "post",
                }
            } else {
                "post"
            }
        }
    }
}

/// filter.comment_list：渲染前的评论列表过滤（只采纳原列表内的 id，可调序/删减/改 author/url/text/parent）。
async fn filter_comment_list(st: &Arc<AppState>, post_id: i64, comments: Vec<Value>) -> Vec<Value> {
    if !st.plugins.has_hook("filter.comment_list") {
        return comments;
    }
    let input = json!({"post_id": post_id, "comments": comments}).to_string();
    let out = st.plugins.run_filter("filter.comment_list", &st.db, &input).await;
    if out == input {
        return comments;
    }
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return comments };
    let Some(arr) = v.get("comments").and_then(|x| x.as_array()) else { return comments };
    let orig: HashMap<i64, &Value> = comments
        .iter()
        .filter_map(|c| Some((c.get("id")?.as_i64()?, c)))
        .collect();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut result: Vec<Value> = Vec::with_capacity(arr.len().min(500));
    for item in arr.iter().take(500) {
        let Some(id) = item.get("id").and_then(|x| x.as_i64()) else { continue };
        let Some(base) = orig.get(&id) else { continue };
        if !seen.insert(id) {
            continue;
        }
        let orig_parent = base.get("parent").and_then(|x| x.as_i64()).unwrap_or(0);
        let parent = match item.get("parent").and_then(|x| x.as_i64()) {
            Some(p) if p == 0 || orig.contains_key(&p) => p,
            _ => orig_parent,
        };
        let orig_author = base.get("author").and_then(|x| x.as_str()).unwrap_or("");
        let author = item.get("author").and_then(|x| x.as_str()).unwrap_or(orig_author);
        let url = item
            .get("url")
            .and_then(|x| x.as_str())
            .unwrap_or(base.get("url").and_then(|x| x.as_str()).unwrap_or(""));
        let text = item
            .get("text")
            .and_then(|x| x.as_str())
            .unwrap_or(base.get("text").and_then(|x| x.as_str()).unwrap_or(""));
        let initial = if author == orig_author {
            base.get("initial").cloned().unwrap_or_else(|| json!(initial_of(author, "客")))
        } else {
            json!(initial_of(author, "客"))
        };
        let mut c = (*base).clone();
        if let Some(o) = c.as_object_mut() {
            o.insert("parent".into(), json!(parent));
            o.insert("author".into(), json!(author));
            o.insert("initial".into(), initial);
            o.insert("url".into(), json!(url));
            o.insert("text".into(), json!(text));
        }
        result.push(c);
    }
    result
}

fn pagination_search(page: u32, per_page: i64, total: i64, q: &str) -> Value {
    let per = per_page.max(1);
    let total_pages = ((total + per - 1) / per).max(1) as u32;
    let url_for = |p: u32| -> String {
        let qs = crate::http_util::encode_query(&[("q", q), ("page", &p.to_string())]);
        format!("/search?{qs}")
    };
    let mut items: Vec<Value> = Vec::new();
    let start = page.saturating_sub(2).max(1);
    let end = (start + 4).min(total_pages);
    for p in start..=end {
        items.push(json!({"n": p, "url": url_for(p), "current": p == page}));
    }
    json!({
        "page": page,
        "total_pages": total_pages,
        "total": total,
        "base": "/search",
        "first_url": url_for(1),
        "last_url": url_for(total_pages),
        "prev_url": if page > 1 { Some(url_for(page - 1)) } else { None::<String> },
        "next_url": if page < total_pages { Some(url_for(page + 1)) } else { None::<String> },
        "items": items,
    })
}

fn search_card(h: &SearchHit, site: &crate::SiteOptions, category_slug: &str) -> Value {
    // FTS snippet 里的 <mark> 是唯一允许的标签：先整体转义再还原 mark
    let snippet = pagella_render::escape_html(&h.snippet)
        .replace("&lt;mark&gt;", "<mark>")
        .replace("&lt;/mark&gt;", "</mark>");
    let c = Content {
        lang: String::new(),
        translation_key: String::new(),
        id: h.id,
        title: h.title.clone(),
        title_raw: h.title.clone(),
        slug: h.slug.clone(),
        r#type: "post".to_string(),
        status: "publish".to_string(),
        author_id: 0,
        created_at: h.created_at,
        modified_at: h.created_at,
        text: String::new(),
        html: String::new(),
        html_hash: String::new(),
        excerpt: h.excerpt.clone(),
        comments_num: h.comments_num,
        views: 0,
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: String::new(),
        sticky: 0,
    };
    let mut v = card(&c, &[], site);
    let u = permalink(&c, site, category_slug);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("url".into(), json!(u));
        obj.insert("permalink".into(), json!(u));
        obj.insert("snippet_html".into(), json!(snippet));
    }
    v
}

#[allow(clippy::too_many_arguments)]
/// 全站标签云（`/tags/`）：仅当主题提供 `tags.html` 模板时渲染；否则与未知路由一样落到 404。
async fn render_tags(
    st: &Arc<AppState>,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    if !rt.has_template("tags.html") {
        return render_not_found(st, rc, site, rt, csp, base_ctx).await;
    }
    let rows = repo::meta_list(&st.db, "tag").await?;
    let total = rows.iter().filter(|m| m.count > 0).count();
    let mut tags: Vec<Value> = rows
        .iter()
        .filter(|m| m.count > 0)
        .map(meta_json)
        .collect();
    // 默认按文章数降序（同数按名称升序），前端可切换为按名称排序。
    tags.sort_by(|a, b| {
        let ca = a.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        let cb = b.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        cb.cmp(&ca).then_with(|| {
            let na = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let nb = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
            na.cmp(nb)
        })
    });
    let ctx = base_ctx(
        json!({"kind": "tags", "title": "标签", "page_no": 1, "base_url": "/tags/"}),
        json!({
            "tags": tags,
            "tag_total": total,
            "posts": [],
            "archive_groups": [],
            "pagination": json!({"page": 1, "total_pages": 1, "total": 0, "items": []}),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("tags.html", &ctx)?;
    Ok(CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br))
}

#[allow(clippy::too_many_arguments)]
async fn render_listing(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    tz: chrono_tz::Tz,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
    kind: &str,
    title: &str,
    base: &str,
    range: Option<(i64, i64)>,
    _page_no: u32,
    per_page: i64,
) -> Result<CachedResponse> {
    let qf = query_filter_for(st, route, per_page).await;
    let page_no = qf.page;
    let per_page = qf.per_page;
    let offset = (page_no as i64 - 1) * per_page;
    let (posts, total) = match range {
        Some((start, end)) => (
            repo::list_by_range_q(&st.db, start, end, &qf.args, per_page, offset).await?,
            repo::count_by_range_q(&st.db, start, end, &qf.args).await?,
        ),
        None => (
            repo::list_published_q(&st.db, "post", &qf.args, per_page, offset).await?,
            repo::count_published_q(&st.db, "post", &qf.args).await?,
        ),
    };
    let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
    let rels = repo::rels_for_contents(&st.db, &ids).await?;
    let mut cards: Vec<Value> = posts
        .iter()
        .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), site))
        .collect();
    attach_card_covers(st, &mut cards, &posts, site).await;
    // 归档类页面按年分组（当前页内），组内计数取全站该年真实篇数
    let archive_groups: Vec<Value> = match route {
        Route::Archives { .. } => {
            let mut groups: Vec<(i32, String, Vec<Value>)> = Vec::new();
            for (p, cardv) in posts.iter().zip(cards.iter()) {
                let ys = pagella_core::util::fmt_local(p.created_at, tz, "%Y");
                let y: i32 = ys.parse().unwrap_or(0);
                match groups.last_mut() {
                    Some((gy, _, list)) if *gy == y => list.push(cardv.clone()),
                    _ => groups.push((y, ys, vec![cardv.clone()])),
                }
            }
            let mut out = Vec::with_capacity(groups.len());
            for (y, ys, list) in groups {
                let count = match pagella_core::util::year_bounds(y, tz) {
                    Some((s, e)) => repo::count_by_range(&st.db, s, e)
                        .await
                        .unwrap_or(list.len() as i64),
                    None => list.len() as i64,
                };
                out.push(json!({"title": format!("{ys} 年"), "year": y, "count": count, "posts": list}));
            }
            out
        }
        Route::Year { .. } => vec![json!({"title": title.trim_end_matches(" 年归档"), "count": total, "posts": cards})],
        Route::Month { year, month, .. } => {
            vec![json!({"title": format!("{year} 年 {month} 月"), "count": total, "posts": cards})]
        }
        _ => Vec::new(),
    };
    let ctx = base_ctx(
        json!({"kind": kind, "title": title, "page_no": page_no, "base_url": base}),
        json!({
            "posts": cards,
            "archive_groups": archive_groups,
            "pagination": pagination(page_no, per_page, total, base, ""),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("index.html", &ctx)?;
    let c = CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br);
    Ok(c)
}

/// 内容页稳定数据包（按站点选项 epoch 缓存；命中时校验 `modified_at`）。
/// 分类/标签、作者名、永久链接、上一篇/下一篇、自定义字段、SEO 描述与 JSON-LD
/// 均为内容版本内的稳定数据：同版本重渲染（评论失效、列表快照变化等）直接复用，
/// 不再重复查库、解析时间字符串或重新序列化 JSON-LD。
pub struct ContentBundle {
    pub modified_at: i64,
    pub author_name: String,
    pub url: String,
    pub fields_val: Value,
    pub metas_val: Value,
    pub categories_val: Value,
    pub tags_val: Value,
    pub prev_val: Value,
    pub next_val: Value,
    pub page_val: Value,
    pub is_post: bool,
    pub allow_comment: bool,
    pub comment_open: bool,
    pub cat_names: Vec<String>,
    pub tag_names: Vec<String>,
}

async fn content_bundle(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    c: &Content,
    tz: chrono_tz::Tz,
) -> Result<Arc<ContentBundle>> {
    let epoch = site.epoch();
    {
        let g = st.content_bundles.read().unwrap_or_else(|e| e.into_inner());
        if g.0 == epoch {
            if let Some(b) = g.1.get(&c.id) {
                if b.modified_at == c.modified_at {
                    return Ok(b.clone());
                }
            }
        }
    }
    let b = Arc::new(build_content_bundle(st, site, c, tz).await?);
    {
        let mut g = st.content_bundles.write().unwrap_or_else(|e| e.into_inner());
        if epoch >= g.0 {
            if epoch != g.0 {
                g.0 = epoch;
                g.1.clear();
            }
            if g.1.len() >= 8192 {
                g.1.clear();
            }
            g.1.insert(c.id, b.clone());
        }
    }
    Ok(b)
}

async fn build_content_bundle(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    c: &Content,
    tz: chrono_tz::Tz,
) -> Result<ContentBundle> {
    let metas = repo::rels_for_content(&st.db, c.id).await?;
    let author_name = sqlx::query_scalar::<_, String>("SELECT COALESCE(NULLIF(screen_name, ''), name) FROM users WHERE id = ?")
        .bind(c.author_id)
        .fetch_optional(&st.db.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "站长".to_string());
    let url = permalink(c, site, first_category_slug(&metas));
    let is_post = c.r#type == "post";
    let (prev_val, next_val) = if is_post {
        let (prev, next) = repo::prev_next(&st.db, c.created_at, c.id).await?;
        let pn_ids: Vec<i64> = prev.iter().chain(next.iter()).map(|p| p.id).collect();
        let pn_cats = if pn_ids.is_empty() {
            HashMap::new()
        } else {
            repo::first_category_slugs(&st.db, &pn_ids).await.unwrap_or_default()
        };
        let mk = |p: &Option<Content>| -> Value {
            match p {
                Some(p) => {
                    let u = permalink(p, site, pn_cats.get(&p.id).map(String::as_str).unwrap_or(""));
                    json!({"title": p.title, "url": u})
                }
                None => Value::Null,
            }
        };
        (mk(&prev), mk(&next))
    } else {
        (Value::Null, Value::Null)
    };
    let cat_names: Vec<String> = metas.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
    let tag_names: Vec<String> = metas.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
    let mut fields_map = serde_json::Map::new();
    for f in repo::fields_for_content(&st.db, c.id).await.unwrap_or_default() {
        fields_map.insert(f.name, Value::String(f.value));
    }
    let fields_val = Value::Object(fields_map);
    let metas_val = Value::Array(metas.iter().map(meta_json).collect());
    let categories_val = Value::Array(metas.iter().filter(|m| m.r#type == "category").map(meta_json).collect());
    let tags_val = Value::Array(metas.iter().filter(|m| m.r#type == "tag").map(meta_json).collect());
    let seo_desc: String = {
        let d = if c.excerpt.trim().is_empty() {
            site.site_desc()
        } else {
            c.excerpt.as_str()
        };
        d.chars().take(300).collect()
    };
    let site_url = site.site_url_trimmed();
    let cover_url = crate::site_ext::content_cover(st, c.cover_media_id).await.1;
    let ld_type = match c.r#type.as_str() {
        "post" => "BlogPosting",
        "page" => "WebPage",
        _ => "Article",
    };
    let json_ld = serde_json::to_string(&json!({
        "@context": "https://schema.org",
        "@type": ld_type,
        "headline": &c.title,
        "description": &seo_desc,
        "datePublished": fmt_rfc3339(c.created_at, tz),
        "dateModified": fmt_rfc3339(c.modified_at.max(c.created_at), tz),
        "author": {"@type": "Person", "name": &author_name},
        "publisher": {"@type": "Organization", "name": site.site_name()},
        "mainEntityOfPage": format!("{site_url}{url}"),
    }))
    .unwrap_or_default()
    .replace('<', "\\u003c");
    let published_time = fmt_rfc3339(c.created_at, tz);
    let modified_time = fmt_rfc3339(c.modified_at.max(c.created_at), tz);
    let page_val = json!({
        // 自定义内容类型的单篇页按文章处理（默认回退 post.html，og:type=article）；仅 page 为普通页面
        "kind": if c.r#type == "page" { "page" } else { "post" },
        "content_type": &c.r#type,
        "title": &c.title,
        "page_no": 1,
        "base_url": &url,
        "description": &seo_desc,
        "lang": site.locale(),
        "published_time": &published_time,
        "modified_time": &modified_time,
        "author_name": &author_name,
        "image": &cover_url,
        "json_ld": &json_ld,
    });
    let allow_comment = c.allow_comment != 0;
    let comment_open = allow_comment && c.password.is_empty();
    Ok(ContentBundle {
        modified_at: c.modified_at,
        author_name,
        url,
        fields_val,
        metas_val,
        categories_val,
        tags_val,
        prev_val,
        next_val,
        page_val,
        is_post,
        allow_comment,
        comment_open,
        cat_names,
        tag_names,
    })
}

/// 批量按 id 取内容（单条 IN 查询；缺失 id 不在结果里）。供相关文章等批量拼装使用，
/// 避免逐篇 `content_by_id` 的 N+1。放在本模块而非 repo,是为避开并行改动对 repo.rs 的占用，
/// 语义与 `repo::content_by_id` 一致（SELECT * + FromRow）。
async fn contents_by_ids(st: &AppState, ids: &[i64]) -> HashMap<i64, Content> {
    let mut map: HashMap<i64, Content> = HashMap::new();
    if ids.is_empty() {
        return map;
    }
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!("SELECT * FROM contents WHERE id IN ({ph})");
    let mut q = sqlx::query_as::<_, Content>(&sql);
    for id in ids {
        q = q.bind(id);
    }
    match q.fetch_all(&st.db.pool).await {
        Ok(rows) => {
            for c in rows {
                map.insert(c.id, c);
            }
        }
        Err(e) => {
            tracing::warn!("批量取内容失败（回退空结果）: {e:#}");
        }
    }
    map
}

/// 按入参 id 顺序从批量结果里取出仍为已发布的内容（缺失 / 非 publish 跳过）。
/// 与旧逐个 `content_by_id` + 状态过滤的顺序与结果一致，供 related 批量拼装与单测共用。
fn ordered_published_contents(ids: &[i64], by_id: &HashMap<i64, Content>) -> Vec<Content> {
    ids.iter()
        .filter_map(|id| by_id.get(id))
        .filter(|c| c.status == "publish")
        .cloned()
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn render_content(
    st: &Arc<AppState>,
    c: &Content,
    _route: &Route,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    tz: chrono_tz::Tz,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    let trace = trace_render_enabled();
    let t_all = std::time::Instant::now();
    let t_bundle = std::time::Instant::now();
    let bundle = content_bundle(st, site, c, tz).await?;
    let (cover_rel, cover_url) = crate::site_ext::content_cover(st, c.cover_media_id).await;
    let d_bundle = t_bundle.elapsed();
    let t_toc = std::time::Instant::now();
    // toc 从已入库 html 的锚点重建（按 (id, modified_at) 缓存，内容未变时不重复扫描整篇 HTML）
    let toc = toc_cached(st, c);
    let d_toc = t_toc.elapsed();
    let t_comments = std::time::Instant::now();
    let comments_limit = 200i64;
    let comments_raw = repo::comments_approved(&st.db, c.id, comments_limit, 0).await?;
    let comments = filter_comment_list(st, c.id, flatten_comments(comments_raw, c.author_id)).await;
    let d_comments = t_comments.elapsed();
    let is_post = bundle.is_post;
    let comment_open = bundle.comment_open;
    let allow_comment = bundle.allow_comment;
    // B3：翻译组（同 translation_key 的其他语言版本）。批量取关联：译文数量小但同样一次查齐，
    // 避免逐个 rels_for_content（与 related 同口径）。
    let mut translations: Vec<Value> = Vec::new();
    if !c.translation_key.trim().is_empty() {
        let tlist = repo::translations_for(&st.db, c.translation_key.trim(), c.id).await.unwrap_or_default();
        let tids: Vec<i64> = tlist.iter().map(|t| t.id).collect();
        let trells = if tids.is_empty() {
            HashMap::new()
        } else {
            repo::rels_for_contents(&st.db, &tids).await.unwrap_or_default()
        };
        for t in tlist {
            let empty: Vec<Meta> = Vec::new();
            let trels = trells.get(&t.id).unwrap_or(&empty);
            let turl = permalink(&t, site, first_category_slug(trels));
            translations.push(json!({"id": t.id, "lang": t.lang, "title": t.title, "url": turl}));
        }
    }
    // B5：本篇附件列表
    let attachments: Vec<Value> = repo::media_by_owner(&st.db, c.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id, "url": format!("/media/{}", m.path), "path": m.path,
                "title": m.title, "alt": m.alt, "caption": m.caption,
                "mime": m.mime, "width": m.width, "height": m.height, "bytes": m.bytes,
            })
        })
        .collect();
    // B4：相关内容（写路径打分 → 直接读表）。批量取齐：content（IN）+ rels + fields 各一次，
    // 查询数从最坏 ~3N（related_limit 20 => ~60）降到 ~4（related_for 本身 1 条）。
    let mut related: Vec<Value> = Vec::new();
    {
        let scored = repo::related_for(&st.db, c.id, site.int("related_limit", 6).clamp(1, 20)).await.unwrap_or_default();
        let rids: Vec<i64> = scored.iter().map(|(id, _)| *id).collect();
        if !rids.is_empty() {
            let by_id = contents_by_ids(st, &rids).await;
            let picked = ordered_published_contents(&rids, &by_id);
            if !picked.is_empty() {
                let pids: Vec<i64> = picked.iter().map(|p| p.id).collect();
                let rels_map = repo::rels_for_contents(&st.db, &pids).await.unwrap_or_default();
                let fields_map = repo::fields_for_contents(&st.db, &pids).await.unwrap_or_default();
                for rc_ in &picked {
                    let empty_metas: Vec<Meta> = Vec::new();
                    let rrels = rels_map.get(&rc_.id).unwrap_or(&empty_metas);
                    let rfields: Vec<(String, String)> = fields_map
                        .get(&rc_.id)
                        .map(|fs| fs.iter().map(|f| (f.name.clone(), f.value.clone())).collect())
                        .unwrap_or_default();
                    related.push(crate::site_ext::theme_card(st, rc_, rrels, &rfields).await);
                }
            }
        }
    }
    // 模板上下文直接用 serde_json::Map 组装（不用 json! 包大对象）：
    // json! 对每个表达式执行 to_value(&expr)，会把已构造好的 String / Value 再整棵深拷贝一次。
    let t_render = std::time::Instant::now();
    let mut pm = serde_json::Map::with_capacity(32);
    pm.insert("id".into(), json!(c.id));
    pm.insert("ID".into(), json!(c.id));
    pm.insert("cid".into(), json!(c.id));
    pm.insert("type".into(), Value::String(c.r#type.clone()));
    pm.insert("title".into(), Value::String(c.title.clone()));
    pm.insert("post_title".into(), Value::String(c.title.clone()));
    pm.insert("slug".into(), Value::String(c.slug.clone()));
    pm.insert("post_name".into(), Value::String(c.slug.clone()));
    pm.insert("url".into(), Value::String(bundle.url.clone()));
    pm.insert("permalink".into(), Value::String(bundle.url.clone()));
    pm.insert("created_at".into(), json!(c.created_at));
    pm.insert("post_date".into(), json!(c.created_at));
    pm.insert("modified_at".into(), json!(c.modified_at));
    // 正文只保留模板兼容的两个别名（html / content）：c.html 克隆一次，再克隆一份给别名
    let html_val = Value::String(c.html.clone());
    pm.insert("html".into(), html_val.clone());
    pm.insert("content".into(), html_val);
    pm.insert("excerpt".into(), Value::String(c.excerpt.clone()));
    pm.insert("post_excerpt".into(), Value::String(c.excerpt.clone()));
    pm.insert("comments_num".into(), json!(c.comments_num));
    pm.insert("comment_count".into(), json!(c.comments_num));
    pm.insert("commentsNum".into(), json!(c.comments_num));
    // DB 值 + 尚未落盘的内存增量：批量落盘前页面显示也不会回退。
    pm.insert("views".into(), json!(c.views + st.pending_views(c.id)));
    pm.insert("allow_comment".into(), json!(allow_comment));
    pm.insert("has_password".into(), json!(!c.password.is_empty()));
    pm.insert(
        "author".into(),
        json!({"name": &bundle.author_name, "initial": initial_of(&bundle.author_name, "作"), "url": ""}),
    );
    pm.insert("metas".into(), bundle.metas_val.clone());
    pm.insert("categories".into(), bundle.categories_val.clone());
    pm.insert("tags".into(), bundle.tags_val.clone());
    let fields_val = bundle.fields_val.clone();
    pm.insert("fields".into(), fields_val.clone());
    pm.insert("toc".into(), Value::Array(toc));
    pm.insert("sticky".into(), json!(c.sticky != 0));
    pm.insert("cover".into(), json!(cover_rel));
    pm.insert("cover_url".into(), json!(cover_url));
    pm.insert("word_count".into(), json!(crate::site_ext::count_words(&c.text)));
    pm.insert("lang".into(), json!(if c.lang.trim().is_empty() { site.get_or("locale", "zh-CN") } else { c.lang.clone() }));
    pm.insert("translation_key".into(), json!(c.translation_key));
    pm.insert("translations".into(), Value::Array(translations.clone()));
    pm.insert("attachments".into(), Value::Array(attachments.clone()));
    pm.insert("related".into(), Value::Array(related.clone()));
    let post_json = Value::Object(pm);
    let mut em = serde_json::Map::with_capacity(17);
    // post 与 page_content 两个模板变量保存同一份内容：整棵 Value 树只在此处深拷贝一次，其余全部移动
    em.insert("post".into(), post_json.clone());
    em.insert("page_content".into(), post_json);
    em.insert("fields".into(), fields_val);
    em.insert("prev".into(), bundle.prev_val.clone());
    em.insert("next".into(), bundle.next_val.clone());
    em.insert("comments".into(), Value::Array(comments));
    em.insert("comment_open".into(), json!(comment_open));
    em.insert("comment_cid".into(), json!(c.id));
    em.insert("metas".into(), bundle.metas_val.clone());
    em.insert("posts".into(), Value::Array(Vec::new()));
    em.insert("pagination".into(), json!({"page":1,"total_pages":1,"total":0,"items":[]}));
    em.insert("query".into(), Value::String(String::new()));
    em.insert("translations".into(), Value::Array(translations.clone()));
    em.insert("attachments".into(), Value::Array(attachments));
    em.insert("related".into(), Value::Array(related));
    // B3：hreflang 备选页（自身 + 同组译文）
    let mut alternates: Vec<Value> = Vec::new();
    let self_lang = if c.lang.trim().is_empty() { site.get_or("locale", "zh-CN") } else { c.lang.clone() };
    alternates.push(json!({"lang": self_lang, "url": bundle.url}));
    for t in &translations {
        alternates.push(t.clone());
    }
    em.insert("alternates".into(), Value::Array(alternates.clone()));
    let mut page_val = bundle.page_val.clone();
    if let Some(po) = page_val.as_object_mut() {
        po.insert("alternates".into(), Value::Array(alternates));
        po.insert("lang".into(), json!(self_lang));
    }
    let ctx = base_ctx(page_val, Value::Object(em));
    // B9 模板查找链：自定义 template > post-<type>.html > post-<分类>.html > single_<type>.html > post.html
    let template = if !c.template.trim().is_empty() {
        c.template.trim().to_string()
    } else if c.r#type == "page" {
        "page.html".to_string()
    } else {
        let by_cat = bundle
            .categories_val
            .as_array()
            .and_then(|a| a.first())
            .and_then(|m| m.get("slug"))
            .and_then(|v| v.as_str())
            .map(|slug| format!("post-{slug}.html"))
            .unwrap_or_default();
        let chain: Vec<String> = vec![
            format!("post-{}.html", c.r#type),
            by_cat,
            format!("single_{}.html", c.r#type),
            "post.html".to_string(),
        ];
        chain
            .into_iter()
            .find(|t| !t.is_empty() && rt.has_template(t))
            .unwrap_or_else(|| "post.html".to_string())
    };
    let html = rt.render(&template, &ctx)?;
    let d_render = t_render.elapsed();
    if trace {
        tracing::info!(
            target: "pagella::trace_render",
            kind = "content",
            id = c.id,
            rels_us = d_bundle.as_micros() as u64,
            author_us = 0u64,
            toc_us = d_toc.as_micros() as u64,
            prevnext_us = 0u64,
            comments_us = d_comments.as_micros() as u64,
            fields_us = 0u64,
            render_us = d_render.as_micros() as u64,
            total_us = t_all.elapsed().as_micros() as u64,
            "trace_render"
        );
    }

    // 命中未缓存时：正文浏览计数（仅内存累加，由维护任务周期批量落盘，渲染路径不再拿数据库写锁）
    // + action.post.view（input 为 post-info JSON；无插件挂载该钩子时跳过构造与调度）。
    if is_post && rc.count_view {
        st.record_view(c.id);
        if st.plugins.has_hook("action.post.view") {
            let view_info = json!({
                "id": c.id,
                "title": c.title,
                "slug": c.slug,
                "author_id": c.author_id,
                "created_at": c.created_at,
                "categories": &bundle.cat_names,
                "tags": &bundle.tag_names,
            });
            st.plugins
                .run_action("action.post.view", &st.db, &view_info.to_string())
                .await;
        }
    }
    Ok(CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br))
}

/// 环境变量 `PAGELLA_TRACE_RENDER=1` 时在日志输出每次渲染的分段耗时（排查用，默认关闭、无其他副作用）。
pub fn trace_render_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PAGELLA_TRACE_RENDER").map(|v| v != "0").unwrap_or(false))
}

/// 取内容的目录（h2/h3）：按 `(id, modified_at)` 缓存，内容修改即换 key 重算；条目超上限整体清空。
fn toc_cached(st: &AppState, c: &Content) -> Vec<Value> {
    let key = (c.id, c.modified_at);
    {
        let g = st.toc_cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = g.get(&key) {
            return (**v).clone();
        }
    }
    let items = toc_tree_values(extract_toc(&c.html));
    {
        let mut g = st.toc_cache.write().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 1024 {
            g.clear();
        }
        g.insert(key, Arc::new(items.clone()));
    }
    items
}


/// C5：把扁平 TOC（level 2/3）整理成树：h3 挂到最近的 h2 的 `children` 下。
fn toc_tree_values(flat: Vec<Value>) -> Vec<Value> {
    let mut roots: Vec<Value> = Vec::new();
    for item in flat {
        let lvl = item.get("level").and_then(|v| v.as_u64()).unwrap_or(2);
        if lvl == 3 {
            // 找最后一个 h2 作为父节点
            if let Some(last_h2) = roots.iter_mut().rev().find(|v| v.get("level").and_then(|x| x.as_u64()) == Some(2)) {
                if let Some(obj) = last_h2.as_object_mut() {
                    match obj.get_mut("children").and_then(|c| c.as_array_mut()) {
                        Some(arr) => arr.push(item),
                        None => {
                            obj.insert("children".into(), Value::Array(vec![item]));
                        }
                    }
                    continue;
                }
            }
        }
        let mut item = item;
        if let Some(obj) = item.as_object_mut() {
            if !obj.contains_key("children") {
                obj.insert("children".into(), Value::Array(Vec::new()));
            }
        }
        roots.push(item);
    }
    if roots.is_empty() {
        return roots;
    }
    roots
}

/// 从入库 HTML 重建 TOC（h2/h3 的 id 与文本）。
fn extract_toc(html: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(rel) = html[i..].find("<h") {
        let start = i + rel;
        let bytes = html.as_bytes();
        if start + 3 >= html.len() || bytes[start + 1] != b'h' {
            i = start + 2;
            continue;
        }
        let lvl = bytes[start + 2];
        if lvl != b'2' && lvl != b'3' {
            i = start + 3;
            continue;
        }
        let Some(gt_rel) = html[start..].find('>') else { break };
        let open = &html[start..start + gt_rel + 1];
        let Some(id_pos) = open.find("id=\"") else {
            i = start + gt_rel + 1;
            continue;
        };
        let rest = &open[id_pos + 4..];
        let Some(id_end) = rest.find('"') else {
            i = start + gt_rel + 1;
            continue;
        };
        let id = rest[..id_end].to_string();
        let close = format!("</h{}>", lvl as char);
        let body_start = start + gt_rel + 1;
        let Some(close_rel) = html[body_start..].find(&close) else { break };
        let inner = &html[body_start..body_start + close_rel];
        let text = pagella_render::strip_html(inner);
        out.push(json!({"level": (lvl - b'0'), "id": id, "text": text}));
        i = body_start + close_rel + close.len();
    }
    out
}

async fn render_not_found(
    _st: &Arc<AppState>,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    let _ = (rc, site);
    let ctx = base_ctx(
        json!({"kind": "404", "title": "页面不存在", "page_no": 1, "base_url": ""}),
        json!({
            "posts": [],
            "pagination": json!({"page":1,"total_pages":1,"total":0,"items":[]}),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("404.html", &ctx)?;
    Ok(CachedResponse::html(404, html, "no-store", Some(csp), false))
}

/// 渲染 Feed（RSS 2.0 / Atom）。缓存 300s。
pub async fn render_feed(st: &Arc<AppState>, atom: bool, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let tz = site.tz();
    let n = site.int("rss_items", 20).clamp(1, 100);
    let posts = repo::list_published(&st.db, "post", n, 0).await?;
    let post_ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
    let post_cats = repo::first_category_slugs(&st.db, &post_ids).await.unwrap_or_default();
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let feed_kind = if atom { "atom" } else { "rss" };
    let hook_feed_item = st.plugins.has_hook("filter.feed_item");
    let mut items: Vec<Value> = Vec::with_capacity(posts.len());
    for p in &posts {
        let rel = permalink(p, &site, post_cats.get(&p.id).map(String::as_str).unwrap_or(""));
        let mut title = p.title.clone();
        let mut url = format!("{site_url}{rel}");
        let mut excerpt = p.excerpt.clone();
        let mut published = p.created_at;
        let mut updated = p.modified_at.max(p.created_at);
        let mut author = String::new();
        if hook_feed_item {
            let input = json!({
                "feed": feed_kind,
                "kind": "post",
                "item": {
                    "title": title, "url": url, "published": published,
                    "updated": updated, "author": author, "summary": excerpt,
                },
            })
            .to_string();
            let out = st.plugins.run_filter("filter.feed_item", &st.db, &input).await;
            if out != input {
                if let Ok(v) = serde_json::from_str::<Value>(&out) {
                    if let Some(it) = v.get("item") {
                        if let Some(x) = it.get("title").and_then(|x| x.as_str()) {
                            title = x.chars().take(500).collect();
                        }
                        if let Some(x) = it.get("url").and_then(|x| x.as_str()) {
                            if x.starts_with('/') {
                                url = format!("{site_url}{x}");
                            } else if x.starts_with("http://") || x.starts_with("https://") {
                                url = x.to_string();
                            }
                        }
                        if let Some(n) = it.get("published").and_then(|x| x.as_i64()) {
                            published = n;
                        }
                        if let Some(n) = it.get("updated").and_then(|x| x.as_i64()) {
                            updated = n;
                        }
                        if let Some(x) = it.get("author").and_then(|x| x.as_str()) {
                            author = x.chars().take(100).collect();
                        }
                        if let Some(x) = it.get("summary").and_then(|x| x.as_str()) {
                            excerpt = x.chars().take(20000).collect();
                        }
                    }
                }
            }
        }
        items.push(json!({
            "title": title,
            "url": url,
            "pub_rfc2822": fmt_rss(published, tz),
            "updated_rfc3339": fmt_rfc3339(updated, tz),
            "excerpt": excerpt,
            "author": author,
            "html": p.html,
        }));
    }
    let ctx = json!({
        "site": site.site_json().clone(),
        "site_url": site_url,
        "posts": items,
        "last_build_rfc2822": fmt_rss(now(), tz),
        "last_build_rfc3339": fmt_rfc3339(now(), tz),
    });
    let csp = csp_with_nonce(nonce);
    let (content_type, raw_xml) = if atom {
        ("application/atom+xml; charset=utf-8", rt.render_or("feed_atom.xml.j2", ATOM_FALLBACK, &ctx)?)
    } else {
        ("application/rss+xml; charset=utf-8", rt.render_or("feed.xml.j2", RSS_FALLBACK, &ctx)?)
    };
    let xml = apply_feed_filter(st, raw_xml).await;
    Ok(CachedResponse::new(
        200,
        content_type,
        xml,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp)],
        st.cfg.cache.static_br,
    ))
}

/// `filter.feed`：input `{"xml": "..."}` → 返回 `{"xml": "..."}`（兼容裸字符串）。
async fn apply_feed_filter(st: &Arc<AppState>, xml: String) -> String {
    let input = json!({"xml": &xml}).to_string();
    let out = st.plugins.run_filter("filter.feed", &st.db, &input).await;
    if out == input {
        return xml;
    }
    match serde_json::from_str::<Value>(&out) {
        Ok(Value::Object(map)) => map
            .get("xml")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or(xml),
        Ok(Value::String(s)) => s,
        _ => out,
    }
}

const RSS_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom">
<channel>
<title>{{ site.name }}</title>
<link>{{ site_url }}/</link>
<atom:link href="{{ site_url }}/feed/" rel="self" type="application/rss+xml"/>
<description>{{ site.description or site.tagline }}</description>
<language>{{ site.locale }}</language>
<lastBuildDate>{{ last_build_rfc2822 }}</lastBuildDate>
{% for p in posts %}<item>
<title>{{ p.title }}</title>
<link>{{ p.url }}</link>
<guid isPermaLink="true">{{ p.url }}</guid>
<pubDate>{{ p.pub_rfc2822 }}</pubDate>
<description>{{ p.excerpt }}</description>
</item>
{% endfor %}</channel>
</rss>
"#;

const ATOM_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
<title>{{ site.name }}</title>
<link href="{{ site_url }}/" rel="alternate"/>
<link href="{{ site_url }}/feed/atom/" rel="self"/>
<id>{{ site_url }}/</id>
<updated>{{ last_build_rfc3339 }}</updated>
{% for p in posts %}<entry>
<title>{{ p.title }}</title>
<link href="{{ p.url }}" rel="alternate"/>
<id>{{ p.url }}</id>
<updated>{{ p.updated_rfc3339 }}</updated>
<summary>{{ p.excerpt }}</summary>
</entry>
{% endfor %}</feed>
"#;

/// Sitemap（W3C Datetime）。
pub async fn render_sitemap(st: &Arc<AppState>, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let tz = site.tz();
    if !site.bool("sitemap_enabled", true) {
        return Ok(CachedResponse::new(
            404,
            "text/plain; charset=utf-8",
            "sitemap disabled\n",
            vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
            false,
        ));
    }
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let contents = repo::all_published_for_static(&st.db).await?;
    let cids: Vec<i64> = contents.iter().map(|c| c.id).collect();
    let ccats = repo::first_category_slugs(&st.db, &cids).await.unwrap_or_default();
    let mut urls: Vec<Value> = vec![json!({"loc": format!("{site_url}/"), "lastmod": fmt_rfc3339(now(), tz)})];
    for c in &contents {
        urls.push(json!({
            "loc": format!("{site_url}{}", permalink(c, &site, ccats.get(&c.id).map(String::as_str).unwrap_or(""))),
            "lastmod": fmt_rfc3339(c.modified_at.max(c.created_at), tz),
        }));
    }
    for m in repo::meta_list(&st.db, "category").await? {
        urls.push(json!({"loc": format!("{site_url}/category/{}/", m.slug)}));
    }
    for m in repo::meta_list(&st.db, "tag").await? {
        urls.push(json!({"loc": format!("{site_url}/tag/{}/", m.slug)}));
    }
    // 插件注册：自定义内容类型归档与自定义分类法术语
    let regs = site_ext::regs();
    for t in &regs.content_types {
        urls.push(json!({"loc": format!("{site_url}/{}/", t.base)}));
    }
    for tx in &regs.taxonomies {
        for m in repo::meta_list(&st.db, &tx.name).await.unwrap_or_default() {
            urls.push(json!({"loc": format!("{site_url}/{}/{}/", tx.base, m.slug)}));
        }
    }
    // 作者归档
    for u in repo::list_public_authors(&st.db).await.unwrap_or_default() {
        urls.push(json!({"loc": format!("{site_url}/author/{}/", u.slug)}));
    }
    let ctx = json!({"site": site.site_json().clone(), "site_url": site_url, "urls": urls});
    let xml = rt.render_or("sitemap.xml.j2", SITEMAP_FALLBACK, &ctx)?;
    Ok(CachedResponse::new(
        200,
        "application/xml; charset=utf-8",
        xml,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
        st.cfg.cache.static_br,
    ))
}

const SITEMAP_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
{% for u in urls %}<url><loc>{{ u.loc }}</loc>{% if u.lastmod %}<lastmod>{{ u.lastmod }}</lastmod>{% endif %}</url>
{% endfor %}</urlset>
"#;

/// robots.txt。
pub async fn render_robots(st: &Arc<AppState>, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let sitemap_on = site.bool("sitemap_enabled", true);
    let ctx = json!({"site": site.site_json().clone(), "site_url": site_url, "sitemap_enabled": sitemap_on});
    let txt = rt.render_or("robots.txt.j2", ROBOTS_FALLBACK, &ctx)?;
    Ok(CachedResponse::new(
        200,
        "text/plain; charset=utf-8",
        txt,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
        false,
    ))
}

const ROBOTS_FALLBACK: &str = "User-agent: *\nAllow: /\nDisallow: /admin/\nDisallow: /search\n{% if sitemap_enabled %}Sitemap: {{ site_url }}/sitemap.xml\n{% endif %}";

/// 维护模式页（503）。
pub fn render_maintenance(st: &Arc<AppState>, nonce: &str) -> CachedResponse {
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let name = pagella_render::escape_html(&site.get_or("site_name", "Pagella"));
    let desc = pagella_render::escape_html(&site.get_or("site_description", "站点维护中，请稍后访问。"));
    let critical = format!("/assets/themes/{}/critical.css", rt.slug);
    let css = format!("/assets/themes/{}/paper.css", rt.slug);
    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"robots\" content=\"noindex\"><title>{name} · 维护中</title><link rel=\"stylesheet\" href=\"{critical}\"><link rel=\"stylesheet\" href=\"{css}\"></head><body class=\"maint\"><main class=\"container\"><div class=\"seal\">维</div><h1>站点维护中</h1><p>{desc}</p><p class=\"muted\">预计很快恢复，请稍后刷新。</p></main></body></html>"
    );
    CachedResponse::html(503, html, "no-store", Some(&csp_with_nonce(nonce)), false)
}

/// `/healthz` JSON（no-store，不走缓存）。
pub async fn render_healthz(st: &Arc<AppState>) -> Value {
    let site = st.site_opts();
    let db_ok = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&st.db.pool)
        .await
        .is_ok();
    // 启动迁移后 schema 不再变化：直接用启动快照，省一次 PRAGMA user_version 查询。
    let schema = st.schema_version;
    let (post_entries, post_bytes, list_entries, list_bytes) = st.cache.bucket_sizes();
    let entries = post_entries + list_entries;
    let cs = st.cache.stats();
    let (hits, misses, waits, evictions, expired, bypass) = cs.totals();
    let rate = if hits + misses > 0 {
        (hits as f64) / ((hits + misses) as f64)
    } else {
        0.0
    };
    let plugins: Vec<String> = st
        .plugins
        .list()
        .into_iter()
        .filter(|p| p.enabled && p.runnable)
        .map(|p| p.id)
        .collect();
    let (mem_events, mem_login_fails, mem_pending_2fa) = st.mem_stats();
    let comment_vers = st.comment_vers.read().unwrap_or_else(|e| e.into_inner()).len();
    // 分桶原始计数（0.8.2 观测补全）：hits/misses/waits 为该桶来源；evictions=容量淘汰，expired=TTL 过期。
    let bucket_json = |b: &crate::cache::BucketCounters, entries: u64, bytes: u64| {
        json!({
            "entries": entries,
            "weighted_bytes": bytes,
            "hits": b.hits.load(std::sync::atomic::Ordering::Relaxed),
            "misses": b.misses.load(std::sync::atomic::Ordering::Relaxed),
            "waits": b.waits.load(std::sync::atomic::Ordering::Relaxed),
            "evictions": b.evictions.load(std::sync::atomic::Ordering::Relaxed),
            "expired": b.expired.load(std::sync::atomic::Ordering::Relaxed),
        })
    };
    let search_entries = st.cache.search_entry_count();
    let search_bytes = st.cache.search_weighted_size();
    let mut v = json!({
        "status": if db_ok { "ok" } else { "degraded" },
        "version": APP_VERSION,
        "schema": schema,
        "theme": site.theme(),
        "plugins": plugins,
        "db": if db_ok { "ok" } else { "error" },
        "cache_entries": entries,
        "cache_hit_rate": (rate * 1000.0).round() / 1000.0,
        "cache_hits": hits,
        "cache_misses": misses,
        "cache_waits": waits,
        "cache_bypass": bypass,
        "cache_evictions": evictions,
        "cache_expired": expired,
        "cache_weighted_bytes": st.cache.weighted_size(),
        "cache_max_bytes": st.cache.max_bytes(),
        "cache_post": bucket_json(&cs.post, post_entries, post_bytes),
        "cache_list": bucket_json(&cs.list, list_entries, list_bytes),
        "cache_search": bucket_json(&cs.search, search_entries, search_bytes),
        "search_entries": search_entries,
        "search_weighted_bytes": search_bytes,
        "mem_events": mem_events,
        "mem_login_fails": mem_login_fails,
        "mem_pending_2fa": mem_pending_2fa,
        "comment_vers": comment_vers,
        "list_ver": st.list_cache_ver(),
        "uptime_sec": now() - st.started_at,
        "content_types": site_ext::regs().content_types.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "taxonomies": site_ext::regs().taxonomies.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
    });
    if std::env::var_os("PAGELLA_MEMSTATS").is_some() {
        unsafe {
            let p = libmimalloc_sys::mi_stats_get_json(
                0,
                std::ptr::null::<std::os::raw::c_char>() as *mut _,
            );
            if !p.is_null() {
                let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
                libmimalloc_sys::mi_free(p as *mut _);
                if let Ok(mut m) = serde_json::from_str::<Value>(&s) {
                    v["mimalloc"] = m.take();
                } else {
                    v["mimalloc_raw"] = Value::String(s);
                }
            }
        }
    }
    v
}

/// 供后台与工具使用：把客户端 IP 转 ip_prefix（占位，保持 API 稳定）。
pub fn ip_pref(ip: &str) -> String {
    ip_prefix(ip)
}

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
