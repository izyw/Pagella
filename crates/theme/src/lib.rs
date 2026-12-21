//! Pagella 主题系统（§10）。
//!
//! - `theme.toml` 清单解析与校验（api==1）
//! - minijinja 模板环境（autoescape 强制、白名单过滤器与函数）
//! - 子主题一层继承（先找子主题目录，再逐文件回退父主题）
//! - 在线编辑：白名单后缀、≤256KB、保存前备份到目标同目录 `.bak-<ts>-<rand>`（审计 #4：备份失败中止保存），再原子写
//! - zip 导入：复用 core 的 `extract_zip_safe`

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{anyhow, bail, Context, Result};
use minijinja::value::Value;
use minijinja::{AutoEscape, Environment, Output, State};
use serde::{Deserialize, Serialize};
use pagella_core::util::{
    atomic_write, extract_zip_safe, fmt_local, now, random_hex, safe_join, sha256_hex, slugify_anchor,
    slugify_ascii,
};
use pagella_core::version::THEME_API;
use pagella_render::{excerpt_from_html, render_markdown, strip_html};

mod html_min;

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
static TZ_CACHE: OnceLock<RwLock<HashMap<String, chrono_tz::Tz>>> = OnceLock::new();

fn tz_cached(name: &str) -> Result<chrono_tz::Tz, minijinja::Error> {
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
fn theme_file(dirs: &[PathBuf], rel: &str) -> Option<PathBuf> {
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
fn asset_version(dirs: &[PathBuf], rel: &str) -> Option<String> {
    let p = theme_file(dirs, rel)?;
    let bytes = fs::read(&p).ok()?;
    Some(sha256_hex(&bytes)[..8].to_string())
}

/// 递归把 TOML 表拍平成 `a.b = "文本"` 的字符串映射（i18n 文案表）。
fn flatten_toml(prefix: &str, v: &toml::Value, out: &mut HashMap<String, String>) {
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
fn load_i18n(dirs: &[PathBuf], lang: &str) -> (String, HashMap<String, String>) {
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

fn default_setting_type() -> String {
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

fn default_version() -> String {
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

pub fn is_valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// 主题列表条目（后台展示用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeInfo {
    pub slug: String,
    pub name: String,
    pub version: String,
    pub api: u32,
    pub author: String,
    pub description: String,
    pub parent: Option<String>,
    pub builtin: bool,
    pub active: bool,
    pub editable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeFile {
    pub path: String,
    pub size: u64,
    pub editable: bool,
}

/// 主题宿主桥（0.8.1）：`(op, args_value) -> result_value`。
/// 由 Web 层注入（连接数据库与插件系统），主题模板里的数据函数经此受控取数：
/// `query_posts` / `get_post` / `query_terms` / `get_user` / `theme_region` / `widget_area` / `menu`。
/// 0.8.1 起参数与返回值直接用 `serde_json::Value` 传递（免去每次调用 JSON 字符串序列化/解析往返）。
pub type ThemeBackend = std::sync::Arc<
    dyn Fn(&str, serde_json::Value) -> std::result::Result<serde_json::Value, String> + Send + Sync,
>;

/// 已构建好的主题运行时（模板环境 + 合并后的设置）。
pub struct ThemeRuntime {
    pub slug: String,
    pub manifest: ThemeManifest,
    pub settings: HashMap<String, String>,
    /// 合并设置的 JSON 对象，构建时预计算（渲染上下文直接复用，不再每次重新序列化 HashMap）。
    pub settings_json: serde_json::Value,
    pub dirs: Vec<PathBuf>,
    env: Environment<'static>,
}

impl ThemeRuntime {
    pub fn render(&self, template: &str, ctx: &impl Serialize) -> Result<String> {
        clear_theme_store();
        note_dep(format!("template:{template}"));
        let tmpl = self
            .env
            .get_template(template)
            .with_context(|| format!("找不到模板 {template}"))?;
        tmpl.render(ctx)
            .map(|h| html_min::minify(&h))
            .with_context(|| format!("渲染模板 {template} 失败"))
    }

    /// 模板存在则用主题模板，否则用内置兜底模板字符串。
    pub fn render_or(&self, template: &str, fallback: &str, ctx: &impl Serialize) -> Result<String> {
        clear_theme_store();
        note_dep(format!("template:{template}"));
        match self.env.get_template(template) {
            Ok(tmpl) => tmpl
                .render(ctx)
                .map(|h| html_min::minify(&h))
                .with_context(|| format!("渲染模板 {template} 失败")),
            Err(_) => self
                .env
                .render_str(fallback, ctx)
                .map(|h| html_min::minify(&h))
                .with_context(|| format!("渲染兜底模板 {template} 失败")),
        }
    }

    pub fn has_template(&self, name: &str) -> bool {
        self.env.get_template(name).is_ok()
    }
}

thread_local! {
    /// 主题 `store_set` / `store_get` 的线程本地存储：每次顶层渲染开始前清空，生命周期 = 单次页面渲染，
    /// 避免不同请求/用户之间串数据。
    static THEME_STORE: std::cell::RefCell<std::collections::HashMap<String, Value>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn clear_theme_store() {
    THEME_STORE.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.clear();
        }
    });
}

/// 主题引擎：管理发现、激活校验、在线编辑与运行时快照。
/// `themes_dir` 即安装根的 `resources/themes`：默认主题 `default` 与用户上传的主题同处一个目录。
pub struct ThemeEngine {
    themes_dir: PathBuf,
    backup_dir: PathBuf,
    site_url_base: String,
    site_tz: String,
    /// slug → 父主题名（`parent`）缓存：清单只在启动 / 重启时读，资产解析等热路径不再每请求读 theme.toml。
    parents: RwLock<std::collections::HashMap<String, Option<String>>>,
    state: RwLock<Arc<ThemeRuntime>>,
    /// 宿主桥（AppState 构建后注入；未注入时数据函数返回明确错误）。
    backend: Arc<RwLock<Option<ThemeBackend>>>,
}

impl ThemeEngine {
    /// 启动加载：`active_slug` 失败时回退 `default`。
    pub fn load(
        themes_dir: PathBuf,
        backup_dir: PathBuf,
        active_slug: &str,
        site_url_base: &str,
        site_tz: &str,
        overrides: &HashMap<String, String>,
    ) -> Result<Self> {
        let engine = ThemeEngine {
            parents: RwLock::new(std::collections::HashMap::new()),
            themes_dir,
            backup_dir,
            site_url_base: site_url_base.trim_end_matches('/').to_string(),
            site_tz: site_tz.to_string(),
            state: RwLock::new(Arc::new(ThemeRuntime {
                slug: String::new(),
                manifest: ThemeManifest {
                    slug: String::new(),
                    name: String::new(),
                    version: String::new(),
                    api: THEME_API,
                    author: String::new(),
                    description: String::new(),
                    parent: None,
                    settings: Vec::new(),
                },
                settings: HashMap::new(),
                settings_json: serde_json::Value::Object(serde_json::Map::new()),
                dirs: Vec::new(),
                env: Environment::new(),
            })),
            backend: Arc::new(RwLock::new(None)),
        };
        match engine.build_runtime(active_slug, overrides) {
            Ok(rt) => {
                *engine.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(rt);
            }
            Err(e) => {
                if active_slug != "default" {
                    let rt = engine
                        .build_runtime("default", overrides)
                        .context("回退主题 default 加载失败")?;
                    *engine.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(rt);
                } else {
                    return Err(e);
                }
            }
        }
        Ok(engine)
    }

    pub fn runtime(&self) -> Arc<ThemeRuntime> {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 注入主题宿主桥（Web 层启动时调用一次；对之后构建的所有运行时生效）。
    pub fn set_backend(&self, backend: ThemeBackend) {
        *self.backend.write().unwrap_or_else(|e| e.into_inner()) = Some(backend);
    }

    /// 按 slug 构建独立运行时（不替换当前启用主题；用于校验、预览与测试）。
    pub fn runtime_for(&self, slug: &str, overrides: &HashMap<String, String>) -> Result<ThemeRuntime> {
        self.build_runtime(slug, overrides)
    }

    pub fn site_url_base(&self) -> &str {
        &self.site_url_base
    }

    /// 重新构建运行时（保存设置 / 激活主题 / 编辑文件后调用）。
    pub fn reload(&self, active_slug: &str, overrides: &HashMap<String, String>) -> Result<()> {
        let rt = self.build_runtime(active_slug, overrides)?;
        *self.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(rt);
        Ok(())
    }

    /// 读（并缓存）slug 的父主题名。主题清单只在启动 / 重启时变化，资产热路径靠缓存避免每请求读盘。
    fn parent_of(&self, slug: &str) -> Option<String> {
        if let Ok(g) = self.parents.read() {
            if let Some(v) = g.get(slug) {
                return v.clone();
            }
        }
        let parent = fs::read_to_string(self.themes_dir.join(slug).join("theme.toml"))
            .ok()
            .and_then(|t| ThemeManifest::parse(&t).ok())
            .and_then(|m| m.parent)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        if let Ok(mut g) = self.parents.write() {
            g.insert(slug.to_string(), parent.clone());
        }
        parent
    }

    /// slug 的目录链（就近优先）：自身目录 → 父主题目录（仅一层）。
    pub fn dirs_for(&self, slug: &str) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let own = self.themes_dir.join(slug);
        if own.is_dir() {
            dirs.push(own);
        }
        if let Some(parent) = self.parent_of(slug) {
            if parent != slug && is_valid_slug(&parent) {
                let pd = self.themes_dir.join(&parent);
                if pd.is_dir() {
                    dirs.push(pd);
                }
            }
        }
        dirs
    }

    /// 主题资源 `/assets/themes/<slug>/<rel>` 的实际文件（热路径用）：先在自身目录找，
    /// 再沿缓存的父主题目录链找；`rel` 须为相对路径且不含空段 / `.` / `..`，越界返回 None。
    pub fn asset_path(&self, slug: &str, rel: &str) -> Option<PathBuf> {
        if !is_valid_slug(slug) || rel.is_empty() || rel.starts_with('/') {
            return None;
        }
        if rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
            return None;
        }
        for d in self.dirs_for(slug) {
            let p = d.join(rel);
            if fs::metadata(&p).map(|m| m.is_file()).unwrap_or(false) {
                return Some(p);
            }
        }
        None
    }

    fn manifest_in_dirs(&self, dirs: &[PathBuf]) -> Option<ThemeManifest> {
        for d in dirs {
            let p = d.join("theme.toml");
            if p.is_file() {
                if let Ok(s) = fs::read_to_string(&p) {
                    if let Ok(m) = ThemeManifest::parse(&s) {
                        return Some(m);
                    }
                }
            }
        }
        None
    }

    pub fn read_manifest(&self, slug: &str) -> Result<ThemeManifest> {
        let dirs = self.dirs_for(slug);
        if dirs.is_empty() {
            bail!("主题不存在: {slug}");
        }
        // dirs_for 依赖清单来解析父主题，首次调用时只含自身目录，足够读到自身清单
        self.manifest_in_dirs(&dirs)
            .ok_or_else(|| anyhow!("主题 {slug} 的 theme.toml 缺失或非法"))
    }

    /// 沿目录链合并后的 `[[settings]]` 列表（先父主题、后子主题）：同名 `key` 由子主题定义
    /// 覆盖且保持父主题里的位置，子主题新增项追加在后。无父主题时即自身清单的 settings。
    pub fn merged_settings(&self, slug: &str) -> Vec<SettingDef> {
        let dirs = self.dirs_for(slug);
        let mut out: Vec<SettingDef> = Vec::new();
        for d in dirs.iter().rev() {
            let p = d.join("theme.toml");
            let Ok(text) = fs::read_to_string(&p) else { continue };
            let Ok(m) = ThemeManifest::parse(&text) else { continue };
            for s in m.settings {
                if let Some(existing) = out.iter_mut().find(|x| x.key == s.key) {
                    *existing = s;
                } else {
                    out.push(s);
                }
            }
        }
        out
    }

    /// 合并后的设置默认值（bool → "1"/"0"），键集合与 `merged_settings` 一致。
    pub fn merged_setting_defaults(&self, slug: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for s in self.merged_settings(slug) {
            let v = match &s.default {
                Some(v) => toml_value_to_string(v),
                None => String::new(),
            };
            out.insert(s.key, v);
        }
        out
    }

    /// 随程序发布的默认主题（`default`）。
    pub fn is_builtin(&self, slug: &str) -> bool {
        slug == "default" && self.themes_dir.join("default").is_dir()
    }

    pub fn exists(&self, slug: &str) -> bool {
        is_valid_slug(slug) && self.themes_dir.join(slug).join("theme.toml").is_file()
    }

    /// 发现 `resources/themes` 下的全部主题（默认主题 + 用户主题）。
    pub fn discover(&self, active_slug: &str) -> Vec<ThemeInfo> {
        let mut out: Vec<ThemeInfo> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let Ok(rd) = fs::read_dir(&self.themes_dir) else { return out };
        for ent in rd.flatten() {
            let dir = ent.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(slug) = ent.file_name().into_string() else { continue };
            if !is_valid_slug(&slug) || !seen.insert(slug.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(dir.join("theme.toml")) else { continue };
            let Ok(m) = ThemeManifest::parse(&text) else { continue };
            // 列表里的 slug 一律取目录名（而非 theme.toml 里的 slug 字段）：
            // 若清单写错 slug，也不会与别的主题撞名，check/activate 会明确报错。
            let active = slug == active_slug;
            out.push(ThemeInfo {
                slug: slug.clone(),
                name: m.name,
                version: m.version,
                api: m.api,
                author: m.author,
                description: m.description,
                parent: m.parent,
                builtin: slug == "default",
                active,
                editable: true,
            });
        }
        out.sort_by(|a, b| b.active.cmp(&a.active).then(a.slug.cmp(&b.slug)));
        out
    }

    /// 激活前校验：api==1、必需模板齐备、全部模板可预编译。
    pub fn validate_for_activation(&self, slug: &str) -> Result<ThemeManifest> {
        if !self.exists(slug) {
            bail!("主题不存在: {slug}");
        }
        let manifest = self.read_manifest(slug)?;
        if manifest.slug.trim() != slug {
            bail!(
                "主题 {slug} 的 theme.toml 中 slug = \"{}\" 与主题目录名不一致，请改为 slug = \"{slug}\"",
                manifest.slug.trim()
            );
        }
        if manifest.api != THEME_API {
            bail!("主题 api 不为 {THEME_API}");
        }
        // 父主题（子主题）：必须存在、api 一致、且只允许一层继承。
        if let Some(parent) = manifest.parent.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            if parent == slug {
                bail!("主题 {slug} 的 parent 不能指向自己");
            }
            if !is_valid_slug(parent) {
                bail!("主题 {slug} 的 parent 非法: {parent}");
            }
            let pdirs = self.dirs_for(parent);
            if pdirs.is_empty() {
                bail!("主题 {slug} 的父主题不存在: {parent}（请先安装父主题）");
            }
            let pm = self
                .manifest_in_dirs(&pdirs)
                .ok_or_else(|| anyhow!("父主题 {parent} 的 theme.toml 缺失或非法"))?;
            if pm.api != THEME_API {
                bail!("父主题 {parent} 的 api={} 不兼容", pm.api);
            }
            if pm.parent.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                bail!("子主题只允许一层继承：父主题 {parent} 自身不能再指定 parent");
            }
        }
        let dirs = self.dirs_for(slug);
        for req in REQUIRED_TEMPLATES {
            if !dirs.iter().any(|d| d.join(req).is_file()) {
                bail!("主题 {slug} 缺少必需模板: {req}");
            }
        }
        // 预编译全部模板
        let mut seen = HashSet::new();
        for d in &dirs {
            for rel in walk_files(d)? {
                if !(rel.ends_with(".html") || rel.ends_with(".j2") || rel.ends_with(".xml")) {
                    continue;
                }
                if !seen.insert(rel.clone()) {
                    continue;
                }
                let src = fs::read_to_string(d.join(&rel))
                    .with_context(|| format!("读取 {} 失败", d.join(&rel).display()))?;
                let mut probe = Environment::new();
                probe.set_auto_escape_callback(|_| AutoEscape::None);
                probe
                    .add_template_owned(rel.clone(), src)
                    .with_context(|| format!("模板 {rel} 语法错误"))?;
            }
        }
        Ok(manifest)
    }

    fn build_runtime(
        &self,
        slug: &str,
        overrides: &HashMap<String, String>,
    ) -> Result<ThemeRuntime> {
        if !self.exists(slug) {
            if slug == "default" {
                bail!("内置主题 default 缺失: {}", self.themes_dir.join("default").display());
            }
            bail!("主题不存在: {slug}");
        }
        let manifest = self.read_manifest(slug)?;
        if manifest.api != THEME_API {
            bail!("主题 {slug} 的 api={} 不兼容（需要 {THEME_API}）", manifest.api);
        }
        let dirs = self.dirs_for(slug);
        if dirs.is_empty() {
            bail!("主题 {slug} 目录缺失");
        }
        let mut settings = self.merged_setting_defaults(slug);
        for (k, v) in overrides {
            settings.insert(k.clone(), v.clone());
        }

        let loader_dirs = dirs.clone();
        let mut env = Environment::new();
        env.set_auto_escape_callback(|name| {
            if name.ends_with(".html") || name.ends_with(".j2") || name.ends_with(".xml") {
                AutoEscape::Html
            } else {
                AutoEscape::None
            }
        });
        env.set_formatter(template_formatter);
        env.set_loader(move |name: &str| {
            if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains("..") {
                return Ok(None);
            }
            for d in &loader_dirs {
                let p = d.join(name);
                if p.is_file() {
                    match fs::read_to_string(&p) {
                        Ok(s) => {
                            note_dep(format!("template:{name}"));
                            return Ok(Some(s));
                        }
                        Err(e) => {
                            return Err(minijinja::Error::new(
                                minijinja::ErrorKind::InvalidOperation,
                                format!("读取模板 {} 失败: {e}", p.display()),
                            ))
                        }
                    }
                }
            }
            Ok(None)
        });

        let slug_owned = slug.to_string();
        let site_base = self.site_url_base.clone();
        let default_tz = self.site_tz.clone();
        let default_tz_date = default_tz.clone();
        let settings_for_fn = settings.clone();
        let settings_exist = settings.keys().cloned().collect::<HashSet<_>>();

        // ---- 过滤器（白名单外不注册） ----
        env.add_filter(
            "date",
            move |ts: Value, fmt: String, tz: Option<String>| -> Result<String, minijinja::Error> {
                let secs = value_to_i64(&ts).ok_or_else(|| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "date 过滤器需要 Unix 秒")
                })?;
                let zone = tz
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| default_tz_date.clone());
                let parsed = tz_cached(&zone)?;
                Ok(fmt_local(secs, parsed, &fmt))
            },
        );
        env.add_filter("excerpt", |v: Value, n: usize| -> String {
            let s = v.to_string();
            excerpt_from_html(&s, n)
        });
        env.add_filter("strip_html", |v: Value| -> String { strip_html(&v.to_string()) });
        env.add_filter("markdown", |v: Value| -> Value {
            let r = render_markdown(&v.to_string());
            Value::from_safe_string(r.html)
        });
        {
            let slug_asset = slug_owned.clone();
            let dirs_asset = dirs.clone();
            env.add_filter("asset", move |path: String| -> String {
                let rel = path.trim_start_matches('/').to_string();
                let base = format!("/assets/themes/{}/{}", slug_asset, rel);
                match asset_version(&dirs_asset, &rel) {
                    Some(v) => format!("{base}?v={v}"),
                    None => base,
                }
            });
            let slug_asset2 = slug_owned.clone();
            let dirs_asset2 = dirs.clone();
            env.add_filter("theme_asset", move |path: String| -> String {
                let rel = path.trim_start_matches('/').to_string();
                let base = format!("/assets/themes/{}/{}", slug_asset2, rel);
                match asset_version(&dirs_asset2, &rel) {
                    Some(v) => format!("{base}?v={v}"),
                    None => base,
                }
            });
            let slug_fp = slug_owned.clone();
            let dirs_fp = dirs.clone();
            env.add_filter("fingerprint", move |path: String| -> Value {
                let rel = path.trim_start_matches('/').to_string();
                let url = format!("/assets/themes/{}/{}", slug_fp, rel);
                let (hash, version) = match theme_file(&dirs_fp, &rel) {
                    Some(p) => match fs::read(&p) {
                        Ok(bytes) => {
                            let hex_hash = sha256_hex(&bytes);
                            (hex_hash.clone(), hex_hash[..8].to_string())
                        }
                        Err(_) => (String::new(), String::new()),
                    },
                    None => (String::new(), String::new()),
                };
                let integrity = if hash.is_empty() {
                    String::new()
                } else {
                    use base64::Engine as _;
                    let raw = hex::decode(&hash).unwrap_or_default();
                    format!("sha256-{}", base64::engine::general_purpose::STANDARD.encode(raw))
                };
                let full_url = if version.is_empty() { url } else { format!("{url}?v={version}") };
                Value::from_serialize(serde_json::json!({"url": full_url, "hash": hash, "integrity": integrity}))
            });
        }
        {
            let base = site_base.clone();
            env.add_filter("url", move |path: String| -> String { join_site_url(&base, &path) });
        }
        env.add_filter("json", |v: Value| -> Result<String, minijinja::Error> {
            serde_json::to_string(&v).map_err(|e| {
                minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.to_string())
            })
        });

        // ---- 函数 ----
        {
            let slug_fn = slug_owned.clone();
            env.add_function("theme_url", move || -> String {
                format!("/assets/themes/{slug_fn}")
            });
        }
        {
            let base = site_base.clone();
            env.add_function("site_url", move |path: String| -> String { join_site_url(&base, &path) });
        }
        {
            let map = settings_for_fn;
            env.add_function("settings", move |key: String| -> Value {
                match map.get(&key) {
                    Some(v) => Value::from(v.clone()),
                    None => Value::from(()),
                }
            });
        }
        {
            let keys = settings_exist;
            env.add_function("has_setting", move |key: String| -> bool { keys.contains(&key) });
        }

        // ---- 受控数据函数（0.8.1，经宿主桥查询，失败返回模板错误） ----
        let make_backend_call = {
            let backend = self.backend.clone();
            move |op: &'static str, args: serde_json::Value| -> Result<minijinja::Value, minijinja::Error> {
                let b = backend
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .ok_or_else(|| {
                        minijinja::Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            format!("主题函数 {op} 不可用：宿主未接入数据后端"),
                        )
                    })?;
                let v = b(op, args).map_err(|e| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, format!("{op} 失败: {e}"))
                })?;
                Ok(minijinja::Value::from_serialize(&v))
            }
        };
        let backend_value_args = |args: &minijinja::Value| -> serde_json::Value {
            // 允许对象 / 关键字参数 / 数字 / 字符串 / 无参
            let js: serde_json::Value = serde_json::to_value(args).unwrap_or(serde_json::Value::Null);
            match js {
                serde_json::Value::Object(_) => js,
                serde_json::Value::Number(n) => serde_json::json!({"id": n}),
                serde_json::Value::String(s) => serde_json::json!({"slug": s}),
                serde_json::Value::Null => serde_json::json!({}),
                other => other,
            }
        };
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("query_posts", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_posts", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_post", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("get_post", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("query_terms", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_terms", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_terms", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_terms", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_user", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("get_user", conv(&args))
            });
        }
        {
            // site_stats()：站点统计（已发布文章数、分类/标签数、总字符数）
            let call = make_backend_call.clone();
            env.add_function("site_stats", move || -> Result<minijinja::Value, minijinja::Error> {
                call("site_stats", serde_json::json!({}))
            });
        }
        {
            let call = make_backend_call.clone();
            env.add_function("theme_region", move |name: String, args: Option<minijinja::Value>| -> Result<minijinja::Value, minijinja::Error> {
                let mut obj = match args.as_ref().map(|a| serde_json::to_value(a).unwrap_or(serde_json::Value::Null)) {
                    Some(serde_json::Value::Object(m)) => m,
                    _ => serde_json::Map::new(),
                };
                obj.insert("name".into(), serde_json::Value::String(name));
                let v = call("theme_region", serde_json::Value::Object(obj))?;
                let html = v
                    .get_attr("html")
                    .ok()
                    .and_then(|h| h.as_str().map(|x| x.to_string()))
                    .unwrap_or_default();
                Ok(minijinja::Value::from_safe_string(html))
            });
        }
        {
            let call = make_backend_call.clone();
            env.add_function("widget_area", move |name: String| -> Result<minijinja::Value, minijinja::Error> {
                let v = call("widget_area", serde_json::json!({"name": name}))?;
                let html = v
                    .get_attr("html")
                    .ok()
                    .and_then(|h| h.as_str().map(|x| x.to_string()))
                    .unwrap_or_default();
                Ok(minijinja::Value::from_safe_string(html))
            });
        }

        {
            let call = make_backend_call.clone();
            env.add_function("menu", move |name: Option<String>| -> Result<minijinja::Value, minijinja::Error> {
                let n = name.unwrap_or_else(|| "main".to_string());
                call("menu", serde_json::json!({"name": n}))
            });
        }

        // ---- A5/B9：资源哈希、字符串处理、数据文件、i18n、局部缓存 ----
        {
            let default_tz = default_tz.clone();
            env.add_filter("sha256", |v: Value| -> String { sha256_hex(v.to_string().as_bytes()) });
            env.add_filter("base64", |v: Value| -> String {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(v.to_string().as_bytes())
            });
            env.add_filter("urlize", |v: Value| -> String { slugify_ascii(&v.to_string()) });
            env.add_filter("anchorize", |v: Value| -> String { slugify_anchor(&v.to_string()) });
            env.add_filter("time_format", move |ts: Value, fmt: String, tz: Option<String>| -> Result<String, minijinja::Error> {
                let secs = value_to_i64(&ts).ok_or_else(|| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "time_format 需要 Unix 秒")
                })?;
                let zone = tz
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| default_tz.clone());
                let parsed = tz_cached(&zone)?;
                Ok(fmt_local(secs, parsed, &fmt))
            });
            env.add_filter("truncate", |v: Value, n: usize, suffix: Option<String>| -> String {
                let s = v.to_string();
                let total = s.chars().count();
                let mut out: String = s.chars().take(n).collect();
                if total > n {
                    out.push_str(suffix.as_deref().unwrap_or("…"));
                }
                out
            });
            env.add_filter("title", |v: Value| -> String {
                v.to_string()
                    .split_whitespace()
                    .map(|w| {
                        let mut c = w.chars();
                        match c.next() {
                            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                            None => String::new(),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            env.add_filter("uniq", |v: Value| -> Result<Value, minijinja::Error> {
                let mut seen = HashSet::new();
                let mut out = Vec::new();
                for item in v.try_iter()? {
                    let key = item.to_string();
                    if seen.insert(key) {
                        out.push(item);
                    }
                }
                Ok(Value::from_serialize(out))
            });
            env.add_filter("merge", |a: Value, b: Value| -> Result<Value, minijinja::Error> {
                let mut ma = serde_json::to_value(&a).unwrap_or(serde_json::json!({}));
                let mb = serde_json::to_value(&b).unwrap_or(serde_json::json!({}));
                if let (Some(oa), Some(ob)) = (ma.as_object_mut(), mb.as_object()) {
                    for (k, v) in ob {
                        oa.insert(k.clone(), v.clone());
                    }
                }
                Ok(Value::from_serialize(ma))
            });
            env.add_filter("slice", |v: Value, start: usize, end: Option<usize>| -> Result<Value, minijinja::Error> {
                let items: Vec<Value> = v.try_iter()?.collect();
                let e = end.unwrap_or(items.len()).min(items.len());
                let s = start.min(e);
                Ok(Value::from_serialize(items[s..e].to_vec()))
            });
            env.add_filter("group_by", |v: Value, attr: String| -> Result<Value, minijinja::Error> {
                let mut map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                for item in v.try_iter()? {
                    let key = match item.get_attr(&attr) {
                        Ok(k) => k.to_string(),
                        Err(_) => "other".to_string(),
                    };
                    map.entry(key).or_default().push(item);
                }
                Ok(Value::from_serialize(map))
            });
            env.add_filter("where", |v: Value, attr: String, val: Option<Value>| -> Result<Value, minijinja::Error> {
                let mut out = Vec::new();
                for item in v.try_iter()? {
                    let got = item.get_attr(&attr).ok();
                    let keep = match (&val, got) {
                        (Some(want), Some(g)) => g.to_string() == want.to_string(),
                        (Some(_), None) => false,
                        (None, Some(g)) => g.is_true() || !g.is_none(),
                        (None, None) => false,
                    };
                    if keep {
                        out.push(item);
                    }
                }
                Ok(Value::from_serialize(out))
            });
        }
        {
            // theme_data(name)：读取主题 data/ 目录下的 JSON/TOML/YAML 风格文本
            let dirs_data = dirs.clone();
            env.add_function("theme_data", move |name: String| -> Result<Value, minijinja::Error> {
                let rel = format!("data/{}", name.trim_start_matches('/'));
                note_dep(format!("data:{name}"));
                let Some(p) = theme_file(&dirs_data, &rel) else { return Ok(Value::UNDEFINED) };
                let text = fs::read_to_string(&p).map_err(|e| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.to_string())
                })?;
                if rel.ends_with(".json") {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        return Ok(Value::from_serialize(v));
                    }
                } else if rel.ends_with(".toml") {
                    if let Ok(v) = text.parse::<toml::Value>() {
                        if let Ok(v) = serde_json::to_value(&v) {
                            return Ok(Value::from_serialize(v));
                        }
                    }
                }
                Ok(Value::from(text))
            });
        }
        {
            // t(key, args?)：主题 i18n 文案翻译（B3）
            let (lang_loaded, i18n_map) = load_i18n(&dirs, &site_lang());
            let lang_for_dep = lang_loaded.clone();
            env.add_function(
                "t",
                move |key: String, args: Option<Value>| -> String {
                    note_dep(format!("i18n:{lang_for_dep}"));
                    let raw = i18n_map.get(&key).cloned().unwrap_or(key);
                    let Some(a) = args else { return raw };
                    let js = serde_json::to_value(&a).unwrap_or(serde_json::Value::Null);
                    let mut out = raw;
                    if let Some(obj) = js.as_object() {
                        for (k, v) in obj {
                            let rep = match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            out = out.replace(&format!("{{{k}}}"), &rep);
                        }
                    } else if let Some(arr) = js.as_array() {
                        for (i, v) in arr.iter().enumerate() {
                            let rep = match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            out = out.replace(&format!("{{{i}}}"), &rep);
                        }
                    }
                    out
                },
            );
        }
        {
            // B4：related_posts(post | {"id": n, "limit": k}[]) 经宿主后端查询
            let call = make_backend_call.clone();
            env.add_function("related_posts", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("related_posts", serde_json::to_value(&args).unwrap_or(serde_json::Value::Null))
            });
            // B1：image(src | {"id": n}, w=640, h=.., mode="fit|fill", fm="webp", q=80) 生成按需派生 URL
            let call_img = make_backend_call.clone();
            env.add_function(
                "image",
                move |a: minijinja::Value, kw: minijinja::value::Kwargs| -> Result<minijinja::Value, minijinja::Error> {
                    let mut obj = match serde_json::to_value(&a).unwrap_or(serde_json::Value::Null) {
                        serde_json::Value::Object(m) => m,
                        serde_json::Value::String(s) => {
                            let mut m = serde_json::Map::new();
                            m.insert("src".into(), serde_json::Value::String(s));
                            m
                        }
                        serde_json::Value::Number(n) => {
                            let mut m = serde_json::Map::new();
                            m.insert("id".into(), serde_json::Value::Number(n));
                            m
                        }
                        _ => serde_json::Map::new(),
                    };
                    for k in ["w", "h", "mode", "anchor", "fm", "q", "alt", "class", "sizes", "loading"] {
                        if let Ok(Some(v)) = kw.peek::<Option<minijinja::Value>>(k) {
                            obj.insert(k.to_string(), serde_json::to_value(&v).unwrap_or(serde_json::Value::Null));
                        }
                    }
                    call_img("image", serde_json::Value::Object(obj))
                },
            );
        }
        {
            // B9：partial_cached(name, key, args?) 请求内局部缓存渲染；store_set / store_get 请求级键值
            let partial_cache: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
            let pc = partial_cache.clone();
            env.add_function(
                "partial_cached",
                move |state: &State, name: String, key: String, args: Option<Value>| -> Result<Value, minijinja::Error> {
                    let tpl_name = format!("partials/{name}.html");
                    let args_json = args
                        .as_ref()
                        .map(|a| serde_json::to_string(&serde_json::to_value(a).unwrap_or(serde_json::Value::Null)).unwrap_or_default())
                        .unwrap_or_default();
                    let cache_key = format!("{name}|{key}|{args_json}");
                    if let Ok(m) = pc.lock() {
                        if let Some(html) = m.get(&cache_key) {
                            return Ok(Value::from_safe_string(html.clone()));
                        }
                    }
                    let mut ctx = serde_json::Map::new();
                    if let Some(a) = &args {
                        if let Ok(serde_json::Value::Object(m)) = serde_json::to_value(a) {
                            for (k, v) in m {
                                ctx.insert(k, v);
                            }
                        }
                    }
                    ctx.insert("key".into(), serde_json::Value::String(key));
                    let tmpl = state.env().get_template(&tpl_name).map_err(|e| {
                        minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, format!("partial_cached: {e}"))
                    })?;
                    let html = tmpl.render(Value::from_serialize(&ctx)).unwrap_or_default();
                    if let Ok(mut m) = pc.lock() {
                        // 简单上限：超出即清空（主题重载时整个 runtime 重建，缓存随之丢弃）
                        if m.len() >= 512 {
                            m.clear();
                        }
                        m.insert(cache_key, html.clone());
                    }
                    Ok(Value::from_safe_string(html))
                },
            );
            env.add_function("store_set", |key: String, val: Value| -> Value {
                THEME_STORE.with(|cell| {
                    if let Ok(mut m) = cell.try_borrow_mut() {
                        if m.len() < 256 || m.contains_key(&key) {
                            m.insert(key, val);
                        }
                    }
                });
                Value::from(())
            });
            env.add_function("store_get", |key: String, default: Option<Value>| -> Value {
                let got = THEME_STORE.with(|cell| cell.borrow().get(&key).cloned());
                got.or(default).unwrap_or(Value::from(()))
            });
        }

        let settings_json =
            serde_json::to_value(&settings).unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
        Ok(ThemeRuntime {
            slug: slug_owned,
            manifest,
            settings,
            settings_json,
            dirs,
            env,
        })
    }

    /// 列出主题文件（相对路径、大小、是否可在线编辑）。
    pub fn list_files(&self, slug: &str) -> Result<Vec<ThemeFile>> {
        if !self.exists(slug) {
            bail!("主题不存在: {slug}");
        }
        let dirs = self.dirs_for(slug);
        let mut seen = BTreeMap::new();
        for d in &dirs {
            for rel in walk_files(d)? {
                seen.entry(rel.clone()).or_insert_with(|| {
                    let size = fs::metadata(d.join(&rel)).map(|m| m.len()).unwrap_or(0);
                    ThemeFile {
                        editable: is_editable_path(&rel),
                        path: rel,
                        size,
                    }
                });
            }
        }
        Ok(seen.into_values().collect())
    }

    /// 读取主题文件（只允许白名单后缀）。
    pub fn read_file(&self, slug: &str, rel: &str) -> Result<String> {
        if !is_editable_path(rel) {
            bail!("该文件类型不允许在线编辑: {rel}");
        }
        for d in self.dirs_for(slug) {
            let p = safe_join(&d, rel).ok_or_else(|| anyhow!("非法相对路径: {rel}"))?;
            if p.is_file() {
                let meta = fs::metadata(&p)?;
                if meta.len() as usize > MAX_EDIT_BYTES {
                    bail!("文件超过 256KB 上限");
                }
                return Ok(fs::read_to_string(&p)?);
            }
        }
        bail!("文件不存在: {rel}")
    }

    /// 保存主题文件：校验后缀/大小，备份旧文件，内置主题走写时复制到用户目录。
    /// 返回实际写入的路径。
    pub fn save_file(&self, slug: &str, rel: &str, content: &str) -> Result<PathBuf> {
        if !self.exists(slug) {
            bail!("主题不存在: {slug}");
        }
        if !is_editable_path(rel) {
            bail!("该文件类型不允许在线编辑: {rel}");
        }
        if content.len() > MAX_EDIT_BYTES {
            bail!("内容超过 256KB 上限");
        }
        // 先取旧内容（从目录链里找）
        let old_path = self
            .dirs_for(slug)
            .into_iter()
            .map(|d| d.join(rel))
            .find(|p| p.is_file());
        let target = safe_join(&self.themes_dir.join(slug), rel)
            .ok_or_else(|| anyhow!("非法相对路径: {rel}"))?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        // 审计 #4：先备份（目标路径 `.bak-<ts>-<rand>`，与目标同目录免跨设备拷贝），
        // 备份失败必须中止保存并保留原文件——旧代码 `let _ = fs::copy(..)` 吞错后
        // 继续直写截断，备份没成、原文件已毁。备份成功后走 atomic_write。
        backup_then_save(&target, old_path.as_deref(), content.as_bytes())?;
        Ok(target)
    }

    /// 删除用户主题（default 与当前启用主题不可删）。
    pub fn delete_theme(&self, slug: &str, active_slug: &str) -> Result<()> {
        if slug == "default" {
            bail!("内置主题 default 不可删除");
        }
        if slug == active_slug {
            bail!("当前启用的主题不可删除");
        }
        let dir = self.themes_dir.join(slug);
        if !dir.is_dir() {
            bail!("主题 {slug} 不存在");
        }
        fs::remove_dir_all(&dir).with_context(|| format!("删除 {} 失败", dir.display()))?;
        Ok(())
    }

    /// 导入主题 zip，返回 slug。成功后位于 `<安装根>/resources/themes/<slug>`。
    pub fn import_zip(&self, bytes: &[u8]) -> Result<String> {
        fs::create_dir_all(&self.themes_dir)?;
        let staging = self.themes_dir.join(format!(".staging-{}", random_hex(6)));
        fs::create_dir_all(&staging)?;
        let res = (|| -> Result<String> {
            extract_zip_safe(bytes, &staging)?;
            // 定位 theme.toml：根目录或唯一子目录
            let mut root = staging.clone();
            if !root.join("theme.toml").is_file() {
                let subdirs: Vec<PathBuf> = fs::read_dir(&staging)?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                if subdirs.len() == 1 && subdirs[0].join("theme.toml").is_file() {
                    root = subdirs[0].clone();
                } else {
                    bail!("zip 内未找到 theme.toml");
                }
            }
            let text = fs::read_to_string(root.join("theme.toml"))?;
            let manifest = ThemeManifest::parse(&text)?;
            let slug = manifest.slug.clone();
            if slug == "default" {
                bail!("slug 不能为保留名 default");
            }
            if self.exists(&slug) {
                bail!("主题 {slug} 已存在，请先删除或更换 slug");
            }
            // 子主题校验：父主题必须已安装（内置或用户目录），且只允许一层继承；
            // 必需模板只需在「子主题 + 父主题」链上齐备（子主题可只放差异文件）。
            let mut chain: Vec<PathBuf> = vec![root.clone()];
            if let Some(parent) = manifest.parent.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                if parent == slug {
                    bail!("主题 {slug} 的 parent 不能指向自己");
                }
                if !is_valid_slug(parent) {
                    bail!("主题 {slug} 的 parent 非法: {parent}");
                }
                let mut pdirs: Vec<PathBuf> = Vec::new();
                {
                    let base = &self.themes_dir;
                    let pd = base.join(parent);
                    if pd.is_dir() {
                        pdirs.push(pd);
                    }
                }
                if pdirs.is_empty() {
                    bail!("父主题不存在: {parent}（请先上传父主题）");
                }
                let pm = self
                    .manifest_in_dirs(&pdirs)
                    .ok_or_else(|| anyhow!("父主题 {parent} 的 theme.toml 缺失或非法"))?;
                if pm.api != THEME_API {
                    bail!("父主题 {parent} 的 api={} 不兼容", pm.api);
                }
                if pm.parent.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                    bail!("子主题只允许一层继承：父主题 {parent} 自身不能再指定 parent");
                }
                chain.extend(pdirs);
            }
            for req in REQUIRED_TEMPLATES {
                if !chain.iter().any(|d| d.join(req).is_file()) {
                    bail!("主题缺少必需模板: {req}（子主题未覆盖时需在父主题中存在）");
                }
            }
            let dest = self.themes_dir.join(&slug);
            fs::rename(&root, &dest).with_context(|| format!("移动到 {} 失败", dest.display()))?;
            // 校验可编译
            let engine = ThemeEngine {
                parents: RwLock::new(std::collections::HashMap::new()),
                themes_dir: self.themes_dir.clone(),
                backup_dir: self.backup_dir.clone(),
                site_url_base: self.site_url_base.clone(),
                site_tz: self.site_tz.clone(),
                state: RwLock::new(Arc::new(ThemeRuntime {
                    slug: String::new(),
                    manifest: manifest.clone(),
                    settings: HashMap::new(),
                    settings_json: serde_json::Value::Object(serde_json::Map::new()),
                    dirs: Vec::new(),
                    env: Environment::new(),
                })),
                backend: self.backend.clone(),
            };
            if let Err(e) = engine.validate_for_activation(&slug) {
                let _ = fs::remove_dir_all(&dest);
                return Err(e);
            }
            Ok(slug)
        })();
        let _ = fs::remove_dir_all(&staging);
        res
    }
}

