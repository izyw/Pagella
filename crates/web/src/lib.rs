//! Pagella Web：axum 0.8 路由、状态、可观测性中间件与统一分发入口。
//!
//! 三环（公开 GET）：req_id → 日志/安全头（中间件）→ 路由分发。
//! 六环（后台/写）：在路由分发后额外经过会话校验、权限与 CSRF。

pub mod admin;
pub mod api;
pub mod builtin;
pub mod cache;
pub mod content_write;
pub mod http_util;
pub mod import;
pub mod media;
pub mod notify;
pub mod public;
pub mod render_public;
pub mod site_ext;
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
use crate::http_util::{CacheStatus, security_headers, SID_COOKIE};

/// 站点配置项内存快照（options 表）。写路径变更后必须调用 `refresh_site`。
/// `map` 是唯一真源；`epoch / theme / tz_name` 是加载时预解析的热字段（只读），
/// 免去每请求 HashMap 查找、String 克隆与整数解析。
#[derive(Clone)]
pub struct SiteOptions {
    pub map: HashMap<String, String>,
    epoch: i64,
    theme: Arc<str>,
    tz_name: Arc<str>,
}

impl Default for SiteOptions {
    fn default() -> Self {
        SiteOptions {
            map: HashMap::new(),
            epoch: 1,
            theme: Arc::from("default"),
            tz_name: Arc::from("Asia/Shanghai"),
        }
    }
}

impl SiteOptions {
    pub async fn load(db: &Db) -> Result<Self> {
        Ok(Self::from_map(repo::opt_all(db).await?))
    }

    fn from_map(map: HashMap<String, String>) -> Self {
        let epoch = map
            .get("content_epoch")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(1);
        let theme: Arc<str> = Arc::from(
            map.get("theme")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("default"),
        );
        let tz_name: Arc<str> = Arc::from(
            map.get("site_timezone")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("Asia/Shanghai"),
        );
        SiteOptions { map, epoch, theme, tz_name }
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
        self.epoch
    }

    pub fn theme(&self) -> Arc<str> {
        self.theme.clone()
    }

