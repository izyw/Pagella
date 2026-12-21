//! 0.9：短代码（shortcodes）与渲染钩子（render hooks）扩展。
//!
//! - 短代码：`{{< name args >}}…{{< /name >}}`（输出原样 HTML）与 `{{% name %}}…{{% /name %}}`
//!   （输出按 Markdown 继续解析）。主题模板在 `shortcodes/<name>.html`，无同名模板时走内置
//!   组件：`ref/relref`、`callout`、`details`、`figure`、`video`、`youtube`、`param`。
//! - 渲染钩子：主题模板 `markup/render-<kind>.html`，存在即替代默认产出：
//!   `image` / `link`（事件流拦截）、`heading` / `codeblock` / `blockquote` / `table`（后处理拦截）。
//! - 内部引用：链接/图片目标 `ref:<id|slug>`、`relref:<slug>` 经回调解析为目标当前规范 URL。
//!
//! 所有扩展只在写路径执行（正文保存时），结果随 HTML 落库，运行时零开销。

use pulldown_cmark::{html, Event, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value};

use crate::{
    collapse_ws, escape_attr, escape_html, excerpt_from_html, slugify_anchor, strip_html,
    strip_tags, unescape_html, TocItem,
};

/// 单篇允许的短代码数量上限（防滥用与递归展开爆炸）。
pub const MAX_SHORTCODES_PER_DOC: usize = 200;
/// 短代码嵌套深度上限。
pub const MAX_SHORTCODE_DEPTH: u8 = 4;

/// 渲染扩展回调集合（生命期由调用方保证）。
pub struct RenderHooks<'a> {
    /// 基础上下文（合并进每次短代码/钩子模板，通常含 `site`、`page`、`post`、`fields`）。
    pub base: Value,
    /// 主题短代码模板：`(name, args, kwargs, inner, depth) -> Some(html)`；未命中返回 None 走内置。
    pub shortcode: Option<&'a dyn Fn(&str, &[String], &Map<String, Value>, &str, u8) -> Option<String>>,
    /// 渲染钩子模板：`(kind, ctx) -> Some(html)`；未命中返回 None 走默认产出。
    pub hook: Option<&'a dyn Fn(&str, &Map<String, Value>) -> Option<String>>,
    /// 内部引用解析：`raw`（`ref:` 之后的部分）→ `(目标内容 id, 目标规范 URL)`。
    pub resolve_ref: Option<&'a dyn Fn(&str) -> Option<(i64, String)>>,
    /// 媒体尺寸查询：src → (宽, 高)。显式经 hooks 传递，不依赖 thread-local
    ///（渲染跑在 async 请求协程里、跨 await 会换线程，thread-local 会取不到）。
    pub media_size: Option<&'a dyn Fn(&str) -> Option<(i64, i64)>>,
}

impl<'a> Default for RenderHooks<'a> {
    fn default() -> Self {
        RenderHooks { base: Value::Null, shortcode: None, hook: None, resolve_ref: None, media_size: None }
    }
}

impl<'a> RenderHooks<'a> {
    fn base_map(&self) -> Map<String, Value> {
        match &self.base {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        }
    }
}

pub(crate) struct HookOutcome {
    pub warnings: Vec<String>,
    pub links: Vec<(i64, String)>,
}

fn md_opts() -> Options {
    let mut opts = Options::empty();
    opts.insert(
        Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_SMART_PUNCTUATION,
    );
    opts
}


mod shortcodes;
mod events;
mod post;

use shortcodes::*;
use events::*;

pub(crate) use events::hook_map;
pub(crate) use shortcodes::resolve_ref_url;

pub use post::{chunk_story, unwrap_story, extract_sections};
pub(crate) use post::finish_render;

