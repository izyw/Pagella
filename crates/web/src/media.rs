//! 媒体处理（§16）：魔数判定、上限校验、非 GIF 重编码剥元数据、SVG 静态安全检查、尺寸档位与 variants JSON。
//!
//! 实现说明：用 `image` crate 替代 libvips；不产出 AVIF（未链接 ravif），
//! 档位统一输出 WebP（微损压缩：有损编码，`media.webp_quality`，默认 80）或 JPEG。SVG 原样存储（不重编码）、不生成位图档位。

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context, Result};
use libwebp_sys::{
    WebPConfig, WebPConfigLosslessPreset, WebPEncode, WebPMemoryWrite, WebPMemoryWriter,
    WebPMemoryWriterClear, WebPMemoryWriterInit, WebPPicture, WebPPictureFree,
    WebPPictureImportRGB, WebPPictureImportRGBA, WebPValidateConfig,
};
use serde::{Deserialize, Serialize};
use pagella_core::repo;
use pagella_core::util::{atomic_write, fmt_local, hmac_sha256_hex, now, sha256_hex};

use crate::AppState;

/// 尺寸档位（§16）。
pub const SIZES: &[u32] = &[320, 640, 960, 1280, 1920];

/// 图片压缩档位（站点设置 `media_image_mode`；旧键 `media_micro_lossy` 仅作兼容回退）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMode {
    /// 原图：不派生、不上传档位、正文不改写，直接使用上传原图。
    Original,
    /// 无损：WebP 无损（正文只改 PNG；JPEG/WebP 保持原图，避免无损重编码反而变大）。
    Lossless,
    /// 有损 WebP q90。
    Q90,
    /// 有损 WebP q80（旧「微损压缩」）。
    Q80,
}

impl ImageMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "original" | "raw" => Some(Self::Original),
            "lossless" => Some(Self::Lossless),
            "q90" => Some(Self::Q90),
            "q80" => Some(Self::Q80),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Lossless => "lossless",
            Self::Q90 => "q90",
            Self::Q80 => "q80",
        }
    }

    pub fn is_lossy(self) -> bool {
        matches!(self, Self::Q90 | Self::Q80)
    }

    /// 有损档位对应的 WebP 质量；无损/原图为 None。
    pub fn quality(self) -> Option<u32> {
        match self {
            Self::Q90 => Some(90),
            Self::Q80 => Some(80),
            _ => None,
        }
    }
}

/// 兼容旧选项：优先读 `media_image_mode`；缺失/非法时回退到布尔键 `media_micro_lossy`（1→q80，否则 lossless）。
pub fn effective_image_mode(raw: &str, legacy_micro_lossy: bool) -> ImageMode {
    if let Some(m) = ImageMode::parse(raw) {
        return m;
    }
    if legacy_micro_lossy {
        ImageMode::Q80
    } else {
        ImageMode::Lossless
    }
}

/// 当前站点生效的图片压缩档位。
pub fn image_mode(st: &AppState) -> ImageMode {
    let s = st.site_opts();
    effective_image_mode(&s.get_or("media_image_mode", ""), s.bool("media_micro_lossy", false))
}

/// 旧布尔选项的兼容值（有损档位为 1，否则 0）。
pub fn legacy_micro_flag(mode: ImageMode) -> &'static str {
    if mode.is_lossy() { "1" } else { "0" }
}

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
    if svg_root_tag(data).is_some() {
        return Some("image/svg+xml");
    }
    None
}

/// 跳过 BOM、XML 声明、注释与 DOCTYPE 后，若根元素是 `<svg` 则返回其开始标签。
/// 只看头部 16KB：根元素必须出现在文件开头，避免对超大文件做全文解码。
fn svg_root_tag(data: &[u8]) -> Option<String> {
    const HEAD_LIMIT: usize = 16 * 1024;
    let head = &data[..data.len().min(HEAD_LIMIT)];
    let text = String::from_utf8_lossy(head);
    let mut s: &str = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("<?") {
            let end = rest.find("?>")?;
            s = rest[end + 2..].trim_start();
        } else if let Some(rest) = s.strip_prefix("<!--") {
            let end = rest.find("-->")?;
            s = rest[end + 3..].trim_start();
        } else if s.len() >= 9 && s.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
            // DOCTYPE 可能带内部子集（[...]）；根元素在顶层 '>' 之后，这里只需跳过声明行。
            let rest = &s[9..];
            let end = rest.find('>')?;
            s = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    if !s.starts_with("<svg") {
        return None;
    }
    if !matches!(s.as_bytes().get(4), Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 5;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => {
                if c == b'"' || c == b'\'' {
                    quote = Some(c);
                } else if c == b'>' {
                    return Some(s[..=i].to_string());
                }
            }
        }
        i += 1;
    }
    None
}

