use super::*;

/// 某个小工具区域的配置（从 options 的 `widgets.<area>` / `widget_html.<area>` 解析）。
#[derive(Clone, Default)]
pub struct WidgetAreaCfg {
    pub widgets: Vec<String>,
    pub custom_html: String,
}

/// 站点配置项内存快照（options 表）。写路径变更后必须调用 `refresh_site`。
/// `map` 是唯一真源；`epoch / theme / tz_name` 与 0.8.1 起预解析的 SEO/菜单/小工具配置
/// 都是加载时的只读热字段，免去每请求 HashMap 查找、字符串解析与 JSON 构造。
#[derive(Clone)]
pub struct SiteOptions {
    pub map: HashMap<String, String>,
    epoch: i64,
    theme: Arc<str>,
    tz_name: Arc<str>,
    tz: chrono_tz::Tz,
    permalink_pattern: Arc<str>,
    site_url_trim: Arc<str>,
    site_name: Arc<str>,
    site_desc: Arc<str>,
    locale: Arc<str>,
    site_json: Arc<Value>,
    menus: Arc<HashMap<String, Vec<Value>>>,
    widget_areas: Arc<HashMap<String, WidgetAreaCfg>>,
    maintenance_mode: bool,
}

impl Default for SiteOptions {
    fn default() -> Self {
        SiteOptions::from_map(HashMap::new())
    }
}

pub(crate) fn initial_of_str(s: &str, fallback: &str) -> String {
    match s.trim().chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => fallback.to_string(),
    }
}

pub(crate) fn parse_menu_lines(raw: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in raw.lines().take(30) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (label, url) = match line.split_once('|') {
            Some((l, u)) => (l.trim(), u.trim()),
            None => (line, "/"),
        };
        if label.is_empty() || !url.starts_with('/') && !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        out.push(json!({"label": label, "title": label, "url": url}));
    }
    out
}

impl SiteOptions {
    pub async fn load(db: &Db) -> Result<Self> {
        Ok(Self::from_map(repo::opt_all(db).await?))
    }

    pub(crate) fn from_map(map: HashMap<String, String>) -> Self {
        let epoch = map
            .get("content_epoch")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(1);
        let theme: Arc<str> = Arc::from(
            map.get("theme")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("default"),
        );
        let tz_name: Arc<str> = Arc::from(
            map.get("site_timezone")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("Asia/Shanghai"),
        );
        let tz = pagella_core::util::tz_parse(&tz_name).unwrap_or(chrono_tz::UTC);
        let opt_or = |k: &str, def: &str| -> String {
            map.get(k)
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| def.to_string())
        };
        let permalink_pattern: Arc<str> = Arc::from(opt_or("permalink_pattern", "/{slug}/"));
        let site_url_trim: Arc<str> = Arc::from(opt_or("site_url", "").trim_end_matches('/'));
        let site_name: Arc<str> = Arc::from(opt_or("site_name", "Pagella"));
        let site_desc: Arc<str> = Arc::from(opt_or("site_description", ""));
        // 副标题（tagline）：独立设置 site_tagline；未设置时沿用站点描述（兼容旧行为，site.tagline 曾是 description 的别名）
        let raw_tagline: Arc<str> = Arc::from(opt_or("site_tagline", ""));
        let site_tagline: Arc<str> = if raw_tagline.trim().is_empty() { site_desc.clone() } else { raw_tagline };
        let locale: Arc<str> = Arc::from(opt_or("locale", "zh-CN"));
        let site_keywords: Arc<str> = Arc::from(opt_or("site_keywords", ""));
        let rss_items = map
            .get("rss_items")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(20);
        let site_json = Arc::new(json!({
            "name": site_name.as_ref(),
            "title": site_name.as_ref(),
            "initial": initial_of_str(&site_name, "纸"),
            "description": site_desc.as_ref(),
            "tagline": site_tagline.as_ref(),
            "keywords": site_keywords.as_ref(),
            "url": site_url_trim.as_ref(),
            "home_url": format!("{}/", site_url_trim.as_ref()),
            "locale": locale.as_ref(),
            "language": locale.as_ref(),
            "charset": "UTF-8",
            "theme": theme.as_ref(),
            "rss_items": rss_items,
        }));

