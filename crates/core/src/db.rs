//! 数据库连接（§7.1 连接参数顺序固定）、迁移、FTS5 启动断言、备份（VACUUM INTO）。

use crate::version::SCHEMA_VERSION;
use anyhow::{bail, Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct Db {
    pub pool: SqlitePool,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    /// 单写锁等待上限（毫秒，已折算 `max(busy, write_lock, 30s)`）；`Db::connect[_with]` 写入。
    write_timeout_ms: u64,
}

impl Db {
    /// 连接（旧签名保留，审计 #5 前的全部调用点不变）：写锁上限取 `max(busy_timeout_ms, 30s)`。
    pub async fn connect(path: &Path, busy_timeout_ms: u64) -> Result<Db> {
        Self::connect_with(path, busy_timeout_ms, 0).await
    }

    /// 连接并指定单写锁等待上限（毫秒，0 = 不指定）：生效上限取
    /// `max(busy_timeout_ms, write_lock_timeout_ms, 30s)`。Web 进程启动时传入
    /// `config.database.write_lock_timeout_ms`；CLI 一次性命令走 [`Db::connect`] 即可。
    pub async fn connect_with(path: &Path, busy_timeout_ms: u64, write_lock_timeout_ms: u64) -> Result<Db> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| format!("创建数据目录失败：{}", parent.display()))?;
            }
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(busy_timeout_ms))
            .foreign_keys(true)
            .pragma("mmap_size", "67108864")
            .pragma("temp_store", "FILE")
            .pragma("cache_size", "-4000")
            .pragma("wal_autocheckpoint", "1000")
            .pragma("journal_size_limit", "67108864");
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(opts)
            .await
            .with_context(|| format!("打开数据库失败：{}", path.display()))?;
        Ok(Db {
            pool,
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            write_timeout_ms: busy_timeout_ms.max(write_lock_timeout_ms).max(30_000),
        })
    }

    /// 单写通道：写事务先拿它再 `BEGIN IMMEDIATE`（读走 WAL 并发）。
    ///
    /// 保持旧签名（审计 #5）：全仓约 84 处 `self.write().await` 不改调用点——
    /// 把签名改成 `Result` 的波及面过大（repo.rs 数百处），且超时不可能 panic
    /// （unwind 后 spawn 的任务会死）。改为：先 `timeout(上限)` 等锁，超时后
    /// `tracing::error!` 告警并继续等待（降级日志而非假死）——真正卡住时运维
    /// 能在告警里看到写锁被谁长期持有。硬上限路径见 [`Db::write_timeout`]。
    pub async fn write(&self) -> tokio::sync::OwnedMutexGuard<()> {
        let arc = self.write_lock.clone();
        let limit = Duration::from_millis(self.write_timeout_ms);
        match tokio::time::timeout(limit, arc.clone().lock_owned()).await {
            Ok(guard) => guard,
            Err(_) => {
                tracing::error!(
                    "等待数据库单写锁超过 {:?}，继续等待（可能有长事务未释放；新代码请用 write_timeout 硬上限）",
                    limit
                );
                arc.lock_owned().await
            }
        }
    }

    /// 带硬超时的单写锁：`waiting` 内拿不到锁返回 `Err`，调用方按错误传播
    /// （而非继续无限等待或 panic）。新代码/停机等可失败路径优先用这个。
    pub async fn write_timeout(
        &self,
        waiting: Duration,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        tokio::time::timeout(waiting, self.write_lock.clone().lock_owned())
            .await
            .map_err(|_| anyhow::anyhow!("等待数据库单写锁超时（{:?}）", waiting))
    }

    /// 配置的单写锁等待上限（毫秒）：`max(busy, 配置 write_lock_timeout_ms, 30s)`。
    pub fn write_timeout_ms(&self) -> u64 {
        self.write_timeout_ms
    }

    pub async fn fts5_enabled(&self) -> Result<bool> {
        let row = sqlx::query("SELECT sqlite_compileoption_used('ENABLE_FTS5') AS v")
            .fetch_one(&self.pool)
            .await?;
        let v: i64 = row.try_get("v").unwrap_or(0);
        Ok(v == 1)
    }

    /// `db_schema`：sqlite `user_version`（与 options.db_schema 镜像）。
    pub async fn schema_version(&self) -> Result<u32> {
        let row = sqlx::query("PRAGMA user_version").fetch_one(&self.pool).await?;
        let v: i64 = row.try_get(0).unwrap_or(0);
        Ok(v.max(0) as u32)
    }

    /// 启动断言 + 迁移（幂等）：db_schema 低于代码则升级，高于代码拒启（§3.5）。
    pub async fn migrate(&self) -> Result<u32> {
        if !self.fts5_enabled().await? {
            bail!("SQLite 需 bundled 且启用 FTS5（sqlite_compileoption_used('ENABLE_FTS5') != 1），拒绝启动");
        }
        let cur = self.schema_version().await?;
        if cur > SCHEMA_VERSION {
            bail!(
                "数据库由更新版本创建（db_schema={} > 代码支持 {}），拒绝启动；请使用更新版本的 pagella",
                cur,
                SCHEMA_VERSION
            );
        }
        if cur < 1 {
            let _g = self.write().await;
            const M1: &str = include_str!("../../../migrations/0001_init.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M1).execute(&mut *tx).await.context("执行 0001_init.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("1")
                .execute(&self.pool)
                .await?;
        }
        if cur < 2 {
            let _g = self.write().await;
            const M2: &str = include_str!("../../../migrations/0002_title_raw.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M2).execute(&mut *tx).await.context("执行 0002_title_raw.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("2")
                .execute(&self.pool)
                .await?;
        }
        if cur < 3 {
            let _g = self.write().await;
            const M3: &str = include_str!("../../../migrations/0003_url_path.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M3).execute(&mut *tx).await.context("执行 0003_url_path.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("3")
                .execute(&self.pool)
                .await?;
        }
        if cur < 4 {
            let _g = self.write().await;
            const M4: &str = include_str!("../../../migrations/0004_api_tokens.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M4).execute(&mut *tx).await.context("执行 0004_api_tokens.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("4")
                .execute(&self.pool)
                .await?;
        }
        if cur < 5 {
            let _g = self.write().await;
            const M5: &str = include_str!("../../../migrations/0005_fields_revisions.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M5).execute(&mut *tx).await.context("执行 0005_fields_revisions.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("5")
                .execute(&self.pool)
                .await?;
        }
        if cur < 6 {
            // schema 6 重建 contents / metas（需摘掉 CHECK 约束）：在关闭外键的专用连接上执行，
            // 避免 DROP TABLE 触发子表（comments/relationships/...）级联删除；提交前做 foreign_key_check。
            let _g = self.write().await;
            const M6: &str = include_str!("../../../migrations/0006_extension_model.sql");
            let mut conn = self.pool.acquire().await?;
            sqlx::query("PRAGMA foreign_keys = OFF").execute(&mut *conn).await?;
            let res = async {
                sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
                sqlx::raw_sql(M6).execute(&mut *conn).await.context("执行 0006_extension_model.sql 失败")?;
                let bad = sqlx::query("PRAGMA foreign_key_check").fetch_all(&mut *conn).await?;
                if !bad.is_empty() {
                    bail!("schema 6 迁移后外键校验失败（{} 行）", bad.len());
                }
                sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                    .bind("6")
                    .execute(&mut *conn)
                    .await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            match res {
                Ok(()) => {
                    sqlx::query("COMMIT").execute(&mut *conn).await?;
                }
                Err(e) => {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    return Err(e);
                }
            }
            sqlx::query("PRAGMA foreign_keys = ON").execute(&mut *conn).await?;
        }
        if cur < 7 {
            let _g = self.write().await;
            const M7: &str = include_str!("../../../migrations/0007_hugo_features.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M7).execute(&mut *tx).await.context("执行 0007_hugo_features.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("7")
                .execute(&self.pool)
                .await?;
        }
        if cur < 8 {
            let _g = self.write().await;
            const M8: &str = include_str!("../../../migrations/0008_totp_hardening.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M8).execute(&mut *tx).await.context("执行 0008_totp_hardening.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("8")
                .execute(&self.pool)
                .await?;
        }
        if cur < 9 {
            let _g = self.write().await;
            const M9: &str = include_str!("../../../migrations/0009_webauthn.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M9).execute(&mut *tx).await.context("执行 0009_webauthn.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("9")
                .execute(&self.pool)
                .await?;
        }
        if cur < 10 {
            let _g = self.write().await;
            const M10: &str = include_str!("../../../migrations/0010_rum.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M10).execute(&mut *tx).await.context("执行 0010_rum.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("10")
                .execute(&self.pool)
                .await?;
        }
        if cur < 11 {
            let _g = self.write().await;
            const M11: &str = include_str!("../../../migrations/0011_search_stats.sql");
            let mut tx = self.pool.begin().await?;
            sqlx::raw_sql(M11).execute(&mut *tx).await.context("执行 0011_search_stats.sql 失败")?;
            tx.commit().await?;
            sqlx::query("INSERT INTO options(name, value) VALUES('db_schema', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value")
                .bind("11")
                .execute(&self.pool)
                .await?;
        }
        // 虚表可查（§7.2 启动断言）
        sqlx::query("SELECT rowid FROM post_fts LIMIT 1").fetch_optional(&self.pool).await.context("FTS5 虚表不可用")?;
        self.schema_version().await
    }

    /// `VACUUM INTO` 备份（§8.3）；返回备份文件路径。
    pub async fn backup_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if path.exists() {
            bail!("备份文件已存在：{}", path.display());
        }
        let lit = path.to_string_lossy().replace('\'', "''");
        let sql = format!("VACUUM INTO '{}'", lit);
        sqlx::query(&sql).execute(&self.pool).await.with_context(|| format!("备份失败：{}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 写锁硬上限（审计 #5）：持锁期间 write_timeout 短超时必须返回 Err 而非 hang/panic；
    // 释放后立刻可再次获取；旧 write() 签名在无争用时行为不变。
    #[tokio::test]
    async fn write_lock_timeout_errors_then_recovers() {
        let dir = std::env::temp_dir().join(format!("pagella-db-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
        assert_eq!(db.write_timeout_ms(), 30_000, "上限取 max(busy, 30s)");
        // 指定 write_lock_timeout_ms 时取三者最大值（审计 #5 配置接线）。
        let db2 = Db::connect_with(&dir.join("blog2.db"), 5000, 45_000).await.expect("连接测试库2");
        assert_eq!(db2.write_timeout_ms(), 45_000, "上限取 max(busy, write_lock, 30s)");

        let _held = db.write().await;
        let err = db
            .write_timeout(Duration::from_millis(50))
            .await
            .expect_err("持锁时短超时应返回 Err");
        assert!(err.to_string().contains("单写锁"), "错误信息应指明写锁：{err}");
        drop(_held);

        // 释放后立即可重新获取（旧 write() 与 write_timeout 均可用）。
        let _g2 = db.write_timeout(Duration::from_secs(2)).await.expect("释放后应可获取");
        drop(_g2);
        let _g3 = db.write().await;
        drop(_g3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