/// 自定义模板值格式化：在 HTML 自动转义模式下，与 minijinja 默认行为一致地转义
/// `< > & " '`，但**不转义 `/`**。minijinja 默认的 `HtmlEscape` 会把每个 `/` 写成
/// `&#x2f;`，页面里所有 URL（href/src/action）都被实体膨胀；`/` 出现在文本或带引号的
/// 属性值里无需转义，去掉后产出更小、更干净。安全字符串原样输出；非 HTML 模式原样输出。
fn template_formatter(
    out: &mut Output,
    state: &State,
    value: &Value,
) -> std::result::Result<(), minijinja::Error> {
    let raw = value.to_string();
    if value.is_safe() || state.auto_escape() != AutoEscape::Html {
        return out.write_str(&raw).map_err(minijinja::Error::from);
    }
    if raw.bytes().any(|b| matches!(b, b'<' | b'>' | b'&' | b'"' | b'\'')) {
        let mut esc = String::with_capacity(raw.len() + 16);
        for c in raw.chars() {
            match c {
                '<' => esc.push_str("&lt;"),
                '>' => esc.push_str("&gt;"),
                '&' => esc.push_str("&amp;"),
                '"' => esc.push_str("&quot;"),
                '\'' => esc.push_str("&#x27;"),
                other => esc.push(other),
            }
        }
        out.write_str(&esc).map_err(minijinja::Error::from)
    } else {
        out.write_str(&raw).map_err(minijinja::Error::from)
    }
}

