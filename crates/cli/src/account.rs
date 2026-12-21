use super::*;

pub(crate) async fn cmd_user(cfg: &Config, op: UserCmd) -> Result<()> {
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    match op {
        UserCmd::List => {
            let users = repo::user_list(&db).await?;
            println!("{:<4} {:<16} {:<22} {:<8} {:<18} 2FA", "ID", "登录名", "邮箱", "角色", "时区");
            for u in users {
                println!(
                    "{:<4} {:<16} {:<22} {:<8} {:<18} {}",
                    u.id,
                    u.name,
                    u.mail,
                    u.role,
                    u.timezone,
                    if u.totp_enabled != 0 { "开" } else { "关" }
                );
            }
            Ok(())
        }
        UserCmd::Add { name, mail, pass, role, timezone } => {
            if !["admin", "editor", "author", "visitor"].contains(&role.as_str()) {
                bail!("角色只能是 admin / editor / author / visitor");
            }
            if pass.chars().count() < 10 {
                bail!("密码至少 10 位");
            }
            if password_is_weak(&pass) {
                bail!("密码命中弱口令表，请换一个更复杂的密码");
            }
            tz_parse(&timezone).map_err(|e| anyhow::anyhow!("时区非法：{timezone}（{e}）"))?;
            if repo::user_by_login(&db, &name).await?.is_some() {
                bail!("账号已存在：{name}");
            }
            let hash = {
                let pw = pass.clone();
                let mem = cfg.security.argon2_memory_kib;
                let it = cfg.security.argon2_iterations;
                let par = cfg.security.argon2_parallelism;
                tokio::task::spawn_blocking(move || password_hash(&pw, mem, it, par)).await??
            };
            let slug = slugify_ascii(&name);
            let slug = if slug.is_empty() { format!("u-{}", random_hex(3)) } else { slug };
            let uid = repo::user_create(&db, &name, &slug, &mail, &hash, &role, &timezone).await?;
            let engine = pagella_plugin::PluginEngine::new(cfg.resources_dir().join("plugins"), cfg.data_dir());
            if engine.has_hook("action.user.created") {
                let ev = serde_json::json!({"user_id": uid, "name": name, "role": role, "by_admin": true, "actor_id": 0});
                engine.run_action("action.user.created", &db, &ev.to_string()).await;
            }
            println!("✓ 已创建用户 {name}（id {uid}，角色 {role}）");
            Ok(())
        }
        UserCmd::Passwd { name, pass } => {
            if pass.chars().count() < 10 {
                bail!("密码至少 10 位");
            }
            if password_is_weak(&pass) {
                bail!("密码命中弱口令表，请换一个更复杂的密码");
            }
            let Some(u) = repo::user_by_login(&db, &name).await? else {
                bail!("找不到账号：{name}");
            };
            let hash = {
                let pw = pass.clone();
                let mem = cfg.security.argon2_memory_kib;
                let it = cfg.security.argon2_iterations;
                let par = cfg.security.argon2_parallelism;
                tokio::task::spawn_blocking(move || password_hash(&pw, mem, it, par)).await??
            };
            repo::user_set_password(&db, u.id, &hash).await?;
            let _ = repo::session_delete_user(&db, u.id, None).await;
            println!("✓ 已重置 {name} 的密码，并清空其全部会话");
            Ok(())
        }
    }
}

