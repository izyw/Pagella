//! 0.8.1 后台扩展页：菜单、小工具、内容类型与分类法信息、扩展市场（简易目录）。

use super::*;
use std::path::PathBuf;

/// 菜单名列表（对应 options.menu.<name>，每行 `标签 | 链接`）。
const MENU_NAMES: &[(&str, &str)] = &[
    ("main", "主导航"),
    ("footer", "页脚链接"),
    ("sidebar", "侧栏链接"),
];

/// 小工具区域（options.widgets.<area> 为内置小工具 id 逗号列表；options.widget_html.<area> 为自定义 HTML）。
const WIDGET_AREAS: &[(&str, &str)] = &[
    ("sidebar", "文章侧栏"),
    ("footer", "页脚"),
    ("home_top", "首页顶部"),
    ("home_bottom", "首页底部"),
];

fn parse_menu(text: &str) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (label, url) = match line.split_once('|') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => return Err(format!("菜单行格式应为「标签 | 链接」：{line}")),
        };
        if label.is_empty() || label.chars().count() > 60 {
            return Err(format!("菜单标签不能为空且最多 60 字：{line}"));
        }
        let ok_url = url.starts_with('/')
            || url.starts_with("https://")
            || url.starts_with("http://")
            || url.starts_with("mailto:")
            || url.starts_with('#');
        if url.is_empty() || url.len() > 500 || !ok_url {
            return Err(format!("菜单链接需以 / 或 http(s):// 开头且不超过 500 字符：{line}"));
        }
        out.push(format!("{label} | {url}"));
        if out.len() >= 100 {
            break;
        }
    }
    Ok(out.join("\n"))
}

pub(super) async fn menu_page(a: &Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理菜单");
    }
    let saved = repo::opt_all(&a.st.db).await.unwrap_or_default();
    let mut forms = String::new();
    for (name, label) in MENU_NAMES {
        let cur = saved.get(&format!("menu.{name}")).cloned().unwrap_or_default();
        forms.push_str(&format!(
            "<div class=\"card\"><h2>{label} <span class=\"mono muted\">menu.{name}</span></h2><form method=\"post\" action=\"/admin/menu/save\" class=\"form\">{csrf}<input type=\"hidden\" name=\"name\" value=\"{name}\"><label>每行一项：<code>标签 | 链接</code><textarea name=\"content\" rows=\"6\" placeholder=\"首页 | /\n归档 | /archives/\">{content}</textarea></label><button class=\"btn primary\" type=\"submit\">保存菜单</button></form><p class=\"muted small\">主题模板中用 <code>menu('{name}')</code> 读取（返回 <code>{{label, url}}</code> 列表）；留空时默认主题回退到主题设置里的导航链接。</p></div>",
            label = esc(label),
            name = esc(name),
            csrf = a.form_hidden(),
            content = esc(&cur),
        ));
    }
    a.admin_page("菜单", "menu", &forms)
}

pub(super) async fn menu_save(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理菜单");
    }
    let form = a.form();
    let name = a.f(&form, "name");
    if !MENU_NAMES.iter().any(|(n, _)| *n == name) {
        return a.message_page("保存失败", "未知的菜单名。");
    }
    let content = match parse_menu(&a.f(&form, "content")) {
        Ok(c) => c,
        Err(e) => return a.message_page("保存失败", &e),
    };
    if let Err(e) = repo::opt_set(&a.st.db, &format!("menu.{name}"), &content).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    a.audit("menu.save", &format!("menu.{name}"), &format!("{} 项", content.lines().count())).await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/menu?m=saved")
}

