use super::*;

/// 把旧布局（`<数据目录>/themes|plugins/<slug>`）里的自定义主题/插件迁入 `usr/`。
/// 目标已存在同名目录时保留目标、不覆盖；迁完移除空的旧目录。
pub(crate) fn migrate_legacy_usr(legacy: &std::path::Path, dest: &std::path::Path) {
    if !legacy.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(legacy) else { return };
    for ent in rd.flatten() {
        let src = ent.path();
        let Some(name) = src.file_name() else { continue };
        if !src.is_dir() {
            continue;
        }
        let to = dest.join(name);
        if to.exists() {
            continue;
        }
        if std::fs::rename(&src, &to).is_err() {
            tracing::warn!("迁移旧目录失败（保留原位）：{}", src.display());
        }
    }
    let _ = std::fs::remove_dir(legacy);
}

// 线程本地热快照：站点选项（按选项 epoch 校验）与访问路径索引（按内容 epoch 校验）。
// 稳态下命中路径只做一次原子读 + 线程本地借用，避免每请求全局 RwLock 读写与 Arc 引用计数操作
// （高并发 16 核下这些共享缓存行会跨核来回失效，是缓存命中路径的主要隐性成本）。
thread_local! {
    pub(crate) static TLS_SITE: std::cell::RefCell<Option<(u64, Arc<SiteOptions>)>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TLS_PATH_INDEX: std::cell::RefCell<Option<(i64, Arc<HashMap<String, i64>>)>> =
        const { std::cell::RefCell::new(None) };
}
