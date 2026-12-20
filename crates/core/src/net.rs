//! 基于系统 `curl` 的 HTTPS 请求与文件下载（当前构建未链接 TLS 库）。
//!
//! 设计取舍：不引入 rustls/native-tls，避免二进制膨胀与交叉编译的 OpenSSL 依赖；
//! `https://` 走系统 `curl`（Ubuntu / Debian / Windows 10+ 均自带或镜像内已装），
//! 明文 `http://` 仍由各调用方的内置客户端处理或同样交给 curl。
//! 超时、大小上限与状态码都在本模块统一约束，调用方不直接拼命令行。

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// 下载后的文件大小上限（字节）。
pub const DOWNLOAD_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// 普通请求响应体上限（字节）。
pub const REQUEST_MAX_BYTES: usize = 1024 * 1024;

/// 检查 curl 是否可用（返回版本串）。
pub async fn curl_version() -> Result<String, String> {
    let out = Command::new("curl")
        .arg("--version")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(10), out)
        .await
        .map_err(|_| "curl --version 超时（10 秒）".to_string())?
        .map_err(|e| format!("未找到 curl 命令（HTTPS/SMTP 依赖系统 curl）：{e}"))?;
    if !out.status.success() {
        return Err("curl --version 退出码非 0".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string())
}

fn valid_http_url(url: &str) -> Result<(), String> {
    let u = url.trim();
    if u.len() > 2048 {
        return Err("URL 过长（上限 2048 字节）".to_string());
    }
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return Err("URL 必须以 http:// 或 https:// 开头".to_string());
    }
    if u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL 不能包含空白或控制字符".to_string());
    }
    Ok(())
}

fn valid_header(k: &str, v: &str) -> Result<(), String> {
    if k.is_empty() || k.len() > 64 || !k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err(format!("请求头名称非法：{k}"));
    }
    if v.len() > 2048 || v.contains('\r') || v.contains('\n') {
        return Err(format!("请求头 {k} 的值非法"));
    }
    if matches!(
        k.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection"
    ) {
        return Err(format!("请求头 {k} 由客户端管理，不允许自定义"));
    }
    Ok(())
}

/// 发起一次 HTTP(S) 请求（不跟随重定向）。返回 `(状态码, 响应体)`。
/// `max_bytes` 上限默认 1MB；超出上限或非 2xx 也返回状态码供调用方判断（3xx 不在此报错）。
pub async fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<(u16, Vec<u8>), String> {
    request_inner(method, url, headers, body, timeout_secs, None).await
}

/// 同 [`request`]，但额外用 curl `--resolve host:port:ip` 把目标钉死为调用方已校验的 IP，
/// 避免 curl 再次解析域名（防 DNS rebinding）。`resolve` 条目形如 `example.com:443:93.184.216.34`
/// （IPv6 地址不带方括号）。原签名保持不变，内部调用方按需选用带 resolve 的版本。
pub async fn request_with_resolve(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_secs: u64,
    resolve: Option<&[String]>,
) -> Result<(u16, Vec<u8>), String> {
    request_inner(method, url, headers, body, timeout_secs, resolve).await
}

