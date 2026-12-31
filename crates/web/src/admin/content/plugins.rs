use super::*;

// ---------------------------------------------------------------------------
// 插件
// ---------------------------------------------------------------------------

pub(crate) async fn plugins_page(a: &Actx) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let list = a.st.plugins.list();
    let mut items = String::new();
    for p in &list {
        let runtime_tag = if p.runtime == "process" {
            if p.stream { "进程插件·常驻" } else { "进程插件" }
        } else {
            "原生内置"
        };
        let reason_tag = if p.runnable {
            String::new()
        } else {
            format!(
                "<span class=\"tag danger\" title=\"{}\">不可执行：{}</span>",
                esc(&p.reason),
                esc(&p.reason)
            )
        };
        let runtime_badge = format!("<span class=\"tag\">{runtime_tag}</span>");
        let badges = format!(
            "{}{}{}{}",
            if p.enabled && p.runnable { "<span class=\"tag ok\">已启用</span>" } else if p.enabled { "<span class=\"tag warn\">已启用但不可执行</span>" } else { "<span class=\"tag\">未启用</span>" },
            if p.builtin { "<span class=\"tag\">内置</span>" } else { "<span class=\"tag\">用户安装</span>" },
            runtime_badge,
            reason_tag
        );
        let hooks = if p.hooks.is_empty() {
            "<span class=\"mono small muted\">无</span>".to_string()
        } else {
            p.hooks.iter().map(|h| format!("<span class=\"chip\">{}</span>", esc(h))).collect::<Vec<_>>().join("")
        };
        let caps = if p.capabilities.is_empty() {
            "<span class=\"mono small muted\">无</span>".to_string()
        } else {
            p.capabilities.iter().map(|c| format!("<span class=\"chip\">{}</span>", esc(c))).collect::<Vec<_>>().join("")
        };
        let btn = if p.enabled { "停用" } else { "启用" };
        let cls = if p.enabled { " btn--danger" } else { " btn--primary" };
        let toggle = format!(
            "<form method=\"post\" action=\"/admin/plugins/{id}/toggle\">{csrf}<button class=\"btn btn--sm{cls}\" type=\"submit\">{btn}</button></form>",
            id = esc(&p.id),
            csrf = a.form_hidden(),
            btn = btn,
            cls = cls
        );
        let del = if p.builtin {
            String::new()
        } else {
            format!(
                "<form method=\"post\" action=\"/admin/plugins/{id}/delete\">{csrf}<button class=\"btn btn--ghost btn--sm\" type=\"submit\" data-confirm=\"确认删除插件 {name}？插件目录会被移除，设置保留在 options 中。\">删除</button></form>",
                id = esc(&p.id),
                name = esc(&p.name),
                csrf = a.form_hidden()
            )
        };
        items.push_str(&format!(
            concat!(
                "<article class=\"plugin-item{on}\">",
                "<div class=\"pi-head\"><h2>{name} <span class=\"mono\">{id} v{ver}</span></h2><div>{badges}</div></div>",
                "<p class=\"pi-desc\">{desc}<span class=\"pi-author\">作者：{author}</span></p>",
                "<dl class=\"chips\"><dt>钩子</dt><dd>{hooks}</dd><dt>权限</dt><dd>{caps}</dd></dl>",
                "<div class=\"pi-ops\">{toggle}<a class=\"btn btn--sm\" href=\"/admin/plugins/{id}\">设置 / 日志 / 扩展页</a>{del}</div>",
                "</article>",
            ),
            on = if p.enabled && p.runnable { " is-on" } else { "" },
            name = esc(&p.name),
            id = esc(&p.id),
            ver = esc(&p.version),
            badges = badges,
            desc = if p.description.is_empty() { "（无描述）".to_string() } else { esc(&p.description) },
            author = if p.author.is_empty() { "未署名".to_string() } else { esc(&p.author) },
            hooks = hooks,
            caps = caps,
            toggle = toggle,
            del = del,
        ));
    }
    if items.is_empty() {
        items.push_str("<div class=\"empty\"><p class=\"empty-title\">未发现插件</p><p class=\"empty-hint\">内置插件与用户插件均位于 resources/plugins/。</p></div>");
    }
    let body = format!(
        concat!(
            "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传插件（zip）</p>",
            "<p class=\"d\">zip 需在根目录或唯一子目录内包含 plugin.toml；禁止与内置插件同 id；不覆盖已安装插件。上传后位于 resources/plugins/&lt;id&gt;，不自动启用。第三方插件使用外部进程运行时：entry 为 .py / .js / .php / .sh / 可执行文件（服务器需装对应运行时），按 JSON 协议（见 docs/plugin-dev.md）与宿主通信，默认 2000ms 超时。清单写 stream = true 时使用常驻工作进程（逐行 JSON 复用进程，可回调宿主 kv/http/mail，空闲 120 秒回收，最多 4 个并发进程）；缺省则每次钩子调用启动一次子进程。entry 为 .wasm 或 runtime=\"wasm\" 的插件会被列出但不可执行。注意：进程插件以服务器用户权限运行，无沙箱，仅安装可信来源的插件。</p></div>",
            "<form method=\"post\" action=\"/admin/plugins/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\".zip,application/zip\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传插件</button></form></div>",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>已安装插件</h2><p class=\"sec-desc\">左侧色条标记已启用的可执行插件；启停或改设置后会自动重放内容并重建静态页。</p></div></div>",
            "<div class=\"index-list\">{items}</div>",
        ),
        csrf = a.form_hidden(),
        total = list.len(),
        items = items,
    );
    a.admin_page("插件", "plugins", &body)
}

