use super::*;

/// 生成 TOTP 绑定用二维码的内联 SVG（4 模块静区、白底黑模块、无脚本/无外部请求）。
/// 内容为 `otpauth://` URI；编码失败时返回 None，页面仍保留手动输入密钥方式。
fn totp_qr_svg(data: &str) -> Option<String> {
    use qrcode::{Color as QrColor, QrCode};
    let code = QrCode::new(data.as_bytes()).ok()?;
    let n = code.width();
    let colors = code.to_colors();
    let quiet = 4usize;
    let total = n + quiet * 2;
    let mut path = String::new();
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if colors[y * n + x] == QrColor::Dark {
                let start = x;
                while x < n && colors[y * n + x] == QrColor::Dark {
                    x += 1;
                }
                let run = x - start;
                path.push_str(&format!("M{} {}h{}v1h-{}z", start + quiet, y + quiet, run, run));
            } else {
                x += 1;
            }
        }
    }
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" width="208" height="208" shape-rendering="crispEdges" aria-hidden="true"><rect width="{total}" height="{total}" fill="#ffffff"/><path d="{path}" fill="#111111"/></svg>"##
    ))
}

// ---------------------------------------------------------------------------
// 个人资料与 2FA
// ---------------------------------------------------------------------------

pub(crate) async fn profile_page(a: &Actx, recovery: Option<&[String]>, new_token: Option<&str>) -> Response {
    let Some(user) = a.user() else {
        return a.redirect("/admin/login");
    };
    let rec_html = match recovery {
        Some(codes) => format!(
            "<div class=\"card warn\"><p class=\"eyebrow\">安全提醒</p><h2>恢复码（只显示这一次）</h2><p>请立即离线保存，每个恢复码只能使用一次：</p><pre class=\"codes\">{}</pre></div>",
            esc(&codes.join("\n"))
        ),
        None => String::new(),
    };
    let pending = a
        .st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_2fa
        .get(&user.id)
        .cloned();
    let totp_html = if user.totp_enabled != 0 {
        format!(
            "<p class=\"flash ok\">已启用。</p><form method=\"post\" action=\"/admin/2fa/disable\" class=\"inline-form\">{}{}<label>当前密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label><button class=\"btn danger\" type=\"submit\">停用两步验证</button></form>",
            a.form_hidden(),
            ""
        )
    } else if let Some(secret) = pending {
        let site = a.st.site_opts();
        let issuer = site.get_or("site_name", "Pagella");
        let url = totp_otpauth_url(&secret, &issuer, &user.mail);
        let inner = format!(
            "<p class=\"lead\">用身份验证器 App 扫描二维码，或手动输入以下密钥，然后填入 6 位验证码完成绑定：</p><p class=\"code-line break\">密钥：<code>{}</code></p><p class=\"code-line break\">otpauth：<code>{}</code></p><form method=\"post\" action=\"/admin/2fa/confirm\" class=\"inline-form\">{}<input type=\"hidden\" name=\"secret\" value=\"{}\"><label>6 位验证码<input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required></label><button class=\"btn primary\" type=\"submit\">确认启用</button></form>",
            esc(&secret),
            esc(&url),
            a.form_hidden(),
            esc(&secret)
        );
        match totp_qr_svg(&url) {
            Some(qr) => format!(
                "<div class=\"totp-setup\"><div class=\"totp-qrbox\"><div class=\"totp-qr\">{}</div><p class=\"totp-qrcap\">用验证器 App 扫码</p></div><div class=\"totp-manual\">{}</div></div>",
                qr, inner
            ),
            None => inner,
        }
    } else {
        format!(
            "<p class=\"lead\">未启用。启用后登录需输入身份验证器动态码，并会生成 10 个一次性恢复码。</p><form method=\"post\" action=\"/admin/2fa/enable\" class=\"inline-form\">{}<label>当前密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label><button class=\"btn\" type=\"submit\">开始启用</button></form>",
            a.form_hidden()
        )
    };
    let wa_html = crate::webauthn::profile_section(a, user.id).await;
    let tz = a.tz();
    // ---- API 令牌 ----
    let new_token_html = match new_token {
        Some(tok) => {
            let base = a
                .st
                .site_opts()
                .get_or("site_url", &a.st.cfg.server.public_url)
                .trim_end_matches('/')
                .to_string();
            format!(
                "<div class=\"card warn\"><p class=\"eyebrow\">安全提醒</p><h2>新令牌（只显示这一次）</h2><p>请立刻复制保存；离开本页后无法再次查看明文，只能撤销后重建。</p><pre class=\"codes\">{}</pre><p class=\"muted small\">使用示例：</p><pre class=\"codes\">curl -H \"Authorization: Bearer {}\" {}/api/v1/me</pre></div>",
                esc(tok),
                esc(tok),
                esc(&base)
            )
        }
        None => String::new(),
    };
    let tokens = repo::api_token_list(&a.st.db, user.id).await.unwrap_or_default();
    let mut token_rows = String::new();
    let mut token_forms = String::new();
    for t in &tokens {
        let exp_text = if t.expires_at == 0 {
            "永不过期".to_string()
        } else if t.expires_at <= now() {
            format!("已过期 {}", fmt_dt(t.expires_at, &tz, "%Y-%m-%d %H:%M"))
        } else {
            fmt_dt(t.expires_at, &tz, "%Y-%m-%d %H:%M")
        };
        token_rows.push_str(&format!(
            "<tr><td class=\"mono\">{prefix}</td><td>{name}</td><td class=\"col-date\">{created}</td><td class=\"col-date\">{used}</td><td><span class=\"badge\">{exp}</span></td><td class=\"ops\"><button class=\"btn btn--ghost btn--sm\" type=\"submit\" form=\"tk-{id}\" data-confirm=\"确认撤销令牌 {prefix}？使用它的请求会立即失败。\">撤销</button></td></tr>",
            prefix = esc(&t.prefix),
            name = esc(&t.name),
            created = esc(&fmt_dt(t.created_at, &tz, "%Y-%m-%d %H:%M")),
            used = if t.last_used_at > 0 {
                esc(&fmt_dt(t.last_used_at, &tz, "%Y-%m-%d %H:%M"))
            } else {
                "从未使用".to_string()
            },
            exp = esc(&exp_text),
            id = t.id,
        ));
        token_forms.push_str(&format!(
            "<form id=\"tk-{id}\" method=\"post\" action=\"/admin/profile/tokens/{id}/delete\" class=\"hidden\">{csrf}</form>",
            id = t.id,
            csrf = a.form_hidden(),
        ));
    }
    if tokens.is_empty() {
        token_rows.push_str("<tr><td colspan=\"6\" class=\"empty-cell\">还没有令牌。JSON 接口（/api/v1）需要通过令牌认证。</td></tr>");
    }
    let tokens_html = format!(
        "{new_token_html}<p class=\"lead\">用于脚本或外部程序调用 JSON 接口（<code>/api/v1</code>）。令牌等同你的账号权限，库里只存哈希、明文只在创建时显示一次；可随时撤销，也可设置有效期。请求头：<code>Authorization: Bearer pgl_…</code>。每人最多 50 个。</p><div class=\"token-create\"><p class=\"ttl\">创建新令牌</p><form method=\"post\" action=\"/admin/profile/tokens/create\" class=\"form\">{csrf}<div class=\"field-grid field-grid--3\"><label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" maxlength=\"64\" placeholder=\"例如：备份脚本\" required></label><label class=\"field\"><span class=\"fl\">有效期（天，0 为永不过期）</span><input type=\"number\" name=\"days\" min=\"0\" max=\"36500\" value=\"0\"></label><label class=\"field\"><span class=\"fl\">当前密码</span><input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label></div><div class=\"form-actions\"><button class=\"btn primary\" type=\"submit\">创建令牌</button></div></form></div><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>前缀</th><th>名称</th><th>创建时间</th><th>最后使用</th><th>过期时间</th><th></th></tr></thead><tbody>{rows}</tbody></table></div></div>{forms}",
        new_token_html = new_token_html,
        csrf = a.form_hidden(),
        rows = token_rows,
        forms = token_forms,
    );
    let display_name = if user.screen_name.trim().is_empty() {
        user.name.clone()
    } else {
        user.screen_name.clone()
    };
    let url_text = if user.url.trim().is_empty() {
        "—".to_string()
    } else {
        esc(&user.url)
    };
    let body = format!(
        concat!(
            "{rec_html}<div class=\"set-layout\"><div class=\"set-main\">",
            "<section class=\"sec\" id=\"sec-basic\" aria-labelledby=\"h-basic\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-basic\"><span class=\"sec-no\">01</span>基本资料</h2>",
            "<p class=\"sec-desc\">用于后台显示与文章署名；登录名与角色不可在此修改。</p></div></div>",
            "<form method=\"post\" action=\"/admin/profile/save\" class=\"form\">{csrf}",
            "<div class=\"field-grid\">",
            "<label class=\"field\"><span class=\"fl\">登录名</span><input value=\"{name}\" disabled></label>",
            "<label class=\"field\"><span class=\"fl\">显示名</span><input name=\"screen_name\" value=\"{sn}\"></label>",
            "<label class=\"field\"><span class=\"fl\">邮箱</span><input type=\"email\" name=\"mail\" value=\"{mail}\" required></label>",
            "<label class=\"field\"><span class=\"fl\">个人网址</span><input name=\"url\" value=\"{url}\" placeholder=\"https://\"></label>",
            "<label class=\"field\"><span class=\"fl\">时区（IANA）</span><input name=\"timezone\" value=\"{utz}\" placeholder=\"Asia/Shanghai\"></label>",
            "<label class=\"field\"><span class=\"fl\">角色</span><input value=\"{role}\" disabled></label>",
            "</div><div class=\"form-actions\"><button class=\"btn primary\" type=\"submit\">保存资料</button></div></form></section>",
            "<section class=\"sec\" id=\"sec-password\" aria-labelledby=\"h-password\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-password\"><span class=\"sec-no\">02</span>修改密码</h2>",
            "<p class=\"sec-desc\">其他设备上的会话会被注销，需用新密码重新登录。</p></div></div>",
            "<form method=\"post\" action=\"/admin/profile/password\" class=\"form\">{csrf}",
            "<div class=\"field-grid\">",
            "<label class=\"field span2\"><span class=\"fl\">当前密码</span><input type=\"password\" name=\"old\" autocomplete=\"current-password\" placeholder=\"请输入当前密码\" required></label>",
            "<label class=\"field\"><span class=\"fl\">新密码</span><input type=\"password\" name=\"new\" autocomplete=\"new-password\" minlength=\"10\" placeholder=\"至少 10 位\" required></label>",
            "<label class=\"field\"><span class=\"fl\">确认新密码</span><input type=\"password\" name=\"new2\" autocomplete=\"new-password\" minlength=\"10\" placeholder=\"再次输入新密码\" required></label>",
            "</div><div class=\"form-actions\"><button class=\"btn\" type=\"submit\">修改密码</button></div></form></section>",
            "<section class=\"sec\" id=\"sec-2fa\" aria-labelledby=\"h-2fa\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-2fa\"><span class=\"sec-no\">03</span>两步验证（TOTP）</h2><p class=\"sec-desc\">{email_code_hint}</p></div></div>",
            "{totp_html}</section>",
            "<section class=\"sec\" id=\"sec-webauthn\" aria-labelledby=\"h-webauthn\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-webauthn\"><span class=\"sec-no\">04</span>安全密钥（WebAuthn）</h2></div></div>",
            "{wa_html}</section>",
            "<section class=\"sec\" id=\"sec-tokens\" aria-labelledby=\"h-tokens\">",
            "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-tokens\"><span class=\"sec-no\">05</span>API 令牌</h2></div></div>",
            "{tokens_html}</section>",
            "</div>",
            "<aside class=\"set-rail\">",
            "<div class=\"rail-box who-card\"><span class=\"seal seal--lg\" aria-hidden=\"true\">纸</span>",
            "<p class=\"who-name\">{display_name}</p><p class=\"who-login mono\">登录名 {name}</p>",
            "<p class=\"who-role\"><span class=\"tag\">{role}</span></p>",
            "<dl class=\"kv\"><dt>邮箱</dt><dd>{mail}</dd><dt>个人网址</dt><dd>{url_text}</dd><dt>时区</dt><dd>{utz}</dd><dt>站点时区</dt><dd>{tz}</dd></dl>",
            "<form method=\"post\" action=\"/admin/logout\">{csrf}<button class=\"btn ghost sm\" type=\"submit\">退出登录</button></form></div>",
            "<div class=\"rail-box\"><p class=\"rail-label\">本页目录</p>",
            "<nav class=\"set-nav\" aria-label=\"本页目录\"><a href=\"#sec-basic\"><span>01</span>基本资料</a><a href=\"#sec-password\"><span>02</span>修改密码</a><a href=\"#sec-2fa\"><span>03</span>两步验证</a><a href=\"#sec-webauthn\"><span>04</span>安全密钥</a><a href=\"#sec-tokens\"><span>05</span>API 令牌</a></nav>",
            "<p class=\"rail-tip\">令牌明文只在创建时显示一次；无法查看时请撤销后重建。</p></div>",
            "</aside></div>",
        ),
        rec_html = rec_html,
        csrf = a.form_hidden(),
        name = esc(&user.name),
        display_name = esc(&display_name),
        sn = esc(&user.screen_name),
        mail = esc(&user.mail),
        url = esc(&user.url),
        url_text = url_text,
        utz = esc(&user.timezone),
        role = esc(&user.role),
        totp_html = totp_html,
        wa_html = wa_html,
        email_code_hint = if a.st.cfg.security.login_email_code {
            if user.totp_enabled != 0 {
                "本站已开启邮箱验证码登录，但你已启用 TOTP，登录时优先使用 TOTP。"
            } else {
                "本站已开启邮箱验证码登录：密码通过后会向你的邮箱发送 6 位验证码（10 分钟有效）。"
            }
        } else {
            "邮箱验证码登录未开启（config.security.login_email_code=false）：未启用 TOTP 时仅需密码登录。"
        },
        tokens_html = tokens_html,
        tz = esc(&tz),
    );
    a.admin_page("个人资料", "profile", &body)
}
pub(crate) async fn profile_save(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let screen_name = a.f(&form, "screen_name").trim().to_string();
    let mail = a.f(&form, "mail").trim().to_string();
    let url = a.f(&form, "url").trim().to_string();
    let timezone = a.f(&form, "timezone").trim().to_string();
    if mail.is_empty() || !mail.contains('@') {
        return a.message_page("保存失败", "邮箱格式不正确。");
    }
    let timezone = if timezone.is_empty() {
        a.tz()
    } else if tz_parse(&timezone).is_ok() {
        timezone
    } else {
        return a.message_page("保存失败", "时区非法：需要 IANA 名称，如 Asia/Shanghai。");
    };
    let mut changed: Vec<&str> = Vec::new();
    if mail != user.mail {
        changed.push("email");
    }
    if screen_name != user.screen_name || url != user.url || timezone != user.timezone {
        changed.push("profile");
    }
    let _ = repo::user_update(&a.st.db, user.id, &screen_name, &mail, &url, &timezone, &user.role).await;
    emit_user_updated(a, user.id, &changed).await;
    a.audit("user.update", &user.name, "修改个人资料").await;
    a.redirect("/admin/profile?m=saved")
}

