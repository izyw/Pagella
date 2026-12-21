use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

// ================= schema 7：Hugo 借鉴能力（引用 / 别名 / 依赖 / 翻译 / 相关 / 分节搜索 / 附件） =================

/// 内容翻译关联：同 `translation_key` 的其他已发布内容。
pub async fn translations_for(db: &Db, key: &str, exclude_id: i64) -> Result<Vec<Content>> {
    if key.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE translation_key = ? AND status = 'publish' AND id <> ? ORDER BY lang ASC, id ASC",
    )
    .bind(key)
    .bind(exclude_id)
    .fetch_all(&db.pool)
    .await?)
}

/// 内部引用依赖：整体替换某篇内容的 `content_links`。
pub async fn links_replace(db: &Db, src_id: i64, links: &[(i64, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_links WHERE src_id = ?").bind(src_id).execute(&mut *tx).await?;
    let mut seen: std::collections::HashSet<(i64, String)> = std::collections::HashSet::new();
    for (dst, raw) in links {
        if !seen.insert((*dst, raw.clone())) {
            continue;
        }
        sqlx::query("INSERT OR IGNORE INTO content_links(src_id, dst_id, raw) VALUES(?,?,?)")
            .bind(src_id)
            .bind(dst)
            .bind(raw)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 引用了某目标内容（或已不存在目标）的源内容 id 列表（用于链接变更后的重渲染）。
pub async fn links_sources_for(db: &Db, dst_id: i64) -> Result<Vec<i64>> {
    let rows = sqlx::query("SELECT DISTINCT src_id FROM content_links WHERE dst_id = ?")
        .bind(dst_id)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<i64, _>("src_id").ok()).collect())
}

/// 内容级别名/旧链接：整体替换（保存表单时提交完整列表）。
pub async fn redirects_replace(db: &Db, content_id: i64, paths: &[String]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_redirects WHERE content_id = ?")
        .bind(content_id)
        .execute(&mut *tx)
        .await?;
    for p in paths {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        // 已被其他内容占用为别名的路径跳过（同一路径只保留最先登记者）
        sqlx::query(
            "INSERT INTO content_redirects(old_path, content_id, created_at) VALUES(?,?,?) ON CONFLICT(old_path) DO UPDATE SET content_id = excluded.content_id",
        )
        .bind(p)
        .bind(content_id)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 登记一条别名（旧链接自动登记 / 后台手填）。若路径被另一条内容占用则覆盖为目标（最新内容优先）。
pub async fn redirect_add(db: &Db, old_path: &str, content_id: i64) -> Result<()> {
    let old_path = old_path.trim();
    if old_path.is_empty() {
        return Ok(());
    }
    let _g = db.write().await;
    sqlx::query(
        "INSERT INTO content_redirects(old_path, content_id, created_at) VALUES(?,?,?) ON CONFLICT(old_path) DO UPDATE SET content_id = excluded.content_id, created_at = excluded.created_at",
    )
    .bind(old_path)
    .bind(content_id)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn redirects_for_content(db: &Db, content_id: i64) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT old_path FROM content_redirects WHERE content_id = ? ORDER BY old_path ASC")
        .bind(content_id)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<String, _>("old_path").ok()).collect())
}

pub async fn redirect_lookup(db: &Db, path: &str) -> Result<Option<i64>> {
    let row = sqlx::query("SELECT content_id FROM content_redirects WHERE old_path = ?")
        .bind(path)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row.and_then(|r| r.try_get::<i64, _>("content_id").ok()))
}

pub async fn redirects_all(db: &Db) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query("SELECT old_path, content_id FROM content_redirects ORDER BY old_path ASC")
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some((r.try_get::<String, _>("old_path").ok()?, r.try_get::<i64, _>("content_id").ok()?))
        })
        .collect())
}

// ---------- 页面依赖（增量重建） ----------

