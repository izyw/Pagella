use super::*;

pub(crate) fn esc(s: &str) -> String {
    pagella_render::escape_html(s)
}

/// 后台请求上下文。
pub(crate) struct Actx {
    pub st: Arc<AppState>,
    pub method: Method,
    pub path: String,
    pub rest: Vec<String>,
    pub query: HashMap<String, String>,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub nonce: String,
    pub ip: String,
    pub user: Option<User>,
    pub sid_hash: Option<String>,
    pub csrf: String,
    pub csrf_cookie: String,
    pub set_cookies: Vec<String>,
    /// filter.admin_head / admin_footer / admin_menu 在 dispatch 阶段求值后暂存，layout() 同步拼装。
    pub plugin_head: String,
    pub plugin_footer: String,
    pub plugin_menu: String,
}

impl Actx {
    pub fn form(&self) -> HashMap<String, String> {
        let ct = self
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ct.starts_with("multipart/form-data") {
            let mut out = HashMap::new();
            if let Ok(parts) = parse_multipart(&self.headers, &self.body) {
                for p in parts {
                    if p.filename.is_none() {
                        out.insert(p.name, String::from_utf8_lossy(&p.data).into_owned());
                    }
                }
            }
            return out;
        }
        parse_pairs(&String::from_utf8_lossy(&self.body))
    }

    /// 表单多值解析：同名字段（如批量操作的多选复选框 `name="ids"`）保留全部值。
    pub fn form_multi(&self) -> HashMap<String, Vec<String>> {
        let ct = self
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ct.starts_with("multipart/form-data") {
            let mut out: HashMap<String, Vec<String>> = HashMap::new();
            if let Ok(parts) = parse_multipart(&self.headers, &self.body) {
                for p in parts {
                    if p.filename.is_none() {
                        out.entry(p.name).or_default().push(String::from_utf8_lossy(&p.data).into_owned());
                    }
                }
            }
            return out;
        }
        parse_pairs_multi(&String::from_utf8_lossy(&self.body))
    }

    pub fn f(&self, form: &HashMap<String, String>, k: &str) -> String {
        form.get(k).cloned().unwrap_or_default()
    }

    pub fn uid(&self) -> i64 {
        self.user.as_ref().map(|u| u.id).unwrap_or(0)
    }

    pub fn role(&self) -> &str {
        self.user.as_ref().map(|u| u.role.as_str()).unwrap_or("")
    }

    pub fn user(&self) -> Option<&User> {
        self.user.as_ref()
    }

    pub fn tz(&self) -> String {
        self.st.site_opts().tz_name().to_string()
    }

    /// 消息码 → 中文提示。
    pub fn flash(&self) -> String {
        let code = self.query.get("m").map(|s| s.as_str()).unwrap_or("");
        let text = match code {
            "saved" => "已保存",
            "created" => "已创建",
            "deleted" => "已删除",
            "activated" => "已激活并重建缓存与静态页",
            "uploaded" => "已上传",
            "uploaded_theme" => "主题已上传，请在列表里激活",
            "plugin_uploaded" => "插件已上传，请在列表里查看（默认未启用）",
            "restored" => "已从备份恢复（当前会话保留，其他会话已清空）",
            "backup" => "备份已创建",
            "imported" => "导入完成",
            "rebuilt" => "缓存已清空并重建静态页",
            "flushed" => "缓存已清空",
            "reset_sent" => "如果该邮箱存在，重置说明已生成",
            "reset_ok" => "密码已重置，请重新登录",
            "loggedout" => "已退出登录",
            "disabled" => "已停用",
            "enabled" => "已启用",
            "revision_restored" => "已回滚到所选修订版本（回滚前的版本已存入修订历史）",
            "revision_deleted" => "修订版本已删除",
            "batch_done" => "批量操作已完成",
            "batch_empty" => "未选择任何内容",
            "token_revoked" => "令牌已撤销，使用它的请求会立即被拒绝",
            "token_expired" => "令牌已过期",
            "installed" => "已下载并安装（插件默认未启用；主题请到主题页激活）",
            _ => "",
        };
        if text.is_empty() {
            String::new()
        } else {
            format!("<div class=\"flash\">{}</div>", esc(text))
        }
    }

