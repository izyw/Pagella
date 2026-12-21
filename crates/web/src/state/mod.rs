//! 状态/配置摘要与运行时支撑（自 lib.rs 纯移动拆分）。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::any;
use axum::serve::ListenerExt;
use axum::Router;

use pagella_core::config::Config;
use pagella_core::db::Db;
use pagella_core::models::User;
use pagella_core::repo;
use pagella_core::util::now;
use pagella_plugin::PluginEngine;
use pagella_theme::ThemeEngine;

use serde_json::{json, Value};

use crate::cache::PageCache;
use crate::http_util::{CacheStatus, SecHeadersDone, security_headers, SID_COOKIE};
use crate::{admin, api, api_admin, api_ext, builtin, http_util, public, render_public, site_ext, static_pages};

mod options;
mod runtime;
mod comments;
mod migrate;
mod appstate;
mod appstate_ops;
mod net;
mod access_log;
mod serve;

pub use options::*;
pub use runtime::*;
pub use comments::*;
pub(crate) use migrate::*;
pub use appstate::*;
pub use net::*;
pub use access_log::*;
pub use serve::*;
