//! 导入器：自动识别四种来源并导入 Pagella。
//!
//! - `pagella-json`：Pagella 后台「导出 JSON」文件（或粘贴的文本）；
//! - `wordpress-wxr`：WordPress「工具 → 导出」的 WXR（.xml）；
//! - `typecho-dat`：Typecho「备份 → 导出」的 `.dat` 二进制备份；
//! - `markdown`：Markdown 目录或单个 `.md` 文件（YAML front-matter：title/date/slug/draft/tags/categories…）。
//!
//! 正文归一：WordPress WXR 的 HTML 正文与 Typecho 中不带 `<!--markdown-->` 标记的 HTML 正文，
//! 都经 `html_to_markdown` 转成 Markdown；Typecho 带该标记的正文剥掉标记后原样保留。
//!
//! 解析（`parse_*` / `load_path`）是纯函数、可单测；落库（`run_import`）复用当前渲染管线与插件过滤器：
//! 正文按 Markdown 重新渲染 → 摘要 → html_hash；分类/标签按名称合并；评论保留父子关系；
//! 已存在同 (type, slug) 的内容跳过，但把评论挂到已存在的那篇上。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::{NaiveDate, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use pagella_core::repo;
use pagella_core::util::{ip_prefix, now, slugify_ascii};
use pagella_render::{excerpt_from_html, html_hash, render_markdown, sanitize};
use serde_json::{json, Value};

use crate::AppState;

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

fn starts_typecho(data: &[u8]) -> bool {
    data.len() >= TC_HEADER_LEN && &data[..16] == b"%TYPECHO_BACKUP_"
}

// ---------------------------------------------------------------------------
// 1) Pagella JSON 导出
// ---------------------------------------------------------------------------

pub fn parse_pagella_json_str(s: &str, tz: Tz) -> Result<ImportBundle> {
    let v: Value = serde_json::from_str(s).context("JSON 解析失败")?;
    parse_pagella_json(&v, tz)
}

pub fn parse_pagella_json(v: &Value, _tz: Tz) -> Result<ImportBundle> {
    let Some(contents) = v.get("contents").and_then(|x| x.as_array()) else {
        bail!("不是 Pagella 导出文件：缺少 contents 数组");
    };
    let mut metas: HashMap<i64, (String, String)> = HashMap::new();
    if let Some(arr) = v.get("metas").and_then(|x| x.as_array()) {
        for m in arr {
            let id = m.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
            let name = jstr(m, "name").trim().to_string();
            let mtype = jstr(m, "type");
            if id > 0 && !name.is_empty() {
                metas.insert(id, (if mtype == "tag" { "tag".into() } else { "category".into() }, name));
            }
        }
    }
    let mut rels: HashMap<i64, (Vec<String>, Vec<String>)> = HashMap::new();
    if let Some(arr) = v.get("relationships").and_then(|x| x.as_array()) {
        for r in arr {
            let Some(cid) = r.get(0).and_then(|x| x.as_i64()) else { continue };
            let Some(mid) = r.get(1).and_then(|x| x.as_i64()) else { continue };
            if let Some((t, name)) = metas.get(&mid) {
                let e = rels.entry(cid).or_default();
                let target = if t == "tag" { &mut e.1 } else { &mut e.0 };
                if !target.contains(name) {
                    target.push(name.clone());
                }
            }
        }
    }
    // 自定义字段：顶层 `fields` 数组，元素为 {"cid","name","value"}（也兼容 [cid, name, value] 三元组）。
    let mut fields_by_cid: HashMap<i64, Vec<(String, String)>> = HashMap::new();
    if let Some(arr) = v.get("fields").and_then(|x| x.as_array()) {
        for f in arr {
            let (cid, name, value) = if let Some(t) = f.as_array() {
                (
                    t.first().and_then(|x| x.as_i64()).unwrap_or(0),
                    t.get(1).and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    t.get(2).and_then(|x| x.as_str()).unwrap_or("").to_string(),
                )
            } else {
                (
                    f.get("cid").and_then(|x| x.as_i64()).unwrap_or(0),
                    jstr(f, "name"),
                    jstr(f, "value"),
                )
            };
            if cid > 0 && !name.trim().is_empty() {
                fields_by_cid.entry(cid).or_default().push((name, value));
            }
        }
    }
    let mut out = ImportBundle { source: "pagella-json".into(), ..Default::default() };
    for c in contents {
        let old_id = c.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
        let (categories, tags) = rels.remove(&old_id).unwrap_or_default();
        let fields = fields_by_cid.remove(&old_id).unwrap_or_default();
        let created = c.get("created_at").and_then(|x| x.as_i64()).unwrap_or(0);
        let modified = c.get("modified_at").and_then(|x| x.as_i64()).unwrap_or(created);
        out.contents.push(ImportContent {
            source_id: old_id,
            kind: if jstr(c, "type") == "page" { "page".into() } else { "post".into() },
            title: jstr(c, "title"),
            slug: jstr(c, "slug"),
            text: jstr(c, "text"),
            status: jstr(c, "status"),
            created_at: created,
            modified_at: modified,
            allow_comment: c.get("allow_comment").and_then(|x| x.as_i64()).unwrap_or(1),
            template: jstr(c, "template"),
            sort_order: c.get("sort_order").and_then(|x| x.as_i64()).unwrap_or(0),
            url_path: jstr(c, "url_path"),
            categories,
            tags,
            fields,
        });
    }
    if let Some(comments) = v.get("comments").and_then(|x| x.as_array()) {
        for cm in comments {
            out.comments.push(ImportComment {
                source_id: cm.get("id").and_then(|x| x.as_i64()).unwrap_or(0),
                parent_source_id: cm.get("parent_id").and_then(|x| x.as_i64()).unwrap_or(0),
                content_source_id: cm.get("cid").and_then(|x| x.as_i64()).unwrap_or(0),
                author: jstr(cm, "author"),
                mail: jstr(cm, "mail"),
                url: jstr(cm, "url"),
                ip_prefix: jstr(cm, "ip_prefix"),
                agent: jstr(cm, "agent"),
                text: jstr(cm, "text"),
                status: jstr(cm, "status"),
                created_at: cm.get("created_at").and_then(|x| x.as_i64()).unwrap_or(0),
            });
        }
    }
    Ok(out)
}