pub(crate) async fn cmd_theme(cfg: &Config, op: ThemeCmd) -> Result<()> {
    let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
    let active = state.site_opts().theme();
    match op {
        ThemeCmd::List => {
            for t in state.themes.discover(&active) {
                println!(
                    "{} {:<12} {:<10} v{:<8} api{} {}",
                    if t.active { "*" } else { " " },
                    t.slug,
                    t.name,
                    t.version,
                    t.api,
                    if t.builtin { "（内置）" } else { "" }
                );
            }
            Ok(())
        }
        ThemeCmd::Check { slug } => {
            let m = state.themes.validate_for_activation(&slug)?;
            println!("✓ 主题 {slug} 校验通过：{} v{}（api {}，作者 {}）", m.name, m.version, m.api, m.author);
            Ok(())
        }
        ThemeCmd::Activate { slug } => {
            let _ = state.themes.validate_for_activation(&slug)?;
            repo::opt_set(&state.db, "theme", &slug).await?;
            let e = repo::opt_incr_epoch(&state.db).await?;
            println!("✓ 已激活主题 {slug}（content_epoch → {e}）；重启服务或执行 `pagella cache rebuild` 后生效");
            Ok(())
        }
        ThemeCmd::New { slug } => {
            let slug = pagella_theme::theme_slug_from_name(&slug);
            let dst = state.usr_dir.join("themes").join(&slug);
            if dst.exists() {
                bail!("主题目录已存在：{}", dst.display());
            }
            let src = state.usr_dir.join("themes").join("default");
            fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
                std::fs::create_dir_all(dst)?;
                for ent in std::fs::read_dir(src)?.flatten() {
                    let from = ent.path();
                    let to = dst.join(ent.file_name());
                    if from.is_dir() {
                        copy_dir(&from, &to)?;
                    } else {
                        std::fs::copy(&from, &to)?;
                    }
                }
                Ok(())
            }
            copy_dir(&src, &dst)?;
            let manifest = dst.join("theme.toml");
            if let Ok(txt) = std::fs::read_to_string(&manifest) {
                let _ = std::fs::write(&manifest, rewrite_new_theme_manifest(&txt, &slug));
            }
            println!("✓ 已创建主题 {slug}：{}（复制自默认主题；修改后用 `pagella theme check {slug}` / `pagella theme activate {slug}`）", dst.display());
            Ok(())
        }
    }
}

