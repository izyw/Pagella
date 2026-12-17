//! 页面缓存（§13）：moka 字节计权，value 内含 raw 与 br 两份 body。

use std::future::Future;
use std::sync::Arc;

use axum::body::Bytes;
use sha2::{Digest, Sha256};

/// 缓存单测可用的统一响应结构。
#[derive(Clone)]
pub struct CachedResponse {
    pub status: u16,
    pub content_type: String,
    pub etag: String,
    /// 额外响应头（Cache-Control / CSP / Vary 等）。
    pub headers: Vec<(String, String)>,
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
        let body: Bytes = body.into();
        let etag = etag_of(&body);
        let body_br = if br_enabled && body.len() >= 256 {
            Bytes::from(compress_br(&body, 4))
        } else {
            Bytes::new()
        };
        CachedResponse {
            status,
            content_type: content_type.to_string(),
            etag,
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
        self.headers.push((k.to_string(), v.to_string()));
        self
    }

    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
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
pub fn compress_br(data: &[u8], quality: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 4096, quality, 22);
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

async fn get_or_try_in<F, Fut>(
    cache: &moka::future::Cache<String, Arc<CachedResponse>>,
    key: &str,
    init: F,
) -> Result<(Arc<CachedResponse>, bool), String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<CachedResponse, String>>,
{
    // try_get_with 会合并同 key 并发求值；用 AtomicBool 判断本次是否走了 init。
    let hit = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let hit2 = hit.clone();
    let v = cache
        .try_get_with(key.to_string(), async move {
            hit2.store(false, std::sync::atomic::Ordering::SeqCst);
            init().await.map(Arc::new)
        })
        .await
        .map_err(|e| format!("{e}"))?;
    Ok((v, hit.load(std::sync::atomic::Ordering::SeqCst)))
}

impl PageCache {
    pub fn new(max_bytes: u64) -> Self {
        let mb = max_bytes.max(1024 * 1024);
        let weigher = |_k: &String, v: &Arc<CachedResponse>| -> u32 {
            (v.body_raw.len() + v.body_br.len() + 64).min(u32::MAX as usize) as u32
        };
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

    /// 页面缓存单飞：同 key 并发只执行一次 `init`。返回 (值, 是否命中)。
    pub async fn get_or_try<F, Fut>(
        &self,
        key: &str,
        init: F,
    ) -> Result<(Arc<CachedResponse>, bool), String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<CachedResponse, String>>,
    {
        get_or_try_in(&self.inner, key, init).await
    }

    /// 搜索结果缓存（30 秒 TTL）：同查询并发单飞。返回 (值, 是否命中)。
    pub async fn get_or_try_search<F, Fut>(
        &self,
        key: &str,
        init: F,
    ) -> Result<(Arc<CachedResponse>, bool), String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<CachedResponse, String>>,
    {
        get_or_try_in(&self.search, key, init).await
    }

    pub fn search_entry_count(&self) -> u64 {
        self.search.entry_count()
    }

    pub fn clear(&self) {
        self.inner.invalidate_all();
    }

    pub fn entry_count(&self) -> u64 {
        self.inner.entry_count()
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
        assert!(!hit1);
        let (_, hit2) = c
            .get_or_try("k", || async { panic!("不应重复求值") })
            .await
            .unwrap();
        assert!(hit2);
        assert_eq!(v1.body_raw.len(), 1024);
        assert!(!v1.body_br.is_empty());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // moka 的计数是最终一致的：先推进维护任务再断言
        c.inner.run_pending_tasks().await;
        assert!(c.entry_count() >= 1);
    }
}
