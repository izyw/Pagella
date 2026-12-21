use super::*;

/// 可观测性中间件：req_id → 日志/安全头。
pub(crate) async fn observe_mw(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let start = Instant::now();
    let n = st.req_counter.fetch_add(1, Ordering::Relaxed);
    let mut rid_buf = [0u8; 32];
    let rid_len = write_req_id(&mut rid_buf, now() as u64, n as u32);
    let req_id = std::str::from_utf8(&rid_buf[..rid_len]).unwrap_or_default();
    let log_access = st.cfg.log.access;
    // 仅按需克隆轻量的 Method / Uri（Uri 内部为引用计数缓冲，避免每请求 String 分配）。
    let logged = if log_access {
        Some((req.method().clone(), req.uri().clone()))
    } else {
        None
    };
    let mut resp = next.run(req).await;
    let dur_ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    let cache_status = resp
        .extensions()
        .get::<CacheStatus>()
        .map(|c| c.0)
        .unwrap_or("bypass");

    // 缓存响应在 respond_cached 里已直接带齐安全头并打上标记（省 6 次 contains_key 哈希查找）。
    if resp.extensions().get::<SecHeadersDone>().is_none() {
        let h = resp.headers_mut();
        for (k, v) in security_headers() {
            if !h.contains_key(k) {
                h.insert(k.clone(), v.clone());
            }
        }
        if !h.contains_key("content-security-policy") {
            h.insert(
                header::CONTENT_SECURITY_POLICY,
                crate::http_util::csp_base_header().clone(),
            );
        }
    }
    if let Ok(v) = HeaderValue::from_bytes(&rid_buf[..rid_len]) {
        resp.headers_mut()
            .insert(header::HeaderName::from_static("x-request-id"), v);
    }
    if let Some((method, uri)) = logged {
        let status_u16 = status.as_u16();
        if st.cfg.log.json
            && access_sink_ready()
            && tracing::enabled!(target: "pagella::http", tracing::Level::INFO)
        {
            emit_access_json(req_id, method.as_str(), uri.path(), status_u16, dur_ms, cache_status);
        } else {
            tracing::info!(
                target: "pagella::http",
                req_id = %req_id,
                method = %method,
                path = %uri.path(),
                status = status_u16,
                dur_ms,
                cache = cache_status,
                "http"
            );
        }
    }
    resp
}

pub(crate) async fn root_dispatch(State(st): State<Arc<AppState>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let is_admin = path == "/admin" || path.starts_with("/admin/");
    let is_api = path == "/api" || path.starts_with("/api/");
    if is_admin {
        admin::dispatch(st, req).await
    } else if path == "/api/v1/public" || path.starts_with("/api/v1/public/") {
        // 公开只读接口：免登录，由 api_ext 自行按 IP 限流。
        api_ext::public_dispatch(st, req).await
    } else if is_api {
        // 扩展接口（用户完整管理、令牌自助）只接管自己负责的路径，其余交给原主模块，
        // 保证 posts/comments/media/metas/options/types/ext/me 行为与限流/鉴权完全不变。
        // 路径判定须在 consume Request 之前完成，否则 move 后无法回落。
        let segs: Vec<String> = path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(crate::http_util::percent_decode)
            .collect();
        let rest: Vec<&str> = segs.iter().skip(1).map(String::as_str).collect();
        let handled = matches!(
            rest.as_slice(),
            ["v1", "tokens"] | ["v1", "tokens", _] | ["v1", "users"] | ["v1", "users", _] | ["v1", "users", _, "password"]
        );
        if api_admin::claims(&path) {
            api_admin::dispatch(st, req).await
        } else if handled {
            api_ext::dispatch(st, req).await
        } else {
            api::dispatch(st, req).await
        }
    } else {
        public::dispatch(st, req).await
    }
}

/// 构造路由（只有 fallback 分发器 + 一个可观测性中间件）。
pub fn build_router(st: Arc<AppState>) -> Router {
    Router::new()
        .fallback(any(root_dispatch))
        .layer(axum::middleware::from_fn_with_state(st.clone(), observe_mw))
        .with_state(st)
}

