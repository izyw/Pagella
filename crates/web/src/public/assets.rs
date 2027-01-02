use super::*;

/// SVG 响应追加沙箱 CSP（允许内联样式；禁止脚本、外链资源与脚本执行）。
fn add_svg_csp(mut resp: Response, ctype: &str) -> Response {
    if ctype == "image/svg+xml" {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            axum::http::HeaderValue::from_static(crate::media::SVG_CSP),
        );
    }
    resp
}

fn mime_by_ext(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "wasm" => "application/wasm",
        "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 进程内共享静态资源（/assets/*）：按 (相对路径, mtime, 字节数, 编码) 缓存压缩产物与 ETag。
/// 命中后免读盘、免重复 brotli/gzip，直出 Bytes 零拷贝分片。
struct ShareAsset {
    enc: &'static str,
    body: Bytes,
    etag: String,
}

fn share_cache() -> &'static moka::future::Cache<String, Arc<ShareAsset>> {
    static C: OnceLock<moka::future::Cache<String, Arc<ShareAsset>>> = OnceLock::new();
    C.get_or_init(|| {
        moka::future::Cache::builder()
            .weigher(|k: &String, v: &Arc<ShareAsset>| -> u32 {
                (v.body.len() + k.len() + v.etag.len() + v.enc.len() + 128).min(u32::MAX as usize) as u32
            })
            .max_capacity(16 * 1024 * 1024)
            .build()
    })
}

/// 推进静态资源缓存的异步维护（容量淘汰 / 过期回收），由全局维护任务周期调用。
pub async fn maintain_share_cache() {
    share_cache().run_pending_tasks().await;
}

/// 活动主题提供的 Service Worker 脚本（`/sw.js`，作用域为站点根）。
/// 读 `resources/themes/<活动主题>/sw.js`；主题不提供则 404（页面里的注册调用静默失败，不影响浏览）。
/// 用 `no-cache` + ETag：浏览器每次 SW 更新检查都向源站确认，拿到最新脚本或 304。
pub(crate) async fn serve_theme_sw(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let slug = st.themes.runtime().slug.clone();
    let Some(p) = pagella_core::util::safe_join(&st.themes_dir, &format!("{slug}/sw.js")) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(bytes) = tokio::fs::read(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let etag = crate::cache::etag_of(&bytes);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|part| {
            let v = part.trim().trim_start_matches("W/").trim_matches('"');
            v == "*" || v == etag.trim_matches('"')
        }) {
            let b = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, "no-cache")
                .header("x-content-type-options", "nosniff");
            let mut resp = b.body(Body::empty()).unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::ETAG, &etag)
        .header("x-content-type-options", "nosniff");
    let mut resp = b.body(Body::from(bytes)).unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

