use super::*;

// ---------------------------------------------------------------------------
// 修订历史
// ---------------------------------------------------------------------------

/// 内容存在 + 类型匹配 + 当前角色可操作（作者只能动自己的）。
pub(crate) async fn revision_guard(a: &Actx, kind: &str, id: i64) -> Result<(pagella_core::models::Content, String), Response> {
    if !a.can(kind_section(kind)) {
        return Err(a.forbidden("当前角色无权操作该内容"));
    }
    let Some(c) = repo::content_by_id(&a.st.db, id).await.ok().flatten() else {
        return Err(not_found(a));
    };
    if c.r#type != kind {
        return Err(not_found(a));
    }
    if a.role() == "author" && c.author_id != a.uid() {
        return Err(a.forbidden("作者只能操作自己的文章"));
    }
    Ok((c, kind_base(kind)))
}

pub(crate) async fn post_revisions(a: &Actx, kind: &str, id: i64) -> Response {
    let (c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let section = kind_section(kind);
    let tz = a.tz();
    let revs = repo::revisions_for_content(&a.st.db, id, 100).await.unwrap_or_default();
    let uname: std::collections::HashMap<i64, String> = repo::user_list(&a.st.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|u| (u.id, if u.screen_name.trim().is_empty() { u.name } else { u.screen_name }))
        .collect();
    let mut rows = String::new();
    for (i, r) in revs.iter().enumerate() {
        let when = fmt_dt(r.created_at, &tz, "%Y-%m-%d %H:%M:%S");
        let editor = uname.get(&r.editor_id).cloned().unwrap_or_else(|| "—".to_string());
        let fields: Vec<String> = repo::fields_from_json(&r.fields_json)
            .into_iter()
            .map(|(k, v)| format!("{}={}", esc(&k), esc(&v)))
            .collect();
        let mut preview: String = r.excerpt.chars().take(60).collect();
        if r.excerpt.chars().count() > 60 {
            preview.push('…');
        }
        let rev_title = if r.title_raw.is_empty() { &r.title } else { &r.title_raw };
        let fields_text = fields.join(" · ");
        let fields_line = if fields_text.is_empty() {
            String::new()
        } else {
            format!("<span class=\"rev-fields\">字段：{fields_text}</span>")
        };
        let rev_meta = if i == 0 { "<span class=\"tag\">最近</span>" } else { "" };
        rows.push_str(&format!(
            "<tr><td><code>#{rid}</code> {rev_meta}</td><td class=\"col-date\">{when}</td><td>{editor}</td><td><span class=\"tag\">{status}</span></td><td class=\"rev-cell\"><strong class=\"rev-title\">{title}</strong><span class=\"rev-excerpt\">{preview}</span>{fields_line}</td><td class=\"col-ops\"><div class=\"ops\"><form method=\"post\" action=\"{base}/{id}/revisions/{rid}/restore\" data-confirm=\"确认把内容回滚到这个版本？当前版本会先存入历史。\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">回滚到此版本</button></form><form method=\"post\" action=\"{base}/{id}/revisions/{rid}/delete\" data-confirm=\"确认删除这条历史版本？\">{csrf}<button class=\"btn btn--ghost btn--sm\" type=\"submit\">删除</button></form></div></td></tr>",
            rid = r.id,
            rev_meta = rev_meta,
            when = esc(&when),
            editor = esc(&editor),
            status = esc(status_label(&r.status)),
            title = esc(rev_title),
            preview = esc(&preview),
            fields_line = fields_line,
            base = base,
            id = id,
            csrf = a.form_hidden(),
        ));
    }
    if revs.is_empty() {
        rows.push_str("<tr><td colspan=\"6\" class=\"empty-cell\">还没有历史版本：内容第一次被修改前，旧版本会自动保存到这里。</td></tr>");
    }
    let title_now = if c.title_raw.is_empty() { c.title.clone() } else { c.title_raw.clone() };
    let body = format!(
        concat!(
            "<div class=\"sec-head rev-head\"><div><p class=\"sec-desc\">当前版本：<strong>{title_now}</strong>（{status}，{modified}）。每次保存前旧版本自动存入这里，最多保留 50 条；回滚前也会先把当前版本存进来。</p></div>",
            "<div class=\"sec-ops\"><a class=\"btn btn--ghost btn--sm\" href=\"{base}/{id}\">返回编辑</a></div></div>",
            "<div class=\"panel\"><div class=\"table-wrap\"><table class=\"table rev-table\"><thead><tr><th>版本</th><th class=\"col-date\">时间</th><th>修改人</th><th>状态</th><th>标题与摘要</th><th class=\"col-ops\">操作</th></tr></thead><tbody>{rows}</tbody></table></div></div>",
        ),
        base = base,
        id = id,
        title_now = esc(&title_now),
        status = esc(status_label(&c.status)),
        modified = esc(&fmt_dt(c.modified_at, &tz, "%Y-%m-%d %H:%M:%S")),
        rows = rows,
    );
    a.admin_page("修订历史", section, &body)
}

pub(crate) async fn revision_restore(a: &mut Actx, kind: &str, id: i64, rid: i64) -> Response {
    let (_c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if repo::revision_by_id(&a.st.db, id, rid).await.ok().flatten().is_none() {
        return a.message_page("回滚失败", "修订版本不存在或已删除。");
    }
    let ok = match crate::content_write::restore_revision(&a.st, a.role(), a.uid(), id, rid).await {
        Ok(ok) => ok,
        Err(crate::content_write::WriteError::NotFound) => return not_found(a),
        Err(crate::content_write::WriteError::Forbidden(m)) => return a.forbidden(&m),
        Err(crate::content_write::WriteError::Invalid(m)) | Err(crate::content_write::WriteError::Db(m)) => {
            return a.message_page("回滚失败", &m)
        }
    };
    a.audit("content.revision.restore", &ok.slug, &format!("id={} revision={rid} status={}", ok.id, ok.status)).await;
    a.redirect(&format!("{base}/{id}?m=revision_restored"))
}

pub(crate) async fn revision_delete(a: &mut Actx, kind: &str, id: i64, rid: i64) -> Response {
    let (c, base) = match revision_guard(a, kind, id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _ = repo::revision_delete(&a.st.db, id, rid).await;
    a.audit("content.revision.delete", &c.slug, &format!("id={id} revision={rid}")).await;
    a.redirect(&format!("{base}/{id}/revisions?m=revision_deleted"))
}
