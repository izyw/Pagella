use super::*;

struct PageCore<'a> {
    st: &'a Arc<AppState>,
    rc: &'a RenderCtx,
    route: &'a Route,
    site: &'a crate::SiteOptions,
    rt: &'a ThemeRuntime,
    tz: chrono_tz::Tz,
    csp: &'a str,
    per_page_base: i64,
    base_ctx: &'a (dyn Fn(Value, Value) -> Value + Send + Sync),
}

impl<'a> PageCore<'a> {
    async fn home(&self) -> Result<CachedResponse> {
        let mut qf = query_filter_for(self.st, self.route, self.per_page_base).await;
        // 置顶：首页列表把 sticky 内容排在最前（仅在按时间排序时生效）
        qf.args.sticky_first = true;
        let page_no = qf.page;
        let per_page = qf.per_page;
        let total = repo::count_published_q(&self.st.db, "post", &qf.args).await?;
        let offset = (page_no as i64 - 1) * per_page;
        let posts = repo::list_published_q(&self.st.db, "post", &qf.args, per_page, offset).await?;
        let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
        let rels = repo::rels_for_contents(&self.st.db, &ids).await?;
        let mut cards: Vec<Value> = posts
            .iter()
            .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), self.site))
            .collect();
        attach_card_covers(self.st, &mut cards, &posts, self.site).await;
        let ctx = (self.base_ctx)(
            json!({"kind": "home", "title": self.site.get_or("site_name", "Pagella"), "page_no": page_no, "base_url": "/"}),
            json!({
                "posts": cards,
                "pagination": pagination(page_no, per_page, total, "/", ""),
                "metas": [],
                "query": "",
            }),
        );
        let html = self.rt.render("index.html", &ctx)?;
        let c = CachedResponse::html(200, html, page_cc(), Some(self.csp), self.rc.br && self.st.cfg.cache.static_br);
        Ok(c)
    }

    async fn by_slug(&self, slug: &str) -> Result<CachedResponse> {
        // 先找文章，再找独立页面（同 slug 不同 type 各自唯一）
        let found = match repo::content_by_slug(&self.st.db, "post", slug).await? {
            Some(c) if c.status == "publish" => Some(c),
            _ => match repo::content_by_slug(&self.st.db, "page", slug).await? {
                Some(c) if c.status == "publish" => Some(c),
                _ => None,
            },
        };
        match found {
            Some(c) => render_content(self.st, &c, self.route, self.rc, self.site, self.rt, self.tz, self.csp, self.base_ctx).await,
            None => render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await,
        }
    }

    async fn by_path(&self, path: &str, id: i64) -> Result<CachedResponse> {
        let found = if id > 0 {
            repo::content_by_id(&self.st.db, id).await?
        } else {
            let idx = self.st.path_index().await;
            match idx.get(path) {
                Some(cid) => repo::content_by_id(&self.st.db, *cid).await?,
                None => None,
            }
        };
        match found {
            Some(c) if c.status == "publish" => {
                render_content(self.st, &c, self.route, self.rc, self.site, self.rt, self.tz, self.csp, self.base_ctx).await
            }
            _ => render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await,
        }
    }

    async fn post_by_id(&self, id: i64, slug: &Option<String>) -> Result<CachedResponse> {
        let found = match repo::content_by_id(&self.st.db, id).await? {
            Some(c) if c.status == "publish" => c,
            _ => return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await,
        };
        if let Some(s) = slug {
            if s != &found.slug {
                return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
            }
        }
        render_content(self.st, &found, self.route, self.rc, self.site, self.rt, self.tz, self.csp, self.base_ctx).await
    }

    async fn taxonomy(&self, slug: &str) -> Result<CachedResponse> {
        let (tax, builtin_kind) = match self.route {
            Route::Category { .. } => ("category", Some("category")),
            Route::Tag { .. } => ("tag", Some("tag")),
            Route::TaxTerm { tax, .. } => (tax.as_str(), None),
            // 本分支只应进入三种 taxonomy 路由；防御性回 404，不要 unreachable panic（审计 #5）。
            _ => return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await,
        };
        let Some(meta) = repo::meta_by_slug(&self.st.db, tax, slug).await? else {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        };
        let qf = query_filter_for(self.st, self.route, self.per_page_base).await;
        let page_no = qf.page;
        let per_page = qf.per_page;
        let offset = (page_no as i64 - 1) * per_page;
        let types = site_ext::taxonomy_types(tax);
        // 层级分类法（内置分类或插件声明的 hierarchical 分类法）：聚合全部子孙术语
        let meta_ids = repo::meta_descendant_ids(&self.st.db, tax, meta.id)
            .await
            .unwrap_or_else(|_| vec![meta.id]);
        let total = repo::count_by_metaset_q(&self.st.db, &types, &meta_ids, &qf.args).await?;
        let posts = repo::list_by_metaset_q(&self.st.db, &types, &meta_ids, &qf.args, per_page, offset).await?;
        let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
        let rels = repo::rels_for_contents(&self.st.db, &ids).await?;
        let mut cards: Vec<Value> = posts
            .iter()
            .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), self.site))
            .collect();
        attach_card_covers(self.st, &mut cards, &posts, self.site).await;
        let base = format!("/{}/{}/", site_ext::tax_base(tax), meta.slug);
        let kind = builtin_kind.unwrap_or("archive");
        let mut page_val = json!({
            "kind": kind,
            "title": meta.name,
            "page_no": page_no,
            "base_url": base,
            "meta": meta_json(&meta),
            "taxonomy": tax,
        });
        if let Some(o) = page_val.as_object_mut() {
            o.insert("description".into(), json!(meta.description));
        }
        let ctx = (self.base_ctx)(
            page_val,
            json!({
                "posts": cards,
                "pagination": pagination(page_no, per_page, total, &base, ""),
                "metas": [meta_json(&meta)],
                "query": "",
            }),
        );
        let html = self.rt.render("index.html", &ctx)?;
        let c = CachedResponse::html(200, html, page_cc(), Some(self.csp), self.rc.br && self.st.cfg.cache.static_br);
        Ok(c)
    }

    async fn author(&self, slug: &str) -> Result<CachedResponse> {
        let Some(u) = repo::user_by_slug(&self.st.db, slug).await? else {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        };
        if u.activated == 0 || !matches!(u.role.as_str(), "admin" | "editor" | "author") {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        }
        let qf = query_filter_for(self.st, self.route, self.per_page_base).await;
        let page_no = qf.page;
        let per_page = qf.per_page;
        let offset = (page_no as i64 - 1) * per_page;
        let types: Vec<String> = Vec::new();
        let total = repo::count_by_author_q(&self.st.db, u.id, &types, &qf.args).await?;
        let posts = repo::list_by_author_q(&self.st.db, u.id, &types, &qf.args, per_page, offset).await?;
        let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
        let rels = repo::rels_for_contents(&self.st.db, &ids).await?;
        let mut cards: Vec<Value> = posts
            .iter()
            .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), self.site))
            .collect();
        attach_card_covers(self.st, &mut cards, &posts, self.site).await;
        let base = format!("/author/{}/", u.slug);
        let display = if u.screen_name.trim().is_empty() { u.name.clone() } else { u.screen_name.clone() };
        let author_json = json!({
            "id": u.id, "name": u.name, "slug": u.slug, "screen_name": u.screen_name,
            "display_name": display, "url": u.url, "role": u.role,
        });
        let ctx = (self.base_ctx)(
            json!({
                "kind": "author",
                "title": display,
                "page_no": page_no,
                "base_url": base,
                "author": author_json,
            }),
            json!({
                "posts": cards,
                "pagination": pagination(page_no, per_page, total, &base, ""),
                "metas": [],
                "query": "",
                "author": author_json,
            }),
        );
        let html = self.rt.render("index.html", &ctx)?;
        let c = CachedResponse::html(200, html, page_cc(), Some(self.csp), self.rc.br && self.st.cfg.cache.static_br);
        Ok(c)
    }

    async fn type_archive(&self, kind: &str) -> Result<CachedResponse> {
        let Some(t) = site_ext::type_def(kind) else {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        };
        let qf = query_filter_for(self.st, self.route, self.per_page_base).await;
        let page_no = qf.page;
        let per_page = qf.per_page;
        let offset = (page_no as i64 - 1) * per_page;
        let total = repo::count_published_q(&self.st.db, &t.name, &qf.args).await?;
        let posts = repo::list_published_q(&self.st.db, &t.name, &qf.args, per_page, offset).await?;
        let ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
        let rels = repo::rels_for_contents(&self.st.db, &ids).await?;
        let mut cards: Vec<Value> = posts
            .iter()
            .map(|p| card(p, rels.get(&p.id).map(|v| v.as_slice()).unwrap_or(&[]), self.site))
            .collect();
        attach_card_covers(self.st, &mut cards, &posts, self.site).await;
        let base = format!("/{}/", t.base);
        let mut page_val = json!({
            "kind": "archive",
            "title": t.label_or_name(),
            "page_no": page_no,
            "base_url": base,
            "content_type": t.name,
        });
        if let Some(o) = page_val.as_object_mut() {
            o.insert("description".into(), json!(t.description));
        }
        let ctx = (self.base_ctx)(
            page_val,
            json!({
                "posts": cards,
                "pagination": pagination(page_no, per_page, total, &base, ""),
                "metas": [],
                "query": "",
            }),
        );
        let html = self.rt.render("index.html", &ctx)?;
        let c = CachedResponse::html(200, html, page_cc(), Some(self.csp), self.rc.br && self.st.cfg.cache.static_br);
        Ok(c)
    }

    async fn single(&self, kind: &str, slug: &str) -> Result<CachedResponse> {
        let found = repo::content_by_slug(&self.st.db, kind, slug).await?;
        match found {
            Some(c) if c.status == "publish" => {
                render_content(self.st, &c, self.route, self.rc, self.site, self.rt, self.tz, self.csp, self.base_ctx).await
            }
            _ => render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await,
        }
    }

    async fn tags(&self) -> Result<CachedResponse> {
render_tags(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await
    }

    async fn archives(&self, page: u32) -> Result<CachedResponse> {
render_listing(
        self.st,
        self.route,
        self.rc,
        self.site,
        self.rt,
        self.tz,
        self.csp,
        self.base_ctx,
        "archives",
        "归档",
        "/archives/",
        None,
        page.max(1),
        self.per_page_base,
    )
    .await
    }

    async fn year(&self, year: i32, page: u32) -> Result<CachedResponse> {
        let Some((start, end)) = pagella_core::util::year_bounds(year, self.tz) else {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        };
        let base = format!("/archives/{year}/");
        render_listing(
            self.st,
            self.route,
            self.rc,
            self.site,
            self.rt,
            self.tz,
            self.csp,
            self.base_ctx,
            "year",
            &format!("{year} 年归档"),
            &base,
            Some((start, end)),
            page.max(1),
            self.per_page_base,
        )
        .await
    }

    async fn month(&self, year: i32, month: u32, page: u32) -> Result<CachedResponse> {
        let Some((start, end)) = pagella_core::util::month_bounds(year, month, self.tz) else {
            return render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await;
        };
        let base = format!("/archives/{year}/{month:02}/");
        render_listing(
            self.st,
            self.route,
            self.rc,
            self.site,
            self.rt,
            self.tz,
            self.csp,
            self.base_ctx,
            "month",
            &format!("{year} 年 {month} 月归档"),
            &base,
            Some((start, end)),
            page.max(1),
            self.per_page_base,
        )
        .await
    }

    async fn search(&self, q: &str, cat: &String, tag: &String, year: i32) -> Result<CachedResponse> {
        let qf = query_filter_for(self.st, self.route, self.per_page_base).await;
        let page_no = qf.page;
        let per_page = qf.per_page;
        let min_len = self.site.int("search_min_len", 2).max(1) as usize;
        let q_trim = q.trim().to_string();
        let mut posts: Vec<Value> = Vec::new();
        let mut total = 0i64;
        let mut too_short = false;
        let year_offset = {
            use chrono::Offset;
            chrono::Utc::now().with_timezone(&self.site.tz()).offset().fix().local_minus_utc() as i64
        };
        let filter = repo::SearchFilter { category: cat.clone(), tag: tag.clone(), year, year_offset };
        let mut facets = repo::SearchFacets::default();
        if !q_trim.is_empty() {
            if q_trim.chars().count() < min_len {
                too_short = true;
            } else {
                let offset = (page_no as i64 - 1) * per_page;
                let (hits, cnt) = repo::search_full(&self.st.db, &q_trim, &qf.args, &filter, per_page, offset).await?;
                total = cnt;
                facets = repo::search_facets(&self.st.db, &q_trim, &qf.args, year_offset).await.unwrap_or_default();
                let hit_ids: Vec<i64> = hits.iter().map(|h| h.id).collect();
                let hit_cats = repo::first_category_slugs(&self.st.db, &hit_ids).await.unwrap_or_default();
                for h in &hits {
                    let mut cardv = search_card(h, self.site, hit_cats.get(&h.id).map(String::as_str).unwrap_or(""));
                    if let Some(obj) = cardv.as_object_mut() {
                        if let Some(u) = obj.get("url").and_then(|x| x.as_str()).map(|x| x.to_string()) {
                            let with_anchor = if !h.anchor.is_empty() { format!("{u}#{}", h.anchor) } else { u };
                            obj.insert("url".into(), json!(with_anchor));
                            obj.insert("permalink".into(), json!(with_anchor));
                            obj.insert("anchor".into(), json!(h.anchor));
                            obj.insert("section".into(), json!(h.section));
                        }
                    }
                    posts.push(cardv);
                }
            }
        }
        let qs = crate::http_util::encode_query(&[("q", &q_trim)]);
        let ctx = (self.base_ctx)(
            json!({
                "kind": "search",
                "title": format!("搜索：{q_trim}"),
                "page_no": page_no,
                "base_url": "/search",
            }),
            json!({
                "posts": posts,
                "pagination": pagination_search(page_no, per_page, total, &q_trim),
                "metas": [],
                "query": q_trim,
                "result_total": total,
                "too_short": too_short,
                "min_len": min_len,
                "search_qs": qs,
                "facets": facets,
                "active_filters": {"category": cat, "tag": tag, "year": year},
            }),
        );
        let html = self.rt.render("index.html", &ctx)?;
        // 浏览器侧 no-store（不落盘）；服务端由 render_route 放进独立的搜索结果缓存（随 epoch 失效），并生成 br 压缩体
        Ok(CachedResponse::html(200, html, "no-store", Some(self.csp), self.rc.br && self.st.cfg.cache.static_br))
    }

    async fn not_found(&self) -> Result<CachedResponse> {
render_not_found(self.st, self.rc, self.site, self.rt, self.csp, self.base_ctx).await
    }
}

