use super::*;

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

pub(crate) fn resolve_ref_url(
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

