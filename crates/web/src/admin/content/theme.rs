use super::*;

// ---------------------------------------------------------------------------
// 主题
// ---------------------------------------------------------------------------

pub(crate) async fn themes_page(a: &Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let site = a.st.site_opts();
    let active = site.theme();
    let list = a.st.themes.discover(&active);
    let total = list.len();
    let mut items = String::new();
    for t in &list {
        let badges = format!(
            "{}{}{}",
            if t.active { "<span class=\"tag ok\">当前启用</span>" } else { "" },
            if t.builtin { "<span class=\"tag\">内置</span>" } else { "<span class=\"tag\">用户上传</span>" },
            t.parent.as_ref().map(|p| format!("<span class=\"tag\">父主题 {}</span>", esc(p))).unwrap_or_default()
        );
        let mut ops = String::new();
        if !t.active {
            ops.push_str(&format!(
                "<form method=\"post\" action=\"/admin/themes/{slug}/activate\">{csrf}<button class=\"btn btn--primary btn--sm\" type=\"submit\">激活</button></form>",
                slug = esc(&t.slug),
                csrf = a.form_hidden()
            ));
        }
        ops.push_str(&format!(
            "<a class=\"btn btn--sm\" href=\"/admin/themes/{slug}/files\">编辑文件</a><a class=\"btn btn--sm\" href=\"/admin/themes/{slug}/settings\">主题设置</a>",
            slug = esc(&t.slug)
        ));
        if !t.builtin && !t.active && t.slug != "default" {
            ops.push_str(&format!(
                "<form method=\"post\" action=\"/admin/themes/{slug}/delete\">{csrf}<button class=\"btn btn--danger btn--sm\" type=\"submit\" data-confirm=\"确认删除主题 {name}？\">删除</button></form>",
                slug = esc(&t.slug),
                csrf = a.form_hidden(),
                name = esc(&t.name)
            ));
        }
        items.push_str(&format!(
            concat!(
                "<article class=\"theme-item{act}\">",
                "<div class=\"theme-mark\" aria-hidden=\"true\">{mark}</div>",
                "<div class=\"theme-main\"><h2 class=\"theme-name\">{name} <span class=\"slug\">{slug}</span></h2>",
                "<div class=\"theme-tags\">{badges}</div>",
                "<p class=\"theme-desc\">{desc}</p>",
                "<p class=\"theme-meta\">v{ver} · api {api} · {author}</p></div>",
                "<div class=\"theme-ops\">{ops}</div>",
                "</article>",
            ),
            act = if t.active { " is-active" } else { "" },
            mark = esc(&t.name.chars().next().map(|c| c.to_string()).unwrap_or_else(|| "T".to_string())),
            name = esc(&t.name),
            slug = esc(&t.slug),
            badges = badges,
            desc = if t.description.is_empty() { "（无描述）".to_string() } else { esc(&t.description) },
            ver = esc(&t.version),
            api = t.api,
            author = if t.author.is_empty() { "未署名".to_string() } else { esc(&t.author) },
            ops = ops
        ));
    }
    if items.is_empty() {
        items.push_str("<div class=\"empty\"><p class=\"empty-title\">还没有安装任何主题</p><p class=\"empty-hint\">在下方上传主题 zip，或确认 resources/themes/ 目录存在。</p></div>");
    }
    let body = format!(
        concat!(
            "<div class=\"upload-bar\"><div class=\"upload-copy\"><p class=\"t\">上传主题（zip）</p>",
            "<p class=\"d\">zip 需在根目录或唯一子目录内包含 theme.toml；独立主题需含全部必需模板，子主题在 theme.toml 写 parent = \"父主题 slug\" 可只放差异文件（父主题需已安装，只允许一层继承）；上限 20MB、2000 个文件；拒绝符号链接与路径穿越。上传后位于 resources/themes/&lt;slug&gt;（安装根下），不会自动激活。</p></div>",
            "<form method=\"post\" action=\"/admin/themes/upload\" enctype=\"multipart/form-data\">{csrf}<input type=\"file\" name=\"file\" accept=\".zip,application/zip\" required><button class=\"btn btn--primary btn--sm\" type=\"submit\">上传主题</button></form></div>",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">{total}</span>已安装主题</h2><p class=\"sec-desc\">左侧色条标记当前启用主题；点「编辑文件」可在线改模板与静态资源，点「主题设置」修改主题声明在 theme.toml 里的可配置项。</p></div></div>",
            "<div class=\"index-list\">{items}</div>",
        ),
        csrf = a.form_hidden(),
        total = total,
        items = items,
    );
    a.admin_page("主题", "themes", &body)
}

