//! 插件注册表（schema 6 / 0.8.1）：`filter.register` 钩子的返回值解析与合并。
//!
//! 插件在启用后可声明：
//! - `content_types`：自定义内容类型（名称、显示名、URL 基础段 `base`、字段定义）；
//! - `taxonomies`：自定义分类法（名称、`base`、是否层级、适用的内容类型）；
//! - `crons`：自定义间隔定时（`name` + `interval_sec`，触发 `action.cron.task`）。
//!
//! 宿主要求名称与 `base` 在各插件之间唯一且不与内置/保留路径冲突；非法条目被忽略并记日志（不使整份注册失败）。

use serde::{Deserialize, Serialize};

/// 内置路径与保留段：自定义类型的 `base` / 自定义分类法的 `base` 不能占用。
pub const RESERVED_BASES: &[&str] = &[
    "admin", "assets", "api", "media", "comment", "category", "tag", "archives", "search", "page",
    "author", "ext", "static", "feed", "atom", "sitemap.xml", "robots.txt", "healthz", "usr", "resources",
    "themes", "plugins", "market", "types", "login", "logout", "dashboard",
];

/// 内置内容类型名。
pub const RESERVED_TYPE_NAMES: &[&str] = &["post", "page"];
/// 内置分类法名。
pub const RESERVED_TAX_NAMES: &[&str] = &["category", "tag"];

fn default_field_type() -> String {
    "text".to_string()
}

/// 内容类型字段定义。`type`: text / textarea / number / date / url / bool / select。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(rename = "type", default = "default_field_type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub description: String,
}

impl FieldDef {
    pub fn valid(&self) -> bool {
        !self.key.is_empty()
            && self.key.len() <= 32
            && self.key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && matches!(
                self.field_type.as_str(),
                "text" | "textarea" | "number" | "date" | "url" | "bool" | "select"
            )
            && self.options.len() <= 50
    }

