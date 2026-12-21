//! Pagella 渲染核心（§14）。
//!
//! 管线：pulldown-cmark（tables/footnotes/strikethrough/tasklists/heading attributes）
//! → 标题锚点 id + TOC(h2/h3) → syntect 高亮（InspiredGitHub，按 sha256(代码+语言+主题)
//! 缓存上限 1000）→ 图片后处理（lazy/decoding、首图 fetchpriority=high）
//! → ammonia 白名单。渲染只在写路径发生。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;
pub(crate) use pagella_core::util::{sha256_hex, slugify_anchor, take_chars};
use pagella_core::version::RENDERER_VERSION;

/// 代码高亮主题（与 html_hash 计算口径一致）。
pub const HIGHLIGHT_THEME: &str = "InspiredGitHub";

/// 目录条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TocItem {
    pub level: u8,
    pub id: String,
    pub text: String,
}

/// 渲染结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rendered {
    pub html: String,
    pub toc: Vec<TocItem>,
    pub excerpt: String,
}

mod ext;

pub use ext::{
    extract_sections, RenderHooks, MAX_SHORTCODES_PER_DOC, MAX_SHORTCODE_DEPTH,
    chunk_story, unwrap_story,
};

fn syntax_set() -> &'static SyntaxSet {
    static S: OnceLock<SyntaxSet> = OnceLock::new();
    S.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn highlight_theme() -> &'static Theme {
    static T: OnceLock<Theme> = OnceLock::new();
    T.get_or_init(|| {
        let ts = ThemeSet::load_defaults();
        // 主题集为空时回退到空 Theme（Palette 全 None、高亮走默认前景色），不要 panic（审计 #5）：
        // syntect 自带主题理应非空，但空集不应让整个渲染任务崩溃。
        ts.themes
            .get(HIGHLIGHT_THEME)
            .cloned()
            .or_else(|| ts.themes.values().next().cloned())
            .unwrap_or_default()
    })
}

fn hl_cache() -> &'static Mutex<HashMap<String, String>> {
    static C: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    comment: Option<Color>,
    string: Option<Color>,
    keyword: Option<Color>,
    number: Option<Color>,
    function: Option<Color>,
    typ: Option<Color>,
    variable: Option<Color>,
}

fn build_palette(theme: &Theme) -> Palette {
    let find = |keys: &[&str]| -> Option<Color> {
        for key in keys {
            for item in &theme.scopes {
                let s = format!("{:?}", item.scope);
                if s.contains(key) {
                    if let Some(c) = item.style.foreground {
                        return Some(c);
                    }
                }
            }
        }
        None
    };
    Palette {
        comment: find(&["comment"]),
        string: find(&["string"]),
        keyword: find(&["keyword", "storage.modifier"]),
        number: find(&["constant.numeric", "constant.language", "constant.character"]),
        function: find(&["entity.name.function", "support.function"]),
        typ: find(&["entity.name.type", "entity.name.class", "support.type", "storage.type"]),
        variable: find(&["variable"]),
    }
}

/// 纸墨 v2 语法高亮口径（规格书 §27）：五类 `.tok-k/s/n/f/c` + 继承色 `.tok-p`。
/// type 归入关键字族（tok-k），variable 与 plain 继承正文墨色（tok-p）。
fn classify(fg: Color, p: &Palette) -> &'static str {
    if p.comment == Some(fg) {
        "tok-c"
    } else if p.string == Some(fg) {
        "tok-s"
    } else if p.keyword == Some(fg) || p.typ == Some(fg) {
        "tok-k"
    } else if p.number == Some(fg) {
        "tok-n"
    } else if p.function == Some(fg) {
        "tok-f"
    } else if p.variable == Some(fg) {
        "tok-p"
    } else {
        "tok-p"
    }
}

