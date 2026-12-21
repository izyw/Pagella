//! `pagella` 单一二进制入口（§6 / §8.3）：install / migrate / serve / backup / cache / health / version。
//! 约定：`println!` 只允许出现在本 crate（§6）。

use std::io::{BufRead, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use pagella_core::config::Config;
use pagella_core::repo;
use pagella_core::util::{
    acquire_migrate_lock, atomic_write_with_mode, fmt_local, now, password_hash, password_is_weak, random_hex,
    sha256_hex, slugify_ascii, tz_parse,
};
use pagella_core::version::{version_line, APP_VERSION};
use pagella_core::Db;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser, Debug)]
#[command(name = "pagella", version, about = "Pagella —— 单机极致性能动态博客")]
struct Cli {
    /// 配置文件路径（默认取 PAGELLA_CONFIG，其次 /opt/pagella/config/config.toml，再退到 ./config.toml）
    #[arg(long, global = true, env = "PAGELLA_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 初始化：写配置、建库、创建管理员
    Install(InstallArgs),
    /// 幂等迁移数据库
    Migrate,
    /// 启动 HTTP 服务
    Serve {
        /// 额外监听地址（覆盖 config.server.bind）
        #[arg(long)]
        bind: Option<String>,
        /// A5：监听 usr/ 主题模板与资源变化，按依赖局部重建静态页并刷新主题
        #[arg(long)]
        watch: bool,
    },
    /// 查看生效配置（脱敏，标注来源：default / file / env）
    Config {
        #[command(subcommand)]
        op: ConfigCmd,
    },
    /// 检查已发布正文与站内链接（404 / 301 报表）
    CheckLinks {
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 文章管理
    Post {
        #[command(subcommand)]
        op: PostCmd,
    },
    /// 立即备份数据库（VACUUM INTO）；可用 --keep N 自动清理旧备份
    Backup {
        /// 只保留最近 N 份 `blog-*.db` 备份（不填或 0 = 不清理；pre-migrate / pre-restore 等手工留底不动）
        #[arg(long)]
        keep: Option<usize>,
    },
    /// 缓存相关操作
    Cache {
        #[command(subcommand)]
        op: CacheCmd,
    },
    /// 生成压测数据集（文章 + 评论）
    Seed(SeedArgs),
    /// 用户管理
    User {
        #[command(subcommand)]
        op: UserCmd,
    },
    /// 主题管理
    Theme {
        #[command(subcommand)]
        op: ThemeCmd,
    },
    /// 插件管理
    Plugin {
        #[command(subcommand)]
        op: PluginCmd,
    },
    /// 应用令牌管理（JSON API 认证）
    Token {
        #[command(subcommand)]
        op: TokenCmd,
    },
    /// 导入外部内容（自动识别 Pagella JSON / WordPress WXR / Typecho .dat / Markdown）
    Import(ImportArgs),
    /// 探活（请求本机 /healthz，退出码 0 表示健康）
    Health,
    /// 打印版本信息
    Version,
}

#[derive(Parser, Debug)]
struct SeedArgs {
    /// 生成文章数
    #[arg(long, default_value_t = 1000)]
    posts: usize,
    /// 生成评论数
    #[arg(long, default_value_t = 50000)]
    comments: usize,
    /// 作者登录名（默认取第一位 admin）
    #[arg(long)]
    author: Option<String>,
}

#[derive(Subcommand, Debug)]
enum UserCmd {
    /// 新建用户
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        mail: String,
        #[arg(long)]
        pass: String,
        #[arg(long, default_value = "editor")]
        role: String,
        #[arg(long, default_value = "Asia/Shanghai")]
        timezone: String,
    },
    /// 重置密码
    Passwd {
        #[arg(long)]
        name: String,
        #[arg(long)]
        pass: String,
    },
    /// 列出全部用户
    List,
}

#[derive(Subcommand, Debug)]
enum ThemeCmd {
    /// 列出已发现的主题
    List,
    /// 校验主题能否激活
    Check { slug: String },
    /// 激活主题（并递增 content_epoch）
    Activate { slug: String },
    /// 新建主题骨架（复制默认主题并改名，可直接激活后修改）
    New { slug: String },
}

