use super::*;

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

pub(crate) fn list_backups(st: &AppState) -> Vec<(String, u64, i64)> {
    let mut v: Vec<(String, u64, i64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&st.backups_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("db") {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let meta = ent.metadata().ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let mtime = meta
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    v.push((name.to_string(), size, mtime));
                }
            }
        }
    }
    v.sort_by_key(|x| std::cmp::Reverse(x.2));
    v
}

pub(crate) fn valid_backup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name.ends_with(".db")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        && !name.contains("..")
}

pub(crate) async fn tools_page(a: &Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let backups = list_backups(&a.st);
    let tz = a.tz();
    let mut rows = String::new();
    for (idx, (name, size, mtime)) in backups.iter().enumerate() {
        let dl = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
        rows.push_str(&format!(
            "<tr><td class=\"mono\">{name}</td><td class=\"mono\">{kb:.0} KB</td><td class=\"mono\">{time}</td><td class=\"col-ops\"><div class=\"ops\"><a class=\"btn btn--ghost btn--sm\" href=\"/admin/tools/backup/{dl}\">下载</a><button class=\"btn btn--ghost btn--sm del\" type=\"submit\" form=\"rs-{idx}\">恢复此备份</button></div></td></tr>",
            name = esc(name),
            kb = *size as f64 / 1024.0,
            time = esc(&fmt_dt(*mtime, &tz, "%Y-%m-%d %H:%M:%S")),
            dl = dl,
            idx = idx,
        ));
    }
    // 恢复表单（独立、非嵌套）
    let mut forms = String::new();
    for (idx, (name, _, _)) in backups.iter().enumerate() {
        forms.push_str(&format!(
            "<form id=\"rs-{idx}\" method=\"post\" action=\"/admin/tools/restore\" class=\"hidden\">{csrf}<input type=\"hidden\" name=\"name\" value=\"{name}\"></form>",
            csrf = a.form_hidden(),
            name = esc(name)
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"4\" class=\"empty-cell\">暂无备份</td></tr>");
    }
    let static_info = {
        let parent = a.st.static_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut names: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&parent) {
            for e in rd.flatten() {
                if let Ok(n) = e.file_name().into_string() {
                    if n.starts_with("static") {
                        names.push(n);
                    }
                }
            }
        }
        names.sort();
        names.join("、")
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\">",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">01</span>备份与恢复</h2>",
            "<p class=\"sec-desc\">备份使用 SQLite <code>VACUUM INTO</code>（一致性快照）。恢复前会自动再备份当前库为 <code>pre-restore-*.db</code>；恢复后在事务内整表覆盖并清空全部会话（当前会话保留）。</p></div></div>",
            "<div class=\"task-list\">",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">立即备份</p><p class=\"task-desc\">生成一份数据库快照，保存到数据目录的 backups/。</p></div><form method=\"post\" action=\"/admin/tools/backup\">{csrf}<button class=\"btn btn--primary btn--sm\" type=\"submit\">立即备份</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">导出 JSON</p><p class=\"task-desc\">把全部内容、分类、评论与设置导出为一个 JSON 文件，可再次导入。</p></div><a class=\"btn btn--sm\" href=\"/admin/tools/export\">导出 JSON</a></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">清缓存并重建静态页</p><p class=\"task-desc\">若启用了写路径过滤器插件（filter.title/content/excerpt），先按当前插件链重放全部内容，再重建静态页。</p></div><form method=\"post\" action=\"/admin/tools/rebuild\">{csrf}<button class=\"btn btn--sm\" type=\"submit\" title=\"若启用了写路径过滤器插件（filter.title/content/excerpt），先按当前插件链重放全部内容，再重建静态页\">清缓存并重建静态页</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">仅清缓存</p><p class=\"task-desc\">只清空内存缓存，不重建静态页。</p></div><form method=\"post\" action=\"/admin/tools/flush\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">仅清缓存</button></form></div>",
            "<div class=\"task\"><div class=\"task-info\"><p class=\"task-name\">检查更新</p><p class=\"task-desc\">查询最新发布版本并与当前版本对比。</p></div><form method=\"post\" action=\"/admin/tools/check-update\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">检查更新</button></form></div>",
            "</div>",
            "<div class=\"sec-head subsec\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{bc}</span>现有备份</h2></div></div>",
            "<div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>文件名</th><th>大小</th><th>时间</th><th class=\"col-ops\">操作</th></tr></thead><tbody>{rows}</tbody></table></div></div>",
            "<p class=\"hint\">数据目录下的 static 相关目录：{si}</p></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">02</span>导入内容</h2>",
            "<p class=\"sec-desc\">上传文件或粘贴文本，系统会自动识别来源：<b>Pagella 导出 JSON</b>、<b>WordPress WXR（.xml）</b>、<b>Typecho .dat 备份</b>或 <b>Markdown（带 front-matter）</b>。内容按 (类型, slug) 去重跳过；正文用当前渲染管线重新渲染；分类/标签按名称合并；评论按文章映射并保留回复层级。单次上限 {maxmb} MB；命令行批量导入（目录/文件）请用 <code>pagella import &lt;路径&gt;</code>。</p></div></div>",
            "<form method=\"post\" action=\"/admin/tools/import\" enctype=\"multipart/form-data\" class=\"import-form\">{csrf}",
            "<label class=\"field\"><span class=\"fl\">选择文件</span><span class=\"hint\">.json / .xml / .dat / .md / .txt</span><input type=\"file\" name=\"file\" accept=\".json,.xml,.dat,.md,.markdown,.txt,application/json,text/xml,text/markdown\"></label>",
            "<div class=\"or-line\">或粘贴文本（选了文件时以文件为准）</div>",
            "<textarea name=\"data\" rows=\"10\" class=\"code-editor\" placeholder=\"粘贴 Pagella JSON / WordPress WXR / Typecho .dat / Markdown 文本\"></textarea>",
            "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\" data-confirm=\"确认导入？已存在的同 slug 内容会被跳过。\">导入</button></div></form>",
            "</section></div>{forms}",
        ),
        csrf = a.form_hidden(),
        bc = backups.len(),
        rows = rows,
        si = esc(&static_info),
        forms = forms,
        maxmb = a.st.cfg.server.max_body_mb,
    );
    a.admin_page("工具", "tools", &body)
}

