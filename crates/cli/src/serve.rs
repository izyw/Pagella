use super::*;

/// 迁移前留底（审计 #4）：在 `migrate()` 执行前用 `Db::backup_to`（VACUUM INTO，
/// 数据一致、无 WAL 丢失）生成 `var/backups/pre-migrate-<cur_schema>-<ts>.db`，
/// 校验存在且 size>0 后才放行迁移。复核修复 3 现状：其 migrate 前副本仍是
/// `fs::copy` 裸拷主库文件——WAL 模式下未 checkpoint 的页只在 -wal 里，裸拷会丢数据，
/// 且固定名 `db.bak` 覆盖旧留底；本次一并换掉。
/// 返回备份路径；无待迁移（cur==0 空库/已最新）时返回 None（调用方自行决定）。
pub(crate) async fn backup_before_migrate(db: &Db, cfg: &Config) -> Result<Option<PathBuf>> {
    let cur = db.schema_version().await?;
    if cur == 0 {
        // 空库：尚无用户数据，migrate 建表无需留底（与修复 3 后 cmd_migrate 的 cur>0 门槛一致）。
        return Ok(None);
    }
    let stamp = fmt_local(now(), tz_parse("UTC").unwrap(), "%Y%m%d-%H%M%S");
    let dir = cfg.data_dir().join("backups");
    std::fs::create_dir_all(&dir).with_context(|| format!("创建留底目录失败：{}", dir.display()))?;
    let mut path = dir.join(format!("pre-migrate-{cur}-{stamp}.db"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("pre-migrate-{cur}-{stamp}-{n}.db"));
        n += 1;
    }
    db.backup_to(&path)
        .await
        .with_context(|| format!("迁移前留底失败（{}），中止迁移", path.display()))?;
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        bail!("迁移前留底文件为空（{}），中止迁移", path.display());
    }
    Ok(Some(path))
}

pub(crate) async fn cmd_migrate(cfg: &Config) -> Result<()> {
    let db_path = PathBuf::from(&cfg.database.path);
    // 审计 #4：迁移文件锁（var/.migrate.lock）。serve（bootstrap 自动迁移）与 migrate
    // 共用同一把锁时才能真正互斥——serve 侧需在 bootstrap 前拿锁，本次由 修复5 代理在
    // crates/web/src/lib.rs 的 bootstrap 调用点接入（本任务不改 lib.rs）；cli 的 migrate
    // 与 install 分支在此拿锁。拿不到锁直接 bail，不做等待重试。
    let _migrate_lock = acquire_migrate_lock(&cfg.data_dir())?;
    let existed = db_path.exists();
    let cur_schema = if existed {
        let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
        if let Some(bak) = backup_before_migrate(&db, cfg).await? {
            println!("• 已保留迁移前留底：{}", bak.display());
        }
        let s = db.migrate().await?;
        s
    } else {
        let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
        db.migrate().await?
    };
    println!("✓ 迁移完成：schema {cur_schema}（{}）", cfg.database.path);
    Ok(())
}

