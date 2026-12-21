//! Tier 0 静态页落盘（§13.6 / v11：默认开）。
//!
//! - 落盘集合：文章页 / 独立页面 / `/` / 分类 / 标签 / 归档 `第 1 页`
//! - 产物：目录式链接写 `static/<path>/index.html` + `index.html.br`（q=11）；
//!   文件式链接（末段含 `.`，如 `/2026/03/hello.html`）写 `static/2026/03/hello.html` + 同名 `.br`；
//!   首行注释 `<!-- static:<content_epoch>:<renderer_version>:<theme>:<html_hash> -->`
//! - 原子写：`.tmp` 后 rename
//! - 维护模式：`static` 改名 `static.off.<ts>`
//! - 全站级变更：`static` 改名 `static.old.<ts>`，后台分批重建后清理

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use pagella_core::repo;
use pagella_core::util::{atomic_write as core_atomic_write, fmt_local, now, random_hex, sha256_hex};
use pagella_core::version::RENDERER_VERSION;

use crate::cache::compress_br;
use crate::http_util::{make_csrf_stateless_day, page_nonce_day};
use crate::render_public::{self, RenderCtx, Route};
use crate::AppState;

/// 评论等局部变更攒 5 秒再处理（与 README 口径一致），合并同一窗口内的多次触发。
pub const PATH_REBUILD_DEBOUNCE: Duration = Duration::from_millis(5000);
/// 全量重建（换主题、改设置、后台保存等）短防抖，合并突发写入。
pub const FULL_REBUILD_DEBOUNCE: Duration = Duration::from_millis(200);

/// 静态落盘后台队列：去重 + 防抖 + 单飞。同一时刻只有一个重建 worker（独立线程），
/// 触发方只入队不等待，HTTP 线程永远不会被 brotli q=11 压缩阻塞。
#[derive(Default)]
pub struct RebuildQueue {
    /// 全量重建的最早到期时间（`None` = 无全量待办）。
    pub full_due: Option<Instant>,
    /// 增量重建：规范路径 → 最早到期时间。
    pub paths: BTreeMap<String, Instant>,
    /// 后台 worker 是否在运行（保证单飞）。
    pub worker_running: bool,
}

/// URL 路径 → 静态文件路径：
/// - `/` → `static/index.html`
/// - `/foo/` → `static/foo/index.html`（目录式）
/// - `/2026/12/foo.html` → `static/2026/12/foo.html`（文件式：末段带 `.` 时按文件写）
pub fn file_for(static_dir: &Path, url_path: &str) -> PathBuf {
    let rel = url_path.trim_matches('/');
    if rel.is_empty() {
        return static_dir.join("index.html");
    }
    let segs: Vec<&str> = rel
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    let mut p = static_dir.to_path_buf();
    for seg in &segs {
        p.push(seg);
    }
    let last = segs.last().copied().unwrap_or("");
    if last.contains('.') {
        p
    } else {
        p.join("index.html")
    }
}

/// 首行自检注释。
pub fn banner(epoch: i64, theme: &str, html: &str) -> String {
    let hash = sha256_hex(html.as_bytes());
    format!(
        "<!-- static:{epoch}:{RENDERER_VERSION}:{theme}:{} -->\n",
        &hash[..32]
    )
}

#[cfg(test)]
mod squeeze_tests {
    use super::squeeze_blank;

    #[test]
    fn squeezes_only_inter_tag_blanks() {
        let h = "<div>\n  <p>hello</p>\n  <pre> a  b\n c </pre>\n</div>";
        let o = squeeze_blank(h);
        assert!(o.contains("<div><p>hello</p><pre> a  b\n c </pre>"), "{o}");
        assert!(o.contains("</div>"), "{o}");
    }

    #[test]
    fn keeps_script_verbatim() {
        let h = "<div>\n<script>if (a) {  b( ); }</script>\n</div>";
        let o = squeeze_blank(h);
        assert!(o.contains("<script>if (a) {  b( ); }</script>"), "{o}");
        assert!(o.contains("<div><script>"), "{o}");
    }
}