pub(crate) async fn tools_backup(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let path = a.st.backups_dir.join(format!("blog-{}.db", now()));
    match a.st.db.backup_to(&path).await {
        Ok(()) => {
            a.audit("backup.create", path.file_name().and_then(|s| s.to_str()).unwrap_or(""), "VACUUM INTO").await;
            let _ = pagella_core::util::prune_backups(&a.st.backups_dir, 14);
            a.redirect("/admin/tools?m=backup")
        }
        Err(e) => a.message_page("备份失败", &format!("{e:#}")),
    }
}

pub(crate) async fn tools_download(a: &Actx, name: &str) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权下载备份");
    }
    if !valid_backup_name(name) {
        return not_found(a);
    }
    let path = a.st.backups_dir.join(name);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return not_found(a);
    };
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(crate) async fn restore_from(st: &AppState, src: &std::path::Path) -> Result<(), String> {
    let _guard = st.db.write().await;
    let mut conn = st.db.pool.acquire().await.map_err(|e| e.to_string())?;
    let src_str = src.display().to_string();
    sqlx::query("ATTACH DATABASE ? AS bak")
        .bind(&src_str)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("附加备份库失败：{e}"))?;
    // 旧版备份缺新表时跳过对应表的拷贝（现有表已随下面 DELETE 清空）：
    // schema ≤ 3 无 api_tokens；schema ≤ 4 无 content_fields / content_revisions。
    let bak_has_tokens = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'api_tokens'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    let bak_has_fields = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'content_fields'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    let bak_has_revisions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM bak.sqlite_master WHERE type = 'table' AND name = 'content_revisions'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("检查备份表结构失败：{e}"))?
        > 0;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("开启事务失败：{e}"))?;
    let mut res: Result<(), String> = Ok(());
    for t in [
        "content_fields",
        "content_revisions",
        "comments",
        "relationships",
        "contents",
        "metas",
        "user_recovery_codes",
        "sessions",
        "audit_log",
        "plugin_kv",
        "media",
        "api_tokens",
        "users",
        "options",
    ] {
        if let Err(e) = sqlx::query(&format!("DELETE FROM {t}")).execute(&mut *conn).await {
            res = Err(format!("清空 {t} 失败：{e}"));
            break;
        }
    }
    if res.is_ok() {
        for t in [
            "users",
            "user_recovery_codes",
            "contents",
            "metas",
            "relationships",
            "comments",
            "media",
            "options",
            "audit_log",
            "plugin_kv",
        ] {
            if let Err(e) = sqlx::query(&format!("INSERT INTO {t} SELECT * FROM bak.{t}")).execute(&mut *conn).await {
                res = Err(format!("恢复 {t} 失败：{e}"));
                break;
            }
        }
    }
    if res.is_ok() && bak_has_tokens {
        if let Err(e) = sqlx::query("INSERT INTO api_tokens SELECT * FROM bak.api_tokens").execute(&mut *conn).await {
            res = Err(format!("恢复 api_tokens 失败：{e}"));
        }
    }
    if res.is_ok() && bak_has_fields {
        if let Err(e) = sqlx::query("INSERT INTO content_fields SELECT * FROM bak.content_fields").execute(&mut *conn).await {
            res = Err(format!("恢复 content_fields 失败：{e}"));
        }
    }
    if res.is_ok() && bak_has_revisions {
        if let Err(e) = sqlx::query("INSERT INTO content_revisions SELECT * FROM bak.content_revisions").execute(&mut *conn).await {
            res = Err(format!("恢复 content_revisions 失败：{e}"));
        }
    }
    match res {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await.map_err(|e| format!("提交失败：{e}"))?;
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            let _ = sqlx::query("DETACH DATABASE bak").execute(&mut *conn).await;
            return Err(e);
        }
    }
    let _ = sqlx::query("DETACH DATABASE bak").execute(&mut *conn).await;
    drop(conn);
    // 恢复后清空全部会话
    let _ = sqlx::query("DELETE FROM sessions").execute(&st.db.pool).await;
    Ok(())
}

