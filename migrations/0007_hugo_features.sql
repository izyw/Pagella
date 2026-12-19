-- schema 7：Hugo 借鉴能力（短代码/渲染钩子/内部引用/别名/依赖跟踪/翻译关联/相关内容/分节搜索/附件归属）
-- 全部为新增表与新增列，不改动既有行语义。

-- 1) 内容翻译元数据
ALTER TABLE contents ADD COLUMN lang TEXT NOT NULL DEFAULT '';
ALTER TABLE contents ADD COLUMN translation_key TEXT NOT NULL DEFAULT '';
CREATE INDEX idx_contents_trkey ON contents(translation_key);

-- 2) 媒体归属（文章附件）
ALTER TABLE media ADD COLUMN owner_content_id INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_media_owner ON media(owner_content_id);

-- 3) 内部引用（ref: / {{< ref >}}）源 → 目标
CREATE TABLE content_links (
  src_id INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  dst_id INTEGER NOT NULL,
  raw    TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (src_id, dst_id, raw)
) WITHOUT ROWID;
CREATE INDEX idx_links_dst ON content_links(dst_id);

-- 4) 任意别名 / 旧链接 301
CREATE TABLE content_redirects (
  old_path   TEXT PRIMARY KEY,
  content_id INTEGER NOT NULL,
  created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX idx_redirects_cid ON content_redirects(content_id);

-- 5) 页面依赖（模板/设置/菜单/小工具/data/i18n）→ 增量重建
CREATE TABLE page_deps (
  page_path TEXT NOT NULL,
  dep_kind  TEXT NOT NULL,
  dep_key   TEXT NOT NULL,
  dep_hash  TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (page_path, dep_kind, dep_key)
) WITHOUT ROWID;
CREATE INDEX idx_deps_lookup ON page_deps(dep_kind, dep_key);

-- 6) 相关内容（保存时打分写入）
CREATE TABLE content_related (
  src_id INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  dst_id INTEGER NOT NULL,
  score  REAL NOT NULL DEFAULT 0,
  PRIMARY KEY (src_id, dst_id)
) WITHOUT ROWID;
CREATE INDEX idx_related_dst ON content_related(dst_id);

-- 7) 正文分节（按 h2/h3 切片）与分节全文索引（trigram，支持片段定位）
CREATE TABLE content_sections (
  id      INTEGER PRIMARY KEY AUTOINCREMENT,
  cid     INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  anchor  TEXT NOT NULL DEFAULT '',
  level   INTEGER NOT NULL DEFAULT 2,
  heading TEXT NOT NULL DEFAULT '',
  body    TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_sections_cid ON content_sections(cid, id);
CREATE VIRTUAL TABLE section_fts USING fts5(anchor, heading, body, content='content_sections', content_rowid='id', tokenize='trigram');
CREATE TRIGGER trg_sections_ai AFTER INSERT ON content_sections BEGIN
  INSERT INTO section_fts(rowid, anchor, heading, body) VALUES (new.id, new.anchor, new.heading, new.body);
END;
CREATE TRIGGER trg_sections_ad AFTER DELETE ON content_sections BEGIN
  INSERT INTO section_fts(section_fts, rowid, anchor, heading, body) VALUES ('delete', old.id, old.anchor, old.heading, old.body);
END;
CREATE TRIGGER trg_sections_au AFTER UPDATE ON content_sections BEGIN
  INSERT INTO section_fts(section_fts, rowid, anchor, heading, body) VALUES ('delete', old.id, old.anchor, old.heading, old.body);
  INSERT INTO section_fts(rowid, anchor, heading, body) VALUES (new.id, new.anchor, new.heading, new.body);
END;

-- 8) 重建 post_fts：增加 excerpt 列用于字段权重（标题 5 / 摘要 2 / 正文 1）
DROP TRIGGER IF EXISTS trg_contents_ai;
DROP TRIGGER IF EXISTS trg_contents_au;
DROP TRIGGER IF EXISTS trg_contents_ad;
DROP TABLE IF EXISTS post_fts;
CREATE VIRTUAL TABLE post_fts USING fts5(title, excerpt, text, tokenize='trigram');
INSERT INTO post_fts(rowid, title, excerpt, text) SELECT id, title, excerpt, text FROM contents;
CREATE TRIGGER trg_contents_ai AFTER INSERT ON contents BEGIN
  INSERT INTO post_fts(rowid, title, excerpt, text) VALUES (new.id, new.title, new.excerpt, new.text);
END;
CREATE TRIGGER trg_contents_au AFTER UPDATE OF title, excerpt, text ON contents BEGIN
  UPDATE post_fts SET title = new.title, excerpt = new.excerpt, text = new.text WHERE rowid = new.id;
END;
CREATE TRIGGER trg_contents_ad AFTER DELETE ON contents BEGIN
  DELETE FROM post_fts WHERE rowid = old.id;
END;

PRAGMA user_version = 7;