/// 静态页原子写：内部改走 core 的 `atomic_write`（同目录唯一 tmp + write_all → 文件 fsync →
/// rename → 父目录 fsync，审计 #4）。保留本函数签名（`std::io::Result`）供既有调用方，
/// 失败原因经 anyhow 链转 io::Error 透传；Windows rename 覆盖不了已存在文件时 core 的
/// rename 失败会直接报错——本模块在 Windows 部署时可能需要额外重试，Linux 为主部署路径不受影响。
fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    core_atomic_write(path, data).map_err(|e| {
        let msg = format!("{e:#}");
        let full = e
            .chain()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(": ");
        let err_msg = if msg.is_empty() { full } else { msg };
        std::io::Error::new(std::io::ErrorKind::Other, err_msg)
    })
}

/// 保守空白压缩：合并标签之间的纯空白（`>\s+<` → `><`），
/// 但 `<pre>/<code>/<script>/<style>/<textarea>` 内部原样保留（代码与脚本敏感）。
/// 仅用于 Tier 0 静态落盘，动态渲染路径不走这里（保持模板可读性）。
fn squeeze_blank(html: &str) -> String {
    const RAW_TAGS: &[&str] = &["<pre", "<code", "<script", "<style", "<textarea"];
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // 先按原文错误：以下按段处理，段内 <pre..</pre> 等原样，段外合空白
    loop {
        // 找下一个原始标签起点
        let mut raw_at: Option<(usize, &str)> = None;
        for tag in RAW_TAGS {
            if let Some(at) = rest.find(tag) {
                if raw_at.map(|(a, _)| at < a).unwrap_or(true) {
                    raw_at = Some((at, tag));
                }
            }
        }
        let Some((at, tag)) = raw_at else {
            out.push_str(&squeeze_segment(rest));
            break;
        };
        out.push_str(&squeeze_segment(&rest[..at]));
        // 找到对应闭合标签（大小写不敏感近似：标签均为小写，由模板产生）
        let close: &str = match tag {
            "<pre" => "</pre>",
            "<code" => "</code>",
            "<script" => "</script>",
            "<style" => "</style>",
            _ => "</textarea>",
        };
        if let Some(rel) = rest[at..].find(close) {
            let end = at + rel + close.len();
            out.push_str(&rest[at..end]);
            rest = &rest[end..];
            if rest.is_empty() {
                break;
            }
        } else {
            out.push_str(&rest[at..]);
            break;
        }
    }
    out
}

