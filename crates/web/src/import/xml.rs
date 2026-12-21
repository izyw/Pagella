use super::*;

// ---------------------------------------------------------------------------
// 迷你 XML / HTML 解析器（WXR 与 HTML→Markdown 共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum XNode {
    Elem { name: String, attrs: Vec<(String, String)>, children: Vec<XNode> },
    Text(String),
}

impl XNode {
    pub(crate) fn children(&self) -> &[XNode] {
        match self {
            XNode::Elem { children, .. } => children,
            XNode::Text(_) => &[],
        }
    }
    pub(crate) fn name(&self) -> &str {
        match self {
            XNode::Elem { name, .. } => name,
            XNode::Text(_) => "",
        }
    }
    pub(crate) fn find_all<'a>(&'a self, name: &str) -> Vec<&'a XNode> {
        self.children()
            .iter()
            .filter(|c| matches!(c, XNode::Elem { name: n, .. } if n == name))
            .collect()
    }
    pub(crate) fn child<'a>(&'a self, name: &str) -> Option<&'a XNode> {
        self.children()
            .iter()
            .find(|c| matches!(c, XNode::Elem { name: n, .. } if n == name))
    }
    pub(crate) fn child_text(&self, name: &str) -> String {
        self.child(name).map(|n| n.text()).unwrap_or_default()
    }
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        match self {
            XNode::Elem { attrs, .. } => attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()),
            XNode::Text(_) => None,
        }
    }
    pub(crate) fn text(&self) -> String {
        let mut s = String::new();
        collect_text(self, &mut s);
        s
    }
}

pub(crate) fn collect_text(node: &XNode, out: &mut String) {
    match node {
        XNode::Text(t) => out.push_str(t),
        XNode::Elem { children, .. } => {
            for c in children {
                collect_text(c, out);
            }
        }
    }
}

pub(crate) struct Frame {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XNode>,
}

pub(crate) fn normalize_name(raw: &str, html_mode: bool) -> String {
    let s = raw.trim();
    if html_mode {
        s.trim_matches('/').trim().to_ascii_lowercase()
    } else {
        s.trim_matches('/').trim().to_string()
    }
}

pub(crate) fn push_text(frame: &mut Frame, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(XNode::Text(t)) = frame.children.last_mut() {
        t.push_str(s);
    } else {
        frame.children.push(XNode::Text(s.to_string()));
    }
}