fn jstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn pref_ip(ip: &str) -> String {
    let v = ip_prefix(ip);
    if v.is_empty() {
        "0.0.0".to_string()
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// 2) Typecho .dat 备份
// ---------------------------------------------------------------------------

/// 文件头/尾标记长度：`%TYPECHO_BACKUP_0001%`（21 字节）。
const TC_HEADER_LEN: usize = 21;

pub fn parse_typecho_dat(data: &[u8]) -> Result<ImportBundle> {
    if data.len() < TC_HEADER_LEN * 2 {
        bail!("Typecho 备份文件过短");
    }
    let head = &data[..TC_HEADER_LEN];
    if !starts_typecho(data) || head[TC_HEADER_LEN - 1] != b'%' {
        bail!("不是 Typecho 备份文件（文件头不匹配）");
    }
    let foot = &data[data.len() - TC_HEADER_LEN..];
    if foot != head {
        bail!("Typecho 备份文件尾标记不匹配（文件可能不完整）");
    }
    let end = data.len() - TC_HEADER_LEN;
    let mut pos = TC_HEADER_LEN;
    let mut contents_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut comments_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut metas_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut rel_rows: Vec<Vec<(String, String)>> = Vec::new();
    while pos + 8 <= end {
        let typ = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let hlen = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
        let blen = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        if pos + hlen + blen + 32 > end {
            bail!("Typecho 备份记录越界（偏移 {pos}），文件可能损坏");
        }
        let header = std::str::from_utf8(&data[pos..pos + hlen]).context("Typecho 缓冲头不是 UTF-8")?;
        pos += hlen;
        let body = &data[pos..pos + blen];
        pos += blen;
        pos += 32; // 32 字节 md5 十六进制摘要，本地导入不校验
        let schema = parse_flat_schema(header)?;
        let mut fields = Vec::with_capacity(schema.len());
        let mut off = 0usize;
        for (k, len) in schema {
            match len {
                Some(n) => {
                    if off + n > body.len() {
                        bail!("Typecho 缓冲字段越界：{k}");
                    }
                    fields.push((k, String::from_utf8_lossy(&body[off..off + n]).into_owned()));
                    off += n;
                }
                None => fields.push((k, String::new())),
            }
        }
        match typ {
            1 => contents_rows.push(fields),
            2 => comments_rows.push(fields),
            3 => metas_rows.push(fields),
            4 => rel_rows.push(fields),
            _ => {}
        }
    }

    let mut out = ImportBundle { source: "typecho-dat".into(), ..Default::default() };
    // metas: mid -> (type, name)
    let mut metas: HashMap<i64, (String, String)> = HashMap::new();
    for m in &metas_rows {
        let mid = tf(m, "mid").trim().parse::<i64>().unwrap_or(0);
        let name = tf(m, "name").trim().to_string();
        let mtype = tf(m, "type").trim().to_ascii_lowercase();
        if mid > 0 && !name.is_empty() && (mtype == "category" || mtype == "tag") {
            metas.insert(mid, (mtype, name));
        }
    }
    let mut rels: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in &rel_rows {
        let cid = tf(r, "cid").trim().parse::<i64>().unwrap_or(0);
        let mid = tf(r, "mid").trim().parse::<i64>().unwrap_or(0);
        if cid > 0 && mid > 0 {
            rels.entry(cid).or_default().push(mid);
        }
    }
    for c in &contents_rows {
        let ctype = tf(c, "type").trim().to_ascii_lowercase();
        let kind = if ctype.starts_with("page") {
            "page"
        } else if ctype.starts_with("post") {
            "post"
        } else {
            out.ignored_contents += 1; // attachment / revision / draft 以外的自定义类型
            continue;
        };
        let draft = ctype.ends_with("_draft");
        let raw_status = tf(c, "status").trim().to_ascii_lowercase();
        let status = if draft {
            "draft"
        } else {
            match raw_status.as_str() {
                "publish" => "publish",
                "hidden" | "private" => "hidden",
                "waiting" => "waiting",
                _ => "draft",
            }
        };
        let cid = tf(c, "cid").trim().parse::<i64>().unwrap_or(0);
        let created = tf(c, "created").trim().parse::<i64>().unwrap_or(0);
        let modified = tf(c, "modified").trim().parse::<i64>().unwrap_or(created);
        let allow_comment = if tf(c, "allowComment").trim() == "0" { 0 } else { 1 };
        let mut categories: Vec<String> = Vec::new();
        let mut tags: Vec<String> = Vec::new();
        if let Some(mids) = rels.get(&cid) {
            for mid in mids {
                if let Some((t, name)) = metas.get(mid) {
                    let target = if t == "tag" { &mut tags } else { &mut categories };
                    if !target.contains(name) {
                        target.push(name.clone());
                    }
                }
            }
        }
        out.contents.push(ImportContent {
            source_id: cid,
            kind: kind.to_string(),
            title: tf(c, "title").trim().to_string(),
            slug: tf(c, "slug").trim().to_string(),
            text: typecho_content_text(tf(c, "text")),
            status: status.to_string(),
            created_at: created,
            modified_at: modified,
            allow_comment,
            template: tf(c, "template").trim().to_string(),
            sort_order: tf(c, "order").trim().parse::<i64>().unwrap_or(0),
            url_path: String::new(),
            categories,
            tags,
            fields: Vec::new(),
        });
    }
    for cm in &comments_rows {
        let ctype = tf(cm, "type").trim().to_ascii_lowercase();
        if !ctype.is_empty() && ctype != "comment" {
            out.ignored_comments += 1; // trackback / pingback
            continue;
        }
        let status = match tf(cm, "status").trim() {
            "waiting" => "waiting",
            "spam" => "spam",
            _ => "approved",
        };
        out.comments.push(ImportComment {
            source_id: tf(cm, "coid").trim().parse::<i64>().unwrap_or(0),
            parent_source_id: tf(cm, "parent").trim().parse::<i64>().unwrap_or(0),
            content_source_id: tf(cm, "cid").trim().parse::<i64>().unwrap_or(0),
            author: tf(cm, "author").trim().to_string(),
            mail: tf(cm, "mail").trim().to_string(),
            url: tf(cm, "url").trim().to_string(),
            ip_prefix: pref_ip(tf(cm, "ip")),
            agent: tf(cm, "agent").to_string(),
            text: tf(cm, "text").to_string(),
            status: status.to_string(),
            created_at: tf(cm, "created").trim().parse::<i64>().unwrap_or(0),
        });
    }
    Ok(out)
}

fn tf<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
}

/// Typecho 正文归一：
/// - 以 `<!--markdown-->` 开头（允许前面有 BOM / 空白）的是 Markdown，剥掉标记及其所在行后原样保留；
/// - 其余按 Typecho 语义是 HTML（老编辑器产物），复用与 WordPress 相同的 HTML → Markdown 转换。
fn typecho_content_text(raw: &str) -> String {
    let t = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    if let Some(rest) = t.trim_start().strip_prefix("<!--markdown-->") {
        // 标记所在行的剩余部分；标记独占一行时为空或只有空白
        let (line_tail, after) = match rest.find('\n') {
            Some(p) => (&rest[..p], Some(&rest[p + 1..])),
            None => (rest, None),
        };
        if !line_tail.trim().is_empty() {
            // 标记与正文同一行：去掉紧跟空白，原样保留这一行
            let mut out = line_tail.trim_start_matches([' ', '\t']).to_string();
            if let Some(a) = after {
                out.push('\n');
                out.push_str(a);
            }
            return out;
        }
        // 标记独占一行：跳过该行与后续空行，保留正文自身的缩进
        let mut body = after.unwrap_or("");
        loop {
            let (line, nxt) = match body.find('\n') {
                Some(p) => (&body[..p], Some(&body[p + 1..])),
                None => (body, None),
            };
            if line.trim().is_empty() {
                match nxt {
                    Some(n) => body = n,
                    None => return String::new(),
                }
            } else {
                return body.to_string();
            }
        }
    }
    html_to_markdown(t)
}

/// Typecho 缓冲头是 `{"字段": 字节长|null, ...}`，键顺序即字段顺序；
/// 默认 serde_json Map 会按字母重排，所以这里手写一个保序解析。
fn parse_flat_schema(s: &str) -> Result<Vec<(String, Option<usize>)>> {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let skip_ws = |i: &mut usize, b: &[u8]| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip_ws(&mut i, b);
    if i >= n || b[i] != b'{' {
        bail!("Typecho 缓冲头 schema 非法");
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        skip_ws(&mut i, b);
        if i >= n {
            bail!("Typecho 缓冲头 schema 未闭合");
        }
        if b[i] == b'}' {
            break;
        }
        if b[i] == b',' {
            i += 1;
            continue;
        }
        if b[i] != b'"' {
            bail!("Typecho 缓冲头 schema 键非法");
        }
        i += 1;
        let mut key = String::new();
        while i < n && b[i] != b'"' {
            if b[i] == b'\\' && i + 1 < n {
                i += 1;
            }
            key.push(b[i] as char);
            i += 1;
        }
        if i >= n {
            bail!("Typecho 缓冲头 schema 键未闭合");
        }
        i += 1;
        skip_ws(&mut i, b);
        if i >= n || b[i] != b':' {
            bail!("Typecho 缓冲头 schema 缺少冒号");
        }
        i += 1;
        skip_ws(&mut i, b);
        let val: Option<usize>;
        if s[i..].starts_with("null") {
            val = None;
            i += 4;
        } else {
            let st = i;
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
            if st == i {
                bail!("Typecho 缓冲头 schema 值非法");
            }
            val = Some(s[st..i].parse::<usize>().context("Typecho 缓冲头 schema 长度非法")?);
        }
        out.push((key, val));
        skip_ws(&mut i, b);
        if i < n && b[i] == b',' {
            i += 1;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 3) WordPress WXR
// ---------------------------------------------------------------------------

pub fn parse_wxr_str(text: &str, tz: Tz) -> Result<ImportBundle> {
    let root = parse_xml(text, false).context("WXR 解析失败")?;
    let channel = root
        .child("rss")
        .and_then(|r| r.child("channel"))
        .or_else(|| root.child("channel"))
        .context("不是 WordPress WXR 文件：找不到 <channel>")?;
    let mut out = ImportBundle { source: "wordpress-wxr".into(), ..Default::default() };
    for item in channel.find_all("item") {
        let ptype = item.child_text("wp:post_type").trim().to_string();
        let ptype = if ptype.is_empty() { "post".to_string() } else { ptype };
        if !matches!(ptype.as_str(), "post" | "page") {
            out.ignored_contents += 1;
            continue;
        }
        let wstatus = item.child_text("wp:status").trim().to_ascii_lowercase();
        let status = match wstatus.as_str() {
            "publish" | "future" => "publish",
            "private" => "hidden",
            "pending" => "waiting",
            "draft" => "draft",
            "trash" | "auto-draft" | "inherit" => {
                out.ignored_contents += 1;
                continue;
            }
            _ => "draft",
        };
        let title = item.child_text("title").trim().to_string();
        let mut slug = item.child_text("wp:post_name").trim().to_string();
        if !slug.is_empty() {
            slug = crate::http_util::percent_decode(&slug);
        }
        let source_id = item.child_text("wp:post_id").trim().parse::<i64>().unwrap_or(0);
        let created = wxr_date(item, "wp:post_date_gmt", "wp:post_date", tz).unwrap_or(0);
        let modified = wxr_date(item, "wp:post_modified_gmt", "wp:post_modified", tz).unwrap_or(created);
        let html = item.child_text("content:encoded");
        let text = html_to_markdown(&html);
        let allow_comment = if item.child_text("wp:comment_status").trim() == "closed" { 0 } else { 1 };
        let template = if ptype == "page" { item.child_text("wp:page_template").trim().to_string() } else { String::new() };
        let mut categories: Vec<String> = Vec::new();
        let mut tags: Vec<String> = Vec::new();
        for cat in item.find_all("category") {
            let dom = cat.attr("domain").unwrap_or("");
            let name = cat.text().trim().to_string();
            if name.is_empty() {
                continue;
            }
            let target = if dom == "post_tag" {
                &mut tags
            } else if dom == "category" || dom.is_empty() {
                &mut categories
            } else {
                continue;
            };
            if !target.contains(&name) {
                target.push(name);
            }
        }
        out.contents.push(ImportContent {
            source_id,
            kind: ptype.clone(),
            title,
            slug,
            text,
            status: status.to_string(),
            created_at: created,
            modified_at: modified,
            allow_comment,
            template,
            sort_order: 0,
            url_path: String::new(),
            categories,
            tags,
            fields: Vec::new(),
        });
        for cm in item.find_all("wp:comment") {
            let ctype = cm.child_text("wp:comment_type").trim().to_string();
            if !ctype.is_empty() && ctype != "comment" {
                out.ignored_comments += 1;
                continue;
            }
            let cstatus = match cm.child_text("wp:comment_approved").trim() {
                "1" | "approve" | "approved" => "approved",
                "spam" => "spam",
                _ => "waiting",
            };
            let c_created = wxr_date(&cm, "wp:comment_date_gmt", "wp:comment_date", tz).unwrap_or(created);
            let author = cm.child_text("wp:comment_author").trim().to_string();
            let ip = cm.child_text("wp:comment_author_IP");
            out.comments.push(ImportComment {
                source_id: cm.child_text("wp:comment_id").trim().parse::<i64>().unwrap_or(0),
                parent_source_id: cm.child_text("wp:comment_parent").trim().parse::<i64>().unwrap_or(0),
                content_source_id: source_id,
                author: if author.is_empty() { "匿名".to_string() } else { author },
                mail: cm.child_text("wp:comment_author_email").trim().to_string(),
                url: cm.child_text("wp:comment_author_url").trim().to_string(),
                ip_prefix: pref_ip(&ip),
                agent: cm.child_text("wp:comment_agent").trim().to_string(),
                text: html_to_text(&cm.child_text("wp:comment_content")),
                status: cstatus.to_string(),
                created_at: c_created,
            });
        }
    }
    Ok(out)
}

fn wxr_date(node: &XNode, gmt_tag: &str, local_tag: &str, tz: Tz) -> Option<i64> {
    let gmt = node.child_text(gmt_tag);
    let gmt = gmt.trim();
    if !gmt.is_empty() && !gmt.starts_with("0000") {
        if let Ok(naive) = NaiveDateTime::parse_from_str(gmt, "%Y-%m-%d %H:%M:%S") {
            return Some(naive.and_utc().timestamp());
        }
    }
    let local = node.child_text(local_tag);
    parse_local_datetime(local.trim(), tz)
}

fn parse_local_datetime(s: &str, tz: Tz) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return tz.from_local_datetime(&naive).earliest().map(|d| d.timestamp());
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return tz.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest().map(|d| d.timestamp());
    }
    None
}

// ---------------------------------------------------------------------------
// 4) Markdown 目录 / 单文件
// ---------------------------------------------------------------------------

pub fn parse_markdown_dir(dir: &Path, tz: Tz) -> Result<ImportBundle> {
    let mut files: Vec<PathBuf> = Vec::new();
    collect_md(dir, 0, &mut files)?;
    files.sort();
    let mut out = ImportBundle { source: "markdown".into(), ..Default::default() };
    for f in &files {
        let raw = std::fs::read_to_string(f).with_context(|| format!("读取失败（需要 UTF-8）：{}", f.display()))?;
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let mtime = std::fs::metadata(f)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(now);
        push_markdown_article(&mut out, &raw, &stem, Some(mtime), tz)?;
    }
    if files.is_empty() {
        bail!("目录里没有找到 .md / .markdown 文件：{}", dir.display());
    }
    Ok(out)
}

fn collect_md(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
    if depth > 8 {
        return Ok(());
    }
    for ent in std::fs::read_dir(dir).with_context(|| format!("读取目录失败：{}", dir.display()))? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            collect_md(&p, depth + 1, out)?;
        } else {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd") {
                out.push(p);
            }
        }
    }
    Ok(())
}

