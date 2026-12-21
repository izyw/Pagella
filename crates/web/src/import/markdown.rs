use super::*;

// ---------------------------------------------------------------------------
// 4) Markdown 目录 / 单文件
// ---------------------------------------------------------------------------

pub fn parse_markdown_dir(dir: &Path, tz: Tz) -> Result<ImportBundle> {
    let mut files: Vec<PathBuf> = Vec::new();
    collect_md(dir, 0, &mut files)?;
    files.sort();
    let mut out = ImportBundle { source: "markdown".into(), ..Default::default() };
    for f in &files {
        let raw = std::fs::read_to_string(f).with_context(|| format!("读取失败（需要 UTF-8）：{}", f.display()))?;
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let mtime = std::fs::metadata(f)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(now);
        push_markdown_article(&mut out, &raw, &stem, Some(mtime), tz)?;
    }
    if files.is_empty() {
        bail!("目录里没有找到 .md / .markdown 文件：{}", dir.display());
    }
    Ok(out)
}

pub(crate) fn collect_md(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
    if depth > 8 {
        return Ok(());
    }
    for ent in std::fs::read_dir(dir).with_context(|| format!("读取目录失败：{}", dir.display()))? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            collect_md(&p, depth + 1, out)?;
        } else {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd") {
                out.push(p);
            }
        }
    }
    Ok(())
}

pub(crate) fn push_markdown_article(
    out: &mut ImportBundle,
    text: &str,
    stem: &str,
    mtime: Option<i64>,
    tz: Tz,
) -> Result<()> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (fm, body) = split_front_matter(text);
    let f = parse_front_matter(fm);
    let title = f
        .get("title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| first_heading(body))
        .unwrap_or_else(|| stem.replace(['-', '_'], " "));
    let slug = f.get("slug").cloned().unwrap_or_default();
    let created = f.get("date").and_then(|s| parse_date_str(s, tz));
    let modified = f
        .get("updated")
        .or_else(|| f.get("modified"))
        .and_then(|s| parse_date_str(s, tz));
    let draft = f.get("draft").map(|s| is_truthy(s)).unwrap_or(false);
    let status = match f.get("status") {
        Some(s) if ["publish", "draft", "hidden", "waiting"].contains(&s.as_str()) => s.clone(),
        _ => if draft { "draft".to_string() } else { "publish".to_string() },
    };
    let categories = f
        .get("categories")
        .or_else(|| f.get("category"))
        .map(|s| split_list(s))
        .unwrap_or_default();
    let tags = f.get("tags").or_else(|| f.get("tag")).map(|s| split_list(s)).unwrap_or_default();
    let allow_comment = match f.get("allow_comment") {
        Some(v) => if is_truthy(v) { 1 } else { 0 },
        None => 1,
    };
    let template = f.get("template").cloned().unwrap_or_default();
    let sort_order = f
        .get("sort_order")
        .or_else(|| f.get("order"))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let url_path = f.get("permalink").or_else(|| f.get("url_path")).cloned().unwrap_or_default();
    let created_at = created.or(mtime).unwrap_or_else(now);
    out.contents.push(ImportContent {
        source_id: 0,
        kind: "post".into(),
        title,
        slug,
        text: body.trim().to_string(),
        status,
        created_at,
        modified_at: modified.unwrap_or(created_at),
        allow_comment,
        template,
        sort_order,
        url_path,
        categories,
        tags,
        fields: Vec::new(),
    });
    Ok(())
}

pub(crate) fn split_front_matter(text: &str) -> (Option<&str>, &str) {
    let rest = match text.strip_prefix("---\r\n").or_else(|| text.strip_prefix("---\n")) {
        Some(r) => r,
        None => return (None, text),
    };
    let mut off = 0usize;
    for line in rest.split_inclusive('\n') {
        let lt = line.trim_end_matches(['\r', '\n']).trim();
        if lt == "---" || lt == "..." {
            return (Some(&rest[..off]), &rest[off + line.len()..]);
        }
        off += line.len();
    }
    (None, text)
}

pub(crate) fn parse_front_matter(fm: Option<&str>) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    let Some(fm) = fm else { return map };
    let mut cur_key: Option<String> = None;
    for raw in fm.lines() {
        let line = raw.trim_end();
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("-\t")) {
            if let Some(k) = &cur_key {
                let v = unquote(rest.trim());
                if !v.is_empty() {
                    let e = map.entry(k.clone()).or_default();
                    if !e.is_empty() {
                        e.push_str(", ");
                    }
                    e.push_str(&v);
                }
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = unquote(k.trim()).to_ascii_lowercase();
            if key.is_empty() || key.contains(' ') {
                continue;
            }
            let mut v = v.trim();
            if v.starts_with('[') && v.ends_with(']') && v.len() >= 2 {
                v = &v[1..v.len() - 1];
            }
            let v = unquote(v);
            if v.is_empty() {
                cur_key = Some(key.clone());
            } else {
                cur_key = None;
            }
            map.insert(key, v);
        }
    }
    map
}

pub(crate) fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

pub(crate) fn split_list(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in s.split([',', '，']) {
        let v = unquote(part.trim());
        let v = v.trim().to_string();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
        if out.len() >= 50 {
            break;
        }
    }
    out
}

pub(crate) fn is_truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "y" | "1" | "on" | "是")
}

pub(crate) fn first_heading(body: &str) -> Option<String> {
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("# ") {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
        if !t.is_empty() && !t.starts_with('#') {
            break;
        }
    }
    None
}

pub(crate) fn parse_date_str(s: &str, tz: Tz) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() >= 9 && s.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(v) = s.parse::<i64>() {
            return Some(v);
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    parse_local_datetime(s, tz)
}