pub(super) async fn widgets_page(a: &Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理小工具");
    }
    let saved = repo::opt_all(&a.st.db).await.unwrap_or_default();
    let mut forms = String::new();
    for (area, label) in WIDGET_AREAS {
        let cur = saved.get(&format!("widgets.{area}")).cloned().unwrap_or_default();
        let cur_set: Vec<&str> = cur.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        let mut boxes = String::new();
        for (wid, wlabel) in crate::site_ext::WIDGET_IDS {
            boxes.push_str(&format!(
                "<label class=\"row\"><input type=\"checkbox\" name=\"w_{wid}\" value=\"1\"{}> {wlabel}</label>",
                if cur_set.contains(wid) { " checked" } else { "" },
                wid = esc(wid),
                wlabel = esc(wlabel),
            ));
        }
        let html_cur = saved.get(&format!("widget_html.{area}")).cloned().unwrap_or_default();
        forms.push_str(&format!(
            "<div class=\"card\"><h2>{label} <span class=\"mono muted\">{area}</span></h2><p class=\"muted small\">主题模板中用 <code>widget_area('{area}')</code> 输出（按下方勾选顺序渲染内置小工具，再追加自定义 HTML 与插件/主题注册到 <code>theme_region</code> 的内容）。</p><form method=\"post\" action=\"/admin/widgets/save\" class=\"form\">{csrf}<input type=\"hidden\" name=\"area\" value=\"{area}\"><div class=\"grid2\">{boxes}</div><label>自定义 HTML（可选，仅管理员可编辑，原样输出）<textarea name=\"html\" rows=\"4\">{html_cur}</textarea></label><button class=\"btn primary\" type=\"submit\">保存小工具区</button></form></div>",
            label = esc(label),
            area = esc(area),
            csrf = a.form_hidden(),
            boxes = boxes,
            html_cur = esc(&html_cur),
        ));
    }
    a.admin_page("小工具", "widgets", &forms)
}

pub(super) async fn widgets_save(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理小工具");
    }
    let form = a.form();
    let area = a.f(&form, "area");
    if !WIDGET_AREAS.iter().any(|(x, _)| *x == area) {
        return a.message_page("保存失败", "未知的小工具区域。");
    }
    let ids: Vec<String> = crate::site_ext::WIDGET_IDS
        .iter()
        .filter(|(wid, _)| form.contains_key(&format!("w_{wid}")))
        .map(|(wid, _)| wid.to_string())
        .collect();
    let html_in = a.f(&form, "html");
    if html_in.len() > 65536 {
        return a.message_page("保存失败", "自定义 HTML 过长（最多 64KB）。");
    }
    let pairs = vec![
        (format!("widgets.{area}"), ids.join(",")),
        (format!("widget_html.{area}"), html_in),
    ];
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    a.audit("widgets.save", &format!("widgets.{area}"), &format!("内置：{}", ids.join(","))).await;
    let _ = crate::static_pages::rotate_to_old(&a.st);
    a.st.spawn_static_rebuild();
    a.redirect("/admin/widgets?m=saved")
}

