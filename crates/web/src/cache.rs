//! 页面缓存（§13）：moka 字节计权，value 内含 raw 与 br 两份 body。
//!
//! 0.8.2 内存与命中率优化：
//! - 计重与真实占用对齐：br 缓冲按压缩结果分配并在结尾收紧容量，raw 体进 `Bytes` 前收紧多余容量，
//!   缓存条目权重按收紧后的实际长度累计（旧实现按 raw/2 预留 br 缓冲，容量可达实际结果的 2–6 倍）；
//! - 分桶统计（post / list / search）与淘汰监听（moka eviction listener），`/healthz` 输出原始计数；
//! - 版本变化后的主动失效：缓存键在入缓存时登记（文章按内容 id、列表页统一一组），
//!   评论/列表版本推进时精确 `invalidate` 旧键，不再等容量淘汰。

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderName, HeaderValue};
use sha2::{Digest, Sha256};

/// 栈上缓存键缓冲：热路径（缓存命中）构造键不再堆分配。
/// 常见页面/搜索键 < 192 字节直接写入内联缓冲；超长键回退到 String（功能等价）。
/// 键始终由合法 UTF-8 片段拼接，`as_str` 用安全 `from_utf8` 校验（项目禁非 FFI unsafe）。
pub struct KeyBuf {
    buf: [u8; 192],
    len: usize,
    heap: Option<String>,
}

impl KeyBuf {
    pub fn new() -> Self {
        KeyBuf { buf: [0u8; 192], len: 0, heap: None }
    }

    pub fn as_str(&self) -> &str {
        match &self.heap {
            Some(s) => s.as_str(),
            None => std::str::from_utf8(&self.buf[..self.len]).unwrap_or(""),
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
        if let Some(s) = &mut self.heap {
            s.clear();
        }
        self.heap = None;
    }
}

impl Default for KeyBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Write for KeyBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if let Some(h) = &mut self.heap {
            h.push_str(s);
            return Ok(());
        }
        if self.len + s.len() <= self.buf.len() {
            self.buf[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
            self.len += s.len();
            return Ok(());
        }
        let mut h = String::with_capacity(self.len + s.len() + 64);
        h.push_str(std::str::from_utf8(&self.buf[..self.len]).unwrap_or(""));
        h.push_str(s);
        self.heap = Some(h);
        Ok(())
    }
}

/// 进入缓存前的响应体类型：`String` / `Vec<u8>` 先收紧多余容量再零拷贝转为 `Bytes`。
/// 模板渲染输出等缓冲的 capacity 常明显大于 len，若不收紧会在缓存中按 capacity 长期驻留。
pub trait IntoShrunkBytes {
    fn into_shrunk_bytes(self) -> Bytes;
}

/// 仅在余量超过 1/8 且大于 256 字节时收紧（小余量不值得一次重分配与拷贝）。
fn shrink_vec(v: Vec<u8>) -> Vec<u8> {
    if v.capacity() > v.len() + (v.len() >> 3) + 256 {
        let mut v = v;
        v.shrink_to_fit();
        v
    } else {
        v
    }
}

impl IntoShrunkBytes for String {
    fn into_shrunk_bytes(self) -> Bytes {
        Bytes::from(shrink_vec(self.into_bytes()))
    }
}

impl IntoShrunkBytes for Vec<u8> {
    fn into_shrunk_bytes(self) -> Bytes {
        Bytes::from(shrink_vec(self))
    }
}

impl IntoShrunkBytes for &'static str {
    fn into_shrunk_bytes(self) -> Bytes {
        Bytes::from_static(self.as_bytes())
    }
}

impl IntoShrunkBytes for Bytes {
    fn into_shrunk_bytes(self) -> Bytes {
        self
    }
}

/// 缓存单测可用的统一响应结构。
/// 0.8.1：响应头在缓存条目创建时一次性解析为 `HeaderName/HeaderValue`（并预生成 Content-Type/ETag
/// 的头值），命中路径每次应答只做引用计数克隆，不再逐请求解析/校验头部字符串。
#[derive(Clone)]
pub struct CachedResponse {
    pub status: u16,
    pub content_type: String,
    pub content_type_hv: HeaderValue,
    pub etag: String,
    pub etag_hv: HeaderValue,
    /// 额外响应头（Cache-Control / CSP 等）。
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body_raw: Bytes,
    pub body_br: Bytes,
}

