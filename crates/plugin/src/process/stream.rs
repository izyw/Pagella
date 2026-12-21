use super::*;

// ---------------------------------------------------------------------------
// 常驻工作进程（stream = true）
// ---------------------------------------------------------------------------

/// 一个常驻工作进程：stdin 逐行写请求/回调结果，stdout 逐行读响应/回调请求。
pub(crate) struct Worker {
    /// 仅用于保活与 kill_on_drop（丢弃即杀进程）。
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<std::sync::Mutex<String>>,
    last_used: std::time::Instant,
    /// 该工作进程的管道句柄所属的 tokio runtime（子进程 IO 只能在其创建时的 runtime 上轮询）。
    rt_id: tokio::runtime::Id,
}

pub(crate) struct StreamPool {
    pub(crate) spec: ProcSpec,
    pub(crate) dir: PathBuf,
    pub(crate) plugin_id: String,
    /// 空闲工作进程（LIFO 复用，最近释放的先复用；空闲过久的在 checkout 时回收）。
    pub(crate) idle: std::sync::Mutex<Vec<Worker>>,
    /// 池的宿主 runtime（首次借出时记录）：只有同一 runtime 的调用才走空闲池复用；
    /// 其它 runtime（静态重建线程 / 主题查询线程的临时 current_thread runtime）使用一次性的
    /// 临时工作进程，用完即杀，绝不让跨 runtime 的管道句柄进入空闲池。
    pub(crate) home_rt: std::sync::Mutex<Option<tokio::runtime::Id>>,
    /// 并发名额：最多 MAX_STREAM_WORKERS 个进程同时存在（含空闲）。
    pub(crate) permits: Arc<Semaphore>,
    pub(crate) worker_seq: AtomicU64,
}

/// 借出的工作进程槽位：正常结束调用 `release()` 归还；未归还即 drop（超时/取消/出错）
/// 时由 `kill_on_drop(true)` 杀掉子进程并释放并发名额。
pub(crate) struct Slot<'a> {
    worker: Option<Worker>,
    _permit: OwnedSemaphorePermit,
    pool: &'a StreamPool,
}

impl Slot<'_> {
    fn release(&mut self) {
        if let Some(mut w) = self.worker.take() {
            w.last_used = std::time::Instant::now();
            let same_rt = tokio::runtime::Handle::try_current()
                .map(|h| h.id() == w.rt_id)
                .unwrap_or(false);
            if same_rt {
                let mut idle = match self.pool.idle.lock() {
                    Ok(g) => g,
                    Err(poison) => poison.into_inner(),
                };
                idle.push(w);
            }
            // 不同 runtime：drop(w) 由 kill_on_drop 结束这个临时工作进程。
        }
    }
}

impl StreamPool {
    async fn checkout(&self) -> Result<Slot<'_>, String> {
        let cur_rt = tokio::runtime::Handle::current().id();
        let use_pool = {
            let mut home = match self.home_rt.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            if home.is_none() {
                *home = Some(cur_rt);
            }
            *home == Some(cur_rt)
        };
        let permit = self
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "插件工作进程池已关闭".to_string())?;
        let mut reused: Option<Worker> = None;
        if use_pool {
            let mut idle = match self.idle.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            let now_m = std::time::Instant::now();
            while let Some(w) = idle.pop() {
                if w.rt_id != cur_rt
                    || now_m.duration_since(w.last_used) > Duration::from_secs(STREAM_IDLE_SECS)
                {
                    // 跨 runtime 或空闲过久：drop 触发 kill_on_drop 回收进程
                    drop(w);
                    continue;
                }
                reused = Some(w);
                break;
            }
        }
        let worker = match reused {
            Some(w) => w,
            None => spawn_worker(&self.spec, &self.dir, &self.plugin_id, self.worker_seq.fetch_add(1, Ordering::Relaxed))?,
        };
        Ok(Slot { worker: Some(worker), _permit: permit, pool: self })
    }
}

