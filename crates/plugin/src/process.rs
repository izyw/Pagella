//! 外部进程插件运行时（任意语言）。
//!
//! 第三方开发者用 Python / Node.js / PHP / 可执行文件写插件：`plugin.toml` 声明
//! `entry = "plugin.py"`。支持两种通信模式：
//!
//! 1. **单次模式（默认，兼容旧插件）**：宿主每次钩子调用启动一次子进程，经 stdin 传入
//!    一个 JSON 请求（写完关闭 stdin），从 stdout 读取一个 JSON 响应。
//! 2. **常驻模式（`plugin.toml` 写 `stream = true`）**：宿主为每个插件维护最多
//!    `MAX_STREAM_WORKERS` 个常驻工作进程，多个钩子调用复用同一进程；每个请求/响应
//!    是一行 JSON（NDJSON）：写一行请求到 stdin，读一行响应自 stdout；空闲超过
//!    `STREAM_IDLE_SECS` 秒自动回收，超时/异常退出后自动重建。常驻模式下插件还可
//!    在给出最终响应前向宿主发起**回调**（见下），用于 `kv`/`http`/`mail` 宿主能力。
//!
//! 请求（一行 JSON，单次模式为整个 stdin）：
//! ```json
//! {
//!   "api": 1, "plugin_id": "demo", "hook": "filter.content", "stream": true,
//!   "input": { "post_id": 1, "html": "<p>..</p>" },   // 原钩子入参（能解析为 JSON 则为值，否则为字符串）
//!   "settings": { "key": "value" },
//!   "site": { "site_name": "..", "site_url": "..", "admin_mail": "..", "version": "..", "theme": "..", "timezone": ".." },
//!   "kv": { "key": "value" }                            // 仅声明 capabilities = ["kv"] 时提供
//! }
//! ```
//!
//! 响应（一行 JSON；也可直接输出裸文本）：
//! ```json
//! {
//!   "output": { "html": "<p>..</p>" },   // 过滤钩子的改写结果；字符串直接使用；动作钩子忽略
//!   "kv_set": { "k": "v" },              // 需 kv 权限
//!   "kv_incr": { "stat:blocked": 1 },    // 需 kv 权限；原子自增，并发安全
//!   "kv_delete": ["k"],                  // 需 kv 权限
//!   "log": [{ "level": "info", "message": "..." }]
//! }
//! ```
//! 兼容简写：不带 `output`、只输出含 `html`/`title`/`text`/`xml`/`excerpt` 的对象，或直接输出
//! 裸文本（仅过滤钩子生效）；输出为空表示不修改。
//!
//! 常驻模式回调（单次模式不支持，因为 stdin 已关闭）：插件在处理一个请求期间可输出回调行，
//! 宿主执行后把结果行写回 stdin，插件读到结果后继续处理，最后再输出正常响应行。
//! 插件 → 宿主：
//! ```json
//! {"call": {"id": 1, "op": "kv_incr", "key": "stat:blocked", "delta": 1}}
//! {"call": {"id": 2, "op": "http_get", "url": "http://example.com/api"}}
//! {"call": {"id": 3, "op": "mail_send", "to": "a@b.c", "subject": "..", "body": ".."}}
//! ```
//! 宿主 → 插件：
//! ```json
//! {"call_result": {"id": 1, "ok": true, "value": 3}}
//! {"call_result": {"id": 2, "ok": false, "error": "capability http: ..."}}
//! ```
//! 支持的 `op`：`kv_get`(key)、`kv_set`(key, value)、`kv_incr`(key, delta)、`kv_delete`(key)、
//! `kv_list`(prefix)、`http_get`(url)、`http_post`(url, body)、`mail_send`(to, subject, body)。
//! 每个 op 按插件声明的 `capabilities` 鉴权；单次请求最多 `MAX_CALLBACKS_PER_CALL` 次回调。

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};

use crate::manifest::PluginManifest;

/// 进程插件默认/上限超时（毫秒）。
pub const DEFAULT_PROCESS_TIMEOUT_MS: u64 = 2000;
pub const MAX_PROCESS_TIMEOUT_MS: u64 = 5000;
/// 子进程 stdout 大小上限（字节；常驻模式按单行响应计）。
pub const MAX_STDOUT_BYTES: usize = 2 * 1024 * 1024;
/// 常驻模式每个插件的最大工作进程数（并发调用超过时排队等待空闲进程）。
pub const MAX_STREAM_WORKERS: usize = 4;
/// 常驻工作进程空闲多久后被回收（秒）。
pub const STREAM_IDLE_SECS: u64 = 120;
/// 单次钩子调用内允许的宿主回调次数上限。
pub const MAX_CALLBACKS_PER_CALL: usize = 32;

/// 解析后的启动命令：`program` + `args`。
#[derive(Debug, Clone)]
pub struct ProcSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// 可执行解释器的后缀映射（按顺序尝试）。
fn interpreters_for(ext: &str) -> Option<&'static [&'static str]> {
    match ext {
        "py" => Some(&["python", "python3"]),
        "js" | "mjs" | "cjs" => Some(&["node"]),
        "php" => Some(&["php"]),
        "sh" => Some(&["sh", "bash"]),
        "ps1" => Some(&["powershell", "pwsh"]),
        _ => None,
    }
}

