//! Tier 0 静态页落盘（§13.6 / v11：默认开）。
//!
//! - 落盘集合：文章页 / 独立页面 / `/` / 分类 / 标签 / 归档 `第 1 页`
//! - 产物：目录式链接写 `static/<path>/index.html` + `index.html.br`（q=11）；
//!   文件式链接（末段含 `.`，如 `/2026/03/hello.html`）写 `static/2026/03/hello.html` + 同名 `.br`；
//!   首行注释 `<!-- static:<content_epoch>:<renderer_version>:<theme>:<html_hash> -->`
//! - 原子写：`.tmp` 后 rename
//! - 维护模式：`static` 改名 `static.off.<ts>`
//! - 全站级变更：`static` 改名 `static.old.<ts>`，后台分批重建后清理

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use pagella_core::repo;
use pagella_core::util::{fmt_local, now, sha256_hex};
use pagella_core::version::RENDERER_VERSION;

use crate::cache::compress_br;
use crate::render_public::{self, RenderCtx, Route};
use crate::AppState;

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

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("f"),
        std::process::id()
    ));
    fs::write(&tmp, data)?;
    if fs::rename(&tmp, path).is_err() {
        // Windows 上 rename 不能覆盖已存在文件
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path)?;
    }
    Ok(())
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
    let body = format!("{}{}", banner(epoch, theme, html), html);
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

/// 动态渲染时顺带落盘（仅匿名、无 query、符合落盘集合的页面）。
pub fn persist_inline(st: &AppState, url_path: &str, html: &str) {
    if !st.cfg.cache.static_pages {
        return;
    }
    let site = st.site_opts();
    if site.bool("maintenance_mode", false) {
        return;
    }
    if let Err(e) = write_page(
        &st.static_dir,
        url_path,
        site.epoch(),
        &site.theme(),
        html,
        st.cfg.cache.static_br,
    ) {
        tracing::warn!("静态落盘失败 {url_path}: {e}");
    }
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
    parent.join(format!("{prefix}.{}", now()))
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
    routes.push(Route::Archives { page: 1 });
    for y in &years {
        routes.push(Route::Year { year: *y, page: 1 });
    }
    for (y, m) in &months {
        routes.push(Route::Month { year: *y, month: *m, page: 1 });
    }
    routes.sort_by(|a, b| a.canonical_path().cmp(&b.canonical_path()));
    routes.dedup_by(|a, b| a.canonical_path() == b.canonical_path());

    let mut written = 0usize;
    for route in &routes {
        let p = route.canonical_path();
        match render_public::render_route(st, route, &RenderCtx::for_static(&p, &tz_name), false).await {
            Ok((c, _)) => {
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
    Ok(written)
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
        assert!(b.starts_with("<!-- static:3:0.1.3:default:"));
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
}
