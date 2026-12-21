//! 后台（§9.3 / §18）：认证、会话、CSRF、权限矩阵、布局与核心模块。
//!
//! 后台所有响应 `Cache-Control: no-store`，CSP 带每请求 nonce，全部经过 6 环
//! （安全头 → 会话校验 → 权限 → CSRF → 业务 → 审计）。

pub(crate) mod content;
pub(crate) mod site;

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::json;
use pagella_core::models::User;
use pagella_core::repo;
use pagella_core::util::{
    base32_decode, constant_time_eq, fmt_local, now, password_hash, password_is_weak, password_verify, random_bytes,
    random_hex, sha256_hex, totp_new_secret, totp_otpauth_url, totp_secret_decrypt, totp_secret_needs_upgrade,
    totp_verify, totp_verify_step, tz_parse,
};
use pagella_core::version::APP_VERSION;

use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, current_admin_user, peer_ip_of_parts, AppState};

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
const NAV: &[(&str, &str, &str, &str)] = &[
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
const THEME_TOGGLE: &str = "<button class=\"icon-btn theme-toggle\" type=\"button\" data-mode=\"auto\" aria-label=\"主题：自动（点击切换）\"><svg class=\"i-auto\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><circle cx=\"9\" cy=\"9\" r=\"6\"/><path d=\"M9 3a6 6 0 0 0 0 12z\" fill=\"currentColor\" stroke=\"none\"/></svg><svg class=\"i-light\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><circle cx=\"9\" cy=\"9\" r=\"3.2\"/><path d=\"M9 1.5v2M9 14.5v2M1.5 9h2M14.5 9h2M3.7 3.7l1.4 1.4M12.9 12.9l1.4 1.4M14.3 3.7l-1.4 1.4M5.1 12.9l-1.4 1.4\"/></svg><svg class=\"i-dark\" viewBox=\"0 0 18 18\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" aria-hidden=\"true\"><path d=\"M15 10.6A6.2 6.2 0 0 1 7.4 3a6.2 6.2 0 1 0 7.6 7.6z\"/></svg></button>";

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
    let new_post = if can(role, "posts") {
        "<a class=\"btn btn--primary btn--sm\" href=\"/admin/posts/new\">＋ 新建文章</a>"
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
    format!(
        concat!(
            "<!DOCTYPE html><html lang=\"zh-CN\" data-admin-skin=\"{skin}\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<meta name=\"robots\" content=\"noindex\"><title>{t} · Pagella 后台</title>",
            "<link rel=\"stylesheet\" href=\"/assets/admin/admin.css\">",
            "<script src=\"/assets/admin/admin.js\" defer nonce=\"{n}\"></script>{phead}",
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
    format!(
        concat!(
            "<!DOCTYPE html><html lang=\"zh-CN\" data-admin-skin=\"{skin}\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<meta name=\"robots\" content=\"noindex\"><title>{t} · Pagella</title>",
            "<link rel=\"stylesheet\" href=\"/assets/admin/admin.css\">",
            "<script src=\"/assets/admin/admin.js\" defer nonce=\"{n}\"></script>",
            "</head><body class=\"admin auth\"><main class=\"auth-card\">",
            "<div class=\"auth-brand\"><span class=\"seal\" aria-hidden=\"true\">纸</span>",
            "<span class=\"brand-name\">Pagella</span><span class=\"brand-sub\">管理后台</span></div>",
            "<h1>{t}</h1>{body}</main></body></html>",
        ),
        t = esc(title),
        n = esc(nonce),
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

fn is_auth_route(method: &Method, rest: &[String]) -> bool {
    let r: Vec<&str> = rest.iter().map(|s| s.as_str()).collect();
    matches!(
        (method.as_str(), r.as_slice()),
        (_, ["login"])
            | (_, ["2fa"])
            | (_, ["email-code"])
            | (_, ["forgot"])
            | (_, ["reset"])
            | (_, ["webauthn"])
            | (_, ["webauthn", "begin"])
            | (_, ["webauthn", "finish"])
    )
}

/// 后台统一入口（只处理 /admin 与 /admin/*）。
pub async fn dispatch(st: Arc<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = parse_pairs(req.uri().query().unwrap_or(""));
    let (parts, body) = req.into_parts();
    let peer = peer_ip_of_parts(&parts);
    let limit = (st.cfg.server.max_body_mb.max(1) as usize) * 1024 * 1024 + 1024 * 1024;
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(b) => b,
        Err(_) => return text_response(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大"),
    };
    let headers = parts.headers;
    let nonce = random_hex(16);
    let mut set_cookies: Vec<String> = Vec::new();
    let csrf_cookie = match cookie_value(&headers, CSRF_COOKIE) {
        Some(c) => c,
        None => {
            let c = random_hex(16);
            set_cookies.push(set_cookie(CSRF_COOKIE, &c, Some(86400), false));
            c
        }
    };
    let csrf = make_csrf(&st.cfg.security.secret_key, &csrf_cookie, now());
    let ip = client_ip_prefix(&st, &headers, peer.as_deref());
    let segs: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let rest: Vec<String> = segs.into_iter().skip(1).collect();

    let auth_route = is_auth_route(&method, &rest);
    let (user, sid_hash) = if auth_route {
        (None, None)
    } else {
        match current_admin_user(&st, &headers).await {
            Some((u, h)) => (Some(u), Some(h)),
            None => {
                if method == Method::POST {
                    return text_response(StatusCode::UNAUTHORIZED, "未登录或会话已过期，请刷新页面重新登录");
                }
                return crate::http_util::redirect("/admin/login");
            }
        }
    };

    let mut a = Actx {
        st,
        method: method.clone(),
        path,
        rest: rest.clone(),
        query,
        headers,
        body,
        nonce,
        ip,
        user,
        sid_hash,
        csrf,
        csrf_cookie,
        set_cookies,
        plugin_head: String::new(),
        plugin_footer: String::new(),
        plugin_menu: String::new(),
    };

    // 非认证类 POST：统一校验 CSRF
    if method == Method::POST && !auth_route {
        let form = a.form();
        if !a.verify_post_csrf(&form) {
            return a.html(
                StatusCode::FORBIDDEN,
                auth_layout(&a.nonce, "CSRF 校验失败", "<p class=\"flash err\">表单已过期或校验失败，请返回并刷新页面后重试。</p><p><a class=\"btn\" href=\"/admin\">返回后台</a></p>"),
            );
        }
    }

    // 后台界面类钩子（filter.admin_head / admin_footer / admin_menu）：仅已登录会话求值一次
    if a.user.is_some() {
        inject_admin_chrome(&mut a).await;
    }
    let r: Vec<&str> = rest.iter().map(|s| s.as_str()).collect();
    // 插件扩展页：/admin/ext/{plugin_id}/{path...}（admin.page 钩子）
    if r.first() == Some(&"ext") && r.len() >= 2 {
        return content::plugin_admin_ext(&mut a, r[1], &r[2..]).await;
    }
    match (method.as_str(), r.as_slice()) {
        // ---- 认证 ----
        ("GET", ["login"]) => login_page(&a),
        ("POST", ["login"]) => login_submit(&mut a).await,
        ("GET", ["2fa"]) => twofa_page(&a),
        ("POST", ["2fa"]) => twofa_submit(&mut a).await,
        ("GET", ["email-code"]) => email_code_page(&a),
        ("POST", ["email-code"]) => email_code_submit(&mut a).await,
        ("GET", ["webauthn"]) => webauthn_login_page(&a),
        ("GET", ["webauthn", "begin"]) => webauthn_login_begin(&mut a).await,
        ("POST", ["webauthn", "finish"]) => webauthn_login_finish(&mut a).await,
        ("GET", ["forgot"]) => forgot_page(&a),
        ("POST", ["forgot"]) => forgot_submit(&mut a).await,
        ("GET", ["reset"]) => reset_page(&a),
        ("POST", ["reset"]) => reset_submit(&mut a).await,
        ("POST", ["logout"]) => logout(&mut a).await,
        // ---- 仪表盘 ----
        ("GET", []) => dashboard(&a).await,
        // ---- 文章 / 页面 ----
        ("GET", ["posts"]) => content::posts_list(&a, "post").await,
        ("GET", ["pages"]) => content::posts_list(&a, "page").await,
        ("GET", ["posts", "new"]) => content::post_edit(&a, "post", 0).await,
        ("GET", ["posts", id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, "post", n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["pages", "new"]) => content::post_edit(&a, "page", 0).await,
        ("GET", ["pages", id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, "page", n).await,
            Err(_) => not_found(&a),
        },
        // ---- 自定义内容类型（插件 filter.register 注册，后台地址 /admin/contents/<kind>）----
        ("GET", ["contents", kind]) => content::posts_list(&a, kind).await,
        ("GET", ["contents", kind, "new"]) => content::post_edit(&a, kind, 0).await,
        ("GET", ["contents", kind, id]) => match id.parse::<i64>() {
            Ok(n) => content::post_edit(&a, kind, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["contents", _kind, id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["contents", kind, id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, kind, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["contents", kind, id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, kind, n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["contents", kind, id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, kind, n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["posts", "save"]) => content::post_save(&mut a).await,
        ("POST", ["posts", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["pages", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::post_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 修订历史 ----
        ("GET", ["posts", id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, "post", n).await,
            Err(_) => not_found(&a),
        },
        ("GET", ["pages", id, "revisions"]) => match id.parse::<i64>() {
            Ok(n) => content::post_revisions(&a, "page", n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["posts", id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, "post", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["pages", id, "revisions", rid, "restore"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_restore(&mut a, "page", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["posts", id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, "post", n, r).await,
            _ => not_found(&a),
        },
        ("POST", ["pages", id, "revisions", rid, "delete"]) => match (id.parse::<i64>(), rid.parse::<i64>()) {
            (Ok(n), Ok(r)) => content::revision_delete(&mut a, "page", n, r).await,
            _ => not_found(&a),
        },
        // ---- 分类与标签 ----
        ("GET", ["metas"]) => content::metas_page(&a).await,
        ("POST", ["metas", "save"]) => content::meta_save(&mut a).await,
        ("POST", ["metas", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::meta_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 评论 ----
        ("GET", ["comments"]) => content::comments_page(&a).await,
        ("POST", ["comments", id, "status"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_status(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "edit"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_edit(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["comments", id, "reply"]) => match id.parse::<i64>() {
            Ok(n) => content::comment_reply(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 媒体 ----
        ("GET", ["media"]) => content::media_page(&a).await,
        ("POST", ["media", "upload"]) => content::media_upload(&mut a).await,
        ("POST", ["media", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::media_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["media", id, "meta"]) => match id.parse::<i64>() {
            Ok(n) => content::media_meta_save(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 用户 ----
        ("GET", ["users"]) => content::users_page(&a).await,
        ("GET", ["users", "new"]) => content::user_edit(&a, 0).await,
        ("GET", ["users", id]) => match id.parse::<i64>() {
            Ok(n) => content::user_edit(&a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["users", "save"]) => content::user_save(&mut a).await,
        ("POST", ["users", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => content::user_delete(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        // ---- 主题 ----
        ("GET", ["themes"]) => content::themes_page(&a).await,
        ("POST", ["themes", "upload"]) => content::theme_upload(&mut a).await,
        ("POST", ["themes", slug, "activate"]) => content::theme_activate(&mut a, slug).await,
        ("POST", ["themes", slug, "delete"]) => content::theme_delete(&mut a, slug).await,
        ("GET", ["themes", slug, "files"]) => content::theme_files_page(&a, slug).await,
        ("POST", ["themes", slug, "files", "save"]) => content::theme_files_save(&mut a, slug).await,
        ("GET", ["themes", slug, "settings"]) => content::theme_settings_page(&a, slug).await,
        ("POST", ["themes", slug, "settings", "save"]) => {
            content::theme_settings_save(&mut a, slug).await
        }
        // ---- 插件 ----
        ("GET", ["plugins"]) => content::plugins_page(&a).await,
        ("POST", ["plugins", "upload"]) => content::plugin_upload(&mut a).await,
        ("GET", ["plugins", id]) => content::plugin_detail_page(&a, id).await,
        ("POST", ["plugins", id, "toggle"]) => content::plugin_toggle(&mut a, id).await,
        ("POST", ["plugins", id, "delete"]) => content::plugin_delete(&mut a, id).await,
        ("POST", ["plugins", id, "settings", "save"]) => content::plugin_settings_save(&mut a, id).await,
        // ---- 导航与小工具（合并原「菜单」「小工具」两页；旧地址跳转到新页）----
        ("GET", ["layout"]) => site::layout_page(&a).await,
        ("POST", ["layout", "menu"]) => site::menu_save(&mut a).await,
        ("POST", ["layout", "widgets"]) => site::widgets_save(&mut a).await,
        ("GET", ["menu"]) | ("GET", ["widgets"]) => crate::http_util::redirect("/admin/layout"),
        ("POST", ["menu", "save"]) => site::menu_save(&mut a).await,
        ("POST", ["widgets", "save"]) => site::widgets_save(&mut a).await,
        // ---- 设置 ----
        ("GET", ["options"]) => content::options_page(&a).await,
        ("POST", ["options", "save"]) => content::options_save(&mut a).await,
        // ---- 工具 ----
        ("GET", ["tools"]) => content::tools_page(&a).await,
        ("GET", ["tools", "export"]) => content::tools_export(&a).await,
        ("GET", ["tools", "backup", name]) => content::tools_download(&a, name).await,
        ("POST", ["tools", "backup"]) => content::tools_backup(&mut a).await,
        ("POST", ["tools", "restore"]) => content::tools_restore(&mut a).await,
        ("POST", ["tools", "import"]) => content::tools_import(&mut a).await,
        ("POST", ["tools", "rebuild"]) => content::tools_rebuild(&mut a).await,
        ("POST", ["tools", "flush"]) => content::tools_flush(&mut a).await,
        ("POST", ["tools", "check-update"]) => content::tools_check_update(&mut a).await,
        // ---- 审计 ----
        ("GET", ["audit"]) => audit_page(&a).await,
        // ---- 个人资料 ----
        ("GET", ["profile"]) => profile_page(&a, None, None).await,
        ("POST", ["profile", "save"]) => profile_save(&mut a).await,
        ("POST", ["profile", "password"]) => profile_password(&mut a).await,
        ("POST", ["profile", "tokens", "create"]) => token_create_post(&mut a).await,
        ("POST", ["profile", "tokens", id, "delete"]) => match id.parse::<i64>() {
            Ok(n) => token_revoke_post(&mut a, n).await,
            Err(_) => not_found(&a),
        },
        ("POST", ["profile", "webauthn", "register-begin"]) => webauthn_register_begin(&mut a).await,
        ("POST", ["profile", "webauthn", "register-finish"]) => webauthn_register_finish(&mut a).await,
        ("POST", ["profile", "webauthn", "delete"]) => webauthn_delete_post(&mut a).await,
        ("POST", ["2fa", "enable"]) => twofa_enable_post(&mut a).await,
        ("POST", ["2fa", "confirm"]) => twofa_confirm_post(&mut a).await,
        ("POST", ["2fa", "disable"]) => twofa_disable_post(&mut a).await,
        // ---- 预览 ----
        ("POST", ["preview"]) => preview(&mut a).await,
        _ => not_found(&a),
    }
}

pub(crate) fn not_found(a: &Actx) -> Response {
    a.message_page("页面不存在", "请求的后台页面不存在。")
}

// ---------------------------------------------------------------------------
// 认证
// ---------------------------------------------------------------------------

fn login_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">用户名或密码错误。</p>",
        "2" => "<p class=\"flash err\">失败次数过多，已临时锁定 15 分钟。</p>",
        "3" => "<p class=\"flash err\">表单校验失败，请重试。</p>",
        "4" => "<p class=\"flash err\">服务繁忙，请稍后再试。</p>",
        "5" => "<p class=\"flash err\">登录第二步不可用：本站要求邮箱验证码登录，但未配置 SMTP 或账号未填邮箱。请联系管理员处理。</p>",
        "denied" => {
            let r = a.query.get("r").map(|s| s.as_str()).unwrap_or("").trim().chars().take(100).collect::<String>();
            if r.is_empty() {
                "<p class=\"flash err\">登录被拒绝。</p>"
            } else {
                return login_denied_page(a, &r);
            }
        }
        _ => "",
    };
    let body = format!(
        "{err}<form method=\"post\" action=\"/admin/login\" class=\"form stack\">{csrf}<label>用户名或邮箱<input name=\"username\" autocomplete=\"username\" required autofocus></label><label>密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label><button class=\"btn primary\" type=\"submit\">登录</button></form><p class=\"muted small\"><a href=\"/admin/forgot\">忘记密码？</a> · <a href=\"/admin/webauthn\">用安全密钥登录</a>（无密码，仅已绑定账号）</p>"
    ,
        err = err,
        csrf = a.form_hidden(),
    );
    a.auth_page("登录", &body)
}

/// 签发会话；`stage` = "password"（密码通过后）或 "twofa"（二次验证通过后）。
/// filter.login 可拒绝登录（返回 Err(reason)），拒绝时不写会话；钩子未挂载时行为不变。
async fn issue_session(
    st: &AppState,
    uid: i64,
    ip: &str,
    ua: &str,
    stage: &str,
) -> Result<(String, String), String> {
    if st.plugins.has_hook("filter.login") {
        let u = repo::user_by_id(&st.db, uid).await.ok().flatten();
        let name = u.as_ref().map(|x| x.name.clone()).unwrap_or_default();
        let role = u.as_ref().map(|x| x.role.clone()).unwrap_or_default();
        let twofa = u.as_ref().map(|x| x.totp_enabled != 0).unwrap_or(false);
        let input = json!({
            "user_id": uid, "name": name, "role": role, "ip_prefix": ip,
            "twofa_enabled": twofa, "stage": stage,
        })
        .to_string();
        let out = st.plugins.run_filter("filter.login", &st.db, &input).await;
        if out != input {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
                if v.get("action").and_then(|x| x.as_str()) == Some("deny") {
                    let reason: String = v
                        .get("reason")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(100)
                        .collect();
                    return Err(reason);
                }
            }
        }
    }
    let sid = random_hex(32);
    let id_hash = sha256_hex(sid.as_bytes());
    let ttl_days = st.cfg.security.session_ttl_days.max(1) as i64;
    let expires = now() + ttl_days * 86400;
    let ua_short: String = ua.chars().take(200).collect();
    let _ = repo::session_insert(&st.db, &id_hash, uid, expires, ip, &ua_short).await;
    let cookie = set_cookie(SID_COOKIE, &sid, Some(ttl_days * 86400), true);
    Ok((id_hash, cookie))
}

/// 登录被 filter.login 拒绝时的提示页（错误原因按纯文本转义）。
fn login_denied_page(a: &Actx, reason: &str) -> Response {
    let body = format!(
        "<p class=\"flash err\">登录被拒绝：{}</p><p><a class=\"btn\" href=\"/admin/login\">返回登录</a></p>",
        esc(reason)
    );
    a.auth_page("登录被拒绝", &body)
}

async fn emit_login_failed(a: &Actx, name: &str, reason: &str) {
    if a.st.plugins.has_hook("action.user.login_failed") {
        let ev = json!({"name": name, "ip_prefix": a.ip, "reason": reason});
        a.st.plugins.run_action("action.user.login_failed", &a.st.db, &ev.to_string()).await;
    }
}

async fn emit_user_updated(a: &Actx, uid: i64, changed: &[&str]) {
    if changed.is_empty() || !a.st.plugins.has_hook("action.user.updated") {
        return;
    }
    let ev = json!({"user_id": uid, "changed": changed, "actor_id": a.uid()});
    a.st.plugins.run_action("action.user.updated", &a.st.db, &ev.to_string()).await;
}

/// 求值后台界面类钩子并暂存到 Actx（无对应钩子时零开销直接返回）。
async fn inject_admin_chrome(a: &mut Actx) {
    let st = a.st.clone();
    let has_head = st.plugins.has_hook("filter.admin_head");
    let has_foot = st.plugins.has_hook("filter.admin_footer");
    let has_menu = st.plugins.has_hook("filter.admin_menu");
    if !has_head && !has_foot && !has_menu {
        return;
    }
    let uid = a.uid();
    let role = a.role().to_string();
    if has_head {
        let input = json!({"path": a.path, "user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_head", &st.db, &input).await;
        if let Some(h) = pagella_plugin::filter_field(&out, "html") {
            if h.len() <= 128 * 1024 {
                a.plugin_head = h;
            }
        }
    }
    if has_foot {
        let input = json!({"path": a.path, "user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_footer", &st.db, &input).await;
        if let Some(h) = pagella_plugin::filter_field(&out, "html") {
            if h.len() <= 128 * 1024 {
                a.plugin_footer = h;
            }
        }
    }
    if has_menu {
        let input = json!({"user_id": uid, "role": role}).to_string();
        let out = st.plugins.run_filter("filter.admin_menu", &st.db, &input).await;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
            if let Some(items) = v.get("items").and_then(|x| x.as_array()) {
                let mut list: Vec<(i64, String, String)> = Vec::new();
                for it in items {
                    let label: String = it
                        .get("label")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(20)
                        .collect();
                    let href = it.get("href").and_then(|x| x.as_str()).unwrap_or("");
                    let order = it.get("order").and_then(|x| x.as_i64()).unwrap_or(100);
                    let Some(rest) = href.strip_prefix("/admin/ext/") else { continue };
                    let Some((pid, tail)) = rest.split_once('/') else { continue };
                    if label.is_empty() || !pagella_plugin::is_valid_id(pid) || tail.is_empty() {
                        continue;
                    }
                    if href.chars().any(|c| matches!(c, '"' | '\'' | '<' | '>' | ' ')) {
                        continue;
                    }
                    list.push((order, label, href.to_string()));
                }
                list.sort_by_key(|x| x.0);
                list.truncate(10);
                let mut html = String::new();
                for (_, label, href) in list {
                    html.push_str(&format!("<a href=\"{}\">{}</a>", esc(&href), esc(&label)));
                }
                a.plugin_menu = html;
            }
        }
    }
}

/// 用户名全局维度的登录失败锁定阈值（防多 IP 换着打同一个账号；单 IP 维度仍为 5 次）。
const LOGIN_USER_FAIL_MAX: u32 = 20;

/// 时序抹平时用的固定假口令哈希（审计 #6）：一条合法格式的 Argon2id PHC 串
/// （参数与默认配置同口径：m=65536,t=3,p=4），登录查无此人时拿它走一次 password_verify，
/// 使不存在分支耗时与真实用户密码错分支对齐。假哈希内容不对应任何已知口令，verify 必失败。
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQAAAAAAAAAAA$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";


/// 在全局 argon2 并发上限（`security.argon2_max_concurrency`）内执行一次口令校验/哈希。
/// 拿不到许可立即返回 `None`，由调用方提示「服务繁忙」，避免大量并发登录/改密把 CPU 与内存打爆。
async fn argon2_run<T, F>(st: &AppState, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let Ok(_permit) = st.pw_sem.clone().try_acquire_owned() else {
        return None;
    };
    // 口令校验的 argon2 内存在此阻塞线程上分配（单次可达数十 MB）。
    // 结束时立即在该线程归还页，避免阻塞池线程堆长期滞留大块缓冲。
    tokio::task::spawn_blocking(move || {
        let out = f();
        unsafe { libmimalloc_sys::mi_collect(true) };
        out
    })
    .await
    .ok()
}

async fn login_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/login?e=3");
    }
    let username = form.get("username").map(|s| s.trim().to_string()).unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    if username.is_empty() || password.is_empty() {
        return a.redirect("/admin/login?e=1");
    }
    let uname_lower = username.to_lowercase();
    let key = format!("login:{}:{}", a.ip, uname_lower);
    let user_key = format!("login_user:{}", uname_lower);
    if a.st.login_is_locked(&key) || a.st.login_is_locked_max(&user_key, LOGIN_USER_FAIL_MAX) {
        emit_login_failed(a, &username, "locked").await;
        return a.redirect("/admin/login?e=2");
    }
    if !a.st.rate_limit(&format!("login_ip:{}", a.ip), 30, 900) {
        emit_login_failed(a, &username, "locked").await;
        return a.redirect("/admin/login?e=2");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let user = match repo::user_by_login(&a.st.db, &username).await {
        Ok(Some(u)) => u,
        _ => {
            // 时序抹平（审计 #6）：用户不存在分支也走一次真实 Argon2 verify（固定假哈希），
            // 与「用户存在但密码错」分支耗时对齐，防枚举账号。走同一 argon2_run 闸门；
            // 服务繁忙拿不到许可时同样按不存在处理（不回显差异）。
            let dummy_hash = DUMMY_PASSWORD_HASH.to_string();
            let pw_dummy = password.clone();
            let _ = argon2_run(&a.st, move || password_verify(&dummy_hash, &pw_dummy)).await;
            a.st.login_record_fail(&key);
            a.st.login_record_fail(&user_key);
            let _ = repo::audit(&a.st.db, 0, "login.failed", &username, &a.ip, "用户不存在").await;
            emit_login_failed(a, &username, "bad_password").await;
            return a.redirect("/admin/login?e=1");
        }
    };
    let hash = user.password_hash.clone();
    let pw = password.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.redirect("/admin/login?e=4");
    };
    if !ok {
        let n = a.st.login_record_fail(&key);
        let nu = a.st.login_record_fail(&user_key);
        let _ = repo::audit(&a.st.db, user.id, "login.failed", &username, &a.ip, "密码错误").await;
        if n >= 5 {
            let _ = repo::audit(&a.st.db, user.id, "login.locked", &username, &a.ip, "15 分钟内 5 次失败").await;
            emit_login_failed(a, &user.name, "locked").await;
            return a.redirect("/admin/login?e=2");
        }
        if nu >= LOGIN_USER_FAIL_MAX {
            let _ = repo::audit(&a.st.db, user.id, "login.locked", &username, &a.ip, "15 分钟内多来源累计失败，账号临时锁定").await;
            emit_login_failed(a, &user.name, "locked").await;
            return a.redirect("/admin/login?e=2");
        }
        emit_login_failed(a, &user.name, "bad_password").await;
        return a.redirect("/admin/login?e=1");
    }
    if user.activated == 0 || user.role == "visitor" {
        let _ = repo::audit(&a.st.db, user.id, "login.failed", &username, &a.ip, "账号未激活或无后台权限").await;
        emit_login_failed(a, &user.name, "denied").await;
        return a.redirect("/admin/login?e=1");
    }
    a.st.login_clear(&key);
    a.st.login_clear(&user_key);
    if user.totp_enabled != 0 {
        let ticket = make_2fa_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(TWOFA_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/2fa");
    }
    if crate::webauthn::user_has_credentials(&a.st, user.id).await {
        // 已绑定安全密钥：先做 WebAuthn 第二步（页面 /admin/webauthn 经 JS 取挑战）。
        // 用独立 cookie（WA_COOKIE）+ 专用票据（webauthn: 前缀）记住“密码已通过”的 uid（5 分钟），
        // 与 TOTP/邮箱验证码票据载荷隔离、不可互相冒充。
        let ticket = make_webauthn_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(crate::webauthn::WA_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/webauthn");
    }
    if a.st.cfg.security.login_email_code {
        // 邮箱验证码第二步：密码已通过。失败关闭——邮箱为空或 SMTP 未配置直接拒绝，
        // 不降级为仅密码登录，也不把验证码显示在页面上（那等于没有第二步）。
        let mail_ok = !user.mail.trim().is_empty()
            && user.mail.contains('@')
            && !a.st.cfg.mail.smtp_host.trim().is_empty();
        if !mail_ok {
            let _ = repo::audit(&a.st.db, user.id, "login.failed", &user.name, &a.ip, "邮箱验证码不可用（邮箱为空或 SMTP 未配置）").await;
            emit_login_failed(a, &user.name, "email_code_unavailable").await;
            return a.redirect("/admin/login?e=5");
        }
        // 重发冷却：60 秒内只允许签发一次（以现有记录的签发时间为准），防邮件轰炸。
        let (limited, code) = {
            let t = now();
            let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
            let limited = g
                .pending_email_codes
                .get(&user.id)
                .map(|(_, issued, _, _)| t - *issued < 60)
                .unwrap_or(false);
            if limited {
                (true, String::new())
            } else {
                let b = random_bytes(4);
                let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) % 1_000_000;
                let code = format!("{n:06}");
                let hash = email_code_hash(&a.st.cfg.security.secret_key, user.id, &code);
                g.pending_email_codes.insert(user.id, (hash, t, t + 600, 0));
                (false, code)
            }
        };
        if limited {
            return a.redirect("/admin/email-code?e=2");
        }
        let site_name = a.st.site_opts().get_or("site_name", "Pagella");
        let subject = format!("[{site_name}] 登录验证码");
        let body_text = format!(
            "你好 {}：\n\n你的登录验证码是：{code}\n\n10 分钟内有效。如非本人操作，请立即修改密码并检查账号安全。\n",
            user.name
        );
        if let Err(e) = pagella_core::mail::send(&a.st.cfg.mail, &user.mail, &subject, &body_text).await {
            a.st.mem.lock().unwrap_or_else(|e| e.into_inner()).pending_email_codes.remove(&user.id);
            tracing::warn!("发送登录验证码失败：{e}");
            let _ = repo::audit(&a.st.db, user.id, "login.failed", &user.name, &a.ip, "邮箱验证码发送失败").await;
            emit_login_failed(a, &user.name, "email_code_send_failed").await;
            return a.redirect("/admin/login?e=5");
        }
        let _ = repo::audit(&a.st.db, user.id, "login.email_code_issued", &user.name, &a.ip, "已发送邮箱验证码").await;
        let ticket = make_email_code_ticket(&a.st.cfg.security.secret_key, user.id, now());
        a.set_cookies.push(set_cookie(EMAIL_CODE_COOKIE, &ticket, Some(300), true));
        return a.redirect("/admin/email-code");
    }
    let (_id_hash, cookie) = match issue_session(&a.st, user.id, &a.ip, &ua, "password").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, user.id, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    let _ = repo::user_touch_login(&a.st.db, user.id).await;
    a.audit("login.success", &user.name, "密码登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": user.id, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

fn twofa_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = if e == "1" {
        "<p class=\"flash err\">验证码不正确或已过期。</p>"
    } else {
        ""
    };
    let body = format!(
        "{err}<p class=\"muted\">请输入身份验证器里的 6 位动态码，或任一恢复码。</p><form method=\"post\" action=\"/admin/2fa\" class=\"form stack\">{csrf}<label>验证码<input name=\"code\" autocomplete=\"one-time-code\" required autofocus></label><button class=\"btn primary\" type=\"submit\">验证</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("两步验证", &body)
}

async fn twofa_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/2fa?e=1");
    }
    let Some(ticket) = cookie_value(&a.headers, TWOFA_COOKIE) else {
        return a.redirect("/admin/login");
    };
    let Some(uid) = verify_2fa_ticket(&a.st.cfg.security.secret_key, &ticket, now()) else {
        return a.redirect("/admin/login");
    };
    if !a.st.rate_limit(&format!("2fa:{uid}"), 10, 900) {
        return a.redirect("/admin/login?e=2");
    }
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.redirect("/admin/login");
    };
    let code = form.get("code").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut ok = false;
    let mut totp_hit_step: Option<i64> = None;
    if code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) {
        // 审计 #6：先解密库内 secret（v1 加密/旧明文双兼容），命中步号后原子认领防重放；
        // 认领失败（影响 0 行）同验证码二次提交，按失败处理。
        let master = a.st.cfg.security.secret_key.as_bytes();
        if let Some(plain) = totp_secret_decrypt(master, &user.totp_secret) {
            if let Some(secret_bytes) = base32_decode(&plain) {
                if let Some(step) = totp_verify_step(&secret_bytes, &code, now()) {
                    if repo::totp_claim_step(&a.st.db, uid, step).await.unwrap_or(false) {
                        ok = true;
                        totp_hit_step = Some(step);
                        // 惰性升级：旧明文验证成功后改写为 v1 加密格式（一个版本窗口）。
                        if totp_secret_needs_upgrade(&user.totp_secret) {
                            let _ = repo::totp_secret_upgrade(&a.st.db, master, uid, &plain).await;
                        }
                    }
                }
            }
        }
        let _ = totp_hit_step;
    } else if code.len() >= 6 {
        let h = sha256_hex(code.to_uppercase().as_bytes());
        ok = repo::recovery_code_consume(&a.st.db, uid, &h).await.unwrap_or(false);
    }
    if !ok {
        let _ = repo::audit(&a.st.db, uid, "login.failed", &user.name, &a.ip, "2FA 验证失败").await;
        emit_login_failed(a, &user.name, "twofa_failed").await;
        return a.redirect("/admin/2fa?e=1");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "twofa").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, uid, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    a.set_cookies.push(clear_cookie(TWOFA_COOKIE));
    let _ = repo::user_touch_login(&a.st.db, uid).await;
    let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "2FA 登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

fn email_code_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">验证码不正确或已过期。</p>",
        "2" => "<p class=\"flash err\">验证码发送太频繁，请等待 60 秒后再重新登录获取新码。</p>",
        _ => "",
    };
    let body = format!(
        "{err}<p class=\"muted\">验证码已发送到你的邮箱，10 分钟内有效。请输入邮件中的 6 位验证码。</p><form method=\"post\" action=\"/admin/email-code\" class=\"form stack\">{csrf}<label>验证码<input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required autofocus></label><button class=\"btn primary\" type=\"submit\">验证并登录</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("邮箱验证码", &body)
}

async fn email_code_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/email-code?e=1");
    }
    let Some(ticket) = cookie_value(&a.headers, EMAIL_CODE_COOKIE) else {
        return a.redirect("/admin/login");
    };
    let Some(uid) = verify_email_code_ticket(&a.st.cfg.security.secret_key, &ticket, now()) else {
        return a.redirect("/admin/login");
    };
    if !a.st.rate_limit(&format!("email-code:{uid}"), 10, 900) {
        return a.redirect("/admin/login?e=2");
    }
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.redirect("/admin/login");
    };
    if user.activated == 0 || user.role == "visitor" || user.totp_enabled != 0 {
        return a.redirect("/admin/login");
    }
    let code = form.get("code").map(|s| s.trim().to_string()).unwrap_or_default();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return a.redirect("/admin/email-code?e=1");
    }
    let expect = email_code_hash(&a.st.cfg.security.secret_key, uid, &code);
    // 在锁内完成比对、计数与作废：错满 5 次烧毁本码；对则一次性移除（防重放）。
    let outcome = {
        let t = now();
        let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.pending_email_codes.get_mut(&uid) {
            None => 0u8, // 无待验证记录（已过期被清理/未签发）
            Some((hash, _, exp, tries)) => {
                if *exp <= t {
                    g.pending_email_codes.remove(&uid);
                    0
                } else if constant_time_eq(hash.as_bytes(), expect.as_bytes()) {
                    g.pending_email_codes.remove(&uid);
                    2 // 成功（用后即焚后置位在锁外处理，见下方 remove 幂等）
                } else {
                    *tries += 1;
                    if *tries >= 5 {
                        g.pending_email_codes.remove(&uid);
                        0
                    } else {
                        1
                    }
                }
            }
        }
    };
    if outcome != 2 {
        let _ = repo::audit(&a.st.db, uid, "login.failed", &user.name, &a.ip, "邮箱验证码验证失败").await;
        emit_login_failed(a, &user.name, "email_code_failed").await;
        return a.redirect("/admin/email-code?e=1");
    }
    let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "email_code").await {
        Ok(v) => v,
        Err(reason) => {
            let _ = repo::audit(&a.st.db, uid, "login.denied", &user.name, &a.ip, &reason).await;
            emit_login_failed(a, &user.name, "denied").await;
            let qs = encode_query(&[("e", "denied"), ("r", &reason)]);
            return a.redirect(&format!("/admin/login?{qs}"));
        }
    };
    a.set_cookies.push(cookie);
    a.set_cookies.push(clear_cookie(EMAIL_CODE_COOKIE));
    let _ = repo::user_touch_login(&a.st.db, uid).await;
    let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "邮箱验证码登录").await;
    a.st
        .plugins
        .run_action(
            "action.user.login",
            &a.st.db,
            &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
        )
        .await;
    a.redirect("/admin")
}

async fn logout(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.html(StatusCode::FORBIDDEN, auth_layout(&a.nonce, "CSRF 校验失败", "<p>请返回重试。</p>"));
    }
    if let Some(h) = &a.sid_hash {
        let _ = repo::session_delete(&a.st.db, h).await;
    }
    let uid = a.uid();
    if uid > 0 && a.st.plugins.has_hook("action.user.logout") {
        a.st.plugins
            .run_action("action.user.logout", &a.st.db, &json!({"user_id": uid}).to_string())
            .await;
    }
    a.set_cookies.push(clear_cookie(SID_COOKIE));
    a.redirect("/admin/login?m=loggedout")
}

fn forgot_page(a: &Actx) -> Response {
    let sent = a.query.get("m").map(|s| s.as_str()) == Some("sent");
    let msg = if sent {
        "<p class=\"flash\">如果该邮箱存在，重置说明已生成。</p>"
    } else {
        ""
    };
    let body = format!(
        "{msg}<form method=\"post\" action=\"/admin/forgot\" class=\"form stack\">{csrf}<label>账号邮箱<input type=\"email\" name=\"email\" required autofocus></label><button class=\"btn primary\" type=\"submit\">发送重置链接</button></form><p class=\"muted small\"><a href=\"/admin/login\">返回登录</a></p>",
        csrf = a.form_hidden()
    );
    a.auth_page("忘记密码", &body)
}

async fn forgot_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/forgot");
    }
    if !a.st.rate_limit(&format!("forgot:{}", a.ip), 3, 3600) {
        return a.html(
            StatusCode::TOO_MANY_REQUESTS,
            auth_layout(&a.nonce, "请求过于频繁", "<p class=\"flash err\">每小时最多 3 次找回请求，请稍后再试。</p>"),
        );
    }
    let email = form.get("email").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut link_html = String::new();
    if let Ok(Some(user)) = repo::user_by_login(&a.st.db, &email).await {
        if user.activated != 0 {
            let token = make_reset_token(&a.st.cfg.security.secret_key, user.id, &user.password_hash, now());
            let site = a.st.site_opts();
            let base = site.get_or("site_url", &a.st.cfg.server.public_url).trim_end_matches('/').to_string();
            let link = format!(
                "{base}/admin/reset?uid={}&token={}",
                user.id,
                percent_encoding::utf8_percent_encode(&token, percent_encoding::NON_ALPHANUMERIC)
            );
            if a.st.cfg.mail.smtp_host.trim().is_empty() || user.mail.trim().is_empty() {
                // 未配置 SMTP 或用户没有邮箱：直接把链接显示出来（仅自建/开发环境合适），便于无邮件通道时完成重置
                link_html = format!(
                    "<div class=\"card\"><p class=\"muted\">站点尚未配置 SMTP 邮件服务（或该账号未填邮箱），以下为重置链接（30 分钟内有效）：</p><p class=\"code-line break\"><a href=\"{l}\">{l}</a></p></div>",
                    l = esc(&link)
                );
            } else {
                // 0.8.1：配置了 SMTP 时发重置邮件（标题带站点名，正文含 30 分钟有效的重置链接）
                let subject = format!("[{site_name}] 重置密码", site_name = site.get_or("site_name", "Pagella"));
                let mail_body = format!(
                    "你好 {name}：\n\n请在 30 分钟内打开以下链接重置密码：\n{link}\n\n如非本人操作，请忽略此邮件。\n",
                    name = user.name,
                    link = link
                );
                if let Err(e) = pagella_core::mail::send(&a.st.cfg.mail, &user.mail, &subject, &mail_body).await {
                    tracing::warn!("发送重置密码邮件失败：{e}");
                    link_html = format!(
                        "<div class=\"card\"><p class=\"muted\">重置邮件发送失败（{err}），以下为重置链接（30 分钟内有效）：</p><p class=\"code-line break\"><a href=\"{l}\">{l}</a></p></div>",
                        err = esc(&e),
                        l = esc(&link)
                    );
                }
            }
        }
    }
    if !link_html.is_empty() {
        let body = format!("{link_html}<p><a class=\"btn\" href=\"/admin/login\">返回登录</a></p>");
        return a.auth_page("重置链接", &body);
    }
    a.redirect("/admin/forgot?m=sent")
}

fn reset_page(a: &Actx) -> Response {
    let uid = a.query.get("uid").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let token = a.query.get("token").cloned().unwrap_or_default();
    let user = futures_block_user(&a.st, uid);
    let _ = user;
    let body = if uid <= 0 || token.is_empty() {
        "<p class=\"flash err\">重置链接不完整。</p>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"/admin/reset\" class=\"form stack\">{csrf}<input type=\"hidden\" name=\"uid\" value=\"{uid}\"><input type=\"hidden\" name=\"token\" value=\"{tok}\"><label>新密码（至少 10 位，不在弱口令表中）<input type=\"password\" name=\"password\" autocomplete=\"new-password\" minlength=\"10\" required autofocus></label><label>确认新密码<input type=\"password\" name=\"password2\" autocomplete=\"new-password\" minlength=\"10\" required></label><button class=\"btn primary\" type=\"submit\">重置密码</button></form>",
            csrf = a.form_hidden(),
            uid = uid,
            tok = esc(&token)
        )
    };
    a.auth_page("重置密码", &body)
}

/// 同步读取用户（供页面渲染时校验 token 绑定）；在 async 上下文里用 block_in_place 兜底。
fn futures_block_user(st: &AppState, uid: i64) -> Option<User> {
    if uid <= 0 {
        return None;
    }
    let db = st.db.clone();
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move { repo::user_by_id(&db, uid).await.ok().flatten() })
    })
}

async fn reset_submit(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return a.redirect("/admin/login?e=3");
    }
    let uid = form.get("uid").and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    let token = form.get("token").cloned().unwrap_or_default();
    let pw = form.get("password").cloned().unwrap_or_default();
    let pw2 = form.get("password2").cloned().unwrap_or_default();
    let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
        return a.auth_page("重置密码", "<p class=\"flash err\">链接无效或已过期。</p>");
    };
    if verify_reset_token(&a.st.cfg.security.secret_key, &token, &user.password_hash, now()).is_none() {
        return a.auth_page("重置密码", "<p class=\"flash err\">链接无效或已过期，请重新申请。</p>");
    }
    if pw != pw2 {
        return a.auth_page("重置密码", "<p class=\"flash err\">两次输入的密码不一致。</p>");
    }
    if pw.len() < 10 || password_is_weak(&pw) {
        return a.auth_page("重置密码", "<p class=\"flash err\">密码至少 10 位，且不能是常见弱口令。</p>");
    }
    let sec = a.st.cfg.security.clone();
    let pwc = pw.clone();
    let Some(hashed) = argon2_run(&a.st, move || {
        password_hash(&pwc, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    else {
        return a.auth_page("重置密码", "<p class=\"flash err\">服务繁忙，请稍后再试。</p>");
    };
    let hash = match hashed {
        Ok(h) => h,
        Err(_) => return a.auth_page("重置密码", "<p class=\"flash err\">服务器内部错误。</p>"),
    };
    let _ = repo::user_set_password(&a.st.db, uid, &hash).await;
    let _ = repo::session_delete_user(&a.st.db, uid, None).await;
    let _ = repo::audit(&a.st.db, uid, "user.password", &user.name, &a.ip, "通过重置链接修改").await;
    a.redirect("/admin/login?m=reset_ok")
}

// ---------------------------------------------------------------------------
// 仪表盘
// ---------------------------------------------------------------------------

async fn dashboard(a: &Actx) -> Response {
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

// ---------------------------------------------------------------------------
// 审计
// ---------------------------------------------------------------------------

async fn audit_page(a: &Actx) -> Response {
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

// ---------------------------------------------------------------------------
// 个人资料与 2FA
// ---------------------------------------------------------------------------

async fn profile_page(a: &Actx, recovery: Option<&[String]>, new_token: Option<&str>) -> Response {
    let Some(user) = a.user() else {
        return a.redirect("/admin/login");
    };
    let rec_html = match recovery {
        Some(codes) => format!(
            "<div class=\"card warn\"><p class=\"eyebrow\">安全提醒</p><h2>恢复码（只显示这一次）</h2><p>请立即离线保存，每个恢复码只能使用一次：</p><pre class=\"codes\">{}</pre></div>",
            esc(&codes.join("\n"))
        ),
        None => String::new(),
    };
    let pending = a
        .st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .get(&user.id)
        .cloned();
    let totp_html = if user.totp_enabled != 0 {
        format!(
            "<p class=\"flash ok\">已启用。</p><form method=\"post\" action=\"/admin/2fa/disable\" class=\"inline-form\">{}{}<label>当前密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label><button class=\"btn danger\" type=\"submit\">停用两步验证</button></form>",
            a.form_hidden(),
            ""
        )
    } else if let Some(secret) = pending {
        let site = a.st.site_opts();
        let issuer = site.get_or("site_name", "Pagella");
        let url = totp_otpauth_url(&secret, &issuer, &user.mail);
        format!(
            "<p class=\"lead\">在身份验证器里添加以下密钥（或手动输入），然后填入 6 位验证码完成绑定：</p><p class=\"code-line break\">密钥：<code>{}</code></p><p class=\"code-line break\">otpauth：<code>{}</code></p><form method=\"post\" action=\"/admin/2fa/confirm\" class=\"inline-form\">{}<input type=\"hidden\" name=\"secret\" value=\"{}\"><label>6 位验证码<input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required></label><button class=\"btn primary\" type=\"submit\">确认启用</button></form>",
            esc(&secret),
            esc(&url),
            a.form_hidden(),
            esc(&secret)
        )
    } else {
        format!(
            "<p class=\"lead\">未启用。启用后登录需输入身份验证器动态码，并会生成 10 个一次性恢复码。</p><form method=\"post\" action=\"/admin/2fa/enable\" class=\"inline-form\">{}<label>当前密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label><button class=\"btn\" type=\"submit\">开始启用</button></form>",
            a.form_hidden()
        )
    };
    let wa_html = crate::webauthn::profile_section(a, user.id).await;
    let tz = a.tz();
    // ---- API 令牌 ----
    let new_token_html = match new_token {
        Some(tok) => {
            let base = a
                .st
                .site_opts()
                .get_or("site_url", &a.st.cfg.server.public_url)
                .trim_end_matches('/')
                .to_string();
            format!(
                "<div class=\"card warn\"><p class=\"eyebrow\">安全提醒</p><h2>新令牌（只显示这一次）</h2><p>请立刻复制保存；离开本页后无法再次查看明文，只能撤销后重建。</p><pre class=\"codes\">{}</pre><p class=\"muted small\">使用示例：</p><pre class=\"codes\">curl -H \"Authorization: Bearer {}\" {}/api/v1/me</pre></div>",
                esc(tok),
                esc(tok),
                esc(&base)
            )
        }
        None => String::new(),
    };
    let tokens = repo::api_token_list(&a.st.db, user.id).await.unwrap_or_default();
    let mut token_rows = String::new();
    let mut token_forms = String::new();
    for t in &tokens {
        let exp_text = if t.expires_at == 0 {
            "永不过期".to_string()
        } else if t.expires_at <= now() {
            format!("已过期 {}", fmt_dt(t.expires_at, &tz, "%Y-%m-%d %H:%M"))
        } else {
            fmt_dt(t.expires_at, &tz, "%Y-%m-%d %H:%M")
        };
        token_rows.push_str(&format!(
            "<tr><td class=\"mono\">{prefix}</td><td>{name}</td><td class=\"col-date\">{created}</td><td class=\"col-date\">{used}</td><td><span class=\"badge\">{exp}</span></td><td class=\"ops\"><button class=\"btn btn--ghost btn--sm\" type=\"submit\" form=\"tk-{id}\" data-confirm=\"确认撤销令牌 {prefix}？使用它的请求会立即失败。\">撤销</button></td></tr>",
            prefix = esc(&t.prefix),
            name = esc(&t.name),
            created = esc(&fmt_dt(t.created_at, &tz, "%Y-%m-%d %H:%M")),
            used = if t.last_used_at > 0 {
                esc(&fmt_dt(t.last_used_at, &tz, "%Y-%m-%d %H:%M"))
            } else {
                "从未使用".to_string()
            },
            exp = esc(&exp_text),
            id = t.id,
        ));
        token_forms.push_str(&format!(
            "<form id=\"tk-{id}\" method=\"post\" action=\"/admin/profile/tokens/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = t.id,
            csrf = a.form_hidden(),
        ));
    }
    if tokens.is_empty() {
        token_rows.push_str("<tr><td colspan=\"6\" class=\"empty-cell\">还没有令牌。JSON 接口（/api/v1）需要通过令牌认证。</td></tr>");
    }
    let tokens_html = format!(
        "{new_token_html}<p class=\"lead\">用于脚本或外部程序调用 JSON 接口（<code>/api/v1</code>）。令牌等同你的账号权限，库里只存哈希、明文只在创建时显示一次；可随时撤销，也可设置有效期。请求头：<code>Authorization: Bearer pgl_…</code>。每人最多 50 个。</p><div class=\"token-create\"><p class=\"ttl\">创建新令牌</p><form method=\"post\" action=\"/admin/profile/tokens/create\" class=\"form\">{csrf}<div class=\"field-grid field-grid--3\"><label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" maxlength=\"64\" placeholder=\"例如：备份脚本\" required></label><label class=\"field\"><span class=\"fl\">有效期（天，0 为永不过期）</span><input type=\"number\" name=\"days\" min=\"0\" max=\"36500\" value=\"0\"></label><label class=\"field\"><span class=\"fl\">当前密码</span><input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label></div><div class=\"form-actions\"><button class=\"btn primary\" type=\"submit\">创建令牌</button></div></form></div><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>前缀</th><th>名称</th><th>创建时间</th><th>最后使用</th><th>过期时间</th><th></th></tr></thead><tbody>{rows}</tbody></table></div></div>{forms}",
        new_token_html = new_token_html,
        csrf = a.form_hidden(),
        rows = token_rows,
        forms = token_forms,
    );
    let display_name = if user.screen_name.trim().is_empty() {
        user.name.clone()
    } else {
        user.screen_name.clone()
    };
    let url_text = if user.url.trim().is_empty() {
        "—".to_string()
    } else {
        esc(&user.url)
    };
    let body = format!(
        concat!(
            "{rec_html}<div class=\"set-layout\"><div class=\"set-main\">",
            "<section class=\"sec\" id=\"sec-basic\" aria-labelledby=\"h-basic\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-basic\"><span class=\"sec-no\">01</span>基本资料</h2>",
            "<p class=\"sec-desc\">用于后台显示与文章署名；登录名与角色不可在此修改。</p></div></div>",
            "<form method=\"post\" action=\"/admin/profile/save\" class=\"form\">{csrf}",
            "<div class=\"field-grid\">",
            "<label class=\"field\"><span class=\"fl\">登录名</span><input value=\"{name}\" disabled></label>",
            "<label class=\"field\"><span class=\"fl\">显示名</span><input name=\"screen_name\" value=\"{sn}\"></label>",
            "<label class=\"field\"><span class=\"fl\">邮箱</span><input type=\"email\" name=\"mail\" value=\"{mail}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">个人网址</span><input name=\"url\" value=\"{url}\" placeholder=\"https://\"></label>",
            "<label class=\"field\"><span class=\"fl\">时区（IANA）</span><input name=\"timezone\" value=\"{utz}\" placeholder=\"Asia/Shanghai\"></label>",
            "<label class=\"field\"><span class=\"fl\">角色</span><input value=\"{role}\" disabled></label>",
            "</div><div class=\"form-actions\"><button class=\"btn primary\" type=\"submit\">保存资料</button></div></form></section>",
            "<section class=\"sec\" id=\"sec-password\" aria-labelledby=\"h-password\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-password\"><span class=\"sec-no\">02</span>修改密码</h2>",
            "<p class=\"sec-desc\">其他设备上的会话会被注销，需用新密码重新登录。</p></div></div>",
            "<form method=\"post\" action=\"/admin/profile/password\" class=\"form\">{csrf}",
            "<div class=\"field-grid\">",
            "<label class=\"field\"><span class=\"fl\">当前密码</span><input type=\"password\" name=\"old\" autocomplete=\"current-password\" required></label>",
            "<label class=\"field\"><span class=\"fl\">新密码（至少 10 位）</span><input type=\"password\" name=\"new\" autocomplete=\"new-password\" minlength=\"10\" required></label>",
            "<label class=\"field\"><span class=\"fl\">确认新密码</span><input type=\"password\" name=\"new2\" autocomplete=\"new-password\" minlength=\"10\" required></label>",
            "</div><div class=\"form-actions\"><button class=\"btn\" type=\"submit\">修改密码</button></div></form></section>",
            "<section class=\"sec\" id=\"sec-2fa\" aria-labelledby=\"h-2fa\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-2fa\"><span class=\"sec-no\">03</span>两步验证（TOTP）</h2><p class=\"sec-desc\">{email_code_hint}</p></div></div>",
            "{totp_html}</section>",
            "<section class=\"sec\" id=\"sec-webauthn\" aria-labelledby=\"h-webauthn\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-webauthn\"><span class=\"sec-no\">03.5</span>安全密钥（WebAuthn）</h2></div></div>",
            "{wa_html}</section>",
            "<section class=\"sec\" id=\"sec-tokens\" aria-labelledby=\"h-tokens\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-tokens\"><span class=\"sec-no\">04</span>API 令牌</h2></div></div>",
            "{tokens_html}</section>",
            "</div>",
            "<aside class=\"set-rail\">",
            "<div class=\"rail-box who-card\"><span class=\"seal seal--lg\" aria-hidden=\"true\">纸</span>",
            "<p class=\"who-name\">{display_name}</p><p class=\"who-login mono\">登录名 {name}</p>",
            "<p class=\"who-role\"><span class=\"tag\">{role}</span></p>",
            "<dl class=\"kv\"><dt>邮箱</dt><dd>{mail}</dd><dt>个人网址</dt><dd>{url_text}</dd><dt>时区</dt><dd>{utz}</dd><dt>站点时区</dt><dd>{tz}</dd></dl>",
            "<form method=\"post\" action=\"/admin/logout\">{csrf}<button class=\"btn ghost sm\" type=\"submit\">退出登录</button></form></div>",
            "<div class=\"rail-box\"><p class=\"rail-label\">本页目录</p>",
            "<nav class=\"set-nav\" aria-label=\"本页目录\"><a href=\"#sec-basic\"><span>01</span>基本资料</a><a href=\"#sec-password\"><span>02</span>修改密码</a><a href=\"#sec-2fa\"><span>03</span>两步验证</a><a href=\"#sec-webauthn\"><span>03.5</span>安全密钥</a><a href=\"#sec-tokens\"><span>04</span>API 令牌</a></nav>",
            "<p class=\"rail-tip\">令牌明文只在创建时显示一次；无法查看时请撤销后重建。</p></div>",
            "</aside></div>",
        ),
        rec_html = rec_html,
        csrf = a.form_hidden(),
        name = esc(&user.name),
        display_name = esc(&display_name),
        sn = esc(&user.screen_name),
        mail = esc(&user.mail),
        url = esc(&user.url),
        url_text = url_text,
        utz = esc(&user.timezone),
        role = esc(&user.role),
        totp_html = totp_html,
        wa_html = wa_html,
        email_code_hint = if a.st.cfg.security.login_email_code {
            if user.totp_enabled != 0 {
                "本站已开启邮箱验证码登录，但你已启用 TOTP，登录时优先使用 TOTP。"
            } else {
                "本站已开启邮箱验证码登录：密码通过后会向你的邮箱发送 6 位验证码（10 分钟有效）。"
            }
        } else {
            "邮箱验证码登录未开启（config.security.login_email_code=false）：未启用 TOTP 时仅需密码登录。"
        },
        tokens_html = tokens_html,
        tz = esc(&tz),
    );
    a.admin_page("个人资料", "profile", &body)
}
async fn profile_save(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let screen_name = a.f(&form, "screen_name").trim().to_string();
    let mail = a.f(&form, "mail").trim().to_string();
    let url = a.f(&form, "url").trim().to_string();
    let timezone = a.f(&form, "timezone").trim().to_string();
    if mail.is_empty() || !mail.contains('@') {
        return a.message_page("保存失败", "邮箱格式不正确。");
    }
    let timezone = if timezone.is_empty() {
        a.tz()
    } else if tz_parse(&timezone).is_ok() {
        timezone
    } else {
        return a.message_page("保存失败", "时区非法：需要 IANA 名称，如 Asia/Shanghai。");
    };
    let mut changed: Vec<&str> = Vec::new();
    if mail != user.mail {
        changed.push("email");
    }
    if screen_name != user.screen_name || url != user.url || timezone != user.timezone {
        changed.push("profile");
    }
    let _ = repo::user_update(&a.st.db, user.id, &screen_name, &mail, &url, &timezone, &user.role).await;
    emit_user_updated(a, user.id, &changed).await;
    a.audit("user.update", &user.name, "修改个人资料").await;
    a.redirect("/admin/profile?m=saved")
}

async fn profile_password(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let old = a.f(&form, "old");
    let new = a.f(&form, "new");
    let new2 = a.f(&form, "new2");
    let hash = user.password_hash.clone();
    let oldc = old.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &oldc)).await else {
        return a.message_page("修改失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("修改失败", "当前密码不正确。");
    }
    if new != new2 {
        return a.message_page("修改失败", "两次输入的新密码不一致。");
    }
    if new.len() < 10 || password_is_weak(&new) || new == user.name || new == old {
        return a.message_page("修改失败", "新密码至少 10 位、不能是弱口令、不能与登录名或旧密码相同。");
    }
    let sec = a.st.cfg.security.clone();
    let newc = new.clone();
    let Some(hashed) = argon2_run(&a.st, move || {
        password_hash(&newc, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    else {
        return a.message_page("修改失败", "服务繁忙，请稍后再试。");
    };
    let Ok(new_hash) = hashed else {
        return a.message_page("修改失败", "服务器内部错误。");
    };
    let _ = repo::user_set_password(&a.st.db, user.id, &new_hash).await;
    if let Some(h) = &a.sid_hash {
        let _ = repo::session_delete_user(&a.st.db, user.id, Some(h)).await;
    }
    emit_user_updated(a, user.id, &["password"]).await;
    a.audit("user.password", &user.name, "自行修改密码").await;
    a.redirect("/admin/profile?m=saved")
}


// ---------------------------------------------------------------------------
// WebAuthn（安全密钥）：注册 / 删除 / 登录第二步
// ---------------------------------------------------------------------------
// 命名空间 /admin/webauthn*；核心逻辑在 crate::webauthn（RP 构造、校验、落库）。
// 注册与删除需已登录会话 + CSRF（dispatch 已对非认证 POST 统一校验）。
// 登录第二步走独立 cookie（WA_COOKIE）绑定 uid，挑战状态只在进程内存。

fn wa_json_resp(a: &Actx, status: StatusCode, v: &serde_json::Value) -> Response {
    a.with_cookies(json_response(status, v))
}

fn wa_err(a: &Actx, status: StatusCode, msg: &str) -> Response {
    wa_json_resp(a, status, &json!({"error": msg, "ok": false}))
}

async fn webauthn_register_begin(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "未登录");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return wa_err(a, StatusCode::SERVICE_UNAVAILABLE, "服务繁忙，请稍后再试");
    };
    if !ok {
        return wa_err(a, StatusCode::FORBIDDEN, "密码不正确");
    }
    match crate::webauthn::register_begin(a, user.id).await {
        Ok(v) => wa_json_resp(a, StatusCode::OK, &v),
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

async fn webauthn_register_finish(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "未登录");
    };
    let form = a.form();
    let label = a.f(&form, "label");
    let raw = a.f(&form, "credential");
    let cred: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return wa_err(a, StatusCode::BAD_REQUEST, &format!("凭据 JSON 解析失败：{e}")),
    };
    match crate::webauthn::register_finish(a, user.id, &label, &cred).await {
        Ok(cid) => {
            a.audit("user.webauthn.register", &user.name, &format!("cred={cid}")).await;
            wa_json_resp(a, StatusCode::OK, &json!({"ok": true, "cred_id": cid}))
        }
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

async fn webauthn_delete_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let id = a.f(&form, "id").parse::<i64>().unwrap_or(0);
    if id > 0 && crate::webauthn::delete_credential(a, user.id, id).await {
        a.audit("user.webauthn.delete", &user.name, &format!("cred_row={id}")).await;
    }
    a.redirect("/admin/profile#sec-webauthn")
}

fn webauthn_login_page(a: &Actx) -> Response {
    let e = a.query.get("e").map(|s| s.as_str()).unwrap_or("");
    let err = match e {
        "1" => "<p class=\"flash err\">安全密钥验证失败或已过期，请确认密钥与账号匹配后重试。</p>",
        _ => "",
    };
    let body = format!(
        concat!(
            "{err}<p class=\"muted\">请触碰你的安全密钥（YubiKey）或使用指纹 / 面容。若浏览器没有弹出，请确认已在个人资料页绑定过安全密钥，并使用 https 站点地址访问。</p>",
            "<form id=\"wa-login-form\" class=\"form stack\" method=\"post\" action=\"/admin/webauthn/finish\">",
            "{csrf}",
            "<button class=\"btn primary\" type=\"submit\" id=\"wa-login-btn\">使用安全密钥登录</button></form>",
            "<p class=\"muted small\" id=\"wa-login-msg\" role=\"status\"></p>",
            "<p class=\"muted small\"><a href=\"/admin/login\">返回密码登录</a></p>",
            "<script nonce=\"{nonce}\">",
            "document.getElementById('wa-login-form').addEventListener('submit', async (ev) => {{",
            "  ev.preventDefault();",
            "  const msg = document.getElementById('wa-login-msg'); const btn = document.getElementById('wa-login-btn');",
            "  msg.textContent = '正在调起安全密钥…'; btn.disabled = true;",
            "  try {{",
            "    const r = await fetch('/admin/webauthn/begin'); const opts = await r.json();",
            "    if (!r.ok) throw new Error(opts.error || '获取挑战失败');",
            "    const b64d2 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(s.length / 4) * 4, '=')), (c) => c.charCodeAt(0));",
            "    const b64e2 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/[+]/g, '-').replace(/[/]/g, '_').replace(/=+$/, '');",
            "    if (opts.challenge) opts.challenge = b64d2(opts.challenge);",
            "    (opts.allowCredentials || []).forEach((c) => {{ if (c.id) c.id = b64d2(c.id); }});",
            "    const assertion = await navigator.credentials.get({{publicKey: opts}});",
            "    const assertionJson = {{ id: assertion.id, rawId: b64e2(assertion.rawId), type: assertion.type, response: {{ authenticatorData: b64e2(assertion.response.authenticatorData), clientDataJSON: b64e2(assertion.response.clientDataJSON), signature: b64e2(assertion.response.signature), userHandle: assertion.response.userHandle ? b64e2(assertion.response.userHandle) : null }} }};",
            "    const fd = new FormData(ev.target); fd.set('assertion', JSON.stringify(assertionJson));",
            "    const rf = await fetch('/admin/webauthn/finish', {{method:'POST', body: fd}});",
            "    const out = await rf.json().catch(() => ({{}}));",
            "    if (rf.redirected) {{ location.href = rf.url; return; }}",
            "    if (!rf.ok) throw new Error(out.error || '验证失败');",
            "    location.href = '/admin';",
            "  }} catch (err2) {{ msg.textContent = '验证失败：' + err2.message; btn.disabled = false; }}",
            "}});",
            "</script>",
        ),
        err = err,
        csrf = a.form_hidden(),
        nonce = a.nonce,
    );
    a.auth_page("安全密钥登录", &body)
}

fn wa_bound_uid(a: &Actx) -> Option<i64> {
    let ticket = cookie_value(&a.headers, crate::webauthn::WA_COOKIE)?;
    verify_webauthn_ticket(&a.st.cfg.security.secret_key, &ticket, now())
}

async fn webauthn_login_begin(a: &mut Actx) -> Response {
    // 绑定 uid 来自密码通过后签发的 WA_COOKIE；无票据则按“无密码直接登录”处理：
    // 当前版本要求先有票据（即先输密码），未绑定者返回明确错误，避免枚举。
    let Some(uid) = wa_bound_uid(a) else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "请先用密码登录，再验证安全密钥；或在个人资料页绑定安全密钥");
    };
    if !a.st.rate_limit(&format!("wa-login:{uid}"), 10, 900) {
        return wa_err(a, StatusCode::TOO_MANY_REQUESTS, "尝试过于频繁，请稍后再试");
    }
    match crate::webauthn::auth_begin(a, Some(uid)).await {
        Ok((v, sid)) => {
            a.set_cookies.push(set_cookie(crate::webauthn::WA_COOKIE, &sid, Some(300), true));
            wa_json_resp(a, StatusCode::OK, &v)
        }
        Err(e) => wa_err(a, StatusCode::BAD_REQUEST, &e),
    }
}

async fn webauthn_login_finish(a: &mut Actx) -> Response {
    let form = a.form();
    if !a.verify_post_csrf(&form) {
        return wa_err(a, StatusCode::FORBIDDEN, "表单校验失败，请返回并刷新页面后重试");
    }
    let Some(sid) = cookie_value(&a.headers, crate::webauthn::WA_COOKIE) else {
        return wa_err(a, StatusCode::UNAUTHORIZED, "安全密钥验证已过期，请重新登录");
    };
    let raw = a.f(&form, "assertion");
    let assertion: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return wa_err(a, StatusCode::BAD_REQUEST, &format!("断言 JSON 解析失败：{e}")),
    };
    match crate::webauthn::auth_finish(a, &sid, &assertion).await {
        Ok((uid, _row_id)) => {
            let Some(user) = repo::user_by_id(&a.st.db, uid).await.ok().flatten() else {
                return wa_err(a, StatusCode::UNAUTHORIZED, "账号不存在");
            };
            if user.activated == 0 || user.role == "visitor" {
                return wa_err(a, StatusCode::FORBIDDEN, "账号未激活或无后台权限");
            }
            let ua = a.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let (_h, cookie) = match issue_session(&a.st, uid, &a.ip, &ua, "webauthn").await {
                Ok(v) => v,
                Err(reason) => return wa_err(a, StatusCode::FORBIDDEN, &reason),
            };
            a.set_cookies.push(cookie);
            a.set_cookies.push(clear_cookie(crate::webauthn::WA_COOKIE));
            let _ = repo::user_touch_login(&a.st.db, uid).await;
            let _ = repo::audit(&a.st.db, uid, "login.success", &user.name, &a.ip, "安全密钥登录").await;
            a.st.plugins
                .run_action(
                    "action.user.login",
                    &a.st.db,
                    &json!({"user_id": uid, "name": user.name, "ip_prefix": a.ip}).to_string(),
                )
                .await;
            // fetch 跟随重定向后页面 JS 跳 /admin；此处给 JSON 兜底。
            wa_json_resp(a, StatusCode::OK, &json!({"ok": true, "redirect": "/admin"}))
        }
        Err(e) => {
            let _ = repo::audit(&a.st.db, 0, "login.failed", "webauthn", &a.ip, &e).await;
            wa_err(a, StatusCode::UNAUTHORIZED, &e)
        }
    }
}

async fn twofa_enable_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("操作失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("操作失败", "密码不正确。");
    }
    let secret = totp_new_secret();
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .insert(user.id, secret);
    a.redirect("/admin/profile")
}

async fn twofa_confirm_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let code = a.f(&form, "code");
    let pending = a
        .st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .get(&user.id)
        .cloned();
    let Some(secret) = pending else {
        return a.message_page("操作失败", "没有待确认的 2FA 绑定，请重新开始。");
    };
    if !totp_verify(&secret, code.trim(), now()) {
        return a.message_page("操作失败", "验证码不正确，请检查身份验证器时间后重试。");
    }
    let _ = repo::user_set_totp_encrypted(&a.st.db, a.st.cfg.security.secret_key.as_bytes(), user.id, &secret, true).await;
    let mut codes: Vec<String> = Vec::new();
    let mut hashes: Vec<String> = Vec::new();
    for _ in 0..10 {
        let c = random_hex(5).to_uppercase();
        hashes.push(sha256_hex(c.as_bytes()));
        codes.push(c);
    }
    let _ = repo::recovery_codes_replace(&a.st.db, user.id, &hashes).await;
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .remove(&user.id);
    emit_user_updated(a, user.id, &["twofa"]).await;
    a.audit("user.2fa.enable", &user.name, "启用 TOTP").await;
    // 重新读取用户后展示恢复码
    let fresh = repo::user_by_id(&a.st.db, user.id).await.ok().flatten();
    let mut a2 = Actx {
        st: a.st.clone(),
        method: a.method.clone(),
        path: a.path.clone(),
        rest: a.rest.clone(),
        query: a.query.clone(),
        headers: a.headers.clone(),
        body: a.body.clone(),
        nonce: a.nonce.clone(),
        ip: a.ip.clone(),
        user: fresh,
        sid_hash: a.sid_hash.clone(),
        csrf: a.csrf.clone(),
        csrf_cookie: a.csrf_cookie.clone(),
        set_cookies: std::mem::take(&mut a.set_cookies),
        plugin_head: a.plugin_head.clone(),
        plugin_footer: a.plugin_footer.clone(),
        plugin_menu: a.plugin_menu.clone(),
    };
    let resp = profile_page(&a2, Some(&codes), None).await;
    a.set_cookies = std::mem::take(&mut a2.set_cookies);
    resp
}

async fn token_create_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let name = a.f(&form, "name").trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return a.message_page("创建失败", "令牌名称不能为空，且不超过 64 个字符。");
    }
    let days_txt = a.f(&form, "days");
    let days_txt = days_txt.trim();
    let days: i64 = if days_txt.is_empty() {
        0
    } else {
        match days_txt.parse::<i64>() {
            Ok(d) => d,
            Err(_) => return a.message_page("创建失败", "有效期天数必须是整数（0 表示永不过期）。"),
        }
    };
    if !(0..=36500).contains(&days) {
        return a.message_page("创建失败", "有效期天数须在 0–36500 之间（0 表示永不过期）。");
    }
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("创建失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("创建失败", "当前密码不正确。");
    }
    if repo::api_token_count(&a.st.db, user.id).await.unwrap_or(0) >= 50 {
        return a.message_page("创建失败", "每人最多 50 个令牌，请先撤销不用的令牌。");
    }
    let secret = random_hex(32);
    let token = format!("pgl_{secret}");
    let prefix = format!("pgl_{}", &secret[..8]);
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at = if days > 0 { now() + days * 86400 } else { 0 };
    if let Err(e) = repo::api_token_create(&a.st.db, user.id, &name, &prefix, &token_hash, expires_at).await {
        return a.message_page("创建失败", &format!("写入数据库失败：{e}"));
    }
    a.audit("token.create", &name, &format!("prefix={prefix} expires_at={expires_at}")).await;
    // 重新读取用户后只展示一次明文
    let fresh = repo::user_by_id(&a.st.db, user.id).await.ok().flatten();
    let mut a2 = Actx {
        st: a.st.clone(),
        method: a.method.clone(),
        path: a.path.clone(),
        rest: a.rest.clone(),
        query: a.query.clone(),
        headers: a.headers.clone(),
        body: a.body.clone(),
        nonce: a.nonce.clone(),
        ip: a.ip.clone(),
        user: fresh,
        sid_hash: a.sid_hash.clone(),
        csrf: a.csrf.clone(),
        csrf_cookie: a.csrf_cookie.clone(),
        set_cookies: std::mem::take(&mut a.set_cookies),
        plugin_head: a.plugin_head.clone(),
        plugin_footer: a.plugin_footer.clone(),
        plugin_menu: a.plugin_menu.clone(),
    };
    let resp = profile_page(&a2, None, Some(&token)).await;
    a.set_cookies = std::mem::take(&mut a2.set_cookies);
    resp
}

async fn token_revoke_post(a: &mut Actx, id: i64) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    match repo::api_token_delete(&a.st.db, id, user.id).await {
        Ok(true) => {
            a.audit("token.revoke", &format!("id={id}"), &format!("user={}", user.name)).await;
            a.redirect("/admin/profile?m=token_revoked")
        }
        Ok(false) => a.message_page("撤销失败", "找不到该令牌，或它不属于当前账号。"),
        Err(e) => a.message_page("撤销失败", &format!("{e}")),
    }
}

async fn twofa_disable_post(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let pw = a.f(&form, "password");
    let hash = user.password_hash.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &pw)).await else {
        return a.message_page("操作失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("操作失败", "密码不正确。");
    }
    let _ = repo::user_set_totp(&a.st.db, user.id, "", false).await;
    let _ = repo::recovery_codes_replace(&a.st.db, user.id, &[]).await;
    emit_user_updated(a, user.id, &["twofa"]).await;
    a.audit("user.2fa.disable", &user.name, "停用 TOTP").await;
    a.redirect("/admin/profile?m=disabled")
}

// ---------------------------------------------------------------------------
// 预览（§12）：Markdown → 清洗后的 HTML 片段
// ---------------------------------------------------------------------------

async fn preview(a: &mut Actx) -> Response {
    let form = a.form();
    let text = a.f(&form, "text");
    let r = pagella_render::render_markdown(&text);
    let content_arg = json!({"post_id": 0, "html": r.html}).to_string();
    let content_out = a.st.plugins.run_filter("filter.content", &a.st.db, &content_arg).await;
    // 预览同样二次清洗（审计 #6）：filter.content 输出经 sanitize 再回显。
    let html = pagella_render::sanitize(&pagella_plugin::filter_field(&content_out, "html")
        .unwrap_or_else(|| r.html.clone()));
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("content-security-policy", csp_with_nonce(&a.nonce))
        .body(Body::from(html))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

/// multipart 解析结果。
pub(crate) struct MpPart {
    pub name: String,
    pub filename: Option<String>,
    pub data: Vec<u8>,
}

/// 最小 multipart/form-data 解析（浏览器与 curl 的标准形态）。
pub(crate) fn parse_multipart(headers: &HeaderMap, body: &[u8]) -> Result<Vec<MpPart>, String> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let Some(pos) = ct.find("boundary=") else {
        return Err("缺少 multipart boundary".to_string());
    };
    let boundary = ct[pos + 9..].trim().trim_matches('"').to_string();
    if boundary.is_empty() {
        return Err("multipart boundary 为空".to_string());
    }
    let delim = format!("--{boundary}");
    let mut parts: Vec<MpPart> = Vec::new();
    // 以字节查找分隔
    let find = |hay: &[u8], needle: &[u8], from: usize| -> Option<usize> {
        if from > hay.len() || needle.is_empty() {
            return None;
        }
        hay[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let db = delim.as_bytes();
    let mut idx = match find(body, db, 0) {
        Some(i) => i + db.len(),
        None => return Err("multipart 格式错误".to_string()),
    };
    loop {
        if body[idx..].starts_with(b"--") {
            break;
        }
        if body[idx..].starts_with(b"\r\n") {
            idx += 2;
        }
        let Some(next) = find(body, db, idx) else { break };
        let mut chunk = &body[idx..next];
        if chunk.ends_with(b"\r\n") {
            chunk = &chunk[..chunk.len() - 2];
        }
        // 头与内容分隔
        let hdr_end = find(chunk, b"\r\n\r\n", 0);
        let (hdr_bytes, data) = match hdr_end {
            Some(h) => (&chunk[..h], chunk[h + 4..].to_vec()),
            None => (&chunk[..0], chunk.to_vec()),
        };
        let hdr = String::from_utf8_lossy(hdr_bytes).to_string();
        let mut name = String::new();
        let mut filename = None;
        for line in hdr.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                for seg in line.split(';') {
                    let seg = seg.trim();
                    if let Some(v) = seg.strip_prefix("name=") {
                        name = v.trim_matches('"').to_string();
                    } else if let Some(v) = seg.strip_prefix("filename=") {
                        filename = Some(v.trim_matches('"').to_string());
                    }
                }
            }
        }
        if !name.is_empty() {
            parts.push(MpPart {
                name,
                filename,
                data,
            });
        }
        idx = next + db.len();
        if idx >= body.len() {
            break;
        }
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dummy_hash_is_wellformed_and_rejects() {
        // 审计 #6 时序抹平：假哈希必须是合法 PHC 串（verify 走完整 Argon2 计算而非解析失败短路），
        // 且对任意口令都判失败。
        assert!(DUMMY_PASSWORD_HASH.starts_with("$argon2id$v=19$"));
        assert!(!password_verify(DUMMY_PASSWORD_HASH, "anything-123"));
        assert!(!password_verify(DUMMY_PASSWORD_HASH, ""));
    }

    #[test]
    fn multipart_parser_extracts_file() {
        let boundary = "XBOUND";
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nhello\r\n").as_bytes());
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes());
        body.extend_from_slice(&[1u8, 2, 3, 4]);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}").parse().unwrap());
        let parts = parse_multipart(&h, &body).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "title");
        assert_eq!(parts[0].data, b"hello");
        assert_eq!(parts[1].filename.as_deref(), Some("a.png"));
        assert_eq!(parts[1].data, vec![1u8, 2, 3, 4]);
    }

    #[test]
    fn permission_matrix() {
        assert!(can("admin", "options"));
        assert!(can("editor", "comments"));
        assert!(!can("editor", "users"));
        assert!(can("author", "posts"));
        assert!(!can("author", "metas"));
        assert!(!can("visitor", "dashboard"));
    }

    #[test]
    fn datetime_local_roundtrip() {
        let ts = parse_datetime_local("2026-03-08T12:00", "Asia/Shanghai").unwrap();
        assert_eq!(fmt_dt(ts, "Asia/Shanghai", "%Y-%m-%dT%H:%M"), "2026-03-08T12:00");
        assert!(parse_datetime_local("bad", "Asia/Shanghai").is_none());
    }
}
