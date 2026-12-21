use super::*;

impl ThemeEngine {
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