    pub fn form_hidden(&self) -> String {
        format!(
            "<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">",
            esc(&self.csrf)
        )
    }

    /// 给响应附加本次产生的 Set-Cookie。
    pub fn with_cookies(&self, mut resp: Response) -> Response {
        for c in &self.set_cookies {
            if let Ok(v) = HeaderValue::from_str(c) {
                resp.headers_mut().append(header::SET_COOKIE, v);
            }
        }
        resp
    }

    pub fn redirect(&self, loc: &str) -> Response {
        self.with_cookies(crate::http_util::redirect(loc))
    }

    pub fn html(&self, status: StatusCode, html: String) -> Response {
        let resp = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .header("content-security-policy", csp_with_nonce(&self.nonce))
            .body(Body::from(html))
            .unwrap_or_else(|_| Response::new(Body::empty()));
        self.with_cookies(resp)
    }

    pub fn admin_page(&self, title: &str, active: &str, body: &str) -> Response {
        self.html(StatusCode::OK, layout(self, title, active, body))
    }

    pub fn message_page(&self, title: &str, message: &str) -> Response {
        let body = format!(
            "<div class=\"card msg-card\"><p class=\"eyebrow\">提示</p><h1>{}</h1><p>{}</p><div class=\"form-actions\"><a class=\"btn primary\" href=\"/admin\">返回后台</a></div></div>",
            esc(title),
            esc(message)
        );
        self.admin_page(title, "", &body)
    }

    pub fn auth_page(&self, title: &str, body: &str) -> Response {
        let html = auth_layout(&self.nonce, title, body);
        self.html(StatusCode::OK, html)
    }

    pub fn verify_post_csrf(&self, form: &HashMap<String, String>) -> bool {
        let tok = form.get("csrf_token").map(|s| s.as_str()).unwrap_or("");
        verify_csrf(
            &self.st.cfg.security.secret_key,
            Some(&self.csrf_cookie),
            tok,
            now(),
        )
    }

    pub fn forbidden(&self, msg: &str) -> Response {
        self.message_page("无权操作", msg)
    }

    /// 审计（失败不影响主流程）。
    pub async fn audit(&self, action: &str, target: &str, detail: &str) {
        let _ = repo::audit(&self.st.db, self.uid(), action, target, &self.ip, detail).await;
    }

    pub fn can(&self, section: &str) -> bool {
        can(self.role(), section)
    }
}

/// 权限矩阵：admin 全部；editor 内容/评论/分类/媒体；author 仅自己的内容与媒体。
pub(crate) fn can(role: &str, section: &str) -> bool {
    match role {
        "admin" => true,
        "editor" => matches!(
            section,
            "dashboard" | "posts" | "pages" | "metas" | "comments" | "media" | "profile"
        ),
        "author" => matches!(section, "dashboard" | "posts" | "pages" | "media" | "profile"),
        _ => false,
    }
}

/// 侧栏导航：(分组, 路径 slug, 标签, 权限 section)。分组为空表示分隔线之后、无标题。
pub(crate) const NAV: &[(&str, &str, &str, &str)] = &[
    ("内容", "", "仪表盘", "dashboard"),
    ("内容", "posts", "文章", "posts"),
    ("内容", "pages", "页面", "pages"),
    ("内容", "metas", "分类与标签", "metas"),
    ("内容", "comments", "评论", "comments"),
    ("内容", "media", "媒体", "media"),
    ("外观", "themes", "主题", "themes"),
    ("外观", "layout", "导航与小工具", "themes"),
    ("外观", "plugins", "插件", "plugins"),
    ("系统", "users", "用户", "users"),
    ("系统", "options", "设置", "options"),
    ("系统", "tools", "工具", "tools"),
    ("系统", "audit", "审计", "audit"),
    ("", "profile", "个人资料", "profile"),
];

/// 内置后台皮肤标识（默认皮肤「纸墨 v3 · 编务台」）：只作用于后台自有页面，与前台主题系统
/// （`resources/themes/*`，用户可自定义）相互独立——后台不加载前台主题资源，前台也不加载本皮肤。
/// admin.css 的 token 与暗色覆盖都限定在 `:root[data-admin-skin="<此值>"]` 上。
pub(crate) const ADMIN_SKIN_ID: &str = "zhimo";