        // 菜单：纯 options 派生，按选项版本预解析；主菜单为空时回退主题设置 nav_links。
        let mut menus: HashMap<String, Vec<Value>> = HashMap::new();
        for (k, v) in &map {
            if let Some(name) = k.strip_prefix("menu.") {
                if !name.is_empty() {
                    menus.insert(name.to_string(), parse_menu_lines(v));
                }
            }
        }
        if menus.get("main").map(|v| v.is_empty()).unwrap_or(true) {
            let raw = map
                .get("theme.default.nav_links")
                .filter(|v| !v.is_empty())
                .map(String::as_str)
                .unwrap_or("首页 | /");
            menus.insert("main".to_string(), parse_menu_lines(raw));
        }

        // 小工具区域配置：纯 options 派生。
        let mut widget_areas: HashMap<String, WidgetAreaCfg> = HashMap::new();
        for (k, v) in &map {
            if let Some(area) = k.strip_prefix("widgets.") {
                if area.is_empty() {
                    continue;
                }
                let list: Vec<String> = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !list.is_empty() {
                    widget_areas.entry(area.to_string()).or_default().widgets = list;
                }
            } else if let Some(area) = k.strip_prefix("widget_html.") {
                if !area.is_empty() && !v.trim().is_empty() {
                    widget_areas.entry(area.to_string()).or_default().custom_html = v.clone();
                }
            }
        }

        let maintenance_mode = matches!(
            map.get("maintenance_mode").map(|s| s.trim()),
            Some("1") | Some("true") | Some("TRUE") | Some("True")
        );

        SiteOptions {
            map,
            epoch,
            theme,
            tz_name,
            tz,
            permalink_pattern,
            site_url_trim,
            site_name,
            site_desc,
            locale,
            site_json,
            menus: Arc::new(menus),
            widget_areas: Arc::new(widget_areas),
            maintenance_mode,
        }
    }

    /// 维护模式开关（预解析，热路径免每请求 HashMap 查找）。
    pub fn maintenance_mode(&self) -> bool {
        self.maintenance_mode
    }

    pub fn tz(&self) -> chrono_tz::Tz {
        self.tz
    }

    pub fn permalink_pattern(&self) -> &str {
        &self.permalink_pattern
    }

    pub fn site_url_trimmed(&self) -> &str {
        &self.site_url_trim
    }

    pub fn site_name(&self) -> &str {
        &self.site_name
    }

    pub fn site_desc(&self) -> &str {
        &self.site_desc
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }

    pub fn site_json(&self) -> &Value {
        &self.site_json
    }

    /// 预解析的菜单项（按名字取；未知菜单为空）。
    pub fn menu_items(&self, name: &str) -> Vec<Value> {
        self.menus.get(name).cloned().unwrap_or_default()
    }

    /// 该区域在 options 中的小工具配置；无配置返回 None。
    pub fn widget_area_cfg(&self, area: &str) -> Option<&WidgetAreaCfg> {
        self.widget_areas.get(area)
    }

    pub fn get(&self, k: &str) -> String {
        self.map.get(k).cloned().unwrap_or_default()
    }

    pub fn get_or(&self, k: &str, def: &str) -> String {
        self.map
            .get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| def.to_string())
    }

    pub fn int(&self, k: &str, def: i64) -> i64 {
        self.map
            .get(k)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(def)
    }

    pub fn bool(&self, k: &str, def: bool) -> bool {
        match self.map.get(k).map(|s| s.trim()) {
            Some("1") | Some("true") | Some("TRUE") | Some("True") => true,
            Some("0") | Some("false") | Some("FALSE") | Some("False") => false,
            _ => def,
        }
    }

    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    pub fn theme(&self) -> Arc<str> {
        self.theme.clone()
    }

    /// 主题 slug 借用（缓存键拼装等热路径免引用计数增减）。
    pub fn theme_str(&self) -> &str {
        &self.theme
    }

    pub fn tz_name(&self) -> Arc<str> {
        self.tz_name.clone()
    }

    /// 站点时区名（借用，热路径比较/格式化不再增加引用计数）。
    pub fn tz_name_str(&self) -> &str {
        &self.tz_name
    }
}

pub fn collect_theme_overrides(site: &SiteOptions, slug: &str) -> HashMap<String, String> {
    let prefix = format!("theme.{slug}.");
    let mut out = HashMap::new();
    for (k, v) in &site.map {
        if let Some(rest) = k.strip_prefix(&prefix) {
            out.insert(rest.to_string(), v.clone());
        }
    }
    out
}
