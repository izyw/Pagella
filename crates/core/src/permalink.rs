//! 永久链接：自由模板（`permalink_pattern`）与单篇自定义链接（`contents.url_path`）的校验、归一化与渲染。

use chrono_tz::Tz;

use crate::util::fmt_local;

/// 模板可用变量。
pub const PATTERN_VARS: &[&str] = &["slug", "id", "year", "month", "day", "category"];

/// 常见模板示例（后台设置页 datalist 与文档共用）。
pub const PATTERN_PRESETS: &[&str] = &[
    "/{slug}/",
    "/archives/{id}/",
    "/archives/{id}/{slug}/",
    "/{year}/{month}/{slug}/",
    "/{year}/{month}/{day}/{slug}/",
    "/{category}/{slug}.html",
    "/{year}/{month}/{slug}.html",
];

/// 系统保留的首段前缀：模板与自定义链接都不能使用，避免与内置路由抢占。
const RESERVED_FIRST: &[&str] = &[
    "admin",
    "assets",
    "media",
    "static",
    "category",
    "tag",
    "archives",
    "page",
    "search",
    "feed",
    "atom",
    "comment",
    "healthz",
    "__404",
    "well-known",
];

/// 兼容旧版的两种 `/archives/` 模板（路由层有对应的 PostById 分支）。
const LEGACY_ARCHIVE_PATTERNS: &[&str] = &["/archives/{id}/", "/archives/{id}/{slug}/"];

fn check_template_segment(seg: &str, has_ident: &mut bool) -> Result<(), String> {
    let mut rest = seg;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('{') {
            let Some(close) = stripped.find('}') else {
                return Err("模板里的 { 没有闭合".into());
            };
            let name = &stripped[..close];
            if !PATTERN_VARS.contains(&name) {
                return Err(format!(
                    "未知变量 {{{name}}}；可用变量：{{slug}} {{id}} {{year}} {{month}} {{day}} {{category}}"
                ));
            }
            if name == "slug" || name == "id" {
                *has_ident = true;
            }
            rest = &stripped[close + 1..];
        } else {
            let ch = rest.chars().next().unwrap();
            if ch == '}' {
                return Err("模板里有多余的 }".into());
            }
            if !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')) {
                return Err(format!("模板里不允许字符 {ch:?}（只能用字母、数字、- _ . 与变量）"));
            }
            rest = &rest[ch.len_utf8()..];
        }
    }
    Ok(())
}

/// 校验并归一化永久链接模板（文章用）。
/// 合法形态：目录式（以 `/` 结尾）或文件式（以 `.html` 结尾）。返回归一化后的模板。
pub fn validate_permalink_pattern(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("永久链接模板不能为空".into());
    }
    if raw.chars().count() > 120 {
        return Err("永久链接模板不能超过 120 个字符".into());
    }
    let mut p = raw.to_string();
    if !p.starts_with('/') {
        p.insert(0, '/');
    }
    if p.contains("//") {
        return Err("模板里不能出现连续的 //".into());
    }
    if p.chars().any(|c| c == '?' || c == '#' || c.is_whitespace()) {
        return Err("模板不能包含空白、? 或 #".into());
    }
    let file_mode = if p.ends_with('/') {
        false
    } else if p.to_ascii_lowercase().ends_with(".html") {
        true
    } else {
        return Err(
            "模板须以 / 结尾（目录式）或以 .html 结尾（文件式），例如 /{year}/{month}/{slug}/ 或 /{category}/{slug}.html"
                .into(),
        );
    };
    let body = if file_mode { p.trim_start_matches('/') } else { p.trim_matches('/') };
    if body.is_empty() {
        return Err("模板不能只有 /".into());
    }
    let mut has_ident = false;
    for seg in body.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("模板路径段不合法（不允许空段、. 或 ..）".into());
        }
        check_template_segment(seg, &mut has_ident)?;
    }
    if !has_ident {
        return Err("模板至少需要包含 {slug} 或 {id}，否则不同内容会撞到同一个链接".into());
    }
    let first = body.split('/').next().unwrap_or("");
    let legacy = LEGACY_ARCHIVE_PATTERNS.contains(&p.as_str());
    if !legacy && (RESERVED_FIRST.contains(&first) || first == "sitemap.xml" || first == "robots.txt") {
        return Err(format!("以 /{first}/ 开头的模板由系统路由占用，请换一个前缀"));
    }
    Ok(p)
}