pub(crate) async fn serve_share_file(st: &Arc<AppState>, rel: &str, headers: &HeaderMap, query: &str) -> Response {
    let rel_raw = percent_decode(rel.trim_start_matches('/'));
    // URL → 位置映射：
    //   /assets/admin/x         → 内嵌后台静态资源（admin.css / admin.js）
    //   /assets/plugins/<id>/x  → resources/plugins/<id>/assets/x
    //                             （仅已启用且声明 assets 权限的插件可访问，否则 404）
    //   /assets/themes/<slug>/x → resources/themes/<slug>/x（默认主题与用户主题同在此目录）
    if let Some(name) = rel_raw.strip_prefix("admin/") {
        return serve_admin_asset(name, headers, query).await;
    }
    let (rel, p) = if let Some(rest) = rel_raw.strip_prefix("plugins/") {
        let mut it = rest.splitn(2, '/');
        let id = it.next().unwrap_or("");
        let f = it.next().unwrap_or("");
        let Some(base) = st.plugins.asset_dir(id) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        let Some(p) = pagella_core::util::safe_join(&base, f) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        (format!("plugins/{id}/assets/{f}"), p)
    } else if let Some(rest) = rel_raw.strip_prefix("themes/") {
        // <slug>/<文件>：先在主题自身目录找，找不到再沿父主题目录链
        // （子主题继承父主题的 CSS / JS / 字体 / 图标等，无需复制）
        let Some((slug, file)) = rest.split_once('/') else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        let Some(p) = st.themes.asset_path(slug, file) else {
            return text_response(StatusCode::NOT_FOUND, "404");
        };
        (format!("themes/{rest}"), p)
    } else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(meta) = tokio::fs::metadata(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    if !meta.is_file() {
        return text_response(StatusCode::NOT_FOUND, "404");
    }
    // 文本类静态资源：按 Accept-Encoding 选 br / gzip / 原样，并带 Vary。
    // 预压缩的 woff2/png 等扩展名不在白名单内，原样直出。
    let ext = rel_raw.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let compressible = matches!(ext.as_str(), "css" | "js" | "mjs" | "json" | "svg" | "txt" | "html" | "htm" | "xml" | "map")
        && meta.len() >= 256;
    let ae = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("");
    let enc = if compressible { pick_encoding(ae) } else { "" };
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = format!("{rel}|{mtime_ns}|{}|{enc}", meta.len());
    let p2 = p.clone();
    let asset = share_cache()
        .try_get_with(key, async move {
            let bytes = tokio::fs::read(&p2).await.map_err(|e| e.to_string())?;
            let mut enc_used: &'static str = "";
            let body: Vec<u8> = if enc == "br" {
                let c = crate::cache::compress_br(&bytes, 5);
                if c.is_empty() {
                    bytes
                } else {
                    enc_used = "br";
                    c
                }
            } else if enc == "gzip" {
                let c = gzip_bytes(&bytes);
                if c.is_empty() {
                    bytes
                } else {
                    enc_used = "gzip";
                    c
                }
            } else {
                bytes
            };
            let etag = crate::cache::etag_of(&body);
            Ok::<Arc<ShareAsset>, String>(Arc::new(ShareAsset { enc: enc_used, body: Bytes::from(body), etag }))
        })
        .await;
    match asset {
        Ok(a) => asset_response(&a, &rel_raw, headers, query.split('&').any(|p| p.starts_with("v=") && p.len() > 2)),
        Err(_) => text_response(StatusCode::NOT_FOUND, "404"),
    }
}

/// 内嵌后台静态资源（不读盘）：按名字 + 内容指纹进缓存，同样做 br/gzip 与 ETag。
pub(crate) async fn serve_admin_asset(name: &str, headers: &HeaderMap, query: &str) -> Response {
    let Some(bytes) = crate::builtin::admin_asset(name) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let ae = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("");
    let enc = pick_encoding(ae);
    let ver = crate::builtin::admin_asset_version(name).unwrap_or(pagella_core::version::APP_VERSION);
    let key = format!("admin/{name}|{ver}|{enc}");
    let asset = share_cache()
        .try_get_with(key, async move {
            let mut enc_used: &'static str = "";
            let body: Vec<u8> = if enc == "br" {
                let c = crate::cache::compress_br(bytes, 5);
                if c.is_empty() {
                    bytes.to_vec()
                } else {
                    enc_used = "br";
                    c
                }
            } else if enc == "gzip" {
                let c = gzip_bytes(bytes);
                if c.is_empty() {
                    bytes.to_vec()
                } else {
                    enc_used = "gzip";
                    c
                }
            } else {
                bytes.to_vec()
            };
            let etag = crate::cache::etag_of(&body);
            Ok::<Arc<ShareAsset>, String>(Arc::new(ShareAsset { enc: enc_used, body: Bytes::from(body), etag }))
        })
        .await;
    let versioned = query.split('&').any(|p| p.strip_prefix("v=") == Some(ver));
    match asset {
        Ok(a) => asset_response(&a, name, headers, versioned),
        Err(_) => text_response(StatusCode::NOT_FOUND, "404"),
    }
}

fn asset_response(asset: &ShareAsset, ext_path: &str, headers: &HeaderMap, versioned: bool) -> Response {
    // 主题/插件/后台资源带内容指纹（?v=<sha8>）时才可安全长缓存；未带指纹的裸 URL 仍走 1 小时回访。
    let cache_ctl = if versioned
        && (ext_path.starts_with("themes/")
            || ext_path.starts_with("plugins/")
            || matches!(ext_path, "admin.css" | "admin.js"))
    {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600, stale-while-revalidate=604800"
    };
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|part| {
            let p = part.trim().trim_start_matches("W/").trim_matches('"');
            p == "*" || p == asset.etag.trim_matches('"')
        }) {
            let mut b = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &asset.etag)
                .header("x-content-type-options", "nosniff");
            b = b.header(header::CACHE_CONTROL, cache_ctl).header(header::VARY, "Accept-Encoding");
            let mut resp = b.body(Body::empty()).unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime_by_ext(ext_path))
        .header(header::CACHE_CONTROL, cache_ctl)
        .header(header::ETAG, &asset.etag)
        .header(header::VARY, "Accept-Encoding")
        .header("x-content-type-options", "nosniff");
    if !asset.enc.is_empty() {
        b = b.header(header::CONTENT_ENCODING, asset.enc);
    }
    let mut resp = b.body(Body::from(asset.body.clone())).unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

