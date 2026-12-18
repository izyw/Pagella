//! Pagella 插件 SDK。
//!
//! 本 crate 是 `wit/pagella-plugin.wit` 的 Rust 侧镜像：钩子名、权限枚举、
//! 宿主调用契约与原生插件 trait。插件宿主有两种执行后端：内置原生插件
//! （`NativePlugin`）与第三方进程插件（`crates/plugin/src/process.rs`，任意语言），
//! 钩子名、权限门禁与宿主 API 与 WIT 定义保持一致；后续接入 wasmtime 组件模型时
//! 再补第三种后端。

use std::future::Future;
use std::pin::Pin;

/// 插件 API 版本（与 plugin.toml 的 `api` 字段比对）。
pub const API: u32 = 1;

pub const HOOK_FILTER_CONTENT: &str = "filter.content";
pub const HOOK_FILTER_TITLE: &str = "filter.title";
pub const HOOK_FILTER_EXCERPT: &str = "filter.excerpt";
pub const HOOK_FILTER_COMMENT_TEXT: &str = "filter.comment_text";
/// 评论提交前整条判定（反垃圾/反广告）：input 含作者、邮箱、网址、正文、IP 前缀与 UA；
/// 输出可含 `action`（allow / review / reject）、`reason` 与改写后的 `text`。
pub const HOOK_FILTER_COMMENT: &str = "filter.comment";
pub const HOOK_FILTER_HEAD: &str = "filter.head";
pub const HOOK_FILTER_FOOTER: &str = "filter.footer";
pub const HOOK_FILTER_FEED: &str = "filter.feed";
pub const HOOK_ACTION_POST_PUBLISHED: &str = "action.post.published";
pub const HOOK_ACTION_POST_UPDATED: &str = "action.post.updated";
pub const HOOK_ACTION_POST_DELETED: &str = "action.post.deleted";
pub const HOOK_ACTION_POST_VIEW: &str = "action.post.view";
pub const HOOK_ACTION_COMMENT_CREATED: &str = "action.comment.created";
pub const HOOK_ACTION_COMMENT_APPROVED: &str = "action.comment.approved";
pub const HOOK_ACTION_USER_LOGIN: &str = "action.user.login";
pub const HOOK_ACTION_MEDIA_UPLOADED: &str = "action.media.uploaded";
pub const HOOK_ACTION_THEME_ACTIVATED: &str = "action.theme.activated";
pub const HOOK_ACTION_CRON_DAILY: &str = "action.cron.daily";
pub const HOOK_FILTER_POST_INPUT: &str = "filter.post_input";
pub const HOOK_FILTER_PAGE: &str = "filter.page";
pub const HOOK_FILTER_ROUTE: &str = "filter.route";
pub const HOOK_FILTER_QUERY_ARGS: &str = "filter.query_args";
pub const HOOK_FILTER_COMMENT_META: &str = "filter.comment_meta";
pub const HOOK_FILTER_COMMENT_LIST: &str = "filter.comment_list";
pub const HOOK_FILTER_LOGIN: &str = "filter.login";
pub const HOOK_FILTER_ADMIN_HEAD: &str = "filter.admin_head";
pub const HOOK_FILTER_ADMIN_FOOTER: &str = "filter.admin_footer";
pub const HOOK_FILTER_ADMIN_MENU: &str = "filter.admin_menu";
pub const HOOK_FILTER_ADMIN_POST_FORM: &str = "filter.admin_post_form";
pub const HOOK_FILTER_FEED_ITEM: &str = "filter.feed_item";
pub const HOOK_ACTION_POST_STATUS_CHANGED: &str = "action.post.status_changed";
pub const HOOK_ACTION_COMMENT_DELETED: &str = "action.comment.deleted";
pub const HOOK_ACTION_COMMENT_STATUS_CHANGED: &str = "action.comment.status_changed";
pub const HOOK_ACTION_USER_LOGIN_FAILED: &str = "action.user.login_failed";
pub const HOOK_ACTION_USER_LOGOUT: &str = "action.user.logout";
pub const HOOK_ACTION_USER_CREATED: &str = "action.user.created";
pub const HOOK_ACTION_USER_UPDATED: &str = "action.user.updated";
pub const HOOK_ACTION_USER_DELETED: &str = "action.user.deleted";
pub const HOOK_ACTION_META_CREATED: &str = "action.meta.created";
pub const HOOK_ACTION_META_UPDATED: &str = "action.meta.updated";
pub const HOOK_ACTION_META_DELETED: &str = "action.meta.deleted";
pub const HOOK_ACTION_MEDIA_DELETED: &str = "action.media.deleted";
pub const HOOK_ACTION_CRON_HOURLY: &str = "action.cron.hourly";
pub const HOOK_ACTION_THEME_INSTALLED: &str = "action.theme.installed";
pub const HOOK_ACTION_THEME_DELETED: &str = "action.theme.deleted";
pub const HOOK_ADMIN_PAGE: &str = "admin.page";
pub const HOOK_LIFECYCLE_ACTIVATE: &str = "lifecycle.activate";
pub const HOOK_LIFECYCLE_DEACTIVATE: &str = "lifecycle.deactivate";

