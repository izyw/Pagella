use crate::db::Db;
use crate::version::RENDERER_VERSION;
use anyhow::Result;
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

/// 删除名称以 `prefix` 开头的全部选项（卸载插件时清理 `plugin.<id>.` 配置）。
pub async fn opt_delete_prefix(db: &Db, prefix: &str) -> Result<u64> {
    let _g = db.write().await;
    let pat = format!(
        "{}%",
        prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    );
    let r = sqlx::query("DELETE FROM options WHERE name LIKE ? ESCAPE '\\'")
        .bind(pat)
        .execute(&db.pool)
        .await?;
    Ok(r.rows_affected())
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