pub(super) async fn types_page(a: &Actx) -> Response {
    if !a.can("types") {
        return a.forbidden("当前角色无权查看内容类型注册表");
    }
    let regs = crate::site_ext::regs();
    let mut types_html = String::new();
    let mut base_types: Vec<(String, String, String, String)> = vec![
        ("post".into(), "文章".into(), "/post/（按永久链接规则）".into(), "内置".into()),
        ("page".into(), "页面".into(), "按永久链接规则".into(), "内置".into()),
    ];
    for t in &regs.content_types {
        base_types.push((t.name.clone(), t.label_or_name(), format!("/{}/", t.base), t.description.clone()));
    }
    for (name, label, base, desc) in &base_types {
        types_html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{label}</td><td>{base}</td><td class=\"small muted\">{desc}</td></tr>",
            name = esc(name), label = esc(label), base = esc(base), desc = esc(desc)
        ));
    }
    let mut fields_html = String::new();
    for t in &regs.content_types {
        for f in &t.fields {
            let opts = if f.options.is_empty() { String::new() } else { format!("选项：{}", f.options.join(" / ")) };
            fields_html.push_str(&format!(
                "<tr><td><code>{kind}</code></td><td><code>{key}</code></td><td>{label}</td><td>{ty}{req}</td><td class=\"small muted\">{desc}</td></tr>",
                kind = esc(&t.name), key = esc(&f.key), label = esc(&f.label),
                ty = esc(&f.field_type), req = if f.required { "（必填）" } else { "" },
                desc = esc(&format!("{} {}", f.description, opts).trim().to_string()),
            ));
        }
    }
    if fields_html.is_empty() {
        fields_html.push_str("<tr><td colspan=\"5\" class=\"muted\">当前没有插件声明自定义内容类型字段。</td></tr>");
    }
    let mut tax_html = String::new();
    for (name, label, base, hier) in [("category", "分类", "/category/", "层级"), ("tag", "标签", "/tag/", "平铺")] {
        tax_html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{label}</td><td>{base}</td><td>{hier}</td><td class=\"small muted\">内置</td></tr>",
            name = esc(name), label = esc(label), base = esc(base), hier = esc(hier)
        ));
    }
    for t in &regs.taxonomies {
        tax_html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{label}</td><td>/{base}/</td><td>{hier}</td><td class=\"small muted\">适用类型：{types}</td></tr>",
            name = esc(&t.name), label = esc(&t.label_or_name()), base = esc(&t.base),
            hier = if t.hierarchical { "层级" } else { "平铺" },
            types = esc(&if t.content_types.is_empty() { "全部非页面类型".to_string() } else { t.content_types.join(", ") }),
        ));
    }
    let mut cron_html = String::new();
    for c in &regs.crons {
        cron_html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{} 秒</td></tr>",
            c.interval_sec, name = esc(&c.name)
        ));
    }
    if cron_html.is_empty() {
        cron_html.push_str("<tr><td colspan=\"2\" class=\"muted\">当前没有插件注册周期任务（插件也可通过任务 API 动态安排一次性/周期任务）。</td></tr>");
    }
    let body = format!(
        "<div class=\"card\"><h2>内容类型</h2><p class=\"muted small\">自定义类型、分类法与字段由已启用插件在 <code>filter.register</code> 钩子中声明（见 docs/plugin-dev.md）。类型的后台列表与编辑地址为 <code>/admin/contents/&lt;类型名&gt;</code>。</p><table class=\"table\"><thead><tr><th>名称</th><th>标签</th><th>URL</th><th>说明</th></tr></thead><tbody>{types_html}</tbody></table></div><div class=\"card\"><h2>类型字段</h2><table class=\"table\"><thead><tr><th>类型</th><th>字段</th><th>标签</th><th>类型</th><th>说明</th></tr></thead><tbody>{fields_html}</tbody></table></div><div class=\"card\"><h2>分类法</h2><table class=\"table\"><thead><tr><th>名称</th><th>标签</th><th>URL</th><th>结构</th><th>说明</th></tr></thead><tbody>{tax_html}</tbody></table></div><div class=\"card\"><h2>注册的周期任务</h2><table class=\"table\"><thead><tr><th>名称</th><th>间隔</th></tr></thead><tbody>{cron_html}</tbody></table></div>",
        types_html = types_html,
        fields_html = fields_html,
        tax_html = tax_html,
        cron_html = cron_html,
    );
    a.admin_page("内容类型", "types", &body)
}

// ---------------------------------------------------------------------------
// 扩展市场（简易目录 + 签名校验 + 更新检查）
// ---------------------------------------------------------------------------

