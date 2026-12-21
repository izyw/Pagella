use super::*;

/// 路由所属缓存桶（`/healthz` 分桶统计口径）：
/// 列表页（首页/分类/标签/作者/类型归档/术语归档/归档）→ `List`；
/// 其余（文章/页面/自定义类型单篇/404）→ `Post`；搜索走独立缓存（`Search`）。
pub fn route_cache_bucket(route: &Route) -> CacheBucket {
    match route {
        Route::Home { .. }
        | Route::Category { .. }
        | Route::Tag { .. }
        | Route::Author { .. }
        | Route::TypeArchive { .. }
        | Route::TaxTerm { .. }
        | Route::Tags
        | Route::Archives { .. }
        | Route::Year { .. }
        | Route::Month { .. } => CacheBucket::List,
        _ => CacheBucket::Post,
    }
}

/// 写缓存键的版本后缀并返回该键登记的失效组（内容页=内容 id；列表/单篇/404 共用 `LIST_GROUP`=0）：
/// - 内容页：`c{评论版本}`（按该内容 2 秒去抖；版本推进时主动失效旧键）；
/// - 列表页：`l{列表版本}`（评论写入 / 浏览计数落盘后 2 秒去抖递增；版本推进时清空列表缓存，
///   取代 0.8.1 的 `l{now()/5}` 时间桶——低频站列表页不再每 5 秒换键、命中率不再恒为 0）；
/// - 其它（404、按 slug 的自定义单篇等）：固定 `c0`（随列表版本推进一并失效）。
pub(crate) fn write_cache_variant(st: &AppState, route: &Route, out: &mut impl std::fmt::Write) -> i64 {
    match route {
        Route::ByPath { id, .. } | Route::PostById { id, .. } if *id > 0 => {
            let _ = write!(out, "c{}", st.comment_ver(*id));
            *id
        }
        Route::Home { .. }
        | Route::Category { .. }
        | Route::Tag { .. }
        | Route::Author { .. }
        | Route::TypeArchive { .. }
        | Route::TaxTerm { .. }
        | Route::Tags
        | Route::Archives { .. }
        | Route::Year { .. }
        | Route::Month { .. } => {
            let _ = write!(out, "l{}", st.list_cache_ver());
            LIST_GROUP
        }
        _ => {
            let _ = out.write_str("c0");
            LIST_GROUP
        }
    }
}

pub(crate) fn note_cache_stat(st: &AppState, bucket: CacheBucket, outcome: CacheOutcome) -> &'static str {
    st.cache.stats().note(bucket, outcome)
}

/// 渲染一个公开路由（命中缓存则直接返回 `Arc<CachedResponse>`，零深拷贝）。
/// 搜索走独立结果缓存（容量淘汰、随 epoch 失效 + br，0.8.2 起无固定 TTL）。
pub async fn render_route(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    render_route_inner(st, route, Some(rc), allow_cache).await
}

/// 匿名公开页入口：缓存命中路径不提前构造 nonce/CSRF/时区与 `RenderCtx`，
/// 只有真正未命中需要渲染时才派生（按天令牌 + 时区快照）。
pub async fn render_route_anon(
    st: &Arc<AppState>,
    route: &Route,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    render_route_inner(st, route, None, allow_cache).await
}

pub(crate) fn clone_render_ctx(rc: &RenderCtx) -> RenderCtx {
    RenderCtx {
        nonce: rc.nonce.clone(),
        csrf_token: rc.csrf_token.clone(),
        tz: rc.tz.clone(),
        user: rc.user.clone(),
        count_view: rc.count_view,
        br: rc.br,
        now_ts: rc.now_ts,
    }
}

