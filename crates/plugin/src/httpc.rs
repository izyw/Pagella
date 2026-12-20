//! 插件宿主内置的最小 HTTP/1.1 客户端（用于 `capability http` 的 http_get / http_post 回调）。
//!
//! 约束：
//! - 仅支持明文 `http://`；`https://` 经系统 curl（core::net 带 `--resolve` 钉 IP），仍不跟随 3xx；
//! - 不自动跟随 3xx 重定向（3xx 视为错误并返回状态码与 Location 提示）；
//! - 整个请求（连接 + 写入 + 读完响应）超时 `HTTP_TIMEOUT`（5 秒）；
//! - 原始响应上限 4MB、解出的响应体上限 `MAX_HTTP_BODY`（1MB）；
//! - 只发 `Connection: close`，支持 `Transfer-Encoding: chunked` 响应解码；
//! - 出站前统一经 [`crate::process::check_outbound_url`] 校验（白名单 + 私网封堵 + DNS 解析），
//!   并直连已校验 `SocketAddr` / curl `--resolve` 钉死 IP，禁止二次域名解析（防 DNS rebinding）；
//!   空名单时允许公网域名但拒绝私网/回环/链路本地/云元数据目标（显式把域名写入 `plugin.http_allow`
//!   可作本地开发例外）。

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// 单次 HTTP 回调的总超时。
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// 响应体上限（字节）。
pub const MAX_HTTP_BODY: usize = 1024 * 1024;
/// 原始响应（含响应头）上限（字节）。
const MAX_HTTP_RAW: usize = 4 * 1024 * 1024;

#[derive(Debug)]
struct ParsedUrl {
    host: String,
    port: u16,
    /// 主机头（含非默认端口 / IPv6 方括号原样）。
    host_header: String,
    /// 路径 + 查询串，至少为 "/"。
    path: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let u = url.trim();
    if u.len() > 2048 {
        return Err("capability http: URL 过长（上限 2048 字节）".to_string());
    }
    let lower = u.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err(
            "capability http: 宿主内置客户端仅支持明文 http://（当前构建未链接 TLS 库）；https:// 请在插件进程内自行请求（进程插件无沙箱，可用 Python/Node/PHP 自带 HTTPS）"
                .to_string(),
        );
    }
    let rest = if lower.starts_with("http://") {
        &u[7..]
    } else {
        return Err("capability http: URL 必须以 http:// 或 https:// 开头".to_string());
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("capability http: URL 缺少主机名".to_string());
    }
    if authority.contains('@') {
        return Err("capability http: URL 不允许包含用户名或密码".to_string());
    }
    let (host, port) = if let Some(after) = authority.strip_prefix('[') {
        let Some(end) = after.find(']') else {
            return Err("capability http: IPv6 地址格式错误".to_string());
        };
        let host = after[..end].to_string();
        let port = match after[end + 1..].strip_prefix(':') {
            Some(p) if !p.is_empty() => p.parse::<u16>().map_err(|_| "capability http: 端口非法".to_string())?,
            _ => 80,
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => (
                h.to_string(),
                p.parse::<u16>().map_err(|_| "capability http: 端口非法".to_string())?,
            ),
            _ => (authority.to_string(), 80),
        }
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("capability http: 主机名非法".to_string());
    }
    if port == 0 {
        return Err("capability http: 端口非法".to_string());
    }
    Ok(ParsedUrl {
        host,
        port,
        host_header: authority.to_string(),
        path,
    })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err("HTTP chunked 响应格式错误".to_string());
        };
        let size_line = std::str::from_utf8(&data[..pos]).map_err(|_| "HTTP chunked 响应格式错误".to_string())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| "HTTP chunked 长度非法".to_string())?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("HTTP chunked 响应不完整".to_string());
        }
        if out.len() + size > MAX_HTTP_BODY {
            return Err(format!("capability http: 响应体超过上限 {MAX_HTTP_BODY} 字节"));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

async fn request_inner(method: &str, url: &str, body: Option<&str>) -> Result<String, String> {
    let parsed = parse_http_url(url)?;
    // 统一出站校验：白名单 + 私网封堵 + DNS 解析；直连已校验 SocketAddr，禁止二次域名解析（防 rebinding）。
    // Host 头保持原 authority（parsed.host_header），仅连接目标改为已校验 IP。
    let target = crate::process::check_outbound_url(url).await?;
    if target.host != parsed.host.to_ascii_lowercase() || target.port != parsed.port {
        return Err("capability http: URL 校验结果与请求主机不一致".to_string());
    }
    let mut last_err: Option<String> = None;
    let mut stream = None;
    for addr in &target.addrs {
        match TcpStream::connect(*addr).await {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => {
                last_err = Some(format!(
                    "capability http: 连接 {}:{} 失败: {e}",
                    parsed.host, parsed.port
                ));
            }
        }
    }
    let mut stream = match stream {
        Some(s) => s,
        None => return Err(last_err.unwrap_or_else(|| "capability http: 无可用目标地址".to_string())),
    };
    let mut req = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Pagella-Plugin/1\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n",
        parsed.path, parsed.host_header
    );
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    if let Some(b) = body {
        bytes.extend_from_slice(b.as_bytes());
    }
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| format!("capability http: 发送请求失败: {e}"))?;
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| format!("capability http: 读取响应失败: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_HTTP_RAW {
            return Err("capability http: 响应过大（超过 4MB）".to_string());
        }
    }
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("capability http: 响应不是合法的 HTTP/1.x 报文".to_string());
    };
    let head = String::from_utf8_lossy(&raw[..sep]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("capability http: 无法解析状态行: {status_line}"))?;
    if !proto.starts_with("HTTP/") {
        return Err(format!("capability http: 无法解析状态行: {status_line}"));
    }
    let mut chunked = false;
    let mut location = String::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k == "location" {
                location = v.to_string();
            }
        }
    }
    let body_raw = &raw[sep + 4..];
    let body_bytes = if chunked {
        decode_chunked(body_raw)?
    } else {
        if body_raw.len() > MAX_HTTP_BODY {
            return Err(format!("capability http: 响应体超过上限 {MAX_HTTP_BODY} 字节"));
        }
        body_raw.to_vec()
    };
    if (200..300).contains(&status) {
        return Ok(String::from_utf8_lossy(&body_bytes).to_string());
    }
    let snippet: String = String::from_utf8_lossy(&body_bytes).chars().take(200).collect();
    let loc_hint = if (300..400).contains(&status) && !location.is_empty() {
        format!("（Location: {location}；不自动跟随重定向）")
    } else {
        String::new()
    };
    Err(format!("capability http: HTTP {status}{loc_hint} {snippet}").trim().to_string())
}

