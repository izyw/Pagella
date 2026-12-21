use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;

// ================= 修订版本（schema 5） =================

/// 每篇内容保留的修订上限：超出时删除最旧的。
pub const REVISION_KEEP: i64 = 50;

/// 自定义字段 → 修订快照 JSON 对象字符串。
pub fn fields_json(fields: &[(String, String)]) -> String {
    let mut m = serde_json::Map::new();
    for (k, v) in fields {
        m.insert(k.clone(), serde_json::Value::String(v.clone()));
    }
    serde_json::Value::Object(m).to_string()
}

/// 修订快照 JSON → 自定义字段列表（解析失败返回空）。
pub fn fields_from_json(s: &str) -> Vec<(String, String)> {
    match serde_json::from_str::<serde_json::Value>(s) {
        Ok(serde_json::Value::Object(m)) => m
            .into_iter()
            .map(|(k, v)| match v {
                serde_json::Value::String(s) => (k, s),
                other => (k, other.to_string()),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 某篇内容的最新一条修订（没有则 None）。
pub async fn revision_latest(db: &Db, cid: i64) -> Result<Option<ContentRevision>> {
    Ok(sqlx::query_as::<_, ContentRevision>(
        "SELECT * FROM content_revisions WHERE cid = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(cid)
    .fetch_optional(&db.pool)
    .await?)
}

/// 修订列表（新的在前）。
pub async fn revisions_for_content(db: &Db, cid: i64, limit: i64) -> Result<Vec<ContentRevision>> {
    Ok(sqlx::query_as::<_, ContentRevision>(
        "SELECT * FROM content_revisions WHERE cid = ? ORDER BY id DESC LIMIT ?",
    )
    .bind(cid)
    .bind(limit.max(1))
    .fetch_all(&db.pool)
    .await?)
}

pub async fn revisions_count(db: &Db, cid: i64) -> Result<i64> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM content_revisions WHERE cid = ?")
        .bind(cid)
        .fetch_one(&db.pool)
        .await?;
    Ok(n)
}

pub async fn revision_by_id(db: &Db, cid: i64, rid: i64) -> Result<Option<ContentRevision>> {
    Ok(sqlx::query_as::<_, ContentRevision>(
        "SELECT * FROM content_revisions WHERE cid = ? AND id = ?",
    )
    .bind(cid)
    .bind(rid)
    .fetch_optional(&db.pool)
    .await?)
}

pub async fn revision_delete(db: &Db, cid: i64, rid: i64) -> Result<bool> {
    let _g = db.write().await;
    let res = sqlx::query("DELETE FROM content_revisions WHERE cid = ? AND id = ?")
        .bind(cid)
        .bind(rid)
        .execute(&db.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// 把一份旧内容快照写入修订历史（保存更新前、回滚前调用）。
/// 与最新一条修订核心字段完全相同（去重）时不重复写入；超出 `REVISION_KEEP` 时删除最旧的。
/// 返回修订 id（去重时返回已有最新修订 id）。
pub async fn revision_snapshot(
    db: &Db,
    c: &Content,
    fields: &[(String, String)],
    editor_id: i64,
    note: &str,
) -> Result<i64> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    let fj = fields_json(fields);
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r: Result<i64, sqlx::Error> = async {
        let latest = sqlx::query_as::<_, ContentRevision>(
            "SELECT * FROM content_revisions WHERE cid = ? ORDER BY id DESC LIMIT 1",
        )
        .bind(c.id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(l) = &latest {
            let same = l.title == c.title
                && l.title_raw == c.title_raw
                && l.slug == c.slug
                && l.status == c.status
                && l.text == c.text
                && l.excerpt == c.excerpt
                && l.template == c.template
                && l.url_path == c.url_path
                && l.fields_json == fj;
            if same {
                return Ok(l.id);
            }
        }
        let sql = format!(
            r#"INSERT INTO content_revisions(cid, title, title_raw, slug, status, text, excerpt, template, url_path, fields_json, note, editor_id, created_at) VALUES({})"#,
            vec!["?"; 13].join(",")
        );
        let res = sqlx::query(&sql)
            .bind(c.id)
            .bind(&c.title)
            .bind(&c.title_raw)
            .bind(&c.slug)
            .bind(&c.status)
            .bind(&c.text)
            .bind(&c.excerpt)
            .bind(&c.template)
            .bind(&c.url_path)
            .bind(&fj)
            .bind(note)
            .bind(editor_id)
            .bind(now())
            .execute(&mut *conn)
            .await?;
        let rid = res.last_insert_rowid();
        // 只保留最新 REVISION_KEEP 条
        sqlx::query(
            r#"DELETE FROM content_revisions WHERE cid = ? AND id NOT IN (SELECT id FROM content_revisions WHERE cid = ? ORDER BY id DESC LIMIT ?)"#,
        )
        .bind(c.id)
        .bind(c.id)
        .bind(REVISION_KEEP)
        .execute(&mut *conn)
        .await?;
        Ok(rid)
    }
    .await;
    match r {
        Ok(rid) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(rid)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e.into())
        }
    }
}
