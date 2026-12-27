//! 0.8.1 站点扩展支撑：插件注册表内存镜像、主题数据后端（受控取数）、菜单与小工具渲染。
//!
//! 主题模板只能通过白名单函数（`query_posts` / `get_post` / `query_terms` / `get_user` /
//! `theme_region` / `widget_area` / `menu`）访问站点数据；这些函数经 `theme_backend` 注入的
//! 宿主桥回到本模块，按只读公开口径查询（仅 `publish` 内容，不暴露草稿与用户邮箱）。

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock, Weak};

use serde_json::{json, Value};

use pagella_core::models::{Content, Meta, User};
use pagella_core::repo;
use pagella_core::util::now;
use pagella_plugin::registry::{ContentTypeDef, Registrations, TaxonomyDef};

use crate::render_public;
use crate::{AppState, SiteOptions};

// ---------------------------------------------------------------------------
// 注册表镜像（供无状态的 permalink() / 路由解析读取）
// ---------------------------------------------------------------------------

static REG: RwLock<Option<Arc<Registrations>>> = RwLock::new(None);
/// 是否有插件注册了自定义类型/分类法/单篇路由：无注册时路由解析直接跳过（默认站点热路径零开销）。
static HAS_CUSTOM_ROUTES: AtomicBool = AtomicBool::new(false);

/// 从插件引擎刷新注册表内存镜像（启动与每次插件重载后调用）。
pub fn refresh_registry(st: &AppState) {
    let regs = Arc::new(st.plugins.registrations());
    HAS_CUSTOM_ROUTES.store(
        !regs.content_types.is_empty() || !regs.taxonomies.is_empty(),
        Ordering::Release,
    );
    *REG.write().unwrap_or_else(|e| e.into_inner()) = Some(regs);
}

pub fn regs() -> Arc<Registrations> {
    if let Some(r) = REG.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return r.clone();
    }
    static EMPTY: OnceLock<Arc<Registrations>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Registrations::default())).clone()
}

pub fn has_custom_routes() -> bool {
    HAS_CUSTOM_ROUTES.load(Ordering::Acquire)
}

pub fn type_def(kind: &str) -> Option<ContentTypeDef> {
    regs().content_types.iter().find(|t| t.name == kind).cloned()
}

pub fn type_base(kind: &str) -> Option<String> {
    regs().content_types.iter().find(|t| t.name == kind).map(|t| t.base.clone())
}

pub fn type_by_base(base: &str) -> Option<ContentTypeDef> {
    regs().content_types.iter().find(|t| t.base == base).cloned()
}

pub fn is_registered_type(kind: &str) -> bool {
    matches!(kind, "post" | "page") || regs().content_types.iter().any(|t| t.name == kind)
}

pub fn tax_def(tax: &str) -> Option<TaxonomyDef> {
    regs().taxonomies.iter().find(|t| t.name == tax).cloned()
}

pub fn tax_base(tax: &str) -> String {
    match tax {
        "category" => "category".to_string(),
        "tag" => "tag".to_string(),
        other => tax_def(other).map(|t| t.base).unwrap_or_else(|| other.to_string()),
    }
}

pub fn tax_by_base(base: &str) -> Option<TaxonomyDef> {
    regs().taxonomies.iter().find(|t| t.base == base).cloned()
}

/// 术语归档允许出现的内容类型（空数组 = 全部非页面类型）。
pub fn taxonomy_types(tax: &str) -> Vec<String> {
    match tax {
        "category" | "tag" => Vec::new(),
        other => tax_def(other)
            .map(|t| {
                let list = t.content_types;
                if list.is_empty() || list.iter().any(|x| x == "*") {
                    Vec::new()
                } else {
                    list
                }
            })
            .unwrap_or_default(),
    }
}

