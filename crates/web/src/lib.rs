//! Pagella Web：axum 0.8 路由、状态、可观测性中间件与统一分发入口。
//!
//! 三环（公开 GET）：req_id → 日志/安全头（中间件）→ 路由分发。
//! 六环（后台/写）：在路由分发后额外经过会话校验、权限与 CSRF。

#![allow(clippy::type_complexity)]
pub mod admin;
pub mod api;
pub mod api_admin;
pub mod api_ext;
pub mod builtin;
pub mod cache;
pub mod content_write;
pub mod http_util;
pub mod import;
pub mod media;
pub mod notify;
pub mod public;
pub mod render_public;
pub mod rum;
pub mod site_ext;
pub mod static_pages;
pub mod webauthn;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::any;
use axum::serve::ListenerExt;
use axum::Router;

use pagella_core::config::Config;
use pagella_core::db::Db;
use pagella_core::models::User;
use pagella_core::repo;
use pagella_core::util::now;
use pagella_plugin::PluginEngine;
use pagella_theme::ThemeEngine;

use serde_json::{json, Value};

use crate::cache::PageCache;
use crate::http_util::{CacheStatus, SecHeadersDone, security_headers, SID_COOKIE};

/// 某个小工具区域的配置（从 options 的 `widgets.<area>` / `widget_html.<area>` 解析）。
#[derive(Clone, Default)]
pub struct WidgetAreaCfg {
    pub widgets: Vec<String>,
    pub custom_html: String,
}

/// 站点配置项内存快照（options 表）。写路径变更后必须调用 `refresh_site`。
/// `map` 是唯一真源；`epoch / theme / tz_name` 与 0.8.1 起预解析的 SEO/菜单/小工具配置
/// 都是加载时的只读热字段，免去每请求 HashMap 查找、字符串解析与 JSON 构造。
#[derive(Clone)]
pub struct SiteOptions {
    pub map: HashMap<String, String>,
    epoch: i64,
    theme: Arc<str>,
    tz_name: Arc<str>,
    tz: chrono_tz::Tz,
    permalink_pattern: Arc<str>,
    site_url_trim: Arc<str>,
    site_name: Arc<str>,
    site_desc: Arc<str>,
    locale: Arc<str>,
    site_json: Arc<Value>,
    menus: Arc<HashMap<String, Vec<Value>>>,
    widget_areas: Arc<HashMap<String, WidgetAreaCfg>>,
    maintenance_mode: bool,
}

impl Default for SiteOptions {
    fn default() -> Self {
        SiteOptions::from_map(HashMap::new())
    }
}

fn initial_of_str(s: &str, fallback: &str) -> String {
    match s.trim().chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => fallback.to_string(),
    }
}

fn parse_menu_lines(raw: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in raw.lines().take(30) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (label, url) = match line.split_once('|') {
            Some((l, u)) => (l.trim(), u.trim()),
            None => (line, "/"),
        };
        if label.is_empty() || !url.starts_with('/') && !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        out.push(json!({"label": label, "title": label, "url": url}));
    }
    out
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
        let tz = pagella_core::util::tz_parse(&tz_name).unwrap_or(chrono_tz::UTC);
        let opt_or = |k: &str, def: &str| -> String {
            map.get(k)
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| def.to_string())
        };
        let permalink_pattern: Arc<str> = Arc::from(opt_or("permalink_pattern", "/{slug}/"));
        let site_url_trim: Arc<str> = Arc::from(opt_or("site_url", "").trim_end_matches('/'));
        let site_name: Arc<str> = Arc::from(opt_or("site_name", "Pagella"));
        let site_desc: Arc<str> = Arc::from(opt_or("site_description", ""));
        // 副标题（tagline）：独立设置 site_tagline；未设置时沿用站点描述（兼容旧行为，site.tagline 曾是 description 的别名）
        let raw_tagline: Arc<str> = Arc::from(opt_or("site_tagline", ""));
        let site_tagline: Arc<str> = if raw_tagline.trim().is_empty() { site_desc.clone() } else { raw_tagline };
        let locale: Arc<str> = Arc::from(opt_or("locale", "zh-CN"));
        let site_keywords: Arc<str> = Arc::from(opt_or("site_keywords", ""));
        let rss_items = map
            .get("rss_items")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(20);
        let site_json = Arc::new(json!({
            "name": site_name.as_ref(),
            "title": site_name.as_ref(),
            "initial": initial_of_str(&site_name, "纸"),
            "description": site_desc.as_ref(),
            "tagline": site_tagline.as_ref(),
            "keywords": site_keywords.as_ref(),
            "url": site_url_trim.as_ref(),
            "home_url": format!("{}/", site_url_trim.as_ref()),
            "locale": locale.as_ref(),
            "language": locale.as_ref(),
            "charset": "UTF-8",
            "theme": theme.as_ref(),
            "rss_items": rss_items,
        }));

        // 菜单：纯 options 派生，按选项版本预解析；主菜单为空时回退主题设置 nav_links。
        let mut menus: HashMap<String, Vec<Value>> = HashMap::new();
        for (k, v) in &map {
            if let Some(name) = k.strip_prefix("menu.") {
                if !name.is_empty() {
                    menus.insert(name.to_string(), parse_menu_lines(v));
                }
            }
        }
        if menus.get("main").map(|v| v.is_empty()).unwrap_or(true) {
            let raw = map
                .get("theme.default.nav_links")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("首页 | /");
            menus.insert("main".to_string(), parse_menu_lines(raw));
        }

        // 小工具区域配置：纯 options 派生。
        let mut widget_areas: HashMap<String, WidgetAreaCfg> = HashMap::new();
        for (k, v) in &map {
            if let Some(area) = k.strip_prefix("widgets.") {
                if area.is_empty() {
                    continue;
                }
                let list: Vec<String> = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !list.is_empty() {
                    widget_areas.entry(area.to_string()).or_default().widgets = list;
                }
            } else if let Some(area) = k.strip_prefix("widget_html.") {
                if !area.is_empty() && !v.trim().is_empty() {
                    widget_areas.entry(area.to_string()).or_default().custom_html = v.clone();
                }
            }
        }

        let maintenance_mode = matches!(
            map.get("maintenance_mode").map(|s| s.trim()),
            Some("1") | Some("true") | Some("TRUE") | Some("True")
        );

        SiteOptions {
            map,
            epoch,
            theme,
            tz_name,
            tz,
            permalink_pattern,
            site_url_trim,
            site_name,
            site_desc,
            locale,
            site_json,
            menus: Arc::new(menus),
            widget_areas: Arc::new(widget_areas),
            maintenance_mode,
        }
    }

    /// 维护模式开关（预解析，热路径免每请求 HashMap 查找）。
    pub fn maintenance_mode(&self) -> bool {
        self.maintenance_mode
    }

    pub fn tz(&self) -> chrono_tz::Tz {
        self.tz
    }

    pub fn permalink_pattern(&self) -> &str {
        &self.permalink_pattern
    }

    pub fn site_url_trimmed(&self) -> &str {
        &self.site_url_trim
    }

    pub fn site_name(&self) -> &str {
        &self.site_name
    }

    pub fn site_desc(&self) -> &str {
        &self.site_desc
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }

    pub fn site_json(&self) -> &Value {
        &self.site_json
    }

    /// 预解析的菜单项（按名字取；未知菜单为空）。
    pub fn menu_items(&self, name: &str) -> Vec<Value> {
        self.menus.get(name).cloned().unwrap_or_default()
    }

    /// 该区域在 options 中的小工具配置；无配置返回 None。
    pub fn widget_area_cfg(&self, area: &str) -> Option<&WidgetAreaCfg> {
        self.widget_areas.get(area)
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

    /// 主题 slug 借用（缓存键拼装等热路径免引用计数增减）。
    pub fn theme_str(&self) -> &str {
        &self.theme
    }

    pub fn tz_name(&self) -> Arc<str> {
        self.tz_name.clone()
    }

    /// 站点时区名（借用，热路径比较/格式化不再增加引用计数）。
    pub fn tz_name_str(&self) -> &str {
        &self.tz_name
    }
}

