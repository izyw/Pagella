use crate::db::Db;
use crate::models::*;
use anyhow::{Context, Result};
use sqlx::Row;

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
    // 同步清零 last_step（审计 #6），与 user_set_totp 口径一致。
    sqlx::query("UPDATE users SET totp_enabled = ?, totp_last_step = 0 WHERE id = ?")
        .bind(if enabled { 1 } else { 0 })
        .bind(id)
        .execute(&db.pool)
        .await
        .context("更新 2FA 状态失败")?;
    Ok(())
}
