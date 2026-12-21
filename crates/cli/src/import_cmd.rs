use super::*;

pub(crate) async fn cmd_import(cfg: &Config, args: ImportArgs) -> Result<()> {
    let path = &args.path;
    if !path.exists() {
        bail!("路径不存在：{}", path.display());
    }
    let state = pagella_web::AppState::bootstrap(cfg.clone()).await?;
    let tz_name = state.site_opts().tz_name();
    let tz = tz_parse(&tz_name).map_err(|e| anyhow::anyhow!("站点时区非法：{tz_name}（{e}）"))?;
    let t0 = std::time::Instant::now();
    let bundle = pagella_web::import::load_path(path, tz)
        .with_context(|| format!("解析失败：{}", path.display()))?;
    println!(
        "来源：{}（内容 {} 条，评论 {} 条，忽略内容 {} 条，忽略评论 {} 条）",
        bundle.source_label(),
        bundle.contents.len(),
        bundle.comments.len(),
        bundle.ignored_contents,
        bundle.ignored_comments
    );
    let users = repo::user_list(&state.db).await?;
    let author = match &args.author {
        Some(name) => users
            .iter()
            .find(|u| u.name == *name)
            .cloned()
            .with_context(|| format!("找不到用户：{name}"))?,
        None => users
            .iter()
            .find(|u| u.role == "admin")
            .or_else(|| users.first())
            .cloned()
            .context("数据库里还没有任何用户，请先执行 `pagella install`")?,
    };
    let rep = pagella_web::import::run_import(&state, &bundle, author.id, "cli", args.dry_run).await?;
    if args.dry_run {
        println!("（试运行，未写入任何数据）{}", rep.summary());
    } else {
        println!("✓ 导入完成（{:.1}s）：{}", t0.elapsed().as_secs_f64(), rep.summary());
        println!("作者：{}（id {}）", author.name, author.id);
    }
    Ok(())
}

/// mimalloc 运行期选项调优（0.8.2，进程启动最早时机调用一次，此时尚未创建工作线程）：
/// `purge_delay = 0`：空闲页使用后立即 purge（默认延迟 1000ms），压测实测峰值内存下降；
/// `arena_eager_commit = 0`：arena 页按需提交，不再一次性整块提交预留区。
/// 选项编号取自 mimalloc v3 `mi_option_e` 枚举顺序（libmimalloc-sys 0.1.49 把实验选项
/// 刻意未导出为 Rust 常量，仅提供 `mi_option_set(option, value)` 数值接口）：
/// 4 = arena_eager_commit，15 = purge_delay。
pub(crate) fn tune_allocator() {
    const MI_OPTION_ARENA_EAGER_COMMIT: libmimalloc_sys::mi_option_t = 4;
    const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;
    unsafe {
        libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0);
        libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_EAGER_COMMIT, 0);
    }
}