impl CachedResponse {
    pub fn new(
        status: u16,
        content_type: &str,
        body: impl IntoShrunkBytes,
        headers: Vec<(String, String)>,
        br_enabled: bool,
    ) -> Self {
        let mut hs = Vec::with_capacity(headers.len());
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&v)) {
                hs.push((name, val));
            }
        }
        Self::from_parsed(status, content_type, body, hs, br_enabled)
    }

    /// 使用已解析的响应头重建响应（filter.page 改写 HTML 时复用原头，不重新解析字符串）。
    pub fn rebuild_body(
        status: u16,
        content_type: &str,
        body: impl IntoShrunkBytes,
        headers: Vec<(HeaderName, HeaderValue)>,
        br_enabled: bool,
    ) -> Self {
        Self::from_parsed(status, content_type, body, headers, br_enabled)
    }

    fn from_parsed(
        status: u16,
        content_type: &str,
        body: impl IntoShrunkBytes,
        headers: Vec<(HeaderName, HeaderValue)>,
        br_enabled: bool,
    ) -> Self {
        let body: Bytes = body.into_shrunk_bytes();
        let etag = etag_of(&body);
        let body_br = if br_enabled && body.len() >= 256 {
            Bytes::from(compress_br(&body, dynamic_br_quality(body.len())))
        } else {
            Bytes::new()
        };
        let content_type_hv = HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("text/plain; charset=utf-8"));
        let etag_hv = HeaderValue::from_str(&etag)
            .unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
        CachedResponse {
            status,
            content_type: content_type.to_string(),
            content_type_hv,
            etag,
            etag_hv,
            headers,
            body_raw: body,
            body_br,
        }
    }

    pub fn html(status: u16, html: String, cache_control: &str, csp: Option<&str>, br_enabled: bool) -> Self {
        let mut headers = vec![("cache-control".to_string(), cache_control.to_string())];
        if let Some(c) = csp {
            headers.push(("content-security-policy".to_string(), c.to_string()));
        }
        CachedResponse::new(status, "text/html; charset=utf-8", html, headers, br_enabled)
    }

    pub fn with_header(mut self, k: &str, v: &str) -> Self {
        if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            self.headers.push((name, val));
        }
        self
    }

    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(hk, _)| hk.as_str().eq_ignore_ascii_case(k))
            .and_then(|(_, v)| v.to_str().ok())
    }
}

/// ETag：sha256 前 16 字节 hex（强校验，带引号）。
pub fn etag_of(body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(body);
    let digest = h.finalize();
    format!("\"{}\"", hex::encode(&digest[..16]))
}

/// brotli 压缩（Tier 0 `.html.br` 用 q=11，动态缓存用 q=4）。
///
/// 窗口大小按输入长度选择，而不是固定 lgwin=22（4MB 滑窗）：brotli 编码器状态会为
/// 窗口分配环形缓冲区，固定 4MB 时每次并发压缩都要占用数 MB，高并发缓存未命中时
/// 瞬时内存可达数百 MB（压测 0.6.4 实测 Private 峰值 791MB 的主因之一）。
/// 只要窗口 ≥ 输入长度，压缩率与 lgwin=22 等价（输入放得下整个窗口内），
/// 而常见 10–256KB 页面只需 64KB–256KB 窗口，单次压缩内存下降 16–64 倍。
pub fn lgwin_for(input_len: usize) -> u32 {
    // brotli 窗口实际可用大小为 2^lgwin - 16 字节
    let need = input_len.saturating_add(32);
    if need <= (1 << 16) {
        16
    } else if need <= (1 << 18) {
        18
    } else if need <= (1 << 20) {
        20
    } else {
        22
    }
}

/// 动态渲染（缓存未命中时同步压缩）的 brotli 质量档位：页面越大越降档。
/// 0.6.5 固定 q=4；压测显示长稳阶段文章页/列表页变大后，渲染线程同步 q=4 压缩明显拖慢吞吐，
/// 而 q=2/3 对 64KB 以上 HTML 的压缩率损失很小（静态落盘仍用 q=11，不受影响）。
pub fn dynamic_br_quality(input_len: usize) -> u32 {
    if input_len >= 256 * 1024 {
        2
    } else if input_len >= 64 * 1024 {
        3
    } else {
        4
    }
}