/// 启动 HTTP 服务。
pub async fn serve(state: Arc<AppState>) -> Result<()> {
    let bind = state.cfg.server.bind.clone();
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("监听 {bind} 失败"))?;
    // 小响应（缓存命中页/304）禁用 Nagle 延迟确认，降低高并发往返延迟；axum 默认不设置。
    let listener = listener.tap_io(|s| {
        let _ = s.set_nodelay(true);
    });
    tracing::info!(
        "Pagella {} 已启动：http://{}（static_pages={}）",
        pagella_core::version::APP_VERSION,
        bind,
        state.cfg.cache.static_pages
    );
    let app = build_router(state.clone());
    spawn_daily_cron(state.clone());
    spawn_maintenance(state.clone());
    // 主线程（accept 循环所在的线程）同样持有自己的 mimalloc 线程堆：每 5 秒轮询一次回收代际，
    // 让维护任务触发的空闲回收也覆盖主线程（0.8.2）。
    let serve_fut = std::future::IntoFuture::into_future(
        // 审计 #6：into_make_service_with_connect_info 使每个请求扩展带 ConnectInfo<SocketAddr>，
    // 供 client_ip_prefix 做 trusted_proxies 白名单判定（对端 IP 不可伪造）。
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal()),
    );
    tokio::pin!(serve_fut);
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await;
    // 优雅停机硬上限（审计 #5）：axum 的 with_graceful_shutdown 只等连接排空，
    // 若有长请求/挂死连接永不返回，进程会无限挂起。信号到达后给 30s 排空窗口，
    // 超时则丢弃 serve_fut（连接随之断开）强制退出，并 warn 留痕。
    let mut shutdown_deadline: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            r = &mut serve_fut => {
                r.context("HTTP 服务异常退出")?;
                if shutdown_deadline.is_some() {
                    tracing::info!("HTTP 服务已在优雅停机窗口内完成排空");
                }
                break;
            }
            _ = tick.tick() => {
                let _ = reclaim_if_requested();
            }
            _ = async {
                match shutdown_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            }, if shutdown_deadline.is_some() => {
                tracing::warn!("优雅停机超过 30 秒排空窗口，强制退出（丢弃未完成连接）");
                break;
            }
        }
        // 信号由 `shutdown_signal` 在 serve_fut 内部消费并写入 SHUTDOWN_AT；主循环在
        // 每次 select 唤醒（tick 或完成）后检查：首次见到信号即以「信号时刻 + 30s」
        // 为绝对截止点（探测延迟不影响截止时刻），并在下一轮 select 中 armed。
        if shutdown_deadline.is_none() {
            if let Some(at) = SHUTDOWN_AT.get() {
                let at = *at;
                shutdown_deadline = Some((at + Duration::from_secs(30)).into());
                tracing::info!("已收到退出信号，30 秒内完成排空后退出");
            }
        }
    }
    // 优雅停机前把内存里的浏览计数增量落盘，避免最后几秒计数丢失。
    match tokio::time::timeout(Duration::from_secs(5), state.flush_views()).await {
        Ok(()) => {}
        Err(_) => tracing::warn!("停机落盘浏览计数超时（5 秒），跳过剩余增量"),
    }
    Ok(())
}

/// 空闲回收判定阈值：维护循环每 5 秒一次，连续 6 个 tick 无新请求即 30 秒空闲。
pub(crate) const IDLE_RECLAIM_TICKS: u32 = 6;

/// 全进程空闲堆回收代际：递增后，主线程（accept 循环）与访问日志线程等按代际自检并各自
/// 对本线程堆执行 `mi_collect(true)`；tokio 工作线程由 `collect_worker_heaps` 直接并行回收。
pub(crate) static HEAP_RECLAIM_GEN: AtomicU64 = AtomicU64::new(0);

/// 退出信号到达时刻（`shutdown_signal` 首次设置）；`serve` 据此计算 30s 排空硬上限。
/// 用 `OnceLock<Instant>` 而非布尔标志：截止点从信号到达起算，不受主循环 5s tick 探测延迟影响。
pub(crate) static SHUTDOWN_AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

