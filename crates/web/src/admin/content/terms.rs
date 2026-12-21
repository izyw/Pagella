use super::*;

// ---------------------------------------------------------------------------
// 分类与标签
// ---------------------------------------------------------------------------

pub(crate) async fn metas_page(a: &Actx) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let mut tax_list: Vec<(String, String, bool)> = vec![
        ("category".to_string(), "分类".to_string(), true),
        ("tag".to_string(), "标签".to_string(), false),
    ];
    for t in crate::site_ext::regs().taxonomies.iter() {
        tax_list.push((t.name.clone(), t.label_or_name(), t.hierarchical));
    }
    let mut del_forms = String::new();
    let mut jump = String::new();
    let mut body = String::new();
    for (mtype, label, hierarchical) in &tax_list {
        let list = repo::meta_list(&a.st.db, mtype).await.unwrap_or_default();
        jump.push_str(&format!(
            "<a href=\"#tax-{mtype}\">{label}<span class=\"n mono\">{n}</span></a>",
            label = esc(label),
            n = list.len(),
        ));
        let mut terms = String::new();
        for m in list.iter() {
            let parent_ctrl = if *hierarchical {
                let mut opts = String::from("<option value=\"0\">无（顶级）</option>");
                for p in list.iter().filter(|p| p.id != m.id) {
                    opts.push_str(&format!(
                        "<option value=\"{}\"{}>{}</option>",
                        p.id,
                        if p.id == m.parent_id { " selected" } else { "" },
                        esc(&p.name)
                    ));
                }
                format!(
                    "<label class=\"field\"><span class=\"fl\">父级</span><select name=\"parent_id\" aria-label=\"父级\">{opts}</select></label>"
                )
            } else {
                String::new()
            };
            let desc_line = if m.description.trim().is_empty() {
                String::new()
            } else {
                format!("<span class=\"term-desc-line\">{}</span>", esc(&m.description))
            };
            terms.push_str(&format!(
                concat!(
                    "<details class=\"term\" id=\"term-{id}\"><summary>",
                    "<span class=\"term-name\">{name}</span><span class=\"term-slug mono\">{slug}</span>",
                    "<span class=\"term-meta\"><span class=\"cnt mono\">{cnt} 篇</span>{desc_line}</span></summary>",
                    "<div class=\"term-body\"><form id=\"mf-{id}\" method=\"post\" action=\"/admin/metas/save\" class=\"form term-form\">",
                    "{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><input type=\"hidden\" name=\"type\" value=\"{mtype}\">",
                    "<div class=\"field-grid\">",
                    "<label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" value=\"{name}\" required></label>",
                    "<label class=\"field\"><span class=\"fl\">slug</span><input name=\"slug\" value=\"{slug}\" placeholder=\"slug\"></label>",
                    "<label class=\"field span2\"><span class=\"fl\">描述</span><input name=\"description\" value=\"{desc}\" placeholder=\"一句话描述（可选）\"></label>",
                    "<label class=\"field\"><span class=\"fl\">排序</span><input name=\"sort_order\" value=\"{so}\" class=\"w60\" inputmode=\"numeric\"></label>",
                    "{parent_ctrl}",
                    "</div>",
                    "<div class=\"form-actions\"><button class=\"btn btn--primary btn--sm\" type=\"submit\">保存</button>",
                    "<button class=\"link danger\" type=\"submit\" form=\"md-{id}\" data-confirm=\"确认删除{mtype_label}「{name}」？关联关系会一并解除。\">删除</button></div>",
                    "</form></div></details>",
                ),
                id = m.id,
                csrf = a.form_hidden(),
                mtype = mtype,
                mtype_label = esc(label),
                name = esc(&m.name),
                slug = esc(&m.slug),
                desc = esc(&m.description),
                desc_line = desc_line,
                so = m.sort_order,
                parent_ctrl = parent_ctrl,
                cnt = m.count,
            ));
            del_forms.push_str(&format!(
                "<form id=\"md-{id}\" method=\"post\" action=\"/admin/metas/{id}/delete\" class=\"hidden\">{csrf}</form>",
                id = m.id,
                csrf = a.form_hidden()
            ));
        }
        if terms.is_empty() {
            terms.push_str(&format!("<p class=\"term-empty\">还没有{label}，在右侧新建一个。</p>", label = esc(label)));
        }
        let parent_new = if *hierarchical {
            let mut opts = String::from("<option value=\"0\">无（顶级）</option>");
            for p in list.iter() {
                opts.push_str(&format!("<option value=\"{}\">{}</option>", p.id, esc(&p.name)));
            }
            format!("<label class=\"field\"><span class=\"fl\">父级</span><select name=\"parent_id\">{opts}</select></label>")
        } else {
            String::new()
        };
        body.push_str(&format!(
            concat!(
                "<section class=\"sec\" id=\"tax-{mtype}\" aria-labelledby=\"h-{mtype}\">",
                "<div class=\"sec-head\"><div><h2 class=\"sec-title\" id=\"h-{mtype}\"><span class=\"sec-no\">{no}</span>{label} <span class=\"mono muted small\">{mtype}</span></h2>",
                "<p class=\"sec-desc\">展开条目可直接改名、改 slug 与描述；删除{label}会同时解除它与内容的关联。</p></div></div>",
                "<div class=\"tax-layout\">",
                "<div class=\"tax-list\">{terms}</div>",
                "<aside class=\"create-box\"><p class=\"ttl\">新增{label}</p>",
                "<form method=\"post\" action=\"/admin/metas/save\" class=\"form\">{csrf}",
                "<input type=\"hidden\" name=\"id\" value=\"0\"><input type=\"hidden\" name=\"type\" value=\"{mtype}\">",
                "<label class=\"field\"><span class=\"fl\">名称</span><input name=\"name\" required placeholder=\"新{label}名称\"></label>",
                "<label class=\"field\"><span class=\"fl\">slug</span><input name=\"slug\" placeholder=\"留空自动生成\"></label>",
                "<label class=\"field\"><span class=\"fl\">描述</span><input name=\"description\" placeholder=\"可选\"></label>",
                "{parent_new}",
                "<label class=\"field\"><span class=\"fl\">排序</span><input name=\"sort_order\" value=\"0\" class=\"w60\" inputmode=\"numeric\"></label>",
                "<div class=\"form-actions\"><button class=\"btn btn--primary btn--sm\" type=\"submit\">新增{label}</button></div>",
                "</form></aside></div></section>",
            ),
            no = if *mtype == "category" { "01" } else if *mtype == "tag" { "02" } else { "03" },
            mtype = mtype,
            label = esc(label),
            csrf = a.form_hidden(),
            parent_new = parent_new,
            terms = terms,
        ));
    }
    let body = format!(
        "<nav class=\"tax-jump\" aria-label=\"类型\"><span class=\"lbl\">类型</span>{jump}</nav>{body}{del_forms}",
        jump = jump,
        body = body,
        del_forms = del_forms,
    );
    a.admin_page("分类与标签", "metas", &body)
}

