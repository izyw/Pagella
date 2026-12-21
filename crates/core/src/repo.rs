//! 仓储层：全部参数化 SQL；写操作走单写通道（`Db::write()`），多语句写事务 `BEGIN IMMEDIATE`。

use crate::db::Db;
use crate::models::*;
use crate::util::now;
use crate::version::RENDERER_VERSION;
use anyhow::{bail, Context, Result};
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

// ================= 用户 =================

pub async fn user_by_login(db: &Db, login: &str) -> Result<Option<User>> {
    let row = sqlx::query_as::<_, User>("SELECT * FROM users WHERE name = ? OR mail = ? LIMIT 1")
        .bind(login)
        .bind(login)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row)
}

pub async fn user_by_id(db: &Db, id: i64) -> Result<Option<User>> {
    Ok(sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn user_create(
    db: &Db,
    name: &str,
    slug: &str,
    mail: &str,
    password_hash: &str,
    role: &str,
    timezone: &str,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO users(name, slug, mail, password_hash, role, timezone, created_at, activated) VALUES(?,?,?,?,?,?,?,1)",
    )
    .bind(name)
    .bind(slug)
    .bind(mail)
    .bind(password_hash)
    .bind(role)
    .bind(timezone)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn user_list(db: &Db) -> Result<Vec<User>> {
    Ok(sqlx::query_as::<_, User>("SELECT * FROM users ORDER BY id ASC").fetch_all(&db.pool).await?)
}

pub async fn user_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM users").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn user_update(db: &Db, id: i64, screen_name: &str, mail: &str, url: &str, timezone: &str, role: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET screen_name = ?, mail = ?, url = ?, timezone = ?, role = ? WHERE id = ?")
        .bind(screen_name)
        .bind(mail)
        .bind(url)
        .bind(timezone)
        .bind(role)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn user_set_password(db: &Db, id: i64, hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?").bind(hash).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn user_set_totp(db: &Db, id: i64, secret: &str, enabled: bool) -> Result<()> {
    let _g = db.write().await;
    // 启停都清零 last_step（审计 #6）：重新启用同密钥也不能被旧步号挡住首次登录；
    // 停用清空 secret 时 last_step 同步归零，避免残留步号污染下次启用。
    sqlx::query("UPDATE users SET totp_secret = ?, totp_enabled = ?, totp_last_step = 0 WHERE id = ?")
        .bind(secret)
        .bind(if enabled { 1 } else { 0 })
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// TOTP 加密存储：把明文 base32 secret 加密后写入（调用方已解密/新生成明文时用）。
/// 与 [`user_set_totp`] 的区别仅在加密与否；两个入口都清零 last_step。
pub async fn user_set_totp_encrypted(db: &Db, master: &[u8], id: i64, plain_b32: &str, enabled: bool) -> Result<()> {
    let stored = if plain_b32.is_empty() {
        String::new()
    } else {
        crate::util::totp_secret_encrypt(master, plain_b32)
    };
    user_set_totp(db, id, &stored, enabled).await
}

/// 防重放步号认领（审计 #6）：原子地把 `totp_last_step` 抬到 `step`，
/// 仅当当前值严格小于 `step` 时生效。返回是否认领成功（false = 该步已用过/更旧，判重放）。
pub async fn totp_claim_step(db: &Db, id: i64, step: i64) -> Result<bool> {
    let _g = db.write().await;
    let r = sqlx::query("UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?")
        .bind(step)
        .bind(id)
        .bind(step)
        .execute(&db.pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

/// 惰性升级单个用户的 TOTP secret 存储格式（旧明文 → v1 加密）。已加密/空值时 no-op。
pub async fn totp_secret_upgrade(db: &Db, master: &[u8], id: i64, stored: &str) -> Result<()> {
    if stored.is_empty() || !crate::util::totp_secret_needs_upgrade(stored) {
        return Ok(());
    }
    let enc = crate::util::totp_secret_encrypt(master, stored);
    let _g = db.write().await;
    sqlx::query("UPDATE users SET totp_secret = ? WHERE id = ?")
        .bind(enc)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn user_touch_login(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE users SET logged_at = ? WHERE id = ?").bind(now()).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn user_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM users WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn recovery_codes_replace(db: &Db, user_id: i64, code_hashes: &[String]) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = ?").bind(user_id).execute(&db.pool).await?;
    for h in code_hashes {
        sqlx::query("INSERT INTO user_recovery_codes(user_id, code_hash, used_at) VALUES(?,?,0)")
            .bind(user_id)
            .bind(h)
            .execute(&db.pool)
            .await?;
    }
    Ok(())
}

/// 恢复码一次有效：命中未用过的记录则标记已用并返回 true。
pub async fn recovery_code_consume(db: &Db, user_id: i64, code_hash: &str) -> Result<bool> {
    let _g = db.write().await;
    let res = sqlx::query("UPDATE user_recovery_codes SET used_at = ? WHERE user_id = ? AND code_hash = ? AND used_at = 0")
        .bind(now())
        .bind(user_id)
        .bind(code_hash)
        .execute(&db.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

// ================= WebAuthn 凭据（schema 9） =================

/// 一行已注册的 WebAuthn 凭据（见迁移 0009_webauthn.sql）。
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, serde::Deserialize)]
pub struct WebauthnCredential {
    pub id: i64,
    pub user_id: i64,
    pub cred_id: String,
    pub cred_json: String,
    pub transports: String,
    pub label: String,
    pub created_at: i64,
    pub last_used_at: i64,
}

pub async fn webauthn_insert(
    db: &Db,
    user_id: i64,
    cred_id_hex: &str,
    cred_json: &str,
    transports: &str,
    label: &str,
) -> Result<i64> {
    let _g = db.write().await;
    let r = sqlx::query(
        "INSERT INTO webauthn_credentials(user_id, cred_id, cred_json, transports, label, created_at, last_used_at) VALUES(?,?,?,?,?,?,0)",
    )
    .bind(user_id)
    .bind(cred_id_hex)
    .bind(cred_json)
    .bind(transports)
    .bind(label)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(r.last_insert_rowid())
}

pub async fn webauthn_list_user(db: &Db, user_id: i64) -> Result<Vec<WebauthnCredential>> {
    Ok(sqlx::query_as::<_, WebauthnCredential>(
        "SELECT * FROM webauthn_credentials WHERE user_id = ? ORDER BY created_at, id",
    )
    .bind(user_id)
    .fetch_all(&db.pool)
    .await?)
}

pub async fn webauthn_by_id(db: &Db, cred_row_id: i64) -> Result<Option<WebauthnCredential>> {
    Ok(sqlx::query_as::<_, WebauthnCredential>("SELECT * FROM webauthn_credentials WHERE id = ?")
        .bind(cred_row_id)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn webauthn_by_cred_id(db: &Db, cred_id_hex: &str) -> Result<Option<WebauthnCredential>> {
    Ok(sqlx::query_as::<_, WebauthnCredential>("SELECT * FROM webauthn_credentials WHERE cred_id = ?")
        .bind(cred_id_hex)
        .fetch_optional(&db.pool)
        .await?)
}

/// 登录成功后更新计数器等凭据属性（Passkey::update_credential 判定需要更新时才调用）。
pub async fn webauthn_touch(db: &Db, cred_row_id: i64, cred_json: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE webauthn_credentials SET cred_json = ?, last_used_at = ? WHERE id = ?")
        .bind(cred_json)
        .bind(now())
        .bind(cred_row_id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn webauthn_delete(db: &Db, cred_row_id: i64, user_id: i64) -> Result<bool> {
    let _g = db.write().await;
    let r = sqlx::query("DELETE FROM webauthn_credentials WHERE id = ? AND user_id = ?")
        .bind(cred_row_id)
        .bind(user_id)
        .execute(&db.pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn webauthn_count_user(db: &Db, user_id: i64) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM webauthn_credentials WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&db.pool)
        .await?)
}

// ================= 内容 =================

pub struct ContentInput {
    pub title: String,
    /// `filter.title` 原始输入（作者填写的标题）。
    pub title_raw: String,
    pub slug: String,
    pub r#type: String,
    pub status: String,
    pub author_id: i64,
    pub created_at: i64,
    pub modified_at: i64,
    pub text: String,
    pub html: String,
    pub html_hash: String,
    pub excerpt: String,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    /// 单篇自定义链接（空串表示按站点模板自动生成）。
    pub url_path: String,
    /// 内容语言（空串 = 站点默认；schema 7）。
    pub lang: String,
    /// 翻译关联键（schema 7）。
    pub translation_key: String,
}

pub struct ContentUpdate {
    pub title: String,
    pub title_raw: String,
    pub slug: String,
    pub status: String,
    pub text: String,
    pub html: String,
    pub html_hash: String,
    pub excerpt: String,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    pub url_path: String,
    /// 发布时间（编辑定时内容时可改；更新写回 created_at）。
    pub created_at: i64,
    pub modified_at: i64,
    /// 内容语言（空串 = 站点默认；schema 7）。
    pub lang: String,
    /// 翻译关联键（schema 7）。
    pub translation_key: String,
}

pub async fn content_create(db: &Db, c: &ContentInput) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO contents(title, title_raw, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt, comments_num, views, allow_comment, password, template, sort_order, cover_media_id, url_path, lang, translation_key) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,0,0,?,?,?,?,?,?,?,?)",
    )
    .bind(&c.title)
    .bind(&c.title_raw)
    .bind(&c.slug)
    .bind(&c.r#type)
    .bind(&c.status)
    .bind(c.author_id)
    .bind(c.created_at)
    .bind(c.modified_at)
    .bind(&c.text)
    .bind(&c.html)
    .bind(&c.html_hash)
    .bind(&c.excerpt)
    .bind(c.allow_comment)
    .bind(&c.password)
    .bind(&c.template)
    .bind(c.sort_order)
    .bind(c.cover_media_id)
    .bind(&c.url_path)
    .bind(&c.lang)
    .bind(&c.translation_key)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn content_update(db: &Db, id: i64, c: &ContentUpdate) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE contents SET title=?, title_raw=?, slug=?, status=?, text=?, html=?, html_hash=?, excerpt=?, allow_comment=?, password=?, template=?, sort_order=?, cover_media_id=?, url_path=?, lang=?, translation_key=?, created_at=?, modified_at=? WHERE id=?",
    )
    .bind(&c.title)
    .bind(&c.title_raw)
    .bind(&c.slug)
    .bind(&c.status)
    .bind(&c.text)
    .bind(&c.html)
    .bind(&c.html_hash)
    .bind(&c.excerpt)
    .bind(c.allow_comment)
    .bind(&c.password)
    .bind(&c.template)
    .bind(c.sort_order)
    .bind(c.cover_media_id)
    .bind(&c.url_path)
    .bind(&c.lang)
    .bind(&c.translation_key)
    .bind(c.created_at)
    .bind(c.modified_at)
    .bind(id)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn content_set_status(db: &Db, id: i64, status: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET status = ?, modified_at = ? WHERE id = ?")
        .bind(status)
        .bind(now())
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn content_update_html(db: &Db, id: i64, html: &str, html_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET html = ?, html_hash = ? WHERE id = ?")
        .bind(html)
        .bind(html_hash)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 写路径重放用：只更新派生列（title/html/html_hash/excerpt），不改 `modified_at`、`text`、`title_raw`。
pub async fn content_update_derived(
    db: &Db,
    id: i64,
    title: &str,
    html: &str,
    html_hash: &str,
    excerpt: &str,
) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET title = ?, html = ?, html_hash = ?, excerpt = ? WHERE id = ?")
        .bind(title)
        .bind(html)
        .bind(html_hash)
        .bind(excerpt)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 写路径重放输入行（全部内容，含草稿/隐藏：后台预览同样走过滤器）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ContentRebuildRow {
    pub id: i64,
    pub title: String,
    pub title_raw: String,
    pub text: String,
}

pub async fn content_all_for_rebuild(db: &Db) -> Result<Vec<ContentRebuildRow>> {
    Ok(
        sqlx::query_as::<_, ContentRebuildRow>("SELECT id, title, title_raw, text FROM contents ORDER BY id ASC")
            .fetch_all(&db.pool)
            .await?,
    )
}

pub async fn content_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET cover_media_id = NULL WHERE cover_media_id = ?").bind(id).execute(&db.pool).await.ok();
    // 外键已设 ON DELETE CASCADE；这里仍显式清理，避免外键未生效的库残留孤儿行。
    let _ = sqlx::query("DELETE FROM content_fields WHERE cid = ?").bind(id).execute(&db.pool).await;
    let _ = sqlx::query("DELETE FROM content_revisions WHERE cid = ?").bind(id).execute(&db.pool).await;
    sqlx::query("DELETE FROM contents WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn content_by_id(db: &Db, id: i64) -> Result<Option<Content>> {
    Ok(sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn content_by_slug(db: &Db, r#type: &str, slug: &str) -> Result<Option<Content>> {
    Ok(sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE type = ? AND slug = ?")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn content_by_id_and_slug(db: &Db, r#type: &str, id: i64, slug: &str) -> Result<Option<Content>> {
    Ok(
        sqlx::query_as::<_, Content>("SELECT * FROM contents WHERE type = ? AND id = ? AND slug = ?")
            .bind(r#type)
            .bind(id)
            .bind(slug)
            .fetch_optional(&db.pool)
            .await?,
    )
}

/// 链接校验用的轻量行（全部内容，含草稿/隐藏：草稿也会占住自定义链接）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ContentLinkRow {
    pub id: i64,
    pub title: String,
    pub r#type: String,
    pub status: String,
    pub slug: String,
    pub url_path: String,
    pub created_at: i64,
}

pub async fn content_links_all(db: &Db) -> Result<Vec<ContentLinkRow>> {
    Ok(sqlx::query_as::<_, ContentLinkRow>(
        "SELECT id, title, type, slug, status, url_path, created_at FROM contents ORDER BY id ASC",
    )
    .fetch_all(&db.pool)
    .await?)
}

/// 批量取每篇内容的第一个分类 slug（按分类 sort_order、id 取首个；无分类则不在结果里）。
pub async fn first_category_slugs(db: &Db, ids: &[i64]) -> Result<HashMap<i64, String>> {
    let mut map: HashMap<i64, String> = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT r.cid AS cid, m.slug AS slug FROM relationships r JOIN metas m ON m.id = r.mid \
         WHERE m.type = 'category' AND r.cid IN ({}) ORDER BY m.sort_order ASC, m.id ASC",
        placeholders
    );
    let mut q = sqlx::query(&sql);
    for id in ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(&db.pool).await?;
    for r in rows {
        let cid: i64 = r.try_get("cid")?;
        let slug: String = r.try_get("slug")?;
        map.entry(cid).or_insert(slug);
    }
    Ok(map)
}

pub async fn slug_exists(db: &Db, r#type: &str, slug: &str, except_id: Option<i64>) -> Result<bool> {
    let row = sqlx::query("SELECT id FROM contents WHERE type = ? AND slug = ? LIMIT 1")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?;
    Ok(match row {
        Some(r) => {
            let id: i64 = r.try_get("id")?;
            Some(id) != except_id
        }
        None => false,
    })
}

/// 列表/搜索的可选过滤与排序（`filter.query_args` 钩子生效后的规范化参数）。
/// 默认为空（include/exclude 空、sort 空），与历史查询完全等价。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct QueryArgs {
    #[serde(default)]
    pub include_ids: Vec<i64>,
    #[serde(default)]
    pub exclude_ids: Vec<i64>,
    /// newest（默认）| oldest | views
    #[serde(default)]
    pub sort: String,
    /// 置顶优先（首页列表为 true：`sticky DESC` 排在最前）。
    #[serde(default)]
    pub sticky_first: bool,
}

impl QueryArgs {
    fn id_clause(&self, col: &str) -> String {
        let mut sql = String::new();
        if !self.include_ids.is_empty() {
            let ids: Vec<String> = self.include_ids.iter().map(|i| i.to_string()).collect();
            sql.push_str(&format!(" AND {col} IN ({})", ids.join(",")));
        }
        if !self.exclude_ids.is_empty() {
            let ids: Vec<String> = self.exclude_ids.iter().map(|i| i.to_string()).collect();
            sql.push_str(&format!(" AND {col} NOT IN ({})", ids.join(",")));
        }
        sql
    }
    fn order_by(&self, p: &str) -> String {
        let (c, id, views, sticky) = (
            format!("{p}created_at"),
            format!("{p}id"),
            format!("{p}views"),
            format!("{p}sticky"),
        );
        let newest = format!("{c} DESC, {id} DESC");
        let base = match self.sort.as_str() {
            "oldest" => format!("{c} ASC, {id} ASC"),
            "views" => format!("{views} DESC, {c} DESC, {id} DESC"),
            _ => newest.clone(),
        };
        if self.sticky_first && (self.sort.is_empty() || self.sort == "newest") {
            format!("{sticky} DESC, {base}")
        } else {
            base
        }
    }
}

pub async fn list_published(db: &Db, post_type: &str, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_published_q(db, post_type, &QueryArgs::default(), limit, offset).await
}

pub async fn list_published_q(
    db: &Db,
    post_type: &str,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT * FROM contents WHERE status = 'publish' AND type = ?{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("id"),
        q.order_by("")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(post_type).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_published(db: &Db, post_type: &str) -> Result<i64> {
    count_published_q(db, post_type, &QueryArgs::default()).await
}

pub async fn count_published_q(db: &Db, post_type: &str, q: &QueryArgs) -> Result<i64> {
    let sql = format!("SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = ?{}", q.id_clause("id"));
    let r = sqlx::query(&sql).bind(post_type).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn list_pages(db: &Db) -> Result<Vec<Content>> {
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status = 'publish' AND type = 'page' ORDER BY sort_order ASC, id ASC",
    )
    .fetch_all(&db.pool)
    .await?)
}

pub async fn list_by_meta(db: &Db, meta_id: i64, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_by_meta_q(db, meta_id, &QueryArgs::default(), limit, offset).await
}

pub async fn list_by_meta_q(
    db: &Db,
    meta_id: i64,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT c.* FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post'{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("c.id"),
        q.order_by("c.")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(meta_id).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_meta(db: &Db, meta_id: i64) -> Result<i64> {
    count_by_meta_q(db, meta_id, &QueryArgs::default()).await
}

pub async fn count_by_meta_q(db: &Db, meta_id: i64, q: &QueryArgs) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents c JOIN relationships r ON r.cid = c.id WHERE r.mid = ? AND c.status = 'publish' AND c.type = 'post'{}",
        q.id_clause("c.id")
    );
    let r = sqlx::query(&sql).bind(meta_id).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn list_by_range(db: &Db, start: i64, end: i64, limit: i64, offset: i64) -> Result<Vec<Content>> {
    list_by_range_q(db, start, end, &QueryArgs::default(), limit, offset).await
}

pub async fn list_by_range_q(
    db: &Db,
    start: i64,
    end: i64,
    q: &QueryArgs,
    limit: i64,
    offset: i64,
) -> Result<Vec<Content>> {
    let sql = format!(
        "SELECT * FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ?{} ORDER BY {} LIMIT ? OFFSET ?",
        q.id_clause("id"),
        q.order_by("")
    );
    Ok(sqlx::query_as::<_, Content>(&sql).bind(start).bind(end).bind(limit).bind(offset).fetch_all(&db.pool).await?)
}

pub async fn count_by_range(db: &Db, start: i64, end: i64) -> Result<i64> {
    count_by_range_q(db, start, end, &QueryArgs::default()).await
}

pub async fn count_by_range_q(db: &Db, start: i64, end: i64, q: &QueryArgs) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS c FROM contents WHERE status = 'publish' AND type = 'post' AND created_at >= ? AND created_at < ?{}",
        q.id_clause("id")
    );
    let r = sqlx::query(&sql).bind(start).bind(end).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn prev_next(db: &Db, created_at: i64, id: i64) -> Result<(Option<Content>, Option<Content>)> {
    let newer = sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status='publish' AND type='post' AND (created_at > ? OR (created_at = ? AND id > ?)) ORDER BY created_at ASC, id ASC LIMIT 1",
    )
    .bind(created_at)
    .bind(created_at)
    .bind(id)
    .fetch_optional(&db.pool)
    .await?;
    let older = sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE status='publish' AND type='post' AND (created_at < ? OR (created_at = ? AND id < ?)) ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(created_at)
    .bind(created_at)
    .bind(id)
    .fetch_optional(&db.pool)
    .await?;
    Ok((newer, older))
}

pub async fn increment_views(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET views = views + 1 WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn increment_views_plugin(db: &Db, id: i64) -> Result<()> {
    increment_views(db, id).await
}

/// 批量累加文章浏览数：单写锁 + 单事务（每 500 项一条 CASE 语句）。
/// 渲染路径只做内存计数，由维护任务周期调用本函数落盘，避免每次文章页渲染都抢全局写锁。
pub async fn add_views_batch(db: &Db, deltas: &[(i64, i64)]) -> Result<()> {
    // 同一 id 的多条增量先在内存合并：SQL 的 CASE 只会命中第一个匹配分支。
    let mut agg: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for &(id, n) in deltas {
        if id > 0 && n > 0 {
            *agg.entry(id).or_insert(0) += n;
        }
    }
    let items: Vec<(i64, i64)> = agg.into_iter().collect();
    if items.is_empty() {
        return Ok(());
    }
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    for chunk in items.chunks(500) {
        let mut sql = String::from("UPDATE contents SET views = views + CASE id");
        for _ in chunk {
            sql.push_str(" WHEN ? THEN ?");
        }
        sql.push_str(" ELSE 0 END WHERE id IN (");
        for i in 0..chunk.len() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('?');
        }
        sql.push(')');
        let mut q = sqlx::query(&sql);
        for (id, n) in chunk {
            q = q.bind(id).bind(n);
        }
        for (id, _) in chunk {
            q = q.bind(id);
        }
        q.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn recompute_comments_num(db: &Db, cid: i64) -> Result<i64> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE contents SET comments_num = (SELECT COUNT(*) FROM comments WHERE cid = ? AND status = 'approved') WHERE id = ?",
    )
    .bind(cid)
    .bind(cid)
    .execute(&db.pool)
    .await?;
    let r = sqlx::query("SELECT comments_num AS c FROM contents WHERE id = ?").bind(cid).fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c")?)
}

pub async fn admin_list_contents(
    db: &Db,
    r#type: &str,
    status: Option<&str>,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Content>, i64)> {
    let mut where_sql = String::from("type = ?");
    if status.is_some() {
        where_sql.push_str(" AND status = ?");
    }
    if q.is_some() {
        // LIKE 转义（审计 #6）：用户输入里的 % / _ / \ 按字面搜索，见 like_pattern。
        where_sql.push_str(" AND (title LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\')");
    }
    let mut count_sql = format!("SELECT COUNT(*) AS c FROM contents WHERE {}", where_sql);
    let list_sql = format!("SELECT * FROM contents WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?", where_sql);
    let p: String = q.map(like_pattern).unwrap_or_default();

    let mut cq = sqlx::query(&count_sql).bind(r#type);
    if let Some(s) = status {
        cq = cq.bind(s);
    }
    if q.is_some() {
        cq = cq.bind(&p).bind(&p);
    }
    let total: i64 = cq.fetch_one(&db.pool).await?.try_get("c")?;

    let mut lq = sqlx::query_as::<_, Content>(&list_sql).bind(r#type);
    if let Some(s) = status {
        lq = lq.bind(s);
    }
    if q.is_some() {
        lq = lq.bind(&p).bind(&p);
    }
    let rows = lq.bind(limit).bind(offset).fetch_all(&db.pool).await?;
    count_sql.clear();
    Ok((rows, total))
}

/// 内容按状态计数（后台文章/页面列表的筛选标签用）。
pub async fn content_status_counts(db: &Db, r#type: &str) -> Result<HashMap<String, i64>> {
    let rows = sqlx::query("SELECT status, COUNT(*) AS c FROM contents WHERE type = ? GROUP BY status")
        .bind(r#type)
        .fetch_all(&db.pool)
        .await?;
    let mut out = HashMap::new();
    for r in rows {
        out.insert(r.try_get::<String, _>("status")?, r.try_get::<i64, _>("c")?);
    }
    Ok(out)
}

// ================= 分类 / 标签 =================

pub async fn meta_list(db: &Db, r#type: &str) -> Result<Vec<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? ORDER BY sort_order ASC, id ASC")
        .bind(r#type)
        .fetch_all(&db.pool)
        .await?)
}

pub async fn meta_by_slug(db: &Db, r#type: &str, slug: &str) -> Result<Option<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? AND slug = ?")
        .bind(r#type)
        .bind(slug)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn meta_by_id(db: &Db, id: i64) -> Result<Option<Meta>> {
    Ok(sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

pub async fn meta_create(db: &Db, name: &str, slug: &str, r#type: &str, description: &str, sort_order: i64) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query("INSERT INTO metas(name, slug, type, description, count, sort_order, parent_id) VALUES(?,?,?,?,0,?,0)")
        .bind(name)
        .bind(slug)
        .bind(r#type)
        .bind(description)
        .bind(sort_order)
        .execute(&db.pool)
        .await?;
    Ok(res.last_insert_rowid())
}

pub async fn meta_update(db: &Db, id: i64, name: &str, slug: &str, description: &str, sort_order: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE metas SET name = ?, slug = ?, description = ?, sort_order = ? WHERE id = ?")
        .bind(name)
        .bind(slug)
        .bind(description)
        .bind(sort_order)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn meta_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE metas SET parent_id = 0 WHERE parent_id = ?").bind(id).execute(&db.pool).await?;
    sqlx::query("DELETE FROM metas WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

/// 直接子术语（按 type + parent_id）。
pub async fn meta_children(db: &Db, r#type: &str, parent_id: i64) -> Result<Vec<Meta>> {
    Ok(sqlx::query_as::<_, Meta>(
        "SELECT * FROM metas WHERE type = ? AND parent_id = ? ORDER BY sort_order ASC, id ASC",
    )
    .bind(r#type)
    .bind(parent_id)
    .fetch_all(&db.pool)
    .await?)
}

/// 带父级的术语创建（parent_id = 0 表示顶级）。
pub async fn meta_create_full(
    db: &Db,
    name: &str,
    slug: &str,
    r#type: &str,
    description: &str,
    sort_order: i64,
    parent_id: i64,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO metas(name, slug, type, description, count, sort_order, parent_id) VALUES(?,?,?,?,0,?,?)",
    )
    .bind(name)
    .bind(slug)
    .bind(r#type)
    .bind(description)
    .bind(sort_order)
    .bind(parent_id)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

/// 带父级的术语更新。
pub async fn meta_update_full(
    db: &Db,
    id: i64,
    name: &str,
    slug: &str,
    description: &str,
    sort_order: i64,
    parent_id: i64,
) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE metas SET name = ?, slug = ?, description = ?, sort_order = ?, parent_id = ? WHERE id = ?")
        .bind(name)
        .bind(slug)
        .bind(description)
        .bind(sort_order)
        .bind(parent_id)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 标签合并：关系迁移到 to，删源标签（§8.2-5）。
pub async fn meta_merge(db: &Db, from_id: i64, to_id: i64) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r = async {
        sqlx::query("INSERT OR IGNORE INTO relationships(cid, mid) SELECT cid, ? FROM relationships WHERE mid = ?")
            .bind(to_id)
            .bind(from_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM metas WHERE id = ?").bind(from_id).execute(&mut *conn).await?;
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

pub async fn meta_recount(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE metas SET count = (SELECT COUNT(*) FROM relationships r JOIN contents c ON c.id = r.cid WHERE r.mid = ? AND c.status = 'publish') WHERE id = ?",
    )
    .bind(id)
    .bind(id)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn meta_recount_all(db: &Db) -> Result<()> {
    let _g = db.write().await;
    sqlx::query(
        "UPDATE metas SET count = (SELECT COUNT(*) FROM relationships r JOIN contents c ON c.id = r.cid WHERE r.mid = metas.id AND c.status = 'publish')",
    )
    .execute(&db.pool)
    .await?;
    Ok(())
}

/// 批量取一组文章的分类/标签（单条 SQL，防 N+1；§15.2）。
pub async fn rels_for_contents(db: &Db, ids: &[i64]) -> Result<HashMap<i64, Vec<Meta>>> {
    let mut map: HashMap<i64, Vec<Meta>> = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT r.cid AS cid, m.id, m.name, m.slug, m.type, m.description, m.count, m.sort_order, m.parent_id \
         FROM relationships r JOIN metas m ON m.id = r.mid WHERE r.cid IN ({}) ORDER BY m.type ASC, m.sort_order ASC, m.id ASC",
        placeholders
    );
    let mut q = sqlx::query(&sql);
    for id in ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(&db.pool).await?;
    for r in rows {
        let cid: i64 = r.try_get("cid")?;
        let m = Meta {
            id: r.try_get("id")?,
            name: r.try_get("name")?,
            slug: r.try_get("slug")?,
            r#type: r.try_get("type")?,
            description: r.try_get("description")?,
            count: r.try_get("count")?,
            sort_order: r.try_get("sort_order")?,
            parent_id: r.try_get("parent_id")?,
        };
        map.entry(cid).or_default().push(m);
    }
    Ok(map)
}

pub async fn rels_for_content(db: &Db, cid: i64) -> Result<Vec<Meta>> {
    let mut m = rels_for_contents(db, &[cid]).await?;
    Ok(m.remove(&cid).unwrap_or_default())
}

pub async fn set_rels(db: &Db, cid: i64, meta_ids: &[i64]) -> Result<()> {
    let _g = db.write().await;
    let mut conn = db.pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let r = async {
        sqlx::query("DELETE FROM relationships WHERE cid = ?").bind(cid).execute(&mut *conn).await?;
        for mid in meta_ids {
            sqlx::query("INSERT OR IGNORE INTO relationships(cid, mid) VALUES(?, ?)")
                .bind(cid)
                .bind(mid)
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

/// 按名称找或建 meta（文章提交时 `cats`/`tags` 是逗号分隔的名称列表）。
pub async fn meta_find_or_create(db: &Db, r#type: &str, name: &str) -> Result<i64> {
    Ok(meta_find_or_create_ex(db, r#type, name).await?.0)
}

/// 同 `meta_find_or_create`，额外返回本次是否新建（供 `action.meta.created` 使用）。
pub async fn meta_find_or_create_ex(db: &Db, r#type: &str, name: &str) -> Result<(i64, bool)> {
    let name = name.trim();
    if name.is_empty() {
        bail!("名称为空");
    }
    let mut slug = crate::util::slugify_ascii(name);
    if slug.is_empty() {
        slug = format!("{}-{}", if r#type == "category" { "cat" } else { "tag" }, &crate::util::sha256_hex(name.as_bytes())[..8]);
    }
    if let Some(m) = sqlx::query_as::<_, Meta>("SELECT * FROM metas WHERE type = ? AND (name = ? OR slug = ?) LIMIT 1")
        .bind(r#type)
        .bind(name)
        .bind(&slug)
        .fetch_optional(&db.pool)
        .await?
    {
        return Ok((m.id, false));
    }
    let id = meta_create(db, name, &slug, r#type, "", 0).await?;
    Ok((id, true))
}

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

// ================= 媒体 =================

#[allow(clippy::too_many_arguments)]
pub async fn media_insert(
    db: &Db,
    path: &str,
    mime: &str,
    width: i64,
    height: i64,
    bytes: i64,
    variants: &str,
    author_id: i64,
) -> Result<i64> {
    let _g = db.write().await;
    let res = sqlx::query(
        "INSERT INTO media(path, mime, width, height, bytes, variants, created_at, author_id) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(path)
    .bind(mime)
    .bind(width)
    .bind(height)
    .bind(bytes)
    .bind(variants)
    .bind(now())
    .bind(author_id)
    .execute(&db.pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn media_update_variants(db: &Db, id: i64, variants: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET variants = ? WHERE id = ?").bind(variants).bind(id).execute(&db.pool).await?;
    Ok(())
}

pub async fn media_list(db: &Db, limit: i64, offset: i64) -> Result<(Vec<Media>, i64)> {
    let total: i64 = sqlx::query("SELECT COUNT(*) AS c FROM media").fetch_one(&db.pool).await?.try_get("c")?;
    let rows = sqlx::query_as::<_, Media>("SELECT * FROM media ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?")
        .bind(limit)
        .bind(offset)
        .fetch_all(&db.pool)
        .await?;
    Ok((rows, total))
}

/// 批量取媒体路径（id → path）；缺失的 id 不在结果里。列表卡片补封面用，避免逐条查询。
pub async fn media_paths_by_ids(db: &Db, ids: &[i64]) -> Result<std::collections::HashMap<i64, String>> {
    let mut out = std::collections::HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut qb = sqlx::QueryBuilder::new("SELECT id, path FROM media WHERE id IN (");
    {
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(*id);
        }
    }
    qb.push(")");
    let rows: Vec<(i64, String)> = qb.build_query_as().fetch_all(&db.pool).await?;
    for (id, path) in rows {
        out.insert(id, path);
    }
    Ok(out)
}

pub async fn media_by_id(db: &Db, id: i64) -> Result<Option<Media>> {
    Ok(sqlx::query_as::<_, Media>("SELECT * FROM media WHERE id = ?").bind(id).fetch_optional(&db.pool).await?)
}

/// 按相对路径查媒体（路径按内容哈希 + 年月生成，同一张图重复上传命中同一条）。
pub async fn media_by_path(db: &Db, path: &str) -> Result<Option<Media>> {
    Ok(sqlx::query_as::<_, Media>("SELECT * FROM media WHERE path = ?").bind(path).fetch_optional(&db.pool).await?)
}

/// 更新媒体元数据（标题 / 替代文本 / 说明）。
pub async fn media_update_meta(db: &Db, id: i64, title: &str, alt: &str, caption: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET title = ?, alt = ?, caption = ? WHERE id = ?")
        .bind(title)
        .bind(alt)
        .bind(caption)
        .bind(id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn media_delete(db: &Db, id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE contents SET cover_media_id = NULL WHERE cover_media_id = ?").bind(id).execute(&db.pool).await?;
    sqlx::query("DELETE FROM media WHERE id = ?").bind(id).execute(&db.pool).await?;
    Ok(())
}

// ================= 会话 =================

pub async fn session_insert(
    db: &Db,
    id_hash: &str,
    user_id: i64,
    expires_at: i64,
    ip_prefix: &str,
    ua: &str,
) -> Result<()> {
    let _g = db.write().await;
    let t = now();
    sqlx::query("INSERT INTO sessions(id, user_id, created_at, last_seen_at, expires_at, ip_prefix, ua) VALUES(?,?,?,?,?,?,?)")
        .bind(id_hash)
        .bind(user_id)
        .bind(t)
        .bind(t)
        .bind(expires_at)
        .bind(ip_prefix)
        .bind(ua)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn session_get(db: &Db, id_hash: &str) -> Result<Option<SessionRow>> {
    Ok(sqlx::query_as::<_, SessionRow>("SELECT * FROM sessions WHERE id = ?")
        .bind(id_hash)
        .fetch_optional(&db.pool)
        .await?)
}

pub async fn session_touch(db: &Db, id_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE sessions SET last_seen_at = ?, expires_at = ? WHERE id = ?")
        .bind(now())
        .bind(now() + 30 * 86400)
        .bind(id_hash)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn session_delete(db: &Db, id_hash: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM sessions WHERE id = ?").bind(id_hash).execute(&db.pool).await?;
    Ok(())
}

pub async fn session_delete_user(db: &Db, user_id: i64, except: Option<&str>) -> Result<()> {
    let _g = db.write().await;
    match except {
        Some(h) => {
            sqlx::query("DELETE FROM sessions WHERE user_id = ? AND id <> ?")
                .bind(user_id)
                .bind(h)
                .execute(&db.pool)
                .await?;
        }
        None => {
            sqlx::query("DELETE FROM sessions WHERE user_id = ?").bind(user_id).execute(&db.pool).await?;
        }
    }
    Ok(())
}

pub async fn session_list_user(db: &Db, user_id: i64) -> Result<Vec<SessionRow>> {
    Ok(sqlx::query_as::<_, SessionRow>("SELECT * FROM sessions WHERE user_id = ? ORDER BY last_seen_at DESC")
        .bind(user_id)
        .fetch_all(&db.pool)
        .await?)
}

pub async fn session_delete_expired(db: &Db) -> Result<u64> {
    let _g = db.write().await;
    let r = sqlx::query("DELETE FROM sessions WHERE expires_at < ?").bind(now()).execute(&db.pool).await?;
    Ok(r.rows_affected())
}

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

// ================= plugin_kv（按 plugin_id 前缀隔离） =================

pub async fn kv_get(db: &Db, plugin_id: &str, key: &str) -> Result<Option<String>> {
    let row = sqlx::query("SELECT value, expires_at FROM plugin_kv WHERE plugin_id = ? AND key = ?")
        .bind(plugin_id)
        .bind(key)
        .fetch_optional(&db.pool)
        .await?;
    match row {
        Some(r) => {
            let exp: i64 = r.try_get("expires_at").unwrap_or(0);
            if exp != 0 && exp < now() {
                return Ok(None);
            }
            Ok(Some(r.try_get::<String, _>("value")?))
        }
        None => Ok(None),
    }
}

pub async fn kv_set(db: &Db, plugin_id: &str, key: &str, value: &str, expires_at: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("INSERT INTO plugin_kv(plugin_id, key, value, expires_at) VALUES(?,?,?,?) ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at")
        .bind(plugin_id)
        .bind(key)
        .bind(value)
        .bind(expires_at)
        .execute(&db.pool)
        .await?;
    Ok(())
}

/// 原子自增（计数场景）：在单写通道内读旧值 + 写新值，并发调用不丢计数。
/// 旧值缺失或不是整数时按 0 计；结果为饱和 i64。返回自增后的值。
pub async fn kv_incr(db: &Db, plugin_id: &str, key: &str, delta: i64) -> Result<i64> {
    let _g = db.write().await;
    let cur: Option<String> =
        sqlx::query_scalar("SELECT value FROM plugin_kv WHERE plugin_id = ? AND key = ? AND (expires_at = 0 OR expires_at >= ?)")
            .bind(plugin_id)
            .bind(key)
            .bind(now())
            .fetch_optional(&db.pool)
            .await?;
    let base = cur
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let next = base.saturating_add(delta);
    sqlx::query("INSERT INTO plugin_kv(plugin_id, key, value, expires_at) VALUES(?,?,?,0) ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, expires_at = 0")
        .bind(plugin_id)
        .bind(key)
        .bind(next.to_string())
        .execute(&db.pool)
        .await?;
    Ok(next)
}

pub async fn kv_delete(db: &Db, plugin_id: &str, key: &str) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM plugin_kv WHERE plugin_id = ? AND key = ?")
        .bind(plugin_id)
        .bind(key)
        .execute(&db.pool)
        .await?;
    Ok(())
}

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

fn like_pattern(q: &str) -> String {
    format!(
        "%{}%",
        q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pagella-core-{}-{}-{}",
            tag,
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    async fn seed_db(tag: &str) -> (std::path::PathBuf, Db) {
        let dir = tmp_dir(tag);
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        assert_eq!(db.migrate().await.expect("迁移"), crate::version::SCHEMA_VERSION);
        sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
            .execute(&db.pool)
            .await
            .expect("插入测试用户");
        (dir, db)
    }

    #[tokio::test]
    async fn content_title_raw_roundtrip_and_derived_update() {
        let (dir, db) = seed_db("derived").await;
        let input = ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title: "过滤后标题".into(),
            title_raw: "原始标题".into(),
            slug: "p1".into(),
            r#type: "post".into(),
            status: "publish".into(),
            author_id: 1,
            created_at: 100,
            modified_at: 200,
            text: "原文".into(),
            html: "<p>旧</p>".into(),
            html_hash: "h1".into(),
            excerpt: "旧摘要".into(),
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
        };
        let id = content_create(&db, &input).await.expect("创建内容");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "过滤后标题");
        assert_eq!(c.title_raw, "原始标题");
        assert_eq!(c.modified_at, 200);

        // 写路径重放：只更新派生列（title/html/html_hash/excerpt），不改 modified_at / text / title_raw
        content_update_derived(&db, id, "重放标题", "<p>新</p>", "h2", "新摘要")
            .await
            .expect("重放更新");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "重放标题");
        assert_eq!(c.html, "<p>新</p>");
        assert_eq!(c.html_hash, "h2");
        assert_eq!(c.excerpt, "新摘要");
        assert_eq!(c.title_raw, "原始标题", "title_raw 不应被重放覆盖");
        assert_eq!(c.text, "原文", "text 不应被重放改写");
        assert_eq!(c.modified_at, 200, "重放不应改变文章修改时间");

        let rows = content_all_for_rebuild(&db).await.expect("重放输入");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].title_raw, "原始标题");

        // 普通保存写入 title_raw
        let upd = ContentUpdate {
            lang: String::new(),
            translation_key: String::new(),
            title: "新标题".into(),
            title_raw: "新原始标题".into(),
            slug: "p1".into(),
            status: "publish".into(),
            text: "新原文".into(),
            html: "<p>再新</p>".into(),
            html_hash: "h3".into(),
            excerpt: "再新摘要".into(),
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: "/custom/p1.html".into(),
            created_at: 100,
            modified_at: 300,
        };
        content_update(&db, id, &upd).await.expect("更新内容");
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        assert_eq!(c.title, "新标题");
        assert_eq!(c.title_raw, "新原始标题");
        assert_eq!(c.modified_at, 300);
        assert_eq!(c.url_path, "/custom/p1.html", "自定义链接应能落库并读回");
        let links = content_links_all(&db).await.expect("链接行");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url_path, "/custom/p1.html");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn comment_insert_with_count_and_views_batch() {
        let (dir, db) = seed_db("speed069").await;
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容");
        let mk = |status: &str| CommentInput {
            cid: 1,
            parent_id: 0,
            author_id: 0,
            author: "a".into(),
            mail: "a@b.c".into(),
            url: String::new(),
            ip_prefix: "1.2.3".into(),
            agent: "ua".into(),
            text: "hello".into(),
            status: status.into(),
        };
        let (id1, n1) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论1");
        assert!(id1 > 0);
        assert_eq!(n1, 1, "首条审核通过评论计入 comments_num");
        let (_id2, n2) = comment_insert_with_count(&db, &mk("waiting")).await.expect("评论2");
        assert_eq!(n2, 1, "待审核评论不改变 comments_num");
        let (_id3, n3) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论3");
        assert_eq!(n3, 2);

        // 批量浏览数：同一 id 多条增量累加，不存在的 id 忽略，空批次不报错
        add_views_batch(&db, &[(1, 5), (999, 3), (1, 7), (0, 1)]).await.expect("批量 views");
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.views, 12);
        add_views_batch(&db, &[]).await.expect("空批次");
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.views, 12);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn comments_insert_batch_groups_counts() {
        let (dir, db) = seed_db("speed069b").await;
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p1','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容1");
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(2,'t2','p2','post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入内容2");
        let mk = |cid: i64, status: &str| CommentInput {
            cid,
            parent_id: 0,
            author_id: 0,
            author: "a".into(),
            mail: "a@b.c".into(),
            url: String::new(),
            ip_prefix: "1.2.3".into(),
            agent: "ua".into(),
            text: "hello".into(),
            status: status.into(),
        };
        assert!(comments_insert_batch(&db, &[]).await.expect("空批次").is_empty());
        let batch = vec![
            mk(1, "approved"),
            mk(1, "approved"),
            mk(1, "waiting"),
            mk(2, "approved"),
            mk(2, "waiting"),
        ];
        let ids = comments_insert_batch(&db, &batch).await.expect("批量写入");
        assert_eq!(ids.len(), 5);
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "id 应按提交顺序递增: {ids:?}");
        let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
        let c2 = content_by_id(&db, 2).await.expect("读取2").expect("内容2");
        assert_eq!(c1.comments_num, 2, "内容1：两条通过 + 一条待审");
        assert_eq!(c2.comments_num, 1, "内容2：一条通过 + 一条待审");
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE status = 'waiting'")
            .fetch_one(&db.pool)
            .await
            .expect("统计待审");
        assert_eq!(waiting, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn comments_insert_batch_multichunk_and_order() {
        let (dir, db) = seed_db("speed069c").await;
        for (id, slug) in [(1, "p1"), (2, "p2")] {
            sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(?,'t',?,'post','publish',1,1,1,'x','<p>x</p>','h','e')")
                .bind(id)
                .bind(slug)
                .execute(&db.pool)
                .await
                .expect("插入内容");
        }
        let mk = |cid: i64, status: &str, text: &str| CommentInput {
            cid,
            parent_id: 0,
            author_id: 0,
            author: "a".into(),
            mail: "a@b.c".into(),
            url: String::new(),
            ip_prefix: "1.2.3".into(),
            agent: "ua".into(),
            text: text.into(),
            status: status.into(),
        };
        // 跨越 64 行分块边界：130 条，其中偶数下标 approved；内容 1 与 2 交替
        let mut batch = Vec::with_capacity(130);
        for i in 0..130usize {
            let cid = if i % 2 == 0 { 1 } else { 2 };
            let status = if i % 3 != 0 { "approved" } else { "waiting" };
            batch.push(mk(cid, status, &format!("m{i}")));
        }
        let exp1 = batch.iter().filter(|c| c.cid == 1 && c.status == "approved").count() as i64;
        let exp2 = batch.iter().filter(|c| c.cid == 2 && c.status == "approved").count() as i64;
        let ids = comments_insert_batch(&db, &batch).await.expect("批量写入");
        assert_eq!(ids.len(), 130);
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "多块插入返回 id 仍应递增: {:?}", &ids[60..70]);
        let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
        let c2 = content_by_id(&db, 2).await.expect("读取2").expect("内容2");
        assert_eq!(c1.comments_num, exp1, "内容1 通过条数");
        assert_eq!(c2.comments_num, exp2, "内容2 通过条数");
        // 评论内容与 id 一一对应（第 64 行跨块后不错位）
        for (i, id) in ids.iter().enumerate() {
            let text: String = sqlx::query_scalar("SELECT text FROM comments WHERE id = ?")
                .bind(id)
                .fetch_one(&db.pool)
                .await
                .expect("读回评论");
            assert_eq!(text, format!("m{i}"), "第 {i} 条评论内容应与提交顺序一致");
        }
        // 再写一批（跨事务累加）：只增不减
        let more = vec![mk(1, "approved", "again"), mk(1, "waiting", "w2")];
        comments_insert_batch(&db, &more).await.expect("第二批");
        let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
        assert_eq!(c1.comments_num, exp1 + 1);
        // 计数与重算口径一致（无漂移）
        let drift: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM contents c WHERE c.comments_num <> (SELECT COUNT(*) FROM comments m WHERE m.cid = c.id AND m.status = 'approved')",
        )
        .fetch_one(&db.pool)
        .await
        .expect("一致性校验");
        assert_eq!(drift, 0, "comments_num 应与 approved 计数一致");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn search_fts_total_across_pages() {
        let (dir, db) = seed_db("search070").await;
        let mut id = 0i64;
        for i in 0..5 {
            id += 1;
            sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(?, ?, ?, 'post', 'publish', 1, 100, 100, ?, '<p>x</p>', 'h', 'e')")
                .bind(id)
                .bind(format!("性能优化第{i}篇"))
                .bind(format!("p{i}"))
                .bind(format!("关于性能优化的正文 {i}"))
                .execute(&db.pool)
                .await
                .expect("插入文章");
        }
        // 草稿与独立页面不计入检索
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(90,'性能优化草稿','draft1','post','draft',1,100,100,'性能优化','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入草稿");
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(91,'性能优化页面','page1','page','publish',1,100,100,'性能优化','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入页面");

        let q = "性能优化";
        let (h0, t0) = search(&db, q, 2, 0).await.expect("首页");
        assert_eq!(h0.len(), 2);
        assert_eq!(t0, 5, "总数应为全部命中 5 条，与分页 limit 无关");
        let (h1, t1) = search(&db, q, 2, 2).await.expect("第二页");
        assert_eq!(h1.len(), 2);
        assert_eq!(t1, 5);
        // offset 恰等于总数：空页但总数仍为 5
        let (h2, t2) = search(&db, q, 2, 5).await.expect("末页后一页");
        assert!(h2.is_empty());
        assert_eq!(t2, 5, "越过末页仍需返回精确总数");
        // offset 大于总数
        let (h3, t3) = search(&db, q, 2, 99).await.expect("越界页");
        assert!(h3.is_empty());
        assert_eq!(t3, 5);
        // 无匹配
        let (h4, t4) = search(&db, "完全不存在的检索词", 10, 0).await.expect("无匹配");
        assert!(h4.is_empty());
        assert_eq!(t4, 0);
        // 空查询
        let (h5, t5) = search(&db, "   ", 10, 0).await.expect("空查询");
        assert!(h5.is_empty());
        assert_eq!(t5, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrate_v1_to_v2_backfills_title_raw() {
        let dir = tmp_dir("mig");
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        // 手工构造 schema v1 库（与 0.1.3 的库一致）
        let mut tx = db.pool.begin().await.expect("开启事务");
        sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
            .execute(&mut *tx)
            .await
            .expect("执行 v1 初始化");
        tx.commit().await.expect("提交");
        sqlx::query("INSERT INTO options(name, value) VALUES('db_schema','1')")
            .execute(&db.pool)
            .await
            .expect("写入 db_schema=1");
        sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
            .execute(&db.pool)
            .await
            .expect("插入测试用户");
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'旧标题','old','post','publish',1,1,1,'t','<p>x</p>','h','e')")
            .execute(&db.pool)
            .await
            .expect("插入旧内容");

        assert_eq!(db.migrate().await.expect("v1→v4 迁移"), crate::version::SCHEMA_VERSION);
        assert_eq!(db.schema_version().await.expect("schema"), crate::version::SCHEMA_VERSION);
        let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
        assert_eq!(c.title, "旧标题");
        assert_eq!(c.title_raw, "旧标题", "迁移应把旧标题回填为 title_raw");
        assert_eq!(c.text, "t");
        assert_eq!(c.html, "<p>x</p>");
        assert_eq!(c.url_path, "", "旧内容 url_path 应默认空串");
        // v4：api_tokens 表已建好、可查
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens").fetch_one(&db.pool).await.expect("api_tokens 可查");
        assert_eq!(n, 0);

        // 幂等：重复迁移不再改动数据
        assert_eq!(db.migrate().await.expect("再次迁移"), crate::version::SCHEMA_VERSION);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fields_normalize_and_revisions_snapshot() {
        let (dir, db) = seed_db("fieldsrev").await;
        // 归一化：去空白、丢空名、同名后者覆盖、排序
        let norm = normalize_fields(&[
            (" zeta ".into(), " 1 ".into()),
            ("alpha".into(), "a".into()),
            ("".into(), "ignored".into()),
            ("alpha".into(), "b".into()),
        ])
        .expect("normalize");
        assert_eq!(norm, vec![("alpha".to_string(), "b".to_string()), ("zeta".to_string(), "1".to_string())]);
        assert!(normalize_fields(&[("bad name".into(), "v".into())]).is_err());
        assert!(normalize_fields(&[("n".into(), "x".repeat(FIELD_VALUE_MAX_CHARS + 1))]).is_err());

        let input = ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title: "标题".into(),
            title_raw: "标题".into(),
            slug: "p1".into(),
            r#type: "post".into(),
            status: "publish".into(),
            author_id: 1,
            created_at: 100,
            modified_at: 200,
            text: "原文".into(),
            html: "<p>原文</p>".into(),
            html_hash: "h1".into(),
            excerpt: "摘要".into(),
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
        };
        let id = content_create(&db, &input).await.expect("创建内容");
        fields_set(&db, id, &norm).await.expect("写字段");
        let got = fields_for_content(&db, id).await.expect("读字段");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "alpha");
        assert_eq!(got[0].value, "b");
        let map = fields_for_contents(&db, &[id, 999]).await.expect("批量读字段");
        assert_eq!(map.get(&id).map(|v| v.len()), Some(2));
        assert!(!map.contains_key(&999));
        // 整体替换：少一个字段
        fields_set(&db, id, &[("only".to_string(), "v".to_string())]).await.expect("替换字段");
        let got = fields_for_content(&db, id).await.expect("读字段");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "only");

        // 修订：快照旧版本、去重、上限裁剪、按 cid+rid 精确读取
        let c = content_by_id(&db, id).await.expect("读取").expect("存在");
        let rid1 = revision_snapshot(&db, &c, &got.iter().map(|f| (f.name.clone(), f.value.clone())).collect::<Vec<_>>(), 1, "第一次")
            .await
            .expect("快照1");
        assert!(rid1 > 0);
        let rid_dup = revision_snapshot(&db, &c, &[("only".to_string(), "v".to_string())], 1, "重复")
            .await
            .expect("去重快照");
        assert_eq!(rid_dup, rid1, "内容相同应去重");
        assert_eq!(revisions_count(&db, id).await.expect("计数"), 1);

        let mut c2 = c.clone();
        c2.title = "标题2".into();
        c2.text = "第二版".into();
        let rid2 = revision_snapshot(&db, &c2, &[], 1, "第二次").await.expect("快照2");
        assert!(rid2 > rid1);
        let list = revisions_for_content(&db, id, 10).await.expect("列表");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, rid2, "新的在前");
        assert_eq!(list[1].title, "标题");
        let one = revision_by_id(&db, id, rid1).await.expect("读取").expect("存在");
        assert_eq!(one.title_raw, "标题");
        assert_eq!(fields_from_json(&one.fields_json)[0], ("only".to_string(), "v".to_string()));
        assert!(revision_by_id(&db, id + 1, rid1).await.expect("错 cid").is_none());
        assert!(revision_delete(&db, id, rid1).await.expect("删除修订"));
        assert!(!revision_delete(&db, id, rid1).await.expect("重复删除"));

        // 超过 REVISION_KEEP 时只保留最新的
        for i in 0..(REVISION_KEEP + 5) {
            let mut cx = c.clone();
            cx.text = format!("v{i}");
            revision_snapshot(&db, &cx, &[], 1, "").await.expect("批量快照");
        }
        assert_eq!(revisions_count(&db, id).await.expect("裁剪后计数"), REVISION_KEEP);

        // 删除内容级联清理字段与修订
        content_delete(&db, id).await.expect("删除内容");
        assert_eq!(fields_for_content(&db, id).await.expect("字段").len(), 0);
        assert_eq!(revisions_count(&db, id).await.expect("修订"), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn kv_incr_is_atomic_under_concurrency() {
        let (dir, db) = seed_db("kvincr").await;
        // 缺失键从 0 起；非整数旧值按 0 计；负数也能自增
        assert_eq!(kv_incr(&db, "p", "hits", 1).await.expect("首次自增"), 1);
        kv_set(&db, "p", "bad", "abc", 0).await.expect("写非整数");
        assert_eq!(kv_incr(&db, "p", "bad", 2).await.expect("非整数按 0"), 2);
        assert_eq!(kv_incr(&db, "p", "hits", -3).await.expect("负增量"), -2);
        // 50 个并发自增，结果必须恰好等于 50（不丢计数）
        let mut tasks = Vec::new();
        for _ in 0..50 {
            let db2 = db.clone();
            tasks.push(tokio::spawn(async move {
                kv_incr(&db2, "p", "concurrent", 1).await.expect("并发自增")
            }));
        }
        let mut last_vals = Vec::new();
        for t in tasks {
            last_vals.push(t.await.expect("join"));
        }
        last_vals.sort_unstable();
        assert_eq!(last_vals, (1..=50).collect::<Vec<i64>>());
        assert_eq!(kv_get(&db, "p", "concurrent").await.expect("读回").as_deref(), Some("50"));
        // 不同插件 id 的计数互不影响
        assert_eq!(kv_incr(&db, "q", "concurrent", 5).await.expect("其它插件"), 5);
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ================= schema 7：Hugo 借鉴能力（引用 / 别名 / 依赖 / 翻译 / 相关 / 分节搜索 / 附件） =================

/// 内容翻译关联：同 `translation_key` 的其他已发布内容。
pub async fn translations_for(db: &Db, key: &str, exclude_id: i64) -> Result<Vec<Content>> {
    if key.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, Content>(
        "SELECT * FROM contents WHERE translation_key = ? AND status = 'publish' AND id <> ? ORDER BY lang ASC, id ASC",
    )
    .bind(key)
    .bind(exclude_id)
    .fetch_all(&db.pool)
    .await?)
}

/// 内部引用依赖：整体替换某篇内容的 `content_links`。
pub async fn links_replace(db: &Db, src_id: i64, links: &[(i64, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_links WHERE src_id = ?").bind(src_id).execute(&mut *tx).await?;
    let mut seen: std::collections::HashSet<(i64, String)> = std::collections::HashSet::new();
    for (dst, raw) in links {
        if !seen.insert((*dst, raw.clone())) {
            continue;
        }
        sqlx::query("INSERT OR IGNORE INTO content_links(src_id, dst_id, raw) VALUES(?,?,?)")
            .bind(src_id)
            .bind(dst)
            .bind(raw)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 引用了某目标内容（或已不存在目标）的源内容 id 列表（用于链接变更后的重渲染）。
pub async fn links_sources_for(db: &Db, dst_id: i64) -> Result<Vec<i64>> {
    let rows = sqlx::query("SELECT DISTINCT src_id FROM content_links WHERE dst_id = ?")
        .bind(dst_id)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<i64, _>("src_id").ok()).collect())
}

/// 内容级别名/旧链接：整体替换（保存表单时提交完整列表）。
pub async fn redirects_replace(db: &Db, content_id: i64, paths: &[String]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_redirects WHERE content_id = ?")
        .bind(content_id)
        .execute(&mut *tx)
        .await?;
    for p in paths {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        // 已被其他内容占用为别名的路径跳过（同一路径只保留最先登记者）
        sqlx::query(
            "INSERT INTO content_redirects(old_path, content_id, created_at) VALUES(?,?,?) ON CONFLICT(old_path) DO UPDATE SET content_id = excluded.content_id",
        )
        .bind(p)
        .bind(content_id)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 登记一条别名（旧链接自动登记 / 后台手填）。若路径被另一条内容占用则覆盖为目标（最新内容优先）。
pub async fn redirect_add(db: &Db, old_path: &str, content_id: i64) -> Result<()> {
    let old_path = old_path.trim();
    if old_path.is_empty() {
        return Ok(());
    }
    let _g = db.write().await;
    sqlx::query(
        "INSERT INTO content_redirects(old_path, content_id, created_at) VALUES(?,?,?) ON CONFLICT(old_path) DO UPDATE SET content_id = excluded.content_id, created_at = excluded.created_at",
    )
    .bind(old_path)
    .bind(content_id)
    .bind(now())
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn redirects_for_content(db: &Db, content_id: i64) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT old_path FROM content_redirects WHERE content_id = ? ORDER BY old_path ASC")
        .bind(content_id)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<String, _>("old_path").ok()).collect())
}

pub async fn redirect_lookup(db: &Db, path: &str) -> Result<Option<i64>> {
    let row = sqlx::query("SELECT content_id FROM content_redirects WHERE old_path = ?")
        .bind(path)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row.and_then(|r| r.try_get::<i64, _>("content_id").ok()))
}

pub async fn redirects_all(db: &Db) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query("SELECT old_path, content_id FROM content_redirects ORDER BY old_path ASC")
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some((r.try_get::<String, _>("old_path").ok()?, r.try_get::<i64, _>("content_id").ok()?))
        })
        .collect())
}

// ---------- 页面依赖（增量重建） ----------

/// 全量重建结束后整体替换依赖表：`(page_path, dep_kind, dep_key, dep_hash)`。
pub async fn page_deps_replace_all(db: &Db, rows: &[(String, String, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM page_deps").execute(&mut *tx).await?;
    let mut seen: std::collections::HashSet<(String, String, String)> = std::collections::HashSet::new();
    for (path, kind, key, hash) in rows {
        if !seen.insert((path.clone(), kind.clone(), key.clone())) {
            continue;
        }
        sqlx::query("INSERT INTO page_deps(page_path, dep_kind, dep_key, dep_hash) VALUES(?,?,?,?)")
            .bind(path)
            .bind(kind)
            .bind(key)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 依赖了 `(kind, key)` 的静态页路径列表。
pub async fn page_deps_pages_for(db: &Db, kind: &str, key: &str) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT DISTINCT page_path FROM page_deps WHERE dep_kind = ? AND dep_key = ?")
        .bind(kind)
        .bind(key)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows.iter().filter_map(|r| r.try_get::<String, _>("page_path").ok()).collect())
}

pub async fn page_deps_entries(db: &Db, kind: &str, key: &str) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query("SELECT page_path, dep_hash FROM page_deps WHERE dep_kind = ? AND dep_key = ?")
        .bind(kind)
        .bind(key)
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<String, _>("page_path").ok()?, r.try_get::<String, _>("dep_hash").ok()?)))
        .collect())
}

pub async fn page_deps_replace_pages(db: &Db, pages: &[String], rows: &[(String, String, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    for pg in pages {
        sqlx::query("DELETE FROM page_deps WHERE page_path = ?").bind(pg).execute(&mut *tx).await?;
    }
    for (pg, kind, key, hash) in rows {
        sqlx::query("INSERT OR REPLACE INTO page_deps(page_path, dep_kind, dep_key, dep_hash) VALUES(?,?,?,?)")
            .bind(pg)
            .bind(kind)
            .bind(key)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn page_deps_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM page_deps").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c").unwrap_or(0))
}

// ---------- 相关内容 ----------

pub async fn related_replace(db: &Db, src_id: i64, pairs: &[(i64, f64)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_related WHERE src_id = ?").bind(src_id).execute(&mut *tx).await?;
    for (dst, score) in pairs {
        if *dst == src_id {
            continue;
        }
        sqlx::query("INSERT OR REPLACE INTO content_related(src_id, dst_id, score) VALUES(?,?,?)")
            .bind(src_id)
            .bind(dst)
            .bind(score)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 读取相关内容（仅返回仍为已发布状态的目标）。
pub async fn related_for(db: &Db, src_id: i64, limit: i64) -> Result<Vec<(i64, f64)>> {
    let rows = sqlx::query(
        "SELECT r.dst_id AS dst_id, r.score AS score FROM content_related r JOIN contents c ON c.id = r.dst_id \
         WHERE r.src_id = ? AND c.status = 'publish' ORDER BY r.score DESC, r.dst_id DESC LIMIT ?",
    )
    .bind(src_id)
    .bind(limit.clamp(1, 50))
    .fetch_all(&db.pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<i64, _>("dst_id").ok()?, r.try_get::<f64, _>("score").ok()?)))
        .collect())
}

pub async fn related_delete_dst(db: &Db, dst_id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("DELETE FROM content_related WHERE dst_id = ?").bind(dst_id).execute(&db.pool).await?;
    Ok(())
}

// ---------- 正文分节 ----------

/// 整体替换某篇内容的分节（`(anchor, level, heading, body)`）。
pub async fn sections_replace(db: &Db, cid: i64, secs: &[(String, i64, String, String)]) -> Result<()> {
    let _g = db.write().await;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM content_sections WHERE cid = ?").bind(cid).execute(&mut *tx).await?;
    for (anchor, level, heading, body) in secs {
        sqlx::query("INSERT INTO content_sections(cid, anchor, level, heading, body) VALUES(?,?,?,?,?)")
            .bind(cid)
            .bind(anchor)
            .bind(level)
            .bind(heading)
            .bind(body)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn sections_count(db: &Db) -> Result<i64> {
    let r = sqlx::query("SELECT COUNT(*) AS c FROM content_sections").fetch_one(&db.pool).await?;
    Ok(r.try_get::<i64, _>("c").unwrap_or(0))
}

/// 已发布内容 id 列表（用于低成本补齐分节）。
pub async fn published_ids(db: &Db) -> Result<Vec<(i64, String)>> {
    let rows = sqlx::query("SELECT id, html FROM contents WHERE status = 'publish' ORDER BY id ASC")
        .fetch_all(&db.pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.try_get::<i64, _>("id").ok()?, r.try_get::<String, _>("html").ok()?)))
        .collect())
}

// ---------- 媒体归属（附件） ----------

pub async fn media_set_owner(db: &Db, media_id: i64, content_id: i64) -> Result<()> {
    let _g = db.write().await;
    sqlx::query("UPDATE media SET owner_content_id = ? WHERE id = ?")
        .bind(content_id.max(0))
        .bind(media_id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn media_by_owner(db: &Db, content_id: i64) -> Result<Vec<Media>> {
    if content_id <= 0 {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, Media>(
        "SELECT * FROM media WHERE owner_content_id = ? ORDER BY id ASC",
    )
    .bind(content_id)
    .fetch_all(&db.pool)
    .await?)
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

#[cfg(test)]
mod audit6_tests {
    use super::*;

    // 审计 #6：LIKE 转义——q 里的 %/_/\ 按字面匹配，不再当通配符放大结果集；
    // totp_claim_step 同验证码二次提交被拒（last_step 原子更新逻辑直测）。
    #[tokio::test]
    async fn audit6_like_escape_and_totp_claim() {
        assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
        // 与 mod tests 的 seed_db 同口径（本测试模块在文件末尾，无法直接复用其私有 helper）。
        let dir = std::env::temp_dir().join(format!(
            "pagella-core-audit6-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        assert_eq!(db.migrate().await.expect("迁移"), crate::version::SCHEMA_VERSION);
        sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
            .execute(&db.pool)
            .await
            .expect("插入测试用户");
        let mk = |slug: &str, title: &str, text: &str| ContentInput {
            title: title.into(),
            title_raw: title.into(),
            slug: slug.into(),
            r#type: "post".into(),
            status: "draft".into(),
            author_id: 1,
            created_at: 1,
            modified_at: 1,
            text: text.into(),
            html: String::new(),
            html_hash: "h".into(),
            excerpt: String::new(),
            allow_comment: 0,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
            lang: String::new(),
            translation_key: String::new(),
        };
        content_create(&db, &mk("p1", "100% 覆盖率", "正文")).await.expect("建文1");
        content_create(&db, &mk("p2", "普通标题", "正文")).await.expect("建文2");
        // 字面 % 搜索只命中 p1（未转义时会命中全部）
        let (rows, total) = admin_list_contents(&db, "post", None, Some("%"), 10, 0).await.expect("列表");
        assert_eq!(total, 1, "字面 % 应只命中含 % 的标题");
        assert_eq!(rows[0].slug, "p1");
        let (_, total2) = admin_list_contents(&db, "post", None, Some("_"), 10, 0).await.expect("列表_");
        assert_eq!(total2, 0, "字面 _ 不应命中任意单字符标题");
        let (_, total3) = admin_list_contents(&db, "post", None, Some("普通"), 10, 0).await.expect("列表普通");
        assert_eq!(total3, 1);

        // 评论搜索同样转义
        comment_insert(&db, &CommentInput {
            cid: 1,
            parent_id: 0,
            author_id: 0,
            author: "a%b".into(),
            mail: String::new(),
            url: String::new(),
            ip_prefix: "0.0.0".into(),
            agent: String::new(),
            text: "x".into(),
            status: "approved".into(),
        })
        .await
        .expect("评论");
        let (_, ctotal) = comments_admin(&db, None, None, Some("%"), 10, 0).await.expect("评论列表");
        assert_eq!(ctotal, 1, "评论字面 % 只命中字面行");

        // TOTP 防重放：同一 step 认领一次成功、再认领（含更旧步）失败；启停清零后可再认领。
        assert!(totp_claim_step(&db, 1, 100).await.expect("认领1"));
        assert!(!totp_claim_step(&db, 1, 100).await.expect("认领1重"), "同 step 二次提交应判重放");
        assert!(!totp_claim_step(&db, 1, 99).await.expect("认领旧"), "更旧 step 应拒绝");
        assert!(totp_claim_step(&db, 1, 101).await.expect("认领新"));
        user_set_totp(&db, 1, "JBSWY3DPEHPK3PXP", true).await.expect("启用清零");
        let u = user_by_id(&db, 1).await.expect("读用户").expect("存在");
        assert_eq!(u.totp_last_step, 0, "启停应清零 last_step");
        assert!(totp_claim_step(&db, 1, 100).await.expect("清零后可再认领"));
        set_user_totp_enabled(&db, 1, false).await.expect("停用清零");
        let u2 = user_by_id(&db, 1).await.expect("读用户2").expect("存在");
        assert_eq!(u2.totp_last_step, 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