/// 启动一个常驻工作进程（stdin/stdout/stderr 全部 piped；stderr 后台异步排空，避免管道写满阻塞）。
pub(crate) fn spawn_worker(spec: &ProcSpec, dir: &Path, plugin_id: &str, seq: u64) -> Result<Worker, String> {
    let mut child = base_command(spec, dir, plugin_id, true)
        .spawn()
        .map_err(|e| format!("启动 {} 失败: {e}", spec.program))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("无法打开 {} 的 stdin", spec.program))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("无法打开 {} 的 stdout", spec.program))?;
    let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut er) = child.stderr.take() {
        let buf = stderr_buf.clone();
        tokio::spawn(async move {
            let mut tmp = [0u8; 1024];
            loop {
                match er.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut g = match buf.lock() {
                            Ok(g) => g,
                            Err(poison) => poison.into_inner(),
                        };
                        if g.len() < 2048 {
                            g.push_str(&String::from_utf8_lossy(&tmp[..n]));
                        }
                    }
                }
            }
        });
    }
    tracing::debug!("插件 {plugin_id} 启动常驻工作进程 #{seq}（pid={:?}）", child.id());
    Ok(Worker {
        _child: child,
        stdin,
        stdout: BufReader::new(stdout),
        stderr: stderr_buf,
        last_used: std::time::Instant::now(),
        rt_id: tokio::runtime::Handle::current().id(),
    })
}

pub(crate) async fn write_line<W: AsyncWrite + Unpin>(w: &mut W, line: &str) -> Result<(), String> {
    w.write_all(line.as_bytes())
        .await
        .map_err(|e| format!("写入工作进程 stdin 失败: {e}"))?;
    w.write_all(b"\n")
        .await
        .map_err(|e| format!("写入工作进程 stdin 失败: {e}"))?;
    w.flush().await.map_err(|e| format!("刷新工作进程 stdin 失败: {e}"))?;
    Ok(())
}

/// 从流式 stdout 读一行（不带换行符），长度上限 `cap` 字节；EOF 且无数据时返回 `Ok(None)`。
pub(crate) async fn read_line_limited<R: AsyncBufRead + Unpin>(r: &mut R, cap: usize) -> Result<Option<String>, String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let avail = r
            .fill_buf()
            .await
            .map_err(|e| format!("读取工作进程 stdout 失败: {e}"))?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).to_string()));
        }
        if let Some(pos) = avail.iter().position(|b| *b == b'\n') {
            if buf.len() + pos > cap {
                return Err(format!("响应超过上限 {cap} 字节"));
            }
            buf.extend_from_slice(&avail[..pos]);
            let consumed = pos + 1;
            r.consume(consumed);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).to_string()));
        }
        if buf.len() + avail.len() > cap {
            return Err(format!("响应超过上限 {cap} 字节"));
        }
        let n = avail.len();
        buf.extend_from_slice(avail);
        r.consume(n);
    }
}