    /// 校验一个值是否符合字段类型（空串视为「未填」，仅在 required 时报错）。
    pub fn validate_value(&self, raw: &str) -> Result<(), String> {
        let v = raw.trim();
        if v.is_empty() {
            if self.required {
                return Err(format!("字段「{}」为必填", self.label_or_key()));
            }
            return Ok(());
        }
        match self.field_type.as_str() {
            "number" => {
                if v.parse::<f64>().is_err() {
                    return Err(format!("字段「{}」必须是数字", self.label_or_key()));
                }
            }
            "url" => {
                if v.len() > 500 || !(v.starts_with("http://") || v.starts_with("https://") || v.starts_with('/')) {
                    return Err(format!("字段「{}」必须是 http(s):// 链接或站内 / 路径", self.label_or_key()));
                }
            }
            "date" => {
                if !(v.len() == 10 && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok()) {
                    return Err(format!("字段「{}」必须是 YYYY-MM-DD 日期", self.label_or_key()));
                }
            }
            "bool" => {
                if !matches!(v, "0" | "1" | "true" | "false" | "yes" | "no" | "on" | "off") {
                    return Err(format!("字段「{}」必须是布尔值（1/0）", self.label_or_key()));
                }
            }
            "select" => {
                if !self.options.is_empty() && !self.options.iter().any(|o| o == v) {
                    return Err(format!("字段「{}」取值必须在可选项内", self.label_or_key()));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn label_or_key(&self) -> String {
        if self.label.trim().is_empty() {
            self.key.clone()
        } else {
            self.label.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentTypeDef {
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// URL 基础段：归档 `/{base}/`、单篇 `/{base}/{slug}/`。
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
}

impl ContentTypeDef {
    pub fn label_or_name(&self) -> String {
        if self.label.trim().is_empty() {
            self.name.clone()
        } else {
            self.label.clone()
        }
    }
    pub fn field(&self, key: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.key == key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxonomyDef {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub hierarchical: bool,
    /// 适用的内容类型名；为空（或含 "*"）表示全部非页面类型。
    #[serde(default)]
    pub content_types: Vec<String>,
}

impl TaxonomyDef {
    pub fn label_or_name(&self) -> String {
        if self.label.trim().is_empty() {
            self.name.clone()
        } else {
            self.label.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronDef {
    pub name: String,
    /// 间隔秒数（60–2592000）。
    pub interval_sec: i64,
}

/// 合并后的全部插件注册。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Registrations {
    #[serde(default)]
    pub content_types: Vec<ContentTypeDef>,
    #[serde(default)]
    pub taxonomies: Vec<TaxonomyDef>,
    #[serde(default)]
    pub crons: Vec<CronDef>,
}

fn valid_ident(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false)
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn valid_base(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !RESERVED_BASES.contains(&s)
}

/// 解析并合并多个插件各自的 `filter.register` 输出（按插件 id 字典序，先到先得）。
/// 返回 `(合并结果, 每个插件自身通过校验的注册列表)`。
pub fn merge_registrations(raw: &[(String, String)]) -> (Registrations, Vec<(String, Registrations)>) {
    let mut merged = Registrations::default();
    let mut per: Vec<(String, Registrations)> = Vec::new();
    let mut type_names: Vec<String> = Vec::new();
    let mut tax_names: Vec<String> = Vec::new();
    let mut bases: Vec<String> = Vec::new();
    for (plugin_id, out) in raw {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(out) else { continue };
        let parsed: Registrations = match serde_json::from_value(v) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("插件 {plugin_id} 的 filter.register 输出无法解析: {e}");
                continue;
            }
        };
        let mut own = Registrations::default();
        for mut ct in parsed.content_types.into_iter().take(20) {
            ct.name = ct.name.trim().to_ascii_lowercase();
            ct.base = ct.base.trim().to_ascii_lowercase();
            if ct.label.trim().is_empty() {
                ct.label = ct.name.clone();
            }
            if !valid_ident(&ct.name, 31) || RESERVED_TYPE_NAMES.contains(&ct.name.as_str()) {
                tracing::warn!("插件 {plugin_id} 内容类型名称非法或与内置冲突: {}", ct.name);
                continue;
            }
            if !valid_base(&ct.base) {
                tracing::warn!("插件 {plugin_id} 内容类型 {} 的 base 非法/保留: {}", ct.name, ct.base);
                continue;
            }
            if type_names.contains(&ct.name) || bases.contains(&ct.base) {
                tracing::warn!("插件 {plugin_id} 内容类型 {} 与已注册项冲突，忽略", ct.name);
                continue;
            }
            // 字段：最多 30 个，非法字段忽略
            let mut seen = Vec::new();
            ct.fields.retain(|f| {
                let ok = f.valid() && !seen.contains(&f.key.clone());
                if ok {
                    seen.push(f.key.clone());
                }
                ok
            });
            ct.fields.truncate(30);
            if ct.description.len() > 200 {
                ct.description.truncate(200);
            }
            if ct.label.chars().count() > 40 {
                ct.label = ct.label.chars().take(40).collect();
            }
            type_names.push(ct.name.clone());
            bases.push(ct.base.clone());
            own.content_types.push(ct.clone());
            merged.content_types.push(ct);
        }
        for mut tx in parsed.taxonomies.into_iter().take(20) {
            tx.name = tx.name.trim().to_ascii_lowercase();
            tx.base = tx.base.trim().to_ascii_lowercase();
            if tx.label.trim().is_empty() {
                tx.label = tx.name.clone();
            }
            if !valid_ident(&tx.name, 31) || RESERVED_TAX_NAMES.contains(&tx.name.as_str()) {
                tracing::warn!("插件 {plugin_id} 分类法名称非法或与内置冲突: {}", tx.name);
                continue;
            }
            if !valid_base(&tx.base) {
                tracing::warn!("插件 {plugin_id} 分类法 {} 的 base 非法/保留: {}", tx.name, tx.base);
                continue;
            }
            if tax_names.contains(&tx.name) || bases.contains(&tx.base) {
                tracing::warn!("插件 {plugin_id} 分类法 {} 与已注册项冲突，忽略", tx.name);
                continue;
            }
            tx.content_types.retain(|t| valid_ident(t, 31) || t == "*");
            tx.content_types.truncate(20);
            if tx.label.chars().count() > 40 {
                tx.label = tx.label.chars().take(40).collect();
            }
            tax_names.push(tx.name.clone());
            bases.push(tx.base.clone());
            own.taxonomies.push(tx.clone());
            merged.taxonomies.push(tx);
        }
        for c in parsed.crons.into_iter().take(20) {
            let name = c.name.trim().to_string();
            if name.is_empty()
                || name.len() > 64
                || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
            {
                tracing::warn!("插件 {plugin_id} 定时任务名称非法: {name}");
                continue;
            }
            let interval = c.interval_sec.clamp(60, 2_592_000);
            if own.crons.iter().any(|x| x.name == name) {
                continue;
            }
            let c = CronDef { name, interval_sec: interval };
            own.crons.push(c.clone());
            merged.crons.push(c);
        }
        per.push((plugin_id.clone(), own));
    }
    (merged, per)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_filters_invalid() {
        let raw = vec![
            (
                "a".to_string(),
                serde_json::json!({
                    "content_types": [
                        {"name":"book","label":"图书","base":"books","fields":[{"key":"isbn","type":"text","required":true},{"key":"bad key","type":"text"}]},
                        {"name":"post","base":"x"},
                        {"name":"film","base":"admin"}
                    ],
                    "taxonomies": [{"name":"genre","base":"genre","hierarchical":true,"content_types":["book"]}],
                    "crons": [{"name":"sync","interval_sec":10}]
                })
                .to_string(),
            ),
            (
                "b".to_string(),
                serde_json::json!({"content_types":[{"name":"book","base":"book2"}]}).to_string(),
            ),
        ];
        let (m, per) = merge_registrations(&raw);
        assert_eq!(m.content_types.len(), 1);
        assert_eq!(m.content_types[0].base, "books");
        assert_eq!(m.content_types[0].fields.len(), 1);
        assert_eq!(m.taxonomies.len(), 1);
        assert_eq!(m.crons[0].interval_sec, 60);
        assert_eq!(per.len(), 2);
        assert_eq!(per[1].1.content_types.len(), 0);
    }
}