/// 压缩输出容量初始估算：常见中文站 HTML 的 br 输出约为 raw 的 12–25%，按 1/8 起步，
/// 小输入至少 64 字节、大输入封顶 32KB；结束后 `shrink_to_fit` 收紧到实际长度。
/// （0.8.1 及以前按 `raw / 2 + 32` 预留：126KB 文章页 br 实际 15.6KB 却占 63.4KB 容量，
/// 容量又不会被 moka 权重计入，缓存写满 64MB 时实际多占约 50MB。）
pub fn compress_br(data: &[u8], quality: u32) -> Vec<u8> {
    let cap = (data.len() / 8).clamp(64, 32 * 1024);
    let mut out = Vec::with_capacity(cap);
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 4096, quality, lgwin_for(data.len()));
        use std::io::Write;
        if w.write_all(data).is_err() {
            return Vec::new();
        }
        if w.flush().is_err() {
            return Vec::new();
        }
    }
    out.shrink_to_fit();
    out
}

/// 搜索结果缓存：独立容量上限，命中后免 FTS/LIKE 查询与模板渲染，并可返回 br 压缩体。
/// 响应头仍为 `Cache-Control: no-store`（浏览器不缓存），这里只是服务端对相同查询的结果缓存。
/// 0.8.2 去掉原来的 30 秒 TTL：键已含内容 epoch（内容/设置变更即换键并随 `clear()` 清空），
/// 固定 TTL 只会让热点查询每 30 秒必然未命中一次；改由容量淘汰控制上限。
pub const SEARCH_CACHE_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// 缓存桶：文章/其它页（post）、列表页（list）、搜索（search）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CacheBucket {
    Post,
    List,
    Search,
}

impl CacheBucket {
    pub fn as_str(self) -> &'static str {
        match self {
            CacheBucket::Post => "post",
            CacheBucket::List => "list",
            CacheBucket::Search => "search",
        }
    }
}

/// 单桶计数（hits/misses/waits 由请求路径记录；evictions/expired 由 moka 淘汰监听记录）。
#[derive(Default)]
pub struct BucketCounters {
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub waits: AtomicU64,
    /// 容量淘汰（RemovalCause::Size）。
    pub evictions: AtomicU64,
    /// TTL 过期（RemovalCause::Expired）。
    pub expired: AtomicU64,
}

/// 缓存统计：按桶计数 + 绕过缓存的渲染计数（`/healthz` 输出）。
#[derive(Default)]
pub struct CacheStats {
    pub post: BucketCounters,
    pub list: BucketCounters,
    pub search: BucketCounters,
    /// 未经缓存直接渲染的请求计数（allow_cache=false 静态重建、关闭 html_cache、非缓存路由等）。
    pub bypass: AtomicU64,
}

impl CacheStats {
    pub fn bucket(&self, b: CacheBucket) -> &BucketCounters {
        match b {
            CacheBucket::Post => &self.post,
            CacheBucket::List => &self.list,
            CacheBucket::Search => &self.search,
        }
    }

    /// 记录一次缓存查询结果并返回访问日志用的状态字符串（hit / miss / wait）。
    pub fn note(&self, b: CacheBucket, outcome: CacheOutcome) -> &'static str {
        let c = self.bucket(b);
        match outcome {
            CacheOutcome::Hit => {
                c.hits.fetch_add(1, Ordering::Relaxed);
                "hit"
            }
            CacheOutcome::Miss => {
                c.misses.fetch_add(1, Ordering::Relaxed);
                "miss"
            }
            CacheOutcome::Wait => {
                c.waits.fetch_add(1, Ordering::Relaxed);
                "wait"
            }
        }
    }

    /// 汇总所有桶：(hits, misses, waits, evictions, expired, bypass)。
    pub fn totals(&self) -> (u64, u64, u64, u64, u64, u64) {
        let load = |c: &BucketCounters| {
            (
                c.hits.load(Ordering::Relaxed),
                c.misses.load(Ordering::Relaxed),
                c.waits.load(Ordering::Relaxed),
                c.evictions.load(Ordering::Relaxed),
                c.expired.load(Ordering::Relaxed),
            )
        };
        let (h1, m1, w1, e1, x1) = load(&self.post);
        let (h2, m2, w2, e2, x2) = load(&self.list);
        let (h3, m3, w3, e3, x3) = load(&self.search);
        (
            h1 + h2 + h3,
            m1 + m2 + m3,
            w1 + w2 + w3,
            e1 + e2 + e3,
            x1 + x2 + x3,
            self.bypass.load(Ordering::Relaxed),
        )
    }
}

