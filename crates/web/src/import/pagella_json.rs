use super::*;

// ---------------------------------------------------------------------------
// 1) Pagella JSON 导出
// ---------------------------------------------------------------------------

pub fn parse_pagella_json_str(s: &str, tz: Tz) -> Result<ImportBundle> {
    let v: Value = serde_json::from_str(s).context("JSON 解析失败")?;
    parse_pagella_json(&v, tz)
}

pub fn parse_pagella_json(v: &Value, _tz: Tz) -> Result<ImportBundle> {
    let Some(contents) = v.get("contents").and_then(|x| x.as_array()) else {
        bail!("不是 Pagella 导出文件：缺少 contents 数组");
    };
    let mut metas: HashMap<i64, (String, String)> = HashMap::new();
    if let Some(arr) = v.get("metas").and_then(|x| x.as_array()) {
        for m in arr {
            let id = m.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
            let name = jstr(m, "name").trim().to_string();
            let mtype = jstr(m, "type");
            if id > 0 && !name.is_empty() {
                metas.insert(id, (if mtype == "tag" { "tag".into() } else { "category".into() }, name));
            }
        }
    }
    let mut rels: HashMap<i64, (Vec<String>, Vec<String>)> = HashMap::new();
    if let Some(arr) = v.get("relationships").and_then(|x| x.as_array()) {
        for r in arr {
            let Some(cid) = r.get(0).and_then(|x| x.as_i64()) else { continue };
            let Some(mid) = r.get(1).and_then(|x| x.as_i64()) else { continue };
            if let Some((t, name)) = metas.get(&mid) {
                let e = rels.entry(cid).or_default();
                let target = if t == "tag" { &mut e.1 } else { &mut e.0 };
                if !target.contains(name) {
                    target.push(name.clone());
                }
            }
        }
    }
    // 自定义字段：顶层 `fields` 数组，元素为 {"cid","name","value"}（也兼容 [cid, name, value] 三元组）。
    let mut fields_by_cid: HashMap<i64, Vec<(String, String)>> = HashMap::new();
    if let Some(arr) = v.get("fields").and_then(|x| x.as_array()) {
        for f in arr {
            let (cid, name, value) = if let Some(t) = f.as_array() {
                (
                    t.first().and_then(|x| x.as_i64()).unwrap_or(0),
                    t.get(1).and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    t.get(2).and_then(|x| x.as_str()).unwrap_or("").to_string(),
                )
            } else {
                (
                    f.get("cid").and_then(|x| x.as_i64()).unwrap_or(0),
                    jstr(f, "name"),
                    jstr(f, "value"),
                )
            };
            if cid > 0 && !name.trim().is_empty() {
                fields_by_cid.entry(cid).or_default().push((name, value));
            }
        }
    }
    let mut out = ImportBundle { source: "pagella-json".into(), ..Default::default() };
    for c in contents {
        let old_id = c.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
        let (categories, tags) = rels.remove(&old_id).unwrap_or_default();
        let fields = fields_by_cid.remove(&old_id).unwrap_or_default();
        let created = c.get("created_at").and_then(|x| x.as_i64()).unwrap_or(0);
        let modified = c.get("modified_at").and_then(|x| x.as_i64()).unwrap_or(created);
        out.contents.push(ImportContent {
            source_id: old_id,
            kind: if jstr(c, "type") == "page" { "page".into() } else { "post".into() },
            title: jstr(c, "title"),
            slug: jstr(c, "slug"),
            text: jstr(c, "text"),
            status: jstr(c, "status"),
            created_at: created,
            modified_at: modified,
            allow_comment: c.get("allow_comment").and_then(|x| x.as_i64()).unwrap_or(1),
            template: jstr(c, "template"),
            sort_order: c.get("sort_order").and_then(|x| x.as_i64()).unwrap_or(0),
            url_path: jstr(c, "url_path"),
            categories,
            tags,
            fields,
        });
    }
    if let Some(comments) = v.get("comments").and_then(|x| x.as_array()) {
        for cm in comments {
            out.comments.push(ImportComment {
                source_id: cm.get("id").and_then(|x| x.as_i64()).unwrap_or(0),
                parent_source_id: cm.get("parent_id").and_then(|x| x.as_i64()).unwrap_or(0),
                content_source_id: cm.get("cid").and_then(|x| x.as_i64()).unwrap_or(0),
                author: jstr(cm, "author"),
                mail: jstr(cm, "mail"),
                url: jstr(cm, "url"),
                ip_prefix: jstr(cm, "ip_prefix"),
                agent: jstr(cm, "agent"),
                text: jstr(cm, "text"),
                status: jstr(cm, "status"),
                created_at: cm.get("created_at").and_then(|x| x.as_i64()).unwrap_or(0),
            });
        }
    }
    Ok(out)
}

pub(crate) fn jstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub(crate) fn pref_ip(ip: &str) -> String {
    let v = ip_prefix(ip);
    if v.is_empty() {
        "0.0.0".to_string()
    } else {
        v
    }
}
