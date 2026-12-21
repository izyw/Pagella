use super::*;

/// 主题引擎：管理发现、激活校验、在线编辑与运行时快照。
/// `themes_dir` 即安装根的 `resources/themes`：默认主题 `default` 与用户上传的主题同处一个目录。
pub struct ThemeEngine {
    pub(crate) themes_dir: PathBuf,
    pub(crate) backup_dir: PathBuf,
    pub(crate) site_url_base: String,
    pub(crate) site_tz: String,
    /// slug → 父主题名（`parent`）缓存：清单只在启动 / 重启时读，资产解析等热路径不再每请求读 theme.toml。
    pub(crate) parents: RwLock<std::collections::HashMap<String, Option<String>>>,
    pub(crate) state: RwLock<Arc<ThemeRuntime>>,
    /// 宿主桥（AppState 构建后注入；未注入时数据函数返回明确错误）。
    pub(crate) backend: Arc<RwLock<Option<ThemeBackend>>>,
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

    pub(crate) fn manifest_in_dirs(&self, dirs: &[PathBuf]) -> Option<ThemeManifest> {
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
}