/// 术语归档链接：分类 `/category/{slug}/`，标签 `/tag/{slug}/`，自定义分类法 `/{base}/{slug}/`。
pub fn term_url(m: &Meta) -> String {
    format!("/{}/{}/", tax_base(&m.r#type), m.slug)
}

// ---------------------------------------------------------------------------
// 主题宿主桥
// ---------------------------------------------------------------------------

/// 主题数据函数在同步模板渲染中被调用：
/// - 多线程运行时（生产请求处理）：`block_in_place` + `block_on` 复用当前运行时；
/// - 单线程运行时（静态重建线程）或没有运行时上下文：另起线程 + 临时 current_thread 运行时执行，
///   避免在单线程运行时上阻塞 / 死锁（查询与插件调用只依赖 `AppState` 的共享状态）。
fn block_on_async<F: Future + Send + 'static>(fut: F) -> Result<F::Output, String>
where
    F::Output: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            Ok(tokio::task::block_in_place(|| h.block_on(fut)))
        }
        _ => {
            let handle = std::thread::Builder::new()
                .name("pagella-theme-query".into())
                .spawn(move || -> Result<F::Output, String> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| e.to_string())?;
                    Ok(rt.block_on(fut))
                })
                .map_err(|e| e.to_string())?;
            handle
                .join()
                .map_err(|_| "主题数据查询线程异常退出".to_string())?
        }
    }
}

const HOOK_FILTER_THEME_REGION: &str = "filter.theme_region";

/// 构造注入到 ThemeEngine 的宿主桥（持弱引用避免 `state → themes → backend → state` 环）。
/// 0.8.1：菜单与小工具区域（未挂插件区域钩子时）走同步快路径——直接读站点选项快照/版本缓存，
/// 不再进入 `block_in_place` + 临时异步上下文，也不做 JSON 字符串往返。
pub fn theme_backend(st: &Arc<AppState>) -> pagella_theme::ThemeBackend {
    let weak: Weak<AppState> = Arc::downgrade(st);
    Arc::new(move |op: &str, args: Value| -> Result<Value, String> {
        let Some(st) = weak.upgrade() else {
            return Err("应用状态已释放".to_string());
        };
        match op {
            "menu" => {
                let name = args.get("name").and_then(|x| x.as_str()).unwrap_or("main");
                let site = st.site_opts();
                Ok(Value::Array(site.menu_items(name)))
            }
            "widget_area" => {
                let name = args.get("name").and_then(|x| x.as_str()).unwrap_or("");
                if !valid_widget_area(name) {
                    return Ok(json!({"html": ""}));
                }
                let site = st.site_opts();
                let has_plugin = st.plugins.has_hook(HOOK_FILTER_THEME_REGION);
                if !has_plugin {
                    let Some(_) = site.widget_area_cfg(name) else {
                        return Ok(json!({"html": ""}));
                    };
                    if let Some(html) = cached_widget_html(&st, site.epoch(), name) {
                        return Ok(json!({"html": html.as_ref()}));
                    }
                }
                let name_s = name.to_string();
                let st2 = st.clone();
                let out = block_on_async(async move {
                    let site = st2.site_opts();
                    let mut html = widget_builtin_html(&st2, &site, &name_s).await;
                    if st2.plugins.has_hook(HOOK_FILTER_THEME_REGION) {
                        let extra = st2
                            .plugins
                            .run_theme_region(&st2.db, &format!("widget_area:{name_s}"), &json!({"area": name_s}))
                            .await;
                        html.push_str(&extra);
                    }
                    Ok::<String, String>(html)
                })?;
                match out {
                    Ok(html) => Ok(json!({"html": html})),
                    Err(e) => Err(e),
                }
            }
            "theme_region" => {
                if !st.plugins.has_hook(HOOK_FILTER_THEME_REGION) {
                    return Ok(json!({"html": ""}));
                }
                let name = args.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let extra = args.get("args").cloned().unwrap_or(json!({}));
                let st2 = st.clone();
                match block_on_async(async move {
                    Ok::<String, String>(st2.plugins.run_theme_region(&st2.db, &name, &extra).await)
                })? {
                    Ok(html) => Ok(json!({"html": html})),
                    Err(e) => Err(e),
                }
            }
            _ => {
                let op_s = op.to_string();
                let st2 = st.clone();
                match block_on_async(async move { theme_op(&st2, &op_s, &args).await })? {
                    Ok(v) => Ok(v),
                    Err(e) => Err(e),
                }
            }
        }
    })
}

