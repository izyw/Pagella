//! 行模型（与 §7.2 DDL 列名一一对应）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub mail: String,
    pub password_hash: String,
    pub url: String,
    pub screen_name: String,
    pub role: String,
    pub timezone: String,
    pub totp_secret: String,
    pub totp_enabled: i64,
    /// 最近一次成功验证的时间步（审计 #6 防重放；schema 8 起）。
    #[serde(default)]
    pub totp_last_step: i64,
    pub created_at: i64,
    pub activated: i64,
    pub logged_at: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Content {
    pub id: i64,
    pub title: String,
    /// `filter.title` 的原始输入（作者填写的标题）；`title` 为过滤器输出（前台显示/搜索用）。
    pub title_raw: String,
    pub slug: String,
    pub r#type: String,
    pub status: String,
    pub author_id: i64,
    pub created_at: i64,
    pub modified_at: i64,
    pub text: String,
    pub html: String,
    pub html_hash: String,
    pub excerpt: String,
    pub comments_num: i64,
    pub views: i64,
    pub allow_comment: i64,
    pub password: String,
    pub template: String,
    pub sort_order: i64,
    pub cover_media_id: Option<i64>,
    /// 单篇自定义链接（空串表示按站点永久链接模板自动生成）。
    pub url_path: String,
    /// 置顶（1 = 首页列表优先展示）。
    pub sticky: i64,
    /// 内容语言（空串 = 站点默认语言；schema 7 起）。
    #[serde(default)]
    pub lang: String,
    /// 翻译关联键（同一键的不同语言内容互为翻译；schema 7 起）。
    #[serde(default)]
    pub translation_key: String,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Meta {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub r#type: String,
    pub description: String,
    pub count: i64,
    pub sort_order: i64,
    pub parent_id: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Comment {
    pub id: i64,
    pub cid: i64,
    pub parent_id: i64,
    pub author_id: i64,
    pub author: String,
    pub mail: String,
    pub url: String,
    pub ip_prefix: String,
    pub agent: String,
    pub text: String,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Media {
    pub id: i64,
    pub path: String,
    pub mime: String,
    pub width: i64,
    pub height: i64,
    pub bytes: i64,
    pub variants: String,
    pub created_at: i64,
    pub author_id: i64,
    /// 媒体标题（空串表示未设置）。
    pub title: String,
    /// 替代文本（alt）。
    pub alt: String,
    /// 说明文字（caption）。
    pub caption: String,
    /// 归属内容 id（0 = 媒体库公共素材；>0 表示该文章的附件；schema 7 起）。
    #[serde(default)]
    pub owner_content_id: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub user_id: i64,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub ip_prefix: String,
    pub ua: String,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct AuditRow {
    pub id: i64,
    pub created_at: i64,
    pub user_id: i64,
    pub action: String,
    pub target: String,
    pub ip_prefix: String,
    pub detail: String,
}

/// 应用令牌（JSON API 认证）：库里只存 sha256 哈希与前缀，明文仅在创建时返回一次。
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct ApiToken {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub token_hash: String,
    pub prefix: String,
    pub created_at: i64,
    pub last_used_at: i64,
    /// 0 表示永不过期。
    pub expires_at: i64,
}

/// 内容的自定义字段（键值对，名称唯一）。
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContentField {
    pub cid: i64,
    pub name: String,
    pub value: String,
}

/// 内容的历史修订快照（当前版本在 contents 表，历史版本在此表）。
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct ContentRevision {
    pub id: i64,
    pub cid: i64,
    pub title: String,
    pub title_raw: String,
    pub slug: String,
    pub status: String,
    pub text: String,
    pub excerpt: String,
    pub template: String,
    pub url_path: String,
    /// 当时的自定义字段快照（JSON 对象字符串）。
    pub fields_json: String,
    pub note: String,
    pub editor_id: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: i64,
    pub title: String,
    pub slug: String,
    pub created_at: i64,
    pub excerpt: String,
    pub comments_num: i64,
    pub snippet: String,
    /// 命中所在小节锚点（无小节命中时为空串；schema 7 起）。
    #[serde(default)]
    pub anchor: String,
    /// 命中所在小节标题（无则空串）。
    #[serde(default)]
    pub section: String,
}

/// 插件任务（自定义间隔定时任务或单次任务）。
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct PluginTask {
    pub plugin_id: String,
    pub name: String,
    pub due_at: i64,
    pub interval_sec: i64,
    pub payload: String,
    pub created_at: i64,
}