pub(crate) async fn meta_save(a: &mut Actx) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let form = a.form();
    let id: i64 = a.f(&form, "id").trim().parse().unwrap_or(0);
    let mtype_in = a.f(&form, "type");
    let mtype: String = if mtype_in == "category" || mtype_in == "tag" || crate::site_ext::tax_def(&mtype_in).is_some() {
        mtype_in
    } else {
        "category".to_string()
    };
    let name = a.f(&form, "name").trim().to_string();
    if name.is_empty() {
        return a.message_page("保存失败", "名称不能为空。");
    }
    let slug_in = a.f(&form, "slug");
    let slug = if slug_in.trim().is_empty() {
        String::new()
    } else {
        slugify_ascii(&slug_in)
    };
    let description = a.f(&form, "description").trim().to_string();
    let sort_order: i64 = a.f(&form, "sort_order").trim().parse().unwrap_or(0);
    let parent_raw: i64 = a.f(&form, "parent_id").trim().parse().unwrap_or(0);
    let parent_id: i64 = if parent_raw <= 0 || parent_raw == id {
        0
    } else {
        match repo::meta_by_id(&a.st.db, parent_raw).await.ok().flatten() {
            Some(p) if p.r#type == mtype => {
                if id > 0 {
                    let desc = repo::meta_descendant_ids(&a.st.db, &mtype, id).await.unwrap_or_default();
                    if desc.contains(&parent_raw) {
                        return a.message_page("保存失败", "父级不能选择当前术语的下级。");
                    }
                }
                parent_raw
            }
            _ => return a.message_page("保存失败", "父级术语不存在或不属于同一分类法。"),
        }
    };
    let old = if id > 0 { repo::meta_by_id(&a.st.db, id).await.ok().flatten() } else { None };
    let mut meta_changed: Vec<&'static str> = Vec::new();
    let new_id = if id > 0 {
        let slug_final = if slug.is_empty() {
            old.as_ref().map(|x| x.slug.clone()).unwrap_or_default()
        } else {
            slug.clone()
        };
        if let Some(o) = &old {
            if o.name != name {
                meta_changed.push("name");
            }
            if o.slug != slug_final {
                meta_changed.push("slug");
            }
            if o.description != description {
                meta_changed.push("description");
            }
            if o.sort_order != sort_order {
                meta_changed.push("sort_order");
            }
            if o.parent_id != parent_id {
                meta_changed.push("parent_id");
            }
        }
        if let Err(e) = repo::meta_update_full(&a.st.db, id, &name, &slug_final, &description, sort_order, parent_id).await {
            return a.message_page("保存失败", &format!("{e:#}"));
        }
        id
    } else {
        match repo::meta_create_full(&a.st.db, &name, &slug, &mtype, &description, sort_order, parent_id).await {
            Ok(nid) => nid,
            Err(e) => return a.message_page("保存失败", &format!("{e:#}")),
        }
    };
    if id > 0 {
        if !meta_changed.is_empty() && a.st.plugins.has_hook("action.meta.updated") {
            let ev = json!({"type": mtype.as_str(), "id": id, "changed": meta_changed});
            a.st.plugins.run_action("action.meta.updated", &a.st.db, &ev.to_string()).await;
        }
    } else if a.st.plugins.has_hook("action.meta.created") {
        let ev = json!({"type": mtype.as_str(), "id": new_id, "name": name, "slug": slug, "parent_id": parent_id});
        a.st.plugins.run_action("action.meta.created", &a.st.db, &ev.to_string()).await;
    }
    let _ = a.st.bump_epoch().await;
    a.audit("meta.update", &name, &format!("type={mtype} id={id}")).await;
    a.st.spawn_static_rebuild();
    a.redirect("/admin/metas?m=saved")
}

pub(crate) async fn meta_delete(a: &mut Actx, id: i64) -> Response {
    if !a.can("metas") {
        return a.forbidden("当前角色无权管理分类与标签");
    }
    let Some(m) = repo::meta_by_id(&a.st.db, id).await.ok().flatten() else {
        return not_found(a);
    };
    let _ = repo::meta_delete(&a.st.db, id).await;
    let _ = a.st.bump_epoch().await;
    a.audit("meta.delete", &m.name, &format!("type={} id={id}", m.r#type)).await;
    if a.st.plugins.has_hook("action.meta.deleted") {
        let ev = json!({"type": m.r#type, "id": m.id, "name": m.name});
        a.st.plugins.run_action("action.meta.deleted", &a.st.db, &ev.to_string()).await;
    }
    a.st.spawn_static_rebuild();
    a.redirect("/admin/metas?m=deleted")
}