#[derive(Default)]
pub struct Metrics {
    // 缓存命中/未命中/等待/淘汰计数按 post/list/search 分桶记在 `PageCache::stats()`（0.8.2）。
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
/// 0.8.2 起列表页缓存版本也用同一去抖窗口。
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
    /// 返回 `(当前版本号, 本次读取是否让版本生效)`：生效时调用方负责失效该内容的旧缓存键。
    pub fn get(&mut self, cid: i64, now: i64) -> (u64, bool) {
        let Some(cv) = self.map.get_mut(&cid) else {
            return (0, false);
        };
        if cv.pending_at > cv.applied_at && now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
            return (cv.ver, true);
        }
        (cv.ver, false)
    }

    /// 登记一次评论写入：窗口外立即生效（版本 +1），窗口内只记 pending。
    /// 返回 `(当前版本号, 版本是否立即生效, 是否触发整体重置)`。
    pub fn bump(&mut self, cid: i64, now: i64) -> (u64, bool, bool) {
        let mut reset = false;
        if self.map.len() > 65_536 {
            // 版本号只会递增、条目不会自然消失：超上限时整体重置并清空页面缓存，
            // 避免版本号回绕到 0 命中旧 c0 缓存。
            self.map.clear();
            reset = true;
        }
        let cv = self.map.entry(cid).or_insert(CommentVer { ver: 0, applied_at: 0, pending_at: 0 });
        let mut applied = false;
        if cv.applied_at == 0 || now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
            applied = true;
        }
        cv.pending_at = now;
        (cv.ver, applied, reset)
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
    /// 邮箱验证码登录的待验证记录：uid → (验证码 HMAC 哈希, 签发时间, 过期时间, 已错次数)。
    /// 只存哈希、不存明文；进程重启即失效（与 pending_2fa 同口径）。
    pub pending_email_codes: HashMap<i64, (String, i64, i64, u32)>,
    /// WebAuthn 注册进行中的状态：uid → (PasskeyRegistration 序列化 JSON, 过期时间)。
    /// 序列化共识由 webauthn-rs 的 danger-allow-state-serialisation 特性开启（仅本机内存流转，不下发客户端）。
    pub pending_webauthn_reg: HashMap<i64, (String, i64)>,
    /// WebAuthn 登录进行中的状态：key → (PasskeyAuthentication 序列化 JSON, 过期时间, 绑定 uid（Option: 登录取消绑定时为 None）)。
    /// key = 随机 hex 挑战会话 id（同时作为短期 cookie 值下发浏览器）；进程重启即失效。
    pub pending_webauthn_auth: HashMap<String, (String, i64, Option<i64>)>,
}

