//! 内置原生插件 `comment-guard`：评论广告过滤（对标 WordPress 的 Akismet / SmartSpam）。
//!
//! 默认不启用（options 中无 `plugin.comment-guard.enabled` 记录即为停用），在后台「插件」页
//! 手动启用并配置规则；启用后挂载 `filter.comment`（评论提交前整条判定）与 `admin.page`
//! （后台扩展页 /admin/ext/comment-guard/ 的拦截统计）。
//!
//! 判定规则（任一命中即处理，按顺序）：
//! 1. 正文链接数超过 `max_links`；
//! 2. 正文链接 / 网址栏 / 正文裸域名命中 `blocked_domains` 黑名单域名；
//! 3. 正文 / 昵称 / 网址含 `keywords` 关键词（全角折半角、去零宽字符、忽略大小写、去空格标点后匹配）；
//! 4. 正文（及可选昵称+网址）含 11 位大陆手机号；
//! 5. 灌水：同一字符连续重复 6 次及以上。
//!
//! 命中后按设置 `action`（reject / review）返回：`reject` 拒绝提交（评论者收到 400 与原因，
//! 不入库）；`review` 转入待审。统计用 `kv_incr` 原子自增（并发不丢计数）；最近 20 条被拦
//! 记录存 `recent`（仅用于后台展示，极高并发下可能少记一条，不影响拦截与计数）。

use serde_json::{json, Value};

use pagella_core::util::{fmt_local, now, take_chars, tz_parse};
use pagella_plugin_sdk as sdk;
use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};

pub const RECENT_KEY: &str = "recent";
pub const RECENT_MAX: usize = 20;
pub const STAT_BLOCKED: &str = "stat:blocked";
pub const STAT_REVIEW: &str = "stat:review";

/// 解析后的插件设置。
#[derive(Debug, Clone, PartialEq)]
pub struct GuardSettings {
    /// `reject`（直接拒绝）或 `review`（转入待审）。
    pub action: String,
    /// 单条评论允许的最大链接数（0–100，默认 1）。
    pub max_links: i64,
    pub keywords: Vec<String>,
    pub blocked_domains: Vec<String>,
    /// 是否把昵称与网址栏也纳入关键词/域名/手机号检查（默认开）。
    pub check_author: bool,
}

impl GuardSettings {
    pub fn from_getter(get: &dyn Fn(&str) -> String) -> Self {
        let act = get("action").trim().to_ascii_lowercase();
        let action = if act == "review" { "review" } else { "reject" }.to_string();
        let max_links = parse_int(&get("max_links"), 1, 0, 100);
        let keywords = parse_list(&get("keywords"));
        let blocked_domains = parse_list(&get("blocked_domains"))
            .into_iter()
            .map(|d| d.trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        let check_author = parse_bool(&get("check_author"));
        GuardSettings { action, max_links, keywords, blocked_domains, check_author }
    }
}

fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{feff}')
}

/// 全角 ASCII 折半角、全角空格折普通空格（对应 Python 的 NFKC 常用部分）。
fn fold_char(c: char) -> char {
    if ('\u{ff01}'..='\u{ff5e}').contains(&c) {
        char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
    } else if c == '\u{3000}' {
        ' '
    } else {
        c
    }
}

/// 归一：去零宽字符、全角折半角、转小写。
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_zero_width(c) {
            continue;
        }
        let c = fold_char(c);
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
    out
}

/// 去空格、标点与符号，只留 `[0-9a-z]` 与 CJK 基本区（识别「加 微 信」「加-微-信」这类变体）。
pub fn compact(s: &str) -> String {
    norm(s)
        .chars()
        .filter(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || ('\u{4e00}'..='\u{9fff}').contains(c))
        .collect()
}

/// 拆分 textarea / 文本设置：支持换行、英文逗号、中文逗号、顿号、分号；忽略 # 开头的注释行。
pub fn parse_list(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    for part in raw.split(|c: char| matches!(c, '\n' | '\r' | ',' | '，' | '、' | ';' | '；')) {
        let s = part.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        items.push(s.to_string());
    }
    items
}

