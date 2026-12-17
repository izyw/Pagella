//! 配置（§19）：config.toml 全字段 + `PAGELLA__SECTION__KEY` 环境变量覆盖（环境变量优先于文件）。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub cache: CacheConfig,
    pub media: MediaConfig,
    pub security: SecurityConfig,
    pub mail: MailConfig,
    pub update: UpdateConfig,
    pub log: LogConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub workers: usize,
    pub public_url: String,
    pub trust_proxy: bool,
    pub max_body_mb: u64,
    pub x_powered_by: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
    pub busy_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub cache_max_bytes: u64,
    pub html_cache: bool,
    pub static_br: bool,
    /// Tier 0：发布时静态页落盘（§13.6，v11 起默认开）。
    pub static_pages: bool,
    pub static_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaConfig {
    pub dir: String,
    pub max_upload_mb: u64,
    pub sizes: Vec<u32>,
    pub avif_quality: u32,
    pub webp_quality: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub session_ttl_days: u64,
    pub session_absolute_days: u64,
    pub csrf: bool,
    pub argon2_memory_kib: u32,
    pub argon2_iterations: u32,
    pub argon2_parallelism: u32,
    /// 全局同时进行的 argon2 口令校验/哈希上限（防并发放大：每次校验占用数十 MB 内存与数百 ms CPU）。
    pub argon2_max_concurrency: usize,
    pub secret_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MailConfig {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_user: String,
    pub smtp_pass: String,
    pub from: String,
    pub tls: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    pub feed_url: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    pub level: String,
    pub json: bool,
    /// 是否输出逐请求访问日志（target=pagella::http）；高并发场景可关闭以降低日志体积。
    pub access: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            database: DatabaseConfig::default(),
            cache: CacheConfig::default(),
            media: MediaConfig::default(),
            security: SecurityConfig::default(),
            mail: MailConfig::default(),
            update: UpdateConfig::default(),
            log: LogConfig::default(),
        }
    }
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787".into(),
            workers: 0,
            public_url: "http://127.0.0.1:8787".into(),
            trust_proxy: true,
            max_body_mb: 12,
            x_powered_by: true,
        }
    }
}
impl Default for DatabaseConfig {
    fn default() -> Self {
        Self { path: "/var/lib/pagella/blog.db".into(), busy_timeout_ms: 5000 }
    }
}
impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            cache_max_bytes: 67_108_864,
            html_cache: true,
            static_br: true,
            static_pages: true,
            static_dir: "/var/lib/pagella/static".into(),
        }
    }
}
impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            dir: "/var/lib/pagella/media".into(),
            max_upload_mb: 10,
            sizes: vec![320, 640, 960, 1280, 1920],
            avif_quality: 55,
            webp_quality: 75,
        }
    }
}
impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            session_ttl_days: 30,
            session_absolute_days: 90,
            csrf: true,
            argon2_memory_kib: 65536,
            argon2_iterations: 3,
            argon2_parallelism: 4,
            argon2_max_concurrency: 2,
            secret_key: String::new(),
        }
    }
}
impl Default for MailConfig {
    fn default() -> Self {
        Self {
            smtp_host: String::new(),
            smtp_port: 465,
            smtp_user: String::new(),
            smtp_pass: String::new(),
            from: String::new(),
            tls: "implicit".into(),
        }
    }
}
impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            feed_url: "https://api.github.com/repos/izyw/pagella/releases/latest".into(),
            enabled: false,
        }
    }
}
impl Default for LogConfig {
    fn default() -> Self {
        Self { level: "info".into(), json: true, access: true }
    }
}

fn env_value(raw: &str) -> toml::Value {
    if raw.eq_ignore_ascii_case("true") {
        return toml::Value::Boolean(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return toml::Value::Boolean(false);
    }
    if let Ok(i) = raw.parse::<i64>() {
        return toml::Value::Integer(i);
    }
    if raw == "[]" {
        return toml::Value::Array(vec![]);
    }
    toml::Value::String(raw.to_string())
}

impl Config {
    /// 读取配置并校验 secret_key；文件不存在给出 install 提示。
    pub fn load(path: &Path) -> Result<Config> {
        if !path.exists() {
            bail!(
                "配置文件不存在：{}；请先运行 `pagella install`（或设置 --config / PAGELLA_CONFIG）",
                path.display()
            );
        }
        let cfg = Self::load_lenient(path)?;
        if cfg.security.secret_key.trim().is_empty() {
            bail!("config.security.secret_key 缺失：拒绝启动（请重新运行 pagella install 或补齐 64 字节 hex）");
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// 读取配置但不要求 secret_key（install 写配置前用）。
    pub fn load_lenient(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("读取配置失败：{}", path.display()))?;
        let mut value: toml::Value = toml::from_str(&text).context("config.toml 解析失败")?;
        // PAGELLA__SECTION__KEY 覆盖（文件优先于默认值，环境变量优先于文件）
        for (k, v) in std::env::vars() {
            let Some(rest) = k.strip_prefix("PAGELLA__") else { continue };
            let parts: Vec<&str> = rest.split("__").collect();
            if parts.len() != 2 {
                continue;
            }
            let section = parts[0].to_ascii_lowercase();
            let key = parts[1].to_ascii_lowercase();
            let root = value.as_table_mut().context("config 顶层不是表")?;
            let entry = root
                .entry(section)
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if let Some(t) = entry.as_table_mut() {
                t.insert(key, env_value(&v));
            }
        }
        let cfg: Config = value.try_into().context("config 字段类型不匹配")?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.server.bind.parse::<std::net::SocketAddr>().is_err() {
            bail!("server.bind 非法：{}（应为 ip:port，默认 127.0.0.1:8787）", self.server.bind);
        }
        if !self.server.public_url.starts_with("http://") && !self.server.public_url.starts_with("https://") {
            bail!("server.public_url 必须以 http:// 或 https:// 开头");
        }
        if let Err(e) = crate::util::tz_parse("Asia/Shanghai") {
            bail!("时区数据库初始化失败：{e}");
        }
        Ok(())
    }

    pub fn is_https(&self) -> bool {
        self.server.public_url.starts_with("https://")
    }

    pub fn data_dir(&self) -> std::path::PathBuf {
        Path::new(&self.database.path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}
