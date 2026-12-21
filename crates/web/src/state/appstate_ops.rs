use super::*;

impl AppState {
    /// 评论增/删/审核后调用：只让该内容页的缓存键失效（2 秒内多次写入合并为一次），
    /// 不写库、不 bump 全站 epoch、不重建索引；同时按 2 秒窗口刷新列表页缓存（卡片评论数）。
    pub fn bump_comment_ver(&self, cid: i64) -> u64 {
        let (v, applied, reset) = {
            let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
            g.bump(cid, now())
        };
        if reset {
            self.cache.clear();
        } else if applied {
            self.cache.invalidate_group(cid);
        }
        self.bump_list_ver();
        v
    }

    /// 清理内存限频/登录失败表：去除过期项，并在键数量异常偏大时按最近活跃度裁剪，
    /// 保证高并发/随机 IP 攻击下内存占用有上界（旧实现仅在超过 4096 且再次触发限频时清理）。
    pub fn prune_mem_state(&self) {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if !g.events.is_empty() {
            g.events.retain(|_, ev| ev.last().map(|ts| t - *ts < 3600).unwrap_or(false));
            if g.events.len() > 8192 {
                let mut recent: Vec<(i64, String)> = g
                    .events
                    .iter()
                    .map(|(k, v)| (*v.last().unwrap_or(&0), k.clone()))
                    .collect();
                recent.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
                let keep: std::collections::HashSet<String> =
                    recent.into_iter().take(4096).map(|(_, k)| k).collect();
                g.events.retain(|k, _| keep.contains(k));
            }
        }
        if !g.login_fails.is_empty() {
            g.login_fails.retain(|_, (_, first)| t - *first < 900);
            if g.login_fails.len() > 8192 {
                let mut recent: Vec<(i64, String)> = g
                    .login_fails
                    .iter()
                    .map(|(k, (_, first))| (*first, k.clone()))
                    .collect();
                recent.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
                let keep: std::collections::HashSet<String> =
                    recent.into_iter().take(4096).map(|(_, k)| k).collect();
                g.login_fails.retain(|k, _| keep.contains(k));
            }
        }
        if !g.pending_email_codes.is_empty() {
            g.pending_email_codes.retain(|_, (_, _, exp, _)| *exp > t);
        }
    }

    /// 内存状态表规模快照：(events, login_fails, pending_2fa)。
    pub fn mem_stats(&self) -> (usize, usize, usize) {
        let g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (g.events.len(), g.login_fails.len(), g.pending_2fa.len())
    }

    /// 缓存与内存状态维护：推进 moka 异步淘汰回收 + 清理限频表。由 `serve` 后台每 5 秒调用一次。
    /// `tick` 为从 0 开始的维护序号。
    /// 堆回收（0.8.2）：持续有流量时每 60 秒（`tick % 12 == 0`）回收一次工作线程堆；
    /// 连续 30 秒（6 个 tick）无新请求视为空闲，此时对全部常驻线程做一次回收
    /// （工作线程直接并行 collect，主线程 accept 循环与访问日志线程按回收代际自检），
    /// 让压测/高峰过后闲置的空闲页真正归还系统，而不是滞留在线程堆里。
    pub async fn maintenance(self: &Arc<Self>, tick: u64) {
        self.flush_views().await;
        self.cache.run_pending_tasks().await;
        public::maintain_share_cache().await;
        public::maintain_media_cache().await;
        self.run_due_tasks().await;
        self.prune_mem_state();
        let reqs = self.req_counter.load(Ordering::Relaxed);
        let idle_ticks = {
            let mut g = self.idle_probe.lock().unwrap_or_else(|e| e.into_inner());
            if g.0 == reqs {
                g.1 = g.1.saturating_add(1);
            } else {
                g.0 = reqs;
                g.1 = 0;
            }
            g.1
        };
        if idle_ticks == IDLE_RECLAIM_TICKS || (idle_ticks > IDLE_RECLAIM_TICKS && idle_ticks % 12 == 0) {
            // 空闲满 30 秒做第一次全线程回收；持续空闲时每 60 秒再回收一次（兜底维护任务自身的小额分配）。
            self.reclaim_idle_heaps().await;
        } else if tick.is_multiple_of(12) {
            // 高压持续期间主动让 mimalloc 归还空闲页：已释放页滞留在线程堆中，
            // 需要在各 tokio 工作线程上分别 collect 才能 decommit 归还给系统。
            collect_worker_heaps(self.workers).await;
        }
    }

