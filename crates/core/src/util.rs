//! 工具：时间/时区（§17）、口令（§18.1）、TOTP（§18.2）、Cookie 签名、原子文件写（§18.10）、zip 安全解压（§18.9）、路径安全。

use anyhow::{anyhow, bail, Context, Result};
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use chrono::{NaiveDate, SecondsFormat, TimeZone};
use chrono_tz::Tz;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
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
        let c = ch.to_ascii_uppercase();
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

/// TOTP 校验并返回命中的时间步（30 秒步进的计数器值）。无命中返回 `None`。
/// 防重放靠调用方把返回的 step 与库内 `totp_last_step` 做原子比较（见 repo::totp_claim_step）。
pub fn totp_verify_step(secret: &[u8], code: &str, ts: i64) -> Option<i64> {
    let code = code.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let step = ts.div_euclid(30);
    for d in [-1i64, 0, 1] {
        let c = step + d;
        if c < 0 {
            continue;
        }
        if totp_code(secret, c as u64).as_deref() == Some(code) {
            return Some(c);
        }
    }
    None
}

pub fn totp_verify(secret_b32: &str, code: &str, ts: i64) -> bool {
    let Some(secret) = base32_decode(secret_b32) else { return false };
    totp_verify_step(&secret, code, ts).is_some()
}

// ---------- TOTP secret 加密存储（审计 #6） ----------
//
// 库内 `users.totp_secret` 不再存 base32 明文，格式为 `v1:<nonce_hex>:<ct_hex>:<tag_hex>`：
// - 主密钥 = `config.security.secret_key`（HKDF 式派生：enc/mac 两把子密钥各由一次
//   HMAC-SHA256(master, 固定标签) 得到，互不相关）；
// - 密钥流 = HMAC-SHA256(enc_key, nonce ‖ counter_be64) 逐块生成后与明文 XOR（流密码）；
// - tag = HMAC-SHA256(mac_key, "pagella-totp-tag-v1" ‖ nonce ‖ ct)，解密时恒定时间比对，防篡改。
// 强度边界：这是 encrypt-then-MAC 构造，机密性等价于 HMAC 流密码 + 128 位随机 nonce、
// 完整性等价于 256 位 MAC，与 AES-GCM / ChaCha20-Poly1305 同级（均为 AEAD 语义）；
// 现有依赖里没有 aes-gcm/chacha20poly1305（已核 Cargo.lock 无对应 crate），
// 故不新增重依赖，用已有 sha2/hmac 自研。nonce 每次加密随机生成，明文仅 20 字节密钥，
// 块数恒为 1，性能与长度都无虑。主密钥轮换不在范围（轮换后旧 v1 数据无法解密，
// 需先用旧密钥批量重加密——与会话签名密钥同生命周期）。
// 兼容窗口：无 `v1:` 前缀的旧明文仍可读（`totp_secret_decrypt` 原样返回），
// 新写入一律走 v1；登录验证成功时惰性升级（见 admin 两步验证路径）。

const TOTP_STORE_PREFIX: &str = "v1:";

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().to_vec()
}

fn totp_store_keys(master: &[u8]) -> (Vec<u8>, Vec<u8>) {
    (
        hmac_sha256(master, &[b"pagella-totp-enc-v1"]),
        hmac_sha256(master, &[b"pagella-totp-mac-v1"]),
    )
}

fn totp_store_xor(key: &[u8], nonce: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter: u64 = 0;
    let mut done = 0usize;
    while done < data.len() {
        let block = hmac_sha256(key, &[nonce, &counter.to_be_bytes()]);
        let take = (data.len() - done).min(block.len());
        out.extend(data[done..done + take].iter().zip(&block[..take]).map(|(a, b)| a ^ b));
        done += take;
        counter += 1;
    }
    out
}

fn totp_store_tag(mac_key: &[u8], nonce: &[u8], ct: &[u8]) -> Vec<u8> {
    hmac_sha256(mac_key, &[b"pagella-totp-tag-v1", nonce, ct])
}

