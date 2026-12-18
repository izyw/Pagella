//! 仓储层：全部参数化 SQL；写操作走单写通道（`Db::write()`），多语句写事务 `BEGIN IMMEDIATE`。

use crate::db::Db;
use crate::models::*;
use crate::util::now;
use crate::version::RENDERER_VERSION;
use anyhow::{bail, Context, Result};
use sqlx::Row;
use std::collections::HashMap;

pub const DEFAULT_OPTIONS: &[(&str, &str)] = &[
    ("site_name", "Pagella"),
    ("site_description", ""),
    ("site_keywords", ""),
    ("site_url", ""),
    ("site_timezone", "Asia/Shanghai"),
    ("locale", "zh-CN"),
    ("permalink_pattern", "/{slug}/"),
    ("posts_per_page", "10"),
    ("comments_per_page", "20"),
    ("comment_nested", "1"),
    ("comment_need_review", "0"),
    ("comment_interval_sec", "30"),
    ("comment_link_limit", "5"),
    ("search_min_len", "2"),
    ("content_epoch", "1"),
    ("renderer_version", RENDERER_VERSION),
    ("theme", "default"),
    ("rss_items", "20"),
    ("sitemap_enabled", "1"),
    ("maintenance_mode", "0"),
];

// ================= 选项 =================

pub async fn opt_all(db: &Db) -> Result<HashMap<String, String>> {
    let rows = sqlx::query("SELECT name, value FROM options").fetch_all(&db.pool).await?;
    let mut map = HashMap::new();
    for r in rows {
        let name: String = r.try_get("name")?;
        let value: String = r.try_get("value")?;
        map.insert(name, value);
    }
    Ok(map)
}

pub async fn opt_get(db: &Db, name: &str) -> Result<Option<String>> {
    let row = sqlx::query("SELECT value FROM options WHERE name = ?").bind(name).fetch_optional(&db.pool).await?;
    Ok(row.and_then(|r| r.try_get::<String, _>("value").ok()))
}