/// 在 PATH 里查找可执行文件（Windows 按 PATHEXT 补后缀）。
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string());
        let mut v = vec![String::new()];
        v.extend(pathext.split(';').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()));
        v
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&paths) {
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// 把清单里的 `entry` 解析成实际启动命令。返回 `Err(原因)` 供后台展示与日志。
pub fn resolve_command(dir: &Path, entry: &str) -> Result<ProcSpec, String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err("plugin.toml 未声明 entry".to_string());
    }
    if entry.contains("..") || Path::new(entry).is_absolute() {
        return Err("entry 必须是插件目录内的相对路径".to_string());
    }
    let path = dir.join(entry);
    if !path.is_file() {
        return Err(format!("entry 文件不存在: {entry}"));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "wasm" {
        return Err(
            "entry=.wasm 需要 WASM 组件运行时（当前版本未启用）；请改用 .py/.js/.php/.sh/可执行文件（runtime=process）"
                .to_string(),
        );
    }
    let entry_abs = path.to_string_lossy().to_string();
    match interpreters_for(&ext) {
        Some(cands) => {
            if cfg!(windows) && ext == "sh" {
                return Err("Windows 上不支持 .sh 入口，请改用 .py / .js / .exe".to_string());
            }
            for name in cands {
                if let Some(prog) = find_in_path(name) {
                    return Ok(ProcSpec {
                        program: prog.to_string_lossy().to_string(),
                        args: vec![entry_abs],
                    });
                }
            }
            Err(format!(
                "未在 PATH 找到解释器（尝试：{}）；请安装对应运行时或换用可执行文件",
                cands.join(" / ")
            ))
        }
        None => {
            if cfg!(windows) && !matches!(ext.as_str(), "exe" | "cmd" | "bat" | "com") {
                return Err(format!("Windows 上无法直接执行 .{ext} 文件，请使用 .py/.js/.exe"));
            }
            Ok(ProcSpec { program: entry_abs, args: Vec::new() })
        }
    }
}

/// 进程插件处理器：保存启动命令与工作目录。
/// `stream = false` 时每次调用启动一次子进程；`stream = true` 时使用常驻工作进程池。
pub struct ProcessPlugin {
    spec: ProcSpec,
    dir: PathBuf,
    plugin_id: String,
    stream: bool,
    pool: Option<Arc<StreamPool>>,
}

impl ProcessPlugin {
    pub fn new(spec: ProcSpec, dir: PathBuf, plugin_id: String, stream: bool) -> Self {
        let pool = if stream {
            Some(Arc::new(StreamPool {
                spec: spec.clone(),
                dir: dir.clone(),
                plugin_id: plugin_id.clone(),
                idle: std::sync::Mutex::new(Vec::new()),
                home_rt: std::sync::Mutex::new(None),
                permits: Arc::new(Semaphore::new(MAX_STREAM_WORKERS)),
                worker_seq: AtomicU64::new(0),
            }))
        } else {
            None
        };
        ProcessPlugin { spec, dir, plugin_id, stream, pool }
    }
}

/// 由清单与目录构建进程插件处理器；失败返回原因（该插件会被标记 runnable=false）。
pub fn build_handler(dir: &Path, manifest: &PluginManifest) -> Result<Arc<dyn NativePlugin>, String> {
    match manifest.runtime.as_deref().map(str::trim) {
        Some("wasm") => {
            return Err("plugin.toml 声明 runtime=\"wasm\"：WASM 组件运行时当前未启用".to_string());
        }
        Some("native") => return Err("runtime=\"native\" 仅内置插件可用".to_string()),
        _ => {}
    }
    let spec = resolve_command(dir, &manifest.entry)?;
    let stream = manifest.stream.unwrap_or(false);
    Ok(Arc::new(ProcessPlugin::new(spec, dir.to_path_buf(), manifest.id.clone(), stream)))
}

/// 把宿主设置、站点信息与（有权限时的）kv 快照组装成请求 JSON。
async fn build_request(
    host: &dyn HostApi,
    plugin_id: &str,
    hook: &str,
    input: &str,
    stream: bool,
) -> String {
    let input_v: Value = serde_json::from_str(input)
        .unwrap_or_else(|_| Value::String(input.to_string()));
    let site_v: Value =
        serde_json::from_str(&host.site_info()).unwrap_or(Value::Null);
    let settings: serde_json::Map<String, Value> = host
        .settings_all()
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    let mut req = serde_json::Map::new();
    req.insert("api".into(), Value::from(1));
    req.insert("plugin_id".into(), Value::from(plugin_id));
    req.insert("hook".into(), Value::from(hook));
    req.insert("stream".into(), Value::Bool(stream));
    req.insert("input".into(), input_v);
    req.insert("settings".into(), Value::Object(settings));
    req.insert("site".into(), site_v);
    if host.has_cap("kv") {
        let entries = host.kv_list_prefix("").await.unwrap_or_default();
        let kv: serde_json::Map<String, Value> = entries
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        req.insert("kv".into(), Value::Object(kv));
    }
    Value::Object(req).to_string()
}

/// 启动子进程并配置公共参数（管道、工作目录、环境变量、Windows 隐藏窗口）。
fn env_allow_cell() -> &'static RwLock<Vec<String>> {
    static C: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    C.get_or_init(|| RwLock::new(Vec::new()))
}

fn http_allow_cell() -> &'static RwLock<Vec<String>> {
    static C: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    C.get_or_init(|| RwLock::new(Vec::new()))
}

