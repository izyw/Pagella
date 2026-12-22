use super::*;

// ---------------------------------------------------------------------------
// 评论
// ---------------------------------------------------------------------------

pub(crate) async fn comments_page(a: &Actx) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let status = a.query.get("status").cloned().filter(|s| !s.is_empty());
    let status = match status.as_deref() {
        Some("approved") | Some("waiting") | Some("spam") => status,
        _ => None,
    };
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let per_page_choices: &[i64] = &[10, 30, 50, 100];
    let per_page: i64 = a
        .query
        .get("per_page")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| per_page_choices.contains(n))
        .unwrap_or(30);
    let limit = per_page;
    let batch_mode = a.query.get("batch").map(|v| v == "1").unwrap_or(false);
    let (rows, total) = repo::comments_admin(&a.st.db, status.as_deref(), None, None, limit, (page - 1) * limit)
        .await
        .unwrap_or_default();
    let tz = a.tz();
    let mut items = String::new();
    let mut del_forms = String::new();
    for c in &rows {
        let mut ops = String::new();
        for (st, label) in [("approved", "通过"), ("waiting", "待审"), ("spam", "垃圾")] {
            if c.status != st {
                ops.push_str(&format!(
                    "<form method=\"post\" action=\"/admin/comments/{id}/status\" class=\"inline\">{csrf}<input type=\"hidden\" name=\"status\" value=\"{st}\"><button class=\"link\" type=\"submit\">{label}</button></form>",
                    id = c.id,
                    csrf = a.form_hidden(),
                    st = st,
                    label = label
                ));
            }
        }
        ops.push_str(&format!(
            "<button class=\"link danger\" type=\"submit\" form=\"cd-{id}\" data-confirm=\"确认删除该评论及其回复？\">删除</button>",
            id = c.id
        ));
        let url_line = if c.url.trim().is_empty() {
            String::new()
        } else {
            format!("<span class=\"line mono\">{}</span>", esc(&c.url))
        };
        let more = format!(
            concat!(
                "<details class=\"cm-more\"><summary>编辑 / 回复</summary>",
                "<div class=\"cm-forms\">",
                "<form method=\"post\" action=\"/admin/comments/{id}/edit\" class=\"cm-form\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">",
                "<label><span class=\"fl\">评论正文</span><textarea name=\"text\" rows=\"3\" required>{text}</textarea></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--sm\" type=\"submit\">保存正文</button></div></form>",
                "<form method=\"post\" action=\"/admin/comments/{id}/reply\" class=\"cm-form\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">",
                "<label><span class=\"fl\">管理员回复</span><textarea name=\"text\" rows=\"2\" placeholder=\"以管理员身份回复 {author}…\" required></textarea></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--sm\" type=\"submit\">发表回复</button></div></form>",
                "</div></details>",
            ),
            id = c.id,
            csrf = a.csrf.as_str(),
            text = esc(&c.text),
            author = esc(&c.author),
        );
        del_forms.push_str(&format!(
            "<form id=\"cd-{id}\" method=\"post\" action=\"/admin/comments/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = c.id,
            csrf = a.form_hidden()
        ));
        let check = if batch_mode {
            format!(
                "<label class=\"cm-check\"><input type=\"checkbox\" name=\"ids\" value=\"{id}\" form=\"batch-form\" aria-label=\"选择评论 #{id}\"></label>",
                id = c.id
            )
        } else {
            String::new()
        };
        items.push_str(&format!(
            concat!(
                "<article class=\"cm-item is-{st_cls}\">",
                "{check}",
                "<div class=\"cm-who\"><strong class=\"cm-author\">{author}</strong>",
                "<span class=\"line mono\">{mail}</span>{url_line}",
                "<div class=\"cm-tagrow\"><span class=\"tag st-{st}\">{st_label}</span><span class=\"mono\">#{id}</span><span class=\"mono\">{time}</span><span class=\"mono\">{ip}</span></div>",
                "</div>",
                "<div class=\"cm-body\"><p class=\"cm-text\">{text}</p>",
                "<p class=\"cm-ctx\"><a href=\"/admin/posts/{cid}\">文章 #{cid}</a></p>",
                "<div class=\"cm-ops\">{ops}<span class=\"spacer\"></span></div>",
                "{more}",
                "</div></article>",
            ),
            id = c.id,
            check = check,
            st = esc(&c.status),
            st_cls = if c.status == "waiting" { "waiting" } else if c.status == "spam" { "spam" } else { "ok" },
            st_label = esc(status_label(&c.status)),
            author = esc(&c.author),
            mail = esc(&c.mail),
            url_line = url_line,
            time = esc(&fmt_dt(c.created_at, &tz, "%m-%d %H:%M")),
            ip = esc(&c.ip_prefix),
            text = esc(&pagella_core::util::take_chars(&c.text, 160)),
            cid = c.cid,
            ops = ops,
            more = more,
        ));
    }
    if items.is_empty() {
        items.push_str("<p class=\"term-empty\">暂无评论</p>");
    }
    let cur = status.as_deref().unwrap_or("");
    let per_page_q = if per_page != 30 { format!("per_page={per_page}") } else { String::new() };
    let tabs = [("", "全部"), ("waiting", "待审"), ("approved", "已通过"), ("spam", "垃圾")]
        .iter()
        .map(|(v, label)| {
            let mut qs: Vec<String> = Vec::new();
            if !v.is_empty() {
                qs.push(format!("status={v}"));
            }
            if !per_page_q.is_empty() {
                qs.push(per_page_q.clone());
            }
            format!(
                "<a href=\"/admin/comments{qs}\"{cur}>{label}</a>",
                qs = if qs.is_empty() { String::new() } else { format!("?{}", qs.join("&")) },
                cur = if *v == cur { " aria-current=\"true\"" } else { "" },
                label = label
            )
        })
        .collect::<String>();
    let total_pages = ((total + limit - 1) / limit).max(1);
    let per_page_s = per_page.to_string();
    let mut pager_extra: Vec<(&str, &str)> = Vec::new();
    if let Some(s) = status.as_deref() {
        pager_extra.push(("status", s));
    }
    if per_page != 30 {
        pager_extra.push(("per_page", per_page_s.as_str()));
    }
    let pager = pager_html("/admin/comments", page, total_pages, pager_extra);
    let hidden_status2 = status
        .as_deref()
        .map(|s| format!("<input type=\"hidden\" name=\"status\" value=\"{}\">", esc(s)))
        .unwrap_or_default();
    let perpage_options = per_page_choices
        .iter()
        .map(|n| format!("<option value=\"{n}\"{}>{n} 条/页</option>", if *n == per_page { " selected" } else { "" }))
        .collect::<String>();
    let perpage_form = format!(
        "<form method=\"get\" action=\"/admin/comments\" class=\"inline-form perpage-form\">{hidden_status2}<label class=\"small\" for=\"per-page\">每页</label><select id=\"per-page\" name=\"per_page\" data-auto-submit>{perpage_options}</select><button class=\"btn btn--sm\" type=\"submit\">应用</button></form>"
    );
    let mut filter_parts: Vec<String> = Vec::new();
    if let Some(s) = status.as_deref() {
        filter_parts.push(format!("status={s}"));
    }
    if per_page != 30 {
        filter_parts.push(format!("per_page={per_page}"));
    }
    let batch_href = {
        let mut parts = filter_parts;
        if !batch_mode {
            parts.push("batch=1".to_string());
        }
        if parts.is_empty() {
            "/admin/comments".to_string()
        } else {
            format!("/admin/comments?{}", parts.join("&"))
        }
    };
    let batch_toggle = format!(
        "<a class=\"batch-toggle{}\" href=\"{}\">{}</a>",
        if batch_mode { " is-on" } else { "" },
        batch_href,
        if batch_mode { "退出批量" } else { "批量操作" }
    );
    let batch_form = if batch_mode {
        format!(
            "<form id=\"batch-form\" method=\"post\" action=\"/admin/comments/batch\" class=\"batch-form\" data-batch>{csrf}<div class=\"batch-bar\"><span class=\"batch-info\" data-batch-count data-batch-idle=\"勾选左侧复选框后可批量操作\">勾选左侧复选框后可批量操作</span><label class=\"batch-all\"><input type=\"checkbox\" data-batch-all=\"batch-form\"> 全选本页</label><div class=\"batch-actions\"><label class=\"sr\" for=\"batch-action\">批量操作</label><select id=\"batch-action\" name=\"action\" class=\"batch-select\"><option value=\"\">批量操作…</option><optgroup label=\"状态\"><option value=\"approved\">通过</option><option value=\"waiting\">待审</option><option value=\"spam\">垃圾</option></optgroup><optgroup label=\"危险\"><option value=\"delete\">删除</option></optgroup></select><button class=\"btn btn--sm\" type=\"submit\" data-batch-submit data-confirm=\"确认对选中的评论执行该批量操作？\">执行</button><button class=\"btn btn--ghost btn--sm\" type=\"button\" data-batch-clear>取消选择</button></div></div></form>",
            csrf = a.form_hidden()
        )
    } else {
        String::new()
    };
    let cm_list_cls = if batch_mode { "cm-list is-batch" } else { "cm-list" };
    let body = format!(
        "<div class=\"toolbar\"><nav class=\"tabs\" aria-label=\"按状态筛选\">{tabs}</nav><div class=\"toolbar-tools\">{batch_toggle}<span class=\"result-meta muted small\">共 {total} 条</span>{perpage_form}</div></div>{batch_form}<div class=\"panel\"><div class=\"{cm_list_cls}\">{items}</div></div>{pager}{del_forms}",
        tabs = tabs,
        batch_toggle = batch_toggle,
        total = total,
        perpage_form = perpage_form,
        batch_form = batch_form,
        cm_list_cls = cm_list_cls,
        items = items,
        pager = pager,
        del_forms = del_forms
    );
    a.admin_page("评论", "comments", &body)
}

