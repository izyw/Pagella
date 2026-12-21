use crate::db::Db;
use crate::models::*;
use anyhow::Result;
use sqlx::Row;
use super::meta_list;
use super::QueryArgs;
use super::like_pattern;

// ================= schema 6：扩展模型（置顶 / 定时 / 作者 / 二级分类 / 实体元数据 / 插件任务） =================

/// 置顶开关（不影响内容修改时间）。
pub async fn content_set_sticky(db: &Db, id: i64, sticky: bool) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET sticky = ? WHERE id = ?")
        .bind(if sticky { 1 } else { 0 })
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 到点的定时内容（status='scheduled' 且 created_at <= ts）转为发布，返回转发布的旧行（status 已改为 publish）。
pub async fn publish_due_scheduled(db: &Db, ts: i64) -> Result<Vec<Content>> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let res = async {
        let rows = sqlx::query_as::<_, Content>(
            "SELECT * FROM contents WHERE status = 'scheduled' AND created_at <= ? ORDER BY created_at ASC, id ASC LIMIT 100",
        )
        .bind(ts)
        .fetch_all(&mut *conn)
        .await?;
        for c in &rows {
            sqlx::query("UPDATE contents SET status = 'publish', modified_at = ? WHERE id = ?")
                .bind(ts)
                .bind(c.id)
                .execute(&mut *conn)
                .await?;
        }
        Ok::<Vec<Content>, sqlx::Error>(rows)
    }
    .await;
    match res {
        Ok(mut rows) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            for c in rows.iter_mut() {
                c.status = "publish".to_string();
            }
            Ok(rows)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e.into())
        }
    }
}

pub async fn user_by_slug(db: &Db, slug: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as::<_, User>("SELECT * FROM users WHERE slug = ? LIMIT 1")
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?)
}

/// 公开作者（已激活且角色为 admin / editor / author）。
pub async fn list_public_authors(db: &Db) -> Result<Vec<User>> {
    Ok(sqlx::query_as::<_, User>(
        "SELECT * FROM users WHERE activated = 1 AND role IN ('admin','editor','author') ORDER BY id ASC",
    )
    .fetch_all(&db.pool)
    .await?)
}

/// 分类/标签/自定义术语在给定父级下的子树 id 集合（含自身；最多 4 层）。
pub async fn meta_descendant_ids(db: &Db, r#type: &str, root_id: i64) -> Result<Vec<i64>> {
    let all = meta_list(db, r#type).await?;
    let mut ids = vec![root_id];
    let mut i = 0;
    while i < ids.len() && ids.len() < 500 {
        let cur = ids[i];
        for m in all.iter().filter(|m| m.parent_id == cur) {
            if !ids.contains(&m.id) {
                ids.push(m.id);
            }
        }
        i += 1;
    }
    Ok(ids)
}

fn sql_in(ids: &[i64]) -> String {
    ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

fn type_clause(types: &[String]) -> String {
    if types.is_empty() || types.iter().any(|t| t == "*") {
        return "c.type <> 'page'".to_string();
    }
    let list: Vec<String> = types
        .iter()
        .map(|t| format!("'{}'", t.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(32).collect::<String>()))
        .collect();
    format!("c.type IN ({})", list.join(","))
}

/// 按「若干术语中任意一个」筛选公开内容。`types` 为空或含 "*" 表示全部非页面类型。
pub async fn list_by_metaset_q(
    db: &Db,
    types: &[String],
    meta_ids: &[i64],
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    if meta_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT c.* FROM contents c WHERE c.status = 'publish' AND {} AND EXISTS (SELECT 1 FROM relationships r WHERE r.cid = c.id AND r.mid IN ({})){} ORDER BY {} LIMIT ? OFFSET ?",
        type_clause(types),
        sql_in(meta_ids),
        q.id_clause("c.id"),
        q.order_by("c.")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_metaset_q(db: &Db, types: &[String], meta_ids: &[i64], q: &QueryArgs) -> Result<i64> {
    if meta_ids.is_empty() {
        return Ok(0);
    }
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents c WHERE c.status = 'publish' AND {} AND EXISTS (SELECT 1 FROM relationships r WHERE r.cid = c.id AND r.mid IN ({})){}",
        type_clause(types),
        sql_in(meta_ids),
        q.id_clause("c.id")
    );
    let r = sqlx::query(&sql).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

/// 作者归档列表：`types` 为空或含 "*" 表示全部非页面类型。
pub async fn list_by_author_q(
    db: &Db,
    author_id: i64,
    types: &[String],
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT c.* FROM contents c WHERE c.status = 'publish' AND c.author_id = ? AND {} {} ORDER BY {} LIMIT ? OFFSET ?",
        type_clause(types),
        q.id_clause("c.id"),
        q.order_by("c.")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(author_id).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_author_q(db: &Db, author_id: i64, types: &[String], q: &QueryArgs) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents c WHERE c.status = 'publish' AND c.author_id = ? AND {} {}",
        type_clause(types),
        q.id_clause("c.id")
    );
    let r = sqlx::query(&sql).bind(author_id).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

/// 通用公开查询（主题 `query_posts` 与插件 `query_posts` 回调共用）。
#[derive(Debug, Clone, Default)]
pub struct PublicQuery {
    /// 为空或含 "*" 表示全部非页面类型。
    pub types: Vec<String>,
    pub author_id: Option<i64>,
    /// 命中任意一个术语。
    pub meta_ids: Vec<i64>,
    pub sticky_only: bool,
    pub search: Option<String>,
    pub exclude_ids: Vec<i64>,
    /// newest | oldest | views | sticky
    pub order: String,
    pub limit: i64,
    pub offset: i64,
}

fn public_where(pq: &PublicQuery) -> (String, Vec<String>) {
    let mut w = format!("c.status = 'publish' AND {}", type_clause(&pq.types));
    let mut binds: Vec<String> = Vec::new();
    if let Some(a) = pq.author_id {
        w.push_str(" AND c.author_id = ?");
        binds.push(a.to_string());
    }
    if !pq.meta_ids.is_empty() {
        w.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM relationships r WHERE r.cid = c.id AND r.mid IN ({}))",
            sql_in(&pq.meta_ids)
        ));
    }
    if pq.sticky_only {
        w.push_str(" AND c.sticky = 1");
    }
    if let Some(s) = pq.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        w.push_str(" AND (c.title LIKE ? ESCAPE '\\' OR c.excerpt LIKE ? ESCAPE '\\')");
        let p = like_pattern(s);
        binds.push(p.clone());
        binds.push(p);
    }
    if !pq.exclude_ids.is_empty() {
        w.push_str(&format!(" AND c.id NOT IN ({})", sql_in(&pq.exclude_ids)));
    }
    (w, binds)
}