/// B7：设置插件进程环境白名单与插件外呼域名白名单（由宿主从 `[plugin]` 配置注入）。
pub fn set_plugin_policy(env_allow: Vec<String>, http_allow: Vec<String>) {
    if let Ok(mut g) = env_allow_cell().write() {
        *g = env_allow.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    if let Ok(mut g) = http_allow_cell().write() {
        *g = http_allow.into_iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    }
}

/// 插件外呼域名是否允许（空清单 = 允许公网域名、拒绝私网/回环/链路本地/云元数据目标；
/// 非空 = 精确或子域匹配）。保留旧语义签名仅作域名层判断：调用方应改走
/// [`check_outbound_url`] 做完整校验（白名单 + 私网封堵 + DNS 解析钉 IP）。
fn http_host_allowed(url: &str) -> bool {
    host_allowed_by_allowlist(url, &http_allow_list())
}

/// 当前生效的 `plugin.http_allow` 快照（小写归一化在 [`set_plugin_policy`] 时已完成）。
pub(crate) fn http_allow_list() -> Vec<String> {
    match http_allow_cell().read() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

/// 目标 URL 解析结果（已校验的出站目标）。
#[derive(Debug, Clone)]
pub struct ValidatedTarget {
    /// 目标主机名（IPv6 为不带方括号的地址文本；域名为小写）。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 解析并校验通过的全部目标地址（已钉死，调用方必须直连这些地址，不得再按域名解析）。
    pub addrs: Vec<SocketAddr>,
}

impl ValidatedTarget {
    /// 第一个目标地址（调用方一般直连此地址即可）。
    pub fn first_addr(&self) -> SocketAddr {
        self.addrs[0]
    }
}

/// 解析出站 URL 的 scheme 与目标主机，返回 `(scheme 小写, host 小写, port, 是否显式端口)`。
/// 支持 http/https、IPv6 方括号；拒绝含 userinfo（`user@`）的 URL（与 httpc 的解析口径一致）。
fn parse_outbound_url(url: &str) -> Result<(String, String, u16, bool), String> {
    let u = url.trim();
    if u.len() > 2048 {
        return Err("URL 过长（上限 2048 字节）".to_string());
    }
    let lower = u.to_ascii_lowercase();
    let (scheme, default_port, rest) = if lower.starts_with("http://") {
        ("http".to_string(), 80u16, &u[7..])
    } else if lower.starts_with("https://") {
        ("https".to_string(), 443u16, &u[8..])
    } else {
        return Err("URL 必须以 http:// 或 https:// 开头".to_string());
    };
    let authority = match rest.find(['/', '?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };
    if authority.is_empty() {
        return Err("URL 缺少主机名".to_string());
    }
    if authority.contains('@') {
        return Err("URL 不允许包含用户名或密码".to_string());
    }
    let (host, port, explicit) = if let Some(after) = authority.strip_prefix('[') {
        let Some(end) = after.find(']') else {
            return Err("IPv6 地址格式错误".to_string());
        };
        let host = after[..end].to_string();
        let (port, explicit) = match after[end + 1..].strip_prefix(':') {
            Some(p) if !p.is_empty() => (
                p.parse::<u16>().map_err(|_| "端口非法".to_string())?,
                true,
            ),
            _ => (default_port, false),
        };
        (host, port, explicit)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => (
                h.to_string(),
                p.parse::<u16>().map_err(|_| "端口非法".to_string())?,
                true,
            ),
            _ => (authority.to_string(), default_port, false),
        }
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("主机名非法".to_string());
    }
    if port == 0 {
        return Err("端口非法".to_string());
    }
    Ok((scheme, host.to_ascii_lowercase(), port, explicit))
}

/// 禁止直达的私网 / 回环 / 链路本地 / 保留段（云元数据 169.254.169.254 落在链路本地段内）。
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            // 0.0.0.0/8（含 unspecified 0.0.0.0）与 100.64.0.0/10（CGNAT）需手工判定，
            // 其余可用 std 的分类方法覆盖。
            if o[0] == 0 {
                return true;
            }
            if o[0] == 100 && (64..=127).contains(&o[1]) {
                return true;
            }
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            // ::1 回环、:: 未指定、fc00::/7 唯一本地、fe80::/10 链路本地、多播 ff00::/8。
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            let seg = v6.segments();
            if (seg[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            if (seg[0] & 0xffc0) == 0xfe80 {
                return true;
            }
            // IPv4-mapped（::ffff:a.b.c.d）：按内嵌 IPv4 段判定，避免绕过。
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            false
        }
    }
}

/// 主机名是否被 `plugin.http_allow` 允许（域名层判断，不做 DNS/私网校验）。
/// - 空名单：返回 `true`——注意空名单**不再等于全放行**；私网/回环目标由
///   [`check_outbound_url`] 在此之后统一否决（见下）。
/// - 非空名单：精确匹配或子域匹配（大小写不敏感；名单条目本身比较前已在注入时归一化为小写）。
pub(crate) fn host_allowed_by_allowlist(url: &str, allow: &[String]) -> bool {
    if allow.is_empty() {
        return true;
    }
    match parse_outbound_url(url) {
        Ok((_, host, _, _)) => allow
            .iter()
            .any(|a| host == *a || host.ends_with(&format!(".{a}"))),
        Err(_) => false,
    }
}

/// 给定解析地址列表是否全部落入被阻止段（空列表视为未解析成功，按拒绝处理由调用方判断）。
fn any_blocked_ip(addrs: &[SocketAddr]) -> Option<IpAddr> {
    addrs.iter().map(|a| a.ip()).find(|ip| is_blocked_ip(*ip))
}

/// 返回 curl `--resolve` 条目：`host:port:ip`（IPv6 地址不带方括号，实测 curl 接受该写法）。
/// 目标本身是 IP 字面量时返回 `None`（无需 resolve，curl 不会再解析域名）。
pub(crate) fn resolve_entries(t: &ValidatedTarget) -> Option<Vec<String>> {
    if t.host.parse::<IpAddr>().is_ok() {
        return None;
    }
    let mut v: Vec<String> = Vec::new();
    for a in &t.addrs {
        v.push(format!("{}:{}:{}", t.host, t.port, a.ip()));
    }
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// 插件出站 HTTP(S) 的统一校验：白名单 + 私网封堵 + DNS 解析钉 IP。
///
/// 语义（与 [`set_plugin_policy`] 注入的 `plugin.http_allow` 对应）：
/// 1. 先过域名白名单：非空名单须精确或子域匹配；空名单允许公网域名（**空名单不再等于全放行**）。
/// 2. 再把目标解析为 IP 并校验：IP 字面量直接按段判断；域名走 `tokio::net::lookup_host`，
///    **全部**解析地址只要有一个落入禁止段（127.0.0.0/8、10.0.0.0/8、172.16.0.0/12、
///    192.168.0.0/16、169.254.0.0/16、0.0.0.0/8、100.64.0.0/10、::1、fc00::/7、fe80::/10、:: 等）即拒绝。
/// 3. 例外开关：名单里**显式**写了目标主机名（`localhost` 或内网域名）时允许其解析到私网（本地开发留口）；
///    名单里写 IP 字面量时精确匹配放行。
///
/// DNS 解析失败按拒绝处理（不回退为放行）。返回的 [`ValidatedTarget`] 已钉死 IP，
/// 调用方应直连其 `addrs`，禁止再按域名二次解析（防 DNS rebinding）。
pub async fn check_outbound_url(url: &str) -> Result<ValidatedTarget, String> {
    check_outbound_url_with_allow(url, &http_allow_list()).await
}

/// [`check_outbound_url`] 的可测版本：显式传入白名单（生产路径用进程级注入的名单）。
pub(crate) async fn check_outbound_url_with_allow(
    url: &str,
    allow: &[String],
) -> Result<ValidatedTarget, String> {
    let (_scheme, host, port, _explicit) = parse_outbound_url(url)?;
    // 1) 域名白名单层
    if !host_allowed_by_allowlist(url, allow) {
        return Err(format!(
            "目标域名不在 plugin.http_allow 白名单内：{url}"
        ));
    }
    // 例外开关：名单显式包含该主机名（含 IP 字面量精确匹配）时，允许解析到私网段。
    let explicitly_allowed = allow.iter().any(|a| host == *a);
    let ip_literal = host.parse::<IpAddr>().ok();
    // IP 字面量：直接按段判断（名单含该字面量则精确放行）。
    if let Some(ip) = ip_literal {
        if !explicitly_allowed && is_blocked_ip(ip) {
            return Err(format!(
                "目标 {host} 指向私网/回环/链路本地地址，已被拒绝（{ip}）；如需本地调试，请把该主机名或 IP 显式加入 plugin.http_allow"
            ));
        }
        return Ok(ValidatedTarget {
            host: host.clone(),
            port,
            addrs: vec![SocketAddr::new(ip, port)],
        });
    }
    // 域名：解析并校验全部地址；名单显式包含该域名时跳过私网封堵（本地开发留口）。
    let mut addrs: Vec<SocketAddr> = match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(it) => it.collect(),
        Err(e) => {
            return Err(format!("DNS 解析失败，已拒绝出站（{host}）：{e}"));
        }
    };
    if addrs.is_empty() {
        return Err(format!("DNS 解析无结果，已拒绝出站：{host}"));
    }
    if !explicitly_allowed {
        if let Some(bad) = any_blocked_ip(&addrs) {
            return Err(format!(
                "目标域名 {host} 解析到私网/回环/链路本地地址 {bad}，已被拒绝出站；如需访问内网，请把该域名显式加入 plugin.http_allow"
            ));
        }
    }
    addrs.dedup();
    Ok(ValidatedTarget { host, port, addrs })
}

/// B7：插件进程环境隔离 —— 先清空宿主环境，只保留最小运行必需变量 + `plugin.env_allow` + PAGELLA_PLUGIN_*。
fn base_command(spec: &ProcSpec, dir: &Path, plugin_id: &str, stream: bool) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear();
    for key in ["PATH", "HOME", "TMPDIR", "LANG", "TZ", "LC_ALL", "USER"] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    // Python 插件在 Windows 默认按本地代码页写 stdout，会导致 JSON 中文乱码：强制 UTF-8 模式
    cmd.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
    #[cfg(windows)]
    for key in ["SYSTEMROOT", "SystemRoot", "PATHEXT", "TEMP", "TMP", "USERPROFILE", "COMPUTERNAME"] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    let extra: Vec<String> = match env_allow_cell().read() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    };
    for key in extra {
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Ok(v) = std::env::var(&key) {
            cmd.env(&key, v);
        }
    }
    cmd.env("PAGELLA_PLUGIN_ID", plugin_id)
        .env("PAGELLA_PLUGIN_DIR", dir.to_string_lossy().to_string());
    if stream {
        cmd.env("PAGELLA_PLUGIN_STREAM", "1");
    } else {
        cmd.env_remove("PAGELLA_PLUGIN_STREAM");
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW：避免每个请求在服务端弹出控制台窗口
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// 启动子进程、写入 stdin 并一次性读取 stdout/stderr（单次模式）。
async fn run_process(spec: &ProcSpec, dir: &Path, plugin_id: &str, payload: &str) -> Result<String, String> {
    let mut child = base_command(spec, dir, plugin_id, false)
        .spawn()
        .map_err(|e| format!("启动 {} 失败: {e}", spec.program))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| format!("写入子进程 stdin 失败: {e}"))?;
        // drop 关闭 stdin，子进程读到 EOF
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("等待子进程失败: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        let err: String = err.chars().take(500).collect();
        return Err(format!(
            "退出码 {:?}: {}",
            out.status.code(),
            if err.is_empty() { "(stderr 为空)" } else { &err }
        ));
    }
    if out.stdout.len() > MAX_STDOUT_BYTES {
        return Err(format!("stdout 超过上限 {MAX_STDOUT_BYTES} 字节"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// ---------------------------------------------------------------------------
// 常驻工作进程（stream = true）
// ---------------------------------------------------------------------------

/// 一个常驻工作进程：stdin 逐行写请求/回调结果，stdout 逐行读响应/回调请求。
struct Worker {
    /// 仅用于保活与 kill_on_drop（丢弃即杀进程）。
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<std::sync::Mutex<String>>,
    last_used: std::time::Instant,
    /// 该工作进程的管道句柄所属的 tokio runtime（子进程 IO 只能在其创建时的 runtime 上轮询）。
    rt_id: tokio::runtime::Id,
}

struct StreamPool {
    spec: ProcSpec,
    dir: PathBuf,
    plugin_id: String,
    /// 空闲工作进程（LIFO 复用，最近释放的先复用；空闲过久的在 checkout 时回收）。
    idle: std::sync::Mutex<Vec<Worker>>,
    /// 池的宿主 runtime（首次借出时记录）：只有同一 runtime 的调用才走空闲池复用；
    /// 其它 runtime（静态重建线程 / 主题查询线程的临时 current_thread runtime）使用一次性的
    /// 临时工作进程，用完即杀，绝不让跨 runtime 的管道句柄进入空闲池。
    home_rt: std::sync::Mutex<Option<tokio::runtime::Id>>,
    /// 并发名额：最多 MAX_STREAM_WORKERS 个进程同时存在（含空闲）。
    permits: Arc<Semaphore>,
    worker_seq: AtomicU64,
}

/// 借出的工作进程槽位：正常结束调用 `release()` 归还；未归还即 drop（超时/取消/出错）
/// 时由 `kill_on_drop(true)` 杀掉子进程并释放并发名额。
struct Slot<'a> {
    worker: Option<Worker>,
    _permit: OwnedSemaphorePermit,
    pool: &'a StreamPool,
}

impl Slot<'_> {
    fn release(&mut self) {
        if let Some(mut w) = self.worker.take() {
            w.last_used = std::time::Instant::now();
            let same_rt = tokio::runtime::Handle::try_current()
                .map(|h| h.id() == w.rt_id)
                .unwrap_or(false);
            if same_rt {
                let mut idle = match self.pool.idle.lock() {
                    Ok(g) => g,
                    Err(poison) => poison.into_inner(),
                };
                idle.push(w);
            }
            // 不同 runtime：drop(w) 由 kill_on_drop 结束这个临时工作进程。
        }
    }
}

impl StreamPool {
    async fn checkout(&self) -> Result<Slot<'_>, String> {
        let cur_rt = tokio::runtime::Handle::current().id();
        let use_pool = {
            let mut home = match self.home_rt.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            if home.is_none() {
                *home = Some(cur_rt);
            }
            *home == Some(cur_rt)
        };
        let permit = self
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "插件工作进程池已关闭".to_string())?;
        let mut reused: Option<Worker> = None;
        if use_pool {
            let mut idle = match self.idle.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            let now_m = std::time::Instant::now();
            while let Some(w) = idle.pop() {
                if w.rt_id != cur_rt
                    || now_m.duration_since(w.last_used) > Duration::from_secs(STREAM_IDLE_SECS)
                {
                    // 跨 runtime 或空闲过久：drop 触发 kill_on_drop 回收进程
                    drop(w);
                    continue;
                }
                reused = Some(w);
                break;
            }
        }
        let worker = match reused {
            Some(w) => w,
            None => spawn_worker(&self.spec, &self.dir, &self.plugin_id, self.worker_seq.fetch_add(1, Ordering::Relaxed))?,
        };
        Ok(Slot { worker: Some(worker), _permit: permit, pool: self })
    }
}

/// 启动一个常驻工作进程（stdin/stdout/stderr 全部 piped；stderr 后台异步排空，避免管道写满阻塞）。
fn spawn_worker(spec: &ProcSpec, dir: &Path, plugin_id: &str, seq: u64) -> Result<Worker, String> {
    let mut child = base_command(spec, dir, plugin_id, true)
        .spawn()
        .map_err(|e| format!("启动 {} 失败: {e}", spec.program))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("无法打开 {} 的 stdin", spec.program))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("无法打开 {} 的 stdout", spec.program))?;
    let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut er) = child.stderr.take() {
        let buf = stderr_buf.clone();
        tokio::spawn(async move {
            let mut tmp = [0u8; 1024];
            loop {
                match er.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut g = match buf.lock() {
                            Ok(g) => g,
                            Err(poison) => poison.into_inner(),
                        };
                        if g.len() < 2048 {
                            g.push_str(&String::from_utf8_lossy(&tmp[..n]));
                        }
                    }
                }
            }
        });
    }
    tracing::debug!("插件 {plugin_id} 启动常驻工作进程 #{seq}（pid={:?}）", child.id());
    Ok(Worker {
        _child: child,
        stdin,
        stdout: BufReader::new(stdout),
        stderr: stderr_buf,
        last_used: std::time::Instant::now(),
        rt_id: tokio::runtime::Handle::current().id(),
    })
}