/// 审计 #4：主题文件「先备份、再原子写」判定（从 `save_file` 抽出便于单测）。
/// `old` 存在时先拷到目标同目录 `.bak-<ts>-<rand>`；拷贝或校验失败立刻 bail，
///   此时目标文件尚未动（保持原文）。
/// 备份成功后用 core `atomic_write` 写新内容（写一半不毁原文件）。
/// 备份放目标同目录而非 `backup_dir/<slug>/<ts>/`：同目录拷贝免跨设备，且权限/可写性
/// 与目标一致——若目标目录不可写，备份先失败、保存中止，语义清晰。
fn backup_then_save(target: &Path, old: Option<&Path>, content: &[u8]) -> Result<()> {
    if let Some(old) = old {
        let stem = target.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let bak = target.with_file_name(format!("{stem}.bak-{}-{}", now(), random_hex(4)));
        let copied = fs::copy(old, &bak)
            .with_context(|| format!("备份旧主题文件失败（{} → {}），已中止保存", old.display(), bak.display()))?;
        let src_len = fs::metadata(old).map(|m| m.len()).unwrap_or(0);
        if copied != src_len {
            let _ = fs::remove_file(&bak);
            bail!("备份主题文件不完整（{} → {}：{copied}/{src_len} 字节），已中止保存", old.display(), bak.display());
        }
    }
    atomic_write(target, content).with_context(|| format!("原子写主题文件失败：{}", target.display()))
}

