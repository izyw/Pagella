use crate::db::Db;
use crate::models::*;
use anyhow::{bail, Result};
use sqlx::Row;
use std::collections::HashMap;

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
    sqlx::query("UPDATE metas SET parent_id = 0 WHERE parent_id = ?").bind(id).execute(&db.pool).await?;
    sqlx::query("DELETE FROM metas WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

/// 直接子术语（按 type + parent_id）。
pub async fn meta_children(db: &Db, r#type: &str, parent_id: i64) -> Result<Vec<Meta>> {
    Ok(sqlx::query_as::<_, Meta>(
        "SELECT * FROM metas WHERE type = ? AND parent_id = ? ORDER BY sort_order ASC, id ASC",
    )
    .bind(r#type)
    .bind(parent_id)
    .fetch_all(&db.pool)
    .await?)
}

/// 带父级的术语创建（parent_id = 0 表示顶级）。
pub async fn meta_create_full(
    db: &Db,
    name: &str,
    slug: &str,
    r#type: &str,
    description: &str,
    sort_order: i64,
    parent_id: i64,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO metas(name, slug, type, description, count, sort_order, parent_id) VALUES(?,?,?,?,0,?,?)",
    )
    .bind(name)
    .bind(slug)
    .bind(r#type)
    .bind(description)
    .bind(sort_order)
    .bind(parent_id)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

/// 带父级的术语更新。
pub async fn meta_update_full(
    db: &Db,
    id: i64,
    name: &str,
    slug: &str,
    description: &str,
    sort_order: i64,
    parent_id: i64,
) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE metas SET name = ?, slug = ?, description = ?, sort_order = ?, parent_id = ? WHERE id = ?")
        .bind(name)
        .bind(slug)
        .bind(description)
        .bind(sort_order)
        .bind(parent_id)
        .bind(id)
        .execute(&db.pool)
        .await?;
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
    Ok(meta_find_or_create_ex(db, r#type, name).await?.0)
}

/// 同 `meta_find_or_create`，额外返回本次是否新建（供 `action.meta.created` 使用）。
pub async fn meta_find_or_create_ex(db: &Db, r#type: &str, name: &str) -> Result<(i64, bool)> {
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
        return Ok((m.id, false));
    }
    let id = meta_create(db, name, &slug, r#type, "", 0).await?;
    Ok((id, true))
}