fn parse_int(raw: &str, default: i64, lo: i64, hi: i64) -> i64 {
    match raw.trim().parse::<i64>() {
        Ok(n) => n.clamp(lo, hi),
        Err(_) => default,
    }
}

fn parse_bool(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn is_link_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '，' | '。' | '；' | '、' | '）' | '】')
}

/// 按 Python 版同样的语义找出正文中的链接（`http://`、`https://`、`www.` 开头，到空白或中文标点为止）。
fn find_links(lower: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let chars: Vec<(usize, char)> = lower.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let start = chars[i].0;
        let rest = &lower[start..];
        let plen = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else if rest.starts_with("www.") {
            4
        } else {
            0
        };
        if plen == 0 {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && chars[j].0 < start + plen {
            j += 1;
        }
        let mut stop_at = lower.len();
        while j < chars.len() {
            let (idx, c) = chars[j];
            if is_link_stop(c) {
                stop_at = idx;
                break;
            }
            j += 1;
        }
        if stop_at > start + plen {
            out.push(lower[start..stop_at].to_string());
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

/// 从链接或网址栏取主机名：去协议与 `www.`，截到 `/?#:` 或空白之前，转小写。
fn host_of(u: &str) -> Option<String> {
    let s = u.trim();
    let lower = s.to_ascii_lowercase();
    let after_scheme = if lower.starts_with("https://") {
        &s[8..]
    } else if lower.starts_with("http://") {
        &s[7..]
    } else {
        s
    };
    let after_www = if after_scheme.to_ascii_lowercase().starts_with("www.") {
        &after_scheme[4..]
    } else {
        after_scheme
    };
    let end = after_www
        .find(|c: char| matches!(c, '/' | '?' | '#' | ':') || c.is_whitespace())
        .unwrap_or(after_www.len());
    let host = &after_www[..end];
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// 正文中裸域名（不带 http:// 的 `t.cn/abc`）按词边界匹配。
fn contains_bare_domain(lower_text: &str, domain: &str) -> bool {
    if domain.is_empty() {
        return false;
    }
    let mut from = 0usize;
    while let Some(pos) = lower_text[from..].find(domain) {
        let abs = from + pos;
        let prev = lower_text[..abs].chars().next_back();
        let next = lower_text[abs + domain.len()..].chars().next();
        let prev_ok = match prev {
            None => true,
            Some(c) => !(c.is_ascii_alphanumeric() || c == '.' || c == '-'),
        };
        let next_ok = match next {
            None => true,
            Some(c) => !(c.is_ascii_alphanumeric() || c == '-'),
        };
        if prev_ok && next_ok {
            return true;
        }
        from = abs + domain.len().max(1);
        if from >= lower_text.len() {
            break;
        }
    }
    false
}

/// 是否含疑似手机号：独立数字串恰好 11 位、以 1 开头、第二位 3–9。
fn has_phone(lower: &str) -> bool {
    let mut run: Vec<u8> = Vec::new();
    for c in lower.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            run.push(c as u8);
        } else {
            if run.len() == 11 && run[0] == b'1' && (b'3'..=b'9').contains(&run[1]) {
                return true;
            }
            run.clear();
        }
    }
    false
}

/// 灌水：同一字符连续重复 6 次及以上，返回该字符。
fn flood_char(text: &str) -> Option<char> {
    let mut prev: Option<char> = None;
    let mut run = 0usize;
    for c in text.chars() {
        if prev == Some(c) {
            run += 1;
        } else {
            prev = Some(c);
            run = 1;
        }
        if run >= 6 {
            return Some(c);
        }
    }
    None
}

/// 五条规则判定：命中返回中文原因，未命中返回 None。
pub fn rule_hit(text: &str, author: &str, url: &str, cfg: &GuardSettings) -> Option<String> {
    let act = norm(text);
    let cm_text = compact(text);
    let cm_author = if cfg.check_author { compact(author) } else { String::new() };

    // 1) 链接数量
    let links = find_links(&act);
    if links.len() as i64 > cfg.max_links {
        return Some(format!("评论含 {} 个链接，超过上限 {}", links.len(), cfg.max_links));
    }

    // 2) 黑名单域名（正文链接 + 网址栏 + 正文裸域名）
    if !cfg.blocked_domains.is_empty() {
        let mut candidates: Vec<String> = Vec::new();
        for u in &links {
            if let Some(h) = host_of(u) {
                candidates.push(h);
            }
        }
        if cfg.check_author && !url.trim().is_empty() {
            if let Some(h) = host_of(url) {
                candidates.push(h);
            }
        }
        for host in &candidates {
            for d in &cfg.blocked_domains {
                if host == d || host.ends_with(&format!(".{d}")) {
                    return Some(format!("含黑名单域名 {d}"));
                }
            }
        }
        for d in &cfg.blocked_domains {
            if contains_bare_domain(&act, d) {
                return Some(format!("含黑名单域名 {d}"));
            }
        }
    }

    // 3) 关键词（正文 + 可选昵称 + 可选网址栏）
    let mut haystacks: Vec<String> = vec![cm_text];
    if cfg.check_author {
        haystacks.push(cm_author);
        if !url.trim().is_empty() {
            haystacks.push(compact(url));
        }
    }
    for kw in &cfg.keywords {
        let ck = compact(kw);
        if ck.is_empty() {
            continue;
        }
        if haystacks.iter().any(|h| h.contains(&ck)) {
            return Some(format!("含广告关键词「{kw}」"));
        }
    }

    // 4) 疑似手机号
    if has_phone(&act) || (cfg.check_author && has_phone(&norm(&format!("{author} {url}")))) {
        return Some("含疑似手机号".to_string());
    }

    // 5) 灌水
    if let Some(c) = flood_char(text) {
        return Some(format!("疑似灌水（字符「{c}」连续重复）"));
    }

    None
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#x27;"),
            _ => o.push(c),
        }
    }
    o
}

