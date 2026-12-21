//! 版本常量（§3.2 五个版本号）：APP_VERSION 由 build.rs 从 Cargo.toml 派生，这里不再手写字面量。

include!(concat!(env!("OUT_DIR"), "/app_version.rs"));

/// 渲染器版本：渲染逻辑变化时 +1，使 `contents.html_hash` 失效（§3.2）。
pub const RENDERER_VERSION: &str = "0.1.6";
pub const THEME_API: u32 = 1;
pub const PLUGIN_API: u32 = 1;
pub const SCHEMA_VERSION: u32 = 10;

/// `pagella --version` 固定输出（§6）。
pub fn version_line() -> String {
    format!(
        "pagella {} (schema {}, theme-api {}, plugin-api {})",
        APP_VERSION, SCHEMA_VERSION, THEME_API, PLUGIN_API
    )
}
