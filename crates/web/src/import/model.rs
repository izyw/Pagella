use super::*;

// ---------------------------------------------------------------------------
// 中间表示
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ImportContent {
    /// 来源里的旧内容 id（0 = 无，用于评论挂载）。
    pub source_id: i64,
    /// "post" | "page"
    pub kind: String,
    pub title: String,
    pub slug: String,
    /// Markdown 正文。
    pub text: String,
    /// publish / draft / hidden / waiting
    pub status: String,
    pub created_at: i64,
    pub modified_at: i64,
    pub allow_comment: i64,
    pub template: String,
    pub sort_order: i64,
    pub url_path: String,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    /// 自定义字段（仅 Pagella JSON 导出带；其它来源为空）。
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportComment {
    pub source_id: i64,
    pub parent_source_id: i64,
    pub content_source_id: i64,
    pub author: String,
    pub mail: String,
    pub url: String,
    pub ip_prefix: String,
    pub agent: String,
    pub text: String,
    /// approved / waiting / spam
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ImportBundle {
    /// pagella-json / wordpress-wxr / typecho-dat / markdown
    pub source: String,
    pub contents: Vec<ImportContent>,
    pub comments: Vec<ImportComment>,
    /// 来源里被忽略的条目（附件、修订版、导航菜单等）。
    pub ignored_contents: usize,
    pub ignored_comments: usize,
}

impl ImportBundle {
    pub fn source_label(&self) -> &'static str {
        match self.source.as_str() {
            "pagella-json" => "Pagella JSON 导出",
            "wordpress-wxr" => "WordPress WXR",
            "typecho-dat" => "Typecho .dat 备份",
            "markdown" => "Markdown 文件",
            _ => "未知来源",
        }
    }
}

// ---------------------------------------------------------------------------
// 入口：按路径 / 字节自动识别
// ---------------------------------------------------------------------------

/// 读取路径（文件或目录）并自动识别格式。
pub fn load_path(path: &Path, tz: Tz) -> Result<ImportBundle> {
    let meta = std::fs::metadata(path).with_context(|| format!("无法读取路径：{}", path.display()))?;
    if meta.is_dir() {
        return parse_markdown_dir(path, tz);
    }
    let data = std::fs::read(path).with_context(|| format!("读取文件失败：{}", path.display()))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    if matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd") && !starts_typecho(&data) {
        let text = String::from_utf8_lossy(&data).into_owned();
        let text: &str = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
        let mut b = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b, text, &stem, None, tz)?;
        return Ok(b);
    }
    parse_bytes(&data, &stem, tz)
}

/// 按内容字节自动识别格式。
pub fn parse_bytes(data: &[u8], stem_hint: &str, tz: Tz) -> Result<ImportBundle> {
    if starts_typecho(data) {
        return parse_typecho_dat(data);
    }
    let text = std::str::from_utf8(data).context("文件不是 UTF-8 文本，也不是 Typecho .dat 备份")?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        return parse_pagella_json_str(trimmed, tz);
    }
    if trimmed.contains("<rss") || trimmed.contains("<channel") || trimmed.contains("wp:post_id") {
        return parse_wxr_str(trimmed, tz);
    }
    // Markdown：上传 .md 文件（有 stem）看 front-matter 或 `---` 分隔；纯粘贴文本没有文件名，
    // 只认以 front-matter（`---` 开头）的内容，避免把任意文本误判成文章。
    let has_fm_start = trimmed.starts_with("---");
    if (!stem_hint.is_empty() && (trimmed.contains("\n---\n") || has_fm_start))
        || (stem_hint.is_empty() && has_fm_start && trimmed[3..].contains("\n---"))
    {
        let mut b = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b, text, stem_hint, None, tz)?;
        return Ok(b);
    }
    bail!("无法识别导入格式：支持 Pagella JSON 导出、WordPress WXR(.xml)、Typecho .dat 备份、Markdown(.md) 或目录")
}

pub(crate) fn starts_typecho(data: &[u8]) -> bool {
    data.len() >= TC_HEADER_LEN && &data[..16] == b"%TYPECHO_BACKUP_"
}
