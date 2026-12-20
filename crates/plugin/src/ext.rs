//! 插件扩展宿主回调（0.8.1）：`HostApi::extended` 与进程插件回调行 `{op, ...}` 的统一实现。
//!
//! 所有操作都先校验插件清单声明的 capability，再在受限参数范围内访问站点数据：
//! - `query_posts` / `get_post` / `list_terms` / `get_user`：只读查询（`content`）；
//! - `entity_meta_get/set/delete`：术语 / 用户 / 评论的扩展键值（`kv`）；
//! - `post_fields_set`：写入内容自定义字段（`content_write`）；
//! - `task_schedule` / `task_cancel`：计划任务（`cron`）；
//! - `http_request`：任意 HTTP(S) 请求，响应上限 1MB、不跟随重定向（`http`）。

use pagella_core::models::{Content, Media, Meta, User};
use pagella_core::util::{now, tz_parse};
use pagella_core::{permalink, repo};
use serde_json::{json, Value};

use crate::HostCtx;

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).map(|x| x.to_string()).unwrap_or_default()
}

fn site_ctx(site: &str) -> (String, String, String) {
    let v: Value = serde_json::from_str(site).unwrap_or_default();
    (
        s(&v, "site_url").trim_end_matches('/').to_string(),
        v.get("permalink_pattern").and_then(|x| x.as_str()).unwrap_or("/{slug}/").to_string(),
        v.get("timezone").and_then(|x| x.as_str()).unwrap_or("UTC").to_string(),
    )
}

/// 内容对外链接（`site_url` 前缀 + 规范化路径）。
pub fn post_url(c: &Content, site: &str, cat_slug: &str) -> String {
    let (base, pattern, tz) = site_ctx(site);
    let tz = tz_parse(&tz).unwrap_or(chrono_tz::UTC);
    let spec = permalink::LinkSpec {
        id: c.id,
        r#type: &c.r#type,
        slug: &c.slug,
        url_path: &c.url_path,
        created_at: c.created_at,
    };
    format!("{base}{}", permalink::permalink(&spec, &pattern, tz, cat_slug))
}

pub fn post_json(c: &Content, site: &str, cat: &str) -> Value {
    json!({
        "id": c.id,
        "type": c.r#type,
        "title": c.title,
        "slug": c.slug,
        "status": c.status,
        "url": post_url(c, site, cat),
        "excerpt": c.excerpt,
        "author_id": c.author_id,
        "created_at": c.created_at,
        "modified_at": c.modified_at,
        "comments_num": c.comments_num,
        "views": c.views,
        "sticky": c.sticky != 0,
        "allow_comment": c.allow_comment != 0,
        "cover_media_id": c.cover_media_id,
        "template": c.template,
    })
}

pub fn meta_json(m: &Meta) -> Value {
    json!({
        "id": m.id,
        "name": m.name,
        "slug": m.slug,
        "type": m.r#type,
        "description": m.description,
        "count": m.count,
        "parent_id": m.parent_id,
        "sort_order": m.sort_order,
    })
}

pub fn user_json(u: &User) -> Value {
    json!({
        "id": u.id,
        "name": u.name,
        "slug": u.slug,
        "screen_name": u.screen_name,
        "url": u.url,
        "role": u.role,
        "created_at": u.created_at,
    })
}

pub fn media_json(m: &Media) -> Value {
    json!({
        "id": m.id,
        "path": m.path,
        "url": format!("/media/{}", m.path),
        "mime": m.mime,
        "width": m.width,
        "height": m.height,
        "bytes": m.bytes,
        "created_at": m.created_at,
        "title": m.title,
        "alt": m.alt,
        "caption": m.caption,
    })
}

fn str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).take(50).collect())
        .unwrap_or_default()
}

fn id_list(v: &Value, key: &str) -> Vec<i64> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_i64()).filter(|x| *x > 0).take(200).collect())
        .unwrap_or_default()
}

/// 执行一次扩展回调；返回 JSON 字符串（由调用方再解析为返回行）。
pub async fn call(h: &HostCtx, op: &str, args: &Value) -> Result<String, String> {
    let out = dispatch(h, op, args).await?;
    Ok(out.to_string())
}