/// 执行工作进程发来的一个宿主回调，返回 `{id, ok, value|error}`。
pub(crate) async fn run_callback(host: &dyn HostApi, call: &Value) -> Value {
    let id = call.get("id").cloned().unwrap_or(Value::Null);
    let op = call.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let s = |k: &str| call.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    let res: Result<Value, String> = match op {
        "kv_get" => {
            let key = s("key").unwrap_or_default();
            host.kv_get(&key).await.map(|v| match v {
                Some(s) => Value::String(s),
                None => Value::Null,
            })
        }
        "kv_set" => {
            let key = s("key").unwrap_or_default();
            let val = match call.get("value") {
                Some(Value::String(x)) => x.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            host.kv_set(&key, &val).await.map(|_| Value::Null)
        }
        "kv_incr" => {
            let key = s("key").unwrap_or_default();
            let delta = call
                .get("delta")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok())))
                .unwrap_or(1);
            host.kv_incr(&key, delta).await.map(Value::from)
        }
        "kv_delete" => {
            let key = s("key").unwrap_or_default();
            host.kv_delete(&key).await.map(|_| Value::Null)
        }
        "kv_list" => {
            let prefix = s("prefix").unwrap_or_default();
            host.kv_list_prefix(&prefix).await.map(|rows| {
                let mut m = serde_json::Map::new();
                for (k, v) in rows {
                    m.insert(k, Value::String(v));
                }
                Value::Object(m)
            })
        }
        "http_get" => {
            let url = s("url").unwrap_or_default();
            // 统一校验：白名单（名单为空时允公网域名、拒私网）+ 私网封堵 + DNS 解析结果校验；
            // 错误文案沿用旧格式「目标域名不在 plugin.http_allow 白名单内」，私网拒绝另写明原因。
            // 通过后宿主内置 http 客户端（httpc）还会按相同校验直连已校验 IP（防 rebinding），
            // 这里的校验错误由 host.http_get 内部统一返回，此处只负责提前拦截并保持文案格式。
            if !http_host_allowed(&url) {
                Err(format!("http_get 目标域名不在 plugin.http_allow 白名单内：{url}"))
            } else {
                match check_outbound_url(&url).await {
                    Ok(_) => host.http_get(&url).await.map(Value::String),
                    Err(e) if e.contains("白名单") => {
                        Err(format!("http_get 目标域名不在 plugin.http_allow 白名单内：{url}"))
                    }
                    Err(e) => Err(format!("http_get 已被拒绝：{e}")),
                }
            }
        }
        "http_post" => {
            let url = s("url").unwrap_or_default();
            let body = s("body").unwrap_or_default();
            if !http_host_allowed(&url) {
                Err(format!("http_post 目标域名不在 plugin.http_allow 白名单内：{url}"))
            } else {
                match check_outbound_url(&url).await {
                    Ok(_) => host.http_post(&url, &body).await.map(Value::String),
                    Err(e) if e.contains("白名单") => {
                        Err(format!("http_post 目标域名不在 plugin.http_allow 白名单内：{url}"))
                    }
                    Err(e) => Err(format!("http_post 已被拒绝：{e}")),
                }
            }
        }
        "mail_send" => {
            let to = s("to").unwrap_or_default();
            let subject = s("subject").unwrap_or_default();
            let body = s("body").unwrap_or_default();
            host.mail_send(&to, &subject, &body).await.map(|_| Value::Null)
        }
        // 其余扩展回调（query_posts / get_post / list_terms / get_user / entity_meta_* /
        // post_fields_set / task_* / http_request）统一交给宿主 `extended`（内部按能力校验）。
        other => {
            // 信封自身的 id/op 是协议字段（id 用于 call_result 配对），不能混进操作参数：
            // 否则 get_post / get_user 按 slug 查询时会被信封 id 误当成内容/用户主键。
            let mut args = call.clone();
            if let Some(obj) = args.as_object_mut() {
                obj.remove("id");
                obj.remove("op");
            }
            match host.extended(other, &args.to_string()).await {
                Ok(s) => match serde_json::from_str::<Value>(&s) {
                    Ok(v) => Ok(v),
                    Err(e) => Err(format!("宿主回调返回值不是合法 JSON: {e}")),
                },
                Err(e) => Err(e),
            }
        }
    };
    match res {
        Ok(value) => serde_json::json!({ "id": id, "ok": true, "value": value }),
        Err(e) => serde_json::json!({ "id": id, "ok": false, "error": e }),
    }
}

