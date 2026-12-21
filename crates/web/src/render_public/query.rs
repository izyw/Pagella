use super::*;

/// `filter.query_args` 生效后的分页与过滤参数。
pub(crate) struct QFilter {
    pub(crate) page: u32,
    pub(crate) per_page: i64,
    pub(crate) args: repo::QueryArgs,
}

impl QFilter {
    fn variant(&self) -> String {
        let raw = serde_json::to_string(&(&self.page, &self.per_page, &self.args)).unwrap_or_default();
        pagella_core::util::sha256_hex(raw.as_bytes())[..12].to_string()
    }
}

/// 路由 → (kind, page, category_id/tag_id/year/month/q)，仅用于构造 filter.query_args 入参。
pub(crate) async fn query_filter_for(st: &Arc<AppState>, route: &Route, per_page: i64) -> QFilter {
    let base = QFilter { page: 1, per_page: per_page.max(1), args: repo::QueryArgs::default() };
    if !st.plugins.has_hook("filter.query_args") {
        return match route {
            Route::Home { page } | Route::Category { page, .. } | Route::Tag { page, .. }
            | Route::Author { page, .. } | Route::TypeArchive { page, .. }
            | Route::TaxTerm { page, .. } | Route::Archives { page } | Route::Year { page, .. }
            | Route::Month { page, .. } | Route::Search { page, .. } => {
                QFilter { page: (*page).max(1), ..base }
            }
            _ => base,
        };
    }
    let (kind, page, cat_id, tag_id, year, month, q) = match route {
        Route::Home { page } => ("home", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::Author { page, .. } => ("author", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::TypeArchive { page, .. } => ("archive", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::TaxTerm { slug, page, .. } => {
            let id = repo::meta_by_slug(&st.db, "category", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("taxonomy", (*page).max(1), 0, 0, 0, 0, format!("{}:{id}", ""))
        }
        Route::Category { slug, page } => {
            let id = repo::meta_by_slug(&st.db, "category", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("category", (*page).max(1), id, 0, 0, 0, String::new())
        }
        Route::Tag { slug, page } => {
            let id = repo::meta_by_slug(&st.db, "tag", slug).await.ok().flatten().map(|m| m.id).unwrap_or(0);
            ("tag", (*page).max(1), 0, id, 0, 0, String::new())
        }
        Route::Archives { page } => ("archive", (*page).max(1), 0, 0, 0, 0, String::new()),
        Route::Year { year, page } => ("archive", (*page).max(1), 0, 0, *year, 0, String::new()),
        Route::Month { year, month, page } => ("archive", (*page).max(1), 0, 0, *year, *month as i32, String::new()),
        Route::Search { q, page, .. } => ("search", (*page).max(1), 0, 0, 0, 0, q.trim().to_string()),
        _ => return base,
    };
    let input = json!({
        "kind": kind, "page": page, "per_page": base.per_page, "sort": "newest",
        "include_ids": [], "exclude_ids": [],
        "category_id": cat_id, "tag_id": tag_id, "year": year, "month": month, "q": q,
    })
    .to_string();
    let out = st.plugins.run_filter("filter.query_args", &st.db, &input).await;
    let mut qf = QFilter { page, per_page: base.per_page, args: repo::QueryArgs::default() };
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return qf };
    let Some(o) = v.as_object() else { return qf };
    if let Some(p) = o.get("page").and_then(|x| x.as_i64()) {
        if p >= 1 {
            qf.page = p.min(1_000_000) as u32;
        }
    }
    if let Some(pp) = o.get("per_page").and_then(|x| x.as_i64()) {
        qf.per_page = pp.clamp(1, 50);
    }
    if let Some(s) = o.get("sort").and_then(|x| x.as_str()) {
        if matches!(s, "newest" | "oldest" | "views") {
            qf.args.sort = if s == "newest" { String::new() } else { s.to_string() };
        }
    }
    for (key, dst) in [("include_ids", 0), ("exclude_ids", 1)] {
        let Some(arr) = o.get(key).and_then(|x| x.as_array()) else { continue };
        let mut list: Vec<i64> = Vec::new();
        for id in arr.iter().filter_map(|x| x.as_i64()) {
            if id > 0 && !list.contains(&id) {
                list.push(id);
            }
            if list.len() >= 200 {
                break;
            }
        }
        if dst == 0 {
            qf.args.include_ids = list;
        } else {
            qf.args.exclude_ids = list;
        }
    }
    // exclude 优先：同一 id 在两边出现时按排除处理
    qf.args.include_ids.retain(|i| !qf.args.exclude_ids.contains(i));
    qf
}

/// 缓存键中的查询参数变体（未挂载钩子时返回空串，键与历史完全一致）。
pub(crate) async fn query_variant(st: &Arc<AppState>, route: &Route) -> String {
    if !st.plugins.has_hook("filter.query_args") {
        return String::new();
    }
    let per = st.site_opts().int("posts_per_page", 10).max(1);
    let qf = query_filter_for(st, route, per).await;
    format!("|q{}", qf.variant())
}

/// filter.page 的 `page_type`：内容页区分 post / page（仅在钩子挂载时查库）。
pub(crate) async fn page_type_for(st: &Arc<AppState>, route: &Route) -> &'static str {
    match route {
        Route::Home { .. } => "home",
        Route::Category { .. } => "category",
        Route::Tag { .. } => "tag",
        Route::Author { .. } => "author",
        Route::TypeArchive { .. } | Route::TaxTerm { .. } => "archive",
        Route::Archives { .. } | Route::Year { .. } | Route::Month { .. } => "archive",
        Route::Tags => "tags",
        Route::Single { kind, .. } => {
            if kind == "page" {
                "page"
            } else {
                "post"
            }
        }
        Route::Search { .. } => "search",
        Route::NotFound => "404",
        Route::BySlug { slug } => {
            if repo::content_by_slug(&st.db, "post", slug).await.ok().flatten().is_some() {
                "post"
            } else if repo::content_by_slug(&st.db, "page", slug).await.ok().flatten().is_some() {
                "page"
            } else {
                "404"
            }
        }
        Route::ByPath { id, .. } | Route::PostById { id, .. } => {
            if *id > 0 {
                match repo::content_by_id(&st.db, *id).await.ok().flatten() {
                    Some(c) if c.r#type == "page" => "page",
                    _ => "post",
                }
            } else {
                "post"
            }
        }
    }
}

/// filter.comment_list：渲染前的评论列表过滤（只采纳原列表内的 id，可调序/删减/改 author/url/text/parent）。
pub(crate) async fn filter_comment_list(st: &Arc<AppState>, post_id: i64, comments: Vec<Value>) -> Vec<Value> {
    if !st.plugins.has_hook("filter.comment_list") {
        return comments;
    }
    let input = json!({"post_id": post_id, "comments": comments}).to_string();
    let out = st.plugins.run_filter("filter.comment_list", &st.db, &input).await;
    if out == input {
        return comments;
    }
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return comments };
    let Some(arr) = v.get("comments").and_then(|x| x.as_array()) else { return comments };
    let orig: HashMap<i64, &Value> = comments
        .iter()
        .filter_map(|c| Some((c.get("id")?.as_i64()?, c)))
        .collect();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut result: Vec<Value> = Vec::with_capacity(arr.len().min(500));
    for item in arr.iter().take(500) {
        let Some(id) = item.get("id").and_then(|x| x.as_i64()) else { continue };
        let Some(base) = orig.get(&id) else { continue };
        if !seen.insert(id) {
            continue;
        }
        let orig_parent = base.get("parent").and_then(|x| x.as_i64()).unwrap_or(0);
        let parent = match item.get("parent").and_then(|x| x.as_i64()) {
            Some(p) if p == 0 || orig.contains_key(&p) => p,
            _ => orig_parent,
        };
        let orig_author = base.get("author").and_then(|x| x.as_str()).unwrap_or("");
        let author = item.get("author").and_then(|x| x.as_str()).unwrap_or(orig_author);
        let url = item
            .get("url")
            .and_then(|x| x.as_str())
            .unwrap_or(base.get("url").and_then(|x| x.as_str()).unwrap_or(""));
        let text = item
            .get("text")
            .and_then(|x| x.as_str())
            .unwrap_or(base.get("text").and_then(|x| x.as_str()).unwrap_or(""));
        let initial = if author == orig_author {
            base.get("initial").cloned().unwrap_or_else(|| json!(initial_of(author, "客")))
        } else {
            json!(initial_of(author, "客"))
        };
        let mut c = (*base).clone();
        if let Some(o) = c.as_object_mut() {
            o.insert("parent".into(), json!(parent));
            o.insert("author".into(), json!(author));
            o.insert("initial".into(), initial);
            o.insert("url".into(), json!(url));
            o.insert("text".into(), json!(text));
        }
        result.push(c);
    }
    result
}

pub(crate) fn pagination_search(page: u32, per_page: i64, total: i64, q: &str) -> Value {
    let per = per_page.max(1);
    let total_pages = ((total + per - 1) / per).max(1) as u32;
    let url_for = |p: u32| -> String {
        let qs = crate::http_util::encode_query(&[("q", q), ("page", &p.to_string())]);
        format!("/search?{qs}")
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
        "base": "/search",
        "first_url": url_for(1),
        "last_url": url_for(total_pages),
        "prev_url": if page > 1 { Some(url_for(page - 1)) } else { None::<String> },
        "next_url": if page < total_pages { Some(url_for(page + 1)) } else { None::<String> },
        "items": items,
    })
}

pub(crate) fn search_card(h: &SearchHit, site: &crate::SiteOptions, category_slug: &str) -> Value {
    // FTS snippet 里的 <mark> 是唯一允许的标签：先整体转义再还原 mark
    let snippet = pagella_render::escape_html(&h.snippet)
        .replace("&lt;mark&gt;", "<mark>")
        .replace("&lt;/mark&gt;", "</mark>");
    let c = Content {
        lang: String::new(),
        translation_key: String::new(),
        id: h.id,
        title: h.title.clone(),
        title_raw: h.title.clone(),
        slug: h.slug.clone(),
        r#type: "post".to_string(),
        status: "publish".to_string(),
        author_id: 0,
        created_at: h.created_at,
        modified_at: h.created_at,
        text: String::new(),
        html: String::new(),
        html_hash: String::new(),
        excerpt: h.excerpt.clone(),
        comments_num: h.comments_num,
        views: 0,
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: String::new(),
        sticky: 0,
    };
    let mut v = card(&c, &[], site);
    let u = permalink(&c, site, category_slug);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("url".into(), json!(u));
        obj.insert("permalink".into(), json!(u));
        obj.insert("snippet_html".into(), json!(snippet));
    }
    v
}
