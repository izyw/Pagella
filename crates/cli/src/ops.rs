use super::*;

pub(crate) async fn cmd_backup(cfg: &Config, keep: usize) -> Result<()> {
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let tz_name = repo::opt_get(&db, "site_timezone").await?.unwrap_or_else(|| "Asia/Shanghai".into());
    let tz = tz_parse(&tz_name).unwrap_or_else(|_| tz_parse("Asia/Shanghai").unwrap());
    let stamp = pagella_core::util::fmt_local(now(), tz, "%Y%m%d-%H%M%S");
    let dir = cfg.data_dir().join("backups");
    std::fs::create_dir_all(&dir).with_context(|| format!("创建备份目录失败：{}", dir.display()))?;
    let name = format!("blog-{APP_VERSION}-{stamp}.db");
    let mut path = dir.join(&name);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("blog-{APP_VERSION}-{stamp}-{n}.db"));
        n += 1;
    }
    db.backup_to(&path).await?;
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    println!("✓ 备份完成：{}（{} 字节）", path.display(), size);
    if keep > 0 {
        let removed = pagella_core::util::prune_backups(&dir, keep);
        if removed.is_empty() {
            println!("✓ 备份轮转：不超过 {keep} 份，无需清理");
        } else {
            println!("✓ 备份轮转：保留最近 {keep} 份，已清理 {} 份旧备份（{}）", removed.len(), removed.join(", "));
        }
    }
    Ok(())
}

pub(crate) async fn cmd_cache(cfg: &Config, op: CacheCmd) -> Result<()> {
    match op {
        CacheCmd::Flush => {
            let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
            let e = repo::opt_incr_epoch(&db).await?;
            println!("✓ 已清空缓存并递增 content_epoch → {e}");
            Ok(())
        }
        CacheCmd::Rebuild { stats } => {
            let t0 = std::time::Instant::now();
            let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
            state.cache.clear();
            let n = pagella_web::static_pages::rebuild_all(&state).await?;
            let elapsed = t0.elapsed();
            if stats {
                let deps = repo::page_deps_count(&state.db).await.unwrap_or(0);
                let secs = repo::sections_count(&state.db).await.unwrap_or(0);
                let redirects = repo::redirects_all(&state.db).await.map(|v| v.len()).unwrap_or(0);
                let mut files = 0usize;
                let mut bytes = 0u64;
                fn walk(d: &Path, files: &mut usize, bytes: &mut u64) {
                    if let Ok(rd) = std::fs::read_dir(d) {
                        for ent in rd.flatten() {
                            let p = ent.path();
                            if p.is_dir() {
                                walk(&p, files, bytes);
                            } else if let Ok(m) = ent.metadata() {
                                *files += 1;
                                *bytes += m.len();
                            }
                        }
                    }
                }
                walk(&state.static_dir, &mut files, &mut bytes);
                println!(
                    "✓ 构建完成：写入 {n} 页，耗时 {:.1}ms，静态文件 {files} 个 / {bytes} 字节，依赖行 {deps}，分节 {secs}，跳转页 {redirects}",
                    elapsed.as_secs_f64() * 1000.0
                );
            } else {
                println!("✓ 已重建静态页：{n} 个");
            }
            Ok(())
        }
    }
}

pub(crate) async fn cmd_derived(cfg: &Config, op: DerivedCmd) -> Result<()> {
    match op {
        DerivedCmd::Gc { dry_run, keep_days } => {
            let static_dir = std::path::PathBuf::from(&cfg.cache.static_dir);
            let derived_dir = cfg.data_dir().join("derived");
            let s = pagella_web::media::gc_derived(&static_dir, &derived_dir, dry_run, keep_days)?;
            let kept = s.scanned.saturating_sub(s.removed);
            if dry_run {
                println!(
                    "✓ [dry-run] 派生缓存清理演练：扫描 {} 个；保留 {} 个（引用 {} / {} 天内 {}）；可删除 {} 个（{} 字节）",
                    s.scanned, kept, s.referenced, keep_days, s.kept_recent, s.removed, s.bytes_removed
                );
            } else {
                println!(
                    "✓ 派生缓存清理完成：扫描 {} 个；保留 {} 个（引用 {} / {} 天内 {}）；已删除 {} 个（{} 字节）",
                    s.scanned, kept, s.referenced, keep_days, s.kept_recent, s.removed, s.bytes_removed
                );
            }
            Ok(())
        }
    }
}

pub(crate) fn cmd_config(cfg: &Config, cfg_path: &Path, op: ConfigCmd) -> Result<()> {
    let ConfigCmd::Show { json } = op;
    let mut v = serde_json::to_value(cfg).context("配置序列化失败")?;
    // 敏感字段脱敏
    fn mask(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, val) in m.iter_mut() {
                    let lk = k.to_ascii_lowercase();
                    if (lk.contains("secret") || lk.contains("password") || lk == "pass") && val.is_string() {
                        let s = val.as_str().unwrap_or("");
                        *val = serde_json::Value::String(pagella_core::config::mask_secret(s));
                    } else {
                        mask(val);
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(mask),
            _ => {}
        }
    }
    mask(&mut v);
    // 来源判定：env 覆盖 > config.toml 显式键 > default
    let file_txt = std::fs::read_to_string(cfg_path).unwrap_or_default();
    let mut sources: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    fn collect(prefix: &str, v: &serde_json::Value, out: &mut serde_json::Map<String, serde_json::Value>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, val) in m {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    collect(&key, val, out);
                }
            }
            other => {
                out.insert(prefix.to_string(), other.clone());
            }
        }
    }
    let mut flat: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    collect("", &v, &mut flat);
    for key in flat.keys() {
        let env_key = format!("PAGELLA__{}", key.replace('.', "__").to_ascii_uppercase());
        let src = if std::env::var(&env_key).map(|x| !x.is_empty()).unwrap_or(false) {
            "env"
        } else if file_txt.contains(&format!("{} ", key.rsplit('.').next().unwrap_or(""))) {
            "file"
        } else {
            "default"
        };
        sources.insert(key.clone(), serde_json::Value::String(src.to_string()));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"config": v, "source": sources, "path": cfg_path.display().to_string()}))?);
    } else {
        println!("配置文件：{}", cfg_path.display());
        let mut keys: Vec<&String> = flat.keys().collect();
        keys.sort();
        for k in keys {
            let src = sources.get(k).and_then(|x| x.as_str()).unwrap_or("default");
            println!("{:<44} = {:<40} [{}]", k, flat.get(k).map(|x| x.to_string()).unwrap_or_default(), src);
        }
    }
    Ok(())
}