async fn write_line<W: AsyncWrite + Unpin>(w: &mut W, line: &str) -> Result<(), String> {
    w.write_all(line.as_bytes())
        .await
        .map_err(|e| format!("写入工作进程 stdin 失败: {e}"))?;
    w.write_all(b"\n")
        .await
        .map_err(|e| format!("写入工作进程 stdin 失败: {e}"))?;
    w.flush().await.map_err(|e| format!("刷新工作进程 stdin 失败: {e}"))?;
    Ok(())
}

/// 从流式 stdout 读一行（不带换行符），长度上限 `cap` 字节；EOF 且无数据时返回 `Ok(None)`。
async fn read_line_limited<R: AsyncBufRead + Unpin>(r: &mut R, cap: usize) -> Result<Option<String>, String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let avail = r
            .fill_buf()
            .await
            .map_err(|e| format!("读取工作进程 stdout 失败: {e}"))?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).to_string()));
        }
        if let Some(pos) = avail.iter().position(|b| *b == b'\n') {
            if buf.len() + pos > cap {
                return Err(format!("响应超过上限 {cap} 字节"));
            }
            buf.extend_from_slice(&avail[..pos]);
            let consumed = pos + 1;
            r.consume(consumed);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).to_string()));
        }
        if buf.len() + avail.len() > cap {
            return Err(format!("响应超过上限 {cap} 字节"));
        }
        let n = avail.len();
        buf.extend_from_slice(avail);
        r.consume(n);
    }
}