async fn request_inner(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_secs: u64,
    resolve: Option<&[String]>,
) -> Result<(u16, Vec<u8>), String> {
    valid_http_url(url)?;
    let m = method.to_ascii_uppercase();
    if !matches!(m.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
        return Err(format!("不支持的 HTTP 方法：{method}"));
    }
    for (k, v) in headers {
        valid_header(k, v)?;
    }
    let timeout = timeout_secs.clamp(1, 60);
    let mut cmd = Command::new("curl");
    cmd.arg("-sS")
        .arg("--max-time")
        .arg(timeout.to_string())
        .arg("--max-filesize")
        .arg(REQUEST_MAX_BYTES.to_string())
        .arg("-X")
        .arg(&m)
        .arg("-w")
        .arg("\n%{http_code}")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    if let Some(entries) = resolve {
        for r in entries {
            if !r.is_empty() {
                cmd.arg("--resolve").arg(r);
            }
        }
    }
    if let Some(b) = body {
        if b.len() > REQUEST_MAX_BYTES {
            return Err(format!("请求体超过上限 {REQUEST_MAX_BYTES} 字节"));
        }
        cmd.arg("--data-binary").arg("@-");
    } else if matches!(m.as_str(), "POST" | "PUT" | "PATCH") {
        cmd.arg("--data-binary").arg("@-");
    }
    cmd.arg("--").arg(url.trim());
    // stdin 已 take 交给写任务后，wait_with_output() 仍拥有 child；timeout 丢弃时
    // 靠 kill_on_drop 杀掉 curl，避免僵尸进程继续往对端发请求（审计 #5）。
    cmd.kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("启动 curl 失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let data = body.unwrap_or(&[]).to_vec();
        // 写入失败（如对端提前断开）不单独报错，最终以退出码与状态码为准。
        let _ = stdin.write_all(&data).await;
        let _ = stdin.shutdown().await;
    }
    let out = tokio::time::timeout(Duration::from_secs(timeout + 3), child.wait_with_output())
        .await
        .map_err(|_| "curl 执行超时".to_string())?
        .map_err(|e| format!("curl 执行失败：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: String = err.trim().chars().take(300).collect();
        return Err(format!("请求失败（curl 退出码 {:?}）：{msg}", out.status.code()));
    }
    if out.stdout.len() > REQUEST_MAX_BYTES + 64 {
        return Err(format!("响应体超过上限 {REQUEST_MAX_BYTES} 字节"));
    }
    let text = out.stdout;
    // 末尾 `\n<3 位状态码>` 是 -w 输出；响应体可能含任意字节，从尾部反查。
    let Some(nl) = text.iter().rposition(|b| *b == b'\n') else {
        return Err("无法解析响应状态码".to_string());
    };
    let code_str = String::from_utf8_lossy(&text[nl + 1..]);
    let status: u16 = code_str.trim().parse().map_err(|_| "无法解析响应状态码".to_string())?;
    let body_bytes = text[..nl].to_vec();
    if body_bytes.len() > REQUEST_MAX_BYTES {
        return Err(format!("响应体超过上限 {REQUEST_MAX_BYTES} 字节"));
    }
    Ok((status, body_bytes))
}

/// 下载 URL 到本地文件（跟随重定向，用于目录索引与扩展包下载）。
/// 返回文件字节数；超过 `max_bytes` 失败并删除半成品。
pub async fn download(url: &str, dest: &Path, max_bytes: u64, timeout_secs: u64) -> Result<u64, String> {
    valid_http_url(url)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建下载目录失败：{e}"))?;
    }
    let _ = std::fs::remove_file(dest);
    let timeout = timeout_secs.clamp(1, 120);
    let out = tokio::time::timeout(
        Duration::from_secs(timeout + 5),
        Command::new("curl")
            .arg("-fsSL")
            .kill_on_drop(true)
            .arg("--max-time")
            .arg(timeout.to_string())
            .arg("--max-filesize")
            .arg(max_bytes.to_string())
            .arg("-o")
            .arg(dest)
            .arg("--")
            .arg(url.trim())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| "下载超时".to_string())?
    .map_err(|e| format!("启动 curl 失败：{e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dest);
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: String = err.trim().chars().take(300).collect();
        return Err(format!("下载失败（curl 退出码 {:?}）：{msg}", out.status.code()));
    }
    let size = std::fs::metadata(dest).map_err(|e| format!("读取下载文件失败：{e}"))?.len();
    if size == 0 {
        let _ = std::fs::remove_file(dest);
        return Err("下载结果为空".to_string());
    }
    if size > max_bytes {
        let _ = std::fs::remove_file(dest);
        return Err(format!("下载文件超过上限 {max_bytes} 字节"));
    }
    Ok(size)
}

/// 用系统 `openssl` 验证文件签名（SHA-256；支持 RSA / ECDSA / Ed25519 公钥 PEM）。
pub async fn verify_signature_openssl(pubkey_pem: &Path, sig: &Path, data: &Path) -> Result<(), String> {
    let out = Command::new("openssl")
        .arg("dgst")
        .arg("-sha256")
        .arg("-verify")
        .arg(pubkey_pem)
        .arg("-signature")
        .arg(sig)
        .arg(data)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(15), out)
        .await
        .map_err(|_| "openssl 签名校验超时（15 秒）".to_string())?
        .map_err(|e| format!("未找到 openssl 命令（签名校验需要系统 openssl）：{e}"))?;
    if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("Verified OK") {
        Ok(())
    } else {
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Err(format!("签名校验失败：{}", msg.trim().chars().take(200).collect::<String>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_urls_and_headers() {
        assert!(valid_http_url("ftp://x").is_err());
        assert!(valid_http_url("https://a b").is_err());
        assert!(valid_header("X-Test", "ok").is_ok());
        assert!(valid_header("X-Test", "a\r\nb").is_err());
        assert!(valid_header("Host", "evil").is_err());
    }
}
