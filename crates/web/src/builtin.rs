//! 内嵌资源：后台内置皮肤与脚本（admin.css/admin.js，独立于前台主题系统，不经 `resources/themes/` 分发，
//! 也不读取前台主题资源）与随程序发布的默认主题/内置插件（仓库根 `themes/`、`plugins/`）。
//!
//! 安装根只有一个 `resources/`（默认主题与用户主题、内置插件与用户插件同处其中；旧名 `usr/` 由 lib.rs 自动迁移）；
//! 内置文件在启动时释放到 `<安装根>/resources/`，并按 `.builtin.sha256` 判断是否被用户改过：
//! - 用户没改过 → 用当前版本覆盖（程序升级时默认主题/内置插件跟着更新）
//! - 用户改过 → 保留用户版本

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use pagella_core::util::sha256_hex;

include!(concat!(env!("OUT_DIR"), "/builtin_usr.rs"));

// 用压缩产物（源文件 admin.css / admin.js 保留在 assets/；改完源文件后重新生成 .min：
//   npx clean-css-cli@5.6.3 -O1 -o admin.min.css admin.css
//   npx esbuild@0.25.11 admin.js --minify --legal-comments=none --outfile=admin.min.js）
const ADMIN_CSS: &[u8] = include_bytes!("../assets/admin.min.css");
const ADMIN_JS: &[u8] = include_bytes!("../assets/admin.min.js");

/// 后台静态资源（`/assets/admin/<name>`）。
pub fn admin_asset(name: &str) -> Option<&'static [u8]> {
    match name {
        "admin.css" => Some(ADMIN_CSS),
        "admin.js" => Some(ADMIN_JS),
        _ => None,
    }
}

/// 后台内嵌资源的内容指纹（sha256 前 8 位）：URL `?v=<指纹>` 随内容变化，避免同版本热修时
/// 浏览器继续命中旧缓存（与主题 `theme_asset` 的 `?v=<sha8>` 口径一致）。
pub fn admin_asset_version(name: &str) -> Option<&'static str> {
    static CSS: OnceLock<String> = OnceLock::new();
    static JS: OnceLock<String> = OnceLock::new();
    let v = match name {
        "admin.css" => CSS.get_or_init(|| sha256_hex(ADMIN_CSS)[..8].to_string()),
        "admin.js" => JS.get_or_init(|| sha256_hex(ADMIN_JS)[..8].to_string()),
        _ => return None,
    };
    Some(v.as_str())
}

/// 释放内嵌的默认主题与内置插件到 `resources_dir`（幂等）。
pub fn ensure_builtin_usr(usr_dir: &Path) -> Result<()> {
    let state_path = usr_dir.join(".builtin.sha256");
    let mut prev: HashMap<String, String> = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(&state_path) {
        for line in text.lines() {
            if let Some((hash, rel)) = line.split_once("  ") {
                prev.insert(rel.to_string(), hash.to_string());
            }
        }
    }
    let mut next = String::new();
    for &(rel, bytes) in BUILTIN_USR {
        let target = usr_dir.join(rel);
        let embedded_hash = sha256_hex(bytes);
        let keep_user = match std::fs::read(&target) {
            Ok(cur) => {
                let cur_hash = sha256_hex(&cur);
                cur_hash != embedded_hash && prev.get(rel).is_some_and(|h| *h != cur_hash)
            }
            Err(_) => false,
        };
        if !keep_user {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("创建目录失败：{}", parent.display()))?;
            }
            std::fs::write(&target, bytes)
                .with_context(|| format!("写入内置文件失败：{}", target.display()))?;
        }
        next.push_str(&format!("{embedded_hash}  {rel}\n"));
    }
    std::fs::write(&state_path, next)
        .with_context(|| format!("写入内置文件清单失败：{}", state_path.display()))?;
    Ok(())
}
