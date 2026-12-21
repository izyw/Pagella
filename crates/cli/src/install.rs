use super::*;

pub(crate) async fn cmd_install(args: InstallArgs, cfg_path: &Path) -> Result<()> {
    let cfg_existed = cfg_path.exists();
    let mut cfg = if cfg_existed {
        Config::load_lenient(cfg_path)?
    } else {
        Config::default()
    };
    if let Some(d) = &args.data_dir {
        cfg.database.path = d.join("blog.db").to_string_lossy().to_string();
        cfg.cache.static_dir = d.join("static").to_string_lossy().to_string();
        cfg.media.dir = d.join("media").to_string_lossy().to_string();
    }

    // 1) 目录权限检查
    let data_dir = cfg.data_dir();
    for d in [&data_dir, &PathBuf::from(&cfg.cache.static_dir), &PathBuf::from(&cfg.media.dir)] {
        std::fs::create_dir_all(d).with_context(|| format!("无法创建目录（权限不足？）：{}", d.display()))?;
    }
    if let Some(parent) = cfg_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).with_context(|| format!("无法创建配置目录：{}", parent.display()))?;
        }
    }
    // 写权限探测
    let probe = cfg_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")).join(".pagella_write_probe");
    std::fs::write(&probe, b"ok").with_context(|| format!("配置目录不可写：{}", probe.display()))?;
    let _ = std::fs::remove_file(&probe);

    // 2) 交互/参数收集
    let ni = args.non_interactive;
    let site_name = need(args.site_name, "站点名称", Some("我的博客"), ni)?;
    let site_url = need(args.site_url, "站点 URL（如 https://blog.example.com）", Some(&cfg.server.public_url), ni)?;
    let admin_user = need(args.admin_user, "管理员用户名", Some("admin"), ni)?;
    let admin_mail = need(args.admin_mail, "管理员邮箱", Some("admin@example.com"), ni)?;
    let admin_pass = match args.admin_pass {
        Some(p) if !p.trim().is_empty() => p,
        _ => need(None, "管理员密码（至少 10 位）", None, ni)?,
    };
    let timezone = need(args.timezone, "站点时区", Some("Asia/Shanghai"), ni)?;
    if !site_url.starts_with("http://") && !site_url.starts_with("https://") {
        bail!("站点 URL 必须以 http:// 或 https:// 开头");
    }
    tz_parse(&timezone).map_err(|e| anyhow::anyhow!("时区非法：{timezone}（{e}）"))?;
    if admin_user.len() < 2 || admin_user.len() > 32 {
        bail!("管理员用户名长度需在 2–32 之间");
    }
    if admin_pass.chars().count() < 10 {
        bail!("管理员密码至少 10 位");
    }
    if password_is_weak(&admin_pass) {
        bail!("管理员密码命中弱口令表，请换一个更复杂的密码");
    }
    if !admin_mail.contains('@') {
        bail!("管理员邮箱格式不正确");
    }

    // 3) secret_key（64 字节 hex = 128 字符），缺则生成
    if cfg.security.secret_key.trim().is_empty() {
        cfg.security.secret_key = random_hex(64);
    }
    cfg.server.public_url = site_url.trim_end_matches('/').to_string();
    cfg.validate()?;

    // 4) 写配置
    write_config(&cfg, cfg_path)?;
    println!("✓ 已写入配置：{}", cfg_path.display());

    // 5) 建库 + 迁移：审计 #4 迁移锁（install 是新建/升级库的入口，与 migrate 共用 var/.migrate.lock）
    let _migrate_lock = acquire_migrate_lock(&cfg.data_dir())?;
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let schema = db.migrate().await?;
    repo::opt_ensure_defaults(&db).await?;
    println!("✓ 数据库就绪：{}（schema {}）", cfg.database.path, schema);

    // 6) 写入站点选项
    repo::opt_set(&db, "site_name", &site_name).await?;
    if let Some(desc) = args.site_description.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        repo::opt_set(&db, "site_description", desc).await?;
    }
    repo::opt_set(&db, "site_url", cfg.server.public_url.trim_end_matches('/')).await?;
    repo::opt_set(&db, "site_timezone", &timezone).await?;
    println!("✓ 站点设置：{site_name} / {} / {timezone}", cfg.server.public_url);

    // 7) 管理员账号（幂等：同名账号已存在则跳过，不覆盖密码）
    let hash = tokio::task::spawn_blocking({
        let pw = admin_pass.clone();
        let mem = cfg.security.argon2_memory_kib;
        let it = cfg.security.argon2_iterations;
        let par = cfg.security.argon2_parallelism;
        move || password_hash(&pw, mem, it, par)
    })
    .await
    .context("密码哈希任务失败")??;
    if let Some(existing) = repo::user_by_login(&db, &admin_user).await? {
        println!("• 账号「{}」已存在（id {}，角色 {}），保留原密码与资料", existing.name, existing.id, existing.role);
        if existing.role != "admin" {
            println!("  提示：该账号不是 admin，可在后台或数据库中调整角色");
        }
    } else {
        let slug = slugify_ascii(&admin_user);
        let slug = if slug.is_empty() { format!("u-{}", random_hex(3)) } else { slug };
        let uid = repo::user_create(&db, &admin_user, &slug, &admin_mail, &hash, "admin", &timezone).await?;
        repo::audit(&db, uid, "user.create", &format!("user:{uid}"), "0.0.0", "install 创建管理员").await?;
        println!("✓ 已创建管理员：{admin_user}（id {uid}，邮箱 {admin_mail}）");
    }

    // 8) root 执行时把配置与数据文件交给 pagella 系统用户（systemd 以该用户运行）
    {
        let mut owned = vec![
            cfg_path.to_path_buf(),
            PathBuf::from(&cfg.database.path),
            PathBuf::from(format!("{}-wal", cfg.database.path)),
            PathBuf::from(format!("{}-shm", cfg.database.path)),
            data_dir.clone(),
            PathBuf::from(&cfg.cache.static_dir),
            PathBuf::from(&cfg.media.dir),
        ];
        if let Some(parent) = cfg_path.parent() {
            if !parent.as_os_str().is_empty() {
                owned.push(parent.to_path_buf());
            }
        }
        fix_owner_pagella(&owned);
    }

    println!();
    println!("下一步：");
    println!("  1) systemd：sudo systemctl enable --now pagella   （或直接运行 `pagella serve`）");
    println!("  2) Nginx：把 80/443 反代到 127.0.0.1:8787（一键裸机安装时由 install.sh 自动配置）");
    println!("  3) 后台入口：{}/admin", cfg.server.public_url.trim_end_matches('/'));
    println!("  当前版本：{}", version_line());
    Ok(())
}
