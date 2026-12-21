use crate::db::Db;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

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

/// 原子自增（计数场景）：在单写通道内读旧值 + 写新值，并发调用不丢计数。
/// 旧值缺失或不是整数时按 0 计；结果为饱和 i64。返回自增后的值。
pub async fn kv_incr(db: &Db, plugin_id: &str, key: &str, delta: i64) -> Result<i64> {
    let _g = db.write().await;
    let cur: Option<String> =
        sqlx::query_scalar("SELECT value FROM plugin_kv WHERE plugin_id = ? AND key = ? AND (expires_at = 0 OR expires_at >= ?)")
            .bind(plugin_id)
            .bind(key)
            .bind(now())
            .fetch_optional(&db.pool)
            .await?;
    let base = cur
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let next = base.saturating_add(delta);
    sqlx::query("INSERT INTO plugin_kv(plugin_id, key, value, expires_at) VALUES(?,?,?,0) ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, expires_at = 0")
        .bind(plugin_id)
        .bind(key)
        .bind(next.to_string())
        .execute(&db.pool)
        .await?;
    Ok(next)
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
