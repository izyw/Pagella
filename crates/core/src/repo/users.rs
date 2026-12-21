use crate::db::Db;
use crate::models::*;
use crate::util::now;
use anyhow::Result;
use sqlx::Row;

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
