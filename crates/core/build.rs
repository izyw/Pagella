use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("app_version.rs");
    fs::write(&out, format!("pub const APP_VERSION: &str = \"{}\";\n", version)).expect("write app_version.rs");
}
