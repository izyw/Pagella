//! 内置插件 `backup-mail`：每天定时把站点备份（数据库 / 媒体 / 程序文件）打包分卷，
//! 先保留在本机 `data/backups/backup-mail/<时间戳>/`（按设置保留最近 N 次），
//! 邮件通道可用时再通过 Cloudflare Email Sending REST API 或 SMTP 发到指定邮箱；未配置邮件通道也能完成本机备份。
//!
//! - **触发**：`action.cron.daily`（宿主每天在站点时区 03:00 之后触发一次）与后台扩展页的「立即备份并发送」。
//!   原生插件单次钩子调用只有 50ms 超时，所以钩子里只做校验并 `tokio::spawn` 后台任务；
//!   备份 + 发邮件在后台任务中完成（用进程级原子量 `RUNNING` 防止重入）。
//! - **备份内容**：数据库一致性快照（`VACUUM INTO`，zip 内 `db/blog.db`）、媒体 `<data>/media`、
//!   程序 `<root>/bin`、`<root>/config`、`<root>/resources`。不含可重建的静态页 / 派生图 / 缓存 / 证书。
//! - **打包**：按文件原始大小分卷（`assign_volumes`），每卷是完整可独立解压的 zip；
//!   已压缩的媒体（jpg/png/webp…）用 Stored 直接存，避免 deflate 白耗 CPU 且不破坏「原始字节 ≤ 卷上限」的估算。
//! - **发信**：每卷一封邮件、一个 zip 附件（Cloudflare Email Sending REST API 或旧版 SMTP，见 [`pagella_core::mail::send_with_attachments`]）；
//!   未配置邮件通道（或收件人为空）时只保留本机备份，不再让每日任务失败。
//! - **记录**：结果写入插件 KV（`last` / `history` 最近 10 次），后台扩展页展示。

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use pagella_core::config::MailConfig;
use pagella_core::db::Db;
use pagella_core::mail::{self, send_with_attachments, Attachment};
use pagella_core::{repo, util};
use pagella_plugin_sdk as sdk;
use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};
use serde_json::{json, Value};

/// 插件 id（与 `plugins/backup-mail/plugin.toml` 一致）。
pub const PLUGIN_ID: &str = "backup-mail";
const KV_LAST: &str = "last";
const KV_HISTORY: &str = "history";
const HISTORY_MAX: usize = 10;
const DEFAULT_VOL_MB: u64 = 12;
const MAX_VOL_MB: u64 = 16;
const DEFAULT_KEEP_RUNS: u64 = 3;
const MAX_KEEP_RUNS: u64 = 30;
/// 单封邮件附件原始 zip 大小上限（Cloudflare Email Sending 单封 25MiB；base64 膨胀约 1/3，留约 1MB 余量）。
const MAIL_ONE_MAX_BYTES: u64 = 18 * 1024 * 1024;

/// 单飞闸：同一时刻只允许一个备份任务（cron 与手动可能相撞）。
static RUNNING: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn plog(data_dir: &Path, level: &str, msg: &str) {
    crate::append_plugin_log(data_dir, PLUGIN_ID, level, msg);
}

// ---------------------------------------------------------------------------
// 设置与作业
// ---------------------------------------------------------------------------

struct JobSettings {
    to: Vec<String>,
    max_vol_bytes: u64,
    keep_runs: usize,
    include_db: bool,
    include_media: bool,
    include_program: bool,
}

struct Job {
    data_dir: PathBuf,
    db: Db,
    mail: Option<MailConfig>,
    site: Value,
    settings: JobSettings,
}

fn parse_bool(raw: Option<String>, default: bool) -> bool {
    match raw {
        None => default,
        Some(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off" | ""),
    }
}

fn parse_recipients(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_settings(host: &dyn HostApi, admin_mail: &str) -> JobSettings {
    let mut to = parse_recipients(&host.setting("to").unwrap_or_default());
    if to.is_empty() && !admin_mail.trim().is_empty() {
        to.push(admin_mail.trim().to_string());
    }
    let mb = host
        .setting("max_vol_mb")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_VOL_MB)
        .clamp(1, MAX_VOL_MB);
    let keep_runs = host
        .setting("keep_runs")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_KEEP_RUNS)
        .clamp(1, MAX_KEEP_RUNS) as usize;
    JobSettings {
        to,
        max_vol_bytes: mb * 1024 * 1024,
        keep_runs,
        include_db: parse_bool(host.setting("include_db"), true),
        include_media: parse_bool(host.setting("include_media"), true),
        include_program: parse_bool(host.setting("include_program"), true),
    }
}

/// 校验前置条件并启动后台备份任务（立即返回，不阻塞钩子）。
fn start_backup(host: &dyn HostApi) -> Result<(), String> {
    let data_dir = host.data_dir();
    if data_dir.as_os_str().is_empty() {
        return Err("宿主未提供数据目录".into());
    }
    let Some(db) = host.db() else {
        return Err("宿主未提供数据库句柄".into());
    };
    let site: Value = serde_json::from_str(&host.site_info()).unwrap_or(Value::Null);
    let admin_mail = site.get("admin_mail").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let job = Job {
        data_dir,
        db,
        mail: host.mail_config(),
        settings: parse_settings(host, &admin_mail),
        site,
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return Err("当前不在异步运行时中，无法启动后台备份".into());
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("上一次备份仍在运行中，跳过本次".into());
    }
    tokio::spawn(async move {
        let _guard = BusyGuard;
        run_job(job).await;
    });
    Ok(())
}

