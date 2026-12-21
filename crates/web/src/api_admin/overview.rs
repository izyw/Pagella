use super::*;

// ================= 仪表盘 / 审计 / 搜索 / 健康 =================

pub(crate) async fn dashboard(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "dashboard") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问仪表盘");
    }
    let st = repo::stats(&c.st.db).await.unwrap_or(repo::Stats {
        posts: 0,
        pages: 0,
        comments: 0,
        pending: 0,
        media: 0,
        users: 0,
        db_bytes: 0,
    });
    let audits = repo::audit_list(&c.st.db, None, 8, 0).await.ok().map(|x| x.0).unwrap_or_default();
    let recent_comments = repo::comments_admin(&c.st.db, Some("waiting"), None, None, 5, 0)
        .await
        .ok()
        .map(|x| x.0)
        .unwrap_or_default();
    let since = now() - 7 * 86400;
    let ts = repo::comment_timestamps_since(&c.st.db, since).await.unwrap_or_default();
    let mut days: Vec<(i64, i64)> = Vec::new();
    for i in (0..7).rev() {
        let day = since + i * 86400 - (since % 86400);
        let cnt = ts.iter().filter(|&&t| t >= day && t < day + 86400).count() as i64;
        days.push((day, cnt));
    }
    json_response(
        StatusCode::OK,
        &json!({
            "stats": {
                "posts": st.posts, "pages": st.pages, "comments": st.comments,
                "pending_comments": st.pending, "media": st.media, "users": st.users,
                "db_bytes": st.db_bytes,
            },
            "recent_audit": audits.iter().map(|r| json!({
                "id": r.id, "created_at": r.created_at, "user_id": r.user_id,
                "action": r.action, "target": r.target, "ip_prefix": r.ip_prefix, "detail": r.detail,
            })).collect::<Vec<_>>(),
            "recent_pending_comments": recent_comments.iter().map(|x| json!({
                "id": x.id, "cid": x.cid, "author": x.author, "text": x.text,
                "status": x.status, "created_at": x.created_at,
            })).collect::<Vec<_>>(),
            "comments_last_7d": days.iter().map(|(d, n)| json!({"t": d, "count": n})).collect::<Vec<_>>(),
            "version": APP_VERSION,
        }),
    )
}

pub(crate) async fn audit_list(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "audit") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权查看审计");
    }
    let (limit, offset) = parse_pagination(c);
    let action = c.query.get("action").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match repo::audit_list(&c.st.db, action.as_deref(), limit, offset).await {
        Ok((rows, total)) => json_response(
            StatusCode::OK,
            &json!({
                "items": rows.iter().map(|r| json!({
                    "id": r.id, "created_at": r.created_at, "user_id": r.user_id,
                    "action": r.action, "target": r.target, "ip_prefix": r.ip_prefix, "detail": r.detail,
                })).collect::<Vec<_>>(),
                "total": total, "limit": limit, "offset": offset,
            }),
        ),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    }
}

pub(crate) async fn search(c: &Ctx) -> Response {
    // 任意已登录角色（与后台搜索要求一致：需登录）；只搜已发布内容。
    let q = c.query.get("q").cloned().unwrap_or_default();
    let q = q.trim();
    if q.is_empty() {
        return json_response(StatusCode::OK, &json!({"items": [], "total": 0}));
    }
    let (limit, offset) = parse_pagination(c);
    let args = repo::QueryArgs::default();
    match repo::search_args(&c.st.db, q, &args, limit, offset).await {
        Ok((rows, total)) => json_response(
            StatusCode::OK,
            &json!({
                "items": rows.iter().map(|r| json!({
                    "id": r.id, "title": r.title, "slug": r.slug, "created_at": r.created_at,
                    "excerpt": r.excerpt, "comments_num": r.comments_num,
                    "snippet": r.snippet, "anchor": r.anchor, "section": r.section,
                })).collect::<Vec<_>>(),
                "total": total, "limit": limit, "offset": offset,
            }),
        ),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("检索失败：{e}")),
    }
}

pub(crate) async fn health(c: &Ctx) -> Response {
    if !can(&c.actor.user.role, "dashboard") {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "无权访问健康信息");
    }
    let v = render_public::render_healthz(&c.st).await;
    json_response(StatusCode::OK, &v)
}
