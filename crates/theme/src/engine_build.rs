use super::*;

impl ThemeEngine {

    pub(crate) fn build_runtime(
        &self,
        slug: &str,
        overrides: &HashMap<String, String>,
    ) -> Result<ThemeRuntime> {

        if !self.exists(slug) {
            if slug == "default" {
                bail!("内置主题 default 缺失: {}", self.themes_dir.join("default").display());
            }
            bail!("主题不存在: {slug}");
        }
        let manifest = self.read_manifest(slug)?;
        if manifest.api != THEME_API {
            bail!("主题 {slug} 的 api={} 不兼容（需要 {THEME_API}）", manifest.api);
        }
        let dirs = self.dirs_for(slug);
        if dirs.is_empty() {
            bail!("主题 {slug} 目录缺失");
        }
        let mut settings = self.merged_setting_defaults(slug);
        for (k, v) in overrides {
            settings.insert(k.clone(), v.clone());
        }



        let mut env = self.new_template_env(&dirs);
        self.register_filters(&mut env, slug, &dirs);
        register_basic_functions(&mut env, slug, &self.site_url_base, &settings);
        self.register_backend_functions(&mut env);
        Self::register_string_filters(&mut env, &self.site_tz);
        register_theme_data_fn(&mut env, &dirs);
        register_i18n_fn(&mut env, &dirs);
        register_cache_functions(&mut env);

        let settings_json =
            serde_json::to_value(&settings).unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
        Ok(ThemeRuntime {
            slug: slug.to_string(),
            manifest,
            settings,
            settings_json,
            dirs,
            env,
        })
    }


