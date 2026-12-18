-- schema 6：扩展模型（自定义内容类型 / 自定义分类法 / 定时发布 / 置顶 / 实体元数据 / 插件任务 / 媒体元数据）
-- 由 db.rs 在关闭 foreign_keys 的专用连接上执行（重建 contents 与 metas 需先摘掉 CHECK 约束，不能触发级联删除）。

-- 1) contents 重建：type 不再限定 post/page；status 增加 scheduled；新增 sticky（置顶）。
CREATE TABLE contents_new (
  id            INTEGER PRIMARY KEY,
  title         TEXT    NOT NULL DEFAULT '',
  title_raw     TEXT    NOT NULL DEFAULT '',
  slug          TEXT    NOT NULL,
  type          TEXT    NOT NULL,
  status        TEXT    NOT NULL CHECK(status IN ('publish','draft','hidden','waiting','scheduled')),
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
  cover_media_id INTEGER,
  url_path      TEXT    NOT NULL DEFAULT '',
  sticky        INTEGER NOT NULL DEFAULT 0
);
INSERT INTO contents_new (id, title, title_raw, slug, type, status, author_id, created_at, modified_at,
  text, html, html_hash, excerpt, comments_num, views, allow_comment, password, template, sort_order,
  cover_media_id, url_path, sticky)
SELECT id, title, title_raw, slug, type, status, author_id, created_at, modified_at,
  text, html, html_hash, excerpt, comments_num, views, allow_comment, password, template, sort_order,
  cover_media_id, url_path, 0
FROM contents;
DROP TABLE contents;
ALTER TABLE contents_new RENAME TO contents;
CREATE UNIQUE INDEX uq_contents_slug ON contents(type, slug);
CREATE INDEX idx_contents_pub ON contents(status, type, created_at DESC, id DESC);
CREATE INDEX idx_contents_author ON contents(author_id, created_at DESC);
CREATE INDEX idx_contents_sticky ON contents(status, type, sticky DESC, created_at DESC, id DESC);
CREATE UNIQUE INDEX uq_contents_url_path ON contents(url_path) WHERE url_path <> '';
CREATE TRIGGER trg_contents_ai AFTER INSERT ON contents BEGIN
  INSERT INTO post_fts(rowid, title, text) VALUES (new.id, new.title, new.text);
END;
CREATE TRIGGER trg_contents_au AFTER UPDATE OF title, text ON contents BEGIN
  UPDATE post_fts SET title = new.title, text = new.text WHERE rowid = new.id;
END;
CREATE TRIGGER trg_contents_ad AFTER DELETE ON contents BEGIN
  DELETE FROM post_fts WHERE rowid = old.id;
END;

-- 2) metas 重建：type 不再限定 category/tag（支持插件注册的自定义分类法）。
CREATE TABLE metas_new (
  id          INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  slug        TEXT    NOT NULL,
  type        TEXT    NOT NULL,
  description TEXT    NOT NULL DEFAULT '',
  count       INTEGER NOT NULL DEFAULT 0,
  sort_order  INTEGER NOT NULL DEFAULT 0,
  parent_id   INTEGER NOT NULL DEFAULT 0
);
INSERT INTO metas_new (id, name, slug, type, description, count, sort_order, parent_id)
SELECT id, name, slug, type, description, count, sort_order, parent_id FROM metas;
DROP TABLE metas;
ALTER TABLE metas_new RENAME TO metas;
CREATE UNIQUE INDEX uq_metas ON metas(type, slug);
CREATE INDEX idx_metas_parent ON metas(type, parent_id);

-- 3) 实体元数据：术语（term）/ 用户（user）/ 评论（comment）的键值对（插件与 API 共用）。
CREATE TABLE entity_meta (
  kind     TEXT NOT NULL CHECK(kind IN ('term','user','comment')),
  owner_id INTEGER NOT NULL,
  name     TEXT NOT NULL,
  value    TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (kind, owner_id, name)
) WITHOUT ROWID;

-- 4) 插件任务：自定义间隔定时任务（interval_sec > 0）与单次任务（interval_sec = 0，执行后删除）。
CREATE TABLE plugin_tasks (
  plugin_id    TEXT    NOT NULL,
  name         TEXT    NOT NULL,
  due_at       INTEGER NOT NULL,
  interval_sec INTEGER NOT NULL DEFAULT 0,
  payload      TEXT    NOT NULL DEFAULT '',
  created_at   INTEGER NOT NULL,
  PRIMARY KEY (plugin_id, name)
) WITHOUT ROWID;
CREATE INDEX idx_plugin_tasks_due ON plugin_tasks(due_at);

-- 5) 媒体元数据：标题 / 替代文本 / 说明。
ALTER TABLE media ADD COLUMN title TEXT NOT NULL DEFAULT '';
ALTER TABLE media ADD COLUMN alt TEXT NOT NULL DEFAULT '';
ALTER TABLE media ADD COLUMN caption TEXT NOT NULL DEFAULT '';

PRAGMA user_version = 6;