/// `theme new` 用：把复制来的默认主题清单改写为新主题的
/// `slug` / `name` / `description`（只改顶层这三个键，其余行原样保留，
/// 包括设置区里形如 `key = "slug"` 的行）。
pub(crate) fn rewrite_new_theme_manifest(txt: &str, slug: &str) -> String {
    let mut out = String::new();
    for line in txt.lines() {
        let t = line.trim_start();
        let head = if t.contains('=') {
            t.split('=').next().unwrap_or("").trim()
        } else {
            ""
        };
        if head == "slug" {
            out.push_str(&format!("slug = \"{slug}\"\n"));
        } else if head == "name" {
            out.push_str(&format!("name = \"{slug}\"\n"));
        } else if head == "description" {
            out.push_str("description = \"基于默认主题创建的自定义主题\"\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub(crate) async fn cmd_plugin(cfg: &Config, op: PluginCmd) -> Result<()> {
    let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
    match op {
        PluginCmd::List => {
            for p in state.plugins.list() {
                let kind = if p.runtime == "process" {
                    if p.stream { "进程·常驻" } else { "进程" }
                } else {
                    "内置原生"
                };
                println!(
                    "{} {:<16} v{:<8} api{} {:<6} {:<8} {}",
                    if p.enabled { "*" } else { " " },
                    p.id,
                    p.version,
                    p.api,
                    if p.runnable { "可运行" } else { "不可执行" },
                    kind,
                    p.name
                );
            }
            Ok(())
        }
        PluginCmd::Install { zip } => {
            let path = std::path::Path::new(&zip);
            let bytes = std::fs::read(path)
                .map_err(|e| anyhow::anyhow!("读取插件包失败（{}）：{e}", path.display()))?;
            match state.plugins.import_zip(&bytes) {
                Ok(id) => {
                    let _ = repo::opt_incr_epoch(&state.db).await;
                    println!("✓ 已安装插件 {id}（默认未启用；启用：pagella plugin enable {id}，重启服务后生效）");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("安装失败：{e:#}")),
            }
        }
        PluginCmd::Remove { id } => {
            if let Some(p) = state.plugins.list().into_iter().find(|x| x.id == id) {
                if p.builtin {
                    bail!("内置插件不可删除：{id}（如需关闭请在后台插件页或 `pagella plugin disable {id}` 停用）");
                }
            }
            repo::opt_set(&state.db, &format!("plugin.{id}.enabled"), "0").await?;
            match state.plugins.delete_plugin(&id) {
                Ok(()) => {
                    let _ = repo::opt_incr_epoch(&state.db).await;
                    println!("✓ 已删除插件 {id}（重启服务后生效；设置保留在 options 中）");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("删除失败：{e:#}")),
            }
        }
        PluginCmd::Enable { id } => {
            let Some(p) = state.plugins.list().into_iter().find(|x| x.id == id) else {
                bail!("找不到插件：{id}");
            };
            if !p.runnable {
                bail!("插件 {id} 不可执行：{}", if p.reason.is_empty() { "缺少可执行入口".to_string() } else { p.reason.clone() });
            }
            repo::opt_set(&state.db, &format!("plugin.{id}.enabled"), "1").await?;
            let _ = repo::opt_incr_epoch(&state.db).await;
            println!("✓ 已启用插件 {id}（重启服务后生效）");
            Ok(())
        }
        PluginCmd::Disable { id } => {
            repo::opt_set(&state.db, &format!("plugin.{id}.enabled"), "0").await?;
            let _ = repo::opt_incr_epoch(&state.db).await;
            println!("✓ 已停用插件 {id}（重启服务后生效）");
            Ok(())
        }
    }
}

pub(crate) async fn cmd_token(cfg: &Config, op: TokenCmd) -> Result<()> {
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let _ = db.migrate().await?;
    let tz = tz_parse("UTC").map_err(|e| anyhow::anyhow!("时区非法：UTC（{e}）"))?;
    match op {
        TokenCmd::Create { user, name, days } => {
            let Some(u) = repo::user_by_login(&db, &user).await? else {
                bail!("找不到账号：{user}");
            };
            if u.activated == 0 || u.role == "visitor" {
                bail!("账号 {user} 未激活或没有后台权限，不能创建令牌");
            }
            let name = name.trim().to_string();
            if name.is_empty() || name.chars().count() > 64 {
                bail!("令牌名称不能为空，且不超过 64 个字符");
            }
            let d = days.unwrap_or(0);
            if d < 0 {
                bail!("--days 不能为负数（0 表示永不过期）");
            }
            if repo::api_token_count(&db, u.id).await? >= 50 {
                bail!("该用户已有 50 个令牌，请先撤销不用的再创建");
            }
            let secret = random_hex(32);
            let token = format!("pgl_{secret}");
            let prefix = format!("pgl_{}", &secret[..8]);
            let hash = sha256_hex(token.as_bytes());
            let expires_at = if d > 0 { now() + d * 86400 } else { 0 };
            let id = repo::api_token_create(&db, u.id, &name, &prefix, &hash, expires_at).await?;
            println!("✓ 已为用户 {user}（id {}）创建令牌 #{id}「{name}」", u.id);
            println!("令牌明文（只显示这一次，请立刻保存）：");
            println!("{token}");
            if expires_at > 0 {
                println!("过期时间：{}（{} 天后）", fmt_local(expires_at, tz, "%Y-%m-%d %H:%M:%S UTC"), d);
            } else {
                println!("有效期：永不过期");
            }
            println!("用法：curl -H \"Authorization: Bearer {token}\" <站点地址>/api/v1/me");
            Ok(())
        }
        TokenCmd::List { user } => {
            let users = repo::user_list(&db).await?;
            if let Some(want) = &user {
                if !users.iter().any(|u| u.name == *want) {
                    bail!("找不到账号：{want}");
                }
            }
            let mut rows: Vec<(String, pagella_core::models::ApiToken)> = Vec::new();
            for u in &users {
                if let Some(want) = &user {
                    if u.name != *want {
                        continue;
                    }
                }
                for t in repo::api_token_list(&db, u.id).await? {
                    rows.push((u.name.clone(), t));
                }
            }
            println!(
                "{:<4} {:<14} {:<16} {:<20} {:<20} {:<20} 过期时间",
                "ID", "前缀", "用户", "名称", "创建时间", "最后使用"
            );
            for (uname, t) in rows {
                println!(
                    "{:<4} {:<14} {:<16} {:<20} {:<20} {:<20} {}",
                    t.id,
                    t.prefix,
                    uname,
                    t.name,
                    fmt_local(t.created_at, tz, "%Y-%m-%d %H:%M:%S"),
                    if t.last_used_at > 0 {
                        fmt_local(t.last_used_at, tz, "%Y-%m-%d %H:%M:%S")
                    } else {
                        "从未使用".to_string()
                    },
                    if t.expires_at > 0 {
                        fmt_local(t.expires_at, tz, "%Y-%m-%d %H:%M:%S")
                    } else {
                        "永不过期".to_string()
                    },
                );
            }
            Ok(())
        }
        TokenCmd::Revoke { id } => {
            if repo::api_token_delete_any(&db, id).await? {
                println!("✓ 已撤销令牌 #{id}，使用它的请求将立即返回 401");
                Ok(())
            } else {
                bail!("找不到令牌 #{id}");
            }
        }
    }
}
