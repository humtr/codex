//! Source-aware, static presentation projection. No executable UI or JS runtime.
#[path = "presentation/render.rs"]
mod render;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Text(String),
    Element {
        name: String,
        attrs: Vec<(String, Value)>,
        children: Vec<Node>,
    },
}

fn append_nodes(out: &mut Vec<Node>, nodes: Vec<Node>) {
    for node in nodes {
        match (out.last_mut(), node) {
            (Some(Node::Text(prev)), Node::Text(next)) => prev.push_str(&next),
            (_, node) => out.push(node),
        }
    }
}

type Locals = Vec<(String, Value)>;

pub fn render_for_codex_tui(input: &str) -> String {
    project(input, false)
}
pub fn render_stream_prefix(input: &str) -> String {
    project(input, true)
}

fn project(input: &str, streaming: bool) -> String {
    let mut parser = Parser {
        source: input,
        pos: 0,
        streaming,
        frame_margin: None,
        locals: Vec::new(),
        repeat_budget: 256,
        repeat_bytes: 1024 * 1024,
        expansion_bytes: 1024 * 1024,
    };
    let mut out = String::with_capacity(input.len());
    while parser.pos < input.len() {
        let start = parser.pos;
        match parser.unit(0, Context::Prose) {
            Some(nodes) => {
                for node in nodes {
                    match node {
                        Node::Text(text) => out.push_str(&text),
                        node => out.push_str(&render::render_node(&node)),
                    }
                }
            }
            None => {
                if !streaming {
                    out.push_str(&input[start..]);
                }
                break;
            }
        }
    }
    out.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    out
}

const TAGS: &[&str] = &[
    "svg",
    "grid",
    "grid-item",
    "row",
    "col",
    "card",
    "box",
    "badge",
    "title",
    "caption",
    "text",
    "Link",
    "MemoryCite",
    "button",
    "checkbox",
    "list",
    "list-item",
    "divider",
    "spacer",
    "icon",
    "slider",
    "table",
    "table-section",
    "table-row",
    "table-cell",
    "Chart",
    "segmented-control",
    "radio-group",
    "radio",
    "select",
    "input",
    "textarea",
    "form",
    "date-picker",
    "popover",
    "popover-trigger",
    "popover-content",
    "carousel",
    "carousel-item",
    "carousel-media-item",
    "flow",
    "flow-item",
    "pressable",
    "math",
    "bold",
    "italic",
    "underline",
    "strikethrough",
    "code",
    "label",
    "blockquote",
    "AsyncImage",
    "AsyncImageGroup",
    "AsyncVideo",
    "MapWidgetV2",
    "Entity",
    "Cite",
    "FileCite",
    "FileNavList",
    "FollowUp",
    "AppBlock",
    "CodeBlock",
    "WritingBlock",
    "escape",
    "favicon",
];

fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '-')
}
fn local_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '_' | '$'))
        && s.chars().all(|c| ident(c) && c != '-')
}

fn name_len(s: &str) -> usize {
    s.bytes().take_while(|b| ident(*b as char)).count()
}
fn local_name_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| ident(*b as char) && *b != b'-')
        .count()
}