/// 解析开始标签的属性，返回 (属性名, 原始值)。
fn parse_tag_attrs(tag: &str) -> Vec<(String, String)> {
    let bytes = tag.as_bytes();
    let n = bytes.len();
    let mut attrs = Vec::new();
    let mut i = tag.find(char::is_whitespace).unwrap_or(n).min(n);
    while i < n {
        while i < n && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/' || bytes[i] == b'>') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name = tag[start..i].to_string();
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n || bytes[i] != b'=' {
            if !name.is_empty() {
                attrs.push((name, String::new()));
            } else if i < n {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let vs = i;
            while i < n && bytes[i] != q {
                i += 1;
            }
            let v = tag[vs..i].to_string();
            if i < n {
                i += 1;
            }
            v
        } else {
            let vs = i;
            while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            tag[vs..i].to_string()
        };
        attrs.push((name, val));
    }
    attrs
}

/// 解析 SVG 长度值：支持无单位数字与 `px`，其余单位（百分比/em 等）返回 None。
fn svg_length(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    let num = if s.len() >= 2 && s[s.len() - 2..].eq_ignore_ascii_case("px") {
        &s[..s.len() - 2]
    } else {
        s
    };
    if num.is_empty() || num.chars().any(|c| c.is_ascii_alphabetic() || c == '%') {
        return None;
    }
    let n: f64 = num.trim().parse().ok()?;
    (n.is_finite() && n > 0.0).then_some(n)
}

/// 解析 `viewBox="minx miny w h"` 的宽高。
fn svg_viewbox(raw: &str) -> Option<(f64, f64)> {
    let nums: Vec<f64> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|x| !x.is_empty())
        .map(|x| x.parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if nums.len() != 4 {
        return None;
    }
    let (w, h) = (nums[2], nums[3]);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

fn svg_dim_to_u32(v: f64) -> u32 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    v.round().clamp(1.0, 1_000_000.0) as u32
}

/// 从根元素的 width/height 与 viewBox 推导像素尺寸（缺失一项时按 viewBox 比例补齐）。
fn svg_dimensions(data: &[u8]) -> (u32, u32) {
    let Some(tag) = svg_root_tag(data) else {
        return (0, 0);
    };
    let mut width = None;
    let mut height = None;
    let mut viewbox = None;
    for (k, v) in parse_tag_attrs(&tag) {
        match k.to_ascii_lowercase().as_str() {
            "width" => width = svg_length(&v),
            "height" => height = svg_length(&v),
            "viewbox" => viewbox = svg_viewbox(&v),
            _ => {}
        }
    }
    match (width, height, viewbox) {
        (Some(w), Some(h), _) => (svg_dim_to_u32(w), svg_dim_to_u32(h)),
        (Some(w), None, Some((vw, vh))) => (svg_dim_to_u32(w), svg_dim_to_u32(w * vh / vw)),
        (None, Some(h), Some((vw, vh))) => (svg_dim_to_u32(h * vw / vh), svg_dim_to_u32(h)),
        (None, None, Some((vw, vh))) => (svg_dim_to_u32(vw), svg_dim_to_u32(vh)),
        (Some(w), None, None) => (svg_dim_to_u32(w), 0),
        (None, Some(h), None) => (0, svg_dim_to_u32(h)),
        (None, None, None) => (0, 0),
    }
}

/// 去掉 XML 注释（注释里出现的 `<script` 等不参与主动内容判定）。
fn strip_xml_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("<!--") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        match after.find("-->") {
            Some(end) => rest = &after[end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn has_tag(lower: &str, tag: &str) -> bool {
    let needle = format!("<{tag}");
    let mut rest = lower;
    while let Some(pos) = rest.find(&needle) {
        let after = &rest[pos + needle.len()..];
        if after.is_empty()
            || after.starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

fn decode_xml_numeric_refs(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let bytes = v.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' && i + 2 < bytes.len() && bytes[i + 1] == b'#' {
            let mut j = i + 2;
            let hex = bytes[j] == b'x' || bytes[j] == b'X';
            if hex {
                j += 1;
            }
            let start = j;
            while j < bytes.len()
                && (if hex { bytes[j].is_ascii_hexdigit() } else { bytes[j].is_ascii_digit() })
            {
                j += 1;
            }
            if j > start && j < bytes.len() && bytes[j] == b';' {
                if let Some(ch) = u32::from_str_radix(&v[start..j], if hex { 16 } else { 10 })
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                    i = j + 1;
                    continue;
                }
            }
        }
        let len = v[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&v[i..i + len]);
        i += len;
    }
    out
}

fn attr_value_dangerous(v: &str) -> bool {
    let decoded = decode_xml_numeric_refs(v);
    let norm: String = decoded
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    norm.contains("javascript:") || norm.contains("vbscript:") || norm.starts_with("data:text/html")
}

/// 扫描开始标签属性：事件属性（on*）或可执行 URL 视为危险。
fn has_dangerous_attrs(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if text[i..].starts_with("<![CDATA[") {
            match text[i + 9..].find("]]>") {
                Some(e) => i = i + 9 + e + 3,
                None => break,
            }
            continue;
        }
        if i + 1 < n && (b[i + 1] == b'?' || b[i + 1] == b'!') {
            let end = if b[i + 1] == b'?' { "?>" } else { ">" };
            match text[i + 2..].find(end) {
                Some(e) => i = i + 2 + e + end.len(),
                None => break,
            }
            continue;
        }
        if i + 1 < n && b[i + 1] == b'/' {
            match text[i + 2..].find('>') {
                Some(e) => i = i + 2 + e + 1,
                None => break,
            }
            continue;
        }
        i += 1;
        while i < n && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        loop {
            while i < n && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= n {
                return false;
            }
            if b[i] == b'>' {
                i += 1;
                break;
            }
            if b[i] == b'/' {
                i += 1;
                continue;
            }
            let start = i;
            while i < n
                && !b[i].is_ascii_whitespace()
                && b[i] != b'='
                && b[i] != b'>'
                && b[i] != b'/'
            {
                i += 1;
            }
            if i == start {
                i += 1;
                continue;
            }
            let name = text[start..i].to_ascii_lowercase();
            if name.len() >= 3 && name.starts_with("on") && name.as_bytes()[2].is_ascii_alphabetic() {
                return true;
            }
            while i < n && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && b[i] == b'=' {
                i += 1;
                while i < n && b[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= n {
                    return false;
                }
                let val = if b[i] == b'"' || b[i] == b'\'' {
                    let q = b[i];
                    i += 1;
                    let vs = i;
                    while i < n && b[i] != q {
                        i += 1;
                    }
                    let v = &text[vs..i];
                    if i < n {
                        i += 1;
                    }
                    v
                } else {
                    let vs = i;
                    while i < n && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    &text[vs..i]
                };
                if attr_value_dangerous(val) {
                    return true;
                }
            }
        }
    }
    false
}

/// SVG 上传安全预检：拒绝脚本、事件属性、foreignObject、外部实体与可执行 URL。
/// 真正的执行拦截还有 `/media/*.svg` 的响应头 CSP（`sandbox` + `default-src 'none'`）兜底。
fn check_svg_safe(text: &str) -> Result<()> {
    let lower = text.to_ascii_lowercase();
    let stripped = strip_xml_comments(&lower);
    for tag in ["script", "foreignobject", "handler", "iframe", "embed", "object"] {
        if has_tag(&stripped, tag) {
            bail!("SVG 含不允许的元素 <{tag}>（出于安全考虑，仅支持不含可执行内容的静态 SVG）");
        }
    }
    if stripped.contains("<!entity") {
        bail!("SVG 含 XML 实体声明（<!ENTITY> 不允许）");
    }
    if lower.contains("<?xml-stylesheet") {
        bail!("SVG 含外部样式表指令（<?xml-stylesheet?> 不允许）");
    }
    if has_dangerous_attrs(&stripped) {
        bail!("SVG 含事件属性（onclick/onload 等）或可执行 URL（javascript: 等），仅支持静态 SVG");
    }
    Ok(())
}

/// 媒体相对路径是否为 SVG（供主题 `image()` 跳过位图派生）。
pub fn is_svg_path(rel: &str) -> bool {
    rel.rsplit('.').next().is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// `/media/*.svg` 响应 CSP：禁止脚本与外链资源，允许内联样式；sandbox 兜底禁止脚本执行。
pub const SVG_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; sandbox";

/// 图片预检上限：单边像素与总像素（解码像素前拒绝，避免 decompression bomb）。
pub const MAX_IMAGE_DIM: u32 = 20_000;
pub const MAX_IMAGE_PIXELS: u64 = 50_000_000;
/// 解码二道防线分配上限：50MP × 8B/像素预留。
pub const MAX_DECODE_ALLOC: u64 = MAX_IMAGE_PIXELS * 8;

/// 仅读取头部 dimensions 做限额预检（不解码像素）。
/// GIF 的 dimensions 为逻辑屏幕尺寸（首帧画布），先按此拦截超限声明。
pub fn precheck_image(data: &[u8]) -> Result<(u32, u32)> {
    let reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| anyhow!("图片格式识别失败: {e}"))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| anyhow!("图片尺寸预检失败: {e}"))?;
    if w == 0 || h == 0 {
        bail!("图片尺寸非法：{w}x{h}");
    }
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        bail!("图片单边尺寸超过上限 {MAX_IMAGE_DIM}：{w}x{h}");
    }
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_IMAGE_PIXELS {
        bail!("图片总像素超过上限 {MAX_IMAGE_PIXELS}：{w}x{h}（{pixels} 像素）");
    }
    Ok((w, h))
}

fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

fn encode(dynimg: &image::DynamicImage, fmt: image::ImageFormat) -> Result<Vec<u8>> {
    if matches!(fmt, image::ImageFormat::WebP) {
        return encode_webp_lossless(dynimg);
    }
    let mut buf = Vec::new();
    let mut cur = Cursor::new(&mut buf);
    dynimg
        .write_to(&mut cur, fmt)
        .map_err(|e| anyhow!("图片编码失败({fmt:?}): {e}"))?;
    Ok(buf)
}

