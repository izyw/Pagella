use super::*;

// ---------------------------------------------------------------------------
// 用户
// ---------------------------------------------------------------------------

pub(crate) async fn users_page(a: &Actx) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let users = repo::user_list(&a.st.db).await.unwrap_or_default();
    let tz = a.tz();
    let mut trs = String::new();
    let mut del_forms = String::new();
    for u in &users {
        let sn_line = if u.screen_name.trim().is_empty() {
            String::new()
        } else {
            format!("<br><span class=\"muted small\">{}</span>", esc(&u.screen_name))
        };
        let del = if u.id != a.uid() {
            format!("<button class=\"btn btn--ghost btn--sm del\" type=\"submit\" form=\"udel-{id}\" data-confirm=\"确认删除用户 {name}？\">删除</button>", id = u.id, name = esc(&u.name))
        } else {
            "<button class=\"btn btn--ghost btn--sm\" type=\"button\" disabled title=\"不能删除当前登录账号\">删除</button>".to_string()
        };
        trs.push_str(&format!(
            "<tr><td class=\"mono\">{id}</td><td><strong class=\"user-name\">{name}</strong>{sn_line}</td><td class=\"user-mail\">{mail}</td><td><span class=\"tag\">{role}</span></td><td>{act}</td><td class=\"col-date mono\">{created}</td><td class=\"col-ops\"><div class=\"ops\"><a class=\"btn btn--sm\" href=\"/admin/users/{id}\">编辑</a>{del}</div></td></tr>",
            id = u.id,
            name = esc(&u.name),
            sn_line = sn_line,
            mail = esc(&u.mail),
            role = esc(&u.role),
            act = if u.activated != 0 { "正常" } else { "停用" },
            created = esc(&fmt_dt(u.created_at, &tz, "%Y-%m-%d")),
            del = del,
        ));
        if u.id != a.uid() {
            del_forms.push_str(&format!(
                "<form id=\"udel-{id}\" method=\"post\" action=\"/admin/users/{id}/delete\" class=\"hidden\">{csrf}</form>",
                id = u.id,
                csrf = a.form_hidden()
            ));
        }
    }
    let body = format!(
        "<div class=\"toolbar\"><p class=\"hint toolbar-note\">角色：admin 全部权限；editor 内容与评论；author 仅自己的文章；visitor 不可登录后台。</p><span class=\"result-meta\"><a class=\"btn btn--primary btn--sm\" href=\"/admin/users/new\">＋ 新建用户</a></span></div><div class=\"panel\"><div class=\"table-wrap\"><table class=\"table users-table\"><thead><tr><th>ID</th><th>登录名 / 显示名</th><th>邮箱</th><th>角色</th><th>状态</th><th class=\"col-date\">创建</th><th class=\"col-ops\">操作</th></tr></thead><tbody>{trs}</tbody></table></div></div>{del_forms}",
        trs = trs,
        del_forms = del_forms
    );
    a.admin_page("用户", "users", &body)
}