fn squeeze_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    let b = seg.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'>' {
            // 查看后续是否纯空白跟 < 或结尾
            let mut j = i + 1;
            let mut ws = 0usize;
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t' || b[j] == b'\n' || b[j] == b'\r') {
                j += 1;
                ws += 1;
            }
            if ws > 0 && (j >= b.len() || b[j] == b'<') {
                out.push('>');
                i = j;
                continue;
            }
        }
        // 非 ASCII 按字符推进，避免在多字节中间切分
        let ch_len = seg[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&seg[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// 写入单页静态文件；内容未变化时跳过。返回是否实际写入。
pub fn write_page(
    static_dir: &Path,
    url_path: &str,
    epoch: i64,
    theme: &str,
    html: &str,
    write_br: bool,
) -> std::io::Result<bool> {
    let file = file_for(static_dir, url_path);
    let body = format!("{}{}", banner(epoch, theme, html), squeeze_blank(html));
    if let Ok(existing) = fs::read(&file) {
        if existing == body.as_bytes() {
            return Ok(false);
        }
    }
    atomic_write(&file, body.as_bytes())?;
    if write_br {
        let br = compress_br(body.as_bytes(), 11);
        if !br.is_empty() {
            // 与原文件同名追加 .br：index.html → index.html.br；foo.html → foo.html.br
            let mut os = file.clone().into_os_string();
            os.push(".br");
            let br_path = PathBuf::from(os);
            atomic_write(&br_path, &br)?;
        }
    }
    Ok(true)
}

fn sibling_renamed(st: &AppState, prefix: &str) -> PathBuf {
    let parent = st
        .static_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let _name = st
        .static_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("static");
    // 审计 #4：目录名加随机后缀——同秒两次轮换不再撞名（旧名 `前缀.<秒>` 在同秒内
    // rename 到已存在目录会失败）。清理逻辑只匹配 `static.old.` / `static.off.` 前缀，不受后缀影响。
    parent.join(format!("{prefix}.{}-{}", now(), random_hex(4)))
}

/// 维护模式开启：`static` → `static.off.<ts>`，并建新的空 `static`。
pub fn rotate_to_off(st: &AppState) -> Result<()> {
    if st.static_dir.is_dir() {
        let off = sibling_renamed(st, &format!("{}.off", dir_name(&st.static_dir)));
        fs::rename(&st.static_dir, &off)
            .with_context(|| format!("重命名 {} -> {} 失败", st.static_dir.display(), off.display()))?;
    }
    fs::create_dir_all(&st.static_dir)?;
    Ok(())
}

/// 维护模式关闭：清理 `static.off.*`。
pub fn remove_off(st: &AppState) {
    remove_prefixed(st, &format!("{}.off.", dir_name(&st.static_dir)));
}

/// 全站级变更：`static` → `static.old.<ts>`，后台重建完成后由 `cleanup_old` 清理。
/// 注：调用方多处 `let _ = rotate_to_old(..)` 吞错（content_write.rs 等，属修复 3 文件范围），
/// 本次只改命名防撞、保留 Result 签名；调用方吞错策略不在本次范围（见审计 #4 待办注释）。
pub fn rotate_to_old(st: &AppState) -> Result<()> {
    if st.static_dir.is_dir() {
        let old = sibling_renamed(st, &format!("{}.old", dir_name(&st.static_dir)));
        fs::rename(&st.static_dir, &old)
            .with_context(|| format!("重命名 {} -> {} 失败", st.static_dir.display(), old.display()))?;
    }
    fs::create_dir_all(&st.static_dir)?;
    Ok(())
}

pub fn cleanup_old(st: &AppState) {
    remove_prefixed(st, &format!("{}.old.", dir_name(&st.static_dir)));
}

fn dir_name(p: &Path) -> String {
    p.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("static")
        .to_string()
}

fn remove_prefixed(st: &AppState, prefix: &str) {
    let parent = st
        .static_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    if let Ok(rd) = fs::read_dir(&parent) {
        for ent in rd.flatten() {
            if let Ok(name) = ent.file_name().into_string() {
                if name.starts_with(prefix) && ent.path().is_dir() {
                    let _ = fs::remove_dir_all(ent.path());
                }
            }
        }
    }
}

/// 全量重建静态落盘（`pagella cache rebuild` 与写后后台任务共用）。
/// 返回写入（或确认最新）的页面数。
pub async fn rebuild_all(st: &Arc<AppState>) -> Result<usize> {
    if !st.cfg.cache.static_pages {
        return Ok(0);
    }
    let site = st.site_opts();
    if site.bool("maintenance_mode", false) {
        tracing::info!("维护模式开启，跳过静态落盘重建");
        return Ok(0);
    }
    fs::create_dir_all(&st.static_dir)?;
    let epoch = site.epoch();
    let theme = site.theme();
    let tz_name = site.tz_name();
    let tz = pagella_core::util::tz_parse(&tz_name).unwrap_or(chrono_tz::UTC);

    let contents = repo::all_published_for_static(&st.db).await?;
    let cids: Vec<i64> = contents.iter().map(|c| c.id).collect();
    let cats = repo::first_category_slugs(&st.db, &cids).await.unwrap_or_default();
    let mut routes: Vec<Route> = Vec::new();
    routes.push(Route::Home { page: 1 });
    let mut years: BTreeSet<i32> = BTreeSet::new();
    let mut months: BTreeSet<(i32, u32)> = BTreeSet::new();
    for c in &contents {
        if c.slug.trim().is_empty() && c.url_path.trim().is_empty() {
            continue;
        }
        let cat = cats.get(&c.id).map(String::as_str).unwrap_or("");
        let path = render_public::permalink(c, &site, cat);
        routes.push(Route::ByPath { path, id: c.id });
        if c.r#type == "post" {
            let y = fmt_local(c.created_at, tz, "%Y").parse::<i32>().unwrap_or(1970);
            let m = fmt_local(c.created_at, tz, "%m").parse::<u32>().unwrap_or(1);
            years.insert(y);
            months.insert((y, m));
        }
    }
    for m in repo::meta_list(&st.db, "category").await? {
        routes.push(Route::Category { slug: m.slug, page: 1 });
    }
    for m in repo::meta_list(&st.db, "tag").await? {
        routes.push(Route::Tag { slug: m.slug, page: 1 });
    }
    // 0.8.1：自定义内容类型归档、自定义分类法术语归档、作者归档
    let regs = crate::site_ext::regs();
    for t in &regs.content_types {
        routes.push(Route::TypeArchive { kind: t.name.clone(), page: 1 });
    }
    for t in &regs.taxonomies {
        for m in repo::meta_list(&st.db, &t.name).await.unwrap_or_default() {
            if m.count > 0 {
                routes.push(Route::TaxTerm { tax: t.name.clone(), slug: m.slug, page: 1 });
            }
        }
    }
    for u in repo::list_public_authors(&st.db).await.unwrap_or_default() {
        if !u.slug.trim().is_empty() {
            routes.push(Route::Author { slug: u.slug, page: 1 });
        }
    }
    routes.push(Route::Tags);
    routes.push(Route::Archives { page: 1 });
    for y in &years {
        routes.push(Route::Year { year: *y, page: 1 });
    }
    for (y, m) in &months {
        routes.push(Route::Month { year: *y, month: *m, page: 1 });
    }
    routes.sort_by(|a, b| a.canonical_path().cmp(&b.canonical_path()));
    routes.dedup_by(|a, b| a.canonical_path() == b.canonical_path());

    let csrf_static = make_csrf_stateless_day(&st.cfg.security.secret_key, now());
    let page_nonce = page_nonce_day(&st.cfg.security.secret_key, now());
    let mut written = 0usize;
    let mut dep_rows: Vec<(String, String, String, String)> = Vec::new();
    for route in &routes {
        let p = route.canonical_path();
        let rc = RenderCtx::for_static(&p, &tz_name, &csrf_static, &page_nonce);
        pagella_theme::clear_deps();
        match render_public::render_route(st, route, &rc, false).await {
            Ok((c, _)) => {
                let deps = pagella_theme::take_deps();
                dep_rows.extend(dep_rows_for(st, &p, &theme, &deps));
                let html = String::from_utf8_lossy(&c.body_raw).to_string();
                match write_page(&st.static_dir, &p, epoch, &theme, &html, st.cfg.cache.static_br) {
                    Ok(changed) => {
                        if changed {
                            written += 1;
                        }
                    }
                    Err(e) => tracing::warn!("写入静态页失败 {p}: {e}"),
                }
            }
            Err(e) => tracing::warn!("渲染静态页失败 {p}: {e:#}"),
        }
    }
    // A5：记录页面 → 依赖哈希（模板 / 菜单 / 小工具 / data / i18n）
    let _ = repo::page_deps_replace_all(&st.db, &dep_rows).await;
    // A4：旧链接静态跳转页（canonical + meta refresh，不进 sitemap）
    for (old_path, cid) in repo::redirects_all(&st.db).await.unwrap_or_default() {
        let Ok(Some(c)) = repo::content_by_id(&st.db, cid).await else { continue };
        if c.status != "publish" {
            continue;
        }
        let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
        let target = render_public::permalink(&c, &site, render_public::first_category_slug(&rels));
        if target == old_path {
            continue;
        }
        let html = redirect_html(&target, &c.title);
        let old_norm = if old_path.ends_with('/') || old_path.rsplit('/').next().unwrap_or("").contains('.') {
            old_path.clone()
        } else {
            format!("{old_path}/")
        };
        if let Err(e) = write_page(&st.static_dir, &old_norm, epoch, &theme, &html, st.cfg.cache.static_br) {
            tracing::warn!("写入跳转页失败 {old_norm}: {e}");
        }
    }
    // B8：每篇 index.md / index.json + 站点 llms.txt / llms-full.txt
    write_llms_and_index(st, &contents, &cats, &site).await;
    Ok(written)
}

/// 把一条页面依赖列表转成 page_deps 行（跳过无法计算哈希的依赖）。
fn dep_rows_for(st: &AppState, page: &str, theme: &str, deps: &[String]) -> Vec<(String, String, String, String)> {
    let site = st.site_opts();
    let mut rows = Vec::new();
    for dep in deps {
        let Some((kind, key)) = dep.split_once(':') else {
            if dep == "settings" {
                rows.push((page.to_string(), "settings".into(), "all".into(), String::new()));
            }
            continue;
        };
        let hash = match kind {
            "template" => st.themes.read_file(theme, key).ok().map(|s| sha256_hex(s.as_bytes())),
            "data" => st.themes.read_file(theme, &format!("data/{key}")).ok().map(|s| sha256_hex(s.as_bytes())),
            "i18n" => st.themes.read_file(theme, &format!("i18n/{key}.toml")).ok().map(|s| sha256_hex(s.as_bytes())),
            "menu" => Some(sha256_hex(serde_json::to_string(&site.menu_items(key)).unwrap_or_default().as_bytes())),
            "widget" => Some(sha256_hex(
                format!("{}|{}", site.get_or(&format!("widgets.{key}"), ""), site.get_or(&format!("widget_html.{key}"), "")).as_bytes(),
            )),
            _ => None,
        };
        if let Some(h) = hash {
            rows.push((page.to_string(), kind.to_string(), key.to_string(), h));
        }
    }
    rows
}

/// A4：静态旧链接跳转页（canonical + meta refresh + noscript 链接）。
pub fn redirect_html(target: &str, title: &str) -> String {
    let t = target.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    let ti = title.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{ti}</title><link rel=\"canonical\" href=\"{t}\"><meta name=\"robots\" content=\"noindex\"><meta http-equiv=\"refresh\" content=\"0; url={t}\"><script>location.replace(\"{t}\");</script></head><body><p>页面已迁移到 <a href=\"{t}\">{t}</a>。</p></body></html>"
    )
}

