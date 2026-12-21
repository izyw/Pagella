//! 内容保存写路径（后台表单与 JSON API 共用）：
//! 过滤器 → Markdown 渲染 → 摘要 → slug 去重 → 分类/标签 → 链接冲突校验 → 落库 → 关联 → 缓存/静态页失效。

use std::sync::Arc;

use pagella_core::models::Meta;
use pagella_core::repo;
use pagella_core::util::{now, slugify_ascii};
use pagella_render::{excerpt_from_html, extract_sections, html_hash, render_markdown_hooked, sanitize, RenderHooks};
use serde_json::{json, Map, Value};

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
    /// 内容语言（空串 = 站点默认；B3 内容翻译）。
    pub lang: String,
    /// 翻译关联键（同键不同语言的译文互相关联；空串 = 不参与翻译组）。
    pub translation_key: String,
    /// 额外旧链接（A4；保存时与历史旧链接一同登记到 content_redirects）。
    pub aliases: Vec<String>,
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
    /// 写路径渲染告警（未找到的内部引用/短代码超限等），回显给作者。
    pub warnings: Vec<String>,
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
    let mut d = apply_post_input(st, d).await;
    // B6：新建时的默认字段-值（options.content_defaults，按类型/分类键）与正文骨架（options.archetype.<kind>）
    if existing.is_none() {
        if d.text.trim().is_empty() {
            let akey = if kind == "page" { "archetype.page".to_string() } else { format!("archetype.{kind}") };
            if let Ok(Some(tpl)) = repo::opt_get(&st.db, &akey).await {
                d.text = tpl;
            }
        }
        if let Ok(Some(raw)) = repo::opt_get(&st.db, "content_defaults").await {
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&raw) {
                let mut groups: Vec<String> = vec![kind.to_string()];
                if kind == "post" {
                    groups.push("post".to_string());
                }
                for g in groups {
                    if let Some(serde_json::Value::Object(defs)) = map.get(&g) {
                        for (k, v) in defs {
                            if !d.fields.iter().any(|(n, _)| n.trim() == k.trim()) {
                                let val = match v {
                                    serde_json::Value::String(sv) => sv.clone(),
                                    other => other.to_string(),
                                };
                                d.fields.push((k.clone(), val));
                            }
                        }
                    }
                }
            }
        }
    }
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

    // 渲染（写路径）：短代码/渲染钩子/内部引用 → 高亮/锚点/图片 → ammonia → filter.content → 摘要
    let site_pre = st.site_opts();
    let mut text = text;
    let (text_rewritten, att_ids) = rewrite_attachment_refs(st, cid_hint(existing.as_ref()), &text).await;
    text = text_rewritten;
    let refs = preload_refs(st, &text, &site_pre).await;
    // 图片宽高预留：块外预查本站媒体尺寸并备好回调，
    // 块内渲染时注入 render 的 thread-local，<img> 会带 width/height，
    // 浏览器据此算 aspect-ratio 避免 CLS。尺寸表在块外构造，避免借用冲突。
    let media_size_arc = build_media_size_lookup(st, &text).await;
    let (rendered, warnings, links) = render_body_with_hooks(
        st,
        &d.lang,
        id,
        &title,
        &slug,
        &fields,
        &site_pre,
        &text,
        &refs,
        media_size_arc,
    );
    let content_arg = json!({"post_id": id, "html": rendered.html}).to_string();
    let content_out = st.plugins.run_filter("filter.content", &st.db, &content_arg).await;
    // 审计 #6 补漏：插件输出入库前强制二次清洗（与 render_markdown_with 口径一致），
    // 否则恶意/有 bug 的 filter 插件可注入 <script>/事件属性造成存储型 XSS。
    let html_raw = sanitize(&pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone()));
    // 分块必须在最终清洗之后做：sanitize 会剥掉 div.story（类名虽在白名单，二次清洗经插件后仍可能丢结构）。
    // 先拆掉可能残留的旧包裹再统一分块，避免嵌套。
    // chunk_story 幂等：入参若已带旧包裹会先按 div 嵌套配对拆包再分块，不会留下多余的 </div>。
    let html = pagella_render::chunk_story(&html_raw);
    let excerpt_raw = excerpt_from_html(&html, 150);
    let excerpt_arg = json!({"post_id": id, "excerpt": excerpt_raw}).to_string();
    let excerpt_out = st.plugins.run_filter("filter.excerpt", &st.db, &excerpt_arg).await;
    let excerpt = pagella_plugin::filter_field(&excerpt_out, "excerpt").unwrap_or(excerpt_raw);
    let plugin_ids = st.plugins.content_filter_ids();
    let hh = html_hash(&text, &plugin_ids);
    let t = d.modified_at;
    let site = st.site_opts();
    let tz_perm = site.tz();
    let pattern_cur = site.get_or("permalink_pattern", "/{slug}/");
    // 分类与标签先落元数据：链接冲突校验要先知道本篇首个分类（按 sort_order, id 最小）的 slug。
    let (meta_ids, cat_metas) = ensure_meta_terms(st, &d.categories, &d.tags).await;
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
    let old_url: Option<String> = previous_permalink(st, existing.as_ref(), &site).await;
    // 增量静态路径需要「保存前」的分类/标签关联：set_rels 落库后旧集不可再取，
    // 故在此快照（更新才有；新建为空）。仅一次查询，且只在后续走增量分支时用。
    let old_rels_before_write: Vec<Meta> = match &existing {
        Some(c) => repo::rels_for_content(&st.db, c.id).await.unwrap_or_default(),
        None => Vec::new(),
    };
    assert_link_available(
        st, id, kind, &slug, &url_path, created_at, &pattern_cur, tz_perm, &first_cat_slug,
    )
    .await?;
    // 更新前把旧版本存入修订历史（与最新一条修订内容相同则去重）。
    snapshot_previous_revision(st, existing.as_ref(), actor_uid).await?;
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
            lang: d.lang.trim().to_string(),
            translation_key: d.translation_key.trim().to_string(),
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
            lang: d.lang.trim().to_string(),
            translation_key: d.translation_key.trim().to_string(),
        };
        match repo::content_create(&st.db, &input).await {
            Ok(c) => c,
            Err(e) => return Err(WriteError::Db(format!("创建失败：{e:#}"))),
        }
    };
    if let Err(e) = repo::set_rels(&st.db, cid, &meta_ids).await {
        return Err(WriteError::Db(format!("保存分类/标签关联失败：{e:#}")));
    }
    if let Err(e) = repo::fields_set(&st.db, cid, &fields).await {
        return Err(WriteError::Db(format!("保存自定义字段失败：{e:#}")));
    }
    if let Err(e) = repo::content_set_sticky(&st.db, cid, sticky).await {
        return Err(WriteError::Db(format!("保存置顶状态失败：{e:#}")));
    }
    // 附件归属（B5）：正文中改写命中的媒体与封面归属到本篇。
    // 媒体归属是可事后修复的次要关联，失败只告警（带 cid 上下文），不让整篇保存失败。
    for mid in att_ids {
        if let Err(e) = repo::media_set_owner(&st.db, mid, cid).await {
            tracing::warn!("内容 {cid} 的正文附件 media {mid} 归属写入失败（正文已保存，附件归属待修复）: {e:#}");
        }
    }
    if let Some(cmid) = cover_media_id {
        if let Err(e) = repo::media_set_owner(&st.db, cmid, cid).await {
            tracing::warn!("内容 {cid} 的封面 media {cmid} 归属写入失败（正文已保存，封面归属待修复）: {e:#}");
        }
    }
    // 内部引用链接表（A3）
    if let Err(e) = repo::links_replace(&st.db, cid, &links).await {
        return Err(WriteError::Db(format!("保存内部引用链接失败：{e:#}")));
    }
    // 正文分节索引（B2 搜索定位）
    let secs = extract_sections(&html);
    if let Err(e) = repo::sections_replace(&st.db, cid, &secs).await {
        return Err(WriteError::Db(format!("保存正文分节索引失败：{e:#}")));
    }
    // 相关内容（B4）
    let related = compute_related(st, cid, &cat_metas, &d.tags).await;
    if let Err(e) = repo::related_replace(&st.db, cid, &related).await {
        return Err(WriteError::Db(format!("保存相关内容失败：{e:#}")));
    }
    // 分类/标签计数是派生数据：失败可事后重算，只告警不阻断保存。
    if let Err(e) = repo::meta_recount_all(&st.db).await {
        tracing::warn!("内容 {cid} 保存后重算分类/标签计数失败（计数待下次重算修复）: {e:#}");
    }
    // 缓存 epoch：递增失败会让旧缓存继续命中，视为保存未完全生效，向上报错。
    if let Err(e) = st.bump_epoch().await {
        return Err(WriteError::Db(format!("刷新内容缓存版本失败：{e:#}")));
    }
    let rels = repo::rels_for_content(&st.db, cid).await.unwrap_or_default();
    let cats: Vec<String> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.name.clone()).collect();
    let tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.clone()).collect();
    let saved = repo::content_by_id(&st.db, cid).await.ok().flatten();
    let url_now = match &saved {
        Some(c) => render_public::permalink(c, &site, render_public::first_category_slug(&rels)),
        None => cand_url.clone(),
    };
    // 旧链接登记（A4）：链接变化时把旧的规范路径自动登记为 301 跳转，再并入作者手填的旧链接
    save_redirect_aliases(st, cid, old_url.as_deref(), &url_now, &d.aliases).await?;
    let payload = match &saved {
        Some(c) => json!({
            "id": cid, "title": title, "slug": slug, "url": url_now,
            "status": status, "author_id": c.author_id, "created_at": c.created_at,
            "categories": cats, "tags": tags,
        }),
        None => json!({"id": cid, "title": title, "slug": slug, "status": status, "categories": cats, "tags": tags}),
    };
    let created = existing.is_none();
    let old_status = existing.as_ref().map(|c| c.status.as_str());
    emit_saved_events(
        st, created, old_status, cid, kind, status, &payload, actor_uid, actor_role,
    )
    .await;
    // 静态页失效（审计 #7 增量）：链接/可见性变化时轮换整目录 + 全站重建（轮换后目录为空，
    // 增量路径必然缺页，必须全量）；仅正文等内容变更走增量路径集合（5s 防抖队列）；
    // 拿不到路径上下文（如 saved 缺失/非文章纯草稿更新无受影响已发布页）回退全站。
    // 注：link_changed 本身也会走轮换分支（旧链接静态页随旧目录退休、跳转页由全量生成），
    // 故能进增量分支的已发布更新链接必然未变；纯函数里仍含 old_url 以覆盖语义完备性与单测。
    rebuild_after_save(
        st,
        saved.as_ref(),
        existing.as_ref(),
        old_url.as_deref(),
        &old_rels_before_write,
        &site,
        &rels,
    )
    .await;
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
        warnings,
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
        lang: ex.lang.clone(),
        translation_key: ex.translation_key.clone(),
        aliases: Vec::new(),
    };
    content_write(st, actor_role, actor_uid, draft).await
}


