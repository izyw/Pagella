//! 构建期把仓库 `usr/`（默认主题 + 内置插件）嵌进二进制：`usr/` 只有一份来源，
//! 发布物不再带独立的 share 目录；运行时由 `builtin::ensure_builtin_usr` 释放到安装根的 `usr/`。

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
    let usr = manifest.join("../../usr");
    println!("cargo:rerun-if-changed={}", usr.display());
    let mut files = Vec::new();
    walk(&usr, &usr, &mut files);
    files.sort();
    let mut src = String::from("pub static BUILTIN_USR: &[(&str, &[u8])] = &[\n");
    for rel in &files {
        let abs = usr.join(rel);
        let abs = abs.to_string_lossy().replace('\\', "/");
        src.push_str(&format!("    ({rel:?}, include_bytes!({abs:?})),\n"));
    }
    src.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("builtin_usr.rs");
    std::fs::write(&out, src).unwrap();
}
