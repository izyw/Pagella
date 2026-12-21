use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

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