/// 全部合法钩子（plugin.toml 的 hooks 只能取自本表）。
pub const HOOKS: &[&str] = &[
    HOOK_FILTER_CONTENT,
    HOOK_FILTER_TITLE,
    HOOK_FILTER_EXCERPT,
    HOOK_FILTER_COMMENT_TEXT,
    HOOK_FILTER_COMMENT,
    HOOK_FILTER_HEAD,
    HOOK_FILTER_FOOTER,
    HOOK_FILTER_FEED,
    HOOK_FILTER_POST_INPUT,
    HOOK_FILTER_PAGE,
    HOOK_FILTER_ROUTE,
    HOOK_FILTER_QUERY_ARGS,
    HOOK_FILTER_COMMENT_META,
    HOOK_FILTER_COMMENT_LIST,
    HOOK_FILTER_LOGIN,
    HOOK_FILTER_ADMIN_HEAD,
    HOOK_FILTER_ADMIN_FOOTER,
    HOOK_FILTER_ADMIN_MENU,
    HOOK_FILTER_ADMIN_POST_FORM,
    HOOK_FILTER_FEED_ITEM,
    HOOK_ACTION_POST_STATUS_CHANGED,
    HOOK_ACTION_COMMENT_DELETED,
    HOOK_ACTION_COMMENT_STATUS_CHANGED,
    HOOK_ACTION_USER_LOGIN_FAILED,
    HOOK_ACTION_USER_LOGOUT,
    HOOK_ACTION_USER_CREATED,
    HOOK_ACTION_USER_UPDATED,
    HOOK_ACTION_USER_DELETED,
    HOOK_ACTION_META_CREATED,
    HOOK_ACTION_META_UPDATED,
    HOOK_ACTION_META_DELETED,
    HOOK_ACTION_MEDIA_DELETED,
    HOOK_ACTION_CRON_HOURLY,
    HOOK_ACTION_THEME_INSTALLED,
    HOOK_ACTION_THEME_DELETED,
    HOOK_ACTION_POST_PUBLISHED,
    HOOK_ACTION_POST_UPDATED,
    HOOK_ACTION_POST_DELETED,
    HOOK_ACTION_POST_VIEW,
    HOOK_ACTION_COMMENT_CREATED,
    HOOK_ACTION_COMMENT_APPROVED,
    HOOK_ACTION_USER_LOGIN,
    HOOK_ACTION_MEDIA_UPLOADED,
    HOOK_ACTION_THEME_ACTIVATED,
    HOOK_ACTION_CRON_DAILY,
    HOOK_ADMIN_PAGE,
    HOOK_LIFECYCLE_ACTIVATE,
    HOOK_LIFECYCLE_DEACTIVATE,
];

/// 全部合法权限（plugin.toml 的 capabilities 只能取自本表；缺省全禁）。
pub const CAPABILITIES: &[&str] = &["kv", "http", "assets", "admin_page", "cron", "mail"];

/// 钩子分类：过滤类钩子把返回值作为新的字符串继续传递；动作类钩子忽略返回值。
pub fn is_filter_hook(hook: &str) -> bool {
    hook.starts_with("filter.")
}

/// 异步盒子 future 别名（用于 dyn 兼容的宿主契约）。
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 宿主 API（对应 WIT `interface host`）。
///
/// 权限由宿主在调用前校验：插件未声明对应 capability 时，宿主实现应直接返回
/// `Err("capability ... not granted")`，且 `PluginEngine` 在构建 `HostCtx` 时
/// 已按清单裁剪，双保险。
pub trait HostApi: Send + Sync {
    fn kv_get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<String>, String>>;
    fn kv_set<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>>;
    /// 原子自增（计数场景，避免「读快照 → 写回」在并发下丢计数）。返回自增后的整数值；
    /// 旧值缺失或非整数按 0 计。
    fn kv_incr<'a>(&'a self, key: &'a str, delta: i64) -> BoxFut<'a, Result<i64, String>>;
    fn kv_delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), String>>;
    fn kv_list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFut<'a, Result<Vec<(String, String)>, String>>;
    fn log(&self, level: &str, msg: &str);
    /// 按 key 读取当前插件设置（未配置时返回清单默认值）。
    fn setting(&self, key: &str) -> Option<String>;
    /// 当前插件的全部设置（key → value，按 key 排序）。默认空实现；宿主应为每个插件返回已解析设置。
    fn settings_all(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn http_get<'a>(&'a self, url: &'a str) -> BoxFut<'a, Result<String, String>>;
    fn http_post<'a>(&'a self, url: &'a str, body: &'a str) -> BoxFut<'a, Result<String, String>>;
    fn mail_send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        body: &'a str,
    ) -> BoxFut<'a, Result<(), String>>;
    /// 站点信息 JSON：`{"site_name","site_url","admin_mail","version","theme"}`。
    fn site_info(&self) -> String;
    /// 清单是否声明了某项 capability（缺省全禁）。
    fn has_cap(&self, cap: &str) -> bool;
}

/// 原生插件契约：对应 WIT `interface handler { call(hook, input) -> result<option<string>, string> }`。
pub trait NativePlugin: Send + Sync {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>>;
}
