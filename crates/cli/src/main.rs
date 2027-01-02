//! `pagella` 单一二进制入口（§6 / §8.3）：install / migrate / serve / backup / cache / health / version。
//! 约定：`println!` 只允许出现在本 crate（§6）。

use std::io::{BufRead, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use pagella_core::config::Config;
use pagella_core::repo;
use pagella_core::util::{
    acquire_migrate_lock, atomic_write_with_mode, fmt_local, now, password_hash, password_is_weak, random_hex,
    sha256_hex, slugify_ascii, tz_parse,
};
use pagella_core::version::{version_line, APP_VERSION};
use pagella_core::Db;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod args;
mod util;
mod install;
mod serve;
mod ops;
mod seed;
mod account;
mod import_cmd;

pub(crate) use args::*;
pub(crate) use util::*;
pub(crate) use install::*;
pub(crate) use serve::*;
pub(crate) use ops::*;
pub(crate) use seed::*;
pub(crate) use account::*;
pub(crate) use import_cmd::*;

fn main() {
    tune_allocator();
    let cli = Cli::parse();
    let cfg_path = resolve_config(&cli.config);
    // `server.workers`（0=自动=CPU 核数）真正生效：按配置构建多线程运行时，而不是恒用默认核数。
    let workers = if let Cmd::Serve { .. } = &cli.cmd {
        Config::load_lenient(&cfg_path).map(|c| c.server.workers).unwrap_or(0)
    } else {
        0
    };
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all().thread_name("pagella-worker");
    if workers > 0 {
        builder.worker_threads(workers);
    }
    let rt = match builder.build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("错误：创建异步运行时失败：{e}");
            std::process::exit(1);
        }
    };
    rt.block_on(async move {
    let result: Result<()> = async {
        match cli.cmd {
            Cmd::Install(args) => cmd_install(args, &cfg_path).await,
            Cmd::Migrate => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_migrate(&cfg).await
            }
            Cmd::Serve { bind, watch } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_serve(cfg, bind, watch).await
            }
            Cmd::Config { op } => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_config(&cfg, &cfg_path, op)
            }
            Cmd::CheckLinks { json } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_check_links(&cfg, json).await
            }
            Cmd::Post { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_post(&cfg, op).await
            }
            Cmd::Backup { keep } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_backup(&cfg, keep.unwrap_or(0)).await
            }
            Cmd::Cache { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_cache(&cfg, op).await
            }
            Cmd::Derived { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_derived(&cfg, op).await
            }
            Cmd::Seed(args) => {
                let cfg = Config::load(&cfg_path)?;
                cmd_seed(&cfg, args).await
            }
            Cmd::User { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_user(&cfg, op).await
            }
            Cmd::Theme { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_theme(&cfg, op).await
            }
            Cmd::Plugin { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_plugin(&cfg, op).await
            }
            Cmd::Token { op } => {
                let cfg = Config::load(&cfg_path)?;
                cmd_token(&cfg, op).await
            }
            Cmd::Import(args) => {
                let cfg = Config::load(&cfg_path)?;
                cmd_import(&cfg, args).await
            }
            Cmd::Health => {
                let cfg = Config::load_lenient(&cfg_path)?;
                cmd_health(&cfg)
            }
            Cmd::Version => {
                println!("{}", version_line());
                Ok(())
            }
        }
    }
    .await;
    if let Err(e) = result {
        eprintln!("错误：{e:#}");
        std::process::exit(1);
    }
    });
}

#[cfg(test)]
mod theme_new_tests {
    use super::rewrite_new_theme_manifest;

    #[test]
    fn rewrites_top_level_slug_name_and_description_only() {
        let src = "slug = \"default\"\nname = \"纸墨\"\nversion = \"1.1.0\"\napi = 1\ndescription = \"旧描述\"\n\n[[settings]]\nkey = \"slug\"\nlabel = \"name = 保留\"\ntype = \"text\"\ndefault = \"slug = 原样\"\n";
        let out = rewrite_new_theme_manifest(src, "my-skin");
        assert!(out.contains("slug = \"my-skin\"\n"), "{out}");
        assert!(out.contains("name = \"my-skin\"\n"), "{out}");
        assert!(out.contains("description = \"基于默认主题创建的自定义主题\"\n"), "{out}");
        assert!(!out.contains("slug = \"default\""), "{out}");
        assert!(!out.contains("name = \"纸墨\""), "{out}");
        // 设置区里的 key / label / default 行不被误改
        assert!(out.contains("key = \"slug\"\n"), "{out}");
        assert!(out.contains("label = \"name = 保留\"\n"), "{out}");
        assert!(out.contains("default = \"slug = 原样\"\n"), "{out}");
        assert!(out.contains("version = \"1.1.0\"\n"), "{out}");
    }
}
