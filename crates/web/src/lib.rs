//! Pagella Web：axum 0.8 路由、状态、可观测性中间件与统一分发入口。
//!
//! 三环（公开 GET）：req_id → 日志/安全头（中间件）→ 路由分发。
//! 六环（后台/写）：在路由分发后额外经过会话校验、权限与 CSRF。

pub mod admin;
pub mod cache;
pub mod http_util;
pub mod media;
pub mod public;
pub mod render_public;
pub mod static_pages;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::any;
use axum::Router;

use pagella_core::config::Config;
use pagella_core::db::Db;
use pagella_core::models::User;
use pagella_core::repo;
use pagella_core::util::now;
use pagella_plugin::PluginEngine;
use pagella_theme::ThemeEngine;

use crate::cache::PageCache;
use crate::http_util::{CacheStatus, csp_base, security_headers, SID_COOKIE};

/// 站点配置项内存快照（options 表）。写路径变更后必须调用 `refresh_site`。
#[derive(Clone, Default)]
pub struct SiteOptions {
    pub map: HashMap<String, String>,
}

impl SiteOptions {
    pub async fn load(db: &Db) -> Result<Self> {
        Ok(SiteOptions {
            map: repo::opt_all(db).await?,
        })
    }

    pub fn get(&self, k: &str) -> String {
        self.map.get(k).cloned().unwrap_or_default()
    }

    pub fn get_or(&self, k: &str, def: &str) -> String {
        self.map
            .get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| def.to_string())
    }

    pub fn int(&self, k: &str, def: i64) -> i64 {
        self.map
            .get(k)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(def)
    }

    pub fn bool(&self, k: &str, def: bool) -> bool {
        match self.map.get(k).map(|s| s.trim()) {
            Some("1") | Some("true") | Some("TRUE") | Some("True") => true,
            Some("0") | Some("false") | Some("FALSE") | Some("False") => false,
            _ => def,
        }
    }

    pub fn epoch(&self) -> i64 {
        self.int("content_epoch", 1)
    }

    pub fn theme(&self) -> String {
        self.get_or("theme", "default")
    }

    pub fn tz_name(&self) -> String {
        self.get_or("site_timezone", "Asia/Shanghai")
    }
}

#[derive(Default)]
pub struct Metrics {
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub cache_waits: AtomicU64,
    pub render_count: AtomicU64,
    pub plugin_calls: AtomicU64,
    pub plugin_failures: AtomicU64,
}

/// 单条内容的评论版本记录：`bump` 在防抖窗口内只登记 `pending_at`，读取时窗口已过才递增 `ver`。
#[derive(Clone, Copy, Default)]
pub struct CommentVer {
    pub ver: u64,
    /// 上次版本生效（缓存键变化）的时间；0 表示从未生效。
    pub applied_at: i64,
    /// 最近一次评论写入时间；`pending_at > applied_at` 表示有待生效的写入。
    pub pending_at: i64,
}

/// 评论缓存失效去抖窗口（秒）：同一内容 2 秒内的多次评论合并为一次缓存失效。
/// 评论高峰（数百条/秒）下逐条 `bump_comment_ver` 会让文章页缓存键持续变化、
/// 触发单飞重渲染风暴；合并后该文章页每 2 秒最多重渲染一次，评论最多滞后 2 秒可见。
pub const COMMENT_VER_DEBOUNCE_SECS: i64 = 2;

#[derive(Default)]
pub struct CommentVers {
    map: HashMap<i64, CommentVer>,
}

impl CommentVers {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 读取版本号；若有待生效写入且距上次生效已超过防抖窗口，在这里惰性递增（无需后台任务）。
    pub fn get(&mut self, cid: i64, now: i64) -> u64 {
        let Some(cv) = self.map.get_mut(&cid) else {
            return 0;
        };
        if cv.pending_at > cv.applied_at && now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
        }
        cv.ver
    }

    /// 登记一次评论写入：窗口外立即生效（版本 +1），窗口内只记 pending。
    /// 返回 (当前版本号, 是否触发整体重置)。
    pub fn bump(&mut self, cid: i64, now: i64) -> (u64, bool) {
        let mut reset = false;
        if self.map.len() > 65_536 {
            // 版本号只会递增、条目不会自然消失：超上限时整体重置并清空页面缓存，
            // 避免版本号回绕到 0 命中旧 c0 缓存。
            self.map.clear();
            reset = true;
        }
        let cv = self.map.entry(cid).or_insert(CommentVer { ver: 0, applied_at: 0, pending_at: 0 });
        if cv.applied_at == 0 || now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
        }
        cv.pending_at = now;
        (cv.ver, reset)
    }
}

