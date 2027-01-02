use super::*;

/// 内容页稳定数据包（按站点选项 epoch 缓存；命中时校验 `modified_at`）。
/// 分类/标签、作者名、永久链接、上一篇/下一篇、自定义字段、SEO 描述与 JSON-LD
/// 均为内容版本内的稳定数据：同版本重渲染（评论失效、列表快照变化等）直接复用，
/// 不再重复查库、解析时间字符串或重新序列化 JSON-LD。
pub struct ContentBundle {
    pub modified_at: i64,
    pub author_name: String,
    pub url: String,
    pub fields_val: Value,
    pub metas_val: Value,
    pub categories_val: Value,
    pub tags_val: Value,
    pub prev_val: Value,
    pub next_val: Value,
    pub page_val: Value,
    pub is_post: bool,
    pub allow_comment: bool,
    pub comment_open: bool,
    pub cat_names: Vec<String>,
    pub tag_names: Vec<String>,
}

pub(crate) async fn content_bundle(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    c: &Content,
    tz: chrono_tz::Tz,
) -> Result<Arc<ContentBundle>> {
    let epoch = site.epoch();
    {
        let g = st.content_bundles.read().unwrap_or_else(|e| e.into_inner());
        if g.0 == epoch {
            if let Some(b) = g.1.get(&c.id) {
                if b.modified_at == c.modified_at {
                    return Ok(b.clone());
                }
            }
        }
    }
    let b = Arc::new(build_content_bundle(st, site, c, tz).await?);
    {
        let mut g = st.content_bundles.write().unwrap_or_else(|e| e.into_inner());
        if epoch >= g.0 {
            if epoch != g.0 {
                g.0 = epoch;
                g.1.clear();
            }
            if g.1.len() >= 8192 {
                g.1.clear();
            }
            g.1.insert(c.id, b.clone());
        }
    }
    Ok(b)
}

