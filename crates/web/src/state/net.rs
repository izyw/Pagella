use super::*;

/// 由会话 cookie 值计算库内主键。
pub fn session_id_hash(sid: &str) -> String {
    pagella_core::util::sha256_hex(sid.as_bytes())
}

/// 读取请求的客户端 IP（仅用于生成 ip_prefix；信任代理时取 X-Forwarded-For 第一段）。
/// 0.8.1：全程借用请求头字符串，仅在最后生成一次前缀（搜索/评论热路径每请求少 2 次字符串分配）。
///
/// 审计 #6 白名单：`peer` 为连接对端 IP 字符串（由路由层从 `ConnectInfo<SocketAddr>` 注入
/// 请求扩展后透传）。规则：`trust_proxy=false` 不读转发头；名单非空时仅当对端命中名单才读；
/// 名单为空且 `trust_proxy=true` 时保持旧行为（无条件信任，启动时已 warn，见 config validate）。
/// 名单项支持精确 IP 与 CIDR（`127.0.0.0/8`、`::1`；IPv4 映射 IPv6 归一后比较）。
/// 对端未知（extensions 无 ConnectInfo，如测试构造的请求）时名单非空按不信任处理。
pub fn client_ip_prefix(st: &AppState, headers: &axum::http::HeaderMap, peer: Option<&str>) -> String {
    let mut raw: &str = "";
    if st.cfg.server.trust_proxy && peer_in_trusted_proxies(&st.cfg.server.trusted_proxies, peer) {
        if let Some(s) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            raw = s;
        } else if let Some(s) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            raw = s;
        }
    }
    if raw.is_empty() {
        "0.0.0".to_string()
    } else {
        pagella_core::util::ip_prefix(raw)
    }
}

/// 对端 IP 是否在可信代理名单内：名单为空返回 true（旧行为兼容，见 client_ip_prefix 说明）；
/// 非空时逐项匹配（精确 IP 或 CIDR）。解析失败的名单项跳过（不放行）。
pub(crate) fn peer_in_trusted_proxies(list: &[String], peer: Option<&str>) -> bool {
    if list.is_empty() {
        return true;
    }
    let Some(peer) = peer else { return false };
    let Some(peer_ip) = parse_ip(peer) else { return false };
    list.iter().any(|e| ip_in_entry(peer_ip, e.trim()))
}

pub(crate) fn parse_ip(s: &str) -> Option<std::net::IpAddr> {
    let s = s.trim().trim_start_matches('[').trim_end_matches(']');
    match s.parse::<std::net::IpAddr>() {
        Ok(ip) => Some(normalize_ip(ip)),
        Err(_) => s
            .rsplit_once(':')
            .and_then(|(host, _port)| host.parse::<std::net::IpAddr>().ok())
            .map(normalize_ip),
    }
}

pub(crate) fn normalize_ip(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

pub(crate) fn ip_in_entry(peer: std::net::IpAddr, entry: &str) -> bool {
    if entry.is_empty() {
        return false;
    }
    let Some((net_s, prefix_s)) = entry.split_once('/') else {
        return parse_ip(entry) == Some(peer);
    };
    let Ok(prefix): Result<u32, _> = prefix_s.trim().parse() else { return false };
    let Some(net) = parse_ip(net_s) else { return false };
    match (peer, net) {
        (std::net::IpAddr::V4(p), std::net::IpAddr::V4(n)) => {
            if prefix > 32 {
                return false;
            }
            let mask: u32 = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            (u32::from(p) & mask) == (u32::from(n) & mask)
        }
        (std::net::IpAddr::V6(p), std::net::IpAddr::V6(n)) => {
            if prefix > 128 {
                return false;
            }
            let mask: u128 = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
            (u128::from(p) & mask) == (u128::from(n) & mask)
        }
        _ => false,
    }
}

/// 从请求扩展里取连接对端 IP 字符串（serve 时 axum 注入 ConnectInfo；测试请求无此扩展时为 None）。
pub fn peer_ip_of(req: &Request) -> Option<String> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}

/// 请求扩展版：调用方已把 Request 拆成 parts 时用（parts.extensions 与 req.extensions 同源）。
pub fn peer_ip_of_parts(parts: &axum::http::request::Parts) -> Option<String> {
    parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}