/// B8：为已发布内容写 `index.md` / `index.json`（含 `.br`）与站点 `llms.txt` / `llms-full.txt`。
async fn write_llms_and_index(
    st: &Arc<AppState>,
    contents: &[pagella_core::models::Content],
    cats: &std::collections::HashMap<i64, String>,
    site: &crate::SiteOptions,
) {
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let site_name = site.get_or("site_name", "Pagella");
    let site_desc = site.get_or("site_desc", "");
    let mut llms = format!("# {site_name}\n\n> {site_desc}\n\n## 文章\n\n");
    let mut llms_full = llms.clone();
    for c in contents {
        if c.r#type != "post" && c.r#type != "page" {
            continue;
        }
        let cat = cats.get(&c.id).map(String::as_str).unwrap_or("");
        let url = render_public::permalink(c, site, cat);
        let abs = if url.starts_with("http") { url.clone() } else { format!("{site_url}{url}") };
        let target = file_for(&st.static_dir, &url);
        let dir = target.parent().unwrap_or(&st.static_dir).to_path_buf();
        // index.md：原始 Markdown + YAML 头
        let md = format!(
            "---\ntitle: {}\nurl: {}\ndate: {}\nlang: {}\n---\n\n{}\n",
            c.title.replace('\n', " "),
            abs,
            c.created_at,
            if c.lang.trim().is_empty() { "zh-CN" } else { c.lang.trim() },
            c.text
        );
        let _ = atomic_write(&dir.join("index.md"), md.as_bytes());
        let br = compress_br(md.as_bytes(), 11);
        if !br.is_empty() {
            let _ = atomic_write(&dir.join("index.md.br"), &br);
        }
        // index.json：结构化元数据 + 正文 Markdown
        let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
        let tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
        let js = serde_json::json!({
            "id": c.id,
            "title": c.title,
            "url": abs,
            "path": url,
            "date": c.created_at,
            "modified": c.modified_at,
            "lang": if c.lang.trim().is_empty() { "zh-CN" } else { c.lang.trim() },
            "type": c.r#type,
            "tags": tags,
            "summary": c.excerpt,
            "content_md": c.text,
        })
        .to_string();
        let _ = atomic_write(&dir.join("index.json"), js.as_bytes());
        let br2 = compress_br(js.as_bytes(), 11);
        if !br2.is_empty() {
            let _ = atomic_write(&dir.join("index.json.br"), &br2);
        }
        llms.push_str(&format!("- [{}]({}): {}\n", c.title, abs, c.excerpt.replace('\n', " ")));
        llms_full.push_str(&format!("## {}\n\nURL: {}\n\n{}\n\n", c.title, abs, c.text));
    }
    let _ = atomic_write(&st.static_dir.join("llms.txt"), llms.as_bytes());
    let _ = atomic_write(&st.static_dir.join("llms-full.txt"), llms_full.as_bytes());
}

