use super::*;

// ================= 工具：备份 / 恢复 / 导入导出 / 重建 =================

pub(crate) fn ensure_tools(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "tools") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权使用工具"));
    }
    Ok(())
}

pub(crate) async fn tools_backups_list(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let rows = crate::admin::content::list_backups(&c.st);
    let items: Vec<Value> = rows
        .iter()
        .map(|(name, size, mtime)| json!({"name": name, "size": size, "mtime": mtime}))
        .collect();
    json_response(StatusCode::OK, &json!({"items": items, "total": items.len() as i64}))
}

pub(crate) async fn tools_backup_get(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return not_found();
    }
    let path = c.st.backups_dir.join(name);
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) => m,
        Err(_) => return not_found(),
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    json_response(StatusCode::OK, &json!({"name": name, "size": meta.len(), "mtime": mtime}))
}

pub(crate) async fn tools_download(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return not_found();
    }
    let path = c.st.backups_dir.join(name);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => return not_found(),
    };
    let mut resp = Response::builder().status(StatusCode::OK);
    resp = resp
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .header(header::CACHE_CONTROL, "no-store");
    resp.body(Body::from(bytes)).unwrap_or_else(|_| Response::new(Body::empty()))
}

pub(crate) async fn tools_restore(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = need_password(c, &v).await {
        return r;
    }
    if !crate::admin::content::valid_backup_name(name) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "备份文件名非法");
    }
    let src = c.st.backups_dir.join(name);
    if !src.is_file() {
        return api_err(StatusCode::NOT_FOUND, "not_found", "备份文件不存在");
    }
    let pre = c.st.backups_dir.join(format!("pre-restore-{}.db", now()));
    if let Err(e) = crate::admin::content::pre_restore_backup(&c.st.db, &pre).await {
        return api_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &format!("恢复前自动备份失败，已中止恢复（当前数据库未改动）：{e:#}"),
        );
    }
    if let Err(e) = crate::admin::content::restore_from(&c.st, &src).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("恢复失败：{e}"));
    }
    let _ = c.st.refresh_site().await;
    let _ = c.st.reload_theme();
    let _ = c.st.reload_plugins().await;
    c.st.cache.clear();
    let _ = repo::audit(&c.st.db, c.actor.user.id, "backup.restore", name, &c.ip, "恢复备份并清空会话").await;
    let _ = crate::static_pages::rotate_to_old(&c.st);
    Arc::clone(&c.st).spawn_static_rebuild();
    json_response(StatusCode::OK, &json!({"restored": true, "name": name, "pre_backup": pre.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string()}))
}

pub(crate) async fn tools_export(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let contents: Vec<Content> = sqlx::query_as("SELECT * FROM contents ORDER BY id")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let mut metas = repo::meta_list(&c.st.db, "category").await.unwrap_or_default();
    metas.extend(repo::meta_list(&c.st.db, "tag").await.unwrap_or_default());
    let rels: Vec<(i64, i64)> = sqlx::query_as("SELECT cid, mid FROM relationships ORDER BY cid, mid")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let comments: Vec<pagella_core::models::Comment> = sqlx::query_as("SELECT * FROM comments ORDER BY id")
        .fetch_all(&c.st.db.pool)
        .await
        .unwrap_or_default();
    let fields_rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT cid, name, value FROM content_fields ORDER BY cid, name")
            .fetch_all(&c.st.db.pool)
            .await
            .unwrap_or_default();
    let fields: Vec<Value> = fields_rows
        .into_iter()
        .map(|(cid, name, value)| json!({"cid": cid, "name": name, "value": value}))
        .collect();
    let out = json!({
        "version": APP_VERSION,
        "exported_at": now(),
        "contents": contents,
        "metas": metas,
        "relationships": rels,
        "comments": comments,
        "fields": fields,
    });
    audit(
        c,
        "export.run",
        "json",
        &format!(
            "contents={} comments={}",
            out["contents"].as_array().map(|v| v.len()).unwrap_or(0),
            out["comments"].as_array().map(|v| v.len()).unwrap_or(0)
        ),
    )
    .await;
    let body = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string());
    let mut resp = Response::builder().status(StatusCode::OK);
    resp = resp
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"pagella-export-{}.json\"", now()))
        .header(header::CACHE_CONTROL, "no-store");
    resp.body(Body::from(body)).unwrap_or_else(|_| Response::new(Body::empty()))
}