pub(crate) async fn render_uncached_core(st: &Arc<AppState>, route: &Route, rc: &RenderCtx) -> Result<CachedResponse> {
    let site = st.site_opts();
    let rt = st.themes.runtime();
    // 站点时区直接用选项快照预解析的 Tz；仅当调用方显式传入不同时区时才解析字符串。
    let tz = if rc.tz.as_ref() == site.tz_name_str() {
        site.tz()
    } else {
        tz_parse(&rc.tz).unwrap_or(chrono_tz::UTC)
    };
    let tz_name = rc.tz.clone();
    let csp = csp_with_nonce(&rc.nonce);
    st.stats
        .render_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let per_page_base = site.int("posts_per_page", 10).max(1);

    // 插件注入点：filter.head / filter.footer（每次未命中渲染求值一次）。
    let route_kind = match route {
        Route::Home { .. } => "home",
        Route::PostById { .. } | Route::BySlug { .. } | Route::ByPath { .. } => "post",
        Route::Category { .. } => "category",
        Route::Tag { .. } => "tag",
        Route::Author { .. } => "author",
        Route::TypeArchive { .. } | Route::TaxTerm { .. } => "archive",
        Route::Archives { .. } | Route::Year { .. } | Route::Month { .. } => "archive",
        Route::Tags => "tags",
        Route::Single { .. } => "post",
        Route::Search { .. } => "search",
        Route::NotFound => "404",
    };
    // 无插件挂载 filter.head/footer 时直接返回空串，跳过插件调度与输入 JSON 构造。
    let mut plugin_head = String::new();
    let mut plugin_footer = String::new();
    if st.plugins.has_hook("filter.head") {
        let head_in = json!({"page_type": route_kind, "url": route.canonical_path()}).to_string();
        let head_out = st.plugins.run_filter("filter.head", &st.db, &head_in).await;
        plugin_head = plugin_inject(&head_out, &head_in);
    }
    if st.plugins.has_hook("filter.footer") {
        let foot_in = "{}";
        let foot_out = st.plugins.run_filter("filter.footer", &st.db, foot_in).await;
        plugin_footer = plugin_inject(&foot_out, foot_in);
    }

    // 0.8.1：widgets 以 Arc 共享（读缓存不再深拷贝）；site / theme_settings 直接复用预解析 JSON；
    // 时区名、站点 URL/描述等全部来自选项快照，不在每次渲染中重复解析字符串或查 HashMap。
    let widgets: Arc<Value> = widgets_snapshot(st, &site).await;
    let user_ctx = match &rc.user {
        Some(u) => json!({
            "logged_in": true, "id": u.id, "name": u.name, "screen_name": u.screen_name,
            "mail": u.mail, "role": u.role, "is_admin": u.role == "admin",
        }),
        None => json!({"logged_in": false, "id": 0, "name": "", "role": "", "is_admin": false}),
    };
    let site_url_trim = site.site_url_trimmed();
    let site_desc = site.site_desc();
    let site_json_val = site.site_json();
    let theme_settings_val = &rt.settings_json;
    let current_year = pagella_core::util::fmt_local(now(), tz, "%Y");

    let base_ctx = |page: Value, extra: Value| -> Value {
        let mut m = serde_json::Map::with_capacity(20);
        m.insert("site".into(), site_json_val.clone());
        m.insert("page".into(), enrich_page(page, site_url_trim, site_desc));
        m.insert("timezone".into(), json!(tz_name.as_ref()));
        m.insert("csp_nonce".into(), json!(rc.nonce.as_ref()));
        m.insert("csrf_token".into(), json!(rc.csrf_token.as_ref()));
        m.insert("theme_settings".into(), theme_settings_val.clone());
        m.insert("current_year".into(), json!(current_year.as_str()));
        m.insert("app_version".into(), json!(APP_VERSION));
        m.insert("now_ts".into(), json!(rc.now_ts));
        m.insert("archive_groups".into(), json!([]));
        m.insert("widgets".into(), (*widgets).clone());
        m.insert("user".into(), user_ctx.clone());
        m.insert("plugin_head".into(), json!(plugin_head));
        m.insert("plugin_footer".into(), json!(plugin_footer));
        // 移动而非逐个 clone：extra 常含文章正文（post / page_content），逐个克隆会整串复制多份。
        if let Value::Object(obj) = extra {
            for (k, v) in obj {
                m.insert(k, v);
            }
        }
        Value::Object(m)
    };


    let core = PageCore {
        st,
        rc,
        route,
        site: &site,
        rt: &rt,
        tz,
        csp: &csp,
        per_page_base,
        base_ctx: &base_ctx,
    };
    match route {
        Route::Home { .. } => core.home().await,
        Route::BySlug { slug } => core.by_slug(slug.as_str()).await,
        Route::ByPath { path, id } => core.by_path(path.as_str(), *id).await,
        Route::PostById { id, slug } => core.post_by_id(*id, slug).await,
        Route::Category { slug, .. } | Route::Tag { slug, .. } | Route::TaxTerm { slug, .. } => {
            core.taxonomy(slug.as_str()).await
        }
        Route::Author { slug, .. } => core.author(slug.as_str()).await,
        Route::TypeArchive { kind, .. } => core.type_archive(kind.as_str()).await,
        Route::Single { kind, slug } => core.single(kind.as_str(), slug.as_str()).await,
        Route::Tags => core.tags().await,
        Route::Archives { page } => core.archives(*page).await,
        Route::Year { year, page } => core.year(*year, *page).await,
        Route::Month { year, month, page } => core.month(*year, *month, *page).await,
        Route::Search { q, cat, tag, year, .. } => core.search(q.as_str(), cat, tag, *year).await,
        Route::NotFound => core.not_found().await,
    }
}
