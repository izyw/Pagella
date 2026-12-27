use super::*;

// ---------------------------------------------------------------------------
// 站点设置
// ---------------------------------------------------------------------------

pub(crate) async fn options_page(a: &Actx) -> Response {
    if !a.can("options") {
        return a.forbidden("当前角色无权修改站点设置");
    }
    let s = a.st.site_opts();
    let perma_val = s.get_or("permalink_pattern", "/{slug}/");
    let perma_presets: String = pagella_core::permalink::PATTERN_PRESETS
        .iter()
        .map(|p| format!("<option value=\"{p}\"></option>"))
        .collect();
    let yn = |name: &str, val: bool| -> String {
        format!(
            "<select name=\"{name}\"><option value=\"1\"{}>开</option><option value=\"0\"{}>关</option></select>",
            sel(val),
            sel(!val)
        )
    };
    let cur_imode = crate::media::effective_image_mode(
        &s.get_or("media_image_mode", ""),
        s.bool("media_micro_lossy", false),
    );
    let imode_opts: String = [
        ("original", "原图（不压缩 · 基准 100%）"),
        ("lossless", "无损压缩（WebP 无损 · PNG 约 −20~30%）"),
        ("q90", "有损 Q90（约为无损档 20~40% · 高画质）"),
        ("q80", "有损 Q80（约为无损档 15~25% · 微损压缩）"),
    ]
    .iter()
    .map(|(v, label)| {
        format!(
            "<option value=\"{v}\"{}>{label}</option>",
            sel(cur_imode.as_str() == *v)
        )
    })
    .collect();
    let body = format!(
        concat!(
            "<div class=\"set-single\"><form method=\"post\" action=\"/admin/options/save\" class=\"form\">{csrf}",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">01</span>站点身份</h2>",
            "<p class=\"sec-desc\">站点名称、地址与基础元信息，用于页面标题、Feed、Sitemap 与绝对链接。</p></div></div>",
            "<div class=\"field-grid\">",
            "<label class=\"field\"><span class=\"fl\">站点名称</span><input name=\"site_name\" value=\"{sn}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">站点 URL</span><input name=\"site_url\" value=\"{su}\" placeholder=\"https://example.com\"><span class=\"hint\">用于 Feed / Sitemap / 绝对链接</span></label>",
            "<label class=\"field span2\"><span class=\"fl\">站点描述</span><input name=\"site_description\" value=\"{sd}\"></label>",
            "<label class=\"field span2\"><span class=\"fl\">副标题（tagline）</span><input name=\"site_tagline\" value=\"{st}\" placeholder=\"分享卡片与 RSS 在站点描述为空时的回退；留空则沿用站点描述\"></label>",
            "<label class=\"field span2\"><span class=\"fl\">关键词</span><input name=\"site_keywords\" value=\"{sk}\"><span class=\"hint\">逗号分隔</span></label>",
            "<label class=\"field\"><span class=\"fl\">站点时区（IANA）</span><input name=\"site_timezone\" value=\"{tz}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">语言 locale</span><input name=\"locale\" value=\"{loc}\"><span class=\"hint\">固定值：zh-CN / en</span></label>",
            "</div></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">02</span>内容与评论</h2>",
            "<p class=\"sec-desc\">永久链接模板、分页与评论审核策略。</p></div></div>",
            "<div class=\"field-grid\">",
            "<label class=\"field span2\"><span class=\"fl\">文章永久链接规则</span><input name=\"permalink_pattern\" value=\"{perma}\" list=\"perma-presets\" required autocomplete=\"off\"><datalist id=\"perma-presets\">{perma_presets}</datalist><span class=\"hint\">可用变量 {{slug}}、{{id}}、{{year}} / {{month}} / {{day}}、{{category}}；须以 / 或 .html 结尾，且至少含 {{slug}} 或 {{id}}</span></label>",
            "<label class=\"field\"><span class=\"fl\">每页文章数</span><input type=\"number\" name=\"posts_per_page\" min=\"1\" max=\"100\" value=\"{ppp}\"></label>",
            "<label class=\"field\"><span class=\"fl\">每页评论数</span><input type=\"number\" name=\"comments_per_page\" min=\"1\" max=\"200\" value=\"{cpp}\"></label>",
            "<label class=\"field\"><span class=\"fl\">评论需要审核</span>{ynr}</label>",
            "<label class=\"field\"><span class=\"fl\">评论间隔（秒）</span><input type=\"number\" name=\"comment_interval_sec\" min=\"0\" max=\"3600\" value=\"{ci}\"></label>",
            "<label class=\"field\"><span class=\"fl\">单条评论最多链接数</span><input type=\"number\" name=\"comment_link_limit\" min=\"0\" max=\"100\" value=\"{cll}\"></label>",
            "<label class=\"field\"><span class=\"fl\">搜索最小长度</span><input type=\"number\" name=\"search_min_len\" min=\"1\" max=\"10\" value=\"{sml}\"></label>",
            "<label class=\"field\"><span class=\"fl\">Feed 条数</span><input type=\"number\" name=\"rss_items\" min=\"1\" max=\"100\" value=\"{rss}\"></label>",
            "<label class=\"field\"><span class=\"fl\">Sitemap</span>{yns}</label>",
            "<label class=\"field\"><span class=\"fl\">维护模式</span>{ynm}</label>",
            "</div></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">03</span>媒体与图片</h2>",
            "<p class=\"sec-desc\">图片压缩档位：影响封面/缩略图派生、正文站内图片与上传尺寸档位的编码方式。</p></div></div>",
            "<div class=\"field-grid\">",
            "<label class=\"field span2\"><span class=\"fl\">图片压缩档位</span><select name=\"media_image_mode\">{imode_opts}</select></label>",
            "<div class=\"hint span2 media-mode-help\">",
            "<p>各档位说明（压缩比为常见参考，随图片类型/内容/尺寸浮动；720×405 封面实测：无损约 134KB → Q90 约 28KB（−79%）→ Q80 约 18.5KB（−86%）；原图未压缩、体积视上传文件而定）：</p>",
            "<ul>",
            "<li><strong>原图</strong>：基准 100%，像素零损失；封面/正文直接使用上传原图，不生成派生图与上传档位，流量最大。</li>",
            "<li><strong>无损压缩</strong>：PNG/WebP 无损编码，逐像素一致；封面派生与正文 PNG 压为无损 WebP（PNG 约 −20~30%，实测封面/正文按显示尺寸缩小后更小），正文 JPEG/WebP 保留原图避免重编码变大；上传档位无损 WebP。</li>",
            "<li><strong>有损 Q90</strong>：封面派生、正文图与上传档位用有损 WebP q90；体积约为无损档的 20~40%（−60~80%），肉眼几乎无差别，放大看文字/高对比边缘略软。</li>",
            "<li><strong>有损 Q80</strong>：即此前默认推荐的「微损压缩」（WebP q80）；体积约为无损档的 15~25%（−75~85%），日常浏览几乎无感，放大细看/渐变处有轻微损失，流量最小。</li>",
            "</ul>",
            "<p class=\"fine\">切换档位后会自动重建静态页；请清一次 Cloudflare 缓存让访客拿到新 HTML。旧的派生缓存不会自动删除，可在确认新档位正常后清理（或保留供切回时命中）。</p>",
            "</div>",
            "</div></section>",
            "<section class=\"sec\"><div class=\"sec-head\"><div><h2 class=\"sec-title\"><span class=\"sec-no\">04</span>说明</h2></div></div>",
            "<p class=\"hint\">勾选「维护模式」后公开站点返回 503 维护页；静态落盘目录会被改名为 <code>static.off.&lt;时间戳&gt;</code>，关闭后恢复并重建。语言固定值：<code>zh-CN</code> / <code>en</code>。</p>",
            "<p class=\"hint\">永久链接模板须以 <code>/</code> 结尾（目录式，如 <code>/2026/03/hello/</code>）或以 <code>.html</code> 结尾（文件式，如 <code>/tech/hello.html</code>）；首段不能占用保留前缀（<code>admin</code>、<code>assets</code>、<code>category</code>、<code>tag</code>、<code>page</code>、<code>archives</code> 等）。页面（page）不受模板影响，固定为 <code>/别名/</code>；单篇内容可在编辑页填「自定义链接」覆盖模板与规则。</p>",
            "</section>",
            "<div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存设置</button></div></form></div>",
        ),
        csrf = a.form_hidden(),
        sn = esc(&s.get_or("site_name", "Pagella")),
        su = esc(&s.get_or("site_url", &a.st.cfg.server.public_url)),
        sd = esc(&s.get_or("site_description", "")),
        st = esc(&s.get_or("site_tagline", "")),
        sk = esc(&s.get_or("site_keywords", "")),
        tz = esc(&s.tz_name()),
        loc = esc(&s.get_or("locale", "zh-CN")),
        perma = esc(&perma_val),
        perma_presets = perma_presets,
        ppp = s.int("posts_per_page", 10),
        cpp = s.int("comments_per_page", 20),
        ynr = yn("comment_need_review", s.bool("comment_need_review", false)).replace("{name}", "comment_need_review"),
        ci = s.int("comment_interval_sec", 30),
        cll = s.int("comment_link_limit", 5),
        sml = s.int("search_min_len", 2),
        rss = s.int("rss_items", 20),
        yns = yn("sitemap_enabled", s.bool("sitemap_enabled", true)).replace("{name}", "sitemap_enabled"),
        ynm = yn("maintenance_mode", s.bool("maintenance_mode", false)).replace("{name}", "maintenance_mode"),
        imode_opts = imode_opts,
    );
    a.admin_page("站点设置", "options", &body)
}

