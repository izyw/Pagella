use super::*;

/// `filter.comment` 插件的判定结果（字段都可省略）。
#[derive(Debug, Default, PartialEq)]
pub struct CommentVerdict {
    /// `allow`（默认）/ `review`（转待审）/ `reject`（拒绝提交）。
    pub action: Option<String>,
    /// 拒绝时展示给评论者的原因（最多 100 字符）。
    pub reason: Option<String>,
    /// 改写后的正文（可选）。
    pub text: Option<String>,
}

/// 解析 `filter.comment` 链的最终输出。约定为 JSON 对象：
/// `{"action": "allow|review|reject", "reason": "…", "text": "改写后的正文"}`；
/// 非对象或解析失败（如插件输出裸文本）按「不改写、放行」处理。
/// 无插件改写时 `out` 为原始入参 JSON（含 `text`，无 `action`/`reason`），
/// 取回的 `text` 即原文，语义等价于未修改。
pub fn comment_verdict(out: &str) -> CommentVerdict {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(out) else {
        return CommentVerdict::default();
    };
    let field = |k: &str| map.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    let action = field("action").map(|a| a.trim().to_ascii_lowercase());
    CommentVerdict { action, reason: field("reason"), text: field("text") }
}

/// 统计文本中的链接数。
pub(crate) fn count_links(text: &str) -> usize {
    let lower = text.to_ascii_lowercase();
    let mut n = 0usize;
    let mut idx = 0usize;
    while let Some(pos) = lower[idx..].find("http") {
        let abs = idx + pos;
        if lower[abs..].starts_with("http://") || lower[abs..].starts_with("https://") {
            n += 1;
        }
        idx = abs + 4;
        if idx >= lower.len() {
            break;
        }
    }
    n
}