fn push_markdown_article(
    out: &mut ImportBundle,
    text: &str,
    stem: &str,
    mtime: Option<i64>,
    tz: Tz,
) -> Result<()> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (fm, body) = split_front_matter(text);
    let f = parse_front_matter(fm);
    let title = f
        .get("title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| first_heading(body))
        .unwrap_or_else(|| stem.replace(['-', '_'], " "));
    let slug = f.get("slug").cloned().unwrap_or_default();
    let created = f.get("date").and_then(|s| parse_date_str(s, tz));
    let modified = f
        .get("updated")
        .or_else(|| f.get("modified"))
        .and_then(|s| parse_date_str(s, tz));
    let draft = f.get("draft").map(|s| is_truthy(s)).unwrap_or(false);
    let status = match f.get("status") {
        Some(s) if ["publish", "draft", "hidden", "waiting"].contains(&s.as_str()) => s.clone(),
        _ => if draft { "draft".to_string() } else { "publish".to_string() },
    };
    let categories = f
        .get("categories")
        .or_else(|| f.get("category"))
        .map(|s| split_list(s))
        .unwrap_or_default();
    let tags = f.get("tags").or_else(|| f.get("tag")).map(|s| split_list(s)).unwrap_or_default();
    let allow_comment = match f.get("allow_comment") {
        Some(v) => if is_truthy(v) { 1 } else { 0 },
        None => 1,
    };
    let template = f.get("template").cloned().unwrap_or_default();
    let sort_order = f
        .get("sort_order")
        .or_else(|| f.get("order"))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let url_path = f.get("permalink").or_else(|| f.get("url_path")).cloned().unwrap_or_default();
    let created_at = created.or(mtime).unwrap_or_else(now);
    out.contents.push(ImportContent {
        source_id: 0,
        kind: "post".into(),
        title,
        slug,
        text: body.trim().to_string(),
        status,
        created_at,
        modified_at: modified.unwrap_or(created_at),
        allow_comment,
        template,
        sort_order,
        url_path,
        categories,
        tags,
        fields: Vec::new(),
    });
    Ok(())
}

fn split_front_matter(text: &str) -> (Option<&str>, &str) {
    let rest = match text.strip_prefix("---\r\n").or_else(|| text.strip_prefix("---\n")) {
        Some(r) => r,
        None => return (None, text),
    };
    let mut off = 0usize;
    for line in rest.split_inclusive('\n') {
        let lt = line.trim_end_matches(['\r', '\n']).trim();
        if lt == "---" || lt == "..." {
            return (Some(&rest[..off]), &rest[off + line.len()..]);
        }
        off += line.len();
    }
    (None, text)
}

fn parse_front_matter(fm: Option<&str>) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    let Some(fm) = fm else { return map };
    let mut cur_key: Option<String> = None;
    for raw in fm.lines() {
        let line = raw.trim_end();
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("-\t")) {
            if let Some(k) = &cur_key {
                let v = unquote(rest.trim());
                if !v.is_empty() {
                    let e = map.entry(k.clone()).or_insert_with(String::new);
                    if !e.is_empty() {
                        e.push_str(", ");
                    }
                    e.push_str(&v);
                }
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = unquote(k.trim()).to_ascii_lowercase();
            if key.is_empty() || key.contains(' ') {
                continue;
            }
            let mut v = v.trim();
            if v.starts_with('[') && v.ends_with(']') && v.len() >= 2 {
                v = &v[1..v.len() - 1];
            }
            let v = unquote(v);
            if v.is_empty() {
                cur_key = Some(key.clone());
            } else {
                cur_key = None;
            }
            map.insert(key, v);
        }
    }
    map
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn split_list(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in s.split([',', '，']) {
        let v = unquote(part.trim());
        let v = v.trim().to_string();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
        if out.len() >= 50 {
            break;
        }
    }
    out
}

fn is_truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "y" | "1" | "on" | "是")
}

fn first_heading(body: &str) -> Option<String> {
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("# ") {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
        if !t.is_empty() && !t.starts_with('#') {
            break;
        }
    }
    None
}

fn parse_date_str(s: &str, tz: Tz) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() >= 9 && s.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(v) = s.parse::<i64>() {
            return Some(v);
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    parse_local_datetime(s, tz)
}

// ---------------------------------------------------------------------------
// 迷你 XML / HTML 解析器（WXR 与 HTML→Markdown 共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum XNode {
    Elem { name: String, attrs: Vec<(String, String)>, children: Vec<XNode> },
    Text(String),
}