pub(crate) async fn render_route_inner(
    st: &Arc<AppState>,
    route: &Route,
    rc: Option<&RenderCtx>,
    allow_cache: bool,
) -> Result<(Arc<CachedResponse>, &'static str)> {
    // 搜索词统计：只在搜索页实际走到渲染时累计（缓存命中 / 静态页不重复计），用于后台「搜索热词」。
    if let Route::Search { q, .. } = route {
        let _ = repo::search_stats_record(&st.db, q).await;
    }
    if allow_cache && st.cfg.cache.html_cache {
        // 0.8.1：缓存键直接写入栈上 KeyBuf（常见键不分配堆内存）；先 `peek` 查一次，
        // 命中立即返回，不再克隆 Route / RenderCtx / AppState 或构造单飞闭包。
        let mut kb = KeyBuf::new();
        if let Route::Search { q, page, cat, tag, year, .. } = route {
            let qn = q.trim();
            let qv = if st.plugins.has_hook("filter.query_args") {
                query_variant(st, route).await
            } else {
                String::new()
            };
            st.with_site(|site| {
                let _ = write!(
                    kb,
                    "s:{}:{}:{}:{}:{}:{}{}:{}:{}:{}",
                    site.epoch(),
                    RENDERER_VERSION,
                    site.theme_str(),
                    page,
                    qn.chars().count(),
                    qn,
                    qv,
                    cat,
                    tag,
                    year
                );
            });
            if let Some(res) = st.cache.peek_search(kb.as_str()).await {
                let status = note_cache_stat(st, CacheBucket::Search, CacheOutcome::Hit);
                return Ok((res, status));
            }
            let rc2 = match rc {
                Some(r) => clone_render_ctx(r),
                None => crate::public::anonymous_render_ctx(st),
            };
            let st2 = st.clone();
            let route2 = route.clone();
            let (res, outcome) = st
                .cache
                .get_or_try_search(kb.as_str(), || async move {
                    let st3 = st2.clone();
                    render_uncached(&st3, &route2, &rc2, true)
                        .await
                        .map_err(|e| format!("{e:#}"))
                })
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let status = note_cache_stat(st, CacheBucket::Search, outcome);
            return Ok((res, status));
        }
        if route.is_cacheable() {
            let bucket = route_cache_bucket(route);
            let prefix = if bucket == CacheBucket::List { 'l' } else { 'p' };
            st.with_site(|site| {
                let _ = write!(kb, "{prefix}:{}:{}:{}:", site.epoch(), RENDERER_VERSION, site.theme_str());
            });
            let _ = route.write_canonical_path(&mut kb);
            let _ = kb.write_str(":-:");
            let group = write_cache_variant(st, route, &mut kb);
            if st.plugins.has_hook("filter.query_args") {
                let qv = query_variant(st, route).await;
                let _ = kb.write_str(&qv);
            }
            if let Some(res) = st.cache.peek(kb.as_str()).await {
                let status = note_cache_stat(st, bucket, CacheOutcome::Hit);
                return Ok((res, status));
            }
            let rc2 = match rc {
                Some(r) => clone_render_ctx(r),
                None => crate::public::anonymous_render_ctx(st),
            };
            let st2 = st.clone();
            let route2 = route.clone();
            let (res, outcome) = st
                .cache
                .get_or_try(kb.as_str(), || async move {
                    let st3 = st2.clone();
                    render_uncached(&st3, &route2, &rc2, true)
                        .await
                        .map_err(|e| format!("{e:#}"))
                })
                .await
                .map_err(|e| anyhow!("{e}"))?;
            if outcome != CacheOutcome::Hit {
                // 新条目登记到失效组：版本推进时精确移除旧键（0.8.2；未命中的等待者不重复登记）。
                st.cache.register_key(group, kb.as_str());
            }
            let status = note_cache_stat(st, bucket, outcome);
            return Ok((res, status));
        }
    }
    let rc_owned;
    let rc_ref: &RenderCtx = match rc {
        Some(r) => r,
        None => {
            rc_owned = crate::public::anonymous_render_ctx(st);
            &rc_owned
        }
    };
    let c = render_uncached(st, route, rc_ref, allow_cache).await?;
    st.cache
        .stats()
        .bypass
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok((Arc::new(c), "bypass"))
}