/// 恢复前留底：包住 `backup_to`，任何失败原样上抛，调用方据此中止恢复。
pub(crate) async fn pre_restore_backup(db: &pagella_core::db::Db, pre: &std::path::Path) -> anyhow::Result<()> {
    db.backup_to(pre).await
}

pub(crate) async fn tools_restore(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let form = a.form();
    let name = a.f(&form, "name");
    if !valid_backup_name(&name) {
        return a.message_page("恢复失败", "备份文件名非法。");
    }
    let src = a.st.backups_dir.join(&name);
    if !src.is_file() {
        return a.message_page("恢复失败", "备份文件不存在。");
    }
    // 恢复前自动备份当前库：留底失败先中止恢复（当前库原样保留），不要在没有回退副本时覆盖。
    let pre = a.st.backups_dir.join(format!("pre-restore-{}.db", now()));
    if let Err(e) = pre_restore_backup(&a.st.db, &pre).await {
        return a.message_page(
            "恢复失败",
            &format!("恢复前自动备份失败，已中止恢复（当前数据库未改动）：{e:#}。请先处理磁盘空间或备份目录权限问题后再重试。"),
        );
    }
    if let Err(e) = restore_from(&a.st, &src).await {
        return a.message_page("恢复失败", &e);
    }
    // 恢复后：重新读取选项、主题、插件、清缓存、重建
    let _ = a.st.refresh_site().await;
    let _ = a.st.reload_theme();
    let _ = a.st.reload_plugins().await;
    a.st.cache.clear();
    // 恢复后备份里的选项可能覆盖了会话表，但当前会话已在 sessions 里被清空——为当前管理员补发新会话
    if let Some(user) = a.user().cloned() {
        let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if let Ok((_h, cookie)) = issue_session(&a.st, user.id, &a.ip, &ua, "restore").await { a.set_cookies.push(cookie) }
        let _ = repo::audit(&a.st.db, user.id, "backup.restore", &name, &a.ip, "恢复备份并清空会话").await;
    }
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/tools?m=restored")
}