impl XNode {
    fn children(&self) -> &[XNode] {
        match self {
            XNode::Elem { children, .. } => children,
            XNode::Text(_) => &[],
        }
    }
    fn name(&self) -> &str {
        match self {
            XNode::Elem { name, .. } => name,
            XNode::Text(_) => "",
        }
    }
    fn find_all<'a>(&'a self, name: &str) -> Vec<&'a XNode> {
        self.children()
            .iter()
            .filter(|c| matches!(c, XNode::Elem { name: n, .. } if n == name))
            .collect()
    }
    fn child<'a>(&'a self, name: &str) -> Option<&'a XNode> {
        self.children()
            .iter()
            .find(|c| matches!(c, XNode::Elem { name: n, .. } if n == name))
    }
    fn child_text(&self, name: &str) -> String {
        self.child(name).map(|n| n.text()).unwrap_or_default()
    }
    fn attr(&self, key: &str) -> Option<&str> {
        match self {
            XNode::Elem { attrs, .. } => attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()),
            XNode::Text(_) => None,
        }
    }
    fn text(&self) -> String {
        let mut s = String::new();
        collect_text(self, &mut s);
        s
    }
}

fn collect_text(node: &XNode, out: &mut String) {
    match node {
        XNode::Text(t) => out.push_str(t),
        XNode::Elem { children, .. } => {
            for c in children {
                collect_text(c, out);
            }
        }
    }
}

struct Frame {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XNode>,
}

fn normalize_name(raw: &str, html_mode: bool) -> String {
    let s = raw.trim();
    if html_mode {
        s.trim_matches('/').trim().to_ascii_lowercase()
    } else {
        s.trim_matches('/').trim().to_string()
    }
}

fn push_text(frame: &mut Frame, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(XNode::Text(t)) = frame.children.last_mut() {
        t.push_str(s);
    } else {
        frame.children.push(XNode::Text(s.to_string()));
    }
}

fn parse_xml(input: &str, html_mode: bool) -> Result<XNode> {
    let mut stack: Vec<Frame> = vec![Frame { name: "#root".into(), attrs: Vec::new(), children: Vec::new() }];
    let bytes = input.as_bytes();
    let n = input.len();
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'<' {
            if input[i..].starts_with("<!--") {
                match input[i + 4..].find("-->") {
                    Some(p) => i = i + 4 + p + 3,
                    None => break,
                }
            } else if input[i..].starts_with("<![CDATA[") {
                let rest = &input[i + 9..];
                match rest.find("]]>") {
                    Some(p) => {
                        if let Some(f) = stack.last_mut() {
                            push_text(f, &rest[..p]);
                        }
                        i = i + 9 + p + 3;
                    }
                    None => {
                        if let Some(f) = stack.last_mut() {
                            push_text(f, rest);
                        }
                        i = n;
                    }
                }
            } else if input[i..].starts_with("<?") {
                match input[i + 2..].find("?>") {
                    Some(p) => i = i + 2 + p + 2,
                    None => break,
                }
            } else if input[i..].starts_with("<!") {
                match input[i + 2..].find('>') {
                    Some(p) => i = i + 2 + p + 1,
                    None => break,
                }
            } else {
                // 找到标签的 '>'（引号里的不计数）
                let mut j = i + 1;
                let mut q = 0u8;
                while j < n {
                    let c = bytes[j];
                    if q != 0 {
                        if c == q {
                            q = 0;
                        }
                    } else if c == b'"' || c == b'\'' {
                        q = c;
                    } else if c == b'>' {
                        break;
                    }
                    j += 1;
                }
                if j >= n {
                    break;
                }
                let raw = &input[i + 1..j];
                i = j + 1;
                let raw_trim = raw.trim();
                if raw_trim.is_empty() {
                    continue;
                }
                if let Some(rest) = raw_trim.strip_prefix('/') {
                    let cname = normalize_name(rest, html_mode);
                    if let Some(pos) = stack.iter().rposition(|f| f.name == cname) {
                        let target = pos.max(1);
                        while stack.len() > target {
                            let Some(f) = stack.pop() else { break };
                            let node = XNode::Elem { name: f.name, attrs: f.attrs, children: f.children };
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(node);
                            }
                        }
                    }
                } else {
                    let self_close = raw_trim.ends_with('/');
                    let body = raw_trim.trim_end_matches('/');
                    let bb = body.as_bytes();
                    let mut k = 0usize;
                    while k < bb.len() && !bb[k].is_ascii_whitespace() && bb[k] != b'/' {
                        k += 1;
                    }
                    let tname = &body[..k];
                    if tname.is_empty() {
                        continue;
                    }
                    let name = normalize_name(tname, html_mode);
                    let attrs = parse_attrs(&body[k..]);
                    let is_void = html_mode
                        && matches!(
                            name.as_str(),
                            "br" | "img" | "hr" | "meta" | "link" | "input" | "source" | "area" | "base" | "col" | "embed" | "param" | "track" | "wbr"
                        );
                    if self_close || is_void {
                        if let Some(top) = stack.last_mut() {
                            top.children.push(XNode::Elem { name, attrs, children: Vec::new() });
                        }
                    } else {
                        stack.push(Frame { name, attrs, children: Vec::new() });
                    }
                }
            }
        } else {
            let next = input[i..].find('<').map(|p| i + p).unwrap_or(n);
            let txt = &input[i..next];
            let decoded = decode_entities(txt);
            if let Some(top) = stack.last_mut() {
                push_text(top, &decoded);
            }
            i = next;
        }
    }
    while stack.len() > 1 {
        let Some(f) = stack.pop() else { break };
        let node = XNode::Elem { name: f.name, attrs: f.attrs, children: f.children };
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        }
    }
    let Some(root) = stack.pop() else {
        bail!("XML 解析失败：文档为空");
    };
    Ok(XNode::Elem { name: root.name, attrs: root.attrs, children: root.children })
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        while i < n && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let ks = i;
        while i < n && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let key = s[ks..i].to_string();
        if key.is_empty() {
            i += 1;
            continue;
        }
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n || b[i] != b'=' {
            out.push((key, String::new()));
            continue;
        }
        i += 1;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            out.push((key, String::new()));
            break;
        }
        let q = b[i];
        if q == b'"' || q == b'\'' {
            i += 1;
            let vs = i;
            while i < n && b[i] != q {
                i += 1;
            }
            let val = decode_entities(&s[vs..i]);
            if i < n {
                i += 1;
            }
            out.push((key, val));
        } else {
            let vs = i;
            while i < n && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push((key, decode_entities(&s[vs..i])));
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p..];
        if let Some(sc) = after.find(';') {
            let ent = &after[1..sc];
            if let Some(dec) = decode_one(ent) {
                out.push_str(&dec);
                rest = &after[sc + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn decode_one(ent: &str) -> Option<String> {
    match ent {
        "amp" => Some("&".into()),
        "lt" => Some("<".into()),
        "gt" => Some(">".into()),
        "quot" => Some("\"".into()),
        "apos" => Some("'".into()),
        "nbsp" => Some("\u{00A0}".into()),
        _ => {
            let code = if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                u32::from_str_radix(h, 16).ok()?
            } else if let Some(d) = ent.strip_prefix('#') {
                d.parse::<u32>().ok()?
            } else {
                return None;
            };
            char::from_u32(code).map(|c| c.to_string())
        }
    }
}

// ---------------------------------------------------------------------------
// HTML → Markdown（WordPress WXR / Typecho 正文）
// ---------------------------------------------------------------------------

pub fn html_to_markdown(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    let Ok(root) = parse_xml(html, true) else { return html_to_text_fallback(html) };
    let mut out = String::new();
    md_children(root.children(), &mut out, false);
    normalize_md(&out)
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() || ch == '\u{00A0}' {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// 行内文本节点：把连续空白压成一个空格，但保留首尾各一个空格，
/// 这样 `<p>段落 <em>斜</em> <code>x</code></p>` 里标签之间的空格不会丢。
fn collapse_ws_keep(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() || ch == '\u{00A0}' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn md_block(out: &mut String, s: &str) {
    let s = s.trim();
    if s.is_empty() {
        return;
    }
    if !out.is_empty() {
        if out.ends_with("\n\n") {
        } else if out.ends_with('\n') {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }
    }
    out.push_str(s);
    out.push_str("\n\n");
}

fn md_children(nodes: &[XNode], out: &mut String, pre: bool) {
    for n in nodes {
        md_node(n, out, pre);
    }
}

fn raw_text(node: &XNode) -> String {
    node.text()
}

fn attr_of<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn find_lang(attrs: &[(String, String)]) -> Option<String> {
    let class = attr_of(attrs, "class")?;
    for tok in class.split_whitespace() {
        for p in ["language-", "lang-"] {
            if let Some(rest) = tok.strip_prefix(p) {
                let cleaned: String = rest.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '-' || *c == '#').collect();
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

fn safe_md_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    !(l.starts_with("javascript:") || l.starts_with("vbscript:") || l.starts_with("data:"))
}

fn md_node(node: &XNode, out: &mut String, pre: bool) {
    match node {
        XNode::Text(t) => {
            if pre {
                out.push_str(t);
            } else {
                out.push_str(&collapse_ws_keep(t));
            }
        }
        XNode::Elem { name, attrs, children } => match name.as_str() {
            "script" | "style" | "head" | "noscript" | "iframe" | "svg" | "title" => {}
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let lvl = name[1..].parse::<usize>().unwrap_or(1);
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let inner = inner.trim();
                if !inner.is_empty() {
                    md_block(out, &format!("{} {}", "#".repeat(lvl), inner));
                }
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "figure" | "figcaption" | "aside" | "center" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                if !inner.trim().is_empty() {
                    md_block(out, &inner);
                }
            }
            "br" => out.push('\n'),
            "hr" => md_block(out, "---"),
            "strong" | "b" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let t = inner.trim();
                if !t.is_empty() {
                    out.push_str("**");
                    out.push_str(t);
                    out.push_str("**");
                }
            }
            "em" | "i" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let t = inner.trim();
                if !t.is_empty() {
                    out.push('*');
                    out.push_str(t);
                    out.push('*');
                }
            }
            "del" | "s" | "strike" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let t = inner.trim();
                if !t.is_empty() {
                    out.push_str("~~");
                    out.push_str(t);
                    out.push_str("~~");
                }
            }
            "code" | "kbd" | "samp" | "tt" => {
                if pre {
                    md_children(children, out, true);
                } else {
                    let raw = raw_text(node).replace('\n', " ");
                    if raw.contains('`') {
                        out.push_str("`` ");
                        out.push_str(&raw);
                        out.push_str(" ``");
                    } else {
                        out.push('`');
                        out.push_str(&raw);
                        out.push('`');
                    }
                }
            }
            "pre" => {
                let mut raw = raw_text(node).replace("\r\n", "\n").replace('\r', "\n");
                while raw.ends_with('\n') {
                    raw.pop();
                }
                let mut lang = find_lang(attrs).unwrap_or_default();
                if lang.is_empty() {
                    if let Some(code) = children.iter().find(|c| c.name() == "code") {
                        if let XNode::Elem { attrs: ca, .. } = code {
                            lang = find_lang(ca).unwrap_or_default();
                        }
                    }
                }
                let fence = if raw.contains("```") { "````" } else { "```" };
                md_block(out, &format!("{fence}{lang}\n{raw}\n{fence}"));
            }
            "blockquote" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let t = inner.trim();
                if !t.is_empty() {
                    let quoted: Vec<String> = t
                        .lines()
                        .map(|l| if l.trim().is_empty() { ">".to_string() } else { format!("> {}", l.trim_start()) })
                        .collect();
                    md_block(out, &quoted.join("\n"));
                }
            }
            "ul" | "ol" => {
                let list = render_list(node, 0, name == "ol");
                if !list.trim().is_empty() {
                    md_block(out, &list);
                }
            }
            "li" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                if !inner.trim().is_empty() {
                    md_block(out, inner.trim());
                }
            }
            "a" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let t = inner.trim().to_string();
                let href = attr_of(attrs, "href").unwrap_or("").trim().to_string();
                if !t.is_empty() && !href.is_empty() && safe_md_url(&href) {
                    out.push('[');
                    out.push_str(&t);
                    out.push_str("](");
                    out.push_str(&href.replace(' ', "%20"));
                    out.push(')');
                } else {
                    out.push_str(&t);
                }
            }
            "img" => {
                let src = attr_of(attrs, "src").unwrap_or("").trim();
                let alt = attr_of(attrs, "alt").unwrap_or("").trim().replace(']', "");
                if !src.is_empty() && safe_md_url(src) {
                    out.push_str(&format!("![{alt}]({})", src.replace(' ', "%20")));
                }
            }
            "td" | "th" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                out.push_str(inner.trim());
                out.push_str(" | ");
            }
            "tr" => {
                let mut inner = String::new();
                md_children(children, &mut inner, false);
                let line = inner.trim().trim_end_matches('|').trim().to_string();
                if !line.is_empty() {
                    md_block(out, &format!("| {line} |"));
                }
            }
            _ => md_children(children, out, pre),
        },
    }
}