/// 用 libwebp 的完整编码管线编码单帧 WebP（与 Hugo 的 `imaging.webp` 一样走 libwebp，
/// 而不是纯 Rust `image-webp` 的精简有损编码器——后者宏块固定 DC 预测、无模式搜索、
/// 无 in-loop 滤波，同质量体积大 ~2 倍）。
fn webp_encode(img: &image::DynamicImage, cfg: &WebPConfig) -> Result<Vec<u8>> {
    let width = img.width();
    let height = img.height();
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        bail!("图片尺寸非法：{width}x{height}");
    }
    if unsafe { WebPValidateConfig(cfg) } == 0 {
        bail!("WebP 编码参数非法");
    }
    let alpha = img.color().has_alpha();
    let data: Vec<u8> = if alpha {
        img.to_rgba8().into_raw()
    } else {
        img.to_rgb8().into_raw()
    };
    let stride = (width as i32) * if alpha { 4 } else { 3 };
    let mut pic = WebPPicture::new().map_err(|_| anyhow!("WebPPicture 初始化失败"))?;
    pic.width = width as i32;
    pic.height = height as i32;
    pic.use_argb = 1;
    let imported = unsafe {
        if alpha {
            WebPPictureImportRGBA(&mut pic, data.as_ptr(), stride)
        } else {
            WebPPictureImportRGB(&mut pic, data.as_ptr(), stride)
        }
    };
    if imported == 0 {
        let err = pic.error_code;
        unsafe { WebPPictureFree(&mut pic) };
        bail!("WebP 导入像素失败: {err:?}");
    }
    let mut writer = WebPMemoryWriter { mem: std::ptr::null_mut(), size: 0, max_size: 0, pad: [0] };
    unsafe { WebPMemoryWriterInit(&mut writer) };
    pic.writer = Some(WebPMemoryWrite);
    pic.custom_ptr = std::ptr::addr_of_mut!(writer).cast();
    let ok = unsafe { WebPEncode(cfg, &mut pic) };
    let err = pic.error_code;
    let res: Result<Vec<u8>> = if ok != 0 && !writer.mem.is_null() && writer.size > 0 {
        Ok(unsafe { std::slice::from_raw_parts(writer.mem, writer.size) }.to_vec())
    } else {
        Err(anyhow!("WebP 编码失败: {err:?}"))
    };
    unsafe {
        WebPPictureFree(&mut pic);
        WebPMemoryWriterClear(&mut writer);
    }
    res
}

/// 有损 WebP（q 1..=100）：libwebp `quality=q`、`method=6`（最高压缩率）、`use_sharp_yuv=1`
/// （对应 cwebp `-q q -m 6 -sharp_yuv`；与 CSS 之外的模板 q=80/90 同档语义）。
pub fn encode_webp_lossy(img: &image::DynamicImage, q: u32) -> Result<Vec<u8>> {
    let mut cfg = WebPConfig::new().map_err(|_| anyhow!("WebPConfig 初始化失败"))?;
    cfg.quality = q.clamp(1, 100) as f32;
    cfg.method = 6;
    cfg.use_sharp_yuv = 1;
    webp_encode(img, &cfg)
}

/// 无损 WebP（VP8L）：libwebp 无损预设 9 档（对应 cwebp `-lossless -z 9`，比 image-webp 的
/// 无损编码更紧凑；像素逐位一致）。
pub fn encode_webp_lossless(img: &image::DynamicImage) -> Result<Vec<u8>> {
    let mut cfg = WebPConfig::new().map_err(|_| anyhow!("WebPConfig 初始化失败"))?;
    if unsafe { WebPConfigLosslessPreset(&mut cfg, 9) } == 0 {
        bail!("WebP 无损预设初始化失败");
    }
    webp_encode(img, &cfg)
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
    let mime = sniff_mime(data).ok_or_else(|| anyhow!("不支持的文件类型（仅允许 JPEG / PNG / WebP / GIF / SVG）"))?;
    if mime == "image/avif" {
        bail!("AVIF 暂不支持（当前构建未链接 libvips/ravif）");
    }
    let site = st.site_opts();
    let tz = site.tz();
    let t = now();
    let yyyy = fmt_local(t, tz, "%Y");
    let mm = fmt_local(t, tz, "%m");
    // sha 前 16 位 hex：降低同月碰撞概率。旧 8 位文件名留在盘上，新路径生成新文件后由 store_upload
    // 按 media.path 查表复用；media.path 为 TEXT UNIQUE 无长度约束，两种长度可共存。
    let sha16 = &sha256_hex(data)[..16];
    let dir_rel = format!("{yyyy}/{mm}");
    let dir_abs = st.media_dir.join(&dir_rel);
    fs::create_dir_all(&dir_abs).with_context(|| format!("创建媒体目录失败: {}", dir_abs.display()))?;

    let (ext, out_bytes, width, height, variants): (String, Vec<u8>, u32, u32, Vec<MediaVariant>) =
        if mime == "image/svg+xml" {
            // SVG：静态安全检查通过后保留原字节（矢量图不重编码、不生成位图档位）。
            let text = String::from_utf8_lossy(data);
            check_svg_safe(&text)?;
            let (w, h) = svg_dimensions(data);
            ("svg".to_string(), data.to_vec(), w, h, Vec::new())
        } else if mime == "image/gif" {
            // GIF：预检通过后保留原字节（不重编码，避免丢动画帧）；预检尺寸为逻辑屏幕（首帧画布）。
            let (w, h) = precheck_image(data)?;
            ("gif".to_string(), data.to_vec(), w, h, Vec::new())
        } else {
            // 先读头部 dimensions 拦截超限声明，再全解码（二道防线见 decode_oriented）。
            let (pw, ph) = precheck_image(data)?;
            let img = decode_oriented(data)?;
            let (w, h) = (img.width(), img.height());
            if w != pw || h != ph {
                // 解码尺寸与预检不一致（如 EXIF 方向交换宽高）时仍按同一上限兜底校验。
                if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM
                    || u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS
                {
                    bail!("图片尺寸非法：{w}x{h}");
                }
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
            // 尺寸档位：仅生成严格小于原宽的档位（按当前图片压缩档位编码；原图档不生成）。
            // 档位统一策略：原图跳过；无损→WebP 无损；Q90/Q80→有损 WebP q90/q80。
            let mut variants: Vec<MediaVariant> = Vec::new();
            let imode = image_mode(st);
            let variant_fmt = if mime == "image/jpeg" {
                image::ImageFormat::Jpeg
            } else {
                image::ImageFormat::WebP
            };
            let variant_ext = if mime == "image/jpeg" { "jpg" } else { "webp" };
            let variant_fmt_name = if mime == "image/jpeg" { "jpeg" } else { "webp" };
            // 原图档位：不生成任何压缩档位；无损/有损档位按当前模式编码。
            if imode != ImageMode::Original {
                for &tw in SIZES {
                    if tw >= w {
                        continue;
                    }
                    let th = ((h as u64 * tw as u64) / (w as u64)).max(1) as u32;
                    let resized = img.resize_exact(tw, th, image::imageops::FilterType::Triangle);
                    let buf = if variant_fmt == image::ImageFormat::WebP && imode.is_lossy() {
                        match encode_webp_lossy(&resized, imode.quality().unwrap_or(80)) {
                            Ok(b) => b,
                            Err(_) => continue,
                        }
                    } else {
                        match encode(&resized, variant_fmt) {
                            Ok(b) => b,
                            Err(_) => continue,
                        }
                    };
                    let rel = format!("{dir_rel}/{sha16}-{tw}.{variant_ext}");
                    let abs = st.media_dir.join(&rel);
                    // 变体原子写（审计 #4）：半截变体文件不会被误引；失败仍跳过该档位（与其余档位独立）。
                    if let Err(e) = atomic_write(&abs, &buf) {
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
            }
            (ext.to_string(), encoded, w, h, variants)
        };

    let rel = format!("{dir_rel}/{sha16}.{ext}");
    let abs = st.media_dir.join(&rel);
    // 原图原子写（审计 #4）：写一半不留半截文件；失败中止入库。
    atomic_write(&abs, &out_bytes).with_context(|| format!("写入媒体文件失败: {}", abs.display()))?;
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
    // 相同内容同月重传按 media.path 查表复用（避免 path 唯一约束报错）；8 位旧路径与 16 位新路径可共存。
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


/// 按需派生图缓存目录（位于 data 目录下）。
pub fn derived_dir(st: &AppState) -> std::path::PathBuf {
    st.data_dir.join("derived")
}

/// 派生缓存 GC 统计（`pagella derived gc`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DerivedGcStats {
    /// 扫描的 `derived/` 文件总数
    pub scanned: usize,
    /// 被当前静态页引用的文件数（保留）
    pub referenced: usize,
    /// 未被引用但在 `--keep-days N` 窗口内的文件数（保留）
    pub kept_recent: usize,
    /// 已删除（或 dry-run 下可删除）的文件数
    pub removed: usize,
    /// 已删除（或可删除）的字节数
    pub bytes_removed: u64,
}

fn collect_ref_sigs_bytes(bytes: &[u8], out: &mut HashSet<String>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_hexdigit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            if i - start == 16 {
                out.insert(String::from_utf8_lossy(&bytes[start..i]).to_ascii_lowercase());
            }
        } else {
            i += 1;
        }
    }
}

fn collect_static_refs(dir: &Path, refs: &mut HashSet<String>, files: &mut usize) -> Result<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let ft = ent.file_type()?;
        if ft.is_dir() {
            collect_static_refs(&ent.path(), refs, files)?;
        } else if ft.is_file() {
            *files += 1;
            let bytes = fs::read(ent.path())?;
            collect_ref_sigs_bytes(&bytes, refs);
        }
    }
    Ok(())
}