/// 发起一次 HTTP 请求（`GET` / `POST`），返回 2xx 响应体文本。
pub async fn request(method: &str, url: &str, body: Option<&str>) -> Result<String, String> {
    let u = url.trim();
    if u.to_ascii_lowercase().starts_with("https://") {
        // 0.8.1：HTTPS 交给系统 curl（core::net）；仍不跟随 3xx。
        // 出站校验：先 check_outbound_url（白名单 + 私网封堵 + DNS 解析），再用 --resolve 把
        // curl 钉死到已校验 IP（禁止 curl 二次解析，防 DNS rebinding）。校验在拼 curl 前完成，
        // 因此私网域名解析结果在到达 curl 前即被拒绝。
        let target = crate::process::check_outbound_url(u).await?;
        let resolves = crate::process::resolve_entries(&target);
        let (status, body) = pagella_core::net::request_with_resolve(
            method,
            u,
            &[],
            body.as_deref().map(str::as_bytes),
            (HTTP_TIMEOUT.as_secs()).max(1),
            resolves.as_deref(),
        )
        .await?;
        if (300..400).contains(&status) {
            return Err(format!("capability http: 不跟随重定向（HTTP {status}）；请在插件内自行处理或改用最终地址"));
        }
        if status >= 400 {
            return Err(format!("capability http: 远端返回 HTTP {status}"));
        }
        if body.len() > MAX_HTTP_BODY {
            return Err(format!("capability http: 响应体超过上限 {MAX_HTTP_BODY} 字节"));
        }
        return Ok(String::from_utf8_lossy(&body).to_string());
    }

    match tokio::time::timeout(HTTP_TIMEOUT, request_inner(method, url, body)).await {
        Ok(r) => r,
        Err(_) => Err(format!("capability http: 请求超时（{}ms）", HTTP_TIMEOUT.as_millis())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parsing_rules() {
        let p = parse_http_url("http://example.com").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.path.as_str(), p.host_header.as_str()), ("example.com", 80, "/", "example.com"));
        let p = parse_http_url("http://example.com:8080/a/b?x=1").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.path.as_str()), ("example.com", 8080, "/a/b?x=1"));
        let p = parse_http_url("http://[::1]:9000/x").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.host_header.as_str()), ("::1", 9000, "[::1]:9000"));
        assert!(parse_http_url("https://example.com").unwrap_err().contains("仅支持明文 http://"));
        assert!(parse_http_url("ftp://example.com").is_err());
        assert!(parse_http_url("http://user:pw@example.com").is_err());
        assert!(parse_http_url("http://example.com:0").is_err());
        assert!(parse_http_url("http://").is_err());
    }

    #[test]
    fn chunked_decode() {
        let data = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data).unwrap(), b"Wikipedia");
        assert!(decode_chunked(b"zz\r\n").is_err());
    }
}
