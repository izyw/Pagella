use super::*;

/// root 执行 `install` 时把配置与数据文件交给 pagella 系统用户（裸机 systemd 场景）。
/// 解析失败或非 root（chown 返回 EPERM）时静默跳过。
#[cfg(unix)]
pub(crate) fn fix_owner_pagella(paths: &[PathBuf]) {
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
pub(crate) fn fix_owner_pagella(_paths: &[PathBuf]) {}

pub(crate) fn default_config_path() -> PathBuf {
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

pub(crate) fn resolve_config(arg: &Option<PathBuf>) -> PathBuf {
    arg.clone().unwrap_or_else(default_config_path)
}

/// 非阻塞日志 writer：每条事件格式化后的字节经有界 channel 交给独立 OS 线程写 stdout。
/// 队列满时直接丢弃该条日志（不阻塞、不等待），避免 stdout 重定向到慢磁盘/管道时拖住业务线程。
pub(crate) struct AsyncLogWriter {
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
pub(crate) struct AsyncLogMakeWriter {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for AsyncLogMakeWriter {
    type Writer = AsyncLogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        AsyncLogWriter { tx: self.tx.clone() }
    }
}

/// 日志队列容量（条）。每条访问日志约 100–300 字节，16384 条约几 MB 上限。
pub(crate) const LOG_QUEUE_CAP: usize = 16384;

pub(crate) fn init_tracing(cfg: &Config) {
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

pub(crate) fn prompt(label: &str, default: Option<&str>) -> Result<String> {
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

pub(crate) fn need(value: Option<String>, label: &str, default: Option<&str>, non_interactive: bool) -> Result<String> {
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

pub(crate) fn write_config(cfg: &Config, path: &Path) -> Result<()> {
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