pub(crate) async fn comment_status(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let st_new = a.f(&form, "status");
    if !["approved", "waiting", "spam"].contains(&st_new.as_str()) {
        return a.message_page("操作失败", "非法的评论状态。");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::comment_set_status(&a.st.db, id, &st_new).await;
    let _ = repo::recompute_comments_num(&a.st.db, c.cid).await;
    a.audit("comment.status", &format!("comment#{id}"), &format!("{} → {st_new}", c.status)).await;
    if c.status != st_new && a.st.plugins.has_hook("action.comment.status_changed") {
        let ev = json!({"comment_id": id, "post_id": c.cid, "from": c.status, "to": st_new});
        a.st.plugins.run_action("action.comment.status_changed", &a.st.db, &ev.to_string()).await;
    }
    if st_new == "approved" {
        a.st
            .plugins
            .run_action(
                "action.comment.approved",
                &a.st.db,
                &json!({
                    "id": id, "post_id": c.cid, "author": c.author, "mail": c.mail,
                    "text": c.text, "created_at": c.created_at,
                }).to_string(),
            )
            .await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=saved")
}

pub(crate) async fn comment_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::comment_delete(&a.st.db, id).await;
    let _ = repo::recompute_comments_num(&a.st.db, c.cid).await;
    a.audit("comment.delete", &format!("comment#{id}"), &format!("cid={}", c.cid)).await;
    if a.st.plugins.has_hook("action.comment.deleted") {
        let ev = json!({"comment_id": id, "post_id": c.cid, "parent_id": c.parent_id});
        a.st.plugins.run_action("action.comment.deleted", &a.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=deleted")
}

pub(crate) async fn comment_edit(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let text = a.f(&form, "text").trim().to_string();
    if text.is_empty() || text.chars().count() > 5000 {
        return a.message_page("保存失败", "评论内容需为 1–5000 个字符。");
    }
    let Some(c) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if let Err(e) = repo::comment_set_text(&a.st.db, id, &text).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    a.audit("comment.edit", &format!("comment#{id}"), &format!("cid={}", c.cid)).await;
    if a.st.plugins.has_hook("action.comment.updated") {
        let ev = json!({"comment_id": id, "post_id": c.cid});
        a.st.plugins.run_action("action.comment.updated", &a.st.db, &ev.to_string()).await;
    }
    crate::public::invalidate_after_comment_change(&a.st, c.cid).await;
    a.redirect("/admin/comments?m=saved")
}

pub(crate) async fn comment_reply(a: &mut Actx, id: i64) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let text = a.f(&form, "text").trim().to_string();
    if text.is_empty() || text.chars().count() > 5000 {
        return a.message_page("回复失败", "回复内容需为 1–5000 个字符。");
    }
    let Some(parent) = repo::comment_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let Some(u) = a.user().cloned() else {
        return a.forbidden("需要登录");
    };
    let uname = {
        let s = u.screen_name.trim();
        if s.is_empty() { u.name.clone() } else { s.to_string() }
    };
    let input = repo::CommentInput {
        cid: parent.cid,
        parent_id: id,
        author_id: u.id,
        author: uname.clone(),
        mail: u.mail.clone(),
        url: u.url.clone(),
        ip_prefix: a.ip.clone(),
        agent: "admin-reply".to_string(),
        text: text.clone(),
        status: "approved".to_string(),
    };
    let new_id = match a.st.submit_comment(input).await {
        Ok(v) => v,
        Err(e) => return a.message_page("回复失败", &e),
    };
    a.audit("comment.reply", &format!("comment#{new_id}"), &format!("parent={id} cid={}", parent.cid)).await;
    let site = a.st.site_opts();
    let content = repo::content_by_id(&a.st.db, parent.cid).await.ok().flatten();
    let (ptitle, purl) = match &content {
        Some(c) => {
            let rels = repo::rels_for_content(&a.st.db, c.id).await.unwrap_or_default();
            (c.title.clone(), render_public::permalink(c, &site, render_public::first_category_slug(&rels)))
        }
        None => (String::new(), String::new()),
    };
    crate::notify::comment_submitted(
        &a.st, &ptitle, &purl, &uname, &u.mail, &text, "approved", id, Some(parent.mail.clone()),
    )
    .await;
    if a.st.plugins.has_hook("action.comment.created") || a.st.plugins.has_hook("action.comment.approved") {
        let payload = json!({
            "id": new_id, "post_id": parent.cid, "cid": parent.cid, "parent": id,
            "author": uname, "mail": u.mail, "url": u.url, "text": text, "status": "approved",
            "created_at": now(), "post_title": ptitle, "post_url": purl, "admin_reply": true,
        })
        .to_string();
        if a.st.plugins.has_hook("action.comment.created") {
            a.st.plugins.run_action("action.comment.created", &a.st.db, &payload).await;
        }
        if a.st.plugins.has_hook("action.comment.approved") {
            a.st.plugins.run_action("action.comment.approved", &a.st.db, &payload).await;
        }
    }
    crate::public::invalidate_after_comment_change(&a.st, parent.cid).await;
    a.redirect("/admin/comments?m=saved")
}

/// 批量操作评论：`action` 取 approved/waiting/spam/delete，`ids` 为多选复选框的重复表单字段。
/// 状态变更复用单条逻辑的副作用（重算评论数、缓存失效、插件事件），并按内容去重收尾。
pub(crate) async fn comment_batch(a: &mut Actx) -> Response {
    if !a.can("comments") {
        return a.forbidden("当前角色无权管理评论");
    }
    let form = a.form();
    let multi = a.form_multi();
    let action = a.f(&form, "action");
    let mut ids: Vec<i64> = multi
        .get("ids")
        .map(|v| v.iter().filter_map(|s| s.trim().parse::<i64>().ok()).filter(|id| *id > 0).collect())
        .unwrap_or_default();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return a.redirect("/admin/comments?m=batch_empty");
    }
    const MAX_BATCH: usize = 200;
    if ids.len() > MAX_BATCH {
        return a.message_page(
            "批量操作",
            &format!("一次最多批量操作 {MAX_BATCH} 项，请缩小选择范围后重试。"),
        );
    }
    let is_delete = action == "delete";
    if action.is_empty() {
        return a.message_page("批量操作", "请先选择要执行的批量操作。");
    }
    if !is_delete && !["approved", "waiting", "spam"].contains(&action.as_str()) {
        return a.message_page("批量操作", "不支持的批量操作类型。");
    }
    let mut done = 0usize;
    let mut skipped = 0usize;
    let mut cids: Vec<i64> = Vec::new();
    for id in &ids {
        let Some(c) = repo::comment_by_id(&a.st.db, *id).await.ok().flatten() else {
            skipped += 1;
            continue;
        };
        if !cids.contains(&c.cid) {
            cids.push(c.cid);
        }
        if is_delete {
            if repo::comment_delete(&a.st.db, *id).await.is_ok() {
                done += 1;
                if a.st.plugins.has_hook("action.comment.deleted") {
                    let ev = json!({"comment_id": id, "post_id": c.cid, "parent_id": c.parent_id});
                    a.st.plugins
                        .run_action("action.comment.deleted", &a.st.db, &ev.to_string())
                        .await;
                }
            } else {
                skipped += 1;
            }
            continue;
        }
        let st_new = action.as_str();
        if c.status == st_new {
            done += 1;
            continue;
        }
        if let Err(e) = repo::comment_set_status(&a.st.db, *id, st_new).await {
            tracing::warn!("批量修改评论 {id} 状态失败: {e:#}");
            skipped += 1;
            continue;
        }
        done += 1;
        if a.st.plugins.has_hook("action.comment.status_changed") {
            let ev = json!({"comment_id": id, "post_id": c.cid, "from": c.status, "to": st_new});
            a.st.plugins
                .run_action("action.comment.status_changed", &a.st.db, &ev.to_string())
                .await;
        }
        if st_new == "approved" {
            let ev = json!({
                "id": id, "post_id": c.cid, "author": c.author, "mail": c.mail,
                "text": c.text, "created_at": c.created_at,
            });
            a.st.plugins
                .run_action("action.comment.approved", &a.st.db, &ev.to_string())
                .await;
        }
    }
    for cid in &cids {
        let _ = repo::recompute_comments_num(&a.st.db, *cid).await;
        crate::public::invalidate_after_comment_change(&a.st, *cid).await;
    }
    if done > 0 {
        a.audit(
            "comment.batch",
            &format!("batch:{action}"),
            &format!("done={done} skipped={skipped} ids={ids:?}"),
        )
        .await;
    }
    a.redirect("/admin/comments?m=batch_done")
}
