use super::*;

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

pub(crate) fn hook_map(hooks: &RenderHooks) -> Map<String, Value> {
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

