use super::*;

// ---------------------------------------------------------------------------
// 写路径扩展辅助（A3/A4/B4/B5）
// ---------------------------------------------------------------------------

pub(crate) fn cid_hint(existing: Option<&pagella_core::models::Content>) -> i64 {
    existing.map(|c| c.id).unwrap_or(0)
}

/// 预解析正文中所有 `ref:` / `relref:` / 短代码 `ref` 目标 → `(id, 规范 URL)` 映射。
/// 闭包回调只能是同步的，所以渲染前一次性查库构建映射表。
pub(crate) async fn preload_refs(
    st: &Arc<AppState>,
    text: &str,
    site: &crate::SiteOptions,
) -> std::collections::HashMap<String, (i64, String)> {
    let mut map = std::collections::HashMap::new();
    for key in collect_ref_keys(text) {
        if map.contains_key(&key) {
            continue;
        }
        let found: Option<pagella_core::models::Content> = match key.parse::<i64>() {
            Ok(n) => repo::content_by_id(&st.db, n).await.ok().flatten(),
            Err(_) => {
                let mut f = repo::content_by_slug(&st.db, "post", &key).await.ok().flatten();
                if f.is_none() {
                    f = repo::content_by_slug(&st.db, "page", &key).await.ok().flatten();
                }
                f
            }
        };
        if let Some(c) = found {
            if c.status == "publish" || c.status == "hidden" {
                let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
                let cat = render_public::first_category_slug(&rels).to_string();
                let url = render_public::permalink(&c, site, &cat);
                map.insert(key, (c.id, url));
            }
        }
    }
    map
}

/// 从正文扫描所有内部引用键（`ref:x`、`relref:x`、`{{< ref "x" >}}`）。
pub(crate) fn collect_ref_keys(text: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let is_key_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.') || b >= 0x80;
    let mut i = 0usize;
    while i < bytes.len() {
        if !text.is_char_boundary(i) {
            i += 1;
            continue;
        }
        // 1) ref: / relref:
        if text[i..].starts_with("ref:") || text[i..].starts_with("relref:") {
            let start = i + if text[i..].starts_with("relref:") { 7 } else { 4 };
            let mut j = start;
            while j < bytes.len() && is_key_char(bytes[j]) && bytes[j] != b')' && bytes[j] != b']' {
                j += 1;
            }
            // 去掉尾部的 '/' 前允许保留
            let k = text[start..j].trim().trim_matches('/').to_string();
            if !k.is_empty() && !keys.contains(&k) {
                keys.push(k);
            }
            i = j.max(i + 1);
            continue;
        }
        // 2) 短代码 {{< ref "x" >}} / {{% relref x %}}
        for pat in ["{{< ref", "{{< relref", "{{% ref", "{{% relref"] {
            if text[i..].starts_with(pat) {
                let open_end = text[i..].find(if pat.starts_with("{{<") { ">}}" } else { "%}}" });
                if let Some(rel) = open_end {
                    let inner = &text[i + pat.len()..i + rel];
                    let arg = inner.trim().trim_start_matches(',');
                    let k = if let Some(q) = arg.find('"') {
                        let rest = &arg[q + 1..];
                        rest[..rest.find('"').unwrap_or(rest.len())].to_string()
                    } else {
                        arg.split_whitespace().next().unwrap_or("").to_string()
                    };
                    let k = k.trim().to_string();
                    if !k.is_empty() && !keys.contains(&k) {
                        keys.push(k);
                    }
                }
            }
        }
        i += 1;
    }
    keys
}

