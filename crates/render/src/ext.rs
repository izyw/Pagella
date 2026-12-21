//! 0.9：短代码（shortcodes）与渲染钩子（render hooks）扩展。
//!
//! - 短代码：`{{< name args >}}…{{< /name >}}`（输出原样 HTML）与 `{{% name %}}…{{% /name %}}`
//!   （输出按 Markdown 继续解析）。主题模板在 `shortcodes/<name>.html`，无同名模板时走内置
//!   组件：`ref/relref`、`callout`、`details`、`figure`、`video`、`youtube`、`param`。
//! - 渲染钩子：主题模板 `markup/render-<kind>.html`，存在即替代默认产出：
//!   `image` / `link`（事件流拦截）、`heading` / `codeblock` / `blockquote` / `table`（后处理拦截）。
//! - 内部引用：链接/图片目标 `ref:<id|slug>`、`relref:<slug>` 经回调解析为目标当前规范 URL。
//!
//! 所有扩展只在写路径执行（正文保存时），结果随 HTML 落库，运行时零开销。

use pulldown_cmark::{html, Event, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value};

use crate::{
    collapse_ws, escape_attr, escape_html, excerpt_from_html, slugify_anchor, strip_html,
    strip_tags, unescape_html, TocItem,
};

/// 单篇允许的短代码数量上限（防滥用与递归展开爆炸）。
pub const MAX_SHORTCODES_PER_DOC: usize = 200;
/// 短代码嵌套深度上限。
pub const MAX_SHORTCODE_DEPTH: u8 = 4;

/// 渲染扩展回调集合（生命期由调用方保证）。
pub struct RenderHooks<'a> {
    /// 基础上下文（合并进每次短代码/钩子模板，通常含 `site`、`page`、`post`、`fields`）。
    pub base: Value,
    /// 主题短代码模板：`(name, args, kwargs, inner, depth) -> Some(html)`；未命中返回 None 走内置。
    pub shortcode: Option<&'a dyn Fn(&str, &[String], &Map<String, Value>, &str, u8) -> Option<String>>,
    /// 渲染钩子模板：`(kind, ctx) -> Some(html)`；未命中返回 None 走默认产出。
    pub hook: Option<&'a dyn Fn(&str, &Map<String, Value>) -> Option<String>>,
    /// 内部引用解析：`raw`（`ref:` 之后的部分）→ `(目标内容 id, 目标规范 URL)`。
    pub resolve_ref: Option<&'a dyn Fn(&str) -> Option<(i64, String)>>,
    /// 媒体尺寸查询：src → (宽, 高)。显式经 hooks 传递，不依赖 thread-local
    ///（渲染跑在 async 请求协程里、跨 await 会换线程，thread-local 会取不到）。
    pub media_size: Option<&'a dyn Fn(&str) -> Option<(i64, i64)>>,
}

impl<'a> Default for RenderHooks<'a> {
    fn default() -> Self {
        RenderHooks { base: Value::Null, shortcode: None, hook: None, resolve_ref: None, media_size: None }
    }
}

impl<'a> RenderHooks<'a> {
    fn base_map(&self) -> Map<String, Value> {
        match &self.base {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        }
    }
}

pub(crate) struct HookOutcome {
    pub warnings: Vec<String>,
    pub links: Vec<(i64, String)>,
}

fn md_opts() -> Options {
    let mut opts = Options::empty();
    opts.insert(
        Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_SMART_PUNCTUATION,
    );
    opts
}

// ---------------------------------------------------------------------------
// 短代码扫描与展开
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct TagHead {
    name: String,
    args: Vec<String>,
    kwargs: Map<String, Value>,
}

/// 解析短代码标签内部（`name arg k=v "q"`）；引号内支持空格，`k="v"` 视为字符串关键字参数。
fn parse_tag_head(inner: &str) -> TagHead {
    let mut head = TagHead::default();
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in inner.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch.is_whitespace() {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                } else {
                    cur.push(ch);
                }
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for (idx, tok) in tokens.into_iter().enumerate() {
        if idx == 0 {
            head.name = tok.trim_start_matches('/').to_string();
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let k = k.trim().to_string();
            if !k.is_empty() {
                head.kwargs.insert(k, Value::String(v.trim().to_string()));
            }
        } else {
            head.args.push(tok);
        }
    }
    head
}

