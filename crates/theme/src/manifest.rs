use super::*;

/// 主题模板文件白名单后缀。
pub const EDITABLE_EXTS: &[&str] = &["html", "j2", "css", "js", "json", "svg"];
/// 在线编辑单文件上限 256KB。
pub const MAX_EDIT_BYTES: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// A5：渲染依赖跟踪（模板 / 设置 / 菜单 / 小工具 / data / i18n）
// ---------------------------------------------------------------------------
thread_local! {
    static RENDER_DEPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 清空当前线程的依赖记录（一次静态页渲染开始前调用）。
pub fn clear_deps() {
    RENDER_DEPS.with(|d| d.borrow_mut().clear());
}

/// 记录一条渲染依赖（`template:index.html`、`menu:main`、`settings`、`data:links.json`、`i18n:zh-CN`）。
pub fn note_dep(key: impl Into<String>) {
    RENDER_DEPS.with(|d| {
        let mut v = d.borrow_mut();
        let k = key.into();
        if !v.contains(&k) {
            v.push(k);
        }
    });
}

/// 取出并清空当前线程的依赖记录。
pub fn take_deps() -> Vec<String> {
    RENDER_DEPS.with(|d| std::mem::take(&mut *d.borrow_mut()))
}

/// 时区解析进程级缓存（审计 #7）：`date` / `time_format` 每次模板渲染都调 `tz_parse`
/// （IANA 名称 → `chrono_tz::Tz` 的解析含查表），同一时区名在进程内恒定，缓存后只查表。
/// 失败不缓存错误结果：非法时区每次都走解析并报错，保持现有错误语义。
/// 缓存规模有界（时区名种类有限）：超上限整体清空一次兜底，防异常键撑内存。
pub(crate) static TZ_CACHE: OnceLock<RwLock<HashMap<String, chrono_tz::Tz>>> = OnceLock::new();

pub(crate) fn tz_cached(name: &str) -> Result<chrono_tz::Tz, minijinja::Error> {
    let cell = TZ_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cell.read() {
        if let Some(tz) = g.get(name) {
            return Ok(*tz);
        }
    }
    let parsed = pagella_core::util::tz_parse(name).map_err(|e| {
        minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.to_string())
    })?;
    if let Ok(mut g) = cell.write() {
        if g.len() >= 256 {
            g.clear();
        }
        g.insert(name.to_string(), parsed);
    }
    Ok(parsed)
}

/// 站点当前语言（B3：主题 `t()` 文案翻译；由宿主启动时从站点设置写入）。
pub fn set_site_lang(lang: &str) {
    static L: OnceLock<Mutex<String>> = OnceLock::new();
    let cell = L.get_or_init(|| Mutex::new("zh-CN".to_string()));
    let l = lang.trim();
    if !l.is_empty() {
        if let Ok(mut g) = cell.lock() {
            *g = l.to_string();
        }
    }
}

/// 读取站点当前语言。
pub fn site_lang() -> String {
    static L: OnceLock<Mutex<String>> = OnceLock::new();
    let cell = L.get_or_init(|| Mutex::new("zh-CN".to_string()));
    cell.lock().map(|g| g.clone()).unwrap_or_else(|e| e.into_inner().clone())
}

/// 在主题多个目录（子主题 → 父主题）中按相对路径找第一个存在的文件。
pub(crate) fn theme_file(dirs: &[PathBuf], rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains("..") {
        return None;
    }
    for d in dirs {
        let p = d.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 资源内容指纹（前 8 位 sha256；文件不存在返回 None）。
pub(crate) fn asset_version(dirs: &[PathBuf], rel: &str) -> Option<String> {
    let p = theme_file(dirs, rel)?;
    let bytes = fs::read(&p).ok()?;
    Some(sha256_hex(&bytes)[..8].to_string())
}

/// 递归把 TOML 表拍平成 `a.b = "文本"` 的字符串映射（i18n 文案表）。
pub(crate) fn flatten_toml(prefix: &str, v: &toml::Value, out: &mut HashMap<String, String>) {
    match v {
        toml::Value::Table(t) => {
            for (k, val) in t {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten_toml(&key, val, out);
            }
        }
        toml::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        other => {
            out.insert(prefix.to_string(), other.to_string());
        }
    }
}

/// 读取主题 `i18n/<lang>.toml` 文案表（回退 zh-CN → en → 空表）。
pub(crate) fn load_i18n(dirs: &[PathBuf], lang: &str) -> (String, HashMap<String, String>) {
    for cand in [lang, "zh-CN", "en"] {
        let rel = format!("i18n/{cand}.toml");
        if let Some(p) = theme_file(dirs, &rel) {
            if let Ok(text) = fs::read_to_string(&p) {
                if let Ok(v) = text.parse::<toml::Value>() {
                    let mut map = HashMap::new();
                    flatten_toml("", &v, &mut map);
                    return (cand.to_string(), map);
                }
            }
        }
    }
    (lang.to_string(), HashMap::new())
}

/// 必需模板（§10）。
pub const REQUIRED_TEMPLATES: &[&str] = &[
    "layout.html",
    "index.html",
    "post.html",
    "page.html",
    "404.html",
    "partials/head.html",
    "partials/header.html",
    "partials/footer.html",
    "partials/pagination.html",
    "partials/comment_form.html",
    "partials/comment_list.html",
];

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

pub(crate) fn default_setting_type() -> String {
    "text".to_string()
}

/// 主题清单（theme.toml）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeManifest {
    pub slug: String,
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
    pub parent: Option<String>,
    #[serde(default)]
    pub settings: Vec<SettingDef>,
}

pub(crate) fn default_version() -> String {
    "0.1.0".to_string()
}

impl ThemeManifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: ThemeManifest = toml::from_str(text).context("解析 theme.toml 失败")?;
        if m.slug.trim().is_empty() {
            bail!("theme.toml 缺少 slug");
        }
        if !is_valid_slug(&m.slug) {
            bail!("theme.toml 的 slug 非法（只允许 [a-z0-9-]{{1,32}}）: {}", m.slug);
        }
        if m.api != THEME_API {
            bail!("主题 {} 的 api={}，本版本只支持 api={}", m.slug, m.api, THEME_API);
        }
        let mut seen = HashSet::new();
        for s in &m.settings {
            if s.key.trim().is_empty() {
                bail!("主题 {} 的 settings 存在空 key", m.slug);
            }
            if !seen.insert(s.key.clone()) {
                bail!("主题 {} 的 settings 存在重复 key: {}", m.slug, s.key);
            }
            if !["text", "textarea", "color", "select", "bool", "number", "url", "image", "order"]
                .contains(&s.kind.as_str())
            {
                bail!("主题 {} 的 settings 类型不支持: {}", m.slug, s.kind);
            }
        }
        Ok(m)
    }

    /// 设置项默认值（统一转字符串：bool → "1"/"0"）。
    pub fn setting_defaults(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for s in &self.settings {
            if let Some(v) = &s.default {
                out.insert(s.key.clone(), toml_value_to_string(v));
            } else {
                out.insert(s.key.clone(), String::new());
            }
        }
        out
    }
}

pub fn toml_value_to_string(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => {
            if *b {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        other => other.to_string(),
    }
}
