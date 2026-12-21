-- 0011：站内搜索词统计。搜索页走到服务端渲染时累计（缓存命中/静态页不重复计），
-- 后台仪表盘据此显示「搜索热词 Top 10」；空词与超过 64 字符的词不记录。
CREATE TABLE IF NOT EXISTS search_stats (
    query TEXT PRIMARY KEY,
    hits INTEGER NOT NULL DEFAULT 0,
    last_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_search_stats_hits ON search_stats(hits DESC);

PRAGMA user_version = 11;