/// 正文中 `./file.png` 形式的相对附件引用改写为 `/media/<实际路径>`（B5），返回改写后的正文与命中的媒体 id。
pub(crate) async fn rewrite_attachment_refs(st: &Arc<AppState>, cid: i64, text: &str) -> (String, Vec<i64>) {
    let mut out = String::with_capacity(text.len());
    let mut ids: Vec<i64> = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("](./") {
        let after = &rest[pos + 4..];
        let Some(end) = after.find(')') else { break };
        let name = &after[..end];
        if name.contains('/') || name.is_empty() {
            out.push_str(&rest[..pos + 4]);
            rest = after;
            continue;
        }
        // 先找本篇附件，再回退到任意路径以文件名结尾的媒体
        let mut hit: Option<(i64, String)> = None;
        if cid > 0 {
            if let Ok(list) = repo::media_by_owner(&st.db, cid).await {
                for m in list {
                    if m.path.rsplit('/').next() == Some(name) {
                        hit = Some((m.id, m.path.clone()));
                        break;
                    }
                }
            }
        }
        if hit.is_none() {
            let like = format!("%/{}", name.replace('%', "\\%").replace('_', "\\_"));
            if let Ok(Some(row)) = sqlx::query_as::<_, pagella_core::models::Media>(
                "SELECT * FROM media WHERE path LIKE ? ESCAPE '\\' ORDER BY id DESC LIMIT 1",
            )
            .bind(&like)
            .fetch_optional(&st.db.pool)
            .await
            {
                hit = Some((row.id, row.path));
            }
        }
        out.push_str(&rest[..pos]);
        match hit {
            Some((mid, path)) => {
                out.push_str("](/media/");
                out.push_str(&path);
                out.push(')');
                if !ids.contains(&mid) {
                    ids.push(mid);
                }
            }
            None => out.push_str("](./"),
        }
        rest = after[end..].strip_prefix(')').unwrap_or(&after[end..]);
    }
    out.push_str(rest);
    (out, ids)
}

/// 相关内容打分（B4）：标签交集×3 + 同分类×2 + 标题/摘要 trigram 相似 + 时间衰减。
pub(crate) async fn compute_related(
    st: &Arc<AppState>,
    cid: i64,
    cats: &[pagella_core::models::Meta],
    tags: &[String],
) -> Vec<(i64, f64)> {
    let my_tag_slugs: Vec<String> = tags.iter().map(|t| {
        // 标签 meta 刚创建，按名称查 slug 成本高：用名称小写近似
        t.trim().to_lowercase()
    }).filter(|t| !t.is_empty()).collect();
    let my_cat_ids: Vec<i64> = cats.iter().map(|m| m.id).collect();
    let cur = match repo::content_by_id(&st.db, cid).await.ok().flatten() {
        Some(c) => c,
        None => return Vec::new(),
    };
    let my_text = format!("{} {} {}", cur.title, cur.excerpt, pagella_render::strip_html(&cur.html));
    let my_tri = trigram_set(&my_text);
    let Ok(cands) = repo::all_published_for_static(&st.db).await else { return Vec::new() };
    let mut scored: Vec<(i64, f64)> = Vec::new();
    let now_ts = now();
    for c in cands.into_iter().filter(|c| c.id != cid && c.r#type == "post") {
        let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
        let c_tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.trim().to_lowercase()).collect();
        let c_cats: Vec<i64> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.id).collect();
        let shared_tags = my_tag_slugs.iter().filter(|t| c_tags.contains(t)).count() as f64;
        let shared_cats = my_cat_ids.iter().filter(|id| c_cats.contains(id)).count() as f64;
        let other_text = format!("{} {} {}", c.title, c.excerpt, pagella_render::strip_html(&c.html));
        let other_tri = trigram_set(&other_text);
        let sim = if my_tri.is_empty() || other_tri.is_empty() {
            0.0
        } else {
            let inter = my_tri.iter().filter(|t| other_tri.contains(*t)).count() as f64;
            let union = (my_tri.len() + other_tri.len()) as f64 - inter;
            if union > 0.0 { inter / union } else { 0.0 }
        };
        let age_days = ((now_ts - c.created_at).max(0) as f64) / 86400.0;
        let decay = 1.0 / (1.0 + age_days / 180.0);
        let score = shared_tags * 3.0 + shared_cats * 2.0 + sim * 4.0;
        if score > 0.2 {
            scored.push((c.id, score * (0.5 + 0.5 * decay)));
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(10);
    scored
}

