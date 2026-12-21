use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;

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