/// 新哈希与已存记录不同的受影响页面（A5）。
async fn rebuild_for_dep(st: &Arc<AppState>, dep: &str) -> Result<(usize, usize)> {
    let Some((kind, key)) = dep.split_once(':') else {
        return Ok((0, 0));
    };
    let site = st.site_opts();
    let theme = site.theme();
    let new_hash = match kind {
        "template" => st.themes.read_file(&theme, key).ok().map(|s| sha256_hex(s.as_bytes())),
        "data" => st.themes.read_file(&theme, &format!("data/{key}")).ok().map(|s| sha256_hex(s.as_bytes())),
        "i18n" => st.themes.read_file(&theme, &format!("i18n/{key}.toml")).ok().map(|s| sha256_hex(s.as_bytes())),
        "menu" => Some(sha256_hex(serde_json::to_string(&site.menu_items(key)).unwrap_or_default().as_bytes())),
        "widget" => Some(sha256_hex(
            format!("{}|{}", site.get_or(&format!("widgets.{key}"), ""), site.get_or(&format!("widget_html.{key}"), "")).as_bytes(),
        )),
        _ => None,
    };
    let Some(new_hash) = new_hash else { return Ok((0, 0)) };
    let entries = repo::page_deps_entries(&st.db, kind, key).await.unwrap_or_default();
    let affected: Vec<String> = entries
        .into_iter()
        .filter(|(_, h)| h != &new_hash)
        .map(|(p, _)| p)
        .collect();
    if affected.is_empty() {
        return Ok((0, 0));
    }
    let (written, seen) = rebuild_paths_deps(st, &affected).await?;
    Ok((written, seen))
}