// ---------------------------------------------------------------------------
// 写路径扩展辅助（A3/A4/B4/B5）
// ---------------------------------------------------------------------------

fn cid_hint(existing: Option<&pagella_core::models::Content>) -> i64 {
    existing.map(|c| c.id).unwrap_or(0)
}

/// 预解析正文中所有 `ref:` / `relref:` / 短代码 `ref` 目标 → `(id, 规范 URL)` 映射。
/// 闭包回调只能是同步的，所以渲染前一次性查库构建映射表。
async fn preload_refs(
    st: &Arc<AppState>,
    text: &str,
    site: &crate::SiteOptions,
) -> std::collections::HashMap<String, (i64, String)> {
    let mut map = std::collections::HashMap::new();
    for key in collect_ref_keys(text) {
        if map.contains_key(&key) {
            continue;
        }
        let found: Option<pagella_core::models::Content> = match key.parse::<i64>() {
            Ok(n) => repo::content_by_id(&st.db, n).await.ok().flatten(),
            Err(_) => {
                let mut f = repo::content_by_slug(&st.db, "post", &key).await.ok().flatten();
                if f.is_none() {
                    f = repo::content_by_slug(&st.db, "page", &key).await.ok().flatten();
                }
                f
            }
        };
        if let Some(c) = found {
            if c.status == "publish" || c.status == "hidden" {
                let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
                let cat = render_public::first_category_slug(&rels).to_string();
                let url = render_public::permalink(&c, site, &cat);
                map.insert(key, (c.id, url));
            }
        }
    }
    map
}

