//! 内容保存写路径（后台表单与 JSON API 共用）：
//! 过滤器 → Markdown 渲染 → 摘要 → slug 去重 → 分类/标签 → 链接冲突校验 → 落库 → 关联 → 缓存/静态页失效。

use std::sync::Arc;

use pagella_core::repo;
use pagella_core::util::{now, slugify_ascii, tz_parse};
use pagella_render::{excerpt_from_html, html_hash, render_markdown};
use serde_json::json;

use crate::{render_public, static_pages, AppState};

/// 一次内容保存的输入（原始值，校验/归一化都在 `content_write` 内完成）。
pub struct ContentDraft {
    /// 0 = 新建；>0 = 更新既有内容（类型须与 `kind` 一致）。
    pub id: i64,
    /// "post" | "page" | 插件注册的自定义类型
    pub kind: String,
    pub title: String,
    /// 原始 slug（空则按标题生成）。
    pub slug: String,
    pub text: String,
    /// publish / draft / hidden / waiting / scheduled（page 不支持 waiting/scheduled）；其他值按 draft。
    pub status: String,
    /// 新建时的发布时间；更新时忽略（保留原值）。
    pub created_at: Option<i64>,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    /// 置顶（仅列表排序偏好，不影响发布时间）。
    pub sticky: bool,
    pub url_path: String,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    /// 自定义字段（名称→值）；保存时整体替换。
    pub fields: Vec<(String, String)>,
    /// 新建时的作者 id。
    pub author_id: i64,
    pub modified_at: i64,
}

#[derive(Debug)]
pub enum WriteError {
    NotFound,
    Forbidden(String),
    /// 输入不合法或链接冲突（可展示给用户的中文原因）。
    Invalid(String),
    /// 数据库/内部错误。
    Db(String),
}

pub struct WriteOk {
    pub id: i64,
    pub created: bool,
    pub kind: String,
    pub title: String,
    pub slug: String,
    pub status: String,
    pub url: String,
    pub author_id: i64,
    pub created_at: i64,
    pub modified_at: i64,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    /// 传给 `action.post.*` 钩子的 JSON 载荷。
    pub payload: serde_json::Value,
}

/// 保存内容时写进修订历史的备注（普通保存与回滚都为固定备注，回滚本身由修订链体现）。
const NOTE_SAVE: &str = "";

/// `filter.post_input`：入库前对整条草稿做改写（未挂载该钩子的插件时零开销直接返回）。
/// 入参 / 返回同构：`{id,type,title,text,slug,status,allow_comment,category_ids,tag_ids,fields}`；
/// `id`、`type` 不可改；`status` 只采纳 post 的 `publish|draft|hidden|waiting`（页面不含 waiting）；
/// `category_ids`/`tag_ids` 追加已存在的分类/标签（未知 id 忽略）；`fields` 整体替换自定义字段。
/// 改写后继续走现有全部校验（标题、字段、链接冲突等）。
pub async fn apply_post_input(st: &Arc<AppState>, mut d: ContentDraft) -> ContentDraft {
    if !st.plugins.has_hook("filter.post_input") {
        return d;
    }
    let (cats, tags) = (
        repo::meta_list(&st.db, "category").await.unwrap_or_default(),
        repo::meta_list(&st.db, "tag").await.unwrap_or_default(),
    );
    let cat_ids: Vec<i64> = cats.iter().filter(|m| d.categories.iter().any(|n| n.trim() == m.name)).map(|m| m.id).collect();
    let tag_ids: Vec<i64> = tags.iter().filter(|m| d.tags.iter().any(|n| n.trim() == m.name)).map(|m| m.id).collect();
    let fields_json: Vec<serde_json::Value> = d.fields.iter().map(|(n, v)| json!({"name": n, "value": v})).collect();
    let input = json!({
        "id": d.id,
        "type": d.kind,
        "title": d.title,
        "text": d.text,
        "slug": d.slug,
        "status": d.status,
        "allow_comment": d.allow_comment != 0,
        "category_ids": cat_ids,
        "tag_ids": tag_ids,
        "fields": fields_json,
    });
    let out = st.plugins.run_filter("filter.post_input", &st.db, &input.to_string()).await;
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return d;
    };
    let Some(obj) = v.as_object() else { return d };
    if let Some(t) = obj.get("title").and_then(|x| x.as_str()) {
        d.title = t.to_string();
    }
    if let Some(t) = obj.get("text").and_then(|x| x.as_str()) {
        d.text = t.to_string();
    }
    if let Some(t) = obj.get("slug").and_then(|x| x.as_str()) {
        d.slug = t.to_string();
    }
    if let Some(s) = obj.get("status").and_then(|x| x.as_str()) {
        let ok = match d.kind.as_str() {
            "page" => matches!(s, "publish" | "draft" | "hidden"),
            _ => matches!(s, "publish" | "draft" | "hidden" | "waiting" | "scheduled"),
        };
        if ok {
            d.status = s.to_string();
        }
    }
    if let Some(b) = obj.get("allow_comment").and_then(|x| x.as_bool()) {
        d.allow_comment = if b { 1 } else { 0 };
    }
    if let Some(arr) = obj.get("fields").and_then(|x| x.as_array()) {
        let mut nf: Vec<(String, String)> = Vec::with_capacity(arr.len());
        for f in arr {
            let (Some(n), Some(val)) = (
                f.get("name").and_then(|x| x.as_str()),
                f.get("value").and_then(|x| x.as_str()),
            ) else {
                continue;
            };
            nf.push((n.to_string(), val.to_string()));
        }
        d.fields = nf;
    }
    // 分类/标签：返回 ids 里属于对应类型的元数据，按名称追加（去重）
    for (key, r#type, list) in [
        ("category_ids", "category", &mut d.categories),
        ("tag_ids", "tag", &mut d.tags),
    ] {
        let Some(ids) = obj.get(key).and_then(|x| x.as_array()) else { continue };
        for id in ids.iter().filter_map(|x| x.as_i64()) {
            let Ok(Some(m)) = repo::meta_by_id(&st.db, id).await else { continue };
            if m.r#type == r#type && !list.iter().any(|n| n.trim() == m.name) {
                list.push(m.name);
            }
        }
    }
    d
}