/// 评论提交所需的最小文章信息（不随评论变动，按内容 epoch 失效）：
/// 标题、跳转地址、是否已发布/允许评论，以及提交后需要局部重建的静态页路径。
pub struct CommentPostInfo {
    pub title: String,
    pub back: String,
    pub published: bool,
    pub allow_comment: bool,
    pub static_paths: Vec<String>,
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

// 线程本地热快照：站点选项（按选项 epoch 校验）与访问路径索引（按内容 epoch 校验）。
// 稳态下命中路径只做一次原子读 + 线程本地借用，避免每请求全局 RwLock 读写与 Arc 引用计数操作
// （高并发 16 核下这些共享缓存行会跨核来回失效，是缓存命中路径的主要隐性成本）。
thread_local! {
    static TLS_SITE: std::cell::RefCell<Option<(u64, Arc<SiteOptions>)>> =
        const { std::cell::RefCell::new(None) };
    static TLS_PATH_INDEX: std::cell::RefCell<Option<(i64, Arc<HashMap<String, i64>>)>> =
        const { std::cell::RefCell::new(None) };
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
    /// 站点选项 epoch 的原子镜像（`refresh_site` 写入新快照后同步更新）：
    /// 线程本地路径索引用原子读校验版本，热路径不再进入全局 RwLock。
    pub site_epoch_fast: AtomicI64,
    /// 站点选项快照的刷新代数：每次 `refresh_site` 都递增（即使 epoch 未变，如恢复备份），
    /// 线程本地站点快照以它校验，保证与 `site_opts()` 语义一致（不会读到旧配置）。
    pub site_gen: AtomicU64,
    /// 启动时确定的 schema 版本（迁移后不再变化，`/healthz` 直接读快照，省一次 `PRAGMA user_version`）。
    pub schema_version: u32,
    /// 公开页按天派生的 (day, nonce, csrf_token) 缓存：同一天内所有匿名请求复用，
    /// 避免每请求两次 HMAC-SHA256 + hex 分配；`Arc<str>` 使每请求只做引用计数克隆。
    pub day_tokens: RwLock<(i64, Arc<str>, Arc<str>)>,
    /// 侧栏小工具数据快照：(content_epoch, 构建时间, widgets JSON)；Value 以 Arc 共享，渲染时不再深拷贝。
    pub widgets_cache: RwLock<Option<(i64, i64, Arc<Value>)>>,
    /// 小工具区域渲染结果缓存（按 epoch 版本；内置小工具 + 自定义 HTML，不含插件区域输出）。
    pub widget_html: RwLock<(i64, HashMap<String, Arc<str>>)>,
    /// 内容页数据包缓存（按 epoch；key = 内容 id，包内含 modified_at 校验）：
    /// 分类/标签、自定义字段、上一篇/下一篇、SEO/JSON-LD 等稳定数据，每次重渲染免重复查询与计算。
    pub content_bundles: RwLock<(i64, HashMap<i64, Arc<render_public::ContentBundle>>)>,
    /// 评论提交用的文章信息缓存（按 epoch；id → 标题/跳转地址/是否可评论）：评论提交不查内容与分类表。
    pub comment_posts: RwLock<(i64, HashMap<i64, Arc<CommentPostInfo>>)>,
    /// 文章目录（TOC）缓存：`(content_id, modified_at)` → 解析结果；内容不变时免去每次渲染扫描整篇 HTML。
    pub toc_cache: RwLock<HashMap<(i64, i64), Arc<Vec<serde_json::Value>>>>,
    /// 文章浏览计数内存缓冲：内容 id → 尚未落盘的增量（由维护任务周期批量写库，渲染路径不再拿写锁）。
    pub views_pending: Mutex<HashMap<i64, i64>>,
    /// 有效访问路径 → 内容 id 的内存索引（按 content_epoch 缓存；写路径变更后下次访问自动重建）。
    pub permalink_index: RwLock<Option<(i64, Arc<HashMap<String, i64>>)>>,
    /// 每条内容的评论版本号：评论增/删/审核后按 2 秒窗口去抖递增，仅使该内容页的 moka 键失效。
    pub comment_vers: RwLock<CommentVers>,
    /// 列表页（首页/分类/标签/归档）缓存版本：评论写入或浏览计数落盘时按 2 秒去抖递增，
    /// 版本变化即失效全部列表缓存（键为 `l:...:-:l{ver}`）。
    /// 旧实现用 `now() / 5` 时间桶：低频站每 5 秒必换新键，列表页命中率约 0 且过期条目滞留到容量淘汰。
    list_ver: AtomicU64,
    list_ver_pending_at: AtomicI64,
    list_ver_applied_at: AtomicI64,
    list_ver_lock: Mutex<()>,
    /// tokio 工作线程数（`server.workers=0` 时取 CPU 核数）：渲染并发闸门自动值与此一致。
    pub workers: usize,
    /// 空闲检测状态：(上次维护看到的请求计数, 连续无新请求的 tick 数)。维护任务每 5 秒更新。
    idle_probe: Mutex<(u64, u32)>,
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
        crate::render_public::set_page_cache_control(cfg.cache.page_max_age_secs);
        let db_path = PathBuf::from(&cfg.database.path);
        let data_dir = cfg.data_dir();
        let root_dir = cfg.root_dir();
        let static_dir = PathBuf::from(&cfg.cache.static_dir);
        let media_dir = PathBuf::from(&cfg.media.dir);
        let usr_dir = cfg.resources_dir();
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
        // 目录演进兼容（开发期一次性迁移）：
        // - 0.7.3 及更早：用户主题/插件在数据目录 var/themes、var/plugins；
        // - 0.9.x：统一在安装根 usr/（usr/themes、usr/plugins）；
        // - 0.9.10 起：改名 resources/（resources/themes、resources/plugins），旧 usr/ 自动搬入。
        // 同 id 保留新目录现有版本；空旧目录自动删除。
        migrate_legacy_usr(&data_dir.join("themes"), &themes_dir);
        migrate_legacy_usr(&data_dir.join("plugins"), &plugins_dir);
        // 释放内嵌的默认主题 default 与内置插件（用户改过的文件不覆盖）
        migrate_legacy_usr(&root_dir.join("usr").join("themes"), &themes_dir);
        migrate_legacy_usr(&root_dir.join("usr").join("plugins"), &plugins_dir);
        builtin::ensure_builtin_usr(&usr_dir)?;
        let db = Db::connect_with(
            std::path::Path::new(&cfg.database.path),
            cfg.database.busy_timeout_ms,
            cfg.database.write_lock_timeout_ms,
        )
        .await?;
        let schema = db.migrate().await?;
        tracing::info!("数据库就绪：{}（schema {}）", db_path.display(), schema);
        repo::opt_ensure_defaults(&db).await?;
        let site = SiteOptions::load(&db).await?;
        let site_epoch_init = site.epoch();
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
        plugins.set_policy(cfg.plugin.env_allow.clone(), cfg.plugin.http_allow.clone());
        plugins.set_mail(cfg.mail.clone());
        let enabled = plugins.reload(&db).await?;
        tracing::info!("插件：已启用且可执行 {enabled} 个");
        let cache = PageCache::new(cfg.cache.cache_max_bytes);
        // 渲染并发闸门：自动值 = 工作线程数 ×2（夹在 2..=16）。旧实现固定 32，实测满载仅用 1.6–4.5 核，
        // 32 路并发渲染/压缩把峰值内存抬高到缓存量数十倍，收紧到线程数两倍以内不损吞吐（见 0.8.2 实测）。
        let workers = if cfg.server.workers > 0 {
            cfg.server.workers
        } else {
            std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4)
        };
        let render_permits = if cfg.cache.render_max_concurrency > 0 {
            cfg.cache.render_max_concurrency.clamp(1, 256)
        } else {
            (workers.saturating_mul(2)).clamp(2, 16)
        };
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
            site_epoch_fast: AtomicI64::new(site_epoch_init),
            site_gen: AtomicU64::new(0),
            site: RwLock::new(Arc::new(site)),
            schema_version: schema,
            day_tokens: RwLock::new((0, Arc::from(""), Arc::from(""))),
            widgets_cache: RwLock::new(None),
            widget_html: RwLock::new((0, HashMap::new())),
            content_bundles: RwLock::new((0, HashMap::new())),
            comment_posts: RwLock::new((0, HashMap::new())),
            toc_cache: RwLock::new(HashMap::new()),
            views_pending: Mutex::new(HashMap::new()),
            permalink_index: RwLock::new(None),
            comment_vers: RwLock::new(CommentVers::default()),
            list_ver: AtomicU64::new(0),
            list_ver_pending_at: AtomicI64::new(0),
            list_ver_applied_at: AtomicI64::new(0),
            list_ver_lock: Mutex::new(()),
            workers,
            idle_probe: Mutex::new((0, 0)),
            rebuild_q: Mutex::new(static_pages::RebuildQueue::default()),
            pw_sem: Arc::new(tokio::sync::Semaphore::new(pw_permits)),
            render_sem: Arc::new(tokio::sync::Semaphore::new(render_permits)),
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

