use super::*;

pub struct AppState {
    /// 评论写入队列（组提交：并发提交时由 `comment_writer_loop` 合并为一个事务落库）。
    pub comment_tx: tokio::sync::mpsc::Sender<CommentJob>,
    pub cfg: Config,
    pub db: Db,
    pub cache: PageCache,
    pub themes: ThemeEngine,
    pub plugins: PluginEngine,
    /// 安装根 `/opt/pagella`（数据目录 `var` 的上一级）。
    pub root_dir: PathBuf,
    /// 资源目录：`<root>/usr` —— 默认主题与用户主题同在 `themes/`，内置插件与用户插件同在 `plugins/`。
    pub usr_dir: PathBuf,
    /// 数据目录：`<root>/var`（数据库、static、media、cache、backups 均在其下）。
    pub data_dir: PathBuf,
    pub static_dir: PathBuf,
    pub media_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub plugins_dir: PathBuf,
    pub backups_dir: PathBuf,
    /// 站点选项快照：`Arc` 共享，`site_opts()` 只做原子引用计数自增，不再每请求深拷贝 HashMap。
    pub site: RwLock<Arc<SiteOptions>>,
    /// 站点选项 epoch 的原子镜像（`refresh_site` 写入新快照后同步更新）：
    /// 线程本地路径索引用原子读校验版本，热路径不再进入全局 RwLock。
    pub site_epoch_fast: AtomicI64,
    /// 站点选项快照的刷新代数：每次 `refresh_site` 都递增（即使 epoch 未变，如恢复备份），
    /// 线程本地站点快照以它校验，保证与 `site_opts()` 语义一致（不会读到旧配置）。
    pub site_gen: AtomicU64,
    /// 启动时确定的 schema 版本（迁移后不再变化，`/healthz` 直接读快照，省一次 `PRAGMA user_version`）。
    pub schema_version: u32,
    /// 公开页按天派生的 (day, nonce, csrf_token) 缓存：同一天内所有匿名请求复用，
    /// 避免每请求两次 HMAC-SHA256 + hex 分配；`Arc<str>` 使每请求只做引用计数克隆。
    pub day_tokens: RwLock<(i64, Arc<str>, Arc<str>)>,
    /// 侧栏小工具数据快照：(content_epoch, 构建时间, widgets JSON)；Value 以 Arc 共享，渲染时不再深拷贝。
    pub widgets_cache: RwLock<Option<(i64, i64, Arc<Value>)>>,
    /// 小工具区域渲染结果缓存（按 epoch 版本；内置小工具 + 自定义 HTML，不含插件区域输出）。
    pub widget_html: RwLock<(i64, HashMap<String, Arc<str>>)>,
    /// 内容页数据包缓存（按 epoch；key = 内容 id，包内含 modified_at 校验）：
    /// 分类/标签、自定义字段、上一篇/下一篇、SEO/JSON-LD 等稳定数据，每次重渲染免重复查询与计算。
    pub content_bundles: RwLock<(i64, HashMap<i64, Arc<render_public::ContentBundle>>)>,
    /// 评论提交用的文章信息缓存（按 epoch；id → 标题/跳转地址/是否可评论）：评论提交不查内容与分类表。
    pub comment_posts: RwLock<(i64, HashMap<i64, Arc<CommentPostInfo>>)>,
    /// 文章目录（TOC）缓存：`(content_id, modified_at)` → 解析结果；内容不变时免去每次渲染扫描整篇 HTML。
    pub toc_cache: RwLock<HashMap<(i64, i64), Arc<Vec<serde_json::Value>>>>,
    /// 文章浏览计数内存缓冲：内容 id → 尚未落盘的增量（由维护任务周期批量写库，渲染路径不再拿写锁）。
    pub views_pending: Mutex<HashMap<i64, i64>>,
    /// 有效访问路径 → 内容 id 的内存索引（按 content_epoch 缓存；写路径变更后下次访问自动重建）。
    pub permalink_index: RwLock<Option<(i64, Arc<HashMap<String, i64>>)>>,
    /// 每条内容的评论版本号：评论增/删/审核后按 2 秒窗口去抖递增，仅使该内容页的 moka 键失效。
    pub comment_vers: RwLock<CommentVers>,
    /// 列表页（首页/分类/标签/归档）缓存版本：评论写入或浏览计数落盘时按 2 秒去抖递增，
    /// 版本变化即失效全部列表缓存（键为 `l:...:-:l{ver}`）。
    /// 旧实现用 `now() / 5` 时间桶：低频站每 5 秒必换新键，列表页命中率约 0 且过期条目滞留到容量淘汰。
    pub(crate) list_ver: AtomicU64,
    pub(crate) list_ver_pending_at: AtomicI64,
    pub(crate) list_ver_applied_at: AtomicI64,
    pub(crate) list_ver_lock: Mutex<()>,
    /// tokio 工作线程数（`server.workers=0` 时取 CPU 核数）：渲染并发闸门自动值与此一致。
    pub workers: usize,
    /// 空闲检测状态：(上次维护看到的请求计数, 连续无新请求的 tick 数)。维护任务每 5 秒更新。
    pub(crate) idle_probe: Mutex<(u64, u32)>,
    /// 静态落盘后台队列（去重 + 防抖 + 单飞，独立线程执行）。
    pub rebuild_q: Mutex<static_pages::RebuildQueue>,
    /// argon2 口令校验/哈希的全局并发闸门（防并发放大）。
    pub pw_sem: Arc<tokio::sync::Semaphore>,
    /// 动态渲染并发闸门：缓存未命中时限制同时渲染/压缩的请求数，避免高并发下瞬时内存随并发线性放大。
    pub render_sem: Arc<tokio::sync::Semaphore>,
    pub started_at: i64,
    pub req_counter: AtomicU64,
    pub stats: Metrics,
    pub mem: Mutex<MemState>,
}

