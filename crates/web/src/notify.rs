//! 0.8.1 邮件通知：配置了 `[mail]` 邮件通道（SMTP 或 Cloudflare Email Sending）时发送
//! （评论通知管理员 / 回复通知被回复者；失败只记日志，不影响请求结果）。

use std::sync::Arc;

use pagella_core::repo;

use crate::AppState;

/// 评论入库后调用。`parent_mail` 为被回复评论的邮箱（顶层评论传 None）。
#[allow(clippy::too_many_arguments)]
pub async fn comment_submitted(
    st: &Arc<AppState>,
    post_title: &str,
    post_url: &str,
    author: &str,
    mail: &str,
    text: &str,
    status: &str,
    parent_id: i64,
    parent_mail: Option<String>,
) {
    let cfg = &st.cfg.mail;
    if !pagella_core::mail::is_configured(cfg) {
        return;
    }
    let site = st.site_opts();
    let site_name = site.get_or("site_name", "Pagella");
    let body = format!(
        "文章：{post_title}\n链接：{post_url}\n评论者：{author} <{mail}>\n状态：{status}\n\n{text}\n"
    );
    if cfg.notify_admin {
        let to = repo::list_public_authors(&st.db)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|u| u.role == "admin" && !u.mail.trim().is_empty())
            .map(|u| u.mail);
        if let Some(to) = to {
            let subject = format!("[{site_name}] 新评论：{post_title}");
            if let Err(e) = pagella_core::mail::send(cfg, &to, &subject, &body).await {
                tracing::warn!("新评论通知管理员失败：{e}");
            }
        }
    }
    if cfg.notify_commenter && parent_id > 0 {
        if let Some(to) = parent_mail.filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case(mail.trim())) {
            let subject = format!("[{site_name}] 有人回复了你的评论：{post_title}");
            let reply_body = format!(
                "文章：{post_title}\n链接：{post_url}\n回复者：{author}\n\n{text}\n"
            );
            if let Err(e) = pagella_core::mail::send(cfg, &to, &subject, &reply_body).await {
                tracing::warn!("回复通知被回复者失败：{e}");
            }
        }
    }
}
