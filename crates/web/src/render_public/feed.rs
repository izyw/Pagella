use super::*;

/// 渲染 Feed（RSS 2.0 / Atom）。缓存 300s。
pub async fn render_feed(st: &Arc<AppState>, atom: bool, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let tz = site.tz();
    let n = site.int("rss_items", 20).clamp(1, 100);
    let posts = repo::list_published(&st.db, "post", n, 0).await?;
    let post_ids: Vec<i64> = posts.iter().map(|p| p.id).collect();
    let post_cats = repo::first_category_slugs(&st.db, &post_ids).await.unwrap_or_default();
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let feed_kind = if atom { "atom" } else { "rss" };
    let hook_feed_item = st.plugins.has_hook("filter.feed_item");
    let mut items: Vec<Value> = Vec::with_capacity(posts.len());
    for p in &posts {
        let rel = permalink(p, &site, post_cats.get(&p.id).map(String::as_str).unwrap_or(""));
        let mut title = p.title.clone();
        let mut url = format!("{site_url}{rel}");
        let mut excerpt = p.excerpt.clone();
        let mut published = p.created_at;
        let mut updated = p.modified_at.max(p.created_at);
        let mut author = String::new();
        if hook_feed_item {
            let input = json!({
                "feed": feed_kind,
                "kind": "post",
                "item": {
                    "title": title, "url": url, "published": published,
                    "updated": updated, "author": author, "summary": excerpt,
                },
            })
            .to_string();
            let out = st.plugins.run_filter("filter.feed_item", &st.db, &input).await;
            if out != input {
                if let Ok(v) = serde_json::from_str::<Value>(&out) {
                    if let Some(it) = v.get("item") {
                        if let Some(x) = it.get("title").and_then(|x| x.as_str()) {
                            title = x.chars().take(500).collect();
                        }
                        if let Some(x) = it.get("url").and_then(|x| x.as_str()) {
                            if x.starts_with('/') {
                                url = format!("{site_url}{x}");
                            } else if x.starts_with("http://") || x.starts_with("https://") {
                                url = x.to_string();
                            }
                        }
                        if let Some(n) = it.get("published").and_then(|x| x.as_i64()) {
                            published = n;
                        }
                        if let Some(n) = it.get("updated").and_then(|x| x.as_i64()) {
                            updated = n;
                        }
                        if let Some(x) = it.get("author").and_then(|x| x.as_str()) {
                            author = x.chars().take(100).collect();
                        }
                        if let Some(x) = it.get("summary").and_then(|x| x.as_str()) {
                            excerpt = x.chars().take(20000).collect();
                        }
                    }
                }
            }
        }
        let feed_html = crate::media::rewrite_content_imgs(st, &p.html, st.cfg.media.webp_quality, false).await;
        items.push(json!({
            "title": title,
            "url": url,
            "pub_rfc2822": fmt_rss(published, tz),
            "updated_rfc3339": fmt_rfc3339(updated, tz),
            "excerpt": excerpt,
            "author": author,
            "html": feed_html,
        }));
    }
    let ctx = json!({
        "site": site.site_json().clone(),
        "site_url": site_url,
        "posts": items,
        "last_build_rfc2822": fmt_rss(now(), tz),
        "last_build_rfc3339": fmt_rfc3339(now(), tz),
    });
    let csp = csp_with_nonce(nonce);
    let (content_type, raw_xml) = if atom {
        ("application/atom+xml; charset=utf-8", rt.render_or("feed_atom.xml.j2", ATOM_FALLBACK, &ctx)?)
    } else {
        ("application/rss+xml; charset=utf-8", rt.render_or("feed.xml.j2", RSS_FALLBACK, &ctx)?)
    };
    let xml = apply_feed_filter(st, raw_xml).await;
    Ok(CachedResponse::new(
        200,
        content_type,
        xml,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp)],
        st.cfg.cache.static_br,
    ))
}

/// `filter.feed`：input `{"xml": "..."}` → 返回 `{"xml": "..."}`（兼容裸字符串）。
pub(crate) async fn apply_feed_filter(st: &Arc<AppState>, xml: String) -> String {
    let input = json!({"xml": &xml}).to_string();
    let out = st.plugins.run_filter("filter.feed", &st.db, &input).await;
    if out == input {
        return xml;
    }
    match serde_json::from_str::<Value>(&out) {
        Ok(Value::Object(map)) => map
            .get("xml")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or(xml),
        Ok(Value::String(s)) => s,
        _ => out,
    }
}

