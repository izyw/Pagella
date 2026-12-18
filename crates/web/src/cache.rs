//! 页面缓存（§13）：moka 字节计权，value 内含 raw 与 br 两份 body。

use std::future::Future;
use std::sync::Arc;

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
        body: impl Into<Bytes>,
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
        body: impl Into<Bytes>,
        headers: Vec<(HeaderName, HeaderValue)>,
        br_enabled: bool,
    ) -> Self {
        Self::from_parsed(status, content_type, body, headers, br_enabled)
    }

    fn from_parsed(
        status: u16,
        content_type: &str,
        body: impl Into<Bytes>,
        headers: Vec<(HeaderName, HeaderValue)>,
        br_enabled: bool,
    ) -> Self {
        let body: Bytes = body.into();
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

pub fn compress_br(data: &[u8], quality: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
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
    out
}

/// 搜索结果缓存：短 TTL + 独立容量上限，命中后免 FTS/LIKE 查询与模板渲染，并可返回 br 压缩体。
/// 响应头仍为 `Cache-Control: no-store`（浏览器不缓存），这里只是服务端对相同查询的短期结果缓存。
pub const SEARCH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
pub const SEARCH_CACHE_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// moka 页面缓存。
pub struct PageCache {
    inner: moka::future::Cache<String, Arc<CachedResponse>>,
    search: moka::future::Cache<String, Arc<CachedResponse>>,
    max_bytes: u64,
}

/// 取缓存结果的三种来源（指标口径）：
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

impl PageCache {
    pub fn new(max_bytes: u64) -> Self {
        let mb = max_bytes.max(1024 * 1024);
        let weigher = |k: &String, v: &Arc<CachedResponse>| -> u32 { cache_entry_weight(k, v) };
        let inner = moka::future::Cache::builder()
            .weigher(weigher)
            .max_capacity(mb)
            .build();
        let search = moka::future::Cache::builder()
            .weigher(weigher)
            .max_capacity(SEARCH_CACHE_MAX_BYTES)
            .time_to_live(SEARCH_CACHE_TTL)
            .build();
        PageCache { inner, search, max_bytes: mb }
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

    /// 搜索结果缓存（30 秒 TTL）：同查询并发单飞。返回 (值, 来源: hit / miss / wait)。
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

    pub fn search_entry_count(&self) -> u64 {
        self.search.entry_count()
    }

    /// 同步清空页面缓存与搜索缓存（旧实现漏清 `search`，搜索缓存只能等 30s TTL 自然过期）。
    pub fn clear(&self) {
        self.inner.invalidate_all();
        self.search.invalidate_all();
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
        let mut out = Vec::new();
        let mut r = brotli::Decompressor::new(&br[..], 4096);
        use std::io::Read;
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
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
}
