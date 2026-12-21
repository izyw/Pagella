use super::*;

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
    pub(crate) env: Environment<'static>,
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
    pub(crate) static THEME_STORE: std::cell::RefCell<std::collections::HashMap<String, Value>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

pub(crate) fn clear_theme_store() {
    THEME_STORE.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.clear();
        }
    });
}