/// 执行工作进程发来的一个宿主回调，返回 `{id, ok, value|error}`。
async fn run_callback(host: &dyn HostApi, call: &Value) -> Value {
    let id = call.get("id").cloned().unwrap_or(Value::Null);
    let op = call.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let s = |k: &str| call.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    let res: Result<Value, String> = match op {
        "kv_get" => {
            let key = s("key").unwrap_or_default();
            host.kv_get(&key).await.map(|v| match v {
                Some(s) => Value::String(s),
                None => Value::Null,
            })
        }
        "kv_set" => {
            let key = s("key").unwrap_or_default();
            let val = match call.get("value") {
                Some(Value::String(x)) => x.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            host.kv_set(&key, &val).await.map(|_| Value::Null)
        }
        "kv_incr" => {
            let key = s("key").unwrap_or_default();
            let delta = call
                .get("delta")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok())))
                .unwrap_or(1);
            host.kv_incr(&key, delta).await.map(Value::from)
        }
        "kv_delete" => {
            let key = s("key").unwrap_or_default();
            host.kv_delete(&key).await.map(|_| Value::Null)
        }
        "kv_list" => {
            let prefix = s("prefix").unwrap_or_default();
            host.kv_list_prefix(&prefix).await.map(|rows| {
                let mut m = serde_json::Map::new();
                for (k, v) in rows {
                    m.insert(k, Value::String(v));
                }
                Value::Object(m)
            })
        }
        "http_get" => {
            let url = s("url").unwrap_or_default();
            // 统一校验：白名单（名单为空时允公网域名、拒私网）+ 私网封堵 + DNS 解析结果校验；
            // 错误文案沿用旧格式「目标域名不在 plugin.http_allow 白名单内」，私网拒绝另写明原因。
            // 通过后宿主内置 http 客户端（httpc）还会按相同校验直连已校验 IP（防 rebinding），
            // 这里的校验错误由 host.http_get 内部统一返回，此处只负责提前拦截并保持文案格式。
            if !http_host_allowed(&url) {
                Err(format!("http_get 目标域名不在 plugin.http_allow 白名单内：{url}"))
            } else {
                match check_outbound_url(&url).await {
                    Ok(_) => host.http_get(&url).await.map(Value::String),
                    Err(e) if e.contains("白名单") => {
                        Err(format!("http_get 目标域名不在 plugin.http_allow 白名单内：{url}"))
                    }
                    Err(e) => Err(format!("http_get 已被拒绝：{e}")),
                }
            }
        }
        "http_post" => {
            let url = s("url").unwrap_or_default();
            let body = s("body").unwrap_or_default();
            if !http_host_allowed(&url) {
                Err(format!("http_post 目标域名不在 plugin.http_allow 白名单内：{url}"))
            } else {
                match check_outbound_url(&url).await {
                    Ok(_) => host.http_post(&url, &body).await.map(Value::String),
                    Err(e) if e.contains("白名单") => {
                        Err(format!("http_post 目标域名不在 plugin.http_allow 白名单内：{url}"))
                    }
                    Err(e) => Err(format!("http_post 已被拒绝：{e}")),
                }
            }
        }
        "mail_send" => {
            let to = s("to").unwrap_or_default();
            let subject = s("subject").unwrap_or_default();
            let body = s("body").unwrap_or_default();
            host.mail_send(&to, &subject, &body).await.map(|_| Value::Null)
        }
        // 其余扩展回调（query_posts / get_post / list_terms / get_user / entity_meta_* /
        // post_fields_set / task_* / http_request）统一交给宿主 `extended`（内部按能力校验）。
        other => {
            // 信封自身的 id/op 是协议字段（id 用于 call_result 配对），不能混进操作参数：
            // 否则 get_post / get_user 按 slug 查询时会被信封 id 误当成内容/用户主键。
            let mut args = call.clone();
            if let Some(obj) = args.as_object_mut() {
                obj.remove("id");
                obj.remove("op");
            }
            match host.extended(other, &args.to_string()).await {
                Ok(s) => match serde_json::from_str::<Value>(&s) {
                    Ok(v) => Ok(v),
                    Err(e) => Err(format!("宿主回调返回值不是合法 JSON: {e}")),
                },
                Err(e) => Err(e),
            }
        }
    };
    match res {
        Ok(value) => serde_json::json!({ "id": id, "ok": true, "value": value }),
        Err(e) => serde_json::json!({ "id": id, "ok": false, "error": e }),
    }
}

