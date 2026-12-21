use super::*;

// ---------------------------------------------------------------------------
// 3) WordPress WXR
// ---------------------------------------------------------------------------

pub fn parse_wxr_str(text: &str, tz: Tz) -> Result<ImportBundle> {
    let root = parse_xml(text, false).context("WXR 解析失败")?;
    let channel = root
        .child("rss")
        .and_then(|r| r.child("channel"))
        .or_else(|| root.child("channel"))
        .context("不是 WordPress WXR 文件：找不到 <channel>")?;
    let mut out = ImportBundle { source: "wordpress-wxr".into(), ..Default::default() };
    for item in channel.find_all("item") {
        let ptype = item.child_text("wp:post_type").trim().to_string();
        let ptype = if ptype.is_empty() { "post".to_string() } else { ptype };
        if !matches!(ptype.as_str(), "post" | "page") {
            out.ignored_contents += 1;
            continue;
        }
        let wstatus = item.child_text("wp:status").trim().to_ascii_lowercase();
        let status = match wstatus.as_str() {
            "publish" | "future" => "publish",
            "private" => "hidden",
            "pending" => "waiting",
            "draft" => "draft",
            "trash" | "auto-draft" | "inherit" => {
                out.ignored_contents += 1;
                continue;
            }
            _ => "draft",
        };
        let title = item.child_text("title").trim().to_string();
        let mut slug = item.child_text("wp:post_name").trim().to_string();
        if !slug.is_empty() {
            slug = crate::http_util::percent_decode(&slug);
        }
        let source_id = item.child_text("wp:post_id").trim().parse::<i64>().unwrap_or(0);
        let created = wxr_date(item, "wp:post_date_gmt", "wp:post_date", tz).unwrap_or(0);
        let modified = wxr_date(item, "wp:post_modified_gmt", "wp:post_modified", tz).unwrap_or(created);
        let html = item.child_text("content:encoded");
        let text = html_to_markdown(&html);
        let allow_comment = if item.child_text("wp:comment_status").trim() == "closed" { 0 } else { 1 };
        let template = if ptype == "page" { item.child_text("wp:page_template").trim().to_string() } else { String::new() };
        let mut categories: Vec<String> = Vec::new();
        let mut tags: Vec<String> = Vec::new();
        for cat in item.find_all("category") {
            let dom = cat.attr("domain").unwrap_or("");
            let name = cat.text().trim().to_string();
            if name.is_empty() {
                continue;
            }
            let target = if dom == "post_tag" {
                &mut tags
            } else if dom == "category" || dom.is_empty() {
                &mut categories
            } else {
                continue;
            };
            if !target.contains(&name) {
                target.push(name);
            }
        }
        out.contents.push(ImportContent {
            source_id,
            kind: ptype.clone(),
            title,
            slug,
            text,
            status: status.to_string(),
            created_at: created,
            modified_at: modified,
            allow_comment,
            template,
            sort_order: 0,
            url_path: String::new(),
            categories,
            tags,
            fields: Vec::new(),
        });
        for cm in item.find_all("wp:comment") {
            let ctype = cm.child_text("wp:comment_type").trim().to_string();
            if !ctype.is_empty() && ctype != "comment" {
                out.ignored_comments += 1;
                continue;
            }
            let cstatus = match cm.child_text("wp:comment_approved").trim() {
                "1" | "approve" | "approved" => "approved",
                "spam" => "spam",
                _ => "waiting",
            };
            let c_created = wxr_date(cm, "wp:comment_date_gmt", "wp:comment_date", tz).unwrap_or(created);
            let author = cm.child_text("wp:comment_author").trim().to_string();
            let ip = cm.child_text("wp:comment_author_IP");
            out.comments.push(ImportComment {
                source_id: cm.child_text("wp:comment_id").trim().parse::<i64>().unwrap_or(0),
                parent_source_id: cm.child_text("wp:comment_parent").trim().parse::<i64>().unwrap_or(0),
                content_source_id: source_id,
                author: if author.is_empty() { "匿名".to_string() } else { author },
                mail: cm.child_text("wp:comment_author_email").trim().to_string(),
                url: cm.child_text("wp:comment_author_url").trim().to_string(),
                ip_prefix: pref_ip(&ip),
                agent: cm.child_text("wp:comment_agent").trim().to_string(),
                text: html_to_text(&cm.child_text("wp:comment_content")),
                status: cstatus.to_string(),
                created_at: c_created,
            });
        }
    }
    Ok(out)
}

pub(crate) fn wxr_date(node: &XNode, gmt_tag: &str, local_tag: &str, tz: Tz) -> Option<i64> {
    let gmt = node.child_text(gmt_tag);
    let gmt = gmt.trim();
    if !gmt.is_empty() && !gmt.starts_with("0000") {
        if let Ok(naive) = NaiveDateTime::parse_from_str(gmt, "%Y-%m-%d %H:%M:%S") {
            return Some(naive.and_utc().timestamp());
        }
    }
    let local = node.child_text(local_tag);
    parse_local_datetime(local.trim(), tz)
}

pub(crate) fn parse_local_datetime(s: &str, tz: Tz) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return tz.from_local_datetime(&naive).earliest().map(|d| d.timestamp());
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return tz.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest().map(|d| d.timestamp());
    }
    None
}