pub(crate) async fn plugin_upload(a: &mut Actx) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let parts = match parse_multipart(&a.headers, &a.body) {
        Ok(p) => p,
        Err(e) => return a.message_page("上传失败", &e),
    };
    let Some(file) = parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) else {
        return a.message_page("上传失败", "缺少 file 字段。");
    };
    match a.st.plugins.import_zip(&file.data) {
        Ok(id) => {
            a.audit("plugin.upload", &id, "zip 导入").await;
            let _ = a.st.reload_plugins().await;
            let _ = a.st.bump_epoch().await;
            a.redirect("/admin/plugins?m=plugin_uploaded")
        }
        Err(e) => a.message_page("上传失败", &format!("{e:#}")),
    }
}

pub(crate) async fn plugin_delete(a: &mut Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    if p.builtin {
        return a.message_page("删除失败", "内置插件不可删除。");
    }
    let write_before = has_write_path_filter(&a.st);
    match a.st.plugins.uninstall_plugin(id, &a.st.db).await {
        Ok(()) => {
            let _ = a.st.reload_plugins().await;
            let _ = a.st.bump_epoch().await;
            a.audit("plugin.uninstall", id, "卸载用户插件（生命周期钩子 / 任务取消 / 设置清理）").await;
            if write_before || has_write_path_filter(&a.st) {
                spawn_plugin_change_rebuild(&a.st);
            } else {
                let _ = crate::static_pages::rotate_to_old(&a.st);
                a.st.spawn_static_rebuild();
            }
            a.redirect("/admin/plugins?m=deleted")
        }
        Err(e) => a.message_page("删除失败", &format!("{e:#}")),
    }
}

/// 插件扩展页路由：`/admin/ext/{plugin_id}/{path}`（`admin.page` 钩子）。
/// 输入 `{method, path, query, body, user_id}`；插件返回 `{status, content-type, body}` 或直接返回 HTML。
pub(crate) async fn plugin_admin_ext(a: &mut Actx, id: &str, rest: &[&str]) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权访问插件扩展页");
    }
    let path = format!("/{}", rest.join("/"));
    let query: serde_json::Map<String, serde_json::Value> = a
        .query
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    let input = json!({
        "method": a.method.as_str(),
        "path": path,
        "query": query,
        "body": String::from_utf8_lossy(&a.body).to_string(),
        "user_id": a.uid(),
        "csrf": a.csrf,
    })
    .to_string();
    let Some(out) = a.st.plugins.admin_page(id, &a.st.db, &input).await else {
        return a.message_page(
            "插件扩展页",
            "插件不存在、未启用、未声明 admin_page 权限，或没有返回内容。",
        );
    };
    if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(&out) {
        if let Some(loc) = m.get("redirect").and_then(|v| v.as_str()) {
            if loc.starts_with("/admin/") && !loc.contains("//") && !loc.contains('\\') {
                return a.redirect(loc);
            }
        }
    }
    let (status, ct, body) = match serde_json::from_str::<serde_json::Value>(&out) {
        Ok(serde_json::Value::Object(m)) => {
            let status = m.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
            let ct = m
                .get("content-type")
                .and_then(|v| v.as_str())
                .unwrap_or("text/html; charset=utf-8")
                .to_string();
            let body = m
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            (StatusCode::from_u16(status).unwrap_or(StatusCode::OK), ct, body)
        }
        _ => (
            StatusCode::OK,
            "text/html; charset=utf-8".to_string(),
            out,
        ),
    };
    let resp = axum::response::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, "no-store")
        .header("content-security-policy", crate::http_util::csp_with_nonce(&a.nonce))
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

