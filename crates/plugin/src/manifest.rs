//! plugin.toml 清单（§11）。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use pagella_plugin_sdk as sdk;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingDef {
    pub key: String,
    #[serde(rename = "type", default = "default_setting_type")]
    pub kind: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub default: Option<toml::Value>,
    #[serde(default)]
    pub options: Vec<SettingOption>,
    #[serde(default)]
    pub description: String,
}

fn default_setting_type() -> String {
    "text".to_string()
}

impl SettingDef {
    pub fn default_string(&self) -> String {
        match &self.default {
            Some(toml::Value::String(s)) => s.clone(),
            Some(toml::Value::Integer(i)) => i.to_string(),
            Some(toml::Value::Float(f)) => f.to_string(),
            Some(toml::Value::Boolean(b)) => (if *b { "1" } else { "0" }).to_string(),
            Some(other) => other.to_string(),
            None => String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub api: u32,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub entry: String,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub settings: Vec<SettingDef>,
    /// 执行后端：留空 = 自动（内置 id 走原生，用户插件走外部进程）；"process" 强制进程；
    /// "wasm" 保留给后续 WASM 组件运行时（当前不可执行）；"native" 仅内置插件可用。
    #[serde(default)]
    pub runtime: Option<String>,
    /// 进程插件单次调用超时（毫秒，默认 2000，范围 100–5000）；原生插件固定 50ms。
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// 进程插件是否使用常驻工作进程（逐行 JSON 复用同一子进程，可双向回调宿主）。
    /// 缺省 false：每次钩子调用启动一次子进程（兼容旧插件）。
    #[serde(default)]
    pub stream: Option<bool>,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

impl PluginManifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: PluginManifest = toml::from_str(text).context("解析 plugin.toml 失败")?;
        if !is_valid_id(&m.id) {
            bail!("plugin.toml 的 id 非法（只允许 [a-z0-9_-]{{1,48}}）: {}", m.id);
        }
        if m.api != sdk::API {
            bail!("插件 {} 的 api={}，本版本只支持 api={}", m.id, m.api, sdk::API);
        }
        for h in &m.hooks {
            if !sdk::HOOKS.contains(&h.as_str()) {
                bail!("插件 {} 声明了未知钩子: {}", m.id, h);
            }
        }
        for c in &m.capabilities {
            if !sdk::CAPABILITIES.contains(&c.as_str()) {
                bail!("插件 {} 声明了未知权限: {}", m.id, c);
            }
        }
        if let Some(rt) = m.runtime.as_deref() {
            let rt = rt.trim();
            if !matches!(rt, "" | "process" | "auto") {
                if rt == "wasm" {
                    // 合法声明，保留给 WASM 组件运行时；加载时标记不可执行并说明原因
                } else {
                    bail!("插件 {} 的 runtime=\"{rt}\" 非法（可选 process；wasm 为保留值）", m.id);
                }
            }
        }
        if let Some(t) = m.timeout_ms {
            if !(100..=5000).contains(&t) {
                bail!("插件 {} 的 timeout_ms={t} 超出范围（100–5000）", m.id);
            }
        }
        Ok(m)
    }

    pub fn settings_defaults(&self) -> std::collections::HashMap<String, String> {
        self.settings
            .iter()
            .map(|s| (s.key.clone(), s.default_string()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_validates_hooks_caps_api() {
        assert!(PluginManifest::parse("id=\"bad id\"\napi=1").is_err());
        assert!(PluginManifest::parse("id=\"x\"\napi=2").is_err());
        assert!(PluginManifest::parse("id=\"x\"\napi=1\nhooks=[\"nope\"]").is_err());
        assert!(PluginManifest::parse("id=\"x\"\napi=1\ncapabilities=[\"root\"]").is_err());
        let m = PluginManifest::parse(
            "id=\"ok-1\"\napi=1\nhooks=[\"action.post.view\"]\ncapabilities=[\"kv\"]\nsettings=[{key=\"a\",type=\"number\",default=3}]",
        )
        .unwrap();
        assert_eq!(m.settings_defaults().get("a").unwrap(), "3");
        assert_eq!(m.stream, None);
        let m = PluginManifest::parse("id=\"ok-2\"\napi=1\nentry=\"plugin.py\"\nstream=true").unwrap();
        assert_eq!(m.stream, Some(true));
    }
}