/// 校验并归一化单篇自定义链接。空输入返回 `Ok("")`（表示按站内模板自动生成）。
pub fn validate_custom_url_path(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.chars().count() > 200 {
        return Err("自定义链接不能超过 200 个字符".into());
    }
    if raw.chars().any(|c| c == '?' || c == '#' || c.is_whitespace()) {
        return Err("自定义链接不能包含空白、? 或 #".into());
    }
    let mut p = raw.to_string();
    if !p.starts_with('/') {
        p.insert(0, '/');
    }
    if p.contains("//") {
        return Err("自定义链接不能出现连续的 //".into());
    }
    if !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '/')) {
        return Err("自定义链接只能包含字母、数字与 - _ . ~ /".into());
    }
    if p.split('/').any(|s| s == "." || s == "..") {
        return Err("自定义链接不能包含 . 或 .. 路径段".into());
    }
    let trimmed = p.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or("");
    if last.is_empty() {
        return Err("自定义链接不能指向站点根目录 /".into());
    }
    if last.contains('.') {
        if p.ends_with('/') {
            return Err("带后缀的文件式链接末尾不能加 /".into());
        }
        let low = last.to_ascii_lowercase();
        if !low.ends_with(".html") && !low.ends_with(".htm") {
            return Err("文件式自定义链接只支持 .html 或 .htm 后缀".into());
        }
    } else if !p.ends_with('/') {
        p.push('/');
    }
    let first = p.trim_start_matches('/').split('/').next().unwrap_or("");
    if RESERVED_FIRST.contains(&first) || first == "sitemap.xml" || first == "robots.txt" {
        return Err(format!("以 /{first} 开头的路径由系统占用，请换一个前缀"));
    }
    Ok(p)
}

/// 单篇内容的链接输入字段（`Content` 与轻量行结构共用）。
pub struct LinkSpec<'a> {
    pub id: i64,
    pub r#type: &'a str,
    pub slug: &'a str,
    pub url_path: &'a str,
    pub created_at: i64,
}

/// 渲染永久链接模板（不做校验，调用方应先通过 `validate_permalink_pattern`）。
pub fn render_permalink_pattern(pattern: &str, spec: &LinkSpec<'_>, tz: Tz, category_slug: &str) -> String {
    let y = fmt_local(spec.created_at, tz, "%Y");
    let m = fmt_local(spec.created_at, tz, "%m");
    let d = fmt_local(spec.created_at, tz, "%d");
    let cat = {
        let c = category_slug.trim().trim_matches('/');
        if c.is_empty() {
            "uncategorized"
        } else {
            c
        }
    };
    pattern
        .replace("{slug}", spec.slug.trim_matches('/'))
        .replace("{id}", &spec.id.to_string())
        .replace("{year}", &y)
        .replace("{month}", &m)
        .replace("{day}", &d)
        .replace("{category}", cat)
}