#[derive(Subcommand, Debug)]
enum PluginCmd {
    /// 列出插件（内置与已安装；* 表示已启用）
    List,
    /// 从 zip 包安装插件（与后台「上传插件」等价；安装后默认不启用）
    Install {
        /// 插件 zip 路径（根目录或唯一子目录内含 plugin.toml）
        zip: String,
    },
    /// 删除已安装的用户插件（内置插件不可删除）
    #[command(alias = "uninstall")]
    Remove {
        /// 插件 id
        id: String,
    },
    /// 启用插件（重启服务后生效）
    Enable { id: String },
    /// 停用插件（重启服务后生效）
    Disable { id: String },
}

#[derive(Subcommand, Debug)]
enum TokenCmd {
    /// 创建令牌（明文只显示一次）
    Create {
        /// 所属用户登录名
        #[arg(long)]
        user: String,
        /// 令牌名称（便于识别用途）
        #[arg(long, default_value = "默认令牌")]
        name: String,
        /// 有效期天数（不传或 0 表示永不过期）
        #[arg(long)]
        days: Option<i64>,
    },
    /// 列出令牌（不显示明文）
    List {
        /// 只看某个用户的令牌（不传则列出全部用户）
        #[arg(long)]
        user: Option<String>,
    },
    /// 撤销令牌
    Revoke { id: i64 },
}

#[derive(Parser, Debug)]
struct ImportArgs {
    /// 要导入的文件或目录（.json / WXR .xml / Typecho .dat / 带 front-matter 的 Markdown 或目录）
    path: PathBuf,
    /// 只演练不写库（统计将导入/跳过的数量）
    #[arg(long)]
    dry_run: bool,
    /// 把导入内容归属到哪个登录名（默认第一位 admin）
    #[arg(long)]
    author: Option<String>,
}