    /// 空闲回收：发布回收代际让主线程/访问日志线程等常驻线程各自归还线程堆，
    /// 再在当前全部 tokio 工作线程上并行执行一次强制回收。
    async fn reclaim_idle_heaps(self: &Arc<Self>) {
        request_heap_reclaim();
        collect_worker_heaps(self.workers).await;
        tracing::debug!("空闲 ≥{} 秒：已执行全线程 mimalloc 堆回收", IDLE_RECLAIM_TICKS * 5);
    }

    /// 到点事件：定时内容转发布（并发 `action.post.published`）与插件任务（`action.cron.task`）。
    /// 由维护循环每 5 秒调用；无到期项时仅两次轻量索引查询。
    pub async fn run_due_tasks(self: &Arc<Self>) {
        let ts = now();
        match repo::publish_due_scheduled(&self.db, ts).await {
            Ok(rows) if !rows.is_empty() => {
                let _ = self.bump_epoch().await;
                let site = self.site_opts();
                for c in &rows {
                    let rels = repo::rels_for_content(&self.db, c.id).await.unwrap_or_default();
                    let url = render_public::permalink(c, &site, render_public::first_category_slug(&rels));
                    let ev = serde_json::json!({
                        "post_id": c.id, "id": c.id, "type": c.r#type, "title": c.title,
                        "slug": c.slug, "url": url, "status": "publish", "ts": ts,
                    });
                    self.plugins.run_action("action.post.published", &self.db, &ev.to_string()).await;
                }
                // 新发布内容可能出现新链接/新归档页：整体轮换静态目录后全量重建，避免旧目录残留。
                let _ = static_pages::rotate_to_old(self);
                self.spawn_static_rebuild();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("定时发布检查失败: {e:#}"),
        }
        match repo::task_due(&self.db, ts, 20).await {
            Ok(tasks) if !tasks.is_empty() => {
                for t in tasks {
                    let (registered, name) = match t.name.strip_prefix("reg:") {
                        Some(n) => (true, n),
                        None => (false, t.name.as_str()),
                    };
                    let input = serde_json::json!({
                        "name": name, "registered": registered, "payload": t.payload,
                        "due_at": t.due_at, "interval_sec": t.interval_sec,
                    });
                    self.plugins.run_action("action.cron.task", &self.db, &input.to_string()).await;
                    if let Err(e) = repo::task_after_run(&self.db, &t.plugin_id, &t.name, t.interval_sec, ts).await {
                        tracing::warn!("推进插件任务失败（{} / {}）: {e:#}", t.plugin_id, name);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("读取到期插件任务失败: {e:#}"),
        }
    }

    /// 入队后台静态重建任务：`full` 为全量，否则增量路径集合；`delay` 为防抖窗口。
    /// 只入队不等待，同一时刻最多一个 worker（独立线程），触发方不会阻塞在渲染/压缩上。
    fn enqueue_rebuild(self: &Arc<Self>, full: bool, paths: Vec<String>, delay: Duration) {
        // 未启用静态落盘时，写入路径无需入队/起线程（原实现仍会每批评论唤醒静态线程再空转）。
        if !self.cfg.cache.static_pages {
            return;
        }
        let need_spawn = {
            let mut q = self.rebuild_q.lock().unwrap_or_else(|e| e.into_inner());
            let due = Instant::now() + delay;
            if full {
                q.full_due = Some(match q.full_due {
                    Some(old) if old <= due => old,
                    _ => due,
                });
                // 全量会覆盖所有增量路径，清掉冗余的增量项
                q.paths.clear();
            } else {
                for p in paths {
                    let keep = match q.paths.get(&p) {
                        Some(old) if *old <= due => *old,
                        _ => due,
                    };
                    q.paths.insert(p, keep);
                }
            }
            if q.worker_running {
                false
            } else {
                q.worker_running = true;
                true
            }
        };
        if need_spawn {
            static_pages::spawn_rebuild_worker(self.clone());
        }
    }

    /// 全量重建静态落盘（短防抖合并突发触发；换主题/改设置/后台保存等全站级变更用）。
    pub fn spawn_static_rebuild(self: &Arc<Self>) {
        self.enqueue_rebuild(true, Vec::new(), static_pages::FULL_REBUILD_DEBOUNCE);
    }

    /// 局部重建指定规范路径（评论变动等只影响少数页面的写路径用；攒 5 秒合并处理）。
    pub fn schedule_static_paths(self: &Arc<Self>, paths: impl IntoIterator<Item = String>) {
        if !self.cfg.cache.static_pages {
            return;
        }
        let paths: Vec<String> = paths.into_iter().filter(|p| !p.is_empty()).collect();
        if paths.is_empty() {
            return;
        }
        self.enqueue_rebuild(false, paths, static_pages::PATH_REBUILD_DEBOUNCE);
    }

    /// 限频接口的前缀 + 键版本：在栈上拼键（常见键不分配堆内存），避免每请求 `format!`。
    pub fn rate_limit_with(&self, prefix: &str, key: &str, max: usize, window_sec: i64) -> bool {
        use std::fmt::Write as _;
        let mut kb = crate::cache::KeyBuf::new();
        let _ = kb.write_str(prefix);
        let _ = kb.write_str(key);
        self.rate_limit(kb.as_str(), max, window_sec)
    }

    /// 固定窗口限频：window_sec 内最多 max 次。返回 true 表示放行。
    pub fn rate_limit(&self, key: &str, max: usize, window_sec: i64) -> bool {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        // 命中路径按 `&str` 查找，免去每次请求的 key.to_string() 分配；仅首次建键时分配。
        let v = match g.events.get_mut(key) {
            Some(v) => v,
            None => g.events.entry(key.to_string()).or_default(),
        };
        v.retain(|ts| t - *ts < window_sec);
        if v.len() >= max {
            return false;
        }
        v.push(t);
        // 过期键清理由后台维护任务 `prune_mem_state`（每 5 秒）统一负责；
        // 这里不能再按表大小做全表 retain：随机 IP 一多（events 超 4096）会变成
        // 每个请求持锁扫全表，搜索延迟从 26ms 恶化到 76ms（0.7.0 压测已复现）。
        true
    }

    /// 登录失败锁定：15 分钟内 5 次失败即锁定。
    pub fn login_is_locked(&self, key: &str) -> bool {
        self.login_is_locked_max(key, 5)
    }

    /// 指定阈值的登录失败锁定（同 IP 维度 5 次；用户名全局维度可设更高阈值）。
    pub fn login_is_locked_max(&self, key: &str, max: u32) -> bool {
        let t = now();
        let g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.login_fails.get(key) {
            Some((n, first)) => *n >= max && t - *first < 900,
            None => false,
        }
    }

    pub fn login_record_fail(&self, key: &str) -> u32 {
        let t = now();
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if g.login_fails.len() > 4096 {
            let cutoff = t - 900;
            g.login_fails.retain(|_, (_, first)| *first >= cutoff);
        }
        let e = g.login_fails.entry(key.to_string()).or_insert((0, t));
        if t - e.1 >= 900 {
            *e = (0, t);
        }
        e.0 += 1;
        e.0
    }

    pub fn login_clear(&self, key: &str) {
        let mut g = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        g.login_fails.remove(key);
    }
}