fn version_gt(a: &str, b: &str) -> bool {
    let pa: Vec<u64> = a.split('.').map(|s| s.trim().parse::<u64>().unwrap_or(0)).collect();
    let pb: Vec<u64> = b.split('.').map(|s| s.trim().parse::<u64>().unwrap_or(0)).collect();
    for i in 0..pa.len().max(pb.len()) {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

async fn fetch_index(st: &Arc<AppState>) -> Result<serde_json::Value, String> {
    let url = st.cfg.market.index_url.trim();
    if url.is_empty() {
        return Err("未配置 market.index_url".to_string());
    }
    let (code, body) = pagella_core::net::request("GET", url, &[], None, 8).await?;
    if code != 200 {
        return Err(format!("索引地址返回 HTTP {code}"));
    }
    serde_json::from_slice::<serde_json::Value>(&body).map_err(|e| format!("索引不是合法 JSON：{e}"))
}

fn market_item_form(kind: &str, it: &serde_json::Value, csrf: &str) -> String {
    let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let name = it.get("name").and_then(|v| v.as_str()).unwrap_or(id);
    let ver = it.get("version").and_then(|v| v.as_str()).unwrap_or("");
    let desc = it.get("description").and_then(|v| v.as_str()).unwrap_or("");
    let url = it.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let sha = it.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
    let sig = it.get("signature_url").and_then(|v| v.as_str()).unwrap_or("");
    let installable = !id.is_empty() && (url.starts_with("https://") || url.starts_with("http://"));
    let btn = if installable {
        format!(
            "<form method=\"post\" action=\"/admin/market/install\" class=\"inline\">{csrf}<input type=\"hidden\" name=\"kind\" value=\"{kind}\"><input type=\"hidden\" name=\"url\" value=\"{url}\"><input type=\"hidden\" name=\"sha256\" value=\"{sha}\"><input type=\"hidden\" name=\"signature_url\" value=\"{sig}\"><button class=\"btn btn--sm primary\" type=\"submit\" data-confirm=\"确认安装 {name} {ver}？\">安装</button></form>",
            csrf = csrf,
            kind = esc(kind), url = esc(url), sha = esc(sha), sig = esc(sig), name = esc(name), ver = esc(ver))
    } else {
        "<span class=\"muted small\">目录未提供下载地址</span>".to_string()
    };
    format!(
        "<tr><td><b>{name}</b><br><span class=\"mono muted small\">{id}</span></td><td class=\"mono\">{ver}</td><td class=\"small\">{desc}</td><td>{btn}</td></tr>",
        name = esc(name), id = esc(id), ver = esc(ver), desc = esc(desc), btn = btn
    )
}

pub(super) async fn market_page(a: &Actx) -> Response {
    if !a.can("market") {
        return a.forbidden("当前角色无权管理扩展市场");
    }
    let csrf = a.form_hidden();
    let mut notice = String::new();
    let index = match fetch_index(&a.st).await {
        Ok(v) => Some(v),
        Err(e) => {
            notice = format!("<p class=\"muted\">目录索引暂不可用：{}</p>", esc(&e));
            None
        }
    };
    let mut themes_rows = String::new();
    let mut plugins_rows = String::new();
    if let Some(idx) = &index {
        if let Some(arr) = idx.get("themes").and_then(|v| v.as_array()) {
            for it in arr {
                themes_rows.push_str(&market_item_form("theme", it, &csrf));
            }
        }
        if let Some(arr) = idx.get("plugins").and_then(|v| v.as_array()) {
            for it in arr {
                plugins_rows.push_str(&market_item_form("plugin", it, &csrf));
            }
        }
    }
    if themes_rows.is_empty() {
        themes_rows.push_str("<tr><td colspan=\"4\" class=\"muted\">目录暂无主题条目。</td></tr>");
    }
    if plugins_rows.is_empty() {
        plugins_rows.push_str("<tr><td colspan=\"4\" class=\"muted\">目录暂无插件条目。</td></tr>");
    }
    let pk = if a.st.cfg.market.public_key.trim().is_empty() {
        "<span class=\"tag warn\">未配置签名公钥</span>".to_string()
    } else {
        format!("<span class=\"tag ok\">签名公钥：{}</span>", esc(a.st.cfg.market.public_key.trim()))
    };
    let body = format!(
        "<div class=\"card\"><h2>扩展市场</h2><p class=\"muted small\">目录索引：<code>{idx_url}</code> · 当前程序版本 <code>{ver}</code> · {pk}</p>{notice}<div class=\"actions\"><form method=\"post\" action=\"/admin/market/check\" class=\"inline\">{csrf}<button class=\"btn btn--sm\" type=\"submit\">检查程序更新</button></form></div><p class=\"muted small\">已配置 <code>market.public_key</code> 时，安装必须提供 <code>.sig</code> 且通过 openssl RSA-SHA256 校验；未配置公钥时必须提供 sha256 摘要。插件安装后默认未启用，主题需在主题页激活。</p></div><div class=\"card\"><h2>通过地址安装</h2><form method=\"post\" action=\"/admin/market/install\" class=\"form grid2\">{csrf}<label>类型<select name=\"kind\"><option value=\"plugin\">插件 zip</option><option value=\"theme\">主题 zip</option></select></label><label>包地址（http/https）<input name=\"url\" required placeholder=\"https://…/pkg.zip\"></label><label>sha256（可选/未配公钥时必填）<input name=\"sha256\" placeholder=\"64 位十六进制\"></label><label>签名地址 signature_url（可选，配公钥时必填）<input name=\"signature_url\" placeholder=\"https://…/pkg.zip.sig\"></label><div class=\"span2\"><button class=\"btn primary\" type=\"submit\">下载并安装</button></div></form></div><div class=\"card\"><h2>目录主题</h2><table class=\"table\"><thead><tr><th>名称</th><th>版本</th><th>说明</th><th>操作</th></tr></thead><tbody>{themes_rows}</tbody></table></div><div class=\"card\"><h2>目录插件</h2><table class=\"table\"><thead><tr><th>名称</th><th>版本</th><th>说明</th><th>操作</th></tr></thead><tbody>{plugins_rows}</tbody></table></div>",
        idx_url = esc(a.st.cfg.market.index_url.trim()),
        ver = esc(pagella_core::version::APP_VERSION),
        pk = pk,
        notice = notice,
        csrf = csrf,
        themes_rows = themes_rows,
        plugins_rows = plugins_rows,
    );
    a.admin_page("扩展市场", "market", &body)
}

pub(super) async fn market_install(a: &mut Actx) -> Response {
    if !a.can("market") {
        return a.forbidden("当前角色无权安装扩展");
    }
    let form = a.form();
    let kind = a.f(&form, "kind");
    if kind != "plugin" && kind != "theme" {
        return a.message_page("安装失败", "kind 只能是 plugin 或 theme。");
    }
    let url = a.f(&form, "url").trim().to_string();
    let sha_expected = a.f(&form, "sha256").trim().to_ascii_lowercase();
    let sig_url = a.f(&form, "signature_url").trim().to_string();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return a.message_page("安装失败", "仅支持 http(s):// 包地址。");
    }
    let tmp_dir = a.st.data_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let stamp = format!("{}-{}", now(), a.st.req_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let pkg = tmp_dir.join(format!("market-{stamp}.zip"));
    let pubkey = a.st.cfg.market.public_key.trim().to_string();
    let st = a.st.clone();
    let res: Result<String, String> = async {
        pagella_core::net::download(&url, &pkg, 64 * 1024 * 1024, 120).await?;
        let bytes = std::fs::read(&pkg).map_err(|e| format!("读取下载包失败：{e}"))?;
        if !sha_expected.is_empty() {
            let got = pagella_core::util::sha256_hex(&bytes);
            if got != sha_expected {
                return Err(format!("sha256 校验失败（实际 {got}）"));
            }
        }
        if !sig_url.is_empty() {
            if pubkey.is_empty() {
                return Err("包带签名但站点未配置 market.public_key，无法校验".to_string());
            }
            if !(sig_url.starts_with("https://") || sig_url.starts_with("http://")) {
                return Err("signature_url 仅支持 http(s)://".to_string());
            }
            let sigp = tmp_dir.join(format!("market-{stamp}.sig"));
            let r = async {
                pagella_core::net::download(&sig_url, &sigp, 1024 * 1024, 30).await?;
                pagella_core::net::verify_signature_openssl(&PathBuf::from(&pubkey), &sigp, &pkg).await
            }
            .await;
            let _ = std::fs::remove_file(&sigp);
            r?;
        } else if !pubkey.is_empty() {
            return Err("站点已配置 market.public_key，必须提供 signature_url 并通过签名校验".to_string());
        } else if sha_expected.is_empty() {
            return Err("未提供 sha256 且未配置签名公钥，拒绝安装".to_string());
        }
        if kind == "plugin" {
            st.plugins.import_zip(&bytes).map_err(|e| format!("导入插件失败：{e:#}"))
        } else {
            st.themes.import_zip(&bytes).map_err(|e| format!("导入主题失败：{e:#}"))
        }
    }
    .await;
    let _ = std::fs::remove_file(&pkg);
    match res {
        Ok(id) => {
            a.audit("market.install", &id, &format!("kind={kind} url={url}")).await;
            if kind == "plugin" {
                let _ = a.st.reload_plugins().await;
            }
            let _ = a.st.bump_epoch().await;
            let _ = crate::static_pages::rotate_to_old(&a.st);
            a.st.spawn_static_rebuild();
            let enc_id = percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC).to_string();
            a.redirect(&format!("/admin/market?m=installed&id={enc_id}"))
        }
        Err(e) => {
            a.audit("market.install.fail", &url, &e).await;
            a.message_page("安装失败", &e)
        }
    }
}

pub(super) async fn market_check(a: &mut Actx) -> Response {
    if !a.can("market") {
        return a.forbidden("当前角色无权检查更新");
    }
    let idx = match fetch_index(&a.st).await {
        Ok(v) => v,
        Err(e) => return a.message_page("检查更新失败", &e),
    };
    let latest = idx
        .get("pagella")
        .and_then(|p| p.get("latest"))
        .and_then(|v| v.as_str())
        .or_else(|| idx.get("latest_version").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    let cur = pagella_core::version::APP_VERSION;
    if latest.is_empty() {
        return a.message_page("检查更新", &format!("目录未提供程序版本信息（当前 {cur}）。"));
    }
    if version_gt(&latest, cur) {
        a.message_page(
            "发现新版本",
            &format!("当前版本 {cur}，目录最新版本 {latest}。请到发布页下载升级包。"),
        )
    } else {
        a.message_page("检查更新", &format!("当前已是最新版本（{cur}）。"))
    }
}