pub(crate) async fn cmd_serve(cfg: Config, bind: Option<String>, watch: bool) -> Result<()> {
    if cfg.security.secret_key.trim().is_empty() {
        bail!("config.security.secret_key 缺失：拒绝启动（请先运行 `pagella install`）");
    }
    cfg.validate()?;
    init_tracing(&cfg);
    let mut cfg = cfg;
    if let Some(b) = bind {
        cfg.server.bind = b;
    }
    let listeners = cfg.server.bind.clone();
    let workers = cfg.server.workers;
    let data_dir = cfg.data_dir();
    let static_dir = cfg.cache.static_dir.clone();
    // 审计 #4 迁移锁（serve 入口）：bootstrap 内部会 `db.migrate()` 自动迁移，
    // 必须与 `pagella migrate` 用同一把 var/.migrate.lock 互斥——否则 serve 与 migrate
    // 同时跑会双迁同一库。锁持有至 serve 进程退出（覆盖整个 bootstrap+serve 生命周期），
    // 期间 `migrate`/`install`/第二个 serve 都会被拒（这是预期的：先停服再迁移）。
    // TODO(审计#4/修复5)：serve 侧「迁移前留底」的接入点在 crates/web/src/lib.rs 的
    // `AppState::bootstrap` 内 `db.migrate().await?`（约 :592）之前，需调用留底流程：
    // 本文件的 `backup_before_migrate` 目前是 cli 私有函数，修复5 代理在 lib.rs 接入时
    // 请把它提升为 core 公共 API（如 `pagella_core::util::backup_before_migrate`）或在
    // lib.rs 复制逻辑，并在调用前同样持本锁。本次任务按分工不改 lib.rs，只在 cli 层持锁。
    let _migrate_lock = acquire_migrate_lock(&data_dir)?;
    let state = pagella_web::AppState::bootstrap(cfg).await?;

    // 冷启动预热静态页（Tier 0 默认开；目录为空时在后台补建）
    if state.cfg.cache.static_pages && state.cfg.cache.html_cache {
        let probe_exists = !state.static_dir.join("index.html").exists()
            && !pagella_web::static_pages::file_for(&state.static_dir, "/").exists();
        if probe_exists {
            state.spawn_static_rebuild();
        }
    }
    println!(
        "pagella {} 已启动：监听 {}（workers={}，数据 {}，静态页 {}，static_pages={}）",
        APP_VERSION,
        listeners,
        if workers == 0 { "自动".to_string() } else { workers.to_string() },
        data_dir.display(),
        static_dir,
        state.cfg.cache.static_pages
    );
    if watch {
        spawn_theme_watcher(state.clone());
        println!("✓ --watch 已开启：监听 {} 的模板/资源变化并按依赖局部重建", state.usr_dir.display());
    }
    pagella_web::serve(state).await
}

/// A5：轮询 usr/ 目录 mtime，变化时刷新主题并触发按依赖局部重建（2s 一次，轻量）。
pub(crate) fn spawn_theme_watcher(state: std::sync::Arc<pagella_web::AppState>) {
    fn snapshot(root: &Path) -> std::collections::HashMap<String, u64> {
        fn walk(root: &Path, dir: &Path, out: &mut std::collections::HashMap<String, u64>) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        walk(root, &p, out);
                    } else if let Ok(m) = ent.metadata() {
                        if let Ok(rel) = p.strip_prefix(root) {
                            let mt = m
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_nanos() as u64)
                                .unwrap_or(0);
                            out.insert(rel.to_string_lossy().replace('\\', "/"), mt);
                        }
                    }
                }
            }
        }
        let mut out = std::collections::HashMap::new();
        walk(root, root, &mut out);
        out
    }
    tokio::spawn(async move {
        let mut prev = snapshot(&state.usr_dir);
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let cur = snapshot(&state.usr_dir);
            if cur == prev {
                continue;
            }
            let mut changed: Vec<String> = Vec::new();
            for (k, v) in &cur {
                if prev.get(k) != Some(v) {
                    changed.push(k.clone());
                }
            }
            for k in prev.keys() {
                if !cur.contains_key(k.as_str()) {
                    changed.push(k.clone());
                }
            }
            prev = cur;
            let active = state.site_opts().theme().to_string();
            let mut touched_theme = false;
            for rel in changed {
                // 路径形如 themes/<slug>/<rel> 或 plugins/<id>/...
                let parts: Vec<&str> = rel.splitn(3, '/').collect();
                if parts.len() == 3 && parts[0] == "themes" && parts[1] == active {
                    let inner = parts[2];
                    if !inner.starts_with("i18n/") && !inner.starts_with("data/") {
                        touched_theme = true;
                    }
                    let dep = if let Some(rest) = inner.strip_prefix("data/") {
                        format!("data:{rest}")
                    } else if let Some(rest) = inner.strip_prefix("i18n/") {
                        format!("i18n:{}", rest.trim_end_matches(".toml"))
                    } else {
                        format!("template:{inner}")
                    };
                    pagella_web::static_pages::notify_dep_changed(&state, &dep);
                }
            }
            if touched_theme {
                let _ = state.reload_theme();
                let _ = state.bump_epoch().await;
            }
        }
    });
}