/// 顶栏三态主题切换按钮（图标由 CSS 按 `data-mode` 切换，状态由 admin.js 读写 `pagella.theme`）。
pub(crate) const THEME_TOGGLE: &str = "<button class=\"icon-btn theme-toggle\" type=\"button\" data-mode=\"auto\" aria-label=\"主题：自动（点击切换）\"><svg class=\"i-auto\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><circle cx=\"9\" cy=\"9\" r=\"6\"/><path d=\"M9 3a6 6 0 0 0 0 12z\" fill=\"currentColor\" stroke=\"none\"/></svg><svg class=\"i-light\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><circle cx=\"9\" cy=\"9\" r=\"3.2\"/><path d=\"M9 1.5v2M9 14.5v2M1.5 9h2M14.5 9h2M3.7 3.7l1.4 1.4M12.9 12.9l1.4 1.4M14.3 3.7l-1.4 1.4M5.1 12.9l-1.4 1.4\"/></svg><svg class=\"i-dark\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><path d=\"M15 10.6A6.2 6.2 0 0 1 7.4 3a6.2 6.2 0 1 0 7.6 7.6z\"/></svg></button>";

pub(crate) fn layout(a: &Actx, title: &str, active: &str, body: &str) -> String {
    let role = a.role();
    // Paper 2 主题不使用「菜单 / 小工具」模块（顶部导航、侧边栏、页脚都在主题设置里配置），后台侧栏精简掉这一项
    let hide_layout = a.st.site_opts().theme().as_ref() == "paper2";
    let mut nav = String::new();
    let mut last_group = "";
    let mut crumb_group = "后台";
    for (group, slug, label, section) in NAV {
        if !can(role, section) {
            continue;
        }
        if *slug == "layout" && hide_layout {
            continue;
        }
        if *slug == active {
            crumb_group = if group.is_empty() {
                if *slug == "profile" { "账户" } else { "后台" }
            } else {
                group
            };
        }
        if *group != last_group {
            if group.is_empty() {
                nav.push_str("<hr>");
            } else {
                nav.push_str(&format!("<p class=\"side-group\">{}</p>", esc(group)));
            }
            last_group = group;
        }
        let href = if slug.is_empty() {
            "/admin".to_string()
        } else {
            format!("/admin/{slug}")
        };
        let cur = if *slug == active { " aria-current=\"page\"" } else { "" };
        nav.push_str(&format!(
            "<a href=\"{href}\"{cur}>{}</a>",
            esc(label)
        ));
    }
    let uname = a
        .user()
        .map(|u| {
            let s = u.screen_name.trim();
            if s.is_empty() { u.name.clone() } else { s.to_string() }
        })
        .unwrap_or_default();
    // 顶栏快捷新建只出现在内容列表页；编辑页/修订历史/设置页/独立模块不再重复主操作
    let is_editor = body.contains("class=\"editor-form\"") || body.contains("rev-table");
    let new_post = if is_editor {
        ""
    } else if active == "posts" && can(role, "posts") {
        "<a class=\"btn btn--primary btn--sm\" href=\"/admin/posts/new\">＋ 新建文章</a>"
    } else if active == "pages" && can(role, "pages") {
        "<a class=\"btn btn--primary btn--sm\" href=\"/admin/pages/new\">＋ 新建页面</a>"
    } else {
        ""
    };
    let userbtn = format!(
        "<details class=\"usermenu\"><summary class=\"userbtn\"><span class=\"seal\" aria-hidden=\"true\">纸</span><span class=\"uname\">{user}</span><span class=\"caret\" aria-hidden=\"true\">▾</span></summary><div class=\"umenu\"><a href=\"/admin/profile\">个人资料</a><a href=\"/\" target=\"_blank\" rel=\"noopener\">查看站点</a><form method=\"post\" action=\"/admin/logout\">{csrf}<button type=\"submit\">退出登录</button></form></div></details>",
        user = esc(&uname),
        csrf = a.form_hidden(),
    );
    let flash = a.flash();
    let mut nav_all = nav;
    if !a.plugin_menu.is_empty() {
        nav_all.push_str(&format!("<hr><p class=\"side-group\">扩展</p>{}", a.plugin_menu));
    }
    let css_v = crate::builtin::admin_asset_version("admin.css").unwrap_or(APP_VERSION);
    let js_v = crate::builtin::admin_asset_version("admin.js").unwrap_or(APP_VERSION);
    format!(
        concat!(
            "<!DOCTYPE html><html lang=\"zh-CN\" data-admin-skin=\"{skin}\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<meta name=\"robots\" content=\"noindex\"><title>{t} · Pagella 后台</title>",
            "<link rel=\"stylesheet\" href=\"/assets/admin/admin.css?v={css_v}\">",
            "<script src=\"/assets/admin/admin.js?v={js_v}\" defer nonce=\"{n}\"></script>{phead}",
            "</head><body class=\"admin\">",
            "<a class=\"skip\" href=\"#main\">跳到主内容</a>",
            "<aside class=\"side\">",
            "<div class=\"side-brand\"><span class=\"bn\">Pagella</span><span class=\"bv\">v{ver}</span></div>",
            "<nav aria-label=\"后台导航\">{nav}</nav>",
            "</aside>",
            "<div class=\"admin-main\">",
            "<header class=\"topbar\">",
            "<div class=\"tb-top\">",
            "<nav class=\"crumb\" aria-label=\"面包屑\"><span>{cg}</span><span class=\"sep\" aria-hidden=\"true\">/</span><span class=\"here\">{t}</span></nav>",
            "<div class=\"tb-tools\">{toggle}{userbtn}</div>",
            "</div>",
            "<div class=\"tb-main\"><h1>{t}</h1><div class=\"tb-actions\">{new_post}</div></div>",
            "</header>",
            "<main class=\"content\" id=\"main\">{flash}{body}</main>",
            "</div>{pfoot}</body></html>",
        ),
        t = esc(title),
        cg = esc(crumb_group),
        n = esc(&a.nonce),
        ver = esc(APP_VERSION),
        css_v = esc(css_v),
        js_v = esc(js_v),
        skin = ADMIN_SKIN_ID,
        new_post = new_post,
        toggle = THEME_TOGGLE,
        userbtn = userbtn,
        nav = nav_all,
        flash = flash,
        body = body,
        phead = a.plugin_head,
        pfoot = a.plugin_footer,
    )
}