/// 缓存未命中统一入口：匿名静态候选页若落盘文件缺失，交给独立静态重建线程补建，
/// 绝不在 HTTP 请求线程同步写文件/做 q=11 压缩（0.6.4 压测中这是高并发卡顿数秒的直接原因）。
/// `use_permit`：请求路径的渲染受 `render_sem` 并发闸门约束；静态重建（`allow_cache=false`）
/// 只在独立 `pagella-static` 单线程里串行执行，天然单并发，不再占用请求渲染的并发预算。
pub(crate) async fn render_uncached(
    st: &Arc<AppState>,
    route: &Route,
    rc: &RenderCtx,
    use_permit: bool,
) -> Result<CachedResponse> {
    // 限制同时进行的动态渲染/压缩数量：600 并发缓存未命中时避免内存随并发线性膨胀。
    let _permit = if use_permit {
        Some(
            st.render_sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| anyhow!("渲染并发闸门已关闭"))?,
        )
    } else {
        None
    };
    let mut c = render_uncached_core(st, route, rc).await?;
    // filter.page：整页 HTML 渲染后、进缓存与静态落盘之前的统一出口（仅 text/html 公开页）
    if c.content_type.starts_with("text/html") && st.plugins.has_hook("filter.page") {
        let page_type = page_type_for(st, route).await;
        let html = String::from_utf8_lossy(&c.body_raw).to_string();
        let input = json!({
            "page_type": page_type,
            "url": route.canonical_path(),
            "status": c.status,
            "html": html,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.page", &st.db, &input).await;
        if out != input {
            if let Some(new_html) = pagella_plugin::filter_field(&out, "html") {
                if new_html != html && new_html.len() <= 2 * 1024 * 1024 {
                    c = CachedResponse::rebuild_body(c.status, &c.content_type, new_html, c.headers.clone(), rc.br && st.cfg.cache.static_br);
                }
            }
        }
    }
    let probe = route.canonical_path();
    if rc.count_view
        && c.status == 200
        && route.is_static_eligible()
        && st.cfg.cache.static_pages
        && !tokio::fs::try_exists(crate::static_pages::file_for(&st.static_dir, &probe))
            .await
            .unwrap_or(false)
    {
        st.schedule_static_paths([probe]);
    }
    Ok(c)
}

/// 侧栏小工具数据（recent_posts / categories / tags）快照：按 `content_epoch` 缓存 30 秒。
/// 原先每次缓存未命中渲染都要做 4 次查询（list_published + first_category_slugs + meta_list×2）
/// 并重新构造 JSON；内容/分类/标签/站点设置的写路径都会 bump epoch 使快照立即失效，
/// 评论增删不改 epoch 且不影响这些数据（卡片不展示评论数），30 秒 TTL 仅作兜底。
pub(crate) const WIDGETS_TTL_SECS: i64 = 30;

pub(crate) async fn widgets_snapshot(st: &Arc<AppState>, site: &crate::SiteOptions) -> Arc<Value> {
    let epoch = site.epoch();
    let t = now();
    {
        let g = st.widgets_cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some((e, at, v)) = g.as_ref() {
            if *e == epoch && t - *at < WIDGETS_TTL_SECS {
                return v.clone();
            }
        }
    }
    let recent = repo::list_published(&st.db, "post", 5, 0).await.unwrap_or_default();
    let recent_ids: Vec<i64> = recent.iter().map(|p| p.id).collect();
    let recent_cats = repo::first_category_slugs(&st.db, &recent_ids).await.unwrap_or_default();
    let widgets = Arc::new(json!({
        "recent_posts": recent.iter().map(|p| json!({
            "id": p.id, "title": p.title,
            "url": permalink(p, site, recent_cats.get(&p.id).map(String::as_str).unwrap_or("")),
            "created_at": p.created_at, "excerpt": p.excerpt,
        })).collect::<Vec<_>>(),
        "categories": repo::meta_list(&st.db, "category").await.unwrap_or_default().iter().map(meta_json).collect::<Vec<_>>(),
        "tags": repo::meta_list(&st.db, "tag").await.unwrap_or_default().iter().map(meta_json).collect::<Vec<_>>(),
    }));
    *st.widgets_cache.write().unwrap_or_else(|e| e.into_inner()) = Some((epoch, t, widgets.clone()));
    widgets
}
