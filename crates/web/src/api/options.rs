use super::*;

pub(crate) async fn users_list(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可列出用户");
    }
    let rows = match repo::user_list(&c.st.db).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|u| {
            json!({
                "id": u.id,
                "name": u.name,
                "slug": u.slug,
                "mail": u.mail,
                "url": u.url,
                "screen_name": u.screen_name,
                "role": u.role,
                "timezone": u.timezone,
                "activated": u.activated != 0,
                "totp_enabled": u.totp_enabled != 0,
                "created_at": u.created_at,
                "logged_at": u.logged_at,
            })
        })
        .collect();
    let total = items.len();
    json_response(StatusCode::OK, &json!({"items": items, "total": total}))
}

pub(crate) fn is_secret_option(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.contains("secret")
        || l.contains("password")
        || l.contains("passwd")
        || l.contains("token")
        || l.contains("cookie")
        || l.contains("private")
        || l.ends_with("_key")
        || l.ends_with("apikey")
        || l == "key"
}

pub(crate) async fn options_get(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可读取站点选项");
    }
    let all = match repo::opt_all(&c.st.db).await {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("查询失败：{e}")),
    };
    let mut keys: Vec<&String> = all.keys().collect();
    keys.sort();
    let mut obj = serde_json::Map::new();
    for k in keys {
        if is_secret_option(k) {
            continue;
        }
        obj.insert(k.clone(), Value::String(all[k].clone()));
    }
    json_response(StatusCode::OK, &json!({"items": Value::Object(obj)}))
}