/// 解析子进程 stdout：执行 kv/log 副作用，并返回过滤钩子的改写结果。
async fn handle_output(host: &dyn HostApi, hook: &str, stdout: &str) -> Result<Option<String>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        // 裸文本：仅过滤钩子生效
        return Ok(if pagella_plugin_sdk::is_filter_hook(hook) {
            Some(trimmed.to_string())
        } else {
            None
        });
    };
    match v {
        Value::Object(map) => {
            if host.has_cap("kv") {
                if let Some(Value::Object(kvs)) = map.get("kv_set") {
                    for (k, v) in kvs {
                        let sv = v
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| v.to_string());
                        host.kv_set(k, &sv)
                            .await
                            .map_err(|e| format!("kv_set({k}) 失败: {e}"))?;
                    }
                }
                if let Some(Value::Object(kvs)) = map.get("kv_incr") {
                    for (k, v) in kvs {
                        let delta = v
                            .as_i64()
                            .or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok()))
                            .unwrap_or(0);
                        host.kv_incr(k, delta)
                            .await
                            .map_err(|e| format!("kv_incr({k}) 失败: {e}"))?;
                    }
                }
                if let Some(Value::Array(arr)) = map.get("kv_delete") {
                    for k in arr {
                        if let Some(ks) = k.as_str() {
                            host.kv_delete(ks)
                                .await
                                .map_err(|e| format!("kv_delete({ks}) 失败: {e}"))?;
                        }
                    }
                }
            }
            if let Some(logs) = map.get("log") {
                match logs {
                    Value::Array(arr) => {
                        for item in arr {
                            let (level, msg) = match item {
                                Value::String(s) => ("info".to_string(), s.clone()),
                                Value::Object(m) => (
                                    m.get("level").and_then(|x| x.as_str()).unwrap_or("info").to_string(),
                                    m.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                ),
                                _ => continue,
                            };
                            host.log(&level, &msg);
                        }
                    }
                    Value::String(s) => host.log("info", s),
                    _ => {}
                }
            }
            if let Some(out) = map.get("output") {
                return Ok(match out {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_string()),
                });
            }
            // 简写：直接返回载荷对象（如 {"html": "..."} / {"title": "..."}）
            let payload_like = map
                .keys()
                .any(|k| matches!(k.as_str(), "html" | "title" | "text" | "xml" | "excerpt"));
            if payload_like {
                Ok(Some(trimmed.to_string()))
            } else {
                Ok(None)
            }
        }
        Value::String(s) => Ok(Some(s)),
        Value::Null => Ok(None),
        other => Ok(Some(other.to_string())),
    }
}