/// 清理派生图缓存中不再被任何静态页引用的孤儿文件（Hugo `--gc` 思路）：
/// - 先扫描 `static_dir` 的所有文件，收集 16 位签名（派生 URL 的 `s=`）；
/// - `derived_dir` 中文件名为 `<sig>.<ext>`，签名被引用则保留；
/// - 未被引用但 mtime 在 `keep_days` 天内（`--keep-days N`）也保留；
/// - 其余删除（`dry_run=true` 只统计不动盘）；`static_dir` 不存在或为空时拒绝执行，避免误清空。
///
/// 派生图只是缓存：删错的 URL 下次访问会按媒体原图重新生成，不会影响原图与数据库。
pub fn gc_derived(
    static_dir: &Path,
    derived_dir: &Path,
    dry_run: bool,
    keep_days: u64,
) -> Result<DerivedGcStats> {
    if !derived_dir.is_dir() {
        return Ok(DerivedGcStats::default());
    }
    if !static_dir.is_dir() {
        bail!("静态页目录不存在：{}（请先执行 pagella cache rebuild）", static_dir.display());
    }
    let mut refs: HashSet<String> = HashSet::new();
    let mut static_files = 0usize;
    collect_static_refs(static_dir, &mut refs, &mut static_files)?;
    if static_files == 0 {
        bail!("静态页目录为空：{}（拒绝清理派生缓存，请先重建静态页）", static_dir.display());
    }
    let mut stats = DerivedGcStats::default();
    let keep_secs = keep_days.saturating_mul(86_400);
    let now = SystemTime::now();
    for ent in fs::read_dir(derived_dir)? {
        let ent = ent?;
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        stats.scanned += 1;
        let fname = ent.file_name();
        let fname_s = fname.to_string_lossy();
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !stem.is_empty() && refs.contains(&stem) {
            stats.referenced += 1;
            continue;
        }
        let is_tmp = fname_s.contains(".tmp-");
        if !is_tmp && keep_secs > 0 {
            if let Ok(md) = ent.metadata() {
                if let Ok(mt) = md.modified() {
                    let age_ok = now.duration_since(mt).map(|d| d.as_secs() < keep_secs).unwrap_or(true);
                    if age_ok {
                        stats.kept_recent += 1;
                        continue;
                    }
                }
            }
        }
        let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
        if !dry_run {
            if let Err(e) = fs::remove_file(&p) {
                tracing::warn!("清理派生缓存失败 {}: {e}", p.display());
                continue;
            }
        }
        stats.removed += 1;
        stats.bytes_removed += size;
    }
    Ok(stats)
}

/// 派生参数签名（防止任意尺寸刷盘）：`HMAC-SHA256(secret, "derived-v2|path|w|h|mode|anchor|fm|q|ml=<0|1>")` 前 16 位。
/// `v2` 是编码器代际（WebP 改用 libwebp 后同参数产物体积约减半）；
/// `ml` 是 WebP 编码模式（1=有损，0=无损；非 WebP 恒 0）。
/// 改签名原料/编码器代际后旧派生 URL 一律 403，派生图按新签名重新生成（旧缓存文件成为孤儿，可 `derived gc` 清）。
/// （审计 #6：旧裸 `sha256(secret|...)` 有长度扩展面；改 HMAC 后签名不可延拓伪造。）
/// 注意：改签名原料后旧签名 URL 全部失效，派生图按新签名重新生成（旧缓存文件成为孤儿可清）。
#[allow(clippy::too_many_arguments)]
pub fn derived_sig(secret: &str, rel: &str, w: u32, h: u32, mode: &str, anchor: &str, fm: &str, q: u32, ml: u8) -> String {
    let raw = format!(
        "derived-v2|{rel}|{w}|{h}|{mode}|{anchor}|{fm}|{q}|ml={}",
        u8::from(ml != 0)
    );
    hmac_sha256_hex(secret.as_bytes(), raw.as_bytes())[..16].to_string()
}

/// 生成签名派生 URL（B1）。编码档位按站点设置 `media_image_mode`：
/// - `original`：直接返回原图 URL（不走派生）；
/// - `lossless`：`ml=0`（无损 WebP）；
/// - `q90` / `q80`：`ml=1`，`q` 分别固定为 90 / 80（覆盖模板传入的默认 q=80）。
#[allow(clippy::too_many_arguments)]
pub fn derived_url(st: &AppState, src: &str, w: u32, h: u32, mode: &str, anchor: &str, fm: &str, q: u32) -> String {
    let trimmed = src.trim_start_matches('/');
    let rel = trimmed.strip_prefix("media/").unwrap_or(trimmed);
    let imode = image_mode(st);
    if imode == ImageMode::Original {
        return format!("/media/{rel}");
    }
    let (ml, q_eff) = if fm == "webp" {
        match imode {
            ImageMode::Lossless => (0u8, q),
            ImageMode::Q90 => (1u8, 90u32),
            ImageMode::Q80 => (1u8, 80u32),
            ImageMode::Original => unreachable!(),
        }
    } else {
        (0u8, q)
    };
    let sig = derived_sig(&st.cfg.security.secret_key, rel, w, h, mode, anchor, fm, q_eff, ml);
    format!("/media/derived/{rel}?w={w}&h={h}&mode={mode}&anchor={anchor}&fm={fm}&q={q_eff}&ml={ml}&s={sig}")
}