#[derive(Default)]
pub struct MemState {
    /// 限频事件：key → 事件时间戳列表。
    pub events: HashMap<String, Vec<i64>>,
    /// 登录失败：key → (次数, 首次失败时间)。
    pub login_fails: HashMap<String, (u32, i64)>,
    /// 2FA 启用中的待确认密钥：uid → secret。
    pub pending_2fa: HashMap<i64, String>,
}

pub struct AppState {
    pub cfg: Config,
    pub db: Db,
    pub cache: PageCache,
    pub themes: ThemeEngine,
    pub plugins: PluginEngine,
    pub share_dir: PathBuf,
    pub data_dir: PathBuf,
    pub static_dir: PathBuf,
    pub media_dir: PathBuf,
    pub themes_user_dir: PathBuf,
    pub plugins_user_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub site: RwLock<SiteOptions>,
    /// 有效访问路径 → 内容 id 的内存索引（按 content_epoch 缓存；写路径变更后下次访问自动重建）。
    pub permalink_index: RwLock<Option<(i64, Arc<HashMap<String, i64>>)>>,
    /// 每条内容的评论版本号：评论增/删/审核后按 2 秒窗口去抖递增，仅使该内容页的 moka 键失效。
    pub comment_vers: RwLock<CommentVers>,
    /// 静态落盘后台队列（去重 + 防抖 + 单飞，独立线程执行）。
    pub rebuild_q: Mutex<static_pages::RebuildQueue>,
    /// argon2 口令校验/哈希的全局并发闸门（防并发放大）。
    pub pw_sem: Arc<tokio::sync::Semaphore>,
    /// 动态渲染并发闸门：缓存未命中时限制同时渲染/压缩的请求数，避免高并发下瞬时内存随并发线性放大。
    pub render_sem: Arc<tokio::sync::Semaphore>,
    pub started_at: i64,
    pub req_counter: AtomicU64,
    pub stats: Metrics,
    pub mem: Mutex<MemState>,
}

