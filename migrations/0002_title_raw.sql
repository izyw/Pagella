-- schema v2：contents 增加 title_raw（filter.title 的原始输入）。
-- 写路径过滤器（filter.title/content/excerpt）在插件启停或设置变化后按当前插件链重放；
-- title 列存过滤后的结果（前台显示/搜索用），title_raw 存作者原始输入，重放始终以 title_raw 为输入，避免二次过滤叠加。
ALTER TABLE contents ADD COLUMN title_raw TEXT NOT NULL DEFAULT '';
UPDATE contents SET title_raw = title WHERE title_raw = '';

PRAGMA user_version = 2;