pub(crate) const RSS_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom">
<channel>
<title>{{ site.name }}</title>
<link>{{ site_url }}/</link>
<atom:link href="{{ site_url }}/feed/" rel="self" type="application/rss+xml"/>
<description>{{ site.description or site.tagline }}</description>
<language>{{ site.locale }}</language>
<lastBuildDate>{{ last_build_rfc2822 }}</lastBuildDate>
{% for p in posts %}<item>
<title>{{ p.title }}</title>
<link>{{ p.url }}</link>
<guid isPermaLink="true">{{ p.url }}</guid>
<pubDate>{{ p.pub_rfc2822 }}</pubDate>
<description>{{ p.excerpt }}</description>
</item>
{% endfor %}</channel>
</rss>
"#;

pub(crate) const ATOM_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
<title>{{ site.name }}</title>
<link href="{{ site_url }}/" rel="alternate"/>
<link href="{{ site_url }}/feed/atom/" rel="self"/>
<id>{{ site_url }}/</id>
<updated>{{ last_build_rfc3339 }}</updated>
{% for p in posts %}<entry>
<title>{{ p.title }}</title>
<link href="{{ p.url }}" rel="alternate"/>
<id>{{ p.url }}</id>
<updated>{{ p.updated_rfc3339 }}</updated>
<summary>{{ p.excerpt }}</summary>
</entry>
{% endfor %}</feed>
"#;

/// Sitemap（W3C Datetime）。
pub async fn render_sitemap(st: &Arc<AppState>, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let tz = site.tz();
    if !site.bool("sitemap_enabled", true) {
        return Ok(CachedResponse::new(
            404,
            "text/plain; charset=utf-8",
            "sitemap disabled\n",
            vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
            false,
        ));
    }
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let contents = repo::all_published_for_static(&st.db).await?;
    let cids: Vec<i64> = contents.iter().map(|c| c.id).collect();
    let ccats = repo::first_category_slugs(&st.db, &cids).await.unwrap_or_default();
    let mut urls: Vec<Value> = vec![json!({"loc": format!("{site_url}/"), "lastmod": fmt_rfc3339(now(), tz)})];
    for c in &contents {
        urls.push(json!({
            "loc": format!("{site_url}{}", permalink(c, &site, ccats.get(&c.id).map(String::as_str).unwrap_or(""))),
            "lastmod": fmt_rfc3339(c.modified_at.max(c.created_at), tz),
        }));
    }
    for m in repo::meta_list(&st.db, "category").await? {
        urls.push(json!({"loc": format!("{site_url}/category/{}/", m.slug)}));
    }
    for m in repo::meta_list(&st.db, "tag").await? {
        urls.push(json!({"loc": format!("{site_url}/tag/{}/", m.slug)}));
    }
    // 插件注册：自定义内容类型归档与自定义分类法术语
    let regs = site_ext::regs();
    for t in &regs.content_types {
        urls.push(json!({"loc": format!("{site_url}/{}/", t.base)}));
    }
    for tx in &regs.taxonomies {
        for m in repo::meta_list(&st.db, &tx.name).await.unwrap_or_default() {
            urls.push(json!({"loc": format!("{site_url}/{}/{}/", tx.base, m.slug)}));
        }
    }
    // 作者归档
    for u in repo::list_public_authors(&st.db).await.unwrap_or_default() {
        urls.push(json!({"loc": format!("{site_url}/author/{}/", u.slug)}));
    }
    let ctx = json!({"site": site.site_json().clone(), "site_url": site_url, "urls": urls});
    let xml = rt.render_or("sitemap.xml.j2", SITEMAP_FALLBACK, &ctx)?;
    Ok(CachedResponse::new(
        200,
        "application/xml; charset=utf-8",
        xml,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
        st.cfg.cache.static_br,
    ))
}

pub(crate) const SITEMAP_FALLBACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
{% for u in urls %}<url><loc>{{ u.loc }}</loc>{% if u.lastmod %}<lastmod>{{ u.lastmod }}</lastmod>{% endif %}</url>
{% endfor %}</urlset>
"#;
