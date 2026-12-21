use super::*;

// ---------------------------------------------------------------------------
// 2) Typecho .dat 备份
// ---------------------------------------------------------------------------

/// 文件头/尾标记长度：`%TYPECHO_BACKUP_0001%`（21 字节）。
pub(crate) const TC_HEADER_LEN: usize = 21;

pub fn parse_typecho_dat(data: &[u8]) -> Result<ImportBundle> {
    if data.len() < TC_HEADER_LEN * 2 {
        bail!("Typecho 备份文件过短");
    }
    let head = &data[..TC_HEADER_LEN];
    if !starts_typecho(data) || head[TC_HEADER_LEN - 1] != b'%' {
        bail!("不是 Typecho 备份文件（文件头不匹配）");
    }
    let foot = &data[data.len() - TC_HEADER_LEN..];
    if foot != head {
        bail!("Typecho 备份文件尾标记不匹配（文件可能不完整）");
    }
    let end = data.len() - TC_HEADER_LEN;
    let mut pos = TC_HEADER_LEN;
    let mut contents_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut comments_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut metas_rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut rel_rows: Vec<Vec<(String, String)>> = Vec::new();
    while pos + 8 <= end {
        let typ = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let hlen = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
        let blen = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        if pos + hlen + blen + 32 > end {
            bail!("Typecho 备份记录越界（偏移 {pos}），文件可能损坏");
        }
        let header = std::str::from_utf8(&data[pos..pos + hlen]).context("Typecho 缓冲头不是 UTF-8")?;
        pos += hlen;
        let body = &data[pos..pos + blen];
        pos += blen;
        pos += 32; // 32 字节 md5 十六进制摘要，本地导入不校验
        let schema = parse_flat_schema(header)?;
        let mut fields = Vec::with_capacity(schema.len());
        let mut off = 0usize;
        for (k, len) in schema {
            match len {
                Some(n) => {
                    if off + n > body.len() {
                        bail!("Typecho 缓冲字段越界：{k}");
                    }
                    fields.push((k, String::from_utf8_lossy(&body[off..off + n]).into_owned()));
                    off += n;
                }
                None => fields.push((k, String::new())),
            }
        }
        match typ {
            1 => contents_rows.push(fields),
            2 => comments_rows.push(fields),
            3 => metas_rows.push(fields),
            4 => rel_rows.push(fields),
            _ => {}
        }
    }

    let mut out = ImportBundle { source: "typecho-dat".into(), ..Default::default() };
    // metas: mid -> (type, name)
    let mut metas: HashMap<i64, (String, String)> = HashMap::new();
    for m in &metas_rows {
        let mid = tf(m, "mid").trim().parse::<i64>().unwrap_or(0);
        let name = tf(m, "name").trim().to_string();
        let mtype = tf(m, "type").trim().to_ascii_lowercase();
        if mid > 0 && !name.is_empty() && (mtype == "category" || mtype == "tag") {
            metas.insert(mid, (mtype, name));
        }
    }
    let mut rels: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in &rel_rows {
        let cid = tf(r, "cid").trim().parse::<i64>().unwrap_or(0);
        let mid = tf(r, "mid").trim().parse::<i64>().unwrap_or(0);
        if cid > 0 && mid > 0 {
            rels.entry(cid).or_default().push(mid);
        }
    }
    for c in &contents_rows {
        let ctype = tf(c, "type").trim().to_ascii_lowercase();
        let kind = if ctype.starts_with("page") {
            "page"
        } else if ctype.starts_with("post") {
            "post"
        } else {
            out.ignored_contents += 1; // attachment / revision / draft 以外的自定义类型
            continue;
        };
        let draft = ctype.ends_with("_draft");
        let raw_status = tf(c, "status").trim().to_ascii_lowercase();
        let status = if draft {
            "draft"
        } else {
            match raw_status.as_str() {
                "publish" => "publish",
                "hidden" | "private" => "hidden",
                "waiting" => "waiting",
                _ => "draft",
            }
        };
        let cid = tf(c, "cid").trim().parse::<i64>().unwrap_or(0);
        let created = tf(c, "created").trim().parse::<i64>().unwrap_or(0);
        let modified = tf(c, "modified").trim().parse::<i64>().unwrap_or(created);
        let allow_comment = if tf(c, "allowComment").trim() == "0" { 0 } else { 1 };
        let mut categories: Vec<String> = Vec::new();
        let mut tags: Vec<String> = Vec::new();
        if let Some(mids) = rels.get(&cid) {
            for mid in mids {
                if let Some((t, name)) = metas.get(mid) {
                    let target = if t == "tag" { &mut tags } else { &mut categories };
                    if !target.contains(name) {
                        target.push(name.clone());
                    }
                }
            }
        }
        out.contents.push(ImportContent {
            source_id: cid,
            kind: kind.to_string(),
            title: tf(c, "title").trim().to_string(),
            slug: tf(c, "slug").trim().to_string(),
            text: typecho_content_text(tf(c, "text")),
            status: status.to_string(),
            created_at: created,
            modified_at: modified,
            allow_comment,
            template: tf(c, "template").trim().to_string(),
            sort_order: tf(c, "order").trim().parse::<i64>().unwrap_or(0),
            url_path: String::new(),
            categories,
            tags,
            fields: Vec::new(),
        });
    }
    for cm in &comments_rows {
        let ctype = tf(cm, "type").trim().to_ascii_lowercase();
        if !ctype.is_empty() && ctype != "comment" {
            out.ignored_comments += 1; // trackback / pingback
            continue;
        }
        let status = match tf(cm, "status").trim() {
            "waiting" => "waiting",
            "spam" => "spam",
            _ => "approved",
        };
        out.comments.push(ImportComment {
            source_id: tf(cm, "coid").trim().parse::<i64>().unwrap_or(0),
            parent_source_id: tf(cm, "parent").trim().parse::<i64>().unwrap_or(0),
            content_source_id: tf(cm, "cid").trim().parse::<i64>().unwrap_or(0),
            author: tf(cm, "author").trim().to_string(),
            mail: tf(cm, "mail").trim().to_string(),
            url: tf(cm, "url").trim().to_string(),
            ip_prefix: pref_ip(tf(cm, "ip")),
            agent: tf(cm, "agent").to_string(),
            text: tf(cm, "text").to_string(),
            status: status.to_string(),
            created_at: tf(cm, "created").trim().parse::<i64>().unwrap_or(0),
        });
    }
    Ok(out)
}

