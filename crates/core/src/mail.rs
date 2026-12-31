//! SMTP 发信（基于系统 `curl`，支持 SMTPS 隐式 TLS / STARTTLS / 明文）。
//!
//! 当前构建未链接 TLS 与 SMTP 库，因此通过 `curl -K <临时配置> --upload-file <临时邮件>`
//! 投递：凭据只写入 0600 临时配置文件（不出现在命令行参数里），发送结束即删除。
//! Linux（Ubuntu / Debian）与 Windows 10+ 均自带 curl。未配置 `mail.smtp_host` 时返回错误，
//! 由调用方决定回退方式（如找回密码直接显示重置链接）。

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;

use base64::Engine;
use tokio::process::Command;

use crate::config::MailConfig;
use crate::util::{now, random_hex};

/// 简单 RFC 2047 编码（非 ASCII 时整串 Base64）。
fn encode_word(s: &str) -> String {
    if s.is_ascii() && !s.contains(['\r', '\n']) {
        return s.to_string();
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(s.as_bytes());
    format!("=?UTF-8?B?{b64}?=")
}

/// 构造邮件头（From/To/Subject/Date/Message-ID/MIME-Version），并做发件人、收件人校验。
fn message_headers(from: &str, to: &str, subject: &str) -> Result<String, String> {
    let from = from.trim();
    let to = to.trim();
    if from.is_empty() || from.contains(['\r', '\n']) {
        return Err("发件人地址未配置或不合法（mail.from）".to_string());
    }
    if to.is_empty() || !to.contains('@') || to.contains(['\r', '\n', ' ', '\t']) {
        return Err("收件人邮箱不合法".to_string());
    }
    let subj = encode_word(&subject.replace(['\r', '\n'], " "));
    let domain = from.rsplit_once('@').map(|(_, d)| d.trim_matches('>')).unwrap_or("localhost");
    let domain = domain.trim_matches(|c| c == '>' || c == ' ').to_string();
    let msg_id = format!("<{}.{}@{}>", now(), random_hex(8), if domain.is_empty() { "localhost".into() } else { domain });
    // From 带显示名：`Name <addr>` 或裸地址。
    let from_hdr = if let Some((name, addr)) = from.rsplit_once('<') {
        let name = name.trim().trim_matches('"');
        let addr = addr.trim();
        if name.is_empty() {
            format!("<{addr}>")
        } else {
            format!("{} <{}>", encode_word(name), addr.trim_end_matches('>'))
        }
    } else {
        from.to_string()
    };
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(now(), 0)
        .unwrap_or_else(chrono::Utc::now);
    let date = dt.format("%a, %d %b %Y %H:%M:%S +0000").to_string();
    Ok(format!(
        "From: {from_hdr}\r\nTo: {to}\r\nSubject: {subj}\r\nDate: {date}\r\nMessage-ID: {msg_id}\r\nMIME-Version: 1.0\r\n"
    ))
}

/// 构造 RFC 5322 文本邮件（CRLF、UTF-8 Base64 正文）。
pub fn build_message(from: &str, to: &str, subject: &str, body: &str) -> Result<String, String> {
    let head = message_headers(from, to, subject)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(body.as_bytes());
    let mut wrapped = String::with_capacity(b64.len() + b64.len() / 76 + 16);
    let bytes = b64.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let end = (i + 76).min(bytes.len());
        wrapped.push_str(std::str::from_utf8(&bytes[i..end]).unwrap_or(""));
        wrapped.push_str("\r\n");
        i = end;
        if end == bytes.len() {
            break;
        }
    }
    Ok(format!(
        "{head}Content-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{wrapped}"
    ))
}

