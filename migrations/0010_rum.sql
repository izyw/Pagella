-- 0010：真实用户性能监测（RUM）样本。一行 = 一次页面浏览在 pagehide 时上报的
-- Navigation Timing 分阶段耗时（毫秒，相对 navigationStart 的整数毫秒）。
CREATE TABLE IF NOT EXISTS rum_samples (
    id INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    path TEXT NOT NULL,
    nav_type INTEGER NOT NULL DEFAULT 0,
    ttfb INTEGER,
    fcp INTEGER,
    dcl INTEGER,
    load_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_rum_samples_created ON rum_samples(created_at);

PRAGMA user_version = 10;
