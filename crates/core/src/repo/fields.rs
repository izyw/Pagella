use crate::db::Db;
use crate::models::*;
use anyhow::Result;
use std::collections::HashMap;

// ================= 自定义字段（schema 5） =================

pub const FIELD_MAX_COUNT: usize = 30;
pub const FIELD_NAME_MAX_CHARS: usize = 64;
pub const FIELD_VALUE_MAX_CHARS: usize = 10_000;

/// 归一化自定义字段：去首尾空白、丢弃空名、同名后者覆盖前者、校验名称与长度、按名称排序。
pub fn normalize_fields(input: &[(String, String)]) -> std::result::Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (raw_name, raw_value) in input {
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        if name.chars().count() > FIELD_NAME_MAX_CHARS {
            return Err(format!("自定义字段名过长（最多 {FIELD_NAME_MAX_CHARS} 字）"));
        }
        if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!("自定义字段名「{name}」不能包含空白或控制字符"));
        }
        let value = raw_value.trim();
        if value.chars().count() > FIELD_VALUE_MAX_CHARS {
            return Err(format!("自定义字段「{name}」的值过长（最多 {FIELD_VALUE_MAX_CHARS} 字）"));
        }
        if let Some(slot) = out.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value.to_string();
        } else {
            out.push((name.to_string(), value.to_string()));
        }
    }
    if out.len() > FIELD_MAX_COUNT {
        return Err(format!("自定义字段最多 {FIELD_MAX_COUNT} 个"));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub async fn fields_for_content(db: &Db, cid: i64) -> Result<Vec<ContentField>> {
    Ok(sqlx::query_as::<_, ContentField>(
        "SELECT cid, name, value FROM content_fields WHERE cid = ? ORDER BY name COLLATE BINARY",
    )
    .bind(cid)
    .fetch_all(&db.pool)
    .await?)
}

pub async fn fields_for_contents(db: &Db, ids: &[i64]) -> Result<HashMap<i64, Vec<ContentField>>> {
    let mut out: HashMap<i64, Vec<ContentField>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT cid, name, value FROM content_fields WHERE cid IN ({ph}) ORDER BY cid, name COLLATE BINARY"
    );
    let mut q = sqlx::query_as::<_, ContentField>(&sql);
    for id in ids {
        q = q.bind(id);
    }
    for f in q.fetch_all(&db.pool).await? {
        out.entry(f.cid).or_default().push(f);
    }
    Ok(out)
}

/// 整体替换一篇内容的自定义字段（调用方先经 `normalize_fields`）。
/// 记录一次站内搜索词（去首尾空白；空串或超过 64 字符忽略）。
pub async fn search_stats_record(db: &Db, query: &str) -> Result<()> {
    let q = query.trim();
    if q.is_empty() || q.chars().count() > 64 {
        return Ok(());
    }
    let _g = db.write().await;
    sqlx::query(
        "INSERT INTO search_stats(query, hits, last_at) VALUES(?, 1, ?) \
         ON CONFLICT(query) DO UPDATE SET hits = hits + 1, last_at = excluded.last_at",
    )
    .bind(q)
    .bind(crate::util::now())
    .execute(&db.pool)
    .await?;
    Ok(())
}

/// 搜索热词 Top N（按命中次数降序、最近使用时间降序）：返回 `(词, 次数, 最近时间)`。
pub async fn search_stats_top(db: &Db, limit: i64) -> Result<Vec<(String, i64, i64)>> {
    use sqlx::Row;
    let rows = sqlx::query("SELECT query, hits, last_at FROM search_stats ORDER BY hits DESC, last_at DESC LIMIT ?")
        .bind(limit.clamp(1, 100))
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.into_iter().map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1), r.get::<i64, _>(2))).collect())
}

pub async fn fields_set(db: &Db, cid: i64, fields: &[(String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r = async {
        sqlx::query("DELETE FROM content_fields WHERE cid = ?").bind(cid).execute(&mut *conn).await?;
        for (name, value) in fields {
            sqlx::query("INSERT INTO content_fields(cid, name, value) VALUES(?,?,?)")
                .bind(cid)
                .bind(name)
                .bind(value)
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
