use super::*;

/// robots.txt。
pub async fn render_robots(st: &Arc<AppState>, nonce: &str) -> Result<CachedResponse> {
    let _permit = st
        .render_sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow!("渲染并发闸门已关闭"))?;
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let site_url = site.get_or("site_url", "").trim_end_matches('/').to_string();
    let sitemap_on = site.bool("sitemap_enabled", true);
    let ctx = json!({"site": site.site_json().clone(), "site_url": site_url, "sitemap_enabled": sitemap_on});
    let txt = rt.render_or("robots.txt.j2", ROBOTS_FALLBACK, &ctx)?;
    Ok(CachedResponse::new(
        200,
        "text/plain; charset=utf-8",
        txt,
        vec![("cache-control".into(), CC_FEED.into()), ("content-security-policy".into(), csp_with_nonce(nonce))],
        false,
    ))
}

pub(crate) const ROBOTS_FALLBACK: &str = "User-agent: *\nAllow: /\nDisallow: /admin/\nDisallow: /search\n{% if sitemap_enabled %}Sitemap: {{ site_url }}/sitemap.xml\n{% endif %}";

/// 维护模式页（503）。
pub fn render_maintenance(st: &Arc<AppState>, nonce: &str) -> CachedResponse {
    let site = st.site_opts();
    let rt = st.themes.runtime();
    let name = pagella_render::escape_html(&site.get_or("site_name", "Pagella"));
    let desc = pagella_render::escape_html(&site.get_or("site_description", "站点维护中，请稍后访问。"));
    let critical = format!("/assets/themes/{}/critical.css", rt.slug);
    let css = format!("/assets/themes/{}/paper.css", rt.slug);
    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"robots\" content=\"noindex\"><title>{name} · 维护中</title><link rel=\"stylesheet\" href=\"{critical}\"><link rel=\"stylesheet\" href=\"{css}\"></head><body class=\"maint\"><main class=\"container\"><div class=\"seal\">维</div><h1>站点维护中</h1><p>{desc}</p><p class=\"muted\">预计很快恢复，请稍后刷新。</p></main></body></html>"
    );
    CachedResponse::html(503, html, "no-store", Some(&csp_with_nonce(nonce)), false)
}

/// `/healthz` JSON（no-store，不走缓存）。
pub async fn render_healthz(st: &Arc<AppState>) -> Value {
    let site = st.site_opts();
    let db_ok = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&st.db.pool)
        .await
        .is_ok();
    // 启动迁移后 schema 不再变化：直接用启动快照，省一次 PRAGMA user_version 查询。
    let schema = st.schema_version;
    let (post_entries, post_bytes, list_entries, list_bytes) = st.cache.bucket_sizes();
    let entries = post_entries + list_entries;
    let cs = st.cache.stats();
    let (hits, misses, waits, evictions, expired, bypass) = cs.totals();
    let rate = if hits + misses > 0 {
        (hits as f64) / ((hits + misses) as f64)
    } else {
        0.0
    };
    let plugins: Vec<String> = st
        .plugins
        .list()
        .into_iter()
        .filter(|p| p.enabled && p.runnable)
        .map(|p| p.id)
        .collect();
    let (mem_events, mem_login_fails, mem_pending_2fa) = st.mem_stats();
    let comment_vers = st.comment_vers.read().unwrap_or_else(|e| e.into_inner()).len();
    // 分桶原始计数（0.8.2 观测补全）：hits/misses/waits 为该桶来源；evictions=容量淘汰，expired=TTL 过期。
    let bucket_json = |b: &crate::cache::BucketCounters, entries: u64, bytes: u64| {
        json!({
            "entries": entries,
            "weighted_bytes": bytes,
            "hits": b.hits.load(std::sync::atomic::Ordering::Relaxed),
            "misses": b.misses.load(std::sync::atomic::Ordering::Relaxed),
            "waits": b.waits.load(std::sync::atomic::Ordering::Relaxed),
            "evictions": b.evictions.load(std::sync::atomic::Ordering::Relaxed),
            "expired": b.expired.load(std::sync::atomic::Ordering::Relaxed),
        })
    };
    let search_entries = st.cache.search_entry_count();
    let search_bytes = st.cache.search_weighted_size();
    let mut v = json!({
        "status": if db_ok { "ok" } else { "degraded" },
        "version": APP_VERSION,
        "schema": schema,
        "theme": site.theme(),
        "plugins": plugins,
        "db": if db_ok { "ok" } else { "error" },
        "cache_entries": entries,
        "cache_hit_rate": (rate * 1000.0).round() / 1000.0,
        "cache_hits": hits,
        "cache_misses": misses,
        "cache_waits": waits,
        "cache_bypass": bypass,
        "cache_evictions": evictions,
        "cache_expired": expired,
        "cache_weighted_bytes": st.cache.weighted_size(),
        "cache_max_bytes": st.cache.max_bytes(),
        "cache_post": bucket_json(&cs.post, post_entries, post_bytes),
        "cache_list": bucket_json(&cs.list, list_entries, list_bytes),
        "cache_search": bucket_json(&cs.search, search_entries, search_bytes),
        "search_entries": search_entries,
        "search_weighted_bytes": search_bytes,
        "mem_events": mem_events,
        "mem_login_fails": mem_login_fails,
        "mem_pending_2fa": mem_pending_2fa,
        "comment_vers": comment_vers,
        "list_ver": st.list_cache_ver(),
        "uptime_sec": now() - st.started_at,
        "content_types": site_ext::regs().content_types.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "taxonomies": site_ext::regs().taxonomies.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
    });
    if std::env::var_os("PAGELLA_MEMSTATS").is_some() {
        unsafe {
            let p = libmimalloc_sys::mi_stats_get_json(
                0,
                std::ptr::null::<std::os::raw::c_char>() as *mut _,
            );
            if !p.is_null() {
                let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
                libmimalloc_sys::mi_free(p as *mut _);
                if let Ok(mut m) = serde_json::from_str::<Value>(&s) {
                    v["mimalloc"] = m.take();
                } else {
                    v["mimalloc_raw"] = Value::String(s);
                }
            }
        }
    }
    v
}

/// 供后台与工具使用：把客户端 IP 转 ip_prefix（占位，保持 API 稳定）。
pub fn ip_pref(ip: &str) -> String {
    ip_prefix(ip)
}