impl AppState {
    /// 启动装配：建目录（释放内嵌默认主题/内置插件）、连库迁移、加载选项/主题/插件/缓存。
    pub async fn bootstrap(cfg: Config) -> Result<Arc<AppState>> {
        crate::render_public::set_page_cache_control(cfg.cache.page_max_age_secs);
        let db_path = PathBuf::from(&cfg.database.path);
        let data_dir = cfg.data_dir();
        let root_dir = cfg.root_dir();
        let static_dir = PathBuf::from(&cfg.cache.static_dir);
        let media_dir = PathBuf::from(&cfg.media.dir);
        let usr_dir = cfg.resources_dir();
        let themes_dir = usr_dir.join("themes");
        let plugins_dir = usr_dir.join("plugins");
        let backups_dir = data_dir.join("backups");
        for d in [
            &data_dir,
            &static_dir,
            &media_dir,
            &usr_dir,
            &themes_dir,
            &plugins_dir,
            &backups_dir,
            &backups_dir.join("theme"),
            &data_dir.join("cache").join("plugin-logs"),
        ] {
            std::fs::create_dir_all(d).with_context(|| format!("创建目录失败: {}", d.display()))?;
        }
        // 目录演进兼容（开发期一次性迁移）：
        // - 0.7.3 及更早：用户主题/插件在数据目录 var/themes、var/plugins；
        // - 0.9.x：统一在安装根 usr/（usr/themes、usr/plugins）；
        // - 0.9.10 起：改名 resources/（resources/themes、resources/plugins），旧 usr/ 自动搬入。
        // 同 id 保留新目录现有版本；空旧目录自动删除。
        migrate_legacy_usr(&data_dir.join("themes"), &themes_dir);
        migrate_legacy_usr(&data_dir.join("plugins"), &plugins_dir);
        // 释放内嵌的默认主题 default 与内置插件（用户改过的文件不覆盖）
        migrate_legacy_usr(&root_dir.join("usr").join("themes"), &themes_dir);
        migrate_legacy_usr(&root_dir.join("usr").join("plugins"), &plugins_dir);
        builtin::ensure_builtin_usr(&usr_dir)?;
        let db = Db::connect_with(
            std::path::Path::new(&cfg.database.path),
            cfg.database.busy_timeout_ms,
            cfg.database.write_lock_timeout_ms,
        )
        .await?;
        let schema = db.migrate().await?;
        tracing::info!("数据库就绪：{}（schema {}）", db_path.display(), schema);
        repo::opt_ensure_defaults(&db).await?;
        let site = SiteOptions::load(&db).await?;
        let site_epoch_init = site.epoch();
        let public_base = if !site.get("site_url").trim().is_empty() {
            site.get("site_url").trim().to_string()
        } else {
            cfg.server.public_url.clone()
        };
        let tz = site.tz_name();
        let active_theme = site.theme();
        let theme_overrides = collect_theme_overrides(&site, &active_theme);
        let themes = ThemeEngine::load(
            themes_dir.clone(),
            backups_dir.join("theme"),
            &active_theme,
            &public_base,
            &tz,
            &theme_overrides,
        )
        .with_context(|| format!("加载主题失败（激活主题 {active_theme}）"))?;
        let plugins = PluginEngine::new(plugins_dir.clone(), data_dir.clone());
        plugins.set_policy(cfg.plugin.env_allow.clone(), cfg.plugin.http_allow.clone());
        plugins.set_mail(cfg.mail.clone());
        let enabled = plugins.reload(&db).await?;
        tracing::info!("插件：已启用且可执行 {enabled} 个");
        let cache = PageCache::new(cfg.cache.cache_max_bytes);
        // 渲染并发闸门：自动值 = 工作线程数 ×2（夹在 2..=16）。旧实现固定 32，实测满载仅用 1.6–4.5 核，
        // 32 路并发渲染/压缩把峰值内存抬高到缓存量数十倍，收紧到线程数两倍以内不损吞吐（见 0.8.2 实测）。
        let workers = if cfg.server.workers > 0 {
            cfg.server.workers
        } else {
            std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4)
        };
        let render_permits = if cfg.cache.render_max_concurrency > 0 {
            cfg.cache.render_max_concurrency.clamp(1, 256)
        } else {
            (workers.saturating_mul(2)).clamp(2, 16)
        };
        let pw_permits = cfg.security.argon2_max_concurrency.clamp(1, 64);
        let (comment_tx, comment_rx) = tokio::sync::mpsc::channel::<CommentJob>(1024);
        tokio::spawn(comment_writer_loop(db.clone(), comment_rx));
        let state = Arc::new(AppState {
            comment_tx,
            cfg,
            db,
            cache,
            themes,
            plugins,
            root_dir,
            usr_dir,
            data_dir,
            static_dir,
            media_dir,
            themes_dir,
            plugins_dir,
            backups_dir,
            site_epoch_fast: AtomicI64::new(site_epoch_init),
            site_gen: AtomicU64::new(0),
            site: RwLock::new(Arc::new(site)),
            schema_version: schema,
            day_tokens: RwLock::new((0, Arc::from(""), Arc::from(""))),
            widgets_cache: RwLock::new(None),
            widget_html: RwLock::new((0, HashMap::new())),
            content_bundles: RwLock::new((0, HashMap::new())),
            comment_posts: RwLock::new((0, HashMap::new())),
            toc_cache: RwLock::new(HashMap::new()),
            views_pending: Mutex::new(HashMap::new()),
            permalink_index: RwLock::new(None),
            comment_vers: RwLock::new(CommentVers::default()),
            list_ver: AtomicU64::new(0),
            list_ver_pending_at: AtomicI64::new(0),
            list_ver_applied_at: AtomicI64::new(0),
            list_ver_lock: Mutex::new(()),
            workers,
            idle_probe: Mutex::new((0, 0)),
            rebuild_q: Mutex::new(static_pages::RebuildQueue::default()),
            pw_sem: Arc::new(tokio::sync::Semaphore::new(pw_permits)),
            render_sem: Arc::new(tokio::sync::Semaphore::new(render_permits)),
            started_at: now(),
            req_counter: AtomicU64::new(0),
            stats: Metrics::default(),
            mem: Mutex::new(MemState::default()),
        });
        // 插件注册表镜像（自定义类型/分类法/定时任务）+ 主题受控数据后端（持弱引用，避免状态环）。
        site_ext::refresh_registry(&state);
        state.themes.set_backend(site_ext::theme_backend(&state));
        Ok(state)
    }

    pub fn site_opts(&self) -> Arc<SiteOptions> {
        self.site.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 借用当前线程缓存的站点选项快照：选项 epoch 未变时零锁、零引用计数操作；
    /// 选项刷新后各线程按需重新加载一次。闭包内只能读取字段（不得再次刷新站点选项）。
    pub fn with_site<R>(&self, f: impl FnOnce(&SiteOptions) -> R) -> R {
        let g = self.site_gen.load(Ordering::Acquire);
        let fresh = TLS_SITE.with(|c| matches!(c.borrow().as_ref(), Some((tg, _)) if *tg == g));
        if !fresh {
            // 先读代数再读快照：即使期间发生刷新，旧代数标签也只会让下次重建，不会把新代数贴到旧快照上。
            let arc = self
                .site
                .read()
                .unwrap_or_else(|err| err.into_inner())
                .clone();
            TLS_SITE.with(|c| {
                *c.borrow_mut() = Some((g, arc));
            });
        }
        TLS_SITE.with(|c| {
            let b = c.borrow();
            match b.as_ref() {
                Some((_, s)) => f(s),
                None => {
                    // 上面已写入快照；此处仅为不依赖 unwrap/expect 的安全兜底。
                    let arc = self.site.read().unwrap_or_else(|err| err.into_inner());
                    f(&arc)
                }
            }
        })
    }

    /// 公开页按天派生的 nonce 与 CSRF 令牌（同一天内缓存于内存，每请求零 HMAC 计算，
    /// 返回 `Arc<str>`：热路径只做引用计数克隆）。
    pub fn public_day_tokens(&self) -> (Arc<str>, Arc<str>) {
        let t = now();
        let day = t - t.rem_euclid(86400);
        {
            let g = self.day_tokens.read().unwrap_or_else(|e| e.into_inner());
            if g.0 == day {
                return (g.1.clone(), g.2.clone());
            }
        }
        let nonce: Arc<str> = Arc::from(crate::http_util::page_nonce_day(&self.cfg.security.secret_key, day));
        let csrf: Arc<str> = Arc::from(crate::http_util::make_csrf_stateless_day(&self.cfg.security.secret_key, day));
        *self.day_tokens.write().unwrap_or_else(|e| e.into_inner()) = (day, nonce.clone(), csrf.clone());
        (nonce, csrf)
    }

    /// 记录一次文章浏览（仅内存计数，不拿数据库写锁；由 `flush_views` 周期批量落盘）。
    pub fn record_view(&self, id: i64) {
        let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
        *g.entry(id).or_insert(0) += 1;
    }

    /// 该内容尚未落盘的浏览增量（渲染页面时叠加到 DB 值上，保证展示值不因批量落盘而回退）。
    pub fn pending_views(&self, id: i64) -> i64 {
        self.views_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .copied()
            .unwrap_or(0)
    }

    /// 把内存里累计的浏览增量批量落盘（单写锁 + 单事务）。失败时把增量放回缓冲，下次重试。
    pub async fn flush_views(&self) {
        let batch: Vec<(i64, i64)> = {
            let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_empty() {
                return;
            }
            g.drain().collect()
        };
        match repo::add_views_batch(&self.db, &batch).await {
            Ok(()) => {
                // 浏览数已写入 DB：列表卡片展示的 views 变了，按 2 秒去抖刷新列表缓存版本。
                if !batch.is_empty() {
                    self.bump_list_ver();
                }
            }
            Err(e) => {
                let mut g = self.views_pending.lock().unwrap_or_else(|e| e.into_inner());
                for (id, n) in batch {
                    *g.entry(id).or_insert(0) += n;
                }
                tracing::warn!("views 批量落盘失败（下次重试）: {e:#}");
            }
        }
    }

    /// 把一条评论交给组提交写者并等待落库结果（返回新评论 id）。
    /// 高并发时多条评论自动合并为一个事务；低并发时等价于单条写入。
    pub async fn submit_comment(&self, input: repo::CommentInput) -> Result<i64, String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.comment_tx
            .send(CommentJob { input, reply })
            .await
            .map_err(|_| "评论写入队列不可用".to_string())?;
        rx.await.map_err(|_| "评论写入任务已退出".to_string())?
    }

    /// 有效访问路径 → 内容 id 索引（自定义链接、日期式、`.html` 后缀统一在此解析）。
    pub async fn path_index(&self) -> Arc<HashMap<String, i64>> {
        self.path_index_versioned().await.1
    }

    /// 带 epoch 的路径索引：供线程本地缓存与调用方按 epoch 校验。
    pub async fn path_index_versioned(&self) -> (i64, Arc<HashMap<String, i64>>) {
        let epoch = self.with_site(|site| site.epoch());
        if let Some((e, idx)) = self.permalink_index.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *e == epoch {
                return (*e, idx.clone());
            }
        }
        let built = Arc::new(render_public::build_path_index(self).await);
        {
            let mut g = self.permalink_index.write().unwrap_or_else(|e| e.into_inner());
            let newer = match g.as_ref() {
                Some((e, _)) => *e <= epoch,
                None => true,
            };
            if newer {
                *g = Some((epoch, built.clone()));
            }
        }
        (epoch, built)
    }

    /// 路径 → 内容 id 查询（公开页路由热路径）：稳态直接查线程本地索引快照，
    /// 零全局锁、零 Arc 克隆；epoch 变化后首个请求重建/刷新本线程快照。
    pub async fn lookup_path(&self, path: &str) -> Option<i64> {
        let e = self.site_epoch_fast.load(Ordering::Acquire);
        let hit = TLS_PATH_INDEX.with(|c| {
            let b = c.borrow();
            match b.as_ref() {
                Some((te, idx)) if *te == e => Some(idx.get(path).copied()),
                _ => None,
            }
        });
        if let Some(v) = hit {
            return v;
        }
        let (e2, idx) = self.path_index_versioned().await;
        let out = idx.get(path).copied();
        TLS_PATH_INDEX.with(|c| {
            *c.borrow_mut() = Some((e2, idx));
        });
        out
    }

    /// 重新读取 options；仅当主题或其覆盖项变化时才重建主题运行时。
    pub async fn refresh_site(&self) -> Result<SiteOptions> {
        let s = SiteOptions::load(&self.db).await?;
        // 审计 #7：epoch 变化不再全清页面缓存。页面/搜索缓存键均含 epoch
        //（render_public 缓存键构造：`p:<epoch>:...` / `s:<epoch>:...`），
        // 旧键自然不可达；内存靠 moka 容量淘汰回收（weighted_size 上界），
        // KeyRegistry 精确失效（cache.rs invalidate_group）处理评论等定向失效。
        // 全清会让每次保存（bump_epoch→refresh_site）把整站热点缓存清空、引发集体回源。
        let new_epoch = s.epoch();
        let old_snapshot = self.site_opts();
        let need_theme = old_snapshot.theme() != s.theme()
            || collect_theme_overrides(&old_snapshot, &old_snapshot.theme())
                != collect_theme_overrides(&s, &s.theme());
        *self.site.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(s.clone());
        // 先写快照再发布 epoch/代数（Release）：读到新版本的线程必然看到新快照。
        self.site_epoch_fast.store(new_epoch, Ordering::Release);
        self.site_gen.fetch_add(1, Ordering::AcqRel);
        if need_theme {
            let _ = self.reload_theme();
        }
        Ok(s)
    }

    /// `content_epoch += 1`（不 invalidate_all；旧缓存条目靠 key 中的 epoch 自然失效）。
    pub async fn bump_epoch(&self) -> Result<i64> {
        let e = repo::opt_incr_epoch(&self.db).await? as i64;
        let _ = self.refresh_site().await;
        Ok(e)
    }

    pub fn reload_theme(&self) -> Result<()> {
        let site = self.site_opts();
        let slug = site.theme();
        let overrides = collect_theme_overrides(&site, &slug);
        self.themes.reload(&slug, &overrides)
    }

    pub async fn reload_plugins(&self) -> Result<usize> {
        let n = self.plugins.reload(&self.db).await?;
        site_ext::refresh_registry(self);
        Ok(n)
    }

    /// 内容级评论版本号（moka 缓存键的一部分）。未评论过的内容为 0。
    /// 评论高峰时版本号按 2 秒窗口去抖，窗口内的待生效写入在读取时惰性递增；
    /// 递增生效时立即失效该内容页的旧缓存键（不等容量淘汰）。
    pub fn comment_ver(&self, cid: i64) -> u64 {
        let t = now();
        let (ver, settled) = {
            let g = self.comment_vers.read().unwrap_or_else(|e| e.into_inner());
            match g.map.get(&cid) {
                None => return 0,
                Some(cv) => (cv.ver, cv.pending_at <= cv.applied_at || t - cv.applied_at < COMMENT_VER_DEBOUNCE_SECS),
            }
        };
        if settled {
            return ver;
        }
        let (v, applied_now) = {
            let mut g = self.comment_vers.write().unwrap_or_else(|e| e.into_inner());
            g.get(cid, t)
        };
        if applied_now {
            self.cache.invalidate_group(cid);
        }
        v
    }

    /// 列表页缓存版本：读取时若有待生效写入且距上次生效已过防抖窗口，先推进版本并清空列表缓存。
    /// 快路径只做三次原子读，不进入锁。
    pub fn list_cache_ver(&self) -> u64 {
        let v = self.list_ver.load(Ordering::Acquire);
        let pending = self.list_ver_pending_at.load(Ordering::Relaxed);
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        if pending <= applied {
            return v;
        }
        if now() - applied < COMMENT_VER_DEBOUNCE_SECS {
            return v;
        }
        self.apply_list_ver()
    }

    /// 在锁内复查后推进列表版本并失效全部列表缓存（惰性生效路径与窗口外立即生效路径共用）。
    fn apply_list_ver(&self) -> u64 {
        let _g = self.list_ver_lock.lock().unwrap_or_else(|e| e.into_inner());
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        let pending = self.list_ver_pending_at.load(Ordering::Relaxed);
        let t = now();
        if pending > applied && (applied == 0 || t - applied >= COMMENT_VER_DEBOUNCE_SECS) {
            let nv = self.list_ver.fetch_add(1, Ordering::AcqRel) + 1;
            self.list_ver_applied_at.store(t, Ordering::Release);
            self.cache.invalidate_list();
            return nv;
        }
        self.list_ver.load(Ordering::Acquire)
    }

    /// 登记一次列表内容变化（评论写入 / 浏览计数落盘）：窗口外立即生效，窗口内只记待生效。
    pub fn bump_list_ver(&self) {
        let t = now();
        let applied = self.list_ver_applied_at.load(Ordering::Relaxed);
        if applied == 0 || t - applied >= COMMENT_VER_DEBOUNCE_SECS {
            let _g = self.list_ver_lock.lock().unwrap_or_else(|e| e.into_inner());
            let t2 = now();
            let applied2 = self.list_ver_applied_at.load(Ordering::Relaxed);
            if applied2 == 0 || t2 - applied2 >= COMMENT_VER_DEBOUNCE_SECS {
                self.list_ver.fetch_add(1, Ordering::AcqRel);
                self.list_ver_applied_at.store(t2, Ordering::Release);
                self.list_ver_pending_at.store(t2, Ordering::Relaxed);
                self.cache.invalidate_list();
                return;
            }
            drop(_g);
            self.list_ver_pending_at.fetch_max(t, Ordering::Relaxed);
            return;
        }
        self.list_ver_pending_at.fetch_max(t, Ordering::Relaxed);
    }
}

