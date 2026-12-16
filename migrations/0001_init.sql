-- Pagella schema 1（v11 §7.2 DDL 原样实现；时间字段全部为 UTC Unix 秒，带 `_at` 后缀）
CREATE TABLE users (
  id            INTEGER PRIMARY KEY,
  name          TEXT    NOT NULL UNIQUE,
  slug          TEXT    NOT NULL UNIQUE,
  mail          TEXT    NOT NULL UNIQUE,
  password_hash TEXT    NOT NULL,
  url           TEXT    NOT NULL DEFAULT '',
  screen_name   TEXT    NOT NULL DEFAULT '',
  role          TEXT    NOT NULL CHECK(role IN ('admin','editor','author','visitor')),
  timezone      TEXT    NOT NULL DEFAULT 'Asia/Shanghai',
  totp_secret   TEXT    NOT NULL DEFAULT '',
  totp_enabled  INTEGER NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL,
  activated     INTEGER NOT NULL DEFAULT 0,
  logged_at     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_users_role ON users(role);

CREATE TABLE user_recovery_codes (
  id        INTEGER PRIMARY KEY,
  user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  code_hash TEXT    NOT NULL,
  used_at   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_recovery_user ON user_recovery_codes(user_id);

CREATE TABLE contents (
  id            INTEGER PRIMARY KEY,
  title         TEXT    NOT NULL DEFAULT '',
  slug          TEXT    NOT NULL,
  type          TEXT    NOT NULL CHECK(type IN ('post','page')),
  status        TEXT    NOT NULL CHECK(status IN ('publish','draft','hidden','waiting')),
  author_id     INTEGER NOT NULL REFERENCES users(id),
  created_at    INTEGER NOT NULL,
  modified_at   INTEGER NOT NULL,
  text          TEXT    NOT NULL DEFAULT '',
  html          TEXT    NOT NULL DEFAULT '',
  html_hash     TEXT    NOT NULL DEFAULT '',
  excerpt       TEXT    NOT NULL DEFAULT '',
  comments_num  INTEGER NOT NULL DEFAULT 0,
  views         INTEGER NOT NULL DEFAULT 0,
  allow_comment INTEGER NOT NULL DEFAULT 1,
  password      TEXT    NOT NULL DEFAULT '',
  template      TEXT    NOT NULL DEFAULT '',
  sort_order    INTEGER NOT NULL DEFAULT 0,
  cover_media_id INTEGER
);
CREATE UNIQUE INDEX uq_contents_slug ON contents(type, slug);
CREATE INDEX idx_contents_pub ON contents(status, type, created_at DESC, id DESC);
CREATE INDEX idx_contents_author ON contents(author_id, created_at DESC);

CREATE TABLE metas (
  id          INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  slug        TEXT    NOT NULL,
  type        TEXT    NOT NULL CHECK(type IN ('category','tag')),
  description TEXT    NOT NULL DEFAULT '',
  count       INTEGER NOT NULL DEFAULT 0,
  sort_order  INTEGER NOT NULL DEFAULT 0,
  parent_id   INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX uq_metas ON metas(type, slug);

CREATE TABLE relationships (
  cid INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  mid INTEGER NOT NULL REFERENCES metas(id)    ON DELETE CASCADE,
  PRIMARY KEY (cid, mid)
) WITHOUT ROWID;
CREATE INDEX idx_rel_mid ON relationships(mid);

CREATE TABLE comments (
  id         INTEGER PRIMARY KEY,
  cid        INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  parent_id  INTEGER NOT NULL DEFAULT 0,
  author_id  INTEGER NOT NULL DEFAULT 0,
  author     TEXT    NOT NULL DEFAULT '',
  mail       TEXT    NOT NULL DEFAULT '',
  url        TEXT    NOT NULL DEFAULT '',
  ip_prefix  TEXT    NOT NULL DEFAULT '',
  agent      TEXT    NOT NULL DEFAULT '',
  text       TEXT    NOT NULL,
  status     TEXT    NOT NULL CHECK(status IN ('approved','waiting','spam')),
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_comments_cid    ON comments(cid, status, created_at);
CREATE INDEX idx_comments_recent ON comments(status, created_at DESC);

CREATE TABLE media (
  id         INTEGER PRIMARY KEY,
  path       TEXT    NOT NULL UNIQUE,
  mime       TEXT    NOT NULL,
  width      INTEGER NOT NULL DEFAULT 0,
  height     INTEGER NOT NULL DEFAULT 0,
  bytes      INTEGER NOT NULL DEFAULT 0,
  variants   TEXT    NOT NULL DEFAULT '[]',
  created_at INTEGER NOT NULL,
  author_id  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE options (
  name  TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE sessions (
  id           TEXT PRIMARY KEY,
  user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  ip_prefix    TEXT    NOT NULL DEFAULT '',
  ua           TEXT    NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX idx_sessions_exp  ON sessions(expires_at);
CREATE INDEX idx_sessions_user ON sessions(user_id);

CREATE TABLE audit_log (
  id         INTEGER PRIMARY KEY,
  created_at INTEGER NOT NULL,
  user_id    INTEGER NOT NULL DEFAULT 0,
  action     TEXT    NOT NULL,
  target     TEXT    NOT NULL DEFAULT '',
  ip_prefix  TEXT    NOT NULL DEFAULT '',
  detail     TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX idx_audit_time ON audit_log(created_at DESC);

CREATE TABLE plugin_kv (
  plugin_id  TEXT    NOT NULL,
  key        TEXT    NOT NULL,
  value      TEXT    NOT NULL,
  expires_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (plugin_id, key)
) WITHOUT ROWID;

CREATE VIRTUAL TABLE post_fts USING fts5(title, text, tokenize='trigram');

CREATE TRIGGER trg_contents_ai AFTER INSERT ON contents BEGIN
  INSERT INTO post_fts(rowid, title, text) VALUES (new.id, new.title, new.text);
END;
CREATE TRIGGER trg_contents_au AFTER UPDATE OF title, text ON contents BEGIN
  UPDATE post_fts SET title = new.title, text = new.text WHERE rowid = new.id;
END;
CREATE TRIGGER trg_contents_ad AFTER DELETE ON contents BEGIN
  DELETE FROM post_fts WHERE rowid = old.id;
END;

PRAGMA user_version = 1;