    fn new_template_env(&self, dirs: &[PathBuf]) -> Environment<'static> {
        let loader_dirs = dirs.to_vec();
        let mut env = Environment::new();
        env.set_auto_escape_callback(|name| {
            if name.ends_with(".html") || name.ends_with(".j2") || name.ends_with(".xml") {
                AutoEscape::Html
            } else {
                AutoEscape::None
            }
        });
        env.set_formatter(template_formatter);
        env.set_loader(move |name: &str| {
            if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains("..") {
                return Ok(None);
            }
            for d in &loader_dirs {
                let p = d.join(name);
                if p.is_file() {
                    match fs::read_to_string(&p) {
                        Ok(s) => {
                            note_dep(format!("template:{name}"));
                            return Ok(Some(s));
                        }
                        Err(e) => {
                            return Err(minijinja::Error::new(
                                minijinja::ErrorKind::InvalidOperation,
                                format!("读取模板 {} 失败: {e}", p.display()),
                            ))
                        }
                    }
                }
            }
            Ok(None)
        });
        env
    }


    fn register_filters(&self, env: &mut Environment<'static>, slug: &str, dirs: &[PathBuf]) {
        let slug_owned = slug.to_string();
        let site_base = self.site_url_base.clone();
        let default_tz_date = self.site_tz.clone();
        // ---- 过滤器（白名单外不注册） ----
        env.add_filter(
            "date",
            move |ts: Value, fmt: String, tz: Option<String>| -> Result<String, minijinja::Error> {
                let secs = value_to_i64(&ts).ok_or_else(|| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "date 过滤器需要 Unix 秒")
                })?;
                let zone = tz
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| default_tz_date.clone());
                let parsed = tz_cached(&zone)?;
                Ok(fmt_local(secs, parsed, &fmt))
            },
        );
        env.add_filter("excerpt", |v: Value, n: usize| -> String {
            let s = v.to_string();
            excerpt_from_html(&s, n)
        });
        env.add_filter("strip_html", |v: Value| -> String { strip_html(&v.to_string()) });
        env.add_filter("markdown", |v: Value| -> Value {
            let r = render_markdown(&v.to_string());
            Value::from_safe_string(r.html)
        });
        {
            let slug_asset = slug_owned.clone();
            let dirs_asset = dirs.to_vec();
            env.add_filter("asset", move |path: String| -> String {
                let rel = path.trim_start_matches('/').to_string();
                let base = format!("/assets/themes/{}/{}", slug_asset, rel);
                match asset_version(&dirs_asset, &rel) {
                    Some(v) => format!("{base}?v={v}"),
                    None => base,
                }
            });
            let slug_asset2 = slug_owned.clone();
            let dirs_asset2 = dirs.to_vec();
            env.add_filter("theme_asset", move |path: String| -> String {
                let rel = path.trim_start_matches('/').to_string();
                let base = format!("/assets/themes/{}/{}", slug_asset2, rel);
                match asset_version(&dirs_asset2, &rel) {
                    Some(v) => format!("{base}?v={v}"),
                    None => base,
                }
            });
            let slug_fp = slug_owned.clone();
            let dirs_fp = dirs.to_vec();
            env.add_filter("fingerprint", move |path: String| -> Value {
                let rel = path.trim_start_matches('/').to_string();
                let url = format!("/assets/themes/{}/{}", slug_fp, rel);
                let (hash, version) = match theme_file(&dirs_fp, &rel) {
                    Some(p) => match fs::read(&p) {
                        Ok(bytes) => {
                            let hex_hash = sha256_hex(&bytes);
                            (hex_hash.clone(), hex_hash[..8].to_string())
                        }
                        Err(_) => (String::new(), String::new()),
                    },
                    None => (String::new(), String::new()),
                };
                let integrity = if hash.is_empty() {
                    String::new()
                } else {
                    use base64::Engine as _;
                    let raw = hex::decode(&hash).unwrap_or_default();
                    format!("sha256-{}", base64::engine::general_purpose::STANDARD.encode(raw))
                };
                let full_url = if version.is_empty() { url } else { format!("{url}?v={version}") };
                Value::from_serialize(serde_json::json!({"url": full_url, "hash": hash, "integrity": integrity}))
            });
        }
        {
            let base = site_base.clone();
            env.add_filter("url", move |path: String| -> String { join_site_url(&base, &path) });
        }
        env.add_filter("json", |v: Value| -> Result<String, minijinja::Error> {
            serde_json::to_string(&v).map_err(|e| {
                minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.to_string())
            })
        });
    }


    fn register_backend_functions(&self, env: &mut Environment<'static>) {
        let make_backend_call = {
            let backend = self.backend.clone();
            move |op: &'static str, args: serde_json::Value| -> Result<minijinja::Value, minijinja::Error> {
                let b = backend
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .ok_or_else(|| {
                        minijinja::Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            format!("主题函数 {op} 不可用：宿主未接入数据后端"),
                        )
                    })?;
                let v = b(op, args).map_err(|e| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, format!("{op} 失败: {e}"))
                })?;
                Ok(minijinja::Value::from_serialize(&v))
            }
        };
        let backend_value_args = |args: &minijinja::Value| -> serde_json::Value {
            // 允许对象 / 关键字参数 / 数字 / 字符串 / 无参
            let js: serde_json::Value = serde_json::to_value(args).unwrap_or(serde_json::Value::Null);
            match js {
                serde_json::Value::Object(_) => js,
                serde_json::Value::Number(n) => serde_json::json!({"id": n}),
                serde_json::Value::String(s) => serde_json::json!({"slug": s}),
                serde_json::Value::Null => serde_json::json!({}),
                other => other,
            }
        };
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("query_posts", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_posts", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_post", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("get_post", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("query_terms", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_terms", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_terms", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("query_terms", conv(&args))
            });
        }
        {
            let call = make_backend_call.clone();
            let conv = backend_value_args;
            env.add_function("get_user", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
                call("get_user", conv(&args))
            });
        }
        {
            // site_stats()：站点统计（已发布文章数、分类/标签数、总字符数）
            let call = make_backend_call.clone();
            env.add_function("site_stats", move || -> Result<minijinja::Value, minijinja::Error> {
                call("site_stats", serde_json::json!({}))
            });
        }
        {
            let call = make_backend_call.clone();
            env.add_function("theme_region", move |name: String, args: Option<minijinja::Value>| -> Result<minijinja::Value, minijinja::Error> {
                let mut obj = match args.as_ref().map(|a| serde_json::to_value(a).unwrap_or(serde_json::Value::Null)) {
                    Some(serde_json::Value::Object(m)) => m,
                    _ => serde_json::Map::new(),
                };
                obj.insert("name".into(), serde_json::Value::String(name));
                let v = call("theme_region", serde_json::Value::Object(obj))?;
                let html = v
                    .get_attr("html")
                    .ok()
                    .and_then(|h| h.as_str().map(|x| x.to_string()))
                    .unwrap_or_default();
                Ok(minijinja::Value::from_safe_string(html))
            });
        }
        {
            let call = make_backend_call.clone();
            env.add_function("widget_area", move |name: String| -> Result<minijinja::Value, minijinja::Error> {
                let v = call("widget_area", serde_json::json!({"name": name}))?;
                let html = v
                    .get_attr("html")
                    .ok()
                    .and_then(|h| h.as_str().map(|x| x.to_string()))
                    .unwrap_or_default();
                Ok(minijinja::Value::from_safe_string(html))
            });
        }

        {
            let call = make_backend_call.clone();
            env.add_function("menu", move |name: Option<String>| -> Result<minijinja::Value, minijinja::Error> {
                let n = name.unwrap_or_else(|| "main".to_string());
                call("menu", serde_json::json!({"name": n}))
            });
        }
        // B4：related_posts(post | {"id": n, "limit": k}[]) 经宿主后端查询
        let call = make_backend_call.clone();
        env.add_function("related_posts", move |args: minijinja::Value| -> Result<minijinja::Value, minijinja::Error> {
            call("related_posts", serde_json::to_value(&args).unwrap_or(serde_json::Value::Null))
        });
        // B1：image(src | {"id": n}, w=640, h=.., mode="fit|fill", fm="webp", q=80) 生成按需派生 URL
        let call_img = make_backend_call.clone();
        env.add_function(
            "image",
            move |a: minijinja::Value, kw: minijinja::value::Kwargs| -> Result<minijinja::Value, minijinja::Error> {
                let mut obj = match serde_json::to_value(&a).unwrap_or(serde_json::Value::Null) {
                    serde_json::Value::Object(m) => m,
                    serde_json::Value::String(s) => {
                        let mut m = serde_json::Map::new();
                        m.insert("src".into(), serde_json::Value::String(s));
                        m
                    }
                    serde_json::Value::Number(n) => {
                        let mut m = serde_json::Map::new();
                        m.insert("id".into(), serde_json::Value::Number(n));
                        m
                    }
                    _ => serde_json::Map::new(),
                };
                for k in ["w", "h", "mode", "anchor", "fm", "q", "alt", "class", "sizes", "loading"] {
                    if let Ok(Some(v)) = kw.peek::<Option<minijinja::Value>>(k) {
                        obj.insert(k.to_string(), serde_json::to_value(&v).unwrap_or(serde_json::Value::Null));
                    }
                }
                call_img("image", serde_json::Value::Object(obj))
            },
        );
    }


    fn register_string_filters(env: &mut Environment<'static>, default_tz: &str) {
        let default_tz = default_tz.to_string();
        env.add_filter("sha256", |v: Value| -> String { sha256_hex(v.to_string().as_bytes()) });
        env.add_filter("base64", |v: Value| -> String {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(v.to_string().as_bytes())
        });
        env.add_filter("urlize", |v: Value| -> String { slugify_ascii(&v.to_string()) });
        env.add_filter("anchorize", |v: Value| -> String { slugify_anchor(&v.to_string()) });
        env.add_filter("time_format", move |ts: Value, fmt: String, tz: Option<String>| -> Result<String, minijinja::Error> {
            let secs = value_to_i64(&ts).ok_or_else(|| {
                minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "time_format 需要 Unix 秒")
            })?;
            let zone = tz
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| default_tz.clone());
            let parsed = tz_cached(&zone)?;
            Ok(fmt_local(secs, parsed, &fmt))
        });
        env.add_filter("truncate", |v: Value, n: usize, suffix: Option<String>| -> String {
            let s = v.to_string();
            let total = s.chars().count();
            let mut out: String = s.chars().take(n).collect();
            if total > n {
                out.push_str(suffix.as_deref().unwrap_or("…"));
            }
            out
        });
        env.add_filter("title", |v: Value| -> String {
            v.to_string()
                .split_whitespace()
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        });
        env.add_filter("uniq", |v: Value| -> Result<Value, minijinja::Error> {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for item in v.try_iter()? {
                let key = item.to_string();
                if seen.insert(key) {
                    out.push(item);
                }
            }
            Ok(Value::from_serialize(out))
        });
        env.add_filter("merge", |a: Value, b: Value| -> Result<Value, minijinja::Error> {
            let mut ma = serde_json::to_value(&a).unwrap_or(serde_json::json!({}));
            let mb = serde_json::to_value(&b).unwrap_or(serde_json::json!({}));
            if let (Some(oa), Some(ob)) = (ma.as_object_mut(), mb.as_object()) {
                for (k, v) in ob {
                    oa.insert(k.clone(), v.clone());
                }
            }
            Ok(Value::from_serialize(ma))
        });
        env.add_filter("slice", |v: Value, start: usize, end: Option<usize>| -> Result<Value, minijinja::Error> {
            let items: Vec<Value> = v.try_iter()?.collect();
            let e = end.unwrap_or(items.len()).min(items.len());
            let s = start.min(e);
            Ok(Value::from_serialize(items[s..e].to_vec()))
        });
        env.add_filter("group_by", |v: Value, attr: String| -> Result<Value, minijinja::Error> {
            let mut map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for item in v.try_iter()? {
                let key = match item.get_attr(&attr) {
                    Ok(k) => k.to_string(),
                    Err(_) => "other".to_string(),
                };
                map.entry(key).or_default().push(item);
            }
            Ok(Value::from_serialize(map))
        });
        env.add_filter("where", |v: Value, attr: String, val: Option<Value>| -> Result<Value, minijinja::Error> {
            let mut out = Vec::new();
            for item in v.try_iter()? {
                let got = item.get_attr(&attr).ok();
                let keep = match (&val, got) {
                    (Some(want), Some(g)) => g.to_string() == want.to_string(),
                    (Some(_), None) => false,
                    (None, Some(g)) => g.is_true() || !g.is_none(),
                    (None, None) => false,
                };
                if keep {
                    out.push(item);
                }
            }
            Ok(Value::from_serialize(out))
        });
    }


}