pub(crate) async fn tools_import(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut data: Vec<u8> = Vec::new();
    let mut stem = String::new();
    if let Some(s) = get_str(&v, "data") {
        data = s.into_bytes();
    } else if let Some(b64) = get_str(&v, "data_base64").or_else(|| get_str(&v, "file_base64")) {
        match decode_base64(&b64) {
            Ok(b) => data = b,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("base64 解码失败：{e}")),
        }
    } else if let Some(s) = get_str(&v, "name") {
        // 便捷形态：按文件名取已上传的 stem（Markdown slug 回退）
        stem = s
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&s)
            .rsplit_once('.')
            .map(|(x, _)| x.to_string())
            .unwrap_or_default();
        data = Vec::new();
    }
    if let Some(s) = get_str(&v, "stem") {
        stem = s;
    }
    if data.iter().all(|b| b.is_ascii_whitespace()) {
        return api_err(
            StatusCode::BAD_REQUEST,
            "missing_field",
            "缺少 data / data_base64（Pagella JSON 导出 / WordPress WXR / Typecho .dat / Markdown）",
        );
    }
    let tz_name = c.st.site_opts().tz_name_str().to_string();
    let tz = tz_parse(&tz_name).unwrap_or(chrono_tz::UTC);
    let bundle = match crate::import::parse_bytes(&data, &stem, tz) {
        Ok(b) => b,
        Err(e) => return api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    };
    match crate::import::run_import(&c.st, &bundle, c.actor.user.id, &c.ip, false).await {
        Ok(rep) => json_response(
            StatusCode::OK,
            &json!({
                "source": rep.source, "contents_imported": rep.contents_imported,
                "contents_skipped": rep.contents_skipped, "contents_ignored": rep.contents_ignored,
                "comments_imported": rep.comments_imported, "comments_skipped": rep.comments_skipped,
                "dry_run": rep.dry_run,
            }),
        ),
        Err(e) => api_err(StatusCode::BAD_REQUEST, "import_failed", &format!("{e:#}")),
    }
}

pub(crate) async fn tools_rebuild(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    c.st.cache.clear();
    if crate::admin::content::has_write_path_filter(&c.st) {
        crate::admin::content::spawn_plugin_change_rebuild(&c.st);
        audit(c, "cache.flush", "static", "重放写路径过滤器并重建（后台）").await;
    } else {
        let _ = crate::static_pages::rotate_to_old(&c.st);
        Arc::clone(&c.st).spawn_static_rebuild();
        audit(c, "cache.flush", "static", "触发全量静态重建（后台队列）").await;
    }
    json_response(StatusCode::OK, &json!({"rebuilt": true}))
}

pub(crate) async fn tools_flush(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    c.st.cache.clear();
    audit(c, "cache.flush", "moka", "手动清空页面缓存").await;
    json_response(StatusCode::OK, &json!({"flushed": true}))
}

pub(crate) async fn tools_check_update(c: &Ctx) -> Response {
    if let Err(r) = ensure_tools(c) {
        return r;
    }
    let cfg = &c.st.cfg.update;
    let msg = if cfg.enabled {
        format!(
            "当前版本 {}。更新检查已启用（feed_url={}），但当前构建未链接 HTTP 客户端，无法联网查询；请手工访问发布页比对版本。",
            APP_VERSION, cfg.feed_url
        )
    } else {
        format!(
            "当前版本 {}。更新检查未启用（config.toml [update].enabled=false）。",
            APP_VERSION
        )
    };
    json_response(StatusCode::OK, &json!({"current_version": APP_VERSION, "enabled": cfg.enabled, "feed_url": cfg.feed_url, "message": msg}))
}
