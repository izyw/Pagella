-- schema 5：自定义字段（content_fields）+ 修订版本（content_revisions）
-- 两表都随 contents 级联删除（连接已开启 PRAGMA foreign_keys=ON）。

-- 自定义字段：每篇内容一组 名称 → 值（键值对，按名称排序读出）。
CREATE TABLE content_fields (
  cid INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  value TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (cid, name)
) WITHOUT ROWID;

-- 按字段名反查（按自定义字段筛选内容的扩展点）。
CREATE INDEX idx_fields_name ON content_fields(name);

-- 修订版本：每次保存更新前把旧版本快照存进来（当前版本始终在 contents 里）。
-- fields_json 为当时的自定义字段快照（JSON 对象），回滚时一并还原。
CREATE TABLE content_revisions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  cid INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
  title TEXT NOT NULL,
  title_raw TEXT NOT NULL DEFAULT '',
  slug TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'draft',
  text TEXT NOT NULL DEFAULT '',
  excerpt TEXT NOT NULL DEFAULT '',
  template TEXT NOT NULL DEFAULT '',
  url_path TEXT NOT NULL DEFAULT '',
  fields_json TEXT NOT NULL DEFAULT '{}',
  note TEXT NOT NULL DEFAULT '',
  editor_id INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);

CREATE INDEX idx_revisions_cid ON content_revisions(cid, id DESC);

PRAGMA user_version = 5;