fn register_basic_functions(
    env: &mut Environment<'static>,
    slug: &str,
    site_base: &str,
    settings: &HashMap<String, String>,
) {
    let slug_owned = slug.to_string();
    let settings_for_fn = settings.clone();
    let settings_exist = settings.keys().cloned().collect::<HashSet<_>>();
        // ---- 函数 ----
        {
            let slug_fn = slug_owned.clone();
            env.add_function("theme_url", move || -> String {
                format!("/assets/themes/{slug_fn}")
            });
        }
        {
            let base = site_base.to_string();
            env.add_function("site_url", move |path: String| -> String { join_site_url(&base, &path) });
        }
        {
            let map = settings_for_fn;
            env.add_function("settings", move |key: String| -> Value {
                match map.get(&key) {
                    Some(v) => Value::from(v.clone()),
                    None => Value::from(()),
                }
            });
        }
        {
            let keys = settings_exist;
            env.add_function("has_setting", move |key: String| -> bool { keys.contains(&key) });
        }
}

fn register_theme_data_fn(env: &mut Environment<'static>, dirs: &[PathBuf]) {
    // theme_data(name)：读取主题 data/ 目录下的 JSON/TOML/YAML 风格文本
    let dirs_data = dirs.to_vec();
        env.add_function("theme_data", move |name: String| -> Result<Value, minijinja::Error> {
            let rel = format!("data/{}", name.trim_start_matches('/'));
            note_dep(format!("data:{name}"));
            let Some(p) = theme_file(&dirs_data, &rel) else { return Ok(Value::UNDEFINED) };
            let text = fs::read_to_string(&p).map_err(|e| {
                minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.to_string())
            })?;
            if rel.ends_with(".json") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    return Ok(Value::from_serialize(v));
                }
            } else if rel.ends_with(".toml") {
                if let Ok(v) = text.parse::<toml::Value>() {
                    if let Ok(v) = serde_json::to_value(&v) {
                        return Ok(Value::from_serialize(v));
                    }
                }
            }
            Ok(Value::from(text))
        });
}

