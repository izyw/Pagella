-- schema v3：contents 增加 url_path（单篇自定义链接；空串表示按站点永久链接模板自动生成）。
ALTER TABLE contents ADD COLUMN url_path TEXT NOT NULL DEFAULT '';
CREATE UNIQUE INDEX IF NOT EXISTS uq_contents_url_path ON contents(url_path) WHERE url_path <> '';

PRAGMA user_version = 3;
