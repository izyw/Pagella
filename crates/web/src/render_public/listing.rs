use super::*;

#[allow(clippy::too_many_arguments)]
/// 全站标签云（`/tags/`）：仅当主题提供 `tags.html` 模板时渲染；否则与未知路由一样落到 404。
pub(crate) async fn render_tags(
    st: &Arc<AppState>,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    if !rt.has_template("tags.html") {
        return render_not_found(st, rc, site, rt, csp, base_ctx).await;
    }
    let rows = repo::meta_list(&st.db, "tag").await?;
    let total = rows.iter().filter(|m| m.count > 0).count();
    let mut tags: Vec<Value> = rows
        .iter()
        .filter(|m| m.count > 0)
        .map(meta_json)
        .collect();
    // 默认按文章数降序（同数按名称升序），前端可切换为按名称排序。
    tags.sort_by(|a, b| {
        let ca = a.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        let cb = b.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        cb.cmp(&ca).then_with(|| {
            let na = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let nb = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
            na.cmp(nb)
        })
    });
    let ctx = base_ctx(
        json!({"kind": "tags", "title": "标签", "page_no": 1, "base_url": "/tags/"}),
        json!({
            "tags": tags,
            "tag_total": total,
            "posts": [],
            "archive_groups": [],
            "pagination": json!({"page": 1, "total_pages": 1, "total": 0, "items": []}),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("tags.html", &ctx)?;
    Ok(CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn render_listing(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    tz: chrono_tz::Tz,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
    kind: &str,
    title: &str,
    base: &str,
    range: Option<(i64, i64)>,
    _page_no: u32,
    per_page: i64,
) -> Result<CachedResponse> {
    let qf = query_filter_for(st, route, per_page).await;
    let page_no = qf.page;
    let per_page = qf.per_page;
    let offset = (page_no as i64 - 1) * per_page;
    let (posts, total) = match range {
        Some((start, end)) => (
            repo::list_by_range_q(&st.db, start, end, &qf.args, per_page, offset).await?,
            repo::count_by_range_q(&st.db, start, end, &qf.args).await?,
        ),
        None => (
            repo::list_published_q(&st.db, "post", &qf.args, per_page, offset).await?,
            repo::count_published_q(&st.db, "post", &qf.args).await?,
        ),
    };
    let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
    let rels = repo::rels_for_contents(&st.db, &ids).await?;
    let mut cards: Vec<Value> = posts
        .iter()
        .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), site))
        .collect();
    attach_card_covers(st, &mut cards, &posts, site).await;
    // 归档类页面按年分组（当前页内），组内计数取全站该年真实篇数
    let archive_groups: Vec<Value> = match route {
        Route::Archives { .. } => {
            let mut groups: Vec<(i32, String, Vec<Value>)> = Vec::new();
            for (p, cardv) in posts.iter().zip(cards.iter()) {
                let ys = pagella_core::util::fmt_local(p.created_at, tz, "%Y");
                let y: i32 = ys.parse().unwrap_or(0);
                match groups.last_mut() {
                    Some((gy, _, list)) if *gy == y => list.push(cardv.clone()),
                    _ => groups.push((y, ys, vec![cardv.clone()])),
                }
            }
            let mut out = Vec::with_capacity(groups.len());
            for (y, ys, list) in groups {
                let count = match pagella_core::util::year_bounds(y, tz) {
                    Some((s, e)) => repo::count_by_range(&st.db, s, e)
                        .await
                        .unwrap_or(list.len() as i64),
                    None => list.len() as i64,
                };
                out.push(json!({"title": format!("{ys} 年"), "year": y, "count": count, "posts": list}));
            }
            out
        }
        Route::Year { .. } => vec![json!({"title": title.trim_end_matches(" 年归档"), "count": total, "posts": cards})],
        Route::Month { year, month, .. } => {
            vec![json!({"title": format!("{year} 年 {month} 月"), "count": total, "posts": cards})]
        }
        _ => Vec::new(),
    };
    let ctx = base_ctx(
        json!({"kind": kind, "title": title, "page_no": page_no, "base_url": base}),
        json!({
            "posts": cards,
            "archive_groups": archive_groups,
            "pagination": pagination(page_no, per_page, total, base, ""),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("index.html", &ctx)?;
    let c = CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br);
    Ok(c)
}