fn register_i18n_fn(env: &mut Environment<'static>, dirs: &[PathBuf]) {
        // t(key, args?)：主题 i18n 文案翻译（B3）
        let (lang_loaded, i18n_map) = load_i18n(dirs, &site_lang());
        let lang_for_dep = lang_loaded.clone();
        env.add_function(
            "t",
            move |key: String, args: Option<Value>| -> String {
                note_dep(format!("i18n:{lang_for_dep}"));
                let raw = i18n_map.get(&key).cloned().unwrap_or(key);
                let Some(a) = args else { return raw };
                let js = serde_json::to_value(&a).unwrap_or(serde_json::Value::Null);
                let mut out = raw;
                if let Some(obj) = js.as_object() {
                    for (k, v) in obj {
                        let rep = match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        out = out.replace(&format!("{{{k}}}"), &rep);
                    }
                } else if let Some(arr) = js.as_array() {
                    for (i, v) in arr.iter().enumerate() {
                        let rep = match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        out = out.replace(&format!("{{{i}}}"), &rep);
                    }
                }
                out
            },
        );
}

fn register_cache_functions(env: &mut Environment<'static>) {
        // B9：partial_cached(name, key, args?) 请求内局部缓存渲染；store_set / store_get 请求级键值
        let partial_cache: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let pc = partial_cache.clone();
        env.add_function(
            "partial_cached",
            move |state: &State, name: String, key: String, args: Option<Value>| -> Result<Value, minijinja::Error> {
                let tpl_name = format!("partials/{name}.html");
                let args_json = args
                    .as_ref()
                    .map(|a| serde_json::to_string(&serde_json::to_value(a).unwrap_or(serde_json::Value::Null)).unwrap_or_default())
                    .unwrap_or_default();
                let cache_key = format!("{name}|{key}|{args_json}");
                if let Ok(m) = pc.lock() {
                    if let Some(html) = m.get(&cache_key) {
                        return Ok(Value::from_safe_string(html.clone()));
                    }
                }
                let mut ctx = serde_json::Map::new();
                if let Some(a) = &args {
                    if let Ok(serde_json::Value::Object(m)) = serde_json::to_value(a) {
                        for (k, v) in m {
                            ctx.insert(k, v);
                        }
                    }
                }
                ctx.insert("key".into(), serde_json::Value::String(key));
                let tmpl = state.env().get_template(&tpl_name).map_err(|e| {
                    minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, format!("partial_cached: {e}"))
                })?;
                let html = tmpl.render(Value::from_serialize(&ctx)).unwrap_or_default();
                if let Ok(mut m) = pc.lock() {
                    // 简单上限：超出即清空（主题重载时整个 runtime 重建，缓存随之丢弃）
                    if m.len() >= 512 {
                        m.clear();
                    }
                    m.insert(cache_key, html.clone());
                }
                Ok(Value::from_safe_string(html))
            },
        );
        env.add_function("store_set", |key: String, val: Value| -> Value {
            THEME_STORE.with(|cell| {
                if let Ok(mut m) = cell.try_borrow_mut() {
                    if m.len() < 256 || m.contains_key(&key) {
                        m.insert(key, val);
                    }
                }
            });
            Value::from(())
        });
        env.add_function("store_get", |key: String, default: Option<Value>| -> Value {
            let got = THEME_STORE.with(|cell| cell.borrow().get(&key).cloned());
            got.or(default).unwrap_or(Value::from(()))
        });
}
