use crate::db::Db;
use crate::models::*;
use anyhow::Result;
use sqlx::Row;
use std::collections::HashMap;
use super::QueryArgs;

// ================= 搜索（FTS5 trigram；<3 字符回退 LIKE） =================

pub async fn search(db: &Db, q: &str, limit: i64, offset: i64) -> Result<(Vec<SearchHit>, i64)> {
    search_args(db, q, &QueryArgs::default(), limit, offset).await
}

/// 带过滤/排序的搜索（`filter.query_args` 作用于 `kind = "search"`）。
/// 0.9 起委托给 `search_full`（带字段权重与分节定位，无分面过滤）。
pub async fn search_args(
    db: &Db,
    q: &str,
    args: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<(Vec<SearchHit>, i64)> {
    search_full(db, q, args, &SearchFilter::default(), limit, offset).await
}

// ---------- 搜索增强：字段权重 / 分面 / 分节定位 ----------

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SearchFilter {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub year: i32,
    /// 站点时区偏移秒数（东八区 +28800），用于按本地年份过滤与分面。
    #[serde(default)]
    pub year_offset: i64,
}

impl SearchFilter {
    fn clauses(&self, alias: &str) -> (String, Vec<String>) {
        let mut sql = String::new();
        let mut binds: Vec<String> = Vec::new();
        if !self.category.trim().is_empty() {
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM relationships r JOIN metas mm ON mm.id = r.mid WHERE r.cid = {alias}.id AND mm.type = 'category' AND mm.slug = ?)"
            ));
            binds.push(self.category.trim().to_string());
        }
        if !self.tag.trim().is_empty() {
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM relationships r JOIN metas mm ON mm.id = r.mid WHERE r.cid = {alias}.id AND mm.type = 'tag' AND mm.slug = ?)"
            ));
            binds.push(self.tag.trim().to_string());
        }
        if self.year > 0 {
            sql.push_str(&format!(
                " AND CAST(strftime('%Y', {alias}.created_at + CAST(? AS INTEGER), 'unixepoch') AS INTEGER) = CAST(? AS INTEGER)"
            ));
            binds.push(self.year_offset.to_string());
            binds.push(self.year.to_string());
        }
        (sql, binds)
    }
}

macro_rules! bind_strings {
    ($q:expr, $args:expr) => {{
        let mut q = $q;
        for a in $args {
            q = q.bind(a);
        }
        q
    }};
}

fn bind_filter_args<'q>(
    q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    args: Vec<String>,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    bind_strings!(q, args)
}

fn bind_filter_args_scalar<'q>(
    q: sqlx::query::QueryScalar<'q, sqlx::Sqlite, i64, sqlx::sqlite::SqliteArguments<'q>>,
    args: Vec<String>,
) -> sqlx::query::QueryScalar<'q, sqlx::Sqlite, i64, sqlx::sqlite::SqliteArguments<'q>> {
    bind_strings!(q, args)
}

