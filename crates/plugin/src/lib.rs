//! Pagella 插件系统（§11）。
//!
//! 两条执行后端：
//! - `native`：内置原生插件（read-count / comment-notify / code-copy / comment-guard），
//!   进程内调用，单次 50ms 超时；
//! - `process`：第三方进程插件（`runtime = "process"` 或留空自动判定），`entry` 可为
//!   `.py` / `.js` / `.php` / `.sh` / 可执行文件，任意语言按 JSON 协议（见 `process.rs`）
//!   实现钩子，默认 2000ms 超时（清单 `timeout_ms` 可调）。清单写 `stream = true` 时使用
//!   常驻工作进程（逐行 JSON 复用进程，可回调宿主 kv/http/mail，空闲自动回收）；缺省则
//!   每次钩子调用启动一次子进程（兼容旧插件）。
//!
//! 钩子名、权限枚举、宿主 API 与 `wit/pagella-plugin.wit` 保持一致；声明
//! `runtime = "wasm"` 或 `entry` 为 `.wasm` 的插件会被列出但标记 `runnable=false`
//! （WASM 组件运行时尚未接入）。

pub mod comment_guard;
pub mod ext;
pub mod httpc;
pub mod manifest;
pub mod process;
pub mod registry;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use pagella_core::config::MailConfig;
use pagella_core::db::Db;
use pagella_core::repo;
use pagella_core::util::{extract_zip_safe, now, random_hex};
use pagella_plugin_sdk as sdk;
use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};

pub use manifest::{is_valid_id, PluginManifest, SettingDef};
pub use process::set_plugin_policy;

/// 单次插件调用超时（50ms）。
pub const CALL_TIMEOUT_MS: u64 = 50;
/// 连续失败熔断阈值。
pub const BREAKER_FAILS: u32 = 10;
/// 熔断持续时间（秒）。
pub const BREAKER_SECS: i64 = 60;
/// 插件日志环形上限（行）。
pub const LOG_RING: usize = 200;

/// 插件宿主上下文（`HostApi` 实现）。
pub struct HostCtx {
    pub db: Db,
    pub plugin_id: String,
    pub settings: HashMap<String, String>,
    pub caps: HashSet<String>,
    pub data_dir: PathBuf,
    pub site: String,
    /// SMTP 配置（`None` 或未填 `smtp_host` 时 `mail_send` 回退到插件 outbox）。
    pub mail: Option<MailConfig>,
}

impl HostCtx {
    pub(crate) fn require(&self, cap: &str) -> Result<(), String> {
        if self.caps.contains(cap) {
            Ok(())
        } else {
            Err(format!("插件 {} 未声明 capability: {cap}", self.plugin_id))
        }
    }
}

fn append_plugin_log(data_dir: &Path, plugin_id: &str, level: &str, msg: &str) {
    let dir = data_dir.join("cache").join("plugin-logs");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{plugin_id}.log"));
    let mut lines: Vec<String> = fs::read_to_string(&path)
        .map(|s| s.lines().map(|l| l.to_string()).collect())
        .unwrap_or_default();
    let clean = msg.replace('\n', " ");
    lines.push(format!("{} [{level}] {clean}", now()));
    if lines.len() > LOG_RING {
        let start = lines.len() - LOG_RING;
        lines.drain(0..start);
    }
    let _ = fs::write(&path, lines.join("\n") + "\n");
}

impl HostApi for HostCtx {
    fn settings_all(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self
            .settings
            .iter()
            .map(|(k, val)| (k.clone(), val.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn kv_get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            self.require("kv")?;
            repo::kv_get(&self.db, &self.plugin_id, key)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn kv_set<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.require("kv")?;
            repo::kv_set(&self.db, &self.plugin_id, key, value, 0)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn kv_delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.require("kv")?;
            repo::kv_delete(&self.db, &self.plugin_id, key)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn kv_incr<'a>(&'a self, key: &'a str, delta: i64) -> BoxFut<'a, Result<i64, String>> {
        Box::pin(async move {
            self.require("kv")?;
            repo::kv_incr(&self.db, &self.plugin_id, key, delta)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn kv_list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFut<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(async move {
            self.require("kv")?;
            let pat = format!(
                "{}%",
                prefix
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            );
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT key, value FROM plugin_kv WHERE plugin_id = ? AND key LIKE ? ESCAPE '\\' ORDER BY key LIMIT 500",
            )
            .bind(&self.plugin_id)
            .bind(pat)
            .fetch_all(&self.db.pool)
            .await
            .map_err(|e| e.to_string())?;
            Ok(rows)
        })
    }

    fn log(&self, level: &str, msg: &str) {
        append_plugin_log(&self.data_dir, &self.plugin_id, level, msg);
    }

    fn setting(&self, key: &str) -> Option<String> {
        self.settings.get(key).cloned()
    }

    fn http_get<'a>(&'a self, url: &'a str) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async move {
            self.require("http")?;
            httpc::request("GET", url, None).await
        })
    }

    fn http_post<'a>(&'a self, url: &'a str, body: &'a str) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async move {
            self.require("http")?;
            httpc::request("POST", url, Some(body)).await
        })
    }

    fn mail_send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        body: &'a str,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.require("mail")?;
            let smtp_ready = self
                .mail
                .as_ref()
                .map(|c| !c.smtp_host.trim().is_empty())
                .unwrap_or(false);
            let mut smtp_err: Option<String> = None;
            if smtp_ready {
                let cfg = self.mail.as_ref().unwrap();
                match pagella_core::mail::send(cfg, to, subject, body).await {
                    Ok(()) => {
                        append_plugin_log(
                            &self.data_dir,
                            &self.plugin_id,
                            "info",
                            &format!("mail-send（SMTP 已发送）to={to} subject={subject}"),
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        append_plugin_log(
                            &self.data_dir,
                            &self.plugin_id,
                            "error",
                            &format!("mail-send 经 SMTP 发送失败，回退 outbox：{e}"),
                        );
                        smtp_err = Some(e);
                    }
                }
            }
            // 未配置 SMTP（或 SMTP 失败）：邮件写入插件 outbox（kv JSONL，上限 50 条）并记日志。
            let rec = serde_json::json!({
                "ts": now(),
                "to": to,
                "subject": subject,
                "body": body,
                "smtp_error": smtp_err,
            });
            let line = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
            let mut lines: Vec<String> = match repo::kv_get(&self.db, &self.plugin_id, "outbox")
                .await
                .map_err(|e| e.to_string())?
            {
                Some(s) => s.lines().map(|l| l.to_string()).collect(),
                None => Vec::new(),
            };
            lines.push(line);
            if lines.len() > 50 {
                let start = lines.len() - 50;
                lines.drain(0..start);
            }
            repo::kv_set(&self.db, &self.plugin_id, "outbox", &lines.join("\n"), 0)
                .await
                .map_err(|e| e.to_string())?;
            if smtp_err.is_none() {
                append_plugin_log(
                    &self.data_dir,
                    &self.plugin_id,
                    "info",
                    &format!("mail-send（未配置 SMTP，已写入 outbox）to={to} subject={subject}"),
                );
            }
            Ok(())
        })
    }

    fn extended<'a>(&'a self, op: &'a str, args_json: &'a str) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async move {
            let args: serde_json::Value = serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);
            ext::call(self, op, &args).await
        })
    }

    fn site_info(&self) -> String {
        self.site.clone()
    }

    fn has_cap(&self, cap: &str) -> bool {
        self.caps.contains(cap)
    }
}

