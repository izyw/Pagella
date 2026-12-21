//! 导入器：自动识别四种来源并导入 Pagella。
//!
//! - `pagella-json`：Pagella 后台「导出 JSON」文件（或粘贴的文本）；
//! - `wordpress-wxr`：WordPress「工具 → 导出」的 WXR（.xml）；
//! - `typecho-dat`：Typecho「备份 → 导出」的 `.dat` 二进制备份；
//! - `markdown`：Markdown 目录或单个 `.md` 文件（YAML front-matter：title/date/slug/draft/tags/categories…）。
//!
//! 正文归一：WordPress WXR 的 HTML 正文与 Typecho 中不带 `<!--markdown-->` 标记的 HTML 正文，
//! 都经 `html_to_markdown` 转成 Markdown；Typecho 带该标记的正文剥掉标记后原样保留。
//!
//! 解析（`parse_*` / `load_path`）是纯函数、可单测；落库（`run_import`）复用当前渲染管线与插件过滤器：
//! 正文按 Markdown 重新渲染 → 摘要 → html_hash；分类/标签按名称合并；评论保留父子关系；
//! 已存在同 (type, slug) 的内容跳过，但把评论挂到已存在的那篇上。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::{NaiveDate, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use pagella_core::repo;
use pagella_core::util::{ip_prefix, now, slugify_ascii};
use pagella_render::{excerpt_from_html, html_hash, render_markdown, sanitize};
use serde_json::{json, Value};

use crate::AppState;


mod model;
mod pagella_json;
mod typecho;
mod wxr;
mod markdown;
mod xml;
mod html2md;
mod run;