impl AppState {
    /// 启动装配：建目录、连库迁移、加载选项/主题/插件/缓存。
    pub async fn bootstrap(cfg: Config, share_dir: PathBuf) -> Result<Arc<AppState>> {
        let db_path = PathBuf::from(&cfg.database.path);
        let data_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let static_dir = PathBuf::from(&cfg.cache.static_dir);
        let media_dir = PathBuf::from(&cfg.media.dir);
        let themes_user_dir = data_dir.join("themes");
        let plugins_user_dir = data_dir.join("plugins");
        let backups_dir = data_dir.join("backups");
        for d in [
            &data_dir,
            &static_dir,
            &media_dir,
            &themes_user_dir,
            &plugins_user_dir,
            &backups_dir,
            &backups_dir.join("theme"),
            &data_dir.join("cache").join("plugin-logs"),
        ] {
            std::fs::create_dir_all(d).with_context(|| format!("创建目录失败: {}", d.display()))?;
        }
        let db = Db::connect(std::path::Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
        let schema = db.migrate().await?;
        tracing::info!("数据库就绪：{}（schema {}）", db_path.display(), schema);
        repo::opt_ensure_defaults(&db).await?;
        let site = SiteOptions::load(&db).await?;
        let public_base = if !site.get("site_url").trim().is_empty() {
            site.get("site_url").trim().to_string()
        } else {
            cfg.server.public_url.clone()
        };
        let tz = site.tz_name();
        let active_theme = site.theme();
        let theme_overrides = collect_theme_overrides(&site, &active_theme);
        let themes = ThemeEngine::load(
            share_dir.join("themes"),
            themes_user_dir.clone(),
            backups_dir.join("theme"),
            &active_theme,
            &public_base,
            &tz,
            &theme_overrides,
        )
        .with_context(|| format!("加载主题失败（激活主题 {active_theme}）"))?;
        let plugins = PluginEngine::new(share_dir.join("plugins"), plugins_user_dir.clone(), data_dir.clone());
        let enabled = plugins.reload(&db).await?;
        tracing::info!("插件：已启用且可执行 {enabled} 个");
        let cache = PageCache::new(cfg.cache.cache_max_bytes);
        let pw_permits = cfg.security.argon2_max_concurrency.clamp(1, 64);
        Ok(Arc::new(AppState {
            cfg,
            db,
            cache,
            themes,
            plugins,
            share_dir,
            data_dir,
            static_dir,
            media_dir,
            themes_user_dir,
            plugins_user_dir,
            backups_dir,
            site: RwLock::new(site),
            permalink_index: RwLock::new(None),
            comment_vers: RwLock::new(CommentVers::default()),
            rebuild_q: Mutex::new(static_pages::RebuildQueue::default()),
            pw_sem: Arc::new(tokio::sync::Semaphore::new(pw_permits)),
            render_sem: Arc::new(tokio::sync::Semaphore::new(32)),
            started_at: now(),
            req_counter: AtomicU64::new(0),
            stats: Metrics::default(),
            mem: Mutex::new(MemState::default()),
        }))
    }

    pub fn site_opts(&self) -> SiteOptions {
        self.site.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 有效访问路径 → 内容 id 索引（自定义链接、日期式、`.html` 后缀统一在此解析）。
    pub async fn path_index(&self) -> Arc<HashMap<String, i64>> {
        let site = self.site_opts();
        let epoch = site.epoch();
        if let Some((e, idx)) = self.permalink_index.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *e == epoch {
                return idx.clone();
            }
        }
        let built = Arc::new(render_public::build_path_index(self).await);
        {
            let mut g = self.permalink_index.write().unwrap_or_else(|e| e.into_inner());
            let newer = match g.as_ref() {
                Some((e, _)) => *e <= epoch,
                None => true,
            };
            if newer {
                *g = Some((epoch, built.clone()));
            }
        }
        built
    }

    /// 重新读取 options 并刷新主题运行时（站点 URL/时区可能变化）。
    pub async fn refresh_site(&self) -> Result<SiteOptions> {
        let old_epoch = self.site_opts().epoch();
        let s = SiteOptions::load(&self.db).await?;
        // epoch 变化后旧缓存键（含 epoch）已不可达：直接清空两层缓存，避免旧条目继续占内存直到容量淘汰
        if s.epoch() != old_epoch {
            self.cache.clear();
        }
        *self.site.write().unwrap_or_else(|e| e.into_inner()) = s.clone();
        let _ = self.reload_theme();
        Ok(s)
    }

    /// `content_epoch += 1`（不 invalidate_all；旧缓存条目靠 key 中的 epoch 自然失效）。
    pub async fn bump_epoch(&self) -> Result<i64> {
        let e = repo::opt_incr_epoch(&self.db).await? as i64;
        let _ = self.refresh_site().await;
        Ok(e)
    }

    pub fn reload_theme(&self) -> Result<()> {
        let site = self.site_opts();
        let slug = site.theme();
        let overrides = collect_theme_overrides(&site, &slug);
        self.themes.reload(&slug, &overrides)
    }

    pub async fn reload_plugins(&self) -> Result<usize> {
        self.plugins.reload(&self.db).await
    }

    /// 内容级评论版本号（moka 缓存键的一部分）。未评论过的内容为 0。
    /// 评论高峰时版本号按 2 秒窗口去抖，窗口内的待生效写入在读取时惰性递增。
    pub fn comment_ver(&self, cid: i64) -> u64 {
        let t = now();
        {
            let g = self.comment_vers.read().unwrap_or_else(|e| e.into_inner());
            match g.map.get(&cid) {
                None => return 0,
                Some(cv)
                    if cv.pending_at <= cv.applied_at
                        || t - cv.applied_at < COMMENT_VER_DEBOUNCE_SECS =>
                {
                    return cv.ver;
                }
                _ => {}
            }
        }
        let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
        g.get(cid, t)
    }

    /// 评论增/删/审核后调用：只让该内容页的缓存键失效（2 秒内多次写入合并为一次），
    /// 不写库、不 bump 全站 epoch、不重建索引。
    pub fn bump_comment_ver(&self, cid: i64) -> u64 {
        let (v, reset) = {
            let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
            g.bump(cid, now())
        };
        if reset {
            self.cache.clear();
        }
        v
    }

    /// 清理内存限频/登录失败表：去除过期项，并在键数量异常偏大时按最近活跃度裁剪，
    /// 保证高并发/随机 IP 攻击下内存占用有上界（旧实现仅在超过 4096 且再次触发限频时清理）。
    pub fn prune_mem_state(&self) {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if !g.events.is_empty() {
            g.events.retain(|_, ev| ev.last().map(|ts| t - *ts < 3600).unwrap_or(false));
            if g.events.len() > 8192 {
                let mut recent: Vec<(i64, String)> = g
                    .events
                    .iter()
                    .map(|(k, v)| (*v.last().unwrap_or(&0), k.clone()))
                    .collect();
                recent.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                let keep: std::collections::HashSet<String> =
                    recent.into_iter().take(4096).map(|(_, k)| k).collect();
                g.events.retain(|k, _| keep.contains(k));
            }
        }
        if !g.login_fails.is_empty() {
            g.login_fails.retain(|_, (_, first)| t - *first < 900);
            if g.login_fails.len() > 8192 {
                let mut recent: Vec<(i64, String)> = g
                    .login_fails
                    .iter()
                    .map(|(k, (_, first))| (*first, k.clone()))
                    .collect();
                recent.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                let keep: std::collections::HashSet<String> =
                    recent.into_iter().take(4096).map(|(_, k)| k).collect();
                g.login_fails.retain(|k, _| keep.contains(k));
            }
        }
    }

    /// 内存状态表规模快照：(events, login_fails, pending_2fa)。
    pub fn mem_stats(&self) -> (usize, usize, usize) {
        let g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (g.events.len(), g.login_fails.len(), g.pending_2fa.len())
    }

    /// 缓存与内存状态维护：推进 moka 异步淘汰/TTL 回收 + 清理限频表。由 `serve` 后台周期调用。
    pub async fn maintenance(&self) {
        self.cache.run_pending_tasks().await;
        public::maintain_share_cache().await;
        self.prune_mem_state();
        // 高压后主动让 mimalloc 归还空闲页：已释放页滞留在线程堆中，
        // 需要在各 tokio 工作线程上分别 collect 才能 decommit 归还给系统。
        collect_worker_heaps().await;
    }

    /// 入队后台静态重建任务：`full` 为全量，否则增量路径集合；`delay` 为防抖窗口。
    /// 只入队不等待，同一时刻最多一个 worker（独立线程），触发方不会阻塞在渲染/压缩上。
    fn enqueue_rebuild(self: &Arc<Self>, full: bool, paths: Vec<String>, delay: Duration) {
        let need_spawn = {
            let mut q = self.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
            let due = Instant::now() + delay;
            if full {
                q.full_due = Some(match q.full_due {
                    Some(old) if old <= due => old,
                    _ => due,
                });
                // 全量会覆盖所有增量路径，清掉冗余的增量项
                q.paths.clear();
            } else {
                for p in paths {
                    let keep = match q.paths.get(&p) {
                        Some(old) if *old <= due => *old,
                        _ => due,
                    };
                    q.paths.insert(p, keep);
                }
            }
            if q.worker_running {
                false
            } else {
                q.worker_running = true;
                true
            }
        };
        if need_spawn {
            static_pages::spawn_rebuild_worker(self.clone());
        }
    }

    /// 全量重建静态落盘（短防抖合并突发触发；换主题/改设置/后台保存等全站级变更用）。
    pub fn spawn_static_rebuild(self: &Arc<Self>) {
        self.enqueue_rebuild(true, Vec::new(), static_pages::FULL_REBUILD_DEBOUNCE);
    }

    /// 局部重建指定规范路径（评论变动等只影响少数页面的写路径用；攒 5 秒合并处理）。
    pub fn schedule_static_paths(self: &Arc<Self>, paths: impl IntoIterator<Item = String>) {
        let paths: Vec<String> = paths.into_iter().filter(|p| !p.is_empty()).collect();
        if paths.is_empty() {
            return;
        }
        self.enqueue_rebuild(false, paths, static_pages::PATH_REBUILD_DEBOUNCE);
    }

    /// 固定窗口限频：window_sec 内最多 max 次。返回 true 表示放行。
    pub fn rate_limit(&self, key: &str, max: usize, window_sec: i64) -> bool {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let v = g.events.entry(key.to_string()).or_default();
        v.retain(|ts| t - *ts < window_sec);
        if v.len() >= max {
            return false;
        }
        v.push(t);
        if g.events.len() > 4096 {
            g.events.retain(|_, ev| ev.last().map(|ts| t - *ts < 3600).unwrap_or(false));
        }
        true
    }

    /// 登录失败锁定：15 分钟内 5 次失败即锁定。
    pub fn login_is_locked(&self, key: &str) -> bool {
        self.login_is_locked_max(key, 5)
    }

    /// 指定阈值的登录失败锁定（同 IP 维度 5 次；用户名全局维度可设更高阈值）。
    pub fn login_is_locked_max(&self, key: &str, max: u32) -> bool {
        let t = now();
        let g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.login_fails.get(key) {
            Some((n, first)) => *n >= max && t - *first < 900,
            None => false,
        }
    }

    pub fn login_record_fail(&self, key: &str) -> u32 {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if g.login_fails.len() > 4096 {
            let cutoff = t - 900;
            g.login_fails.retain(|_, (_, first)| *first >= cutoff);
        }
        let e = g.login_fails.entry(key.to_string()).or_insert((0, t));
        if t - e.1 >= 900 {
            *e = (0, t);
        }
        e.0 += 1;
        e.0
    }

    pub fn login_clear(&self, key: &str) {
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        g.login_fails.remove(key);
    }
}

pub fn collect_theme_overrides(site: &SiteOptions, slug: &str) -> HashMap<String, String> {
    let prefix = format!("theme.{slug}.");
    let mut out = HashMap::new();
    for (k, v) in &site.map {
        if let Some(rest) = k.strip_prefix(&prefix) {
            out.insert(rest.to_string(), v.clone());
        }
    }
    out
}

/// 由会话 cookie 值计算库内主键。
pub fn session_id_hash(sid: &str) -> String {
    pagella_core::util::sha256_hex(sid.as_bytes())
}

/// 读取请求的客户端 IP（仅用于生成 ip_prefix；信任代理时取 X-Forwarded-For 第一段）。
pub fn client_ip_prefix(st: &AppState, headers: &axum::http::HeaderMap) -> String {
    let raw = if st.cfg.server.trust_proxy {
        headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_string())
            .or_else(|| {
                headers
                    .get("x-real-ip")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_string())
            })
    } else {
        None
    }
    .unwrap_or_default();
    if raw.is_empty() {
        "0.0.0".to_string()
    } else {
        pagella_core::util::ip_prefix(&raw)
    }
}

