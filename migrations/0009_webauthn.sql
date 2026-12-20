-- schema 9：WebAuthn / 通行密钥凭据（0.9.9）
-- 每行是一枚已注册的身份验证器凭据（YubiKey / 平台认证器 / 同步通行密钥）。
-- cred_json 存 webauthn-rs 的 Passkey 序列化（含公钥、计数器、备份状态）；
-- cred_id 存凭据 ID 的 hex（供唯一约束与登录时按 ID 定位），与 cred_json 内的 cred_id 一致。
-- 删除用户时外键级联删除其全部凭据。
CREATE TABLE webauthn_credentials (
  id          INTEGER PRIMARY KEY,
  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  cred_id     TEXT    NOT NULL UNIQUE,
  cred_json   TEXT    NOT NULL,
  transports  TEXT    NOT NULL DEFAULT '',
  label       TEXT    NOT NULL DEFAULT '',
  created_at  INTEGER NOT NULL,
  last_used_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_webauthn_user ON webauthn_credentials(user_id);

PRAGMA user_version = 9;
