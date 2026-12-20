//! 构建期把仓库根 `themes/`（默认主题）与 `plugins/`（内置插件）嵌进二进制：各一份来源，
//! 发布物不再带独立的 share 目录；运行时由 `builtin::ensure_builtin_usr` 释放到安装根的 `resources/`（themes/、plugins/）。

use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                if let Some(s) = rel.to_str() {
                    out.push(s.replace('\\', "/"));
                }
            }
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let themes_root = manifest.join("../../themes");
    let plugins_root = manifest.join("../../plugins");
    println!("cargo:rerun-if-changed={}", themes_root.display());
    println!("cargo:rerun-if-changed={}", plugins_root.display());
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let collect = |root: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>| {
        let mut rels = Vec::new();
        walk(root, root, &mut rels);
        for rel in rels {
            out.push((format!("{prefix}/{rel}"), root.join(&rel)));
        }
    };
    collect(&themes_root, "themes", &mut files);
    collect(&plugins_root, "plugins", &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut src = String::from("pub static BUILTIN_USR: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        let abs = abs.to_string_lossy().replace('\\', "/");
        src.push_str(&format!("    ({rel:?}, include_bytes!({abs:?})),\n"));
    }
    src.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("builtin_usr.rs");
    std::fs::write(&out, src).unwrap();
}