// ---------------------------------------------------------------------------
// 官方内置插件（3 个示例插件，行为与清单 hooks/capabilities 严格对应）
// ---------------------------------------------------------------------------

/// `read-count`：action.post.view + kv。统计每篇文章的浏览量（含静态页回源时的未命中计数）。
pub struct ReadCount;

/// 解析过滤器返回值：JSON 对象取 `field` 字段，JSON 字符串取该串，解析失败则整串当新值（兼容裸字符串返回）。
/// 未挂钩子时 `run_filter` 原样返回 input（JSON 对象，含 `field` 原值），同样能取回原值。
pub fn filter_field(out: &str, field: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(out) {
        Ok(serde_json::Value::Object(map)) => map
            .get(field)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        Ok(serde_json::Value::String(s)) => Some(s),
        Ok(_) => None,
        Err(_) => Some(out.to_string()),
    }
}

impl NativePlugin for ReadCount {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_ACTION_POST_VIEW => {
                    // input 为 post-info JSON（`{"id": …}`）；兼容早期纯数字传参。
                    let cid = match serde_json::from_str::<serde_json::Value>(input) {
                        Ok(v) => v.get("id").and_then(|x| x.as_i64()),
                        Err(_) => input.trim().parse::<i64>().ok(),
                    };
                    let Some(cid) = cid.filter(|n| *n > 0) else {
                        return Ok(None);
                    };
                    let key = format!("views:{cid}");
                    // 原子自增：高并发浏览同一篇文章不丢计数（0.7.3 起）
                    host.kv_incr(&key, 1).await?;
                    Ok(None)
                }
                sdk::HOOK_ADMIN_PAGE => {
                    let mut rows = host.kv_list_prefix("views:").await?;
                    rows.sort_by(|a, b| {
                        b.1.parse::<u64>()
                            .unwrap_or(0)
                            .cmp(&a.1.parse::<u64>().unwrap_or(0))
                    });
                    let mut html = String::from(
                        "<h2>阅读计数（read-count）</h2><p class=\"muted\">来自 plugin_kv 的 views:&lt;cid&gt; 计数。</p><table class=\"table\"><thead><tr><th>文章 ID</th><th>浏览量</th></tr></thead><tbody>",
                    );
                    for (k, v) in rows.iter().take(100) {
                        let cid = k.strip_prefix("views:").unwrap_or(k);
                        html.push_str(&format!(
                            "<tr><td><a href=\"/admin/posts/{cid}\">{cid}</a></td><td>{}</td></tr>",
                            pagella_core::util::take_chars(v, 12)
                        ));
                    }
                    html.push_str("</tbody></table>");
                    Ok(Some(html))
                }
                _ => Ok(None),
            }
        })
    }
}

/// `comment-notify`：action.comment.created + mail。把新评论通知到设置项 `to` 或管理员邮箱。
pub struct CommentNotify;

impl NativePlugin for CommentNotify {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            if hook != sdk::HOOK_ACTION_COMMENT_CREATED {
                return Ok(None);
            }
            let site: serde_json::Value = serde_json::from_str(&host.site_info()).unwrap_or_default();
            let site_name = site
                .get("site_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Pagella")
                .to_string();
            let site_url = site
                .get("site_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let admin_mail = site
                .get("admin_mail")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let to = host
                .setting("to")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(admin_mail);
            if to.trim().is_empty() {
                host.log("warn", "没有可用的收件人（插件设置 to 与管理员邮箱均为空），跳过通知");
                return Ok(None);
            }
            let c: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
            let author = c.get("author").and_then(|v| v.as_str()).unwrap_or("匿名");
            let cid = c.get("cid").and_then(|v| v.as_i64()).unwrap_or(0);
            let text = c
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(500)
                .collect::<String>();
            let post_title = c.get("post_title").and_then(|v| v.as_str()).unwrap_or("");
            let subject = format!("[{site_name}] 新评论：{author} 评论了《{post_title}》");
            let body = format!(
                "站点：{site_name}\n文章：{post_title}（ID {cid}）\n评论者：{author}\n\n{text}\n\n后台审核：{site_url}/admin/comments\n"
            );
            host.mail_send(to.trim(), &subject, &body).await?;
            Ok(None)
        })
    }
}

/// `code-copy`：filter.content + filter.head/filter.footer + assets。给代码块加「复制」按钮与脚本。
pub struct CodeCopy;

fn wrap_pre_blocks(input: &str) -> Option<String> {
    if !input.contains("<pre") {
        return None;
    }
    let mut out = String::with_capacity(input.len() + 256);
    let mut rest = input;
    let mut changed = false;
    while let Some(pos) = rest.find("<pre") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find("</pre>") {
            changed = true;
            out.push_str("<div class=\"code-block\">");
            out.push_str(&after[..end + 6]);
            out.push_str("<button type=\"button\" class=\"code-copy\" data-code-copy aria-label=\"复制代码\">复制</button></div>");
            rest = &after[end + 6..];
        } else {
            out.push_str(after);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    if changed {
        Some(out)
    } else {
        None
    }
}

impl NativePlugin for CodeCopy {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_FILTER_CONTENT => {
                    // input = {"post_id": …, "html": "…"}；返回 {"html": "…"}。
                    let html = serde_json::from_str::<serde_json::Value>(input)
                        .ok()
                        .and_then(|v| v.get("html").and_then(|x| x.as_str()).map(|s| s.to_string()))
                        .unwrap_or_else(|| input.to_string());
                    Ok(wrap_pre_blocks(&html)
                        .map(|h| serde_json::json!({ "html": h }).to_string()))
                }
                sdk::HOOK_FILTER_HEAD => {
                    if !host.has_cap("assets") {
                        return Ok(None);
                    }
                    // 阻塞加载（0.9.11）：原 media=print 异步写法在样式到达前会裸奔（评论区同类教训），
                    // 该样式仅几百字节，阻塞成本可忽略；与主题 paper.css/post.css 同一策略。
                    // 该内联处理器已在 CSP 的 'unsafe-hashes' 白名单中）。正文页首屏按钮样式由主题内联 critical 兜底。
                    Ok(Some(
                        "<link rel=\"stylesheet\" href=\"/assets/plugins/code-copy/code-copy.css\">".to_string(),
                    ))
                }
                sdk::HOOK_FILTER_FOOTER => {
                    if !host.has_cap("assets") {
                        return Ok(None);
                    }
                    Ok(Some(
                        "<script src=\"/assets/plugins/code-copy/code-copy.js\" async></script>".to_string(),
                    ))
                }
                _ => Ok(None),
            }
        })
    }
}

