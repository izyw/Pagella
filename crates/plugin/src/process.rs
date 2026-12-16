//! 外部进程插件运行时（任意语言）。
//!
//! 第三方开发者用 Python / Node.js / PHP / 可执行文件写插件：`plugin.toml` 声明
//! `entry = "plugin.py"`，宿主每次钩子调用启动一次子进程，经 stdin 传入一个 JSON
//! 请求，从 stdout 读取一个 JSON 响应。协议（api = 1）：
//!
//! 请求（stdin）：
//! ```json
//! {
//!   "api": 1, "plugin_id": "demo", "hook": "filter.content",
//!   "input": { "post_id": 1, "html": "<p>..</p>" },   // 原钩子入参（能解析为 JSON 则为值，否则为字符串）
//!   "settings": { "key": "value" },
//!   "site": { "site_name": "..", "site_url": "..", "admin_mail": "..", "version": "..", "theme": ".." },
//!   "kv": { "key": "value" }                            // 仅声明 capabilities = ["kv"] 时提供
//! }
//! ```
//!
//! 响应（stdout，一个 JSON；也可直接输出裸文本）：
//! ```json
//! {
//!   "output": { "html": "<p>..</p>" },   // 过滤钩子的改写结果；字符串直接使用；动作钩子忽略
//!   "kv_set": { "k": "v" },              // 需 kv 权限
//!   "kv_delete": ["k"],                  // 需 kv 权限
//!   "log": [{ "level": "info", "message": "..." }]
//! }
//! ```
//! 兼容简写：不带 `output`、只输出含 `html`/`title`/`text`/`xml`/`excerpt` 的对象，或直接输出
//! 裸文本（仅过滤钩子生效）；输出为空表示不修改。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};

use crate::manifest::PluginManifest;

/// 进程插件默认/上限超时（毫秒）。
pub const DEFAULT_PROCESS_TIMEOUT_MS: u64 = 2000;
pub const MAX_PROCESS_TIMEOUT_MS: u64 = 5000;
/// 子进程 stdout 大小上限（字节）。
pub const MAX_STDOUT_BYTES: usize = 2 * 1024 * 1024;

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

/// 进程插件处理器：保存启动命令与工作目录，每次调用启动一次子进程。
pub struct ProcessPlugin {
    spec: ProcSpec,
    dir: PathBuf,
    plugin_id: String,
}

impl ProcessPlugin {
    pub fn new(spec: ProcSpec, dir: PathBuf, plugin_id: String) -> Self {
        ProcessPlugin { spec, dir, plugin_id }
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
    Ok(Arc::new(ProcessPlugin::new(spec, dir.to_path_buf(), manifest.id.clone())))
}

/// 把宿主设置、站点信息与（有权限时的）kv 快照组装成请求 JSON。
async fn build_request(
    host: &dyn HostApi,
    plugin_id: &str,
    hook: &str,
    input: &str,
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

/// 启动子进程、写入 stdin 并一次性读取 stdout/stderr。
async fn run_process(spec: &ProcSpec, dir: &Path, plugin_id: &str, payload: &str) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("PAGELLA_PLUGIN_ID", plugin_id)
        .env("PAGELLA_PLUGIN_DIR", dir.to_string_lossy().to_string());
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW：避免每个请求在服务端弹出控制台窗口
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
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

impl NativePlugin for ProcessPlugin {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            let req = build_request(host, &self.plugin_id, hook, input).await;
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
}