fn quote_conf(v: &str) -> String {
    let mut out = String::from("\"");
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' => {}
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// 生成 curl 配置文件内容；返回 `(配置文本, 额外命令行参数)`。
pub fn curl_config(cfg: &MailConfig, from_addr: &str, to: &str, msg_path: &str) -> Result<(String, Vec<String>), String> {
    curl_config_timeout(cfg, from_addr, to, msg_path, 20)
}

/// 同 [`curl_config`]，但可指定 curl `max-time`（秒）。带附件的邮件体积大、上传慢，需要更长的超时。
pub fn curl_config_timeout(
    cfg: &MailConfig,
    from_addr: &str,
    to: &str,
    msg_path: &str,
    max_time_secs: u64,
) -> Result<(String, Vec<String>), String> {
    let host = cfg.smtp_host.trim();
    if host.is_empty() {
        return Err("未配置 SMTP（config.mail.smtp_host）".to_string());
    }
    if host.contains(['\r', '\n', ' ', '\t', '/', '"']) {
        return Err("mail.smtp_host 不合法".to_string());
    }
    let port = if cfg.smtp_port == 0 { 465 } else { cfg.smtp_port };
    let mode = cfg.tls.trim().to_ascii_lowercase();
    let (scheme, extra_flag) = match mode.as_str() {
        "starttls" | "tls" => ("smtp", Some("--ssl-reqd")),
        "none" | "plain" | "insecure" => ("smtp", None),
        _ => ("smtps", None),
    };
    let mut conf = String::new();
    conf.push_str(&format!("url = {}\n", quote_conf(&format!("{scheme}://{host}:{port}"))));
    if !cfg.smtp_user.trim().is_empty() {
        let cred = format!("{}:{}", cfg.smtp_user.trim(), cfg.smtp_pass);
        conf.push_str(&format!("user = {}\n", quote_conf(&cred)));
    }
    conf.push_str(&format!("mail-from = {}\n", quote_conf(&format!("<{from_addr}>"))));
    conf.push_str(&format!("mail-rcpt = {}\n", quote_conf(&format!("<{to}>"))));
    conf.push_str(&format!("upload-file = {}\n", quote_conf(msg_path)));
    conf.push_str(&format!("silent\nshow-error\nmax-time = {max_time_secs}\n"));
    let _ = host;
    Ok((conf, extra_flag.map(|s| vec![s.to_string()]).unwrap_or_default()))
}

fn extract_addr(from: &str) -> String {
    let f = from.trim();
    if let Some((_, addr)) = f.rsplit_once('<') {
        addr.trim().trim_end_matches('>').trim().to_string()
    } else {
        f.to_string()
    }
}

/// 邮件附件：磁盘文件路径与收件人看到的文件名。
#[derive(Debug, Clone)]
pub struct Attachment {
    pub filename: String,
    pub path: PathBuf,
}

fn safe_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '\r' || c == '\n' || c == '"' || c == '\\' || c == '/' { '_' } else { c })
        .collect();
    let t = s.trim();
    if t.is_empty() {
        "attachment.bin".to_string()
    } else {
        t.to_string()
    }
}

fn io_err(what: &str, e: std::io::Error) -> String {
    format!("{what}：{e}")
}

fn write_b64_lines<W: Write>(w: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    let enc = base64::engine::general_purpose::STANDARD.encode(bytes);
    for chunk in enc.as_bytes().chunks(76) {
        w.write_all(chunk)?;
        w.write_all(b"\r\n")?;
    }
    Ok(())
}

fn stream_attachment<W: Write>(w: &mut W, path: &PathBuf) -> Result<u64, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取附件失败（{}）：{e}", path.display()))?;
    let mut buf = vec![0u8; 57 * 512]; // 57 字节源 → 76 列 base64 整行
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取附件失败（{}）：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        write_b64_lines(w, &buf[..n]).map_err(|e| io_err("写入邮件失败", e))?;
        total += n as u64;
    }
    Ok(total)
}

