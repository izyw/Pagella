//! 配置（§19）：config.toml 全字段 + `PAGELLA__SECTION__KEY` 环境变量覆盖（环境变量优先于文件）。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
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
    /// 插件沙箱相关（0.9 起：进程插件最小环境变量 + 可选域名白名单）。
    pub plugin: PluginConfig,
}

/// 进程插件环境与宿主 HTTP 能力约束。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct PluginConfig {
    /// 额外放行给插件子进程的环境变量名（默认只传 PATH/HOME/TMPDIR/LANG/TZ 等最小集合）。
    pub env_allow: Vec<String>,
    /// 插件 `http_get/http_post` 与扩展 `http_request` 回调允许访问的域名后缀。
    /// 空 = 允许公网域名但拒绝私网/回环/链路本地/云元数据目标（解析到内网 IP 的域名亦拒）；
    /// 非空 = 仅精确或子域匹配；名单里显式写某主机名（如 `localhost` 或内网域名）时允许其解析到私网（本地开发例外）。
    pub http_allow: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub workers: usize,
    pub public_url: String,
    pub trust_proxy: bool,
    /// 信任代理白名单：连接对端 IP 命中（精确 IP 或 CIDR，如 `127.0.0.0/8`、`::1`）时才读
    /// X-Forwarded-For / X-Real-IP（审计 #6）。空 = trust_proxy=true 时保持旧行为（无条件信任）
    /// 并在启动时 warn；非空 = 严格按名单（名单外的对端一律不读转发头）。
    pub trusted_proxies: Vec<String>,
    pub max_body_mb: u64,
    pub x_powered_by: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
    pub busy_timeout_ms: u64,
    /// 单写锁（`Db::write`）等待上限（毫秒）；实际生效取 `max(busy_timeout_ms, 本值, 30s)`。
    /// 0 = 仅取 `max(busy_timeout_ms, 30s)`。
    pub write_lock_timeout_ms: u64,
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
    /// 页面 HTML 的 `Cache-Control: public, max-age=<N>`（秒；0 = `no-cache`；默认 60）。
    /// 越小新发布/新评论在 CDN 边缘（如 Cloudflare）的可见性延迟越短，回源越多。
    pub page_max_age_secs: u64,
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
    // security.csrf 配置已删除（审计 #6）：CSRF 校验在全仓无条件执行
    // （admin dispatch 统一 verify_post_csrf + 公开页 verify_csrf_stateless），
    // 该开关从未被读取。旧配置文件里的 csrf=true 会被 unknown_keys 告警忽略、不阻断启动。
    pub argon2_memory_kib: u32,
    pub argon2_iterations: u32,
    pub argon2_parallelism: u32,
    /// 全局同时进行的 argon2 口令校验/哈希上限（防并发放大：每次校验占用数十 MB 内存与数百 ms CPU）。
    pub argon2_max_concurrency: usize,
    /// 密码登录后是否要求邮箱验证码（第二因子）且未启用 TOTP 时触发。
    /// 默认 false：升级不改变现有登录行为；开启后还要求用户邮箱非空且 SMTP 已配置，
    /// 任一不满足时登录按「无法完成第二步」失败关闭（不降级为仅密码），详见部署文档。
    pub login_email_code: bool,
    pub secret_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MailConfig {
    /// 邮件发送通道：`smtp`（默认，兼容旧配置）或 `cloudflare`（Cloudflare Email Sending REST API，无需 SMTP 服务器）。
    pub provider: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_user: String,
    pub smtp_pass: String,
    pub from: String,
    pub tls: String,
    /// Cloudflare 账户 ID（`provider = "cloudflare"` 时必填）。
    pub cf_account_id: String,
    /// scoped Cloudflare API Token（需要 Email Sending 发送权限；`provider = "cloudflare"` 时必填）。
    pub cf_api_token: String,
    /// Cloudflare API 基地址；留空使用 `https://api.cloudflare.com/client/v4`。
    pub cf_api_base: String,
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

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787".into(),
            workers: 0,
            public_url: "http://127.0.0.1:8787".into(),
            trust_proxy: true,
            trusted_proxies: Vec::new(),
            max_body_mb: 12,
            x_powered_by: true,
        }
    }
}
impl Default for DatabaseConfig {
    fn default() -> Self {
        Self { path: "/opt/pagella/var/blog.db".into(), busy_timeout_ms: 5000, write_lock_timeout_ms: 30_000 }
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
            page_max_age_secs: 60,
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
            webp_quality: 80,
        }
    }
}
impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            session_ttl_days: 30,
            session_absolute_days: 90,
            argon2_memory_kib: 65536,
            argon2_iterations: 3,
            argon2_parallelism: 4,
            argon2_max_concurrency: 2,
            login_email_code: false,
            secret_key: String::new(),
        }
    }
}
impl Default for MailConfig {
    fn default() -> Self {
        Self {
            provider: "smtp".into(),
            smtp_host: String::new(),
            smtp_port: 465,
            smtp_user: String::new(),
            smtp_pass: String::new(),
            from: String::new(),
            tls: "implicit".into(),
            cf_account_id: String::new(),
            cf_api_token: String::new(),
            cf_api_base: "https://api.cloudflare.com/client/v4".into(),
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
        // 0.9：未知配置键告警（默认只告警不阻断，`PAGELLA_CONFIG_STRICT=1` 时直接报错）。
        let unknown = unknown_keys(&value);
        if !unknown.is_empty() {
            let list = unknown.join(", ");
            if strict_config() {
                bail!("config.toml 存在未知配置键（严格模式）：{list}");
            }
            tracing::warn!("config.toml 存在未知配置键（已忽略，可能是拼写错误）：{list}");
        }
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
                // 数组型键（如 server.trusted_proxies）：环境变量用逗号分隔字符串传入，
                // 如 PAGELLA__SERVER__TRUSTED_PROXIES=127.0.0.1,::1（审计 #6 的 Docker 默认接线）。
                let value = if matches!(key.as_str(), "trusted_proxies" | "env_allow" | "http_allow") && v != "[]" {
                    toml::Value::Array(
                        v.split(',')
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(|s| toml::Value::String(s.to_string()))
                            .collect(),
                    )
                } else {
                    env_value(&v)
                };
                t.insert(key, value);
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
        if self.server.trust_proxy && self.server.trusted_proxies.is_empty() {
            tracing::warn!(
                "server.trust_proxy=true 但 trusted_proxies 为空：旧行为兼容模式——无条件信任 X-Forwarded-For/X-Real-IP（同机回环反代部署默认如此）；建议显式配置 server.trusted_proxies（如 [\"127.0.0.0/8\", \"::1\"]）收紧为白名单"
            );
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

    /// 资源目录：`<安装根>/resources` —— 默认主题与用户主题同在 `resources/themes`，
    /// 内置插件与用户插件同在 `resources/plugins`（旧名 `usr/` 仅作兼容，见 lib.rs 迁移）。
    pub fn resources_dir(&self) -> std::path::PathBuf {
        self.root_dir().join("resources")
    }

    /// 兼容旧接口：等同 `resources_dir()`。
    pub fn usr_dir(&self) -> std::path::PathBuf {
        self.resources_dir()
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

/// 已知配置键（用于未知键诊断与 `pagella config show` 来源标注）。
pub const KNOWN_KEYS: &[(&str, &[&str])] = &[
    ("server", &["bind", "workers", "public_url", "trust_proxy", "trusted_proxies", "max_body_mb", "x_powered_by"]),
    ("database", &["path", "busy_timeout_ms", "write_lock_timeout_ms"]),
    (
        "cache",
        &["cache_max_bytes", "html_cache", "static_br", "render_max_concurrency", "static_pages", "static_dir"],
    ),
    ("media", &["dir", "max_upload_mb", "sizes", "avif_quality", "webp_quality"]),
    (
        "security",
        &[
            "session_ttl_days",
            "session_absolute_days",
            "argon2_memory_kib",
            "argon2_iterations",
            "argon2_parallelism",
            "argon2_max_concurrency",
            "login_email_code",
            "secret_key",
        ],
    ),
    (
        "mail",
        &[
            "provider",
            "smtp_host",
            "smtp_port",
            "smtp_user",
            "smtp_pass",
            "from",
            "tls",
            "cf_account_id",
            "cf_api_token",
            "cf_api_base",
            "notify_admin",
            "notify_commenter",
        ],
    ),
    ("market", &["index_url", "public_key"]),
    ("update", &["feed_url", "enabled"]),
    ("cache", &["page_max_age_secs"]),
    ("log", &["level", "json", "access"]),
    ("plugin", &["env_allow", "http_allow"]),
];

/// 严格模式：`PAGELLA_CONFIG_STRICT=1` 时未知键直接报错。
pub fn strict_config() -> bool {
    matches!(
        std::env::var("PAGELLA_CONFIG_STRICT").ok().as_deref().map(|s| s.trim().to_ascii_lowercase()),
        Some(ref v) if v == "1" || v == "true" || v == "yes"
    )
}

/// 顶层与各 section 内不在 `KNOWN_KEYS` 的键列表（形如 `server.workerz`）。
pub fn unknown_keys(value: &toml::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(root) = value.as_table() else { return out };
    for (k, v) in root {
        let Some((_, keys)) = KNOWN_KEYS.iter().find(|(s, _)| *s == k.as_str()) else {
            out.push(k.clone());
            continue;
        };
        if let Some(t) = v.as_table() {
            for sk in t.keys() {
                if !keys.contains(&sk.as_str()) {
                    out.push(format!("{k}.{sk}"));
                }
            }
        }
    }
    out.sort();
    out
}

/// 读取并脱敏后的配置展示用：密码/密钥只显示掩码。
pub fn mask_secret(v: &str) -> String {
    if v.is_empty() {
        String::new()
    } else if v.chars().count() <= 6 {
        "******".to_string()
    } else {
        format!("{}…（{} 字符）", v.chars().take(2).collect::<String>(), v.chars().count())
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
        assert_eq!(cfg.usr_dir(), Path::new("/opt/pagella/resources"));
    }

    #[test]
    fn root_and_usr_derive_from_data_dir() {
        let mut cfg = Config::default();
        cfg.database.path = "/srv/blog/var/blog.db".into();
        assert_eq!(cfg.root_dir(), Path::new("/srv/blog"));
        assert_eq!(cfg.usr_dir(), Path::new("/srv/blog/resources"));
    }
}