pub(crate) async fn options_save(a: &mut Actx) -> Response {
    if !a.can("options") {
        return a.forbidden("当前角色无权修改站点设置");
    }
    let form = a.form();
    let old = a.st.site_opts();
    let tz = a.f(&form, "site_timezone").trim().to_string();
    if tz_parse(&tz).is_err() {
        return a.message_page("保存失败", "站点时区非法：需要 IANA 名称，如 Asia/Shanghai。");
    }
    let url = a.f(&form, "site_url").trim().trim_end_matches('/').to_string();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        return a.message_page("保存失败", "站点 URL 需以 http:// 或 https:// 开头。");
    }
    let perma_in = a.f(&form, "permalink_pattern");
    let perma = if perma_in.trim().is_empty() {
        "/{slug}/".to_string()
    } else {
        match pagella_core::permalink::validate_permalink_pattern(&perma_in) {
            Ok(v) => v,
            Err(e) => return a.message_page("保存失败", &format!("永久链接模板不合法：{e}")),
        }
    };
    let int_in = |key: &str, def: i64, min: i64, max: i64| -> i64 {
        form.get(key).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(def).clamp(min, max)
    };
    let yn = |key: &str| -> String { if form.get(key).map(|s| s.as_str()) == Some("1") { "1".to_string() } else { "0".to_string() } };
    let cur_imode = crate::media::effective_image_mode(
        &old.get_or("media_image_mode", ""),
        old.bool("media_micro_lossy", false),
    );
    let imode_in = a.f(&form, "media_image_mode");
    let imode = if imode_in.trim().is_empty() {
        // 兼容旧表单：没有新字段时接受 legacy media_micro_lossy；都没有则保持当前档位。
        match form.get("media_micro_lossy").map(|s| s.trim()) {
            Some("1") => crate::media::ImageMode::Q80,
            Some("0") => crate::media::ImageMode::Lossless,
            _ => cur_imode,
        }
    } else {
        match crate::media::ImageMode::parse(&imode_in) {
            Some(m) => m,
            None => {
                return a.message_page(
                    "保存失败",
                    "图片压缩档位不合法：可选 original / lossless / q90 / q80。",
                )
            }
        }
    };
    let pairs: Vec<(String, String)> = vec![
        ("site_name".into(), a.f(&form, "site_name").trim().to_string()),
        ("site_url".into(), url),
        ("site_description".into(), a.f(&form, "site_description").trim().to_string()),
        ("site_tagline".into(), a.f(&form, "site_tagline").trim().to_string()),
        ("site_keywords".into(), a.f(&form, "site_keywords").trim().to_string()),
        ("site_timezone".into(), tz),
        ("locale".into(), if a.f(&form, "locale").trim().is_empty() { "zh-CN".into() } else { a.f(&form, "locale").trim().to_string() }),
        ("permalink_pattern".into(), perma),
        ("posts_per_page".into(), int_in("posts_per_page", 10, 1, 100).to_string()),
        ("comments_per_page".into(), int_in("comments_per_page", 20, 1, 200).to_string()),
        ("comment_need_review".into(), yn("comment_need_review")),
        ("comment_interval_sec".into(), int_in("comment_interval_sec", 30, 0, 3600).to_string()),
        ("comment_link_limit".into(), int_in("comment_link_limit", 5, 0, 100).to_string()),
        ("search_min_len".into(), int_in("search_min_len", 2, 1, 10).to_string()),
        ("rss_items".into(), int_in("rss_items", 20, 1, 100).to_string()),
        ("sitemap_enabled".into(), yn("sitemap_enabled")),
        ("maintenance_mode".into(), yn("maintenance_mode")),
        ("media_image_mode".into(), imode.as_str().to_string()),
        ("media_micro_lossy".into(), crate::media::legacy_micro_flag(imode).to_string()),
    ];
    if pairs[0].1.is_empty() {
        return a.message_page("保存失败", "站点名称不能为空。");
    }
    if let Err(e) = repo::opt_set_many(&a.st.db, &pairs).await {
        return a.message_page("保存失败", &format!("{e:#}"));
    }
    let _ = a.st.bump_epoch().await;
    let new = a.st.refresh_site().await.unwrap_or_else(|_| (*old).clone());
    a.audit("options.update", "options", "保存站点设置").await;
    let was_maint = old.bool("maintenance_mode", false);
    let is_maint = new.bool("maintenance_mode", false);
    if is_maint && !was_maint {
        if let Err(e) = crate::static_pages::rotate_to_off(&a.st) {
            tracing::warn!("维护模式切换静态目录失败: {e:#}");
        }
    } else if !is_maint {
        if was_maint {
            crate::static_pages::remove_off(&a.st);
        }
        let _ = crate::static_pages::rotate_to_old(&a.st);
        a.st.spawn_static_rebuild();
    }
    a.redirect("/admin/options?m=saved")
}