async fn theme_op(st: &Arc<AppState>, op: &str, a: &Value) -> Result<Value, String> {
    match op {
        "query_posts" => theme_query_posts(st, a).await.map(|(posts, _)| Value::Array(posts)),
        "query_posts_page" => {
            let (posts, total) = theme_query_posts(st, a).await?;
            let page = a.get("page").and_then(|x| x.as_i64()).unwrap_or(1).max(1);
            let per = a.get("per_page").or_else(|| a.get("limit")).and_then(|x| x.as_i64()).unwrap_or(10).clamp(1, 50);
            Ok(json!({"posts": posts, "total": total, "page": page, "per_page": per, "total_pages": ((total + per - 1) / per).max(1)}))
        }
        "get_post" => theme_get_post(st, a).await,
        // 站点统计（侧栏作者卡）：已发布文章数、分类/标签数、总字符数（万字展示用）。
        "site_stats" => {
            let posts: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM contents WHERE status = 'publish' AND type = 'post'",
            )
            .fetch_one(&st.db.pool)
            .await
            .map_err(|e| e.to_string())?;
            let chars: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(LENGTH(text)), 0) FROM contents WHERE status = 'publish' AND type = 'post'",
            )
            .fetch_one(&st.db.pool)
            .await
            .map_err(|e| e.to_string())?;
            let categories = repo::meta_list(&st.db, "category").await.map(|v| v.len()).unwrap_or(0);
            let tags = repo::meta_list(&st.db, "tag").await.map(|v| v.len()).unwrap_or(0);
            Ok(json!({
                "posts": posts,
                "categories": categories,
                "tags": tags,
                "chars": chars,
            }))
        }
        "query_terms" => theme_query_terms(st, a).await,
        "get_user" => theme_get_user(st, a).await,
        "menu" => {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("main");
            Ok(Value::Array(menu_items(st, name)))
        }
        "theme_region" => {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let extra = a.get("args").cloned().unwrap_or(json!({}));
            let html = st.plugins.run_theme_region(&st.db, name, &extra).await;
            Ok(json!({"html": html}))
        }
        "widget_area" => {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let html = render_widget_area(st, name).await;
            Ok(json!({"html": html}))
        }
        // B4：相关内容（按标签/分类/摘要相似度打分，写入时已算好）
        "related_posts" => {
            let id = a
                .get("id")
                .or_else(|| a.get("post_id"))
                .and_then(|x| x.as_i64())
                .or_else(|| a.get("post").and_then(|p| p.get("id")).and_then(|x| x.as_i64()))
                .unwrap_or(0);
            let limit = a.get("limit").and_then(|x| x.as_i64()).unwrap_or(5).clamp(1, 20);
            let pairs = repo::related_for(&st.db, id, limit).await.unwrap_or_default();
            let mut out = Vec::new();
            for (rid, _score) in pairs {
                if let Ok(Some(c)) = repo::content_by_id(&st.db, rid).await {
                    if c.status != "publish" {
                        continue;
                    }
                    let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
                    let fields: Vec<(String, String)> = repo::fields_for_content(&st.db, c.id)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|f| (f.name, f.value))
                        .collect();
                    out.push(theme_card(st, &c, &rels, &fields).await);
                }
            }
            Ok(Value::Array(out))
        }
        // B1：image(src|id, w,h,mode,anchor,fm,q) 生成签名派生 URL
        "image" => {
            let src = a.get("src").and_then(|x| x.as_str()).map(|s| s.to_string());
            let id = a.get("id").and_then(|x| x.as_i64());
            let rel = if let Some(s) = src {
                let t = s.trim_start_matches('/');
                t.strip_prefix("media/").unwrap_or(t).to_string()
            } else if let Some(id) = id {
                match repo::media_by_id(&st.db, id).await {
                    Ok(Some(m)) => m.path,
                    _ => return Err("image: 媒体不存在".to_string()),
                }
            } else {
                return Err("image: 需要 src 或 id".to_string());
            };
            let w = a.get("w").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let h = a.get("h").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let mode = match a.get("mode").and_then(|x| x.as_str()).unwrap_or("fit") {
                "fill" | "crop" => "fill",
                _ => "fit",
            };
            let anchor = match a.get("anchor").and_then(|x| x.as_str()).unwrap_or("center") {
                v @ ("center" | "top" | "bottom" | "left" | "right") => v,
                _ => "center",
            };
            let fm = match a.get("fm").and_then(|x| x.as_str()).unwrap_or("webp") {
                v @ ("webp" | "jpg" | "jpeg" | "png") => v,
                _ => "webp",
            };
            let q = a.get("q").and_then(|x| x.as_u64()).unwrap_or(80).clamp(1, 100) as u32;
            let src_url = format!("/media/{rel}");
            // SVG 为矢量图：直接返回原图 URL，不走位图派生管线（派生解码会失败）。
            if (w == 0 && h == 0) || crate::media::is_svg_path(&rel) {
                return Ok(json!({"url": src_url, "src": src_url, "derived": false}));
            }
            let w = w.min(crate::media::DERIVED_MAX_DIM);
            let h = h.min(crate::media::DERIVED_MAX_DIM);
            let url = crate::media::derived_url(st, &rel, w, h, mode, anchor, fm, q);
            let derived = url.starts_with("/media/derived/");
            Ok(json!({"url": url, "src": src_url, "width": w, "height": h, "derived": derived}))
        }
        other => Err(format!("未知主题后端操作: {other}")),
    }
}