/// 依赖变更后的入口：能定位到受影响静态页就局部重建，定位不到（如换模板结构）回退整站轮换。
pub fn notify_dep_changed(st: &Arc<AppState>, dep: &str) {
    let st2 = st.clone();
    let dep = dep.to_string();
    tokio::spawn(async move {
        let _ = st2.bump_epoch().await;
        match rebuild_for_dep(&st2, &dep).await {
            Ok((written, seen)) if seen > 0 => {
                tracing::info!("静态落盘按依赖局部重建（{dep}）：写入 {written}/{seen} 页");
            }
            Ok(_) => {
                let _ = rotate_to_old(&st2);
                st2.spawn_static_rebuild();
            }
            Err(e) => {
                tracing::warn!("依赖局部重建失败（{dep}）：{e:#}，回退整站重建");
                let _ = rotate_to_old(&st2);
                st2.spawn_static_rebuild();
            }
        }
    });
}

/// 增量重建：只重渲染给定的规范路径（评论变动等局部写）并落盘。
/// 内容未变的页面由 `write_page` 比对跳过（不重写、不重压缩）。返回 (实际写入数, 处理路径数)。
pub async fn rebuild_paths(st: &Arc<AppState>, paths: &[String]) -> Result<(usize, usize)> {
    rebuild_paths_deps(st, paths).await
}