    /// 借用当前线程缓存的站点选项快照：选项 epoch 未变时零锁、零引用计数操作；
    /// 选项刷新后各线程按需重新加载一次。闭包内只能读取字段（不得再次刷新站点选项）。
    pub fn with_site<R>(&self, f: impl FnOnce(&SiteOptions) -> R) -> R {
        let g = self.site_gen.load(Ordering::Acquire);
        let fresh = TLS_SITE.with(|c| matches!(c.borrow().as_ref(), Some((tg, _)) if *tg == g));
        if !fresh {
            // 先读代数再读快照：即使期间发生刷新，旧代数标签也只会让下次重建，不会把新代数贴到旧快照上。
            let arc = self
                .site
                .read()
                .unwrap_or_else(|err| err.into_inner())
                .clone();
            TLS_SITE.with(|c| {
                *c.borrow_mut() = Some((g, arc));
            });
        }
        TLS_SITE.with(|c| {
            let b = c.borrow();
            match b.as_ref() {
                Some((_, s)) => f(s),
                None => {
                    // 上面已写入快照；此处仅为不依赖 unwrap/expect 的安全兜底。
                    let arc = self.site.read().unwrap_or_else(|err| err.into_inner());
                    f(&arc)
                }
            }
        })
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
        match repo::add_views_batch(&self.db, &batch).await {
            Ok(()) => {
                // 浏览数已写入 DB：列表卡片展示的 views 变了，按 2 秒去抖刷新列表缓存版本。
                if !batch.is_empty() {
                    self.bump_list_ver();
                }
            }
            Err(e) => {
                let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
                for (id, n) in batch {
                    *g.entry(id).or_insert(0) += n;
                }
                tracing::warn!("views 批量落盘失败（下次重试）: {e:#}");
            }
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
        self.path_index_versioned().await.1
    }

    /// 带 epoch 的路径索引：供线程本地缓存与调用方按 epoch 校验。
    pub async fn path_index_versioned(&self) -> (i64, Arc<HashMap<String, i64>>) {
        let epoch = self.with_site(|site| site.epoch());
        if let Some((e, idx)) = self.permalink_index.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *e == epoch {
                return (*e, idx.clone());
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
        (epoch, built)
    }

    /// 路径 → 内容 id 查询（公开页路由热路径）：稳态直接查线程本地索引快照，
    /// 零全局锁、零 Arc 克隆；epoch 变化后首个请求重建/刷新本线程快照。
    pub async fn lookup_path(&self, path: &str) -> Option<i64> {
        let e = self.site_epoch_fast.load(Ordering::Acquire);
        let hit = TLS_PATH_INDEX.with(|c| {
            let b = c.borrow();
            match b.as_ref() {
                Some((te, idx)) if *te == e => Some(idx.get(path).copied()),
                _ => None,
            }
        });
        if let Some(v) = hit {
            return v;
        }
        let (e2, idx) = self.path_index_versioned().await;
        let out = idx.get(path).copied();
        TLS_PATH_INDEX.with(|c| {
            *c.borrow_mut() = Some((e2, idx));
        });
        out
    }

    /// 重新读取 options；仅当主题或其覆盖项变化时才重建主题运行时。
    pub async fn refresh_site(&self) -> Result<SiteOptions> {
        let s = SiteOptions::load(&self.db).await?;
        // 审计 #7：epoch 变化不再全清页面缓存。页面/搜索缓存键均含 epoch
        //（render_public 缓存键构造：`p:<epoch>:...` / `s:<epoch>:...`），
        // 旧键自然不可达；内存靠 moka 容量淘汰回收（weighted_size 上界），
        // KeyRegistry 精确失效（cache.rs invalidate_group）处理评论等定向失效。
        // 全清会让每次保存（bump_epoch→refresh_site）把整站热点缓存清空、引发集体回源。
        let new_epoch = s.epoch();
        let old_snapshot = self.site_opts();
        let need_theme = old_snapshot.theme() != s.theme()
            || collect_theme_overrides(&old_snapshot, &old_snapshot.theme())
                != collect_theme_overrides(&s, &s.theme());
        *self.site.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(s.clone());
        // 先写快照再发布 epoch/代数（Release）：读到新版本的线程必然看到新快照。
        self.site_epoch_fast.store(new_epoch, Ordering::Release);
        self.site_gen.fetch_add(1, Ordering::AcqRel);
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
    /// 评论高峰时版本号按 2 秒窗口去抖，窗口内的待生效写入在读取时惰性递增；
    /// 递增生效时立即失效该内容页的旧缓存键（不等容量淘汰）。
    pub fn comment_ver(&self, cid: i64) -> u64 {
        let t = now();
        let (ver, settled) = {
            let g = self.comment_vers.read().unwrap_or_else(|e| e.into_inner());
            match g.map.get(&cid) {
                None => return 0,
                Some(cv) => (cv.ver, cv.pending_at <= cv.applied_at || t - cv.applied_at < COMMENT_VER_DEBOUNCE_SECS),
            }
        };
        if settled {
            return ver;
        }
        let (v, applied_now) = {
            let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
            g.get(cid, t)
        };
        if applied_now {
            self.cache.invalidate_group(cid);
        }
        v
    }

    /// 列表页缓存版本：读取时若有待生效写入且距上次生效已过防抖窗口，先推进版本并清空列表缓存。
    /// 快路径只做三次原子读，不进入锁。
    pub fn list_cache_ver(&self) -> u64 {
        let v = self.list_ver.load(Ordering::Acquire);
        let pending = self.list_ver_pending_at.load(Ordering::Relaxed);
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        if pending <= applied {
            return v;
        }
        if now() - applied < COMMENT_VER_DEBOUNCE_SECS {
            return v;
        }
        self.apply_list_ver()
    }

    /// 在锁内复查后推进列表版本并失效全部列表缓存（惰性生效路径与窗口外立即生效路径共用）。
    fn apply_list_ver(&self) -> u64 {
        let _g = self.list_ver_lock.lock().unwrap_or_else(|e| e.into_inner());
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        let pending = self.list_ver_pending_at.load(Ordering::Relaxed);
        let t = now();
        if pending > applied && (applied == 0 || t - applied >= COMMENT_VER_DEBOUNCE_SECS) {
            let nv = self.list_ver.fetch_add(1, Ordering::AcqRel) + 1;
            self.list_ver_applied_at.store(t, Ordering::Release);
            self.cache.invalidate_list();
            return nv;
        }
        self.list_ver.load(Ordering::Acquire)
    }

    /// 登记一次列表内容变化（评论写入 / 浏览计数落盘）：窗口外立即生效，窗口内只记待生效。
    pub fn bump_list_ver(&self) {
        let t = now();
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        if applied == 0 || t - applied >= COMMENT_VER_DEBOUNCE_SECS {
            let _g = self.list_ver_lock.lock().unwrap_or_else(|e| e.into_inner());
            let t2 = now();
            let applied2 = self.list_ver_applied_at.load(Ordering::Relaxed);
            if applied2 == 0 || t2 - applied2 >= COMMENT_VER_DEBOUNCE_SECS {
                self.list_ver.fetch_add(1, Ordering::AcqRel);
                self.list_ver_applied_at.store(t2, Ordering::Release);
                self.list_ver_pending_at.store(t2, Ordering::Relaxed);
                self.cache.invalidate_list();
                return;
            }
            drop(_g);
            self.list_ver_pending_at.fetch_max(t, Ordering::Relaxed);
            return;
        }
        self.list_ver_pending_at.fetch_max(t, Ordering::Relaxed);
    }

    /// 评论增/删/审核后调用：只让该内容页的缓存键失效（2 秒内多次写入合并为一次），
    /// 不写库、不 bump 全站 epoch、不重建索引；同时按 2 秒窗口刷新列表页缓存（卡片评论数）。
    pub fn bump_comment_ver(&self, cid: i64) -> u64 {
        let (v, applied, reset) = {
            let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
            g.bump(cid, now())
        };
        if reset {
            self.cache.clear();
        } else if applied {
            self.cache.invalidate_group(cid);
        }
        self.bump_list_ver();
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
                recent.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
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
                recent.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
                let keep: std::collections::HashSet<String> =
                    recent.into_iter().take(4096).map(|(_, k)| k).collect();
                g.login_fails.retain(|k, _| keep.contains(k));
            }
        }
        if !g.pending_email_codes.is_empty() {
            g.pending_email_codes.retain(|_, (_, _, exp, _)| *exp > t);
        }
    }

    /// 内存状态表规模快照：(events, login_fails, pending_2fa)。
    pub fn mem_stats(&self) -> (usize, usize, usize) {
        let g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (g.events.len(), g.login_fails.len(), g.pending_2fa.len())
    }

    /// 缓存与内存状态维护：推进 moka 异步淘汰回收 + 清理限频表。由 `serve` 后台每 5 秒调用一次。
    /// `tick` 为从 0 开始的维护序号。
    /// 堆回收（0.8.2）：持续有流量时每 60 秒（`tick % 12 == 0`）回收一次工作线程堆；
    /// 连续 30 秒（6 个 tick）无新请求视为空闲，此时对全部常驻线程做一次回收
    /// （工作线程直接并行 collect，主线程 accept 循环与访问日志线程按回收代际自检），
    /// 让压测/高峰过后闲置的空闲页真正归还系统，而不是滞留在线程堆里。
    pub async fn maintenance(self: &Arc<Self>, tick: u64) {
        self.flush_views().await;
        self.cache.run_pending_tasks().await;
        public::maintain_share_cache().await;
        public::maintain_media_cache().await;
        self.run_due_tasks().await;
        self.prune_mem_state();
        let reqs = self.req_counter.load(Ordering::Relaxed);
        let idle_ticks = {
            let mut g = self.idle_probe.lock().unwrap_or_else(|e| e.into_inner());
            if g.0 == reqs {
                g.1 = g.1.saturating_add(1);
            } else {
                g.0 = reqs;
                g.1 = 0;
            }
            g.1
        };
        if idle_ticks == IDLE_RECLAIM_TICKS || (idle_ticks > IDLE_RECLAIM_TICKS && idle_ticks % 12 == 0) {
            // 空闲满 30 秒做第一次全线程回收；持续空闲时每 60 秒再回收一次（兜底维护任务自身的小额分配）。
            self.reclaim_idle_heaps().await;
        } else if tick.is_multiple_of(12) {
            // 高压持续期间主动让 mimalloc 归还空闲页：已释放页滞留在线程堆中，
            // 需要在各 tokio 工作线程上分别 collect 才能 decommit 归还给系统。
            collect_worker_heaps(self.workers).await;
        }
    }

    /// 空闲回收：发布回收代际让主线程/访问日志线程等常驻线程各自归还线程堆，
    /// 再在当前全部 tokio 工作线程上并行执行一次强制回收。
    async fn reclaim_idle_heaps(self: &Arc<Self>) {
        request_heap_reclaim();
        collect_worker_heaps(self.workers).await;
        tracing::debug!("空闲 ≥{} 秒：已执行全线程 mimalloc 堆回收", IDLE_RECLAIM_TICKS * 5);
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
        // 未启用静态落盘时，写入路径无需入队/起线程（原实现仍会每批评论唤醒静态线程再空转）。
        if !self.cfg.cache.static_pages {
            return;
        }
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
        if !self.cfg.cache.static_pages {
            return;
        }
        let paths: Vec<String> = paths.into_iter().filter(|p| !p.is_empty()).collect();
        if paths.is_empty() {
            return;
        }
        self.enqueue_rebuild(false, paths, static_pages::PATH_REBUILD_DEBOUNCE);
    }

    /// 限频接口的前缀 + 键版本：在栈上拼键（常见键不分配堆内存），避免每请求 `format!`。
    pub fn rate_limit_with(&self, prefix: &str, key: &str, max: usize, window_sec: i64) -> bool {
        use std::fmt::Write as _;
        let mut kb = crate::cache::KeyBuf::new();
        let _ = kb.write_str(prefix);
        let _ = kb.write_str(key);
        self.rate_limit(kb.as_str(), max, window_sec)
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
/// 0.8.1：全程借用请求头字符串，仅在最后生成一次前缀（搜索/评论热路径每请求少 2 次字符串分配）。
///
/// 审计 #6 白名单：`peer` 为连接对端 IP 字符串（由路由层从 `ConnectInfo<SocketAddr>` 注入
/// 请求扩展后透传）。规则：`trust_proxy=false` 不读转发头；名单非空时仅当对端命中名单才读；
/// 名单为空且 `trust_proxy=true` 时保持旧行为（无条件信任，启动时已 warn，见 config validate）。
/// 名单项支持精确 IP 与 CIDR（`127.0.0.0/8`、`::1`；IPv4 映射 IPv6 归一后比较）。
/// 对端未知（extensions 无 ConnectInfo，如测试构造的请求）时名单非空按不信任处理。
pub fn client_ip_prefix(st: &AppState, headers: &axum::http::HeaderMap, peer: Option<&str>) -> String {
    let mut raw: &str = "";
    if st.cfg.server.trust_proxy && peer_in_trusted_proxies(&st.cfg.server.trusted_proxies, peer) {
        if let Some(s) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            raw = s;
        } else if let Some(s) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            raw = s;
        }
    }
    if raw.is_empty() {
        "0.0.0".to_string()
    } else {
        pagella_core::util::ip_prefix(raw)
    }
}

/// 对端 IP 是否在可信代理名单内：名单为空返回 true（旧行为兼容，见 client_ip_prefix 说明）；
/// 非空时逐项匹配（精确 IP 或 CIDR）。解析失败的名单项跳过（不放行）。
fn peer_in_trusted_proxies(list: &[String], peer: Option<&str>) -> bool {
    if list.is_empty() {
        return true;
    }
    let Some(peer) = peer else { return false };
    let Some(peer_ip) = parse_ip(peer) else { return false };
    list.iter().any(|e| ip_in_entry(peer_ip, e.trim()))
}

fn parse_ip(s: &str) -> Option<std::net::IpAddr> {
    let s = s.trim().trim_start_matches('[').trim_end_matches(']');
    match s.parse::<std::net::IpAddr>() {
        Ok(ip) => Some(normalize_ip(ip)),
        Err(_) => s
            .rsplit_once(':')
            .and_then(|(host, _port)| host.parse::<std::net::IpAddr>().ok())
            .map(normalize_ip),
    }
}

fn normalize_ip(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

fn ip_in_entry(peer: std::net::IpAddr, entry: &str) -> bool {
    if entry.is_empty() {
        return false;
    }
    let Some((net_s, prefix_s)) = entry.split_once('/') else {
        return parse_ip(entry) == Some(peer);
    };
    let Ok(prefix): Result<u32, _> = prefix_s.trim().parse() else { return false };
    let Some(net) = parse_ip(net_s) else { return false };
    match (peer, net) {
        (std::net::IpAddr::V4(p), std::net::IpAddr::V4(n)) => {
            if prefix > 32 {
                return false;
            }
            let mask: u32 = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            (u32::from(p) & mask) == (u32::from(n) & mask)
        }
        (std::net::IpAddr::V6(p), std::net::IpAddr::V6(n)) => {
            if prefix > 128 {
                return false;
            }
            let mask: u128 = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
            (u128::from(p) & mask) == (u128::from(n) & mask)
        }
        _ => false,
    }
}

/// 从请求扩展里取连接对端 IP 字符串（serve 时 axum 注入 ConnectInfo；测试请求无此扩展时为 None）。
pub fn peer_ip_of(req: &Request) -> Option<String> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}

/// 请求扩展版：调用方已把 Request 拆成 parts 时用（parts.extensions 与 req.extensions 同源）。
pub fn peer_ip_of_parts(parts: &axum::http::request::Parts) -> Option<String> {
    parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}

/// 访问日志快速直写（JSON 模式）：热路径自己拼出与 tracing JSON 层一致的单行 JSON，
/// 直接投递给异步日志线程，绕过 tracing 的事件分发与逐字段序列化（压测中访问日志约占服务端 30% CPU）。
static ACCESS_TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<Vec<u8>>> = std::sync::OnceLock::new();

/// 由 CLI 日志初始化注入访问日志的异步写队列。
pub fn set_access_sink(tx: std::sync::mpsc::SyncSender<Vec<u8>>) {
    let _ = ACCESS_TX.set(tx);
}

pub fn access_sink_ready() -> bool {
    ACCESS_TX.get().is_some()
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// 公历日期换算（Howard Hinnant 算法）：unix 天数 → (年, 月, 日)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

fn push_utc_timestamp(out: &mut String) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let micros = d.subsec_micros();
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    let _ = write!(
        out,
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    );
}

fn push_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let b = c as u32;
                out.push_str("\\u00");
                out.push(HEX_LOWER[((b >> 4) & 0xf) as usize] as char);
                out.push(HEX_LOWER[(b & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 输出一行访问日志（与 tracing JSON 订阅器字段一致）。
fn emit_access_json(req_id: &str, method: &str, path: &str, status: u16, dur_ms: u64, cache: &str) {
    let Some(tx) = ACCESS_TX.get() else {
        return;
    };
    let mut out = String::with_capacity(256);
    out.push_str("{\"timestamp\":\"");
    push_utc_timestamp(&mut out);
    out.push_str("\",\"level\":\"INFO\",\"fields\":{\"message\":\"http\",\"req_id\":\"");
    out.push_str(req_id);
    out.push_str("\",\"method\":");
    push_json_escaped(&mut out, method);
    out.push_str(",\"path\":");
    push_json_escaped(&mut out, path);
    let _ = writeln!(
        out,
        ",\"status\":{status},\"dur_ms\":{dur_ms},\"cache\":\"{cache}\"}},\"target\":\"pagella::http\"}}"
    );
    let _ = tx.try_send(out.into_bytes());
}

/// 把 req_id（`{秒:x}{计数:08x}`，与原 `format!` 输出逐字节一致）写入栈上缓冲，
/// 热路径不再为请求 ID 做一次 String 堆分配。
fn write_req_id(out: &mut [u8; 32], secs: u64, n: u32) -> usize {
    let mut tmp = [0u8; 16];
    let mut len = 0usize;
    let mut v = secs;
    loop {
        tmp[len] = HEX_LOWER[(v & 0xf) as usize];
        len += 1;
        v >>= 4;
        if v == 0 {
            break;
        }
    }
    let mut pos = 0usize;
    for i in (0..len).rev() {
        if pos < out.len() {
            out[pos] = tmp[i];
            pos += 1;
        }
    }
    for i in (0..8).rev() {
        if pos < out.len() {
            out[pos] = HEX_LOWER[((n >> (i * 4)) & 0xf) as usize];
            pos += 1;
        }
    }
    pos
}

/// 可观测性中间件：req_id → 日志/安全头。
async fn observe_mw(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let start = Instant::now();
    let n = st.req_counter.fetch_add(1, Ordering::Relaxed);
    let mut rid_buf = [0u8; 32];
    let rid_len = write_req_id(&mut rid_buf, now() as u64, n as u32);
    let req_id = std::str::from_utf8(&rid_buf[..rid_len]).unwrap_or_default();
    let log_access = st.cfg.log.access;
    // 仅按需克隆轻量的 Method / Uri（Uri 内部为引用计数缓冲，避免每请求 String 分配）。
    let logged = if log_access {
        Some((req.method().clone(), req.uri().clone()))
    } else {
        None
    };
    let mut resp = next.run(req).await;
    let dur_ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    let cache_status = resp
        .extensions()
        .get::<CacheStatus>()
        .map(|c| c.0)
        .unwrap_or("bypass");

    // 缓存响应在 respond_cached 里已直接带齐安全头并打上标记（省 6 次 contains_key 哈希查找）。
    if resp.extensions().get::<SecHeadersDone>().is_none() {
        let h = resp.headers_mut();
        for (k, v) in security_headers() {
            if !h.contains_key(k) {
                h.insert(k.clone(), v.clone());
            }
        }
        if !h.contains_key("content-security-policy") {
            h.insert(
                header::CONTENT_SECURITY_POLICY,
                crate::http_util::csp_base_header().clone(),
            );
        }
    }
    if let Ok(v) = HeaderValue::from_bytes(&rid_buf[..rid_len]) {
        resp.headers_mut()
            .insert(header::HeaderName::from_static("x-request-id"), v);
    }
    if let Some((method, uri)) = logged {
        let status_u16 = status.as_u16();
        if st.cfg.log.json
            && access_sink_ready()
            && tracing::enabled!(target: "pagella::http", tracing::Level::INFO)
        {
            emit_access_json(req_id, method.as_str(), uri.path(), status_u16, dur_ms, cache_status);
        } else {
            tracing::info!(
                target: "pagella::http",
                req_id = %req_id,
                method = %method,
                path = %uri.path(),
                status = status_u16,
                dur_ms,
                cache = cache_status,
                "http"
            );
        }
    }
    resp
}

async fn root_dispatch(State(st): State<Arc<AppState>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let is_admin = path == "/admin" || path.starts_with("/admin/");
    let is_api = path == "/api" || path.starts_with("/api/");
    if is_admin {
        admin::dispatch(st, req).await
    } else if path == "/api/v1/public" || path.starts_with("/api/v1/public/") {
        // 公开只读接口：免登录，由 api_ext 自行按 IP 限流。
        api_ext::public_dispatch(st, req).await
    } else if is_api {
        // 扩展接口（用户完整管理、令牌自助）只接管自己负责的路径，其余交给原主模块，
        // 保证 posts/comments/media/metas/options/types/ext/me 行为与限流/鉴权完全不变。
        // 路径判定须在 consume Request 之前完成，否则 move 后无法回落。
        let segs: Vec<String> = path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(crate::http_util::percent_decode)
            .collect();
        let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
        let handled = matches!(
            rest.as_slice(),
            ["v1", "tokens"] | ["v1", "tokens", _] | ["v1", "users"] | ["v1", "users", _] | ["v1", "users", _, "password"]
        );
        if api_admin::claims(&path) {
            api_admin::dispatch(st, req).await
        } else if handled {
            api_ext::dispatch(st, req).await
        } else {
            api::dispatch(st, req).await
        }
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
    // 小响应（缓存命中页/304）禁用 Nagle 延迟确认，降低高并发往返延迟；axum 默认不设置。
    let listener = listener.tap_io(|s| {
        let _ = s.set_nodelay(true);
    });
    tracing::info!(
        "Pagella {} 已启动：http://{}（static_pages={}）",
        pagella_core::version::APP_VERSION,
        bind,
        state.cfg.cache.static_pages
    );
    let app = build_router(state.clone());
    spawn_daily_cron(state.clone());
    spawn_maintenance(state.clone());
    // 主线程（accept 循环所在的线程）同样持有自己的 mimalloc 线程堆：每 5 秒轮询一次回收代际，
    // 让维护任务触发的空闲回收也覆盖主线程（0.8.2）。
    let serve_fut = std::future::IntoFuture::into_future(
        // 审计 #6：into_make_service_with_connect_info 使每个请求扩展带 ConnectInfo<SocketAddr>，
    // 供 client_ip_prefix 做 trusted_proxies 白名单判定（对端 IP 不可伪造）。
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal()),
    );
    tokio::pin!(serve_fut);
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await;
    // 优雅停机硬上限（审计 #5）：axum 的 with_graceful_shutdown 只等连接排空，
    // 若有长请求/挂死连接永不返回，进程会无限挂起。信号到达后给 30s 排空窗口，
    // 超时则丢弃 serve_fut（连接随之断开）强制退出，并 warn 留痕。
    let mut shutdown_deadline: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            r = &mut serve_fut => {
                r.context("HTTP 服务异常退出")?;
                if shutdown_deadline.is_some() {
                    tracing::info!("HTTP 服务已在优雅停机窗口内完成排空");
                }
                break;
            }
            _ = tick.tick() => {
                let _ = reclaim_if_requested();
            }
            _ = async {
                match shutdown_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            }, if shutdown_deadline.is_some() => {
                tracing::warn!("优雅停机超过 30 秒排空窗口，强制退出（丢弃未完成连接）");
                break;
            }
        }
        // 信号由 `shutdown_signal` 在 serve_fut 内部消费并写入 SHUTDOWN_AT；主循环在
        // 每次 select 唤醒（tick 或完成）后检查：首次见到信号即以「信号时刻 + 30s」
        // 为绝对截止点（探测延迟不影响截止时刻），并在下一轮 select 中 armed。
        if shutdown_deadline.is_none() {
            if let Some(at) = SHUTDOWN_AT.get() {
                let at = *at;
                shutdown_deadline = Some((at + Duration::from_secs(30)).into());
                tracing::info!("已收到退出信号，30 秒内完成排空后退出");
            }
        }
    }
    // 优雅停机前把内存里的浏览计数增量落盘，避免最后几秒计数丢失。
    match tokio::time::timeout(Duration::from_secs(5), state.flush_views()).await {
        Ok(()) => {}
        Err(_) => tracing::warn!("停机落盘浏览计数超时（5 秒），跳过剩余增量"),
    }
    Ok(())
}

/// 空闲回收判定阈值：维护循环每 5 秒一次，连续 6 个 tick 无新请求即 30 秒空闲。
const IDLE_RECLAIM_TICKS: u32 = 6;

/// 全进程空闲堆回收代际：递增后，主线程（accept 循环）与访问日志线程等按代际自检并各自
/// 对本线程堆执行 `mi_collect(true)`；tokio 工作线程由 `collect_worker_heaps` 直接并行回收。
static HEAP_RECLAIM_GEN: AtomicU64 = AtomicU64::new(0);

/// 退出信号到达时刻（`shutdown_signal` 首次设置）；`serve` 据此计算 30s 排空硬上限。
/// 用 `OnceLock<Instant>` 而非布尔标志：截止点从信号到达起算，不受主循环 5s tick 探测延迟影响。
static SHUTDOWN_AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

thread_local! {
    static HEAP_RECLAIM_SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 发布一次全线程堆回收请求（见 `reclaim_if_requested`）。
pub fn request_heap_reclaim() {
    HEAP_RECLAIM_GEN.fetch_add(1, Ordering::Release);
}

/// 当前线程检测到新的回收代际时执行一次 mimalloc 强制回收并返回 true；否则 false。
/// 供主线程 accept 循环 tick 与访问日志线程等常驻线程周期性调用（每次只读一个原子变量）。
pub fn reclaim_if_requested() -> bool {
    let gen = HEAP_RECLAIM_GEN.load(Ordering::Acquire);
    let seen = HEAP_RECLAIM_SEEN.with(|c| c.get());
    if gen == seen {
        return false;
    }
    HEAP_RECLAIM_SEEN.with(|c| c.set(gen));
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
    true
}

/// 在所有 tokio 工作线程上执行一次 mimalloc 强制回收（跨线程释放的页滞留在线程堆中）。
/// `workers` 为运行时实际工作线程数（`AppState::workers`），保证 Barrier 恰好覆盖全部工作线程。
async fn collect_worker_heaps(workers: usize) {
    let n = workers.clamp(1, 64);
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
    // 极端情况下若有工作线程被长任务占满导致屏障迟迟不齐，最多等 15 秒，不阻塞维护循环。
    let joined = async {
        for t in tasks {
            let _ = t.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(15), joined).await.is_err() {
        tracing::debug!("工作线程堆回收等待屏障超时（跳过本轮）");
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
        // 注册失败（如无 TTY 终端）时 pending 而非立即就绪：否则 server 一启动就触发停机。
        match tokio::signal::ctrl_c().await {
            Ok(()) => {}
            Err(e) => {
                tracing::error!("注册 Ctrl-C 信号失败，已忽略此信号源：{e}");
                std::future::pending::<()>().await
            }
        }
    };
    #[cfg(unix)]
    let terminate = async {
        // 注册失败同理 pending，绝不立即返回就绪（审计 #5）。
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!("注册 SIGTERM 失败，已忽略此信号源：{e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    // 记录信号到达时刻供 serve 的 30s 排空硬上限计算（审计 #5）。
    let _ = SHUTDOWN_AT.set(Instant::now());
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
        let (v, applied, reset) = cv.bump(7, 1000);
        assert_eq!((v, applied, reset), (1, true, false));
        assert_eq!(cv.get(7, 1000), (1, false));
        // 防抖窗口内连续写入：版本不变，只登记 pending
        let (v, applied, _) = cv.bump(7, 1001);
        assert_eq!((v, applied), (1, false));
        let (v, applied, _) = cv.bump(7, 1001);
        assert_eq!((v, applied), (1, false));
        assert_eq!(cv.get(7, 1001), (1, false));
        // 距上次生效满 2 秒后读取：惰性生效（1 -> 2），并告知调用方需要失效旧键
        assert_eq!(cv.get(7, 1002), (2, true));
        assert_eq!(cv.get(7, 1003), (2, false), "pending 已消化，不应重复递增");
        // 窗口外的新写入立即生效（2 -> 3）
        let (v, applied, _) = cv.bump(7, 1004);
        assert_eq!((v, applied), (3, true));
        // 其它内容互不影响
        assert_eq!(cv.get(8, 1004), (0, false));
        assert_eq!(cv.bump(8, 1004).0, 1);
        // 超过上限整体重置
        let mut big = CommentVers::default();
        for cid in 0..=65_536 {
            let (_, _, r) = big.bump(cid, 1000);
            assert!(!r, "未超上限不应重置");
        }
        let (_, _, r) = big.bump(1, 1000);
        assert!(r, "条目数超过 65,536 应触发整体重置");
        assert_eq!(big.len(), 1);
    }

    // 审计 #5：信号注册失败分支无法单测（本机注册必然成功，且失败时 future 应 pending 永不就绪，
    // 断言「不就绪」需额外挂起等待，易 flaky）。改以代码审查保证：ctrl_c / SIGTERM 两源失败时
    // 均走 `pending().await` 而非立即返回 Ok；另验证 SHUTDOWN_AT 未被误写前为空、写入后截止点
    // 计算为「信号时刻 + 30s」的 tokio::Instant，两部分逻辑在此各自可测。
    #[test]
    fn shutdown_deadline_is_signal_time_plus_30s() {
        assert!(SHUTDOWN_AT.get().is_none(), "测试进程内不应预先写入信号时刻");
        let at = Instant::now();
        let deadline: tokio::time::Instant = (at + Duration::from_secs(30)).into();
        let _ = SHUTDOWN_AT.set(at);
        let stored = *SHUTDOWN_AT.get().expect("写入后应可读");
        assert_eq!(stored, at, "存入的应为信号到达时刻");
        let stored_deadline: tokio::time::Instant = (stored + Duration::from_secs(30)).into();
        assert_eq!(stored_deadline, deadline, "截止点应为信号时刻 + 30s");
    }

    #[test]
    fn trusted_proxy_allowlist_matching() {
        // 审计 #6 函数级：名单为空恒 true（旧行为兼容）；非空严格匹配（精确/CIDR/IPv6 ::1）。
        let v4 = |s: &str| s.parse::<std::net::IpAddr>().ok().map(normalize_ip);
        assert!(peer_in_trusted_proxies(&[], None));
        assert!(peer_in_trusted_proxies(&[], Some("203.0.113.9")));
        let list: Vec<String> = ["127.0.0.0/8".into(), "::1".into()].to_vec();
        assert!(peer_in_trusted_proxies(&list, Some("127.0.0.1")));
        assert!(peer_in_trusted_proxies(&list, Some("127.5.6.7")));
        assert!(!peer_in_trusted_proxies(&list, Some("128.0.0.1")));
        assert!(peer_in_trusted_proxies(&list, Some("::1")));
        assert!(!peer_in_trusted_proxies(&list, Some("::2")));
        assert!(!peer_in_trusted_proxies(&list, None), "名单非空且对端未知应不信任");
        assert!(!peer_in_trusted_proxies(&list, Some("not-an-ip")));
        // 精确 IP 与带端口的对端串
        assert!(peer_in_trusted_proxies(&["203.0.113.9".into()], Some("203.0.113.9:54321")));
        assert!(peer_in_trusted_proxies(&["203.0.113.0/24".into()], Some("203.0.113.200")));
        assert!(!peer_in_trusted_proxies(&["203.0.113.0/24".into()], Some("203.0.114.1")));
        // IPv4 映射 IPv6 归一
        assert_eq!(v4("::ffff:127.0.0.1"), "127.0.0.1".parse::<std::net::IpAddr>().ok().map(normalize_ip));
        assert!(peer_in_trusted_proxies(&list, Some("::ffff:127.0.0.1")));
        // 畸形名单项不放行、不 panic
        assert!(!peer_in_trusted_proxies(&["garbage/99".into()], Some("127.0.0.1")));
        assert!(!peer_in_trusted_proxies(&["127.0.0.0/33".into()], Some("127.0.0.1")));
    }
}
