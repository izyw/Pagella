//! 媒体处理（§16）：魔数判定、上限校验、非 GIF 重编码剥元数据、尺寸档位与 variants JSON。
//!
//! 实现说明：用 `image` crate 替代 libvips；不产出 AVIF（未链接 ravif），
//! 档位统一输出 WebP（`image` 无损编码器）或 JPEG。

use std::fs;
use std::io::Cursor;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use pagella_core::repo;
use pagella_core::util::{fmt_local, now, sha256_hex, tz_parse};

use crate::AppState;

/// 尺寸档位（§16）。
pub const SIZES: &[u32] = &[320, 640, 960, 1280, 1920];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaVariant {
    pub fmt: String,
    pub w: u32,
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct Processed {
    pub path: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub variants: Vec<MediaVariant>,
}

/// 魔数判定允许的图片类型。
pub fn sniff_mime(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        return Some("image/jpeg");
    }
    if data.len() >= 8 && data[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("image/png");
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        let brand = &data[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("image/avif");
        }
    }
    None
}

fn encode(dynimg: &image::DynamicImage, fmt: image::ImageFormat) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut cur = Cursor::new(&mut buf);
    dynimg
        .write_to(&mut cur, fmt)
        .map_err(|e| anyhow!("图片编码失败({fmt:?}): {e}"))?;
    Ok(buf)
}

/// 处理上传图片并写盘（在 `spawn_blocking` 中执行 CPU 密集步骤，这里整体同步实现）。
pub fn process_and_store(st: &AppState, data: &[u8], _author_id: i64, max_upload_mb: i64) -> Result<Processed> {
    let limit = (max_upload_mb.max(1) as usize) * 1024 * 1024;
    if data.is_empty() {
        bail!("上传内容为空");
    }
    if data.len() > limit {
        bail!("文件超过上限 {max_upload_mb}MB");
    }
    let mime = sniff_mime(data).ok_or_else(|| anyhow!("不支持的文件类型（仅允许 JPEG / PNG / WebP / GIF）"))?;
    if mime == "image/avif" {
        bail!("AVIF 暂不支持（当前构建未链接 libvips/ravif）");
    }
    let site = st.site_opts();
    let tz = tz_parse(&site.tz_name()).unwrap_or(chrono_tz::UTC);
    let t = now();
    let yyyy = fmt_local(t, tz, "%Y");
    let mm = fmt_local(t, tz, "%m");
    let sha8 = &sha256_hex(data)[..8];
    let dir_rel = format!("{yyyy}/{mm}");
    let dir_abs = st.media_dir.join(&dir_rel);
    fs::create_dir_all(&dir_abs).with_context(|| format!("创建媒体目录失败: {}", dir_abs.display()))?;

    let (ext, out_bytes, width, height, variants): (String, Vec<u8>, u32, u32, Vec<MediaVariant>) =
        if mime == "image/gif" {
            // GIF：保留原文件（不重编码，避免丢动画帧）
            let img = image::load_from_memory(data).map_err(|e| anyhow!("GIF 解码失败: {e}"))?;
            let (w, h) = (img.width(), img.height());
            ("gif".to_string(), data.to_vec(), w, h, Vec::new())
        } else {
            let img = image::load_from_memory(data).map_err(|e| anyhow!("图片解码失败: {e}"))?;
            let (w, h) = (img.width(), img.height());
            if w == 0 || h == 0 || w > 20000 || h > 20000 {
                bail!("图片尺寸非法：{w}x{h}");
            }
            // 非 GIF 重编码（剥 EXIF 等元数据）
            let (ext, fmt) = match mime {
                "image/jpeg" => ("jpg", image::ImageFormat::Jpeg),
                "image/png" => ("png", image::ImageFormat::Png),
                _ => ("webp", image::ImageFormat::WebP),
            };
            let encoded = match encode(&img, fmt) {
                Ok(b) => b,
                Err(e) => {
                    if mime == "image/webp" {
                        // 无损 WebP 重编码失败时保留原字节
                        data.to_vec()
                    } else {
                        return Err(e);
                    }
                }
            };
            // 尺寸档位：仅生成严格小于原宽的档位
            let mut variants: Vec<MediaVariant> = Vec::new();
            let variant_fmt = if mime == "image/jpeg" {
                image::ImageFormat::Jpeg
            } else {
                image::ImageFormat::WebP
            };
            let variant_ext = if mime == "image/jpeg" { "jpg" } else { "webp" };
            let variant_fmt_name = if mime == "image/jpeg" { "jpeg" } else { "webp" };
            for &tw in SIZES {
                if tw >= w {
                    continue;
                }
                let th = ((h as u64 * tw as u64) / (w as u64)).max(1) as u32;
                let resized = img.resize_exact(tw, th, image::imageops::FilterType::Triangle);
                let Ok(buf) = encode(&resized, variant_fmt) else { continue };
                let rel = format!("{dir_rel}/{sha8}-{tw}.{variant_ext}");
                let abs = st.media_dir.join(&rel);
                if let Err(e) = fs::write(&abs, &buf) {
                    tracing::warn!("写入变体失败 {}: {e}", abs.display());
                    continue;
                }
                variants.push(MediaVariant {
                    fmt: variant_fmt_name.to_string(),
                    w: tw,
                    path: rel,
                    bytes: buf.len() as u64,
                });
            }
            (ext.to_string(), encoded, w, h, variants)
        };

    let rel = format!("{dir_rel}/{sha8}.{ext}");
    let abs = st.media_dir.join(&rel);
    fs::write(&abs, &out_bytes).with_context(|| format!("写入媒体文件失败: {}", abs.display()))?;
    Ok(Processed {
        path: rel,
        mime: mime.to_string(),
        width,
        height,
        bytes: out_bytes.len() as u64,
        variants,
    })
}