async fn run_job(job: Job) {
    let ts = util::now();
    let raw_tz = job.site.get("timezone").and_then(|v| v.as_str()).unwrap_or("UTC").to_string();
    let (tz, tz_name) = match util::tz_parse(&raw_tz) {
        Ok(t) => (t, raw_tz),
        Err(_) => (chrono_tz::UTC, "UTC".to_string()),
    };
    let stamp = util::fmt_local(ts, tz, "%Y%m%d-%H%M%S");
    let time_text = util::fmt_local(ts, tz, "%Y-%m-%d %H:%M:%S");
    let date_text = util::fmt_local(ts, tz, "%Y-%m-%d");
    let work = job.data_dir.join("cache").join("backup-mail").join(&stamp);
    let local_root = job.data_dir.join("backups").join("backup-mail");
    let local_dir = local_root.join(&stamp);
    plog(&job.data_dir, "info", &format!("开始备份（{time_text}）"));

    let outcome = run_backup(&job, &tz_name, &time_text, &date_text, &stamp).await;
    let local_dir_text = if local_dir.is_dir() {
        local_dir.to_string_lossy().to_string()
    } else {
        String::new()
    };

    let entry = match &outcome {
        Ok(s) => json!({
            "ts": ts,
            "time": time_text,
            "ok": true,
            "parts": s.parts,
            "bytes": s.bytes,
            "files": s.files,
            "recipients": s.recipients,
            "local_dir": s.local_dir,
            "mail_sent": s.mail_sent,
            "error": "",
            "vols": s.vols,
        }),
        Err(e) => json!({
            "ts": ts,
            "time": time_text,
            "ok": false,
            "parts": 0,
            "bytes": 0,
            "files": 0,
            "recipients": job.settings.to.join(", "),
            "local_dir": local_dir_text,
            "mail_sent": false,
            "error": e,
        }),
    };
    record_result(&job.db, entry.clone()).await;
    match &outcome {
        Ok(s) => plog(
            &job.data_dir,
            "info",
            &format!(
                "备份完成：{} 卷 · 压缩后 {} · 本机 {} · 邮件{}",
                s.parts,
                fmt_size(s.bytes),
                s.local_dir,
                if s.mail_sent { format!("已发送给 {}", s.recipients) } else { "未发送（未配置邮件通道或收件人为空）".to_string() }
            ),
        ),
        Err(e) => plog(&job.data_dir, "error", &format!("备份失败：{e}")),
    }
    let _ = fs::remove_dir_all(&work);
}

struct Summary {
    parts: usize,
    bytes: u64,
    files: usize,
    recipients: String,
    local_dir: String,
    mail_sent: bool,
    vols: Vec<Value>,
}