/// 流式写出带附件的 multipart/mixed 邮件到磁盘（正文 + 若干 base64 附件），返回附件总字节数。
///
/// 附件分块读、分块 base64，不把整封邮件读进内存，适合十几 MB 以上的备份分卷。
pub fn write_multipart_file(
    path: &std::path::Path,
    from_raw: &str,
    to: &str,
    subject: &str,
    body: &str,
    attachments: &[Attachment],
) -> Result<u64, String> {
    let head = message_headers(from_raw, to, subject)?;
    let boundary = format!("pagella-{}-{}", now(), random_hex(8));
    let file = std::fs::File::create(path).map_err(|e| format!("创建临时邮件文件失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    let mut w = std::io::BufWriter::new(file);
    write!(w, "{head}Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n").map_err(|e| io_err("写入邮件头失败", e))?;
    write!(
        w,
        "--{boundary}\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    )
    .map_err(|e| io_err("写入邮件正文失败", e))?;
    write_b64_lines(&mut w, body.as_bytes()).map_err(|e| io_err("写入邮件正文失败", e))?;
    let mut total = 0u64;
    for att in attachments {
        let name = safe_filename(&att.filename);
        let ct = if name.to_ascii_lowercase().ends_with(".zip") {
            "application/zip"
        } else {
            "application/octet-stream"
        };
        write!(
            w,
            "--{boundary}\r\nContent-Type: {ct}; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n"
        )
        .map_err(|e| io_err("写入附件头失败", e))?;
        total += stream_attachment(&mut w, &att.path)?;
        write!(w, "\r\n").map_err(|e| io_err("写入附件失败", e))?;
    }
    write!(w, "--{boundary}--\r\n").map_err(|e| io_err("写入邮件结尾失败", e))?;
    w.flush().map_err(|e| io_err("写入邮件失败", e))?;
    Ok(total)
}

fn write_private(path: &PathBuf, data: &[u8]) -> Result<(), String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).map_err(|e| format!("写入临时文件失败：{e}"))?;
    f.write_all(data).map_err(|e| format!("写入临时文件失败：{e}"))?;
    Ok(())
}

/// 发送纯文本邮件。`cfg.from` 为空时以 `smtp_user`（若像邮箱）作为发件人。
pub async fn send(cfg: &MailConfig, to: &str, subject: &str, body: &str) -> Result<(), String> {
    if cfg.smtp_host.trim().is_empty() {
        return Err("未配置 SMTP（config.mail.smtp_host）".to_string());
    }
    let from_raw = if cfg.from.trim().is_empty() {
        cfg.smtp_user.trim().to_string()
    } else {
        cfg.from.trim().to_string()
    };
    let from_addr = extract_addr(&from_raw);
    if !from_addr.contains('@') {
        return Err("发件人地址未配置（请在 config.mail.from 填写邮箱）".to_string());
    }
    if to.contains(['\r', '\n']) {
        return Err("收件人邮箱不合法".to_string());
    }
    let msg = build_message(&from_raw, to, subject, body)?;
    let dir = std::env::temp_dir();
    let tag = format!("pagella-mail-{}-{}", now(), random_hex(6));
    let msg_path = dir.join(format!("{tag}.eml"));
    let conf_path = dir.join(format!("{tag}.curl"));
    write_private(&msg_path, msg.as_bytes())?;
    let (conf, extra) = curl_config(cfg, &from_addr, to, &msg_path.to_string_lossy())?;
    write_private(&conf_path, conf.as_bytes())?;
    let mut cmd = Command::new("curl");
    cmd.kill_on_drop(true);
    cmd.arg("-sS").arg("-K").arg(&conf_path);
    for a in &extra {
        cmd.arg(a);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let res = tokio::time::timeout(std::time::Duration::from_secs(25), cmd.output()).await;
    let _ = std::fs::remove_file(&msg_path);
    let _ = std::fs::remove_file(&conf_path);
    match res {
        Err(_) => Err("SMTP 发送超时（25 秒）".to_string()),
        Ok(Err(e)) => Err(format!("未找到 curl 命令（SMTP 发信依赖系统 curl）：{e}")),
        Ok(Ok(out)) => {
            if out.status.success() {
                Ok(())
            } else {
                let err = String::from_utf8_lossy(&out.stderr);
                let msg: String = err.trim().chars().take(300).collect();
                Err(format!("SMTP 发送失败（curl 退出码 {:?}）：{msg}", out.status.code()))
            }
        }
    }
}

/// 发送带附件的邮件（multipart/mixed）。`max_time_secs` 是 curl 整体超时（秒），
/// 调用方可按附件体积放大；外层 tokio 超时在此基础上再留 15 秒余量。
pub async fn send_with_attachments(
    cfg: &MailConfig,
    to: &str,
    subject: &str,
    body: &str,
    attachments: &[Attachment],
    max_time_secs: u64,
) -> Result<(), String> {
    if cfg.smtp_host.trim().is_empty() {
        return Err("未配置 SMTP（config.mail.smtp_host）".to_string());
    }
    let from_raw = if cfg.from.trim().is_empty() {
        cfg.smtp_user.trim().to_string()
    } else {
        cfg.from.trim().to_string()
    };
    let from_addr = extract_addr(&from_raw);
    if !from_addr.contains('@') {
        return Err("发件人地址未配置（请在 config.mail.from 填写邮箱）".to_string());
    }
    if to.contains(['\r', '\n']) {
        return Err("收件人邮箱不合法".to_string());
    }
    let max_time_secs = max_time_secs.clamp(10, 1800);
    let dir = std::env::temp_dir();
    let tag = format!("pagella-mail-{}-{}", now(), random_hex(6));
    let msg_path = dir.join(format!("{tag}.eml"));
    let conf_path = dir.join(format!("{tag}.curl"));
    if let Err(e) = write_multipart_file(&msg_path, &from_raw, to, subject, body, attachments) {
        let _ = std::fs::remove_file(&msg_path);
        return Err(e);
    }
    let (conf, extra) = curl_config_timeout(cfg, &from_addr, to, &msg_path.to_string_lossy(), max_time_secs)?;
    write_private(&conf_path, conf.as_bytes())?;
    let mut cmd = Command::new("curl");
    cmd.kill_on_drop(true);
    cmd.arg("-sS").arg("-K").arg(&conf_path);
    for a in &extra {
        cmd.arg(a);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let res = tokio::time::timeout(std::time::Duration::from_secs(max_time_secs + 15), cmd.output()).await;
    let _ = std::fs::remove_file(&msg_path);
    let _ = std::fs::remove_file(&conf_path);
    match res {
        Err(_) => Err(format!("SMTP 发送超时（{} 秒）", max_time_secs + 15)),
        Ok(Err(e)) => Err(format!("未找到 curl 命令（SMTP 发信依赖系统 curl）：{e}")),
        Ok(Ok(out)) => {
            if out.status.success() {
                Ok(())
            } else {
                let err = String::from_utf8_lossy(&out.stderr);
                let msg: String = err.trim().chars().take(300).collect();
                Err(format!("SMTP 发送失败（curl 退出码 {:?}）：{msg}", out.status.code()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> MailConfig {
        MailConfig::default()
    }

    #[test]
    fn builds_message_and_config() {
        let m = build_message("Pagella <no-reply@example.com>", "u@example.com", "测试主题", "你好\r\n世界").unwrap();
        assert!(m.contains("Subject: =?UTF-8?B?"));
        assert!(m.contains("Content-Transfer-Encoding: base64"));
        assert!(m.contains("\r\n\r\n"));
        let mut c = cfg();
        c.smtp_host = "smtp.example.com".into();
        c.smtp_port = 465;
        c.smtp_user = "u".into();
        c.smtp_pass = "p\"w".into();
        let (conf, extra) = curl_config(&c, "no-reply@example.com", "a@b.c", "/tmp/x.eml").unwrap();
        assert!(conf.contains("url = \"smtps://smtp.example.com:465\""));
        assert!(conf.contains("user = \"u:p\\\"w\""));
        assert!(extra.is_empty());
        c.tls = "starttls".into();
        let (conf2, extra2) = curl_config(&c, "no-reply@example.com", "a@b.c", "/tmp/x.eml").unwrap();
        assert!(conf2.contains("url = \"smtp://smtp.example.com:465\""));
        assert_eq!(extra2, vec!["--ssl-reqd".to_string()]);
    }

    #[test]
    fn rejects_bad_addresses() {
        assert!(build_message("a@b.c", "bad\r\ncc: x", "s", "b").is_err());
        assert!(build_message("", "a@b.c", "s", "b").is_err());
    }

    #[test]
    fn multipart_message_with_attachment() {
        let dir = std::env::temp_dir().join(format!("pagella-mail-att-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let att = dir.join("part.zip");
        std::fs::write(&att, b"PK\x03\x04hello").unwrap();
        let out = dir.join("msg.eml");
        let n = write_multipart_file(
            &out,
            "Pagella <no-reply@example.com>",
            "u@example.com",
            "站点备份",
            "正文内容",
            &[Attachment { filename: "backup-p1-of-2.zip".into(), path: att.clone() }],
        )
        .unwrap();
        assert_eq!(n, 9);
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("Content-Type: multipart/mixed; boundary=\"pagella-"));
        assert!(text.contains("Content-Disposition: attachment; filename=\"backup-p1-of-2.zip\""));
        assert!(text.contains("Content-Type: application/zip; name=\"backup-p1-of-2.zip\""));
        assert!(text.contains("UEsDBGhlbGxv"), "附件应 base64 编码");
        assert!(text.contains("Content-Transfer-Encoding: base64"));
        assert!(text.trim_end().ends_with("--"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_in_curl_config() {
        let mut c = cfg();
        c.smtp_host = "smtp.example.com".into();
        let (conf, _) = curl_config_timeout(&c, "no-reply@example.com", "a@b.c", "/tmp/x.eml", 300).unwrap();
        assert!(conf.contains("max-time = 300"));
        let (conf2, _) = curl_config(&c, "no-reply@example.com", "a@b.c", "/tmp/x.eml").unwrap();
        assert!(conf2.contains("max-time = 20"));
    }
}