thread_local! {
    static HEAP_RECLAIM_SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 发布一次全线程堆回收请求（见 `reclaim_if_requested`）。
pub fn request_heap_reclaim() {
    HEAP_RECLAIM_GEN.fetch_add(1, Ordering::Release);
}

/// 当前线程检测到新的回收代际时执行一次 mimalloc 强制回收并返回 true；否则 false。
/// 供主线程 accept 循环 tick 与访问日志线程等常驻线程周期性调用（每次只读一个原子变量）。
pub fn reclaim_if_requested() -> bool {
    let gen = HEAP_RECLAIM_GEN.load(Ordering::Acquire);
    let seen = HEAP_RECLAIM_SEEN.with(|c| c.get());
    if gen == seen {
        return false;
    }
    HEAP_RECLAIM_SEEN.with(|c| c.set(gen));
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
    true
}

/// 在所有 tokio 工作线程上执行一次 mimalloc 强制回收（跨线程释放的页滞留在线程堆中）。
/// `workers` 为运行时实际工作线程数（`AppState::workers`），保证 Barrier 恰好覆盖全部工作线程。
pub(crate) async fn collect_worker_heaps(workers: usize) {
    let n = workers.clamp(1, 64);
    let barrier = Arc::new(tokio::sync::Barrier::new(n));
    let mut tasks = Vec::with_capacity(n);
    for _ in 0..n {
        let b = barrier.clone();
        tasks.push(tokio::spawn(async move {
            b.wait().await;
            unsafe {
                libmimalloc_sys::mi_collect(true);
            }
        }));
    }
    // 极端情况下若有工作线程被长任务占满导致屏障迟迟不齐，最多等 15 秒，不阻塞维护循环。
    let joined = async {
        for t in tasks {
            let _ = t.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(15), joined).await.is_err() {
        tracing::debug!("工作线程堆回收等待屏障超时（跳过本轮）");
    }
}

/// 周期维护：每 5 秒推进 moka 淘汰/TTL 回收并清理内存限频表；工作线程堆回收由
/// `maintenance(tick)` 按每 12 个周期（60 秒）执行一次，避免空闲时也每 5 秒全体停顿一次。
pub(crate) fn spawn_maintenance(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut tick: u64 = 0;
        loop {
            state.maintenance(tick).await;
            tick = tick.wrapping_add(1);
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// 每日任务调度：站点时区 03:00 之后第一次检查时触发 `action.cron.daily`，每天一次。
/// 触发记录存 `options.cron.last_daily`（YYYY-MM-DD，站点时区），重启不重复。
pub(crate) fn spawn_daily_cron(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        loop {
            run_daily_cron_if_due(&state).await;
            run_hourly_cron_if_due(&state).await;
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    });
}

pub(crate) async fn run_daily_cron_if_due(state: &Arc<AppState>) {
    let tz_name = state.site_opts().tz_name();
    let Ok(tz) = pagella_core::util::tz_parse(&tz_name) else {
        return;
    };
    let ts = now();
    let today = pagella_core::util::fmt_local(ts, tz, "%Y-%m-%d");
    let hour: u32 = pagella_core::util::fmt_local(ts, tz, "%H")
        .parse()
        .unwrap_or(0);
    if hour < 3 {
        return;
    }
    let last = repo::opt_get(&state.db, "cron.last_daily")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if last == today {
        return;
    }
    // 先落标记再触发：避免多进程/重启时重复执行。
    if repo::opt_set(&state.db, "cron.last_daily", &today).await.is_err() {
        return;
    }
    state
        .plugins
        .run_action(
            "action.cron.daily",
            &state.db,
            &serde_json::json!({ "ts": ts }).to_string(),
        )
        .await;
    let _ = state.refresh_site().await;
}

/// 每小时任务：距上次触发满 3600 秒时触发 `action.cron.hourly`，记录 `options.cron.last_hourly`（unix 秒）。
pub(crate) async fn run_hourly_cron_if_due(state: &Arc<AppState>) {
    if !state.plugins.has_hook("action.cron.hourly") {
        return;
    }
    let ts = now();
    let last: i64 = repo::opt_get(&state.db, "cron.last_hourly")
        .await
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    if ts - last < 3600 {
        return;
    }
    // 先落标记再触发：避免多进程/重启时重复执行。
    if repo::opt_set(&state.db, "cron.last_hourly", &ts.to_string()).await.is_err() {
        return;
    }
    state
        .plugins
        .run_action(
            "action.cron.hourly",
            &state.db,
            &serde_json::json!({ "ts": ts }).to_string(),
        )
        .await;
}

pub(crate) async fn shutdown_signal() {
    let ctrl_c = async {
        // 注册失败（如无 TTY 终端）时 pending 而非立即就绪：否则 server 一启动就触发停机。
        match tokio::signal::ctrl_c().await {
            Ok(()) => {}
            Err(e) => {
                tracing::error!("注册 Ctrl-C 信号失败，已忽略此信号源：{e}");
                std::future::pending::<()>().await
            }
        }
    };
    #[cfg(unix)]
    let terminate = async {
        // 注册失败同理 pending，绝不立即返回就绪（审计 #5）。
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!("注册 SIGTERM 失败，已忽略此信号源：{e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    // 记录信号到达时刻供 serve 的 30s 排空硬上限计算（审计 #5）。
    let _ = SHUTDOWN_AT.set(Instant::now());
    tracing::info!("收到退出信号，优雅停机中");
}

/// 管理端提取当前登录用户（仅后台使用）。
pub async fn current_admin_user(st: &AppState, headers: &axum::http::HeaderMap) -> Option<(User, String)> {
    let sid = http_util::cookie_value(headers, SID_COOKIE)?;
    let id_hash = session_id_hash(&sid);
    let t = now();
    let sess = repo::session_get(&st.db, &id_hash).await.ok()??;
    let max_slide = st.cfg.security.session_ttl_days as i64 * 86400;
    let max_abs = st.cfg.security.session_absolute_days as i64 * 86400;
    if t > sess.expires_at || t > sess.created_at + max_abs {
        let _ = repo::session_delete(&st.db, &id_hash).await;
        return None;
    }
    let user = repo::user_by_id(&st.db, sess.user_id).await.ok()??;
    if user.activated == 0 || user.role == "visitor" {
        return None;
    }
    // 滑动续期：每 60 秒最多写一次
    if t - sess.last_seen_at >= 60 {
        let _ = max_slide;
        let _ = repo::session_touch(&st.db, &id_hash).await;
    }
    Some((user, id_hash))
}
