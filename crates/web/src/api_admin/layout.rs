use super::*;

// ================= 导航与小工具 =================

pub(crate) fn ensure_themes_layout(c: &Ctx) -> Result<(), Response> {
    if !can(&c.actor.user.role, "themes") {
        return Err(api_err(StatusCode::FORBIDDEN, "forbidden", "当前角色无权管理导航与小工具"));
    }
    Ok(())
}

pub(crate) const MENU_NAMES_API: [&str; 3] = ["main", "footer", "sidebar"];

pub(crate) async fn layout_menu_get(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !MENU_NAMES_API.contains(&name) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的菜单名");
    }
    let saved = repo::opt_all(&c.st.db).await.unwrap_or_default();
    let cur = saved.get(&format!("menu.{name}")).cloned().unwrap_or_default();
    let rows = crate::admin::site::read_rows(&cur);
    let items: Vec<Value> = rows
        .iter()
        .map(|(label, url)| json!({"label": label, "url": url}))
        .collect();
    json_response(StatusCode::OK, &json!({"name": name, "items": items, "content": cur}))
}

pub(crate) async fn layout_menu_save(c: &Ctx, name: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    let name = if name.is_empty() { "main".to_string() } else { name.to_string() };
    if !MENU_NAMES_API.contains(&name.as_str()) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的菜单名");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // 三种入参：content（「文字 | 链接」多行文本）、items（[{label,url}]）、
    // rows（后台表单 ml_/mu_ 兼容文本，JSON 侧很少用）。
    let content = if let Some(raw) = get_str(&v, "content") {
        match crate::admin::site::parse_menu(&raw) {
            Ok(s) => s,
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &e),
        }
    } else if let Some(arr) = v.get("items").and_then(|x| x.as_array()) {
        let mut lines: Vec<String> = Vec::new();
        for it in arr {
            let label = it.get("label").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let url = it.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if label.is_empty() && url.is_empty() {
                continue;
            }
            lines.push(format!("{label} | {url}"));
        }
        if lines.is_empty() {
            String::new()
        } else {
            match crate::admin::site::parse_menu(&lines.join("\n")) {
                Ok(s) => s,
                Err(e) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &e),
            }
        }
    } else {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "缺少 content 或 items");
    };
    if let Err(e) = repo::opt_set(&c.st.db, &format!("menu.{name}"), &content).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.bump_epoch().await;
    audit(c, "menu.save", &format!("menu.{name}"), &format!("{} 项", content.lines().count())).await;
    crate::static_pages::notify_dep_changed(&c.st, &format!("menu:{name}"));
    json_response(StatusCode::OK, &json!({"name": name, "items_count": content.lines().count()}))
}

pub(crate) async fn layout_widgets_get(c: &Ctx, area: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !crate::site_ext::valid_widget_area(area) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的小工具区域");
    }
    let saved = repo::opt_all(&c.st.db).await.unwrap_or_default();
    let ids = saved
        .get(&format!("widgets.{area}"))
        .cloned()
        .unwrap_or_default();
    let html = saved.get(&format!("widget_html.{area}")).cloned().unwrap_or_default();
    let id_list: Vec<&str> = ids.split(',').filter(|s| !s.trim().is_empty()).collect();
    json_response(
        StatusCode::OK,
        &json!({
            "area": area,
            "widget_ids": id_list,
            "available": crate::site_ext::WIDGET_IDS.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "html": html,
        }),
    )
}

pub(crate) async fn layout_widgets_save(c: &Ctx, area: &str) -> Response {
    if let Err(r) = ensure_themes_layout(c) {
        return r;
    }
    if !crate::site_ext::valid_widget_area(area) {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "未知的小工具区域");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(arr) = v.get("widget_ids").and_then(|x| x.as_array()) {
        for it in arr {
            if let Some(s) = it.as_str() {
                if crate::site_ext::WIDGET_IDS.iter().any(|(wid, _)| *wid == s) {
                    ids.push(s.to_string());
                }
            }
        }
    } else if let Some(s) = get_str(&v, "widgets") {
        // 兼容逗号串
        for part in s.split(',') {
            let p = part.trim();
            if crate::site_ext::WIDGET_IDS.iter().any(|(wid, _)| *wid == p) {
                ids.push(p.to_string());
            }
        }
    }
    let html_in = get_str(&v, "html").unwrap_or_default();
    if html_in.len() > 65536 {
        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "自定义 HTML 过长（最多 64KB）");
    }
    let pairs = vec![
        (format!("widgets.{area}"), ids.join(",")),
        (format!("widget_html.{area}"), html_in),
    ];
    if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("{e}"));
    }
    let _ = c.st.bump_epoch().await;
    audit(c, "widgets.save", &format!("widgets.{area}"), &format!("内置：{}", ids.join(","))).await;
    crate::static_pages::notify_dep_changed(&c.st, &format!("widget:{area}"));
    json_response(StatusCode::OK, &json!({"area": area, "widget_ids": ids}))
}
