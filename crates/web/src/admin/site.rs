//! 后台「导航与小工具」页：页头导航（主导航链接）与首页小工具区。
//!
//! 原「菜单」「小工具」两页合并到此页：页头导航就是站点顶部那排链接（`menu.main`）；
//! 小工具是首页内容区里的现成模块（`widgets.<area>` + `widget_html.<area>`）。
//! 默认主题不渲染的旧区域（菜单 footer/sidebar、小工具 footer）不再提供编辑入口，
//! 但 options 数据与模板 API（`menu(name)` / `widget_area(area)`）保持不变。

use super::*;

/// 仍接受的菜单名（`menu.<name>`）：主导航 + 旧表单遗留的 footer/sidebar（只做兼容校验）。
const MENU_NAMES: &[(&str, &str)] = &[
    ("main", "页头导航"),
    ("footer", "页脚链接"),
    ("sidebar", "侧栏链接"),
];

/// 默认主题实际渲染的小工具区：(区域 id, 标题, 出现位置说明)。
const WIDGET_AREAS: &[(&str, &str, &str)] = &[
    ("home_top", "首页顶部", "首页文章列表上方"),
    ("home_bottom", "首页底部", "首页文章列表与分页之后"),
    ("sidebar", "侧栏", "首页与搜索页列表之后（页面最底部）"),
];

pub(crate) fn parse_menu(text: &str) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (label, url) = match line.split_once('|') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => return Err(format!("菜单项格式应为「文字 | 链接」：{line}")),
        };
        if label.is_empty() || label.chars().count() > 60 {
            return Err(format!("链接文字不能为空且最多 60 字：{line}"));
        }
        let ok_url = url.starts_with('/')
            || url.starts_with("https://")
            || url.starts_with("http://")
            || url.starts_with("mailto:")
            || url.starts_with('#');
        if url.is_empty() || url.len() > 500 || !ok_url {
            return Err(format!("链接地址需以 / 或 http(s):// 开头且不超过 500 字符：{line}"));
        }
        out.push(format!("{label} | {url}"));
        if out.len() >= 100 {
            break;
        }
    }
    Ok(out.join("\n"))
}

/// 存储格式 → 行列表（宽松：无 `|` 的行当作只有文字）。
pub(crate) fn read_rows(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.split_once('|') {
            Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
            None => (l.trim().to_string(), String::new()),
        })
        .take(100)
        .collect()
}

