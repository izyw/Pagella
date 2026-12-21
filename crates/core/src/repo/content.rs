use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;
use std::collections::HashMap;
use super::like_pattern;

// ================= 内容 =================

pub struct ContentInput {
    pub title: String,
    /// `filter.title` 原始输入（作者填写的标题）。
    pub title_raw: String,
    pub slug: String,
    pub r#type: String,
    pub status: String,
    pub author_id: i64,
    pub created_at: i64,
    pub modified_at: i64,
    pub text: String,
    pub html: String,
    pub html_hash: String,
    pub excerpt: String,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    /// 单篇自定义链接（空串表示按站点模板自动生成）。
    pub url_path: String,
    /// 内容语言（空串 = 站点默认；schema 7）。
    pub lang: String,
    /// 翻译关联键（schema 7）。
    pub translation_key: String,
}

pub struct ContentUpdate {
    pub title: String,
    pub title_raw: String,
    pub slug: String,
    pub status: String,
    pub text: String,
    pub html: String,
    pub html_hash: String,
    pub excerpt: String,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    pub url_path: String,
    /// 发布时间（编辑定时内容时可改；更新写回 created_at）。
    pub created_at: i64,
    pub modified_at: i64,
    /// 内容语言（空串 = 站点默认；schema 7）。
    pub lang: String,
    /// 翻译关联键（schema 7）。
    pub translation_key: String,
}