pub async fn opt_int(db: &Db, name: &str, default: i64) -> i64 {
    match opt_get(db, name).await {
        Ok(Some(v)) => v.trim().parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

pub async fn opt_ensure_defaults(db: &Db) -> Result<()> {
    let _g = db.write().await;
    for (k, v) in DEFAULT_OPTIONS {
        sqlx::query("INSERT INTO options(name, value) VALUES(?, ?) ON CONFLICT(name) DO NOTHING")
            .bind(k)
            .bind(v)
            .execute(&db.pool)
            .await?;
    }
    Ok(())
}

pub async fn opt_set(db: &Db, name: &str, value: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("INSERT INTO options(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
        .bind(name)
        .bind(value)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn opt_set_many(db: &Db, pairs: &[(String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let mut res: Result<()> = Ok(());
    for (k, v) in pairs {
        if let Err(e) = sqlx::query(
            "INSERT INTO options(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        )
        .bind(k)
        .bind(v)
        .execute(&mut *conn)
        .await
        {
            res = Err(e.into());
            break;
        }
    }
    match res {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(())
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

/// 全站 epoch +1（§13.3：不调用 invalidate_all）。
pub async fn opt_incr_epoch(db: &Db) -> Result<u64> {
    let _g = db.write().await;
    sqlx::query("UPDATE options SET value = CAST(value AS INTEGER) + 1 WHERE name = 'content_epoch'")
        .execute(&db.pool)
        .await?;
    let epoch = opt_get(db, "content_epoch").await?.and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
    Ok(epoch)
}

// ================= 用户 =================

pub async fn user_by_login(db: &Db, login: &str) -> Result<Option<User>> {
    let row = sqlx::query_as::<_, User>("SELECT * FROM users WHERE name = ? OR mail = ? LIMIT 1")
        .bind(login)
        .bind(login)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row)
}

pub async fn user_by_id(db: &Db, id: i64) -> Result<Option<User>> {
    Ok(sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn user_create(
    db: &Db,
    name: &str,
    slug: &str,
    mail: &str,
    password_hash: &str,
    role: &str,
    timezone: &str,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO users(name, slug, mail, password_hash, role, timezone, created_at, activated) VALUES(?,?,?,?,?,?,?,1)",
    )
    .bind(name)
    .bind(slug)
    .bind(mail)
    .bind(password_hash)
    .bind(role)
    .bind(timezone)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn user_list(db: &Db) -> Result<Vec<User>> {
    Ok(sqlx::query_as::<_, User>("SELECT * FROM users ORDER BY id ASC").fetch_all(&db.pool).await?)
}

pub async fn user_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM users").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn user_update(db: &Db, id: i64, screen_name: &str, mail: &str, url: &str, timezone: &str, role: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET screen_name = ?, mail = ?, url = ?, timezone = ?, role = ? WHERE id = ?")
        .bind(screen_name)
        .bind(mail)
        .bind(url)
        .bind(timezone)
        .bind(role)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn user_set_password(db: &Db, id: i64, hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?").bind(hash).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn user_set_totp(db: &Db, id: i64, secret: &str, enabled: bool) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET totp_secret = ?, totp_enabled = ? WHERE id = ?")
        .bind(secret)
        .bind(if enabled { 1 } else { 0 })
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn user_touch_login(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET logged_at = ? WHERE id = ?").bind(now()).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn user_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM users WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn recovery_codes_replace(db: &Db, user_id: i64, code_hashes: &[String]) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = ?").bind(user_id).execute(&db.pool).await?;
    for h in code_hashes {
        sqlx::query("INSERT INTO user_recovery_codes(user_id, code_hash, used_at) VALUES(?,?,0)")
            .bind(user_id)
            .bind(h)
            .execute(&db.pool)
            .await?;
    }
    Ok(())
}

/// 恢复码一次有效：命中未用过的记录则标记已用并返回 true。
pub async fn recovery_code_consume(db: &Db, user_id: i64, code_hash: &str) -> Result<bool> {
    let _g = db.write().await;
    let res = sqlx::query("UPDATE user_recovery_codes SET used_at = ? WHERE user_id = ? AND code_hash = ? AND used_at = 0")
        .bind(now())
        .bind(user_id)
        .bind(code_hash)
        .execute(&db.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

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
    pub modified_at: i64,
}

pub async fn content_create(db: &Db, c: &ContentInput) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO contents(title, title_raw, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt, comments_num, views, allow_comment, password, template, sort_order, cover_media_id, url_path) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,0,0,?,?,?,?,?,?)",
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
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn content_update(db: &Db, id: i64, c: &ContentUpdate) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE contents SET title=?, title_raw=?, slug=?, status=?, text=?, html=?, html_hash=?, excerpt=?, allow_comment=?, password=?, template=?, sort_order=?, cover_media_id=?, url_path=?, modified_at=? WHERE id=?",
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

pub async fn list_published(db: &Db, post_type: &str, limit: i64, offset: i64) -> Result<Vec<Content>> {
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status = 'publish' AND type = ? ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
    )
    .bind(post_type)
    .bind(limit)
    .bind(offset)
    .fetch_all(&db.pool)
    .await?)
}

pub async fn count_published(db: &Db, post_type: &str) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = ?")
        .bind(post_type)
        .fetch_one(&db.pool)
        .await?;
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
    Ok(sqlx::query_as::<_, Content>(
        "SELECT c.* FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post' ORDER BY c.created_at DESC, c.id DESC LIMIT ? OFFSET ?",
    )
    .bind(meta_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&db.pool)
    .await?)
}

pub async fn count_by_meta(db: &Db, meta_id: i64) -> Result<i64> {
    let r = sqlx::query(
        "SELECT COUNT(*) AS c FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post'",
    )
    .bind(meta_id)
    .fetch_one(&db.pool)
    .await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn list_by_range(db: &Db, start: i64, end: i64, limit: i64, offset: i64) -> Result<Vec<Content>> {
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ? ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
    )
    .bind(start)
    .bind(end)
    .bind(limit)
    .bind(offset)
    .fetch_all(&db.pool)
    .await?)
}

pub async fn count_by_range(db: &Db, start: i64, end: i64) -> Result<i64> {
    let r = sqlx::query(
        "SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ?",
    )
    .bind(start)
    .bind(end)
    .fetch_one(&db.pool)
    .await?;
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
        where_sql.push_str(" AND (title LIKE ? OR text LIKE ?)");
    }
    let mut count_sql = format!("SELECT COUNT(*) AS c FROM contents WHERE {}", where_sql);
    let list_sql = format!("SELECT * FROM contents WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?", where_sql);
    let p: String = q.map(|s| format!("%{}%", s)).unwrap_or_default();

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

// ================= 分类 / 标签 =================

pub async fn meta_list(db: &Db, r#type: &str) -> Result<Vec<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? ORDER BY sort_order ASC, id ASC")
        .bind(r#type)
        .fetch_all(&db.pool)
        .await?)
}

pub async fn meta_by_slug(db: &Db, r#type: &str, slug: &str) -> Result<Option<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? AND slug = ?")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn meta_by_id(db: &Db, id: i64) -> Result<Option<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn meta_create(db: &Db, name: &str, slug: &str, r#type: &str, description: &str, sort_order: i64) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query("INSERT INTO metas(name, slug, type, description, count, sort_order, parent_id) VALUES(?,?,?,?,0,?,0)")
        .bind(name)
        .bind(slug)
        .bind(r#type)
        .bind(description)
        .bind(sort_order)
        .execute(&db.pool)
        .await?;
    Ok(res.last_insert_rowid())
}

pub async fn meta_update(db: &Db, id: i64, name: &str, slug: &str, description: &str, sort_order: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE metas SET name = ?, slug = ?, description = ?, sort_order = ? WHERE id = ?")
        .bind(name)
        .bind(slug)
        .bind(description)
        .bind(sort_order)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn meta_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM metas WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

/// 标签合并：关系迁移到 to，删源标签（§8.2-5）。
pub async fn meta_merge(db: &Db, from_id: i64, to_id: i64) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r = async {
        sqlx::query("INSERT OR IGNORE INTO relationships(cid, mid) SELECT cid, ? FROM relationships WHERE mid = ?")
            .bind(to_id)
            .bind(from_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM metas WHERE id = ?").bind(from_id).execute(&mut *conn).await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;
    match r {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(())
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e.into())
        }
    }
}

pub async fn meta_recount(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE metas SET count = (SELECT COUNT(*) FROM relationships r JOIN contents c ON c.id = r.cid WHERE r.mid = ? AND c.status = 'publish') WHERE id = ?",
    )
    .bind(id)
    .bind(id)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn meta_recount_all(db: &Db) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE metas SET count = (SELECT COUNT(*) FROM relationships r JOIN contents c ON c.id = r.cid WHERE r.mid = metas.id AND c.status = 'publish')",
    )
    .execute(&db.pool)
    .await?;
    Ok(())
}

/// 批量取一组文章的分类/标签（单条 SQL，防 N+1；§15.2）。
pub async fn rels_for_contents(db: &Db, ids: &[i64]) -> Result<HashMap<i64, Vec<Meta>>> {
    let mut map: HashMap<i64, Vec<Meta>> = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT r.cid AS cid, m.id, m.name, m.slug, m.type, m.description, m.count, m.sort_order, m.parent_id \
         FROM relationships r JOIN metas m ON m.id = r.mid WHERE r.cid IN ({}) ORDER BY m.type ASC, m.sort_order ASC, m.id ASC",
        placeholders
    );
    let mut q = sqlx::query(&sql);
    for id in ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(&db.pool).await?;
    for r in rows {
        let cid: i64 = r.try_get("cid")?;
        let m = Meta {
            id: r.try_get("id")?,
            name: r.try_get("name")?,
            slug: r.try_get("slug")?,
            r#type: r.try_get("type")?,
            description: r.try_get("description")?,
            count: r.try_get("count")?,
            sort_order: r.try_get("sort_order")?,
            parent_id: r.try_get("parent_id")?,
        };
        map.entry(cid).or_default().push(m);
    }
    Ok(map)
}

pub async fn rels_for_content(db: &Db, cid: i64) -> Result<Vec<Meta>> {
    let mut m = rels_for_contents(db, &[cid]).await?;
    Ok(m.remove(&cid).unwrap_or_default())
}

pub async fn set_rels(db: &Db, cid: i64, meta_ids: &[i64]) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r = async {
        sqlx::query("DELETE FROM relationships WHERE cid = ?").bind(cid).execute(&mut *conn).await?;
        for mid in meta_ids {
            sqlx::query("INSERT OR IGNORE INTO relationships(cid, mid) VALUES(?, ?)")
                .bind(cid)
                .bind(mid)
                .execute(&mut *conn)
                .await?;
        }
        Ok::<(), sqlx::Error>(())
    }
    .await;
    match r {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(())
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e.into())
        }
    }
}

