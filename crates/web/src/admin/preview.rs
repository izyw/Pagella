use super::*;

// ---------------------------------------------------------------------------
// 预览（§12）：Markdown → 清洗后的 HTML 片段
// ---------------------------------------------------------------------------

pub(crate) async fn preview(a: &mut Actx) -> Response {
    let form = a.form();
    let text = a.f(&form, "text");
    let r = pagella_render::render_markdown(&text);
    let content_arg = json!({"post_id": 0, "html": r.html}).to_string();
    let content_out = a.st.plugins.run_filter("filter.content", &a.st.db, &content_arg).await;
    // 预览同样二次清洗（审计 #6）：filter.content 输出经 sanitize 再回显。
    let html = pagella_render::sanitize(&pagella_plugin::filter_field(&content_out, "html")
        .unwrap_or_else(|| r.html.clone()));
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("content-security-policy", csp_with_nonce(&a.nonce))
        .body(Body::from(html))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    a.with_cookies(resp)
}

/// multipart 解析结果。
pub(crate) struct MpPart {
    pub name: String,
    pub filename: Option<String>,
    pub data: Vec<u8>,
}

/// 最小 multipart/form-data 解析（浏览器与 curl 的标准形态）。
pub(crate) fn parse_multipart(headers: &HeaderMap, body: &[u8]) -> Result<Vec<MpPart>, String> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let Some(pos) = ct.find("boundary=") else {
        return Err("缺少 multipart boundary".to_string());
    };
    let boundary = ct[pos + 9..].trim().trim_matches('"').to_string();
    if boundary.is_empty() {
        return Err("multipart boundary 为空".to_string());
    }
    let delim = format!("--{boundary}");
    let mut parts: Vec<MpPart> = Vec::new();
    // 以字节查找分隔
    let find = |hay: &[u8], needle: &[u8], from: usize| -> Option<usize> {
        if from > hay.len() || needle.is_empty() {
            return None;
        }
        hay[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let db = delim.as_bytes();
    let mut idx = match find(body, db, 0) {
        Some(i) => i + db.len(),
        None => return Err("multipart 格式错误".to_string()),
    };
    loop {
        if body[idx..].starts_with(b"--") {
            break;
        }
        if body[idx..].starts_with(b"\r\n") {
            idx += 2;
        }
        let Some(next) = find(body, db, idx) else { break };
        let mut chunk = &body[idx..next];
        if chunk.ends_with(b"\r\n") {
            chunk = &chunk[..chunk.len() - 2];
        }
        // 头与内容分隔
        let hdr_end = find(chunk, b"\r\n\r\n", 0);
        let (hdr_bytes, data) = match hdr_end {
            Some(h) => (&chunk[..h], chunk[h + 4..].to_vec()),
            None => (&chunk[..0], chunk.to_vec()),
        };
        let hdr = String::from_utf8_lossy(hdr_bytes).to_string();
        let mut name = String::new();
        let mut filename = None;
        for line in hdr.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                for seg in line.split(';') {
                    let seg = seg.trim();
                    if let Some(v) = seg.strip_prefix("name=") {
                        name = v.trim_matches('"').to_string();
                    } else if let Some(v) = seg.strip_prefix("filename=") {
                        filename = Some(v.trim_matches('"').to_string());
                    }
                }
            }
        }
        if !name.is_empty() {
            parts.push(MpPart {
                name,
                filename,
                data,
            });
        }
        idx = next + db.len();
        if idx >= body.len() {
            break;
        }
    }
    Ok(parts)
}