/// 缓存结果的三种来源（指标口径）：
/// - `Hit`：调用前条目已在缓存中；
/// - `Miss`：本次调用执行了 `init`（渲染/查询）；
/// - `Wait`：同 key 已有请求在执行 `init`，本次调用等待并复用了它的结果（单飞等待者）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CacheOutcome {
    Hit,
    Miss,
    Wait,
}

impl CacheOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            CacheOutcome::Hit => "hit",
            CacheOutcome::Miss => "miss",
            CacheOutcome::Wait => "wait",
        }
    }
}

async fn get_or_try_in<F, Fut>(
    cache: &moka::future::Cache<String, Arc<CachedResponse>>,
    key: &str,
    init: F,
) -> Result<(Arc<CachedResponse>, CacheOutcome), String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<CachedResponse, String>>,
{
    // try_get_with 会合并同 key 并发求值；用 AtomicBool 判断本次是否走了 init。
    // 旧实现把「等待他人求值」也记为 hit（hit 标志保持 true），导致大量 0.7–1.2s 的
    // 单飞等待在指标/日志里显示成慢 hit，掩盖了真实的未命中重渲染。
    // 热路径优化：先直接查一次，命中即返回（原实现先 get 判 existed、再 try_get_with 内部又查一次，
    // 每次命中要做两遍 moka 查找）。未命中才进入单飞合并：谁跑了 init 记 Miss，等别人求值记 Wait。
    if let Some(v) = cache.get(key).await {
        return Ok((v, CacheOutcome::Hit));
    }
    let ran_init = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ran_init2 = ran_init.clone();
    let v = cache
        .try_get_with(key.to_string(), async move {
            ran_init2.store(true, std::sync::atomic::Ordering::SeqCst);
            init().await.map(Arc::new)
        })
        .await
        .map_err(|e| format!("{e}"))?;
    let outcome = if ran_init.load(std::sync::atomic::Ordering::SeqCst) {
        CacheOutcome::Miss
    } else {
        CacheOutcome::Wait
    };
    Ok((v, outcome))
}

/// 单条缓存实际占用估算：key + 响应结构/头部/ETag/Content-Type + 原始体 + br 压缩体 + 固定开销。
/// raw 与 br 缓冲在入缓存前已收紧容量（见 `IntoShrunkBytes` / `compress_br`），长度即实际占用。
/// 旧实现只计 `body_raw + body_br + 64`，漏掉 key（含 epoch/主题/查询串）、响应头（CSP 等）与
/// Vec/HashMap 桶开销；攻击者用大量不同查询串/路径时实际内存可明显超出 64MB 上限。
pub fn cache_entry_weight(key: &str, v: &CachedResponse) -> u32 {
    let header_bytes: usize = v
        .headers
        .iter()
        .map(|(a, b)| a.as_str().len() + b.as_bytes().len() + 2)
        .sum();
    let total = std::mem::size_of::<CachedResponse>()
        + key.len()
        + v.content_type.len()
        + v.etag.len()
        + header_bytes
        + v.body_raw.len()
        + v.body_br.len()
        + 128; // Arc 分配头、Vec 容量余量与 moka 节点元数据估算
    total.min(u32::MAX as usize) as u32
}

/// 列表页缓存键的失效组编号（内容 id 恒为正数，不与文章页分组冲突）。
pub const LIST_GROUP: i64 = 0;
/// 键登记表上限：超过后整体清空（只丢失「主动失效」优化，键本身带版本号仍不可达旧条目）。
const KEY_REGISTRY_MAX: usize = 16_384;
/// 单个分组最多登记的键数（同一内容在启用 `filter.query_args` 插件时可能有多个查询变体）。
const GROUP_KEYS_MAX: usize = 16;

#[derive(Default)]
struct KeyRegistry {
    groups: HashMap<i64, Vec<String>>,
    total: usize,
}

