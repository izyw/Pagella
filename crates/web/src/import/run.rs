use super::*;

// ---------------------------------------------------------------------------
// 落库
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct ImportReport {
    pub source: String,
    pub contents_imported: usize,
    pub contents_skipped: usize,
    pub contents_ignored: usize,
    pub comments_imported: usize,
    pub comments_skipped: usize,
    pub dry_run: bool,
}

impl ImportReport {
    pub fn summary(&self) -> String {
        format!(
            "来源={} 内容导入={} 跳过(已存在)={} 忽略={} 评论导入={} 评论跳过={}",
            if self.source.is_empty() { "-" } else { &self.source },
            self.contents_imported,
            self.contents_skipped,
            self.contents_ignored,
            self.comments_imported,
            self.comments_skipped
        )
    }
}

/// 把解析结果写入数据库。`dry_run` 只做只读检查（统计将导入/跳过的数量），不写任何表。
pub async fn run_import(
    st: &Arc<AppState>,
    bundle: &ImportBundle,
    author_id: i64,
    ip: &str,
    dry_run: bool,
) -> Result<ImportReport> {
    let db = &st.db;
    let mut rep = ImportReport {
        source: bundle.source.clone(),
        contents_ignored: bundle.ignored_contents,
        comments_skipped: bundle.ignored_comments,
        dry_run,
        ..Default::default()
    };
    let plugin_ids = st.plugins.content_filter_ids();
    // 旧内容 id → 新内容 id
    let mut cid_map: HashMap<i64, i64> = HashMap::new();
    // 试运行也要判断 slug 冲突与内部重复
    let mut planned_slugs: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    // 试运行用：记录「将导入」的内容旧 id，用于估算评论数
    let mut planned_import_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for c in &bundle.contents {
        let kind = if c.kind == "page" { "page" } else { "post" };
        let title_in = c.title.trim().to_string();
        let slug_in = c.slug.trim().to_string();
        if title_in.is_empty() && slug_in.is_empty() {
            rep.contents_ignored += 1;
            continue;
        }
        let created = if c.created_at > 0 { c.created_at } else { now() };
        let modified = if c.modified_at >= created { c.modified_at } else { created };
        let draft_status = match c.status.as_str() {
            "publish" | "draft" | "hidden" | "waiting" => c.status.as_str(),
            _ => "draft",
        };
        // 写路径入口：filter.post_input（入库前整条改写；未挂载时零开销返回原值）
        let draft = crate::content_write::ContentDraft {
            lang: String::new(),
            translation_key: String::new(),
            aliases: Vec::new(),
            id: 0,
            kind: kind.to_string(),
            title: title_in.clone(),
            slug: slug_in.clone(),
            text: c.text.clone(),
            status: draft_status.to_string(),
            created_at: Some(created),
            allow_comment: if c.allow_comment != 0 { 1 } else { 0 },
            password: String::new(),
            template: c.template.clone(),
            sort_order: c.sort_order,
            cover_media_id: None,
            sticky: false,
            url_path: pagella_core::permalink::validate_custom_url_path(&c.url_path).unwrap_or_default(),
            categories: c.categories.clone(),
            tags: c.tags.clone(),
            fields: c.fields.clone(),
            author_id,
            modified_at: modified,
        };
        let draft = crate::content_write::apply_post_input(st, draft).await;
        let title_in = draft.title.trim().to_string();
        let slug_in = draft.slug.trim().to_string();
        let mut slug = if slug_in.is_empty() { slugify_ascii(&title_in) } else { slugify_ascii(&slug_in) };
        if slug.is_empty() {
            slug = if c.source_id > 0 {
                format!("{kind}-{}", c.source_id)
            } else {
                format!("{kind}-{}", c.created_at)
            };
        }
        let dup_in_batch = planned_slugs.contains(&(kind.to_string(), slug.clone()));
        if dup_in_batch || repo::slug_exists(db, kind, &slug, None).await.unwrap_or(false) {
            // 已存在的内容整篇跳过（连同它的评论），保证同一份备份重复导入不会重复插入评论
            rep.contents_skipped += 1;
            continue;
        }
        planned_slugs.insert((kind.to_string(), slug.clone()));
        if dry_run {
            rep.contents_imported += 1;
            if c.source_id != 0 {
                planned_import_ids.insert(c.source_id);
            }
            continue;
        }
        // 写路径：过滤器 → 渲染 → 摘要 → html_hash（与后台保存一致）
        let title_arg = json!({"post_id": 0, "title": title_in}).to_string();
        let title_out = st.plugins.run_filter("filter.title", db, &title_arg).await;
        let title = pagella_plugin::filter_field(&title_out, "title").unwrap_or_else(|| title_in.clone());
        // 图片宽高预留（与保存路径一致）：导入渲染前预查本站媒体尺寸注入。
        let media_size_map_imp: std::collections::HashMap<String, (i64, i64)> = {
            let mut m: std::collections::HashMap<String, (i64, i64)> = std::collections::HashMap::new();
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for part in draft.text.split("/media/").skip(1) {
                let rel: String = part.chars().take_while(|c| !matches!(c, ' ' | '"' | '\'' | ')' | ']' | '>' | '?' | '#')).collect();
                if !rel.is_empty() && seen.insert(rel.clone()) {
                    let p1 = format!("/media/{rel}");
                    if let Ok(Some(mrow)) = repo::media_by_path(db, &p1).await {
                        m.insert(rel.clone(), (mrow.width, mrow.height));
                    } else if let Ok(Some(mrow)) = repo::media_by_path(db, &rel).await {
                        m.insert(rel.clone(), (mrow.width, mrow.height));
                    }
                }
            }
            m
        };
        let media_size_arc_imp: std::sync::Arc<dyn Fn(&str) -> Option<(i64, i64)> + Send + Sync> = {
            let m = std::sync::Arc::new(media_size_map_imp);
            std::sync::Arc::new(move |src: &str| {
                let key = src.strip_prefix("/media/").unwrap_or(src);
                m.get(key).copied()
            })
        };
        pagella_render::set_media_size(Some(media_size_arc_imp));
        let rendered = render_markdown(&draft.text);
        pagella_render::set_media_size(None);
        let content_arg = json!({"post_id": 0, "html": rendered.html}).to_string();
        let content_out = st.plugins.run_filter("filter.content", db, &content_arg).await;
        // 审计 #6 补漏：与正文保存路径一致，插件输出入库前二次清洗。
        let html_raw = sanitize(&pagella_plugin::filter_field(&content_out, "html").unwrap_or_else(|| rendered.html.clone()));
        let html = pagella_render::chunk_story(&html_raw);
        let ex_raw = excerpt_from_html(&html, 150);
        let ex_arg = json!({"post_id": 0, "excerpt": ex_raw}).to_string();
        let ex_out = st.plugins.run_filter("filter.excerpt", db, &ex_arg).await;
        let excerpt = pagella_plugin::filter_field(&ex_out, "excerpt").unwrap_or(ex_raw);
        let hh = html_hash(&draft.text, &plugin_ids);
        let input = repo::ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title,
            title_raw: title_in,
            slug: slug.clone(),
            r#type: kind.to_string(),
            status: draft.status.clone(),
            author_id,
            created_at: created,
            modified_at: modified,
            text: draft.text.clone(),
            html,
            html_hash: hh,
            excerpt,
            allow_comment: if draft.allow_comment != 0 { 1 } else { 0 },
            password: String::new(),
            template: c.template.clone(),
            sort_order: c.sort_order,
            cover_media_id: None,
            url_path: draft.url_path.clone(),
        };
        match repo::content_create(db, &input).await {
            Ok(new_id) => {
                rep.contents_imported += 1;
                if c.source_id != 0 {
                    cid_map.insert(c.source_id, new_id);
                }
                if !draft.fields.is_empty() {
                    if let Ok(norm) = repo::normalize_fields(&draft.fields) {
                        if !norm.is_empty() {
                            let _ = repo::fields_set(db, new_id, &norm).await;
                        }
                    }
                }
                let mut mids: Vec<i64> = Vec::new();
                for name in &draft.categories {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if let Ok((mid, was_new)) = repo::meta_find_or_create_ex(db, "category", name).await {
                        if was_new && st.plugins.has_hook("action.meta.created") {
                            let slug = repo::meta_by_id(db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                            let ev = json!({"type": "category", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                            st.plugins.run_action("action.meta.created", db, &ev.to_string()).await;
                        }
                        if !mids.contains(&mid) {
                            mids.push(mid);
                        }
                    }
                }
                for name in &draft.tags {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if let Ok((mid, was_new)) = repo::meta_find_or_create_ex(db, "tag", name).await {
                        if was_new && st.plugins.has_hook("action.meta.created") {
                            let slug = repo::meta_by_id(db, mid).await.ok().flatten().map(|m| m.slug).unwrap_or_default();
                            let ev = json!({"type": "tag", "id": mid, "name": name, "slug": slug, "parent_id": 0});
                            st.plugins.run_action("action.meta.created", db, &ev.to_string()).await;
                        }
                        if !mids.contains(&mid) {
                            mids.push(mid);
                        }
                    }
                }
                if !mids.is_empty() {
                    let _ = repo::set_rels(db, new_id, &mids).await;
                }
            }
            Err(e) => {
                tracing::warn!("导入内容失败（{} {}）：{e:#}", kind, slug);
                rep.contents_ignored += 1;
            }
        }
    }
    if dry_run {
        for cm in &bundle.comments {
            if planned_import_ids.contains(&cm.content_source_id) {
                rep.comments_imported += 1;
            } else {
                rep.comments_skipped += 1;
            }
        }
        return Ok(rep);
    }
    // 评论：按「父评论已入库」的先后顺序插入，父缺失的延后重试，最终仍缺失则作为顶层评论。
    let mut cm_map: HashMap<i64, i64> = HashMap::new();
    let mut cm_cid: HashMap<i64, i64> = HashMap::new();
    let mut touched: Vec<i64> = Vec::new();
    let mut pending: Vec<&ImportComment> = Vec::new();
    for c in &bundle.comments {
        if cid_map.contains_key(&c.content_source_id) {
            pending.push(c);
        } else {
            rep.comments_skipped += 1;
        }
    }
    let mut pass = 0usize;
    while !pending.is_empty() && pass < 7 {
        pass += 1;
        let mut next: Vec<&ImportComment> = Vec::new();
        let mut progressed = false;
        for c in pending {
            let parent_known = c.parent_source_id == 0
                || c.parent_source_id == c.source_id
                || cm_map.contains_key(&c.parent_source_id);
            if !parent_known && pass < 6 {
                next.push(c);
                continue;
            }
            let new_cid = *cid_map.get(&c.content_source_id).unwrap_or(&0);
            if new_cid <= 0 {
                rep.comments_skipped += 1;
                continue;
            }
            let mut parent_id = if c.parent_source_id != 0 && c.parent_source_id != c.source_id {
                *cm_map.get(&c.parent_source_id).unwrap_or(&0)
            } else {
                0
            };
            // 父评论必须属于同一篇内容
            if parent_id > 0 && cm_cid.get(&parent_id).copied().unwrap_or(0) != new_cid {
                parent_id = 0;
            }
            let status = match c.status.as_str() {
                "approved" | "waiting" | "spam" => c.status.as_str(),
                _ => "approved",
            };
            let author = c.author.trim();
            let input = repo::CommentInput {
                cid: new_cid,
                parent_id,
                author_id: 0,
                author: if author.is_empty() { "匿名".to_string() } else { author.to_string() },
                mail: c.mail.trim().to_string(),
                url: c.url.trim().to_string(),
                ip_prefix: if c.ip_prefix.is_empty() { "0.0.0".to_string() } else { c.ip_prefix.clone() },
                agent: c.agent.clone(),
                text: c.text.clone(),
                status: status.to_string(),
            };
            let created_at = if c.created_at > 0 { c.created_at } else { now() };
            match repo::comment_insert_at(db, &input, created_at).await {
                Ok(nid) => {
                    if c.source_id != 0 {
                        cm_map.insert(c.source_id, nid);
                        cm_cid.insert(nid, new_cid);
                    }
                    rep.comments_imported += 1;
                    touched.push(new_cid);
                    progressed = true;
                }
                Err(e) => {
                    tracing::warn!("导入评论失败（cid={new_cid}）：{e:#}");
                    rep.comments_skipped += 1;
                }
            }
        }
        if next.is_empty() {
            break;
        }
        if !progressed {
            // 这一轮没有进展：到了第 7 轮仍未入库的评论都已按顶层插入或跳过，直接结束
            if pass >= 6 {
                break;
            }
        }
        pending = next;
    }
    let _ = repo::meta_recount_all(db).await;
    touched.sort_unstable();
    touched.dedup();
    for cid in touched {
        let _ = repo::recompute_comments_num(db, cid).await;
    }
    let _ = st.bump_epoch().await;
    let _ = repo::audit(db, author_id, "import.run", &bundle.source, ip, &rep.summary()).await;
    st.spawn_static_rebuild();
    Ok(rep)
}