pub(crate) async fn plugin_detail_page(a: &Actx, id: &str) -> Response {
    if !a.can("plugins") {
        return a.forbidden("当前角色无权管理插件");
    }
    let Some(p) = a.st.plugins.list().into_iter().find(|x| x.id == id) else {
        return not_found(a);
    };
    let saved = repo::opt_all(&a.st.db).await.unwrap_or_default();
    let mut fields = String::new();
    for s in &p.settings {
        let k = esc(&s.key);
        let cur = saved
            .get(&format!("plugin.{id}.setting.{}", s.key))
            .cloned()
            .unwrap_or_else(|| s.default_string());
        let control = match s.kind.as_str() {
            "textarea" => format!("<textarea name=\"s_{k}\" rows=\"3\">{}</textarea>", esc(&cur)),
            "bool" => format!("<select name=\"s_{k}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>", sel(cur == "1"), sel(cur != "1")),
            "select" => {
                let opts = s.options.iter().map(|o| format!("<option value=\"{}\"{}>{}</option>", esc(&o.value), sel(o.value == cur), esc(&o.label))).collect::<String>();
                format!("<select name=\"s_{k}\">{opts}</select>")
            }
            "number" => format!("<input type=\"number\" name=\"s_{k}\" value=\"{}\">", esc(&cur)),
            _ => format!("<input name=\"s_{k}\" value=\"{}\">", esc(&cur)),
        };
        fields.push_str(&format!(
            "<label class=\"field\"><span class=\"fl\">{label}</span>{control}</label>",
            label = esc(&s.label),
            control = control
        ));
    }
    let settings_form = if p.settings.is_empty() {
        "<div class=\"empty\"><p class=\"empty-title\">该插件没有可配置项</p><p class=\"empty-hint\">插件清单中没有声明 settings。</p></div>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"/admin/plugins/{id}/settings/save\" class=\"form\">{csrf}<div class=\"field-grid\">{fields}</div><div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存插件设置</button></div></form>",
            id = esc(&p.id),
            csrf = a.form_hidden(),
            fields = fields
        )
    };
    // admin.page 扩展片段
    let admin_html = if p.hooks.iter().any(|h| h == "admin.page") {
        if p.enabled && p.runnable {
            // 与 /admin/ext/<id>/ 同构的入参（含当前会话 CSRF 令牌，便于扩展页自带表单）
            let card_input = json!({
                "method": "GET",
                "path": "",
                "query": {},
                "body": "",
                "user_id": a.uid(),
                "csrf": a.csrf,
            })
            .to_string();
            a.st
                .plugins
                .admin_page(&p.id, &a.st.db, &card_input)
                .await
                .unwrap_or_else(|| "<p class=\"hint\">插件未返回内容。</p>".to_string())
        } else {
            "<p class=\"hint\">插件未启用或不可执行。</p>".to_string()
        }
    } else {
        String::new()
    };
    // 日志尾部
    let log_path = a.st.plugins.log_path(&p.id);
    let log = std::fs::read_to_string(&log_path)
        .map(|s| {
            let lines: Vec<&str> = s.lines().collect();
            let start = lines.len().saturating_sub(50);
            lines[start..].join("\n")
        })
        .unwrap_or_default();
    let log_show = if log.trim().is_empty() {
        "<p class=\"hint\">暂无日志输出。</p>".to_string()
    } else {
        format!("<pre class=\"log-codes\">{}</pre>", esc(&log))
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\">",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">{name} <span class=\"mono muted small\">{id}</span></h2>",
            "<p class=\"sec-desc\">{desc}</p></div></div>",
            "<dl class=\"kv\"><dt>目录</dt><dd>{dir}</dd><dt>入口</dt><dd>{entry}</dd><dt>可执行</dt><dd>{run}</dd></dl>{admin_html}</section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">插件设置</h2></div></div>{settings_form}</section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">插件日志（最近 50 行）</h2>",
            "<p class=\"sec-desc\">日志文件：<code>{logp}</code>（环形 {ring} 行）</p></div></div>{log_show}</section>",
            "</div>",
        ),
        name = esc(&p.name),
        id = esc(&p.id),
        desc = if p.description.is_empty() { "（无描述）".to_string() } else { esc(&p.description) },
        dir = esc(&p.dir),
        entry = esc(if p.entry.is_empty() { "（无）" } else { &p.entry }),
        run = if p.runnable {
            if p.runtime == "process" {
                if p.stream {
                    "是（外部进程·常驻：stream = true，逐行 JSON 复用工作进程，可回调宿主）".to_string()
                } else {
                    "是（外部进程：每次钩子调用启动一次子进程；清单写 stream = true 可改用常驻进程）".to_string()
                }
            } else {
                "是（内置原生处理器，进程内调用，零子进程开销）".to_string()
            }
        } else {
            format!("否（{}：{}）", if p.runtime == "native" { "原生" } else { "进程" }, p.reason)
        },
        admin_html = admin_html,
        settings_form = settings_form,
        logp = esc(&log_path.display().to_string()),
        ring = pagella_plugin::LOG_RING,
        log_show = log_show,
    );
    a.admin_page(&format!("插件：{}", p.name), "plugins", &body)
}