/// 仅高亮代码体（返回 `<code>` 内的 span 序列）；未知语言返回 `None`。
fn highlight_inner(code: &str, lang: &str) -> Option<String> {
    if lang.is_empty() {
        return None;
    }
    let ss = syntax_set();
    let syntax = ss
        .find_syntax_by_token(lang)
        .or_else(|| ss.find_syntax_by_extension(lang))?;
    let theme = highlight_theme();
    let pal = build_palette(theme);
    let mut h = HighlightLines::new(syntax, theme);
    let mut out = String::with_capacity(code.len() * 2);
    for line in LinesWithEndings::from(code) {
        let ranges = h.highlight_line(line, ss).ok()?;
        for (style, text) in ranges {
            let cls = classify(style.foreground, &pal);
            out.push_str("<span class=\"");
            out.push_str(cls);
            out.push_str("\">");
            out.push_str(&escape_html(text));
            out.push_str("</span>");
        }
    }
    Some(out)
}

pub(crate) fn highlight_cached(code: &str, lang: &str) -> Option<String> {
    let key = sha256_hex(format!("{code}\u{0}{lang}\u{0}{HIGHLIGHT_THEME}").as_bytes());
    {
        let guard = hl_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = guard.get(&key) {
            return Some(v.clone());
        }
    }
    let spans = highlight_inner(code, lang)?;
    let mut guard = hl_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 1000 {
        guard.clear();
    }
    guard.insert(key, spans.clone());
    Some(spans)
}

/// HTML 转义（& < > " '）。
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn escape_attr(s: &str) -> String {
    escape_html(s)
}

/// 反转义 `escape_html` 产生的实体（以及常见数字实体）。
pub fn unescape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'&' {
            // 12 字节窗口可能落在多字节字符中间：回退到合法字符边界再切片
            let mut win_end = s.len().min(i + 12);
            while win_end > i && !s.is_char_boundary(win_end) {
                win_end -= 1;
            }
            if let Some(semi) = s[i..win_end].find(';') {
                let ent = &s[i + 1..i + semi];
                let rep: Option<char> = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" | "#x27" | "#X27" => Some('\''),
                    "nbsp" => Some(' '),
                    _ => {
                        if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                        } else if let Some(dec) = ent.strip_prefix('#') {
                            dec.parse::<u32>().ok().and_then(char::from_u32)
                        } else {
                            None
                        }
                    }
                };
                if let Some(c) = rep {
                    out.push(c);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap_or('&');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// 去掉所有标签（保留文本并反转义实体）。
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
            }
            continue;
        }
        if ch == '<' {
            in_tag = true;
            continue;
        }
        out.push(ch);
    }
    unescape_html(&out)
}

/// 过滤器的 `strip_html`：去标签、反转义、压缩空白。
pub fn strip_html(html: &str) -> String {
    collapse_ws(&strip_tags(html))
}

/// 从 HTML 取前 `n` 个字符作为摘要（截断时补 `…`）。
pub fn excerpt_from_html(html: &str, n: usize) -> String {
    let text = strip_html(html);
    let total = text.chars().count();
    if n == 0 {
        return String::new();
    }
    let mut out = take_chars(&text, n);
    if total > n {
        out.push('…');
    }
    out
}

/// 从 Markdown 源码取摘要（先转纯文本）。
pub fn excerpt_from_markdown(md: &str, n: usize) -> String {
    let text = collapse_ws(md);
    let total = text.chars().count();
    let mut out = take_chars(&text, n);
    if total > n {
        out.push('…');
    }
    out
}

pub(crate) fn extract_lang(open_tag: &str) -> String {
    // open_tag 形如 `<pre><code class="language-rust">` 或 `<pre><code class="foo language-rust">`
    if let Some(pos) = open_tag.find("class=\"") {
        let rest = &open_tag[pos + 7..];
        if let Some(end) = rest.find('"') {
            let cls = &rest[..end];
            for part in cls.split_whitespace() {
                if let Some(l) = part.strip_prefix("language-") {
                    return l.trim().to_ascii_lowercase();
                }
            }
        }
    }
    String::new()
}