pub(crate) async fn tools_export(a: &Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权导出");
    }
    let contents: Vec<pagella_core::models::Content> =
        sqlx::query_as("SELECT * FROM contents ORDER BY id").fetch_all(&a.st.db.pool).await.unwrap_or_default();
    let mut metas: Vec<pagella_core::models::Meta> = repo::meta_list(&a.st.db, "category").await.unwrap_or_default();
    metas.extend(repo::meta_list(&a.st.db, "tag").await.unwrap_or_default());
    let rels: Vec<(i64, i64)> = sqlx::query_as("SELECT cid, mid FROM relationships ORDER BY cid, mid")
        .fetch_all(&a.st.db.pool)
        .await
        .unwrap_or_default();
    let comments: Vec<pagella_core::models::Comment> =
        sqlx::query_as("SELECT * FROM comments ORDER BY id").fetch_all(&a.st.db.pool).await.unwrap_or_default();
    // 自定义字段随导出带走；修订历史只随数据库备份（工具页「立即备份」）保存，不进入 JSON 导出。
    let fields_rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT cid, name, value FROM content_fields ORDER BY cid, name")
            .fetch_all(&a.st.db.pool)
            .await
            .unwrap_or_default();
    let fields: Vec<serde_json::Value> = fields_rows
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
    a.audit("export.run", "json", &format!("contents={} comments={}", out["contents"].as_array().map(|v| v.len()).unwrap_or(0), out["comments"].as_array().map(|v| v.len()).unwrap_or(0))).await;
    let body = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string());
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"pagella-export-{}.json\"", now()))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(crate) async fn tools_import(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权导入");
    }
    // 输入来源：multipart 上传的 file 优先；没有文件时取表单里的 data 文本（粘贴或纯 urlencoded 提交）。
    let is_multipart = a
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("multipart/form-data"));
    let mut upload_name: Option<String> = None;
    let data: Vec<u8> = if is_multipart {
        match parse_multipart(&a.headers, &a.body) {
            Ok(parts) => {
                let mut picked: Option<MpPart> = None;
                for p in parts {
                    if p.name == "file" && p.filename.is_some() && !p.data.is_empty() {
                        picked = Some(p);
                        break;
                    }
                }
                match picked {
                    Some(f) => {
                        upload_name = f.filename;
                        f.data
                    }
                    None => a.f(&a.form(), "data").into_bytes(),
                }
            }
            Err(e) => return a.message_page("导入失败", &format!("上传内容解析失败：{e}")),
        }
    } else {
        a.f(&a.form(), "data").into_bytes()
    };
    if data.iter().all(|b| b.is_ascii_whitespace()) {
        return a.message_page(
            "导入失败",
            "请选择要导入的文件，或粘贴要导入的内容（Pagella JSON 导出 / WordPress WXR / Typecho .dat 备份 / Markdown）。",
        );
    }
    // Markdown 上传时用文件名（去扩展名）作 slug 回退；其它格式不看 stem。
    let stem = upload_name
        .as_deref()
        .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(n))
        .and_then(|n| n.rsplit_once('.').map(|(s, _)| s.to_string()))
        .unwrap_or_default();
    let tz = tz_parse(&a.tz()).unwrap_or(chrono_tz::UTC);
    let bundle = match crate::import::parse_bytes(&data, &stem, tz) {
        Ok(b) => b,
        Err(e) => return a.message_page("导入失败", &format!("{e:#}")),
    };
    match crate::import::run_import(&a.st, &bundle, a.uid(), &a.ip, false).await {
        Ok(_rep) => a.redirect("/admin/tools?m=imported"),
        Err(e) => a.message_page("导入失败", &format!("{e:#}")),
    }
}

pub(crate) async fn tools_rebuild(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    a.st.cache.clear();
    if has_write_path_filter(&a.st) {
        // 启用了写路径过滤器插件：后台按当前插件链重放全部内容（改过插件脚本文件也可借此生效），再重建静态页
        spawn_plugin_change_rebuild(&a.st);
        a.audit("cache.flush", "static", "重放写路径过滤器并重建（后台）").await;
        return a.redirect("/admin/tools?m=rebuilt");
    }
    // 审计 #7：不再在请求内 await 全量 rebuild_all（大站可达数十秒、占住请求连接）；
    // 改走静态队列（独立线程 + 防抖），完成页数见日志/静态页状态提示。
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.audit("cache.flush", "static", "触发全量静态重建（后台队列）").await;
    a.redirect("/admin/tools?m=rebuilt")
}

pub(crate) async fn tools_flush(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    a.st.cache.clear();
    a.audit("cache.flush", "moka", "手动清空页面缓存").await;
    a.redirect("/admin/tools?m=flushed")
}

pub(crate) async fn tools_check_update(a: &mut Actx) -> Response {
    if !a.can("tools") {
        return a.forbidden("当前角色无权使用工具");
    }
    let cfg = &a.st.cfg.update;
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
    a.admin_page("检查更新", "tools", &format!("<div class=\"card\"><h2>检查更新</h2><p>{}</p><p><a class=\"btn\" href=\"/admin/tools\">返回工具</a></p></div>", esc(&msg)))
}