pub(crate) async fn cmd_post(cfg: &Config, op: PostCmd) -> Result<()> {
    let PostCmd::List { status, r#type } = op;
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let rows = repo::list_contents_brief(&db, status.as_deref(), r#type.as_deref()).await?;
    for (id, ty, st, slug, title) in rows {
        println!("{:<6} {:<8} {:<10} {:<36} {}", id, ty, st, slug, title);
    }
    Ok(())
}

pub(crate) async fn cmd_check_links(cfg: &Config, json: bool) -> Result<()> {
    let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
    let site = state.site_opts();
    let contents = repo::all_published_for_static(&state.db).await?;
    let cids: Vec<i64> = contents.iter().map(|c| c.id).collect();
    let cats = repo::first_category_slugs(&state.db, &cids).await.unwrap_or_default();
    let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();
    for c in &contents {
        let cat = cats.get(&c.id).map(String::as_str).unwrap_or("");
        known.insert(pagella_web::render_public::permalink(c, &site, cat));
    }
    for p in ["/", "/search/", "/archives/", "/feed/", "/feed/atom/", "/sitemap.xml", "/robots.txt", "/llms.txt"] {
        known.insert(p.to_string());
    }
    let redirects: std::collections::HashMap<String, i64> = repo::redirects_all(&state.db).await.unwrap_or_default().into_iter().collect();
    let mut broken: Vec<serde_json::Value> = Vec::new();
    let mut moved: Vec<serde_json::Value> = Vec::new();
    let mut checked = 0usize;
    for c in &contents {
        let mut i = 0usize;
        let html = &c.html;
        while let Some(rel) = html[i..].find("href=\"") {
            let start = i + rel + 6;
            let Some(end_rel) = html[start..].find('"') else { break };
            let href = &html[start..start + end_rel];
            i = start + end_rel + 1;
            if !href.starts_with('/') || href.starts_with("//") {
                continue;
            }
            let path_only = href.split(['#', '?']).next().unwrap_or("").to_string();
            if path_only.is_empty() || path_only.starts_with("/assets/") || path_only.starts_with("/media/") || path_only.starts_with("/admin") {
                continue;
            }
            checked += 1;
            let norm = if path_only.ends_with('/') || path_only.rsplit('/').next().unwrap_or("").contains('.') {
                path_only.clone()
            } else {
                format!("{path_only}/")
            };
            if known.contains(&norm) || known.contains(&path_only) {
                continue;
            }
            if let Some(cid) = redirects.get(&path_only).or_else(|| redirects.get(&norm)) {
                moved.push(serde_json::json!({"source_id": c.id, "source": c.slug, "link": href, "target_id": cid}));
                continue;
            }
            // 归档/分类/标签等动态路由视为有效（粗略白名单）
            if norm.starts_with("/archives/") || norm.starts_with("/category/") || norm.starts_with("/tag/") || norm.starts_with("/page/") || norm.starts_with("/author/") {
                continue;
            }
            broken.push(serde_json::json!({"source_id": c.id, "source_slug": c.slug, "source_title": c.title, "link": href}));
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"checked": checked, "broken": broken, "redirects": moved}))?);
    } else {
        println!("已检查 {checked} 个站内链接：疑似 404 {} 个，命中旧链接 301 {} 个", broken.len(), moved.len());
        for b in &broken {
            println!("  404? 《{}》 → {}", b["source_title"].as_str().unwrap_or(""), b["link"].as_str().unwrap_or(""));
        }
        for m in &moved {
            println!("  301  《{}》 中的 {} 已登记跳转 → 内容 id {}", m["source"].as_str().unwrap_or(""), m["link"].as_str().unwrap_or(""), m["target_id"]);
        }
    }
    Ok(())
}

pub(crate) fn cmd_health(cfg: &Config) -> Result<()> {
    let bind = &cfg.server.bind;
    let addr = bind.replace("0.0.0.0", "127.0.0.1").replace("[::]", "127.0.0.1");
    let mut stream = TcpStream::connect_timeout(
        &addr.parse().with_context(|| format!("server.bind 解析失败：{bind}"))?,
        Duration::from_secs(2),
    )
    .with_context(|| format!("无法连接 {addr}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let req = format!("GET /healthz HTTP/1.1\r\nHost: {}\r\nUser-Agent: pagella-health\r\nConnection: close\r\n\r\n", addr);
    stream.write_all(req.as_bytes()).context("发送健康检查请求失败")?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    use std::io::Read;
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 64 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let status_line = text.lines().next().unwrap_or("");
    if status_line.contains(" 200") {
        if let Some(pos) = text.find("\r\n\r\n") {
            println!("{}", text[pos + 4..].trim());
        } else {
            println!("ok");
        }
        Ok(())
    } else {
        bail!("健康检查失败：{status_line}")
    }
}
