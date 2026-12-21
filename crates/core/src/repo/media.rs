use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

// ================= 媒体 =================

#[allow(clippy::too_many_arguments)]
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

/// 批量取媒体路径（id → path）；缺失的 id 不在结果里。列表卡片补封面用，避免逐条查询。
pub async fn media_paths_by_ids(db: &Db, ids: &[i64]) -> Result<std::collections::HashMap<i64, String>> {
    let mut out = std::collections::HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut qb = sqlx::QueryBuilder::new("SELECT id, path FROM media WHERE id IN (");
    {
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(*id);
        }
    }
    qb.push(")");
    let rows: Vec<(i64, String)> = qb.build_query_as().fetch_all(&db.pool).await?;
    for (id, path) in rows {
        out.insert(id, path);
    }
    Ok(out)
}

pub async fn media_by_id(db: &Db, id: i64) -> Result<Option<Media>> {
    Ok(sqlx::query_as::<_, Media>("SELECT * FROM media WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

/// 按相对路径查媒体（路径按内容哈希 + 年月生成，同一张图重复上传命中同一条）。
pub async fn media_by_path(db: &Db, path: &str) -> Result<Option<Media>> {
    Ok(sqlx::query_as::<_, Media>("SELECT * FROM media WHERE path = ?").bind(path).fetch_optional(&db.pool).await?)
}

/// 更新媒体元数据（标题 / 替代文本 / 说明）。
pub async fn media_update_meta(db: &Db, id: i64, title: &str, alt: &str, caption: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET title = ?, alt = ?, caption = ? WHERE id = ?")
        .bind(title)
        .bind(alt)
        .bind(caption)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn media_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET cover_media_id = NULL WHERE cover_media_id = ?").bind(id).execute(&db.pool).await?;
    sqlx::query("DELETE FROM media WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}
