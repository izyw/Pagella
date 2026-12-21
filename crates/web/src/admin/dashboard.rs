use super::*;

// ---------------------------------------------------------------------------
// 仪表盘
// ---------------------------------------------------------------------------

pub(crate) async fn dashboard(a: &Actx) -> Response {
    if !a.can("dashboard") {
        return a.forbidden("当前角色无权访问仪表盘");
    }
    let stats = repo::stats(&a.st.db).await.unwrap_or(repo::Stats {
        posts: 0,
        pages: 0,
        comments: 0,
        pending: 0,
        media: 0,
        users: 0,
        db_bytes: 0,
    });
    let (audits, _) = repo::audit_list(&a.st.db, None, 8, 0).await.unwrap_or_default();
    let (pending, _) = repo::comments_admin(&a.st.db, Some("waiting"), None, None, 5, 0)
        .await
        .unwrap_or_default();
    let site = a.st.site_opts();
    let tz = a.tz();

    // 近 7 天已通过评论趋势（站点时区，7 根柱；柱高写进 nonce 样式，避开内联 style 属性）
    let mut bounds: Vec<i64> = Vec::with_capacity(8);
    let mut labels: Vec<String> = Vec::with_capacity(7);
    {
        use chrono::TimeZone;
        let tzp = tz_parse(&tz).unwrap_or(chrono_tz::UTC);
        let now_ts = now();
        let today = tzp
            .timestamp_opt(now_ts, 0)
            .single()
            .map(|d| d.date_naive())
            .unwrap_or_else(|| chrono::Utc::now().date_naive());
        let day0 = today - chrono::Duration::days(6);
        for i in 0..8i64 {
            let d = day0 + chrono::Duration::days(i);
            let ts = parse_datetime_local(&format!("{}T00:00", d.format("%Y-%m-%d")), &tz)
                .or_else(|| bounds.last().map(|b| b + 86400))
                .unwrap_or(now_ts);
            if i < 7 {
                labels.push(d.format("%m-%d").to_string());
            }
            bounds.push(ts);
        }
    }
    let stamps = repo::comment_timestamps_since(&a.st.db, bounds[0])
        .await
        .unwrap_or_default();
    let mut counts = [0i64; 7];
    for ts in stamps {
        if ts >= bounds[7] {
            continue;
        }
        for i in (0..7).rev() {
            if ts >= bounds[i] {
                counts[i] += 1;
                break;
            }
        }
    }
    let max = counts.iter().copied().max().unwrap_or(0);
    let mut chart = String::new();
    let mut chart_css = String::new();
    let mut chart_aria = Vec::new();
    for i in 0..7 {
        let h = if max > 0 {
            let px = (counts[i] as f64 * 120.0 / max as f64).round() as i64;
            if counts[i] > 0 { px.max(4) } else { 0 }
        } else {
            0
        };
        chart_css.push_str(&format!(".chart-col:nth-child({}){{--h:{}px}}", i + 1, h));
        let now_cls = if i == 6 { " now" } else { "" };
        chart.push_str(&format!(
            "<div class=\"chart-col\"><div class=\"c-plot\"><span class=\"c-val\">{v}</span><span class=\"c-bar{now_cls}\"></span></div><span class=\"c-day\">{day}</span></div>",
            v = counts[i],
            day = esc(&labels[i]),
        ));
        chart_aria.push(format!("{} {} 条", labels[i], counts[i]));
    }

    let mut recent = String::new();
    for c in &pending {
        recent.push_str(&format!(
            "<div class=\"todo-item\"><div class=\"todo-main\"><strong>{}</strong> 评：{}</div><div class=\"todo-ops\"><a class=\"btn ghost sm\" href=\"/admin/comments?status=waiting\">审核</a></div></div>",
            esc(&c.author),
            esc(&pagella_core::util::take_chars(&c.text, 40)),
        ));
    }
    if recent.is_empty() {
        recent.push_str("<div class=\"todo-item\"><div class=\"todo-main\">当前没有待审核评论。</div></div>");
    }

    let mut audit_rows = String::new();
    for r in &audits {
        audit_rows.push_str(&format!(
            "<tr><td class=\"col-date\">{}</td><td class=\"mono\">{}</td><td>{}</td><td class=\"col-date\">{}</td></tr>",
            esc(&fmt_dt(r.created_at, &tz, "%m-%d %H:%M")),
            esc(&r.action),
            esc(&r.target),
            esc(&r.ip_prefix),
        ));
    }
    if audit_rows.is_empty() {
        audit_rows.push_str("<tr><td colspan=\"4\" class=\"empty-cell\">暂无记录</td></tr>");
    }
    let audit_block = if a.can("audit") {
        format!(
            "<section aria-labelledby=\"audit-title\"><p class=\"section-title\" id=\"audit-title\">最近审计</p><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>时间</th><th>动作</th><th>对象</th><th>IP 前缀</th></tr></thead><tbody>{audit_rows}</tbody></table></div></div><p class=\"more\"><a href=\"/admin/audit\">查看全部审计 →</a></p></section>"
        )
    } else {
        String::new()
    };

    let enabled_plugins: Vec<String> = a
        .st
        .plugins
        .list()
        .iter()
        .filter(|p| p.enabled && p.runnable)
        .map(|p| p.id.clone())
        .collect();
    let plugins_text = if enabled_plugins.is_empty() {
        "无".to_string()
    } else {
        enabled_plugins.join("、")
    };
    let sysinfo = format!(
        "<dl class=\"sysinfo\"><dt>APP</dt><dd>{ver}</dd><dt>主题</dt><dd>{theme}</dd><dt>时区</dt><dd>{tz}</dd><dt>静态落盘</dt><dd>{sp}</dd><dt>插件</dt><dd>{pl}</dd></dl>",
        ver = esc(APP_VERSION),
        theme = esc(&site.theme()),
        tz = esc(&tz),
        sp = if a.st.cfg.cache.static_pages { "开（Tier 0）" } else { "关" },
        pl = esc(&plugins_text),
    );

    let hot_searches: Vec<(String, i64, i64)> = pagella_core::repo::search_stats_top(&a.st.db, 10).await.unwrap_or_default();
    let hot_searches_html = if hot_searches.is_empty() {
        String::new()
    } else {
        let mut s = String::from("<section class=\"block\"><p class=\"section-title\">搜索热词 Top 10</p><div class=\"quick\">");
        for (q, hits, _) in &hot_searches {
            s.push_str(&format!("<span class=\"chip\">{} <b>{}</b></span>", esc(q), hits));
        }
        s.push_str("</div></section>");
        s
    };
    let mut quick = String::from(
        "<a class=\"btn btn--primary btn--sm\" href=\"/admin/posts/new\">＋ 新建文章</a>",
    );
    if a.can("comments") {
        quick.push_str(&format!(
            "<a class=\"btn btn--ghost btn--sm\" href=\"/admin/comments?status=waiting\">审核评论 <span class=\"count\">（{}）</span></a>",
            stats.pending
        ));
    }
    if a.can("media") {
        quick.push_str("<a class=\"btn btn--ghost btn--sm\" href=\"/admin/media\">媒体库</a>");
    }
    if a.can("tools") {
        quick.push_str("<a class=\"btn btn--ghost btn--sm\" href=\"/admin/tools\">备份与工具</a>");
    }

    let todo_state = if stats.pending == 0 { " is-clear" } else { "" };
    let total7: i64 = counts.iter().sum();
    let mut hero_actions = String::new();
    if a.can("comments") {
        hero_actions.push_str(&format!(
            "<a class=\"btn btn--primary btn--sm\" href=\"/admin/comments?status=waiting\">审核评论 <span class=\"count\">（{}）</span></a><a class=\"btn btn--ghost btn--sm\" href=\"/admin/comments\">全部评论</a>",
            stats.pending
        ));
    }
    let mut quick = String::from(
        "<a class=\"btn btn--primary btn--sm\" href=\"/admin/posts/new\">＋ 新建文章</a>",
    );
    if a.can("media") {
        quick.push_str("<a class=\"btn btn--ghost btn--sm\" href=\"/admin/media\">媒体库</a>");
    }
    if a.can("tools") {
        quick.push_str("<a class=\"btn btn--ghost btn--sm\" href=\"/admin/tools\">备份与工具</a>");
    }
    let hot = if stats.pending > 0 { " is-hot" } else { "" };
    let dash_lower = if audit_block.is_empty() {
        format!(
            "<div class=\"dash-lower\"><div class=\"dash-main\"><section aria-labelledby=\"quick-title\"><p class=\"section-title\" id=\"quick-title\">快捷操作</p><div class=\"quick\">{quick}</div></section></div><aside class=\"dash-side\"><div class=\"block\"><p class=\"section-title\">系统信息</p>{sysinfo}</div></aside></div>"
        )
    } else {
        format!(
            "<div class=\"dash-lower\"><div class=\"dash-main\">{audit_block}</div><aside class=\"dash-side\"><div class=\"block\"><p class=\"section-title\">快捷操作</p><div class=\"quick\">{quick}</div></div><div class=\"block\"><p class=\"section-title\">系统信息</p>{sysinfo}</div></aside></div>"
        )
    };
    let dbm = format!("{:.1}", stats.db_bytes as f64 / 1048576.0);
    let body = format!(
        concat!(
            "<style nonce=\"{n}\">{chart_css}</style>",
            "<div class=\"dash\">",
            "<div class=\"dash-top\">",
            "<section class=\"hero-todo{todo_state}\" aria-labelledby=\"todo-title\">",
            "<div class=\"hero-head\">",
            "<div><p class=\"eyebrow\">待办 · 评论审核</p><h2 id=\"todo-title\">待审核评论</h2>",
            "<div class=\"hero-num\"><span class=\"n\">{pending}</span><span class=\"t\">条等待审核</span></div></div>",
            "<div class=\"hero-actions\">{hero_actions}</div></div>",
            "<div class=\"todo-list\">{recent}</div></section>",
            "<section class=\"hero-trend\" aria-labelledby=\"trend-title\">",
            "<div class=\"trend-head\"><div><p class=\"eyebrow\">近 7 天 · 站点时区 {d0} 至 {d6}</p><h2 id=\"trend-title\">评论趋势</h2></div>",
            "<span class=\"trend-total\">合计 <b>{total7}</b> 条</span></div>",
            "<div class=\"chart\" role=\"img\" aria-label=\"近 7 天评论趋势：{aria}\">{chart}</div></section>",
            "</div>",
            "<div class=\"ledger\" role=\"list\" aria-label=\"站点统计\">",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">文章</p><p class=\"v\">{posts}</p></div>",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">页面</p><p class=\"v\">{pages}</p></div>",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">评论</p><p class=\"v\">{comments}</p></div>",
            "<div class=\"ledger-item{hot}\" role=\"listitem\"><p class=\"k\">待审</p><p class=\"v{hot}\">{pending}</p></div>",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">媒体</p><p class=\"v\">{media}</p></div>",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">用户</p><p class=\"v\">{users}</p></div>",
            "<div class=\"ledger-item\" role=\"listitem\"><p class=\"k\">数据库</p><p class=\"v\">{dbm}<span class=\"u\">MB</span></p></div>",
            "</div>{dash_lower}{hot_searches_html}</div>",
        ),
        n = esc(&a.nonce),
        chart_css = chart_css,
        todo_state = todo_state,
        pending = stats.pending,
        hero_actions = hero_actions,
        recent = recent,
        d0 = esc(&labels[0]),
        d6 = esc(&labels[6]),
        total7 = total7,
        aria = esc(&chart_aria.join("，")),
        chart = chart,
        posts = stats.posts,
        pages = stats.pages,
        comments = stats.comments,
        hot = hot,
        media = stats.media,
        users = stats.users,
        dbm = dbm,
        dash_lower = dash_lower,
        hot_searches_html = hot_searches_html,
    );
    a.admin_page("仪表盘", "", &body)
}
