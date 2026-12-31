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

pub mod backup_mail;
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

    fn data_dir(&self) -> std::path::PathBuf {
        self.data_dir.clone()
    }

    fn db(&self) -> Option<Db> {
        Some(self.db.clone())
    }

    fn mail_config(&self) -> Option<MailConfig> {
        if !self.caps.contains("mail") {
            return None;
        }
        self.mail.clone()
    }
}


mod builtin_impl;
mod engine;

pub use builtin_impl::{filter_field, ReadCount, CommentNotify, CodeCopy, builtin_handler};
pub use engine::{PluginEngine, PluginInfo};

#[cfg(test)]
mod tests {
    use super::*;
    use super::builtin_impl::wrap_pre_blocks;
    use super::engine::{InvokeOutcome, PluginSet, lifecycle_hook_blocked};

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

