use super::*;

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

pub(crate) fn parse_page_no(s: &str) -> Option<u32> {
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

pub(crate) fn parse_year(s: &str) -> Option<i32> {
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

pub(crate) fn meta_url(m: &Meta) -> String {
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
