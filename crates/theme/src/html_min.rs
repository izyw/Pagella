//! 轻量 HTML 压缩（等价「HTMLMinifier 的保守档」）：
//! - 删除 HTML 注释 `<!-- ... -->`
//! - `<pre>` / `<textarea>` / `<script>` / `<style>` / `<code>` / `<kbd>` / `<samp>` 内部逐字节原样保留
//! - 普通文本节点里的 ASCII 连续空白（空格/制表/换行/回车/换页）折叠为单个空格
//! - 不删除文本节点首尾的空白（避免粘住 inline 元素），不碰标签/属性内部字节
//!
//! 目标：去掉模板排版产生的缩进与换行，同时保证空白敏感内容（代码块、内联代码、
//! 脚本、样式）与 `a <b>b</b>` 这类行内间距不被破坏。输出小于 512 字节时原样返回。

const RAW_TAGS: [&[u8]; 7] = [b"pre", b"textarea", b"script", b"style", b"code", b"kbd", b"samp"];

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// 在 `bytes[i..]` 处（`bytes[i] == b'<'`）识别 raw 标签名：`<name` 后必须紧跟
/// 空白、`>` 或 `/`。返回匹配到的标签（小写 ASCII）。
fn raw_tag_at(bytes: &[u8], i: usize) -> Option<&'static [u8]> {
    debug_assert_eq!(bytes[i], b'<');
    for name in RAW_TAGS {
        let end = i + 1 + name.len();
        if end < bytes.len() && bytes[i + 1..end].eq_ignore_ascii_case(name) {
            let next = bytes[end];
            if is_ascii_ws(next) || next == b'>' || next == b'/' {
                return Some(name);
            }
        }
    }
    None
}

/// 从 `bytes[i]`（指向 `<`）开始找标签结束的 `>`，跳过引号内的 `>`；返回 `>` 之后的位置。
fn tag_end(bytes: &[u8], i: usize) -> usize {
    let n = bytes.len();
    let mut j = i + 1;
    let mut quote: u8 = 0;
    while j < n {
        let b = bytes[j];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return j + 1;
        }
        j += 1;
    }
    n
}

pub fn minify(html: &str) -> String {
    if html.len() < 512 {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n - n / 8);
    let mut i = 0usize;
    // 当前是否处于 raw 标签内部（保存对应结束标签名，如 b"pre"）
    let mut raw_end: Option<&'static [u8]> = None;
    let mut pending_ws = false;

    while i < n {
        let b = bytes[i];

        if let Some(tag) = raw_end {
            // raw 区：逐字节原样复制，直到不区分大小写地遇到 `</tag`
            if b == b'<' && i + 2 + tag.len() <= n && bytes[i + 1] == b'/' {
                let seg = &bytes[i + 2..i + 2 + tag.len()];
                let after = i + 2 + tag.len();
                let boundary_ok = after >= n || is_ascii_ws(bytes[after]) || bytes[after] == b'>' || bytes[after] == b'/';
                if seg.eq_ignore_ascii_case(tag) && boundary_ok {
                    raw_end = None;
                    let j = tag_end(bytes, i);
                    out.push_str(&html[i..j]);
                    i = j;
                    continue;
                }
            }
            // 逐字符复制（UTF-8 安全）
            let ch = html[i..].chars().next().unwrap_or('\u{fffd}');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        // 注释：整段删除
        if b == b'<' && bytes[i..].starts_with(b"<!--") {
            match html[i + 4..].find("-->") {
                Some(rel) => i = i + 4 + rel + 3,
                None => i = n,
            }
            continue;
        }

        if b == b'<' {
            // CDATA / doctype / 处理指令：原样复制到 `>`
            if i + 1 < n && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
                let j = tag_end(bytes, i);
                if pending_ws {
                    out.push(' ');
                    pending_ws = false;
                }
                out.push_str(&html[i..j]);
                i = j;
                continue;
            }
            if let Some(tag) = raw_tag_at(bytes, i) {
                let j = tag_end(bytes, i);
                if pending_ws {
                    out.push(' ');
                    pending_ws = false;
                }
                out.push_str(&html[i..j]);
                i = j;
                raw_end = Some(tag);
                continue;
            }
            // 普通标签：原样复制（含属性间的空白）
            let j = tag_end(bytes, i);
            if pending_ws {
                out.push(' ');
                pending_ws = false;
            }
            out.push_str(&html[i..j]);
            i = j;
            continue;
        }

        if is_ascii_ws(b) {
            pending_ws = true;
            i += 1;
            continue;
        }

        if pending_ws {
            out.push(' ');
            pending_ws = false;
        }
        let ch = html[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    if pending_ws {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::minify;

    fn pad(body: &str) -> String {
        // 超过 512 字节阈值，触发压缩路径
        format!("<!DOCTYPE html><html><head><title>t</title></head><body><p>{}</p><p>pad</p>{}</body></html>", "x".repeat(520), body)
    }

    #[test]
    fn collapses_text_whitespace_and_keeps_inline_spacing() {
        let src = pad("<span>a</span>\n    <b>b</b>");
        let out = minify(&src);
        assert!(out.contains("<span>a</span> <b>b</b>"), "{out}");
        assert!(!out.contains("\n    "), "{out}");
    }

    #[test]
    fn keeps_pre_and_inline_code_verbatim() {
        let code = "<pre><code>fn main() {\n    let x = 1;   // keep\n    let  y = 2;\n}</code></pre>";
        let src = pad(code);
        let out = minify(&src);
        assert!(out.contains("fn main() {\n    let x = 1;   // keep\n    let  y = 2;\n}"), "{out}");
        let inline = pad("<p>用 <code>let  a = 1</code> 试试</p>");
        assert!(minify(&inline).contains("<code>let  a = 1</code>"), "inline code 空白要保留");
    }

    #[test]
    fn drops_comments_but_keeps_scripts() {
        let src = pad("<!-- gone --><script>var s = \"<!-- keep -->\";\n  let a = 1;\n</script>");
        let out = minify(&src);
        assert!(!out.contains("<!-- gone -->"), "{out}");
        assert!(out.contains("<script>var s = \"<!-- keep -->\";\n  let a = 1;\n</script>"), "{out}");
    }

    #[test]
    fn small_input_passes_through() {
        let tiny = "<p>hi\n  there</p>";
        assert_eq!(minify(tiny), tiny);
    }
}
