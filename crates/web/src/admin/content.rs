//! 后台内容类模块：文章/页面、分类标签、评论、媒体、用户、主题、插件、设置、工具。

use super::*;

use pagella_core::util::slugify_ascii;
use pagella_render::{excerpt_from_html, html_hash, render_markdown, sanitize};

/// 内容类型的权限分区：post 归 posts，page 归 pages，自定义类型归 posts。
pub(crate) fn kind_section(kind: &str) -> &'static str {
    if kind == "page" {
        "pages"
    } else {
        "posts"
    }
}

/// 内容类型的后台基路径：post→/admin/posts，page→/admin/pages，自定义类型→/admin/contents/<kind>。
fn kind_base(kind: &str) -> String {
    match kind {
        "post" => "/admin/posts".to_string(),
        "page" => "/admin/pages".to_string(),
        other => format!("/admin/contents/{other}"),
    }
}

/// 内容类型的中文标签（内置文章/页面或插件注册类型的 label）。
fn kind_label(kind: &str) -> String {
    match kind {
        "post" => "文章".to_string(),
        "page" => "页面".to_string(),
        other => crate::site_ext::type_def(other)
            .map(|t| t.label_or_name())
            .unwrap_or_else(|| other.to_string()),
    }
}

/// 注册类型字段 → 后台表单控件（`tf_<key>`；布尔为复选框，其余按类型选控件）。
fn type_field_html(f: &pagella_plugin::registry::FieldDef, val: &str) -> String {
    let ctrl = format!("tf_{}", f.key);
    let name = esc(&ctrl);
    let req = if f.required { " required" } else { "" };
    let mark = if f.required { " *" } else { "" };
    let hint = if f.description.trim().is_empty() {
        String::new()
    } else {
        format!("<span class=\"muted small\">{}</span>", esc(&f.description))
    };
    if f.field_type == "bool" {
        let checked = if matches!(val.trim(), "1" | "true" | "yes" | "on") { " checked" } else { "" };
        return format!(
            "<label class=\"row\"><input type=\"checkbox\" name=\"{name}\" value=\"1\"{checked}> {label}{mark}</label>{hint}",
            label = esc(&f.label_or_key()),
        );
    }
    let label = esc(&f.label_or_key());
    if f.field_type == "textarea" {
        return format!(
            "<label>{label}{mark}<textarea name=\"{name}\" rows=\"3\"{req}>{val}</textarea></label>{hint}",
            val = esc(val)
        );
    }
    if f.field_type == "select" {
        let opts: String = f
            .options
            .iter()
            .map(|o| format!("<option value=\"{o}\"{}>{o}</option>", sel(o == val.trim()), o = esc(o)))
            .collect();
        return format!("<label>{label}{mark}<select name=\"{name}\">{opts}</select></label>{hint}");
    }
    let input_type = match f.field_type.as_str() {
        "number" => "number",
        "date" => "date",
        "url" => "url",
        _ => "text",
    };
    let step = if input_type == "number" { " step=\"any\"" } else { "" };
    format!(
        "<label>{label}{mark}<input type=\"{input_type}\" name=\"{name}\" value=\"{val}\"{step}{req}></label>{hint}",
        val = esc(val)
    )
}


mod comments;
mod media;
mod plugins;
mod posts;
mod replay;
mod revisions;
mod settings;
mod terms;
mod theme;
mod tools;
mod users;

pub(crate) use comments::*;
pub(crate) use media::*;
pub(crate) use plugins::*;
pub(crate) use posts::*;
pub(crate) use replay::*;
pub(crate) use revisions::*;
pub(crate) use settings::*;
pub(crate) use terms::*;
pub(crate) use theme::*;
pub(crate) use tools::*;
pub(crate) use users::*;

#[cfg(test)]
mod pre_restore_backup_tests {
    use super::pre_restore_backup;

    /// 恢复前留底失败必须上抛（handler 据此中止恢复）：目标路径父级是普通文件，
    /// `backup_to` 的 create_dir_all / VACUUM INTO 必然失败。
    #[tokio::test]
    async fn pre_restore_backup_failure_aborts_via_error() {
        let base = std::env::temp_dir().join(format!("pagella-prerestore-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("live.db");
        let db = pagella_core::db::Db::connect(&db_path, 5000).await.unwrap();
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let pre = blocker.join("pre-restore.db");
        let err = pre_restore_backup(&db, &pre).await.expect_err("留底失败必须以 Err 返回，handler 才能中止恢复");
        assert!(!err.to_string().is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 正常路径：留底成功生成可打开的副本文件（防止判定抽取把正常备份弄坏）。
    #[tokio::test]
    async fn pre_restore_backup_success_creates_file() {
        let base = std::env::temp_dir().join(format!("pagella-prerestore-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("live.db");
        let db = pagella_core::db::Db::connect(&db_path, 5000).await.unwrap();
        let pre = base.join("pre-restore.db");
        pre_restore_backup(&db, &pre).await.unwrap();
        assert!(pre.is_file(), "留底成功应生成副本文件");
        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod order_setting_tests {
    use super::theme_setting_input;
    use pagella_theme::{SettingDef, SettingOption};

    fn def() -> SettingDef {
        SettingDef {
            key: "nav_items".into(),
            kind: "order".into(),
            label: "顶部导航".into(),
            default: None,
            options: vec![
                SettingOption { value: "home".into(), label: "首页".into() },
                SettingOption { value: "archives".into(), label: "归档".into() },
                SettingOption { value: "tags".into(), label: "标签".into() },
            ],
            description: String::new(),
        }
    }

    #[test]
    fn order_control_keeps_saved_order_and_checks() {
        let html = theme_setting_input("nav_items", &def(), "tags,home");
        assert!(html.contains("data-order-list"));
        assert!(html.contains("name=\"s_nav_items\" value=\"tags,home\""));
        let i_tags = html.find("data-val=\"tags\"").unwrap();
        let i_home = html.find("data-val=\"home\"").unwrap();
        let i_arch = html.find("data-val=\"archives\"").unwrap();
        assert!(i_tags < i_home && i_home < i_arch, "已选顺序在前，未选随后");
        let seg = |i: usize| -> &str { &html[i..html.len().min(i + 220)] };
        assert!(seg(i_tags).contains(" checked>"));
        assert!(seg(i_home).contains(" checked>"));
        assert!(!seg(i_arch).contains(" checked>"));
        assert!(html.contains("<div class=\"field\">"), "外层不能用 label 包住 checkbox 列表");
    }
}