/// 派生输出扩展名与 MIME。
pub fn derived_ext_mime(fm: &str) -> (&'static str, &'static str) {
    match fm {
        "jpg" | "jpeg" => ("jpg", "image/jpeg"),
        "png" => ("png", "image/png"),
        _ => ("webp", "image/webp"),
    }
}

/// 按 EXIF Orientation 旋转/翻转后的解码（B1）。
/// 二道防线：`ImageReader::limits` 注入单边 20000 与 50MP×8B 分配上限；
/// 预检已在调用方完成，此处仍独立拦截，防止其它调用点绕过。
pub fn decode_oriented(data: &[u8]) -> Result<image::DynamicImage> {
    use image::ImageDecoder;
    let mut reader = match image::ImageReader::new(Cursor::new(data)).with_guessed_format() {
        Ok(r) => r,
        Err(e) => {
            bail!("图片解码失败: {e}");
        }
    };
    reader.limits(decode_limits());
    if let Ok(mut dec) = reader.into_decoder() {
        let (dw, dh) = dec.dimensions();
        if dw > MAX_IMAGE_DIM || dh > MAX_IMAGE_DIM
            || u64::from(dw) * u64::from(dh) > MAX_IMAGE_PIXELS
        {
            bail!("图片尺寸超过预检上限：{dw}x{dh}");
        }
        let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        if let Ok(mut img) = image::DynamicImage::from_decoder(dec) {
            img.apply_orientation(orientation);
            return Ok(img);
        }
    }
    // 兜底路径同样先过预检上限，避免 load_from_memory 全量解码超限图。
    let _ = precheck_image(data)?;
    load_from_memory_limited(data)
}

fn load_from_memory_limited(data: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| anyhow!("图片解码失败: {e}"))?;
    reader.limits(decode_limits());
    reader
        .decode()
        .map_err(|e| anyhow!("图片解码失败: {e}"))
}

/// 最大派生边长。
pub const DERIVED_MAX_DIM: u32 = 4096;

/// fill 中间图像素硬顶：超过此值改走等比 fit 分支，避免数百 MB 中间图。
pub const DERIVED_FILL_MAX_PIXELS: u64 = 16_000_000;

/// 生成/读取派生图：源在 media_dir，缓存落在 data/derived/<sig>.<ext>。
/// `ml` 来自已验签 URL（1=微损有损 WebP，0=无损 VP8L；仅对 WebP 生效），不再读站点开关。
#[allow(clippy::too_many_arguments)]
pub fn render_derived(
    st: &AppState,
    rel: &str,
    w: u32,
    h: u32,
    mode: &str,
    anchor: &str,
    fm: &str,
    q: u32,
    ml: u8,
    cache_path: &Path,
) -> Result<Vec<u8>> {
    if cache_path.is_file() {
        if let Ok(b) = fs::read(cache_path) {
            if !b.is_empty() {
                return Ok(b);
            }
        }
    }
    let src_path = media_abs(&st.media_dir, rel).ok_or_else(|| anyhow!("非法媒体路径"))?;
    let data = fs::read(&src_path).map_err(|e| anyhow!("读取原图失败: {e}"))?;
    let img = decode_oriented(&data)?;
    let (ow, oh) = (img.width().max(1), img.height().max(1));
    let tw = w.min(DERIVED_MAX_DIM);
    let th = h.min(DERIVED_MAX_DIM);
    let filter = image::imageops::FilterType::CatmullRom;
    let out_img = if mode == "fill" {
        let fw = if tw == 0 { ow } else { tw }.max(1);
        let fh = if th == 0 { oh } else { th }.max(1);
        // 等比放大到覆盖目标尺寸后按锚点裁切（image 自带 resize_to_fill 只能居中，这里补齐全锚点）
        let scale = (fw as f64 / ow as f64).max(fh as f64 / oh as f64);
        let rw = ((ow as f64 * scale).ceil() as u32).max(fw);
        let rh = ((oh as f64 * scale).ceil() as u32).max(fh);
        // 硬顶：中间图超过 16MP 时改走等比 fit（目标框内），不再做可能数百 MB 的 resize_exact。
        if u64::from(rw) * u64::from(rh) > DERIVED_FILL_MAX_PIXELS {
            img.resize(fw.max(1), fh.max(1), filter)
        } else {
            let resized = img.resize_exact(rw, rh, filter);
            let (sx, sy) = (rw - fw, rh - fh);
            let (cx, cy) = match anchor {
                "top" => (sx / 2, 0),
                "bottom" => (sx / 2, sy),
                "left" => (0, sy / 2),
                "right" => (sx, sy / 2),
                _ => (sx / 2, sy / 2),
            };
            resized.crop_imm(cx, cy, fw, fh)
        }
    } else {
        let (fw, fh) = match (tw, th) {
            (0, 0) => (ow, oh),
            (0, h2) => (ow, ((ow as f64 * h2 as f64 / oh as f64).round() as u32).max(1)),
            (w2, 0) => (((oh as f64 * w2 as f64 / ow as f64).round() as u32).max(1), oh),
            (w2, h2) => (w2.max(1), h2.max(1)),
        };
        img.resize(fw, fh, filter)
    };
    let fmt = match fm {
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        "png" => image::ImageFormat::Png,
        _ => image::ImageFormat::WebP,
    };
    let buf: Vec<u8> = if matches!(fmt, image::ImageFormat::Jpeg) {
        // JPEG 按 q（1..=100）编码
        let mut buf = Vec::new();
        let mut cur = Cursor::new(&mut buf);
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cur, q.clamp(1, 100) as u8);
        enc.encode_image(&out_img).map_err(|e| anyhow!("派生图编码失败: {e}"))?;
        buf
    } else if matches!(fmt, image::ImageFormat::WebP) {
        // 微损压缩（编码模式由签名 URL 的 `ml` 决定，见 derived_sig / derived_url）：
        //   ml=1 → 有损 WebP（`q` 生效）；ml=0 → 无损 VP8L（旧行为）。
        // 不再在此处读开关：编码模式与缓存键同源，开关切换不会拿错缓存文件。
        if ml != 0 {
            encode_webp_lossy(&out_img, q)?
        } else {
            encode_webp_lossless(&out_img)?
        }
    } else {
        let mut buf = Vec::new();
        let mut cur = Cursor::new(&mut buf);
        out_img
            .write_to(&mut cur, fmt)
            .map_err(|e| anyhow!("派生图编码失败: {e}"))?;
        buf
    };
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // 派生图缓存原子写（审计 #4）：直接写正式缓存路径——atomic_write 自带唯一 tmp + fsync + rename。
    // T2.3 修复：0.9.22 曾把结果写到一个随机 `.tmp-<now>-<hex>` 名（with_extension 后 atomic_write），
    // 没有 rename 到 `cache_path`，正式缓存永不落盘、每次回源重新编码还堆 tmp 垃圾。
    let _ = atomic_write(cache_path, &buf);
    Ok(buf)
}

/// HTML 标签属性值范围（`name="v"` / `name='v'` / `name=v`）：返回 tag 内 value 的字节区间。
fn attr_span(tag: &str, name: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = tag[i..].find(name) {
        let at = i + rel;
        let after = at + name.len();
        let before_ok = at == 0 || bytes[at - 1].is_ascii_whitespace();
        if before_ok && bytes.get(after) == Some(&b'=') {
            let vstart = after + 1;
            match bytes.get(vstart).copied() {
                Some(q @ (b'"' | b'\'')) => {
                    let inner = vstart + 1;
                    let endrel = tag[inner..].find(q as char)?;
                    return Some((inner, inner + endrel));
                }
                Some(_) => {
                    let end = tag[vstart..]
                        .find(|c: char| c.is_whitespace() || c == '>')
                        .unwrap_or(tag.len() - vstart);
                    return Some((vstart, vstart + end));
                }
                None => return None,
            }
        }
        i = at + name.len();
    }
    None
}

