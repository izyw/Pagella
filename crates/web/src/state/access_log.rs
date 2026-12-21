use super::*;

/// 访问日志快速直写（JSON 模式）：热路径自己拼出与 tracing JSON 层一致的单行 JSON，
/// 直接投递给异步日志线程，绕过 tracing 的事件分发与逐字段序列化（压测中访问日志约占服务端 30% CPU）。
pub(crate) static ACCESS_TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<Vec<u8>>> = std::sync::OnceLock::new();

/// 由 CLI 日志初始化注入访问日志的异步写队列。
pub fn set_access_sink(tx: std::sync::mpsc::SyncSender<Vec<u8>>) {
    let _ = ACCESS_TX.set(tx);
}

pub fn access_sink_ready() -> bool {
    ACCESS_TX.get().is_some()
}

pub(crate) const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// 公历日期换算（Howard Hinnant 算法）：unix 天数 → (年, 月, 日)。
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

pub(crate) fn push_utc_timestamp(out: &mut String) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let micros = d.subsec_micros();
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    let _ = write!(
        out,
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    );
}

pub(crate) fn push_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let b = c as u32;
                out.push_str("\\u00");
                out.push(HEX_LOWER[((b >> 4) & 0xf) as usize] as char);
                out.push(HEX_LOWER[(b & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 输出一行访问日志（与 tracing JSON 订阅器字段一致）。
pub(crate) fn emit_access_json(req_id: &str, method: &str, path: &str, status: u16, dur_ms: u64, cache: &str) {
    let Some(tx) = ACCESS_TX.get() else {
        return;
    };
    let mut out = String::with_capacity(256);
    out.push_str("{\"timestamp\":\"");
    push_utc_timestamp(&mut out);
    out.push_str("\",\"level\":\"INFO\",\"fields\":{\"message\":\"http\",\"req_id\":\"");
    out.push_str(req_id);
    out.push_str("\",\"method\":");
    push_json_escaped(&mut out, method);
    out.push_str(",\"path\":");
    push_json_escaped(&mut out, path);
    let _ = writeln!(
        out,
        ",\"status\":{status},\"dur_ms\":{dur_ms},\"cache\":\"{cache}\"}},\"target\":\"pagella::http\"}}"
    );
    let _ = tx.try_send(out.into_bytes());
}

/// 把 req_id（`{秒:x}{计数:08x}`，与原 `format!` 输出逐字节一致）写入栈上缓冲，
/// 热路径不再为请求 ID 做一次 String 堆分配。
pub(crate) fn write_req_id(out: &mut [u8; 32], secs: u64, n: u32) -> usize {
    let mut tmp = [0u8; 16];
    let mut len = 0usize;
    let mut v = secs;
    loop {
        tmp[len] = HEX_LOWER[(v & 0xf) as usize];
        len += 1;
        v >>= 4;
        if v == 0 {
            break;
        }
    }
    let mut pos = 0usize;
    for i in (0..len).rev() {
        if pos < out.len() {
            out[pos] = tmp[i];
            pos += 1;
        }
    }
    for i in (0..8).rev() {
        if pos < out.len() {
            out[pos] = HEX_LOWER[((n >> (i * 4)) & 0xf) as usize];
            pos += 1;
        }
    }
    pos
}