/// 搜索（0.9）：FTS5 字段权重（标题 5 / 摘要 2 / 正文 1）+ 过滤（分类/标签/年份）+ 分节定位。
pub async fn search_full(
    db: &Db,
    q: &str,
    args: &QueryArgs,
    filter: &SearchFilter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<SearchHit>, i64)> {
    let q = q.trim();
    if q.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let char_len = q.chars().count();
    if char_len >= 3 {
        let match_expr = format!("\"{}\"", q.replace('"', "\"\""));
        let idc = args.id_clause("c.id");
        let (f_sql, f_args) = filter.clauses("c");
        let order = match args.sort.as_str() {
            "oldest" => "c.created_at ASC, c.id ASC",
            "views" => "c.views DESC, c.created_at DESC, c.id DESC",
            "newest" => "c.created_at DESC, c.id DESC",
            // 默认：相关度（bm25 越小越相关）优先，再按时间倒序
            _ => "bm25(post_fts, 5.0, 2.0, 1.0) ASC, c.created_at DESC, c.id DESC",
        };
        // FTS5 辅助函数（bm25/snippet）只能在直接查询 FTS 表的那一层使用：
        // 取行与总数拆两条语句，避免 CTE 包装后 bm25 报「unable to use function bm25」。
        let sql = format!(
            "SELECT c.id AS id, c.title AS title, c.slug AS slug, c.created_at AS created_at, c.excerpt AS excerpt, c.comments_num AS comments_num, \
                    snippet(post_fts, 2, '<mark>', '</mark>', '…', 16) AS snip \
             FROM post_fts JOIN contents c ON c.id = post_fts.rowid \
             WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post'{idc}{f_sql} \
             ORDER BY {order} LIMIT ? OFFSET ?"
        );
        let mut qry = sqlx::query(&sql).bind(&match_expr);
        qry = bind_filter_args(qry, f_args.clone());
        let rows = qry.bind(limit).bind(offset).fetch_all(&db.pool).await?;
        let total_sql = format!(
            "SELECT COUNT(*) FROM post_fts JOIN contents c ON c.id = post_fts.rowid WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post'{idc}{f_sql}"
        );
        let mut cq = sqlx::query_scalar::<_, i64>(&total_sql).bind(&match_expr);
        cq = bind_filter_args_scalar(cq, f_args);
        let total: i64 = cq.fetch_one(&db.pool).await.unwrap_or(0);
        let mut hits = Vec::with_capacity(rows.len());
        for r in rows {
            hits.push(SearchHit {
                id: r.try_get("id")?,
                title: r.try_get("title")?,
                slug: r.try_get("slug")?,
                created_at: r.try_get("created_at")?,
                excerpt: r.try_get("excerpt")?,
                comments_num: r.try_get("comments_num")?,
                snippet: r.try_get("snip").unwrap_or_default(),
                anchor: String::new(),
                section: String::new(),
            });
        }
        // 分节定位：命中正文小节时把片段换成该小节片段并记录锚点
        if !hits.is_empty() {
            let ids: Vec<String> = hits.iter().map(|h| h.id.to_string()).collect();
            let sec_sql = format!(
                "SELECT s.cid AS cid, s.anchor AS anchor, s.heading AS heading, \
                        snippet(section_fts, 2, '<mark>', '</mark>', '…', 24) AS snip \
                 FROM section_fts JOIN content_sections s ON s.id = section_fts.rowid \
                 WHERE section_fts MATCH ? AND s.cid IN ({}) \
                 ORDER BY bm25(section_fts) ASC LIMIT 64",
                vec!["?"; ids.len()].join(",")
            );
            let mut sq = sqlx::query(&sec_sql).bind(&match_expr);
            for id in &ids {
                sq = sq.bind(id);
            }
            let mut sec_map: HashMap<i64, (String, String, String)> = HashMap::new();
            if let Ok(srows) = sq.fetch_all(&db.pool).await {
                for r in srows {
                    let cid: i64 = r.try_get("cid").unwrap_or(0);
                    let anchor: String = r.try_get("anchor").unwrap_or_default();
                    let heading: String = r.try_get("heading").unwrap_or_default();
                    let snip: String = r.try_get("snip").unwrap_or_default();
                    sec_map.entry(cid).or_insert((anchor, heading, snip));
                }
            }
            for h in hits.iter_mut() {
                if let Some((anchor, heading, snip)) = sec_map.get(&h.id) {
                    if !anchor.is_empty() {
                        h.anchor = anchor.clone();
                        h.section = heading.clone();
                        if !snip.is_empty() {
                            h.snippet = snip.clone();
                        }
                    }
                }
            }
        }
        Ok((hits, total))
    } else {
        let pat = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
        let idc = args.id_clause("id");
        let (f_sql, f_args) = filter.clauses("contents");
        let sql_total = format!(
            "SELECT COUNT(*) AS c FROM contents WHERE status='publish' AND type='post' AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\'){idc}{f_sql}"
        );
        let rq = bind_filter_args(sqlx::query(&sql_total).bind(&pat).bind(&pat), f_args.clone());
        let total: i64 = rq.fetch_one(&db.pool).await?.try_get("c").unwrap_or(0);
        let sql = format!(
            "SELECT * FROM contents WHERE status='publish' AND type='post' AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\'){idc}{f_sql} ORDER BY {} LIMIT ? OFFSET ?",
            args.order_by("")
        );
        let mut rq = sqlx::query_as::<_, Content>(&sql).bind(&pat).bind(&pat);
        for a in f_args {
            rq = rq.bind(a);
        }
        let rows = rq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
        let hits = rows
            .into_iter()
            .map(|c| {
                let snippet = format!("<mark>{}</mark>", q);
                SearchHit {
                    id: c.id,
                    title: c.title,
                    slug: c.slug,
                    created_at: c.created_at,
                    excerpt: c.excerpt,
                    comments_num: c.comments_num,
                    snippet,
                    anchor: String::new(),
                    section: String::new(),
                }
            })
            .collect();
        Ok((hits, total))
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FacetItem {
    pub name: String,
    pub slug: String,
    pub count: i64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SearchFacets {
    pub categories: Vec<FacetItem>,
    pub tags: Vec<FacetItem>,
    pub years: Vec<FacetItem>,
}

/// 搜索分面计数（分类 / 标签 / 年份）：统计当前查询命中集合，不受分面筛选自身影响。
pub async fn search_facets(db: &Db, q: &str, args: &QueryArgs, offset: i64) -> Result<SearchFacets> {
    let q = q.trim();
    let mut out = SearchFacets::default();
    if q.trim().is_empty() {
        return Ok(out);
    }
    let char_len = q.chars().count();
    let idc = args.id_clause("c.id");
    if char_len >= 3 {
        let match_expr = format!("\"{}\"", q.replace('"', "\"\""));
        let sql = format!(
            "SELECT mm.type AS kind, mm.name AS name, mm.slug AS slug, COUNT(*) AS cnt \
             FROM post_fts JOIN contents c ON c.id = post_fts.rowid \
             JOIN relationships r ON r.cid = c.id JOIN metas mm ON mm.id = r.mid \
             WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post'{idc} \
             GROUP BY mm.type, mm.id ORDER BY cnt DESC LIMIT 40"
        );
        let rows = sqlx::query(&sql).bind(&match_expr).fetch_all(&db.pool).await?;
        for r in rows {
            let kind: String = r.try_get("kind").unwrap_or_default();
            let item = FacetItem {
                name: r.try_get("name").unwrap_or_default(),
                slug: r.try_get("slug").unwrap_or_default(),
                count: r.try_get("cnt").unwrap_or(0),
            };
            match kind.as_str() {
                "category" => out.categories.push(item),
                "tag" => out.tags.push(item),
                _ => {}
            }
        }
        let ysql = format!(
            "SELECT CAST(strftime('%Y', c.created_at + ?, 'unixepoch') AS INTEGER) AS y, COUNT(*) AS cnt \
             FROM post_fts JOIN contents c ON c.id = post_fts.rowid \
             WHERE post_fts MATCH ? AND c.status='publish' AND c.type='post'{idc} \
             GROUP BY y ORDER BY y DESC LIMIT 20"
        );
        if let Ok(rows) = sqlx::query(&ysql).bind(offset).bind(&match_expr).fetch_all(&db.pool).await {
            for r in rows {
                let y: i64 = r.try_get("y").unwrap_or(0);
                if y > 0 {
                    out.years.push(FacetItem {
                        name: format!("{y} 年"),
                        slug: y.to_string(),
                        count: r.try_get("cnt").unwrap_or(0),
                    });
                }
            }
        }
    } else {
        let pat = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
        let sql = format!(
            "SELECT mm.type AS kind, mm.name AS name, mm.slug AS slug, COUNT(*) AS cnt \
             FROM contents c JOIN relationships r ON r.cid = c.id JOIN metas mm ON mm.id = r.mid \
             WHERE c.status='publish' AND c.type='post' AND (c.title LIKE ? ESCAPE '\\' OR c.text LIKE ? ESCAPE '\\'){idc} \
             GROUP BY mm.type, mm.id ORDER BY cnt DESC LIMIT 40"
        );
        if let Ok(rows) = sqlx::query(&sql).bind(&pat).bind(&pat).fetch_all(&db.pool).await {
            for r in rows {
                let kind: String = r.try_get("kind").unwrap_or_default();
                let item = FacetItem {
                    name: r.try_get("name").unwrap_or_default(),
                    slug: r.try_get("slug").unwrap_or_default(),
                    count: r.try_get("cnt").unwrap_or(0),
                };
                match kind.as_str() {
                    "category" => out.categories.push(item),
                    "tag" => out.tags.push(item),
                    _ => {}
                }
            }
        }
    }
    Ok(out)
}


/// CLI `pagella post list`：按可选状态/类型列出最近 200 条内容（id, type, status, slug, title）。
pub async fn list_contents_brief(
    db: &Db,
    status: Option<&str>,
    r#type: Option<&str>,
) -> Result<Vec<(i64, String, String, String, String)>> {
    let mut sql = String::from("SELECT id, type, status, slug, title FROM contents WHERE 1=1");
    let mut binds: Vec<String> = Vec::new();
    if let Some(st) = status.filter(|s| !s.trim().is_empty()) {
        sql.push_str(" AND status = ?");
        binds.push(st.trim().to_string());
    }
    if let Some(t) = r#type.filter(|s| !s.trim().is_empty()) {
        sql.push_str(" AND type = ?");
        binds.push(t.trim().to_string());
    }
    sql.push_str(" ORDER BY id DESC LIMIT 200");
    let mut q = sqlx::query(&sql);
    for b in &binds {
        q = q.bind(b);
    }
    let rows = q.fetch_all(&db.pool).await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some((
                r.try_get::<i64, _>("id").ok()?,
                r.try_get::<String, _>("type").ok()?,
                r.try_get::<String, _>("status").ok()?,
                r.try_get::<String, _>("slug").ok()?,
                r.try_get::<String, _>("title").ok()?,
            ))
        })
        .collect())
}