pub(crate) async fn build_content_bundle(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    c: &Content,
    tz: chrono_tz::Tz,
) -> Result<ContentBundle> {
    let metas = repo::rels_for_content(&st.db, c.id).await?;
    let author_name = sqlx::query_scalar::<_, String>("SELECT COALESCE(NULLIF(screen_name, ''), name) FROM users WHERE id = ?")
        .bind(c.author_id)
        .fetch_optional(&st.db.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "站长".to_string());
    let url = permalink(c, site, first_category_slug(&metas));
    let is_post = c.r#type == "post";
    let (prev_val, next_val) = if is_post {
        let (prev, next) = repo::prev_next(&st.db, c.created_at, c.id).await?;
        let pn_ids: Vec<i64> = prev.iter().chain(next.iter()).map(|p| p.id).collect();
        let pn_cats = if pn_ids.is_empty() {
            HashMap::new()
        } else {
            repo::first_category_slugs(&st.db, &pn_ids).await.unwrap_or_default()
        };
        let mk = |p: &Option<Content>| -> Value {
            match p {
                Some(p) => {
                    let u = permalink(p, site, pn_cats.get(&p.id).map(String::as_str).unwrap_or(""));
                    json!({"title": p.title, "url": u})
                }
                None => Value::Null,
            }
        };
        (mk(&prev), mk(&next))
    } else {
        (Value::Null, Value::Null)
    };
    let cat_names: Vec<String> = metas.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
    let tag_names: Vec<String> = metas.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
    let mut fields_map = serde_json::Map::new();
    for f in repo::fields_for_content(&st.db, c.id).await.unwrap_or_default() {
        fields_map.insert(f.name, Value::String(f.value));
    }
    let fields_val = Value::Object(fields_map);
    let metas_val = Value::Array(metas.iter().map(meta_json).collect());
    let categories_val = Value::Array(metas.iter().filter(|m| m.r#type == "category").map(meta_json).collect());
    let tags_val = Value::Array(metas.iter().filter(|m| m.r#type == "tag").map(meta_json).collect());
    let seo_desc: String = {
        let d = if c.excerpt.trim().is_empty() {
            site.site_desc()
        } else {
            c.excerpt.as_str()
        };
        d.chars().take(300).collect()
    };
    let site_url = site.site_url_trimmed();
    let cover_url = crate::site_ext::content_cover(st, c.cover_media_id).await.1;
    let ld_type = match c.r#type.as_str() {
        "post" => "BlogPosting",
        "page" => "WebPage",
        _ => "Article",
    };
    let json_ld = serde_json::to_string(&json!({
        "@context": "https://schema.org",
        "@type": ld_type,
        "headline": &c.title,
        "description": &seo_desc,
        "datePublished": fmt_rfc3339(c.created_at, tz),
        "dateModified": fmt_rfc3339(c.modified_at.max(c.created_at), tz),
        "author": {"@type": "Person", "name": &author_name},
        "publisher": {"@type": "Organization", "name": site.site_name()},
        "mainEntityOfPage": format!("{site_url}{url}"),
    }))
    .unwrap_or_default()
    .replace('<', "\\u003c");
    let published_time = fmt_rfc3339(c.created_at, tz);
    let modified_time = fmt_rfc3339(c.modified_at.max(c.created_at), tz);
    let page_val = json!({
        // 自定义内容类型的单篇页按文章处理（默认回退 post.html，og:type=article）；仅 page 为普通页面
        "kind": if c.r#type == "page" { "page" } else { "post" },
        "content_type": &c.r#type,
        "title": &c.title,
        "page_no": 1,
        "base_url": &url,
        "description": &seo_desc,
        "lang": site.locale(),
        "published_time": &published_time,
        "modified_time": &modified_time,
        "author_name": &author_name,
        "image": &cover_url,
        "json_ld": &json_ld,
    });
    let allow_comment = c.allow_comment != 0;
    let comment_open = allow_comment && c.password.is_empty();
    Ok(ContentBundle {
        modified_at: c.modified_at,
        author_name,
        url,
        fields_val,
        metas_val,
        categories_val,
        tags_val,
        prev_val,
        next_val,
        page_val,
        is_post,
        allow_comment,
        comment_open,
        cat_names,
        tag_names,
    })
}

/// 批量按 id 取内容（单条 IN 查询；缺失 id 不在结果里）。供相关文章等批量拼装使用，
/// 避免逐篇 `content_by_id` 的 N+1。放在本模块而非 repo,是为避开并行改动对 repo.rs 的占用，
/// 语义与 `repo::content_by_id` 一致（SELECT * + FromRow）。
pub(crate) async fn contents_by_ids(st: &AppState, ids: &[i64]) -> HashMap<i64, Content> {
    let mut map: HashMap<i64, Content> = HashMap::new();
    if ids.is_empty() {
        return map;
    }
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!("SELECT * FROM contents WHERE id IN ({ph})");
    let mut q = sqlx::query_as::<_, Content>(&sql);
    for id in ids {
        q = q.bind(id);
    }
    match q.fetch_all(&st.db.pool).await {
        Ok(rows) => {
            for c in rows {
                map.insert(c.id, c);
            }
        }
        Err(e) => {
            tracing::warn!("批量取内容失败（回退空结果）: {e:#}");
        }
    }
    map
}

/// 按入参 id 顺序从批量结果里取出仍为已发布的内容（缺失 / 非 publish 跳过）。
/// 与旧逐个 `content_by_id` + 状态过滤的顺序与结果一致，供 related 批量拼装与单测共用。
pub(crate) fn ordered_published_contents(ids: &[i64], by_id: &HashMap<i64, Content>) -> Vec<Content> {
    ids.iter()
        .filter_map(|id| by_id.get(id))
        .filter(|c| c.status == "publish")
        .cloned()
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn render_content(
    st: &Arc<AppState>,
    c: &Content,
    _route: &Route,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    tz: chrono_tz::Tz,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    let trace = trace_render_enabled();
    let t_all = std::time::Instant::now();
    let t_bundle = std::time::Instant::now();
    let bundle = content_bundle(st, site, c, tz).await?;
    let (cover_rel, cover_url) = crate::site_ext::content_cover(st, c.cover_media_id).await;
    let d_bundle = t_bundle.elapsed();
    let t_toc = std::time::Instant::now();
    // toc 从已入库 html 的锚点重建（按 (id, modified_at) 缓存，内容未变时不重复扫描整篇 HTML）
    let toc = toc_cached(st, c);
    let d_toc = t_toc.elapsed();
    let t_comments = std::time::Instant::now();
    let comments_limit = 200i64;
    let comments_raw = repo::comments_approved(&st.db, c.id, comments_limit, 0).await?;
    let comments = filter_comment_list(st, c.id, flatten_comments(comments_raw, c.author_id)).await;
    let d_comments = t_comments.elapsed();
    let is_post = bundle.is_post;
    let comment_open = bundle.comment_open;
    let allow_comment = bundle.allow_comment;
    // B3：翻译组（同 translation_key 的其他语言版本）。批量取关联：译文数量小但同样一次查齐，
    // 避免逐个 rels_for_content（与 related 同口径）。
    let mut translations: Vec<Value> = Vec::new();
    if !c.translation_key.trim().is_empty() {
        let tlist = repo::translations_for(&st.db, c.translation_key.trim(), c.id).await.unwrap_or_default();
        let tids: Vec<i64> = tlist.iter().map(|t| t.id).collect();
        let trells = if tids.is_empty() {
            HashMap::new()
        } else {
            repo::rels_for_contents(&st.db, &tids).await.unwrap_or_default()
        };
        for t in tlist {
            let empty: Vec<Meta> = Vec::new();
            let trels = trells.get(&t.id).unwrap_or(&empty);
            let turl = permalink(&t, site, first_category_slug(trels));
            translations.push(json!({"id": t.id, "lang": t.lang, "title": t.title, "url": turl}));
        }
    }
    // B5：本篇附件列表
    let attachments: Vec<Value> = repo::media_by_owner(&st.db, c.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id, "url": format!("/media/{}", m.path), "path": m.path,
                "title": m.title, "alt": m.alt, "caption": m.caption,
                "mime": m.mime, "width": m.width, "height": m.height, "bytes": m.bytes,
            })
        })
        .collect();
    // B4：相关内容（写路径打分 → 直接读表）。批量取齐：content（IN）+ rels + fields 各一次，
    // 查询数从最坏 ~3N（related_limit 20 => ~60）降到 ~4（related_for 本身 1 条）。
    let mut related: Vec<Value> = Vec::new();
    {
        let scored = repo::related_for(&st.db, c.id, site.int("related_limit", 6).clamp(1, 20)).await.unwrap_or_default();
        let rids: Vec<i64> = scored.iter().map(|(id, _)| *id).collect();
        if !rids.is_empty() {
            let by_id = contents_by_ids(st, &rids).await;
            let picked = ordered_published_contents(&rids, &by_id);
            if !picked.is_empty() {
                let pids: Vec<i64> = picked.iter().map(|p| p.id).collect();
                let rels_map = repo::rels_for_contents(&st.db, &pids).await.unwrap_or_default();
                let fields_map = repo::fields_for_contents(&st.db, &pids).await.unwrap_or_default();
                for rc_ in &picked {
                    let empty_metas: Vec<Meta> = Vec::new();
                    let rrels = rels_map.get(&rc_.id).unwrap_or(&empty_metas);
                    let rfields: Vec<(String, String)> = fields_map
                        .get(&rc_.id)
                        .map(|fs| fs.iter().map(|f| (f.name.clone(), f.value.clone())).collect())
                        .unwrap_or_default();
                    related.push(crate::site_ext::theme_card(st, rc_, rrels, &rfields).await);
                }
            }
        }
    }
    // 模板上下文直接用 serde_json::Map 组装（不用 json! 包大对象）：
    // json! 对每个表达式执行 to_value(&expr)，会把已构造好的 String / Value 再整棵深拷贝一次。
    let t_render = std::time::Instant::now();
    let mut pm = serde_json::Map::with_capacity(32);
    pm.insert("id".into(), json!(c.id));
    pm.insert("ID".into(), json!(c.id));
    pm.insert("cid".into(), json!(c.id));
    pm.insert("type".into(), Value::String(c.r#type.clone()));
    pm.insert("title".into(), Value::String(c.title.clone()));
    pm.insert("post_title".into(), Value::String(c.title.clone()));
    pm.insert("slug".into(), Value::String(c.slug.clone()));
    pm.insert("post_name".into(), Value::String(c.slug.clone()));
    pm.insert("url".into(), Value::String(bundle.url.clone()));
    pm.insert("permalink".into(), Value::String(bundle.url.clone()));
    pm.insert("created_at".into(), json!(c.created_at));
    pm.insert("post_date".into(), json!(c.created_at));
    pm.insert("modified_at".into(), json!(c.modified_at));
    // 正文只保留模板兼容的两个别名（html / content）：c.html 克隆一次，再克隆一份给别名
    // 微损压缩：正文站内图片在渲染时改写为 `fm=webp&q=<media.webp_quality>` 的签名派生 URL
    //（原尺寸 fit；不动原图、不动存储的 c.html，只改输出的 src）。
    let content_html = crate::media::rewrite_content_imgs(st, &c.html, st.cfg.media.webp_quality, true).await;
    let html_val = Value::String(content_html);
    pm.insert("html".into(), html_val.clone());
    pm.insert("content".into(), html_val);
    pm.insert("excerpt".into(), Value::String(c.excerpt.clone()));
    pm.insert("post_excerpt".into(), Value::String(c.excerpt.clone()));
    pm.insert("comments_num".into(), json!(c.comments_num));
    pm.insert("comment_count".into(), json!(c.comments_num));
    pm.insert("commentsNum".into(), json!(c.comments_num));
    // DB 值 + 尚未落盘的内存增量：批量落盘前页面显示也不会回退。
    pm.insert("views".into(), json!(c.views + st.pending_views(c.id)));
    pm.insert("allow_comment".into(), json!(allow_comment));
    pm.insert("has_password".into(), json!(!c.password.is_empty()));
    pm.insert(
        "author".into(),
        json!({"name": &bundle.author_name, "initial": initial_of(&bundle.author_name, "作"), "url": ""}),
    );
    pm.insert("metas".into(), bundle.metas_val.clone());
    pm.insert("categories".into(), bundle.categories_val.clone());
    pm.insert("tags".into(), bundle.tags_val.clone());
    let fields_val = bundle.fields_val.clone();
    pm.insert("fields".into(), fields_val.clone());
    pm.insert("toc".into(), Value::Array(toc));
    pm.insert("sticky".into(), json!(c.sticky != 0));
    pm.insert("cover".into(), json!(cover_rel));
    pm.insert("cover_url".into(), json!(cover_url));
    pm.insert("word_count".into(), json!(crate::site_ext::count_words(&c.text)));
    pm.insert("lang".into(), json!(if c.lang.trim().is_empty() { site.get_or("locale", "zh-CN") } else { c.lang.clone() }));
    pm.insert("translation_key".into(), json!(c.translation_key));
    pm.insert("translations".into(), Value::Array(translations.clone()));
    pm.insert("attachments".into(), Value::Array(attachments.clone()));
    pm.insert("related".into(), Value::Array(related.clone()));
    let post_json = Value::Object(pm);
    let mut em = serde_json::Map::with_capacity(17);
    // post 与 page_content 两个模板变量保存同一份内容：整棵 Value 树只在此处深拷贝一次，其余全部移动
    em.insert("post".into(), post_json.clone());
    em.insert("page_content".into(), post_json);
    em.insert("fields".into(), fields_val);
    em.insert("prev".into(), bundle.prev_val.clone());
    em.insert("next".into(), bundle.next_val.clone());
    em.insert("comments".into(), Value::Array(comments));
    em.insert("comment_open".into(), json!(comment_open));
    em.insert("comment_cid".into(), json!(c.id));
    em.insert("metas".into(), bundle.metas_val.clone());
    em.insert("posts".into(), Value::Array(Vec::new()));
    em.insert("pagination".into(), json!({"page":1,"total_pages":1,"total":0,"items":[]}));
    em.insert("query".into(), Value::String(String::new()));
    em.insert("translations".into(), Value::Array(translations.clone()));
    em.insert("attachments".into(), Value::Array(attachments));
    em.insert("related".into(), Value::Array(related));
    // B3：hreflang 备选页（自身 + 同组译文）
    let mut alternates: Vec<Value> = Vec::new();
    let self_lang = if c.lang.trim().is_empty() { site.get_or("locale", "zh-CN") } else { c.lang.clone() };
    alternates.push(json!({"lang": self_lang, "url": bundle.url}));
    for t in &translations {
        alternates.push(t.clone());
    }
    em.insert("alternates".into(), Value::Array(alternates.clone()));
    let mut page_val = bundle.page_val.clone();
    if let Some(po) = page_val.as_object_mut() {
        po.insert("alternates".into(), Value::Array(alternates));
        po.insert("lang".into(), json!(self_lang));
    }
    let ctx = base_ctx(page_val, Value::Object(em));
    // B9 模板查找链：自定义 template > post-<type>.html > post-<分类>.html > single_<type>.html > post.html
    let template = if !c.template.trim().is_empty() {
        c.template.trim().to_string()
    } else if c.r#type == "page" {
        "page.html".to_string()
    } else {
        let by_cat = bundle
            .categories_val
            .as_array()
            .and_then(|a| a.first())
            .and_then(|m| m.get("slug"))
            .and_then(|v| v.as_str())
            .map(|slug| format!("post-{slug}.html"))
            .unwrap_or_default();
        let chain: Vec<String> = vec![
            format!("post-{}.html", c.r#type),
            by_cat,
            format!("single_{}.html", c.r#type),
            "post.html".to_string(),
        ];
        chain
            .into_iter()
            .find(|t| !t.is_empty() && rt.has_template(t))
            .unwrap_or_else(|| "post.html".to_string())
    };
    let html = rt.render(&template, &ctx)?;
    let d_render = t_render.elapsed();
    if trace {
        tracing::info!(
            target: "pagella::trace_render",
            kind = "content",
            id = c.id,
            rels_us = d_bundle.as_micros() as u64,
            author_us = 0u64,
            toc_us = d_toc.as_micros() as u64,
            prevnext_us = 0u64,
            comments_us = d_comments.as_micros() as u64,
            fields_us = 0u64,
            render_us = d_render.as_micros() as u64,
            total_us = t_all.elapsed().as_micros() as u64,
            "trace_render"
        );
    }

    // 命中未缓存时：正文浏览计数（仅内存累加，由维护任务周期批量落盘，渲染路径不再拿数据库写锁）
    // + action.post.view（input 为 post-info JSON；无插件挂载该钩子时跳过构造与调度）。
    if is_post && rc.count_view {
        st.record_view(c.id);
        if st.plugins.has_hook("action.post.view") {
            let view_info = json!({
                "id": c.id,
                "title": c.title,
                "slug": c.slug,
                "author_id": c.author_id,
                "created_at": c.created_at,
                "categories": &bundle.cat_names,
                "tags": &bundle.tag_names,
            });
            st.plugins
                .run_action("action.post.view", &st.db, &view_info.to_string())
                .await;
        }
    }
    Ok(CachedResponse::html(200, html, page_cc(), Some(csp), rc.br && st.cfg.cache.static_br))
}

/// 环境变量 `PAGELLA_TRACE_RENDER=1` 时在日志输出每次渲染的分段耗时（排查用，默认关闭、无其他副作用）。
pub fn trace_render_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PAGELLA_TRACE_RENDER").map(|v| v != "0").unwrap_or(false))
}

/// 取内容的目录（h2/h3）：按 `(id, modified_at)` 缓存，内容修改即换 key 重算；条目超上限整体清空。
pub(crate) fn toc_cached(st: &AppState, c: &Content) -> Vec<Value> {
    let key = (c.id, c.modified_at);
    {
        let g = st.toc_cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = g.get(&key) {
            return (**v).clone();
        }
    }
    let items = toc_tree_values(extract_toc(&c.html));
    {
        let mut g = st.toc_cache.write().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 1024 {
            g.clear();
        }
        g.insert(key, Arc::new(items.clone()));
    }
    items
}


/// C5：把扁平 TOC（level 2/3）整理成树：h3 挂到最近的 h2 的 `children` 下。
pub(crate) fn toc_tree_values(flat: Vec<Value>) -> Vec<Value> {
    let mut roots: Vec<Value> = Vec::new();
    for item in flat {
        let lvl = item.get("level").and_then(|v| v.as_u64()).unwrap_or(2);
        if lvl == 3 {
            // 找最后一个 h2 作为父节点
            if let Some(last_h2) = roots.iter_mut().rev().find(|v| v.get("level").and_then(|x| x.as_u64()) == Some(2)) {
                if let Some(obj) = last_h2.as_object_mut() {
                    match obj.get_mut("children").and_then(|c| c.as_array_mut()) {
                        Some(arr) => arr.push(item),
                        None => {
                            obj.insert("children".into(), Value::Array(vec![item]));
                        }
                    }
                    continue;
                }
            }
        }
        let mut item = item;
        if let Some(obj) = item.as_object_mut() {
            if !obj.contains_key("children") {
                obj.insert("children".into(), Value::Array(Vec::new()));
            }
        }
        roots.push(item);
    }
    if roots.is_empty() {
        return roots;
    }
    roots
}

/// 从入库 HTML 重建 TOC（h2/h3 的 id 与文本）。
pub(crate) fn extract_toc(html: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(rel) = html[i..].find("<h") {
        let start = i + rel;
        let bytes = html.as_bytes();
        if start + 3 >= html.len() || bytes[start + 1] != b'h' {
            i = start + 2;
            continue;
        }
        let lvl = bytes[start + 2];
        if lvl != b'2' && lvl != b'3' {
            i = start + 3;
            continue;
        }
        let Some(gt_rel) = html[start..].find('>') else { break };
        let open = &html[start..start + gt_rel + 1];
        let Some(id_pos) = open.find("id=\"") else {
            i = start + gt_rel + 1;
            continue;
        };
        let rest = &open[id_pos + 4..];
        let Some(id_end) = rest.find('"') else {
            i = start + gt_rel + 1;
            continue;
        };
        let id = rest[..id_end].to_string();
        let close = format!("</h{}>", lvl as char);
        let body_start = start + gt_rel + 1;
        let Some(close_rel) = html[body_start..].find(&close) else { break };
        let inner = &html[body_start..body_start + close_rel];
        let text = pagella_render::strip_html(inner);
        out.push(json!({"level": (lvl - b'0'), "id": id, "text": text}));
        i = body_start + close_rel + close.len();
    }
    out
}

pub(crate) async fn render_not_found(
    _st: &Arc<AppState>,
    rc: &RenderCtx,
    site: &crate::SiteOptions,
    rt: &ThemeRuntime,
    csp: &str,
    base_ctx: &(dyn Fn(Value, Value) -> Value + Send + Sync),
) -> Result<CachedResponse> {
    let _ = (rc, site);
    let ctx = base_ctx(
        json!({"kind": "404", "title": "页面不存在", "page_no": 1, "base_url": ""}),
        json!({
            "posts": [],
            "pagination": json!({"page":1,"total_pages":1,"total":0,"items":[]}),
            "metas": [],
            "query": "",
        }),
    );
    let html = rt.render("404.html", &ctx)?;
    Ok(CachedResponse::html(404, html, "no-store", Some(csp), false))
}