pub(crate) fn auth_layout(nonce: &str, title: &str, body: &str) -> String {
    let css_v = crate::builtin::admin_asset_version("admin.css").unwrap_or(APP_VERSION);
    let js_v = crate::builtin::admin_asset_version("admin.js").unwrap_or(APP_VERSION);
    format!(
        concat!(
            "<!DOCTYPE html><html lang=\"zh-CN\" data-admin-skin=\"{skin}\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<meta name=\"robots\" content=\"noindex\"><title>{t} · Pagella</title>",
            "<link rel=\"stylesheet\" href=\"/assets/admin/admin.css?v={css_v}\">",
            "<script src=\"/assets/admin/admin.js?v={js_v}\" defer nonce=\"{n}\"></script>",
            "</head><body class=\"admin auth\"><main class=\"auth-card\">",
            "<div class=\"auth-brand\"><span class=\"seal\" aria-hidden=\"true\">纸</span>",
            "<span class=\"brand-name\">Pagella</span><span class=\"brand-sub\">管理后台</span></div>",
            "<h1>{t}</h1>{body}</main></body></html>",
        ),
        t = esc(title),
        n = esc(nonce),
        css_v = esc(css_v),
        js_v = esc(js_v),
        skin = ADMIN_SKIN_ID,
        body = body,
    )
}

/// 时间戳 → 站点时区字符串。
pub(crate) fn fmt_dt(ts: i64, tz_name: &str, fmt: &str) -> String {
    let tz = tz_parse(tz_name).unwrap_or(chrono_tz::UTC);
    fmt_local(ts, tz, fmt)
}

/// `datetime-local` 输入（站点时区）→ Unix 秒。
pub(crate) fn parse_datetime_local(s: &str, tz_name: &str) -> Option<i64> {
    use chrono::TimeZone;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let tz = tz_parse(tz_name).ok()?;
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
        .ok()?;
    tz.from_local_datetime(&naive).single().map(|d| d.timestamp())
}