/// 评论区变动会影响到的静态页：文章页本身 + 可能展示其评论数的列表页（首页/归档/年月/所属分类与标签第 1 页）。
/// 只列候选项，内容未变的页面由 `write_page` 比对跳过，不会重写/重压缩。
fn comment_static_paths(
    st: &AppState,
    content: &Content,
    metas: &[pagella_core::models::Meta],
    site: &crate::SiteOptions,
) -> Vec<String> {
    if !st.cfg.cache.static_pages {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let cat = render_public::first_category_slug(metas);
    out.push(render_public::permalink(content, site, cat));
    if content.r#type == "post" {
        out.push("/".to_string());
        out.push("/archives/".to_string());
        out.push("/tags/".to_string());
        let tz = site.tz();
        let y = pagella_core::util::fmt_local(content.created_at, tz, "%Y");
        let m = pagella_core::util::fmt_local(content.created_at, tz, "%m");
        out.push(format!("/archives/{y}/"));
        out.push(format!("/archives/{y}/{m}/"));
        for meta in metas {
            match meta.r#type.as_str() {
                "category" => out.push(format!("/category/{}/", meta.slug)),
                "tag" => out.push(format!("/tag/{}/", meta.slug)),
                _ => {}
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 评论提交/后台审核共用的文章信息（按内容 epoch 缓存）：同一篇文章的高频评论提交
/// 不再每请求读取整行正文/HTML 与分类关联，只做一次内存查表。
async fn comment_post_info(
    st: &Arc<AppState>,
    site: &crate::SiteOptions,
    cid: i64,
) -> Option<Arc<CommentPostInfo>> {
    let epoch = site.epoch();
    {
        let g = st.comment_posts.read().unwrap_or_else(|e| e.into_inner());
        if g.0 == epoch {
            if let Some(v) = g.1.get(&cid) {
                return Some(v.clone());
            }
        }
    }
    let content = repo::content_by_id(&st.db, cid).await.ok().flatten()?;
    let metas = repo::rels_for_content(&st.db, cid).await.unwrap_or_default();
    let back = render_public::permalink(&content, site, render_public::first_category_slug(&metas));
    let info = Arc::new(CommentPostInfo {
        title: content.title.clone(),
        back,
        published: content.status == "publish",
        allow_comment: content.allow_comment != 0,
        static_paths: comment_static_paths(st, &content, &metas, site),
    });
    {
        let mut g = st.comment_posts.write().unwrap_or_else(|e| e.into_inner());
        if epoch >= g.0 {
            if epoch != g.0 {
                g.0 = epoch;
                g.1.clear();
            }
            if g.1.len() >= 8192 {
                g.1.clear();
            }
            g.1.insert(cid, info.clone());
        }
    }
    Some(info)
}

/// 后台评论变动（审核 / 删除）后的局部失效：与公开提交评论（`comment_post`）同口径——
/// 只让该内容页的 moka 缓存键失效，并把受影响的静态页入队攒 5 秒局部更新；
/// 不再 bump 全站 epoch / 全量重建。
pub async fn invalidate_after_comment_change(st: &Arc<AppState>, cid: i64) {
    st.bump_comment_ver(cid);
    let site = st.site_opts();
    match comment_post_info(st, &site, cid).await {
        Some(info) => st.schedule_static_paths(info.static_paths.iter().cloned()),
        None => st.spawn_static_rebuild(),
    }
}

/// 评论表单已知字段（0.8.1）：单遍解析，只对 8 个用到的字段做 percent 解码，
/// 键名不分配、不建 HashMap、未知字段直接跳过（原实现每请求建 HashMap + 十余次 String 分配）。
#[derive(Default)]
struct CommentForm {
    csrf_token: Option<String>,
    ts: Option<String>,
    hp: Option<String>,
    author: Option<String>,
    mail: Option<String>,
    url: Option<String>,
    text: Option<String>,
    parent: Option<String>,
}

impl CommentForm {
    fn parse(raw: &str) -> Self {
        let mut f = CommentForm::default();
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let slot = match k {
                "csrf_token" => &mut f.csrf_token,
                "_ts" => &mut f.ts,
                "_hp" => &mut f.hp,
                "author" => &mut f.author,
                "mail" => &mut f.mail,
                "url" => &mut f.url,
                "text" => &mut f.text,
                "parent" => &mut f.parent,
                _ => continue,
            };
            *slot = Some(percent_decode_plus(v));
        }
        f
    }
}

pub(crate) async fn comment_post(st: Arc<AppState>, req: Request, cid: i64) -> Response {
    // 公开评论表单体积极小：超限时按 Content-Length 直接拒绝并断开连接，
    // 不读取请求体、也不让 keep-alive 连接读缓冲被撑大后长期占用。
    const COMMENT_BODY_MAX: usize = 64 * 1024;
    let too_large = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n > COMMENT_BODY_MAX)
        .unwrap_or(false);
    if too_large {
        let mut resp = text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大");
        resp.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
        return resp;
    }
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let headers = parts.headers;
    let Ok(bytes) = axum::body::to_bytes(body, COMMENT_BODY_MAX).await else {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大");
    };
    let form = CommentForm::parse(&String::from_utf8_lossy(&bytes));

    // 1) CSRF
    let token = form.csrf_token.as_deref().unwrap_or("");
    if !verify_csrf_stateless(&st.cfg.security.secret_key, token, now()) {
        return text_response(StatusCode::FORBIDDEN, "CSRF 校验失败，请刷新页面后重试");
    }

    // 2) 内容校验（轻量缓存：标题 / 跳转地址 / 是否可评论 / 静态重建路径；不读整行正文）
    let site = st.site_opts();
    let Some(info) = comment_post_info(&st, &site, cid).await else {
        return text_response(StatusCode::NOT_FOUND, "文章不存在");
    };
    if !info.published || !info.allow_comment {
        return text_response(StatusCode::FORBIDDEN, "该文章不允许评论");
    }
    let back = &info.back;

    // 3) 蜜罐与时间戳
    let hp = form.hp.as_deref().map(|s| s.trim()).unwrap_or("");
    if !hp.is_empty() {
        return redirect(back);
    }
    let ts = form.ts.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    let t = now();
    if ts == 0 || t - ts < 3 {
        return text_response(StatusCode::BAD_REQUEST, "提交过快，请稍候几秒再试");
    }
    if t - ts > 7 * 86400 {
        return text_response(StatusCode::BAD_REQUEST, "表单已过期，请刷新页面后重试");
    }

    // 4) 限频：评论间隔
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    let interval = site.int("comment_interval_sec", 30).max(0);
    if interval > 0 {
        if let Ok(Some(last)) = repo::last_comment_time_by_ip(&st.db, &ip).await {
            if t - last < interval {
                return text_response(StatusCode::TOO_MANY_REQUESTS, "评论太频繁，请稍后再试");
            }
        }
        if !st.rate_limit_with("comment:", &ip, 1, interval) {
            return text_response(StatusCode::TOO_MANY_REQUESTS, "评论太频繁，请稍后再试");
        }
    }

    // 5) 字段校验
    let mut author = form.author.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut mail = form.mail.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut url = form.url.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut text = form.text.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    // 5.5) 插件改写评论者信息（filter.comment_meta）：改写后仍走下列格式校验
    if st.plugins.has_hook("filter.comment_meta") {
        let parent_raw = form.parent.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        let meta_in = serde_json::json!({
            "post_id": cid, "parent_id": parent_raw,
            "author": author, "mail": mail, "url": url,
            "ip_prefix": ip, "user_agent": agent,
        })
        .to_string();
        let meta_out = st.plugins.run_filter("filter.comment_meta", &st.db, &meta_in).await;
        if meta_out != meta_in {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&meta_out) {
                if let Some(s) = v.get("author").and_then(|x| x.as_str()) {
                    author = s.trim().to_string();
                }
                if let Some(s) = v.get("mail").and_then(|x| x.as_str()) {
                    mail = s.trim().to_string();
                }
                if let Some(s) = v.get("url").and_then(|x| x.as_str()) {
                    url = s.trim().to_string();
                }
            }
        }
    }
    if author.is_empty() || author.chars().count() > 40 {
        return text_response(StatusCode::BAD_REQUEST, "称呼需为 1–40 个字符");
    }
    if mail.is_empty() || !mail.contains('@') || mail.len() > 120 || mail.contains(' ') {
        return text_response(StatusCode::BAD_REQUEST, "邮箱格式不正确");
    }
    if !url.is_empty() && (!(url.starts_with("http://") || url.starts_with("https://")) || url.len() > 200) {
        return text_response(StatusCode::BAD_REQUEST, "网址需以 http:// 或 https:// 开头且不超过 200 字符");
    }
    let text_len = text.chars().count();
    if text_len == 0 || text_len > 5000 {
        return text_response(StatusCode::BAD_REQUEST, "评论内容需为 1–5000 个字符");
    }
    // 6) 插件过滤评论文本（无插件挂该钩子时直接跳过，省一次插件引擎调度）
    if st.plugins.has_hook("filter.comment_text") {
        let ct_arg = serde_json::json!({"post_id": cid, "comment_id": 0, "text": text}).to_string();
        let ct_out = st.plugins.run_filter("filter.comment_text", &st.db, &ct_arg).await;
        text = pagella_plugin::filter_field(&ct_out, "text").unwrap_or(text);
    }

    // 7) 插件整条判定（filter.comment：反广告/反垃圾）：可改写 text，并可返回
    //    action = allow（默认）/ review（转待审）/ reject（拒绝提交，返回 400）。
    let mut plugin_review = false;
    if st.plugins.has_hook("filter.comment") {
        let arg = serde_json::json!({
            "post_id": cid,
            "comment_id": 0,
            "author": author,
            "mail": mail,
            "url": url,
            "text": text,
            "ip_prefix": ip,
            "user_agent": agent,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.comment", &st.db, &arg).await;
        let verdict = comment_verdict(&out);
        if let Some(t) = verdict.text {
            text = t.trim().to_string();
        }
        match verdict.action.as_deref() {
            Some("reject") => {
                let reason = verdict
                    .reason
                    .as_deref()
                    .map(|r| r.replace(['\r', '\n'], " ").trim().chars().take(100).collect::<String>())
                    .unwrap_or_default();
                let msg = if reason.is_empty() {
                    "评论未能提交：疑似广告或垃圾内容".to_string()
                } else {
                    format!("评论未能提交：{reason}")
                };
                return text_response(StatusCode::BAD_REQUEST, &msg);
            }
            Some("review") => plugin_review = true,
            _ => {}
        }
    }
    // 插件改写/过滤后的正文重新校验并统计链接数
    let text_len = text.chars().count();
    if text_len == 0 || text_len > 5000 {
        return text_response(StatusCode::BAD_REQUEST, "评论内容需为 1–5000 个字符");
    }
    let links = count_links(&text);
    let link_limit = site.int("comment_link_limit", 5).max(0) as usize;

    // 8) 父评论
    let mut parent_id = form.parent.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    if parent_id > 0 {
        match repo::comment_by_id(&st.db, parent_id).await {
            Ok(Some(p)) if p.cid == cid && p.status == "approved" => {}
            _ => parent_id = 0,
        }
    }

    // 9) 审核状态
    let need_review = site.bool("comment_need_review", false);
    let status = if need_review || plugin_review || links > link_limit { "waiting" } else { "approved" };
    let input = repo::CommentInput {
        cid,
        parent_id,
        author_id: 0,
        author: author.clone(),
        mail: mail.clone(),
        url: url.clone(),
        ip_prefix: ip.clone(),
        agent,
        text: text.clone(),
        status: status.to_string(),
    };
    // 交给组提交写者入库：并发提交自动合并为一个写事务（单写锁 / 单事务 / 单次提交），
    // 摊薄写锁与提交开销；低并发时与单条写入同延迟。comments_num 由批量函数在事务末尾刷新。
    let new_id = match st.submit_comment(input).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("评论入库失败: {e}");
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "评论提交失败");
        }
    };
    // 评论写路径不再 bump 全站 epoch / 全量重建：
    // 只让该内容页的 moka 键失效（comment_ver），受影响的静态页入队攒 5 秒局部更新（去重 + 单飞 + 独立线程）。
    st.bump_comment_ver(cid);
    st.schedule_static_paths(info.static_paths.iter().cloned());
    // 0.8.1：配置了 SMTP 时按 [mail] notify_admin / notify_commenter 发通知（失败只记日志）
    let pmail = if parent_id > 0 {
        repo::comment_by_id(&st.db, parent_id).await.ok().flatten().map(|p| p.mail)
    } else {
        None
    };
    crate::notify::comment_submitted(
        &st, &info.title, back, &author, &mail, &text, status, parent_id, pmail,
    )
    .await;
    if st.plugins.has_hook("action.comment.created") || st.plugins.has_hook("action.comment.approved") {
        let payload = serde_json::json!({
            "id": new_id,
            "post_id": cid,
            "cid": cid,
            "parent": parent_id,
            "author": author,
            "mail": mail,
            "url": url,
            "text": text,
            "status": status,
            "created_at": now(),
            "post_title": &info.title,
            "post_url": back,
        })
        .to_string();
        if st.plugins.has_hook("action.comment.created") {
            st.plugins
                .run_action("action.comment.created", &st.db, &payload)
                .await;
        }
        if status == "approved" && st.plugins.has_hook("action.comment.approved") {
            st.plugins
                .run_action("action.comment.approved", &st.db, &payload)
                .await;
        }
    }
    if status == "waiting" && st.plugins.has_hook("action.comment.status_changed") {
        let ev = serde_json::json!({"comment_id": new_id, "post_id": cid, "from": "none", "to": "waiting"});
        st.plugins.run_action("action.comment.status_changed", &st.db, &ev.to_string()).await;
    }
    if status == "approved" {
        redirect(&format!("{back}#comment-{new_id}"))
    } else {
        redirect(&format!("{back}?comment=waiting#respond"))
    }
}