fn str_list_arg(a: &Value, key: &str) -> Vec<String> {
    a.get(key)
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).take(20).collect())
        .unwrap_or_default()
}

/// 内容 → `(cover, cover_url)`：封面相对路径（用于 `image()` 派生图）与绝对 URL。
/// 未设置封面或媒体记录缺失时都返回 `(None, None)`，历史数据不会让页面报错。
pub(crate) async fn content_cover(st: &Arc<AppState>, cover_media_id: Option<i64>) -> (Option<String>, Option<String>) {
    match cover_media_id {
        Some(mid) if mid > 0 => match repo::media_by_id(&st.db, mid).await {
            Ok(Some(m)) => (
                Some(format!("/media/{}", m.path)),
                Some(format!("{}/media/{}", st.site_opts().site_url_trimmed(), m.path)),
            ),
            _ => (None, None),
        },
        _ => (None, None),
    }
}

/// 粗略字数：CJK 字符每个算 1，连续的拉丁字母/数字串算 1 个词。
/// 只做展示用途（"约 N 千字"），不追求与编辑器字数统计逐字一致。
pub(crate) fn count_words(text: &str) -> usize {
    let mut n = 0usize;
    let mut in_word = false;
    for ch in text.chars() {
        let c = ch as u32;
        let cjk = (0x3400..=0x4DBF).contains(&c)
            || (0x4E00..=0x9FFF).contains(&c)
            || (0xF900..=0xFAFF).contains(&c)
            || (0x3040..=0x30FF).contains(&c)
            || (0xAC00..=0xD7AF).contains(&c);
        if cjk {
            n += 1;
            in_word = false;
        } else if ch.is_alphanumeric() {
            if !in_word {
                n += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    n
}

pub(crate) async fn theme_card(st: &Arc<AppState>, c: &Content, rels: &[Meta], fields: &[(String, String)]) -> Value {
    let site = st.site_opts();
    let url = render_public::permalink(c, &site, render_public::first_category_slug(rels));
    let mut fm = serde_json::Map::new();
    for (k, v) in fields {
        fm.insert(k.clone(), Value::String(v.clone()));
    }
    let (cover, cover_url) = content_cover(st, c.cover_media_id).await;
    json!({
        "id": c.id,
        "ID": c.id,
        "type": c.r#type,
        "title": c.title,
        "post_title": c.title,
        "slug": c.slug,
        "url": url,
        "permalink": url,
        "excerpt": c.excerpt,
        "created_at": c.created_at,
        "post_date": c.created_at,
        "modified_at": c.modified_at,
        "comments_num": c.comments_num,
        "comment_count": c.comments_num,
        "views": c.views,
        "sticky": c.sticky != 0,
        "cover": cover,
        "cover_url": cover_url,
        "word_count": count_words(&c.text),
        "metas": rels.iter().map(render_public::meta_json_pub).collect::<Vec<_>>(),
        "categories": rels.iter().filter(|m| m.r#type == "category").map(render_public::meta_json_pub).collect::<Vec<_>>(),
        "tags": rels.iter().filter(|m| m.r#type == "tag").map(render_public::meta_json_pub).collect::<Vec<_>>(),
        "fields": Value::Object(fm),
    })
}

async fn theme_query_posts(st: &Arc<AppState>, a: &Value) -> Result<(Vec<Value>, i64), String> {
    let mut types = str_list_arg(a, "types");
    if let Some(t) = a.get("type").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
        types = vec![t.trim().to_string()];
    }
    // 名称便捷参数：category / tag / taxonomy+term
    let mut meta_ids: Vec<i64> = a
        .get("meta_ids")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_i64()).filter(|i| *i > 0).take(200).collect())
        .unwrap_or_default();
    for (tax, key) in [("category", "category"), ("tag", "tag"), ("", "term")] {
        let tax_name = if tax.is_empty() {
            a.get("taxonomy").and_then(|x| x.as_str()).unwrap_or("").to_string()
        } else {
            tax.to_string()
        };
        let term = a.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if tax_name.is_empty() || term.is_empty() {
            continue;
        }
        let all = repo::meta_list(&st.db, &tax_name).await.map_err(|e| e.to_string())?;
        let hit = all.iter().find(|m| m.slug == term || m.name == term);
        let Some(m) = hit else { return Ok((Vec::new(), 0)) };
        let ids = repo::meta_descendant_ids(&st.db, &tax_name, m.id).await.unwrap_or_else(|_| vec![m.id]);
        if ids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        meta_ids.extend(ids.into_iter().take(200));
    }
    let author_id = match a.get("author") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(sl)) => repo::user_by_slug(&st.db, sl).await.ok().flatten().map(|u| u.id),
        _ => a.get("author_id").and_then(|x| x.as_i64()),
    };
    let order = match a.get("order").and_then(|x| x.as_str()).unwrap_or("newest") {
        "oldest" => "oldest",
        "views" => "views",
        "sticky" => "sticky",
        _ => "newest",
    };
    let offset = a.get("offset").and_then(|x| x.as_i64()).or_else(|| {
        let page = a.get("page").and_then(|x| x.as_i64()).filter(|p| *p > 1)?;
        let per = a.get("per_page").or_else(|| a.get("limit")).and_then(|x| x.as_i64()).unwrap_or(10);
        Some((page - 1) * per)
    });
    let pq = repo::PublicQuery {
        types,
        author_id,
        meta_ids,
        sticky_only: a.get("sticky_only").or_else(|| a.get("sticky")).and_then(|x| x.as_bool()).unwrap_or(false),
        search: a.get("search").or_else(|| a.get("s")).and_then(|x| x.as_str()).map(|x| x.to_string()),
        exclude_ids: a
            .get("exclude")
            .or_else(|| a.get("exclude_ids"))
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_i64()).filter(|i| *i > 0).take(200).collect())
            .unwrap_or_default(),
        order: order.to_string(),
        limit: a.get("limit").or_else(|| a.get("per_page")).and_then(|x| x.as_i64()).unwrap_or(10).clamp(1, 50),
        offset: offset.unwrap_or(0).clamp(0, 10_000),
    };
    let (rows, total) = repo::query_public(&st.db, &pq).await.map_err(|e| e.to_string())?;
    let ids: Vec<i64> = rows.iter().map(|c| c.id).collect();
    let rels = repo::rels_for_contents(&st.db, &ids).await.unwrap_or_default();
    let fields = repo::fields_for_contents(&st.db, &ids).await.unwrap_or_default();
    let mut out = Vec::with_capacity(rows.len());
    for c in &rows {
        let r = rels.get(&c.id).map(|v| v.as_slice()).unwrap_or(&[]);
        let f: Vec<(String, String)> = fields
            .get(&c.id)
            .map(|v| v.iter().map(|x| (x.name.clone(), x.value.clone())).collect())
            .unwrap_or_default();
        out.push(theme_card(st, c, r, &f).await);
    }
    Ok((out, total))
}