/// 按站点时区格式化当前时间（YYYY-MM-DD HH:MM:SS）；时区缺失/非法时退回 UTC。
fn local_now(host: &dyn HostApi) -> String {
    let site: Value = serde_json::from_str(&host.site_info()).unwrap_or(Value::Null);
    let tz_name = site.get("timezone").and_then(|v| v.as_str()).unwrap_or("UTC");
    let ts = now();
    let tz = tz_parse(tz_name).or_else(|_| tz_parse("UTC"));
    match tz {
        Ok(tz) => fmt_local(ts, tz, "%Y-%m-%d %H:%M:%S"),
        Err(_) => ts.to_string(),
    }
}

fn setting_of(host: &dyn HostApi, key: &str) -> String {
    host.setting(key).unwrap_or_default()
}

async fn handle_filter_comment(host: &dyn HostApi, input: &str) -> Result<Option<String>, String> {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(input) else {
        return Ok(None);
    };
    let get = |k: &str| setting_of(host, k);
    let cfg = GuardSettings::from_getter(&get);
    let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let author = data.get("author").and_then(|v| v.as_str()).unwrap_or("");
    let url = data.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let Some(reason) = rule_hit(text, author, url, &cfg) else {
        return Ok(Some(json!({ "action": "allow" }).to_string()));
    };
    // 命中后写统计与最近记录（仅拦截时写 KV，不给正常评论增加写入）；KV 写失败只记日志，不改变拦截结论
    if host.has_cap("kv") {
        if let Err(e) = host.kv_incr(STAT_BLOCKED, 1).await {
            host.log("warn", &format!("评论广告过滤：写入 stat:blocked 失败：{e}"));
        }
        if cfg.action == "review" {
            if let Err(e) = host.kv_incr(STAT_REVIEW, 1).await {
                host.log("warn", &format!("评论广告过滤：写入 stat:review 失败：{e}"));
            }
        }
        let mut recent: Vec<Value> = host
            .kv_get(RECENT_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
            .unwrap_or_default();
        recent.insert(
            0,
            json!({
                "at": local_now(host),
                "author": take_chars(author, 40),
                "text": take_chars(text, 120),
                "reason": reason,
                "action": cfg.action,
            }),
        );
        recent.truncate(RECENT_MAX);
        if let Err(e) = host.kv_set(RECENT_KEY, &Value::Array(recent).to_string()).await {
            host.log("warn", &format!("评论广告过滤：写入 recent 失败：{e}"));
        }
    }
    host.log(
        "info",
        &format!("拦截评论（{}）：{} / 昵称={}", cfg.action, reason, take_chars(author, 20)),
    );
    Ok(Some(json!({ "action": cfg.action, "reason": reason }).to_string()))
}

async fn handle_admin_page(host: &dyn HostApi) -> Result<String, String> {
    let get = |k: &str| setting_of(host, k);
    let cfg = GuardSettings::from_getter(&get);
    let blocked: i64 = host
        .kv_get(STAT_BLOCKED)
        .await?
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let review: i64 = host
        .kv_get(STAT_REVIEW)
        .await?
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let recent: Vec<Value> = host
        .kv_get(RECENT_KEY)
        .await?
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default();
    let action_label = if cfg.action == "review" { "转入待审" } else { "直接拒绝" };
    let mut rows = String::new();
    for r in recent.iter().take(RECENT_MAX) {
        let Some(o) = r.as_object() else { continue };
        let s = |k: &str| o.get(k).and_then(|v| v.as_str()).unwrap_or("");
        rows.push_str(&format!(
            "<tr><td class=\"mono\">{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(s("at")),
            esc(s("author")),
            esc(&take_chars(s("text"), 120)),
            esc(s("reason")),
            if s("action") == "review" { "待审" } else { "拒绝" }
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"5\" class=\"muted\">暂无拦截记录</td></tr>");
    }
    let body = format!(
        "<div class=\"card\"><h2>评论广告过滤 · 拦截统计</h2><p class=\"small\">已拦截 <b>{blocked}</b> 条（其中转入待审 {review} 条）。当前规则：关键词 {kw_n} 个 · 黑名单域名 {dn} 个 · 单条最多 {ml} 个链接 · 命中后{al}。</p><table class=\"table\"><thead><tr><th>时间</th><th>昵称</th><th>内容片段</th><th>命中原因</th><th>处理</th></tr></thead><tbody>{rows}</tbody></table><p class=\"muted small\">规则与关键词在上方「插件设置」中修改；统计用原子自增保存在插件 KV，并发下不丢计数；最近记录在极高并发下可能少记一条（不影响拦截与计数）。</p></div>",
        kw_n = cfg.keywords.len(),
        dn = cfg.blocked_domains.len(),
        ml = cfg.max_links,
        al = action_label,
    );
    Ok(json!({ "status": 200, "content-type": "text/html; charset=utf-8", "body": body }).to_string())
}

/// 内置原生处理器：`filter.comment` 判定 + `admin.page` 统计卡片。
pub struct CommentGuard;

impl NativePlugin for CommentGuard {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_FILTER_COMMENT => handle_filter_comment(host, input).await,
                sdk::HOOK_ADMIN_PAGE => handle_admin_page(host).await.map(Some),
                _ => Ok(None),
            }
        })
    }
}

