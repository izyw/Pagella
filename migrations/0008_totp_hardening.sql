-- schema 8：TOTP 防重放（审计 #6）
-- users 新增 totp_last_step：最近一次成功验证命中的时间步（30 秒步进计数器）。
-- 两步登录成功时原子 UPDATE ... WHERE totp_last_step < ?，命中 0 行即判重放拒绝。
-- 既有用户默认 0（从未验证过），下一次成功登录会把 last_step 抬到当前步。
-- totp_secret 的加密存储（v1: 前缀）不需要改表结构：明文/密文同列共存，靠前缀区分，
-- 登录验证成功时惰性升级旧明文（见 crates/core/src/util.rs 的 totp_secret_encrypt/decrypt）。
ALTER TABLE users ADD COLUMN totp_last_step INTEGER NOT NULL DEFAULT 0;

PRAGMA user_version = 8;
