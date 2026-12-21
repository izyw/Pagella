//! API v1 第二轮管理面：主题、插件、导航布局、备份恢复导入导出、
//! 仪表盘统计、审计列表、个人安全、搜索、健康检查、修订删除。
//!
//! 目标：第三方软件用一个管理员 API key 即可完成所有后台操作、永不打开
//! 管理界面。全部接口复用后台原校验与副作用（不写第二份业务逻辑）：
//! 主题走 `ThemeEngine`、插件走 `PluginEngine`、布局走后台菜单校验、
//! 备份恢复走后台 `restore_from`（恢复前留底失败即中止）、导入走
//! `import::parse_bytes` + `run_import`。
//!
//! 权限按后台权限矩阵分段：themes/plugins/tools/audit 只管理员；
//! profile（个人资料/两步验证）登录即可、只能管自己；dashboard 任意
//! 登录角色；search/health 任意登录角色（按后台 `can` 复用 `admin::can`）。
//! 危险操作（恢复备份、关闭两步验证、开启两步验证、改自己密码）另加当
//! 前账号密码复验，与后台一致。
//!
//! zip 类上传（主题/插件/导入文件）用 base64，普通 JSON 客户端可发。

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use pagella_core::models::Content;
use pagella_core::repo;
use pagella_core::util::{
    now, password_is_weak, random_hex, sha256_hex, totp_new_secret, totp_otpauth_url,
    totp_verify, tz_parse,
};
use pagella_core::version::APP_VERSION;

use crate::admin::can;
use crate::api_ext::{
    api_err, get_str, json_body, method_not_allowed, not_found, parse_pagination, user_json,
    verify_password_blocking, Ctx,
};
use crate::http_util::*;
use crate::render_public;
use crate::{client_ip_prefix, peer_ip_of_parts, AppState};


mod core;
mod overview;
mod themes;
mod plugins;
mod layout;
mod tools;
mod profile;
mod misc;

pub use core::*;
pub(crate) use overview::*;
pub(crate) use themes::*;
pub(crate) use plugins::*;
pub(crate) use layout::*;
pub(crate) use tools::*;
pub(crate) use profile::*;
pub(crate) use misc::*;