/// 同 `rebuild_paths`，并在渲染后刷新受影响页面的依赖记录（A5）。
async fn rebuild_paths_deps(st: &Arc<AppState>, paths: &[String]) -> Result<(usize, usize)> {
    if !st.cfg.cache.static_pages || paths.is_empty() {
        return Ok((0, 0));
    }
    let site = st.site_opts();
    if site.bool("maintenance_mode", false) {
        tracing::info!("维护模式开启，跳过静态落盘局部更新");
        return Ok((0, 0));
    }
    fs::create_dir_all(&st.static_dir)?;
    let epoch = site.epoch();
    let theme = site.theme();
    let tz_name = site.tz_name();
    let csrf_static = make_csrf_stateless_day(&st.cfg.security.secret_key, now());
    let page_nonce = page_nonce_day(&st.cfg.security.secret_key, now());
    let idx = st.path_index().await;
    let mut written = 0usize;
    let mut seen = 0usize;
    let mut new_deps: Vec<(String, String, String, String)> = Vec::new();
    let mut rebuilt: Vec<String> = Vec::new();
    for p in paths {
        // 内容路径优先按索引反查成 ByPath{id}（模板渲染需要 id）；其余走路由解析（首页/分类/归档等）。
        let route = if let Some(cid) = idx.get(p) {
            Route::ByPath { path: p.clone(), id: *cid }
        } else {
            match Route::parse_path(p).map(render_public::resolve_registered_route) {
                Some(
                    r @ (Route::Home { .. }
                    | Route::Category { .. }
                    | Route::Tag { .. }
                    | Route::Author { .. }
                    | Route::TypeArchive { .. }
                    | Route::TaxTerm { .. }
                    | Route::Single { .. }
                    | Route::Tags
                    | Route::Archives { .. }
                    | Route::Year { .. }
                    | Route::Month { .. }),
                ) => r,
                _ => continue,
            }
        };
        seen += 1;
        let canon = route.canonical_path();
        let rc = RenderCtx::for_static(&canon, &tz_name, &csrf_static, &page_nonce);
        pagella_theme::clear_deps();
        match render_public::render_route(st, &route, &rc, false).await {
            Ok((c, _)) if c.status == 200 => {
                let deps = pagella_theme::take_deps();
                new_deps.extend(dep_rows_for(st, &canon, &theme, &deps));
                rebuilt.push(canon.clone());
                let html = String::from_utf8_lossy(&c.body_raw).to_string();
                match write_page(&st.static_dir, &canon, epoch, &theme, &html, st.cfg.cache.static_br) {
                    Ok(true) => written += 1,
                    Ok(false) => {}
                    Err(e) => tracing::warn!("写入静态页失败 {canon}: {e}"),
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("渲染静态页失败 {canon}: {e:#}"),
        }
    }
    if !rebuilt.is_empty() {
        let _ = repo::page_deps_replace_pages(&st.db, &rebuilt, &new_deps).await;
    }
    Ok((written, seen))
}

/// 启动后台静态重建 worker（独立 OS 线程 + 单线程 runtime，避免占用 HTTP worker 或被 brotli 压缩阻塞）。
pub fn spawn_rebuild_worker(st: Arc<AppState>) {
    let st_thread = st.clone();
    let spawned = std::thread::Builder::new()
        .name("pagella-static".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::warn!("静态重建线程 runtime 创建失败：{e}");
                    let mut q = st_thread.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
                    q.worker_running = false;
                    return;
                }
            };
            rt.block_on(rebuild_worker(st_thread));
        });
    if let Err(e) = spawned {
        tracing::warn!("静态重建线程启动失败：{e}");
        let mut q = st.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
        q.worker_running = false;
    }
}