pub async fn content_create(db: &Db, c: &ContentInput) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO contents(title, title_raw, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt, comments_num, views, allow_comment, password, template, sort_order, cover_media_id, url_path, lang, translation_key) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,0,0,?,?,?,?,?,?,?,?)",
    )
    .bind(&c.title)
    .bind(&c.title_raw)
    .bind(&c.slug)
    .bind(&c.r#type)
    .bind(&c.status)
    .bind(c.author_id)
    .bind(c.created_at)
    .bind(c.modified_at)
    .bind(&c.text)
    .bind(&c.html)
    .bind(&c.html_hash)
    .bind(&c.excerpt)
    .bind(c.allow_comment)
    .bind(&c.password)
    .bind(&c.template)
    .bind(c.sort_order)
    .bind(c.cover_media_id)
    .bind(&c.url_path)
    .bind(&c.lang)
    .bind(&c.translation_key)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn content_update(db: &Db, id: i64, c: &ContentUpdate) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE contents SET title=?, title_raw=?, slug=?, status=?, text=?, html=?, html_hash=?, excerpt=?, allow_comment=?, password=?, template=?, sort_order=?, cover_media_id=?, url_path=?, lang=?, translation_key=?, created_at=?, modified_at=? WHERE id=?",
    )
    .bind(&c.title)
    .bind(&c.title_raw)
    .bind(&c.slug)
    .bind(&c.status)
    .bind(&c.text)
    .bind(&c.html)
    .bind(&c.html_hash)
    .bind(&c.excerpt)
    .bind(c.allow_comment)
    .bind(&c.password)
    .bind(&c.template)
    .bind(c.sort_order)
    .bind(c.cover_media_id)
    .bind(&c.url_path)
    .bind(&c.lang)
    .bind(&c.translation_key)
    .bind(c.created_at)
    .bind(c.modified_at)
    .bind(id)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn content_set_status(db: &Db, id: i64, status: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET status = ?, modified_at = ? WHERE id = ?")
        .bind(status)
        .bind(now())
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn content_update_html(db: &Db, id: i64, html: &str, html_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET html = ?, html_hash = ? WHERE id = ?")
        .bind(html)
        .bind(html_hash)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 写路径重放用：只更新派生列（title/html/html_hash/excerpt），不改 `modified_at`、`text`、`title_raw`。
pub async fn content_update_derived(
    db: &Db,
    id: i64,
    title: &str,
    html: &str,
    html_hash: &str,
    excerpt: &str,
) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET title = ?, html = ?, html_hash = ?, excerpt = ? WHERE id = ?")
        .bind(title)
        .bind(html)
        .bind(html_hash)
        .bind(excerpt)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 写路径重放输入行（全部内容，含草稿/隐藏：后台预览同样走过滤器）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ContentRebuildRow {
    pub id: i64,
    pub title: String,
    pub title_raw: String,
    pub text: String,
}

pub async fn content_all_for_rebuild(db: &Db) -> Result<Vec<ContentRebuildRow>> {
    Ok(
        sqlx::query_as::<_, ContentRebuildRow>("SELECT id, title, title_raw, text FROM contents ORDER BY id ASC")
            .fetch_all(&db.pool)
            .await?,
    )
}

pub async fn content_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET cover_media_id = NULL WHERE cover_media_id = ?").bind(id).execute(&db.pool).await.ok();
    // 外键已设 ON DELETE CASCADE；这里仍显式清理，避免外键未生效的库残留孤儿行。
    let _ = sqlx::query("DELETE FROM content_fields WHERE cid = ?").bind(id).execute(&db.pool).await;
    let _ = sqlx::query("DELETE FROM content_revisions WHERE cid = ?").bind(id).execute(&db.pool).await;
    sqlx::query("DELETE FROM contents WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn content_by_id(db: &Db, id: i64) -> Result<Option<Content>> {
    Ok(sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn content_by_slug(db: &Db, r#type: &str, slug: &str) -> Result<Option<Content>> {
    Ok(sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE type = ? AND slug = ?")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn content_by_id_and_slug(db: &Db, r#type: &str, id: i64, slug: &str) -> Result<Option<Content>> {
    Ok(
        sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE type = ? AND id = ? AND slug = ?")
            .bind(r#type)
            .bind(id)
            .bind(slug)
            .fetch_optional(&db.pool)
            .await?,
    )
}

/// 链接校验用的轻量行（全部内容，含草稿/隐藏：草稿也会占住自定义链接）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ContentLinkRow {
    pub id: i64,
    pub title: String,
    pub r#type: String,
    pub status: String,
    pub slug: String,
    pub url_path: String,
    pub created_at: i64,
}

pub async fn content_links_all(db: &Db) -> Result<Vec<ContentLinkRow>> {
    Ok(sqlx::query_as::<_, ContentLinkRow>(
        "SELECT id, title, type, slug, status, url_path, created_at FROM contents ORDER BY id ASC",
    )
    .fetch_all(&db.pool)
    .await?)
}

/// 批量取每篇内容的第一个分类 slug（按分类 sort_order、id 取首个；无分类则不在结果里）。
pub async fn first_category_slugs(db: &Db, ids: &[i64]) -> Result<HashMap<i64, String>> {
    let mut map: HashMap<i64, String> = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT r.cid AS cid, m.slug AS slug FROM relationships r JOIN metas m ON m.id = r.mid \
         WHERE m.type = 'category' AND r.cid IN ({}) ORDER BY m.sort_order ASC, m.id ASC",
        placeholders
    );
    let mut q = sqlx::query(&sql);
    for id in ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(&db.pool).await?;
    for r in rows {
        let cid: i64 = r.try_get("cid")?;
        let slug: String = r.try_get("slug")?;
        map.entry(cid).or_insert(slug);
    }
    Ok(map)
}

pub async fn slug_exists(db: &Db, r#type: &str, slug: &str, except_id: Option<i64>) -> Result<bool> {
    let row = sqlx::query("SELECT id FROM contents WHERE type = ? AND slug = ? LIMIT 1")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?;
    Ok(match row {
        Some(r) => {
            let id: i64 = r.try_get("id")?;
            Some(id) != except_id
        }
        None => false,
    })
}

/// 列表/搜索的可选过滤与排序（`filter.query_args` 钩子生效后的规范化参数）。
/// 默认为空（include/exclude 空、sort 空），与历史查询完全等价。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct QueryArgs {
    #[serde(default)]
    pub include_ids: Vec<i64>,
    #[serde(default)]
    pub exclude_ids: Vec<i64>,
    /// newest（默认）| oldest | views
    #[serde(default)]
    pub sort: String,
    /// 置顶优先（首页列表为 true：`sticky DESC` 排在最前）。
    #[serde(default)]
    pub sticky_first: bool,
}

impl QueryArgs {
    pub(crate) fn id_clause(&self, col: &str) -> String {
        let mut sql = String::new();
        if !self.include_ids.is_empty() {
            let ids: Vec<String> = self.include_ids.iter().map(|i| i.to_string()).collect();
            sql.push_str(&format!(" AND {col} IN ({})", ids.join(",")));
        }
        if !self.exclude_ids.is_empty() {
            let ids: Vec<String> = self.exclude_ids.iter().map(|i| i.to_string()).collect();
            sql.push_str(&format!(" AND {col} NOT IN ({})", ids.join(",")));
        }
        sql
    }
    pub(crate) fn order_by(&self, p: &str) -> String {
        let (c, id, views, sticky) = (
            format!("{p}created_at"),
            format!("{p}id"),
            format!("{p}views"),
            format!("{p}sticky"),
        );
        let newest = format!("{c} DESC, {id} DESC");
        let base = match self.sort.as_str() {
            "oldest" => format!("{c} ASC, {id} ASC"),
            "views" => format!("{views} DESC, {c} DESC, {id} DESC"),
            _ => newest.clone(),
        };
        if self.sticky_first && (self.sort.is_empty() || self.sort == "newest") {
            format!("{sticky} DESC, {base}")
        } else {
            base
        }
    }
}

pub async fn list_published(db: &Db, post_type: &str, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_published_q(db, post_type, &QueryArgs::default(), limit, offset).await
}

pub async fn list_published_q(
    db: &Db,
    post_type: &str,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT * FROM contents WHERE status = 'publish' AND type = ?{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("id"),
        q.order_by("")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(post_type).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_published(db: &Db, post_type: &str) -> Result<i64> {
    count_published_q(db, post_type, &QueryArgs::default()).await
}

pub async fn count_published_q(db: &Db, post_type: &str, q: &QueryArgs) -> Result<i64> {
    let sql = format!("SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = ?{}", q.id_clause("id"));
    let r = sqlx::query(&sql).bind(post_type).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn list_pages(db: &Db) -> Result<Vec<Content>> {
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status = 'publish' AND type = 'page' ORDER BY sort_order ASC, id ASC",
    )
    .fetch_all(&db.pool)
    .await?)
}

pub async fn list_by_meta(db: &Db, meta_id: i64, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_by_meta_q(db, meta_id, &QueryArgs::default(), limit, offset).await
}

pub async fn list_by_meta_q(
    db: &Db,
    meta_id: i64,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT c.* FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post'{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("c.id"),
        q.order_by("c.")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(meta_id).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_meta(db: &Db, meta_id: i64) -> Result<i64> {
    count_by_meta_q(db, meta_id, &QueryArgs::default()).await
}

pub async fn count_by_meta_q(db: &Db, meta_id: i64, q: &QueryArgs) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post'{}",
        q.id_clause("c.id")
    );
    let r = sqlx::query(&sql).bind(meta_id).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn list_by_range(db: &Db, start: i64, end: i64, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_by_range_q(db, start, end, &QueryArgs::default(), limit, offset).await
}

pub async fn list_by_range_q(
    db: &Db,
    start: i64,
    end: i64,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT * FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ?{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("id"),
        q.order_by("")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(start).bind(end).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_range(db: &Db, start: i64, end: i64) -> Result<i64> {
    count_by_range_q(db, start, end, &QueryArgs::default()).await
}

pub async fn count_by_range_q(db: &Db, start: i64, end: i64, q: &QueryArgs) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ?{}",
        q.id_clause("id")
    );
    let r = sqlx::query(&sql).bind(start).bind(end).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn prev_next(db: &Db, created_at: i64, id: i64) -> Result<(Option<Content>, Option<Content>)> {
    let newer = sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status='publish' AND type='post' AND (created_at > ? OR (created_at = ? AND id > ?)) ORDER BY created_at ASC, id ASC LIMIT 1",
    )
    .bind(created_at)
    .bind(created_at)
    .bind(id)
    .fetch_optional(&db.pool)
    .await?;
    let older = sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status='publish' AND type='post' AND (created_at < ? OR (created_at = ? AND id < ?)) ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(created_at)
    .bind(created_at)
    .bind(id)
    .fetch_optional(&db.pool)
    .await?;
    Ok((newer, older))
}

pub async fn increment_views(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET views = views + 1 WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn increment_views_plugin(db: &Db, id: i64) -> Result<()> {
    increment_views(db, id).await
}

/// 批量累加文章浏览数：单写锁 + 单事务（每 500 项一条 CASE 语句）。
/// 渲染路径只做内存计数，由维护任务周期调用本函数落盘，避免每次文章页渲染都抢全局写锁。
pub async fn add_views_batch(db: &Db, deltas: &[(i64, i64)]) -> Result<()> {
    // 同一 id 的多条增量先在内存合并：SQL 的 CASE 只会命中第一个匹配分支。
    let mut agg: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for &(id, n) in deltas {
        if id > 0 && n > 0 {
            *agg.entry(id).or_insert(0) += n;
        }
    }
    let items: Vec<(i64, i64)> = agg.into_iter().collect();
    if items.is_empty() {
        return Ok(());
    }
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    for chunk in items.chunks(500) {
        let mut sql = String::from("UPDATE contents SET views = views + CASE id");
        for _ in chunk {
            sql.push_str(" WHEN ? THEN ?");
        }
        sql.push_str(" ELSE 0 END WHERE id IN (");
        for i in 0..chunk.len() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('?');
        }
        sql.push(')');
        let mut q = sqlx::query(&sql);
        for (id, n) in chunk {
            q = q.bind(id).bind(n);
        }
        for (id, _) in chunk {
            q = q.bind(id);
        }
        q.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn recompute_comments_num(db: &Db, cid: i64) -> Result<i64> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE contents SET comments_num = (SELECT COUNT(*) FROM comments WHERE cid = ? AND status = 'approved') WHERE id = ?",
    )
    .bind(cid)
    .bind(cid)
    .execute(&db.pool)
    .await?;
    let r = sqlx::query("SELECT comments_num AS c FROM contents WHERE id = ?").bind(cid).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn admin_list_contents(
    db: &Db,
    r#type: &str,
    status: Option<&str>,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Content>, i64)> {
    let mut where_sql = String::from("type = ?");
    if status.is_some() {
        where_sql.push_str(" AND status = ?");
    }
    if q.is_some() {
        // LIKE 转义（审计 #6）：用户输入里的 % / _ / \ 按字面搜索，见 like_pattern。
        where_sql.push_str(" AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\')");
    }
    let mut count_sql = format!("SELECT COUNT(*) AS c FROM contents WHERE {}", where_sql);
    let list_sql = format!("SELECT * FROM contents WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?", where_sql);
    let p: String = q.map(like_pattern).unwrap_or_default();

    let mut cq = sqlx::query(&count_sql).bind(r#type);
    if let Some(s) = status {
        cq = cq.bind(s);
    }
    if q.is_some() {
        cq = cq.bind(&p).bind(&p);
    }
    let total: i64 = cq.fetch_one(&db.pool).await?.try_get("c")?;

    let mut lq = sqlx::query_as::<_, Content>(&list_sql).bind(r#type);
    if let Some(s) = status {
        lq = lq.bind(s);
    }
    if q.is_some() {
        lq = lq.bind(&p).bind(&p);
    }
    let rows = lq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    count_sql.clear();
    Ok((rows, total))
}

/// 内容按状态计数（后台文章/页面列表的筛选标签用）。
pub async fn content_status_counts(db: &Db, r#type: &str) -> Result<HashMap<String, i64>> {
    let rows = sqlx::query("SELECT status, COUNT(*) AS c FROM contents WHERE type = ? GROUP BY status")
        .bind(r#type)
        .fetch_all(&db.pool)
        .await?;
    let mut out = HashMap::new();
    for r in rows {
        out.insert(r.try_get::<String, _>("status")?, r.try_get::<i64, _>("c")?);
    }
    Ok(out)
}
