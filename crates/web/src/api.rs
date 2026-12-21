//! JSON API v1（`/api/v1/...`）：Bearer 应用令牌认证，令牌权限等同所属账号。
//!
//! - 认证：`Authorization: Bearer pgl_<64 hex>`；库里只存 sha256 哈希，校验通过后按 60 秒节流更新 `last_used_at`；
//! - 限流：每令牌每分钟 300 次（固定窗口内存限频），超限 429；
//! - 权限：admin/editor 可读写全部；author 只能读写自己的内容；visitor（未激活/不可登录后台）与未激活账号一律 403；所有可用角色均可读自己的 `/me`；
//! - 写路径与后台保存共用 `content_write`（过滤器、渲染、摘要、slug 去重、链接冲突校验、缓存/静态页失效一致）；
//! - 错误统一 `{"error":{"code":"…","message":"…"}}`。

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use pagella_core::models::{ApiToken, Comment, Content, ContentField, ContentRevision, Media, Meta, User};
use pagella_core::repo;
use pagella_core::util::{now, sha256_hex};
use pagella_core::version::APP_VERSION;

use crate::content_write::{content_write, restore_revision, ContentDraft, WriteError};
use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, peer_ip_of_parts, AppState};


mod core;
mod posts;
mod comments;
mod media;
mod options;
mod metas;
mod ext;

pub use core::*;
pub(crate) use posts::*;
pub(crate) use comments::*;
pub(crate) use media::*;
pub(crate) use options::*;
pub(crate) use metas::*;
pub(crate) use ext::*;
