//! Pagella 主题系统（§10）。
//!
//! - `theme.toml` 清单解析与校验（api==1）
//! - minijinja 模板环境（autoescape 强制、白名单过滤器与函数）
//! - 子主题一层继承（先找子主题目录，再逐文件回退父主题）
//! - 在线编辑：白名单后缀、≤256KB、保存前备份到目标同目录 `.bak-<ts>-<rand>`（审计 #4：备份失败中止保存），再原子写
//! - zip 导入：复用 core 的 `extract_zip_safe`

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{anyhow, bail, Context, Result};
use minijinja::value::Value;
use minijinja::{AutoEscape, Environment, Output, State};
use serde::{Deserialize, Serialize};
use pagella_core::util::{
    atomic_write, extract_zip_safe, fmt_local, now, random_hex, safe_join, sha256_hex, slugify_anchor,
    slugify_ascii,
};
use pagella_core::version::THEME_API;
use pagella_render::{excerpt_from_html, render_markdown, strip_html};

mod html_min;


mod manifest;
mod runtime;
mod engine;
mod engine_build;
mod files;
mod helpers;

pub use manifest::*;
pub use runtime::*;
pub use engine::*;
pub use helpers::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("pagella-theme-test-{tag}-{}", random_hex(4)));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_min_theme(dir: &Path, slug: &str) {
        fs::create_dir_all(dir.join("partials")).unwrap();
        fs::write(
            dir.join("theme.toml"),
            format!("slug = \"{slug}\"\nname = \"T\"\nversion = \"1.0.0\"\napi = 1\n"),
        )
        .unwrap();
        for t in REQUIRED_TEMPLATES {
            fs::write(dir.join(t), format!("<!-- {t} -->{{% block content %}}{{% endblock %}}")).unwrap();
        }
        fs::write(dir.join("index.html"), "{% extends \"layout.html\" %}{% block content %}{{ posts|length }}{% endblock %}").unwrap();
    }

    #[test]
    fn manifest_rejects_bad_api() {
        let m = ThemeManifest::parse("slug=\"x\"\napi=2\n");
        assert!(m.is_err());
        let ok = ThemeManifest::parse("slug=\"x\"\napi=1\nsettings=[{key=\"a\",type=\"bool\",default=true}]").unwrap();
        assert_eq!(ok.setting_defaults().get("a").unwrap(), "1");
    }

    #[test]
    fn child_theme_assets_resolve_through_parent_chain() {
        let root = tmp_dir("assets");
        let themes = root.join("themes");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(parent.join("style.css"), "body{}").unwrap();
        let child = themes.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(
            child.join("theme.toml"),
            "slug = \"child\"\nname = \"C\"\nversion = \"1.0.0\"\napi = 1\nparent = \"parent\"\n",
        )
        .unwrap();
        fs::write(child.join("own.css"), "x{}").unwrap();
        // 子主题自己的资源优先
        assert_eq!(resolve_theme_asset(&themes, "child", "own.css").unwrap(), child.join("own.css"));
        // 子主题没有的资源沿父主题目录链找到
        assert_eq!(resolve_theme_asset(&themes, "child", "style.css").unwrap(), parent.join("style.css"));
        // 子主题同名文件覆盖父主题
        fs::write(child.join("style.css"), "child{}").unwrap();
        assert_eq!(resolve_theme_asset(&themes, "child", "style.css").unwrap(), child.join("style.css"));
        // 越界 / 非法 slug / 不存在 → None
        assert!(resolve_theme_asset(&themes, "child", "../default/index.html").is_none());
        assert!(resolve_theme_asset(&themes, "child", "/etc/passwd").is_none());
        assert!(resolve_theme_asset(&themes, "child", "a//b").is_none());
        assert!(resolve_theme_asset(&themes, "Bad_Slug", "x").is_none());
        assert!(resolve_theme_asset(&themes, "child", "nope.css").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_rejects_slug_mismatch_and_discover_uses_dir_slug() {
        let root = tmp_dir("slugmismatch");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        // 清单里的 slug 写成 default，但目录叫 demo-skin
        write_min_theme(&themes.join("demo-skin"), "default");
        let eng = ThemeEngine::load(themes.clone(), backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let err = eng.validate_for_activation("demo-skin").unwrap_err().to_string();
        assert!(err.contains("不一致"), "err={err}");
        // 列表按目录名展示，不再与管理清单里的 slug 撞名
        let list = eng.discover("default");
        assert!(list.iter().any(|t| t.slug == "demo-skin"), "应按目录名列出 demo-skin");
        assert_eq!(list.iter().filter(|t| t.slug == "default").count(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn child_theme_inherits_parent_settings_definitions() {
        let root = tmp_dir("childsettings");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(
            parent.join("theme.toml"),
            "slug=\"parent\"\nname=\"P\"\nversion=\"1.0.0\"\napi=1\nsettings=[\n{key=\"a\",type=\"text\",default=\"pa\"},\n{key=\"b\",type=\"bool\",default=true},\n]\n",
        )
        .unwrap();
        let child = themes.join("child");
        write_min_theme(&child, "child");
        fs::write(
            child.join("theme.toml"),
            "slug=\"child\"\nname=\"C\"\nversion=\"1.0.0\"\napi=1\nparent=\"parent\"\nsettings=[\n{key=\"b\",type=\"bool\",default=false},\n{key=\"c\",type=\"text\",default=\"cc\"},\n]\n",
        )
        .unwrap();
        fs::write(
            child.join("index.html"),
            "{% extends \"layout.html\" %}{% block content %}{{ settings(\"a\") }}|{{ settings(\"b\") }}|{{ settings(\"c\") }}|{% if has_setting(\"a\") %}Y{% else %}N{% endif %}{% endblock %}",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "child", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let keys: Vec<String> = eng.merged_settings("child").into_iter().map(|s| s.key).collect();
        assert_eq!(keys, vec!["a", "b", "c"], "父顺序 + 子新增追加，同名不留重复");
        let d = eng.merged_setting_defaults("child");
        assert_eq!(d.get("a").unwrap(), "pa");
        assert_eq!(d.get("b").unwrap(), "0", "子主题同名声明覆盖父默认");
        assert_eq!(d.get("c").unwrap(), "cc");
        // 运行时（模板里的 settings()/has_setting()）同样能看到合并后的键：a 来自父、b 被子的 false 覆盖、c 是子新增
        let out = eng.runtime().render("index.html", &minijinja::context! {}).unwrap();
        assert!(out.contains("pa|0|cc|Y"), "out={out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_asset_path_uses_cached_parent_chain() {
        let root = tmp_dir("assetpath");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let parent = themes.join("parent");
        write_min_theme(&parent, "parent");
        fs::write(parent.join("style.css"), "body{}").unwrap();
        let child = themes.join("child");
        write_min_theme(&child, "child");
        fs::write(
            child.join("theme.toml"),
            "slug = \"child\"\nname = \"C\"\nversion = \"1.0.0\"\napi = 1\nparent = \"parent\"\n",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        assert_eq!(eng.asset_path("child", "style.css").unwrap(), parent.join("style.css"));
        // 子主题同名文件覆盖父主题
        fs::write(child.join("style.css"), "c{}").unwrap();
        assert_eq!(eng.asset_path("child", "style.css").unwrap(), child.join("style.css"));
        // 越界/非法/不存在 → None
        assert!(eng.asset_path("child", "../default/theme.toml").is_none());
        assert!(eng.asset_path("Bad_Slug", "x").is_none());
        assert!(eng.asset_path("child", "nope.css").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_loads_renders_and_saves_with_backup() {
        let root = tmp_dir("load");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        let eng = ThemeEngine::load(
            themes.clone(),
            backups.clone(),
            "default",
            "https://example.com",
            "Asia/Shanghai",
            &HashMap::new(),
        )
        .unwrap();
        let rt = eng.runtime();
        let out = rt
            .render("index.html", &minijinja::context! { posts => vec![1, 2, 3] })
            .unwrap();
        assert!(out.contains('3'));
        // 原地保存 + 旧文件备份
        let saved = eng.save_file("default", "index.html", "{% extends \"layout.html\" %}{% block content %}patched{% endblock %}").unwrap();
        assert!(saved.starts_with(&themes));
        eng.reload("default", &HashMap::new()).unwrap();
        let out2 = eng.runtime().render("index.html", &minijinja::context! { posts => Vec::<i32>::new() }).unwrap();
        assert!(out2.contains("patched"));
        // 审计 #4：备份落在目标同目录 `.bak-<ts>-<rand>`（旧 backups/theme/<slug>/<ts>/ 已废弃）
        let mut found = false;
        if let Ok(rd) = fs::read_dir(themes.join("default")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.contains(".bak-") {
                    found = true;
                }
            }
        }
        assert!(found, "备份文件未生成");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn date_filter_and_settings() {
        let root = tmp_dir("date");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        fs::write(
            themes.join("default/theme.toml"),
            "slug=\"default\"\napi=1\nsettings=[{key=\"accent\",type=\"color\",default=\"#b23\"}]",
        )
        .unwrap();
        fs::write(themes.join("default/index.html"), "{% extends \"layout.html\" %}{% block content %}{{ 0|date(\"%Y-%m-%d %H:%M\", \"Asia/Shanghai\") }}|{{ settings(\"accent\") }}|{% if has_setting(\"nope\") %}yes{% else %}no{% endif %}{% endblock %}").unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let out = eng.runtime().render("index.html", &minijinja::context! {}).unwrap();
        assert!(out.contains("1970-01-01 08:00"), "out={out}");
        assert!(out.contains("#b23"));
        assert!(out.contains("|no"), "out={out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn html_formatter_keeps_slash_and_escapes_dangerous() {
        let root = tmp_dir("fmt");
        let themes = root.join("themes");
        let backups = root.join("backups");
        write_min_theme(&themes.join("default"), "default");
        fs::write(
            themes.join("default/index.html"),
            "{% extends \"layout.html\" %}{% block content %}<a href=\"{{ u }}\">{{ t }}</a>|{{ s }}{% endblock %}",
        )
        .unwrap();
        let eng = ThemeEngine::load(themes, backups, "default", "https://e.com", "UTC", &HashMap::new()).unwrap();
        let out = eng
            .runtime()
            .render(
                "index.html",
                &minijinja::context! {
                    u => "/2026/12/hello/",
                    t => "<script>\"x\"&'y'</script>",
                    s => minijinja::Value::from_safe_string("<b>ok</b>".to_string())
                },
            )
            .unwrap();
        // 斜杠保持原样（不再输出 &#x2f;），URL 不被实体膨胀
        assert!(out.contains("href=\"/2026/12/hello/\""), "out={out}");
        assert!(!out.contains("&#x2f;"), "斜杠不应被转义: {out}");
        // 其余危险字符照旧转义
        assert!(
            out.contains("&lt;script&gt;&quot;x&quot;&amp;&#x27;y&#x27;&lt;/script&gt;"),
            "out={out}"
        );
        // safe 字符串原样输出
        assert!(out.contains("|<b>ok</b>"), "safe 字符串原样输出: {out}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_file_backup_failure_preserves_original() {
        // 审计 #4：备份失败时保存必须中止且原文件保持不变，不走「吞错后继续直写」。
        // 模拟方式：以目录作备份源（fs::copy 目录必失败），直接调抽出的判定函数；
        // save_file 层 old_path 恒为存在文件，目录源无法经正常目录链构造，故验证判定层。
        let root = tmp_dir("bakfail");
        let target = root.join("index.html");
        fs::write(&target, b"original-content").unwrap();
        let bogus_old = root.join("not-a-file");
        fs::create_dir_all(&bogus_old).unwrap();
        let err = backup_then_save(&target, Some(&bogus_old), b"should-not-be-written");
        assert!(err.is_err(), "备份失败时必须中止保存：{err:?}");
        let msg = format!("{:#}", err.err().unwrap());
        assert!(msg.contains("备份旧主题文件失败"), "错误应明确指出备份失败：{msg}");
        assert_eq!(fs::read(&target).unwrap(), b"original-content", "原文件必须保持不变");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_then_save_writes_backup_beside_target_and_new_content() {
        // 正常路径：同目录 .bak 留底 + 目标 atomically 换成新内容。
        let root = tmp_dir("bakok");
        let target = root.join("style.css");
        fs::write(&target, b"old-css").unwrap();
        backup_then_save(&target, Some(&target), b"new-css").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-css");
        let rd: Vec<_> = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let baks: Vec<_> = rd.iter().filter(|n| n.contains(".bak-")).collect();
        assert_eq!(baks.len(), 1, "应生成一份同目录备份：{rd:?}");
        let bak_content = fs::read(root.join(baks[0])).unwrap();
        assert_eq!(bak_content, b"old-css");
        let _ = fs::remove_dir_all(&root);
    }

    /// tz 缓存：同名命中同值、失败不缓存且每次都报错（保持现有错误语义）。
    #[test]
    fn tz_cached_same_name_same_value_and_failure_not_cached() {
        let a = tz_cached("Asia/Shanghai").unwrap();
        let b = tz_cached("Asia/Shanghai").unwrap();
        assert_eq!(a, b);
        assert_eq!(a, pagella_core::util::tz_parse("Asia/Shanghai").unwrap());
        assert!(tz_cached("Not/AZone").is_err());
        assert!(tz_cached("Not/AZone").is_err());
        // 失败后合法名仍可解析（未污染缓存）
        assert_eq!(tz_cached("UTC").unwrap(), chrono_tz::UTC);
    }
}