fn render_list(node: &XNode, depth: usize, ordered: bool) -> String {
    let mut out = String::new();
    let mut idx = 0usize;
    for ch in node.children() {
        if let XNode::Elem { name, children, .. } = ch {
            if name != "li" {
                continue;
            }
            idx += 1;
            let mut inner = String::new();
            let mut nested: Vec<&XNode> = Vec::new();
            for c in children {
                if matches!(c, XNode::Elem { name, .. } if name == "ul" || name == "ol") {
                    nested.push(c);
                } else {
                    md_node(c, &mut inner, false);
                }
            }
            let text = inner.split_whitespace().collect::<Vec<_>>().join(" ");
            let marker = if ordered { format!("{idx}. ") } else { "- ".to_string() };
            out.push_str(&"  ".repeat(depth));
            out.push_str(&marker);
            out.push_str(&text);
            out.push('\n');
            for n in nested {
                let sub_ordered = n.name() == "ol";
                out.push_str(&render_list(n, depth + 1, sub_ordered));
            }
        }
    }
    out
}

fn normalize_md(s: &str) -> String {
    let mut lines: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    // 压缩连续空行：最多保留 1 个空行
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut blank = 0usize;
    for l in lines.drain(..) {
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
            out.push(String::new());
        } else {
            blank = 0;
            out.push(l.to_string());
        }
    }
    while out.first().map(|l| l.is_empty()).unwrap_or(false) {
        out.remove(0);
    }
    while out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out.join("\n")
}

fn html_to_text_fallback(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    collapse_ws(&decode_entities(&out)).trim().to_string()
}

/// HTML 片段 → 纯文本（评论内容用）。
fn html_to_text(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    match parse_xml(html, true) {
        Ok(root) => collapse_ws(&root.text()).trim().to_string(),
        Err(_) => html_to_text_fallback(html),
    }
}

// ---------------------------------------------------------------------------
// 落库
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct ImportReport {
    pub source: String,
    pub contents_imported: usize,
    pub contents_skipped: usize,
    pub contents_ignored: usize,
    pub comments_imported: usize,
    pub comments_skipped: usize,
    pub dry_run: bool,
}

impl ImportReport {
    pub fn summary(&self) -> String {
        format!(
            "来源={} 内容导入={} 跳过(已存在)={} 忽略={} 评论导入={} 评论跳过={}",
            if self.source.is_empty() { "-" } else { &self.source },
            self.contents_imported,
            self.contents_skipped,
            self.contents_ignored,
            self.comments_imported,
            self.comments_skipped
        )
    }
}

