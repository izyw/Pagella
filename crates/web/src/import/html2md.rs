use super::*;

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

pub(crate) fn collapse_ws(s: &str) -> String {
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
pub(crate) fn collapse_ws_keep(s: &str) -> String {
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

pub(crate) fn md_block(out: &mut String, s: &str) {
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

pub(crate) fn md_children(nodes: &[XNode], out: &mut String, pre: bool) {
    for n in nodes {
        md_node(n, out, pre);
    }
}

pub(crate) fn raw_text(node: &XNode) -> String {
    node.text()
}

pub(crate) fn attr_of<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub(crate) fn find_lang(attrs: &[(String, String)]) -> Option<String> {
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

pub(crate) fn safe_md_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    !(l.starts_with("javascript:") || l.starts_with("vbscript:") || l.starts_with("data:"))
}

pub(crate) fn md_node(node: &XNode, out: &mut String, pre: bool) {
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
                    if let Some(XNode::Elem { attrs: ca, .. }) = children.iter().find(|c| c.name() == "code") {
                        lang = find_lang(ca).unwrap_or_default();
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

pub(crate) fn render_list(node: &XNode, depth: usize, ordered: bool) -> String {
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

pub(crate) fn normalize_md(s: &str) -> String {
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

pub(crate) fn html_to_text_fallback(html: &str) -> String {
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
pub(crate) fn html_to_text(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    match parse_xml(html, true) {
        Ok(root) => collapse_ws(&root.text()).trim().to_string(),
        Err(_) => html_to_text_fallback(html),
    }
}
