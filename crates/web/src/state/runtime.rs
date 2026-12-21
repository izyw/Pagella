use super::*;

#[derive(Default)]
pub struct Metrics {
    // 缓存命中/未命中/等待/淘汰计数按 post/list/search 分桶记在 `PageCache::stats()`（0.8.2）。
    pub render_count: AtomicU64,
    pub plugin_calls: AtomicU64,
    pub plugin_failures: AtomicU64,
}

/// 单条内容的评论版本记录：`bump` 在防抖窗口内只登记 `pending_at`，读取时窗口已过才递增 `ver`。
#[derive(Clone, Copy, Default)]
pub struct CommentVer {
    pub ver: u64,
    /// 上次版本生效（缓存键变化）的时间；0 表示从未生效。
    pub applied_at: i64,
    /// 最近一次评论写入时间；`pending_at > applied_at` 表示有待生效的写入。
    pub pending_at: i64,
}

/// 评论缓存失效去抖窗口（秒）：同一内容 2 秒内的多次评论合并为一次缓存失效。
/// 评论高峰（数百条/秒）下逐条 `bump_comment_ver` 会让文章页缓存键持续变化、
/// 触发单飞重渲染风暴；合并后该文章页每 2 秒最多重渲染一次，评论最多滞后 2 秒可见。
/// 0.8.2 起列表页缓存版本也用同一去抖窗口。
pub const COMMENT_VER_DEBOUNCE_SECS: i64 = 2;

#[derive(Default)]
pub struct CommentVers {
    pub(crate) map: HashMap<i64, CommentVer>,
}

impl CommentVers {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 读取版本号；若有待生效写入且距上次生效已超过防抖窗口，在这里惰性递增（无需后台任务）。
    /// 返回 `(当前版本号, 本次读取是否让版本生效)`：生效时调用方负责失效该内容的旧缓存键。
    pub fn get(&mut self, cid: i64, now: i64) -> (u64, bool) {
        let Some(cv) = self.map.get_mut(&cid) else {
            return (0, false);
        };
        if cv.pending_at > cv.applied_at && now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
            return (cv.ver, true);
        }
        (cv.ver, false)
    }

    /// 登记一次评论写入：窗口外立即生效（版本 +1），窗口内只记 pending。
    /// 返回 `(当前版本号, 版本是否立即生效, 是否触发整体重置)`。
    pub fn bump(&mut self, cid: i64, now: i64) -> (u64, bool, bool) {
        let mut reset = false;
        if self.map.len() > 65_536 {
            // 版本号只会递增、条目不会自然消失：超上限时整体重置并清空页面缓存，
            // 避免版本号回绕到 0 命中旧 c0 缓存。
            self.map.clear();
            reset = true;
        }
        let cv = self.map.entry(cid).or_insert(CommentVer { ver: 0, applied_at: 0, pending_at: 0 });
        let mut applied = false;
        if cv.applied_at == 0 || now - cv.applied_at >= COMMENT_VER_DEBOUNCE_SECS {
            cv.ver = cv.ver.wrapping_add(1);
            cv.applied_at = now;
            applied = true;
        }
        cv.pending_at = now;
        (cv.ver, applied, reset)
    }
}