/// 全量重建结束后整体替换依赖表：`(page_path, dep_kind, dep_key, dep_hash)`。
pub async fn page_deps_replace_all(db: &Db, rows: &[(String, String, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM page_deps").execute(&mut *tx).await?;
    let mut seen: std::collections::HashSet<(String, String, String)> = std::collections::HashSet::new();
    for (path, kind, key, hash) in rows {
        if !seen.insert((path.clone(), kind.clone(), key.clone())) {
            continue;
        }
        sqlx::query("INSERT INTO page_deps(page_path, dep_kind, dep_key, dep_hash) VALUES(?,?,?,?)")
            .bind(path)
            .bind(kind)
            .bind(key)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 依赖了 `(kind, key)` 的静态页路径列表。
pub async fn page_deps_pages_for(db: &Db, kind: &str, key: &str) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT DISTINCT page_path FROM page_deps WHERE dep_kind = ? AND dep_key = ?")
        .bind(kind)
        .bind(key)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<String, _>("page_path").ok()).collect())
}

pub async fn page_deps_entries(db: &Db, kind: &str, key: &str) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query("SELECT page_path, dep_hash FROM page_deps WHERE dep_kind = ? AND dep_key = ?")
        .bind(kind)
        .bind(key)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<String, _>("page_path").ok()?, r.try_get::<String, _>("dep_hash").ok()?)))
        .collect())
}

pub async fn page_deps_replace_pages(db: &Db, pages: &[String], rows: &[(String, String, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    for pg in pages {
        sqlx::query("DELETE FROM page_deps WHERE page_path = ?").bind(pg).execute(&mut *tx).await?;
    }
    for (pg, kind, key, hash) in rows {
        sqlx::query("INSERT OR REPLACE INTO page_deps(page_path, dep_kind, dep_key, dep_hash) VALUES(?,?,?,?)")
            .bind(pg)
            .bind(kind)
            .bind(key)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn page_deps_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM page_deps").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c").unwrap_or(0))
}

// ---------- 相关内容 ----------

pub async fn related_replace(db: &Db, src_id: i64, pairs: &[(i64, f64)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_related WHERE src_id = ?").bind(src_id).execute(&mut *tx).await?;
    for (dst, score) in pairs {
        if *dst == src_id {
            continue;
        }
        sqlx::query("INSERT OR REPLACE INTO content_related(src_id, dst_id, score) VALUES(?,?,?)")
            .bind(src_id)
            .bind(dst)
            .bind(score)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 读取相关内容（仅返回仍为已发布状态的目标）。
pub async fn related_for(db: &Db, src_id: i64, limit: i64) -> Result<Vec<(i64, f64)>> {
    let rows = sqlx::query(
        "SELECT r.dst_id AS dst_id, r.score AS score FROM content_related r JOIN contents c ON c.id = r.dst_id \
         WHERE r.src_id = ? AND c.status = 'publish' ORDER BY r.score DESC, r.dst_id DESC LIMIT ?",
    )
    .bind(src_id)
    .bind(limit.clamp(1, 50))
    .fetch_all(&db.pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<i64, _>("dst_id").ok()?, r.try_get::<f64, _>("score").ok()?)))
        .collect())
}

pub async fn related_delete_dst(db: &Db, dst_id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM content_related WHERE dst_id = ?").bind(dst_id).execute(&db.pool).await?;
    Ok(())
}

// ---------- 正文分节 ----------

/// 整体替换某篇内容的分节（`(anchor, level, heading, body)`）。
pub async fn sections_replace(db: &Db, cid: i64, secs: &[(String, i64, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_sections WHERE cid = ?").bind(cid).execute(&mut *tx).await?;
    for (anchor, level, heading, body) in secs {
        sqlx::query("INSERT INTO content_sections(cid, anchor, level, heading, body) VALUES(?,?,?,?,?)")
            .bind(cid)
            .bind(anchor)
            .bind(level)
            .bind(heading)
            .bind(body)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn sections_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM content_sections").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c").unwrap_or(0))
}

/// 已发布内容 id 列表（用于低成本补齐分节）。
pub async fn published_ids(db: &Db) -> Result<Vec<(i64, String)>> {
    let rows = sqlx::query("SELECT id, html FROM contents WHERE status = 'publish' ORDER BY id ASC")
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<i64, _>("id").ok()?, r.try_get::<String, _>("html").ok()?)))
        .collect())
}

// ---------- 媒体归属（附件） ----------

pub async fn media_set_owner(db: &Db, media_id: i64, content_id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET owner_content_id = ? WHERE id = ?")
        .bind(content_id.max(0))
        .bind(media_id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn media_by_owner(db: &Db, content_id: i64) -> Result<Vec<Media>> {
    if content_id <= 0 {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, Media>(
        "SELECT * FROM media WHERE owner_content_id = ? ORDER BY id ASC",
    )
    .bind(content_id)
    .fetch_all(&db.pool)
    .await?)
}