/// 保存内容（新建或更新）。不写审计日志——由调用方按自己的动作名（content.create / api.post.create 等）补记。
pub async fn content_write(
    st: &Arc<AppState>,
    actor_role: &str,
    actor_uid: i64,
    d: ContentDraft,
) -> Result<WriteOk, WriteError> {
    let kind_owned: String = if d.kind == "page" {
        "page".to_string()
    } else if d.kind == "post" {
        "post".to_string()
    } else if crate::site_ext::is_registered_type(&d.kind) {
        d.kind.clone()
    } else {
        return Err(WriteError::Invalid("内容类型不存在或对应的插件未启用".into()));
    };
    let kind: &str = kind_owned.as_str();
    let id = d.id;
    let existing = if id > 0 {
        match repo::content_by_id(&st.db, id).await.ok().flatten() {
            Some(c) if c.r#type == kind => Some(c),
            _ => return Err(WriteError::NotFound),
        }
    } else {
        None
    };
    if let Some(c) = &existing {
        if actor_role == "author" && c.author_id != actor_uid {
            return Err(WriteError::Forbidden("作者只能编辑自己的文章".into()));
        }
    }
    // 入库前整条改写的钩子（filter.post_input）：只对声明了该钩子的插件生效
    let d = apply_post_input(st, d).await;
    let title_in = d.title.trim().to_string();
    if title_in.is_empty() {
        return Err(WriteError::Invalid("标题不能为空".into()));
    }
    // 自定义字段：去空白、同名后者覆盖、校验名称/长度/数量（错误消息可直接展示）。
    let fields = match repo::normalize_fields(&d.fields) {
        Ok(f) => f,
        Err(m) => return Err(WriteError::Invalid(m)),
    };
    // 已注册自定义类型：按类型定义校验字段（必填 + 字段类型），未在定义里的自定义字段不限制。
    if let Some(def) = crate::site_ext::type_def(kind) {
        for f in &def.fields {
            let val = fields.iter().find(|(n, _)| n == &f.key).map(|(_, v)| v.as_str()).unwrap_or("");
            if let Err(m) = f.validate_value(val) {
                return Err(WriteError::Invalid(m));
            }
        }
    }
    // 过滤器协议（§11.4）：input = {"post_id", "<field>"}；返回 {"<field>": "…"}（裸字符串也兼容）。
    let title_arg = json!({"post_id": id, "title": title_in}).to_string();
    let title_out = st.plugins.run_filter("filter.title", &st.db, &title_arg).await;
    let title = pagella_plugin::filter_field(&title_out, "title").unwrap_or_else(|| title_in.clone());
    let slug_raw = d.slug.trim().to_string();
    let mut base = if slug_raw.is_empty() {
        slugify_ascii(&title_in)
    } else {
        slugify_ascii(&slug_raw)
    };
    if base.is_empty() {
        base = if kind == "post" {
            format!("post-{}", now())
        } else {
            format!("page-{}", now())
        };
    }
    let mut slug = base.clone();
    let mut n = 2;
    while repo::slug_exists(&st.db, kind, &slug, if id > 0 { Some(id) } else { None })
        .await
        .unwrap_or(false)
    {
        slug = format!("{base}-{n}");
        n += 1;
        if n > 500 {
            break;
        }
    }
    let created_at = d
        .created_at
        .or_else(|| existing.as_ref().map(|c| c.created_at))
        .unwrap_or_else(now);
    let allow_comment = if d.allow_comment != 0 { 1 } else { 0 };
    let password = d.password.trim().to_string();
    let template = d.template.trim().to_string();
    let sort_order = d.sort_order;
    let sticky = d.sticky;
    let cover_media_id = d.cover_media_id;
    // 自定义链接：留空 = 按站点永久链接模板自动生成；非空则校验并归一化（补前导/尾斜杠等）。
    let url_path = match pagella_core::permalink::validate_custom_url_path(&d.url_path) {
        Ok(v) => v,
        Err(e) => return Err(WriteError::Invalid(format!("自定义链接不合法：{e}"))),
    };
    let text = d.text;
    let status_in = d.status.trim().to_string();
    let status = if ["publish", "draft", "hidden", "waiting", "scheduled"].contains(&status_in.as_str()) {
        status_in.as_str()
    } else {
        "draft"
    };
    if status == "scheduled" && kind == "page" {
        return Err(WriteError::Invalid("页面不支持定时发布".into()));
    }

    // 渲染（写路径）：markdown → 高亮/锚点/图片 → ammonia → filter.content → 摘要
    let rendered = render_markdown(&text);
    let content_arg = json!({"post_id": id, "html": rendered.html}).to_string();
    let content_out = st.plugins.run_filter("filter.content", &st.db, &content_arg).await;
    let html = pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone());
    let excerpt_raw = excerpt_from_html(&html, 150);
    let excerpt_arg = json!({"post_id": id, "excerpt": excerpt_raw}).to_string();
    let excerpt_out = st.plugins.run_filter("filter.excerpt", &st.db, &excerpt_arg).await;
    let excerpt = pagella_plugin::filter_field(&excerpt_out, "excerpt").unwrap_or(excerpt_raw);
    let plugin_ids = st.plugins.content_filter_ids();
    let hh = html_hash(&text, &plugin_ids);
    let t = d.modified_at;
    let site = st.site_opts();
    let tz_perm = tz_parse(&site.tz_name()).unwrap_or(chrono_tz::UTC);
    let pattern_cur = site.get_or("permalink_pattern", "/{slug}/");
    // 分类与标签先落元数据：链接冲突校验要先知道本篇首个分类（按 sort_order, id 最小）的 slug。
    let mut meta_ids: Vec<i64> = Vec::new();
    let mut cat_metas: Vec<pagella_core::models::Meta> = Vec::new();
    for name in &d.categories {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if let Ok((mid, created)) = repo::meta_find_or_create_ex(&st.db, "category", name).await {
            if created && st.plugins.has_hook("action.meta.created") {
                let slug = repo::meta_by_id(&st.db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                let ev = json!({"type": "category", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                st.plugins.run_action("action.meta.created", &st.db, &ev.to_string()).await;
            }
            if let Ok(Some(m)) = repo::meta_by_id(&st.db, mid).await {
                if !cat_metas.iter().any(|x| x.id == m.id) {
                    cat_metas.push(m);
                }
            }
            if !meta_ids.contains(&mid) {
                meta_ids.push(mid);
            }
        }
    }
    for name in &d.tags {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if let Ok((mid, created)) = repo::meta_find_or_create_ex(&st.db, "tag", name).await {
            if created && st.plugins.has_hook("action.meta.created") {
                let slug = repo::meta_by_id(&st.db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                let ev = json!({"type": "tag", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                st.plugins.run_action("action.meta.created", &st.db, &ev.to_string()).await;
            }
            if !meta_ids.contains(&mid) {
                meta_ids.push(mid);
            }
        }
    }
    let first_cat_slug = cat_metas
        .iter()
        .min_by_key(|m| (m.sort_order, m.id))
        .map(|m| m.slug.clone())
        .unwrap_or_default();
    // 链接冲突校验：本篇的有效链接（自定义优先，否则按模板生成）不能与其他任何内容的有效链接相同。
    let cand_url = {
        let spec = pagella_core::permalink::LinkSpec {
            id,
            r#type: kind,
            slug: &slug,
            url_path: &url_path,
            created_at,
        };
        pagella_core::permalink::permalink(&spec, &pattern_cur, tz_perm, &first_cat_slug)
    };
    let old_url: Option<String> = match &existing {
        Some(c) => {
            let old_cat = repo::first_category_slugs(&st.db, &[c.id])
                .await
                .ok()
                .and_then(|m| m.get(&c.id).cloned())
                .unwrap_or_default();
            Some(render_public::permalink(c, &site, &old_cat))
        }
        None => None,
    };
    {
        let links = repo::content_links_all(&st.db).await.unwrap_or_default();
        let other_ids: Vec<i64> = links.iter().filter(|r| r.id != id).map(|r| r.id).collect();
        if !other_ids.is_empty() {
            let ocats = repo::first_category_slugs(&st.db, &other_ids).await.unwrap_or_default();
            for r in links.iter().filter(|r| r.id != id) {
                let oc = ocats.get(&r.id).map(String::as_str).unwrap_or("");
                let ospec = pagella_core::permalink::LinkSpec {
                    id: r.id,
                    r#type: &r.r#type,
                    slug: &r.slug,
                    url_path: &r.url_path,
                    created_at: r.created_at,
                };
                if pagella_core::permalink::permalink(&ospec, &pattern_cur, tz_perm, oc) == cand_url {
                    return Err(WriteError::Invalid(format!(
                        "链接 {cand_url} 已被《{}》占用，请修改自定义链接、slug 或分类。",
                        r.title
                    )));
                }
            }
        }
    }
    // 更新前把旧版本存入修订历史（与最新一条修订内容相同则去重）。
    if let Some(c) = &existing {
        let old_fields: Vec<(String, String)> = repo::fields_for_content(&st.db, c.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect();
        if let Err(e) = repo::revision_snapshot(&st.db, c, &old_fields, actor_uid, NOTE_SAVE).await {
            return Err(WriteError::Db(format!("保存修订历史失败：{e:#}")));
        }
    }
    let cid = if let Some(c) = &existing {
        let upd = repo::ContentUpdate {
            title: title.clone(),
            title_raw: title_in.clone(),
            slug: slug.clone(),
            status: status.to_string(),
            text: text.clone(),
            html: html.clone(),
            html_hash: hh.clone(),
            excerpt: excerpt.clone(),
            allow_comment,
            password: password.clone(),
            template: template.clone(),
            sort_order,
            cover_media_id,
            url_path: url_path.clone(),
            created_at: c.created_at,
            modified_at: t,
        };
        if let Err(e) = repo::content_update(&st.db, c.id, &upd).await {
            return Err(WriteError::Db(format!("更新失败：{e:#}")));
        }
        c.id
    } else {
        let input = repo::ContentInput {
            title: title.clone(),
            title_raw: title_in.clone(),
            slug: slug.clone(),
            r#type: kind.to_string(),
            status: status.to_string(),
            author_id: d.author_id,
            created_at,
            modified_at: t,
            text: text.clone(),
            html: html.clone(),
            html_hash: hh.clone(),
            excerpt: excerpt.clone(),
            allow_comment,
            password: password.clone(),
            template: template.clone(),
            sort_order,
            cover_media_id,
            url_path: url_path.clone(),
        };
        match repo::content_create(&st.db, &input).await {
            Ok(c) => c,
            Err(e) => return Err(WriteError::Db(format!("创建失败：{e:#}"))),
        }
    };
    let _ = repo::set_rels(&st.db, cid, &meta_ids).await;
    if let Err(e) = repo::fields_set(&st.db, cid, &fields).await {
        return Err(WriteError::Db(format!("保存自定义字段失败：{e:#}")));
    }
    if let Err(e) = repo::content_set_sticky(&st.db, cid, sticky).await {
        return Err(WriteError::Db(format!("保存置顶状态失败：{e:#}")));
    }
    let _ = repo::meta_recount_all(&st.db).await;
    let _ = st.bump_epoch().await;
    let rels = repo::rels_for_content(&st.db, cid).await.unwrap_or_default();
    let cats: Vec<String> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
    let tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
    let saved = repo::content_by_id(&st.db, cid).await.ok().flatten();
    let url_now = match &saved {
        Some(c) => render_public::permalink(c, &site, render_public::first_category_slug(&rels)),
        None => cand_url.clone(),
    };
    let payload = match &saved {
        Some(c) => json!({
            "id": cid, "title": title, "slug": slug, "url": url_now,
            "status": status, "author_id": c.author_id, "created_at": c.created_at,
            "categories": cats, "tags": tags,
        }),
        None => json!({"id": cid, "title": title, "slug": slug, "status": status, "categories": cats, "tags": tags}),
    };
    let created = existing.is_none();
    if created {
        if status == "publish" {
            st.plugins.run_action("action.post.published", &st.db, &payload.to_string()).await;
        } else {
            // 新建即为草稿/隐藏/待审：发状态流转事件，from = "none"
            let ev = json!({
                "post_id": cid, "type": kind, "from": "none", "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins.run_action("action.post.status_changed", &st.db, &ev.to_string()).await;
        }
    } else {
        st.plugins.run_action("action.post.updated", &st.db, &payload.to_string()).await;
        let old_status = existing.as_ref().map(|c| c.status.as_str()).unwrap_or("");
        if old_status != status {
            let ev = json!({
                "post_id": cid, "type": kind, "from": old_status, "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins.run_action("action.post.status_changed", &st.db, &ev.to_string()).await;
        }
    }
    // 有效链接或发布状态变化时整体轮换静态目录：旧链接的静态页（含 .br）随旧目录一起退休，不会继续被 Nginx 直出。
    if let Some(c) = &saved {
        let new_url = render_public::permalink(c, &site, render_public::first_category_slug(&rels));
        let link_changed = old_url.as_deref() != Some(new_url.as_str());
        let visible_changed = existing
            .as_ref()
            .map(|e| (e.status == "publish") != (c.status == "publish"))
            .unwrap_or(c.status == "publish");
        if link_changed || visible_changed {
            let _ = static_pages::rotate_to_old(st);
        }
    }
    st.spawn_static_rebuild();
    let (author_id, created_ts, modified_ts) = match &saved {
        Some(c) => (c.author_id, c.created_at, c.modified_at),
        None => (if created { d.author_id } else { 0 }, created_at, t),
    };
    Ok(WriteOk {
        id: cid,
        created,
        kind: kind.to_string(),
        title,
        slug,
        status: status.to_string(),
        url: url_now,
        author_id,
        created_at: created_ts,
        modified_at: modified_ts,
        categories: cats,
        tags,
        payload,
    })
}

/// 把内容回滚到指定修订：以当前内容为底（分类/标签/评论开关/密码/排序/封面保持不变），
/// 用修订里的标题/正文/状态/链接/模板/自定义字段覆盖；回滚前的当前版本会自动进入修订历史。
/// 权限检查由调用方完成（后台按作者归属，API 按 `can_view`）。
pub async fn restore_revision(
    st: &Arc<AppState>,
    actor_role: &str,
    actor_uid: i64,
    id: i64,
    rid: i64,
) -> Result<WriteOk, WriteError> {
    let Some(ex) = repo::content_by_id(&st.db, id).await.ok().flatten() else {
        return Err(WriteError::NotFound);
    };
    let Some(rev) = repo::revision_by_id(&st.db, id, rid).await.ok().flatten() else {
        return Err(WriteError::NotFound);
    };
    let rels = repo::rels_for_content(&st.db, id).await.unwrap_or_default();
    let categories: Vec<String> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
    let tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
    let draft = ContentDraft {
        id,
        kind: ex.r#type.clone(),
        title: if rev.title_raw.is_empty() { rev.title.clone() } else { rev.title_raw.clone() },
        slug: rev.slug.clone(),
        text: rev.text.clone(),
        status: rev.status.clone(),
        created_at: None,
        allow_comment: ex.allow_comment,
        password: ex.password.clone(),
        template: rev.template.clone(),
        sort_order: ex.sort_order,
        cover_media_id: ex.cover_media_id,
        sticky: ex.sticky != 0,
        url_path: rev.url_path.clone(),
        categories,
        tags,
        fields: repo::fields_from_json(&rev.fields_json),
        author_id: ex.author_id,
        modified_at: now(),
    };
    content_write(st, actor_role, actor_uid, draft).await
}