pub(crate) async fn options_put(c: &Ctx) -> Response {
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "仅管理员可修改站点选项");
    }
    let v = match json_body(c) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(map) = v.as_object() else {
        return api_err(StatusCode::BAD_REQUEST, "invalid_json", "请求体必须是 JSON 对象");
    };
    const ALLOWED: &[&str] = &[
        "site_name",
        "site_url",
        "site_description",
        "site_keywords",
        "site_timezone",
        "locale",
        "permalink_pattern",
        "posts_per_page",
        "comments_per_page",
        "comment_need_review",
        "comment_interval_sec",
        "comment_link_limit",
        "search_min_len",
        "rss_items",
        "sitemap_enabled",
        "maintenance_mode",
        "media_micro_lossy",
        "media_image_mode",
    ];
    if map.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "missing_field", "未提供要修改的选项");
    }
    let old = c.st.site_opts();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let has_mode = map.contains_key("media_image_mode");
    for (k, raw) in map {
        if !ALLOWED.contains(&k.as_str()) {
            return api_err(
                StatusCode::BAD_REQUEST,
                "invalid_field",
                &format!("不支持通过 API 修改的选项：{k}"),
            );
        }
        let val: String = match raw {
            Value::String(s) => s.trim().to_string(),
            Value::Bool(b) => {
                if *b {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            Value::Number(n) => n.to_string(),
            _ => {
                return api_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_field",
                    &format!("选项 {k} 的值必须是字符串、数字或布尔"),
                )
            }
        };
        let norm: String = match k.as_str() {
            "site_name" => {
                if val.is_empty() {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", "site_name 不能为空");
                }
                val
            }
            "site_url" => {
                let u = val.trim_end_matches('/').to_string();
                if !u.is_empty() && !(u.starts_with("http://") || u.starts_with("https://")) {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", "site_url 需以 http:// 或 https:// 开头");
                }
                u
            }
            "site_timezone" => {
                if pagella_core::util::tz_parse(&val).is_err() {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_field",
                        "site_timezone 非法：需要 IANA 名称，如 Asia/Shanghai",
                    );
                }
                val
            }
            "permalink_pattern" => {
                if val.is_empty() {
                    "/{slug}/".to_string()
                } else {
                    match pagella_core::permalink::validate_permalink_pattern(&val) {
                        Ok(x) => x,
                        Err(e) => {
                            return api_err(
                                StatusCode::BAD_REQUEST,
                                "invalid_field",
                                &format!("permalink_pattern 不合法：{e}"),
                            )
                        }
                    }
                }
            }
            "locale" => {
                if val.is_empty() {
                    "zh-CN".to_string()
                } else {
                    if val.chars().count() > 20 {
                        return api_err(StatusCode::BAD_REQUEST, "invalid_field", "locale 过长（最多 20 字符）");
                    }
                    val
                }
            }
            "posts_per_page" | "comments_per_page" | "comment_interval_sec" | "comment_link_limit"
            | "search_min_len" | "rss_items" => {
                let (min, max) = match k.as_str() {
                    "posts_per_page" => (1i64, 100i64),
                    "comments_per_page" => (1, 200),
                    "comment_interval_sec" => (0, 3600),
                    "comment_link_limit" => (0, 100),
                    "search_min_len" => (1, 10),
                    _ => (1, 100),
                };
                let n: i64 = match val.parse() {
                    Ok(n) => n,
                    Err(_) => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 必须是整数")),
                };
                if n < min || n > max {
                    return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 需在 {min}–{max} 之间"));
                }
                n.to_string()
            }
            "comment_need_review" | "sitemap_enabled" | "maintenance_mode" | "media_micro_lossy" => match val.as_str() {
                "1" | "true" | "yes" | "on" => "1".to_string(),
                "0" | "false" | "no" | "off" | "" => "0".to_string(),
                _ => return api_err(StatusCode::BAD_REQUEST, "invalid_field", &format!("{k} 需为 0/1 或布尔值")),
            },
            "media_image_mode" => match crate::media::ImageMode::parse(&val) {
                Some(m) => m.as_str().to_string(),
                None => {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_field",
                        "media_image_mode 需为 original / lossless / q90 / q80",
                    )
                }
            },
            _ => val,
        };
        keys.push(k.clone());
        match k.as_str() {
            "media_image_mode" => {
                let m = crate::media::ImageMode::parse(&norm).expect("media_image_mode 已校验");
                pairs.push(("media_image_mode".into(), m.as_str().into()));
                // 同步旧开关，供回滚/旧版读取：有损档位=1，其余=0。
                pairs.push(("media_micro_lossy".into(), crate::media::legacy_micro_flag(m).into()));
            }
            "media_micro_lossy" => {
                if has_mode {
                    // 同一请求里同时传了新档位：以 media_image_mode 为准。
                    continue;
                }
                let m = if norm == "1" { crate::media::ImageMode::Q80 } else { crate::media::ImageMode::Lossless };
                pairs.push(("media_micro_lossy".into(), norm));
                pairs.push(("media_image_mode".into(), m.as_str().into()));
            }
            _ => pairs.push((k.clone(), norm)),
        }
    }
    if let Err(e) = repo::opt_set_many(&c.st.db, &pairs).await {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &format!("保存失败：{e}"));
    }
    let _ = c.st.bump_epoch().await;
    let new = c.st.refresh_site().await.unwrap_or_else(|_| (*old).clone());
    let _ = repo::audit(
        &c.st.db,
        c.actor.user.id,
        "api.options.update",
        "options",
        &c.ip,
        &keys.join(","),
    )
    .await;
    let was_maint = old.bool("maintenance_mode", false);
    let is_maint = new.bool("maintenance_mode", false);
    if is_maint && !was_maint {
        if let Err(e) = crate::static_pages::rotate_to_off(&c.st) {
            tracing::warn!("维护模式切换静态目录失败: {e:#}");
        }
    } else if !is_maint {
        if was_maint {
            crate::static_pages::remove_off(&c.st);
        }
        let _ = crate::static_pages::rotate_to_old(&c.st);
        c.st.spawn_static_rebuild();
    }
    json_response(StatusCode::OK, &json!({"updated": keys}))
}