async fn dispatch(h: &HostCtx, op: &str, a: &Value) -> Result<Value, String> {
    match op {
        "query_posts" => {
            h.require("content")?;
            let mut meta_ids = id_list(a, "meta_ids");
            // 名称便捷参数：taxonomy/term 或 category/tag（按名称或 slug 查，不存在则空结果）
            for (tax_key, val_key) in [("taxonomy", "term"), ("category", "category"), ("tag", "tag")] {
                let tax = if tax_key == "taxonomy" { s(a, "taxonomy") } else { tax_key.to_string() };
                let term = s(a, val_key);
                if tax.is_empty() || term.trim().is_empty() {
                    continue;
                }
                let all = repo::meta_list(&h.db, &tax).await.map_err(|e| e.to_string())?;
                let hit: Vec<i64> = all
                    .iter()
                    .filter(|m| m.name == term || m.slug == term)
                    .map(|m| m.id)
                    .collect();
                if hit.is_empty() {
                    return Ok(json!({"total": 0, "posts": []}));
                }
                if let Some(first) = hit.first() {
                    // 层级分类法按子树聚合
                    let mut ids = repo::meta_descendant_ids(&h.db, &tax, *first).await.unwrap_or_else(|_| hit.clone());
                    ids.extend(hit.iter().skip(1).copied());
                    meta_ids.extend(ids);
                }
            }
            let author_id = match a.get("author") {
                Some(Value::Number(n)) => n.as_i64(),
                Some(Value::String(sl)) => repo::user_by_slug(&h.db, sl).await.ok().flatten().map(|u| u.id),
                _ => a.get("author_id").and_then(|x| x.as_i64()),
            };
            let mut types = str_list(a, "types");
            if let Some(t) = a.get("type").and_then(|x| x.as_str()) {
                if !t.trim().is_empty() {
                    types = vec![t.to_string()];
                }
            }
            let order = match s(a, "order").as_str() {
                "oldest" => "oldest".to_string(),
                "views" => "views".to_string(),
                "sticky" => "sticky".to_string(),
                _ => "newest".to_string(),
            };
            let pq = repo::PublicQuery {
                types,
                author_id,
                meta_ids,
                sticky_only: a.get("sticky_only").and_then(|x| x.as_bool()).unwrap_or(false),
                search: a.get("search").and_then(|x| x.as_str()).map(|x| x.to_string()),
                exclude_ids: id_list(a, "exclude_ids"),
                order,
                limit: a.get("limit").and_then(|x| x.as_i64()).unwrap_or(10).clamp(1, 50),
                offset: a.get("offset").and_then(|x| x.as_i64()).unwrap_or(0).max(0).min(10_000),
            };
            let (rows, total) = repo::query_public(&h.db, &pq).await.map_err(|e| e.to_string())?;
            let ids: Vec<i64> = rows.iter().map(|c| c.id).collect();
            let cats = repo::first_category_slugs(&h.db, &ids).await.unwrap_or_default();
            let fields = repo::fields_for_contents(&h.db, &ids).await.unwrap_or_default();
            let mut posts = Vec::with_capacity(rows.len());
            for c in &rows {
                let mut v = post_json(c, &h.site, cats.get(&c.id).map(String::as_str).unwrap_or(""));
                if let Some(obj) = v.as_object_mut() {
                    let fm: serde_json::Map<String, Value> = fields
                        .get(&c.id)
                        .map(|fs| fs.iter().map(|f| (f.name.clone(), Value::String(f.value.clone()))).collect())
                        .unwrap_or_default();
                    obj.insert("fields".into(), Value::Object(fm));
                }
                posts.push(v);
            }
            Ok(json!({"total": total, "posts": posts}))
        }
        "get_post" => {
            h.require("content")?;
            // 参数名用 post_id（回调信封的顶层 id 是配对用的回调序号，不能占用）
            let c: Option<Content> = if let Some(id) = a
                .get("post_id")
                .and_then(|x| x.as_i64())
                .or_else(|| a.get("id").and_then(|x| x.as_i64()))
            {
                repo::content_by_id(&h.db, id).await.map_err(|e| e.to_string())?
            } else {
                let slug = s(a, "slug");
                let ty = {
                    let t = s(a, "type");
                    if t.is_empty() { "post".to_string() } else { t }
                };
                repo::content_by_slug(&h.db, &ty, slug.trim()).await.map_err(|e| e.to_string())?
            };
            let Some(c) = c else { return Ok(Value::Null) };
            let rels = repo::rels_for_content(&h.db, c.id).await.unwrap_or_default();
            let cat = rels.iter().find(|m| m.r#type == "category").map(|m| m.slug.as_str()).unwrap_or("");
            let mut v = post_json(&c, &h.site, cat);
            let fields = repo::fields_for_content(&h.db, c.id).await.unwrap_or_default();
            if let Some(obj) = v.as_object_mut() {
                obj.insert("html".into(), json!(c.html));
                obj.insert("text".into(), json!(c.text));
                obj.insert("password".into(), json!(!c.password.is_empty()));
                obj.insert(
                    "metas".into(),
                    Value::Array(rels.iter().map(meta_json).collect()),
                );
                let fm: serde_json::Map<String, Value> = fields
                    .iter()
                    .map(|f| (f.name.clone(), Value::String(f.value.clone())))
                    .collect();
                obj.insert("fields".into(), Value::Object(fm));
            }
            Ok(v)
        }
        "list_terms" => {
            h.require("content")?;
            let ty = {
                let t = s(a, "type");
                let t = if t.is_empty() { s(a, "taxonomy") } else { t };
                if t.is_empty() { "category".to_string() } else { t }
            };
            let mut rows = repo::meta_list(&h.db, &ty).await.map_err(|e| e.to_string())?;
            if let Some(pid) = a.get("parent_id").and_then(|x| x.as_i64()) {
                rows.retain(|m| m.parent_id == pid);
            }
            if a.get("hide_empty").and_then(|x| x.as_bool()).unwrap_or(false) {
                rows.retain(|m| m.count > 0);
            }
            Ok(Value::Array(rows.iter().map(meta_json).collect()))
        }
        "get_user" => {
            h.require("content")?;
            // 参数名用 user_id（回调信封的顶层 id 是配对用的回调序号，不能占用）
            let u = if let Some(id) = a
                .get("user_id")
                .and_then(|x| x.as_i64())
                .or_else(|| a.get("id").and_then(|x| x.as_i64()))
            {
                repo::user_by_id(&h.db, id).await.ok().flatten()
            } else {
                repo::user_by_slug(&h.db, s(a, "slug").trim()).await.ok().flatten()
            };
            Ok(u.map(|u| user_json(&u)).unwrap_or(Value::Null))
        }
        "entity_meta_get" => {
            h.require("kv")?;
            let kind = s(a, "kind");
            let owner = a.get("owner_id").and_then(|x| x.as_i64()).unwrap_or(0);
            if owner <= 0 {
                return Err("owner_id 非法".into());
            }
            let name = s(a, "name");
            if name.trim().is_empty() {
                let rows = repo::entity_meta_list(&h.db, &kind, owner).await.map_err(|e| e.to_string())?;
                let m: serde_json::Map<String, Value> = rows.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
                Ok(Value::Object(m))
            } else {
                let v = repo::entity_meta_get(&h.db, &kind, owner, name.trim()).await.map_err(|e| e.to_string())?;
                Ok(v.map(Value::String).unwrap_or(Value::Null))
            }
        }
        "entity_meta_set" => {
            h.require("kv")?;
            let kind = s(a, "kind");
            let owner = a.get("owner_id").and_then(|x| x.as_i64()).unwrap_or(0);
            if owner <= 0 {
                return Err("owner_id 非法".into());
            }
            let name = s(a, "name");
            let val = match a.get("value") {
                Some(Value::String(v)) => v.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            repo::entity_meta_set(&h.db, &kind, owner, &name, &val).await?;
            Ok(Value::Null)
        }
        "entity_meta_delete" => {
            h.require("kv")?;
            let kind = s(a, "kind");
            let owner = a.get("owner_id").and_then(|x| x.as_i64()).unwrap_or(0);
            if owner <= 0 {
                return Err("owner_id 非法".into());
            }
            let name = s(a, "name");
            let n = if name.trim().is_empty() {
                repo::entity_meta_delete(&h.db, &kind, owner, None).await?
            } else {
                repo::entity_meta_delete(&h.db, &kind, owner, Some(name.trim())).await?
            };
            Ok(json!({"deleted": n}))
        }
        "post_fields_set" => {
            h.require("content_write")?;
            let cid = a.get("post_id").and_then(|x| x.as_i64()).unwrap_or(0);
            if cid <= 0 || repo::content_by_id(&h.db, cid).await.map_err(|e| e.to_string())?.is_none() {
                return Err("内容不存在".into());
            }
            let Some(obj) = a.get("fields").and_then(|x| x.as_object()) else {
                return Err("fields 必须是对象".into());
            };
            let mut fields: Vec<(String, String)> = repo::fields_for_content(&h.db, cid)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|f| (f.name, f.value))
                .collect();
            for (k, v) in obj {
                let val = match v {
                    Value::String(x) => x.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                if let Some(slot) = fields.iter_mut().find(|(n, _)| n == k) {
                    slot.1 = val;
                } else {
                    fields.push((k.clone(), val));
                }
            }
            let norm = repo::normalize_fields(&fields)?;
            repo::fields_set(&h.db, cid, &norm).await.map_err(|e| e.to_string())?;
            Ok(json!({"ok": true}))
        }
        "task_schedule" => {
            h.require("cron")?;
            let name = s(a, "name");
            let name = name.trim();
            if name.is_empty()
                || name.len() > 64
                || name.starts_with("reg:")
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
            {
                return Err("任务名称非法（1–64 位字母数字/_-:.，且不能以 reg: 开头）".into());
            }
            let interval = a.get("interval_sec").and_then(|x| x.as_i64()).unwrap_or(0);
            if interval != 0 && !(60..=2_592_000).contains(&interval) {
                return Err("interval_sec 必须在 60–2592000 之间（0 表示单次任务）".into());
            }
            let delay = a
                .get("delay_sec")
                .and_then(|x| x.as_i64())
                .unwrap_or_else(|| if interval > 0 { interval } else { 60 })
                .clamp(1, 2_592_000);
            let payload = match a.get("payload") {
                Some(Value::String(p)) => p.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            if payload.len() > 4000 {
                return Err("payload 过长（最多 4000 字节）".into());
            }
            let due = now() + delay;
            repo::task_upsert(&h.db, &h.plugin_id, name, due, interval, &payload)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({"due_at": due}))
        }
        "task_cancel" => {
            h.require("cron")?;
            let name = s(a, "name");
            if name.trim().is_empty() {
                repo::task_cancel_all(&h.db, &h.plugin_id).await.map_err(|e| e.to_string())?;
                Ok(json!({"cancelled": "all"}))
            } else {
                let deleted = repo::task_cancel(&h.db, &h.plugin_id, name.trim())
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({"cancelled": deleted}))
            }
        }
        "http_request" => {
            h.require("http")?;
            let method = s(a, "method");
            let method = if method.is_empty() { "GET".to_string() } else { method };
            let url = s(a, "url");
            let timeout = a.get("timeout_secs").and_then(|x| x.as_i64()).unwrap_or(15).clamp(1, 30) as u64;
            let mut headers: Vec<(String, String)> = Vec::new();
            if let Some(obj) = a.get("headers").and_then(|x| x.as_object()) {
                for (k, v) in obj.iter().take(20) {
                    if let Some(sv) = v.as_str() {
                        headers.push((k.clone(), sv.to_string()));
                    }
                }
            }
            let body_text = s(a, "body");
            let body = if body_text.is_empty() && a.get("body").is_none() {
                None
            } else {
                Some(body_text.as_bytes())
            };
            // 出站统一校验：白名单 + 私网封堵 + DNS 解析，并用 --resolve 把 curl 钉死到已校验 IP
            // （禁止二次解析，防 DNS rebinding）；空名单默认拒绝私网/回环/云元数据目标。
            let target = crate::process::check_outbound_url(&url).await?;
            let resolves = crate::process::resolve_entries(&target);
            let (status, bytes) = pagella_core::net::request_with_resolve(
                &method,
                &url,
                &headers,
                body,
                timeout,
                resolves.as_deref(),
            )
            .await?;
            let text = String::from_utf8_lossy(&bytes).to_string();
            Ok(json!({"status": status, "body": text}))
        }
        other => Err(format!("未知扩展回调 op: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_json_helpers() {
        let site = json!({"site_url": "https://e.test/", "permalink_pattern": "/{slug}/", "timezone": "UTC"}).to_string();
        let c = Content {
            lang: String::new(),
            translation_key: String::new(),
            id: 1,
            title: "T".into(),
            title_raw: "T".into(),
            slug: "hello".into(),
            r#type: "post".into(),
            status: "publish".into(),
            author_id: 1,
            created_at: 0,
            modified_at: 0,
            text: String::new(),
            html: String::new(),
            html_hash: String::new(),
            excerpt: String::new(),
            comments_num: 0,
            views: 0,
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
            sticky: 0,
        };
        assert_eq!(post_url(&c, &site, ""), "https://e.test/hello/");
    }
}