/// 把 TOTP secret（base32 明文）加密成库内存储格式。`master` = secret_key 文本字节。
pub fn totp_secret_encrypt(master: &[u8], plain_b32: &str) -> String {
    let (enc_key, mac_key) = totp_store_keys(master);
    let nonce = random_bytes(16);
    let ct = totp_store_xor(&enc_key, &nonce, plain_b32.as_bytes());
    let tag = totp_store_tag(&mac_key, &nonce, &ct);
    format!(
        "{TOTP_STORE_PREFIX}{}:{}:{}",
        hex::encode(&nonce),
        hex::encode(&ct),
        hex::encode(&tag)
    )
}

/// 解密库内存储值：`v1:` 前缀走新格式（tag 校验失败返回 `None`），无前缀按旧明文原样返回。
pub fn totp_secret_decrypt(master: &[u8], stored: &str) -> Option<String> {
    let Some(rest) = stored.strip_prefix(TOTP_STORE_PREFIX) else {
        return Some(stored.to_string());
    };
    let mut it = rest.split(':');
    let nonce = hex::decode(it.next()?).ok()?;
    let ct = hex::decode(it.next()?).ok()?;
    let tag = hex::decode(it.next()?).ok()?;
    if it.next().is_some() || nonce.is_empty() || tag.len() != 32 {
        return None;
    }
    let (enc_key, mac_key) = totp_store_keys(master);
    if !constant_time_eq(&tag, &totp_store_tag(&mac_key, &nonce, &ct)) {
        return None;
    }
    let plain = totp_store_xor(&enc_key, &nonce, &ct);
    String::from_utf8(plain).ok()
}

/// 库内值是否还是旧明文格式（需要惰性升级）。
pub fn totp_secret_needs_upgrade(stored: &str) -> bool {
    !stored.starts_with(TOTP_STORE_PREFIX)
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

// ---------- 原子文件写 + fsync（审计 #4 / §18.10） ----------
//
// 杜绝「直写截断」：进程在写到一半被 kill / 断电时，原文件要么完整保留旧版，
// 要么完整换成新版，不会出现半截文件。流程：同目录唯一 tmp → write_all →
// 文件 sync_all → （可选 chmod）→ rename → 父目录 sync_all。

/// 进程内单调序号：与 pid + 纳秒 + 随机后缀拼 tmp 名，保证并发/多进程下不撞名。
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn tmp_path_for(path: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("f");
    path.with_file_name(format!(
        ".{stem}.tmp-{}-{nanos}-{seq}-{}",
        std::process::id(),
        random_hex(4)
    ))
}

/// 父目录 fsync：让 rename 本身落盘（只断电丢 rename 的窗口）。目录打开在某些
/// 平台（如 Windows）不被支持，其失败按平台差异忽略；普通文件 sync 失败则报错。
fn sync_parent_dir(path: &Path) {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return;
    };
    if let Ok(dir) = std::fs::OpenOptions::new().read(true).open(parent) {
        let _ = dir.sync_all();
    }
}

fn atomic_write_impl(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建父目录失败：{}", parent.display()))?;
        }
    }
    #[cfg(not(unix))]
    let _ = mode;

    // O_EXCL 创建 tmp：与并发写者绝不共写同一 tmp（撞名时换新名重试）。
    let mut attempts = 0;
    let (tmp, mut file) = loop {
        attempts += 1;
        let candidate = tmp_path_for(path);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(m);
        }
        match opts.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 8 => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("创建临时文件失败：{}", candidate.display()));
            }
        }
    };
    let write_res: Result<()> = (|| {
        file.write_all(bytes)
            .with_context(|| format!("写入临时文件失败：{}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("同步临时文件失败：{}", tmp.display()))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // 权限在 rename 前定死（配置写 0640）：新文件自第一刻起就不是默认宽松权限；
    // 先写后 chmod 的窗口期不存在。chmod 失败必须报错并清 tmp，不留半成品。
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m)) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("设置临时文件权限失败：{}", tmp.display()));
        }
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("原子替换失败：{} → {}", tmp.display(), path.display()));
    }
    sync_parent_dir(path);
    Ok(())
}