pub(super) async fn layout_page(a: &Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理导航与小工具");
    }
    if a.st.site_opts().theme().as_ref() == "paper2" {
        return a.message_page(
            "导航与小工具已精简",
            "当前启用的 Paper 2 主题不使用「菜单」与「小工具」模块：顶部导航、侧边栏区块与顺序、页脚项都在「外观 → 主题 → Paper 2 主题设置」里配置（勾选 + 拖拽排序）；切回「纸墨」默认主题后本模块才会启用。",
        );
    }
    let saved = repo::opt_all(&a.st.db).await.unwrap_or_default();
    let site = a.st.site_opts();
    let csrf = a.form_hidden();

    // ---- 页头导航（menu.main）----
    let cur = saved.get("menu.main").cloned().unwrap_or_default();
    let rows = read_rows(&cur);
    let mut row_html = String::new();
    for (i, (label, url)) in rows.iter().enumerate() {
        row_html.push_str(&format!(
            r#"<div class="nav-row"><input name="ml_{i}" value="{label}" placeholder="显示文字" aria-label="链接文字" maxlength="60"><input name="mu_{i}" value="{url}" placeholder="/path/ 或 https://…" aria-label="链接地址" maxlength="500"><button type="button" class="btn btn--ghost btn--sm" data-del-nav title="删除这一项" aria-label="删除这一项">×</button></div>"#,
            i = i,
            label = esc(label),
            url = esc(url),
        ));
    }
    let mut opts = String::from(
        r#"<option value="">从下拉选择要添加的链接…</option><option value="__custom__" data-label="" data-url="">自定义链接（自己填文字和地址）</option><option value="__home__" data-label="首页" data-url="/">首页（/）</option><option value="__archives__" data-label="归档" data-url="/archives/">归档（/archives/）</option>"#,
    );
    if let Ok(cats) = repo::meta_list(&a.st.db, "category").await {
        for m in cats {
            if m.name.trim().is_empty() {
                continue;
            }
            opts.push_str(&format!(
                r#"<option value="cat-{id}" data-label="{label}" data-url="/category/{slug}/">分类：{label}</option>"#,
                id = m.id,
                label = esc(&m.name),
                slug = esc(&m.slug),
            ));
        }
    }
    if let Ok(pages) = repo::list_pages(&a.st.db).await {
        for p in pages.iter().filter(|p| p.status == "publish") {
            let u = crate::render_public::permalink(p, &site, "");
            opts.push_str(&format!(
                r#"<option value="page-{id}" data-label="{label}" data-url="{url}">页面：{label}</option>"#,
                id = p.id,
                label = esc(&p.title),
                url = esc(&u),
            ));
        }
    }
    let nav_html = format!(
        concat!(
            r#"<section class="sec" id="nav"><div class="sec-head"><div><h2 class="sec-title"><span class="sec-no">01</span>页头导航</h2>"#,
            r#"<p class="sec-desc">站点顶部那排链接（首页、归档、关于……），每个页面都会显示；留空时只显示默认的「首页」。从下拉里选一项即可添加，添加后可直接改文字和地址，不要的用 × 删掉。</p></div></div>"#,
            r#"<form method="post" action="/admin/layout/menu" class="form">{csrf}<input type="hidden" name="name" value="main">"#,
            r#"<div class="nav-head"><span>显示文字</span><span>链接地址</span><span></span></div>"#,
            r#"<div class="nav-rows" id="nav-rows" data-next="{next}">{rows}</div>"#,
            r#"<div class="nav-add"><select data-add-nav aria-label="添加链接">{opts}</select><button type="button" class="btn btn--sm" data-add-nav-btn>添加</button></div>"#,
            r#"<div class="form-actions"><button class="btn btn--primary" type="submit">保存导航</button></div></form></section>"#,
        ),
        csrf = csrf,
        next = rows.len(),
        rows = row_html,
        opts = opts,
    );

    // ---- 小工具（首页的三个位置）----
    let mut widget_forms = String::new();
    for (area, title, where_at) in WIDGET_AREAS {
        let cur = saved.get(&format!("widgets.{area}")).cloned().unwrap_or_default();
        let cur_set: Vec<&str> = cur.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        let mut boxes = String::new();
        for (wid, wlabel) in crate::site_ext::WIDGET_IDS {
            boxes.push_str(&format!(
                r#"<label class="check"><input type="checkbox" name="w_{wid}" value="1"{chk}><span>{wlabel}</span></label>"#,
                wid = wid,
                wlabel = wlabel,
                chk = if cur_set.contains(wid) { " checked" } else { "" },
            ));
        }
        let html_cur = saved.get(&format!("widget_html.{area}")).cloned().unwrap_or_default();
        widget_forms.push_str(&format!(
            concat!(
                r#"<div class="widget-area"><div class="widget-head"><h3>{title}</h3><span class="widget-where">{where_at}</span></div>"#,
                r#"<form method="post" action="/admin/layout/widgets" class="form widget-form">{csrf}<input type="hidden" name="area" value="{area}">"#,
                r#"<div class="widget-checks"><p class="lbl">显示模块</p><div class="check-grid">{boxes}</div></div>"#,
                r#"<div class="widget-html"><label class="fl" for="wh-{area}">自定义 HTML（可选，原样输出，仅管理员可改）</label><textarea id="wh-{area}" name="html" rows="3">{html_cur}</textarea></div>"#,
                r#"<div class="form-actions"><button class="btn btn--sm" type="submit">保存「{title}」</button></div></form></div>"#,
            ),
            title = esc(title),
            where_at = esc(where_at),
            area = area,
            csrf = csrf,
            boxes = boxes,
            html_cur = esc(&html_cur),
        ));
    }
    let widgets_html = format!(
        concat!(
            r#"<section class="sec" id="widgets"><div class="sec-head"><div><h2 class="sec-title"><span class="sec-no">02</span>小工具</h2>"#,
            r#"<p class="sec-desc">嵌在首页里的现成模块（搜索框、最新文章、分类、标签、归档）：勾选想在哪个位置显示哪些，也可以追加自定义 HTML；不勾选且无自定义 HTML 的位置不显示任何东西。</p></div></div>"#,
            r#"<div class="widget-list">{widget_forms}</div></section>"#,
        ),
        widget_forms = widget_forms,
    );

    let body = format!(
        r#"<div class="set-single"><p class="sec-desc">「页头导航」是站点顶部的链接，「小工具」是首页内容区的模块——两处互不影响，保存后立即生效并自动重建静态页。</p>{nav_html}{widgets_html}</div>"#,
        nav_html = nav_html,
        widgets_html = widgets_html,
    );
    a.admin_page("导航与小工具", "layout", &body)
}

pub(super) async fn menu_save(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理导航");
    }
    let form = a.form();
    let mut name = a.f(&form, "name");
    if name.is_empty() {
        name = "main".to_string();
    }
    if !MENU_NAMES.iter().any(|(n, _)| *n == name) {
        return a.message_page("保存失败", "未知的菜单名。");
    }
    let content = if form.contains_key("content") {
        // 兼容旧接口：直接提交「文字 | 链接」多行文本
        match parse_menu(&a.f(&form, "content")) {
            Ok(c) => c,
            Err(e) => return a.message_page("保存失败", &e),
        }
    } else {
        let mut idxs: Vec<usize> = form
            .keys()
            .filter_map(|k| k.strip_prefix("ml_").and_then(|s| s.parse::<usize>().ok()))
            .collect();
        idxs.sort_unstable();
        idxs.dedup();
        let mut lines: Vec<String> = Vec::new();
        for i in idxs {
            let label = form.get(&format!("ml_{i}")).map(|s| s.trim()).unwrap_or("");
            let url = form.get(&format!("mu_{i}")).map(|s| s.trim()).unwrap_or("");
            if label.is_empty() && url.is_empty() {
                continue;
            }
            lines.push(format!("{label} | {url}"));
        }
        if lines.is_empty() {
            String::new()
        } else {
            match parse_menu(&lines.join("\n")) {
                Ok(c) => c,
                Err(e) => return a.message_page("保存失败", &e),
            }
        }
    };
    if let Err(e) = repo::opt_set(&a.st.db, &format!("menu.{name}"), &content).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    a.audit("menu.save", &format!("menu.{name}"), &format!("{} 项", content.lines().count())).await;
    crate::static_pages::notify_dep_changed(&a.st, &format!("menu:{name}"));
    a.redirect("/admin/layout?m=saved")
}

pub(super) async fn widgets_save(a: &mut Actx) -> Response {
    if !a.can("themes") {
        return a.forbidden("当前角色无权管理小工具");
    }
    let form = a.form();
    let area = a.f(&form, "area");
    if !crate::site_ext::valid_widget_area(&area) {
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
    crate::static_pages::notify_dep_changed(&a.st, &format!("widget:{area}"));
    a.redirect("/admin/layout?m=saved")
}