pub(crate) fn parse_xml(input: &str, html_mode: bool) -> Result<XNode> {
    let mut stack: Vec<Frame> = vec![Frame { name: "#root".into(), attrs: Vec::new(), children: Vec::new() }];
    let bytes = input.as_bytes();
    let n = input.len();
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'<' {
            if input[i..].starts_with("<!--") {
                match input[i + 4..].find("-->") {
                    Some(p) => i = i + 4 + p + 3,
                    None => break,
                }
            } else if input[i..].starts_with("<![CDATA[") {
                let rest = &input[i + 9..];
                match rest.find("]]>") {
                    Some(p) => {
                        if let Some(f) = stack.last_mut() {
                            push_text(f, &rest[..p]);
                        }
                        i = i + 9 + p + 3;
                    }
                    None => {
                        if let Some(f) = stack.last_mut() {
                            push_text(f, rest);
                        }
                        i = n;
                    }
                }
            } else if input[i..].starts_with("<?") {
                match input[i + 2..].find("?>") {
                    Some(p) => i = i + 2 + p + 2,
                    None => break,
                }
            } else if input[i..].starts_with("<!") {
                match input[i + 2..].find('>') {
                    Some(p) => i = i + 2 + p + 1,
                    None => break,
                }
            } else {
                // 找到标签的 '>'（引号里的不计数）
                let mut j = i + 1;
                let mut q = 0u8;
                while j < n {
                    let c = bytes[j];
                    if q != 0 {
                        if c == q {
                            q = 0;
                        }
                    } else if c == b'"' || c == b'\'' {
                        q = c;
                    } else if c == b'>' {
                        break;
                    }
                    j += 1;
                }
                if j >= n {
                    break;
                }
                let raw = &input[i + 1..j];
                i = j + 1;
                let raw_trim = raw.trim();
                if raw_trim.is_empty() {
                    continue;
                }
                if let Some(rest) = raw_trim.strip_prefix('/') {
                    let cname = normalize_name(rest, html_mode);
                    if let Some(pos) = stack.iter().rposition(|f| f.name == cname) {
                        let target = pos.max(1);
                        while stack.len() > target {
                            let Some(f) = stack.pop() else { break };
                            let node = XNode::Elem { name: f.name, attrs: f.attrs, children: f.children };
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(node);
                            }
                        }
                    }
                } else {
                    let self_close = raw_trim.ends_with('/');
                    let body = raw_trim.trim_end_matches('/');
                    let bb = body.as_bytes();
                    let mut k = 0usize;
                    while k < bb.len() && !bb[k].is_ascii_whitespace() && bb[k] != b'/' {
                        k += 1;
                    }
                    let tname = &body[..k];
                    if tname.is_empty() {
                        continue;
                    }
                    let name = normalize_name(tname, html_mode);
                    let attrs = parse_attrs(&body[k..]);
                    let is_void = html_mode
                        && matches!(
                            name.as_str(),
                            "br" | "img" | "hr" | "meta" | "link" | "input" | "source" | "area" | "base" | "col" | "embed" | "param" | "track" | "wbr"
                        );
                    if self_close || is_void {
                        if let Some(top) = stack.last_mut() {
                            top.children.push(XNode::Elem { name, attrs, children: Vec::new() });
                        }
                    } else {
                        stack.push(Frame { name, attrs, children: Vec::new() });
                    }
                }
            }
        } else {
            let next = input[i..].find('<').map(|p| i + p).unwrap_or(n);
            let txt = &input[i..next];
            let decoded = decode_entities(txt);
            if let Some(top) = stack.last_mut() {
                push_text(top, &decoded);
            }
            i = next;
        }
    }
    while stack.len() > 1 {
        let Some(f) = stack.pop() else { break };
        let node = XNode::Elem { name: f.name, attrs: f.attrs, children: f.children };
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        }
    }
    let Some(root) = stack.pop() else {
        bail!("XML 解析失败：文档为空");
    };
    Ok(XNode::Elem { name: root.name, attrs: root.attrs, children: root.children })
}

pub(crate) fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        while i < n && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let ks = i;
        while i < n && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let key = s[ks..i].to_string();
        if key.is_empty() {
            i += 1;
            continue;
        }
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n || b[i] != b'=' {
            out.push((key, String::new()));
            continue;
        }
        i += 1;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            out.push((key, String::new()));
            break;
        }
        let q = b[i];
        if q == b'"' || q == b'\'' {
            i += 1;
            let vs = i;
            while i < n && b[i] != q {
                i += 1;
            }
            let val = decode_entities(&s[vs..i]);
            if i < n {
                i += 1;
            }
            out.push((key, val));
        } else {
            let vs = i;
            while i < n && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push((key, decode_entities(&s[vs..i])));
        }
    }
    out
}

pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p..];
        if let Some(sc) = after.find(';') {
            let ent = &after[1..sc];
            if let Some(dec) = decode_one(ent) {
                out.push_str(&dec);
                rest = &after[sc + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn decode_one(ent: &str) -> Option<String> {
    match ent {
        "amp" => Some("&".into()),
        "lt" => Some("<".into()),
        "gt" => Some(">".into()),
        "quot" => Some("\"".into()),
        "apos" => Some("'".into()),
        "nbsp" => Some("\u{00A0}".into()),
        _ => {
            let code = if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                u32::from_str_radix(h, 16).ok()?
            } else {
                let d = ent.strip_prefix('#')?;
                d.parse::<u32>().ok()?
            };
            char::from_u32(code).map(|c| c.to_string())
        }
    }
}