pub(crate) async fn activate_theme(a: &mut Actx, slug: &str) -> Result<(), String> {
    a.st.themes.validate_for_activation(slug).map_err(|e| format!("{e:#}"))?;
    repo::opt_set(&a.st.db, "theme", slug).await.map_err(|e| e.to_string())?;
    let _ = a.st.bump_epoch().await;
    a.st.reload_theme().map_err(|e| format!("{e:#}"))?;
    Ok(())
}

pub(crate) async fn theme_activate(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    if let Err(e) = activate_theme(a, slug).await {
        return a.message_page("激活失败", &e);
    }
    a.audit("theme.activate", slug, "激活主题并重建静态页").await;
    a.st
        .plugins
        .run_action("action.theme.activated", &a.st.db, &json!({"slug": slug}).to_string())
        .await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/themes?m=activated")
}

pub(crate) async fn theme_delete(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let active = a.st.site_opts().theme();
    match a.st.themes.delete_theme(slug, &active) {
        Ok(()) => {
            a.audit("theme.delete", slug, "删除用户主题").await;
            if a.st.plugins.has_hook("action.theme.deleted") {
                let ev = json!({"slug": slug});
                a.st.plugins.run_action("action.theme.deleted", &a.st.db, &ev.to_string()).await;
            }
            a.redirect("/admin/themes?m=deleted")
        }
        Err(e) => a.message_page("删除失败", &format!("{e:#}")),
    }
}

pub(crate) async fn theme_upload(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let parts = match parse_multipart(&a.headers, &a.body) {
        Ok(p) => p,
        Err(e) => return a.message_page("上传失败", &e),
    };
    let Some(file) = parts.into_iter().find(|p| p.name == "file" && p.filename.is_some()) else {
        return a.message_page("上传失败", "缺少 file 字段。");
    };
    match a.st.themes.import_zip(&file.data) {
        Ok(slug) => {
            a.audit("theme.upload", &slug, "zip 导入").await;
            if a.st.plugins.has_hook("action.theme.installed") {
                let version = a.st.themes.read_manifest(&slug).map(|m| m.version).unwrap_or_default();
                let ev = json!({"slug": slug, "version": version, "source": "upload"});
                a.st.plugins.run_action("action.theme.installed", &a.st.db, &ev.to_string()).await;
            }
            a.redirect("/admin/themes?m=uploaded_theme")
        }
        Err(e) => a.message_page("上传失败", &format!("{e:#}")),
    }
}

pub(crate) async fn theme_files_page(a: &Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    if !a.st.themes.exists(slug) {
        return not_found(a);
    }
    let files = a.st.themes.list_files(slug).unwrap_or_default();
    let editable: Vec<_> = files.iter().filter(|f| f.editable).collect();
    let current = a
        .query
        .get("f")
        .cloned()
        .filter(|f| editable.iter().any(|x| &x.path == f))
        .or_else(|| {
            editable
                .iter()
                .find(|f| f.path == "layout.html")
                .or_else(|| editable.first())
                .map(|f| f.path.clone())
        })
        .unwrap_or_default();
    let content = if current.is_empty() {
        String::new()
    } else {
        a.st.themes.read_file(slug, &current).unwrap_or_default()
    };
    let mut list = String::new();
    for f in &editable {
        let cls = if f.path == current { "file-item active" } else { "file-item" };
        list.push_str(&format!(
            "<a class=\"{cls}\" href=\"/admin/themes/{slug}/files?f={furl}\"><span>{fname}</span><span class=\"muted small\">{kb:.1}KB</span></a>",
            cls = cls,
            slug = esc(slug),
            furl = esc(&percent_encoding::utf8_percent_encode(&f.path, percent_encoding::NON_ALPHANUMERIC).to_string()),
            fname = esc(&f.path),
            kb = f.size as f64 / 1024.0
        ));
    }
    let body = format!(
        concat!(
            "<div class=\"toolbar\"><p class=\"sec-desc\">主题 <code>{slug}</code>：白名单后缀 .html/.j2/.css/.js/.json/.svg，单文件 ≤256KB；保存前自动备份到 var/backups/theme/&lt;slug&gt;/&lt;时间戳&gt;/；内置主题与用户主题同在 resources/themes/，升级时保留你改过的文件。</p></div>",
            "<div class=\"file-editor\"><aside class=\"file-list\"><div class=\"file-list-head\">可编辑文件 · {count}</div>{list}</aside>",
            "<div class=\"file-main\"><form method=\"post\" action=\"/admin/themes/{slug}/files/save\">{csrf}<input type=\"hidden\" name=\"path\" value=\"{cur}\">",
            "<div class=\"file-bar\"><b class=\"mono\">{cur}</b><button class=\"btn btn--primary btn--sm\" type=\"submit\">保存文件</button></div>",
            "<textarea name=\"content\" class=\"code-editor\" rows=\"28\" spellcheck=\"false\">{content}</textarea></form></div></div>",
        ),
        slug = esc(slug),
        count = editable.len(),
        list = list,
        csrf = a.form_hidden(),
        cur = esc(&current),
        content = esc(&content),
    );
    a.admin_page(&format!("主题文件：{slug}"), "themes", &body)
}