/// 可观测性中间件：req_id → 日志/安全头。
async fn observe_mw(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let n = st.req_counter.fetch_add(1, Ordering::Relaxed);
    let req_id = format!("{:x}{:08x}", now() as u64, n as u32);
    let mut resp = next.run(req).await;
    let dur_ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    let cache_status = resp
        .extensions()
        .get::<CacheStatus>()
        .map(|c| c.0)
        .unwrap_or("bypass");

    let h = resp.headers_mut();
    for (k, v) in security_headers() {
        if !h.contains_key(k) {
            h.insert(header::HeaderName::from_static(k), HeaderValue::from_static(v));
        }
    }
    if !h.contains_key("content-security-policy") {
        if let Ok(v) = HeaderValue::from_str(&csp_base()) {
            h.insert(header::HeaderName::from_static("content-security-policy"), v);
        }
    }
    if let Ok(v) = HeaderValue::from_str(&req_id) {
        h.insert(header::HeaderName::from_static("x-request-id"), v);
    }
    if st.cfg.log.access {
        tracing::info!(
            target: "pagella::http",
            req_id = %req_id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            dur_ms,
            cache = cache_status,
            "http"
        );
    }
    resp
}

async fn root_dispatch(State(st): State<Arc<AppState>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path == "/admin" || path.starts_with("/admin/") {
        admin::dispatch(st, req).await
    } else {
        public::dispatch(st, req).await
    }
}