// Quotes and nested delimiters are shared by attributes, literals and directives.
fn balanced(s: &str) -> Option<usize> {
    let mut stack = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '(' => stack.push(')'),
            '}' | ']' | ')' => {
                if stack.pop() != Some(c) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

fn quoted(s: &str) -> Option<(usize, String)> {
    let q = s.chars().next()?;
    if !matches!(q, '"' | '\'') {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[q.len_utf8()..].char_indices();
    while let Some((i, c)) = chars.next() {
        if c == q {
            return Some((i + 2, out));
        }
        if c == '\\' {
            let (_, c) = chars.next()?;
            match c {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' | '"' | '\'' => out.push(c),
                _ => {
                    out.push('\\');
                    out.push(c);
                }
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn split_top(s: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap();
        let skip = match c {
            '"' | '\'' => quoted(rest).map(|(n, _)| n),
            '{' | '[' | '(' => balanced(rest),
            _ => None,
        };
        if let Some(n) = skip {
            i += n;
            continue;
        }
        if c == delimiter {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
        i += c.len_utf8();
    }
    parts.push(&s[start..]);
    parts
}

// Charge cloned local payloads before allocating them. A small expression
// can otherwise expand a large literal repeatedly (or exponentially through
// aliases). Unsupported/over-budget references retain their expression.
fn payload_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 5,
        Value::Number(s) | Value::String(s) | Value::Unknown(s) => s.len(),
        Value::Array(items) => items.iter().fold(2usize, |n, v| {
            n.saturating_add(payload_bytes(v)).saturating_add(2)
        }),
        Value::Object(fields) => fields.iter().fold(2usize, |n, (k, v)| {
            n.saturating_add(k.len())
                .saturating_add(payload_bytes(v))
                .saturating_add(4)
        }),
    }
}

#[cfg(test)]
fn eval(s: &str, locals: &Locals, depth: usize) -> Value {
    eval_bounded(s, locals, depth, &mut (1024 * 1024))
}

fn eval_bounded(s: &str, locals: &Locals, depth: usize, budget: &mut usize) -> Value {
    let s = s.trim();
    let unknown = || Value::Unknown(s.to_owned());
    // Stack safety: never discard the original expression on fallback.
    if depth >= 128 {
        return unknown();
    }
    match s {
        "null" => return Value::Null,
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Some((n, v)) = quoted(s) {
        if n == s.len() {
            return Value::String(v);
        }
    }
    // Restricted decimal grammar: no legacy octal, leading plus or nonfinite values.
    let decimal = s.strip_prefix('-').unwrap_or(s);
    let integer = decimal.split(['.', 'e', 'E']).next().unwrap_or("");
    if !integer.is_empty()
        && integer.bytes().all(|b| b.is_ascii_digit())
        && (integer.len() == 1 || !integer.starts_with('0'))
        && !decimal.ends_with('.')
        && s.parse::<f64>().is_ok_and(f64::is_finite)
    {
        return Value::Number(s.to_owned());
    }
    if let Some(raw) = s
        .strip_prefix("String.raw`")
        .and_then(|v| v.strip_suffix('`'))
    {
        if !raw.contains('`') && !raw.contains("${") {
            return Value::String(raw.to_owned());
        }
        return unknown();
    }
    if s.starts_with('[') && balanced(s) == Some(s.len()) {
        let mut parts = split_top(&s[1..s.len() - 1], ',');
        if parts.last().is_some_and(|p| p.trim().is_empty()) {
            parts.pop();
        }
        if parts.iter().any(|p| p.trim().is_empty()) {
            return unknown();
        }
        return Value::Array(
            parts
                .into_iter()
                .map(|p| eval_bounded(p, locals, depth + 1, budget))
                .collect(),
        );
    }
    if s.starts_with('{') && balanced(s) == Some(s.len()) {
        let mut fields = Vec::new();
        for p in split_top(&s[1..s.len() - 1], ',') {
            if p.trim().is_empty() {
                continue;
            }
            let pair = split_top(p, ':');
            if pair.len() != 2 {
                return unknown();
            }
            let key = pair[0].trim();
            let key = quoted(key)
                .filter(|(n, _)| *n == key.len())
                .map(|(_, v)| v)
                .or_else(|| local_ident(key).then(|| key.to_owned()));
            let Some(key) = key else {
                return unknown();
            };
            if fields.iter().any(|(k, _)| k == &key) {
                return unknown();
            }
            fields.push((key, eval_bounded(pair[1], locals, depth + 1, budget)));
        }
        return Value::Object(fields);
    }
    if s.starts_with('(') && balanced(s) == Some(s.len()) {
        return eval_bounded(&s[1..s.len() - 1], locals, depth + 1, budget);
    }
    // Only a single unambiguous top-level operation is interpreted. Do not
    // approximate JS coercion, precedence, associativity or object identity.
    let mut operation = None;
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap();
        let skip = match c {
            '"' | '\'' => quoted(rest).map(|(n, _)| n),
            '{' | '[' | '(' => balanced(rest),
            _ => None,
        };
        if let Some(n) = skip {
            i += n;
            continue;
        }
        if let Some(op) = [" === ", " !== ", " + ", " - ", " * ", " / "]
            .into_iter()
            .find(|op| rest.starts_with(op))
        {
            if operation.replace((i, op)).is_some() {
                return unknown();
            }
            i += op.len();
        } else {
            i += c.len_utf8();
        }
    }
    if let Some((i, op)) = operation {
        let a = eval_bounded(&s[..i], locals, depth + 1, budget);
        let b = eval_bounded(&s[i + op.len()..], locals, depth + 1, budget);
        if matches!(op, " === " | " !== ") {
            let equal = match (&a, &b) {
                (Value::Unknown(_) | Value::Array(_) | Value::Object(_), _)
                | (_, Value::Unknown(_) | Value::Array(_) | Value::Object(_)) => return unknown(),
                (Value::Number(a), Value::Number(b)) => {
                    a.parse::<f64>().ok() == b.parse::<f64>().ok()
                }
                _ => a == b,
            };
            return Value::Bool(equal == (op == " === "));
        }
        if let (Value::Number(a), Value::Number(b)) = (a, b) {
            if let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>()) {
                let n = match op {
                    " + " => a + b,
                    " - " => a - b,
                    " * " => a * b,
                    _ => a / b,
                };
                if n.is_finite() {
                    return Value::Number(n.to_string());
                }
            }
        }
        return unknown();
    }
    if let Some(rhs) = s.strip_prefix('!') {
        if let Value::Bool(b) = eval_bounded(rhs, locals, depth + 1, budget) {
            return Value::Bool(!b);
        }
    }
    if let Some(receiver) = s.strip_suffix(".toLocaleString()") {
        if let Value::Number(number) = eval_bounded(receiver, locals, depth + 1, budget) {
            if let Ok(n) = number.parse::<i64>() {
                if n.unsigned_abs() <= 9_007_199_254_740_991 {
                    let digits = n.unsigned_abs().to_string();
                    let mut formatted = if n < 0 { "-".to_owned() } else { String::new() };
                    for (i, digit) in digits.chars().enumerate() {
                        if i > 0 && (digits.len() - i) % 3 == 0 {
                            formatted.push(',');
                        }
                        formatted.push(digit);
                    }
                    return Value::String(formatted);
                }
            }
        }
        return unknown();
    }
    let n = local_name_len(s);
    if let Some((_, value)) = locals.iter().rev().find(|(key, _)| key == &s[..n]) {
        let mut value = value;
        let mut tail = &s[n..];
        while !tail.is_empty() {
            if let Some(rest) = tail.strip_prefix('.') {
                let n = local_name_len(rest);
                value = match value {
                    Value::Object(fields) => match fields.iter().find(|(k, _)| k == &rest[..n]) {
                        Some((_, v)) => v,
                        None => return unknown(),
                    },
                    Value::Array(items) if &rest[..n] == "length" && rest.len() == n => {
                        return Value::Number(items.len().to_string())
                    }
                    _ => return unknown(),
                };
                tail = &rest[n..];
            } else if tail.starts_with('[') {
                let Some(n) = balanced(tail) else {
                    return unknown();
                };
                value = match (value, tail[1..n - 1].trim().parse::<usize>()) {
                    (Value::Array(items), Ok(index)) => match items.get(index) {
                        Some(v) => v,
                        None => return unknown(),
                    },
                    _ => return unknown(),
                };
                tail = &tail[n..];
            } else {
                return unknown();
            }
        }
        let bytes = payload_bytes(value);
        if bytes > *budget {
            return unknown();
        }
        *budget -= bytes;
        return value.clone();
    }
    unknown()
}

fn value_text(v: Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::Number(v) | Value::String(v) => v,
        Value::Unknown(v) => format!("[Unavailable: {v}]"),
        Value::Array(v) => format!(
            "[{}]",
            v.into_iter().map(value_text).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(v) => format!(
            "{{{}}}",
            v.into_iter()
                .map(|(k, v)| format!("{k}: {}", value_text(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn escaped_at(s: &str, i: usize) -> bool {
    s.as_bytes()[..i]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        != 0
}

// The opening dollar can be plain currency or math. Do not project the
// ambiguous region until a matching delimiter or a line break resolves it.
fn dollar_span(s: &str) -> Option<usize> {
    let run = s.bytes().take_while(|&b| b == b'$').count();
    if run > 2 {
        return Some(run);
    }
    if s.len() == run {
        return None;
    }
    if run == 1 && s[run..].starts_with(char::is_whitespace) {
        return Some(run);
    }
    // Like the upstream renderer, distinguish digit-led currency from
    // formulas using explicit math operators. Keep a partial next token
    // buffered until it is clear that it is prose.
    let mut currency = run == 1 && s[run..].starts_with(|c: char| c.is_ascii_digit());
    let math_operator = |c: char| {
        matches!(
            c,
            '\\' | '^' | '_' | '=' | '+' | '-' | '*' | '/' | '<' | '>'
        )
    };
    let mut i = run;
    while i < s.len() {
        let c = s[i..].chars().next()?;
        if run == 1 && c == '\n' {
            return Some(run);
        }
        if currency && c.is_whitespace() {
            let next = s[i..]
                .trim_start_matches(|ch: char| ch != '\n' && ch.is_whitespace())
                .chars()
                .next()?;
            if !math_operator(next) && next != '$' {
                return Some(run);
            }
        }
        currency &= !math_operator(c);
        if c == '$' && !escaped_at(s, i) {
            let close = s[i..].bytes().take_while(|&b| b == b'$').count();
            if close == run && i + close < s.len() {
                return Some(i + close);
            }
            i += close;
        } else {
            i += c.len_utf8();
        }
    }
    None
}

fn tag_end(s: &str) -> Option<usize> {
    let mut i = 1;
    while i < s.len() {
        let r = &s[i..];
        let c = r.chars().next()?;
        match c {
            '>' => return Some(i + 1),
            '"' | '\'' => i += quoted(r)?.0,
            '{' => i += balanced(r)?,
            _ => i += c.len_utf8(),
        }
    }
    None
}

// A literal XML region is opaque to presentation parsing, including its children.
fn literal_element_end(s: &str, name: &str, opening: usize) -> Option<usize> {
    let mut pos = opening;
    let mut depth = 1usize;
    while let Some(offset) = s[pos..].find('<') {
        pos += offset;
        let rest = &s[pos..];
        if rest.starts_with("<!--") {
            pos += rest.find("-->")? + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            pos += rest.find("]]>")? + 3;
            continue;
        }
        let closing = rest.starts_with("</");
        let prefix = if closing { 2 } else { 1 };
        let tail = &rest[prefix..];
        let n = tag_name_len(tail);
        if n == 0 || !tag_boundary(&tail[n..]) {
            pos += 1;
            continue;
        }
        let end = tag_end(rest)?;
        if &tail[..n] == name {
            if closing {
                depth -= 1;
                if depth == 0 {
                    return Some(pos + end);
                }
            } else if !rest[..end - 1].trim_end().ends_with('/') {
                depth += 1;
            }
        }
        pos += end;
    }
    None
}

fn tag_name_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        .count()
}

fn tag_boundary(s: &str) -> bool {
    s.starts_with(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
}

fn line_margin(source: &str, pos: usize) -> (usize, bool) {
    let line = source[..pos].rsplit('\n').next().unwrap_or("");
    let spaces = line.len() - line.trim_start_matches(' ').len();
    (spaces, spaces < line.len())
}

fn html_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn svg_tag(name: &str) -> bool {
    matches!(
        name,
        "g" | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "path"
            | "polyline"
            | "polygon"
            | "tspan"
            | "desc"
            | "defs"
            | "marker"
            | "symbol"
            | "use"
            | "clipPath"
            | "mask"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "image"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Prose,
    Element,
    Svg,
}

type MarkerPeek = Result<Option<(usize, usize, usize)>, ()>;
const EACH_MARKERS: &[(&str, bool)] = &[("{/each}", false), ("{:else}", false)];
const EACH_CLOSE: &[(&str, bool)] = &[("{/each}", false)];
const IF_MARKERS: &[(&str, bool)] = &[("{/if}", false), ("{:else", true)];

fn attrs(mut s: &str, locals: &Locals, budget: &mut usize) -> Vec<(String, Value)> {
    let mut result = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let n = name_len(s);
        if n == 0 {
            result.push(("unavailable".into(), Value::Unknown(s.into())));
            break;
        }
        let key = &s[..n];
        s = s[n..].trim_start();
        let value;
        if let Some(rest) = s.strip_prefix('=') {
            s = rest.trim_start();
            if let Some((n, v)) = quoted(s) {
                value = Value::String(v);
                s = &s[n..];
            } else if s.starts_with('{') {
                let Some(n) = balanced(s) else {
                    result.push((key.into(), Value::Unknown(s.into())));
                    break;
                };
                value = eval_bounded(&s[1..n - 1], locals, 0, budget);
                s = &s[n..];
            } else {
                let n = s.find(char::is_whitespace).unwrap_or(s.len());
                value = Value::String(s[..n].into());
                s = &s[n..];
            }
        } else {
            value = Value::Bool(true);
        }
        result.push((key.into(), value));
    }
    result
}

struct Parser<'a> {
    source: &'a str,
    pos: usize,
    streaming: bool,
    frame_margin: Option<usize>,
    locals: Locals,
    repeat_budget: usize,
    repeat_bytes: usize,
    expansion_bytes: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.pos..]
    }
    fn text(&mut self, n: usize) -> Vec<Node> {
        let text = self.rest()[..n].to_owned();
        self.pos += n;
        vec![Node::Text(text)]
    }

    fn enter_frame(&mut self, opener_pos: usize) -> Option<usize> {
        let (spaces, inline) = line_margin(self.source, opener_pos);
        let next = if inline {
            self.frame_margin.unwrap_or(0).max(spaces)
        } else {
            spaces
        };
        self.frame_margin.replace(next)
    }

    fn peek_frame_marker(&self, markers: &[(&str, bool)]) -> MarkerPeek {
        let s = self.rest();
        let at_line_start = self.pos == 0 || self.source.as_bytes()[self.pos - 1] == b'\n';
        let prefix_len = if at_line_start {
            let padding = s.bytes().take_while(|b| *b == b' ').count();
            if padding > self.frame_margin.unwrap_or(0) {
                return Ok(None);
            }
            padding
        } else {
            0
        };
        let candidate = &s[prefix_len..];
        if self.pos + prefix_len > 0 && self.source.as_bytes()[self.pos + prefix_len - 1] == b'\\' {
            let slashes = self.source[..self.pos + prefix_len]
                .bytes()
                .rev()
                .take_while(|b| *b == b'\\')
                .count();
            if slashes % 2 == 1 {
                return Ok(None);
            }
        }
        for (index, (marker, branch)) in markers.iter().enumerate() {
            if *branch && candidate.starts_with("{:else") {
                let Some(len) = balanced(candidate) else {
                    return if self.streaming { Err(()) } else { Ok(None) };
                };
                let directive = &candidate[1..len - 1];
                return if directive == ":else" || directive.strip_prefix(":else if ").is_some() {
                    Ok(Some((index, prefix_len, len)))
                } else {
                    Ok(None)
                };
            }
            if candidate.starts_with(marker) {
                return Ok(Some((index, prefix_len, marker.len())));
            }
            if self.streaming && !candidate.is_empty() && marker.starts_with(candidate) {
                return Err(());
            }
        }
        Ok(None)
    }

    fn nodes_until(
        &mut self,
        depth: usize,
        context: Context,
        markers: &[(&str, bool)],
    ) -> Option<(Vec<Node>, usize, usize, usize)> {
        let mut nodes = Vec::new();
        loop {
            if let Some((index, prefix, len)) = self.peek_frame_marker(markers).ok()? {
                return Some((nodes, index, prefix, len));
            }
            append_nodes(&mut nodes, self.unit(depth, context)?);
        }
    }

    fn unit(&mut self, depth: usize, context: Context) -> Option<Vec<Node>> {
        let s = self.rest();
        if s.is_empty() {
            return None;
        }
        // At line boundaries, recognize Markdown container prefixes before fences.
        if self.pos == 0 || self.source.as_bytes()[self.pos - 1] == b'\n' {
            let line = s.split_inclusive('\n').next()?;
            let body = markdown_body(line);
            let trimmed = body.trim_start_matches(' ');
            let indent = body.len() - trimmed.len();
            let display_frame = self.frame_margin.is_some();
            let frame_margin = self.frame_margin.unwrap_or(0);
            let indented_code = trimmed.starts_with('\t')
                || indent
                    >= if display_frame {
                        frame_margin.saturating_add(4)
                    } else {
                        4
                    };
            let previous_blank = display_frame
                && indented_code
                && self.source[..self.pos]
                    .strip_suffix('\n')
                    .is_some_and(|before| {
                        before
                            .rsplit('\n')
                            .find(|line| {
                                let prior = markdown_body(line);
                                let pt = prior.trim_start_matches(' ');
                                prior.trim().is_empty()
                                    || !(pt.starts_with('\t')
                                        || prior.len() - pt.len() >= frame_margin.saturating_add(4))
                            })
                            .is_some_and(|line| line.trim().is_empty())
                    });
            let c = trimmed.chars().next().unwrap_or(' ');
            let n = trimmed.chars().take_while(|x| *x == c).count();
            if matches!(c, '`' | '~')
                && n >= 3
                && !(indented_code && (!display_frame || previous_blank))
            {
                // A fence opener must settle before its contents are released.
                if !line.ends_with('\n') {
                    return None;
                }
                let mut end = line.len();
                for l in s[line.len()..].split_inclusive('\n') {
                    end += l.len();
                    let b = markdown_body(l).trim_start_matches(' ');
                    let run = b.chars().take_while(|x| *x == c).count();
                    if run >= n && b[run..].trim().is_empty() {
                        if !l.ends_with('\n') {
                            return None;
                        }
                        return Some(self.text(end));
                    }
                }
                return None;
            }
            // Blank-line-separated indentation is Markdown code, including
            // continuation lines. Immediate layout padding remains supported.
            if self.streaming
                && display_frame
                && !line.ends_with('\n')
                && line.bytes().all(|b| b == b' ')
            {
                return None;
            }
            if context != Context::Prose && !previous_blank && trimmed.starts_with('|') {
                if let Some((len, table)) = layout_pipe_table(s) {
                    self.pos += len;
                    return Some(vec![Node::Text(table)]);
                }
            }
            if indented_code {
                let tag = trimmed.strip_prefix('<').and_then(|t| {
                    let n = tag_name_len(t);
                    (n > 0 && tag_boundary(&t[n..])).then_some(&t[..n])
                });
                let explicit_layout = display_frame
                    && !previous_blank
                    && !trimmed.starts_with('\t')
                    && (tag.is_some_and(|tag| {
                        TAGS.contains(&tag) || context == Context::Svg && svg_tag(tag)
                    }) || trimmed.starts_with("{#each ")
                        || trimmed.starts_with("{#if "));
                if !explicit_layout {
                    return Some(self.text(line.len()));
                }
            }
            // A partial container prefix might become a fence.
            if !line.ends_with('\n')
                && (trimmed.is_empty()
                    || trimmed.chars().all(|x| {
                        matches!(x, '`' | '~' | '>' | '-' | '+' | '*' | ' ' | '.' | '0'..='9')
                    }))
            {
                return None;
            }
        }
        let c = s.chars().next()?;
        if c == '$' {
            return Some(self.text(dollar_span(s)?));
        }
        if c == '\\' {
            for (open, close) in [("\\(", "\\)"), ("\\[", "\\]")] {
                if let Some(rest) = s.strip_prefix(open) {
                    let end = rest
                        .match_indices(close)
                        .map(|(i, _)| i + open.len())
                        .find(|&i| !escaped_at(s, i))?;
                    return Some(self.text(end + close.len()));
                }
            }
            let n = c.len_utf8() + s[c.len_utf8()..].chars().next()?.len_utf8();
            return Some(self.text(n));
        }
        if c == '`' {
            let n = s.bytes().take_while(|b| *b == b'`').count();
            let mut i = n;
            while i < s.len() {
                if s.as_bytes()[i] == b'`' {
                    let run = s[i..].bytes().take_while(|b| *b == b'`').count();
                    if run == n && i + run < s.len() {
                        return Some(self.text(i + run));
                    }
                    i += run;
                } else {
                    i += s[i..].chars().next()?.len_utf8();
                }
            }
            return None;
        }
        if c == '<' {
            for (open, close) in [("<!--", "-->"), ("<![CDATA[", "]]>")] {
                if open.starts_with(s) && s.len() < open.len() {
                    return None;
                }
                if let Some(rest) = s.strip_prefix(open) {
                    let end = rest.find(close)? + open.len() + close.len();
                    return Some(self.text(end));
                }
            }
            if s.starts_with("<!") || s.starts_with("<?") {
                return Some(self.text(tag_end(s)?));
            }
            let closing = s.starts_with("</");
            let prefix = if closing { 2 } else { 1 };
            if s.len() == prefix {
                return None;
            }
            let tail = &s[prefix..];
            let n = tag_name_len(tail);
            if n > 0 && tail.starts_with(|x: char| x.is_ascii_alphabetic()) {
                let name = &tail[..n];
                let after = &tail[n..];
                if after.is_empty() {
                    return None;
                }
                if tag_boundary(after) {
                    let end = tag_end(s)?;
                    let adjacent = self.source[..self.pos]
                        .chars()
                        .next_back()
                        .is_some_and(|ch| {
                            ch.is_alphanumeric() || matches!(ch, '_' | '>' | ']' | ')')
                        });
                    // Attribute-free identifier-adjacent tags are generic-like.
                    // Ordinary separated prose and attributed DIL remain eligible.
                    let generic = adjacent
                        && after.starts_with('>')
                        && !closing
                        && self.source[..self.pos]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                    if !closing
                        && !generic
                        && !(name == "input" && !s[..end - 1].trim_end().ends_with('/'))
                        && (TAGS.contains(&name) || context == Context::Svg && svg_tag(name))
                    {
                        return self.element(name, n, depth, context);
                    }
                    let inner = &s[prefix..end - 1];
                    let autolink = !inner.contains(char::is_whitespace)
                        && (inner.contains("://") || inner.contains('@'));
                    if closing
                        || adjacent
                        || autolink
                        || html_void(name)
                        || s[..end - 1].trim_end().ends_with('/')
                    {
                        return Some(self.text(end));
                    }
                    return Some(self.text(literal_element_end(s, name, end)?));
                }
                if after.starts_with('@') {
                    return Some(self.text(s.find('>')? + 1));
                }
            }
        }
        if c == '{' {
            let n = balanced(s)?;
            let expr = s[1..n - 1].trim();
            if let Some(condition) = expr.strip_prefix("#if ") {
                return self.condition(n, condition, depth, context);
            }
            if let Some(iteration) = expr.strip_prefix("#each ") {
                return self.each(n, iteration, depth, context);
            }
            if let Some(body) = expr
                .strip_prefix("@body ")
                .or_else(|| expr.strip_prefix("@module "))
            {
                self.pos += n;
                if let Some(decl) = body
                    .strip_prefix("const ")
                    .or_else(|| body.strip_prefix("let "))
                {
                    if let Some((key, val)) = decl.split_once('=') {
                        let key = key.trim();
                        let val = val.trim().trim_end_matches(';');
                        if local_ident(key) {
                            self.locals.push((
                                key.into(),
                                eval_bounded(val, &self.locals, 0, &mut self.expansion_bytes),
                            ));
                            return Some(vec![]);
                        }
                        if let (Some(keys), Some(initial)) = (
                            key.strip_prefix('[').and_then(|k| k.strip_suffix(']')),
                            val.strip_prefix("DIL.useState(")
                                .and_then(|v| v.strip_suffix(')')),
                        ) {
                            if let Some(k) =
                                keys.split(',').next().filter(|k| local_ident(k.trim()))
                            {
                                self.locals.push((
                                    k.trim().into(),
                                    eval_bounded(
                                        initial,
                                        &self.locals,
                                        0,
                                        &mut self.expansion_bytes,
                                    ),
                                ));
                                return Some(vec![]);
                            }
                        }
                    }
                }
                return Some(vec![Node::Text(format!(
                    "[Unavailable declaration: {body}]"
                ))]);
            }
            let v = eval_bounded(expr, &self.locals, 0, &mut self.expansion_bytes);
            let root = local_name_len(expr);
            let local = root > 0 && self.locals.iter().any(|(key, _)| key == &expr[..root]);
            let member = root > 0
                && expr.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                && expr[root..].starts_with('.')
                && !expr.contains([':', '\n']);
            if context != Context::Prose
                || local
                || member
                || expr.starts_with(['#', ':', '/', '@'])
            {
                self.pos += n;
                return Some(vec![Node::Text(value_text(v))]);
            }
            return Some(self.text(n));
        }
        let len = s
            .char_indices()
            .skip(1)
            .find(|&(i, ch)| {
                matches!(ch, '<' | '{' | '`' | '\\' | '$') || s.as_bytes()[i - 1] == b'\n'
            })
            .map_or(s.len(), |(i, _)| i);
        Some(self.text(len))
    }

    fn element(
        &mut self,
        name: &str,
        n: usize,
        depth: usize,
        context: Context,
    ) -> Option<Vec<Node>> {
        let s = self.rest();
        let opener_pos = self.pos;
        let end = tag_end(s)?;
        let raw = s[1 + n..end - 1].trim();
        let closed = raw.ends_with('/');
        let attributes = attrs(
            raw.strip_suffix('/').unwrap_or(raw),
            &self.locals,
            &mut self.expansion_bytes,
        );
        self.pos += end;
        let mut children = Vec::new();
        if !closed && !matches!(name, "divider" | "spacer" | "icon" | "slider") {
            let close = format!("</{name}>");
            if depth >= 128 {
                let finish = literal_element_end(s, name, end)?;
                self.pos += finish - end;
                return Some(vec![Node::Text(format!(
                    "[Presentation unavailable: nesting]\n{}",
                    &s[..finish]
                ))]);
            }
            let parent_frame_margin = self.enter_frame(opener_pos);
            let child_context = if name == "svg" || context == Context::Svg {
                Context::Svg
            } else {
                Context::Element
            };
            if matches!(name, "escape" | "AppBlock" | "CodeBlock" | "WritingBlock") {
                let n = self.rest().find(&close)?;
                children = self.text(n);
                self.pos += close.len();
            } else {
                let (nodes, _, prefix, len) =
                    self.nodes_until(depth + 1, child_context, &[(close.as_str(), false)])?;
                children = nodes;
                self.pos += prefix + len;
            }
            self.frame_margin = parent_frame_margin;
        }
        if name == "escape" {
            return Some(children);
        }
        Some(vec![Node::Element {
            name: name.into(),
            attrs: attributes,
            children,
        }])
    }

    // Interpret only local literal arrays. Reuse the source-aware parser for
    // every body so nested markup, branches and protected code retain semantics.
    fn each(
        &mut self,
        n: usize,
        iteration: &str,
        depth: usize,
        context: Context,
    ) -> Option<Vec<Node>> {
        if depth >= 128 {
            return None;
        }
        let (source, bindings) = iteration.rsplit_once(" as ")?;
        let (name, index) = bindings
            .split_once(',')
            .map_or((bindings.trim(), None), |(a, b)| (a.trim(), Some(b.trim())));
        if !local_ident(name) || index.is_some_and(|i| !local_ident(i) || i == name) {
            return None;
        }
        let parent_frame_margin = self.enter_frame(self.pos);
        let saved = self.locals.clone();
        let values = eval_bounded(source, &saved, 0, &mut self.expansion_bytes);
        let known = matches!(values, Value::Array(_));
        let values = match values {
            Value::Array(values) => values,
            _ => vec![Value::Unknown(name.to_owned())],
        };
        self.pos += n;
        let body_start = self.pos;
        let mut result = Vec::new();
        let empty = known && values.is_empty();
        let mut body_end = body_start;
        let mut next_index = values.len();
        let mut end_marker = None;
        for i in 0..values.len().max(1) {
            if i > 0
                && (self.repeat_budget == 0
                    || self.expansion_bytes == 0
                    || self.repeat_bytes < body_end - body_start)
            {
                next_index = i;
                break;
            }
            self.repeat_budget = self.repeat_budget.saturating_sub(1);
            self.pos = body_start;
            self.locals = saved.clone();
            self.locals.push((
                name.to_owned(),
                values
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| Value::Unknown(name.to_owned())),
            ));
            if let Some(index) = index {
                self.locals.push((
                    index.to_owned(),
                    if known && !empty {
                        Value::Number(i.to_string())
                    } else {
                        Value::Unknown(index.to_owned())
                    },
                ));
            }
            let (nodes, branch, prefix, len) =
                self.nodes_until(depth + 1, context, EACH_MARKERS)?;
            end_marker = Some((branch, prefix, len));
            body_end = self.pos;
            self.repeat_bytes = self.repeat_bytes.saturating_sub(body_end - body_start);
            if !empty {
                append_nodes(&mut result, nodes);
            }
        }
        self.pos = body_end;
        self.locals = saved.clone();
        let (branch, prefix, len) = match end_marker {
            Some(m) => m,
            None => self.peek_frame_marker(EACH_MARKERS).ok()??,
        };
        if branch == 1 {
            self.pos += prefix + len;
            let (alternative, _, close_prefix, close_len) =
                self.nodes_until(depth + 1, context, EACH_CLOSE)?;
            if empty || !known {
                if !known {
                    result.push(Node::Text("\n[Alternative: empty list]\n".into()));
                }
                append_nodes(&mut result, alternative);
            }
            self.pos += close_prefix + close_len;
        } else {
            self.pos += prefix + len;
        }
        self.locals = saved;
        if !known {
            result.insert(
                0,
                Node::Text(format!("[Unavailable iteration: {source}]\n")),
            );
        }
        if next_index < values.len() {
            result.push(Node::Text(format!(
                "\n[Remaining iteration values: {}]\n",
                value_text(Value::Array(values.into_iter().skip(next_index).collect()))
            )));
        }
        self.frame_margin = parent_frame_margin;
        Some(result)
    }

    fn condition(
        &mut self,
        n: usize,
        condition: &str,
        depth: usize,
        context: Context,
    ) -> Option<Vec<Node>> {
        if depth >= 128 {
            return None;
        }
        let parent_frame_margin = self.enter_frame(self.pos);
        self.pos += n;
        let saved = self.locals.clone();
        let mut branches = vec![(Some(condition), Vec::new())];
        loop {
            let (nodes, branch, prefix, len) = self.nodes_until(depth + 1, context, IF_MARKERS)?;
            append_nodes(&mut branches.last_mut()?.1, nodes);
            if branch == 0 {
                self.pos += prefix + len;
                break;
            }
            let directive = &self.rest()[prefix + 1..prefix + len - 1];
            let next = if directive == ":else" {
                None
            } else {
                Some(directive.strip_prefix(":else if ")?)
            };
            self.pos += prefix + len;
            self.locals = saved.clone();
            branches.push((next, Vec::new()));
        }
        self.locals = saved;
        let mut result = Vec::new();
        let mut ambiguous = false;
        for (condition, nodes) in branches {
            let choice = condition.map_or(Value::Bool(true), |c| {
                eval_bounded(c, &self.locals, 0, &mut self.expansion_bytes)
            });
            match choice {
                Value::Bool(false) => {}
                Value::Bool(true) => {
                    if ambiguous {
                        let label = condition.unwrap_or("else");
                        result.push(Node::Text(format!("\n[Alternative: {label}]\n")));
                    }
                    append_nodes(&mut result, nodes);
                    break;
                }
                _ => {
                    ambiguous = true;
                    let label = condition.unwrap_or("else");
                    result.push(Node::Text(format!("\n[Unknown condition: {label}; if]\n")));
                    append_nodes(&mut result, nodes);
                }
            }
        }
        self.frame_margin = parent_frame_margin;
        Some(result)
    }
}

// A padded GFM table inside an explicit layout is not an indented code block.
// This is recognized only at the source boundary, never inside a protected
// code/math/markup region or by rewriting the already-rendered Markdown.
fn layout_pipe_table(s: &str) -> Option<(usize, String)> {
    let mut lines = s.split_inclusive('\n');
    let first = lines.next()?;
    let second = lines.next()?;
    let header = first.trim_start_matches(' ');
    let indent = first.len() - header.len();
    let delimiter = second.trim_start_matches(' ');
    if indent == 0
        || !header.starts_with('|')
        || !delimiter.starts_with('|')
        || second.len() - delimiter.len() != indent
        || !delimiter.trim().trim_matches('|').split('|').all(|c| {
            let c = c.trim().trim_matches(':');
            c.len() >= 3 && c.bytes().all(|b| b == b'-')
        })
    {
        return None;
    }
    let mut consumed = first.len() + second.len();
    let mut out = format!("{header}{delimiter}");
    for line in lines {
        let row = line.trim_start_matches(' ');
        if line.len() - row.len() != indent || !row.starts_with('|') {
            break;
        }
        consumed += line.len();
        out.push_str(row);
    }
    Some((consumed, out))
}

fn markdown_body(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() >= 4 || line.starts_with('\t') {
            return line;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest.strip_prefix(' ').unwrap_or(rest);
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            line = rest;
        } else {
            let n = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            if n > 0 {
                if let Some(rest) = trimmed[n..]
                    .strip_prefix(". ")
                    .or_else(|| trimmed[n..].strip_prefix(") "))
                {
                    line = rest;
                    continue;
                }
            }
            return line;
        }
    }
}

#[cfg(test)]
mod parser_tests {
    use super::*;
    #[test]
    fn protected_and_monotonic() {
        for s in [
            "Use `Vec<T>` and continue.",
            "x < 5. {name} done",
            "> Example:\n> ```html\n> <badge>literal</badge>\n> ```\nAfter.",
            "Example:\n\n    <badge>literal</badge>\n    {obj.value}\n",
            "Unicode 한국어 ✅ \\<badge>literal",
            "{#if true}Ready{:else}Not ready{/if} done",
            "{#if ready}Ready{:else}Not ready{/if} done",
        ] {
            let full = render_for_codex_tui(s);
            let mut previous = String::new();
            for i in s
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(s.len()))
            {
                let next = render_stream_prefix(&s[..i]);
                assert!(
                    next.starts_with(&previous) && full.starts_with(&next),
                    "{s:?} at {i}: {previous:?} -> {next:?}, full={full:?}"
                );
                previous = next;
            }
        }
    }
    #[test]
    fn branches_and_literals_are_not_guessed() {
        let raw = "{#if false}No{:else if true}Yes{:else}Never{/if}";
        assert_eq!(render_for_codex_tui(raw), "Yes");
        let raw = "{#if unknown}First{:else if true}Second{:else}Never{/if}";
        let out = render_for_codex_tui(raw);
        assert!(
            out.contains("Unknown condition") && out.contains("First") && out.contains("Second")
        );
        assert!(!out.contains("Never"));
        let locals = vec![];
        assert_eq!(eval("1 === 1.0", &locals, 0), Value::Bool(true));
        assert!(matches!(eval("1 - 2 - 3", &locals, 0), Value::Unknown(_)));
        assert!(matches!(eval("1 == '1'", &locals, 0), Value::Unknown(_)));
    }

    #[test]
    fn nested_layout_does_not_normalize_protected_code() {
        let code = "```text\n    | A | B |\n    |---|---|\n    | 1 | 2 |\n```\n";
        let raw = format!("<box>\n{code}<badge>Ready</badge></box> end");
        let out = render_for_codex_tui(&raw);
        assert!(
            out.contains(code) && out.contains("Ready") && out.ends_with(" end"),
            "{out:?}"
        );
        for (i, _) in raw.char_indices() {
            assert!(out.starts_with(&render_stream_prefix(&raw[..i])), "{i}");
        }
    }
    #[test]
    fn corrective_semantics_and_prefixes() {
        let cases = [
            (
                "ordinary $5 and <bold>later</bold>",
                "ordinary $5 and **later**",
            ),
            ("$5$ and <bold>later</bold>", "$5$ and **later**"),
            (
                "$2 + {x.y}$ and <bold>later</bold>",
                "$2 + {x.y}$ and **later**",
            ),
            ("<col>Column</col> prose", "\nColumn\n prose"),
            ("Vec<text> value </text>", "Vec<text> value </text>"),
            ("normal prose <bold>later</bold>", "normal prose **later**"),
            (
                "<input type=\"text\" value=\"plain\"> following prose",
                "<input type=\"text\" value=\"plain\"> following prose",
            ),
            (
                "<math value={String.raw`\\frac{1}{2}`} />",
                "$\\frac{1}{2}$",
            ),
            ("{#if !false === 0}WRONG{:else}RIGHT{/if}", "RIGHT"),
            ("plain\x1b]0;test\x07", "plain]0;test"),
            ("<escape>\x1b]0;test\x07</escape>", "]0;test"),
        ];
        for (raw, expected) in cases {
            assert_eq!(render_for_codex_tui(raw), expected, "{raw:?}");
            assert_eq!(render_stream_prefix(raw), expected, "{raw:?}");
            let mut previous = String::new();
            for i in raw
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(raw.len()))
            {
                let next = render_stream_prefix(&raw[..i]);
                assert!(
                    next.starts_with(&previous) && expected.starts_with(&next),
                    "{raw:?} at {i}"
                );
                previous = next;
            }
        }
        let raw = "<box>\n\n    <bold>literal</bold>\n    <text>also literal</text>\n</box>";
        let out = render_for_codex_tui(raw);
        assert!(
            out.contains("    <bold>literal</bold>\n    <text>also literal</text>"),
            "{out:?}"
        );
        for (i, _) in raw.char_indices() {
            assert!(out.starts_with(&render_stream_prefix(&raw[..i])));
        }
        let locals = vec![];
        for raw in ["[1,,3]", "{x:1,x:2}", "01", "+1", "1.", "String.raw`a${x}`"] {
            assert!(
                matches!(eval(raw, &locals, 0), Value::Unknown(_)),
                "{raw:?}"
            );
        }
        assert!(!local_ident("a-b"));
        assert_eq!(
            eval("[1,2,]", &locals, 0),
            Value::Array(vec![Value::Number("1".into()), Value::Number("2".into())])
        );
        assert_eq!(
            render_for_codex_tui("<bold>unfinished\x1b\x07"),
            "<bold>unfinished"
        );
    }
    #[test]
    fn literal_iteration_and_numeric_labels_are_projected() {
        let input = r#"{#each [{name:"A",n:67830},{name:"B",n:1250}] as item, i}<row><text>{i}: {item.name}</text><badge>{item.n.toLocaleString()}</badge></row>{/each}"#;
        let rendered = render_for_codex_tui(input);
        for value in ["0: A", "67,830", "1: B", "1,250"] {
            assert!(rendered.contains(value), "{rendered}");
        }
        assert!(!rendered.contains("Unavailable"), "{rendered}");
        for (i, _) in input.char_indices() {
            assert!(
                rendered.starts_with(&render_stream_prefix(&input[..i])),
                "{i}: {rendered}"
            );
        }
        assert_eq!(
            render_for_codex_tui("{#each [] as n}{n}{:else}Empty{/each}"),
            "Empty"
        );
        assert_eq!(
            render_for_codex_tui("{#each [1,2] as n}{#each [3,4] as k}{n}{k} {/each}{/each}"),
            "13 14 23 24 "
        );
    }

    #[test]
    fn literal_expansion_budget_applies_to_shared_values_and_aliases() {
        let input = format!(
            "{{@body const payload = \"{}\"}}{{#each [{}] as i}}{{payload}}{{/each}}",
            "x".repeat(16_384),
            vec!["1"; 256].join(","),
        );
        let rendered = render_for_codex_tui(&input);
        assert!(
            rendered.len() <= 1024 * 1024 + input.len(),
            "{}",
            rendered.len()
        );
        assert!(
            rendered.contains("Unavailable: payload")
                || rendered.contains("Remaining iteration values")
        );
        assert_eq!(render_stream_prefix(&input), rendered);
        let literal = "y".repeat(100_000);
        let aliased = format!(
            "{{@body const x = \"{literal}\"}}{{@body const a = [x,x,x,x,x,x,x,x,x,x,x,x]}}{{a}}"
        );
        let rendered = render_for_codex_tui(&aliased);
        assert!(rendered.len() < 1024 * 1024 + aliased.len());
        assert!(rendered.contains("Unavailable"));
        assert_eq!(render_stream_prefix(&aliased), rendered);
    }

    #[test]
    fn static_values() {
        assert_eq!(render_for_codex_tui("{@body const x = {n: 2}}{x.n}"), "2");
        assert_eq!(render_for_codex_tui("{#if true}yes{:else}no{/if}"), "yes");
        let v = render_for_codex_tui("{#if ready}yes{:else}no{/if}");
        assert!(v.contains("Unknown") && v.contains("yes") && v.contains("no"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_template_placeholders_and_holds_incomplete_markup() {
        let raw = "Hello 한국어 <list connector=\"solid\">{#each items as item}<list-item>{item.label}</list-item><list-item>Visible</list-item>{/each}</list> *{Object.values(checked).length}* {p.n} done";
        let rendered = render_for_codex_tui(raw);
        assert!(rendered.contains("- Visible"));
        assert!(rendered.contains("Hello 한국어"));
        assert!(rendered.contains("[Unavailable: item.label]"));
        assert!(rendered.contains("[Unavailable: p.n]"));
        assert!(rendered.contains("[Unavailable: Object.values(checked).length]"));
        assert!(!rendered.contains("<list"));
        assert!(!rendered.contains("{#each"));
        for (i, _) in raw.char_indices() {
            assert!(
                rendered.starts_with(&render_stream_prefix(&raw[..i])),
                "prefix at {i}"
            );
        }
        assert_eq!(
            render_for_codex_tui("`{item.label}` {name}\n```js\n{p.n}\n```"),
            "`{item.label}` {name}\n```js\n{p.n}\n```"
        );
    }

    #[test]
    fn renders_row_badge_text_link_and_grid_for_codex_tui() {
        let input = r#"## Codex 저장소 확인 결과

<row align="center" gap={2}>
  <badge color="success">정상</badge>
  <text color="secondary" size="sm">2026-11-25 실제 Git 조회 기준</text>
</row>

GitHub의 <Link url="https://github.com/humtr/codex" title="humtr/codex"/> 저장소를 확인했습니다.

<grid columns={2} gap={3}>
  <grid-item>
    <caption>브랜치</caption>
    <text>`main`</text>
  </grid-item>
  <grid-item>
    <caption>HEAD</caption>
    <text>`74bc360b`</text>
  </grid-item>
</grid>"#;

        let rendered = render_for_codex_tui(input);
        assert!(rendered.contains("**[✓ 정상]** · *2026-11-25 실제 Git 조회 기준*"));
        assert!(rendered.contains("[humtr/codex](https://github.com/humtr/codex)"));
        assert!(rendered.contains("| 항목 | 내용 |"));
        assert!(rendered.contains("| 브랜치 | `main` |"));
        assert!(rendered.contains("| HEAD | `74bc360b` |"));
        assert!(!rendered.contains("<row"));
        assert!(!rendered.contains("<badge"));
        assert!(!rendered.contains("<Link"));
        assert!(!rendered.contains("<grid"));
    }

    #[test]
    fn renders_svg_box_divider_and_strips_interactive_dil_directives() {
        let input = r#"{@body const [idx, setIdx] = DIL.useState(0)}
<box title="아키텍처">
<svg viewBox="0 0 340 200">
  <rect x="0" y="0" width="100" height="40"/>
  <text x="50" y="20">AppHost</text>
  <text x="50" y="60">Turn Assembly</text>
</svg>
<divider/>
<slider min={0} max={3} value={idx}/>
<button onClick={() => setIdx(1)}>다음</button>
<checkbox checked={true}>검증 완료</checkbox>
</box>Done<MemoryCite source="x"/>!"#;

        let rendered = render_for_codex_tui(input);
        assert!(rendered.contains("**아키텍처**"));
        assert!(rendered.contains("> **[Diagram]** AppHost · Turn Assembly"));
        assert!(rendered.contains("---"));
        assert!(rendered.contains("- [x] 검증 완료"));
        assert!(rendered.contains("Done[Memory reference unavailable]!"));
        assert!(!rendered.contains("{@body"));
        assert!(!rendered.contains("<svg"));
        assert!(!rendered.contains("<slider"));
        assert!(!rendered.contains("<button"));
        assert!(!rendered.contains("<MemoryCite"));
    }

    #[test]
    fn preserves_code_blocks_inline_code_generics_and_plain_whitespace_verbatim() {
        let plain = "  Preserved spaces\n다음 줄 OK  ";
        assert_eq!(render_for_codex_tui(plain), plain);

        let code = concat!(
            "Use `<row><badge>x</badge></row>` and `Vec<String>`.\n",
            "```tsx\n",
            "<row align=\"center\">\n",
            "  <badge color=\"success\">literal</badge>\n",
            "</row>\n",
            "```\n",
            "x < 5 and <custom-widget>kept</custom-widget>"
        );
        assert_eq!(render_for_codex_tui(code), code);
    }
}

#[cfg(test)]
mod display_frame_tests {
    use super::*;

    fn assert_scalar_prefixes(raw: &str, rendered: &str) {
        let mut previous = String::new();
        for i in raw
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(raw.len()))
        {
            let next = render_stream_prefix(&raw[..i]);
            assert!(
                next.starts_with(&previous) && rendered.starts_with(&next),
                "{raw:?} at {i}: {previous:?} -> {next:?}, full={rendered:?}"
            );
            previous = next;
        }
    }

    fn assert_no_display_tags(rendered: &str) {
        for tag in ["<box>", "<card>", "</card>", "</box>"] {
            assert!(!rendered.contains(tag), "{tag} leaked in {rendered:?}");
        }
    }

    #[test]
    fn indented_nested_card_reproducer_is_monotonic() {
        let raw =
            "<box>\n    <card>\n      <text>Metric 17</text>\n    </card>\n</box>\nAfter report.";
        let rendered = render_for_codex_tui(raw);
        assert!(rendered.contains("Metric 17"), "{rendered:?}");
        assert!(rendered.contains("After report."), "{rendered:?}");
        assert_no_display_tags(&rendered);
        assert_eq!(render_stream_prefix(raw), rendered);
        assert_scalar_prefixes(raw, &rendered);
    }

    #[test]
    fn frame_margins_cover_root_inline_and_deeper_layout() {
        for indent in [0, 2, 4] {
            let padding = " ".repeat(indent);
            let inner = " ".repeat(indent + 2);
            let raw = format!(
                "<box>\n{padding}<card>\n{inner}<text>Metric {indent}</text>\n{padding}</card>\n</box>"
            );
            let rendered = render_for_codex_tui(&raw);
            assert!(
                rendered.contains(&format!("Metric {indent}")),
                "{rendered:?}"
            );
            assert_no_display_tags(&rendered);
            assert_scalar_prefixes(&raw, &rendered);
        }

        for nested_indent in [6, 8] {
            let nested = " ".repeat(nested_indent);
            let child = " ".repeat(nested_indent + 2);
            let raw = format!(
                "<box>\n    <card>\n{nested}<box>\n{child}<text>Depth {nested_indent}</text>\n{nested}</box>\n    </card>\n</box>"
            );
            let rendered = render_for_codex_tui(&raw);
            assert!(
                rendered.contains(&format!("Depth {nested_indent}")),
                "{rendered:?}"
            );
            assert_no_display_tags(&rendered);
            assert_scalar_prefixes(&raw, &rendered);
        }

        let inline = "  intro <box>inline\n</box>\nAfter report.";
        let rendered = render_for_codex_tui(inline);
        assert!(rendered.contains("inline") && rendered.contains("After report."));
        assert!(!rendered.contains("<box>") && !rendered.contains("</box>"));
        assert_scalar_prefixes(inline, &rendered);
    }

    #[test]
    fn nested_each_and_if_branches_use_the_frame_matcher() {
        let raw = concat!(
            "<box>\n",
            "    {#each [1] as n}\n",
            "      {#if n === 1}\n",
            "        <text>Selected 한국어</text>\n",
            "      {:else if n === 2}\n",
            "        <text>Second</text>\n",
            "      {:else}\n",
            "        <text>Other</text>\n",
            "      {/if}\n",
            "    {:else}\n",
            "      <text>Empty</text>\n",
            "    {/each}\n",
            "</box>\nAfter report."
        );
        let rendered = render_for_codex_tui(raw);
        assert!(rendered.contains("Selected 한국어"), "{rendered:?}");
        assert!(!rendered.contains("Second") && !rendered.contains("Other"));
        assert!(rendered.contains("After report."), "{rendered:?}");
        assert_no_display_tags(&rendered);
        assert!(!rendered.contains("{/if}") && !rendered.contains("{/each}"));
        assert_scalar_prefixes(raw, &rendered);
    }

    #[test]
    fn protected_indented_and_fenced_closers_stay_literal() {
        let fenced = concat!(
            "<card>\n\n",
            "    ```html\n",
            "    </card>\n",
            "    ```\n",
            "    <text>Still visible</text>\n",
            "</card>"
        );
        let rendered = render_for_codex_tui(fenced);
        assert!(rendered.contains("    </card>"), "{rendered:?}");
        assert!(rendered.contains("Still visible"), "{rendered:?}");

        let indented = "<card>\n\n    <text>literal</text>\n    </card>\n\t</card>\n</card>";
        let rendered = render_for_codex_tui(indented);
        assert!(
            rendered.contains("    <text>literal</text>"),
            "{rendered:?}"
        );
        assert!(rendered.contains("    </card>"), "{rendered:?}");
        assert!(rendered.contains("\t</card>"), "{rendered:?}");
        assert!(!rendered.contains("<card>"), "{rendered:?}");

        // Mixed space+tab indented code and blank-separated indented ~~~ stay literal code.
        let mixed = "<card>\n\n  \t<text>mixed</text>\n    ~~~\n</card>\n<text>After</text>";
        let rendered = render_for_codex_tui(mixed);
        assert!(rendered.contains("  \t<text>mixed</text>"), "{rendered:?}");
        assert!(rendered.contains("    ~~~"), "{rendered:?}");
        assert!(rendered.contains("After"), "{rendered:?}");
        assert!(!rendered.contains("<text>After"), "{rendered:?}");

        let root_code = "    <card>\n    </card>\n    {/each}\n    {:else if ready}\n";
        assert_eq!(render_for_codex_tui(root_code), root_code);
    }

    #[test]
    fn inline_comments_and_raw_bodies_do_not_close_the_parent_frame() {
        let inline = "<box>`</box>`<!-- </box> --><text>After comment</text></box>";
        let rendered = render_for_codex_tui(inline);
        assert!(rendered.contains("`</box>`"), "{rendered:?}");
        assert!(rendered.contains("After comment"), "{rendered:?}");
        assert!(!rendered.contains("<text>"), "{rendered:?}");

        for tag in ["escape", "AppBlock", "CodeBlock", "WritingBlock"] {
            let raw = format!("<box><{tag}></box></{tag}><text>After raw</text></box>");
            let rendered = render_for_codex_tui(&raw);
            assert!(rendered.contains("After raw"), "{tag}: {rendered:?}");
            assert!(!rendered.contains("<text>"), "{tag}: {rendered:?}");
        }
    }

    #[test]
    fn root_directives_preserve_literal_braces_and_streaming_tables_and_inline_parent_edge() {
        let literal_braces = "{#if true}\nKeep {placeholder} literal.\n{/if}";
        assert_eq!(
            render_for_codex_tui(literal_braces).trim(),
            "Keep {placeholder} literal."
        );

        let table_in_if = "{#if true}\n  | H {/if} |\n  |---|\n{/if}";
        let settled = render_for_codex_tui(table_in_if);
        let mut prev = String::new();
        for (i, _) in table_in_if.char_indices() {
            let cur = render_stream_prefix(&table_in_if[..i]);
            assert!(
                cur.starts_with(&prev),
                "retracted at byte {i}: {prev:?} -> {cur:?}"
            );
            assert!(
                settled.starts_with(&cur),
                "not prefix of settled at byte {i}: {cur:?} vs {settled:?}"
            );
            prev = cur;
        }

        let parent_edge = "<box>\n    <card>\n  Lead <bold>hi\n    </bold>\n    </card>\n</box>";
        let rendered = render_for_codex_tui(parent_edge);
        assert!(rendered.contains("**hi**"), "{rendered:?}");
        assert!(!rendered.contains("</bold>"), "{rendered:?}");
        assert!(!rendered.contains("</card>"), "{rendered:?}");
    }
}