thread_local! {
    static MEDIA_SIZE: std::cell::RefCell<Option<std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

/// 注入站内媒体尺寸查询（渲染期同步回调）：src（如 `/media/x.png`）→ (宽, 高)。
/// 由 web 层在渲染前设置，渲染完务必 `set` 回 None（见 `set_media_size` 的 RAII 约定说明）。
pub fn set_media_size(f: Option<std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync>>) {
    MEDIA_SIZE.with(|c| *c.borrow_mut() = f);
}

fn media_dims(src: &str) -> Option<(i64, i64)> {
    MEDIA_SIZE.with(|c| c.borrow().as_ref().and_then(|f| f(src)))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    // 形如 `src="..."` / `src='...'`（comrak 输出均为双引号，这里兼容单引号）
    let needle = format!("{name}=\"");
    if let Some(pos) = tag.find(&needle) {
        let rest = &tag[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            return Some(rest[..end].to_string());
        }
    }
    let needle2 = format!("{name}='");
    if let Some(pos) = tag.find(&needle2) {
        let rest = &tag[pos + needle2.len()..];
        if let Some(end) = rest.find('\'') {
            return Some(rest[..end].to_string());
        }
    }
    None
}

fn has_attr(tag: &str, name: &str) -> bool {
    // 属性名以空白或标签起始为界，避免 `data-width` 误判为 width
    let mut i = 0;
    let b = tag.as_bytes();
    while i < b.len() {
        if (b[i] == b' ' || b[i] == b'\t' || b[i] == b'\n') && tag[i + 1..].starts_with(name) {
            let after = i + 1 + name.len();
            if after >= b.len() || b[after] == b'=' || b[after] == b' ' || b[after] == b'>' || b[after] == b'/' {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub(crate) fn img_with_attrs(tag: &str, img_index: &mut usize) -> String {
    img_with_attrs_with(tag, img_index, None)
}

pub(crate) fn img_with_attrs_with<'a>(
    tag: &'a str,
    img_index: &mut usize,
    media_size: Option<&dyn Fn(&str) -> Option<(i64, i64)>>,
) -> String {
    let first = *img_index == 0;
    *img_index += 1;
    // 借鉴 Sukka 博客图片组件（宽高比盒子 + 等比占位）：站内媒体图若缺宽高，
    // 按 src 查媒体库尺寸补上 width/height，浏览器据此算 aspect-ratio，
    // 图片到达前就预留高度，避免 Layout Shift（CLS）。外链图保持原样。
    let dims = {
        let from_param = media_size.and_then(|f| {
            let src = extract_attr(tag, "src")?;
            let clean = src.split(['?', '#']).next().unwrap_or("");
            f(clean)
        });
        from_param.or_else(|| {
            let src = extract_attr(tag, "src")?;
            let clean = src.split(['?', '#']).next().unwrap_or("");
            media_dims(clean)
        })
    };
    if let Some((w, h)) = dims {
        if w > 0 && h > 0 && !has_attr(tag, "width") && !has_attr(tag, "height") {
            let (head, tail) = if let Some(stripped) = tag.strip_suffix("/>") {
                (stripped, "/>")
            } else if let Some(stripped) = tag.strip_suffix('>') {
                (stripped, ">")
            } else {
                (tag, "")
            };
            let mut out = String::with_capacity(tag.len() + 96);
            out.push_str(head.trim_end());
            out.push_str(&format!(" width=\"{w}\" height=\"{h}\" loading=\"lazy\" decoding=\"async\""));
            if first {
                out.push_str(" fetchpriority=\"high\"");
            }
            out.push(' ');
            out.push_str(tail);
            return out;
        }
    }
    let (head, tail) = if let Some(stripped) = tag.strip_suffix("/>") {
        (stripped, "/>")
    } else if let Some(stripped) = tag.strip_suffix('>') {
        (stripped, ">")
    } else {
        (tag, "")
    };
    let mut out = String::with_capacity(tag.len() + 64);
    out.push_str(head.trim_end());
    out.push_str(" loading=\"lazy\" decoding=\"async\"");
    if first {
        out.push_str(" fetchpriority=\"high\"");
    }
    out.push(' ');
    out.push_str(tail);
    out
}

pub(crate) fn rewrite_imgs(html: &str, img_index: &mut usize) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < html.len() {
        if html[i..].starts_with("<img ") {
            if let Some(rel) = html[i..].find('>') {
                let tag = &html[i..i + rel + 1];
                out.push_str(&img_with_attrs(tag, img_index));
                i += rel + 1;
                continue;
            }
        }
        let Some(ch) = html[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn post_process(raw: &str) -> (String, Vec<TocItem>) {
    let mut out = String::with_capacity(raw.len() + 256);
    let mut toc: Vec<TocItem> = Vec::new();
    let mut heading_counts: HashMap<String, usize> = HashMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut img_counts = 0usize;
    while i < raw.len() {
        // 1) 代码块：<pre><code ...>...</code></pre>
        if raw[i..].starts_with("<pre><code") {
            // 开标签是 `<pre><code ...>`，需找到 `<code` 之后的 `>`，不能停在 `<pre>` 的 `>`
            let code_at = i + "<pre><code".len();
            let code_scan = code_at.min(raw.len());
            if let Some(gt) = raw[code_scan..].find('>') {
                let open_end = code_scan + gt + 1;
                let open_tag = &raw[i..open_end];
                if let Some(close_rel) = raw[open_end..].find("</code></pre>") {
                    let lang = extract_lang(open_tag);
                    let inner = &raw[open_end..open_end + close_rel];
                    let code = unescape_html(inner);
                    let code = code.strip_suffix('\n').unwrap_or(&code);
                    let html = match highlight_cached(code, &lang) {
                        Some(spans) => format!(
                            "<pre class=\"code\"><code class=\"language-{}\">{}</code></pre>",
                            escape_attr(&lang),
                            spans
                        ),
                        None => format!("<pre class=\"code\"><code>{}</code></pre>", escape_html(code)),
                    };
                    out.push_str(&html);
                    i = open_end + close_rel + "</code></pre>".len();
                    continue;
                }
            }
        }
        // 2) 标题：<hN>...</hN> → 注入锚点 + 收集 TOC
        if bytes[i] == b'<' && i + 3 < bytes.len() && bytes[i + 1] == b'h' {
            let lvl_byte = bytes[i + 2];
            if (b'1'..=b'6').contains(&lvl_byte) && bytes[i + 3] == b'>' {
                let lvl = lvl_byte - b'0';
                let start = i + 4;
                let close = format!("</h{lvl}>");
                if let Some(rel) = raw[start..].find(&close) {
                    let inner = &raw[start..start + rel];
                    let mut sub_imgs = 0usize;
                    let inner2 = rewrite_imgs(inner, &mut sub_imgs);
                    img_counts += sub_imgs;
                    let text = collapse_ws(&strip_tags(&inner2));
                    let base = slugify_anchor(&text);
                    let base = if base.is_empty() {
                        format!("section-{}", toc.len() + 1)
                    } else {
                        base
                    };
                    let cnt = heading_counts.entry(base.clone()).or_insert(0);
                    *cnt += 1;
                    let id = if *cnt == 1 {
                        base.clone()
                    } else {
                        format!("{base}-{}", *cnt)
                    };
                    out.push_str(&format!("<h{lvl} id=\"{}\">", escape_attr(&id)));
                    out.push_str(&inner2);
                    out.push_str(&close);
                    if lvl == 2 || lvl == 3 {
                        toc.push(TocItem {
                            level: lvl,
                            id,
                            text,
                        });
                    }
                    i = start + rel + close.len();
                    continue;
                }
            }
        }
        // 3) 图片
        if raw[i..].starts_with("<img ") {
            if let Some(rel) = raw[i..].find('>') {
                out.push_str(&img_with_attrs(&raw[i..i + rel + 1], &mut img_counts));
                i += rel + 1;
                continue;
            }
        }
        let Some(ch) = raw[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, toc)
}

fn allowed_tags() -> HashSet<&'static str> {
    [
        "a", "p", "br", "hr", "strong", "em", "blockquote", "ul", "ol", "li", "h1", "h2", "h3", "h4",
        "h5", "h6", "pre", "code", "span", "div", "table", "thead", "tbody", "tr", "th", "td", "del",
        "ins", "mark", "sup", "sub", "figure", "figcaption", "button", "img",
        "details", "summary", "video", "source", "track", "iframe",
    ]
    .into_iter()
    .collect()
}

fn hset(items: &'static [&'static str]) -> std::collections::HashSet<&'static str> {
    items.iter().copied().collect()
}

/// ammonia 白名单清洗（§14）。
pub fn sanitize(html: &str) -> String {
    let mut b = ammonia::Builder::default();
    b.tags(allowed_tags());
    // 注意：一旦使用 allowed_classes，class 不能出现在 generic_attributes 中（ammonia 断言）
    b.generic_attributes(hset(&["id", "title"]));
    // ammonia 要求 link_rel 先于给 a 追加属性，且 rel 不能出现在 a 的属性集合里
    b.link_rel(Some("nofollow noopener"));
    b.add_tag_attributes("a", hset(&["href", "title", "id", "target"]));
    b.add_tag_attributes(
        "img",
        hset(&[
            "src",
            "srcset",
            "sizes",
            "width",
            "height",
            "loading",
            "decoding",
            "alt",
            "fetchpriority",
        ]),
    );
    b.add_tag_attributes("button", hset(&["type", "data-code-copy"]));
    b.add_tag_attributes("details", hset(&["open"]));
    b.add_tag_attributes(
        "video",
        hset(&["src", "poster", "controls", "preload", "playsinline", "width", "height", "loop", "muted", "crossorigin"]),
    );
    b.add_tag_attributes("source", hset(&["src", "type", "media"]));
    b.add_tag_attributes("track", hset(&["src", "kind", "srclang", "label", "default"]));
    b.add_tag_attributes(
        "iframe",
        hset(&["src", "title", "width", "height", "loading", "allowfullscreen", "allow", "referrerpolicy", "frameborder"]),
    );
    b.add_tag_attributes("th", hset(&["align"]));
    b.add_tag_attributes("td", hset(&["align"]));
    b.add_tag_attributes("ol", hset(&["start"]));
    // 允许的 class：纸墨高亮 tok-*（旧文章仍带 hl-*，一并放行）、代码块 language-*（动态扫描）、插件 code-block / code-copy
    b.add_allowed_classes("pre", hset(&["code"]));
    let hl_classes = hset(&[
        "tok-k",
        "tok-s",
        "tok-n",
        "tok-f",
        "tok-c",
        "tok-p",
        "hl-comment",
        "hl-string",
        "hl-keyword",
        "hl-number",
        "hl-function",
        "hl-type",
        "hl-variable",
        "hl-plain",
    ]);
    b.add_allowed_classes("span", hl_classes.clone());
    b.add_allowed_classes("code", hl_classes);
    b.add_allowed_classes(
        "div",
        hset(&[
            "code-block", "code-toolbar",
            "callout", "callout-tip", "callout-warn", "callout-danger", "callout-info", "callout-note",
            "callout-title", "callout-body", "details-body", "video-embed", "story",
        ]),
    );
    b.add_allowed_classes("details", hset(&["details"]));
    b.add_allowed_classes("figure", hset(&["figure"]));
    b.add_allowed_classes("button", hset(&["code-copy"]));
    let mut langs: HashSet<&str> = HashSet::new();
    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find("class=\"") {
        let cstart = search_from + rel + 7;
        let Some(q) = html[cstart..].find('"') else { break };
        let cls = &html[cstart..cstart + q];
        if cls.starts_with("language-") && cls.len() <= 40 {
            langs.insert(cls);
        }
        search_from = cstart + q;
        if search_from >= html.len() {
            break;
        }
    }
    if !langs.is_empty() {
        b.add_allowed_classes("code", langs);
    }
    b.strip_comments(true);
    b.clean(html).to_string()
}

/// 完整 Markdown 渲染（不含插件过滤）。
pub fn render_markdown(md: &str) -> Rendered {
    let (html, toc, excerpt, _, _) = ext::finish_render(md, &RenderHooks::default());
    Rendered { html: ext::chunk_story(&html), toc, excerpt }
}

/// 带短代码/渲染钩子/内部引用的 Markdown 渲染（写路径使用）。
/// 返回 `(渲染结果, 告警, 被引用的内容 id 列表)`。
pub fn render_markdown_hooked(
    md: &str,
    hooks: &RenderHooks,
) -> (Rendered, Vec<String>, Vec<(i64, String)>) {
    let (html, toc, excerpt, warnings, links) = ext::finish_render(md, hooks);
    (Rendered { html: ext::chunk_story(&html), toc, excerpt }, warnings, links)
}

/// 带 `filter.content` 插件过滤的 Markdown 渲染（插件在 ammonia 之后执行，输出**再过一次**
/// `sanitize()` 才入库，审计 #6）。强制二次清洗的兼容影响：插件输出里的 `<script>`、事件
/// 属性、非白名单标签/属性会被剥掉（与正文清洗同口径，含高亮 `language-*`/`tok-*` class）；
/// 需要原始 HTML 直通的插件须另走未来的 `filter.raw_html` capability（本次不做开口子，
/// 放行口在 content_write/plugin 侧，不在本函数）。摘要从清洗后 HTML 重算。
pub fn render_markdown_with<F>(md: &str, content_filter: F) -> Rendered
where
    F: FnOnce(&str) -> String,
{
    let mut r = render_markdown(md);
    let filtered = content_filter(&r.html);
    r.html = sanitize(&filtered);
    r.excerpt = excerpt_from_html(&r.html, 150);
    r
}

/// `html_hash = sha256(text + RENDERER_VERSION + 高亮主题 + 启用的 filter.content 插件 id 列表)`。
pub fn html_hash(text: &str, plugin_ids: &[String]) -> String {
    let mut buf = String::with_capacity(text.len() + 64);
    buf.push_str(text);
    buf.push_str(RENDERER_VERSION);
    buf.push_str(HIGHLIGHT_THEME);
    buf.push_str(&plugin_ids.join(","));
    let mut hasher = Sha256::new();
    hasher.update(buf.as_bytes());
    hex::encode(hasher.finalize())
}

/// 静态高亮 CSS（默认主题 `paper.css` 已内置同口径规则；此处供无主题 CSS 的场景兜底）。
pub fn highlight_css() -> String {
    let theme = highlight_theme();
    let pal = build_palette(theme);
    let fg = |c: Option<Color>, fallback: &str| -> String {
        match c {
            Some(col) => format!("rgb({},{},{})", col.r, col.g, col.b),
            None => fallback.to_string(),
        }
    };
    let base = theme
        .settings
        .foreground
        .map(|c| format!("rgb({},{},{})", c.r, c.g, c.b))
        .unwrap_or_else(|| "#24292e".to_string());
    format!(
        ".tok-c,.hl-comment{{color:{}}} .tok-s,.hl-string{{color:{}}} .tok-k,.hl-keyword,.hl-type{{color:{}}} .tok-n,.hl-number{{color:{}}} .tok-f,.hl-function{{color:{}}} .tok-p,.hl-variable,.hl-plain{{color:{}}}",
        fg(pal.comment, "#6a737d"),
        fg(pal.string, "#032f62"),
        fg(pal.keyword, "#d73a49"),
        fg(pal.number, "#005cc5"),
        fg(pal.function, "#6f42c1"),
        base
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_anchor_dedupe_and_toc() {
        let r = render_markdown("# A\n\n## Hello World\n\n## Hello World\n");
        assert!(r.html.contains("<h2 id=\"hello-world\">"));
        assert!(r.html.contains("<h2 id=\"hello-world-2\">"));
        assert_eq!(r.toc.len(), 2);
        assert_eq!(r.toc[0].id, "hello-world");
    }

    #[test]
    fn code_block_highlighted_and_escaped() {
        let r = render_markdown("```rust\nfn main() { println!(\"<hi>\"); }\n```\n");
        assert!(r.html.contains("<pre class=\"code\"><code class=\"language-rust\">"));
        assert!(r.html.contains("tok-k"));
        assert!(!r.html.contains("<hi>"));
    }

    #[test]
    fn script_tag_is_stripped() {
        let r = render_markdown("hello <script>alert(1)</script> world\n");
        assert!(!r.html.contains("<script"));
        assert!(r.html.contains("hello"));
    }

    #[test]
    fn filter_output_is_re_sanitized() {
        // 审计 #6：filter.content 输出再过 sanitize——script/事件属性/危险 href 被剥，
        // 白名单内标签与高亮 class 保留，摘要从清洗后重算。
        let r = render_markdown_with("# 标题\n\nhello\n", |html| {
            format!(
                "{html}<script>alert(1)</script><p onclick=\"evil()\">点我</p><a href=\"javascript:alert(1)\">x</a><span class=\"tok-k\">kw</span>"
            )
        });
        assert!(!r.html.contains("<script"), "script 应被剥：{}", r.html);
        assert!(!r.html.contains("onclick"), "事件属性应被剥：{}", r.html);
        assert!(!r.html.contains("javascript:"), "危险 href 应被剥：{}", r.html);
        assert!(r.html.contains("tok-k"), "高亮 class 应保留：{}", r.html);
        assert!(r.html.contains("点我"));
        assert!(!r.excerpt.contains("alert"), "摘要应从清洗后 HTML 重算：{}", r.excerpt);
        assert!(r.excerpt.contains("标题"));
    }

    #[test]
    fn image_gets_media_dimensions_when_known() {
        set_media_size(Some(std::sync::Arc::new(|src: &str| {
            if src == "/media/a.png" { Some((1200, 630)) } else { None }
        })));
        let r = render_markdown("![a](/media/a.png)\n\n![b](/media/b.png)\n");
        set_media_size(None);
        assert!(r.html.contains("width=\"1200\" height=\"630\""), "{}", r.html);
        assert_eq!(r.html.matches("width=").count(), 1, "{}", r.html);
    }

    #[test]
    fn story_chunking_wraps_h2_sections() {
        let r = render_markdown("# T\n\nintro\n\n## A\n\naaa\n\n## B\n\nbbb\n");
        assert_eq!(r.html.matches("<div class=\"story\">").count(), 2, "{}", r.html);
        assert!(r.html.contains("intro"), "{}", r.html);
    }

    #[test]
    fn story_chunking_is_idempotent() {
        let r = render_markdown("intro\n\n## A\n\naaa\n\n## B\n\nbbb\n");
        let again = chunk_story(&r.html);
        assert_eq!(r.html, again, "re-chunk 不应改变已分块 HTML");
        assert_eq!(again.matches("<div class=\"story\">").count(), 2, "{}", again);
        assert_eq!(
            again.matches("<div").count(),
            again.matches("</div>").count(),
            "div 开闭必须配平: {}", again
        );
    }

    #[test]
    fn image_gets_lazy_and_first_high_priority() {
        let r = render_markdown("![a](/media/a.png)\n\n![b](/media/b.png)\n");
        let first = r.html.find("fetchpriority=\"high\"").unwrap();
        let second = r.html.rfind("fetchpriority=\"high\"").unwrap();
        assert_eq!(first, second);
        assert_eq!(r.html.matches("loading=\"lazy\"").count(), 2);
        assert_eq!(r.html.matches("decoding=\"async\"").count(), 2);
    }

    #[test]
    fn html_hash_depends_on_plugins() {
        let a = html_hash("x", &[]);
        let b = html_hash("x", &["code-copy".to_string()]);
        assert_ne!(a, b);
    }

    #[test]
    fn excerpt_plain_text() {
        let r = render_markdown("**hello** `code` <b>x</b>\n");
        assert!(r.excerpt.starts_with("hello code"));
    }

    #[test]
    fn unescape_does_not_panic_on_multibyte_after_amp() {
        // 回归测试（压测 P0-1）：`&` 后 +12 字节窗口原本会落在多字节字符内部导致
        // `&s[i..i+12]` 切片 panic。以下输入在修复前会直接让进程 abort。
        let s = "甲& 引号测试文本内容，后续还有更多文字。";
        let out = unescape_html(s);
        assert_eq!(out, s);

        // 各种偏移逐一扫，确保 `&` 位置任意时都不 panic 且结果等于原串。
        for k in 0..16 {
            let mut probe = String::new();
            for _ in 0..k {
                probe.push('a');
            }
            probe.push('&');
            probe.push_str("中文引号测试内容；末尾&amp;");
            let got = unescape_html(&probe);
            assert!(got.starts_with(&probe[..k + 1]));
            assert!(got.ends_with("末尾&"));
        }
    }

    #[test]
    fn unescape_decodes_common_entities() {
        assert_eq!(
            unescape_html("a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39; &#x4e2d; &nbsp;f"),
            "a & b <c> \"d\" 'e' 中  f"
        );
        // 不完整实体原样保留
        assert_eq!(unescape_html("x && y &unknown; z"), "x && y &unknown; z");
    }

    #[test]
    fn excerpt_from_html_handles_chinese_and_entities() {
        let html = "<p>第一段 &amp; 第二段</p><p>更多内容……</p>";
        assert_eq!(excerpt_from_html(html, 4), "第一段 …");
        // 块级标签直接剔除（不补空格），沿用 0.6.3 的既有口径
        assert_eq!(strip_html(html), "第一段 & 第二段更多内容……");
    }

    #[test]
    fn hugo_shortcodes_builtin_and_fence() {
        let md = "## 第一节\n\n{{< callout type=\"tip\" >}}你好短代码{{< /callout >}}\n\n```\n{{< callout >}}代码块不展开{{< /callout >}}\n```\n";
        let r = render_markdown(md);
        assert!(r.html.contains("callout callout-tip"), "html={}", r.html);
        assert!(r.html.contains("你好短代码"));
        assert!(r.html.contains("{{&lt; callout &gt;}}"), "html={}", r.html);
        assert!(r.html.contains("id=\"第一节\""), "html={}", r.html);
    }

    #[test]
    fn hugo_ref_resolves_inside_markdown() {
        use std::collections::HashMap;
        use crate::ext::RenderHooks;
        let mut map: HashMap<String, (i64, String)> = HashMap::new();
        map.insert("target-slug".to_string(), (7, "/target-slug/".to_string()));
        let f = |k: &str| -> Option<(i64, String)> { map.get(k.trim()).cloned() };
        let hooks = RenderHooks { resolve_ref: Some(&f), ..RenderHooks::default() };
        let (r, warns, links) = render_markdown_hooked("[去目标](ref:target-slug)\n", &hooks);
        assert!(r.html.contains("href=\"/target-slug/\""), "html={}", r.html);
        assert!(links.iter().any(|(id, raw)| *id == 7 && (raw == "target-slug" || raw == "ref:target-slug")), "links={:?}", links);
        assert!(warns.is_empty(), "warns={:?}", warns);
    }

    #[test]
    fn hugo_missing_ref_marks_and_warns() {
        use crate::ext::RenderHooks;
        let f = |_k: &str| -> Option<(i64, String)> { None };
        let hooks = RenderHooks { resolve_ref: Some(&f), ..RenderHooks::default() };
        let (r, warns, links) = render_markdown_hooked("[坏链](ref:nope)\n", &hooks);
        assert!(r.html.contains("missing-ref"), "html={}", r.html);
        assert_eq!(links.len(), 0);
        assert_eq!(warns.len(), 1, "warns={:?}", warns);
    }

    #[test]
    fn hugo_render_hooks_image_and_link() {
        use std::cell::Cell;
        use crate::ext::RenderHooks;
        let seen = std::rc::Rc::new(Cell::new(0u32));
        let seen2 = seen.clone();
        let hf = move |kind: &str, _ctx: &serde_json::Map<String, serde_json::Value>| -> Option<String> {
            if kind == "image" {
                let n = seen2.get() + 1;
                seen2.set(n);
                return Some(format!("<img alt=\"hooked-{n}\" src=\"/x.png\">"));
            }
            if kind == "link" {
                return Some("<a title=\"hooked-link\" href=\"/y/\">y</a>".to_string());
            }
            None
        };
        let hooks = RenderHooks { hook: Some(&hf), ..RenderHooks::default() };
        let (r, _w, _l) = render_markdown_hooked("![a](/a.png)\n\n[y](/y/)\n", &hooks);
        assert_eq!(seen.get(), 1);
        assert!(r.html.contains("hooked-1"), "html={}", r.html);
        assert!(r.html.contains("hooked-link"), "html={}", r.html);
    }

    #[test]
    fn hugo_extract_sections_and_links() {
        let r = render_markdown("## 第一节\n\n甲正文\n\n### 小节\n\n乙正文\n\n## 第二节\n\n丙正文\n");
        let secs = crate::extract_sections(&r.html);
        assert_eq!(secs.len(), 3, "secs={:?}", secs);
        assert_eq!(secs[0].0, "第一节");
        assert!(secs[0].3.contains("甲正文"));
        assert!(secs[1].2 == "小节");
        assert!(secs[2].3.contains("丙正文"));
    }
}