/// 内容的有效访问路径：自定义链接优先；页面固定 `/{slug}/`；文章按模板渲染（模板非法时退回 `/{slug}/`）。
pub fn permalink(spec: &LinkSpec<'_>, pattern: &str, tz: Tz, category_slug: &str) -> String {
    let custom = spec.url_path.trim();
    if !custom.is_empty() {
        return custom.to_string();
    }
    if spec.r#type == "page" {
        return format!("/{}/", spec.slug.trim_matches('/'));
    }
    let pat = match validate_permalink_pattern(pattern) {
        Ok(p) => p,
        Err(_) => "/{slug}/".to_string(),
    };
    render_permalink_pattern(&pat, spec, tz, category_slug)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn pattern_validation_accepts_and_rejects() {
        assert_eq!(validate_permalink_pattern("/{slug}/").unwrap(), "/{slug}/");
        assert_eq!(
            validate_permalink_pattern("/{year}/{month}/{slug}/").unwrap(),
            "/{year}/{month}/{slug}/"
        );
        assert_eq!(
            validate_permalink_pattern("/{category}/{slug}.html").unwrap(),
            "/{category}/{slug}.html"
        );
        assert_eq!(validate_permalink_pattern("posts/{id}/").unwrap(), "/posts/{id}/");
        assert_eq!(validate_permalink_pattern("/archives/{id}/").unwrap(), "/archives/{id}/");
        assert_eq!(
            validate_permalink_pattern("/archives/{id}/{slug}/").unwrap(),
            "/archives/{id}/{slug}/"
        );
        assert!(validate_permalink_pattern("").is_err());
        assert!(validate_permalink_pattern("/{year}/{month}/").is_err(), "缺少唯一标识");
        assert!(validate_permalink_pattern("/{year}/{slug}.php").is_err(), "非法后缀");
        assert!(validate_permalink_pattern("/{nope}/{slug}/").is_err(), "未知变量");
        assert!(validate_permalink_pattern("/admin/{slug}/").is_err(), "保留前缀");
        assert!(validate_permalink_pattern("/archives/{year}/{slug}/").is_err(), "archives 只允许旧版两种模板");
        assert!(validate_permalink_pattern("/{slug}//").is_err());
        assert!(validate_permalink_pattern("/a/../{slug}/").is_err());
    }

    #[test]
    fn custom_url_validation_normalizes() {
        assert_eq!(validate_custom_url_path("").unwrap(), "");
        assert_eq!(validate_custom_url_path("notes/hello").unwrap(), "/notes/hello/");
        assert_eq!(validate_custom_url_path("/notes/hello.html").unwrap(), "/notes/hello.html");
        assert_eq!(validate_custom_url_path("/notes/hello/").unwrap(), "/notes/hello/");
        assert!(validate_custom_url_path("/notes/hello.html/").is_err());
        assert!(validate_custom_url_path("/notes/hello.txt").is_err());
        assert!(validate_custom_url_path("/notes/a?b=1").is_err());
        assert!(validate_custom_url_path("/admin/x/").is_err());
        assert!(validate_custom_url_path("/category/x/").is_err());
        assert!(validate_custom_url_path("/").is_err());
        assert!(validate_custom_url_path("/a/../b/").is_err());
        assert!(validate_custom_url_path("/中文/").is_err());
    }

    #[test]
    fn pattern_renders_date_category_html() {
        let tz = chrono_tz::Asia::Shanghai;
        let ts = tz.with_ymd_and_hms(2026, 3, 7, 8, 0, 0).unwrap().timestamp();
        let spec = LinkSpec { id: 42, r#type: "post", slug: "hello", url_path: "", created_at: ts };
        assert_eq!(
            permalink(&spec, "/{year}/{month}/{slug}/", tz, ""),
            "/2026/03/hello/"
        );
        assert_eq!(
            permalink(&spec, "/{year}/{month}/{day}/{slug}/", tz, ""),
            "/2026/03/07/hello/"
        );
        assert_eq!(
            permalink(&spec, "/{category}/{slug}.html", tz, "tech"),
            "/tech/hello.html"
        );
        assert_eq!(
            permalink(&spec, "/{category}/{slug}.html", tz, ""),
            "/uncategorized/hello.html"
        );
        assert_eq!(permalink(&spec, "/archives/{id}/", tz, ""), "/archives/42/");
        assert_eq!(
            permalink(&spec, "/{slug}/", tz, "tech"),
            "/hello/"
        );
        let page = LinkSpec { id: 7, r#type: "page", slug: "about", url_path: "", created_at: ts };
        assert_eq!(permalink(&page, "/{year}/{month}/{slug}/", tz, ""), "/about/");
        let custom = LinkSpec { id: 7, r#type: "post", slug: "about", url_path: "/go/about.html", created_at: ts };
        assert_eq!(permalink(&custom, "/{slug}/", tz, ""), "/go/about.html");
    }
}
