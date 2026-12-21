use super::*;

// ================= 修订删除（供 api.rs 的 posts 路径加挂同义路由由 lib.rs 转发） =================

pub(crate) async fn revision_delete_handler(
    st: &Arc<AppState>,
    role: &str,
    caller_id: i64,
    ip: &str,
    id: i64,
    rid: i64,
) -> Response {
    // kind 由内容决定：post -> posts 段，page -> pages 段；与后台一致。
    let row = match repo::content_by_id(&st.db, id).await {
        Ok(Some(r)) => r,
        _ => return not_found(),
    };
    let section = if row.r#type == "page" { "pages" } else { "posts" };
    if !can(role, section) {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权操作该内容");
    }
    if role == "author" && row.author_id != caller_id {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "作者只能操作自己的文章");
    }
    if repo::revision_by_id(&st.db, id, rid).await.ok().flatten().is_none() {
        return not_found();
    }
    let _ = repo::revision_delete(&st.db, id, rid).await;
    let _ = repo::audit(
        &st.db,
        caller_id,
        "content.revision.delete",
        &row.slug,
        ip,
        &format!("id={id} revision={rid}"),
    )
    .await;
    json_response(StatusCode::OK, &json!({"deleted": true, "id": id, "revision_id": rid}))
}

// 保留 Content 类型在模块内的可见引用（export 路径已直接用 sqlx::query_as）。
#[allow(dead_code)]
pub(crate) type _ContentAlias = Content;