#[derive(Subcommand, Debug)]
enum CacheCmd {
    /// 清空内存缓存并递增 content_epoch
    Flush,
    /// 全站级重建静态页（Tier 0）+ 预热；--stats 输出 C3 构建清单与指标
    Rebuild {
        #[arg(long)]
        stats: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    /// 展示脱敏后的生效配置（--json 机器可读）
    Show {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum PostCmd {
    /// 列出内容（可按状态/类型过滤）
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        r#type: Option<String>,
    },
}

#[derive(Parser, Debug)]
struct InstallArgs {
    #[arg(long)]
    site_name: Option<String>,
    #[arg(long)]
    site_url: Option<String>,
    #[arg(long)]
    admin_user: Option<String>,
    #[arg(long)]
    admin_mail: Option<String>,
    #[arg(long)]
    admin_pass: Option<String>,
    #[arg(long)]
    timezone: Option<String>,
    /// 站点描述（用于分享卡片与 RSS；可留空，之后可在后台「设置」修改）
    #[arg(long)]
    site_description: Option<String>,
    /// 数据目录（默认 /opt/pagella/var）；给出时据此推导 database/static/media 路径（资源目录取上一级的 usr/）
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// 非交互模式（缺参数直接报错而不是提示）
    #[arg(long)]
    non_interactive: bool,
}

/// root 执行 `install` 时把配置与数据文件交给 pagella 系统用户（裸机 systemd 场景）。
/// 解析失败或非 root（chown 返回 EPERM）时静默跳过。
#[cfg(unix)]
fn fix_owner_pagella(paths: &[PathBuf]) {
    fn uid_of(user: &str) -> Option<(u32, u32)> {
        let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
        let uid = passwd.lines().find_map(|l| {
            let mut it = l.split(':');
            let name = it.next()?;
            if name != user {
                return None;
            }
            it.nth(1)?.parse::<u32>().ok()
        })?;
        let group = std::fs::read_to_string("/etc/group").ok()?;
        let gid = group.lines().find_map(|l| {
            let mut it = l.split(':');
            let name = it.next()?;
            if name != user {
                return None;
            }
            it.nth(1)?.parse::<u32>().ok()
        })?;
        Some((uid, gid))
    }
    let Some((uid, gid)) = uid_of("pagella") else {
        return;
    };
    for p in paths {
        let _ = std::os::unix::fs::chown(p, Some(uid), Some(gid));
    }
}

#[cfg(not(unix))]
fn fix_owner_pagella(_paths: &[PathBuf]) {}

fn default_config_path() -> PathBuf {
    if let Ok(p) = std::env::var("PAGELLA_CONFIG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let sys = PathBuf::from("/opt/pagella/config/config.toml");
    if sys.exists() {
        return sys;
    }
    let local = PathBuf::from("config.toml");
    if local.exists() {
        return local;
    }
    sys
}

fn resolve_config(arg: &Option<PathBuf>) -> PathBuf {
    arg.clone().unwrap_or_else(default_config_path)
}

/// 非阻塞日志 writer：每条事件格式化后的字节经有界 channel 交给独立 OS 线程写 stdout。
/// 队列满时直接丢弃该条日志（不阻塞、不等待），避免 stdout 重定向到慢磁盘/管道时拖住业务线程。
struct AsyncLogWriter {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
}

impl Write for AsyncLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.tx.try_send(buf.to_vec());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct AsyncLogMakeWriter {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for AsyncLogMakeWriter {
    type Writer = AsyncLogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        AsyncLogWriter { tx: self.tx.clone() }
    }
}

/// 日志队列容量（条）。每条访问日志约 100–300 字节，16384 条约几 MB 上限。
const LOG_QUEUE_CAP: usize = 16384;

fn init_tracing(cfg: &Config) {
    let level = std::env::var("RUST_LOG").unwrap_or_else(|_| cfg.log.level.clone());
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(LOG_QUEUE_CAP);
    pagella_web::set_access_sink(tx.clone());
    let _ = std::thread::Builder::new().name("pagella-log".into()).spawn(move || {
        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        loop {
            let first = match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                Ok(first) => first,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // 空闲等待到点：响应全进程空闲堆回收请求，把本线程上释放的日志缓冲页归还系统。
                    let _ = pagella_web::reclaim_if_requested();
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            buf.clear();
            buf.extend_from_slice(&first);
            // 能合并多少算多少，减少 write/flush 系统调用
            while buf.len() < 256 * 1024 {
                match rx.try_recv() {
                    Ok(next) => buf.extend_from_slice(&next),
                    Err(_) => break,
                }
            }
            // 只在写这一段持有 stdout 锁：等待日志时不持锁，否则主线程的 println! 会饿死
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            if out.write_all(&buf).is_err() {
                break;
            }
            let _ = out.flush();
            // 持续有日志时也响应全进程空闲堆回收（每次只读一个原子变量）。
            let _ = pagella_web::reclaim_if_requested();
        }
    });
    let builder = tracing_subscriber::fmt()
        .with_writer(AsyncLogMakeWriter { tx })
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .or_else(|_| tracing_subscriber::EnvFilter::try_new(&level))
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        );
    if cfg.log.json {
        let _ = builder.json().try_init();
    } else {
        let _ = builder.try_init();
    }
}

fn prompt(label: &str, default: Option<&str>) -> Result<String> {
    match default {
        Some(d) => print!("{label} [{d}]: "),
        None => print!("{label}: "),
    }
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).context("读取标准输入失败")?;
    let v = line.trim().to_string();
    if v.is_empty() {
        if let Some(d) = default {
            return Ok(d.to_string());
        }
        bail!("{label} 不能为空");
    }
    Ok(v)
}

fn need(value: Option<String>, label: &str, default: Option<&str>, non_interactive: bool) -> Result<String> {
    if let Some(v) = value {
        if !v.trim().is_empty() {
            return Ok(v.trim().to_string());
        }
    }
    if non_interactive {
        if let Some(d) = default {
            return Ok(d.to_string());
        }
        bail!("缺少必填参数：{label}");
    }
    prompt(label, default)
}

fn write_config(cfg: &Config, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| format!("创建配置目录失败：{}", parent.display()))?;
        }
    }
    let text = format!(
        "# Pagella 配置文件（由 `pagella install` 生成，权限 0640）\n# 字段说明见 config.example.toml；环境变量 PAGELLA__SECTION__KEY 可覆盖。\n{}",
        cfg.to_toml()?
    );
    // 审计 #4：原子写 + 0640 在 rename 前定死。旧逻辑「fs::write 直写后事后 chmod 且吞错」：
    // 写一半进程挂掉 config 已截断、且窗口期内权限是默认宽松值，事后 chmod 失败也不报错。
    atomic_write_with_mode(path, text.as_bytes(), 0o640)
        .with_context(|| format!("写配置失败（原子写 0640）：{}", path.display()))?;
    Ok(())
}