/// 把解析结果写入数据库。`dry_run` 只做只读检查（统计将导入/跳过的数量），不写任何表。
pub async fn run_import(
    st: &Arc<AppState>,
    bundle: &ImportBundle,
    author_id: i64,
    ip: &str,
    dry_run: bool,
) -> Result<ImportReport> {
    let db = &st.db;
    let mut rep = ImportReport {
        source: bundle.source.clone(),
        contents_ignored: bundle.ignored_contents,
        comments_skipped: bundle.ignored_comments,
        dry_run,
        ..Default::default()
    };
    let plugin_ids = st.plugins.content_filter_ids();
    // 旧内容 id → 新内容 id
    let mut cid_map: HashMap<i64, i64> = HashMap::new();
    // 试运行也要判断 slug 冲突与内部重复
    let mut planned_slugs: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    // 试运行用：记录「将导入」的内容旧 id，用于估算评论数
    let mut planned_import_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for c in &bundle.contents {
        let kind = if c.kind == "page" { "page" } else { "post" };
        let title_in = c.title.trim().to_string();
        let slug_in = c.slug.trim().to_string();
        if title_in.is_empty() && slug_in.is_empty() {
            rep.contents_ignored += 1;
            continue;
        }
        let created = if c.created_at > 0 { c.created_at } else { now() };
        let modified = if c.modified_at >= created { c.modified_at } else { created };
        let draft_status = match c.status.as_str() {
            "publish" | "draft" | "hidden" | "waiting" => c.status.as_str(),
            _ => "draft",
        };
        // 写路径入口：filter.post_input（入库前整条改写；未挂载时零开销返回原值）
        let draft = crate::content_write::ContentDraft {
            lang: String::new(),
            translation_key: String::new(),
            aliases: Vec::new(),
            id: 0,
            kind: kind.to_string(),
            title: title_in.clone(),
            slug: slug_in.clone(),
            text: c.text.clone(),
            status: draft_status.to_string(),
            created_at: Some(created),
            allow_comment: if c.allow_comment != 0 { 1 } else { 0 },
            password: String::new(),
            template: c.template.clone(),
            sort_order: c.sort_order,
            cover_media_id: None,
            sticky: false,
            url_path: pagella_core::permalink::validate_custom_url_path(&c.url_path).unwrap_or_default(),
            categories: c.categories.clone(),
            tags: c.tags.clone(),
            fields: c.fields.clone(),
            author_id,
            modified_at: modified,
        };
        let draft = crate::content_write::apply_post_input(st, draft).await;
        let title_in = draft.title.trim().to_string();
        let slug_in = draft.slug.trim().to_string();
        let mut slug = if slug_in.is_empty() { slugify_ascii(&title_in) } else { slugify_ascii(&slug_in) };
        if slug.is_empty() {
            slug = if c.source_id > 0 {
                format!("{kind}-{}", c.source_id)
            } else {
                format!("{kind}-{}", c.created_at)
            };
        }
        let dup_in_batch = planned_slugs.contains(&(kind.to_string(), slug.clone()));
        if dup_in_batch || repo::slug_exists(db, kind, &slug, None).await.unwrap_or(false) {
            // 已存在的内容整篇跳过（连同它的评论），保证同一份备份重复导入不会重复插入评论
            rep.contents_skipped += 1;
            continue;
        }
        planned_slugs.insert((kind.to_string(), slug.clone()));
        if dry_run {
            rep.contents_imported += 1;
            if c.source_id != 0 {
                planned_import_ids.insert(c.source_id);
            }
            continue;
        }
        // 写路径：过滤器 → 渲染 → 摘要 → html_hash（与后台保存一致）
        let title_arg = json!({"post_id": 0, "title": title_in}).to_string();
        let title_out = st.plugins.run_filter("filter.title", db, &title_arg).await;
        let title = pagella_plugin::filter_field(&title_out, "title").unwrap_or_else(|| title_in.clone());
        // 图片宽高预留（与保存路径一致）：导入渲染前预查本站媒体尺寸注入。
        let media_size_map_imp: std::collections::HashMap<String, (i64, i64)> = {
            let mut m: std::collections::HashMap<String, (i64, i64)> = std::collections::HashMap::new();
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for part in draft.text.split("/media/").skip(1) {
                let rel: String = part.chars().take_while(|c| !matches!(c, ' ' | '"' | '\'' | ')' | ']' | '>' | '?' | '#')).collect();
                if !rel.is_empty() && seen.insert(rel.clone()) {
                    let p1 = format!("/media/{rel}");
                    if let Ok(Some(mrow)) = repo::media_by_path(db, &p1).await {
                        m.insert(rel.clone(), (mrow.width, mrow.height));
                    } else if let Ok(Some(mrow)) = repo::media_by_path(db, &rel).await {
                        m.insert(rel.clone(), (mrow.width, mrow.height));
                    }
                }
            }
            m
        };
        let media_size_arc_imp: std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync> = {
            let m = std::sync::Arc::new(media_size_map_imp);
            std::sync::Arc::new(move |src: &str| {
                let key = src.strip_prefix("/media/").unwrap_or(src);
                m.get(key).copied()
            })
        };
        pagella_render::set_media_size(Some(media_size_arc_imp));
        let rendered = render_markdown(&draft.text);
        pagella_render::set_media_size(None);
        let content_arg = json!({"post_id": 0, "html": rendered.html}).to_string();
        let content_out = st.plugins.run_filter("filter.content", db, &content_arg).await;
        // 审计 #6 补漏：与正文保存路径一致，插件输出入库前二次清洗。
        let html_raw = sanitize(&pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone()));
        let html_unwrapped = html_raw.replace("<div class=\"story\">", "");
        let html = pagella_render::chunk_story(&html_unwrapped);
        let ex_raw = excerpt_from_html(&html, 150);
        let ex_arg = json!({"post_id": 0, "excerpt": ex_raw}).to_string();
        let ex_out = st.plugins.run_filter("filter.excerpt", db, &ex_arg).await;
        let excerpt = pagella_plugin::filter_field(&ex_out, "excerpt").unwrap_or(ex_raw);
        let hh = html_hash(&draft.text, &plugin_ids);
        let input = repo::ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title,
            title_raw: title_in,
            slug: slug.clone(),
            r#type: kind.to_string(),
            status: draft.status.clone(),
            author_id,
            created_at: created,
            modified_at: modified,
            text: draft.text.clone(),
            html,
            html_hash: hh,
            excerpt,
            allow_comment: if draft.allow_comment != 0 { 1 } else { 0 },
            password: String::new(),
            template: c.template.clone(),
            sort_order: c.sort_order,
            cover_media_id: None,
            url_path: draft.url_path.clone(),
        };
        match repo::content_create(db, &input).await {
            Ok(new_id) => {
                rep.contents_imported += 1;
                if c.source_id != 0 {
                    cid_map.insert(c.source_id, new_id);
                }
                if !draft.fields.is_empty() {
                    if let Ok(norm) = repo::normalize_fields(&draft.fields) {
                        if !norm.is_empty() {
                            let _ = repo::fields_set(db, new_id, &norm).await;
                        }
                    }
                }
                let mut mids: Vec<i64> = Vec::new();
                for name in &draft.categories {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if let Ok((mid, was_new)) = repo::meta_find_or_create_ex(db, "category", name).await {
                        if was_new && st.plugins.has_hook("action.meta.created") {
                            let slug = repo::meta_by_id(db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                            let ev = json!({"type": "category", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                            st.plugins.run_action("action.meta.created", db, &ev.to_string()).await;
                        }
                        if !mids.contains(&mid) {
                            mids.push(mid);
                        }
                    }
                }
                for name in &draft.tags {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if let Ok((mid, was_new)) = repo::meta_find_or_create_ex(db, "tag", name).await {
                        if was_new && st.plugins.has_hook("action.meta.created") {
                            let slug = repo::meta_by_id(db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                            let ev = json!({"type": "tag", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                            st.plugins.run_action("action.meta.created", db, &ev.to_string()).await;
                        }
                        if !mids.contains(&mid) {
                            mids.push(mid);
                        }
                    }
                }
                if !mids.is_empty() {
                    let _ = repo::set_rels(db, new_id, &mids).await;
                }
            }
            Err(e) => {
                tracing::warn!("导入内容失败（{} {}）：{e:#}", kind, slug);
                rep.contents_ignored += 1;
            }
        }
    }
    if dry_run {
        for cm in &bundle.comments {
            if planned_import_ids.contains(&cm.content_source_id) {
                rep.comments_imported += 1;
            } else {
                rep.comments_skipped += 1;
            }
        }
        return Ok(rep);
    }
    // 评论：按「父评论已入库」的先后顺序插入，父缺失的延后重试，最终仍缺失则作为顶层评论。
    let mut cm_map: HashMap<i64, i64> = HashMap::new();
    let mut cm_cid: HashMap<i64, i64> = HashMap::new();
    let mut touched: Vec<i64> = Vec::new();
    let mut pending: Vec<&ImportComment> = Vec::new();
    for c in &bundle.comments {
        if cid_map.contains_key(&c.content_source_id) {
            pending.push(c);
        } else {
            rep.comments_skipped += 1;
        }
    }
    let mut pass = 0usize;
    while !pending.is_empty() && pass < 7 {
        pass += 1;
        let mut next: Vec<&ImportComment> = Vec::new();
        let mut progressed = false;
        for c in pending {
            let parent_known = c.parent_source_id == 0
                || c.parent_source_id == c.source_id
                || cm_map.contains_key(&c.parent_source_id);
            if !parent_known && pass < 6 {
                next.push(c);
                continue;
            }
            let new_cid = *cid_map.get(&c.content_source_id).unwrap_or(&0);
            if new_cid <= 0 {
                rep.comments_skipped += 1;
                continue;
            }
            let mut parent_id = if c.parent_source_id != 0 && c.parent_source_id != c.source_id {
                *cm_map.get(&c.parent_source_id).unwrap_or(&0)
            } else {
                0
            };
            // 父评论必须属于同一篇内容
            if parent_id > 0 && cm_cid.get(&parent_id).copied().unwrap_or(0) != new_cid {
                parent_id = 0;
            }
            let status = match c.status.as_str() {
                "approved" | "waiting" | "spam" => c.status.as_str(),
                _ => "approved",
            };
            let author = c.author.trim();
            let input = repo::CommentInput {
                cid: new_cid,
                parent_id,
                author_id: 0,
                author: if author.is_empty() { "匿名".to_string() } else { author.to_string() },
                mail: c.mail.trim().to_string(),
                url: c.url.trim().to_string(),
                ip_prefix: if c.ip_prefix.is_empty() { "0.0.0".to_string() } else { c.ip_prefix.clone() },
                agent: c.agent.clone(),
                text: c.text.clone(),
                status: status.to_string(),
            };
            let created_at = if c.created_at > 0 { c.created_at } else { now() };
            match repo::comment_insert_at(db, &input, created_at).await {
                Ok(nid) => {
                    if c.source_id != 0 {
                        cm_map.insert(c.source_id, nid);
                        cm_cid.insert(nid, new_cid);
                    }
                    rep.comments_imported += 1;
                    touched.push(new_cid);
                    progressed = true;
                }
                Err(e) => {
                    tracing::warn!("导入评论失败（cid={new_cid}）：{e:#}");
                    rep.comments_skipped += 1;
                }
            }
        }
        if next.is_empty() {
            break;
        }
        if !progressed {
            // 这一轮没有进展：到了第 7 轮仍未入库的评论都已按顶层插入或跳过，直接结束
            if pass >= 6 {
                break;
            }
        }
        pending = next;
    }
    let _ = repo::meta_recount_all(db).await;
    touched.sort_unstable();
    touched.dedup();
    for cid in touched {
        let _ = repo::recompute_comments_num(db, cid).await;
    }
    let _ = st.bump_epoch().await;
    let _ = repo::audit(db, author_id, "import.run", &bundle.source, ip, &rep.summary()).await;
    st.spawn_static_rebuild();
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc() -> Tz {
        chrono_tz::UTC
    }

    #[test]
    fn pagella_json_parses_contents_metas_relationships_and_comments() {
        let v = json!({
            "version": "0.6.9",
            "contents": [
                {"id": 7, "title": "你好", "title_raw": "你好", "slug": "hello", "type": "post", "status": "publish",
                 "author_id": 1, "created_at": 1700000000, "modified_at": 1700000100, "text": "# 正文",
                 "html": "<h1>正文</h1>", "html_hash": "x", "excerpt": "正文", "comments_num": 1, "views": 0,
                 "allow_comment": 1, "password": "", "template": "", "sort_order": 0, "cover_media_id": null, "url_path": ""},
                {"id": 8, "title": "关于", "slug": "about", "type": "page", "status": "draft", "created_at": 1700000200, "text": "page"}
            ],
            "metas": [
                {"id": 1, "name": "技术", "slug": "tech", "type": "category"},
                {"id": 2, "name": "Rust", "slug": "rust", "type": "tag"},
                {"id": 3, "name": "随笔", "slug": "essay", "type": "category"}
            ],
            "relationships": [[7, 1], [7, 2], [7, 3]],
            "comments": [
                {"id": 10, "cid": 7, "parent_id": 0, "author": "A", "mail": "a@e.com", "url": "", "ip_prefix": "1.2", "agent": "ua", "text": "顶层", "status": "approved", "created_at": 1700000300},
                {"id": 11, "cid": 7, "parent_id": 10, "author": "B", "mail": "", "url": "", "ip_prefix": "1.3", "agent": "", "text": "回复", "status": "waiting", "created_at": 1700000400}
            ]
        });
        let b = parse_pagella_json(&v, utc()).unwrap();
        assert_eq!(b.source, "pagella-json");
        assert_eq!(b.contents.len(), 2);
        assert_eq!(b.contents[0].kind, "post");
        assert_eq!(b.contents[0].categories, vec!["技术".to_string(), "随笔".to_string()]);
        assert_eq!(b.contents[0].tags, vec!["Rust".to_string()]);
        assert_eq!(b.contents[1].kind, "page");
        assert_eq!(b.contents[1].slug, "about");
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.comments[1].parent_source_id, 10);
        assert_eq!(b.comments[1].content_source_id, 7);
        assert_eq!(b.comments[1].status, "waiting");
    }

    #[test]
    fn wxr_parses_posts_pages_categories_and_comment_threads() {
        let wxr = r#"<?xml version="1.0" encoding="UTF-8" ?>
<rss version="2.0"
  xmlns:excerpt="http://wordpress.org/export/1.2/excerpt/"
  xmlns:content="http://purl.org/rss/1.0/modules/content/"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:wp="http://wordpress.org/export/1.2/">
<channel>
  <title>旧站</title>
  <item>
    <title>第一篇文章 &amp; 标题</title>
    <link>https://old.example.com/?p=11</link>
    <content:encoded><![CDATA[<p>你好，<strong>世界</strong>！</p>
<h2>小标题</h2>
<ul><li>甲</li><li>乙</li></ul>
<pre><code class="language-rust">fn main() { println!("hi"); }</code></pre>
<p><a href="https://example.com/a">链接</a> <img src="https://example.com/i.png" alt="图"></p>
<blockquote><p>引用一句</p></blockquote>]]></content:encoded>
    <excerpt:encoded><![CDATA[摘要]]></excerpt:encoded>
    <wp:post_id>11</wp:post_id>
    <wp:post_date>2020-01-02 03:04:05</wp:post_date>
    <wp:post_date_gmt>2020-01-02 03:04:05</wp:post_date_gmt>
    <wp:post_modified_gmt>2020-01-03 00:00:00</wp:post_modified_gmt>
    <wp:post_name>first-post</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>post</wp:post_type>
    <wp:comment_status>open</wp:comment_status>
    <category domain="category" nicename="tech"><![CDATA[技术]]></category>
    <category domain="post_tag" nicename="rust"><![CDATA[Rust]]></category>
    <wp:comment>
      <wp:comment_id>101</wp:comment_id>
      <wp:comment_author><![CDATA[张三]]></wp:comment_author>
      <wp:comment_author_email>z@example.com</wp:comment_author_email>
      <wp:comment_author_url>https://z.example.com</wp:comment_author_url>
      <wp:comment_author_IP>203.0.113.9</wp:comment_author_IP>
      <wp:comment_date_gmt>2020-01-02 04:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[<p>沙发 &amp; 支持</p>]]></wp:comment_content>
      <wp:comment_approved>1</wp:comment_approved>
      <wp:comment_type></wp:comment_type>
      <wp:comment_parent>0</wp:comment_parent>
    </wp:comment>
    <wp:comment>
      <wp:comment_id>102</wp:comment_id>
      <wp:comment_author><![CDATA[李四]]></wp:comment_author>
      <wp:comment_date_gmt>2020-01-02 05:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[回复楼上]]></wp:comment_content>
      <wp:comment_approved>0</wp:comment_approved>
      <wp:comment_parent>101</wp:comment_parent>
    </wp:comment>
  </item>
  <item>
    <title>关于本站</title>
    <content:encoded><![CDATA[<p>页面正文</p>]]></content:encoded>
    <wp:post_id>12</wp:post_id>
    <wp:post_name>about</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>page</wp:post_type>
  </item>
  <item>
    <title>草稿</title>
    <content:encoded><![CDATA[<p>未完成</p>]]></content:encoded>
    <wp:post_id>13</wp:post_id>
    <wp:post_name>draft</wp:post_name>
    <wp:status>draft</wp:status>
    <wp:post_type>post</wp:post_type>
  </item>
  <item>
    <title>图片</title>
    <wp:post_id>14</wp:post_id>
    <wp:status>inherit</wp:status>
    <wp:post_type>attachment</wp:post_type>
  </item>
</channel>
</rss>"#;
        let b = parse_wxr_str(wxr, utc()).unwrap();
        assert_eq!(b.source, "wordpress-wxr");
        assert_eq!(b.contents.len(), 3);
        assert_eq!(b.ignored_contents, 1);
        let p = &b.contents[0];
        assert_eq!(p.kind, "post");
        assert_eq!(p.title, "第一篇文章 & 标题");
        assert_eq!(p.slug, "first-post");
        assert_eq!(p.status, "publish");
        assert_eq!(p.created_at, 1577934245);
        assert_eq!(p.modified_at, 1578009600);
        assert_eq!(p.categories, vec!["技术".to_string()]);
        assert_eq!(p.tags, vec!["Rust".to_string()]);
        for needle in ["**世界**", "## 小标题", "- 甲", "- 乙", "```rust", "fn main()", "[链接](https://example.com/a)", "![图](https://example.com/i.png)", "> 引用一句"] {
            assert!(p.text.contains(needle), "正文缺少 {needle}：\n{}", p.text);
        }
        assert_eq!(b.contents[1].kind, "page");
        assert_eq!(b.contents[1].text, "页面正文");
        assert_eq!(b.contents[2].status, "draft");
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.comments[0].author, "张三");
        assert_eq!(b.comments[0].text, "沙发 & 支持");
        assert_eq!(b.comments[0].ip_prefix, "203.0");
        assert_eq!(b.comments[0].status, "approved");
        assert_eq!(b.comments[1].parent_source_id, 101);
        assert_eq!(b.comments[1].status, "waiting");
    }

    /// 按 Typecho `Common::buildBackupBuffer` 的格式构造测试用 .dat（md5 位用 32 个 '0' 占位）。
    fn tc_record(typ: u16, schema: &[(&str, Option<usize>)], body: &str) -> Vec<u8> {
        let mut header = String::from("{");
        for (i, (k, v)) in schema.iter().enumerate() {
            if i > 0 {
                header.push(',');
            }
            header.push_str(&format!("\"{k}\":{}", v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_string())));
        }
        header.push('}');
        let mut buf = Vec::new();
        buf.extend_from_slice(&typ.to_le_bytes());
        buf.extend_from_slice(&(header.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
        buf.extend_from_slice(header.as_bytes());
        buf.extend_from_slice(body.as_bytes());
        buf.extend_from_slice(&[b'0'; 32]);
        buf
    }

    #[test]
    fn typecho_dat_parses_rows_relationships_and_comments() {
        fn rec(typ: u16, fields: &[(&str, &str)]) -> Vec<u8> {
            let schema: Vec<(&str, Option<usize>)> = fields.iter().map(|(k, v)| (*k, Some(v.len()))).collect();
            let body: String = fields.iter().map(|(_, v)| *v).collect();
            tc_record(typ, &schema, &body)
        }
        fn content_fields<'a>(cid: &'a str, title: &'a str, slug: &'a str, text: &'a str, ctype: &'a str, created: &'a str) -> Vec<(&'a str, &'a str)> {
            vec![
                ("cid", cid), ("title", title), ("slug", slug), ("created", created), ("modified", created),
                ("text", text), ("order", "0"), ("authorId", "1"), ("template", ""), ("type", ctype), ("status", "publish"),
                ("password", ""), ("commentsNum", "0"), ("allowComment", "1"), ("allowPing", "1"), ("allowFeed", "1"), ("parent", "0"),
            ]
        }
        let mut data = Vec::new();
        data.extend_from_slice(b"%TYPECHO_BACKUP_0001%");
        data.extend_from_slice(&rec(1, &content_fields("5", "Typecho 文章", "tc-post", "<!--markdown-->\n## 你好\n\n正文", "post", "1600000000")));
        data.extend_from_slice(&rec(1, &content_fields("6", "Typecho 页面", "tc-page", "<h2>页面标题</h2><p>页面 <strong>内容</strong></p>", "page", "1600000200")));
        data.extend_from_slice(&rec(1, &content_fields("7", "草稿", "tc-draft", "<p>未完成</p>", "post_draft", "1600000300")));
        data.extend_from_slice(&rec(1, &content_fields("8", "附件", "att", "", "attachment", "1600000400")));
        data.extend_from_slice(&rec(3, &[("mid", "1"), ("name", "分类二"), ("slug", "tech"), ("type", "category"), ("description", ""), ("count", "0"), ("order", "0"), ("parent", "0")]));
        data.extend_from_slice(&rec(3, &[("mid", "2"), ("name", "Rust"), ("slug", "rust"), ("type", "tag"), ("description", ""), ("count", "0"), ("order", "0"), ("parent", "0")]));
        data.extend_from_slice(&rec(4, &[("cid", "5"), ("mid", "1")]));
        data.extend_from_slice(&rec(4, &[("cid", "5"), ("mid", "2")]));
        let cm = |coid: &'static str, author: &'static str, ip: &'static str, text: &'static str, ctype: &'static str, status: &'static str, parent: &'static str, mail: &'static str, agent: &'static str| -> Vec<(&'static str, &'static str)> {
            vec![
                ("coid", coid), ("cid", "5"), ("created", "1600000500"), ("author", author), ("authorId", "0"), ("ownerId", "1"),
                ("mail", mail), ("url", ""), ("ip", ip), ("agent", agent), ("text", text), ("type", ctype), ("status", status), ("parent", parent),
            ]
        };
        data.extend_from_slice(&rec(2, &cm("9", "访客甲", "198.51.100.7", "顶楼", "comment", "approved", "0", "a@example.com", "UA1")));
        data.extend_from_slice(&rec(2, &cm("10", "访客乙", "198.51.100.8", "跟帖", "comment", "waiting", "9", "", "UA2")));
        data.extend_from_slice(&rec(2, &cm("11", "ping", "198.51.100.9", "trackback", "trackback", "approved", "0", "", "UA3")));
        data.extend_from_slice(b"%TYPECHO_BACKUP_0001%");
        let b = parse_typecho_dat(&data).unwrap();
        assert_eq!(b.source, "typecho-dat");
        assert_eq!(b.contents.len(), 3);
        assert_eq!(b.ignored_contents, 1);
        assert_eq!(b.contents[0].source_id, 5);
        assert_eq!(b.contents[0].kind, "post");
        assert_eq!(b.contents[0].title, "Typecho 文章");
        assert_eq!(b.contents[0].slug, "tc-post");
        assert_eq!(b.contents[0].text, "## 你好\n\n正文");
        assert!(!b.contents[0].text.contains("<!--markdown-->"), "Markdown 标记应已剥离");
        assert_eq!(b.contents[0].status, "publish");
        assert_eq!(b.contents[0].categories, vec!["分类二".to_string()]);
        assert_eq!(b.contents[0].tags, vec!["Rust".to_string()]);
        assert_eq!(b.contents[1].kind, "page");
        assert!(b.contents[1].text.contains("## 页面标题"), "HTML 标题未转换：{}", b.contents[1].text);
        assert!(b.contents[1].text.contains("页面 **内容**"), "HTML 行内标记未转换：{}", b.contents[1].text);
        assert!(!b.contents[1].text.contains("<h2>"), "HTML 标签残留：{}", b.contents[1].text);
        assert_eq!(b.contents[2].status, "draft");
        assert!(b.contents[2].text.contains("未完成"), "草稿正文丢失：{}", b.contents[2].text);
        assert!(!b.contents[2].text.contains("<p>"), "草稿 HTML 标签残留：{}", b.contents[2].text);
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.ignored_comments, 1);
        assert_eq!(b.comments[0].text, "顶楼");
        assert_eq!(b.comments[0].ip_prefix, "198.51");
        assert_eq!(b.comments[1].parent_source_id, 9);
        assert_eq!(b.comments[1].status, "waiting");
        // 头尾不匹配应报错
        let mut bad = data.clone();
        bad[20] = b'9';
        assert!(parse_typecho_dat(&bad).is_err());
    }

    #[test]
    fn typecho_content_text_strips_marker_and_converts_html() {
        // Markdown 标记独占首行：剥掉标记与紧随的换行，正文原样保留
        assert_eq!(typecho_content_text("<!--markdown-->\n# 标题\n\n正文"), "# 标题\n\n正文");
        assert_eq!(typecho_content_text("<!--markdown-->\r\n\r\n- 甲\n- 乙"), "- 甲\n- 乙");
        assert_eq!(typecho_content_text("<!--markdown-->\n\n\n# 空行之后"), "# 空行之后");
        // 标记与正文同一行：只去掉紧跟的空白
        assert_eq!(typecho_content_text("<!--markdown--> **加粗** 正文"), "**加粗** 正文");
        // BOM / 前置空行
        assert_eq!(typecho_content_text("\u{FEFF}<!--markdown-->\n正文"), "正文");
        assert_eq!(typecho_content_text("\n<!--markdown-->\n正文"), "正文");
        // 标记独占一行时保留后续 Markdown 缩进（开头缩进代码块）
        assert_eq!(typecho_content_text("<!--markdown-->\n    code()\n\n说明"), "    code()\n\n说明");
        // 无标记：按 HTML 转 Markdown
        let md = typecho_content_text("<h2>小标题</h2><p>段落 <strong>加粗</strong> <a href=\"https://example.com\">链接</a></p>");
        for needle in ["## 小标题", "段落 **加粗**", "[链接](https://example.com)"] {
            assert!(md.contains(needle), "HTML → Markdown 缺少 {needle}：\n{md}");
        }
        assert!(!md.contains("<h2>") && !md.contains("<a href"), "HTML 标签残留：\n{md}");
        // 无标记的老纯文本：按纯文本保留
        assert_eq!(typecho_content_text("普通文字"), "普通文字");
    }

    #[test]
    fn markdown_front_matter_and_body_parse() {
        let md = "---\ntitle: \"我的文章\"\ndate: 2024-05-06 07:08:09\nslug: my-post\ntags: [Rust, 随笔]\ncategories:\n  - 生活\n  - 记录\ndraft: false\n---\n\n# 正文标题\n\n这是正文，`code` 与 [链接](https://example.com)。\n";
        let mut b = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b, md, "fallback-name", None, utc()).unwrap();
        let c = &b.contents[0];
        assert_eq!(c.title, "我的文章");
        assert_eq!(c.slug, "my-post");
        assert_eq!(c.status, "publish");
        assert_eq!(c.tags, vec!["Rust".to_string(), "随笔".to_string()]);
        assert_eq!(c.categories, vec!["生活".to_string(), "记录".to_string()]);
        assert!(c.text.starts_with("# 正文标题"), "FM 未剥离：{}", c.text);
        assert_eq!(c.created_at, 1714979289); // 2024-05-06 07:08:09 UTC
        // 无 front-matter：取首个 # 标题、draft 关键字与文件名回退
        let mut b2 = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b2, "# 另一个标题\n\n内容", "file-stem", None, utc()).unwrap();
        assert_eq!(b2.contents[0].title, "另一个标题");
        assert_eq!(b2.contents[0].status, "publish");
        let mut b3 = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b3, "---\ndraft: true\n---\n没有标题的文本", "notes-1", Some(1700000000), utc()).unwrap();
        assert_eq!(b3.contents[0].title, "notes 1");
        assert_eq!(b3.contents[0].status, "draft");
        assert_eq!(b3.contents[0].created_at, 1700000000);
    }

    #[test]
    fn html_to_markdown_handles_common_wordpress_markup() {
        let html = "<p>段落 <em>斜</em> <code>a &lt; b</code></p><ol><li>第一</li><li>第二<ul><li>子项</li></ul></li></ol><script>alert(1)</script><p>结束<br>换行</p>";
        let md = html_to_markdown(html);
        for needle in ["段落 *斜* `a < b`", "1. 第一", "2. 第二", "  - 子项", "结束", "换行"] {
            assert!(md.contains(needle), "缺少 {needle}：\n{md}");
        }
        assert!(!md.contains("alert(1)"), "script 应被剔除：\n{md}");
        assert_eq!(html_to_text("<p>沙发 &amp; 支持</p>"), "沙发 & 支持");
    }
}
