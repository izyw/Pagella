use super::*;

// ---------------------------------------------------------------------------
// 官方内置插件（3 个示例插件，行为与清单 hooks/capabilities 严格对应）
// ---------------------------------------------------------------------------

/// `read-count`：action.post.view + kv。统计每篇文章的浏览量（含静态页回源时的未命中计数）。
pub struct ReadCount;

/// 解析过滤器返回值：JSON 对象取 `field` 字段，JSON 字符串取该串，解析失败则整串当新值（兼容裸字符串返回）。
/// 未挂钩子时 `run_filter` 原样返回 input（JSON 对象，含 `field` 原值），同样能取回原值。
pub fn filter_field(out: &str, field: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(out) {
        Ok(serde_json::Value::Object(map)) => map
            .get(field)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        Ok(serde_json::Value::String(s)) => Some(s),
        Ok(_) => None,
        Err(_) => Some(out.to_string()),
    }
}

impl NativePlugin for ReadCount {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_ACTION_POST_VIEW => {
                    // input 为 post-info JSON（`{"id": …}`）；兼容早期纯数字传参。
                    let cid = match serde_json::from_str::<serde_json::Value>(input) {
                        Ok(v) => v.get("id").and_then(|x| x.as_i64()),
                        Err(_) => input.trim().parse::<i64>().ok(),
                    };
                    let Some(cid) = cid.filter(|n| *n > 0) else {
                        return Ok(None);
                    };
                    let key = format!("views:{cid}");
                    // 原子自增：高并发浏览同一篇文章不丢计数（0.7.3 起）
                    host.kv_incr(&key, 1).await?;
                    Ok(None)
                }
                sdk::HOOK_ADMIN_PAGE => {
                    let mut rows = host.kv_list_prefix("views:").await?;
                    rows.sort_by(|a, b| {
                        b.1.parse::<u64>()
                            .unwrap_or(0)
                            .cmp(&a.1.parse::<u64>().unwrap_or(0))
                    });
                    let mut html = String::from(
                        "<h2>阅读计数（read-count）</h2><p class=\"muted\">来自 plugin_kv 的 views:&lt;cid&gt; 计数。</p><table class=\"table\"><thead><tr><th>文章 ID</th><th>浏览量</th></tr></thead><tbody>",
                    );
                    for (k, v) in rows.iter().take(100) {
                        let cid = k.strip_prefix("views:").unwrap_or(k);
                        html.push_str(&format!(
                            "<tr><td><a href=\"/admin/posts/{cid}\">{cid}</a></td><td>{}</td></tr>",
                            pagella_core::util::take_chars(v, 12)
                        ));
                    }
                    html.push_str("</tbody></table>");
                    Ok(Some(html))
                }
                _ => Ok(None),
            }
        })
    }
}

/// `comment-notify`：action.comment.created + mail。把新评论通知到设置项 `to` 或管理员邮箱。
pub struct CommentNotify;

impl NativePlugin for CommentNotify {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            if hook != sdk::HOOK_ACTION_COMMENT_CREATED {
                return Ok(None);
            }
            let site: serde_json::Value = serde_json::from_str(&host.site_info()).unwrap_or_default();
            let site_name = site
                .get("site_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Pagella")
                .to_string();
            let site_url = site
                .get("site_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let admin_mail = site
                .get("admin_mail")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let to = host
                .setting("to")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(admin_mail);
            if to.trim().is_empty() {
                host.log("warn", "没有可用的收件人（插件设置 to 与管理员邮箱均为空），跳过通知");
                return Ok(None);
            }
            let c: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
            let author = c.get("author").and_then(|v| v.as_str()).unwrap_or("匿名");
            let cid = c.get("cid").and_then(|v| v.as_i64()).unwrap_or(0);
            let text = c
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(500)
                .collect::<String>();
            let post_title = c.get("post_title").and_then(|v| v.as_str()).unwrap_or("");
            let subject = format!("[{site_name}] 新评论：{author} 评论了《{post_title}》");
            let body = format!(
                "站点：{site_name}\n文章：{post_title}（ID {cid}）\n评论者：{author}\n\n{text}\n\n后台审核：{site_url}/admin/comments\n"
            );
            host.mail_send(to.trim(), &subject, &body).await?;
            Ok(None)
        })
    }
}

/// `code-copy`：filter.content + filter.head/filter.footer + assets。给代码块加「复制」按钮与脚本。
pub struct CodeCopy;

pub(crate) fn wrap_pre_blocks(input: &str) -> Option<String> {
    if !input.contains("<pre") {
        return None;
    }
    let mut out = String::with_capacity(input.len() + 256);
    let mut rest = input;
    let mut changed = false;
    while let Some(pos) = rest.find("<pre") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find("</pre>") {
            changed = true;
            out.push_str("<div class=\"code-block\">");
            out.push_str(&after[..end + 6]);
            out.push_str("<button type=\"button\" class=\"code-copy\" data-code-copy aria-label=\"复制代码\">复制</button></div>");
            rest = &after[end + 6..];
        } else {
            out.push_str(after);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    if changed {
        Some(out)
    } else {
        None
    }
}

impl NativePlugin for CodeCopy {
    fn call<'a>(
        &'a self,
        host: &'a dyn HostApi,
        hook: &'a str,
        input: &'a str,
    ) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match hook {
                sdk::HOOK_FILTER_CONTENT => {
                    // input = {"post_id": …, "html": "…"}；返回 {"html": "…"}。
                    let html = serde_json::from_str::<serde_json::Value>(input)
                        .ok()
                        .and_then(|v| v.get("html").and_then(|x| x.as_str()).map(|s| s.to_string()))
                        .unwrap_or_else(|| input.to_string());
                    Ok(wrap_pre_blocks(&html)
                        .map(|h| serde_json::json!({ "html": h }).to_string()))
                }
                sdk::HOOK_FILTER_HEAD => {
                    if !host.has_cap("assets") {
                        return Ok(None);
                    }
                    // 阻塞加载（0.9.11）：原 media=print 异步写法在样式到达前会裸奔（评论区同类教训），
                    // 该样式仅几百字节，阻塞成本可忽略；与主题 paper.css/post.css 同一策略。
                    // 该内联处理器已在 CSP 的 'unsafe-hashes' 白名单中）。正文页首屏按钮样式由主题内联 critical 兜底。
                    Ok(Some(
                        "<link rel=\"stylesheet\" href=\"/assets/plugins/code-copy/code-copy.css\">".to_string(),
                    ))
                }
                sdk::HOOK_FILTER_FOOTER => {
                    if !host.has_cap("assets") {
                        return Ok(None);
                    }
                    Ok(Some(
                        "<script src=\"/assets/plugins/code-copy/code-copy.js\" async></script>".to_string(),
                    ))
                }
                _ => Ok(None),
            }
        })
    }
}

/// 按插件 id 返回内置原生处理器。
pub fn builtin_handler(id: &str) -> Option<Arc<dyn NativePlugin>> {
    match id {
        "read-count" => Some(Arc::new(ReadCount)),
        "comment-notify" => Some(Arc::new(CommentNotify)),
        "code-copy" => Some(Arc::new(CodeCopy)),
        "comment-guard" => Some(Arc::new(comment_guard::CommentGuard)),
        "backup-mail" => Some(Arc::new(backup_mail::BackupMail)),
        _ => None,
    }
}