fn public_order(order: &str) -> &'static str {
    match order {
        "oldest" => "c.created_at ASC, c.id ASC",
        "views" => "c.views DESC, c.created_at DESC, c.id DESC",
        "sticky" => "c.sticky DESC, c.created_at DESC, c.id DESC",
        _ => "c.created_at DESC, c.id DESC",
    }
}

pub async fn query_public(db: &Db, pq: &PublicQuery) -> Result<(Vec<Content>, i64)> {
    let (w, binds) = public_where(pq);
    let limit = pq.limit.clamp(1, 50);
    let offset = pq.offset.clamp(0, 10_000);
    let count_sql = format!("SELECT COUNT(*) AS c FROM contents c WHERE {w}");
    let mut cq = sqlx::query(&count_sql);
    for b in &binds {
        cq = cq.bind(b);
    }
    let total: i64 = cq.fetch_one(&db.pool).await?.try_get("c")?;
    let sql = format!(
        "SELECT c.* FROM contents c WHERE {w} ORDER BY {} LIMIT ? OFFSET ?",
        public_order(&pq.order)
    );
    let mut q = sqlx::query_as::<_, Content>(&sql);
    for b in &binds {
        q = q.bind(b);
    }
    let rows = q.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    Ok((rows, total))
}

/// 实体元数据（kind: term / user / comment）读取全部键值。
pub async fn entity_meta_list(db: &Db, kind: &str, owner_id: i64) -> Result<Vec<(String, String)>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, value FROM entity_meta WHERE kind = ? AND owner_id = ? ORDER BY name COLLATE BINARY",
    )
    .bind(kind)
    .bind(owner_id)
    .fetch_all(&db.pool)
    .await?;
    Ok(rows)
}

pub async fn entity_meta_get(db: &Db, kind: &str, owner_id: i64, name: &str) -> Result<Option<String>> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT value FROM entity_meta WHERE kind = ? AND owner_id = ? AND name = ?")
            .bind(kind)
            .bind(owner_id)
            .bind(name)
            .fetch_optional(&db.pool)
            .await?;
    Ok(row.map(|r| r.0))
}

/// 写入实体元数据（名称非空且 ≤64 字符、无空白；值 ≤10000 字符；每实体最多 100 条）。
pub async fn entity_meta_set(db: &Db, kind: &str, owner_id: i64, name: &str, value: &str) -> Result<(), String> {
    if !matches!(kind, "term" | "user" | "comment") {
        return Err("实体类型只能是 term / user / comment".to_string());
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("元数据名称不能为空、含空白或超过 64 字符".to_string());
    }
    if value.chars().count() > 10_000 {
        return Err("元数据值过长（最多 10000 字符）".to_string());
    }
    let _g = db.write().await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM entity_meta WHERE kind = ? AND owner_id = ?")
        .bind(kind)
        .bind(owner_id)
        .fetch_one(&db.pool)
        .await
        .map_err(|e| e.to_string())?;
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM entity_meta WHERE kind = ? AND owner_id = ? AND name = ?",
    )
    .bind(kind)
    .bind(owner_id)
    .bind(name)
    .fetch_one(&db.pool)
    .await
    .map_err(|e| e.to_string())?;
    if exists == 0 && count >= 100 {
        return Err("每个实体最多 100 条元数据".to_string());
    }
    sqlx::query(
        "INSERT INTO entity_meta(kind, owner_id, name, value) VALUES(?,?,?,?) ON CONFLICT(kind, owner_id, name) DO UPDATE SET value = excluded.value",
    )
    .bind(kind)
    .bind(owner_id)
    .bind(name)
    .bind(value)
    .execute(&db.pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 删除实体元数据：`name` 为 None 时清空该实体全部。
pub async fn entity_meta_delete(db: &Db, kind: &str, owner_id: i64, name: Option<&str>) -> Result<u64, String> {
    let _g = db.write().await;
    let res = match name {
        Some(n) => sqlx::query("DELETE FROM entity_meta WHERE kind = ? AND owner_id = ? AND name = ?")
            .bind(kind)
            .bind(owner_id)
            .bind(n.trim())
            .execute(&db.pool)
            .await
            .map_err(|e| e.to_string())?,
        None => sqlx::query("DELETE FROM entity_meta WHERE kind = ? AND owner_id = ?")
            .bind(kind)
            .bind(owner_id)
            .execute(&db.pool)
            .await
            .map_err(|e| e.to_string())?,
    };
    Ok(res.rows_affected())
}