/// 从 `from` 起查找同一标记、同名短代码的闭合标签；返回 `(inner_end, after_close)`。
fn find_closing(md: &str, from: usize, name: &str, marker: char) -> Option<(usize, usize)> {
    let close_pat = format!("{{{{{} /", marker);
    let delim = if marker == '<' { ">}}" } else { "%}}" };
    let mut pos = from;
    while let Some(rel) = md[pos..].find("{{") {
        let start = pos + rel;
        let rest = &md[start..];
        if !rest.starts_with(&close_pat) {
            pos = start + 2;
            continue;
        }
        let Some(end_rel) = rest.find(delim) else { break };
        let after_open = &rest[3..end_rel];
        let h = parse_tag_head(after_open);
        let tag_end = start + end_rel + delim.len();
        if h.name == name {
            return Some((start, tag_end));
        }
        pos = tag_end;
    }
    None
}

/// 展开正文中的短代码（跳过围栏代码块与行内代码）。`depth` 为嵌套深度。
pub(crate) fn expand_shortcodes(
    md: &str,
    hooks: &RenderHooks,
    out: &mut HookOutcome,
    depth: u8,
) -> String {
    if depth > MAX_SHORTCODE_DEPTH || (!md.contains("{{<") && !md.contains("{{%")) {
        return md.to_string();
    }
    let mut out_s = String::with_capacity(md.len() + 64);
    let mut i = 0usize;
    let mut count = 0usize;
    let bytes = md.as_bytes();
    let mut in_fence: Option<char> = None;
    while i < md.len() {
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if at_line_start {
            // 围栏代码块：整行原样复制，开关围栏
            let line_end = md[i..].find('\n').map(|p| i + p + 1).unwrap_or(md.len());
            let line = &md[i..line_end];
            let trimmed = line.trim_start();
            let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
            if in_fence.is_some() {
                if is_fence {
                    in_fence = None;
                }
                out_s.push_str(line);
                i = line_end;
                continue;
            }
            if is_fence {
                in_fence = Some(trimmed.chars().next().unwrap_or('`'));
                out_s.push_str(line);
                i = line_end;
                continue;
            }
            // 普通行：不整行跳过，继续逐字符扫描短代码
        }
        // 行内代码：反引号成对包裹的内容原样保留
        if bytes[i] == b'`' {
            let mut n = 0usize;
            while i + n < md.len() && bytes[i + n] == b'`' {
                n += 1;
            }
            let run = &md[i..i + n];
            if let Some(rel) = md[i + n..].find(run) {
                let end = i + n + rel + n;
                out_s.push_str(&md[i..end]);
                i = end;
                continue;
            }
        }
        // 转义写法：{{</* ... */>}} → 字面 {{< ... >}}
        if md[i..].starts_with("{{</*") || md[i..].starts_with("{{%/*") {
            let marker = if md[i..].starts_with("{{</*") { '<' } else { '%' };
            let body_start = i + 5;
            let (close, open_lit, close_lit): (&str, &str, &str) = if marker == '<' {
                ("*/}}", "{{<", ">}}")
            } else {
                ("*/%}}", "{{%", "%}}")
            };
            if let Some(rel) = md[body_start..].find(close) {
                let body = &md[body_start..body_start + rel];
                out_s.push_str(open_lit);
                out_s.push_str(body.trim());
                out_s.push(' ');
                out_s.push_str(close_lit);
                i = body_start + rel + close.len();
                continue;
            }
        }
        let marker = if md[i..].starts_with("{{<") {
            Some('<')
        } else if md[i..].starts_with("{{%") {
            Some('%')
        } else {
            None
        };
        let Some(marker) = marker else {
            let ch = md[i..].chars().next().unwrap_or(' ');
            out_s.push(ch);
            i += ch.len_utf8();
            continue;
        };
        let delim = if marker == '<' { ">}}" } else { "%}}" };
        let body_start = i + 3;
        let Some(end_rel) = md[body_start..].find(delim) else {
            out_s.push_str(&md[i..]);
            break;
        };
        let tag_end = body_start + end_rel + delim.len();
        let head = parse_tag_head(&md[body_start..body_start + end_rel]);
        if head.name.is_empty() || md[body_start..body_start + end_rel].trim_start().starts_with('/') {
            // 孤立闭合标签 / 空标签：原样保留
            out_s.push_str(&md[i..tag_end]);
            i = tag_end;
            continue;
        }
        if count >= MAX_SHORTCODES_PER_DOC {
            out.warnings.push(format!("短代码数量超过上限 {MAX_SHORTCODES_PER_DOC}，后续按字面保留"));
            out_s.push_str(&md[i..]);
            break;
        }
        count += 1;
        // 成对闭合
        let closing = find_closing(md, tag_end, &head.name, marker);
        let (inner_raw, next_i) = match closing {
            Some((close_start, after_close)) => (&md[tag_end..close_start], after_close),
            None => ("", tag_end),
        };
        let inner = if inner_raw.is_empty() {
            String::new()
        } else {
            expand_shortcodes(inner_raw, hooks, out, depth + 1)
        };
        let rendered = if let Some(cb) = hooks.shortcode {
            cb(&head.name, &head.args, &head.kwargs, &inner, depth)
        } else {
            None
        }
        .or_else(|| builtin_shortcode(&head, &inner, hooks, out, depth));
        match rendered {
            Some(html_out) => {
                out_s.push_str(&html_out);
            }
            None => {
                // 未知短代码：整段按字面保留（不丢作者原文）
                out_s.push_str(&md[i..next_i]);
            }
        }
        i = next_i;
    }
    out_s
}