/// 解析 Accept-Encoding：仅在允许 q>0 时选 `br` / `gzip` / 不压缩。
fn pick_encoding(accept: &str) -> &'static str {
    let mut br = false;
    let mut gz = false;
    for part in accept.split(',') {
        let mut it = part.trim().split(';');
        let name = it.next().unwrap_or("").trim();
        let mut q = 1.0f32;
        for kv in it {
            let kv = kv.trim();
            if let Some(v) = kv.strip_prefix("q=") {
                q = v.trim().parse::<f32>().unwrap_or(0.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        if name.eq_ignore_ascii_case("br") {
            br = true;
        } else if name.eq_ignore_ascii_case("gzip") {
            gz = true;
        }
    }
    if br { "br" } else if gz { "gzip" } else { "" }
}

/// gzip 编码（动态直出兜底；br 不可用时）。
fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(data.len() / 2 + 32), flate2::Compression::new(6));
    if enc.write_all(data).is_err() {
        return Vec::new();
    }
    enc.finish().unwrap_or_default()
}

/// 进程内媒体资源（/media/*）：按 (相对路径, mtime, 字节数) 缓存小文件整文件 Bytes，
/// 命中后整文件与 Range 都免读盘；超过 MEDIA_CACHE_MAX_FILE 的文件不进缓存，仍走原读盘路径。
struct MediaAsset {
    body: Bytes,
}

const MEDIA_CACHE_MAX_FILE: u64 = 8 * 1024 * 1024;

fn media_cache() -> &'static moka::future::Cache<String, Arc<MediaAsset>> {
    static C: OnceLock<moka::future::Cache<String, Arc<MediaAsset>>> = OnceLock::new();
    C.get_or_init(|| {
        moka::future::Cache::builder()
            .weigher(|_k: &String, v: &Arc<MediaAsset>| -> u32 {
                (v.body.len() + 64).min(u32::MAX as usize) as u32
            })
            .max_capacity(64 * 1024 * 1024)
            .build()
    })
}

/// B1：按需派生图端点 `/media/derived/<rel>?w=&h=&mode=&anchor=&fm=&q=&ml=&s=`。
/// 必须携带宿主签名，未命中缓存时同步生成并写入 `data/derived/`。
/// `ml` 为 WebP 编码模式（1=微损有损，0=无损；非 WebP 恒 0），与 `s` 绑定，缓存键含编码模式。
pub(crate) async fn serve_derived_file(st: &Arc<AppState>, rel: &str, query: &str, headers: &HeaderMap) -> Response {
    let mut w = 0u32;
    let mut h = 0u32;
    let mut mode = "fit".to_string();
    let mut anchor = "center".to_string();
    let mut fm = "webp".to_string();
    let mut q = 80u32;
    let mut ml = 0u8;
    let mut sig = String::new();
    for kv in query.split('&') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        let v = percent_decode(v);
        match k {
            "w" => w = v.trim().parse::<u32>().unwrap_or(0),
            "h" => h = v.trim().parse::<u32>().unwrap_or(0),
            "mode" => mode = if v.trim() == "fill" { "fill".into() } else { "fit".into() },
            "anchor" => anchor = v.trim().to_string(),
            "fm" => fm = v.trim().to_string(),
            "q" => q = v.trim().parse::<u32>().unwrap_or(80),
            "ml" => ml = if v.trim() == "1" { 1 } else { 0 },
            "s" => sig = v.trim().to_string(),
            _ => {}
        }
    }
    if w > crate::media::DERIVED_MAX_DIM || h > crate::media::DERIVED_MAX_DIM {
        return text_response(StatusCode::BAD_REQUEST, "400");
    }
    if !matches!(anchor.as_str(), "center" | "top" | "bottom" | "left" | "right") {
        anchor = "center".to_string();
    }
    if !matches!(fm.as_str(), "webp" | "jpg" | "jpeg" | "png") {
        fm = "webp".to_string();
    }
    // 非 WebP 派生与微损开关无关，ml 固定 0（与 derived_url 的生成口径一致）。
    if fm != "webp" {
        ml = 0;
    }
    q = q.clamp(1, 100);
    let expect = crate::media::derived_sig(&st.cfg.security.secret_key, rel, w, h, &mode, &anchor, &fm, q, ml);
    if sig != expect {
        return text_response(StatusCode::FORBIDDEN, "403");
    }
    let (ext, mime) = crate::media::derived_ext_mime(&fm);
    let cache_path = st.data_dir.join("derived").join(format!("{sig}.{ext}"));
    let st2 = st.clone();
    let rel2 = rel.to_string();
    let mode2 = mode.clone();
    let anchor2 = anchor.clone();
    let fm2 = fm.clone();
    let cp = cache_path.clone();
    let generated = tokio::task::spawn_blocking(move || {
        crate::media::render_derived(&st2, &rel2, w, h, &mode2, &anchor2, &fm2, q, ml, &cp)
    })
    .await;
    let bytes = match generated {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => {
            tracing::warn!("派生图生成失败 {rel}：{e:#}");
            return text_response(StatusCode::NOT_FOUND, "404");
        }
        Err(_) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, "500"),
    };
    let etag = format!("\"{}\"", sig);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|x| x.trim().trim_matches('"') == sig) {
            let mut resp = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, bytes.len().to_string())
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::ETAG, &etag)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    resp
}