    pub fn tz_name(&self) -> Arc<str> {
        self.tz_name.clone()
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

/// 评论写入队列任务：请求侧投递 `CommentInput` + 一次性回执通道，由 `comment_writer_loop` 组提交落库。
pub struct CommentJob {
    pub input: repo::CommentInput,
    pub reply: tokio::sync::oneshot::Sender<Result<i64, String>>,
}

/// 评论组提交单批上限：并发积压时一次事务最多合并这么多条，摊薄写锁与提交开销；
/// 低并发时队列里只有一条就立刻执行（不等待凑批），延迟与单条写入相同。
const COMMENT_BATCH_MAX: usize = 128;

/// 评论写者：串行消费队列，把当前已排队的请求合成一批走 `repo::comments_insert_batch`（单写锁 / 单事务 / 单次提交）。
async fn comment_writer_loop(db: Db, mut rx: tokio::sync::mpsc::Receiver<CommentJob>) {
    while let Some(first) = rx.recv().await {
        let mut batch = Vec::with_capacity(16);
        batch.push(first);
        while batch.len() < COMMENT_BATCH_MAX {
            match rx.try_recv() {
                Ok(j) => batch.push(j),
                Err(_) => break,
            }
        }
        let (inputs, replies): (Vec<repo::CommentInput>, Vec<tokio::sync::oneshot::Sender<Result<i64, String>>>) =
            batch.into_iter().map(|j| (j.input, j.reply)).unzip();
        match repo::comments_insert_batch(&db, &inputs).await {
            Ok(ids) => {
                for (reply, id) in replies.into_iter().zip(ids) {
                    let _ = reply.send(Ok(id));
                }
            }
            Err(e) => {
                tracing::error!("评论批量入库失败（{} 条）: {e:#}", inputs.len());
                let msg = "评论提交失败".to_string();
                for reply in replies {
                    let _ = reply.send(Err(msg.clone()));
                }
            }
        }
    }
}

/// 把旧布局（`<数据目录>/themes|plugins/<slug>`）里的自定义主题/插件迁入 `usr/`。
/// 目标已存在同名目录时保留目标、不覆盖；迁完移除空的旧目录。
fn migrate_legacy_usr(legacy: &std::path::Path, dest: &std::path::Path) {
    if !legacy.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(legacy) else { return };
    for ent in rd.flatten() {
        let src = ent.path();
        let Some(name) = src.file_name() else { continue };
        if !src.is_dir() {
            continue;
        }
        let to = dest.join(name);
        if to.exists() {
            continue;
        }
        if std::fs::rename(&src, &to).is_err() {
            tracing::warn!("迁移旧目录失败（保留原位）：{}", src.display());
        }
    }
    let _ = std::fs::remove_dir(legacy);
}

pub struct AppState {
    /// 评论写入队列（组提交：并发提交时由 `comment_writer_loop` 合并为一个事务落库）。
    pub comment_tx: tokio::sync::mpsc::Sender<CommentJob>,
    pub cfg: Config,
    pub db: Db,
    pub cache: PageCache,
    pub themes: ThemeEngine,
    pub plugins: PluginEngine,
    /// 安装根 `/opt/pagella`（数据目录 `var` 的上一级）。
    pub root_dir: PathBuf,
    /// 资源目录：`<root>/usr` —— 默认主题与用户主题同在 `themes/`，内置插件与用户插件同在 `plugins/`。
    pub usr_dir: PathBuf,
    /// 数据目录：`<root>/var`（数据库、static、media、cache、backups 均在其下）。
    pub data_dir: PathBuf,
    pub static_dir: PathBuf,
    pub media_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub plugins_dir: PathBuf,
    pub backups_dir: PathBuf,
    /// 站点选项快照：`Arc` 共享，`site_opts()` 只做原子引用计数自增，不再每请求深拷贝 HashMap。
    pub site: RwLock<Arc<SiteOptions>>,
    /// 启动时确定的 schema 版本（迁移后不再变化，`/healthz` 直接读快照，省一次 `PRAGMA user_version`）。
    pub schema_version: u32,
    /// 公开页按天派生的 (day, nonce, csrf_token) 缓存：同一天内所有匿名请求复用，
    /// 避免每请求两次 HMAC-SHA256 + hex 分配；`Arc<str>` 使每请求只做引用计数克隆。
    pub day_tokens: RwLock<(i64, Arc<str>, Arc<str>)>,
    /// 侧栏小工具数据快照：(content_epoch, 构建时间, widgets JSON)。
    pub widgets_cache: RwLock<Option<(i64, i64, serde_json::Value)>>,
    /// 文章目录（TOC）缓存：`(content_id, modified_at)` → 解析结果；内容不变时免去每次渲染扫描整篇 HTML。
    pub toc_cache: RwLock<HashMap<(i64, i64), Arc<Vec<serde_json::Value>>>>,
    /// 文章浏览计数内存缓冲：内容 id → 尚未落盘的增量（由维护任务周期批量写库，渲染路径不再拿写锁）。
    pub views_pending: Mutex<HashMap<i64, i64>>,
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
    /// 启动装配：建目录（释放内嵌默认主题/内置插件）、连库迁移、加载选项/主题/插件/缓存。
    pub async fn bootstrap(cfg: Config) -> Result<Arc<AppState>> {
        let db_path = PathBuf::from(&cfg.database.path);
        let data_dir = cfg.data_dir();
        let root_dir = cfg.root_dir();
        let static_dir = PathBuf::from(&cfg.cache.static_dir);
        let media_dir = PathBuf::from(&cfg.media.dir);
        let usr_dir = cfg.usr_dir();
        let themes_dir = usr_dir.join("themes");
        let plugins_dir = usr_dir.join("plugins");
        let backups_dir = data_dir.join("backups");
        for d in [
            &data_dir,
            &static_dir,
            &media_dir,
            &usr_dir,
            &themes_dir,
            &plugins_dir,
            &backups_dir,
            &backups_dir.join("theme"),
            &data_dir.join("cache").join("plugin-logs"),
        ] {
            std::fs::create_dir_all(d).with_context(|| format!("创建目录失败: {}", d.display()))?;
        }
        // 0.7.3 及更早版本把用户主题/插件放在数据目录下（var/themes、var/plugins）；
        // 0.7.4 起因内置与用户同处 `usr/`，旧目录里的自定义主题/插件搬进 usr/（同 id 保留 usr 现有版本）。
        migrate_legacy_usr(&data_dir.join("themes"), &themes_dir);
        migrate_legacy_usr(&data_dir.join("plugins"), &plugins_dir);
        // 释放内嵌的默认主题 default 与内置插件（用户改过的文件不覆盖）
        builtin::ensure_builtin_usr(&usr_dir)?;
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
            themes_dir.clone(),
            backups_dir.join("theme"),
            &active_theme,
            &public_base,
            &tz,
            &theme_overrides,
        )
        .with_context(|| format!("加载主题失败（激活主题 {active_theme}）"))?;
        let plugins = PluginEngine::new(plugins_dir.clone(), data_dir.clone());
        plugins.set_mail(cfg.mail.clone());
        let enabled = plugins.reload(&db).await?;
        tracing::info!("插件：已启用且可执行 {enabled} 个");
        let cache = PageCache::new(cfg.cache.cache_max_bytes);
        let pw_permits = cfg.security.argon2_max_concurrency.clamp(1, 64);
        let (comment_tx, comment_rx) = tokio::sync::mpsc::channel::<CommentJob>(1024);
        tokio::spawn(comment_writer_loop(db.clone(), comment_rx));
        let state = Arc::new(AppState {
            comment_tx,
            cfg,
            db,
            cache,
            themes,
            plugins,
            root_dir,
            usr_dir,
            data_dir,
            static_dir,
            media_dir,
            themes_dir,
            plugins_dir,
            backups_dir,
            site: RwLock::new(Arc::new(site)),
            schema_version: schema,
            day_tokens: RwLock::new((0, Arc::from(""), Arc::from(""))),
            widgets_cache: RwLock::new(None),
            toc_cache: RwLock::new(HashMap::new()),
            views_pending: Mutex::new(HashMap::new()),
            permalink_index: RwLock::new(None),
            comment_vers: RwLock::new(CommentVers::default()),
            rebuild_q: Mutex::new(static_pages::RebuildQueue::default()),
            pw_sem: Arc::new(tokio::sync::Semaphore::new(pw_permits)),
            render_sem: Arc::new(tokio::sync::Semaphore::new(32)),
            started_at: now(),
            req_counter: AtomicU64::new(0),
            stats: Metrics::default(),
            mem: Mutex::new(MemState::default()),
        });
        // 插件注册表镜像（自定义类型/分类法/定时任务）+ 主题受控数据后端（持弱引用，避免状态环）。
        site_ext::refresh_registry(&state);
        state.themes.set_backend(site_ext::theme_backend(&state));
        Ok(state)
    }

    pub fn site_opts(&self) -> Arc<SiteOptions> {
        self.site.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 公开页按天派生的 nonce 与 CSRF 令牌（同一天内缓存于内存，每请求零 HMAC 计算，
    /// 返回 `Arc<str>`：热路径只做引用计数克隆）。
    pub fn public_day_tokens(&self) -> (Arc<str>, Arc<str>) {
        let t = now();
        let day = t - t.rem_euclid(86400);
        {
            let g = self.day_tokens.read().unwrap_or_else(|e| e.into_inner());
            if g.0 == day {
                return (g.1.clone(), g.2.clone());
            }
        }
        let nonce: Arc<str> = Arc::from(crate::http_util::page_nonce_day(&self.cfg.security.secret_key, day));
        let csrf: Arc<str> = Arc::from(crate::http_util::make_csrf_stateless_day(&self.cfg.security.secret_key, day));
        *self.day_tokens.write().unwrap_or_else(|e| e.into_inner()) = (day, nonce.clone(), csrf.clone());
        (nonce, csrf)
    }

    /// 记录一次文章浏览（仅内存计数，不拿数据库写锁；由 `flush_views` 周期批量落盘）。
    pub fn record_view(&self, id: i64) {
        let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
        *g.entry(id).or_insert(0) += 1;
    }

    /// 该内容尚未落盘的浏览增量（渲染页面时叠加到 DB 值上，保证展示值不因批量落盘而回退）。
    pub fn pending_views(&self, id: i64) -> i64 {
        self.views_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .copied()
            .unwrap_or(0)
    }

    /// 把内存里累计的浏览增量批量落盘（单写锁 + 单事务）。失败时把增量放回缓冲，下次重试。
    pub async fn flush_views(&self) {
        let batch: Vec<(i64, i64)> = {
            let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_empty() {
                return;
            }
            g.drain().collect()
        };
        if let Err(e) = repo::add_views_batch(&self.db, &batch).await {
            let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
            for (id, n) in batch {
                *g.entry(id).or_insert(0) += n;
            }
            tracing::warn!("views 批量落盘失败（下次重试）: {e:#}");
        }
    }

    /// 把一条评论交给组提交写者并等待落库结果（返回新评论 id）。
    /// 高并发时多条评论自动合并为一个事务；低并发时等价于单条写入。
    pub async fn submit_comment(&self, input: repo::CommentInput) -> Result<i64, String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.comment_tx
            .send(CommentJob { input, reply })
            .await
            .map_err(|_| "评论写入队列不可用".to_string())?;
        rx.await.map_err(|_| "评论写入任务已退出".to_string())?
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

    /// 重新读取 options；仅当主题或其覆盖项变化时才重建主题运行时。
    pub async fn refresh_site(&self) -> Result<SiteOptions> {
        let old = self.site_opts();
        let s = SiteOptions::load(&self.db).await?;
        // epoch 变化后旧缓存键（含 epoch）已不可达：直接清空两层缓存，避免旧条目继续占内存直到容量淘汰
        if s.epoch() != old.epoch() {
            self.cache.clear();
        }
        let old_slug = old.theme();
        let new_slug = s.theme();
        let need_theme = old_slug != new_slug
            || collect_theme_overrides(&old, &old_slug) != collect_theme_overrides(&s, &new_slug);
        *self.site.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(s.clone());
        if need_theme {
            let _ = self.reload_theme();
        }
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
        let n = self.plugins.reload(&self.db).await?;
        site_ext::refresh_registry(self);
        Ok(n)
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

    /// 缓存与内存状态维护：推进 moka 异步淘汰/TTL 回收 + 清理限频表。由 `serve` 后台每 5 秒调用一次。
    /// `tick` 为从 0 开始的维护序号：堆回收（Barrier 聚齐全部工作线程 + 每线程 `mi_collect`）较贵，
    /// 从每 5 秒一次降为每 60 秒一次（`tick % 12 == 0`），其余轻量维护仍每 5 秒执行。
    pub async fn maintenance(self: &Arc<Self>, tick: u64) {
        self.flush_views().await;
        self.cache.run_pending_tasks().await;
        public::maintain_share_cache().await;
        public::maintain_media_cache().await;
        self.run_due_tasks().await;
        self.prune_mem_state();
        if tick % 12 == 0 {
            // 高压后主动让 mimalloc 归还空闲页：已释放页滞留在线程堆中，
            // 需要在各 tokio 工作线程上分别 collect 才能 decommit 归还给系统。
            collect_worker_heaps().await;
        }
    }

    /// 到点事件：定时内容转发布（并发 `action.post.published`）与插件任务（`action.cron.task`）。
    /// 由维护循环每 5 秒调用；无到期项时仅两次轻量索引查询。
    pub async fn run_due_tasks(self: &Arc<Self>) {
        let ts = now();
        match repo::publish_due_scheduled(&self.db, ts).await {
            Ok(rows) if !rows.is_empty() => {
                let _ = self.bump_epoch().await;
                let site = self.site_opts();
                for c in &rows {
                    let rels = repo::rels_for_content(&self.db, c.id).await.unwrap_or_default();
                    let url = render_public::permalink(c, &site, render_public::first_category_slug(&rels));
                    let ev = serde_json::json!({
                        "post_id": c.id, "id": c.id, "type": c.r#type, "title": c.title,
                        "slug": c.slug, "url": url, "status": "publish", "ts": ts,
                    });
                    self.plugins.run_action("action.post.published", &self.db, &ev.to_string()).await;
                }
                // 新发布内容可能出现新链接/新归档页：整体轮换静态目录后全量重建，避免旧目录残留。
                let _ = static_pages::rotate_to_old(self);
                self.spawn_static_rebuild();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("定时发布检查失败: {e:#}"),
        }
        match repo::task_due(&self.db, ts, 20).await {
            Ok(tasks) if !tasks.is_empty() => {
                for t in tasks {
                    let (registered, name) = match t.name.strip_prefix("reg:") {
                        Some(n) => (true, n),
                        None => (false, t.name.as_str()),
                    };
                    let input = serde_json::json!({
                        "name": name, "registered": registered, "payload": t.payload,
                        "due_at": t.due_at, "interval_sec": t.interval_sec,
                    });
                    self.plugins.run_action("action.cron.task", &self.db, &input.to_string()).await;
                    if let Err(e) = repo::task_after_run(&self.db, &t.plugin_id, &t.name, t.interval_sec, ts).await {
                        tracing::warn!("推进插件任务失败（{} / {}）: {e:#}", t.plugin_id, name);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("读取到期插件任务失败: {e:#}"),
        }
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
        // 命中路径按 `&str` 查找，免去每次请求的 key.to_string() 分配；仅首次建键时分配。
        let v = match g.events.get_mut(key) {
            Some(v) => v,
            None => g.events.entry(key.to_string()).or_default(),
        };
        v.retain(|ts| t - *ts < window_sec);
        if v.len() >= max {
            return false;
        }
        v.push(t);
        // 过期键清理由后台维护任务 `prune_mem_state`（每 5 秒）统一负责；
        // 这里不能再按表大小做全表 retain：随机 IP 一多（events 超 4096）会变成
        // 每个请求持锁扫全表，搜索延迟从 26ms 恶化到 76ms（0.7.0 压测已复现）。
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
    let n = st.req_counter.fetch_add(1, Ordering::Relaxed);
    let req_id = format!("{:x}{:08x}", now() as u64, n as u32);
    let log_access = st.cfg.log.access;
    let (method, path) = if log_access {
        (req.method().clone(), req.uri().path().to_string())
    } else {
        (axum::http::Method::GET, String::new())
    };
    let mut resp = next.run(req).await;
    let dur_ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    let cache_status = resp
        .extensions()
        .get::<CacheStatus>()
        .map(|c| c.0)
        .unwrap_or("bypass");

    let h = resp.headers_mut();
    for &(k, v) in security_headers() {
        if !h.contains_key(k) {
            h.insert(header::HeaderName::from_static(k), HeaderValue::from_static(v));
        }
    }
    if !h.contains_key("content-security-policy") {
        h.insert(
            header::HeaderName::from_static("content-security-policy"),
            crate::http_util::csp_base_header().clone(),
        );
    }
    if let Ok(v) = HeaderValue::from_str(&req_id) {
        h.insert(header::HeaderName::from_static("x-request-id"), v);
    }
    if log_access {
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
    } else if path == "/api" || path.starts_with("/api/") {
        api::dispatch(st, req).await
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
    // 优雅停机前把内存里的浏览计数增量落盘，避免最后几秒计数丢失。
    state.flush_views().await;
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

/// 周期维护：每 5 秒推进 moka 淘汰/TTL 回收并清理内存限频表；工作线程堆回收由
/// `maintenance(tick)` 按每 12 个周期（60 秒）执行一次，避免空闲时也每 5 秒全体停顿一次。
fn spawn_maintenance(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut tick: u64 = 0;
        loop {
            state.maintenance(tick).await;
            tick = tick.wrapping_add(1);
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
            run_hourly_cron_if_due(&state).await;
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

/// 每小时任务：距上次触发满 3600 秒时触发 `action.cron.hourly`，记录 `options.cron.last_hourly`（unix 秒）。
async fn run_hourly_cron_if_due(state: &Arc<AppState>) {
    if !state.plugins.has_hook("action.cron.hourly") {
        return;
    }
    let ts = now();
    let last: i64 = repo::opt_get(&state.db, "cron.last_hourly")
        .await
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    if ts - last < 3600 {
        return;
    }
    // 先落标记再触发：避免多进程/重启时重复执行。
    if repo::opt_set(&state.db, "cron.last_hourly", &ts.to_string()).await.is_err() {
        return;
    }
    state
        .plugins
        .run_action(
            "action.cron.hourly",
            &state.db,
            &serde_json::json!({ "ts": ts }).to_string(),
        )
        .await;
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
    fn site_options_default_and_parsed_fields() {
        let d = SiteOptions::default();
        assert!(d.map.is_empty());
        assert_eq!(d.epoch(), 1);
        assert_eq!(&*d.theme(), "default");
        assert_eq!(&*d.tz_name(), "Asia/Shanghai");

        let mut m = HashMap::new();
        m.insert("content_epoch".to_string(), " 42 ".to_string());
        m.insert("theme".to_string(), "paper".to_string());
        m.insert("site_timezone".to_string(), "UTC".to_string());
        m.insert("site_title".to_string(), "X".to_string());
        let s = SiteOptions::from_map(m);
        assert_eq!(s.epoch(), 42, "epoch 应去除首尾空白后解析");
        assert_eq!(&*s.theme(), "paper");
        assert_eq!(&*s.tz_name(), "UTC");
        assert_eq!(s.get("site_title"), "X", "map 原样保留供 get/int/bool 使用");

        let mut bad = HashMap::new();
        bad.insert("content_epoch".to_string(), "abc".to_string());
        bad.insert("theme".to_string(), String::new());
        bad.insert("site_timezone".to_string(), String::new());
        let b = SiteOptions::from_map(bad);
        assert_eq!(b.epoch(), 1, "非法 epoch 回落 1");
        assert_eq!(&*b.theme(), "default", "空主题回落 default");
        assert_eq!(&*b.tz_name(), "Asia/Shanghai", "空时区回落 Asia/Shanghai");
    }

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