/// 原子写：内容先落同目录唯一 tmp 并 fsync，rename 后再 fsync 父目录。
/// 任一步失败都清掉 tmp 并报错，原文件保持原样（不存在时不产生残缺文件）。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_impl(path, bytes, None)
}

/// 带权限的原子写（unix）：tmp 以 `mode` 创建、rename 前再 chmod 定死，
/// 供含密钥配置等敏感文件使用——文件在被任何人看见之前权限就已正确。
pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    atomic_write_impl(path, bytes, Some(mode))
}

// ---------- 迁移文件锁（审计 #4） ----------
//
// 为什么不用 flock(2)：core 当前没有 libc 依赖（libc 只在 Cargo.lock 里作传递依赖），
// 直接 FFI 声明 extern "C" flock 并不难，但跨平台/符号风险高于收益；改用
// 「O_EXCL 占位文件 + 持有者 pid + Drop 删除」的纯 std 实现，Unix/Windows 通用。
// 代价与风险须明示：
// - 进程被 kill -9 / 断电时占位文件来不及删，锁会「粘」住——下一次迁移会被误拒；
//   此时按报错提示人工删除 var/.migrate.lock 即可（锁文件内写了 pid/时间便于定位）。
// - 过期回收不在本工具职责内：不自动删陈旧锁，避免把真实在跑的迁移误放行。
// - 锁语义是「同一台机器、同一文件系统上的协作式互斥」，足够挡住误启两个 serve /
//   serve 与 migrate 同时跑；它不是对恶意进程的授权边界。

/// 迁移锁句柄：持有期间锁文件存在，Drop 时删除（进程正常退出路径）。
pub struct MigrateLock {
    path: PathBuf,
}

impl MigrateLock {
    /// 锁文件路径（供调用方报错/诊断展示）。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MigrateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 拿迁移锁：`<data_dir>/.migrate.lock` 以 O_EXCL 创建并写入 pid/时间。
/// 已被占用时报错（消息里带持有者信息），调用方应中止迁移。
pub fn acquire_migrate_lock(data_dir: &Path) -> Result<MigrateLock> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("创建数据目录失败：{}", data_dir.display()))?;
    let path = data_dir.join(".migrate.lock");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    match opts.open(&path) {
        Ok(mut f) => {
            let _ = writeln!(f, "pid={} ts={}", std::process::id(), now());
            let _ = f.sync_all();
            Ok(MigrateLock { path })
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let holder = std::fs::read_to_string(&path)
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let holder_hint = if holder.is_empty() {
                String::new()
            } else {
                format!("（持有者：{holder}）")
            };
            bail!(
                "已有迁移在跑，拒绝并发迁移：{holder_hint}；锁文件 {}。若确认无迁移进程，请删除该文件后重试",
                path.display()
            )
        }
        Err(e) => Err(e).with_context(|| format!("创建迁移锁失败：{}", path.display())),
    }
}

// ---------- 单元测试 ----------