async fn theme_get_post(st: &Arc<AppState>, a: &Value) -> Result<Value, String> {
    let c = if let Some(id) = a.get("id").and_then(|x| x.as_i64()) {
        repo::content_by_id(&st.db, id).await.map_err(|e| e.to_string())?
    } else {
        let slug = a.get("slug").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if slug.is_empty() {
            return Ok(Value::Null);
        }
        let ty = a.get("type").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("post");
        repo::content_by_slug(&st.db, ty, &slug).await.map_err(|e| e.to_string())?
    };
    let Some(c) = c.filter(|c| c.status == "publish") else {
        return Ok(Value::Null);
    };
    let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
    let fields: Vec<(String, String)> = repo::fields_for_content(&st.db, c.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    let mut v = theme_card(st, &c, &rels, &fields).await;
    if let Some(o) = v.as_object_mut() {
        o.insert("html".into(), json!(c.html));
        o.insert("content".into(), json!(c.html));
        o.insert("text".into(), json!(c.text));
        o.insert("cover_media_id".into(), json!(c.cover_media_id));
        o.insert("allow_comment".into(), json!(c.allow_comment != 0));
    }
    Ok(v)
}

async fn theme_query_terms(st: &Arc<AppState>, a: &Value) -> Result<Value, String> {
    let tax = a
        .get("taxonomy")
        .or_else(|| a.get("type"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("category")
        .to_string();
    let mut rows = repo::meta_list(&st.db, &tax).await.map_err(|e| e.to_string())?;
    if let Some(pid) = a.get("parent").or_else(|| a.get("parent_id")).and_then(|x| x.as_i64()) {
        rows.retain(|m| m.parent_id == pid);
    }
    if a.get("hide_empty").and_then(|x| x.as_bool()).unwrap_or(false) {
        rows.retain(|m| m.count > 0);
    }
    if let Some(pid) = a.get("child_of").and_then(|x| x.as_i64()) {
        if pid > 0 {
            let ids = repo::meta_descendant_ids(&st.db, &tax, pid).await.unwrap_or_default();
            rows.retain(|m| ids.contains(&m.id) && m.id != pid);
        }
    }
    let mut out: Vec<Value> = rows
        .iter()
        .map(|m| {
            json!({
                "id": m.id, "name": m.name, "slug": m.slug, "type": m.r#type,
                "description": m.description, "count": m.count,
                "parent_id": m.parent_id, "url": term_url(m),
            })
        })
        .collect();
    if a.get("order").and_then(|x| x.as_str()) == Some("count") {
        out.sort_by(|x, y| y["count"].as_i64().unwrap_or(0).cmp(&x["count"].as_i64().unwrap_or(0)));
    }
    Ok(Value::Array(out))
}

async fn theme_get_user(st: &Arc<AppState>, a: &Value) -> Result<Value, String> {
    let u: Option<User> = if let Some(id) = a.get("id").and_then(|x| x.as_i64()) {
        repo::user_by_id(&st.db, id).await.ok().flatten()
    } else {
        repo::user_by_slug(&st.db, a.get("slug").and_then(|x| x.as_str()).unwrap_or("").trim())
            .await
            .ok()
            .flatten()
    };
    Ok(match u {
        Some(u) if u.activated != 0 => json!({
            "id": u.id, "name": u.name, "slug": u.slug, "screen_name": u.screen_name,
            "display_name": if u.screen_name.trim().is_empty() { u.name.clone() } else { u.screen_name.clone() },
            "url": u.url, "role": u.role,
            "posts_url": format!("/author/{}/", u.slug),
        }),
        _ => Value::Null,
    })
}

// ---------------------------------------------------------------------------
// 菜单
// ---------------------------------------------------------------------------

/// 菜单项：读预解析的站点选项快照（options `menu.<name>`，每行 `名称 | 路径`）。
/// 主菜单为空时回退主题设置 `nav_links`；解析已在 `SiteOptions` 加载时完成，这里零查询。
pub fn menu_items(st: &AppState, name: &str) -> Vec<Value> {
    st.site_opts().menu_items(name)
}

// ---------------------------------------------------------------------------
// 小工具（按区域渲染内置小工具 + 插件区域）
// ---------------------------------------------------------------------------

pub const WIDGET_IDS: &[(&str, &str)] = &[
    ("search", "搜索"),
    ("recent_posts", "最新文章"),
    ("categories", "分类"),
    ("tags", "标签"),
    ("archives", "归档"),
];

pub fn valid_widget_area(area: &str) -> bool {
    !area.is_empty() && area.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn cached_widget_html(st: &AppState, epoch: i64, area: &str) -> Option<Arc<str>> {
    let g = st.widget_html.read().unwrap_or_else(|e| e.into_inner());
    if g.0 == epoch {
        g.1.get(area).cloned()
    } else {
        None
    }
}

/// 区域内置小工具 + 自定义 HTML（不含插件 `filter.theme_region` 追加部分）；按内容 epoch 缓存。
/// options 未配置该区域时直接返回空串（不查库、不分配）。
pub async fn widget_builtin_html(st: &Arc<AppState>, site: &SiteOptions, area: &str) -> String {
    if let Some(html) = cached_widget_html(st, site.epoch(), area) {
        return html.to_string();
    }
    let Some(cfg) = site.widget_area_cfg(area) else {
        return String::new();
    };
    let html = build_widget_builtin(st, site, cfg).await;
    let arc: Arc<str> = Arc::from(html.as_str());
    {
        let mut g = st.widget_html.write().unwrap_or_else(|e| e.into_inner());
        let epoch = site.epoch();
        if epoch >= g.0 {
            if epoch != g.0 {
                g.0 = epoch;
                g.1.clear();
            }
            if g.1.len() >= 4096 {
                g.1.clear();
            }
            g.1.insert(area.to_string(), arc);
        }
    }
    html
}

async fn build_widget_builtin(st: &Arc<AppState>, site: &SiteOptions, cfg: &crate::WidgetAreaCfg) -> String {
    let mut html = String::new();
    let esc = pagella_render::escape_html;
    for w in &cfg.widgets {
        match w.as_str() {
            "search" => html.push_str(
                "<section class=\"widget widget-search\"><h3 class=\"widget-title\">搜索</h3><form class=\"widget-search-form\" action=\"/search\" method=\"get\" role=\"search\"><input type=\"search\" name=\"q\" placeholder=\"搜索…\" aria-label=\"搜索关键词\"><button class=\"btn btn--sm\" type=\"submit\">搜索</button></form></section>",
            ),
            "recent_posts" => {
                let recent = repo::list_published(&st.db, "post", 5, 0).await.unwrap_or_default();
                let ids: Vec<i64> = recent.iter().map(|p| p.id).collect();
                let cats = repo::first_category_slugs(&st.db, &ids).await.unwrap_or_default();
                let mut items = String::new();
                for p in &recent {
                    let u = render_public::permalink(p, site, cats.get(&p.id).map(String::as_str).unwrap_or(""));
                    items.push_str(&format!("<li><a href=\"{}\">{}</a></li>", esc(&u), esc(&p.title)));
                }
                html.push_str(&format!(
                    "<section class=\"widget widget-recent\"><h3 class=\"widget-title\">最新文章</h3><ul class=\"widget-list\">{items}</ul></section>"
                ));
            }
            "categories" => {
                let cats = repo::meta_list(&st.db, "category").await.unwrap_or_default();
                let mut items = String::new();
                for m in cats.iter().filter(|m| m.parent_id == 0) {
                    items.push_str(&format!(
                        "<li><a href=\"/category/{}/\">{} <span class=\"n\">{}</span></a></li>",
                        esc(&m.slug),
                        esc(&m.name),
                        m.count
                    ));
                    for ch in cats.iter().filter(|c| c.parent_id == m.id) {
                        items.push_str(&format!(
                            "<li class=\"child\"><a href=\"/category/{}/\">{} <span class=\"n\">{}</span></a></li>",
                            esc(&ch.slug),
                            esc(&ch.name),
                            ch.count
                        ));
                    }
                }
                html.push_str(&format!(
                    "<section class=\"widget widget-cats\"><h3 class=\"widget-title\">分类</h3><ul class=\"widget-list\">{items}</ul></section>"
                ));
            }
            "tags" => {
                let tags = repo::meta_list(&st.db, "tag").await.unwrap_or_default();
                let items: String = tags
                    .iter()
                    .map(|m| format!("<a class=\"tag-chip\" href=\"/tag/{}/\">#{} <span class=\"n\">{}</span></a>", esc(&m.slug), esc(&m.name), m.count))
                    .collect();
                html.push_str(&format!(
                    "<section class=\"widget widget-tags\"><h3 class=\"widget-title\">标签</h3><div class=\"tag-cloud\">{items}</div></section>"
                ));
            }
            "archives" => {
                html.push_str(
                    "<section class=\"widget widget-archives\"><h3 class=\"widget-title\">归档</h3><ul class=\"widget-list\"><li><a href=\"/archives/\">全部归档</a></li></ul></section>",
                );
            }
            _ => {}
        }
    }
    if !cfg.custom_html.trim().is_empty() {
        html.push_str("<div class=\"widget widget-html\">");
        html.push_str(&cfg.custom_html);
        html.push_str("</div>");
    }
    html
}

pub async fn render_widget_area(st: &Arc<AppState>, area: &str) -> String {
    if !valid_widget_area(area) {
        return String::new();
    }
    let site = st.site_opts();
    let mut html = if site.widget_area_cfg(area).is_some() {
        widget_builtin_html(st, &site, area).await
    } else {
        String::new()
    };
    if st.plugins.has_hook(HOOK_FILTER_THEME_REGION) {
        let extra = st
            .plugins
            .run_theme_region(&st.db, &format!("widget_area:{area}"), &json!({"area": area}))
            .await;
        if !extra.trim().is_empty() {
            html.push_str(&extra);
        }
    }
    html
}

/// 当前时间戳（供小工具/主题后端扩展）。
#[allow(dead_code)]
pub fn ts_now() -> i64 {
    now()
}