async fn run_backup(
    job: &Job,
    tz_name: &str,
    time_text: &str,
    date_text: &str,
    stamp: &str,
) -> Result<Summary, String> {
    let work = job.data_dir.join("cache").join("backup-mail").join(stamp);
    let local_root = job.data_dir.join("backups").join("backup-mail");
    let local_dir = local_root.join(stamp);
    let work = work.as_path();
    let local_root = local_root.as_path();
    let local_dir = local_dir.as_path();
    let mail_cfg = job.mail.as_ref().filter(|c| mail::is_configured(c));
    let send_mail = mail_cfg.is_some() && !job.settings.to.is_empty();
    fs::create_dir_all(work).map_err(|e| format!("创建临时目录失败：{e}"))?;

    // 1) 数据库一致性快照（VACUUM INTO，单文件、无 WAL 残留）
    let mut srcs: Vec<SrcFile> = Vec::new();
    if job.settings.include_db {
        let dst = work.join("blog.db");
        job.db.backup_to(&dst).await.map_err(|e| format!("数据库快照失败：{e:#}"))?;
        let size = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
        srcs.push(SrcFile { zip_name: "db/blog.db".to_string(), path: dst, size });
    }

    // 2) 程序文件与媒体
    let root = job.data_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut program_files = 0usize;
    if job.settings.include_program {
        let before = srcs.len();
        for (sub, zip_base) in [("bin", "program/bin"), ("config", "program/config"), ("resources", "program/resources")] {
            collect_dir(&root.join(sub), zip_base, &mut srcs);
        }
        program_files = srcs.len() - before;
    }
    let mut media_files = 0usize;
    if job.settings.include_media {
        let before = srcs.len();
        collect_dir(&job.data_dir.join("media"), "media", &mut srcs);
        media_files = srcs.len() - before;
    }

    if srcs.is_empty() {
        return Err("备份内容为空：请在插件设置里至少开启一项（数据库 / 媒体 / 程序）".into());
    }
    let file_count = srcs.len();
    let raw_bytes: u64 = srcs.iter().map(|s| s.size).sum();
    plog(
        &job.data_dir,
        "info",
        &format!(
            "待打包 {file_count} 个文件（数据库 {} 个 · 程序 {program_files} 个 · 媒体 {media_files} 个，原始 {}）",
            usize::from(job.settings.include_db),
            fmt_size(raw_bytes)
        ),
    );

    // 3) 分卷打包（阻塞线程池：文件 IO + deflate 不占 tokio 工作线程）
    let limit = job.settings.max_vol_bytes;
    let prefix = format!("pagella-backup-{stamp}");
    let work_buf = work.to_path_buf();
    let mail_srcs = srcs.clone();
    let mut vols = tokio::task::spawn_blocking(move || pack_volumes(&srcs, &work_buf, limit, &prefix))
        .await
        .map_err(|e| format!("打包任务异常：{e}"))?
        .map_err(|e| format!("打包失败：{e}"))?;
    let total = vols.len();
    plog(&job.data_dir, "info", &format!("打包完成：{total} 卷，保存本机备份"));

    // 4) 先把分卷搬到本机备份目录（保留最近 keep_runs 次）；失败也不丢临时文件
    fs::create_dir_all(local_dir).map_err(|e| format!("创建本机备份目录失败（{}）：{e}", local_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(local_dir, fs::Permissions::from_mode(0o700));
    }
    for v in vols.iter_mut() {
        let dest = local_dir.join(&v.filename);
        move_file(&v.path, &dest)?;
        v.path = dest;
    }
    match prune_local_backups(local_root, job.settings.keep_runs, stamp) {
        Ok(removed) if !removed.is_empty() => {
            plog(&job.data_dir, "info", &format!("清理旧本机备份：{}", removed.join(", ")));
        }
        Ok(_) => {}
        Err(e) => plog(&job.data_dir, "warn", &format!("清理旧本机备份失败（不影响本次备份）：{e}")),
    }
    let local_dir_text = local_dir.to_string_lossy().to_string();

    // 5) 邮件通道可用时一次备份只发一封邮件（单个合并附件；完整分卷仍在本地保留）
    let mut mail_sent = false;
    let recipients = if send_mail { job.settings.to.join(", ") } else { String::new() };
    if let (Some(cfg), true) = (mail_cfg, send_mail) {
        let work_buf = work.to_path_buf();
        let stamp_owned = stamp.to_string();
        let pkg = tokio::task::spawn_blocking(move || build_single_mail_zip(&mail_srcs, &work_buf, &stamp_owned))
            .await
            .map_err(|e| format!("构造邮件附件任务异常：{e}"))?
            .map_err(|e| format!("构造邮件附件失败：{e}"))?;
        let ctx = MailCtx {
            site_name: job.site.get("site_name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("Pagella"),
            site_url: job.site.get("site_url").and_then(|v| v.as_str()).unwrap_or(""),
            tz_name,
            time_text,
            date_text,
            file_count,
            raw_bytes,
            vols: &vols,
            settings: &job.settings,
        };
        match &pkg {
            Some(p) => plog(
                &job.data_dir,
                "info",
                &format!(
                    "单封邮件附件：{}（{}），含媒体原图={}，含程序配置/资源={}",
                    p.filename,
                    fmt_size(p.bytes),
                    p.has_media,
                    p.has_program
                ),
            ),
            None => plog(&job.data_dir, "warn", "单封邮件附件超过上限，本次改发无附件通知；完整备份在本机"),
        }
        let subject = format!("[{}] 站点备份 {}（单封邮件）", ctx.site_name, ctx.date_text);
        let body = compose_single_mail_body(&ctx, &local_dir_text, pkg.as_ref());
        for to in &job.settings.to {
            let res = if let Some(p) = &pkg {
                let att = Attachment { filename: p.filename.clone(), path: p.path.clone() };
                // 附件体积越大，给 curl 的 max-time 越宽：约 16KB/s 余量，夹在 120–900 秒。
                let max_time = (60 + p.bytes / 16384).clamp(120, 900);
                send_with_attachments(cfg, to, &subject, &body, std::slice::from_ref(&att), max_time).await
            } else {
                mail::send(cfg, to, &subject, &body).await
            };
            res.map_err(|e| {
                format!(
                    "邮件发送到 {to} 失败：{e}；本机备份已保留在 {}",
                    local_dir.display()
                )
            })?;
        }
        mail_sent = true;
        let bytes_total: u64 = vols.iter().map(|v| v.bytes).sum();
        let vols_json: Vec<Value> = vols
            .iter()
            .map(|v| json!({ "name": v.filename, "bytes": v.bytes, "files": v.files.len() }))
            .collect();
        return Ok(Summary {
            parts: total,
            bytes: bytes_total,
            files: file_count,
            recipients,
            local_dir: local_dir_text,
            mail_sent,
            vols: vols_json,
        });
    }

    if mail_cfg.is_some() && job.settings.to.is_empty() {
        plog(&job.data_dir, "warn", "已配置邮件通道但没有收件邮箱，本次仅保存本机备份");
    } else if mail_cfg.is_none() {
        plog(&job.data_dir, "info", "未配置邮件通道，本次仅保存本机备份（不发信）");
    }
    let bytes_total: u64 = vols.iter().map(|v| v.bytes).sum();
    let vols_json: Vec<Value> = vols
        .iter()
        .map(|v| json!({ "name": v.filename, "bytes": v.bytes, "files": v.files.len() }))
        .collect();
    Ok(Summary {
        parts: total,
        bytes: bytes_total,
        files: file_count,
        recipients,
        local_dir: local_dir_text,
        mail_sent,
        vols: vols_json,
    })
}

async fn record_result(db: &Db, entry: Value) {
    let key_last = entry.to_string();
    let _ = repo::kv_set(db, PLUGIN_ID, KV_LAST, &key_last, 0).await;
    let mut hist: Vec<Value> = repo::kv_get(db, PLUGIN_ID, KV_HISTORY)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut slim = entry;
    if let Some(o) = slim.as_object_mut() {
        o.remove("vols");
    }
    hist.push(slim);
    if hist.len() > HISTORY_MAX {
        let start = hist.len() - HISTORY_MAX;
        hist.drain(0..start);
    }
    let text = serde_json::to_string(&hist).unwrap_or_else(|_| "[]".to_string());
    let _ = repo::kv_set(db, PLUGIN_ID, KV_HISTORY, &text, 0).await;
}

// ---------------------------------------------------------------------------
// 文件收集与分卷打包
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SrcFile {
    /// zip 内路径（正斜杠）。
    zip_name: String,
    path: PathBuf,
    size: u64,
}

#[derive(Debug, Clone)]
struct Vol {
    filename: String,
    path: PathBuf,
    bytes: u64,
    /// (zip 内路径, 原始字节)
    files: Vec<(String, u64)>,
}

fn collect_dir(dir: &Path, zip_base: &str, out: &mut Vec<SrcFile>) {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<SrcFile>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for ent in entries {
            let path = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            let rel_child = format!("{rel}/{name}");
            let Ok(md) = fs::symlink_metadata(&path) else { continue };
            if md.file_type().is_symlink() {
                continue; // 不跟随符号链接：避免目录环与越界读取
            }
            if md.is_dir() {
                walk(&path, &rel_child, out);
            } else if md.is_file() {
                out.push(SrcFile { zip_name: rel_child, path, size: md.len() });
            }
        }
    }
    if dir.is_dir() {
        walk(dir, zip_base, out);
    }
}

/// 已压缩的扩展名：用 Stored 直接写，不再 deflate（节省 CPU，且让「按原始大小分卷」的估算不超限）。
fn is_precompressed(zip_name: &str) -> bool {
    let ext = zip_name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "mp4" | "mov" | "m4v" | "m4a" | "mp3" | "ogg"
            | "zip" | "gz" | "br" | "zst" | "rar" | "7z" | "pdf" | "docx" | "xlsx" | "pptx"
    )
}

