use super::*;

// ---------------------------------------------------------------------------
// 审计
// ---------------------------------------------------------------------------

pub(crate) async fn audit_page(a: &Actx) -> Response {
    if !a.can("audit") {
        return a.forbidden("当前角色无权查看审计日志");
    }
    let action = a.query.get("action").cloned().filter(|s| !s.is_empty());
    let page: i64 = a.query.get("page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let limit = 50i64;
    let (rows, total) = repo::audit_list(&a.st.db, action.as_deref(), limit, (page - 1) * limit)
        .await
        .unwrap_or_default();
    let tz = a.tz();
    let mut trs = String::new();
    for r in &rows {
        trs.push_str(&format!(
            "<tr><td class=\"mono\">{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td class=\"mono\">{}</td><td>{}</td></tr>",
            esc(&fmt_dt(r.created_at, &tz, "%Y-%m-%d %H:%M:%S")),
            esc(&r.action),
            r.user_id,
            esc(&r.target),
            esc(&r.ip_prefix),
            esc(&r.detail)
        ));
    }
    if trs.is_empty() {
        trs.push_str("<tr><td colspan=\"6\" class=\"empty-cell\">暂无记录</td></tr>");
    }
    let total_pages = ((total + limit - 1) / limit).max(1);
    let pager = pager_html("/admin/audit", page, total_pages, action.as_deref().map(|v| vec![("action", v)]).unwrap_or_default());
    let body = format!(
        "<div class=\"toolbar\"><form method=\"get\" action=\"/admin/audit\" role=\"search\"><label class=\"sr\" for=\"audit-action\">动作</label><input class=\"q\" id=\"audit-action\" name=\"action\" value=\"{}\" placeholder=\"如 login.success\"><button class=\"btn btn--sm\" type=\"submit\">筛选</button></form><span class=\"result-meta muted small\">共 {} 条</span></div><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>时间</th><th>动作</th><th>用户</th><th>对象</th><th>IP 前缀</th><th>详情</th></tr></thead><tbody>{}</tbody></table></div></div>{}",
        esc(action.as_deref().unwrap_or("")),
        total,
        trs,
        pager
    );
    a.admin_page("审计日志", "audit", &body)
}

/// 分页条（纸墨 v2）：左侧「第 x / y 页」，右侧页码窗（首末页 + 当前页 ±1，省略号衔接）。
pub(crate) fn pager_html(base: &str, page: i64, total_pages: i64, extra: Vec<(&str, &str)>) -> String {
    if total_pages <= 1 {
        return String::new();
    }
    let mk = |p: i64| -> String {
        let mut pairs: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        pairs.push(("page".to_string(), p.to_string()));
        let qs = pairs.iter().map(|(k, v)| format!("{}={}", k, percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC))).collect::<Vec<_>>().join("&");
        format!("{base}?{qs}")
    };
    let mut pages = String::new();
    if page > 1 {
        pages.push_str(&format!("<a href=\"{}\" rel=\"prev\">← 上一页</a>", esc(&mk(page - 1))));
    }
    let mut last = 0i64;
    for p in 1..=total_pages {
        let show = p == 1 || p == total_pages || (p - page).abs() <= 1;
        if !show {
            continue;
        }
        if last > 0 && p - last > 1 {
            pages.push_str("<span class=\"gap\" aria-hidden=\"true\">…</span>");
        }
        if p == page {
            pages.push_str(&format!("<span class=\"on\" aria-current=\"page\">{p}</span>"));
        } else {
            pages.push_str(&format!("<a href=\"{}\">{p}</a>", esc(&mk(p))));
        }
        last = p;
    }
    if page < total_pages {
        pages.push_str(&format!("<a href=\"{}\" rel=\"next\">下一页 →</a>", esc(&mk(page + 1))));
    }
    format!(
        "<nav class=\"pager\" aria-label=\"分页\"><span>第 {page} / {total_pages} 页</span><div class=\"pages\">{pages}</div></nav>"
    )
}