/// 解析子进程 stdout：执行 kv/log 副作用，并返回过滤钩子的改写结果。
pub(crate) async fn handle_output(host: &dyn HostApi, hook: &str, stdout: &str) -> Result<Option<String>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        // 裸文本：仅过滤钩子生效
        return Ok(if pagella_plugin_sdk::is_filter_hook(hook) {
            Some(trimmed.to_string())
        } else {
            None
        });
    };
    match v {
        Value::Object(map) => {
            if host.has_cap("kv") {
                if let Some(Value::Object(kvs)) = map.get("kv_set") {
                    for (k, v) in kvs {
                        let sv = v
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| v.to_string());
                        host.kv_set(k, &sv)
                            .await
                            .map_err(|e| format!("kv_set({k}) 失败: {e}"))?;
                    }
                }
                if let Some(Value::Object(kvs)) = map.get("kv_incr") {
                    for (k, v) in kvs {
                        let delta = v
                            .as_i64()
                            .or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok()))
                            .unwrap_or(0);
                        host.kv_incr(k, delta)
                            .await
                            .map_err(|e| format!("kv_incr({k}) 失败: {e}"))?;
                    }
                }
                if let Some(Value::Array(arr)) = map.get("kv_delete") {
                    for k in arr {
                        if let Some(ks) = k.as_str() {
                            host.kv_delete(ks)
                                .await
                                .map_err(|e| format!("kv_delete({ks}) 失败: {e}"))?;
                        }
                    }
                }
            }
            if let Some(logs) = map.get("log") {
                match logs {
                    Value::Array(arr) => {
                        for item in arr {
                            let (level, msg) = match item {
                                Value::String(s) => ("info".to_string(), s.clone()),
                                Value::Object(m) => (
                                    m.get("level").and_then(|x| x.as_str()).unwrap_or("info").to_string(),
                                    m.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                ),
                                _ => continue,
                            };
                            host.log(&level, &msg);
                        }
                    }
                    Value::String(s) => host.log("info", s),
                    _ => {}
                }
            }
            if let Some(out) = map.get("output") {
                return Ok(match out {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_string()),
                });
            }
            // 简写：直接返回载荷对象（如 {"html": "..."} / {"title": "..."}）
            let payload_like = map
                .keys()
                .any(|k| matches!(k.as_str(), "html" | "title" | "text" | "xml" | "excerpt"));
            if payload_like {
                Ok(Some(trimmed.to_string()))
            } else {
                Ok(None)
            }
        }
        Value::String(s) => Ok(Some(s)),
        Value::Null => Ok(None),
        other => Ok(Some(other.to_string())),
    }
}

impl ProcessPlugin {
    /// 常驻模式：借一个工作进程，逐行收发；支持回调行；正常拿到最终响应后归还进程。
    async fn call_stream(
        &self,
        pool: &StreamPool,
        host: &dyn HostApi,
        hook: &str,
        input: &str,
    ) -> Result<Option<String>, String> {
        let mut slot = pool.checkout().await?;
        let worker = slot
            .worker
            .as_mut()
            .ok_or_else(|| "插件工作进程未就绪".to_string())?;
        let req = build_request(host, &self.plugin_id, hook, input, true).await;
        write_line(&mut worker.stdin, &req).await?;
        let mut calls = 0usize;
        loop {
            let line = match read_line_limited(&mut worker.stdout, MAX_STDOUT_BYTES).await? {
                Some(l) => l,
                None => {
                    let tail = match worker.stderr.lock() {
                        Ok(g) => g.trim().to_string(),
                        Err(poison) => poison.into_inner().trim().to_string(),
                    };
                    let tail: String = tail.chars().take(300).collect();
                    return Err(format!(
                        "工作进程意外退出（{}）",
                        if tail.is_empty() { "stderr 为空".to_string() } else { tail }
                    ));
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                if let Some(call) = map.get("call") {
                    calls += 1;
                    if calls > MAX_CALLBACKS_PER_CALL {
                        return Err(format!("单次调用宿主回调超过上限 {MAX_CALLBACKS_PER_CALL} 次"));
                    }
                    let reply = serde_json::json!({ "call_result": run_callback(host, call).await }).to_string();
                    write_line(&mut worker.stdin, &reply).await?;
                    continue;
                }
            }
            let out = handle_output(host, hook, trimmed).await;
            slot.release();
            return out;
        }
    }
}

impl NativePlugin for ProcessPlugin {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            if self.stream {
                if let Some(pool) = self.pool.as_ref() {
                    return self.call_stream(pool, host, hook, input).await;
                }
            }
            let req = build_request(host, &self.plugin_id, hook, input, false).await;
            let stdout = run_process(&self.spec, &self.dir, &self.plugin_id, &req).await?;
            handle_output(host, hook, &stdout).await
        })
    }
}

/// 供插件引擎使用的超时毫秒数（进程插件默认 2000，清单可调 100–5000）。
pub fn timeout_ms_for(manifest: &PluginManifest) -> u64 {
    manifest
        .timeout_ms
        .unwrap_or(DEFAULT_PROCESS_TIMEOUT_MS)
        .clamp(100, MAX_PROCESS_TIMEOUT_MS)
}

/// 进程插件的超时包装（与引擎的 `tokio::time::timeout` 配合时的默认值）。
pub fn timeout_duration(manifest: &PluginManifest) -> Duration {
    Duration::from_millis(timeout_ms_for(manifest))
}