/// 内容保存后受影响的静态页规范路径集合（纯函数，便于单测）。
///
/// 入参口径与 `AppState::schedule_static_paths` 一致：元素都是带尾斜杠的规范路径
/// （如 `/`、`/archives/`、`/category/<slug>/`、`/tag/<slug>/`、单篇 permalink），
/// 与 `public::comment_static_paths` 的用法相同。
///
/// 规则（审计 #7 增量静态重建）：
/// - 仅正文等内容变更（链接与可见性不变，调用方已单独处理轮换+全站分支）走本函数；
/// - 本篇新旧规范路径（旧链接可能只剩跳转页，也一并重渲染以刷新跳转目标）；
/// - 文章（`type == "post"`）：首页 `/`、归档 `/archives/` 与年月归档第一页、
///   本篇分类/标签第一页、用新旧关联并集（改分类/标签时旧页也要刷新）；
/// - 相邻篇（prev/next）的规范路径（标题/链接变化会改其导航卡片）；
/// - 非 publish 的新建/存草稿：单篇页不在静态集合中，返回空集——但调用方只有在
///   可见性未变（旧也是非 publish）时才走增量；新建 publish 属于 visible_changed，
///   由调用方走轮换+全站，不进本函数。
///   路径去重并排序，保证结果确定性（单测可精确断言）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn incremental_static_paths(
    is_post: bool,
    published: bool,
    new_url: Option<&str>,
    old_url: Option<&str>,
    new_metas: &[Meta],
    old_metas: &[Meta],
    year_month: Option<(i32, u32)>,
    neighbor_urls: &[&str],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    fn push(out: &mut Vec<String>, p: &str) {
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    if published {
        if let Some(u) = new_url {
            push(&mut out, u);
        }
        if let Some(u) = old_url {
            push(&mut out, u);
        }
    }
    if is_post {
        push(&mut out, "/");
        push(&mut out, "/archives/");
        push(&mut out, "/tags/");
        if let Some((y, m)) = year_month {
            out.push(format!("/archives/{y}/"));
            out.push(format!("/archives/{y}/{m:02}/"));
        }
        for meta in new_metas.iter().chain(old_metas.iter()) {
            match meta.r#type.as_str() {
                "category" => out.push(format!("/category/{}/", meta.slug)),
                "tag" => out.push(format!("/tag/{}/", meta.slug)),
                _ => {}
            }
        }
        for u in neighbor_urls {
            push(&mut out, u);
        }
    }
    out.sort();
    out.dedup();
    out
}

pub(crate) fn trigram_set(s: &str) -> std::collections::HashSet<String> {
    let lower = s.to_lowercase();
    let chars: Vec<char> = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let mut set = std::collections::HashSet::new();
    if chars.len() < 3 {
        if !chars.is_empty() {
            set.insert(chars.iter().collect::<String>());
        }
        return set;
    }
    for w in chars.windows(3) {
        set.insert(w.iter().collect::<String>());
    }
    set
}