/// 按插件 id 返回内置原生处理器。
pub fn builtin_handler(id: &str) -> Option<Arc<dyn NativePlugin>> {
    match id {
        "read-count" => Some(Arc::new(ReadCount)),
        "comment-notify" => Some(Arc::new(CommentNotify)),
        "code-copy" => Some(Arc::new(CodeCopy)),
        "comment-guard" => Some(Arc::new(comment_guard::CommentGuard)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 引擎
// ---------------------------------------------------------------------------

pub struct PluginEntry {
    pub manifest: PluginManifest,
    pub settings: HashMap<String, String>,
    pub caps: HashSet<String>,
    pub enabled: bool,
    pub builtin: bool,
    pub handler: Option<Arc<dyn NativePlugin>>,
    /// `native`（内置原生）或 `process`（外部进程）。
    pub runtime: String,
    /// 不可执行时的原因（可执行时为空串）。
    pub reason: String,
    pub dir: PathBuf,
    pub failures: AtomicU32,
    pub open_until: AtomicI64,
}

impl PluginEntry {
    /// 单次调用超时：原生 50ms；进程插件按清单 `timeout_ms`（默认 2000，上限 5000）。
    fn call_timeout_ms(&self) -> u64 {
        if self.runtime == "process" {
            process::timeout_ms_for(&self.manifest)
        } else {
            CALL_TIMEOUT_MS
        }
    }
}

/// 后台展示用插件信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api: u32,
    pub author: String,
    pub description: String,
    pub hooks: Vec<String>,
    pub capabilities: Vec<String>,
    pub settings: Vec<SettingDef>,
    pub enabled: bool,
    pub builtin: bool,
    pub runnable: bool,
    pub entry: String,
    pub dir: String,
    /// `native` / `process`。
    #[serde(default)]
    pub runtime: String,
    /// 不可执行原因（空串表示可执行）。
    #[serde(default)]
    pub reason: String,
    /// 进程插件是否声明了 `stream = true`（常驻工作进程）。
    #[serde(default)]
    pub stream: bool,
}

struct PluginSet {
    entries: Vec<Arc<PluginEntry>>,
    /// 已启用且可执行插件声明的全部钩子（reload 时预计算，`has_hook` 溢出回退查询）。
    hooks: HashSet<String>,
    /// 钩子名 → bit 下标（reload 时按字典序分配，≤64 个时 `hook_bits` 完整覆盖）。
    hook_index: HashMap<String, u32>,
    /// `hook_bits` 是否完整覆盖 `hooks`：钩子种类 >64 时为 false，has_hook 回退 HashSet（见 `has_hook`）。
    hook_bits_complete: bool,
    /// 已启用钩子位图镜像：bit i 置位 ⟺ `hook_index` 中下标为 i 的钩子已启用。
    /// `has_hook` 快路径只做原子读 + 一次哈希查表（映射表不变时只有读锁竞争极低），
    /// 免除原「读锁 + Arc 克隆整集 + HashSet 查询」。reload 时整体重置。
    hook_bits: AtomicU64,
}

impl PluginSet {
    fn new(entries: Vec<Arc<PluginEntry>>, hooks: HashSet<String>) -> Self {
        let mut names: Vec<&String> = hooks.iter().collect();
        names.sort();
        let mut hook_index: HashMap<String, u32> = HashMap::new();
        let mut bits: u64 = 0;
        for (i, n) in names.iter().enumerate() {
            if i >= 64 {
                break;
            }
            hook_index.insert((*n).clone(), i as u32);
            bits |= 1u64 << i;
        }
        let complete = hook_index.len() == hooks.len();
        PluginSet {
            entries,
            hooks,
            hook_index,
            hook_bits_complete: complete,
            hook_bits: AtomicU64::new(bits),
        }
    }
}

pub struct PluginEngine {
    /// 安装根的 `resources/plugins`：内置原生插件与用户安装的进程插件同处一个目录。
    plugins_dir: PathBuf,
    data_dir: PathBuf,
    state: RwLock<Arc<PluginSet>>,
    /// SMTP 配置（启动/配置重载时由宿主注入，供 `mail_send` 使用）。
    mail: RwLock<Option<MailConfig>>,
    /// 最近一次 reload 合并出的插件注册表（自定义类型 / 分类法 / 定时）。
    registry: RwLock<registry::Registrations>,
}

/// 钩子与权限对应关系：无特殊要求返回 None。
pub fn hook_required_cap(hook: &str) -> Option<&'static str> {
    match hook {
        sdk::HOOK_ACTION_CRON_DAILY
        | sdk::HOOK_ACTION_CRON_HOURLY
        | sdk::HOOK_ACTION_CRON_TASK => Some("cron"),
        sdk::HOOK_API_ROUTE => Some("api"),
        sdk::HOOK_ADMIN_PAGE
        | sdk::HOOK_FILTER_ADMIN_HEAD
        | sdk::HOOK_FILTER_ADMIN_FOOTER
        | sdk::HOOK_FILTER_ADMIN_MENU
        | sdk::HOOK_FILTER_ADMIN_POST_FORM
        | sdk::HOOK_FILTER_ADMIN_POST_SAVE => Some("admin_page"),
        _ => None,
    }
}

/// 一次钩子调用的三态结果（见 `invoke_one_outcome`）；`out` 兼容既有 `invoke_one` 语义。
#[derive(Debug, Clone, PartialEq, Eq)]
enum InvokeOutcome {
    /// 钩子已执行并成功（出参为其返回值，动作类钩子可为 `None`）。
    Ok(Option<String>),
    /// 钩子未执行：未启用、无处理器、未声明该钩子、缺所需权限或熔断打开——无事可做。
    Skipped,
    /// 钩子已尝试执行但失败（返回错误 / 超时）。
    Err(String),
}

impl InvokeOutcome {
    fn ok(out: Option<String>) -> Self {
        InvokeOutcome::Ok(out)
    }
    fn skipped() -> Self {
        InvokeOutcome::Skipped
    }
    fn err(msg: String) -> Self {
        InvokeOutcome::Err(msg)
    }
    /// 既有路径的返回值语义：成功取输出，其余两态均为 `None`。
    fn out(&self) -> Option<String> {
        match self {
            InvokeOutcome::Ok(o) => o.clone(),
            _ => None,
        }
    }
}

/// 生命周期钩子「没真正跑起来」时的拦截原因：未声明的钩子不算拦截，真正执行失败
/// （返回错误、超时、或熔断打开时压根没调到钩子）才阻止落标记。纯判定，便于单测。
fn lifecycle_hook_blocked(declared: bool, breaker_open: bool, outcome: &InvokeOutcome) -> bool {
    if !declared {
        return false;
    }
    match outcome {
        InvokeOutcome::Skipped => breaker_open,
        InvokeOutcome::Err(_) => true,
        InvokeOutcome::Ok(_) => false,
    }
}

/// 执行生命周期钩子并判定是否可落「已安装 / 新版本」标记：
/// - 插件未声明该钩子（Skipped）：无事可做，直接落标记（与既有行为一致）；
/// - 钩子执行成功：落标记；
/// - 钩子返回错误 / 超时、或熔断打开时根本没执行：不落标记并打 warn，
///   状态保持「未安装 / 旧版本」，下一次 reload（重启或再次启用）会重试。
async fn mark_lifecycle_done(
    engine: &PluginEngine,
    e: &PluginEntry,
    hook: &str,
    input: &str,
    db: &Db,
    site_json: &str,
) -> bool {
    let declared = e.manifest.hooks.iter().any(|h| h == hook);
    let breaker_open = now() < e.open_until.load(Ordering::Relaxed);
    let outcome = engine.invoke_one_outcome(e, hook, input, db, site_json).await;
    if lifecycle_hook_blocked(declared, breaker_open, &outcome) {
        let reason = match &outcome {
            InvokeOutcome::Err(msg) => msg.clone(),
            InvokeOutcome::Skipped => "熔断打开，生命周期钩子未执行".to_string(),
            InvokeOutcome::Ok(_) => unreachable!("Ok 不会被判为拦截"),
        };
        tracing::warn!(
            "插件 {} 钩子 {hook} 失败，未写入 installed/版本标记（下次 reload 将重试）: {reason}",
            e.manifest.id
        );
        append_plugin_log(
            &engine.data_dir,
            &e.manifest.id,
            "warn",
            &format!("生命周期钩子 {hook} 失败，未写入 installed/版本标记（下次 reload 将重试）: {reason}"),
        );
        false
    } else {
        true
    }
}

impl PluginEngine {
    pub fn new(plugins_dir: PathBuf, data_dir: PathBuf) -> Self {
        PluginEngine {
            plugins_dir,
            data_dir,
            state: RwLock::new(Arc::new(PluginSet::new(Vec::new(), HashSet::new()))),
            mail: RwLock::new(None),
            registry: RwLock::new(registry::Registrations::default()),
        }
    }

    /// B7：注入插件运行策略（进程环境变量白名单、外呼域名白名单）。
    pub fn set_policy(&self, env_allow: Vec<String>, http_allow: Vec<String>) {
        process::set_plugin_policy(env_allow, http_allow);
    }

    /// 注入 SMTP 配置（`Config.mail`），在启动与保存配置后调用。
    pub fn set_mail(&self, mail: MailConfig) {
        *self.mail.write().unwrap_or_else(|e| e.into_inner()) = Some(mail);
    }

    /// 当前插件注册表（自定义内容类型 / 分类法 / 定时任务）快照。
    pub fn registrations(&self) -> registry::Registrations {
        self.registry.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 扫描插件目录并读取 options 中的启用状态与设置。返回已启用且可执行的插件数。
    pub async fn reload(&self, db: &Db) -> Result<usize> {
        let opts = repo::opt_all(db).await.unwrap_or_default();
        let mut entries: Vec<Arc<PluginEntry>> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        {
            let mut subdirs: Vec<PathBuf> = fs::read_dir(&self.plugins_dir)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
                .unwrap_or_default();
            subdirs.sort();
            for dir in subdirs {
                let mpath = dir.join("plugin.toml");
                let Ok(text) = fs::read_to_string(&mpath) else { continue };
                let manifest = match PluginManifest::parse(&text) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("跳过非法插件 {}: {e}", mpath.display());
                        continue;
                    }
                };
                if !seen.insert(manifest.id.clone()) {
                    continue;
                }
                // 内置插件按 id 判定（原生实现随二进制提供，清单由内嵌资源释放到 resources/plugins）
                let native = builtin_handler(&manifest.id);
                let builtin = native.is_some();
                let enabled = opts
                    .get(&format!("plugin.{}.enabled", manifest.id))
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                let mut settings = manifest.settings_defaults();
                for k in settings.keys().cloned().collect::<Vec<_>>() {
                    if let Some(v) = opts.get(&format!("plugin.{}.setting.{}", manifest.id, k)) {
                        settings.insert(k, v.clone());
                    }
                }
                let caps: HashSet<String> = manifest.capabilities.iter().cloned().collect();
                let (handler, runtime, reason) = if let Some(h) = native {
                    (Some(h), "native".to_string(), String::new())
                } else {
                    match process::build_handler(&dir, &manifest) {
                        Ok(h) => (Some(h), "process".to_string(), String::new()),
                        Err(why) => {
                            tracing::warn!("插件 {} 不可执行: {why}", manifest.id);
                            (None, "process".to_string(), why)
                        }
                    }
                };
                entries.push(Arc::new(PluginEntry {
                    manifest,
                    settings,
                    caps,
                    enabled,
                    builtin,
                    handler,
                    runtime,
                    reason,
                    dir,
                    failures: AtomicU32::new(0),
                    open_until: AtomicI64::new(0),
                }));
            }
        }
        // 过滤钩子按 id 稳定排序，保证 html_hash 口径稳定
        entries.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        let n = entries
            .iter()
            .filter(|e| e.enabled && e.handler.is_some())
            .count();
        let mut hooks: HashSet<String> = HashSet::new();
        for e in entries.iter().filter(|e| e.enabled && e.handler.is_some()) {
            hooks.extend(e.manifest.hooks.iter().cloned());
        }
        let site_json = self.site_json(db).await;
        let mail_cfg = self.mail.read().unwrap_or_else(|e| e.into_inner()).clone();
        // filter.register：收集各启用插件声明的自定义内容类型 / 分类法 / 定时任务
        let mut raw: Vec<(String, String)> = Vec::new();
        for e in entries.iter().filter(|e| e.enabled && e.handler.is_some()) {
            if !e.manifest.hooks.iter().any(|h| h == sdk::HOOK_FILTER_REGISTER) {
                continue;
            }
            let Some(handler) = e.handler.as_ref() else { continue };
            let host = HostCtx {
                db: db.clone(),
                plugin_id: e.manifest.id.clone(),
                settings: e.settings.clone(),
                caps: e.caps.clone(),
                data_dir: self.data_dir.clone(),
                site: site_json.clone(),
                mail: mail_cfg.clone(),
            };
            let limit = e.call_timeout_ms();
            match tokio::time::timeout(
                Duration::from_millis(limit),
                handler.call(&host, sdk::HOOK_FILTER_REGISTER, "{}"),
            )
            .await
            {
                Ok(Ok(Some(out))) => raw.push((e.manifest.id.clone(), out)),
                Ok(Err(err)) => {
                    tracing::warn!("插件 {} filter.register 返回错误: {err}", e.manifest.id)
                }
                Ok(Ok(None)) => {}
                Err(_) => tracing::warn!("插件 {} filter.register 超时", e.manifest.id),
            }
        }
        let (regs, per) = registry::merge_registrations(&raw);
        *self.registry.write().unwrap_or_else(|e| e.into_inner()) = regs;
        *self.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(PluginSet::new(entries.clone(), hooks));

        // 注册定时任务重建：先清掉旧的 reg:* 任务，再按本次注册结果写入；停用插件的全部任务取消
        let _ = repo::task_clear_registered(db).await;
        let t0 = now();
        for (pid, r) in &per {
            for c in &r.crons {
                let _ = repo::task_upsert(
                    db,
                    pid,
                    &format!("reg:{}", c.name),
                    t0 + c.interval_sec,
                    c.interval_sec,
                    "{}",
                )
                .await;
            }
        }
        for e in entries.iter().filter(|e| !(e.enabled && e.handler.is_some())) {
            if e.builtin {
                continue;
            }
            let _ = repo::task_cancel_all(db, &e.manifest.id).await;
        }
        // 生命周期：首次启用 → lifecycle.install；版本变化 → lifecycle.upgrade（每插件只触发一次）。
        // 钩子实际执行失败（返回错误/超时/熔断）时不写 installed/版本标记：保持「未安装/旧版本」
        // 状态，下一次 reload（重启或再次启用）会自然重试；已执行成功（或插件未声明该钩子、
        // 钩子被跳过判定为无事可做）才落标记。判定见 `lifecycle_hook_blocked`/`mark_lifecycle_done`。
        let opts2 = repo::opt_all(db).await.unwrap_or_default();
        for e in entries.iter().filter(|e| e.enabled && e.handler.is_some()) {
            let id = &e.manifest.id;
            let installed = opts2
                .get(&format!("plugin.{id}.installed"))
                .map(|v| v == "1")
                .unwrap_or(false);
            let prev_ver = opts2.get(&format!("plugin.{id}.version")).cloned().unwrap_or_default();
            if !installed {
                let inp = serde_json::json!({"plugin_id": id, "version": e.manifest.version}).to_string();
                if mark_lifecycle_done(self, e, sdk::HOOK_LIFECYCLE_INSTALL, &inp, db, &site_json).await {
                    let _ = repo::opt_set(db, &format!("plugin.{id}.installed"), "1").await;
                    let _ = repo::opt_set(db, &format!("plugin.{id}.version"), &e.manifest.version).await;
                }
            } else if prev_ver != e.manifest.version {
                let inp = serde_json::json!({
                    "plugin_id": id,
                    "from_version": prev_ver,
                    "to_version": e.manifest.version,
                })
                .to_string();
                if mark_lifecycle_done(self, e, sdk::HOOK_LIFECYCLE_UPGRADE, &inp, db, &site_json).await {
                    let _ = repo::opt_set(db, &format!("plugin.{id}.version"), &e.manifest.version).await;
                }
            }
        }
        Ok(n)
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        set.entries
            .iter()
            .map(|e| PluginInfo {
                id: e.manifest.id.clone(),
                name: e.manifest.name.clone(),
                version: e.manifest.version.clone(),
                api: e.manifest.api,
                author: e.manifest.author.clone(),
                description: e.manifest.description.clone(),
                hooks: e.manifest.hooks.clone(),
                capabilities: e.manifest.capabilities.clone(),
                settings: e.manifest.settings.clone(),
                enabled: e.enabled,
                builtin: e.builtin,
                runnable: e.handler.is_some(),
                entry: e.manifest.entry.clone(),
                dir: e.dir.display().to_string(),
                runtime: e.runtime.clone(),
                reason: e.reason.clone(),
                stream: e.runtime == "process" && e.manifest.stream.unwrap_or(false),
            })
            .collect()
    }

    /// 已启用且可执行、并声明了 `assets` 权限的插件资源目录（`resources/plugins/<id>/assets`）。
    /// 未启用或未声明 `assets` 返回 None。
    pub fn asset_dir(&self, id: &str) -> Option<PathBuf> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let e = set
            .entries
            .iter()
            .find(|e| e.manifest.id == id && e.enabled && e.handler.is_some() && e.caps.contains("assets"))?;
        Some(self.plugins_dir.join(&e.manifest.id).join("assets"))
    }

    /// 是否有已启用且可执行的插件挂载了指定钩子。热路径先问这一句，无插件时直接跳过
    /// `run_filter` / `run_action` 的调度开销。
    ///
    /// 快路径（位图完整覆盖，钩子种类 ≤64）：原子读位图 + 查映射表，不克隆整集。
    /// 溢出（>64 种钩子）：回退旧 HashSet 查询（语义不变，只是多一次哈希）。
    /// 并发语义与旧实现一致：读到的是某一时刻的快照集（reload 原子替换 Arc），
    /// 位图随集在同一 Arc 内构造、构造完成前不对读方可见，无撕裂读。
    pub fn has_hook(&self, hook: &str) -> bool {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner());
        if set.hook_bits_complete {
            match set.hook_index.get(hook) {
                Some(&bit) => set.hook_bits.load(Ordering::Relaxed) & (1u64 << bit) != 0,
                None => false,
            }
        } else {
            set.hooks.contains(hook)
        }
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        set.entries
            .iter()
            .any(|e| e.manifest.id == id && e.enabled)
    }

    /// 已启用且声明了 `filter.content` 的插件 id 列表（用于 html_hash，按 id 排序）。
    pub fn content_filter_ids(&self) -> Vec<String> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut v: Vec<String> = set
            .entries
            .iter()
            .filter(|e| {
                e.enabled
                    && e.handler.is_some()
                    && e.manifest
                        .hooks
                        .iter()
                        .any(|h| h == sdk::HOOK_FILTER_CONTENT)
            })
            .map(|e| e.manifest.id.clone())
            .collect();
        v.sort();
        v
    }

    pub fn log_path(&self, id: &str) -> PathBuf {
        self.data_dir
            .join("cache")
            .join("plugin-logs")
            .join(format!("{id}.log"))
    }

    /// 导入用户插件 zip（根目录或唯一子目录内含 plugin.toml），返回插件 id。
    /// 与内置插件或已安装插件同 id 时拒绝；解压走 `extract_zip_safe`（禁符号链接/路径穿越）。
    pub fn import_zip(&self, bytes: &[u8]) -> Result<String> {
        fs::create_dir_all(&self.plugins_dir)?;
        let staging = self
            .plugins_dir
            .join(format!(".staging-{}", random_hex(6)));
        fs::create_dir_all(&staging)?;
        let res = (|| -> Result<String> {
            extract_zip_safe(bytes, &staging)?;
            let mut root = staging.clone();
            if !root.join("plugin.toml").is_file() {
                let subdirs: Vec<PathBuf> = fs::read_dir(&staging)?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                if subdirs.len() == 1 && subdirs[0].join("plugin.toml").is_file() {
                    root = subdirs[0].clone();
                } else {
                    bail!("zip 内未找到 plugin.toml");
                }
            }
            let text = fs::read_to_string(root.join("plugin.toml"))?;
            let manifest = PluginManifest::parse(&text)?;
            let id = manifest.id.clone();
            if builtin_handler(&id).is_some() {
                bail!("插件 id 与内置插件冲突: {id}");
            }
            if self.plugins_dir.join(&id).is_dir() {
                bail!("插件 {id} 已存在，请先删除或更换 id");
            }
            if !manifest.entry.trim().is_empty() && !root.join(manifest.entry.trim()).is_file() {
                bail!("插件声明了 entry = \"{}\"，但 zip 内没有该文件", manifest.entry);
            }
            let dest = self.plugins_dir.join(&id);
            fs::rename(&root, &dest).with_context(|| format!("移动到 {} 失败", dest.display()))?;
            Ok(id)
        })();
        let _ = fs::remove_dir_all(&staging);
        res
    }

    /// 删除用户插件目录（内置插件拒绝删除）。
    pub fn delete_plugin(&self, id: &str) -> Result<()> {
        if !is_valid_id(id) {
            bail!("非法插件 id: {id}");
        }
        if builtin_handler(id).is_some() {
            bail!("内置插件不可删除: {id}");
        }
        let dir = self.plugins_dir.join(id);
        if !dir.is_dir() {
            bail!("插件不存在: {id}");
        }
        fs::remove_dir_all(&dir).with_context(|| format!("删除 {} 失败", dir.display()))?;
        Ok(())
    }

    /// 站点信息 JSON（供插件 `site_info` 使用）。
    pub async fn site_info_json(&self, db: &Db) -> String {
        self.site_json(db).await
    }

    async fn site_json(&self, db: &Db) -> String {
        let opts = repo::opt_all(db).await.unwrap_or_default();
        let admin_mail: Option<String> =
            sqlx::query_scalar("SELECT mail FROM users WHERE role = 'admin' AND activated = 1 ORDER BY id LIMIT 1")
                .fetch_optional(&db.pool)
                .await
                .ok()
                .flatten();
        let v = serde_json::json!({
            "site_name": opts.get("site_name").cloned().unwrap_or_default(),
            "site_url": opts.get("site_url").cloned().unwrap_or_default(),
            "admin_mail": admin_mail.unwrap_or_default(),
            "version": pagella_core::version::APP_VERSION,
            "theme": opts.get("theme").cloned().unwrap_or_else(|| "default".to_string()),
            "timezone": opts.get("site_timezone").cloned().unwrap_or_else(|| "UTC".to_string()),
            "permalink_pattern": opts.get("permalink_pattern").cloned().unwrap_or_else(|| "/{slug}/".to_string()),
        });
        v.to_string()
    }

    fn record_failure(&self, e: &PluginEntry, msg: &str) {
        let n = e.failures.fetch_add(1, Ordering::Relaxed) + 1;
        append_plugin_log(&self.data_dir, &e.manifest.id, "error", msg);
        tracing::warn!("插件 {} 调用失败({n}/{BREAKER_FAILS}): {msg}", e.manifest.id);
        if n >= BREAKER_FAILS {
            e.failures.store(0, Ordering::Relaxed);
            e.open_until.store(now() + BREAKER_SECS, Ordering::Relaxed);
            append_plugin_log(
                &self.data_dir,
                &e.manifest.id,
                "warn",
                &format!("连续失败 {BREAKER_FAILS} 次，熔断 {BREAKER_SECS}s"),
            );
        }
    }

    async fn invoke_one(
        &self,
        e: &PluginEntry,
        hook: &str,
        input: &str,
        db: &Db,
        site_json: &str,
    ) -> Option<String> {
        self.invoke_one_outcome(e, hook, input, db, site_json).await.out()
    }

    /// `invoke_one` 的三态实现：正常路径与既有调用方仍取 `out`；生命周期钩子需要额外知道
    /// 「确实执行成功」与「未执行」（未声明钩子 / 缺权限 / 熔断打开）以及「执行失败」
    /// （返回错误 / 超时），以决定是否落已安装标记。
    async fn invoke_one_outcome(
        &self,
        e: &PluginEntry,
        hook: &str,
        input: &str,
        db: &Db,
        site_json: &str,
    ) -> InvokeOutcome {
        if !e.enabled {
            return InvokeOutcome::skipped();
        }
        let Some(handler) = e.handler.as_ref() else {
            return InvokeOutcome::skipped();
        };
        if !e.manifest.hooks.iter().any(|h| h == hook) {
            return InvokeOutcome::skipped();
        }
        // 钩子与权限对应关系：定时钩子需 cron；后台界面类钩子需 admin_page
        if let Some(cap) = hook_required_cap(hook) {
            if !e.caps.contains(cap) {
                return InvokeOutcome::skipped();
            }
        }
        if now() < e.open_until.load(Ordering::Relaxed) {
            return InvokeOutcome::skipped();
        }
        let host = HostCtx {
            db: db.clone(),
            plugin_id: e.manifest.id.clone(),
            settings: e.settings.clone(),
            caps: e.caps.clone(),
            data_dir: self.data_dir.clone(),
            site: site_json.to_string(),
            mail: self.mail.read().unwrap_or_else(|e| e.into_inner()).clone(),
        };
        let limit_ms = e.call_timeout_ms();
        match tokio::time::timeout(
            Duration::from_millis(limit_ms),
            handler.call(&host, hook, input),
        )
        .await
        {
            Ok(Ok(out)) => {
                e.failures.store(0, Ordering::Relaxed);
                InvokeOutcome::ok(out)
            }
            Ok(Err(err)) => {
                self.record_failure(e, &format!("钩子 {hook} 返回错误: {err}"));
                InvokeOutcome::err(format!("钩子 {hook} 返回错误: {err}"))
            }
            Err(_) => {
                self.record_failure(e, &format!("钩子 {hook} 超过 {limit_ms}ms 超时"));
                InvokeOutcome::err(format!("钩子 {hook} 超过 {limit_ms}ms 超时"))
            }
        }
    }

    /// 过滤类钩子：按序链式替换，返回最终字符串。
    pub async fn run_filter(&self, hook: &str, db: &Db, input: &str) -> String {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut cur = input.to_string();
        let mut site: Option<String> = None;
        for e in set.entries.iter() {
            if !(e.enabled && e.handler.is_some()) {
                continue;
            }
            if !e.manifest.hooks.iter().any(|h| h == hook) {
                continue;
            }
            if site.is_none() {
                site = Some(self.site_json(db).await);
            }
            let site_s = site.clone().unwrap_or_default();
            if let Some(out) = self.invoke_one(e, hook, &cur, db, &site_s).await {
                cur = out;
            }
        }
        cur
    }

    /// 动作类钩子：忽略返回值。
    pub async fn run_action(&self, hook: &str, db: &Db, input: &str) {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut site: Option<String> = None;
        for e in set.entries.iter() {
            if !(e.enabled && e.handler.is_some()) {
                continue;
            }
            if !e.manifest.hooks.iter().any(|h| h == hook) {
                continue;
            }
            if site.is_none() {
                site = Some(self.site_json(db).await);
            }
            let site_s = site.clone().unwrap_or_default();
            let _ = self.invoke_one(e, hook, input, db, &site_s).await;
        }
    }

    /// `admin.page` 钩子：取指定插件返回的后台片段 HTML。
    pub async fn admin_page(&self, id: &str, db: &Db, input: &str) -> Option<String> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let e = set.entries.iter().find(|e| e.manifest.id == id)?;
        if !e.enabled || !e.caps.contains("admin_page") {
            return None;
        }
        let site = self.site_json(db).await;
        self.invoke_one(e, sdk::HOOK_ADMIN_PAGE, input, db, &site).await
    }

    /// `filter.theme_region`：拼接指定主题区域的插件输出 HTML（按插件 id 顺序链式累积）。
    pub async fn run_theme_region(&self, db: &Db, name: &str, extra: &serde_json::Value) -> String {
        if !self.has_hook(sdk::HOOK_FILTER_THEME_REGION) {
            return String::new();
        }
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut site: Option<String> = None;
        let mut cur = String::new();
        for e in set.entries.iter() {
            if !(e.enabled && e.handler.is_some()) {
                continue;
            }
            if !e.manifest.hooks.iter().any(|h| h == sdk::HOOK_FILTER_THEME_REGION) {
                continue;
            }
            if site.is_none() {
                site = Some(self.site_json(db).await);
            }
            let mut inp = serde_json::Map::new();
            inp.insert("name".into(), serde_json::json!(name));
            inp.insert("html".into(), serde_json::json!(cur));
            if let Some(o) = extra.as_object() {
                for (k, v) in o {
                    inp.insert(k.clone(), v.clone());
                }
            }
            let input = serde_json::Value::Object(inp).to_string();
            let site_s = site.clone().unwrap_or_default();
            if let Some(out) = self.invoke_one(e, sdk::HOOK_FILTER_THEME_REGION, &input, db, &site_s).await {
                let next = match serde_json::from_str::<serde_json::Value>(&out) {
                    Ok(serde_json::Value::Object(map)) => map
                        .get("html")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    Ok(serde_json::Value::String(s)) => Some(s),
                    _ => Some(out),
                };
                if let Some(n) = next {
                    cur = n;
                }
            }
        }
        cur
    }

    /// `filter.admin_post_save`：收集后台元盒字段（input `{post_id,type,status,fields}` → 输出 `{"fields": {…}}`）。
    pub async fn admin_post_save_fields(
        &self,
        db: &Db,
        post_id: i64,
        kind: &str,
        status: &str,
        base_fields: &std::collections::HashMap<String, String>,
    ) -> std::collections::HashMap<String, String> {
        let mut out_fields = base_fields.clone();
        if !self.has_hook(sdk::HOOK_FILTER_ADMIN_POST_SAVE) {
            return out_fields;
        }
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut site: Option<String> = None;
        for e in set.entries.iter() {
            if !(e.enabled && e.handler.is_some()) {
                continue;
            }
            if !e.manifest.hooks.iter().any(|h| h == sdk::HOOK_FILTER_ADMIN_POST_SAVE) {
                continue;
            }
            if site.is_none() {
                site = Some(self.site_json(db).await);
            }
            let input = serde_json::json!({
                "post_id": post_id,
                "type": kind,
                "status": status,
                "fields": out_fields,
            })
            .to_string();
            let site_s = site.clone().unwrap_or_default();
            if let Some(out) = self.invoke_one(e, sdk::HOOK_FILTER_ADMIN_POST_SAVE, &input, db, &site_s).await {
                if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&out) {
                    if let Some(serde_json::Value::Object(fs)) = map.get("fields") {
                        for (k, v) in fs {
                            let val = match v {
                                serde_json::Value::String(x) => x.clone(),
                                serde_json::Value::Null => String::new(),
                                other => other.to_string(),
                            };
                            out_fields.insert(k.clone(), val);
                        }
                    }
                }
            }
        }
        out_fields
    }

    /// `api.route`：调用插件的 JSON API 处理器（需启用、声明 `api` 权限并挂载该钩子）。
    pub async fn api_route(&self, id: &str, db: &Db, input: &str) -> Option<String> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let e = set.entries.iter().find(|e| e.manifest.id == id)?;
        if !e.enabled || e.handler.is_none() || !e.caps.contains("api") {
            return None;
        }
        if !e.manifest.hooks.iter().any(|h| h == sdk::HOOK_API_ROUTE) {
            return None;
        }
        let site = self.site_json(db).await;
        self.invoke_one(e, sdk::HOOK_API_ROUTE, input, db, &site).await
    }

    /// 卸载插件：先触发 `lifecycle.uninstall`（仍启用时），再删目录、清任务与插件选项。
    pub async fn uninstall_plugin(&self, id: &str, db: &Db) -> Result<()> {
        let set = self.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(e) = set.entries.iter().find(|e| e.manifest.id == id) {
            if e.enabled && e.handler.is_some() {
                let site = self.site_json(db).await;
                let inp = serde_json::json!({"plugin_id": id}).to_string();
                let _ = self.invoke_one(e, sdk::HOOK_LIFECYCLE_UNINSTALL, &inp, db, &site).await;
            }
        }
        self.delete_plugin(id)?;
        let _ = repo::task_cancel_all(db, id).await;
        let _ = repo::opt_delete_prefix(db, &format!("plugin.{id}.")).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// has_hook 位图：≤64 完整覆盖时位图查询与 HashSet 一致；>64 溢出回退 HashSet。
    #[test]
    fn hook_bitmap_matches_set_and_overflow_falls_back() {
        let hooks: HashSet<String> = ["filter.title", "action.post.published", "filter.content"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let set = PluginSet::new(Vec::new(), hooks);
        assert!(set.hook_bits_complete);
        for h in ["filter.title", "action.post.published", "filter.content"] {
            let bit = set.hook_index[h];
            assert_ne!(set.hook_bits.load(Ordering::Relaxed) & (1u64 << bit), 0, "{h} 应置位");
        }
        assert!(!set.hook_index.contains_key("filter.nope"));
        // 溢出：65 种钩子 → 不完整，has_hook 回退路径必须仍正确（含第 65 个）；
        // 走 Engine 公开面验证一遍（空引擎 false；换集后 true）。
        let many: HashSet<String> = (0..65).map(|i| format!("hook.{i}")).collect();
        let set2 = PluginSet::new(Vec::new(), many);
        assert!(!set2.hook_bits_complete);
        assert!(set2.hooks.contains("hook.64"));
        let eng = PluginEngine::new(PathBuf::from("."), PathBuf::from("."));
        assert!(!eng.has_hook("hook.0"));
        *eng.state.write().unwrap() = Arc::new(set2);
        assert!(eng.has_hook("hook.64"));
        assert!(eng.has_hook("hook.0"));
        assert!(!eng.has_hook("hook.absent"));
    }

    #[test]
    fn code_copy_wraps_pre_blocks() {
        let out = wrap_pre_blocks("<p>x</p><pre class=\"code\"><code>fn</code></pre><pre>y</pre>").unwrap();
        assert_eq!(out.matches("data-code-copy").count(), 2);
        assert_eq!(out.matches("</div>").count(), 2);
        assert!(wrap_pre_blocks("<p>no code</p>").is_none());
    }

    /// 生命周期落标记判定（审计 #3）：执行失败不落标记，未声明/成功才落。
    #[test]
    fn lifecycle_hook_blocked_matrix() {
        let ok = InvokeOutcome::ok(None);
        let skipped = InvokeOutcome::skipped();
        let err = InvokeOutcome::err("boom".to_string());
        // 未声明该钩子：恒不拦截（保持既有「无事可做直接标记」路径），熔断开也不例外
        assert!(!lifecycle_hook_blocked(false, false, &ok));
        assert!(!lifecycle_hook_blocked(false, true, &skipped));
        assert!(!lifecycle_hook_blocked(false, false, &err));
        // 已声明：成功落标记；执行失败（错误/超时）拦截；熔断开时压根没执行也拦截待重试
        assert!(!lifecycle_hook_blocked(true, false, &ok));
        assert!(lifecycle_hook_blocked(true, false, &err));
        assert!(lifecycle_hook_blocked(true, true, &skipped));
        // 已声明且熔断开但outcome 为 Ok 不可能出现（invoke 会先短路 Skipped）；真出现则放行
        assert!(!lifecycle_hook_blocked(true, true, &ok));
        // 既有 invoke_one 语义不变：成功取输出，Skipped/Err 均为 None
        assert_eq!(InvokeOutcome::ok(Some("x".to_string())).out(), Some("x".to_string()));
        assert_eq!(skipped.out(), None);
        assert_eq!(err.out(), None);
    }

    /// 端到端：lifecycle.install 钩子返回错误时不写 installed/版本标记（重试可达）；
    /// 钩子成功后写标记。进程插件用真实可执行脚本（entry 指向 `#!/bin/sh`），
    /// 清单 hooks 声明 lifecycle.install。失败脚本首调 exit 1、后续（标记文件存在时）exit 0，
    /// 借此验证第二次 reload 能重试并最终落标记。
    #[tokio::test]
    async fn lifecycle_failed_hook_defers_installed_mark() {
        let base = std::env::temp_dir().join(format!("pagella-lifecycle-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let plugins_dir = base.join("resources").join("plugins");
        let data_dir = base.join("data");
        let plug_dir = plugins_dir.join("failplug");
        fs::create_dir_all(&plug_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        // 插件脚本：input 经 stdin 读入；标记文件不存在 → 首次失败并建标记，二次成功。
        fs::write(
            plug_dir.join("plug.sh"),
            "#!/bin/sh\ncat >/dev/null\nMARK=$(dirname \"$0\")/ran-once\nif [ -e \"$MARK\" ]; then exit 0; fi\ntouch \"$MARK\"\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(plug_dir.join("plug.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let manifest_toml = format!(
            "id = \"failplug\"\nname = \"Fail Plug\"\nversion = \"1.2.3\"\napi = {}\nentry = \"plug.sh\"\nhooks = [\"lifecycle.install\"]\ncapabilities = []\n",
            sdk::API
        );
        fs::write(plug_dir.join("plugin.toml"), manifest_toml).unwrap();

        let db_path = base.join("test.db");
        let db = Db::connect(&db_path, 5000).await.unwrap();
        db.migrate().await.unwrap();
        repo::opt_set(&db, "plugin.failplug.enabled", "1").await.unwrap();

        let engine = PluginEngine::new(plugins_dir.clone(), data_dir.clone());

        // 第一次 reload：钩子 exit 1 → 不写 installed / version 标记
        engine.reload(&db).await.unwrap();
        assert_eq!(
            repo::opt_get(&db, "plugin.failplug.installed").await.unwrap(),
            None,
            "install 钩子失败后不得写入 installed=1"
        );
        assert_eq!(
            repo::opt_get(&db, "plugin.failplug.version").await.unwrap(),
            None,
            "install 钩子失败后不得写入版本号"
        );

        // 第二次 reload：脚本 exit 0 → 落标记
        engine.reload(&db).await.unwrap();
        assert_eq!(
            repo::opt_get(&db, "plugin.failplug.installed").await.unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(
            repo::opt_get(&db, "plugin.failplug.version").await.unwrap().as_deref(),
            Some("1.2.3")
        );

        let _ = fs::remove_dir_all(&base);
    }
}