/// 从正文扫描所有内部引用键（`ref:x`、`relref:x`、`{{< ref "x" >}}`）。
fn collect_ref_keys(text: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let is_key_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.') || b >= 0x80;
    let mut i = 0usize;
    while i < bytes.len() {
        if !text.is_char_boundary(i) {
            i += 1;
            continue;
        }
        // 1) ref: / relref:
        if text[i..].starts_with("ref:") || text[i..].starts_with("relref:") {
            let start = i + if text[i..].starts_with("relref:") { 7 } else { 4 };
            let mut j = start;
            while j < bytes.len() && is_key_char(bytes[j]) && bytes[j] != b')' && bytes[j] != b']' {
                j += 1;
            }
            // 去掉尾部的 '/' 前允许保留
            let k = text[start..j].trim().trim_matches('/').to_string();
            if !k.is_empty() && !keys.contains(&k) {
                keys.push(k);
            }
            i = j.max(i + 1);
            continue;
        }
        // 2) 短代码 {{< ref "x" >}} / {{% relref x %}}
        for pat in ["{{< ref", "{{< relref", "{{% ref", "{{% relref"] {
            if text[i..].starts_with(pat) {
                let open_end = text[i..].find(if pat.starts_with("{{<") { ">}}" } else { "%}}" });
                if let Some(rel) = open_end {
                    let inner = &text[i + pat.len()..i + rel];
                    let arg = inner.trim().trim_start_matches(',');
                    let k = if let Some(q) = arg.find('"') {
                        let rest = &arg[q + 1..];
                        rest[..rest.find('"').unwrap_or(rest.len())].to_string()
                    } else {
                        arg.split_whitespace().next().unwrap_or("").to_string()
                    };
                    let k = k.trim().to_string();
                    if !k.is_empty() && !keys.contains(&k) {
                        keys.push(k);
                    }
                }
            }
        }
        i += 1;
    }
    keys
}