/// 按顺序把文件分组为若干卷：每卷原始字节之和尽量不超过 `limit`；
/// 单个自身超过 `limit` 的文件独占一卷（放进去后，下一个文件另起新卷）。
fn assign_volumes(sizes: &[u64], limit: u64) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_size = 0u64;
    for (i, &sz) in sizes.iter().enumerate() {
        if !cur.is_empty() && cur_size.saturating_add(sz) > limit {
            groups.push(std::mem::take(&mut cur));
            cur_size = 0;
        }
        cur.push(i);
        cur_size = cur_size.saturating_add(sz);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn move_file(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::rename(src, dst).is_err() {
        fs::copy(src, dst).map_err(|e| format!("保存本机备份失败（{}→{}）：{e}", src.display(), dst.display()))?;
        let _ = fs::remove_file(src);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// 只保留最近 `keep` 次本机备份目录（按时间戳目录名倒序）；返回被删除的目录名。
fn prune_local_backups(root: &Path, keep: usize, current: &str) -> Result<Vec<String>, String> {
    let keep = keep.max(1);
    let mut dirs: Vec<(String, PathBuf)> = fs::read_dir(root)
        .map_err(|e| format!("读取本机备份目录失败：{e}"))?
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut removed = Vec::new();
    for (idx, (name, path)) in dirs.into_iter().enumerate() {
        if idx < keep || name == current {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            removed.push(name);
        }
    }
    Ok(removed)
}

fn pack_volumes(srcs: &[SrcFile], out_dir: &Path, limit: u64, prefix: &str) -> Result<Vec<Vol>, String> {
    let sizes: Vec<u64> = srcs.iter().map(|s| s.size).collect();
    let groups = assign_volumes(&sizes, limit);
    let total = groups.len();
    let mut vols = Vec::with_capacity(total);
    for (gi, group) in groups.iter().enumerate() {
        let filename = format!("{prefix}-p{}-of-{total}.zip", gi + 1);
        let zpath = out_dir.join(&filename);
        let f = File::create(&zpath).map_err(|e| format!("创建压缩包失败（{}）：{e}", zpath.display()))?;
        let mut zw = zip::ZipWriter::new(f);
        let mut files: Vec<(String, u64)> = Vec::with_capacity(group.len());
        for &idx in group {
            let s = &srcs[idx];
            let method = if is_precompressed(&s.zip_name) {
                zip::CompressionMethod::Stored
            } else {
                zip::CompressionMethod::Deflated
            };
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(method)
                .unix_permissions(0o644);
            zw.start_file(s.zip_name.as_str(), opts)
                .map_err(|e| format!("写入 zip 条目失败（{}）：{e}", s.zip_name))?;
            let mut fh = File::open(&s.path).map_err(|e| format!("读取源文件失败（{}）：{e}", s.path.display()))?;
            std::io::copy(&mut fh, &mut zw).map_err(|e| format!("写入 zip 条目失败（{}）：{e}", s.zip_name))?;
            files.push((s.zip_name.clone(), s.size));
        }
        let f = zw.finish().map_err(|e| format!("封卷 zip 失败（{filename}）：{e}"))?;
        let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
        drop(f);
        vols.push(Vol { filename, path: zpath, bytes, files });
    }
    Ok(vols)
}

// ---------------------------------------------------------------------------
// 邮件正文
// ---------------------------------------------------------------------------

struct MailPackage {
    filename: String,
    path: PathBuf,
    bytes: u64,
    has_media: bool,
    has_program: bool,
}

/// 判断 media/ 下的文件是否为上传时生成的分尺寸档位（如 `hash-1280.webp`），不是原始上传文件。
fn is_media_variant(zip_name: &str) -> bool {
    if !zip_name.starts_with("media/") {
        return false;
    }
    let name = zip_name.rsplit('/').next().unwrap_or("");
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "webp" | "jpg" | "jpeg" | "png" | "avif") {
        return false;
    }
    let Some((prefix, num)) = stem.rsplit_once('-') else {
        return false;
    };
    if prefix.is_empty() || num.is_empty() {
        return false;
    }
    num.parse::<u32>()
        .map(|w| (100..=4096).contains(&w) && w % 16 == 0)
        .unwrap_or(false)
}

fn write_zip_subset(srcs: &[SrcFile], out_path: &Path, keep: impl Fn(&SrcFile) -> bool) -> Result<Option<u64>, String> {
    let selected: Vec<&SrcFile> = srcs.iter().filter(|s| keep(s)).collect();
    if selected.is_empty() {
        return Ok(None);
    }
    let f = File::create(out_path).map_err(|e| format!("创建邮件附件失败（{}）：{e}", out_path.display()))?;
    let mut zw = zip::ZipWriter::new(f);
    for s in selected {
        let method = if is_precompressed(&s.zip_name) {
            zip::CompressionMethod::Stored
        } else {
            zip::CompressionMethod::Deflated
        };
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(method)
            .unix_permissions(0o644);
        zw.start_file(s.zip_name.as_str(), opts)
            .map_err(|e| format!("写入邮件附件条目失败（{}）：{e}", s.zip_name))?;
        let mut fh = File::open(&s.path).map_err(|e| format!("读取源文件失败（{}）：{e}", s.path.display()))?;
        std::io::copy(&mut fh, &mut zw).map_err(|e| format!("写入邮件附件条目失败（{}）：{e}", s.zip_name))?;
    }
    let f = zw.finish().map_err(|e| format!("封邮件附件 zip 失败：{e}"))?;
    let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
    drop(f);
    Ok(Some(bytes))
}

/// 一次备份只生成一个邮件附件 zip（放入 DB、媒体原图、程序配置/resources；不含程序二进制与上传档位）。
/// 若合并后仍超过单封邮件上限，则自动退化为更小的精简附件（去掉媒体，仍保持只发一封邮件）。
fn build_single_mail_zip(srcs: &[SrcFile], out_dir: &Path, stamp: &str) -> Result<Option<MailPackage>, String> {
    let filename = format!("pagella-backup-{stamp}.zip");
    let path = out_dir.join(&filename);
    for (with_media, with_program) in [(true, true), (false, true), (false, false)] {
        let keep = |s: &SrcFile| {
            s.zip_name.starts_with("db/")
                || (with_media && s.zip_name.starts_with("media/") && !is_media_variant(&s.zip_name))
                || (with_program
                    && (s.zip_name.starts_with("program/config/") || s.zip_name.starts_with("program/resources/")))
        };
        match write_zip_subset(srcs, &path, keep)? {
            Some(bytes) if bytes <= MAIL_ONE_MAX_BYTES => {
                return Ok(Some(MailPackage { filename, path, bytes, has_media: with_media, has_program: with_program }));
            }
            Some(_) => {
                let _ = fs::remove_file(&path);
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let _ = fs::remove_file(&path);
    Ok(None)
}

struct MailCtx<'a> {
    site_name: &'a str,
    site_url: &'a str,
    tz_name: &'a str,
    time_text: &'a str,
    date_text: &'a str,
    file_count: usize,
    raw_bytes: u64,
    vols: &'a [Vol],
    settings: &'a JobSettings,
}

fn compose_single_mail_body(ctx: &MailCtx, local_dir: &str, pkg: Option<&MailPackage>) -> String {
    let total = ctx.vols.len();
    let zip_bytes: u64 = ctx.vols.iter().map(|v| v.bytes).sum();
    let mut s = String::new();
    s.push_str(&format!("{} 站点自动备份\n", ctx.site_name));
    if !ctx.site_url.is_empty() {
        s.push_str(&format!("站点：{}\n", ctx.site_url));
    }
    s.push_str(&format!("备份时间：{}（{}）\n", ctx.time_text, ctx.tz_name));
    s.push_str(&format!(
        "本次备份：{} 个文件 · 原始 {} · 本机压缩后 {}（{} 个分卷）\n\n",
        ctx.file_count,
        fmt_size(ctx.raw_bytes),
        fmt_size(zip_bytes),
        total
    ));
    match pkg {
        Some(p) => {
            s.push_str(&format!(
                "邮件附件（仅 1 个，本次备份只发这一封邮件）：{}\n",
                p.filename
            ));
            s.push_str(&format!("附件大小：{}\n", fmt_size(p.bytes)));
            let mut parts: Vec<String> = Vec::new();
            if ctx.settings.include_db {
                parts.push("数据库一致性快照 db/blog.db".to_string());
            }
            if p.has_media {
                parts.push("媒体原图 media/（不含可重建的上传尺寸档位）".to_string());
            } else if ctx.settings.include_media {
                parts.push("媒体因体积原因未放入附件（完整媒体见本机备份）".to_string());
            }
            if p.has_program {
                parts.push("程序配置与资源 program/config、program/resources".to_string());
            }
            s.push_str(&format!("附件内容：{}\n", parts.join("；")));
        }
        None => {
            s.push_str("邮件未带附件：合并后的备份仍超过单封邮件上限；数据已完整保存在本机备份目录，本邮件仅作通知。\n");
        }
    }
    s.push_str(&format!("\n本机完整备份目录：{}（保留最近 {} 次）\n", local_dir, ctx.settings.keep_runs));
    s.push_str("本机完整分卷（含程序二进制与上传尺寸档位）：\n");
    for v in ctx.vols.iter().take(12) {
        s.push_str(&format!("  - {}（{}）\n", v.filename, fmt_size(v.bytes)));
    }
    if ctx.vols.len() > 12 {
        s.push_str(&format!("  … 其余 {} 卷\n", ctx.vols.len() - 12));
    }
    s.push_str("\n包含范围：\n");
    s.push_str(&format!(
        "  数据库：{} · 媒体：{} · 程序：{}（静态页、派生图、缓存、证书不备份，可自动重建）\n\n",
        if ctx.settings.include_db { "包含" } else { "关闭" },
        if ctx.settings.include_media { "包含" } else { "关闭" },
        if ctx.settings.include_program { "包含" } else { "关闭" },
    ));
    s.push_str("恢复方法：\n");
    s.push_str("1. 解压邮件附件 zip（若有）与本机完整分卷到同一目录，得到 db/、media/、program/。\n");
    s.push_str("2. 数据库：停止 Pagella，用备份的 db/blog.db 替换安装根 var/blog.db（先留底原文件）。\n");
    s.push_str("3. 媒体：把 media/ 复制回安装根 var/media/；程序配置/资源：把 program/config、program/resources 复制回安装根对应目录。\n");
    s.push_str("4. 程序二进制 program/bin/pagella 可从本机完整分卷或 GitHub 发布补齐；上传尺寸档位等其余文件也从本机完整分卷恢复。\n");
    s.push_str("5. 静态页、派生图与缓存无需恢复，重启后自动重建。\n");
    s
}

fn fmt_size(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

// ---------------------------------------------------------------------------
// 后台扩展页
// ---------------------------------------------------------------------------

async fn handle_admin_page(host: &dyn HostApi, input: &str) -> Result<String, String> {
    let inp: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let method = inp.get("method").and_then(|v| v.as_str()).unwrap_or("GET").to_ascii_uppercase();
    let path = inp.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('/').to_string();
    if method == "POST" && path == "/run" {
        return match start_backup(host) {
            Ok(()) => Ok(json!({ "redirect": "/admin/plugins/backup-mail?m=backup_started" }).to_string()),
            Err(e) => Ok(json!({
                "status": 200,
                "content-type": "text/html; charset=utf-8",
                "body": format!(
                    "<div class=\"card\"><h2>备份邮件（backup-mail）</h2><p class=\"flash err\">未能启动备份：{}</p><p><a class=\"btn\" href=\"/admin/plugins/backup-mail\">返回</a></p></div>",
                    esc(&e)
                ),
            })
            .to_string()),
        };
    }

    let last: Option<Value> = host
        .kv_get(KV_LAST)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok());
    let history: Vec<Value> = host
        .kv_get(KV_HISTORY)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let csrf = inp.get("csrf").and_then(|v| v.as_str()).unwrap_or("");
    let running = RUNNING.load(Ordering::SeqCst);

    let mail_hint = esc(&match host.mail_config() {
        Some(c) => mail::hint(&c),
        None => "未配置邮件通道（只保存本机备份）".to_string(),
    });
    let admin_mail = serde_json::from_str::<Value>(&host.site_info())
        .ok()
        .and_then(|v| v.get("admin_mail").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .unwrap_or_default();
    let to_show = host
        .setting("to")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if admin_mail.is_empty() {
                "（未设置）".to_string()
            } else {
                format!("{admin_mail}（管理员邮箱）")
            }
        });

    let last_line = match &last {
        Some(l) => {
            let ok = l.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let mail_sent = l.get("mail_sent").and_then(|v| v.as_bool()).unwrap_or(false);
            let local_dir = l.get("local_dir").and_then(|v| v.as_str()).unwrap_or("");
            format!(
                "上次运行：{} · {} · {} 卷 · {} · 邮件：{} · 本机：{}",
                esc(l.get("time").and_then(|v| v.as_str()).unwrap_or("")),
                if ok { "成功" } else { "失败" },
                l.get("parts").and_then(|v| v.as_u64()).unwrap_or(0),
                fmt_size(l.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0)),
                if mail_sent { "已发送" } else { "未发送（仅本机）" },
                if local_dir.is_empty() { "（无）".to_string() } else { esc(local_dir) },
            ) + &l
                .get("error")
                .and_then(|v| v.as_str())
                .filter(|e| !e.is_empty())
                .map(|e| format!(" · {}", esc(e)))
                .unwrap_or_default()
        }
        None => "尚未运行过（每天 03:00 后自动执行一次）".to_string(),
    };

    let mut rows = String::new();
    for h in history.iter().rev() {
        let ok = h.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let recipients = h.get("recipients").and_then(|v| v.as_str()).unwrap_or("");
        rows.push_str(&format!(
            "<tr><td class=\"mono\">{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td><td>{}</td></tr>",
            esc(h.get("time").and_then(|v| v.as_str()).unwrap_or("")),
            if ok { "成功" } else { "失败" },
            h.get("parts").and_then(|v| v.as_u64()).unwrap_or(0),
            fmt_size(h.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0)),
            if recipients.is_empty() { "仅本机".to_string() } else { esc(recipients) },
            esc(&util::take_chars(h.get("error").and_then(|v| v.as_str()).unwrap_or(""), 120)),
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"6\" class=\"muted\">暂无记录</td></tr>");
    }

    let local_root = host.data_dir().join("backups").join("backup-mail").to_string_lossy().to_string();
    let keep_runs_show = host
        .setting("keep_runs")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_KEEP_RUNS)
        .clamp(1, MAX_KEEP_RUNS);
    let disabled = if running { " disabled" } else { "" };
    let btn_label = if running { "正在备份并发送…" } else { "立即备份并发送" };
    let status = if running { "<b>正在备份并发送…</b>" } else { "空闲" };
    let body = format!(
        concat!(
            "<div class=\"card\"><h2>备份邮件（backup-mail）</h2>",
            "<p class=\"small\">每天 03:00（站点时区）之后自动备份一次：数据库一致性快照、媒体库与程序文件（bin / config / resources）。静态页、派生图与缓存不备份（可自动重建）。分卷先保存到本机数据目录 backups/backup-mail/（保留最近 {keep_runs_show} 次）；有邮件通道时每次备份只发一封邮件（单个合并附件 zip；完整分卷仍留存本机）。</p>",
            "<p class=\"small\">邮件通道：{mail_hint} ｜ 收件人：{to_show} ｜ 状态：{status}</p>",
            "<p class=\"small\">{last_line}</p>",
            "<form method=\"post\" action=\"/admin/ext/backup-mail/run\" class=\"form\">",
            "<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">",
            "<button class=\"btn btn--primary\" type=\"submit\"{disabled}>{btn_label}</button></form>",
            "<h3>最近记录（最多 10 次）</h3>",
            "<table class=\"table\"><thead><tr><th>时间</th><th>结果</th><th>卷数</th><th>大小</th><th>收件人</th><th>备注</th></tr></thead>",
            "<tbody>{rows}</tbody></table>",
            "<p class=\"muted small\">收件邮箱、每卷上限、本机保留次数与备份项在下方「插件设置」修改；邮件通道支持 config.toml [mail] 的 Cloudflare Email Sending（provider=\"cloudflare\"）或 SMTP，未配置时只保存本机备份，不再失败。本机备份目录：{local_root}。</p></div>"
        ),
        mail_hint = mail_hint,
        to_show = esc(&to_show),
        status = status,
        last_line = last_line,
        csrf = esc(csrf),
        disabled = disabled,
        btn_label = btn_label,
        rows = rows,
        keep_runs_show = keep_runs_show,
        local_root = esc(&local_root),
    );
    Ok(body)
}

// ---------------------------------------------------------------------------
// 原生插件入口
// ---------------------------------------------------------------------------

pub struct BackupMail;

impl NativePlugin for BackupMail {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_ACTION_CRON_DAILY => {
                    if let Err(e) = start_backup(host) {
                        plog(&host.data_dir(), "warn", &format!("cron.daily 触发备份失败：{e}"));
                    }
                    Ok(None)
                }
                sdk::HOOK_ADMIN_PAGE => handle_admin_page(host, input).await.map(Some),
                _ => Ok(None),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn volume_assignment_packs_until_limit() {
        // 0:3, 1:4, 2:5, 3:2  limit 10 → [0,1](7) | [2,3](7)
        let g = assign_volumes(&[3, 4, 5, 2], 10);
        assert_eq!(g, vec![vec![0, 1], vec![2, 3]]);
        // 单个超限文件独占一卷：[0](3) | [1](12) | [2](3)
        let g = assign_volumes(&[3, 12, 3], 10);
        assert_eq!(g, vec![vec![0], vec![1], vec![2]]);
        // 全部超限：每文件一卷
        let g = assign_volumes(&[11, 12], 10);
        assert_eq!(g, vec![vec![0], vec![1]]);
        // 空输入
        assert!(assign_volumes(&[], 10).is_empty());
    }

    #[test]
    fn settings_parse_defaults_and_recipients() {
        assert_eq!(parse_recipients("a@b.c, d@e.f; g@h.i  "), vec!["a@b.c", "d@e.f", "g@h.i"]);
        assert!(parse_recipients("  ").is_empty());
        assert!(parse_bool(Some("1".into()), false));
        assert!(!parse_bool(Some("0".into()), true));
        assert!(!parse_bool(Some("off".into()), true));
        assert!(parse_bool(None, true));
    }

    #[test]
    fn precompressed_extensions() {
        assert!(is_precompressed("media/2026/a.JPG"));
        assert!(is_precompressed("program/resources/plugins/x.zip"));
        assert!(!is_precompressed("program/bin/pagella"));
        assert!(!is_precompressed("db/blog.db"));
        assert!(!is_precompressed("program/config/config.toml"));
    }

    #[test]
    fn single_mail_zip_merges_one_attachment() {
        let dir = std::env::temp_dir().join(format!("pagella-backup-mailzip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files = [
            ("db/blog.db", b"dbdata".as_slice()),
            ("media/abc.png", b"\x89PNGorig".as_slice()),
            ("media/abc-1280.webp", b"variant".as_slice()),
            ("program/bin/pagella", b"bin".as_slice()),
            ("program/config/config.toml", b"cfg".as_slice()),
            ("program/resources/theme/x.html", b"res".as_slice()),
        ];
        let mut srcs = Vec::new();
        for (name, data) in files {
            let p = dir.join(name.replace('/', "_"));
            fs::write(&p, data).unwrap();
            srcs.push(SrcFile { zip_name: name.to_string(), path: p, size: data.len() as u64 });
        }
        let pkg = build_single_mail_zip(&srcs, &dir, "20270101-000000").unwrap().expect("should build email zip");
        assert!(pkg.has_media && pkg.has_program);
        assert!(pkg.bytes <= MAIL_ONE_MAX_BYTES);
        let f = File::open(&pkg.path).unwrap();
        let z = zip::ZipArchive::new(f).unwrap();
        let names: Vec<String> = z.file_names().filter_map(|s| s.ok()).map(|s| s.to_string()).collect();
        assert!(names.contains(&"db/blog.db".to_string()));
        assert!(names.contains(&"media/abc.png".to_string()));
        assert!(!names.contains(&"media/abc-1280.webp".to_string()));
        assert!(!names.contains(&"program/bin/pagella".to_string()));
        assert!(names.contains(&"program/config/config.toml".to_string()));
        assert!(names.contains(&"program/resources/theme/x.html".to_string()));
        let _ = fs::remove_dir_all(&dir);
        assert!(is_media_variant("media/x/hash-1280.webp"));
        assert!(is_media_variant("media/x/hash-320.png"));
        assert!(!is_media_variant("media/x/hash-2024.png"));
        assert!(!is_media_variant("program/x-1280.webp"));
    }

    #[test]
    fn prune_local_backups_keeps_latest() {
        let dir = std::env::temp_dir().join(format!("pagella-backup-prune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["20260101-000000", "20260102-000000", "20260103-000000"] {
            let sub = dir.join(name);
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join("part.zip"), b"zip").unwrap();
        }
        let removed = prune_local_backups(&dir, 2, "20260103-000000").unwrap();
        assert_eq!(removed, vec!["20260101-000000"]);
        assert!(!dir.join("20260101-000000").exists());
        assert!(dir.join("20260102-000000").exists());
        assert!(dir.join("20260103-000000").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn packs_files_into_independent_zips() {
        let dir = std::env::temp_dir().join(format!("pagella-backup-pack-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let src = dir.join("src");
        let out = dir.join("out");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&out).unwrap();
        // 3 个文件：a.txt（可压缩文本）+ b.jpg（Stored）+ c.bin
        fs::write(src.join("a.txt"), vec![b'a'; 300]).unwrap();
        fs::write(src.join("b.jpg"), vec![7u8; 200]).unwrap();
        fs::write(src.join("c.bin"), b"hello world").unwrap();
        let srcs = vec![
            SrcFile { zip_name: "media/a.txt".into(), path: src.join("a.txt"), size: 300 },
            SrcFile { zip_name: "media/b.jpg".into(), path: src.join("b.jpg"), size: 200 },
            SrcFile { zip_name: "program/c.bin".into(), path: src.join("c.bin"), size: 11 },
        ];
        // limit=300：卷 1 = a.txt(300)（下一个 b 放不下 → 新卷），卷 2 = b.jpg(200)+c.bin(11)
        let vols = pack_volumes(&srcs, &out, 300, "pagella-backup-test").unwrap();
        assert_eq!(vols.len(), 2);
        assert_eq!(vols[0].filename, "pagella-backup-test-p1-of-2.zip");
        assert_eq!(vols[0].files.len(), 1);
        assert_eq!(vols[1].files.len(), 2);
        for v in &vols {
            assert!(v.bytes > 0);
            assert!(v.path.exists());
            // 每卷都是可独立解压的合法 zip
            let f = File::open(&v.path).unwrap();
            let mut za = zip::ZipArchive::new(f).unwrap();
            assert_eq!(za.len(), v.files.len());
            for (name, size) in &v.files {
                let mut entry = za.by_name(name).unwrap();
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).unwrap();
                assert_eq!(buf.len() as u64, *size, "条目 {name} 解压后大小应等于原始大小");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
