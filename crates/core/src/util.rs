//! 工具：时间/时区（§17）、口令（§18.1）、TOTP（§18.2）、Cookie 签名、zip 安全解压（§18.9）、路径安全。

use anyhow::{anyhow, bail, Context, Result};
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use chrono::{NaiveDate, SecondsFormat, TimeZone};
use chrono_tz::Tz;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

type HmacSha256 = Hmac<Sha256>;
type HmacSha1 = Hmac<sha1::Sha1>;

pub fn now() -> i64 {
    // 0.8.1：直接取 Unix 秒（不经过 chrono 的日期/时区换算）；热路径每请求多次调用。
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    mac.update(msg);
    hex::encode(mac.finalize().into_bytes())
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf
}

pub fn random_hex(nbytes: usize) -> String {
    hex::encode(random_bytes(nbytes))
}

/// Cookie 签名：`value.hex(hmac(secret, value))`；服务端只存 `sha256(sid)` 的 hex。
pub fn sign_cookie(secret: &str, value: &str) -> String {
    let mac = hmac_sha256_hex(secret.as_bytes(), value.as_bytes());
    format!("{}.{}", value, mac)
}

pub fn verify_cookie(secret: &str, signed: &str) -> Option<String> {
    let (value, mac) = signed.rsplit_once('.')?;
    let expect = hmac_sha256_hex(secret.as_bytes(), value.as_bytes());
    if constant_time_eq(mac.as_bytes(), expect.as_bytes()) {
        Some(value.to_string())
    } else {
        None
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// slug：`[a-z0-9-]{1,64}`（中文标题走 `post-{id}` 兜底）。
pub fn slugify_ascii(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if (c == '-' || c == ' ' || c == '_' || c == '.') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    trimmed.chars().take(64).collect::<String>().trim_end_matches('-').to_string()
}

/// 标题锚点：保留 Unicode 字母数字，空格与标点折叠为 `-`。
pub fn slugify_anchor(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// IP 前缀：IPv4 取前两段，IPv6 取前四组；不存完整 IP（§18.16）。
pub fn ip_prefix(ip: &str) -> String {
    let ip = ip.trim();
    if ip.contains(':') {
        let mut out = String::with_capacity(ip.len().min(40));
        let mut n = 0;
        for part in ip.split(':').filter(|s| !s.is_empty()) {
            if n > 0 {
                out.push(':');
            }
            out.push_str(part);
            n += 1;
            if n >= 4 {
                break;
            }
        }
        out
    } else {
        // 0.8.1：常见 IPv4 直接拼接前两段，不再 split+collect+join 分配 Vec。
        let mut it = ip.split('.');
        match (it.next(), it.next()) {
            (Some(a), Some(b)) => {
                let mut out = String::with_capacity(a.len() + 1 + b.len());
                out.push_str(a);
                out.push('.');
                out.push_str(b);
                out
            }
            (Some(a), None) => a.to_string(),
            _ => String::new(),
        }
    }
}

pub fn tz_parse(name: &str) -> Result<Tz> {
    name.parse::<Tz>().map_err(|_| anyhow!("非法时区：{name}（需要 IANA 名称，如 Asia/Shanghai）"))
}

pub fn fmt_local(ts: i64, tz: Tz, fmt: &str) -> String {
    tz.timestamp_opt(ts, 0).single().map(|d| d.format(fmt).to_string()).unwrap_or_default()
}

/// RSS 2.0 `<pubDate>`：RFC 2822 带真实偏移。
pub fn fmt_rss(ts: i64, tz: Tz) -> String {
    tz.timestamp_opt(ts, 0).single().map(|d| d.to_rfc2822()).unwrap_or_default()
}

/// Atom / sitemap：RFC 3339 带偏移。
pub fn fmt_rfc3339(ts: i64, tz: Tz) -> String {
    tz.timestamp_opt(ts, 0)
        .single()
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, false))
        .unwrap_or_default()
}

fn local_midnight_ts(year: i32, month: u32, day: u32, tz: Tz) -> Option<i64> {
    let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(0, 0, 0)?;
    tz.from_local_datetime(&naive).earliest().map(|d| d.timestamp())
}

/// `[start_utc, end_utc)` 按月（站点时区）归组，禁止按 UTC 归组（§17.4）。
pub fn month_bounds(year: i32, month: u32, tz: Tz) -> Option<(i64, i64)> {
    let start = local_midnight_ts(year, month, 1, tz)?;
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let end = local_midnight_ts(ny, nm, 1, tz)?;
    Some((start, end))
}

pub fn year_bounds(year: i32, tz: Tz) -> Option<(i64, i64)> {
    let start = local_midnight_ts(year, 1, 1, tz)?;
    let end = local_midnight_ts(year + 1, 1, 1, tz)?;
    Some((start, end))
}

/// 多字节安全的截断（按字符）。
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---------- 口令 ----------

pub fn password_hash(pw: &str, memory_kib: u32, iterations: u32, parallelism: u32) -> Result<String> {
    let params = Params::new(memory_kib, iterations, parallelism, None).map_err(|e| anyhow!("argon2 参数非法: {e}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);
    let hash = argon.hash_password(pw.as_bytes(), &salt).map_err(|e| anyhow!("口令哈希失败: {e}"))?;
    Ok(hash.to_string())
}

pub fn password_verify(hash: &str, pw: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default().verify_password(pw.as_bytes(), &parsed).is_ok(),
        Err(_) => false,
    }
}

const WEAK_PASSWORDS: &str = include_str!("weak-passwords.txt");

pub fn password_is_weak(pw: &str) -> bool {
    if pw.chars().count() < 10 {
        return true;
    }
    let lower = pw.to_ascii_lowercase();
    let trimmed = lower.trim();
    WEAK_PASSWORDS.lines().any(|l| {
        let l = l.trim();
        !l.is_empty() && !l.starts_with('#') && l.eq_ignore_ascii_case(trimmed)
    })
}

// ---------- TOTP（RFC 6238：SHA-1 / 6 位 / 30 秒 / ±1 步） ----------

const B32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut i, mut buffer, mut bits) = (0usize, 0u32, 0u32);
    while i < data.len() {
        buffer = (buffer << 8) | data[i] as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32_ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
        i += 1;
    }
    if bits > 0 {
        out.push(B32_ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for ch in input.chars() {
        if ch == ' ' || ch == '=' || ch == '-' {
            continue;
        }
        let c = ch.to_ascii_uppercase() as char;
        let idx = B32_ALPHABET.iter().position(|&b| b as char == c)?;
        buffer = (buffer << 5) | idx as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

pub fn totp_new_secret() -> String {
    base32_encode(&random_bytes(20))
}

fn totp_code(secret: &[u8], counter: u64) -> Option<String> {
    let mut mac = HmacSha1::new_from_slice(secret).ok()?;
    mac.update(&counter.to_be_bytes());
    let res = mac.finalize().into_bytes();
    let off = (res[19] & 0x0f) as usize;
    let bin = (((res[off] & 0x7f) as u32) << 24)
        | ((res[off + 1] as u32) << 16)
        | ((res[off + 2] as u32) << 8)
        | (res[off + 3] as u32);
    Some(format!("{:06}", bin % 1_000_000))
}

pub fn totp_verify(secret_b32: &str, code: &str, ts: i64) -> bool {
    let Some(secret) = base32_decode(secret_b32) else { return false };
    let code = code.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let step = ts.div_euclid(30);
    for d in [-1i64, 0, 1] {
        let c = (step + d).max(0) as u64;
        if totp_code(&secret, c).as_deref() == Some(code) {
            return true;
        }
    }
    false
}

pub fn totp_otpauth_url(secret_b32: &str, issuer: &str, account: &str) -> String {
    let iss = issuer.replace(' ', "%20");
    let acc = account.replace('@', "%40");
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits=6&period=30",
        iss, acc, secret_b32, iss
    )
}

// ---------- 路径与 zip 安全（§18.7 / §18.9） ----------

/// 在 base 下拼相对路径，拒绝绝对路径、`..`、反斜杠。
pub fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') {
        return None;
    }
    let mut out = base.to_path_buf();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

/// zip 上传安全校验（§18.9）：输入 ≤ 20MB、条目 ≤ 2000、单文件 ≤ 5MB、拒符号链接、拒 `..`/绝对路径、解压后总大小 ≤ 40MB。
pub fn extract_zip_safe(bytes: &[u8], dest: &Path) -> Result<()> {
    if bytes.len() > 20 * 1024 * 1024 {
        bail!("zip 超过 20MB 上限");
    }
    let reader = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(reader).context("zip 解析失败")?;
    if zip.len() > 2000 {
        bail!("zip 条目数超过 2000");
    }
    std::fs::create_dir_all(dest)?;
    let dest_canon = dest.canonicalize()?;
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).context("读取 zip 条目失败")?;
        let name = f.name().context("zip 条目名无效")?.into_owned();
        if let Some(mode) = f.unix_mode() {
            if mode & 0o170000 == 0o120000 {
                bail!("zip 含符号链接条目：{name}");
            }
        }
        if name.starts_with('/') || name.contains('\\') || name.split('/').any(|s| s == "..") {
            bail!("zip 非法路径：{name}");
        }
        let Some(rel) = f.enclosed_name() else { bail!("zip 非法路径：{name}") };
        let out = dest_canon.join(&rel);
        if !out.starts_with(&dest_canon) {
            bail!("zip 路径穿越：{name}");
        }
        if f.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        if f.size() > 5 * 1024 * 1024 {
            bail!("zip 单文件超过 5MB：{name}");
        }
        total += f.size();
        if total > 40 * 1024 * 1024 {
            bail!("zip 解压后总大小超限");
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut buf = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut buf).context("解压 zip 条目失败")?;
        if buf.len() as u64 > 5 * 1024 * 1024 {
            bail!("zip 条目大小异常：{name}");
        }
        std::fs::write(&out, &buf)?;
    }
    Ok(())
}