/// 后台 worker 主循环：等到最早到期项 → 取出一批（全量优先，覆盖所有增量路径）→ 落地 → 继续。
async fn rebuild_worker(st: Arc<AppState>) {
    loop {
        let next_due = {
            let mut q = st.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
            let mut next: Option<Instant> = q.full_due;
            for d in q.paths.values() {
                next = Some(match next {
                    Some(n) => n.min(*d),
                    None => *d,
                });
            }
            match next {
                None => {
                    q.worker_running = false;
                    return;
                }
                Some(t) => t,
            }
        };
        let now_i = Instant::now();
        if next_due > now_i {
            tokio::time::sleep(next_due - now_i).await;
        }
        let (full, paths) = {
            let mut q = st.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
            let t = Instant::now();
            let full_due = matches!(q.full_due, Some(d) if d <= t);
            if full_due {
                q.full_due = None;
                // 全量覆盖所有增量路径，一并清掉
                q.paths.clear();
                (true, Vec::new())
            } else {
                let due_keys: Vec<String> =
                    q.paths.iter().filter(|(_, d)| **d <= t).map(|(k, _)| k.clone()).collect();
                for k in &due_keys {
                    q.paths.remove(k);
                }
                (false, due_keys)
            }
        };
        if full {
            match rebuild_all(&st).await {
                Ok(n) => tracing::info!("静态落盘重建完成：{n} 页"),
                Err(e) => tracing::warn!("静态落盘重建失败：{e:#}"),
            }
            cleanup_old(&st);
        } else if !paths.is_empty() {
            match rebuild_paths(&st, &paths).await {
                Ok((written, seen)) => {
                    if written > 0 {
                        tracing::info!("静态落盘局部更新：写入 {written}/{seen} 页");
                    }
                }
                Err(e) => tracing::warn!("静态落盘局部更新失败：{e:#}"),
            }
        }
        // 静态线程自持 mimalloc 堆：渲染与 q=11 压缩产生的大块缓冲在本线程释放后
        // 需主动 collect 才会归还操作系统，否则空闲后仍长期占用提交内存。
        unsafe { libmimalloc_sys::mi_collect(true) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_mapping_and_banner() {
        let d = Path::new("/tmp/pagella-static");
        assert_eq!(file_for(d, "/"), d.join("index.html"));
        assert_eq!(file_for(d, "/hello/"), d.join("hello").join("index.html"));
        assert_eq!(file_for(d, "/archives/2026/"), d.join("archives").join("2026").join("index.html"));
        // 文件式链接：末段带 `.` 按文件落盘，不再拼 index.html
        assert_eq!(file_for(d, "/2026/03/hello.html"), d.join("2026").join("03").join("hello.html"));
        assert_eq!(file_for(d, "/notes/go.html"), d.join("notes").join("go.html"));
        // 路径穿越段被过滤
        assert_eq!(file_for(d, "/../../etc/passwd/"), d.join("etc").join("passwd").join("index.html"));
        let b = banner(3, "default", "<html></html>");
        assert!(b.starts_with(&format!("<!-- static:3:{}:default:", pagella_core::version::RENDERER_VERSION)));
        assert!(b.ends_with(" -->\n"));
    }

    #[test]
    fn write_page_skips_identical_and_creates_br() {
        let dir = std::env::temp_dir().join(format!("pagella-static-test-{}", now()));
        let html = format!("<html><body>{}</body></html>", "x".repeat(600));
        assert!(write_page(&dir, "/hello/", 1, "default", &html, true).unwrap());
        assert!(!write_page(&dir, "/hello/", 1, "default", &html, true).unwrap());
        assert!(dir.join("hello/index.html").is_file());
        let br = dir.join("hello/index.html.br");
        assert!(br.is_file());
        assert!(fs::metadata(&br).unwrap().len() > 0);
        let content = fs::read_to_string(dir.join("hello/index.html")).unwrap();
        assert!(content.starts_with("<!-- static:1:"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_page_file_style_creates_sibling_br() {
        let dir = std::env::temp_dir().join(format!("pagella-static-file-test-{}", now()));
        let html = format!("<html><body>{}</body></html>", "y".repeat(600));
        assert!(write_page(&dir, "/2026/03/hello.html", 1, "default", &html, true).unwrap());
        assert!(dir.join("2026/03/hello.html").is_file());
        let br = dir.join("2026/03/hello.html.br");
        assert!(br.is_file(), "文件式页面应生成同名 .br：{}", br.display());
        assert!(!dir.join("2026/03/hello.html/index.html").exists());
        assert!(fs::metadata(&br).unwrap().len() > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_unique_tmp_under_concurrency() {
        // 回归（压测 P2-1）：多线程同时原子写同一目标，旧实现 tmp 名只含 pid → 撞名/rename 失败。
        let dir = std::env::temp_dir().join(format!("pagella-atomic-test-{}", now()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("index.html");
        let mut hs = Vec::new();
        for t in 0..8u8 {
            let target = target.clone();
            hs.push(std::thread::spawn(move || {
                for i in 0..20 {
                    let data = format!("thread-{t}-round-{i}-{}", "x".repeat(2048));
                    atomic_write(&target, data.as_bytes()).expect("并发原子写不应失败");
                }
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        let got = fs::read_to_string(&target).unwrap();
        assert!(got.starts_with("thread-"));
        // 目录里不残留临时文件
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