impl ProcessPlugin {
    /// 常驻模式：借一个工作进程，逐行收发；支持回调行；正常拿到最终响应后归还进程。
    async fn call_stream(
        &self,
        pool: &StreamPool,
        host: &dyn HostApi,
        hook: &str,
        input: &str,
    ) -> Result<Option<String>, String> {
        let mut slot = pool.checkout().await?;
        let worker = slot
            .worker
            .as_mut()
            .ok_or_else(|| "插件工作进程未就绪".to_string())?;
        let req = build_request(host, &self.plugin_id, hook, input, true).await;
        write_line(&mut worker.stdin, &req).await?;
        let mut calls = 0usize;
        loop {
            let line = match read_line_limited(&mut worker.stdout, MAX_STDOUT_BYTES).await? {
                Some(l) => l,
                None => {
                    let tail = match worker.stderr.lock() {
                        Ok(g) => g.trim().to_string(),
                        Err(poison) => poison.into_inner().trim().to_string(),
                    };
                    let tail: String = tail.chars().take(300).collect();
                    return Err(format!(
                        "工作进程意外退出（{}）",
                        if tail.is_empty() { "stderr 为空".to_string() } else { tail }
                    ));
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                if let Some(call) = map.get("call") {
                    calls += 1;
                    if calls > MAX_CALLBACKS_PER_CALL {
                        return Err(format!("单次调用宿主回调超过上限 {MAX_CALLBACKS_PER_CALL} 次"));
                    }
                    let reply = serde_json::json!({ "call_result": run_callback(host, call).await }).to_string();
                    write_line(&mut worker.stdin, &reply).await?;
                    continue;
                }
            }
            let out = handle_output(host, hook, trimmed).await;
            slot.release();
            return out;
        }
    }
}

impl NativePlugin for ProcessPlugin {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            if self.stream {
                if let Some(pool) = self.pool.as_ref() {
                    return self.call_stream(pool, host, hook, input).await;
                }
            }
            let req = build_request(host, &self.plugin_id, hook, input, false).await;
            let stdout = run_process(&self.spec, &self.dir, &self.plugin_id, &req).await?;
            handle_output(host, hook, &stdout).await
        })
    }
}

/// 供插件引擎使用的超时毫秒数（进程插件默认 2000，清单可调 100–5000）。
pub fn timeout_ms_for(manifest: &PluginManifest) -> u64 {
    manifest
        .timeout_ms
        .unwrap_or(DEFAULT_PROCESS_TIMEOUT_MS)
        .clamp(100, MAX_PROCESS_TIMEOUT_MS)
}

