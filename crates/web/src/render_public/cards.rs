use super::*;

/// 卡片（列表项）。除规范字段外，同时提供 WordPress / Typecho 常见字段别名
/// （`ID`/`cid`/`post_title`/`post_name`/`permalink`/`post_date`/`comment_count`/`commentsNum`/`categories`/`tags`），
/// 便于移植主题时少改字段名。
pub(crate) fn card(c: &Content, metas: &[Meta], site: &crate::SiteOptions) -> Value {
    let url = permalink(c, site, first_category_slug(metas));
    let cats: Vec<Value> = metas
        .iter()
        .filter(|m| m.r#type == "category")
        .map(meta_json)
        .collect();
    let tags: Vec<Value> = metas
        .iter()
        .filter(|m| m.r#type == "tag")
        .map(meta_json)
        .collect();
    json!({
        "id": c.id,
        "ID": c.id,
        "cid": c.id,
        "type": c.r#type,
        "title": c.title,
        "post_title": c.title,
        "slug": c.slug,
        "post_name": c.slug,
        "url": url,
        "permalink": url,
        "created_at": c.created_at,
        "post_date": c.created_at,
        "modified_at": c.modified_at,
        "excerpt": c.excerpt,
        "post_excerpt": c.excerpt,
        "comments_num": c.comments_num,
        "comment_count": c.comments_num,
        "commentsNum": c.comments_num,
        "views": c.views,
        "sticky": c.sticky != 0,
        "allow_comment": c.allow_comment != 0,
        "word_count": crate::site_ext::count_words(&c.text),
        "metas": metas.iter().map(meta_json).collect::<Vec<_>>(),
        "categories": cats,
        "tags": tags,
    })
}

/// 为列表卡片批量补充封面（`cover` / `cover_url`）：一次 IN 查询取齐媒体路径，避免逐卡查库。
/// `card()` 是同步热路径，本身不查库；所有列表出口在拿到卡片数组后调用本函数。
pub(crate) async fn attach_card_covers(
    st: &AppState,
    cards: &mut [Value],
    posts: &[Content],
    site: &crate::SiteOptions,
) {
    if cards.is_empty() {
        return;
    }
    let ids: Vec<i64> = posts
        .iter()
        .filter_map(|p| p.cover_media_id.filter(|i| *i > 0))
        .collect();
    let media = repo::media_paths_by_ids(&st.db, &ids).await.unwrap_or_default();
    let base = site.site_url_trimmed();
    for (cardv, p) in cards.iter_mut().zip(posts.iter()) {
        let Some(obj) = cardv.as_object_mut() else { continue };
        if let Some(mid) = p.cover_media_id.filter(|i| *i > 0) {
            if let Some(path) = media.get(&mid) {
                obj.insert("cover".into(), json!(format!("/media/{path}")));
                obj.insert("cover_url".into(), json!(format!("{base}/media/{path}")));
            }
        }
    }
}

pub(crate) fn pagination(page: u32, per_page: i64, total: i64, base: &str, query_suffix: &str) -> Value {
    let per = per_page.max(1);
    let total_pages = ((total + per - 1) / per).max(1) as u32;
    let url_for = |p: u32| -> String {
        let mut u = if p <= 1 {
            base.to_string()
        } else {
            format!("{}page/{p}/", base)
        };
        if !query_suffix.is_empty() {
            u.push('?');
            u.push_str(query_suffix);
        }
        u
    };
    let mut items: Vec<Value> = Vec::new();
    let start = page.saturating_sub(2).max(1);
    let end = (start + 4).min(total_pages);
    for p in start..=end {
        items.push(json!({"n": p, "url": url_for(p), "current": p == page}));
    }
    json!({
        "page": page,
        "total_pages": total_pages,
        "total": total,
        "base": base,
        "first_url": url_for(1),
        "last_url": url_for(total_pages),
        "prev_url": if page > 1 { Some(url_for(page - 1)) } else { None::<String> },
        "next_url": if page < total_pages { Some(url_for(page + 1)) } else { None::<String> },
        "items": items,
    })
}

/// 取名字首字（英文首字母大写），空串落回 fallback；用于纸墨印章。
pub(crate) fn initial_of(s: &str, fallback: &str) -> String {
    match s.trim().chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => fallback.to_string(),
    }
}


/// 插件 `filter.head` / `filter.footer` 返回值 → 注入 HTML。
/// 约定返回 `{"html": "..."}`；也兼容直接返回 HTML 字符串。未挂钩子（原样返回）时为空串。
pub(crate) fn plugin_inject(out: &str, input: &str) -> String {
    if out == input || out.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(out) {
        Ok(Value::Object(map)) => map
            .get("html")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        Ok(Value::String(s)) => s,
        _ => out.to_string(),
    }
}

/// 给 `page` 补上 canonical/description 与 WordPress 风格条件标签（is_home/is_post/…）。
pub(crate) fn enrich_page(mut page: Value, site_url: &str, site_desc: &str) -> Value {
    if let Some(obj) = page.as_object_mut() {
        let kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let base_url = obj
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("/")
            .to_string();
        obj.insert("canonical".into(), json!(format!("{site_url}{base_url}")));
        if obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            obj.insert("description".into(), json!(site_desc));
        }
        obj.insert("is_home".into(), json!(kind == "home"));
        obj.insert("is_post".into(), json!(kind == "post"));
        obj.insert("is_page".into(), json!(kind == "page"));
        obj.insert("is_category".into(), json!(kind == "category"));
        obj.insert("is_tag".into(), json!(kind == "tag"));
        obj.insert("is_author".into(), json!(kind == "author"));
        obj.insert("is_search".into(), json!(kind == "search"));
        obj.insert(
            "is_archive".into(),
            json!(matches!(kind.as_str(), "archives" | "year" | "month" | "category" | "tag")),
        );
        obj.insert("is_404".into(), json!(kind == "404"));
    }
    page
}

pub(crate) fn flatten_comments(mut list: Vec<Comment>, content_author_id: i64) -> Vec<Value> {
    // 计算深度（按 parent 链；防御环）
    let parents: HashMap<i64, i64> = list.iter().map(|c| (c.id, c.parent_id)).collect();
    list.sort_by_key(|c| (c.created_at, c.id));
    let mut out = Vec::with_capacity(list.len());
    for c in &list {
        let mut depth = 0u32;
        let mut cur = c.parent_id;
        while cur != 0 && depth < 8 {
            depth += 1;
            match parents.get(&cur) {
                Some(p) => cur = *p,
                None => break,
            }
        }
        let is_author = c.author_id != 0 && content_author_id != 0 && c.author_id == content_author_id;
        out.push(json!({
            "id": c.id,
            "parent": c.parent_id,
            "depth": depth,
            "author": c.author,
            "initial": initial_of(&c.author, "客"),
            "url": c.url,
            "text": c.text,
            "created_at": c.created_at,
            "is_author": is_author,
        }));
    }
    out
}
