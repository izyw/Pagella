use super::*;

// ---------------------------------------------------------------------------
// 写路径过滤器重放（插件启停 / 设置保存 / 删除后的统一收尾）
// ---------------------------------------------------------------------------

/// 当前启用插件里是否存在写路径过滤器（filter.title / filter.content / filter.excerpt）。
pub(crate) fn has_write_path_filter(st: &AppState) -> bool {
    st.plugins.list().iter().any(|p| {
        p.enabled
            && p.hooks
                .iter()
                .any(|h| matches!(h.as_str(), "filter.title" | "filter.content" | "filter.excerpt"))
    })
}

/// 按当前启用插件链重放写路径过滤器，写回 contents 的派生列（title/html/html_hash/excerpt），
/// 不改 modified_at / text / title_raw。title 输入始终取 title_raw（缺省回退 title），避免二次过滤叠加。
/// 返回已更新的内容条数。
pub(crate) async fn rerender_all_contents(st: &Arc<AppState>) -> usize {
    let rows = match repo::content_all_for_rebuild(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("写路径过滤器重放：读取内容失败：{e:#}");
            return 0;
        }
    };
    let plugin_ids = st.plugins.content_filter_ids();
    let mut n = 0usize;
    for r in rows {
        let title_src = if r.title_raw.is_empty() { r.title.clone() } else { r.title_raw.clone() };
        let title_arg = json!({"post_id": r.id, "title": title_src}).to_string();
        let title_out = st.plugins.run_filter("filter.title", &st.db, &title_arg).await;
        let title = pagella_plugin::filter_field(&title_out, "title").unwrap_or_else(|| title_src.clone());
        let rendered = render_markdown(&r.text);
        let content_arg = json!({"post_id": r.id, "html": rendered.html}).to_string();
        let content_out = st.plugins.run_filter("filter.content", &st.db, &content_arg).await;
        // 审计 #6 补漏：重放路径与保存路径一致，插件输出写回前二次清洗。
        let html = sanitize(&pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone()));
        let excerpt_raw = excerpt_from_html(&html, 150);
        let excerpt_arg = json!({"post_id": r.id, "excerpt": excerpt_raw}).to_string();
        let excerpt_out = st.plugins.run_filter("filter.excerpt", &st.db, &excerpt_arg).await;
        let excerpt = pagella_plugin::filter_field(&excerpt_out, "excerpt").unwrap_or(excerpt_raw);
        let hh = html_hash(&r.text, &plugin_ids);
        match repo::content_update_derived(&st.db, r.id, &title, &html, &hh, &excerpt).await {
            Ok(()) => n += 1,
            Err(e) => tracing::warn!("写路径过滤器重放：写入内容 {} 失败：{e:#}", r.id),
        }
    }
    n
}

/// 插件变更后的统一收尾（后台）：重放写路径过滤器 → 失效页面缓存 → 静态页重建。
/// 顺序固定：静态页必须落在内容更新之后，否则会落盘旧内容。
/// 审计 #7：重建尾段走静态队列（`spawn_static_rebuild` 独立线程 + 防抖），
/// 不再在 async 任务里直跑 `rebuild_all` 占住 runtime worker 做全量渲染/压缩。
pub(crate) fn spawn_plugin_change_rebuild(st: &Arc<AppState>) {
    let st = st.clone();
    tokio::spawn(async move {
        let n = rerender_all_contents(&st).await;
        if n > 0 {
            tracing::info!("写路径过滤器重放完成：{n} 条内容");
            let _ = st.bump_epoch().await;
        }
        let _ = crate::static_pages::rotate_to_old(&st);
        st.spawn_static_rebuild();
    });
}

pub(crate) async fn plugin_toggle(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let write_before = has_write_path_filter(&a.st);
    let new_val = if p.enabled { "0" } else { "1" };
    let key = format!("plugin.{id}.enabled");
    if new_val == "0" {
        // 先触发 lifecycle.deactivate（此刻插件仍启用），再写停用标记并重载
        let _ = a
            .st
            .plugins
            .run_action("lifecycle.deactivate", &a.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if let Err(e) = repo::opt_set(&a.st.db, &key, new_val).await {
        return a.message_page("操作失败", &format!("{e:#}"));
    }
    let _ = a.st.reload_plugins().await;
    let _ = a.st.bump_epoch().await;
    a.audit(if new_val == "1" { "plugin.enable" } else { "plugin.disable" }, id, "").await;
    if new_val == "1" {
        let _ = a
            .st
            .plugins
            .run_action("lifecycle.activate", &a.st.db, &json!({"plugin_id": id}).to_string())
            .await;
    }
    if write_before || has_write_path_filter(&a.st) {
        // 涉及内容过滤器：后台按当前启用链重放全部内容，再重建静态页（启用/停用即对已有文章生效）
        spawn_plugin_change_rebuild(&a.st);
    } else {
        let _ = crate::static_pages::rotate_to_old(&a.st);
        a.st.spawn_static_rebuild();
    }
    a.redirect(&format!("/admin/plugins?m={}", if new_val == "1" { "enabled" } else { "disabled" }))
}

pub(crate) async fn plugin_settings_save(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let form = a.form();
    let mut pairs: Vec<(String, String)> = Vec::new();
    for s in &p.settings {
        let key = format!("s_{}", s.key);
        let val = form.get(&key).cloned().unwrap_or_else(|| if s.kind == "bool" { "0".to_string() } else { String::new() });
        pairs.push((format!("plugin.{id}.setting.{}", s.key), val));
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.reload_plugins().await;
    let _ = a.st.bump_epoch().await;
    a.audit("plugin.settings", id, "更新插件设置").await;
    if has_write_path_filter(&a.st) {
        // 设置可能改变过滤行为：后台重放写路径过滤器并重建静态页
        spawn_plugin_change_rebuild(&a.st);
    }
    a.redirect(&format!("/admin/plugins/{id}?m=saved"))
}
