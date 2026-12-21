//! 跨职责域共享的小工具（自 repo.rs 的 schema6 段移出）。

pub(crate) fn like_pattern(q: &str) -> String {
    format!(
        "%{}%",
        q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    )
}