pub use model::*;
pub use pagella_json::*;
pub use typecho::*;
pub use wxr::*;
pub use markdown::*;
pub use xml::*;
pub use html2md::*;
pub use run::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn utc() -> Tz {
        chrono_tz::UTC
    }

    #[test]
    fn pagella_json_parses_contents_metas_relationships_and_comments() {
        let v = json!({
            "version": "0.6.9",
            "contents": [
                {"id": 7, "title": "你好", "title_raw": "你好", "slug": "hello", "type": "post", "status": "publish",
                 "author_id": 1, "created_at": 1700000000, "modified_at": 1700000100, "text": "# 正文",
                 "html": "<h1>正文</h1>", "html_hash": "x", "excerpt": "正文", "comments_num": 1, "views": 0,
                 "allow_comment": 1, "password": "", "template": "", "sort_order": 0, "cover_media_id": null, "url_path": ""},
                {"id": 8, "title": "关于", "slug": "about", "type": "page", "status": "draft", "created_at": 1700000200, "text": "page"}
            ],
            "metas": [
                {"id": 1, "name": "技术", "slug": "tech", "type": "category"},
                {"id": 2, "name": "Rust", "slug": "rust", "type": "tag"},
                {"id": 3, "name": "随笔", "slug": "essay", "type": "category"}
            ],
            "relationships": [[7, 1], [7, 2], [7, 3]],
            "comments": [
                {"id": 10, "cid": 7, "parent_id": 0, "author": "A", "mail": "a@e.com", "url": "", "ip_prefix": "1.2", "agent": "ua", "text": "顶层", "status": "approved", "created_at": 1700000300},
                {"id": 11, "cid": 7, "parent_id": 10, "author": "B", "mail": "", "url": "", "ip_prefix": "1.3", "agent": "", "text": "回复", "status": "waiting", "created_at": 1700000400}
            ]
        });
        let b = parse_pagella_json(&v, utc()).unwrap();
        assert_eq!(b.source, "pagella-json");
        assert_eq!(b.contents.len(), 2);
        assert_eq!(b.contents[0].kind, "post");
        assert_eq!(b.contents[0].categories, vec!["技术".to_string(), "随笔".to_string()]);
        assert_eq!(b.contents[0].tags, vec!["Rust".to_string()]);
        assert_eq!(b.contents[1].kind, "page");
        assert_eq!(b.contents[1].slug, "about");
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.comments[1].parent_source_id, 10);
        assert_eq!(b.comments[1].content_source_id, 7);
        assert_eq!(b.comments[1].status, "waiting");
    }

    #[test]
    fn wxr_parses_posts_pages_categories_and_comment_threads() {
        let wxr = r#"<?xml version="1.0" encoding="UTF-8" ?>
<rss version="2.0"
  xmlns:excerpt="http://wordpress.org/export/1.2/excerpt/"
  xmlns:content="http://purl.org/rss/1.0/modules/content/"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:wp="http://wordpress.org/export/1.2/">
<channel>
  <title>旧站</title>
  <item>
    <title>第一篇文章 &amp; 标题</title>
    <link>https://old.example.com/?p=11</link>
    <content:encoded><![CDATA[<p>你好，<strong>世界</strong>！</p>
<h2>小标题</h2>
<ul><li>甲</li><li>乙</li></ul>
<pre><code class="language-rust">fn main() { println!("hi"); }</code></pre>
<p><a href="https://example.com/a">链接</a> <img src="https://example.com/i.png" alt="图"></p>
<blockquote><p>引用一句</p></blockquote>]]></content:encoded>
    <excerpt:encoded><![CDATA[摘要]]></excerpt:encoded>
    <wp:post_id>11</wp:post_id>
    <wp:post_date>2020-01-02 03:04:05</wp:post_date>
    <wp:post_date_gmt>2020-01-02 03:04:05</wp:post_date_gmt>
    <wp:post_modified_gmt>2020-01-03 00:00:00</wp:post_modified_gmt>
    <wp:post_name>first-post</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>post</wp:post_type>
    <wp:comment_status>open</wp:comment_status>
    <category domain="category" nicename="tech"><![CDATA[技术]]></category>
    <category domain="post_tag" nicename="rust"><![CDATA[Rust]]></category>
    <wp:comment>
      <wp:comment_id>101</wp:comment_id>
      <wp:comment_author><![CDATA[张三]]></wp:comment_author>
      <wp:comment_author_email>z@example.com</wp:comment_author_email>
      <wp:comment_author_url>https://z.example.com</wp:comment_author_url>
      <wp:comment_author_IP>203.0.113.9</wp:comment_author_IP>
      <wp:comment_date_gmt>2020-01-02 04:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[<p>沙发 &amp; 支持</p>]]></wp:comment_content>
      <wp:comment_approved>1</wp:comment_approved>
      <wp:comment_type></wp:comment_type>
      <wp:comment_parent>0</wp:comment_parent>
    </wp:comment>
    <wp:comment>
      <wp:comment_id>102</wp:comment_id>
      <wp:comment_author><![CDATA[李四]]></wp:comment_author>
      <wp:comment_date_gmt>2020-01-02 05:00:00</wp:comment_date_gmt>
      <wp:comment_content><![CDATA[回复楼上]]></wp:comment_content>
      <wp:comment_approved>0</wp:comment_approved>
      <wp:comment_parent>101</wp:comment_parent>
    </wp:comment>
  </item>
  <item>
    <title>关于本站</title>
    <content:encoded><![CDATA[<p>页面正文</p>]]></content:encoded>
    <wp:post_id>12</wp:post_id>
    <wp:post_name>about</wp:post_name>
    <wp:status>publish</wp:status>
    <wp:post_type>page</wp:post_type>
  </item>
  <item>
    <title>草稿</title>
    <content:encoded><![CDATA[<p>未完成</p>]]></content:encoded>
    <wp:post_id>13</wp:post_id>
    <wp:post_name>draft</wp:post_name>
    <wp:status>draft</wp:status>
    <wp:post_type>post</wp:post_type>
  </item>
  <item>
    <title>图片</title>
    <wp:post_id>14</wp:post_id>
    <wp:status>inherit</wp:status>
    <wp:post_type>attachment</wp:post_type>
  </item>