pub(crate) fn tf<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
}

/// Typecho 正文归一：
/// - 以 `<!--markdown-->` 开头（允许前面有 BOM / 空白）的是 Markdown，剥掉标记及其所在行后原样保留；
/// - 其余按 Typecho 语义是 HTML（老编辑器产物），复用与 WordPress 相同的 HTML → Markdown 转换。
pub(crate) fn typecho_content_text(raw: &str) -> String {
    let t = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    if let Some(rest) = t.trim_start().strip_prefix("<!--markdown-->") {
        // 标记所在行的剩余部分；标记独占一行时为空或只有空白
        let (line_tail, after) = match rest.find('\n') {
            Some(p) => (&rest[..p], Some(&rest[p + 1..])),
            None => (rest, None),
        };
        if !line_tail.trim().is_empty() {
            // 标记与正文同一行：去掉紧跟空白，原样保留这一行
            let mut out = line_tail.trim_start_matches([' ', '\t']).to_string();
            if let Some(a) = after {
                out.push('\n');
                out.push_str(a);
            }
            return out;
        }
        // 标记独占一行：跳过该行与后续空行，保留正文自身的缩进
        let mut body = after.unwrap_or("");
        loop {
            let (line, nxt) = match body.find('\n') {
                Some(p) => (&body[..p], Some(&body[p + 1..])),
                None => (body, None),
            };
            if line.trim().is_empty() {
                match nxt {
                    Some(n) => body = n,
                    None => return String::new(),
                }
            } else {
                return body.to_string();
            }
        }
    }
    html_to_markdown(t)
}

/// Typecho 缓冲头是 `{"字段": 字节长|null, ...}`，键顺序即字段顺序；
/// 默认 serde_json Map 会按字母重排，所以这里手写一个保序解析。
pub(crate) fn parse_flat_schema(s: &str) -> Result<Vec<(String, Option<usize>)>> {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let skip_ws = |i: &mut usize, b: &[u8]| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip_ws(&mut i, b);
    if i >= n || b[i] != b'{' {
        bail!("Typecho 缓冲头 schema 非法");
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        skip_ws(&mut i, b);
        if i >= n {
            bail!("Typecho 缓冲头 schema 未闭合");
        }
        if b[i] == b'}' {
            break;
        }
        if b[i] == b',' {
            i += 1;
            continue;
        }
        if b[i] != b'"' {
            bail!("Typecho 缓冲头 schema 键非法");
        }
        i += 1;
        let mut key = String::new();
        while i < n && b[i] != b'"' {
            if b[i] == b'\\' && i + 1 < n {
                i += 1;
            }
            key.push(b[i] as char);
            i += 1;
        }
        if i >= n {
            bail!("Typecho 缓冲头 schema 键未闭合");
        }
        i += 1;
        skip_ws(&mut i, b);
        if i >= n || b[i] != b':' {
            bail!("Typecho 缓冲头 schema 缺少冒号");
        }
        i += 1;
        skip_ws(&mut i, b);
        let val: Option<usize>;
        if s[i..].starts_with("null") {
            val = None;
            i += 4;
        } else {
            let st = i;
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
            if st == i {
                bail!("Typecho 缓冲头 schema 值非法");
            }
            val = Some(s[st..i].parse::<usize>().context("Typecho 缓冲头 schema 长度非法")?);
        }
        out.push((key, val));
        skip_ws(&mut i, b);
        if i < n && b[i] == b',' {
            i += 1;
        }
    }
    Ok(out)
}