pub(crate) async fn user_edit(a: &Actx, id: i64) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let existing = if id > 0 {
        match repo::user_by_id(&a.st.db, id).await.ok().flatten() {
            Some(u) => Some(u),
            None => return not_found(a),
        }
    } else {
        None
    };
    let (name, sn, mail, url, role, tz_user, activated) = match &existing {
        Some(u) => (
            u.name.clone(),
            u.screen_name.clone(),
            u.mail.clone(),
            u.url.clone(),
            u.role.clone(),
            u.timezone.clone(),
            u.activated != 0,
        ),
        None => (String::new(), String::new(), String::new(), String::new(), "author".to_string(), a.tz(), true),
    };
    let roles = ["admin", "editor", "author", "visitor"]
        .iter()
        .map(|r| format!("<option value=\"{r}\"{}>{r}</option>", if *r == role { " selected" } else { "" }))
        .collect::<String>();
    let heading = if id > 0 { format!("编辑用户：{}", name) } else { "新建用户".to_string() };
    let body = format!(
        "<div class=\"set-single\"><form method=\"post\" action=\"/admin/users/save\" class=\"form\">{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><div class=\"field-grid\"><label class=\"field\"><span class=\"fl\">登录名</span><input name=\"name\" value=\"{name}\" autocomplete=\"username\" placeholder=\"字母数字\" {dis} required><span class=\"hint\">{name_note}</span></label><label class=\"field\"><span class=\"fl\">显示名</span><input name=\"screen_name\" value=\"{sn}\" autocomplete=\"name\"></label><label class=\"field\"><span class=\"fl\">邮箱</span><input type=\"email\" name=\"mail\" value=\"{mail}\" autocomplete=\"email\" required></label><label class=\"field\"><span class=\"fl\">个人网址</span><input type=\"url\" name=\"url\" value=\"{url}\" autocomplete=\"url\" placeholder=\"https://\"></label><label class=\"field\"><span class=\"fl\">角色</span><select name=\"role\">{roles}</select></label><label class=\"field\"><span class=\"fl\">时区（IANA）</span><input name=\"timezone\" value=\"{utz}\" placeholder=\"Asia/Shanghai\"></label><label class=\"field span2\"><span class=\"fl\">{pwd_label}</span><input type=\"password\" name=\"password\" autocomplete=\"new-password\" placeholder=\"{pwd_ph}\" {pwd_req}></label><label class=\"check span2\"><input type=\"checkbox\" name=\"activated\" value=\"1\"{act}><span>启用账号</span></label></div><div class=\"form-actions\"><button class=\"btn btn--primary\" type=\"submit\">保存</button><a class=\"btn btn--ghost\" href=\"/admin/users\">返回列表</a></div></form></div>",
        csrf = a.form_hidden(),
        id = id,
        name = esc(&name),
        name_note = if id > 0 { "登录名创建后不可修改" } else { "字母、数字、下划线或连字符；创建后不可修改" },
        dis = if id > 0 { "disabled" } else { "" },
        sn = esc(&sn),
        mail = esc(&mail),
        url = esc(&url),
        roles = roles,
        utz = esc(&tz_user),
        pwd_label = if id > 0 { "重置密码" } else { "初始密码" },
        pwd_ph = if id > 0 { "留空则不修改当前密码" } else { "至少 10 位" },
        pwd_req = if id > 0 { "" } else { "required minlength=\"10\"" },
        act = if activated { " checked" } else { "" },
    );
    a.admin_page(&heading, "users", &body)
}

