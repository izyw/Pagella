use super::*;

/// 解析搜索分面过滤参数（category / tag / year），未知/非法值按不过滤处理。
pub(crate) fn parse_search_facets(query: &str) -> (String, String, i32) {
    let mut cat = String::new();
    let mut tag = String::new();
    let mut year = 0i32;
    for kv in query.split('&') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        let val = percent_decode(v);
        let val = val.trim();
        match k {
            "category" | "cat" => {
                if val.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && val.len() <= 80 {
                    cat = val.to_string();
                }
            }
            "tag" => {
                if val.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && val.len() <= 80 {
                    tag = val.to_string();
                }
            }
            "year" => {
                if let Ok(y) = val.parse::<i32>() {
                    if (1970..=9999).contains(&y) {
                        year = y;
                    }
                }
            }
            _ => {}
        }
    }
    (cat, tag, year)
}

/// 查旧链接跳转表：尝试原样 / 补尾斜杠 / 去尾斜杠三种写法，命中返回目标当前规范 URL。
pub(crate) async fn redirect_target(st: &Arc<AppState>, path: &str) -> Option<String> {
    let mut cands = vec![path.to_string()];
    if path.ends_with('/') && path.len() > 1 {
        cands.push(path.trim_end_matches('/').to_string());
    } else {
        cands.push(format!("{path}/"));
    }
    let mut cid: Option<i64> = None;
    for c in &cands {
        if let Ok(Some(id)) = repo::redirect_lookup(&st.db, c).await {
            cid = Some(id);
            break;
        }
    }
    let cid = cid?;
    let c = repo::content_by_id(&st.db, cid).await.ok().flatten()?;
    if c.status != "publish" && c.status != "hidden" {
        return None;
    }
    let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
    let site = st.site_opts();
    let target = render_public::permalink(&c, &site, render_public::first_category_slug(&rels));
    if target == path {
        return None;
    }
    Some(target)
}

pub(crate) fn cached_to_response(c: &CachedResponse, req: &Request, status: &'static str) -> Response {
    let ae = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let inm = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());
    respond_cached(c, ae, inm, status)
}

pub(crate) fn cached_to_response_with_cc(c: &CachedResponse, req: &Request, status: &'static str, _cc: &str) -> Response {
    cached_to_response(c, req, status)
}

pub(crate) async fn serve_feed(st: &Arc<AppState>, atom: bool, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:{}:{}:{}:{}",
        if atom { "atom" } else { "rss" },
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_feed(&st2, atom, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("Feed 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

pub(crate) async fn serve_sitemap(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:sitemap:{}:{}:{}",
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_sitemap(&st2, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("Sitemap 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

pub(crate) async fn serve_robots(st: &Arc<AppState>, headers: &HeaderMap) -> Response {
    let ae = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let (nonce, _csrf) = st.public_day_tokens();
    let site = st.site_opts();
    let key = format!(
        "f:robots:{}:{}:{}",
        site.epoch(),
        site.theme(),
        RENDERER_VERSION
    );
    let st2 = st.clone();
    match st
        .cache
        .get_or_try(&key, move || async move {
            render_public::render_robots(&st2, &nonce)
                .await
                .map_err(|e| format!("{e:#}"))
        })
        .await
    {
        Ok((c, outcome)) => respond_cached(&c, &ae, inm.as_deref(), outcome.as_str()),
        Err(e) => {
            tracing::error!("robots.txt 渲染失败: {e:#}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "500")
        }
    }
}