/// 推进媒体资源缓存的异步维护（容量淘汰 / 过期回收），由全局维护任务周期调用。
/// 旧实现漏了这一句，媒体缓存的淘汰任务长期不跑，64MB 预算只进不出。
pub async fn maintain_media_cache() {
    media_cache().run_pending_tasks().await;
}

const MEDIA_CACHE_CTL: &str = "public, max-age=2592000, immutable";

pub(crate) async fn serve_media_file(st: &Arc<AppState>, rel: &str, headers: &HeaderMap, query: &str) -> Response {
    let rel = percent_decode(rel.trim_start_matches('/'));
    if let Some(drest) = rel.strip_prefix("derived/") {
        return serve_derived_file(st, drest, query, headers).await;
    }
    let Some(p) = crate::media::media_abs(&st.media_dir, &rel) else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let Ok(meta) = tokio::fs::metadata(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    if !meta.is_file() {
        return text_response(StatusCode::NOT_FOUND, "404");
    }
    let total = meta.len();
    let mtime = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
    let mtime_secs = mtime.map(|d| d.as_secs()).unwrap_or(0);
    let mtime_ns = mtime.map(|d| d.as_nanos()).unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", total, mtime_secs);
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.split(',').any(|x| x.trim().trim_matches('"') == etag.trim_matches('"')) {
            let mut resp = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
            resp.extensions_mut().insert(CacheStatus("bypass"));
            return resp;
        }
    }
    let ctype = mime_by_ext(&rel);
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| parse_range(r, total));

    // 小文件：整文件进进程内缓存（key 带 mtime/长度，改文件即失效），Range 从内存切片。
    if total <= MEDIA_CACHE_MAX_FILE {
        let key = format!("{rel}|{mtime_ns}|{total}");
        let p2 = p.clone();
        let asset = media_cache()
            .try_get_with(key, async move {
                let bytes = tokio::fs::read(&p2).await.map_err(|e| e.to_string())?;
                Ok::<Arc<MediaAsset>, String>(Arc::new(MediaAsset { body: Bytes::from(bytes) }))
            })
            .await;
        if let Ok(a) = asset {
            let mut b = if let Some((start, end)) = range {
                let len = end - start + 1;
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(a.body.slice(start as usize..=end as usize)))
                    .unwrap_or_else(|_| Response::new(Body::empty()))
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(a.body.clone()))
                    .unwrap_or_else(|_| Response::new(Body::empty()))
            };
            b.extensions_mut().insert(CacheStatus("bypass"));
            return add_svg_csp(b, ctype);
        }
    }

    // 大文件：沿用读盘 + 单区间 Range。
    if let Some((start, end)) = range {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        if let Ok(mut f) = tokio::fs::File::open(&p).await {
            let len = end - start + 1;
            let mut buf = vec![0u8; len as usize];
            if f.seek(std::io::SeekFrom::Start(start)).await.is_ok() && f.read_exact(&mut buf).await.is_ok() {
                let mut resp = Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, ctype)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
                    .header(header::ETAG, &etag)
                    .body(Body::from(buf))
                    .unwrap_or_else(|_| Response::new(Body::empty()));
                resp.extensions_mut().insert(CacheStatus("bypass"));
                return add_svg_csp(resp, ctype);
            }
        }
    }
    let Ok(bytes) = tokio::fs::read(&p).await else {
        return text_response(StatusCode::NOT_FOUND, "404");
    };
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, MEDIA_CACHE_CTL)
        .header(header::ETAG, &etag)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    resp.extensions_mut().insert(CacheStatus("bypass"));
    add_svg_csp(resp, ctype)
}