pub(crate) async fn build_media_size_lookup(
    st: &Arc<AppState>,
    text: &str,
) -> std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync> {
    let mut m: std::collections::HashMap<String, (i64, i64)> = std::collections::HashMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
for part in text.split("/media/").skip(1) {
    let rel: String = part.chars().take_while(|c| !matches!(c, ' ' | '"' | '\'' | ')' | ']' | '>' | '?' | '#')).collect();
    if !rel.is_empty() && seen.insert(rel.clone()) {
        let p1 = format!("/media/{rel}");
        if let Ok(Some(mrow)) = repo::media_by_path(&st.db, &p1).await {
            m.insert(rel.clone(), (mrow.width, mrow.height));
        } else if let Ok(Some(mrow)) = repo::media_by_path(&st.db, &rel).await {
            m.insert(rel.clone(), (mrow.width, mrow.height));
        }
        let _ = &rel;
    }
}
    let m = std::sync::Arc::new(m);
    std::sync::Arc::new(move |src: &str| {
        let key = src.strip_prefix("/media/").unwrap_or(src);
        m.get(key).copied()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_body_with_hooks(
    st: &Arc<AppState>,
    lang: &str,
    id: i64,
    title: &str,
    slug: &str,
    fields: &[(String, String)],
    site_pre: &crate::SiteOptions,
    text: &str,
    refs: &std::collections::HashMap<String, (i64, String)>,
    media_size_arc: std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync>,
) -> (pagella_render::Rendered, Vec<String>, Vec<(i64, String)>) {
let rt = st.themes.runtime();
let fields_obj: Map<String, Value> = fields.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
let base_ctx = json!({
    "site": {
        "name": site_pre.get_or("site_name", "Pagella"),
        "url": site_pre.get_or("site_url", ""),
        "locale": site_pre.get_or("locale", "zh-CN"),
    },
    "post": {
        "id": id,
        "title": title,
        "slug": slug,
        "lang": lang,
        "fields": fields_obj,
    },
    "page": {
        "title": title,
        "slug": slug,
        "lang": lang,
        "fields": fields_obj,
    },
    "fields": fields_obj,
});
let base_sc = base_ctx.clone();
let shortcode_cb = move |name: &str, args: &[String], kwargs: &Map<String, Value>, inner: &str, depth: u8| -> Option<String> {
    let tpl = format!("shortcodes/{name}.html");
    if !rt.has_template(&tpl) {
        return None;
    }
    let mut ctx = base_sc.clone();
    if let Some(o) = ctx.as_object_mut() {
        o.insert("name".into(), Value::String(name.to_string()));
        o.insert("args".into(), Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()));
        o.insert("kwargs".into(), Value::Object(kwargs.clone()));
        o.insert("inner".into(), Value::String(inner.to_string()));
        o.insert("depth".into(), Value::from(depth));
    }
    rt.render(&tpl, &ctx).ok()
};
let rt_hook = st.themes.runtime();
let hook_cb = move |kind: &str, ctx: &Map<String, Value>| -> Option<String> {
    let tpl = format!("markup/render-{kind}.html");
    if !rt_hook.has_template(&tpl) {
        return None;
    }
    rt_hook.render(&tpl, &Value::Object(ctx.clone())).ok()
};
let refs_ref = refs;
let resolve_cb = move |key: &str| -> Option<(i64, String)> { refs_ref.get(key.trim()).cloned() };
let hooks = RenderHooks {
    base: base_ctx,
    shortcode: Some(&shortcode_cb),
    hook: Some(&hook_cb),
    resolve_ref: Some(&resolve_cb),
    media_size: Some(&*media_size_arc),
};
pagella_render::set_media_size(Some(media_size_arc.clone()));
let rendered_inner = render_markdown_hooked(text, &hooks);
pagella_render::set_media_size(None);
rendered_inner
}

pub(crate) async fn ensure_meta_terms(
    st: &Arc<AppState>,
    categories: &[String],
    tags: &[String],
) -> (Vec<i64>, Vec<pagella_core::models::Meta>) {
    let mut meta_ids: Vec<i64> = Vec::new();
    let mut cat_metas: Vec<pagella_core::models::Meta> = Vec::new();
for name in categories {
    let name = name.trim();
    if name.is_empty() {
        continue;
    }
    if let Ok((mid, created)) = repo::meta_find_or_create_ex(&st.db, "category", name).await {
        if created && st.plugins.has_hook("action.meta.created") {
            let slug = repo::meta_by_id(&st.db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
            let ev = json!({"type": "category", "id": mid, "name": name, "slug": slug, "parent_id": 0});
            st.plugins.run_action("action.meta.created", &st.db, &ev.to_string()).await;
        }
        if let Ok(Some(m)) = repo::meta_by_id(&st.db, mid).await {
            if !cat_metas.iter().any(|x| x.id == m.id) {
                cat_metas.push(m);
            }
        }
        if !meta_ids.contains(&mid) {
            meta_ids.push(mid);
        }
    }
}
for name in tags {
    let name = name.trim();
    if name.is_empty() {
        continue;
    }
    if let Ok((mid, created)) = repo::meta_find_or_create_ex(&st.db, "tag", name).await {
        if created && st.plugins.has_hook("action.meta.created") {
            let slug = repo::meta_by_id(&st.db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
            let ev = json!({"type": "tag", "id": mid, "name": name, "slug": slug, "parent_id": 0});
            st.plugins.run_action("action.meta.created", &st.db, &ev.to_string()).await;
        }
        if !meta_ids.contains(&mid) {
            meta_ids.push(mid);
        }
    }
}
    (meta_ids, cat_metas)
}

pub(crate) async fn previous_permalink(
    st: &Arc<AppState>,
    existing: Option<&pagella_core::models::Content>,
    site: &crate::SiteOptions,
) -> Option<String> {
    match existing {
        Some(c) => {
            let old_cat = repo::first_category_slugs(&st.db, &[c.id])
                .await
                .ok()
                .and_then(|m| m.get(&c.id).cloned())
                .unwrap_or_default();
            Some(render_public::permalink(c, site, &old_cat))
        }
        None => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn assert_link_available(
    st: &Arc<AppState>,
    id: i64,
    kind: &str,
    slug: &str,
    url_path: &str,
    created_at: i64,
    pattern_cur: &str,
    tz_perm: chrono_tz::Tz,
    first_cat_slug: &str,
) -> Result<(), WriteError> {
    let spec = pagella_core::permalink::LinkSpec {
        id,
        r#type: kind,
        slug,
        url_path,
        created_at,
    };
    let cand_url = pagella_core::permalink::permalink(&spec, pattern_cur, tz_perm, first_cat_slug);
let links = repo::content_links_all(&st.db).await.unwrap_or_default();
let other_ids: Vec<i64> = links.iter().filter(|r| r.id != id).map(|r| r.id).collect();
if !other_ids.is_empty() {
    let ocats = repo::first_category_slugs(&st.db, &other_ids).await.unwrap_or_default();
    for r in links.iter().filter(|r| r.id != id) {
        let oc = ocats.get(&r.id).map(String::as_str).unwrap_or("");
        let ospec = pagella_core::permalink::LinkSpec {
            id: r.id,
            r#type: &r.r#type,
            slug: &r.slug,
            url_path: &r.url_path,
            created_at: r.created_at,
        };
        if pagella_core::permalink::permalink(&ospec, pattern_cur, tz_perm, oc) == cand_url {
            return Err(WriteError::Invalid(format!(
                "链接 {cand_url} 已被《{}》占用，请修改自定义链接、slug 或分类。",
                r.title
            )));
        }
    }
}
    Ok(())
}

pub(crate) async fn snapshot_previous_revision(
    st: &Arc<AppState>,
    existing: Option<&pagella_core::models::Content>,
    actor_uid: i64,
) -> Result<(), WriteError> {
    if let Some(c) = existing {
let old_fields: Vec<(String, String)> = repo::fields_for_content(&st.db, c.id)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|f| (f.name, f.value))
    .collect();
if let Err(e) = repo::revision_snapshot(&st.db, c, &old_fields, actor_uid, NOTE_SAVE).await {
    return Err(WriteError::Db(format!("保存修订历史失败：{e:#}")));
}
    }
    Ok(())
}

pub(crate) async fn save_redirect_aliases(
    st: &Arc<AppState>,
    cid: i64,
    old_url: Option<&str>,
    url_now: &str,
    aliases_in: &[String],
) -> Result<(), WriteError> {
let mut aliases: Vec<String> = repo::redirects_for_content(&st.db, cid).await.unwrap_or_default();
if let Some(old) = old_url {
    if old != url_now && !aliases.iter().any(|a| a.as_str() == old) {
        aliases.push(old.to_string());
    }
}
for a in aliases_in {
    let a = a.trim();
    if a.is_empty() || a == url_now {
        continue;
    }
    let norm = if a.starts_with('/') { a.to_string() } else { format!("/{a}") };
    if !aliases.iter().any(|x| x == &norm) {
        aliases.push(norm);
    }
}
if let Err(e) = repo::redirects_replace(&st.db, cid, &aliases).await {
    return Err(WriteError::Db(format!("保存旧链接跳转失败：{e:#}")));
}
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_saved_events(
    st: &Arc<AppState>,
    created: bool,
    old_status: Option<&str>,
    cid: i64,
    kind: &str,
    status: &str,
    payload: &Value,
    actor_uid: i64,
    actor_role: &str,
) {
    if created {
        if status == "publish" {
            st.plugins
                .run_action("action.post.published", &st.db, &payload.to_string())
                .await;
        } else {
            let ev = json!({
                "post_id": cid, "type": kind, "from": "none", "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins
                .run_action("action.post.status_changed", &st.db, &ev.to_string())
                .await;
        }
    } else {
        st.plugins
            .run_action("action.post.updated", &st.db, &payload.to_string())
            .await;
        let old_status = old_status.unwrap_or("");
        if old_status != status {
            let ev = json!({
                "post_id": cid, "type": kind, "from": old_status, "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins
                .run_action("action.post.status_changed", &st.db, &ev.to_string())
                .await;
        }
    }
}

pub(crate) async fn rebuild_after_save(
    st: &Arc<AppState>,
    saved: Option<&pagella_core::models::Content>,
    existing: Option<&pagella_core::models::Content>,
    old_url: Option<&str>,
    old_rels_before_write: &[Meta],
    site: &crate::SiteOptions,
    rels: &[Meta],
) {
let mut did_full_rebuild = false;
if let Some(c) = saved {
    let new_url = render_public::permalink(c, site, render_public::first_category_slug(rels));
    let link_changed = old_url != Some(new_url.as_str());
    let visible_changed = existing
        .map(|e| (e.status == "publish") != (c.status == "publish"))
        .unwrap_or(c.status == "publish");
    if link_changed || visible_changed {
        let _ = static_pages::rotate_to_old(st);
        st.spawn_static_rebuild();
        did_full_rebuild = true;
    } else {
        // 增量：本篇新旧路径 + 首页/归档/年月 + 新旧分类标签第一页 + 相邻篇。
        let is_post = c.r#type == "post";
        let published = c.status == "publish";
        // 旧关联快照在落库前已取（old_rels_before_write）：若旧集含新集没有的
        // 分类/标签（本篇被移出），旧术语页第一页的卡片需刷新——增量集合已含
        // 新旧并集（incremental_static_paths 并集语义），可覆盖该场景，无需全站。
        let old_metas: &[Meta] = old_rels_before_write;
        let ym = if is_post {
            let tz2 = site.tz();
            let y = pagella_core::util::fmt_local(c.created_at, tz2, "%Y").parse::<i32>().unwrap_or(1970);
            let m = pagella_core::util::fmt_local(c.created_at, tz2, "%m").parse::<u32>().unwrap_or(1);
            Some((y, m))
        } else {
            None
        };
        let mut neighbor_urls: Vec<String> = Vec::new();
        if is_post && published {
            if let Ok((prev, next)) = repo::prev_next(&st.db, c.created_at, c.id).await {
                let mut pn: Vec<pagella_core::models::Content> = Vec::new();
                if let Some(p) = prev {
                    pn.push(p);
                }
                if let Some(n) = next {
                    pn.push(n);
                }
                if !pn.is_empty() {
                    let pn_ids: Vec<i64> = pn.iter().map(|p| p.id).collect();
                    let pn_cats = repo::first_category_slugs(&st.db, &pn_ids).await.unwrap_or_default();
                    for p in &pn {
                        let cat = pn_cats.get(&p.id).map(String::as_str).unwrap_or("");
                        neighbor_urls.push(render_public::permalink(p, site, cat));
                    }
                }
            }
        }
        let nrefs: Vec<&str> = neighbor_urls.iter().map(String::as_str).collect();
        let paths = incremental_static_paths(
            is_post,
            published,
            Some(new_url.as_str()),
            old_url,
            rels,
            old_metas,
            ym,
            &nrefs,
        );
        if paths.is_empty() {
            // 纯草稿更新等无已发布受影响页：无需重建任何静态页（静态集合本就不含草稿）。
            // 但为防路径计算遗漏导致陈旧，保守起见：非 publish 且无路径时不触发全站（无页可变）。
        } else {
            st.schedule_static_paths(paths);
        }
        did_full_rebuild = false;
    }
}
if !did_full_rebuild && saved.is_none() {
    // 保存后读回失败（极少）：无法确定受影响路径，回退全站重建保证一致性。
    st.spawn_static_rebuild();
}
}