#[cfg(test)]
mod atomic_tests {
    use super::*;

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pagella-util-test-{tag}-{}-{}",
            std::process::id(),
            random_hex(4)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.contains(".tmp-") {
                    out.push(name);
                }
            }
        }
        out
    }

    #[test]
    fn atomic_write_content_roundtrip_and_overwrite() {
        let dir = test_dir("roundtrip");
        let path = dir.join("hello.txt");
        atomic_write(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        atomic_write(&path, b"second-longer-content").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second-longer-content");
        assert!(leftovers(&dir).is_empty(), "残留 tmp：{:?}", leftovers(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_creates_parent_dirs() {
        let dir = test_dir("parents");
        let path = dir.join("a/b/c/deep.txt");
        atomic_write(&path, b"deep").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"deep");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_with_mode_sets_permissions() {
        let dir = test_dir("mode");
        let path = dir.join("secret.toml");
        atomic_write_with_mode(&path, b"secret", 0o640).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let got_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(got_mode, 0o640, "权限应为 0640，实际 {got_mode:o}");
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        // 覆盖写仍保持 0640（临时文件以目标权限创建）
        atomic_write_with_mode(&path, b"secret2", 0o640).unwrap();
        let got_mode2 = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(got_mode2, 0o640);
        assert!(leftovers(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_error_when_parent_is_file() {
        // 父路径被普通文件占据时必须报错，而不是静默成功/留半截文件。
        let dir = test_dir("errparent");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("child.txt");
        assert!(atomic_write(&path, b"data").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn acquire_migrate_lock_second_acquire_fails_and_drop_releases() {
        let dir = test_dir("migrate-lock");
        let lock = acquire_migrate_lock(&dir).expect("首次获取迁移锁应成功");
        assert!(lock.path().exists());
        // 同进程二次获取也应失败（O_EXCL 语义与进程无关）——对应「两个进程同时迁移」。
        let err = acquire_migrate_lock(&dir)
            .err()
            .expect("锁被占用时二次获取必须失败");
        let msg = format!("{err:#}");
        assert!(msg.contains("已有迁移在跑"), "错误信息应提示已有迁移在跑：{msg}");
        assert!(msg.contains(&format!("pid={}", std::process::id())), "应带持有者 pid：{msg}");
        drop(lock);
        assert!(!lock_path_exists(&dir), "Drop 后锁文件应删除");
        // 释放后可再次获取
        let lock2 = acquire_migrate_lock(&dir).expect("释放后应可再次获取");
        drop(lock2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn lock_path_exists(dir: &Path) -> bool {
        dir.join(".migrate.lock").exists()
    }
}

// ---------- TOTP 加固单元测试（审计 #6） ----------

#[cfg(test)]
mod totp_hardening_tests {
    use super::*;

    #[test]
    fn totp_encrypt_roundtrip_and_tamper() {
        let master = b"test-master-key-0123456789abcdef";
        let plain = totp_new_secret();
        let enc = totp_secret_encrypt(master, &plain);
        assert!(enc.starts_with("v1:"), "应写新格式：{enc}");
        assert!(!enc.contains(&plain), "密文不得含明文");
        assert_eq!(totp_secret_decrypt(master, &enc).as_deref(), Some(plain.as_str()));
        // 换主密钥解不开
        assert_eq!(totp_secret_decrypt(b"wrong-master-key", &enc), None);
        // 篡改任一字符（tag 区）解不开
        let mut tampered: Vec<char> = enc.chars().collect();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == '0' { '1' } else { '0' };
        let t: String = tampered.into_iter().collect();
        assert_eq!(totp_secret_decrypt(master, &t), None);
        // 同一明文两次加密结果不同（随机 nonce）
        assert_ne!(totp_secret_encrypt(master, &plain), enc);
        // 空明文（停用写空串由调用方处理，这里只测非空往返）
        assert_eq!(
            totp_secret_decrypt(master, &totp_secret_encrypt(master, "JBSWY3DPEHPK3PXP")).as_deref(),
            Some("JBSWY3DPEHPK3PXP")
        );
    }

    #[test]
    fn totp_legacy_plaintext_compat() {
        let master = b"any-master";
        assert_eq!(totp_secret_decrypt(master, "JBSWY3DPEHPK3PXP").as_deref(), Some("JBSWY3DPEHPK3PXP"));
        assert!(totp_secret_needs_upgrade("JBSWY3DPEHPK3PXP"));
        assert_eq!(totp_secret_decrypt(master, "").as_deref(), Some(""));
        assert!(totp_secret_needs_upgrade(""));
        let enc = totp_secret_encrypt(master, "JBSWY3DPEHPK3PXP");
        assert!(!totp_secret_needs_upgrade(&enc));
        // 畸形 v1 串返回 None 而非 panic
        assert_eq!(totp_secret_decrypt(master, "v1:zz:yy:xx"), None);
        assert_eq!(totp_secret_decrypt(master, "v1:onlyone"), None);
    }

    #[test]
    fn totp_verify_step_returns_matched_step() {
        let secret_b32 = totp_new_secret();
        let secret = base32_decode(&secret_b32).unwrap();
        let ts = 1_800_000_000i64;
        let step = ts.div_euclid(30);
        for d in [-1i64, 0, 1] {
            let code = totp_code(&secret, (step + d) as u64).unwrap();
            assert_eq!(totp_verify_step(&secret, &code, ts), Some(step + d));
        }
        let bad = totp_code(&secret, (step + 5) as u64).unwrap();
        if bad != totp_code(&secret, step as u64).unwrap() {
            assert_eq!(totp_verify_step(&secret, &bad, ts), None);
        }
        assert_eq!(totp_verify_step(&secret, "12345", ts), None);
        assert_eq!(totp_verify_step(&secret, "abcdef", ts), None);
        // 旧 totp_verify 转发行为不变
        let code = totp_code(&secret, step as u64).unwrap();
        assert!(totp_verify(&secret_b32, &code, ts));
        assert!(!totp_verify(&secret_b32, "000000", ts) || code == "000000");
    }
}


/// 轮转数据库备份：只处理 `backups/` 下的 `blog-*.db`（`pagella backup` 与后台「立即备份」的产物），
/// 按修改时间从新到旧保留最近 `keep` 份，其余删除并返回被删文件名（从旧到新）。
/// `keep == 0` 表示不清理；`pre-migrate-*`、`pre-restore-*` 等手工留底文件不动。
pub fn prune_backups(dir: &Path, keep: usize) -> Vec<String> {
    if keep == 0 {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(std::time::SystemTime, String, std::path::PathBuf)> = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("blog-") && name.ends_with(".db")) {
            continue;
        }
        let p = ent.path();
        let Ok(md) = std::fs::metadata(&p) else { continue };
        if !md.is_file() {
            continue;
        }
        files.push((md.modified().unwrap_or(std::time::UNIX_EPOCH), name, p));
    }
    if files.len() <= keep {
        return Vec::new();
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let remove_n = files.len() - keep;
    let mut removed = Vec::new();
    for (_, name, p) in files.into_iter().take(remove_n) {
        if std::fs::remove_file(&p).is_ok() {
            removed.push(name);
        }
    }
    removed
}

#[cfg(test)]
mod prune_backups_tests {
    use super::prune_backups;

    #[test]
    fn keeps_newest_and_ignores_manual_files() {
        let dir = std::env::temp_dir().join(format!("pagella-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // pre-migrate / pre-restore 手工留底：永不清理
        std::fs::write(dir.join("pre-migrate-9-20260101-000000.db"), b"m").unwrap();
        std::fs::write(dir.join("pre-restore-20260101-000000.db"), b"r").unwrap();
        std::fs::write(dir.join("notes.txt"), b"n").unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("blog-0.9.17-2026010{i}-000000.db")), b"b").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let removed = prune_backups(&dir, 2);
        assert_eq!(removed.len(), 3, "5 份保留 2 份应删 3 份：{removed:?}");
        assert!(dir.join("blog-0.9.17-20260103-000000.db").exists());
        assert!(dir.join("blog-0.9.17-20260104-000000.db").exists());
        assert!(!dir.join("blog-0.9.17-20260100-000000.db").exists());
        assert!(dir.join("pre-migrate-9-20260101-000000.db").exists(), "手工留底不能删");
        assert!(dir.join("pre-restore-20260101-000000.db").exists());
        assert!(dir.join("notes.txt").exists());
        // keep=0 不清理
        assert!(prune_backups(&dir, 0).is_empty());
        assert!(dir.join("blog-0.9.17-20260103-000000.db").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