</channel>
</rss>"#;
        let b = parse_wxr_str(wxr, utc()).unwrap();
        assert_eq!(b.source, "wordpress-wxr");
        assert_eq!(b.contents.len(), 3);
        assert_eq!(b.ignored_contents, 1);
        let p = &b.contents[0];
        assert_eq!(p.kind, "post");
        assert_eq!(p.title, "第一篇文章 & 标题");
        assert_eq!(p.slug, "first-post");
        assert_eq!(p.status, "publish");
        assert_eq!(p.created_at, 1577934245);
        assert_eq!(p.modified_at, 1578009600);
        assert_eq!(p.categories, vec!["技术".to_string()]);
        assert_eq!(p.tags, vec!["Rust".to_string()]);
        for needle in ["**世界**", "## 小标题", "- 甲", "- 乙", "```rust", "fn main()", "[链接](https://example.com/a)", "![图](https://example.com/i.png)", "> 引用一句"] {
            assert!(p.text.contains(needle), "正文缺少 {needle}：\n{}", p.text);
        }
        assert_eq!(b.contents[1].kind, "page");
        assert_eq!(b.contents[1].text, "页面正文");
        assert_eq!(b.contents[2].status, "draft");
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.comments[0].author, "张三");
        assert_eq!(b.comments[0].text, "沙发 & 支持");
        assert_eq!(b.comments[0].ip_prefix, "203.0");
        assert_eq!(b.comments[0].status, "approved");
        assert_eq!(b.comments[1].parent_source_id, 101);
        assert_eq!(b.comments[1].status, "waiting");
    }

    /// 按 Typecho `Common::buildBackupBuffer` 的格式构造测试用 .dat（md5 位用 32 个 '0' 占位）。
    fn tc_record(typ: u16, schema: &[(&str, Option<usize>)], body: &str) -> Vec<u8> {
        let mut header = String::from("{");
        for (i, (k, v)) in schema.iter().enumerate() {
            if i > 0 {
                header.push(',');
            }
            header.push_str(&format!("\"{k}\":{}", v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_string())));
        }
        header.push('}');
        let mut buf = Vec::new();
        buf.extend_from_slice(&typ.to_le_bytes());
        buf.extend_from_slice(&(header.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
        buf.extend_from_slice(header.as_bytes());
        buf.extend_from_slice(body.as_bytes());
        buf.extend_from_slice(&[b'0'; 32]);
        buf
    }

    #[test]
    fn typecho_dat_parses_rows_relationships_and_comments() {
        fn rec(typ: u16, fields: &[(&str, &str)]) -> Vec<u8> {
            let schema: Vec<(&str, Option<usize>)> = fields.iter().map(|(k, v)| (*k, Some(v.len()))).collect();
            let body: String = fields.iter().map(|(_, v)| *v).collect();
            tc_record(typ, &schema, &body)
        }
        fn content_fields<'a>(cid: &'a str, title: &'a str, slug: &'a str, text: &'a str, ctype: &'a str, created: &'a str) -> Vec<(&'a str, &'a str)> {
            vec![
                ("cid", cid), ("title", title), ("slug", slug), ("created", created), ("modified", created),
                ("text", text), ("order", "0"), ("authorId", "1"), ("template", ""), ("type", ctype), ("status", "publish"),
                ("password", ""), ("commentsNum", "0"), ("allowComment", "1"), ("allowPing", "1"), ("allowFeed", "1"), ("parent", "0"),
            ]
        }
        let mut data = Vec::new();
        data.extend_from_slice(b"%TYPECHO_BACKUP_0001%");
        data.extend_from_slice(&rec(1, &content_fields("5", "Typecho 文章", "tc-post", "<!--markdown-->\n## 你好\n\n正文", "post", "1600000000")));
        data.extend_from_slice(&rec(1, &content_fields("6", "Typecho 页面", "tc-page", "<h2>页面标题</h2><p>页面 <strong>内容</strong></p>", "page", "1600000200")));
        data.extend_from_slice(&rec(1, &content_fields("7", "草稿", "tc-draft", "<p>未完成</p>", "post_draft", "1600000300")));
        data.extend_from_slice(&rec(1, &content_fields("8", "附件", "att", "", "attachment", "1600000400")));
        data.extend_from_slice(&rec(3, &[("mid", "1"), ("name", "分类二"), ("slug", "tech"), ("type", "category"), ("description", ""), ("count", "0"), ("order", "0"), ("parent", "0")]));
        data.extend_from_slice(&rec(3, &[("mid", "2"), ("name", "Rust"), ("slug", "rust"), ("type", "tag"), ("description", ""), ("count", "0"), ("order", "0"), ("parent", "0")]));
        data.extend_from_slice(&rec(4, &[("cid", "5"), ("mid", "1")]));
        data.extend_from_slice(&rec(4, &[("cid", "5"), ("mid", "2")]));
        let cm = |coid: &'static str, author: &'static str, ip: &'static str, text: &'static str, ctype: &'static str, status: &'static str, parent: &'static str, mail: &'static str, agent: &'static str| -> Vec<(&'static str, &'static str)> {
            vec![
                ("coid", coid), ("cid", "5"), ("created", "1600000500"), ("author", author), ("authorId", "0"), ("ownerId", "1"),
                ("mail", mail), ("url", ""), ("ip", ip), ("agent", agent), ("text", text), ("type", ctype), ("status", status), ("parent", parent),
            ]
        };
        data.extend_from_slice(&rec(2, &cm("9", "访客甲", "198.51.100.7", "顶楼", "comment", "approved", "0", "a@example.com", "UA1")));
        data.extend_from_slice(&rec(2, &cm("10", "访客乙", "198.51.100.8", "跟帖", "comment", "waiting", "9", "", "UA2")));
        data.extend_from_slice(&rec(2, &cm("11", "ping", "198.51.100.9", "trackback", "trackback", "approved", "0", "", "UA3")));
        data.extend_from_slice(b"%TYPECHO_BACKUP_0001%");
        let b = parse_typecho_dat(&data).unwrap();
        assert_eq!(b.source, "typecho-dat");
        assert_eq!(b.contents.len(), 3);
        assert_eq!(b.ignored_contents, 1);
        assert_eq!(b.contents[0].source_id, 5);
        assert_eq!(b.contents[0].kind, "post");
        assert_eq!(b.contents[0].title, "Typecho 文章");
        assert_eq!(b.contents[0].slug, "tc-post");
        assert_eq!(b.contents[0].text, "## 你好\n\n正文");
        assert!(!b.contents[0].text.contains("<!--markdown-->"), "Markdown 标记应已剥离");
        assert_eq!(b.contents[0].status, "publish");
        assert_eq!(b.contents[0].categories, vec!["分类二".to_string()]);
        assert_eq!(b.contents[0].tags, vec!["Rust".to_string()]);
        assert_eq!(b.contents[1].kind, "page");
        assert!(b.contents[1].text.contains("## 页面标题"), "HTML 标题未转换：{}", b.contents[1].text);
        assert!(b.contents[1].text.contains("页面 **内容**"), "HTML 行内标记未转换：{}", b.contents[1].text);
        assert!(!b.contents[1].text.contains("<h2>"), "HTML 标签残留：{}", b.contents[1].text);
        assert_eq!(b.contents[2].status, "draft");
        assert!(b.contents[2].text.contains("未完成"), "草稿正文丢失：{}", b.contents[2].text);
        assert!(!b.contents[2].text.contains("<p>"), "草稿 HTML 标签残留：{}", b.contents[2].text);
        assert_eq!(b.comments.len(), 2);
        assert_eq!(b.ignored_comments, 1);
        assert_eq!(b.comments[0].text, "顶楼");
        assert_eq!(b.comments[0].ip_prefix, "198.51");
        assert_eq!(b.comments[1].parent_source_id, 9);
        assert_eq!(b.comments[1].status, "waiting");
        // 头尾不匹配应报错
        let mut bad = data.clone();
        bad[20] = b'9';
        assert!(parse_typecho_dat(&bad).is_err());
    }

    #[test]
    fn typecho_content_text_strips_marker_and_converts_html() {
        // Markdown 标记独占首行：剥掉标记与紧随的换行，正文原样保留
        assert_eq!(typecho_content_text("<!--markdown-->\n# 标题\n\n正文"), "# 标题\n\n正文");
        assert_eq!(typecho_content_text("<!--markdown-->\r\n\r\n- 甲\n- 乙"), "- 甲\n- 乙");
        assert_eq!(typecho_content_text("<!--markdown-->\n\n\n# 空行之后"), "# 空行之后");
        // 标记与正文同一行：只去掉紧跟的空白
        assert_eq!(typecho_content_text("<!--markdown--> **加粗** 正文"), "**加粗** 正文");
        // BOM / 前置空行
        assert_eq!(typecho_content_text("\u{FEFF}<!--markdown-->\n正文"), "正文");
        assert_eq!(typecho_content_text("\n<!--markdown-->\n正文"), "正文");
        // 标记独占一行时保留后续 Markdown 缩进（开头缩进代码块）
        assert_eq!(typecho_content_text("<!--markdown-->\n    code()\n\n说明"), "    code()\n\n说明");
        // 无标记：按 HTML 转 Markdown
        let md = typecho_content_text("<h2>小标题</h2><p>段落 <strong>加粗</strong> <a href=\"https://example.com\">链接</a></p>");
        for needle in ["## 小标题", "段落 **加粗**", "[链接](https://example.com)"] {
            assert!(md.contains(needle), "HTML → Markdown 缺少 {needle}：\n{md}");
        }
        assert!(!md.contains("<h2>") && !md.contains("<a href"), "HTML 标签残留：\n{md}");
        // 无标记的老纯文本：按纯文本保留
        assert_eq!(typecho_content_text("普通文字"), "普通文字");
    }

    #[test]
    fn markdown_front_matter_and_body_parse() {
        let md = "---\ntitle: \"我的文章\"\ndate: 2024-05-06 07:08:09\nslug: my-post\ntags: [Rust, 随笔]\ncategories:\n  - 生活\n  - 记录\ndraft: false\n---\n\n# 正文标题\n\n这是正文，`code` 与 [链接](https://example.com)。\n";
        let mut b = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b, md, "fallback-name", None, utc()).unwrap();
        let c = &b.contents[0];
        assert_eq!(c.title, "我的文章");
        assert_eq!(c.slug, "my-post");
        assert_eq!(c.status, "publish");
        assert_eq!(c.tags, vec!["Rust".to_string(), "随笔".to_string()]);
        assert_eq!(c.categories, vec!["生活".to_string(), "记录".to_string()]);
        assert!(c.text.starts_with("# 正文标题"), "FM 未剥离：{}", c.text);
        assert_eq!(c.created_at, 1714979289); // 2024-05-06 07:08:09 UTC
        // 无 front-matter：取首个 # 标题、draft 关键字与文件名回退
        let mut b2 = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b2, "# 另一个标题\n\n内容", "file-stem", None, utc()).unwrap();
        assert_eq!(b2.contents[0].title, "另一个标题");
        assert_eq!(b2.contents[0].status, "publish");
        let mut b3 = ImportBundle { source: "markdown".into(), ..Default::default() };
        push_markdown_article(&mut b3, "---\ndraft: true\n---\n没有标题的文本", "notes-1", Some(1700000000), utc()).unwrap();
        assert_eq!(b3.contents[0].title, "notes 1");
        assert_eq!(b3.contents[0].status, "draft");
        assert_eq!(b3.contents[0].created_at, 1700000000);
    }

    #[test]
    fn html_to_markdown_handles_common_wordpress_markup() {
        let html = "<p>段落 <em>斜</em> <code>a &lt; b</code></p><ol><li>第一</li><li>第二<ul><li>子项</li></ul></li></ol><script>alert(1)</script><p>结束<br>换行</p>";
        let md = html_to_markdown(html);
        for needle in ["段落 *斜* `a < b`", "1. 第一", "2. 第二", "  - 子项", "结束", "换行"] {
            assert!(md.contains(needle), "缺少 {needle}：\n{md}");
        }
        assert!(!md.contains("alert(1)"), "script 应被剔除：\n{md}");
        assert_eq!(html_to_text("<p>沙发 &amp; 支持</p>"), "沙发 & 支持");
    }
}