/// 进程插件的超时包装（与引擎的 `tokio::time::timeout` 配合时的默认值）。
pub fn timeout_duration(manifest: &PluginManifest) -> Duration {
    Duration::from_millis(timeout_ms_for(manifest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreters_and_wasm_rejected() {
        assert_eq!(interpreters_for("py"), Some(&["python", "python3"][..]));
        assert_eq!(interpreters_for("js"), Some(&["node"][..]));
        assert_eq!(interpreters_for("php"), Some(&["php"][..]));
        assert!(interpreters_for("txt").is_none());
        let dir = std::env::temp_dir().join(format!("pagella-proc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(resolve_command(&dir, "").is_err());
        assert!(resolve_command(&dir, "../x.py").is_err());
        assert!(resolve_command(&dir, "a.wasm").unwrap_err().contains("不存在"));
        std::fs::write(dir.join("a.wasm"), b"\0asm").unwrap();
        assert!(resolve_command(&dir, "a.wasm").unwrap_err().contains("WASM"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_defaults_and_clamp() {
        let m = PluginManifest::parse("id=\"t\"\napi=1").unwrap();
        assert_eq!(timeout_ms_for(&m), DEFAULT_PROCESS_TIMEOUT_MS);
        let m = PluginManifest::parse("id=\"t\"\napi=1\ntimeout_ms=500").unwrap();
        assert_eq!(timeout_ms_for(&m), 500);
    }

    #[tokio::test]
    async fn read_line_limited_handles_eof_crlf_and_cap() {
        // 两行 + 末尾无换行的残行；\r\n 被剥掉
        let raw: &[u8] = b"{\"a\":1}\r\nsecond\nlast";
        let mut r = BufReader::new(raw);
        assert_eq!(read_line_limited(&mut r, 64).await.unwrap().as_deref(), Some("{\"a\":1}"));
        assert_eq!(read_line_limited(&mut r, 64).await.unwrap().as_deref(), Some("second"));
        assert_eq!(read_line_limited(&mut r, 64).await.unwrap().as_deref(), Some("last"));
        assert_eq!(read_line_limited(&mut r, 64).await.unwrap(), None);
        // 超限报错
        let raw2: &[u8] = b"1234567890\n";
        let mut r2 = BufReader::new(raw2);
        assert!(read_line_limited(&mut r2, 4).await.is_err());
    }

    #[test]
    fn blocked_ip_segments_cover_required_ranges() {
        type Ip = std::net::IpAddr;
        let blocked: [Ip; 12] = [
            "127.0.0.1".parse().unwrap(),
            "10.0.0.5".parse().unwrap(),
            "172.16.0.1".parse().unwrap(),
            "172.31.255.254".parse().unwrap(),
            "192.168.1.1".parse().unwrap(),
            "169.254.169.254".parse().unwrap(),
            "0.0.0.0".parse().unwrap(),
            "0.1.2.3".parse().unwrap(),
            "100.64.0.1".parse().unwrap(),
            "100.127.0.1".parse().unwrap(),
            "::1".parse().unwrap(),
            "fe80::1".parse().unwrap(),
        ];
        for ip in blocked {
            assert!(is_blocked_ip(ip), "{ip} 应被封堵");
        }
        assert!(is_blocked_ip("fc00::1".parse().unwrap()));
        assert!(is_blocked_ip("fd00::1".parse().unwrap()));
        assert!(is_blocked_ip("::".parse().unwrap()));
        // 公网地址不应被封堵
        assert!(!is_blocked_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_blocked_ip("93.184.216.34".parse().unwrap()));
        assert!(!is_blocked_ip("172.32.0.1".parse().unwrap()));
        assert!(!is_blocked_ip("100.128.0.1".parse().unwrap()));
        assert!(!is_blocked_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[tokio::test]
    async fn check_blocks_loopback_and_metadata_even_with_empty_allowlist() {
        // (a) 空名单 + http://127.0.0.1/x 被拒（旧语义为全放行，现必须拒绝）
        let e = check_outbound_url_with_allow("http://127.0.0.1/x", &[])
            .await
            .unwrap_err();
        assert!(e.contains("私网/回环/链路本地"), "文案应写明原因: {e}");
        // (b) 169.254.169.254（云元数据）被拒
        let e = check_outbound_url_with_allow("http://169.254.169.254/latest/meta-data/", &[])
            .await
            .unwrap_err();
        assert!(e.contains("私网/回环/链路本地"), "文案应写明原因: {e}");
        // 其余禁止段字面量同样拒绝
        for u in [
            "http://10.0.0.1/",
            "http://192.168.0.1/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://0.0.0.0/",
            "http://100.64.0.1/",
        ] {
            assert!(check_outbound_url_with_allow(u, &[]).await.is_err(), "{u} 应被拒");
        }
    }

    #[tokio::test]
    async fn check_allows_public_ip_literal_with_empty_allowlist() {
        // (c) 空名单 + 公共域名解析到公网 IP 放行：用 IP 字面量覆盖（无 DNS 依赖）
        let t = check_outbound_url_with_allow("http://8.8.8.8/", &[])
            .await
            .unwrap();
        assert_eq!(t.host, "8.8.8.8");
        assert_eq!(t.port, 80);
        assert_eq!(t.first_addr().ip().to_string(), "8.8.8.8");
        let t2 = check_outbound_url_with_allow("https://93.184.216.34:8443/x", &[])
            .await
            .unwrap();
        assert_eq!(t2.port, 8443);
        // 公共域名若解析到公网 IP 同样放行（有网络时才做断言；无网络按拒绝处理不算失败）
        if let Ok(t3) = check_outbound_url_with_allow("http://example.com/", &[]).await {
            assert!(!t3.addrs.is_empty());
            assert!(resolve_entries(&t3).is_some());
        }
    }

    #[tokio::test]
    async fn check_subdomain_allowed_other_domain_denied() {
        // (d) 名单含 example.com 时子域放行、他域拒绝（域名层用 IP 字面量目标避免 DNS 依赖时，
        // 仍走域名白名单层：example.com 的子域解析到公网 IP 字面量时按子域规则放行）
        let allow = vec!["example.com".to_string()];
        // 子域精确匹配过白名单层；用 IP 作目标主机模拟「子域已解析到公网 IP」场景：
        // api.example.com 若无 DNS 则会按拒绝处理，因此此处只断言白名单层判定。
        assert!(host_allowed_by_allowlist("http://api.example.com/", &allow));
        assert!(host_allowed_by_allowlist("http://example.com/", &allow));
        assert!(!host_allowed_by_allowlist("http://evil.com/", &allow));
        assert!(!host_allowed_by_allowlist("http://notexample.com/", &allow));
        assert!(!host_allowed_by_allowlist("http://example.com.evil.com/", &allow));
        // 他域在非空名单下走完整校验应被白名单拒绝（先于 DNS）
        let e = check_outbound_url_with_allow("http://evil.com/", &allow)
            .await
            .unwrap_err();
        assert!(e.contains("白名单"), "他域名应被白名单拒绝: {e}");
        // 子域解析到公网 IP 时放行：以 IP 字面量直接代表解析结果（无网络也可测）
        let t = check_outbound_url_with_allow("http://api.example.com/", &allow).await;
        if let Ok(t) = t {
            assert_eq!(t.host, "api.example.com");
        }
        // 名单含 IP 字面量时精确匹配放行（含私网字面量）
        let t = check_outbound_url_with_allow("http://127.0.0.1/admin", &["127.0.0.1".to_string()])
            .await
            .unwrap();
        assert_eq!(t.first_addr().ip().to_string(), "127.0.0.1");
    }

    #[tokio::test]
    async fn check_localhost_explicitly_allowed_resolves_to_loopback() {
        // (e) 名单含 localhost 时放行 127.0.0.1：域名解析到回环亦放行（本地开发留口）
        let allow = vec!["localhost".to_string()];
        assert!(host_allowed_by_allowlist("http://localhost/", &allow));
        // IP 字面量形式：名单含 localhost 时，127.0.0.1 字面量不在名单内仍应被拒（精确匹配原则）
        assert!(check_outbound_url_with_allow("http://127.0.0.1/", &allow).await.is_err());
        // localhost 域名解析到 127.0.0.1：有 /etc/hosts 解析时放行；解析失败按拒绝（不回退放行）
        match check_outbound_url_with_allow("http://localhost/", &allow).await {
            Ok(t) => assert!(t.addrs.iter().any(|a| a.ip().to_string() == "127.0.0.1" || a.ip().is_loopback())),
            Err(e) => assert!(e.contains("DNS"), "解析失败应为 DNS 拒绝而非私网拒绝: {e}"),
        }
    }

    #[test]
    fn http_host_allowed_legacy_nonempty_unchanged() {
        // (f) http_host_allowed 旧行为在名单非空时不变：精确或子域匹配，大小写不敏感
        set_plugin_policy(vec![], vec!["example.com".to_string()]);
        assert!(http_host_allowed("http://example.com/"));
        assert!(http_host_allowed("http://API.Example.COM/x"));
        assert!(http_host_allowed("https://sub.example.com/"));
        assert!(!http_host_allowed("http://evil.com/"));
        assert!(!http_host_allowed("http://notexample.com/"));
        // 空名单：域名层仍放行（私网封堵由 check_outbound_url 负责）
        set_plugin_policy(vec![], vec![]);
        assert!(http_host_allowed("http://example.com/"));
        assert!(http_host_allowed("http://127.0.0.1/"));
    }
}
