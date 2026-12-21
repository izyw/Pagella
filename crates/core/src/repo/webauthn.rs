use crate::db::Db;
use crate::util::now;
use anyhow::Result;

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
