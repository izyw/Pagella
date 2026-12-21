use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;
use super::like_pattern;

// ================= 评论 =================

pub async fn comments_approved(db: &Db, cid: i64, limit: i64, offset: i64) -> Result<Vec<Comment>> {
    Ok(
        sqlx::query_as::<_, Comment>(
            "SELECT * FROM comments WHERE cid = ? AND status = 'approved' ORDER BY created_at ASC, id ASC LIMIT ? OFFSET ?",
        )
        .bind(cid)
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?,
    )
}

pub async fn comments_count_status(db: &Db, cid: i64, status: Option<&str>) -> Result<i64> {
    let row = match status {
        Some(s) => {
            sqlx::query("SELECT COUNT(*) AS c FROM comments WHERE cid = ? AND status = ?")
                .bind(cid)
                .bind(s)
                .fetch_one(&db.pool)
                .await?
        }
        None => sqlx::query("SELECT COUNT(*) AS c FROM comments WHERE cid = ?").bind(cid).fetch_one(&db.pool).await?,
    };
    Ok(row.try_get::<i64, _>("c")?)
}

pub struct CommentInput {
    pub cid: i64,
    pub parent_id: i64,
    pub author_id: i64,
    pub author: String,
    pub mail: String,
    pub url: String,
    pub ip_prefix: String,
    pub agent: String,
    pub text: String,
    pub status: String,
}

/// 管理员编辑评论正文（只改 text，不改状态/作者/时间）。
pub async fn comment_set_text(db: &Db, id: i64, text: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE comments SET text = ? WHERE id = ?")
        .bind(text)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn comment_insert(db: &Db, c: &CommentInput) -> Result<i64> {
    comment_insert_at(db, c, now()).await
}

/// 评论入库与 `comments_num` 刷新合并为同一写锁、同一事务（一次提交）。
/// 高并发评论写路径原先是 `comment_insert` + `recompute_comments_num` 两次拿锁、两次提交、
/// 三条语句；合并后为一次锁 + 一个事务 + INSERT/UPDATE 两条语句（RETURNING 直接带回最新计数）。
/// 返回 (新评论 id, 内容当前 comments_num)。
pub async fn comment_insert_with_count(db: &Db, c: &CommentInput) -> Result<(i64, i64)> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    let res = sqlx::query(
        "INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(c.cid)
    .bind(c.parent_id)
    .bind(c.author_id)
    .bind(&c.author)
    .bind(&c.mail)
    .bind(&c.url)
    .bind(&c.ip_prefix)
    .bind(&c.agent)
    .bind(&c.text)
    .bind(&c.status)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    let new_id = res.last_insert_rowid();
    let cnt: i64 = if c.status == "approved" {
        sqlx::query_scalar(
            "UPDATE contents SET comments_num = comments_num + 1 WHERE id = ? RETURNING comments_num",
        )
        .bind(c.cid)
        .fetch_one(&mut *tx)
        .await?
    } else {
        sqlx::query_scalar("SELECT comments_num FROM contents WHERE id = ?")
            .bind(c.cid)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0)
    };
    tx.commit().await?;
    Ok((new_id, cnt))
}

/// 批量写评论（组提交）：一个写锁 + 一个事务 + 一次提交。多值 INSERT（每块最多 64 行），
/// 事务末尾按批内各内容 id 的已通过条数做增量 `comments_num = comments_num + ?`（同批同文章只 UPDATE 一次）。
/// 依赖 `comments_num` 与 `comments(status='approved')` 计数一致（与原先 `SELECT COUNT(*)` 重算同口径）。
/// 返回与 `items` 同序的新评论 id；任一条失败整批回滚并返回错误。
pub async fn comments_insert_batch(db: &Db, items: &[CommentInput]) -> Result<Vec<i64>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    // 每行 11 个绑定参数；64 行 = 704 个参数，远低于 SQLite 变量上限。
    const CHUNK: usize = 64;
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    let ts = now();
    let mut ids = Vec::with_capacity(items.len());
    let mut approved_delta: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for chunk in items.chunks(CHUNK) {
        let mut sql = String::with_capacity(160 + chunk.len() * 22);
        sql.push_str("INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES ");
        for i in 0..chunk.len() {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str("(?,?,?,?,?,?,?,?,?,?,?)");
        }
        sql.push_str(" RETURNING id");
        let mut q = sqlx::query_scalar::<_, i64>(&sql);
        for c in chunk {
            q = q
                .bind(c.cid)
                .bind(c.parent_id)
                .bind(c.author_id)
                .bind(&c.author)
                .bind(&c.mail)
                .bind(&c.url)
                .bind(&c.ip_prefix)
                .bind(&c.agent)
                .bind(&c.text)
                .bind(&c.status)
                .bind(ts);
            if c.status == "approved" {
                *approved_delta.entry(c.cid).or_insert(0) += 1;
            }
        }
        // SQLite 多值 INSERT ... RETURNING 按 VALUES 顺序返回新 id
        let chunk_ids = q.fetch_all(&mut *tx).await?;
        ids.extend(chunk_ids);
    }
    let mut cids: Vec<i64> = approved_delta.keys().copied().collect();
    cids.sort_unstable();
    for cid in cids {
        let delta = approved_delta[&cid];
        sqlx::query("UPDATE contents SET comments_num = comments_num + ? WHERE id = ?")
            .bind(delta)
            .bind(cid)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(ids)
}

