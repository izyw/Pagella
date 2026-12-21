use super::*;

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
