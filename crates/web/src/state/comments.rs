use super::*;

#[derive(Default)]
pub struct MemState {
    /// 限频事件：key → 事件时间戳列表。
    pub events: HashMap<String, Vec<i64>>,
    /// 登录失败：key → (次数, 首次失败时间)。
    pub login_fails: HashMap<String, (u32, i64)>,
    /// 2FA 启用中的待确认密钥：uid → secret。
    pub pending_2fa: HashMap<i64, String>,
    /// 邮箱验证码登录的待验证记录：uid → (验证码 HMAC 哈希, 签发时间, 过期时间, 已错次数)。
    /// 只存哈希、不存明文；进程重启即失效（与 pending_2fa 同口径）。
    pub pending_email_codes: HashMap<i64, (String, i64, i64, u32)>,
    /// WebAuthn 注册进行中的状态：uid → (PasskeyRegistration 序列化 JSON, 过期时间)。
    /// 序列化共识由 webauthn-rs 的 danger-allow-state-serialisation 特性开启（仅本机内存流转，不下发客户端）。
    pub pending_webauthn_reg: HashMap<i64, (String, i64)>,
    /// WebAuthn 登录进行中的状态：key → (PasskeyAuthentication 序列化 JSON, 过期时间, 绑定 uid（Option: 登录取消绑定时为 None）)。
    /// key = 随机 hex 挑战会话 id（同时作为短期 cookie 值下发浏览器）；进程重启即失效。
    pub pending_webauthn_auth: HashMap<String, (String, i64, Option<i64>)>,
}

/// 评论提交所需的最小文章信息（不随评论变动，按内容 epoch 失效）：
/// 标题、跳转地址、是否已发布/允许评论，以及提交后需要局部重建的静态页路径。
pub struct CommentPostInfo {
    pub title: String,
    pub back: String,
    pub published: bool,
    pub allow_comment: bool,
    pub static_paths: Vec<String>,
}

/// 评论写入队列任务：请求侧投递 `CommentInput` + 一次性回执通道，由 `comment_writer_loop` 组提交落库。
pub struct CommentJob {
    pub input: repo::CommentInput,
    pub reply: tokio::sync::oneshot::Sender<Result<i64, String>>,
}

/// 评论组提交单批上限：并发积压时一次事务最多合并这么多条，摊薄写锁与提交开销；
/// 低并发时队列里只有一条就立刻执行（不等待凑批），延迟与单条写入相同。
pub(crate) const COMMENT_BATCH_MAX: usize = 128;

/// 评论写者：串行消费队列，把当前已排队的请求合成一批走 `repo::comments_insert_batch`（单写锁 / 单事务 / 单次提交）。
pub(crate) async fn comment_writer_loop(db: Db, mut rx: tokio::sync::mpsc::Receiver<CommentJob>) {
    while let Some(first) = rx.recv().await {
        let mut batch = Vec::with_capacity(16);
        batch.push(first);
        while batch.len() < COMMENT_BATCH_MAX {
            match rx.try_recv() {
                Ok(j) => batch.push(j),
                Err(_) => break,
            }
        }
        let (inputs, replies): (Vec<repo::CommentInput>, Vec<tokio::sync::oneshot::Sender<Result<i64, String>>>) =
            batch.into_iter().map(|j| (j.input, j.reply)).unzip();
        match repo::comments_insert_batch(&db, &inputs).await {
            Ok(ids) => {
                for (reply, id) in replies.into_iter().zip(ids) {
                    let _ = reply.send(Ok(id));
                }
            }
            Err(e) => {
                tracing::error!("评论批量入库失败（{} 条）: {e:#}", inputs.len());
                let msg = "评论提交失败".to_string();
                for reply in replies {
                    let _ = reply.send(Err(msg.clone()));
                }
            }
        }
    }
}