pub(crate) async fn profile_password(a: &mut Actx) -> Response {
    let Some(user) = a.user().cloned() else {
        return a.redirect("/admin/login");
    };
    let form = a.form();
    let old = a.f(&form, "old");
    let new = a.f(&form, "new");
    let new2 = a.f(&form, "new2");
    let hash = user.password_hash.clone();
    let oldc = old.clone();
    let Some(ok) = argon2_run(&a.st, move || password_verify(&hash, &oldc)).await else {
        return a.message_page("修改失败", "服务繁忙，请稍后再试。");
    };
    if !ok {
        return a.message_page("修改失败", "当前密码不正确。");
    }
    if new != new2 {
        return a.message_page("修改失败", "两次输入的新密码不一致。");
    }
    if new.len() < 10 || password_is_weak(&new) || new == user.name || new == old {
        return a.message_page("修改失败", "新密码至少 10 位、不能是弱口令、不能与登录名或旧密码相同。");
    }
    let sec = a.st.cfg.security.clone();
    let newc = new.clone();
    let Some(hashed) = argon2_run(&a.st, move || {
        password_hash(&newc, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    else {
        return a.message_page("修改失败", "服务繁忙，请稍后再试。");
    };
    let Ok(new_hash) = hashed else {
        return a.message_page("修改失败", "服务器内部错误。");
    };
    let _ = repo::user_set_password(&a.st.db, user.id, &new_hash).await;
    if let Some(h) = &a.sid_hash {
        let _ = repo::session_delete_user(&a.st.db, user.id, Some(h)).await;
    }
    emit_user_updated(a, user.id, &["password"]).await;
    a.audit("user.password", &user.name, "自行修改密码").await;
    a.redirect("/admin/profile?m=saved")
}

#[cfg(test)]
mod tests {
    use super::totp_qr_svg;
    use qrcode::{Color as QrColor, QrCode};

    #[test]
    fn totp_qr_svg_encodes_same_matrix() {
        let url = "otpauth://totp/Pagella:admin@example.com?secret=JBSWY3DPEHPK3PXP&issuer=Pagella";
        let svg = totp_qr_svg(url).expect("svg");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("viewBox=\"0 0 "));
        assert!(svg.contains("fill=\"#ffffff\""));
        let code = QrCode::new(url.as_bytes()).unwrap();
        let n = code.width();
        let d = svg.split("d=\"").nth(1).and_then(|s| s.split('"').next()).unwrap();
        let mut got = vec![false; n * n];
        for seg in d.split('z') {
            if seg.is_empty() {
                continue;
            }
            let body = seg.strip_prefix('M').expect("segment starts with M");
            let (pos, rest) = body.split_once('h').expect("has h run");
            let (xs, ys) = pos.split_once(' ').expect("x y");
            let x0: usize = xs.parse().unwrap();
            let y: usize = ys.parse().unwrap();
            let (run_s, tail) = rest.split_once("v1h-").expect("run rect");
            assert_eq!(run_s, tail);
            let run: usize = run_s.parse().unwrap();
            assert!(x0 >= 4 && y >= 4 && x0 + run <= n + 4, "quiet zone / bounds");
            for x in x0..x0 + run {
                got[(y - 4) * n + (x - 4)] = true;
            }
        }
        let want: Vec<bool> = code
            .to_colors()
            .into_iter()
            .map(|c| c == QrColor::Dark)
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn totp_qr_svg_handles_empty_data() {
        // 空串也允许编码（QrCode 可编码空数据）；只验证函数返回结构，不 panic。
        assert!(totp_qr_svg("").is_some());
    }
}
