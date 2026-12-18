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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use pagella_core::repo;
use pagella_core::util::{fmt_local, now, sha256_hex};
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

/// 进程内单调序号：并发写入同一目标时临时文件名也互不相同（修复压测 P2-1 撞名竞态）。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        "{}.tmp-{}-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("f"),
        std::process::id(),
        seq
    ));
    fs::write(&tmp, data)?;
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..4 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // Windows 上 rename 不能覆盖已存在文件 / 目标被短暂占用：删除目标后重试
                let _ = fs::remove_file(path);
                match fs::rename(&tmp, path) {
                    Ok(()) => return Ok(()),
                    Err(e2) => {
                        last_err = Some(e2);
                        if attempt < 3 {
                            std::thread::sleep(std::time::Duration::from_millis(5 * (attempt as u64 + 1)));
                        }
                        let _ = e;
                    }
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "rename failed")))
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
    // 0.8.0：自定义内容类型归档、自定义分类法术语归档、作者归档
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
    for route in &routes {
        let p = route.canonical_path();
        let rc = RenderCtx::for_static(&p, &tz_name, &csrf_static, &page_nonce);
        match render_public::render_route(st, route, &rc, false).await {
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

/// 增量重建：只重渲染给定的规范路径（评论变动等局部写）并落盘。
/// 内容未变的页面由 `write_page` 比对跳过（不重写、不重压缩）。返回 (实际写入数, 处理路径数)。
pub async fn rebuild_paths(st: &Arc<AppState>, paths: &[String]) -> Result<(usize, usize)> {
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
        match render_public::render_route(st, &route, &rc, false).await {
            Ok((c, _)) if c.status == 200 => {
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
