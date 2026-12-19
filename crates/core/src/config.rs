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
    pub market: MarketConfig,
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
    /// 动态渲染并发上限（同时进行的缓存未命中渲染 + br 压缩数）。
    /// 0 = 自动：tokio 工作线程数 ×2，夹在 2..=16（0.8.2 起取代原先固定 32）。
    pub render_max_concurrency: usize,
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
    /// 新评论（含待审）时通知管理员（发往第一个可用管理员的邮箱）。
    pub notify_admin: bool,
    /// 回复评论时通知被回复者（其邮箱非空且与回复者不同）。
    pub notify_commenter: bool,
}

/// 扩展市场（简易目录）：索引 JSON 地址与可选的包签名公钥（PEM 文件路径）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MarketConfig {
    pub index_url: String,
    /// 公钥 PEM 文件路径；非空时市场安装强制要求包带 `.sig` 且通过 openssl 校验。
    pub public_key: String,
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
            market: MarketConfig::default(),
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
        Self { path: "/opt/pagella/var/blog.db".into(), busy_timeout_ms: 5000 }
    }
}
impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            cache_max_bytes: 67_108_864,
            html_cache: true,
            static_br: true,
            render_max_concurrency: 0,
            static_pages: true,
            static_dir: "/opt/pagella/var/static".into(),
        }
    }
}
impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            dir: "/opt/pagella/var/media".into(),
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
            notify_admin: true,
            notify_commenter: false,
        }
    }
}
impl Default for MarketConfig {
    fn default() -> Self {
        Self {
            index_url: "https://raw.githubusercontent.com/izyw/pagella/main/catalog/index.json".into(),
            public_key: String::new(),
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

    /// 数据目录（`var/`）：数据库文件所在目录（static/media/cache/backups 均在其下）。
    pub fn data_dir(&self) -> std::path::PathBuf {
        match Path::new(&self.database.path).parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        }
    }

    /// 安装根目录（默认 `/opt/pagella`）：数据目录 `var/` 的上一级。
    pub fn root_dir(&self) -> std::path::PathBuf {
        let data = self.data_dir();
        match data.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        }
    }

    /// 资源目录：`<安装根>/usr` —— 默认主题与用户主题同在 `usr/themes`，
    /// 内置插件与用户插件同在 `usr/plugins`。
    pub fn usr_dir(&self) -> std::path::PathBuf {
        self.root_dir().join("usr")
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_live_under_single_root() {
        let cfg = Config::default();
        assert_eq!(cfg.database.path, "/opt/pagella/var/blog.db");
        assert_eq!(cfg.data_dir(), Path::new("/opt/pagella/var"));
        assert_eq!(cfg.root_dir(), Path::new("/opt/pagella"));
        assert_eq!(cfg.usr_dir(), Path::new("/opt/pagella/usr"));
    }

    #[test]
    fn root_and_usr_derive_from_data_dir() {
        let mut cfg = Config::default();
        cfg.database.path = "/srv/blog/var/blog.db".into();
        assert_eq!(cfg.root_dir(), Path::new("/srv/blog"));
        assert_eq!(cfg.usr_dir(), Path::new("/srv/blog/usr"));
    }
}