async fn cmd_install(args: InstallArgs, cfg_path: &Path) -> Result<()> {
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

/// 迁移前留底（审计 #4）：在 `migrate()` 执行前用 `Db::backup_to`（VACUUM INTO，
/// 数据一致、无 WAL 丢失）生成 `var/backups/pre-migrate-<cur_schema>-<ts>.db`，
/// 校验存在且 size>0 后才放行迁移。复核修复 3 现状：其 migrate 前副本仍是
/// `fs::copy` 裸拷主库文件——WAL 模式下未 checkpoint 的页只在 -wal 里，裸拷会丢数据，
/// 且固定名 `db.bak` 覆盖旧留底；本次一并换掉。
/// 返回备份路径；无待迁移（cur==0 空库/已最新）时返回 None（调用方自行决定）。
async fn backup_before_migrate(db: &Db, cfg: &Config) -> Result<Option<PathBuf>> {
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

async fn cmd_migrate(cfg: &Config) -> Result<()> {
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

async fn cmd_serve(cfg: Config, bind: Option<String>, watch: bool) -> Result<()> {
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
fn spawn_theme_watcher(state: std::sync::Arc<pagella_web::AppState>) {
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

async fn cmd_backup(cfg: &Config, keep: usize) -> Result<()> {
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

async fn cmd_cache(cfg: &Config, op: CacheCmd) -> Result<()> {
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

fn cmd_config(cfg: &Config, cfg_path: &Path, op: ConfigCmd) -> Result<()> {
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

async fn cmd_post(cfg: &Config, op: PostCmd) -> Result<()> {
    let PostCmd::List { status, r#type } = op;
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let rows = repo::list_contents_brief(&db, status.as_deref(), r#type.as_deref()).await?;
    for (id, ty, st, slug, title) in rows {
        println!("{:<6} {:<8} {:<10} {:<36} {}", id, ty, st, slug, title);
    }
    Ok(())
}

async fn cmd_check_links(cfg: &Config, json: bool) -> Result<()> {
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

fn cmd_health(cfg: &Config) -> Result<()> {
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

/// 简易 xorshift64* 伪随机数（seed 命令用，避免额外依赖）。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

fn seed_markdown(rng: &mut Rng, idx: usize, with_code: bool) -> String {
    const OPEN: [&str; 6] = [
        "写这篇记录的时候，窗外正下着细雨。",
        "这是一篇用于压测与验收的种子文章，编号 {i}。",
        "很多时候，一个系统真正的瓶颈并不在代码里，而在数据量与访问模式的组合里。",
        "把复杂的事情拆开来看，往往只剩下几件朴素的小事。",
        "今天的主题依然围绕慢查询、缓存与一致性的取舍展开。",
        "整理了一些近期实践中的零散想法，留作备忘。",
    ];
    const BODY: [&str; 8] = [
        "第一件要确认的事，是把「读路径」与「写路径」彻底分开：读路径只做拼接与清洗，写路径才做渲染与落盘。",
        "缓存的失效策略比缓存本身更重要，键里带上内容纪元，就能把「全量清空」变成「自然过期」。",
        "数据库连接参数往往被忽略，WAL、busy_timeout 与 mmap_size 的组合，直接决定了并发下的延迟分布。",
        "模板渲染是最容易被低估的部分，把模板编译成字节码缓存起来，单次渲染的开销可以压到几百微秒。",
        "静态页落盘之后，源站几乎不用再参与首页请求，只有带会话或查询串的访问才会回源。",
        "任何一次性能优化，都应该先有可复现的基准数据，再去动代码，否则很容易优化了错误的方向。",
        "安全与性能并不矛盾：参数化查询、输出转义、限流与预压缩，都是可以同时做好的事情。",
        "把默认值设对，比提供一堆开关更有价值；好的默认值本身就是最好的文档。",
    ];
    let mut out = String::new();
    let n_para = 3 + rng.below(3);
    for p in 0..n_para {
        let open = OPEN[rng.below(OPEN.len())].replace("{i}", &idx.to_string());
        out.push_str(&open);
        let n_sent = 2 + rng.below(3);
        for _ in 0..n_sent {
            out.push_str(BODY[rng.below(BODY.len())]);
        }
        if p == 1 {
            out.push_str("\n\n## 一点补充\n\n");
            out.push_str("- 先测量，再优化；\n- 先正确，再快速；\n- 先默认，再可选。\n\n");
        } else {
            out.push_str("\n\n");
        }
    }
    if with_code {
        out.push_str("```rust\nfn main() {\n    let url = \"sqlite://blog.db\";\n    println!(\"hello pagella: {url}\");\n}\n```\n\n");
    }
    out.push_str("> 以上内容由 `pagella seed` 生成，仅用于基准测试。\n");
    out
}

async fn cmd_seed(cfg: &Config, args: SeedArgs) -> Result<()> {
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let _ = db.migrate().await?;
    repo::opt_ensure_defaults(&db).await?;
    let users = repo::user_list(&db).await?;
    let author = match &args.author {
        Some(name) => users
            .iter()
            .find(|u| u.name == *name)
            .cloned()
            .with_context(|| format!("找不到用户：{name}"))?,
        None => users
            .iter()
            .find(|u| u.role == "admin")
            .or_else(|| users.first())
            .cloned()
            .context("数据库里还没有任何用户，请先执行 `pagella install`")?,
    };
    let seed0 = (now() as u64) ^ (args.posts as u64).rotate_left(17) ^ (args.comments as u64).rotate_left(31);
    let mut rng = Rng::new(seed0);
    const TAGS: [&str; 12] = ["Rust", "SQLite", "性能", "缓存", "Nginx", "Docker", "随笔", "记录", "Web", "安全", "模板", "工具"];
    let base = now() - (args.posts as i64) * 7200;
    let mut post_ids: Vec<(i64, i64)> = Vec::with_capacity(args.posts);
    let mut used_tags: Vec<i64> = Vec::new();
    let t0 = std::time::Instant::now();
    for i in 1..=args.posts {
        let title = format!("种子文章 {i:04}：{}, 与一点实践", TAGS[rng.below(TAGS.len())]);
        let text = seed_markdown(&mut rng, i, i % 3 == 0);
        let rendered = pagella_render::render_markdown(&text);
        let excerpt = pagella_render::excerpt_from_html(&rendered.html, 150);
        let hh = pagella_render::html_hash(&text, &[]);
        let created = base + (i as i64) * 7200 + (rng.below(3600) as i64);
        let input = repo::ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title: title.clone(),
            title_raw: title.clone(),
            slug: format!("seed-{i:04}"),
            r#type: "post".to_string(),
            status: "publish".to_string(),
            author_id: author.id,
            created_at: created,
            modified_at: created,
            text,
            html: rendered.html,
            html_hash: hh,
            excerpt,
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
        };
        let cid = repo::content_create(&db, &input).await?;
        let n_tags = 1 + rng.below(4);
        let mut ids: Vec<i64> = Vec::with_capacity(n_tags);
        for _ in 0..n_tags {
            let t = TAGS[rng.below(TAGS.len())];
            let mid = repo::meta_find_or_create(&db, "tag", t).await?;
            if !ids.contains(&mid) {
                ids.push(mid);
            }
            used_tags.push(mid);
        }
        repo::set_rels(&db, cid, &ids).await?;
        post_ids.push((cid, created));
    }
    for mid in used_tags {
        let _ = repo::meta_recount(&db, mid).await;
    }
    println!("✓ 已生成文章 {} 篇（{:.1}s）", post_ids.len(), t0.elapsed().as_secs_f64());

    const C_TEXT: [&str; 8] = [
        "写得很清楚，收藏了。",
        "刚好最近也在看这部分，受益匪浅。",
        "这个思路很赞，回头试一下。",
        "有个小问题想请教：并发下的表现如何？",
        "排版舒服，读起来不累。",
        "赞同「先测量再优化」这句。",
        "期待后续的实践记录。",
        "学到了，感谢分享。",
    ];
    let mut touched: Vec<i64> = Vec::new();
    if !post_ids.is_empty() {
        for j in 1..=args.comments {
            let (cid, created) = post_ids[rng.below(post_ids.len())];
            let created_at = created + 60 + (rng.below(86400 * 30) as i64);
            let created_at = created_at.min(now());
            let ci = repo::CommentInput {
                cid,
                parent_id: 0,
                author_id: 0,
                author: format!("读者{}", rng.below(9000) + 1000),
                mail: format!("reader{}@example.com", j),
                url: String::new(),
                ip_prefix: format!("10.{}.{}", rng.below(256), rng.below(256)),
                agent: "pagella-seed".to_string(),
                text: C_TEXT[rng.below(C_TEXT.len())].to_string(),
                status: if rng.below(100) < 95 { "approved".to_string() } else { "waiting".to_string() },
            };
            let id = repo::comment_insert_at(&db, &ci, created_at).await?;
            let _ = id;
            if !touched.contains(&cid) {
                touched.push(cid);
            }
        }
        for cid in touched {
            let _ = repo::recompute_comments_num(&db, cid).await;
        }
        println!("✓ 已生成评论 {} 条（{:.1}s）", args.comments, t0.elapsed().as_secs_f64());
    }
    println!("完成。下一步：`pagella cache rebuild` 预热静态页与缓存。");
    Ok(())
}

async fn cmd_user(cfg: &Config, op: UserCmd) -> Result<()> {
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

async fn cmd_theme(cfg: &Config, op: ThemeCmd) -> Result<()> {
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
fn rewrite_new_theme_manifest(txt: &str, slug: &str) -> String {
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

async fn cmd_plugin(cfg: &Config, op: PluginCmd) -> Result<()> {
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

async fn cmd_token(cfg: &Config, op: TokenCmd) -> Result<()> {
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

async fn cmd_import(cfg: &Config, args: ImportArgs) -> Result<()> {
    let path = &args.path;
    if !path.exists() {
        bail!("路径不存在：{}", path.display());
    }
    let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
    let tz_name = state.site_opts().tz_name();
    let tz = tz_parse(&tz_name).map_err(|e| anyhow::anyhow!("站点时区非法：{tz_name}（{e}）"))?;
    let t0 = std::time::Instant::now();
    let bundle = pagella_web::import::load_path(path, tz)
        .with_context(|| format!("解析失败：{}", path.display()))?;
    println!(
        "来源：{}（内容 {} 条，评论 {} 条，忽略内容 {} 条，忽略评论 {} 条）",
        bundle.source_label(),
        bundle.contents.len(),
        bundle.comments.len(),
        bundle.ignored_contents,
        bundle.ignored_comments
    );
    let users = repo::user_list(&state.db).await?;
    let author = match &args.author {
        Some(name) => users
            .iter()
            .find(|u| u.name == *name)
            .cloned()
            .with_context(|| format!("找不到用户：{name}"))?,
        None => users
            .iter()
            .find(|u| u.role == "admin")
            .or_else(|| users.first())
            .cloned()
            .context("数据库里还没有任何用户，请先执行 `pagella install`")?,
    };
    let rep = pagella_web::import::run_import(&state, &bundle, author.id, "cli", args.dry_run).await?;
    if args.dry_run {
        println!("（试运行，未写入任何数据）{}", rep.summary());
    } else {
        println!("✓ 导入完成（{:.1}s）：{}", t0.elapsed().as_secs_f64(), rep.summary());
        println!("作者：{}（id {}）", author.name, author.id);
    }
    Ok(())
}

/// mimalloc 运行期选项调优（0.8.2，进程启动最早时机调用一次，此时尚未创建工作线程）：
/// `purge_delay = 0`：空闲页使用后立即 purge（默认延迟 1000ms），压测实测峰值内存下降；
/// `arena_eager_commit = 0`：arena 页按需提交，不再一次性整块提交预留区。
/// 选项编号取自 mimalloc v3 `mi_option_e` 枚举顺序（libmimalloc-sys 0.1.49 把实验选项
/// 刻意未导出为 Rust 常量，仅提供 `mi_option_set(option, value)` 数值接口）：
/// 4 = arena_eager_commit，15 = purge_delay。
fn tune_allocator() {
    const MI_OPTION_ARENA_EAGER_COMMIT: libmimalloc_sys::mi_option_t = 4;
    const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;
    unsafe {
        libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0);
        libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_EAGER_COMMIT, 0);
    }
}

fn main() {
    tune_allocator();
    let cli = Cli::parse();
    let cfg_path = resolve_config(&cli.config);
    // `server.workers`（0=自动=CPU 核数）真正生效：按配置构建多线程运行时，而不是恒用默认核数。
    let workers = if let Cmd::Serve { .. } = &cli.cmd {
        Config::load_lenient(&cfg_path).map(|c| c.server.workers).unwrap_or(0)
    } else {
        0
    };
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all().thread_name("pagella-worker");
    if workers > 0 {
        builder.worker_threads(workers);
    }
    let rt = match builder.build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("错误：创建异步运行时失败：{e}");
            std::process::exit(1);
        }
    };
    rt.block_on(async move {
    let result: Result<()> = async {
        match cli.cmd {
            Cmd::Install(args) => cmd_install(args, &cfg_path).await,
            Cmd::Migrate => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_migrate(&cfg).await
            }
            Cmd::Serve { bind, watch } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_serve(cfg, bind, watch).await
            }
            Cmd::Config { op } => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_config(&cfg, &cfg_path, op)
            }
            Cmd::CheckLinks { json } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_check_links(&cfg, json).await
            }
            Cmd::Post { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_post(&cfg, op).await
            }
            Cmd::Backup { keep } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_backup(&cfg, keep.unwrap_or(0)).await
            }
            Cmd::Cache { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_cache(&cfg, op).await
            }
            Cmd::Seed(args) => {
                let cfg = Config::load(&cfg_path)?;
                cmd_seed(&cfg, args).await
            }
            Cmd::User { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_user(&cfg, op).await
            }
            Cmd::Theme { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_theme(&cfg, op).await
            }
            Cmd::Plugin { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_plugin(&cfg, op).await
            }
            Cmd::Token { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_token(&cfg, op).await
            }
            Cmd::Import(args) => {
                let cfg = Config::load(&cfg_path)?;
                cmd_import(&cfg, args).await
            }
            Cmd::Health => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_health(&cfg)
            }
            Cmd::Version => {
                println!("{}", version_line());
                Ok(())
            }
        }
    }
    .await;
    if let Err(e) = result {
        eprintln!("错误：{e:#}");
        std::process::exit(1);
    }
    });
}

#[cfg(test)]
mod theme_new_tests {
    use super::rewrite_new_theme_manifest;

    #[test]
    fn rewrites_top_level_slug_name_and_description_only() {
        let src = "slug = \"default\"\nname = \"纸墨\"\nversion = \"1.1.0\"\napi = 1\ndescription = \"旧描述\"\n\n[[settings]]\nkey = \"slug\"\nlabel = \"name = 保留\"\ntype = \"text\"\ndefault = \"slug = 原样\"\n";
        let out = rewrite_new_theme_manifest(src, "my-skin");
        assert!(out.contains("slug = \"my-skin\"\n"), "{out}");
        assert!(out.contains("name = \"my-skin\"\n"), "{out}");
        assert!(out.contains("description = \"基于默认主题创建的自定义主题\"\n"), "{out}");
        assert!(!out.contains("slug = \"default\""), "{out}");
        assert!(!out.contains("name = \"纸墨\""), "{out}");
        // 设置区里的 key / label / default 行不被误改
        assert!(out.contains("key = \"slug\"\n"), "{out}");
        assert!(out.contains("label = \"name = 保留\"\n"), "{out}");
        assert!(out.contains("default = \"slug = 原样\"\n"), "{out}");
        assert!(out.contains("version = \"1.1.0\"\n"), "{out}");
    }
}