/// 正文中 `./file.png` 形式的相对附件引用改写为 `/media/<实际路径>`（B5），返回改写后的正文与命中的媒体 id。
async fn rewrite_attachment_refs(st: &Arc<AppState>, cid: i64, text: &str) -> (String, Vec<i64>) {
    let mut out = String::with_capacity(text.len());
    let mut ids: Vec<i64> = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("](./") {
        let after = &rest[pos + 4..];
        let Some(end) = after.find(')') else { break };
        let name = &after[..end];
        if name.contains('/') || name.is_empty() {
            out.push_str(&rest[..pos + 4]);
            rest = after;
            continue;
        }
        // 先找本篇附件，再回退到任意路径以文件名结尾的媒体
        let mut hit: Option<(i64, String)> = None;
        if cid > 0 {
            if let Ok(list) = repo::media_by_owner(&st.db, cid).await {
                for m in list {
                    if m.path.rsplit('/').next() == Some(name) {
                        hit = Some((m.id, m.path.clone()));
                        break;
                    }
                }
            }
        }
        if hit.is_none() {
            let like = format!("%/{}", name.replace('%', "\\%").replace('_', "\\_"));
            if let Ok(Some(row)) = sqlx::query_as::<_, pagella_core::models::Media>(
                "SELECT * FROM media WHERE path LIKE ? ESCAPE '\\' ORDER BY id DESC LIMIT 1",
            )
            .bind(&like)
            .fetch_optional(&st.db.pool)
            .await
            {
                hit = Some((row.id, row.path));
            }
        }
        out.push_str(&rest[..pos]);
        match hit {
            Some((mid, path)) => {
                out.push_str("](/media/");
                out.push_str(&path);
                out.push(')');
                if !ids.contains(&mid) {
                    ids.push(mid);
                }
            }
            None => out.push_str("](./"),
        }
        rest = after[end..].strip_prefix(')').unwrap_or(&after[end..]);
    }
    out.push_str(rest);
    (out, ids)
}