/// 构造路由（只有 fallback 分发器 + 一个可观测性中间件）。
pub fn build_router(st: Arc<AppState>) -> Router {
    Router::new()
        .fallback(any(root_dispatch))
        .layer(axum::middleware::from_fn_with_state(st.clone(), observe_mw))
        .with_state(st)
}

/// 启动 HTTP 服务。
pub async fn serve(state: Arc<AppState>) -> Result<()> {
    let bind = state.cfg.server.bind.clone();
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("监听 {bind} 失败"))?;
    tracing::info!(
        "Pagella {} 已启动：http://{}（static_pages={}）",
        pagella_core::version::APP_VERSION,
        bind,
        state.cfg.cache.static_pages
    );
    let app = build_router(state.clone());
    spawn_daily_cron(state.clone());
    spawn_maintenance(state.clone());
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP 服务异常退出")?;
    Ok(())
}

/// 在所有 tokio 工作线程上执行一次 mimalloc 强制回收（跨线程释放的页滞留在线程堆中）。
async fn collect_worker_heaps() {
    let n = std::thread::available_parallelism()
        .map(|v| v.get())
        .unwrap_or(4)
        .clamp(2, 64);
    let barrier = Arc::new(tokio::sync::Barrier::new(n));
    let mut tasks = Vec::with_capacity(n);
    for _ in 0..n {
        let b = barrier.clone();
        tasks.push(tokio::spawn(async move {
            b.wait().await;
            unsafe {
                libmimalloc_sys::mi_collect(true);
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
}

/// 周期维护：每 5 秒推进 moka 淘汰/TTL 回收、清理内存限频表并让各工作线程归还空闲页，
/// 避免高压期间各线程堆缓存空闲页导致 RSS 随并发上涨。
fn spawn_maintenance(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            state.maintenance().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// 每日任务调度：站点时区 03:00 之后第一次检查时触发 `action.cron.daily`，每天一次。
/// 触发记录存 `options.cron.last_daily`（YYYY-MM-DD，站点时区），重启不重复。
fn spawn_daily_cron(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        loop {
            run_daily_cron_if_due(&state).await;
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    });
}

async fn run_daily_cron_if_due(state: &Arc<AppState>) {
    let tz_name = state.site_opts().tz_name();
    let Ok(tz) = pagella_core::util::tz_parse(&tz_name) else {
        return;
    };
    let ts = now();
    let today = pagella_core::util::fmt_local(ts, tz, "%Y-%m-%d");
    let hour: u32 = pagella_core::util::fmt_local(ts, tz, "%H")
        .parse()
        .unwrap_or(0);
    if hour < 3 {
        return;
    }
    let last = repo::opt_get(&state.db, "cron.last_daily")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if last == today {
        return;
    }
    // 先落标记再触发：避免多进程/重启时重复执行。
    if repo::opt_set(&state.db, "cron.last_daily", &today).await.is_err() {
        return;
    }
    state
        .plugins
        .run_action(
            "action.cron.daily",
            &state.db,
            &serde_json::json!({ "ts": ts }).to_string(),
        )
        .await;
    let _ = state.refresh_site().await;
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("收到退出信号，优雅停机中");
}

/// 管理端提取当前登录用户（仅后台使用）。
pub async fn current_admin_user(st: &AppState, headers: &axum::http::HeaderMap) -> Option<(User, String)> {
    let sid = http_util::cookie_value(headers, SID_COOKIE)?;
    let id_hash = session_id_hash(&sid);
    let t = now();
    let sess = repo::session_get(&st.db, &id_hash).await.ok()??;
    let max_slide = st.cfg.security.session_ttl_days as i64 * 86400;
    let max_abs = st.cfg.security.session_absolute_days as i64 * 86400;
    if t > sess.expires_at || t > sess.created_at + max_abs {
        let _ = repo::session_delete(&st.db, &id_hash).await;
        return None;
    }
    let user = repo::user_by_id(&st.db, sess.user_id).await.ok()??;
    if user.activated == 0 || user.role == "visitor" {
        return None;
    }
    // 滑动续期：每 60 秒最多写一次
    if t - sess.last_seen_at >= 60 {
        let _ = max_slide;
        let _ = repo::session_touch(&st.db, &id_hash).await;
    }
    Some((user, id_hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_vers_debounce_merges_bursts_and_applies_lazily() {
        let mut cv = CommentVers::default();
        // 首次写入立即生效（0 -> 1）
        let (v, reset) = cv.bump(7, 1000);
        assert_eq!(v, 1);
        assert!(!reset);
        assert_eq!(cv.get(7, 1000), 1);
        // 防抖窗口内连续写入：版本不变，只登记 pending
        let (v, _) = cv.bump(7, 1001);
        assert_eq!(v, 1);
        let (v, _) = cv.bump(7, 1001);
        assert_eq!(v, 1);
        assert_eq!(cv.get(7, 1001), 1);
        // 距上次生效满 2 秒后读取：惰性生效（1 -> 2）
        assert_eq!(cv.get(7, 1002), 2);
        assert_eq!(cv.get(7, 1003), 2, "pending 已消化，不应重复递增");
        // 窗口外的新写入立即生效（2 -> 3）
        let (v, _) = cv.bump(7, 1004);
        assert_eq!(v, 3);
        // 其它内容互不影响
        assert_eq!(cv.get(8, 1004), 0);
        assert_eq!(cv.bump(8, 1004).0, 1);
        // 超过上限整体重置
        let mut big = CommentVers::default();
        for cid in 0..=65_536 {
            let (_, r) = big.bump(cid, 1000);
            assert!(!r, "未超上限不应重置");
        }
        let (_, r) = big.bump(1, 1000);
        assert!(r, "条目数超过 65,536 应触发整体重置");
        assert_eq!(big.len(), 1);
    }
}