fn is_editable_path(rel: &str) -> bool {
    let ext = Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    EDITABLE_EXTS.contains(&ext.as_str()) && !rel.split('/').any(|p| p == ".." || p.is_empty() && rel.starts_with('/'))
}

fn walk_files(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    walk_inner(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_inner(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk_inner(root, &p, out)?;
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                if let Some(s) = rel.to_str() {
                    out.push(s.replace('\\', "/"));
                }
            }
        }
    }
    Ok(())
}

fn join_site_url(base: &str, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        return path.to_string();
    }
    if path.is_empty() || path == "/" {
        return format!("{base}/");
    }
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

fn value_to_i64(v: &Value) -> Option<i64> {
    if let Ok(i) = i64::try_from(v.clone()) {
        return Some(i);
    }
    let s = v.to_string();
    s.trim().parse::<i64>().ok()
}

/// 测试与工具：由 slug 生成合法性检查。
pub fn theme_slug_from_name(name: &str) -> String {
    let s = slugify_ascii(name);
    if s.is_empty() {
        "theme".to_string()
    } else {
        s
    }
}

/// 解析主题静态资源的实际文件路径（`/assets/themes/<slug>/<rel>` 的落盘位置）：
/// 先在主题自身目录 `themes/<slug>/<rel>` 找；找不到再沿父主题目录（子主题继承父主题的
/// CSS / JS / 字体 / 图标等，仅一层）查找，子主题目录放同名文件即可覆盖。
/// `slug` 必须是合法 slug；`rel` 必须是相对路径且不含空段、`.`、`..`，越界一律返回 None。
pub fn resolve_theme_asset(themes_dir: &Path, slug: &str, rel: &str) -> Option<PathBuf> {
    if !is_valid_slug(slug) || rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    if rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return None;
    }
    let own = themes_dir.join(slug);
    let mut dirs = vec![own.clone()];
    // 父主题（仅一层）：读自身 theme.toml 的 parent
    if let Ok(text) = fs::read_to_string(own.join("theme.toml")) {
        if let Ok(m) = ThemeManifest::parse(&text) {
            if let Some(parent) = m.parent.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                if parent != slug && is_valid_slug(parent) {
                    dirs.push(themes_dir.join(parent));
                }
            }
        }
    }
    for d in dirs {
        let p = d.join(rel);
        if fs::metadata(&p).map(|meta| meta.is_file()).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("pagella-theme-test-{tag}-{}", random_hex(4)));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_min_theme(dir: &Path, slug: &str) {
        fs::create_dir_all(dir.join("partials")).unwrap();
        fs::write(
            dir.join("theme.toml"),
            format!("slug = \"{slug}\"\nname = \"T\"\nversion = \"1.0.0\"\napi = 1\n"),
        )
        .unwrap();
        for t in REQUIRED_TEMPLATES {
            fs::write(dir.join(t), format!("<!-- {t} -->{{% block content %}}{{% endblock %}}")).unwrap();
        }
        fs::write(dir.join("index.html"), "{% extends \"layout.html\" %}{% block content %}{{ posts|length }}{% endblock %}").unwrap();
    }

    #[test]
    fn manifest_rejects_bad_api() {
        let m = ThemeManifest::parse("slug=\"x\"\napi=2\n");
        assert!(m.is_err());
        let ok = ThemeManifest::parse("slug=\"x\"\napi=1\nsettings=[{key=\"a\",type=\"bool\",default=true}]").unwrap();
        assert_eq!(ok.setting_defaults().get("a").unwrap(), "1");
    }

    #[test]
    fn child_theme_assets_resolve_through_parent_chain() {
        let root = tmp_dir("assets");
        let themes = root.join("themes");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(parent.join("style.css"), "body{}").unwrap();
        let child = themes.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(
            child.join("theme.toml"),
            "slug = \"child\"\nname = \"C\"\nversion = \"1.0.0\"\napi = 1\nparent = \"parent\"\n",
        )
        .unwrap();
        fs::write(child.join("own.css"), "x{}").unwrap();
        // 子主题自己的资源优先
        assert_eq!(resolve_theme_asset(&themes, "child", "own.css").unwrap(), child.join("own.css"));
        // 子主题没有的资源沿父主题目录链找到
        assert_eq!(resolve_theme_asset(&themes, "child", "style.css").unwrap(), parent.join("style.css"));
        // 子主题同名文件覆盖父主题
        fs::write(child.join("style.css"), "child{}").unwrap();
        assert_eq!(resolve_theme_asset(&themes, "child", "style.css").unwrap(), child.join("style.css"));
        // 越界 / 非法 slug / 不存在 → None
        assert!(resolve_theme_asset(&themes, "child", "../default/index.html").is_none());
        assert!(resolve_theme_asset(&themes, "child", "/etc/passwd").is_none());
        assert!(resolve_theme_asset(&themes, "child", "a//b").is_none());
        assert!(resolve_theme_asset(&themes, "Bad_Slug", "x").is_none());
        assert!(resolve_theme_asset(&themes, "child", "nope.css").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_rejects_slug_mismatch_and_discover_uses_dir_slug() {
        let root = tmp_dir("slugmismatch");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        // 清单里的 slug 写成 default，但目录叫 demo-skin
        write_min_theme(&themes.join("demo-skin"), "default");
        let eng = ThemeEngine::load(themes.clone(), backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let err = eng.validate_for_activation("demo-skin").unwrap_err().to_string();
        assert!(err.contains("不一致"), "err={err}");
        // 列表按目录名展示，不再与管理清单里的 slug 撞名
        let list = eng.discover("default");
        assert!(list.iter().any(|t| t.slug == "demo-skin"), "应按目录名列出 demo-skin");
        assert_eq!(list.iter().filter(|t| t.slug == "default").count(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn child_theme_inherits_parent_settings_definitions() {
        let root = tmp_dir("childsettings");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(
            parent.join("theme.toml"),
            "slug=\"parent\"\nname=\"P\"\nversion=\"1.0.0\"\napi=1\nsettings=[\n{key=\"a\",type=\"text\",default=\"pa\"},\n{key=\"b\",type=\"bool\",default=true},\n]\n",
        )
        .unwrap();
        let child = themes.join("child");
        write_min_theme(&child, "child");
        fs::write(
            child.join("theme.toml"),
            "slug=\"child\"\nname=\"C\"\nversion=\"1.0.0\"\napi=1\nparent=\"parent\"\nsettings=[\n{key=\"b\",type=\"bool\",default=false},\n{key=\"c\",type=\"text\",default=\"cc\"},\n]\n",
        )
        .unwrap();
        fs::write(
            child.join("index.html"),
            "{% extends \"layout.html\" %}{% block content %}{{ settings(\"a\") }}|{{ settings(\"b\") }}|{{ settings(\"c\") }}|{% if has_setting(\"a\") %}Y{% else %}N{% endif %}{% endblock %}",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "child", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let keys: Vec<String> = eng.merged_settings("child").into_iter().map(|s| s.key).collect();
        assert_eq!(keys, vec!["a", "b", "c"], "父顺序 + 子新增追加，同名不留重复");
        let d = eng.merged_setting_defaults("child");
        assert_eq!(d.get("a").unwrap(), "pa");
        assert_eq!(d.get("b").unwrap(), "0", "子主题同名声明覆盖父默认");
        assert_eq!(d.get("c").unwrap(), "cc");
        // 运行时（模板里的 settings()/has_setting()）同样能看到合并后的键：a 来自父、b 被子的 false 覆盖、c 是子新增
        let out = eng.runtime().render("index.html", &minijinja::context! {}).unwrap();
        assert!(out.contains("pa|0|cc|Y"), "out={out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_asset_path_uses_cached_parent_chain() {
        let root = tmp_dir("assetpath");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(parent.join("style.css"), "body{}").unwrap();
        let child = themes.join("child");
        write_min_theme(&child, "child");
        fs::write(
            child.join("theme.toml"),
            "slug = \"child\"\nname = \"C\"\nversion = \"1.0.0\"\napi = 1\nparent = \"parent\"\n",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        assert_eq!(eng.asset_path("child", "style.css").unwrap(), parent.join("style.css"));
        // 子主题同名文件覆盖父主题
        fs::write(child.join("style.css"), "c{}").unwrap();
        assert_eq!(eng.asset_path("child", "style.css").unwrap(), child.join("style.css"));
        // 越界/非法/不存在 → None
        assert!(eng.asset_path("child", "../default/theme.toml").is_none());
        assert!(eng.asset_path("Bad_Slug", "x").is_none());
        assert!(eng.asset_path("child", "nope.css").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_loads_renders_and_saves_with_backup() {
        let root = tmp_dir("load");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let eng = ThemeEngine::load(
            themes.clone(),
            backups.clone(),
            "default",
            "https://example.com",
            "Asia/Shanghai",
            &HashMap::new(),
        )
        .unwrap();
        let rt = eng.runtime();
        let out = rt
            .render("index.html", &minijinja::context! { posts => vec![1, 2, 3] })
            .unwrap();
        assert!(out.contains('3'));
        // 原地保存 + 旧文件备份
        let saved = eng.save_file("default", "index.html", "{% extends \"layout.html\" %}{% block content %}patched{% endblock %}").unwrap();
        assert!(saved.starts_with(&themes));
        eng.reload("default", &HashMap::new()).unwrap();
        let out2 = eng.runtime().render("index.html", &minijinja::context! { posts => Vec::<i32>::new() }).unwrap();
        assert!(out2.contains("patched"));
        // 审计 #4：备份落在目标同目录 `.bak-<ts>-<rand>`（旧 backups/theme/<slug>/<ts>/ 已废弃）
        let mut found = false;
        if let Ok(rd) = fs::read_dir(themes.join("default")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.contains(".bak-") {
                    found = true;
                }
            }
        }
        assert!(found, "备份文件未生成");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn date_filter_and_settings() {
        let root = tmp_dir("date");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        fs::write(
            themes.join("default/theme.toml"),
            "slug=\"default\"\napi=1\nsettings=[{key=\"accent\",type=\"color\",default=\"#b23\"}]",
        )
        .unwrap();
        fs::write(themes.join("default/index.html"), "{% extends \"layout.html\" %}{% block content %}{{ 0|date(\"%Y-%m-%d %H:%M\", \"Asia/Shanghai\") }}|{{ settings(\"accent\") }}|{% if has_setting(\"nope\") %}yes{% else %}no{% endif %}{% endblock %}").unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let out = eng.runtime().render("index.html", &minijinja::context! {}).unwrap();
        assert!(out.contains("1970-01-01 08:00"), "out={out}");
        assert!(out.contains("#b23"));
        assert!(out.contains("|no"), "out={out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn html_formatter_keeps_slash_and_escapes_dangerous() {
        let root = tmp_dir("fmt");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        fs::write(
            themes.join("default/index.html"),
            "{% extends \"layout.html\" %}{% block content %}<a href=\"{{ u }}\">{{ t }}</a>|{{ s }}{% endblock %}",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let out = eng
            .runtime()
            .render(
                "index.html",
                &minijinja::context! {
                    u => "/2026/12/hello/",
                    t => "<script>\"x\"&'y'</script>",
                    s => minijinja::Value::from_safe_string("<b>ok</b>".to_string())
                },
            )
            .unwrap();
        // 斜杠保持原样（不再输出 &#x2f;），URL 不被实体膨胀
        assert!(out.contains("href=\"/2026/12/hello/\""), "out={out}");
        assert!(!out.contains("&#x2f;"), "斜杠不应被转义: {out}");
        // 其余危险字符照旧转义
        assert!(
            out.contains("&lt;script&gt;&quot;x&quot;&amp;&#x27;y&#x27;&lt;/script&gt;"),
            "out={out}"
        );
        // safe 字符串原样输出
        assert!(out.contains("|<b>ok</b>"), "safe 字符串原样输出: {out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_file_backup_failure_preserves_original() {
        // 审计 #4：备份失败时保存必须中止且原文件保持不变，不走「吞错后继续直写」。
        // 模拟方式：以目录作备份源（fs::copy 目录必失败），直接调抽出的判定函数；
        // save_file 层 old_path 恒为存在文件，目录源无法经正常目录链构造，故验证判定层。
        let root = tmp_dir("bakfail");
        let target = root.join("index.html");
        fs::write(&target, b"original-content").unwrap();
        let bogus_old = root.join("not-a-file");
        fs::create_dir_all(&bogus_old).unwrap();
        let err = backup_then_save(&target, Some(&bogus_old), b"should-not-be-written");
        assert!(err.is_err(), "备份失败时必须中止保存：{err:?}");
        let msg = format!("{:#}", err.err().unwrap());
        assert!(msg.contains("备份旧主题文件失败"), "错误应明确指出备份失败：{msg}");
        assert_eq!(fs::read(&target).unwrap(), b"original-content", "原文件必须保持不变");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_then_save_writes_backup_beside_target_and_new_content() {
        // 正常路径：同目录 .bak 留底 + 目标 atomically 换成新内容。
        let root = tmp_dir("bakok");
        let target = root.join("style.css");
        fs::write(&target, b"old-css").unwrap();
        backup_then_save(&target, Some(&target), b"new-css").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-css");
        let rd: Vec<_> = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let baks: Vec<_> = rd.iter().filter(|n| n.contains(".bak-")).collect();
        assert_eq!(baks.len(), 1, "应生成一份同目录备份：{rd:?}");
        let bak_content = fs::read(root.join(baks[0])).unwrap();
        assert_eq!(bak_content, b"old-css");
        let _ = fs::remove_dir_all(&root);
    }

    /// tz 缓存：同名命中同值、失败不缓存且每次都报错（保持现有错误语义）。
    #[test]
    fn tz_cached_same_name_same_value_and_failure_not_cached() {
        let a = tz_cached("Asia/Shanghai").unwrap();
        let b = tz_cached("Asia/Shanghai").unwrap();
        assert_eq!(a, b);
        assert_eq!(a, pagella_core::util::tz_parse("Asia/Shanghai").unwrap());
        assert!(tz_cached("Not/AZone").is_err());
        assert!(tz_cached("Not/AZone").is_err());
        // 失败后合法名仍可解析（未污染缓存）
        assert_eq!(tz_cached("UTC").unwrap(), chrono_tz::UTC);
    }
}