/// 相关内容打分（B4）：标签交集×3 + 同分类×2 + 标题/摘要 trigram 相似 + 时间衰减。
async fn compute_related(
    st: &Arc<AppState>,
    cid: i64,
    cats: &[pagella_core::models::Meta],
    tags: &[String],
) -> Vec<(i64, f64)> {
    let my_tag_slugs: Vec<String> = tags.iter().map(|t| {
        // 标签 meta 刚创建，按名称查 slug 成本高：用名称小写近似
        t.trim().to_lowercase()
    }).filter(|t| !t.is_empty()).collect();
    let my_cat_ids: Vec<i64> = cats.iter().map(|m| m.id).collect();
    let cur = match repo::content_by_id(&st.db, cid).await.ok().flatten() {
        Some(c) => c,
        None => return Vec::new(),
    };
    let my_text = format!("{} {} {}", cur.title, cur.excerpt, pagella_render::strip_html(&cur.html));
    let my_tri = trigram_set(&my_text);
    let Ok(cands) = repo::all_published_for_static(&st.db).await else { return Vec::new() };
    let mut scored: Vec<(i64, f64)> = Vec::new();
    let now_ts = now();
    for c in cands.into_iter().filter(|c| c.id != cid && c.r#type == "post") {
        let rels = repo::rels_for_content(&st.db, c.id).await.unwrap_or_default();
        let c_tags: Vec<String> = rels.iter().filter(|m| m.r#type == "tag").map(|m| m.name.trim().to_lowercase()).collect();
        let c_cats: Vec<i64> = rels.iter().filter(|m| m.r#type == "category").map(|m| m.id).collect();
        let shared_tags = my_tag_slugs.iter().filter(|t| c_tags.contains(t)).count() as f64;
        let shared_cats = my_cat_ids.iter().filter(|id| c_cats.contains(id)).count() as f64;
        let other_text = format!("{} {} {}", c.title, c.excerpt, pagella_render::strip_html(&c.html));
        let other_tri = trigram_set(&other_text);
        let sim = if my_tri.is_empty() || other_tri.is_empty() {
            0.0
        } else {
            let inter = my_tri.iter().filter(|t| other_tri.contains(*t)).count() as f64;
            let union = (my_tri.len() + other_tri.len()) as f64 - inter;
            if union > 0.0 { inter / union } else { 0.0 }
        };
        let age_days = ((now_ts - c.created_at).max(0) as f64) / 86400.0;
        let decay = 1.0 / (1.0 + age_days / 180.0);
        let score = shared_tags * 3.0 + shared_cats * 2.0 + sim * 4.0;
        if score > 0.2 {
            scored.push((c.id, score * (0.5 + 0.5 * decay)));
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(10);
    scored
}

/// 内容保存后受影响的静态页规范路径集合（纯函数，便于单测）。
///
/// 入参口径与 `AppState::schedule_static_paths` 一致：元素都是带尾斜杠的规范路径
/// （如 `/`、`/archives/`、`/category/<slug>/`、`/tag/<slug>/`、单篇 permalink），
/// 与 `public::comment_static_paths` 的用法相同。
///
/// 规则（审计 #7 增量静态重建）：
/// - 仅正文等内容变更（链接与可见性不变，调用方已单独处理轮换+全站分支）走本函数；
/// - 本篇新旧规范路径（旧链接可能只剩跳转页，也一并重渲染以刷新跳转目标）；
/// - 文章（`type == "post"`）：首页 `/`、归档 `/archives/` 与年月归档第一页、
///   本篇分类/标签第一页、用新旧关联并集（改分类/标签时旧页也要刷新）；
/// - 相邻篇（prev/next）的规范路径（标题/链接变化会改其导航卡片）；
/// - 非 publish 的新建/存草稿：单篇页不在静态集合中，返回空集——但调用方只有在
///   可见性未变（旧也是非 publish）时才走增量；新建 publish 属于 visible_changed，
///   由调用方走轮换+全站，不进本函数。
///   路径去重并排序，保证结果确定性（单测可精确断言）。
#[allow(clippy::too_many_arguments)]
fn incremental_static_paths(
    is_post: bool,
    published: bool,
    new_url: Option<&str>,
    old_url: Option<&str>,
    new_metas: &[Meta],
    old_metas: &[Meta],
    year_month: Option<(i32, u32)>,
    neighbor_urls: &[&str],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    fn push(out: &mut Vec<String>, p: &str) {
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    if published {
        if let Some(u) = new_url {
            push(&mut out, u);
        }
        if let Some(u) = old_url {
            push(&mut out, u);
        }
    }
    if is_post {
        push(&mut out, "/");
        push(&mut out, "/archives/");
        push(&mut out, "/tags/");
        if let Some((y, m)) = year_month {
            out.push(format!("/archives/{y}/"));
            out.push(format!("/archives/{y}/{m:02}/"));
        }
        for meta in new_metas.iter().chain(old_metas.iter()) {
            match meta.r#type.as_str() {
                "category" => out.push(format!("/category/{}/", meta.slug)),
                "tag" => out.push(format!("/tag/{}/", meta.slug)),
                _ => {}
            }
        }
        for u in neighbor_urls {
            push(&mut out, u);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn trigram_set(s: &str) -> std::collections::HashSet<String> {
    let lower = s.to_lowercase();
    let chars: Vec<char> = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let mut set = std::collections::HashSet::new();
    if chars.len() < 3 {
        if !chars.is_empty() {
            set.insert(chars.iter().collect::<String>());
        }
        return set;
    }
    for w in chars.windows(3) {
        set.insert(w.iter().collect::<String>());
    }
    set
}

async fn build_media_size_lookup(
    st: &Arc<AppState>,
    text: &str,
) -> std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync> {
    let mut m: std::collections::HashMap<String, (i64, i64)> = std::collections::HashMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
for part in text.split("/media/").skip(1) {
    let rel: String = part.chars().take_while(|c| !matches!(c, ' ' | '"' | '\'' | ')' | ']' | '>' | '?' | '#')).collect();
    if !rel.is_empty() && seen.insert(rel.clone()) {
        let p1 = format!("/media/{rel}");
        if let Ok(Some(mrow)) = repo::media_by_path(&st.db, &p1).await {
            m.insert(rel.clone(), (mrow.width, mrow.height));
        } else if let Ok(Some(mrow)) = repo::media_by_path(&st.db, &rel).await {
            m.insert(rel.clone(), (mrow.width, mrow.height));
        }
        let _ = &rel;
    }
}
    let m = std::sync::Arc::new(m);
    std::sync::Arc::new(move |src: &str| {
        let key = src.strip_prefix("/media/").unwrap_or(src);
        m.get(key).copied()
    })
}

#[allow(clippy::too_many_arguments)]
fn render_body_with_hooks(
    st: &Arc<AppState>,
    lang: &str,
    id: i64,
    title: &str,
    slug: &str,
    fields: &[(String, String)],
    site_pre: &crate::SiteOptions,
    text: &str,
    refs: &std::collections::HashMap<String, (i64, String)>,
    media_size_arc: std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync>,
) -> (pagella_render::Rendered, Vec<String>, Vec<(i64, String)>) {
let rt = st.themes.runtime();
let fields_obj: Map<String, Value> = fields.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
let base_ctx = json!({
    "site": {
        "name": site_pre.get_or("site_name", "Pagella"),
        "url": site_pre.get_or("site_url", ""),
        "locale": site_pre.get_or("locale", "zh-CN"),
    },
    "post": {
        "id": id,
        "title": title,
        "slug": slug,
        "lang": lang,
        "fields": fields_obj,
    },
    "page": {
        "title": title,
        "slug": slug,
        "lang": lang,
        "fields": fields_obj,
    },
    "fields": fields_obj,
});
let base_sc = base_ctx.clone();
let shortcode_cb = move |name: &str, args: &[String], kwargs: &Map<String, Value>, inner: &str, depth: u8| -> Option<String> {
    let tpl = format!("shortcodes/{name}.html");
    if !rt.has_template(&tpl) {
        return None;
    }
    let mut ctx = base_sc.clone();
    if let Some(o) = ctx.as_object_mut() {
        o.insert("name".into(), Value::String(name.to_string()));
        o.insert("args".into(), Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()));
        o.insert("kwargs".into(), Value::Object(kwargs.clone()));
        o.insert("inner".into(), Value::String(inner.to_string()));
        o.insert("depth".into(), Value::from(depth));
    }
    rt.render(&tpl, &ctx).ok()
};
let rt_hook = st.themes.runtime();
let hook_cb = move |kind: &str, ctx: &Map<String, Value>| -> Option<String> {
    let tpl = format!("markup/render-{kind}.html");
    if !rt_hook.has_template(&tpl) {
        return None;
    }
    rt_hook.render(&tpl, &Value::Object(ctx.clone())).ok()
};
let refs_ref = refs;
let resolve_cb = move |key: &str| -> Option<(i64, String)> { refs_ref.get(key.trim()).cloned() };
let hooks = RenderHooks {
    base: base_ctx,
    shortcode: Some(&shortcode_cb),
    hook: Some(&hook_cb),
    resolve_ref: Some(&resolve_cb),
    media_size: Some(&*media_size_arc),
};
pagella_render::set_media_size(Some(media_size_arc.clone()));
let rendered_inner = render_markdown_hooked(text, &hooks);
pagella_render::set_media_size(None);
rendered_inner
}

async fn ensure_meta_terms(
    st: &Arc<AppState>,
    categories: &[String],
    tags: &[String],
) -> (Vec<i64>, Vec<pagella_core::models::Meta>) {
    let mut meta_ids: Vec<i64> = Vec::new();
    let mut cat_metas: Vec<pagella_core::models::Meta> = Vec::new();
for name in categories {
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
for name in tags {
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
    (meta_ids, cat_metas)
}

async fn previous_permalink(
    st: &Arc<AppState>,
    existing: Option<&pagella_core::models::Content>,
    site: &crate::SiteOptions,
) -> Option<String> {
    match existing {
        Some(c) => {
            let old_cat = repo::first_category_slugs(&st.db, &[c.id])
                .await
                .ok()
                .and_then(|m| m.get(&c.id).cloned())
                .unwrap_or_default();
            Some(render_public::permalink(c, site, &old_cat))
        }
        None => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn assert_link_available(
    st: &Arc<AppState>,
    id: i64,
    kind: &str,
    slug: &str,
    url_path: &str,
    created_at: i64,
    pattern_cur: &str,
    tz_perm: chrono_tz::Tz,
    first_cat_slug: &str,
) -> Result<(), WriteError> {
    let spec = pagella_core::permalink::LinkSpec {
        id,
        r#type: kind,
        slug,
        url_path,
        created_at,
    };
    let cand_url = pagella_core::permalink::permalink(&spec, pattern_cur, tz_perm, first_cat_slug);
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
        if pagella_core::permalink::permalink(&ospec, pattern_cur, tz_perm, oc) == cand_url {
            return Err(WriteError::Invalid(format!(
                "链接 {cand_url} 已被《{}》占用，请修改自定义链接、slug 或分类。",
                r.title
            )));
        }
    }
}
    Ok(())
}

async fn snapshot_previous_revision(
    st: &Arc<AppState>,
    existing: Option<&pagella_core::models::Content>,
    actor_uid: i64,
) -> Result<(), WriteError> {
    if let Some(c) = existing {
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
    Ok(())
}

async fn save_redirect_aliases(
    st: &Arc<AppState>,
    cid: i64,
    old_url: Option<&str>,
    url_now: &str,
    aliases_in: &[String],
) -> Result<(), WriteError> {
let mut aliases: Vec<String> = repo::redirects_for_content(&st.db, cid).await.unwrap_or_default();
if let Some(old) = old_url {
    if old != url_now && !aliases.iter().any(|a| a.as_str() == old) {
        aliases.push(old.to_string());
    }
}
for a in aliases_in {
    let a = a.trim();
    if a.is_empty() || a == url_now {
        continue;
    }
    let norm = if a.starts_with('/') { a.to_string() } else { format!("/{a}") };
    if !aliases.iter().any(|x| x == &norm) {
        aliases.push(norm);
    }
}
if let Err(e) = repo::redirects_replace(&st.db, cid, &aliases).await {
    return Err(WriteError::Db(format!("保存旧链接跳转失败：{e:#}")));
}
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn emit_saved_events(
    st: &Arc<AppState>,
    created: bool,
    old_status: Option<&str>,
    cid: i64,
    kind: &str,
    status: &str,
    payload: &Value,
    actor_uid: i64,
    actor_role: &str,
) {
    if created {
        if status == "publish" {
            st.plugins
                .run_action("action.post.published", &st.db, &payload.to_string())
                .await;
        } else {
            let ev = json!({
                "post_id": cid, "type": kind, "from": "none", "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins
                .run_action("action.post.status_changed", &st.db, &ev.to_string())
                .await;
        }
    } else {
        st.plugins
            .run_action("action.post.updated", &st.db, &payload.to_string())
            .await;
        let old_status = old_status.unwrap_or("");
        if old_status != status {
            let ev = json!({
                "post_id": cid, "type": kind, "from": old_status, "to": status,
                "actor_id": actor_uid, "actor_role": actor_role,
            });
            st.plugins
                .run_action("action.post.status_changed", &st.db, &ev.to_string())
                .await;
        }
    }
}

async fn rebuild_after_save(
    st: &Arc<AppState>,
    saved: Option<&pagella_core::models::Content>,
    existing: Option<&pagella_core::models::Content>,
    old_url: Option<&str>,
    old_rels_before_write: &[Meta],
    site: &crate::SiteOptions,
    rels: &[Meta],
) {
let mut did_full_rebuild = false;
if let Some(c) = saved {
    let new_url = render_public::permalink(c, site, render_public::first_category_slug(rels));
    let link_changed = old_url != Some(new_url.as_str());
    let visible_changed = existing
        .map(|e| (e.status == "publish") != (c.status == "publish"))
        .unwrap_or(c.status == "publish");
    if link_changed || visible_changed {
        let _ = static_pages::rotate_to_old(st);
        st.spawn_static_rebuild();
        did_full_rebuild = true;
    } else {
        // 增量：本篇新旧路径 + 首页/归档/年月 + 新旧分类标签第一页 + 相邻篇。
        let is_post = c.r#type == "post";
        let published = c.status == "publish";
        // 旧关联快照在落库前已取（old_rels_before_write）：若旧集含新集没有的
        // 分类/标签（本篇被移出），旧术语页第一页的卡片需刷新——增量集合已含
        // 新旧并集（incremental_static_paths 并集语义），可覆盖该场景，无需全站。
        let old_metas: &[Meta] = old_rels_before_write;
        let ym = if is_post {
            let tz2 = site.tz();
            let y = pagella_core::util::fmt_local(c.created_at, tz2, "%Y").parse::<i32>().unwrap_or(1970);
            let m = pagella_core::util::fmt_local(c.created_at, tz2, "%m").parse::<u32>().unwrap_or(1);
            Some((y, m))
        } else {
            None
        };
        let mut neighbor_urls: Vec<String> = Vec::new();
        if is_post && published {
            if let Ok((prev, next)) = repo::prev_next(&st.db, c.created_at, c.id).await {
                let mut pn: Vec<pagella_core::models::Content> = Vec::new();
                if let Some(p) = prev {
                    pn.push(p);
                }
                if let Some(n) = next {
                    pn.push(n);
                }
                if !pn.is_empty() {
                    let pn_ids: Vec<i64> = pn.iter().map(|p| p.id).collect();
                    let pn_cats = repo::first_category_slugs(&st.db, &pn_ids).await.unwrap_or_default();
                    for p in &pn {
                        let cat = pn_cats.get(&p.id).map(String::as_str).unwrap_or("");
                        neighbor_urls.push(render_public::permalink(p, site, cat));
                    }
                }
            }
        }
        let nrefs: Vec<&str> = neighbor_urls.iter().map(String::as_str).collect();
        let paths = incremental_static_paths(
            is_post,
            published,
            Some(new_url.as_str()),
            old_url,
            rels,
            old_metas,
            ym,
            &nrefs,
        );
        if paths.is_empty() {
            // 纯草稿更新等无已发布受影响页：无需重建任何静态页（静态集合本就不含草稿）。
            // 但为防路径计算遗漏导致陈旧，保守起见：非 publish 且无路径时不触发全站（无页可变）。
        } else {
            st.schedule_static_paths(paths);
        }
        did_full_rebuild = false;
    }
}
if !did_full_rebuild && saved.is_none() {
    // 保存后读回失败（极少）：无法确定受影响路径，回退全站重建保证一致性。
    st.spawn_static_rebuild();
}
}

#[cfg(test)]
mod incremental_paths_tests {
    use super::*;

    fn meta(id: i64, slug: &str, ty: &str) -> Meta {
        Meta {
            id,
            name: slug.to_string(),
            slug: slug.to_string(),
            r#type: ty.to_string(),
            description: String::new(),
            count: 0,
            sort_order: 0,
            parent_id: 0,
        }
    }

    /// 正文变更（链接/可见性不变）：本篇 + 首页 + 归档年月 + 分类标签第一页 + 相邻篇。
    #[test]
    fn published_post_body_change() {
        let new_metas = vec![meta(1, "tech", "category"), meta(2, "rust", "tag")];
        let paths = incremental_static_paths(
            true,
            true,
            Some("/hello/"),
            Some("/hello/"),
            &new_metas,
            &new_metas,
            Some((2026, 3)),
            &["/prev/", "/next/"],
        );
        assert_eq!(
            paths,
            vec![
                "/".to_string(),
                "/archives/".to_string(),
                "/archives/2026/".to_string(),
                "/archives/2026/03/".to_string(),
                "/category/tech/".to_string(),
                "/hello/".to_string(),
                "/next/".to_string(),
                "/prev/".to_string(),
                "/tag/rust/".to_string(),
                "/tags/".to_string(),
            ]
        );
    }

    /// 改分类：旧分类页也要刷新（新旧并集）；单篇新旧路径都含。
    #[test]
    fn moved_category_includes_old_term_pages() {
        let new_metas = vec![meta(1, "life", "category")];
        let old_metas = vec![meta(2, "tech", "category")];
        let paths = incremental_static_paths(
            true,
            true,
            Some("/new-slug/"),
            Some("/old-slug/"),
            &new_metas,
            &old_metas,
            Some((2026, 3)),
            &[],
        );
        assert!(paths.contains(&"/category/tech/".to_string()));
        assert!(paths.contains(&"/category/life/".to_string()));
        assert!(paths.contains(&"/old-slug/".to_string()));
        assert!(paths.contains(&"/new-slug/".to_string()));
    }

    /// 独立页面（非 post）：只有本篇路径，无首页/归档/分类页展开。
    #[test]
    fn page_only_itself() {
        let paths = incremental_static_paths(false, true, Some("/about/"), Some("/about/"), &[], &[], None, &[]);
        assert_eq!(paths, vec!["/about/".to_string()]);
    }

    /// 草稿更新（从未发布）：无已发布静态页受影响 → 空集（调用方据此不触发任何重建）。
    #[test]
    fn draft_update_needs_no_static() {
        let paths = incremental_static_paths(true, false, Some("/x/"), Some("/x/"), &[], &[], Some((2026, 3)), &[]);
        // 文章仍会列首页/归档候选（write_page 比对跳过未变页），但不含单篇路径本身
        assert!(!paths.contains(&"/x/".to_string()));
        assert!(paths.contains(&"/".to_string()));
    }
}