fn kw_str(kw: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = kw.get(*k).and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "yes" | "on" | "open"),
        Some(Value::Number(n)) => n.as_i64().map(|x| x != 0).unwrap_or(false),
        _ => false,
    }
}

/// 解析文本或 Markdown 为原始 HTML（用于短代码内部内容，不再跑后处理）。
fn inner_md_html(src: &str, hooks: &RenderHooks, out: &mut HookOutcome, depth: u8) -> String {
    if src.trim().is_empty() {
        return String::new();
    }
    if depth > MAX_SHORTCODE_DEPTH {
        return escape_html(src);
    }
    let expanded = expand_shortcodes(src, hooks, out, depth + 1);
    let parser = Parser::new_ext(&expanded, md_opts());
    let mut raw = String::new();
    html::push_html(&mut raw, parser);
    raw
}

fn resolve_ref_url(
    raw: &str,
    hooks: &RenderHooks,
    out: &mut HookOutcome,
) -> Option<String> {
    let key = raw.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(f) = hooks.resolve_ref {
        if let Some((id, url)) = f(key) {
            out.links.push((id, format!("ref:{key}")));
            return Some(url);
        }
    }
    out.warnings.push(format!("内部引用未找到：{key}"));
    None
}

fn builtin_shortcode(
    head: &TagHead,
    inner: &str,
    hooks: &RenderHooks,
    out: &mut HookOutcome,
    depth: u8,
) -> Option<String> {
    let args = &head.args;
    let kw = &head.kwargs;
    let arg = |i: usize| args.get(i).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match head.name.as_str() {
        "ref" | "relref" => {
            let target = kw_str(kw, &["path", "slug", "id"])
                .or_else(|| arg(0))?;
            match resolve_ref_url(&target, hooks, out) {
                Some(url) => Some(escape_html(&url)),
                None => Some(format!(
                    "<span class=\"broken-ref\">未找到引用：{}</span>",
                    escape_html(&target)
                )),
            }
        }
        "param" => {
            let name = kw_str(kw, &["name", "key"]).or_else(|| arg(0))?;
            let val = hooks
                .base
                .get("fields")
                .and_then(|f| f.get(&name))
                .and_then(|v| v.as_str())
                .or_else(|| {
                    hooks
                        .base
                        .get("post")
                        .and_then(|p| p.get("fields"))
                        .and_then(|f| f.get(&name))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("");
            Some(escape_html(val))
        }
        "callout" => {
            let kind_in = kw_str(kw, &["type", "kind"]).or_else(|| arg(0)).unwrap_or_else(|| "note".into());
            let kind = match kind_in.to_ascii_lowercase().as_str() {
                "tip" => "tip",
                "warn" | "warning" => "warn",
                "danger" | "error" => "danger",
                "info" => "info",
                _ => "note",
            };
            let default_title = match kind {
                "tip" => "提示",
                "warn" => "注意",
                "danger" => "警告",
                "info" => "说明",
                _ => "备注",
            };
            let title = kw_str(kw, &["title"])
                .or_else(|| {
                    if kw_str(kw, &["type", "kind"]).is_some() {
                        arg(0)
                    } else {
                        arg(1)
                    }
                })
                .unwrap_or_else(|| default_title.to_string());
            let body_src = if !inner.trim().is_empty() {
                inner.to_string()
            } else {
                kw_str(kw, &["body", "text", "md"]).unwrap_or_default()
            };
            let body = inner_md_html(&body_src, hooks, out, depth);
            Some(format!(
                "<div class=\"callout callout-{kind}\"><p class=\"callout-title\">{}</p><div class=\"callout-body\">{body}</div></div>",
                escape_html(&title)
            ))
        }
        "details" => {
            let title = kw_str(kw, &["title", "summary"])
                .or_else(|| arg(0))
                .unwrap_or_else(|| "详情".to_string());
            let is_open = truthy(kw.get("open"));
            let body = inner_md_html(inner, hooks, out, depth);
            Some(format!(
                "<details class=\"details\"{}><summary>{}</summary><div class=\"details-body\">{body}</div></details>",
                if is_open { " open" } else { "" },
                escape_html(&title)
            ))
        }
        "figure" => {
            let src_in = kw_str(kw, &["src", "url"]).or_else(|| arg(0))?;
            let src = if let Some(raw) = src_in.strip_prefix("ref:").or_else(|| src_in.strip_prefix("relref:")) {
                resolve_ref_url(raw, hooks, out).unwrap_or(src_in.clone())
            } else {
                src_in.clone()
            };
            let alt = kw_str(kw, &["alt"]).or_else(|| arg(1)).unwrap_or_default();
            let caption = kw_str(kw, &["caption", "title"]).or_else(|| arg(2)).unwrap_or_default();
            let mut img = format!(
                "<img src=\"{}\" alt=\"{}\" loading=\"lazy\" decoding=\"async\"",
                escape_attr(&src),
                escape_attr(&alt)
            );
            for (k, attr) in [("width", "width"), ("height", "height")] {
                if let Some(v) = kw.get(k).and_then(|v| v.as_str()) {
                    if v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty() {
                        img.push_str(&format!(" {attr}=\"{v}\""));
                    }
                }
            }
            img.push('>');
            let cap = if caption.is_empty() {
                String::new()
            } else {
                format!("<figcaption>{}</figcaption>", escape_html(&caption))
            };
            let body = if cap.is_empty() { img.to_string() } else { format!("{img}{cap}") };
            let body = if let Some(link) = kw_str(kw, &["link", "href"]) {
                format!("<a href=\"{}\">{body}</a>", escape_attr(&link))
            } else {
                body
            };
            Some(format!("<figure class=\"figure\">{body}</figure>"))
        }
        "video" => {
            let src = kw_str(kw, &["src", "url"]).or_else(|| arg(0))?;
            let mut tag = format!(
                "<video controls preload=\"metadata\" playsinline src=\"{}\"",
                escape_attr(&src)
            );
            if let Some(p) = kw_str(kw, &["poster"]) {
                tag.push_str(&format!(" poster=\"{}\"", escape_attr(&p)));
            }
            if let Some(w) = kw_str(kw, &["width"]).filter(|w| w.chars().all(|c| c.is_ascii_digit())) {
                tag.push_str(&format!(" width=\"{w}\""));
            }
            tag.push_str("></video>");
            if inner.trim().is_empty() {
                Some(tag)
            } else {
                Some(format!("<figure class=\"figure\">{tag}<figcaption>{}</figcaption></figure>", escape_html(inner.trim())))
            }
        }
        "youtube" => {
            let raw = kw_str(kw, &["id", "v", "url"]).or_else(|| arg(0))?;
            let id = if raw.contains("youtu.be/") {
                raw.rsplit("youtu.be/").next().unwrap_or(&raw).split(['?', '&', '/']).next().unwrap_or("").to_string()
            } else if raw.contains("v=") {
                raw.split("v=").nth(1).unwrap_or("").split('&').next().unwrap_or("").to_string()
            } else if raw.contains("/embed/") {
                raw.split("/embed/").nth(1).unwrap_or("").split(['?', '&', '/']).next().unwrap_or("").to_string()
            } else {
                raw.clone()
            };
            let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(24).collect();
            if id.is_empty() {
                return None;
            }
            let title = kw_str(kw, &["title"]).unwrap_or_else(|| "YouTube".to_string());
            Some(format!(
                "<div class=\"video-embed\"><iframe src=\"https://www.youtube.com/embed/{id}\" title=\"{}\" loading=\"lazy\" allowfullscreen referrerpolicy=\"no-referrer\"></iframe></div>",
                escape_attr(&title)
            ))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 事件流拦截：渲染钩子 render-image / render-link + ref: 解析
// ---------------------------------------------------------------------------

fn events_plain(events: &[Event]) -> String {
    let mut s = String::new();
    for ev in events {
        match ev {
            Event::Text(t) | Event::Code(t) => s.push_str(t),
            Event::SoftBreak | Event::HardBreak | Event::Rule => s.push(' '),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => s.push(' '),
            _ => {}
        }
    }
    collapse_ws(&unescape_html(&s))
}

fn resolve_dest(dest: &str, hooks: &RenderHooks, out: &mut HookOutcome) -> String {
    let raw = dest
        .strip_prefix("ref:")
        .or_else(|| dest.strip_prefix("relref:"));
    match raw {
        Some(r) => resolve_ref_url(r, hooks, out).unwrap_or_else(|| "#missing-ref".to_string()),
        None => dest.to_string(),
    }
}

fn hook_map(hooks: &RenderHooks) -> Map<String, Value> {
    hooks.base_map()
}

/// 把展开短代码后的 Markdown 解析为原始 HTML（含事件流渲染钩子与 ref 解析）。
pub(crate) fn md_to_raw(md: &str, hooks: &RenderHooks, out: &mut HookOutcome) -> String {
    let parser = Parser::new_ext(md, md_opts());
    let events: Vec<Event> = parser.collect();
    if hooks.hook.is_none() && hooks.resolve_ref.is_none() {
        let mut raw = String::with_capacity(md.len() * 2 + 64);
        html::push_html(&mut raw, events.into_iter());
        return raw.replace("<input disabled=\"\" type=\"checkbox\"/>", "☐ ")
            .replace("<input disabled=\"\" type=\"checkbox\" checked=\"\"/>", "☑ ");
    }
    let mut out_events: Vec<Event> = Vec::with_capacity(events.len());
    let mut i = 0usize;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                let mut j = i + 1;
                while j < events.len() && !matches!(events[j], Event::End(TagEnd::Image)) {
                    j += 1;
                }
                if j >= events.len() {
                    out_events.push(events[i].clone());
                    i += 1;
                    continue;
                }
                let inner = &events[i + 1..j];
                let plain = events_plain(inner);
                let resolved = resolve_dest(dest_url.as_ref(), hooks, out);
                let mut done = false;
                if let Some(h) = hooks.hook {
                    let mut ctx = hook_map(hooks);
                    ctx.insert("kind".into(), Value::String("image".into()));
                    ctx.insert("destination".into(), Value::String(resolved.clone()));
                    ctx.insert("src".into(), Value::String(resolved.clone()));
                    ctx.insert("text".into(), Value::String(plain.clone()));
                    ctx.insert("plain_text".into(), Value::String(plain.clone()));
                    ctx.insert("alt".into(), Value::String(plain.clone()));
                    ctx.insert("title".into(), Value::String(title.to_string()));
                    ctx.insert("is_block".into(), Value::Bool(false));
                    if let Some(html_out) = h("image", &ctx) {
                        out_events.push(Event::Html(html_out.into()));
                        done = true;
                    }
                }
                if !done {
                    if resolved != dest_url.as_ref() {
                        out_events.push(Event::Start(Tag::Image {
                            link_type: *link_type,
                            dest_url: resolved.clone().into(),
                            title: title.clone(),
                            id: id.clone(),
                        }));
                        out_events.extend(inner.iter().cloned());
                        out_events.push(Event::End(TagEnd::Image));
                    } else {
                        out_events.extend(events[i..=j].iter().cloned());
                    }
                }
                i = j + 1;
            }
            Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
                let mut j = i + 1;
                let mut depth = 0usize;
                while j < events.len() {
                    match &events[j] {
                        Event::Start(Tag::Link { .. }) => depth += 1,
                        Event::End(TagEnd::Link) => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= events.len() {
                    out_events.push(events[i].clone());
                    i += 1;
                    continue;
                }
                let inner = &events[i + 1..j];
                let resolved = resolve_dest(dest_url.as_ref(), hooks, out);
                let mut done = false;
                if let Some(h) = hooks.hook {
                    let mut inner_html = String::new();
                    html::push_html(&mut inner_html, inner.iter().cloned());
                    let plain = events_plain(inner);
                    let mut ctx = hook_map(hooks);
                    ctx.insert("kind".into(), Value::String("link".into()));
                    ctx.insert("destination".into(), Value::String(resolved.clone()));
                    ctx.insert("href".into(), Value::String(resolved.clone()));
                    ctx.insert("text".into(), Value::String(inner_html));
                    ctx.insert("plain_text".into(), Value::String(plain));
                    ctx.insert("title".into(), Value::String(title.to_string()));
                    if let Some(html_out) = h("link", &ctx) {
                        out_events.push(Event::Html(html_out.into()));
                        done = true;
                    }
                }
                if !done {
                    if resolved != dest_url.as_ref() {
                        out_events.push(Event::Start(Tag::Link {
                            link_type: *link_type,
                            dest_url: resolved.clone().into(),
                            title: title.clone(),
                            id: id.clone(),
                        }));
                        out_events.extend(inner.iter().cloned());
                        out_events.push(Event::End(TagEnd::Link));
                    } else {
                        out_events.extend(events[i..=j].iter().cloned());
                    }
                }
                i = j + 1;
            }
            _ => {
                out_events.push(events[i].clone());
                i += 1;
            }
        }
    }
    let mut raw = String::with_capacity(md.len() * 2 + 64);
    html::push_html(&mut raw, out_events.into_iter());
    raw.replace("<input disabled=\"\" type=\"checkbox\"/>", "☐ ")
        .replace("<input disabled=\"\" type=\"checkbox\" checked=\"\"/>", "☑ ")
}

// ---------------------------------------------------------------------------
// 后处理阶段钩子：heading / codeblock / blockquote / table
// ---------------------------------------------------------------------------

/// 依次尝试调用钩子模板（`kind`）并返回首个 Some。
pub(crate) fn call_hook(hooks: &RenderHooks, kind: &str, ctx: &Map<String, Value>) -> Option<String> {
    hooks.hook.and_then(|h| h(kind, ctx))
}

/// 从一个起始标记找到分层匹配的结束标记（不处理嵌套同名；对 `<blockquote>`/`<table>` 用深度）。
pub(crate) fn find_balanced_block<'a>(raw: &'a str, start: usize, open: &str, close: &str) -> Option<(&'a str, usize)> {
    let inner_start = start + open.len();
    let mut depth = 1usize;
    let mut pos = inner_start;
    while pos < raw.len() {
        let next_open = raw[pos..].find(open).map(|p| pos + p);
        let next_close = raw[pos..].find(close).map(|p| pos + p);
        match (next_open, next_close) {
            (Some(o), Some(c)) if o < c => {
                depth += 1;
                pos = o + open.len();
            }
            (Some(o), None) => {
                depth += 1;
                pos = o + open.len();
            }
            (_, Some(c)) => {
                depth -= 1;
                if depth == 0 {
                    return Some((&raw[inner_start..c], c + close.len()));
                }
                pos = c + close.len();
            }
            _ => break,
        }
    }
    None
}

/// 供内容页/搜索分节复用：从入库 HTML 按 h2/h3 切分小节（anchor, level, heading, body_text）。
pub fn extract_sections(html: &str) -> Vec<(String, i64, String, String)> {
    let mut out: Vec<(String, i64, String, String)> = Vec::new();
    let mut cur: Option<(String, i64, String)> = None;
    let mut cur_body = String::new();
    let mut i = 0usize;
    let bytes = html.as_bytes();
    while i < html.len() {
        if (html[i..].starts_with("<h2") || html[i..].starts_with("<h3"))
            && i + 3 < html.len()
                && (bytes[i + 2] == b'2' || bytes[i + 2] == b'3')
                && (bytes[i + 3] == b'>' || bytes[i + 3] == b' ')
            {
                if let Some(gt) = html[i..].find('>') {
                    let open = &html[i..i + gt + 1];
                    if let Some(id_pos) = open.find("id=\"") {
                        let rest = &open[id_pos + 4..];
                        if let Some(end) = rest.find('"') {
                            let anchor = rest[..end].to_string();
                            let level = (bytes[i + 2] - b'0') as i64;
                            let close = format!("</h{}>", level);
                            let body_start = i + gt + 1;
                            if let Some(rel) = html[body_start..].find(&close) {
                                let heading = collapse_ws(&strip_html(&html[body_start..body_start + rel]));
                                if let Some((a, l, h)) = cur.take() {
                                    out.push((a, l, h, collapse_ws(&strip_html(&cur_body))));
                                }
                                cur_body.clear();
                                cur = Some((anchor, level, heading));
                                i = body_start + rel + close.len();
                                continue;
                            }
                        }
                    }
                }
            }
        let ch = html[i..].chars().next().unwrap_or(' ');
        if cur.is_some() {
            cur_body.push(ch);
        }
        i += ch.len_utf8();
    }
    if let Some((a, l, h)) = cur {
        out.push((a, l, h, collapse_ws(&strip_html(&cur_body))));
    }
    out
}

/// 后处理（标题锚点 / TOC / 代码高亮 / 图片属性 + 钩子拦截）。
pub(crate) fn post_process(raw: &str, hooks: &RenderHooks, _out: &mut HookOutcome) -> (String, Vec<TocItem>) {
    let mut out_html = String::with_capacity(raw.len() + 256);
    let mut toc: Vec<TocItem> = Vec::new();
    let mut heading_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut img_counts = 0usize;
    while i < raw.len() {
        // 1) 代码块
        if raw[i..].starts_with("<pre><code") {
            let code_at = i + "<pre><code".len();
            let code_scan = code_at.min(raw.len());
            if let Some(gt) = raw[code_scan..].find('>') {
                let open_end = code_scan + gt + 1;
                let open_tag = &raw[i..open_end];
                if let Some(close_rel) = raw[open_end..].find("</code></pre>") {
                    let lang = crate::extract_lang(open_tag);
                    let inner = &raw[open_end..open_end + close_rel];
                    let code = unescape_html(inner);
                    let code = code.strip_suffix('\n').unwrap_or(&code);
                    let default_html = match crate::highlight_cached(code, &lang) {
                        Some(spans) => format!(
                            "<pre class=\"code\"><code class=\"language-{}\">{}</code></pre>",
                            escape_attr(&lang),
                            spans
                        ),
                        None => format!("<pre class=\"code\"><code>{}</code></pre>", escape_html(code)),
                    };
                    let html = {
                        let mut ctx = hook_map(hooks);
                        ctx.insert("kind".into(), Value::String("codeblock".into()));
                        ctx.insert("lang".into(), Value::String(lang.clone()));
                        ctx.insert("code".into(), Value::String(code.to_string()));
                        ctx.insert("html".into(), Value::String(default_html.clone()));
                        call_hook(hooks, "codeblock", &ctx).unwrap_or(default_html)
                    };
                    out_html.push_str(&html);
                    i = open_end + close_rel + "</code></pre>".len();
                    continue;
                }
            }
        }
        // 2) 标题
        if bytes[i] == b'<' && i + 3 < bytes.len() && bytes[i + 1] == b'h' {
            let lvl_byte = bytes[i + 2];
            if (b'1'..=b'6').contains(&lvl_byte) && bytes[i + 3] == b'>' {
                let lvl = lvl_byte - b'0';
                let start = i + 4;
                let close = format!("</h{lvl}>");
                if let Some(rel) = raw[start..].find(&close) {
                    let inner = &raw[start..start + rel];
                    let mut sub_imgs = 0usize;
                    let inner2 = crate::rewrite_imgs_with(inner, &mut sub_imgs, hooks.media_size);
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
                    let id = if *cnt == 1 { base.clone() } else { format!("{base}-{}", *cnt) };
                    let default_html = format!(
                        "<h{lvl} id=\"{}\">{inner2}</h{lvl}>",
                        escape_attr(&id)
                    );
                    let html = {
                        let mut ctx = hook_map(hooks);
                        ctx.insert("kind".into(), Value::String("heading".into()));
                        ctx.insert("level".into(), Value::from(lvl));
                        ctx.insert("anchor".into(), Value::String(id.clone()));
                        ctx.insert("id".into(), Value::String(id.clone()));
                        ctx.insert("text".into(), Value::String(inner2.clone()));
                        ctx.insert("plain_text".into(), Value::String(text.clone()));
                        ctx.insert("html".into(), Value::String(default_html.clone()));
                        call_hook(hooks, "heading", &ctx).unwrap_or(default_html)
                    };
                    out_html.push_str(&html);
                    if lvl == 2 || lvl == 3 {
                        toc.push(TocItem { level: lvl, id, text });
                    }
                    i = start + rel + close.len();
                    continue;
                }
            }
        }
        // 3) 引用块钩子
        if raw[i..].starts_with("<blockquote>") {
            if let Some((inner, after)) = find_balanced_block(raw, i, "<blockquote>", "</blockquote>") {
                let mut sub_imgs = 0usize;
                let inner_lazy = crate::rewrite_imgs_with(inner, &mut sub_imgs, hooks.media_size);
                let default_html = format!("<blockquote>{inner_lazy}</blockquote>");
                let html = {
                    let mut ctx = hook_map(hooks);
                    ctx.insert("kind".into(), Value::String("blockquote".into()));
                    ctx.insert("text".into(), Value::String(inner_lazy.clone()));
                    ctx.insert("plain_text".into(), Value::String(collapse_ws(&strip_html(&inner_lazy))));
                    ctx.insert("html".into(), Value::String(default_html.clone()));
                    match call_hook(hooks, "blockquote", &ctx) {
                        Some(h) => crate::rewrite_imgs_with(&h, &mut sub_imgs, hooks.media_size),
                        None => default_html,
                    }
                };
                img_counts += sub_imgs;
                out_html.push_str(&html);
                i = after;
                continue;
            }
        }
        // 4) 表格钩子
        if raw[i..].starts_with("<table>") {
            if let Some((inner, after)) = find_balanced_block(raw, i, "<table>", "</table>") {
                let mut sub_imgs = 0usize;
                let inner_lazy = crate::rewrite_imgs_with(inner, &mut sub_imgs, hooks.media_size);
                let default_html = format!("<table>{inner_lazy}</table>");
                let html = {
                    let mut ctx = hook_map(hooks);
                    ctx.insert("kind".into(), Value::String("table".into()));
                    ctx.insert("text".into(), Value::String(inner_lazy.clone()));
                    ctx.insert("html".into(), Value::String(default_html.clone()));
                    match call_hook(hooks, "table", &ctx) {
                        Some(h) => crate::rewrite_imgs_with(&h, &mut sub_imgs, hooks.media_size),
                        None => default_html,
                    }
                };
                img_counts += sub_imgs;
                out_html.push_str(&html);
                i = after;
                continue;
            }
        }
        // 5) 普通文本中的图片
        if raw[i..].starts_with("<img ") {
            if let Some(rel) = raw[i..].find('>') {
                let tag = &raw[i..i + rel + 1];
                out_html.push_str(&crate::img_with_attrs_with(tag, &mut img_counts, hooks.media_size));
                i += rel + 1;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap_or(' ');
        out_html.push(ch);
        i += ch.len_utf8();
    }
    (out_html, toc)
}

/// 按 h2 分块（长文渲染优化）：把正文按 `<h2 ` 起始切成
/// `<div class="story">…</div>` 块，配合 CSS `content-visibility: auto`
/// 让屏外区块跳过样式与布局计算。无 h2 时原样返回；h1 不分块。
/// 注意：调用点须在 sanitize 之后、且 `div` 在清洗白名单内（已含 div）。
pub fn unwrap_story(html: &str) -> String {
    const OPEN: &str = "<div class=\"story\">";
    if !html.contains(OPEN) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut stack: Vec<bool> = Vec::new(); // true = story 包裹层
    let mut i = 0usize;
    while i < html.len() {
        let rest = &html[i..];
        if rest.starts_with(OPEN) {
            stack.push(true);
            i += OPEN.len();
        } else if rest.starts_with("<div") {
            stack.push(false);
            out.push_str("<div");
            i += 4;
        } else if rest.starts_with("</div>") {
            let is_story = stack.pop().unwrap_or(false);
            if !is_story {
                out.push_str("</div>");
            }
            i += 6;
        } else {
            let ch = rest.chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// 按 h2 分块（长文渲染优化）：把正文按 `<h2 ` 起始切成
/// `<div class="story">…</div>` 块，配合 CSS `content-visibility: auto`
/// 让屏外区块跳过样式与布局计算。无 h2 时原样返回；h1 不分块。
/// 幂等：入参若已带 story 包裹，会先拆包再重新分块，重复调用不会叠加 `</div>`。
/// 注意：调用点须在 sanitize 之后、且 `div` 在清洗白名单内（已含 div）。
pub fn chunk_story(html: &str) -> String {
    let unwrapped_storage;
    let html = if html.contains("<div class=\"story\">") {
        unwrapped_storage = unwrap_story(html);
        unwrapped_storage.as_str()
    } else {
        html
    };
    if !html.contains("<h2 ") && !html.contains("<h2>") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    let mut started = false;
    loop {
        // 找下一个 h2 起点（`<h2 ` 或 `<h2>`）
        let mut next_at: Option<usize> = None;
        let mut search_from = 0usize;
        while search_from < rest.len() {
            if let Some(rel) = rest[search_from..].find("<h2") {
                let at = search_from + rel;
                let after = at + 3;
                if after < rest.len() && (rest.as_bytes()[after] == b' ' || rest.as_bytes()[after] == b'>') {
                    next_at = Some(at);
                    break;
                }
                search_from = at + 3;
            } else {
                break;
            }
        }
        match next_at {
            None => {
                out.push_str(rest);
                break;
            }
            Some(at) => {
                out.push_str(&rest[..at]);
                out.push_str("<div class=\"story\">");
                started = true;
                // 在临时缓冲区里先写出本题，再找下一个 h2 —— 用 rest 切片推进
                rest = &rest[at..];
                // 追加当前块内容到下一个 h2 前（下轮循环处理）
                // 为避免无限循环：先把当前块的 head 之后内容整体搬运
                let mut cur_end = rest.len();
                let mut s2 = 3usize;
                while s2 < rest.len() {
                    if let Some(rel2) = rest[s2..].find("<h2") {
                        let at2 = s2 + rel2;
                        let after2 = at2 + 3;
                        if after2 < rest.len() && (rest.as_bytes()[after2] == b' ' || rest.as_bytes()[after2] == b'>') {
                            cur_end = at2;
                            break;
                        }
                        s2 = at2 + 3;
                    } else {
                        break;
                    }
                }
                out.push_str(&rest[..cur_end]);
                out.push_str("</div>");
                rest = &rest[cur_end..];
                if rest.is_empty() {
                    break;
                }
                // 继续下一块（rest 已以 <h2 开头）
                continue;
            }
        }
    }
    let _ = started;
    out
}

/// 组装最终 Rendered（含 sanitize / 摘要 / 警告 / 引用列表）。
pub(crate) fn finish_render(
    md: &str,
    hooks: &RenderHooks,
) -> (String, Vec<TocItem>, String, Vec<String>, Vec<(i64, String)>) {
    let mut outcome = HookOutcome { warnings: Vec::new(), links: Vec::new() };
    let expanded = expand_shortcodes(md, hooks, &mut outcome, 0);
    let raw = md_to_raw(&expanded, hooks, &mut outcome);
    let (processed, toc) = post_process(&raw, hooks, &mut outcome);
    let html = crate::sanitize(&processed);
    let excerpt = excerpt_from_html(&html, 150);
    (html, toc, excerpt, outcome.warnings, outcome.links)
}
