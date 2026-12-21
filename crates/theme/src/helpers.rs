use super::*;

/// 自定义模板值格式化：在 HTML 自动转义模式下，与 minijinja 默认行为一致地转义
/// `< > & " '`，但**不转义 `/`**。minijinja 默认的 `HtmlEscape` 会把每个 `/` 写成
/// `&#x2f;`，页面里所有 URL（href/src/action）都被实体膨胀；`/` 出现在文本或带引号的
/// 属性值里无需转义，去掉后产出更小、更干净。安全字符串原样输出；非 HTML 模式原样输出。
pub(crate) fn template_formatter(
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
pub(crate) fn backup_then_save(target: &Path, old: Option<&Path>, content: &[u8]) -> Result<()> {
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

pub(crate) fn is_editable_path(rel: &str) -> bool {
    let ext = Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    EDITABLE_EXTS.contains(&ext.as_str()) && !rel.split('/').any(|p| p == ".." || p.is_empty() && rel.starts_with('/'))
}

pub(crate) fn walk_files(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    walk_inner(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

pub(crate) fn walk_inner(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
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

pub(crate) fn join_site_url(base: &str, path: &str) -> String {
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

pub(crate) fn value_to_i64(v: &Value) -> Option<i64> {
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