pub(crate) async fn hash_password(st: &AppState, pw: String) -> Result<String, String> {
    let sec = st.cfg.security.clone();
    tokio::task::spawn_blocking(move || {
        password_hash(&pw, sec.argon2_memory_kib, sec.argon2_iterations, sec.argon2_parallelism)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

pub(crate) async fn user_save(a: &mut Actx) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    let form = a.form();
    let id: i64 = a.f(&form, "id").trim().parse().unwrap_or(0);
    let name = a.f(&form, "name").trim().to_string();
    let screen_name = a.f(&form, "screen_name").trim().to_string();
    let mail = a.f(&form, "mail").trim().to_string();
    let url = a.f(&form, "url").trim().to_string();
    let role = a.f(&form, "role");
    let role = if ["admin", "editor", "author", "visitor"].contains(&role.as_str()) { role } else { "author".to_string() };
    let tz = a.f(&form, "timezone").trim().to_string();
    let tz = if tz.is_empty() || tz_parse(&tz).is_ok() { if tz.is_empty() { a.tz() } else { tz } } else { return a.message_page("保存失败", "时区非法。") };
    let pw = a.f(&form, "password");
    let activated = form.contains_key("activated");
    if mail.is_empty() || !mail.contains('@') {
        return a.message_page("保存失败", "邮箱格式不正确。");
    }
    if id == 0 {
        if name.len() < 2 || name.len() > 32 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return a.message_page("保存失败", "登录名需为 2–32 位字母数字（可含 _ -）。");
        }
        if repo::user_by_login(&a.st.db, &name).await.ok().flatten().is_some() {
            return a.message_page("保存失败", "登录名已存在。");
        }
        if pw.len() < 10 || password_is_weak(&pw) {
            return a.message_page("保存失败", "初始密码至少 10 位且不能是弱口令。");
        }
        let Ok(hash) = hash_password(&a.st, pw).await else {
            return a.message_page("保存失败", "密码哈希失败。");
        };
        let slug = slugify_ascii(&name);
        let Ok(uid) = repo::user_create(&a.st.db, &name, &slug, &mail, &hash, &role, &tz).await else {
            return a.message_page("保存失败", "创建用户失败。");
        };
        let _ = repo::user_update(&a.st.db, uid, &screen_name, &mail, &url, &tz, &role).await;
        let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?").bind(if activated { 1i64 } else { 0 }).bind(uid).execute(&a.st.db.pool).await;
        a.audit("user.create", &name, &format!("uid={uid} role={role}")).await;
        if a.st.plugins.has_hook("action.user.created") {
            let ev = json!({"user_id": uid, "name": name, "role": role, "by_admin": true, "actor_id": a.uid()});
            a.st.plugins.run_action("action.user.created", &a.st.db, &ev.to_string()).await;
        }
        a.redirect("/admin/users?m=created")
    } else {
        let Some(target) = repo::user_by_id(&a.st.db, id).await.ok().flatten() else {
            return not_found(a);
        };
        if id == a.uid() && (role != target.role || !activated) {
            return a.message_page("保存失败", "不能修改自己的角色或停用自己。");
        }
        if target.role == "admin" && role != "admin" {
            let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND activated = 1")
                .fetch_one(&a.st.db.pool)
                .await
                .unwrap_or(1);
            if n <= 1 {
                return a.message_page("保存失败", "至少保留一名启用的管理员。");
            }
        }
        let _ = repo::user_update(&a.st.db, id, &screen_name, &mail, &url, &tz, &role).await;
        let _ = sqlx::query("UPDATE users SET activated = ? WHERE id = ?").bind(if activated { 1i64 } else { 0 }).bind(id).execute(&a.st.db.pool).await;
        let mut detail = format!("uid={id} role={role}");
        let mut changed: Vec<&str> = Vec::new();
        if target.role != role {
            changed.push("role");
        }
        if target.mail != mail {
            changed.push("email");
        }
        if target.screen_name != screen_name || target.url != url || target.timezone != tz {
            changed.push("profile");
        }
        if !pw.trim().is_empty() {
            if pw.len() < 10 || password_is_weak(&pw) {
                return a.message_page("保存失败", "新密码至少 10 位且不能是弱口令。");
            }
            let Ok(hash) = hash_password(&a.st, pw).await else {
                return a.message_page("保存失败", "密码哈希失败。");
            };
            let _ = repo::user_set_password(&a.st.db, id, &hash).await;
            let except = if id == a.uid() { a.sid_hash.clone() } else { None };
            let _ = repo::session_delete_user(&a.st.db, id, except.as_deref()).await;
            a.audit("user.password", &target.name, "管理员重置密码").await;
            detail.push_str(" + 重置密码");
            changed.push("password");
        }
        a.audit("user.update", &target.name, &detail).await;
        emit_user_updated(a, id, &changed).await;
        a.redirect("/admin/users?m=saved")
    }
}

pub(crate) async fn user_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("users") {
        return a.forbidden("当前角色无权管理用户");
    }
    if id == a.uid() {
        return a.message_page("操作失败", "不能删除当前登录的账号。");
    }
    let Some(target) = repo::user_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    if target.role == "admin" {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND activated = 1")
            .fetch_one(&a.st.db.pool)
            .await
            .unwrap_or(1);
        if n <= 1 {
            return a.message_page("操作失败", "至少保留一名启用的管理员。");
        }
    }
    let _ = repo::user_delete(&a.st.db, id).await;
    let _ = repo::session_delete_user(&a.st.db, id, None).await;
    a.audit("user.delete", &target.name, &format!("uid={id}")).await;
    if a.st.plugins.has_hook("action.user.deleted") {
        let ev = json!({"user_id": id, "name": target.name, "actor_id": a.uid()});
        a.st.plugins.run_action("action.user.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.redirect("/admin/users?m=deleted")
}