/// 按名称找或建 meta（文章提交时 `cats`/`tags` 是逗号分隔的名称列表）。
pub async fn meta_find_or_create(db: &Db, r#type: &str, name: &str) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        bail!("名称为空");
    }
    let mut slug = crate::util::slugify_ascii(name);
    if slug.is_empty() {
        slug = format!("{}-{}", if r#type == "category" { "cat" } else { "tag" }, &crate::util::sha256_hex(name.as_bytes())[..8]);
    }
    if let Some(m) = sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? AND (name = ? OR slug = ?) LIMIT 1")
        .bind(r#type)
        .bind(name)
        .bind(&slug)
        .fetch_optional(&db.pool)
        .await?
    {
        return Ok(m.id);
    }
    meta_create(db, name, &slug, r#type, "", 0).await
}

// ================= 评论 =================

pub async fn comments_approved(db: &Db, cid: i64, limit: i64, offset: i64) -> Result<Vec<Comment>> {
    Ok(
        sqlx::query_as::<_, Comment>(
            "SELECT * FROM comments WHERE cid = ? AND status = 'approved' ORDER BY created_at ASC, id ASC LIMIT ? OFFSET ?",
        )
        .bind(cid)
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?,
    )
}

pub async fn comments_count_status(db: &Db, cid: i64, status: Option<&str>) -> Result<i64> {
    let row = match status {
        Some(s) => {
            sqlx::query("SELECT COUNT(*) AS c FROM comments WHERE cid = ? AND status = ?")
                .bind(cid)
                .bind(s)
                .fetch_one(&db.pool)
                .await?
        }
        None => sqlx::query("SELECT COUNT(*) AS c FROM comments WHERE cid = ?").bind(cid).fetch_one(&db.pool).await?,
    };
    Ok(row.try_get::<i64, _>("c")?)
}

pub struct CommentInput {
    pub cid: i64,
    pub parent_id: i64,
    pub author_id: i64,
    pub author: String,
    pub mail: String,
    pub url: String,
    pub ip_prefix: String,
    pub agent: String,
    pub text: String,
    pub status: String,
}

pub async fn comment_insert(db: &Db, c: &CommentInput) -> Result<i64> {
    comment_insert_at(db, c, now()).await
}

/// 评论入库与 `comments_num` 刷新合并为同一写锁、同一事务（一次提交）。
/// 高并发评论写路径原先是 `comment_insert` + `recompute_comments_num` 两次拿锁、两次提交、
/// 三条语句；合并后为一次锁 + 一个事务 + INSERT/UPDATE 两条语句（RETURNING 直接带回最新计数）。
/// 返回 (新评论 id, 内容当前 comments_num)。
pub async fn comment_insert_with_count(db: &Db, c: &CommentInput) -> Result<(i64, i64)> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    let res = sqlx::query(
        "INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(c.cid)
    .bind(c.parent_id)
    .bind(c.author_id)
    .bind(&c.author)
    .bind(&c.mail)
    .bind(&c.url)
    .bind(&c.ip_prefix)
    .bind(&c.agent)
    .bind(&c.text)
    .bind(&c.status)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    let new_id = res.last_insert_rowid();
    let cnt: i64 = if c.status == "approved" {
        sqlx::query_scalar(
            "UPDATE contents SET comments_num = (SELECT COUNT(*) FROM comments WHERE cid = ? AND status = 'approved') WHERE id = ? RETURNING comments_num",
        )
        .bind(c.cid)
        .bind(c.cid)
        .fetch_one(&mut *tx)
        .await?
    } else {
        sqlx::query_scalar("SELECT comments_num FROM contents WHERE id = ?")
            .bind(c.cid)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0)
    };
    tx.commit().await?;
    Ok((new_id, cnt))
}

/// 批量写评论（组提交）：一个写锁 + 一个事务 + 一次提交。逐条 INSERT，
/// 事务末尾对批内出现过的内容 id 各刷新一次 `comments_num`（同批同文章只刷新一次）。
/// 返回与 `items` 同序的新评论 id；任一条失败整批回滚并返回错误。
pub async fn comments_insert_batch(db: &Db, items: &[CommentInput]) -> Result<Vec<i64>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    let ts = now();
    let mut ids = Vec::with_capacity(items.len());
    let mut approved_cids: Vec<i64> = Vec::new();
    for c in items {
        let res = sqlx::query(
            "INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(c.cid)
        .bind(c.parent_id)
        .bind(c.author_id)
        .bind(&c.author)
        .bind(&c.mail)
        .bind(&c.url)
        .bind(&c.ip_prefix)
        .bind(&c.agent)
        .bind(&c.text)
        .bind(&c.status)
        .bind(ts)
        .execute(&mut *tx)
        .await?;
        ids.push(res.last_insert_rowid());
        if c.status == "approved" {
            approved_cids.push(c.cid);
        }
    }
    approved_cids.sort_unstable();
    approved_cids.dedup();
    for cid in approved_cids {
        sqlx::query(
            "UPDATE contents SET comments_num = (SELECT COUNT(*) FROM comments WHERE cid = ? AND status = 'approved') WHERE id = ?",
        )
        .bind(cid)
        .bind(cid)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(ids)
}

/// 带显式 `created_at` 的插入（压测种子数据用；正常业务走 `comment_insert` 取当前时间）。
pub async fn comment_insert_at(db: &Db, c: &CommentInput, created_at: i64) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(c.cid)
    .bind(c.parent_id)
    .bind(c.author_id)
    .bind(&c.author)
    .bind(&c.mail)
    .bind(&c.url)
    .bind(&c.ip_prefix)
    .bind(&c.agent)
    .bind(&c.text)
    .bind(&c.status)
    .bind(created_at)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn comment_by_id(db: &Db, id: i64) -> Result<Option<Comment>> {
    Ok(sqlx::query_as::<_, Comment>("SELECT * FROM comments WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn comment_set_status(db: &Db, id: i64, status: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE comments SET status = ? WHERE id = ?").bind(status).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn comment_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM comments WHERE id = ? OR parent_id = ?").bind(id).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn comments_admin(
    db: &Db,
    status: Option<&str>,
    cid: Option<i64>,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Comment>, i64)> {
    let mut w = String::from("1=1");
    if status.is_some() {
        w.push_str(" AND status = ?");
    }
    if cid.is_some() {
        w.push_str(" AND cid = ?");
    }
    if q.is_some() {
        w.push_str(" AND (author LIKE ? OR text LIKE ?)");
    }
    let count_sql = format!("SELECT COUNT(*) AS c FROM comments WHERE {}", w);
    let list_sql = format!(
        "SELECT * FROM comments WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        w
    );
    let total: i64 = {
        let mut cq = sqlx::query(&count_sql);
        if let Some(s) = status {
            cq = cq.bind(s);
        }
        if let Some(c) = cid {
            cq = cq.bind(c);
        }
        if let Some(qs) = q {
            let p = format!("%{}%", qs);
            cq = cq.bind(p.clone()).bind(p);
        }
        cq.fetch_one(&db.pool).await?.try_get("c")?
    };
    let mut lq = sqlx::query_as::<_, Comment>(&list_sql);
    if let Some(s) = status {
        lq = lq.bind(s);
    }
    if let Some(c) = cid {
        lq = lq.bind(c);
    }
    if let Some(qs) = q {
        let p = format!("%{}%", qs);
        lq = lq.bind(p.clone()).bind(p);
    }
    let rows = lq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    Ok((rows, total))
}

/// 最近 N 天内已通过评论的时间戳（按站点时区归组由调用方做）。
pub async fn comment_timestamps_since(db: &Db, since: i64) -> Result<Vec<i64>> {
    let rows = sqlx::query("SELECT created_at FROM comments WHERE created_at >= ? AND status = 'approved'")
        .bind(since)
        .fetch_all(&db.pool)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(r.try_get::<i64, _>("created_at")?);
    }
    Ok(out)
}

/// 某 IP 段最近一次评论时间（评论间隔限流）。
pub async fn last_comment_time_by_ip(db: &Db, ip_prefix: &str) -> Result<Option<i64>> {
    let row = sqlx::query("SELECT MAX(created_at) AS t FROM comments WHERE ip_prefix = ?")
        .bind(ip_prefix)
        .fetch_one(&db.pool)
        .await?;
    Ok(row.try_get::<Option<i64>, _>("t").unwrap_or(None))
}

// ================= 媒体 =================

pub async fn media_insert(
    db: &Db,
    path: &str,
    mime: &str,
    width: i64,
    height: i64,
    bytes: i64,
    variants: &str,
    author_id: i64,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO media(path, mime, width, height, bytes, variants, created_at, author_id) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(path)
    .bind(mime)
    .bind(width)
    .bind(height)
    .bind(bytes)
    .bind(variants)
    .bind(now())
    .bind(author_id)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn media_update_variants(db: &Db, id: i64, variants: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET variants = ? WHERE id = ?").bind(variants).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn media_list(db: &Db, limit: i64, offset: i64) -> Result<(Vec<Media>, i64)> {
    let total: i64 = sqlx::query("SELECT COUNT(*) AS c FROM media").fetch_one(&db.pool).await?.try_get("c")?;
    let rows = sqlx::query_as::<_, Media>("SELECT * FROM media ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?")
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?;
    Ok((rows, total))
}

pub async fn media_by_id(db: &Db, id: i64) -> Result<Option<Media>> {
    Ok(sqlx::query_as::<_, Media>("SELECT * FROM media WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn media_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET cover_media_id = NULL WHERE cover_media_id = ?").bind(id).execute(&db.pool).await?;
    sqlx::query("DELETE FROM media WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

// ================= 会话 =================

pub async fn session_insert(
    db: &Db,
    id_hash: &str,
    user_id: i64,
    expires_at: i64,
    ip_prefix: &str,
    ua: &str,
) -> Result<()> {
    let _g = db.write().await;
    let t = now();
    sqlx::query("INSERT INTO sessions(id, user_id, created_at, last_seen_at, expires_at, ip_prefix, ua) VALUES(?,?,?,?,?,?,?)")
        .bind(id_hash)
        .bind(user_id)
        .bind(t)
        .bind(t)
        .bind(expires_at)
        .bind(ip_prefix)
        .bind(ua)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn session_get(db: &Db, id_hash: &str) -> Result<Option<SessionRow>> {
    Ok(sqlx::query_as::<_, SessionRow>("SELECT * FROM sessions WHERE id = ?")
        .bind(id_hash)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn session_touch(db: &Db, id_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE sessions SET last_seen_at = ?, expires_at = ? WHERE id = ?")
        .bind(now())
        .bind(now() + 30 * 86400)
        .bind(id_hash)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn session_delete(db: &Db, id_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM sessions WHERE id = ?").bind(id_hash).execute(&db.pool).await?;
    Ok(())
}

pub async fn session_delete_user(db: &Db, user_id: i64, except: Option<&str>) -> Result<()> {
    let _g = db.write().await;
    match except {
        Some(h) => {
            sqlx::query("DELETE FROM sessions WHERE user_id = ? AND id <> ?")
                .bind(user_id)
                .bind(h)
                .execute(&db.pool)
                .await?;
        }
        None => {
            sqlx::query("DELETE FROM sessions WHERE user_id = ?").bind(user_id).execute(&db.pool).await?;
        }
    }
    Ok(())
}

pub async fn session_list_user(db: &Db, user_id: i64) -> Result<Vec<SessionRow>> {
    Ok(sqlx::query_as::<_, SessionRow>("SELECT * FROM sessions WHERE user_id = ? ORDER BY last_seen_at DESC")
        .bind(user_id)
        .fetch_all(&db.pool)
        .await?)
}

pub async fn session_delete_expired(db: &Db) -> Result<u64> {
    let _g = db.write().await;
    let r = sqlx::query("DELETE FROM sessions WHERE expires_at < ?").bind(now()).execute(&db.pool).await?;
    Ok(r.rows_affected())
}

// ================= 审计 =================

pub async fn audit(db: &Db, user_id: i64, action: &str, target: &str, ip_prefix: &str, detail: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("INSERT INTO audit_log(created_at, user_id, action, target, ip_prefix, detail) VALUES(?,?,?,?,?,?)")
        .bind(now())
        .bind(user_id)
        .bind(action)
        .bind(target)
        .bind(ip_prefix)
        .bind(detail)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn audit_list(db: &Db, action: Option<&str>, limit: i64, offset: i64) -> Result<(Vec<AuditRow>, i64)> {
    let total: i64 = match action {
        Some(a) => {
            sqlx::query("SELECT COUNT(*) AS c FROM audit_log WHERE action = ?")
                .bind(a)
                .fetch_one(&db.pool)
                .await?
                .try_get("c")?
        }
        None => sqlx::query("SELECT COUNT(*) AS c FROM audit_log").fetch_one(&db.pool).await?.try_get("c")?,
    };
    let rows = match action {
        Some(a) => {
            sqlx::query_as::<_, AuditRow>("SELECT * FROM audit_log WHERE action = ? ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?")
                .bind(a)
                .bind(limit)
                .bind(offset)
                .fetch_all(&db.pool)
                .await?
        }
        None => {
            sqlx::query_as::<_, AuditRow>("SELECT * FROM audit_log ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?")
                .bind(limit)
                .bind(offset)
                .fetch_all(&db.pool)
                .await?
        }
    };
    Ok((rows, total))
}

// ================= plugin_kv（按 plugin_id 前缀隔离） =================

pub async fn kv_get(db: &Db, plugin_id: &str, key: &str) -> Result<Option<String>> {
    let row = sqlx::query("SELECT value, expires_at FROM plugin_kv WHERE plugin_id = ? AND key = ?")
        .bind(plugin_id)
        .bind(key)
        .fetch_optional(&db.pool)
        .await?;
    match row {
        Some(r) => {
            let exp: i64 = r.try_get("expires_at").unwrap_or(0);
            if exp != 0 && exp < now() {
                return Ok(None);
            }
            Ok(Some(r.try_get::<String, _>("value")?))
        }
        None => Ok(None),
    }
}

pub async fn kv_set(db: &Db, plugin_id: &str, key: &str, value: &str, expires_at: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("INSERT INTO plugin_kv(plugin_id, key, value, expires_at) VALUES(?,?,?,?) ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at")
        .bind(plugin_id)
        .bind(key)
        .bind(value)
        .bind(expires_at)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn kv_delete(db: &Db, plugin_id: &str, key: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM plugin_kv WHERE plugin_id = ? AND key = ?")
        .bind(plugin_id)
        .bind(key)
        .execute(&db.pool)
        .await?;
    Ok(())
}

// ================= 搜索（FTS5 trigram；<3 字符回退 LIKE） =================

pub async fn search(db: &Db, q: &str, limit: i64, offset: i64) -> Result<(Vec<SearchHit>, i64)> {
    let q = q.trim();
    if q.is_empty() {
        return Ok((vec![], 0));
    }
    let char_len = q.chars().count();
    if char_len >= 3 {
        let match_expr = format!("\"{}\"", q.replace('"', "\"\""));
        let total: i64 = sqlx::query(
            "SELECT COUNT(*) AS c FROM post_fts JOIN contents c ON c.id = post_fts.rowid WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post'",
        )
        .bind(&match_expr)
        .fetch_one(&db.pool)
        .await
        .map(|r| r.try_get::<i64, _>("c").unwrap_or(0))
        .unwrap_or(0);
        let rows = sqlx::query(
            "SELECT c.id AS id, c.title AS title, c.slug AS slug, c.created_at AS created_at, c.excerpt AS excerpt, c.comments_num AS comments_num, \
             snippet(post_fts, 1, '<mark>', '</mark>', '…', 16) AS snip \
             FROM post_fts JOIN contents c ON c.id = post_fts.rowid \
             WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post' \
             ORDER BY rank LIMIT ? OFFSET ?",
        )
        .bind(&match_expr)
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?;
        let mut hits = Vec::with_capacity(rows.len());
        for r in rows {
            hits.push(SearchHit {
                id: r.try_get("id")?,
                title: r.try_get("title")?,
                slug: r.try_get("slug")?,
                created_at: r.try_get("created_at")?,
                excerpt: r.try_get("excerpt")?,
                comments_num: r.try_get("comments_num")?,
                snippet: r.try_get("snip").unwrap_or_default(),
            });
        }
        Ok((hits, total))
    } else {
        let pat = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
        let total: i64 = sqlx::query(
            "SELECT COUNT(*) AS c FROM contents WHERE status='publish' AND type='post' AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\')",
        )
        .bind(&pat)
        .bind(&pat)
        .fetch_one(&db.pool)
        .await?
        .try_get("c")?;
        let rows = sqlx::query_as::<_, Content>(
            "SELECT * FROM contents WHERE status='publish' AND type='post' AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\') ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(&pat)
        .bind(&pat)
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?;
        let hits = rows
            .into_iter()
            .map(|c| {
                let snippet = format!("<mark>{}</mark>", q);
                SearchHit {
                    id: c.id,
                    title: c.title,
                    slug: c.slug,
                    created_at: c.created_at,
                    excerpt: c.excerpt,
                    comments_num: c.comments_num,
                    snippet,
                }
            })
            .collect();
        Ok((hits, total))
    }
}

// ================= 统计 =================

#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct Stats {
    pub posts: i64,
    pub pages: i64,
    pub comments: i64,
    pub pending: i64,
    pub media: i64,
    pub users: i64,
    pub db_bytes: u64,
}

pub async fn stats(db: &Db) -> Result<Stats> {
    let q = |sql: &'static str| {
        let pool = db.pool.clone();
        async move { sqlx::query(sql).fetch_one(&pool).await.map(|r| r.try_get::<i64, _>("c").unwrap_or(0)).unwrap_or(0) }
    };
    let posts = q("SELECT COUNT(*) AS c FROM contents WHERE type='post' AND status='publish'").await;
    let pages = q("SELECT COUNT(*) AS c FROM contents WHERE type='page' AND status='publish'").await;
    let comments = q("SELECT COUNT(*) AS c FROM comments").await;
    let pending = q("SELECT COUNT(*) AS c FROM comments WHERE status='waiting'").await;
    let media = q("SELECT COUNT(*) AS c FROM media").await;
    let users = q("SELECT COUNT(*) AS c FROM users").await;
    let db_bytes = sqlx::query("PRAGMA page_count").fetch_one(&db.pool).await.ok().and_then(|r| r.try_get::<i64, _>(0).ok()).unwrap_or(0) as u64
        * sqlx::query("PRAGMA page_size").fetch_one(&db.pool).await.ok().and_then(|r| r.try_get::<i64, _>(0).ok()).unwrap_or(0) as u64;
    Ok(Stats { posts, pages, comments, pending, media, users, db_bytes })
}

pub async fn all_published_for_static(db: &Db) -> Result<Vec<Content>> {
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status = 'publish' ORDER BY created_at DESC, id DESC",
    )
    .fetch_all(&db.pool)
    .await?)
}

pub async fn set_user_totp_enabled(db: &Db, id: i64, enabled: bool) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET totp_enabled = ? WHERE id = ?")
        .bind(if enabled { 1 } else { 0 })
        .bind(id)
        .execute(&db.pool)
        .await
        .context("更新 2FA 状态失败")?;
    Ok(())
}

// ================= 应用令牌（JSON API） =================

/// 新建应用令牌（调用方生成明文 `pgl_` + 64 hex，只把 sha256 哈希与前缀交给这里）。
pub async fn api_token_create(
    db: &Db,
    user_id: i64,
    name: &str,
    prefix: &str,
    token_hash: &str,
    expires_at: i64,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO api_tokens(user_id, name, prefix, token_hash, created_at, last_used_at, expires_at) VALUES(?,?,?,?,?,0,?)",
    )
    .bind(user_id)
    .bind(name)
    .bind(prefix)
    .bind(token_hash)
    .bind(now())
    .bind(expires_at)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn api_token_list(db: &Db, user_id: i64) -> Result<Vec<ApiToken>> {
    Ok(sqlx::query_as::<_, ApiToken>("SELECT * FROM api_tokens WHERE user_id = ? ORDER BY id DESC")
        .bind(user_id)
        .fetch_all(&db.pool)
        .await?)
}

pub async fn api_token_count(db: &Db, user_id: i64) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM api_tokens WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&db.pool)
        .await?;
    Ok(r.try_get::<i64, _>("c").unwrap_or(0))
}

pub async fn api_token_by_hash(db: &Db, token_hash: &str) -> Result<Option<ApiToken>> {
    Ok(sqlx::query_as::<_, ApiToken>("SELECT * FROM api_tokens WHERE token_hash = ? LIMIT 1")
        .bind(token_hash)
        .fetch_optional(&db.pool)
        .await?)
}

/// 最近使用时间（`last_used_at`）按 60 秒节流写入，避免每个 API 请求都抢一次写锁。
pub async fn api_token_touch(db: &Db, id: i64, last_used_at: i64) -> Result<()> {
    if now() - last_used_at < 60 {
        return Ok(());
    }
    let _g = db.write().await;
    sqlx::query("UPDATE api_tokens SET last_used_at = ? WHERE id = ?")
        .bind(now())
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 撤销令牌（只能撤销自己名下的）。
pub async fn api_token_delete(db: &Db, id: i64, user_id: i64) -> Result<bool> {
    let _g = db.write().await;
    let res = sqlx::query("DELETE FROM api_tokens WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&db.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// 按 id 撤销令牌（CLI 管理员用，不限归属）。
pub async fn api_token_delete_any(db: &Db, id: i64) -> Result<bool> {
    let _g = db.write().await;
    let res = sqlx::query("DELETE FROM api_tokens WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(res.rows_affected() > 0)
}

/// JSON API 内容列表：类型/状态/作者都可选过滤；按发布时间倒序分页。
pub async fn api_list_contents(
    db: &Db,
    r#type: Option<&str>,
    status: Option<&str>,
    author_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Content>, i64)> {
    let mut conds: Vec<&str> = Vec::new();
    if r#type.is_some() {
        conds.push("type = ?");
    }
    if status.is_some() {
        conds.push("status = ?");
    }
    if author_id.is_some() {
        conds.push("author_id = ?");
    }
    let where_sql = if conds.is_empty() { "1=1".to_string() } else { conds.join(" AND ") };
    let count_sql = format!("SELECT COUNT(*) AS c FROM contents WHERE {where_sql}");
    let list_sql = format!(
        "SELECT * FROM contents WHERE {where_sql} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?"
    );
    let mut cq = sqlx::query(&count_sql);
    let mut lq = sqlx::query_as::<_, Content>(&list_sql);
    if let Some(t) = r#type {
        cq = cq.bind(t);
        lq = lq.bind(t);
    }
    if let Some(s) = status {
        cq = cq.bind(s);
        lq = lq.bind(s);
    }
    if let Some(a) = author_id {
        cq = cq.bind(a);
        lq = lq.bind(a);
    }
    let total: i64 = cq.fetch_one(&db.pool).await?.try_get("c")?;
    let rows = lq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    Ok((rows, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pagella-core-{}-{}-{}",
            tag,
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    async fn seed_db(tag: &str) -> (std::path::PathBuf, Db) {
        let dir = tmp_dir(tag);
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        assert_eq!(db.migrate().await.expect("迁移"), crate::version::SCHEMA_VERSION);
        sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
            .execute(&db.pool)
            .await
            .expect("插入测试用户");
        (dir, db)
    }

    #[tokio::test]
    async fn content_title_raw_roundtrip_and_derived_update() {
        let (dir, db) = seed_db("derived").await;
        let input = ContentInput {
            title: "过滤后标题".into(),
            title_raw: "原始标题".into(),
            slug: "p1".into(),
            r#type: "post".into(),
            status: "publish".into(),
            author_id: 1,
            created_at: 100,
            modified_at: 200,
            text: "原文".into(),
            html: "<p>旧</p>".into(),
            html_hash: "h1".into(),
            excerpt: "旧摘要".into(),
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
        };
        let id = content_create(&db, &input).await.expect("创建内容");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "过滤后标题");
        assert_eq!(c.title_raw, "原始标题");
        assert_eq!(c.modified_at, 200);

        // 写路径重放：只更新派生列（title/html/html_hash/excerpt），不改 modified_at / text / title_raw
        content_update_derived(&db, id, "重放标题", "<p>新</p>", "h2", "新摘要")
            .await
            .expect("重放更新");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "重放标题");
        assert_eq!(c.html, "<p>新</p>");
        assert_eq!(c.html_hash, "h2");
        assert_eq!(c.excerpt, "新摘要");
        assert_eq!(c.title_raw, "原始标题", "title_raw 不应被重放覆盖");
        assert_eq!(c.text, "原文", "text 不应被重放改写");
        assert_eq!(c.modified_at, 200, "重放不应改变文章修改时间");

        let rows = content_all_for_rebuild(&db).await.expect("重放输入");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].title_raw, "原始标题");

        // 普通保存写入 title_raw
        let upd = ContentUpdate {
            title: "新标题".into(),
            title_raw: "新原始标题".into(),
            slug: "p1".into(),
            status: "publish".into(),
            text: "新原文".into(),
            html: "<p>再新</p>".into(),
            html_hash: "h3".into(),
            excerpt: "再新摘要".into(),
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: "/custom/p1.html".into(),
            modified_at: 300,
        };
        content_update(&db, id, &upd).await.expect("更新内容");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "新标题");
        assert_eq!(c.title_raw, "新原始标题");
        assert_eq!(c.modified_at, 300);
        assert_eq!(c.url_path, "/custom/p1.html", "自定义链接应能落库并读回");
        let links = content_links_all(&db).await.expect("链接行");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url_path, "/custom/p1.html");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn comment_insert_with_count_and_views_batch() {
        let (dir, db) = seed_db("speed069").await;
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容");
        let mk = |status: &str| CommentInput {
            cid: 1,
            parent_id: 0,
            author_id: 0,
            author: "a".into(),
            mail: "a@b.c".into(),
            url: String::new(),
            ip_prefix: "1.2.3".into(),
            agent: "ua".into(),
            text: "hello".into(),
            status: status.into(),
        };
        let (id1, n1) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论1");
        assert!(id1 > 0);
        assert_eq!(n1, 1, "首条审核通过评论计入 comments_num");
        let (_id2, n2) = comment_insert_with_count(&db, &mk("waiting")).await.expect("评论2");
        assert_eq!(n2, 1, "待审核评论不改变 comments_num");
        let (_id3, n3) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论3");
        assert_eq!(n3, 2);

        // 批量浏览数：同一 id 多条增量累加，不存在的 id 忽略，空批次不报错
        add_views_batch(&db, &[(1, 5), (999, 3), (1, 7), (0, 1)]).await.expect("批量 views");
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.views, 12);
        add_views_batch(&db, &[]).await.expect("空批次");
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.views, 12);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn comments_insert_batch_groups_counts() {
        let (dir, db) = seed_db("speed069b").await;
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p1','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容1");
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(2,'t2','p2','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容2");
        let mk = |cid: i64, status: &str| CommentInput {
            cid,
            parent_id: 0,
            author_id: 0,
            author: "a".into(),
            mail: "a@b.c".into(),
            url: String::new(),
            ip_prefix: "1.2.3".into(),
            agent: "ua".into(),
            text: "hello".into(),
            status: status.into(),
        };
        assert!(comments_insert_batch(&db, &[]).await.expect("空批次").is_empty());
        let batch = vec![
            mk(1, "approved"),
            mk(1, "approved"),
            mk(1, "waiting"),
            mk(2, "approved"),
            mk(2, "waiting"),
        ];
        let ids = comments_insert_batch(&db, &batch).await.expect("批量写入");
        assert_eq!(ids.len(), 5);
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "id 应按提交顺序递增: {ids:?}");
        let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
        let c2 = content_by_id(&db, 2).await.expect("读取2").expect("内容2");
        assert_eq!(c1.comments_num, 2, "内容1：两条通过 + 一条待审");
        assert_eq!(c2.comments_num, 1, "内容2：一条通过 + 一条待审");
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE status = 'waiting'")
            .fetch_one(&db.pool)
            .await
            .expect("统计待审");
        assert_eq!(waiting, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrate_v1_to_v2_backfills_title_raw() {
        let dir = tmp_dir("mig");
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        // 手工构造 schema v1 库（与 0.1.3 的库一致）
        let mut tx = db.pool.begin().await.expect("开启事务");
        sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
            .execute(&mut *tx)
            .await
            .expect("执行 v1 初始化");
        tx.commit().await.expect("提交");
        sqlx::query("INSERT INTO options(name, value) VALUES('db_schema','1')")
            .execute(&db.pool)
            .await
            .expect("写入 db_schema=1");
        sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
            .execute(&db.pool)
            .await
            .expect("插入测试用户");
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'旧标题','old','post','publish',1,1,1,'t','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入旧内容");

        assert_eq!(db.migrate().await.expect("v1→v4 迁移"), crate::version::SCHEMA_VERSION);
        assert_eq!(db.schema_version().await.expect("schema"), crate::version::SCHEMA_VERSION);
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.title, "旧标题");
        assert_eq!(c.title_raw, "旧标题", "迁移应把旧标题回填为 title_raw");
        assert_eq!(c.text, "t");
        assert_eq!(c.html, "<p>x</p>");
        assert_eq!(c.url_path, "", "旧内容 url_path 应默认空串");
        // v4：api_tokens 表已建好、可查
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens").fetch_one(&db.pool).await.expect("api_tokens 可查");
        assert_eq!(n, 0);

        // 幂等：重复迁移不再改动数据
        assert_eq!(db.migrate().await.expect("再次迁移"), crate::version::SCHEMA_VERSION);
        let _ = std::fs::remove_dir_all(dir);
    }
}
