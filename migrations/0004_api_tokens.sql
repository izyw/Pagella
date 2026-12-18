-- schema v4：应用令牌（JSON API 认证；只存 sha256 哈希，明文只在创建时显示一次）。
-- expires_at = 0 表示永不过期；last_used_at 每次认证成功时按 60 秒节流更新。
CREATE TABLE api_tokens (
  id           INTEGER PRIMARY KEY,
  user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name         TEXT    NOT NULL DEFAULT '',
  token_hash   TEXT    NOT NULL UNIQUE,
  prefix       TEXT    NOT NULL DEFAULT '',
  created_at   INTEGER NOT NULL,
  last_used_at INTEGER NOT NULL DEFAULT 0,
  expires_at   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_api_tokens_user ON api_tokens(user_id);

PRAGMA user_version = 4;
