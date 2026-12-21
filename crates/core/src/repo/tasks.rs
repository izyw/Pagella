use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;

// ================= 插件任务（schema 6） =================

pub async fn task_upsert(
    db: &Db,
    plugin_id: &str,
    name: &str,
    due_at: i64,
    interval_sec: i64,
    payload: &str,
) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "INSERT INTO plugin_tasks(plugin_id, name, due_at, interval_sec, payload, created_at) VALUES(?,?,?,?,?,?) \
         ON CONFLICT(plugin_id, name) DO UPDATE SET due_at = excluded.due_at, interval_sec = excluded.interval_sec, payload = excluded.payload",
    )
    .bind(plugin_id)
    .bind(name)
    .bind(due_at)
    .bind(interval_sec.max(0))
    .bind(payload)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn task_cancel(db: &Db, plugin_id: &str, name: &str) -> Result<bool> {
    let _g = db.write().await;
    let r = sqlx::query("DELETE FROM plugin_tasks WHERE plugin_id = ? AND name = ?")
        .bind(plugin_id)
        .bind(name)
        .execute(&db.pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn task_cancel_all(db: &Db, plugin_id: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM plugin_tasks WHERE plugin_id = ?").bind(plugin_id).execute(&db.pool).await?;
    Ok(())
}

/// 清空全部由 `filter.register` 声明的注册任务（名称以 `reg:` 开头），重载注册表时重建。
pub async fn task_clear_registered(db: &Db) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM plugin_tasks WHERE name LIKE 'reg:%'").execute(&db.pool).await?;
    Ok(())
}

pub async fn task_due(db: &Db, ts: i64, limit: i64) -> Result<Vec<PluginTask>> {
    Ok(sqlx::query_as::<_, PluginTask>(
        "SELECT * FROM plugin_tasks WHERE due_at <= ? ORDER BY due_at ASC LIMIT ?",
    )
    .bind(ts)
    .bind(limit.clamp(1, 100))
    .fetch_all(&db.pool)
    .await?)
}

/// 任务执行后的推进：周期任务顺延到 now + interval，单次任务删除。
pub async fn task_after_run(db: &Db, plugin_id: &str, name: &str, interval_sec: i64, now_ts: i64) -> Result<()> {
    let _g = db.write().await;
    if interval_sec > 0 {
        sqlx::query("UPDATE plugin_tasks SET due_at = ? WHERE plugin_id = ? AND name = ?")
            .bind(now_ts + interval_sec)
            .bind(plugin_id)
            .bind(name)
            .execute(&db.pool)
            .await?;
    } else {
        sqlx::query("DELETE FROM plugin_tasks WHERE plugin_id = ? AND name = ?")
            .bind(plugin_id)
            .bind(name)
            .execute(&db.pool)
            .await?;
    }
    Ok(())
}