/// 完整入库：处理 + media 表 + 审计。
pub async fn store_upload(st: &std::sync::Arc<AppState>, data: Vec<u8>, author_id: i64) -> Result<i64> {
    let st2 = st.clone();
    let max_mb = st.cfg.media.max_upload_mb;
    let processed = tokio::task::spawn_blocking(move || process_and_store(&st2, &data, author_id, max_mb as i64))
    .await
    .map_err(|e| anyhow!("媒体处理任务失败: {e}"))??;
    // 相同内容在同月重复上传：路径按 sha256 前 8 位生成，直接复用已有记录（避免 media.path 唯一约束报错）
    if let Ok(Some(existing)) = repo::media_by_path(&st.db, &processed.path).await {
        return Ok(existing.id);
    }
    let variants_json = serde_json::to_string(&processed.variants).unwrap_or_else(|_| "[]".to_string());
    let id = repo::media_insert(
        &st.db,
        &processed.path,
        &processed.mime,
        processed.width as i64,
        processed.height as i64,
        processed.bytes as i64,
        &variants_json,
        author_id,
    )
    .await?;
    Ok(id)
}

/// 删除媒体文件与所有变体。
pub fn remove_files(st: &AppState, rel_path: &str, variants_json: &str) {
    for rel in variant_paths(rel_path, variants_json) {
        let abs = st.media_dir.join(&rel);
        if abs.starts_with(&st.media_dir) {
            let _ = fs::remove_file(abs);
        }
    }
}

pub fn variant_paths(rel_path: &str, variants_json: &str) -> Vec<String> {
    let mut out = vec![rel_path.to_string()];
    if let Ok(vs) = serde_json::from_str::<Vec<MediaVariant>>(variants_json) {
        for v in vs {
            out.push(v.path);
        }
    }
    out
}

pub fn media_abs(media_dir: &Path, rel: &str) -> Option<std::path::PathBuf> {
    let rel = rel.trim_start_matches('/');
    if rel.split('/').any(|s| s == ".." || s == ".") || rel.contains('\\') {
        return None;
    }
    Some(media_dir.join(rel))
}

/// 解析 variants JSON 为 (url, w) 列表（后台与主题使用）。
pub fn variants_for_url(rel_path: &str, variants_json: &str) -> Vec<MediaVariant> {
    let _ = rel_path;
    serde_json::from_str::<Vec<MediaVariant>>(variants_json).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_common_formats() {
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]), Some("image/jpeg"));
        assert_eq!(sniff_mime(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]), Some("image/png"));
        assert_eq!(sniff_mime(b"GIF89a......"), Some("image/gif"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_mime(b"\0\0\0\x18ftypavif"), Some("image/avif"));
        assert_eq!(sniff_mime(b"hello world!"), None);
    }

    #[test]
    fn media_abs_rejects_traversal() {
        let d = Path::new("/tmp/media");
        assert!(media_abs(d, "../../etc/passwd").is_none());
        assert!(media_abs(d, "2026/12/a.png").is_some());
    }
}