/// 带显式 `created_at` 的插入（压测种子数据用；正常业务走 `comment_insert` 取当前时间）。
pub async fn comment_insert_at(db: &Db, c: &CommentInput, created_at: i64) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO comments(cid, parent_id, author_id, author, mail, url, ip_prefix, agent, text, status, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(c.cid)
    .bind(c.parent_id)
    .bind(c.author_id)
    .bind(&c.author)
    .bind(&c.mail)
    .bind(&c.url)
    .bind(&c.ip_prefix)
    .bind(&c.agent)
    .bind(&c.text)
    .bind(&c.status)
    .bind(created_at)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn comment_by_id(db: &Db, id: i64) -> Result<Option<Comment>> {
    Ok(sqlx::query_as::<_, Comment>("SELECT * FROM comments WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn comment_set_status(db: &Db, id: i64, status: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE comments SET status = ? WHERE id = ?").bind(status).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn comment_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM comments WHERE id = ? OR parent_id = ?").bind(id).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn comments_admin(
    db: &Db,
    status: Option<&str>,
    cid: Option<i64>,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Comment>, i64)> {
    let mut w = String::from("1=1");
    if status.is_some() {
        w.push_str(" AND status = ?");
    }
    if cid.is_some() {
        w.push_str(" AND cid = ?");
    }
    if q.is_some() {
        // LIKE 转义（审计 #6）：与 like_pattern 口径一致。
        w.push_str(" AND (author LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\')");
    }
    let count_sql = format!("SELECT COUNT(*) AS c FROM comments WHERE {}", w);
    let list_sql = format!(
        "SELECT * FROM comments WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        w
    );
    let total: i64 = {
        let mut cq = sqlx::query(&count_sql);
        if let Some(s) = status {
            cq = cq.bind(s);
        }
        if let Some(c) = cid {
            cq = cq.bind(c);
        }
        if let Some(qs) = q {
            let p = like_pattern(qs);
            cq = cq.bind(p.clone()).bind(p);
        }
        cq.fetch_one(&db.pool).await?.try_get("c")?
    };
    let mut lq = sqlx::query_as::<_, Comment>(&list_sql);
    if let Some(s) = status {
        lq = lq.bind(s);
    }
    if let Some(c) = cid {
        lq = lq.bind(c);
    }
    if let Some(qs) = q {
        let p = like_pattern(qs);
        lq = lq.bind(p.clone()).bind(p);
    }
    let rows = lq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    Ok((rows, total))
}

/// 最近 N 天内已通过评论的时间戳（按站点时区归组由调用方做）。
pub async fn comment_timestamps_since(db: &Db, since: i64) -> Result<Vec<i64>> {
    let rows = sqlx::query("SELECT created_at FROM comments WHERE created_at >= ? AND status = 'approved'")
        .bind(since)
        .fetch_all(&db.pool)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(r.try_get::<i64, _>("created_at")?);
    }
    Ok(out)
}

/// 某 IP 段最近一次评论时间（评论间隔限流）。
pub async fn last_comment_time_by_ip(db: &Db, ip_prefix: &str) -> Result<Option<i64>> {
    let row = sqlx::query("SELECT MAX(created_at) AS t FROM comments WHERE ip_prefix = ?")
        .bind(ip_prefix)
        .fetch_one(&db.pool)
        .await?;
    Ok(row.try_get::<Option<i64>, _>("t").unwrap_or(None))
}