pub(crate) async fn theme_files_save(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let form = a.form();
    let path = a.f(&form, "path");
    let content = a.f(&form, "content");
    if let Err(e) = a.st.themes.save_file(slug, &path, &content) {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let active = a.st.site_opts().theme();
    if slug == &*active {
        let _ = a.st.reload_theme();
        let _ = a.st.bump_epoch().await;
        crate::static_pages::notify_dep_changed(&a.st, &format!("template:{path}"));
    }
    a.audit("theme.file.save", &format!("{slug}/{path}"), "在线保存模板/资源").await;
    let enc = percent_encoding::utf8_percent_encode(&path, percent_encoding::NON_ALPHANUMERIC).to_string();
    a.redirect(&format!("/admin/themes/{slug}/files?f={enc}&m=saved"))
}

pub(crate) fn theme_setting_input(key: &str, s: &pagella_theme::SettingDef, value: &str) -> String {
    let name = format!("s_{key}");
    let hint = if s.description.is_empty() {
        String::new()
    } else {
        format!("<span class=\"hint\">{}</span>", esc(&s.description))
    };
    let control = match s.kind.as_str() {
        "textarea" => format!("<textarea name=\"{name}\" rows=\"4\">{}</textarea>", esc(value)),
        "bool" => format!(
            "<select name=\"{name}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>",
            sel(value == "1" || value == "true"),
            sel(!(value == "1" || value == "true"))
        ),
        "select" => {
            let opts = s
                .options
                .iter()
                .map(|o| format!("<option value=\"{}\"{}>{}</option>", esc(&o.value), sel(o.value == value), esc(&o.label)))
                .collect::<String>();
            format!("<select name=\"{name}\">{opts}</select>")
        }
        "number" => format!("<input type=\"number\" name=\"{name}\" value=\"{}\">", esc(value)),
        "color" => format!("<input type=\"color\" name=\"{name}\" value=\"{}\">", esc(if value.is_empty() { "#000000" } else { value })),
        "url" => format!("<input type=\"url\" name=\"{name}\" value=\"{}\">", esc(value)),
        "image" => format!("<input name=\"{name}\" value=\"{}\" placeholder=\"/media/...\">", esc(value)),
        "order" => {
            // 多选 + 拖拽排序：value 存逗号分隔的已选值（按顺序）；已选项按保存顺序排前，其余未选项随后。
            let vals: Vec<String> = value
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            let mut ordered: Vec<&pagella_theme::SettingOption> = Vec::new();
            for v in &vals {
                if let Some(o) = s.options.iter().find(|o| &o.value == v) {
                    if !ordered.iter().any(|x| x.value == o.value) {
                        ordered.push(o);
                    }
                }
            }
            for o in &s.options {
                if !ordered.iter().any(|x| x.value == o.value) {
                    ordered.push(o);
                }
            }
            let mut rows = String::new();
            for o in ordered {
                let checked = vals.iter().any(|v| v == &o.value);
                rows.push_str(&format!(
                    "<div class=\"order-item\" draggable=\"true\" data-val=\"{v}\"><span class=\"order-grip\" aria-hidden=\"true\">⋮⋮</span><label><input type=\"checkbox\" value=\"{v}\"{ck}><span>{l}</span></label></div>",
                    v = esc(&o.value),
                    l = esc(&o.label),
                    ck = if checked { " checked" } else { "" }
                ));
            }
            format!(
                "<div class=\"order-list\" data-order-list><span class=\"hint\">勾选要显示的项；按住左侧「⋮⋮」拖动可调整顺序。</span><input type=\"hidden\" name=\"{name}\" value=\"{val}\" data-order-input>{rows}</div>",
                val = esc(&vals.join(","))
            )
        }
        _ => format!("<input name=\"{name}\" value=\"{}\">", esc(value)),
    };
    if s.kind == "order" {
        return format!("<div class=\"field\"><span class=\"fl\">{label}</span>{control}{hint}</div>", label = esc(&s.label), control = control, hint = hint);
    }
    format!("<label class=\"field\"><span class=\"fl\">{label}</span>{control}{hint}</label>", label = esc(&s.label), control = control, hint = hint)
}

pub(crate) async fn theme_settings_page(a: &Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let manifest = match a.st.themes.read_manifest(slug) {
        Ok(m) => m,
        Err(e) => return a.message_page("无法读取主题", &format!("{e:#}")),
    };
    let site = a.st.site_opts();
    // 设置项沿目录链合并（父主题全部 + 子主题新增 / 同名覆盖）：子主题激活后也能调父主题的设置
    let defaults = a.st.themes.merged_setting_defaults(slug);
    let merged = a.st.themes.merged_settings(slug);
    let mut fields = String::new();
    for s in &merged {
        let opt_key = format!("theme.{slug}.{}", s.key);
        let val = site.map.get(&opt_key).cloned().unwrap_or_else(|| defaults.get(&s.key).cloned().unwrap_or_default());
        fields.push_str(&theme_setting_input(&s.key, s, &val));
    }
    let empty = fields.is_empty();
    if empty {
        fields.push_str("<div class=\"empty\"><p class=\"empty-title\">该主题没有可配置项</p><p class=\"empty-hint\">在 theme.toml 里声明 settings 后，这里会出现对应表单。</p></div>");
    }
    let actions = if empty {
        String::new()
    } else {
        "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存主题设置</button></div>".to_string()
    };
    let body = format!(
        concat!(
            "<div class=\"set-single\"><div class=\"sec-head\"><div><h2 class=\"sec-title\">{name} <span class=\"mono muted small\">{slug}</span></h2>",
            "<p class=\"sec-desc\">主题声明在 theme.toml 中的可配置项；保存后立即生效并重建静态页。</p></div></div>",
            "<form method=\"post\" action=\"/admin/themes/{slug}/settings/save\" class=\"form\">{csrf}<div class=\"field-grid\">{fields}</div>{actions}</form></div>",
        ),
        name = esc(&manifest.name),
        slug = esc(slug),
        csrf = a.form_hidden(),
        fields = fields,
        actions = actions,
    );
    a.admin_page(&format!("主题设置：{slug}"), "themes", &body)
}

pub(crate) async fn theme_settings_save(a: &mut Actx, slug: &str) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理主题");
    }
    let _manifest = match a.st.themes.read_manifest(slug) {
        Ok(m) => m,
        Err(e) => return a.message_page("保存失败", &format!("{e:#}")),
    };
    let form = a.form();
    let merged = a.st.themes.merged_settings(slug);
    let mut pairs: Vec<(String, String)> = Vec::new();
    for s in &merged {
        let key = format!("s_{}", s.key);
        let val = form.get(&key).cloned().unwrap_or_else(|| {
            if s.kind == "bool" { "0".to_string() } else { String::new() }
        });
        pairs.push((format!("theme.{slug}.{}", s.key), val));
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    if slug == &*a.st.site_opts().theme() {
        let _ = a.st.reload_theme();
    }
    a.audit("theme.file.save", slug, "保存主题设置").await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect(&format!("/admin/themes/{slug}/settings?m=saved"))
}
