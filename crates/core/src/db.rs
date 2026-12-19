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
}

impl Db {
    pub async fn connect(path: &Path, busy_timeout_ms: u64) -> Result<Db> {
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
        Ok(Db { pool, write_lock: Arc::new(tokio::sync::Mutex::new(())) })
    }

    /// 单写通道：写事务先拿它再 `BEGIN IMMEDIATE`（读走 WAL 并发）。
    pub async fn write(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.write_lock.clone().lock_owned().await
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
        // 虚表可查（§7.2 启动断言）
        sqlx::query("SELECT rowid FROM post_fts LIMIT 1").fetch_optional(&self.pool).await.context("FTS5 虚表不可用")?;
        Ok(self.schema_version().await?)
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
