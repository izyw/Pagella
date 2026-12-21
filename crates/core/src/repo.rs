//! 仓储层：全部参数化 SQL；写操作走单写通道（`Db::write()`），多语句写事务 `BEGIN IMMEDIATE`。
//!
//! 按职责域拆分子模块（自原单文件 `repo.rs` 纯移动，无逻辑改动）；外部路径 `pagella_core::repo::*` 保持不变。

mod audit;
mod comments;
mod compat;
mod content;
mod ext;
mod fields;
mod kv;
mod media;
mod options;
mod revisions;
mod search;
mod sessions;
mod stats;
mod tasks;
mod terms;
mod tokens;
mod users;
mod webauthn;
mod common;

pub use audit::*;
pub use comments::*;
pub use compat::*;
pub use content::*;
pub use ext::*;
pub use fields::*;
pub use kv::*;
pub use media::*;
pub use options::*;
pub use revisions::*;
pub use search::*;
pub use sessions::*;
pub use stats::*;
pub use tasks::*;
pub use terms::*;
pub use tokens::*;
pub use users::*;
pub use webauthn::*;
pub(crate) use common::like_pattern;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod audit6_tests;