/// 内置插件的默认设置（与 `resources/plugins/comment-guard/plugin.toml` 保持一致；测试与文档引用）。
pub const DEFAULT_KEYWORDS: &str = "加微信\n加我微信\n微信号\n加vx\n加v信\n加qq\nqq群\n刷单\n兼职日结\n日结\n代购\n办证\n代开发票\n贷款\n网贷\n博彩\n威尼斯人\n棋牌\n私服\n点击领取\n免费领取\n扫码领取\n优惠券\n低价\n代刷\n成人视频\n色情\n约炮\n看片\n裸聊\n返利\n推广赚钱\n引流";
pub const DEFAULT_DOMAINS: &str = "t.cn\nbit.ly\nurl.cn\ndwz.cn\ntinyurl.com\ngo.gl\nis.gd\nsuo.im\n6url.cn";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    fn default_cfg() -> GuardSettings {
        let map: HashMap<String, String> = [
            ("action", "reject"),
            ("max_links", "1"),
            ("keywords", DEFAULT_KEYWORDS),
            ("blocked_domains", DEFAULT_DOMAINS),
            ("check_author", "1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        GuardSettings::from_getter(&|k: &str| map.get(k).cloned().unwrap_or_default())
    }

    #[test]
    fn normal_comments_pass() {
        let cfg = default_cfg();
        assert_eq!(rule_hit("写得很清楚，收藏了。", "读者甲", "", &cfg), None);
        assert_eq!(rule_hit("first 50% off at 12:30", "reader", "", &cfg), None);
        // 短数字串不是手机号；10 位/12 位数字也不是
        assert_eq!(rule_hit("订单号 1234567890", "a", "", &cfg), None);
        assert_eq!(rule_hit("编号 138001380001", "a", "", &cfg), None);
    }

    #[test]
    fn keyword_rule_with_variants() {
        let cfg = default_cfg();
        let r = rule_hit("加我微信 abc888 领取福利", "广告号", "", &cfg).unwrap();
        assert!(r.contains("含广告关键词「加我微信」"), "实际: {r}");
        // 空格/连字符/全角/零宽字符变体：compact 后仍命中
        assert!(rule_hit("加 微 信 领 红包", "a", "", &cfg).unwrap().contains("加微信"));
        assert!(rule_hit("加-微-信", "a", "", &cfg).unwrap().contains("含广告关键词"));
        assert!(rule_hit("加\u{ff56}\u{ff58}", "a", "", &cfg).unwrap().contains("加vx"));
        assert!(rule_hit("加\u{200b}微信", "a", "", &cfg).unwrap().contains("含广告关键词"));
        // 昵称命中
        assert!(rule_hit("你好", "加我微信领红包", "", &cfg).unwrap().contains("含广告关键词"));
        // 网址栏命中
        assert!(rule_hit("你好", "a", "http://example.com/加微信", &cfg).is_some());
        // check_author 关闭时昵称不参与关键词判定
        let cfg2 = GuardSettings { check_author: false, ..default_cfg() };
        assert_eq!(rule_hit("你好", "加我微信", "", &cfg2), None);
    }

    #[test]
    fn link_count_and_blacklist_domains() {
        let cfg = default_cfg();
        let r = rule_hit("好物推荐 https://a.example/x https://b.example/y", "a", "", &cfg).unwrap();
        assert_eq!(r, "评论含 2 个链接，超过上限 1");
        // 恰好 1 个链接不超限
        assert_eq!(rule_hit("看 https://a.example/x 谢谢", "a", "", &cfg), None);
        // 网址栏黑名单短链
        let r = rule_hit("看这里", "短链客", "https://t.cn/abc", &cfg).unwrap();
        assert_eq!(r, "含黑名单域名 t.cn");
        // 子域名命中
        let r = rule_hit("看 http://x.bit.ly/abc", "a", "", &cfg).unwrap();
        assert_eq!(r, "含黑名单域名 bit.ly");
        // 正文裸域名（无 http://）
        let r = rule_hit("看 t.cn/abc 有惊喜", "a", "", &cfg).unwrap();
        assert_eq!(r, "含黑名单域名 t.cn");
        // 词边界：not.cn 不应命中 t.cn
        assert_eq!(rule_hit("访问 not.cn 看看", "a", "", &cfg), None);
        // 检查 consist 域名注册： www.bit.ly 的 host 去掉 www 后命中
        let r = rule_hit("www.bit.ly/abc", "a", "", &cfg).unwrap();
        assert_eq!(r, "含黑名单域名 bit.ly");
    }

    #[test]
    fn phone_and_flood_rules() {
        let cfg = default_cfg();
        assert_eq!(rule_hit("联系电话 13800138000", "a", "", &cfg).unwrap(), "含疑似手机号");
        assert_eq!(rule_hit("你好", "a", "http://x.example/13800138000", &cfg).unwrap(), "含疑似手机号");
        assert_eq!(rule_hit("你好", "13800138000", "", &cfg).unwrap(), "含疑似手机号");
        // 第二位为 2 不是手机号段
        assert_eq!(rule_hit("编号 12800138000", "a", "", &cfg), None);
        let r = rule_hit("啊啊啊啊啊啊 好文", "a", "", &cfg).unwrap();
        assert_eq!(r, "疑似灌水（字符「啊」连续重复）");
        // 连续 5 个不触发
        assert_eq!(rule_hit("啊啊啊啊啊 好文", "a", "", &cfg), None);
    }

    #[test]
    fn link_scanner_boundaries() {
        assert_eq!(find_links("x https://a.example/p，y www.b.example/q。"), vec!["https://a.example/p", "www.b.example/q"]);
        // http://www. 只算一个链接（不会把 www. 重复计数）
        assert_eq!(find_links("http://www.example.com/a and www.b.com"), vec!["http://www.example.com/a", "www.b.com"]);
        assert_eq!(find_links("裸 http:// 不算"), Vec::<String>::new());
        assert_eq!(host_of("https://www.Example.com:8080/x?y=1").as_deref(), Some("example.com"));
        assert_eq!(host_of("t.cn/abc").as_deref(), Some("t.cn"));
    }

    // ---- 处理器（带内存 KV 的桩宿主） ----

    struct MockHost {
        kv: Arc<Mutex<HashMap<String, String>>>,
        logs: Arc<Mutex<Vec<(String, String)>>>,
        settings: HashMap<String, String>,
        caps: HashSet<String>,
    }

    fn mock_host(action: &str) -> MockHost {
        let settings: HashMap<String, String> = [
            ("action", action),
            ("max_links", "1"),
            ("keywords", DEFAULT_KEYWORDS),
            ("blocked_domains", DEFAULT_DOMAINS),
            ("check_author", "1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        MockHost {
            kv: Arc::new(Mutex::new(HashMap::new())),
            logs: Arc::new(Mutex::new(Vec::new())),
            settings,
            caps: ["kv", "admin_page"].iter().map(|s| s.to_string()).collect(),
        }
    }

    impl HostApi for MockHost {
        fn kv_get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<String>, String>> {
            let kv = self.kv.clone();
            Box::pin(async move { Ok(kv.lock().unwrap().get(key).cloned()) })
        }
        fn kv_set<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>> {
            let kv = self.kv.clone();
            let (k, v) = (key.to_string(), value.to_string());
            Box::pin(async move {
                kv.lock().unwrap().insert(k, v);
                Ok(())
            })
        }
        fn kv_incr<'a>(&'a self, key: &'a str, delta: i64) -> BoxFut<'a, Result<i64, String>> {
            let kv = self.kv.clone();
            let k = key.to_string();
            Box::pin(async move {
                let mut g = kv.lock().unwrap();
                let cur = g.get(&k).and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
                let next = cur + delta;
                g.insert(k, next.to_string());
                Ok(next)
            })
        }
        fn kv_delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), String>> {
            let kv = self.kv.clone();
            let k = key.to_string();
            Box::pin(async move {
                kv.lock().unwrap().remove(&k);
                Ok(())
            })
        }
        fn kv_list_prefix<'a>(&'a self, prefix: &'a str) -> BoxFut<'a, Result<Vec<(String, String)>, String>> {
            let kv = self.kv.clone();
            let p = prefix.to_string();
            Box::pin(async move {
                Ok(kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(k, _)| k.starts_with(&p))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect())
            })
        }
        fn log(&self, level: &str, msg: &str) {
            self.logs.lock().unwrap().push((level.to_string(), msg.to_string()));
        }
        fn setting(&self, key: &str) -> Option<String> {
            self.settings.get(key).cloned()
        }
        fn settings_all(&self) -> Vec<(String, String)> {
            self.settings.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        }
        fn http_get<'a>(&'a self, _url: &'a str) -> BoxFut<'a, Result<String, String>> {
            Box::pin(async { Err("mock".into()) })
        }
        fn http_post<'a>(&'a self, _url: &'a str, _body: &'a str) -> BoxFut<'a, Result<String, String>> {
            Box::pin(async { Err("mock".into()) })
        }
        fn mail_send<'a>(&'a self, _to: &'a str, _subject: &'a str, _body: &'a str) -> BoxFut<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn site_info(&self) -> String {
            r#"{"site_name":"测试站","site_url":"http://example.test","admin_mail":"","version":"test","theme":"default","timezone":"Asia/Shanghai"}"#.to_string()
        }
        fn has_cap(&self, cap: &str) -> bool {
            self.caps.contains(cap)
        }
    }

    #[tokio::test]
    async fn handler_filters_and_counts() {
        let host = mock_host("reject");
        let g = CommentGuard;
        // 放行：输出 action=allow，不写 KV、不记日志
        let out = g
            .call(&host, "filter.comment", r#"{"text":"写得很清楚，收藏了。","author":"读者甲","url":""}"#)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out, r#"{"action":"allow"}"#);
        assert!(host.kv.lock().unwrap().is_empty());
        assert!(host.logs.lock().unwrap().is_empty());
        // 拦截：输出 reject + 原因；stat:blocked 自增、recent 头插、日志
        let out = g
            .call(&host, "filter.comment", r#"{"text":"加我微信 abc888 领取福利","author":"广告号","url":""}"#)
            .await
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["action"], "reject");
        assert_eq!(v["reason"], "含广告关键词「加我微信」");
        assert_eq!(host.kv.lock().unwrap().get("stat:blocked").map(String::as_str), Some("1"));
        assert!(host.kv.lock().unwrap().get("stat:review").is_none());
        let recent: Vec<Value> = serde_json::from_str(host.kv.lock().unwrap().get("recent").unwrap()).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["action"], "reject");
        // 时间按站点时区格式化（YYYY-MM-DD HH:MM:SS），不是纯数字时间戳
        let at = recent[0]["at"].as_str().unwrap();
        assert_eq!(at.len(), 19, "at={at}");
        assert!(host.logs.lock().unwrap().iter().any(|(l, m)| l == "info" && m.contains("拦截评论（reject）")));

        // review 模式：同时累计 stat:review
        let host2 = mock_host("review");
        let out = g
            .call(&host2, "filter.comment", r#"{"text":"加微信领红包","author":"待审广告","url":""}"#)
            .await
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["action"], "review");
        assert_eq!(host2.kv.lock().unwrap().get("stat:blocked").map(String::as_str), Some("1"));
        assert_eq!(host2.kv.lock().unwrap().get("stat:review").map(String::as_str), Some("1"));

        // admin.page：统计卡片 + 表格 + 转义
        let page = g.call(&host2, "admin.page", "").await.unwrap().unwrap();
        let pv: Value = serde_json::from_str(&page).unwrap();
        assert_eq!(pv["status"], 200);
        let body = pv["body"].as_str().unwrap();
        assert!(body.contains("评论广告过滤 · 拦截统计"), "{body}");
        assert!(body.contains("已拦截 <b>1</b> 条"), "{body}");
        assert!(body.contains("其中转入待审 1 条"), "{body}");
        assert!(body.contains("含广告关键词") || body.contains("待审广告"), "{body}");
        assert!(body.contains("命中后转入待审"), "{body}");

        // 非法入参（不是 JSON 对象）不报错、不修改
        assert!(g.call(&host, "filter.comment", "not-json").await.unwrap().is_none());
        // 未声明钩子：返回 None
        assert!(g.call(&host, "filter.title", "{}").await.unwrap().is_none());
    }
}