/// moka 页面缓存。
pub struct PageCache {
    inner: Arc<moka::future::Cache<String, Arc<CachedResponse>>>,
    search: Arc<moka::future::Cache<String, Arc<CachedResponse>>>,
    max_bytes: u64,
    stats: Arc<CacheStats>,
    keys: Mutex<KeyRegistry>,
}

impl PageCache {
    pub fn new(max_bytes: u64) -> Self {
        let mb = max_bytes.max(1024 * 1024);
        let stats = Arc::new(CacheStats::default());
        let weigher = |k: &String, v: &Arc<CachedResponse>| -> u32 { cache_entry_weight(k, v) };

        let stats_main = stats.clone();
        let inner = Arc::new(
            moka::future::Cache::<String, Arc<CachedResponse>>::builder()
                .weigher(weigher)
                .max_capacity(mb)
                .eviction_listener(move |k: Arc<String>, _v: Arc<CachedResponse>, cause: moka::notification::RemovalCause| {
                    // 键前缀区分桶：`l:` 列表页，其余为 post（文章/其它页）
                    let b = if k.starts_with("l:") { &stats_main.list } else { &stats_main.post };
                    match cause {
                        moka::notification::RemovalCause::Size => {
                            b.evictions.fetch_add(1, Ordering::Relaxed);
                        }
                        moka::notification::RemovalCause::Expired => {
                            b.expired.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                })
                .build(),
        );
        let stats_search = stats.clone();
        let search = Arc::new(
            moka::future::Cache::<String, Arc<CachedResponse>>::builder()
                .weigher(weigher)
                .max_capacity(SEARCH_CACHE_MAX_BYTES)
                .eviction_listener(move |_k: Arc<String>, _v: Arc<CachedResponse>, cause: moka::notification::RemovalCause| {
                    match cause {
                        moka::notification::RemovalCause::Size => {
                            stats_search.search.evictions.fetch_add(1, Ordering::Relaxed);
                        }
                        moka::notification::RemovalCause::Expired => {
                            stats_search.search.expired.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                })
                .build(),
        );
        PageCache {
            inner,
            search,
            max_bytes: mb,
            stats,
            keys: Mutex::new(KeyRegistry::default()),
        }
    }

    pub fn stats(&self) -> &CacheStats {
        &self.stats
    }

    /// 热路径快速命中检查：只做一次 moka 读取，不创建未命中初始化闭包。
    /// 调用方命中时免去 Route/RenderCtx/AppState 的克隆；未命中再走 `get_or_try` 单飞。
    pub async fn peek(&self, key: &str) -> Option<Arc<CachedResponse>> {
        self.inner.get(key).await
    }

    pub async fn peek_search(&self, key: &str) -> Option<Arc<CachedResponse>> {
        self.search.get(key).await
    }

    /// 页面缓存单飞：同 key 并发只执行一次 `init`。返回 (值, 来源: hit / miss / wait)。
    pub async fn get_or_try<F, Fut>(
        &self,
        key: &str,
        init: F,
    ) -> Result<(Arc<CachedResponse>, CacheOutcome), String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<CachedResponse, String>>,
    {
        get_or_try_in(&self.inner, key, init).await
    }

    /// 搜索结果缓存：同查询并发单飞。返回 (值, 来源: hit / miss / wait)。
    pub async fn get_or_try_search<F, Fut>(
        &self,
        key: &str,
        init: F,
    ) -> Result<(Arc<CachedResponse>, CacheOutcome), String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<CachedResponse, String>>,
    {
        get_or_try_in(&self.search, key, init).await
    }

    /// 登记已入缓存的页面键（只在未命中渲染完成后调用）：供版本推进时精确失效旧条目。
    /// 分组：文章/页面按内容 id，列表页统一 `LIST_GROUP`，其它（404 等）为 0。
    pub fn register_key(&self, group: i64, key: &str) {
        let mut g = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if g.total >= KEY_REGISTRY_MAX {
            g.groups.clear();
            g.total = 0;
        }
        let removed = {
            let e = g.groups.entry(group).or_default();
            if e.iter().any(|k| k == key) {
                return;
            }
            // 单组异常多的查询变体：丢弃旧登记（旧键仍含版本号不可达，最多留待容量淘汰）
            let removed = if e.len() >= GROUP_KEYS_MAX {
                let n = e.len();
                e.clear();
                n
            } else {
                0
            };
            e.push(key.to_string());
            removed
        };
        g.total = g.total.saturating_add(1).saturating_sub(removed);
    }

    /// 主动失效某分组登记的全部键（旧版本的页面/列表条目），释放内存并避免继续占容量。
    /// moka 的 `invalidate` 是异步方法：在有 tokio 运行时的调用点（请求/维护任务）派生一个小任务
    /// 逐键移除；没有运行时（纯同步上下文）时仅丢弃登记，旧键因含旧版本号已不可达，等容量淘汰。
    pub fn invalidate_group(&self, group: i64) {
        let keys = {
            let mut g = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            match g.groups.remove(&group) {
                Some(v) => {
                    g.total = g.total.saturating_sub(v.len());
                    v
                }
                None => return,
            }
        };
        if keys.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = self.inner.clone();
            handle.spawn(async move {
                for k in keys {
                    inner.invalidate(k.as_str()).await;
                }
            });
        }
    }

    /// 列表页版本推进：失效全部列表缓存条目。
    pub fn invalidate_list(&self) {
        self.invalidate_group(LIST_GROUP);
    }

    pub fn search_entry_count(&self) -> u64 {
        self.search.entry_count()
    }

    /// 同步清空页面缓存与搜索缓存（旧实现漏清 `search`，搜索缓存只能等 30s TTL 自然过期）。
    pub fn clear(&self) {
        self.inner.invalidate_all();
        self.search.invalidate_all();
        let mut g = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        g.groups.clear();
        g.total = 0;
    }

    /// 推进 moka 的异步维护任务（容量淘汰 + TTL 过期回收）。
    /// moka 的 `entry_count`/`weighted_size` 与内存回收是最终一致的；高压下由后台维护任务定期调用，
    /// 避免过期/超限条目在内存里滞留过久。
    pub async fn run_pending_tasks(&self) {
        self.inner.run_pending_tasks().await;
        self.search.run_pending_tasks().await;
    }

    pub fn entry_count(&self) -> u64 {
        self.inner.entry_count()
    }

    pub fn search_weighted_size(&self) -> u64 {
        self.search.weighted_size()
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn weighted_size(&self) -> u64 {
        self.inner.weighted_size()
    }

    /// 页面缓存按前缀拆分桶规模：(post 条目, post 估算字节, list 条目, list 估算字节)。
    /// 仅在 `/healthz` 等观测接口按需遍历，不在请求热路径调用。
    pub fn bucket_sizes(&self) -> (u64, u64, u64, u64) {
        let mut pe = 0u64;
        let mut pb = 0u64;
        let mut le = 0u64;
        let mut lb = 0u64;
        for (k, v) in self.inner.iter() {
            let w = cache_entry_weight(k.as_str(), v.as_ref()) as u64;
            if k.starts_with("l:") {
                le += 1;
                lb += w;
            } else {
                pe += 1;
                pb += w;
            }
        }
        (pe, pb, le, lb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_stable_and_16_bytes_hex() {
        let a = etag_of(b"hello");
        let b = etag_of(b"hello");
        assert_eq!(a, b);
        assert_eq!(a.len(), 34); // 2 quotes + 32 hex
        assert_ne!(a, etag_of(b"hello!"));
    }

    #[test]
    fn br_roundtrip() {
        let data = b"hello hello hello hello hello hello hello hello".repeat(20);
        let br = compress_br(&data, 4);
        assert!(!br.is_empty());
        assert!(br.len() < data.len());
        // 0.8.2：输出缓冲收紧到实际长度（旧实现预留 raw/2 容量，br 体在缓存里按容量占内存）
        assert_eq!(br.capacity(), br.len(), "br 输出容量应等于实际长度");
        let mut out = Vec::new();
        let mut r = brotli::Decompressor::new(&br[..], 4096);
        use std::io::Read;
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn body_with_excess_capacity_is_shrunk_before_caching() {
        // 模拟模板输出：容量远大于实际长度
        let mut s = String::with_capacity(512 * 1024);
        s.push_str("<html>tiny</html>");
        let expect_len = s.len();
        let c = CachedResponse::html(200, s, "no-store", None, true);
        assert_eq!(c.body_raw.len(), expect_len);
        let w = cache_entry_weight("k", &c);
        assert!(w < 2048, "缓存条目权重不应包含未使用的预留容量：{w}");
        // br 体同样按实际结果计权（压缩后长度 <= 原始长度）
        assert!(c.body_br.len() <= c.body_raw.len());
    }

    #[tokio::test]
    async fn cache_weighs_raw_plus_br_and_dedupes() {
        let c = PageCache::new(1024 * 1024);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = calls.clone();
        let (v1, hit1) = c
            .get_or_try("k", || async move {
                c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(CachedResponse::html(200, "x".repeat(1024), "public, max-age=0, must-revalidate", None, true))
            })
            .await
            .unwrap();
        assert_eq!(hit1, CacheOutcome::Miss);
        let (_, hit2) = c
            .get_or_try("k", || async { panic!("不应重复求值") })
            .await
            .unwrap();
        assert_eq!(hit2, CacheOutcome::Hit);
        assert_eq!(v1.body_raw.len(), 1024);
        assert!(!v1.body_br.is_empty());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // moka 的计数是最终一致的：先推进维护任务再断言
        c.inner.run_pending_tasks().await;
        assert!(c.entry_count() >= 1);
    }

    #[test]
    fn weight_counts_key_headers_and_bodies() {
        let c = CachedResponse::html(200, "x".repeat(1000), "no-store", Some("default-src 'self'"), true);
        let base = cache_entry_weight("k", &c);
        assert!(base >= 1000, "计权至少应包含 body 长度：{base}");
        // 更长的 key / 额外响应头应显著增加权重
        let big_key = "q".repeat(500);
        let w_big_key = cache_entry_weight(&big_key, &c);
        assert_eq!(w_big_key, base + 499, "计权应计入 key 长度：{base} -> {w_big_key}");
        let with_headers = CachedResponse {
            headers: {
                let mut h = c.headers.clone();
                for i in 0..10 {
                    h.push((
                        HeaderName::from_bytes(format!("x-test-{i}").as_bytes()).unwrap(),
                        HeaderValue::from_str(&"v".repeat(100)).unwrap(),
                    ));
                }
                h
            },
            ..c.clone()
        };
        let w_headers = cache_entry_weight("k", &with_headers);
        assert!(w_headers >= base + 1000, "计权应计入响应头长度：{base} -> {w_headers}");
    }

    #[test]
    fn lgwin_scales_with_input() {
        assert_eq!(lgwin_for(0), 16);
        assert_eq!(lgwin_for(32 * 1024), 16);
        assert_eq!(lgwin_for(128 * 1024), 18);
        assert_eq!(lgwin_for(512 * 1024), 20);
        assert_eq!(lgwin_for(4 * 1024 * 1024), 22);
    }

    #[test]
    fn keybuf_inline_and_overflow() {
        use std::fmt::Write;
        let mut k = KeyBuf::new();
        write!(k, "p:{}:{}:{}", 12, 1, "default").unwrap();
        assert_eq!(k.as_str(), "p:12:1:default");
        let mut big = KeyBuf::new();
        let long = "x".repeat(300);
        write!(big, "s:{long}").unwrap();
        assert_eq!(big.as_str().len(), 302);
        assert!(big.as_str().ends_with(&long));
        big.clear();
        assert_eq!(big.as_str(), "");
    }

    #[test]
    fn dynamic_br_quality_shifts_by_size() {
        assert_eq!(dynamic_br_quality(0), 4);
        assert_eq!(dynamic_br_quality(64 * 1024 - 1), 4);
        assert_eq!(dynamic_br_quality(64 * 1024), 3);
        assert_eq!(dynamic_br_quality(256 * 1024 - 1), 3);
        assert_eq!(dynamic_br_quality(256 * 1024), 2);
    }

    #[tokio::test]
    async fn single_flight_waiter_is_reported_as_wait() {
        let c = Arc::new(PageCache::new(1024 * 1024));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let c1 = c.clone();
        let started1 = started.clone();
        let release1 = release.clone();
        let t1 = tokio::spawn(async move {
            c1.get_or_try("k", || async move {
                started1.notify_one();
                release1.notified().await;
                Ok(CachedResponse::html(200, "x".repeat(512), "no-store", None, false))
            })
            .await
            .unwrap()
        });
        started.notified().await;
        // 第二个调用与 init 并发：自身不执行 init，属于等待者
        let c2 = c.clone();
        let t2 = tokio::spawn(async move {
            c2.get_or_try("k", || async { panic!("等待者不应重复求值") })
                .await
                .unwrap()
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        release.notify_one();
        let r1 = t1.await.unwrap();
        let r2 = t2.await.unwrap();
        assert_eq!(r1.1, CacheOutcome::Miss, "首个调用应为 miss");
        assert_eq!(r2.1, CacheOutcome::Wait, "同 key 等待者应为 wait 而不是 hit");
        // 之后再取才是真正的 hit
        let (_, r3) = c
            .get_or_try("k", || async { panic!("不应重复求值") })
            .await
            .unwrap();
        assert_eq!(r3, CacheOutcome::Hit);
    }

    #[tokio::test]
    async fn clear_also_clears_search_cache() {
        let c = PageCache::new(1024 * 1024);
        let mk = || async {
            Ok(CachedResponse::html(200, "search-result".to_string(), "no-store", None, false))
        };
        let _ = c.get_or_try_search("s:k1", mk).await.unwrap();
        let _ = c.get_or_try("p:k1", mk).await.unwrap();
        c.run_pending_tasks().await;
        assert!(c.search_entry_count() >= 1);
        c.clear();
        c.run_pending_tasks().await;
        assert_eq!(c.entry_count(), 0);
        assert_eq!(c.search_entry_count(), 0);
    }

    #[tokio::test]
    async fn invalidate_group_removes_only_registered_keys() {
        let c = PageCache::new(1024 * 1024);
        let mk = || async {
            Ok(CachedResponse::html(200, "body".to_string(), "no-store", None, false))
        };
        let _ = c.get_or_try("p:1:1:default:/a/:-:c1", mk).await.unwrap();
        let _ = c.get_or_try("p:1:1:default:/b/:-:c1", mk).await.unwrap();
        let _ = c.get_or_try("l:1:1:default:/:-:l1", mk).await.unwrap();
        c.register_key(11, "p:1:1:default:/a/:-:c1");
        c.register_key(12, "p:1:1:default:/b/:-:c1");
        c.register_key(LIST_GROUP, "l:1:1:default:/:-:l1");
        // 文章 11 的版本推进：只失效它自己登记的键
        c.invalidate_group(11);
        tokio::task::yield_now().await;
        c.run_pending_tasks().await;
        assert!(c.peek("p:1:1:default:/a/:-:c1").await.is_none());
        assert!(c.peek("p:1:1:default:/b/:-:c1").await.is_some());
        assert!(c.peek("l:1:1:default:/:-:l1").await.is_some());
        // 列表版本推进：清空列表键
        c.invalidate_list();
        tokio::task::yield_now().await;
        c.run_pending_tasks().await;
        assert!(c.peek("l:1:1:default:/:-:l1").await.is_none());
        assert!(c.peek("p:1:1:default:/b/:-:c1").await.is_some());
        // 未知分组无副作用
        c.invalidate_group(999);
        c.run_pending_tasks().await;
        assert!(c.peek("p:1:1:default:/b/:-:c1").await.is_some());
    }

    #[tokio::test]
    async fn stats_count_by_bucket_and_weight_buckets() {
        let c = PageCache::new(1024 * 1024);
        let mk = || async { Ok(CachedResponse::html(200, "payload".to_string(), "no-store", None, false)) };
        let (_, o1) = c.get_or_try("p:1:1:default:/a/:-:c0", mk).await.unwrap();
        let (_, o2) = c.get_or_try("p:1:1:default:/a/:-:c0", mk).await.unwrap();
        let (_, o3) = c.get_or_try("l:1:1:default:/:-:l0", mk).await.unwrap();
        let (_, o4) = c.get_or_try_search("s:q", mk).await.unwrap();
        assert_eq!(c.stats().note(CacheBucket::Post, o1), "miss");
        assert_eq!(c.stats().note(CacheBucket::Post, o2), "hit");
        assert_eq!(c.stats().note(CacheBucket::List, o3), "miss");
        assert_eq!(c.stats().note(CacheBucket::Search, o4), "miss");
        let (hits, misses, waits, _ev, _exp, bypass) = c.stats().totals();
        assert_eq!((hits, misses, waits, bypass), (1, 3, 0, 0));
        c.run_pending_tasks().await;
        let (pe, pb, le, lb) = c.bucket_sizes();
        assert_eq!((pe, le), (1, 1));
        assert!(pb > 0 && lb > 0);
    }
}
