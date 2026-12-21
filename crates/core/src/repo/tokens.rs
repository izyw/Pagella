use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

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
