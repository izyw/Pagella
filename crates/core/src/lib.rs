//! pagella-core：领域模型、仓储、迁移、配置、错误、epoch、版本常量、审计。

pub mod config;
pub mod db;
pub mod mail;
pub mod net;
pub mod models;
pub mod permalink;
pub mod repo;
pub mod util;
pub mod version;

pub use config::Config;
pub use db::Db;