fn attr_val<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    attr_span(tag, name).map(|(s, e)| &tag[s..e])
}

/// 历史正文（0.9.28 及更早保存的 c.html）里首图曾同时带 `loading="lazy"` 与
/// `fetchpriority="high"`，两者语义冲突；渲染输出时剥掉 lazy 图上的 high（仅处理 `<img>`，
/// 不动主题 `<link rel=preload>` 的 fetchpriority）。
fn strip_lazy_fetchpriority(html: &str) -> String {
    if !html.contains("fetchpriority") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while let Some(rel) = html[i..].find("<img") {
        let start = i + rel;
        let Some(gt) = html[start..].find('>') else {
            out.push_str(&html[i..]);
            return out;
        };
        let end = start + gt + 1;
        let tag = &html[start..end];
        out.push_str(&html[i..start]);
        if tag.contains("loading=\"lazy\"") || tag.contains("loading='lazy'") {
            out.push_str(
                &tag.replace(" fetchpriority=\"high\"", "")
                    .replace(" fetchpriority='high'", ""),
            );
        } else {
            out.push_str(tag);
        }
        i = end;
    }
    out.push_str(&html[i..]);
    out
}

/// 图片压缩（正文图）：把正文 HTML 里站内 `/media/<rel>` 的 `<img src>` 按当前档位改写为签名派生 URL
/// （`fm=webp`、`w/h` 取原图尺寸 `fit`，不改尺寸，只换编码）。
/// `responsive=true`（文章/页面正文）时额外生成 480/768/1024/1280/1600/2048w 响应式 `srcset` +
/// 正文列宽 `sizes`（只取 ≤ 原宽的档位，最后补原宽封顶 4096 档）；Feed 传 false 保持单图 URL。
/// 档位：`original` 不改写；`lossless` 仅改写 PNG（JPEG/WebP 保留原图，避免无损重编码更大）；`q90`/`q80` 改写全部非 SVG/GIF 图。
/// 跳过：已在 `/media/derived/` 下的、SVG / GIF（不重编码）、外链、拿不到宽高的图。
pub async fn rewrite_content_imgs(st: &AppState, html: &str, q: u32, responsive: bool) -> String {
    let cleaned = if html.contains("fetchpriority") {
        Some(strip_lazy_fetchpriority(html))
    } else {
        None
    };
    let html = cleaned.as_deref().unwrap_or(html);
    let imode = image_mode(st);
    if imode == ImageMode::Original {
        return html.to_string();
    }
    if !html.contains("<img") || !html.contains("/media/") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 64);
    let mut i = 0usize;
    while i < html.len() {
        if html[i..].starts_with("<img") {
            if let Some(gt) = html[i..].find('>') {
                let tag = &html[i..i + gt + 1];
                match rewrite_one_img(st, tag, q, imode, responsive).await {
                    Some(new_tag) => out.push_str(&new_tag),
                    None => out.push_str(tag),
                }
                i += gt + 1;
                continue;
            }
        }
        let Some(ch) = html[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 正文图片响应式候选宽度（宽于原宽的不生成；最后补原宽 ≤ 4096 的一档）。
const CONTENT_SRCSET_WIDTHS: &[u32] = &[480, 768, 1024, 1280, 1600, 2048];

/// 正文图片 `sizes`（与 Paper 2 文章正文列宽断点一致；默认主题单栏 720–760px 也适用）。
pub const CONTENT_IMG_SIZES: &str = "(max-width: 533px) calc(100vw - 32px), (max-width: 765px) 94vw, (max-width: 1047px) calc(100vw - 48px), (max-width: 1119px) calc(100vw - 384px), 736px";

fn content_srcset_dims(w: u32, h: u32) -> Vec<(u32, u32)> {
    let max_w = w.clamp(1, DERIVED_MAX_DIM);
    let scale_h = |cw: u32| -> u32 {
        let ch = ((u64::from(h) * u64::from(cw) + u64::from(w.max(1)) / 2) / u64::from(w.max(1))).max(1);
        (ch.min(u64::from(DERIVED_MAX_DIM)) as u32).max(1)
    };
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &cw in CONTENT_SRCSET_WIDTHS {
        if cw >= max_w {
            break;
        }
        out.push((cw, scale_h(cw)));
    }
    if out.last().map(|(cw, _)| *cw) != Some(max_w) {
        out.push((max_w, scale_h(max_w)));
    }
    out
}

async fn rewrite_one_img(st: &AppState, tag: &str, q: u32, imode: ImageMode, responsive: bool) -> Option<String> {
    let (vs, ve) = attr_span(tag, "src")?;
    let src_owned = tag[vs..ve].replace("&amp;", "&");
    let pos = src_owned.find("/media/")?;
    let rest = &src_owned[pos + "/media/".len()..];
    if rest.starts_with("derived/") {
        return None;
    }
    let rel = rest.split(['?', '#']).next().unwrap_or(rest);
    let rel_lower = rel.to_ascii_lowercase();
    if rel.is_empty() || rel_lower.ends_with(".svg") || rel_lower.ends_with(".gif") {
        return None;
    }
    // 无损档只压缩 PNG：JPEG/WebP 重编码为无损 WebP 通常反而变大。
    if imode == ImageMode::Lossless && !rel_lower.ends_with(".png") {
        return None;
    }
    // 宽高优先用 <img> 的 width/height（保存时已按媒体库尺寸补），缺失再回查 media 表。
    let mut w = attr_val(tag, "width").and_then(|v| v.parse::<u32>().ok());
    let mut h = attr_val(tag, "height").and_then(|v| v.parse::<u32>().ok());
    if w.is_none() || h.is_none() {
        if let Ok(Some(m)) = repo::media_by_path(&st.db, &format!("/media/{rel}")).await {
            if w.is_none() && m.width > 0 {
                w = Some(m.width as u32);
            }
            if h.is_none() && m.height > 0 {
                h = Some(m.height as u32);
            }
        }
    }
    let (w, h) = (w?, h?);
    if w == 0 || h == 0 {
        return None;
    }
    let dims = content_srcset_dims(w, h);
    let &(max_w, max_h) = dims.last()?;
    let url = derived_url(st, rel, max_w, max_h, "fit", "center", "webp", q);
    let escaped = url.replace('&', "&amp;");
    let mut out = String::with_capacity(tag.len() + escaped.len() + 256);
    out.push_str(&tag[..vs]);
    out.push_str(&escaped);
    out.push_str(&tag[ve..]);
    if responsive && dims.len() > 1 && attr_span(tag, "srcset").is_none() && attr_span(tag, "sizes").is_none() {
        let mut srcset = String::new();
        for (idx, &(cw, ch)) in dims.iter().enumerate() {
            if idx > 0 {
                srcset.push_str(", ");
            }
            let u = derived_url(st, rel, cw, ch, "fit", "center", "webp", q);
            srcset.push_str(&u.replace('&', "&amp;"));
            srcset.push_str(&format!(" {cw}w"));
        }
        if let Some(pos) = out.rfind('>') {
            let before = &out[..pos];
            let trimmed = before.trim_end();
            let insert_at = if trimmed.ends_with('/') { trimmed.len() - 1 } else { pos };
            out.insert_str(
                insert_at,
                &format!(" srcset=\"{srcset}\" sizes=\"{CONTENT_IMG_SIZES}\""),
            );
        }
    }
    Some(out)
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
    fn image_mode_parse_and_effective() {
        assert_eq!(ImageMode::parse("original"), Some(ImageMode::Original));
        assert_eq!(ImageMode::parse("lossless"), Some(ImageMode::Lossless));
        assert_eq!(ImageMode::parse("Q90"), Some(ImageMode::Q90));
        assert_eq!(ImageMode::parse("q80"), Some(ImageMode::Q80));
        assert_eq!(ImageMode::parse("bogus"), None);
        assert_eq!(ImageMode::Q90.quality(), Some(90));
        assert_eq!(ImageMode::Q80.quality(), Some(80));
        assert_eq!(ImageMode::Lossless.quality(), None);
        assert!(ImageMode::Q90.is_lossy() && !ImageMode::Original.is_lossy());
        // 新选项缺失/非法时回退旧布尔键：旧开=Q80，旧关=Lossless
        assert_eq!(effective_image_mode("", true), ImageMode::Q80);
        assert_eq!(effective_image_mode("", false), ImageMode::Lossless);
        assert_eq!(effective_image_mode("q90", true), ImageMode::Q90);
        assert_eq!(effective_image_mode("garbage", true), ImageMode::Q80);
        assert_eq!(legacy_micro_flag(ImageMode::Q90), "1");
        assert_eq!(legacy_micro_flag(ImageMode::Original), "0");
    }

    #[test]
    fn media_abs_rejects_traversal() {
        let d = Path::new("/tmp/media");
        assert!(media_abs(d, "../../etc/passwd").is_none());
        assert!(media_abs(d, "2026/12/a.png").is_some());
    }

    #[test]
    fn derived_sig_deterministic_and_param_sensitive() {
        let a = derived_sig("sec", "2026/a.png", 640, 480, "fill", "top", "webp", 80, 0);
        let b = derived_sig("sec", "2026/a.png", 640, 480, "fill", "top", "webp", 80, 0);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        let c = derived_sig("sec", "2026/a.png", 640, 480, "fill", "bottom", "webp", 80, 0);
        assert_ne!(a, c);
        // 编码模式进签名：同一组参数 ml=0（无损）与 ml=1（微损）签名必须不同。
        let lossy = derived_sig("sec", "2026/a.png", 640, 480, "fill", "top", "webp", 80, 1);
        assert_ne!(a, lossy, "微损开/关的派生签名应不同");
        assert_eq!(lossy, derived_sig("sec", "2026/a.png", 640, 480, "fill", "top", "webp", 80, 1));
        // 审计 #6：新签名是 HMAC(secret, 参数串)，与旧裸 sha256(secret|...) 不同；
        // 且换密钥签名必变（密钥真正在起作用）。
        let old_style = sha256_hex(b"sec|2026/a.png|640|480|fill|top|webp|80")[..16].to_string();
        assert_ne!(a, old_style, "应已切换为 HMAC 口径");
        // 旧代际（derived| 无 v2）的 HMAC 签名与新签名不同（编码器换 libwebp 后强制换缓存键）。
        let v1_raw = "derived|2026/a.png|640|480|fill|top|webp|80|ml=0";
        let v1_sig = hmac_sha256_hex(b"sec", v1_raw.as_bytes())[..16].to_string();
        assert_ne!(a, v1_sig, "编码器代际 v2 应换签名");
        assert_ne!(a, derived_sig("other-secret", "2026/a.png", 640, 480, "fill", "top", "webp", 80, 0));
        assert_eq!(derived_ext_mime("jpg"), ("jpg", "image/jpeg"));
        assert_eq!(derived_ext_mime("png"), ("png", "image/png"));
        assert_eq!(derived_ext_mime("webp"), ("webp", "image/webp"));
    }

    #[test]
    fn decode_oriented_plain_png() {
        let mut img = image::RgbaImage::new(4, 2);
        for p in img.pixels_mut() {
            *p = image::Rgba([255, 0, 0, 255]);
        }
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        let dec = decode_oriented(&buf).unwrap();
        assert_eq!((dec.width(), dec.height()), (4, 2));
    }

    /// 最小 PNG：合法魔数 + IHDR（宽/高/位深 8/颜色类型 2/压缩 0/过滤 0/隔行 0）+ CRC
    /// 加一个一个合法 zlib 空块 IDAT（对 1x1 RGB 足够，对超限声明仅作解码器头部就绪）+ IEND。
    /// `image` 的 PNG decoder 构造需读到 IDAT 后才返回，故纯 IHDR 会 EOF；这里补最小 IDAT。
    /// 数据本身仍不足以解码超限像素，`into_dimensions()` 只读头部即可拿到尺寸。
    fn png_header_only(w: u32, h: u32) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(ty);
            out.extend_from_slice(data);
            // CRC32(type + data)（PNG 多项式，标准反射实现，内联避免引入新依赖）。
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in ty.iter().chain(data.iter()) {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                }
            }
            out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
        }
        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        // zlib 空 stored 块：78 01（无压缩 zlib 头）+ 01 00 00 FF FF（LEN=0,NLEN）+ Adler32(1)。
        chunk(&mut png, b"IDAT", &[0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01]);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn precheck_rejects_oversized_declared_dimensions_without_decode() {
        // 20001 单边超限：截断 PNG 头已足以拒绝，不进入全解码。
        let big = png_header_only(20_001, 1);
        let err = precheck_image(&big).unwrap_err();
        assert!(format!("{err}").contains("单边尺寸"), "err={err}");

        // 20000x20000：单边未超但总像素 400M 超 50MP 上限。
        let huge_pixels = png_header_only(20_000, 20_000);
        let err = precheck_image(&huge_pixels).unwrap_err();
        assert!(format!("{err}").contains("总像素"), "err={err}");
    }

    #[test]
    fn precheck_allows_small_png_and_50mp_boundary() {
        // 正常小 PNG（真实编码）通过。
        let mut img = image::RgbaImage::new(4, 2);
        for p in img.pixels_mut() {
            *p = image::Rgba([10, 20, 30, 255]);
        }
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(precheck_image(&buf).unwrap(), (4, 2));

        // 10000x5000 = 恰 50MP，应通过（上限为 <=）。
        let boundary = png_header_only(10_000, 5_000);
        assert_eq!(precheck_image(&boundary).unwrap(), (10_000, 5_000));

        // 10000x5001 = 50,010,000 像素，超限被拒。
        let over = png_header_only(10_000, 5_001);
        assert!(precheck_image(&over).is_err());
    }

    #[test]
    fn sniff_svg_variants() {
        assert_eq!(
            sniff_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(
            sniff_mime(b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\n<!-- note -->\n<svg viewBox=\"0 0 10 10\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(
            sniff_mime(b"<?xml version=\"1.0\"?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n<svg/>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_mime(b"<svgx></svgx>"), None);
        assert_eq!(sniff_mime(b"hello <svg>"), None);
    }

    #[test]
    fn svg_dimensions_from_attrs_and_viewbox() {
        assert_eq!(svg_dimensions(b"<svg width=\"120\" height=\"80\"></svg>"), (120, 80));
        assert_eq!(svg_dimensions(b"<svg width=\"120px\" height=\"80px\"></svg>"), (120, 80));
        assert_eq!(svg_dimensions(b"<svg viewBox=\"0 0 240 160\"></svg>"), (240, 160));
        assert_eq!(svg_dimensions(b"<svg width=\"120\" viewBox=\"0 0 240 160\"></svg>"), (120, 80));
        assert_eq!(svg_dimensions(b"<svg height=\"80\" viewBox=\"0 0 240 160\"></svg>"), (120, 80));
        assert_eq!(svg_dimensions(b"<svg width=\"100%\" viewBox=\"0 0 64 32\"></svg>"), (64, 32));
        assert_eq!(svg_dimensions(b"<svg><rect/></svg>"), (0, 0));
    }

    #[test]
    fn svg_safety_rejects_active_content() {
        // 正常静态 SVG（含普通文字与 https 链接）通过；注释里提到 script 也不误伤。
        assert!(check_svg_safe(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/><text x="1" y="5">javascript: 只是文字</text><a href="https://example.org"><circle r="1"/></a></svg>"##
        )
        .is_ok());
        assert!(check_svg_safe("<!-- <script> 说明 --><svg><rect/></svg>").is_ok());
        for bad in [
            r#"<svg><script>alert(1)</script></svg>"#,
            r#"<svg onload="alert(1)"></svg>"#,
            r#"<svg><rect onclick="x()"/></svg>"#,
            r#"<svg><foreignObject><div/></foreignObject></svg>"#,
            r##"<svg><a href="javascript:alert(1)"><text>x</text></a></svg>"##,
            r##"<svg><a href="java&#x0A;script:alert(1)"><text>x</text></a></svg>"##,
            r#"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg>&xxe;</svg>"#,
            r#"<?xml-stylesheet href="https://evil.example/x.css"?><svg/>"#,
        ] {
            assert!(check_svg_safe(bad).is_err(), "应拒绝：{bad}");
        }
    }

    #[test]
    fn webp_lossy_encoder_works_and_q_matters() {
        let mut img = image::RgbImage::new(64, 64);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8]);
        }
        let dimg = image::DynamicImage::ImageRgb8(img);
        let hi = encode_webp_lossy(&dimg, 95).unwrap();
        let lo = encode_webp_lossy(&dimg, 30).unwrap();
        assert!(hi.starts_with(b"RIFF") && &hi[8..12] == b"WEBP");
        assert!(hi.windows(4).any(|w| w == b"VP8 "), "应为有损 VP8 块（非 VP8L 无损）");
        assert!(lo.len() < hi.len(), "低质量应更小：lo={} hi={}", lo.len(), hi.len());
        let dec = image::load_from_memory(&hi).unwrap();
        assert_eq!((dec.width(), dec.height()), (64, 64));
    }

    #[test]
    fn webp_lossless_encoder_emits_vp8l_and_decodes() {
        let mut img = image::RgbaImage::new(32, 24);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x * 7) as u8, (y * 9) as u8, ((x ^ y) * 3) as u8, 180]);
        }
        let dimg = image::DynamicImage::ImageRgba8(img);
        let out = encode_webp_lossless(&dimg).unwrap();
        assert!(out.starts_with(b"RIFF") && &out[8..12] == b"WEBP");
        assert!(out.windows(4).any(|w| w == b"VP8L"), "应为无损 VP8L 块");
        let dec = image::load_from_memory(&out).unwrap();
        assert_eq!((dec.width(), dec.height()), (32, 24));
        assert!(dec.color().has_alpha());
    }

    #[test]
    fn content_srcset_dims_cap_and_include_original() {
        assert_eq!(content_srcset_dims(400, 200), vec![(400, 200)]);
        assert_eq!(
            content_srcset_dims(1600, 900),
            vec![(480, 270), (768, 432), (1024, 576), (1280, 720), (1600, 900)]
        );
        assert_eq!(
            content_srcset_dims(5000, 2500),
            vec![
                (480, 240),
                (768, 384),
                (1024, 512),
                (1280, 640),
                (1600, 800),
                (2048, 1024),
                (4096, 2048)
            ]
        );
    }

    #[test]
    fn strip_lazy_fetchpriority_only_on_lazy_img() {
        let h = r#"<img src="/a" loading="lazy" decoding="async" fetchpriority="high"><img src="/b" loading="eager" fetchpriority="high"><link rel="preload" fetchpriority="high">"#;
        assert_eq!(
            strip_lazy_fetchpriority(h),
            r#"<img src="/a" loading="lazy" decoding="async"><img src="/b" loading="eager" fetchpriority="high"><link rel="preload" fetchpriority="high">"#
        );
    }

    #[test]
    fn gc_derived_removes_only_unreferenced_orphans() {
        let base = std::env::temp_dir().join(format!("pagella-gc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let static_dir = base.join("static");
        let derived = base.join("derived");
        fs::create_dir_all(static_dir.join("sub")).unwrap();
        fs::create_dir_all(&derived).unwrap();
        let kept_sig = "0123456789abcdef";
        let orphan = "fedcba9876543210";
        fs::write(
            static_dir.join("index.html"),
            format!(r#"<img srcset="/media/derived/a.png?w=1&s={kept_sig} 1w">"#),
        )
        .unwrap();
        fs::write(
            static_dir.join("sub/p.html"),
            format!(r#"<img src="/media/derived/a.png?w=2&amp;s={kept_sig}">"#),
        )
        .unwrap();
        fs::write(derived.join(format!("{kept_sig}.webp")), b"12345").unwrap();
        fs::write(derived.join(format!("{orphan}.webp")), b"123").unwrap();
        fs::write(derived.join(".tmp-abc"), b"1").unwrap();

        let dry = gc_derived(&static_dir, &derived, true, 0).unwrap();
        assert_eq!(dry.scanned, 3);
        assert_eq!(dry.referenced, 1);
        assert_eq!(dry.removed, 2);
        assert_eq!(dry.bytes_removed, 4);
        assert!(derived.join(format!("{orphan}.webp")).exists());

        // --keep-days 保留近期孤儿（tmp 文件不受保护，仍清掉）
        let keep = gc_derived(&static_dir, &derived, false, 7).unwrap();
        assert_eq!(keep.referenced, 1);
        assert_eq!(keep.kept_recent, 1);
        assert_eq!(keep.removed, 1);
        assert!(derived.join(format!("{orphan}.webp")).exists());

        let real = gc_derived(&static_dir, &derived, false, 0).unwrap();
        assert_eq!(real.referenced, 1);
        assert_eq!(real.removed, 1);
        assert!(!derived.join(format!("{orphan}.webp")).exists());
        assert!(derived.join(format!("{kept_sig}.webp")).exists());

        // 静态页目录缺失/为空时拒绝清理
        assert!(gc_derived(&base.join("nope"), &derived, true, 0).is_err());
        let empty = base.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(gc_derived(&empty, &derived, true, 0).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn attr_span_reads_quoted_and_unquoted_values() {
        let t = r#"<img src="/media/2026/12/a.png" width="120" height=80 alt='x'>"#;
        assert_eq!(attr_val(t, "src"), Some("/media/2026/12/a.png"));
        assert_eq!(attr_val(t, "width"), Some("120"));
        assert_eq!(attr_val(t, "height"), Some("80"));
        // 不误匹配 data-src / data-width 之类的后缀属性
        assert_eq!(attr_val(r#"<img data-src="/x" data-width="9">"#, "src"), None);
        assert_eq!(attr_val(r#"<img data-src="/x" data-width="9">"#, "width"), None);
    }
}
