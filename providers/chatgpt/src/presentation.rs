//! Source-aware, static presentation projection. No executable UI or JS runtime.
#[path = "presentation/render.rs"]
mod render;

use std::{borrow::Cow, collections::HashMap, ops::Range};

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Text(String),
    Layout(u8),
    Interpolated(String),
    Verbatim(String, bool),
    Element {
        name: String,
        attrs: Vec<(String, Value)>,
        children: Vec<Node>,
        block: bool,
    },
}

impl Node {
    fn protected_block(&self) -> bool {
        match self {
            Self::Verbatim(_, block) | Self::Element { block, .. } => *block,
            _ => false,
        }
    }
}

fn append_nodes(out: &mut Vec<Node>, nodes: Vec<Node>) {
    for node in nodes {
        match (out.last_mut(), node) {
            (Some(Node::Text(prev)), Node::Text(next)) => prev.push_str(&next),
            (Some(Node::Layout(prev)), Node::Layout(next)) => *prev = (*prev + next).min(2),
            (_, node) => out.push(node),
        }
    }
}

type Locals = Vec<(String, Value)>;

fn safe_character(c: &char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\t')
}

pub fn render_for_codex_tui(input: &str) -> String {
    project(input, false)
}

pub fn render_stream_prefix(input: &str) -> String {
    project(input, true)
}

fn project(input: &str, streaming: bool) -> String {
    let input = if input.chars().all(|ch| safe_character(&ch)) {
        Cow::Borrowed(input)
    } else {
        Cow::Owned(input.chars().filter(safe_character).collect::<String>())
    };
    let mut parser = Parser::new(&input, streaming);
    let mut out = String::with_capacity(input.len().min(MAX_EXPANSION_BYTES));
    let mut checkpoint = (0, 0);
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parser.project_into(&mut out, &mut checkpoint);
    }));
    if parsed.is_err() {
        out.truncate(checkpoint.1);
        if !streaming {
            // Recover from the same source boundary using the same parser, with
            // evaluation and element formatting disabled.
            let mut recovery = Parser::new(&input, false);
            recovery.pos = checkpoint.0;
            recovery.recovering = true;
            recovery.locals = parser.locals;
            let recovered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recovery.project_into(&mut out, &mut checkpoint);
            }));
            if recovered.is_err() {
                out.truncate(checkpoint.1);
            }
        }
    }
    out
}

// Once clipped, the caller stops appending, even if a partial scalar leaves room.
fn append_bounded(out: &mut String, text: &str) -> bool {
    if out.len() + text.len() <= MAX_EXPANSION_BYTES
        && text
            .bytes()
            .all(|b| matches!(b, b'\n' | b'\t' | b' '..=b'~'))
    {
        out.push_str(text);
        return out.len() < MAX_EXPANSION_BYTES;
    }
    for ch in text.chars().filter(safe_character) {
        if out.len() + ch.len_utf8() > MAX_EXPANSION_BYTES {
            return false;
        }
        out.push(ch);
    }
    out.len() < MAX_EXPANSION_BYTES
}

const OPAQUE_ELEMENTS: &[&str] = &["escape", "AppBlock", "CodeBlock", "WritingBlock"];
const VOID_ELEMENTS: &[&str] = &["divider", "spacer", "icon", "slider"];

#[rustfmt::skip]
const ELEMENTS: &[&str] = &[
    "svg", "grid", "grid-item", "row", "col", "card", "box", "flow", "flow-item",
    "badge", "title", "caption", "text", "label", "Link", "MemoryCite", "FileCite", "Cite",
    "list", "list-item", "table", "table-section", "table-row", "table-cell", "Chart",
    "button", "checkbox", "segmented-control", "radio-group", "radio", "select", "input",
    "textarea", "form", "date-picker", "popover", "popover-trigger", "popover-content",
    "carousel", "carousel-item", "carousel-media-item", "pressable", "math", "blockquote",
    "bold", "italic", "underline", "strikethrough", "code", "AsyncImage", "AsyncImageGroup",
    "AsyncVideo", "MapWidgetV2", "Entity", "FileNavList", "FollowUp", "favicon",
];

fn display_tag(name: &str, context: Context) -> bool {
    ELEMENTS.contains(&name)
        || OPAQUE_ELEMENTS.contains(&name)
        || VOID_ELEMENTS.contains(&name)
        || context == Context::Svg && svg_tag(name)
}

fn suppressed_element(name: &str) -> bool {
    matches!(
        name,
        "MemoryCite" | "FileCite" | "Cite" | "FollowUp" | "favicon" | "spacer"
    )
}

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
    delimiter_end(s, Delimiter::Group, |_| false).ok()
}

#[derive(Clone, Copy)]
enum Delimiter<'a> {
    Group,
    BranchHeader,
    InactiveExpression,
    Tag(Option<&'a str>),
    Opaque(&'a str),
}

enum DelimiterError {
    Incomplete(usize),
    Malformed(usize),
}

fn delimiter_end(
    s: &str,
    delimiter: Delimiter<'_>,
    mut stop: impl FnMut(usize) -> bool,
) -> Result<usize, DelimiterError> {
    let tag = matches!(delimiter, Delimiter::Tag(_));
    let opaque = matches!(delimiter, Delimiter::Opaque(_));
    let branch = matches!(delimiter, Delimiter::BranchHeader);
    let inactive = matches!(delimiter, Delimiter::InactiveExpression);
    let mut stack = Vec::new();
    // The outer brace can end a branch header even with an unclosed group inside.
    let mut braces = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut valid = true;
    let mut ternaries = 0usize;
    for (i, c) in s.char_indices() {
        if let Delimiter::Opaque(close) = delimiter {
            if s[i..].starts_with(close) {
                return Ok(i + close.len());
            }
        }
        if stop(i) {
            return Err(DelimiterError::Incomplete(i));
        }
        if opaque {
            continue;
        }
        let top = stack.is_empty();
        if let Some(q) = quote {
            if c == q && !escaped {
                quote = None;
            }
            escaped = c == '\\' && !escaped;
            continue;
        }
        match c {
            '?' if inactive && top => {
                // Optional chaining and nullish coalescing do not own a colon.
                if !s[i + 1..].starts_with(['?', '.']) && !s[..i].ends_with('?') {
                    ternaries += 1;
                }
            }
            ':' if inactive && top && ternaries > 0 => ternaries -= 1,
            ':' | ',' | '}' | ']' | ')' if inactive && top => {
                return if valid && ternaries == 0 {
                    Ok(i)
                } else {
                    Err(DelimiterError::Malformed(i))
                };
            }
            '<' if i > 0 && tag && top => valid = false,
            '>' if tag && top => {
                return if valid {
                    Ok(i + 1)
                } else {
                    Err(DelimiterError::Malformed(i + 1))
                };
            }
            '\'' | '"' | '`' if !tag || !top || c != '`' => quote = Some(c),
            '{' => {
                braces += 1;
                stack.push('}');
            }
            '[' | '(' if !tag || !top => stack.push(if c == '[' { ']' } else { ')' }),
            '}' | ']' | ')' if !tag || !top => {
                valid &= stack.pop() == Some(c);
                let complete = if branch {
                    braces -= usize::from(c == '}');
                    braces == 0
                } else {
                    stack.is_empty() && !tag && !inactive
                };
                if complete {
                    return if valid && stack.is_empty() {
                        Ok(i + 1)
                    } else {
                        Err(DelimiterError::Malformed(i + 1))
                    };
                }
            }
            _ => {}
        }
    }
    if inactive && valid && stack.is_empty() && quote.is_none() && ternaries == 0 {
        Ok(s.len())
    } else {
        Err(DelimiterError::Incomplete(s.len()))
    }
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

// Charge cloned local payloads before allocating them. A small expression
// can otherwise expand a large literal repeatedly (or exponentially through
// aliases). Unsupported and over-budget references evaluate to empty display text.
fn payload_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 5,
        Value::Number(s) | Value::String(s) => s.len(),
        Value::Unknown => 0,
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

const MAX_EXPANSION_BYTES: usize = 1024 * 1024;

#[cfg(test)]
fn eval(s: &str, locals: &Locals, depth: usize) -> Value {
    eval_bounded(s, locals, depth, &mut { MAX_EXPANSION_BYTES })
}

fn eval_bounded(s: &str, locals: &Locals, depth: usize, budget: &mut usize) -> Value {
    if s.len() > MAX_EXPANSION_BYTES {
        return Value::Unknown;
    }
    let mut parser = Expression {
        rest: s,
        locals,
        budget,
    };
    let result = parser.parse(0, depth);
    result
        .filter(|_| parser.rest.trim().is_empty())
        .unwrap_or(Value::Unknown)
}

const BINARY: &[(&str, u8)] = &[
    ("===", 3),
    ("!==", 3),
    ("<=", 4),
    (">=", 4),
    ("||", 1),
    ("&&", 2),
    ("<", 4),
    (">", 4),
    ("+", 5),
    ("-", 5),
    ("*", 6),
    ("/", 6),
];

// The lexer consumes each atom once. Operators are matched longest first;
// recursive descent is bounded even for unary, ternary and template nesting.
struct Expression<'a, 'b> {
    rest: &'a str,
    locals: &'b Locals,
    budget: &'b mut usize,
}

impl<'a, 'b> Expression<'a, 'b> {
    fn eat(&mut self, token: &str) -> bool {
        if let Some(rest) = self.rest.trim_start().strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> Option<&'a str> {
        let s = self.rest.trim_start();
        let n = local_name_len(s);
        let name = &s[..n];
        local_ident(name).then(|| {
            self.rest = &s[n..];
            name
        })
    }

    fn string(&mut self) -> Option<String> {
        let s = self.rest.trim_start();
        let (n, value) = quoted(s)?;
        self.rest = &s[n..];
        Some(value)
    }

    fn digits(&mut self) -> &'a str {
        let n = self.rest.bytes().take_while(u8::is_ascii_digit).count();
        let digits = &self.rest[..n];
        self.rest = &self.rest[n..];
        digits
    }

    fn number(&mut self, negative: bool) -> Option<Value> {
        self.rest = self.rest.trim_start();
        let s = self.rest;
        let integer = self.digits();
        if integer.is_empty() || (integer.len() > 1 && integer.starts_with('0')) {
            return None;
        }
        if self.rest.starts_with('.') && self.rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        {
            self.rest = &self.rest[1..];
            self.digits();
        }
        if self.rest.starts_with(['e', 'E']) {
            self.rest = &self.rest[1..];
            if self.rest.starts_with(['+', '-']) {
                self.rest = &self.rest[1..];
            }
            if self.digits().is_empty() {
                return None;
            }
        }
        let raw = &s[..s.len() - self.rest.len()];
        raw.parse::<f64>().is_ok_and(f64::is_finite).then(|| {
            Value::Number(if negative {
                format!("-{raw}")
            } else {
                raw.into()
            })
        })
    }

    fn parse(&mut self, min: u8, depth: usize) -> Option<Value> {
        if depth >= 128 {
            return None;
        }
        let mut left = self.unary(depth)?;
        while let Some(&(op, precedence)) = BINARY
            .iter()
            .find(|&&(op, _)| self.rest.trim_start().starts_with(op))
        {
            if precedence < min {
                break;
            }
            self.eat(op);
            let right = self.parse(precedence + 1, depth + 1)?;
            left = self.binary(op, left, right);
        }
        if min == 0 && self.eat("?") {
            let yes = self.branch(depth + 1, left == Value::Bool(true))?;
            self.eat(":").then_some(())?;
            let no = self.branch(depth + 1, left == Value::Bool(false))?;
            left = if left == Value::Bool(true) { yes } else { no };
        }
        Some(left)
    }

    fn branch(&mut self, depth: usize, selected: bool) -> Option<Value> {
        if selected {
            return self.parse(0, depth);
        }
        // An inactive branch has to end at the correct token, but has no
        // expression semantics or expansion cost.
        let n = delimiter_end(self.rest, Delimiter::InactiveExpression, |_| false).ok()?;
        if self.rest[..n].trim().is_empty() {
            return None;
        }
        self.rest = &self.rest[n..];
        Some(Value::Unknown)
    }

    fn unary(&mut self, depth: usize) -> Option<Value> {
        if depth >= 128 {
            return None;
        }
        if self.eat("!") {
            return Some(match self.unary(depth + 1)? {
                Value::Bool(value) => Value::Bool(!value),
                _ => Value::Unknown,
            });
        }
        let negative = self.eat("-");
        if negative
            && !self
                .rest
                .trim_start()
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
        {
            // Negation of a parenthesized or local numeric value.
            return Some(match self.unary(depth + 1)? {
                Value::Number(n) => Value::Number(
                    n.strip_prefix('-')
                        .map_or_else(|| format!("-{n}"), str::to_owned),
                ),
                _ => Value::Unknown,
            });
        }

        use std::borrow::Cow;
        let mut value = if negative {
            Cow::Owned(self.number(true)?)
        } else {
            self.atom(depth)?
        };
        loop {
            if self.eat(".") {
                let name = self.word()?;
                value = if self.eat("(") {
                    let args = self.sequence(")", |p| p.parse(0, depth + 1))?;
                    Cow::Owned(self.generated(format_number(&value, name, &args)))
                } else {
                    match value {
                        Cow::Borrowed(field) => match field {
                            Value::Array(items) if name == "length" => {
                                Cow::Owned(Value::Number(items.len().to_string()))
                            }
                            Value::Object(fields) => fields
                                .iter()
                                .find(|(key, _)| key == name)
                                .map_or(Cow::Owned(Value::Unknown), |(_, v)| Cow::Borrowed(v)),
                            _ => Cow::Owned(Value::Unknown),
                        },
                        Cow::Owned(Value::Array(items)) if name == "length" => {
                            Cow::Owned(Value::Number(items.len().to_string()))
                        }
                        Cow::Owned(Value::Object(fields)) => Cow::Owned(
                            fields
                                .into_iter()
                                .find(|(key, _)| key == name)
                                .map_or(Value::Unknown, |(_, v)| v),
                        ),
                        _ => Cow::Owned(Value::Unknown),
                    }
                };
            } else if self.eat("[") {
                self.rest = self.rest.trim_start();
                let index = self.digits().parse::<usize>().ok();
                self.eat("]").then_some(())?;
                value = match (value, index) {
                    (Cow::Borrowed(Value::Array(items)), Some(i)) => items
                        .get(i)
                        .map_or(Cow::Owned(Value::Unknown), Cow::Borrowed),
                    (Cow::Owned(Value::Array(items)), Some(i)) => {
                        Cow::Owned(items.into_iter().nth(i).unwrap_or(Value::Unknown))
                    }
                    _ => Cow::Owned(Value::Unknown),
                };
            } else {
                break;
            }
        }
        Some(match value {
            Cow::Owned(v) => v,
            Cow::Borrowed(v) if charge(self.budget, payload_bytes(v)) => v.clone(),
            _ => Value::Unknown,
        })
    }

    fn atom(&mut self, depth: usize) -> Option<Cow<'b, Value>> {
        use std::borrow::Cow;
        let value = if self.eat("(") {
            let value = self.parse(0, depth + 1)?;
            self.eat(")").then_some(value)?
        } else if self.eat("[") {
            Value::Array(self.sequence("]", |p| p.parse(0, depth + 1))?)
        } else if self.eat("{") {
            let fields = self.sequence("}", |p| {
                let key = p.string().or_else(|| p.word().map(str::to_owned))?;
                p.eat(":").then_some(())?;
                Some((key, p.parse(0, depth + 1)?))
            })?;
            let mut keys = std::collections::HashSet::new();
            if !fields.iter().all(|(key, _)| keys.insert(key)) {
                return None;
            }
            Value::Object(fields)
        } else if self.eat("`") {
            self.template(depth)?
        } else if let Some(text) = self.string() {
            Value::String(text)
        } else if let Some(name) = self.word() {
            match name {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                "null" => Value::Null,
                "Math" if self.eat(".") => {
                    let method = self.word()?;
                    self.eat("(").then_some(())?;
                    let args = self.sequence(")", |p| p.parse(0, depth + 1))?;
                    self.generated(math(method, &args))
                }
                "String" if self.eat(".") && self.word() == Some("raw") && self.eat("`") => {
                    let (raw, rest) = self.rest.split_once('`')?;
                    self.rest = rest;
                    if raw.contains("${") {
                        Value::Unknown
                    } else {
                        Value::String(raw.into())
                    }
                }
                _ => {
                    return Some(
                        self.locals
                            .iter()
                            .rev()
                            .find(|(key, _)| key == name)
                            .map_or(Cow::Owned(Value::Unknown), |(_, v)| Cow::Borrowed(v)),
                    )
                }
            }
        } else {
            self.number(false)?
        };
        Some(Cow::Owned(value))
    }

    fn sequence<T>(
        &mut self,
        end: &str,
        mut item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        let mut result = Vec::new();
        while !self.eat(end) {
            result.push(item(self)?);
            if !self.eat(",") {
                self.eat(end).then_some(())?;
                break;
            }
        }
        Some(result)
    }

    fn template(&mut self, depth: usize) -> Option<Value> {
        let mut out = String::new();
        let mut known = true;
        while !self.rest.starts_with('`') {
            if let Some(rest) = self.rest.strip_prefix("${") {
                self.rest = rest;
                let value = self.parse(0, depth + 1)?;
                self.eat("}").then_some(())?;
                known &= value != Value::Unknown;
                if known {
                    out.push_str(&value_text(value));
                }
            } else {
                let ch = self.rest.chars().next()?;
                self.rest = &self.rest[ch.len_utf8()..];
                if ch == '\\' {
                    let escaped = self.rest.chars().next()?;
                    self.rest = &self.rest[escaped.len_utf8()..];
                    out.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                } else {
                    out.push(ch);
                }
            }
            if out.len() > *self.budget {
                known = false;
            }
        }
        self.rest = &self.rest[1..];
        Some(if known && charge(self.budget, out.len()) {
            Value::String(out)
        } else {
            Value::Unknown
        })
    }

    fn generated(&mut self, value: Value) -> Value {
        if charge(self.budget, payload_bytes(&value)) {
            value
        } else {
            Value::Unknown
        }
    }

    fn binary(&mut self, op: &str, a: Value, b: Value) -> Value {
        use Value::{Array, Bool, Number, Object, String, Unknown};
        if matches!(op, "||" | "&&") {
            return match (a, b) {
                (Bool(a), Bool(b)) => Bool(if op == "&&" { a && b } else { a || b }),
                _ => Unknown,
            };
        }
        if matches!(op, "===" | "!==") {
            if matches!(a, Unknown | Array(_) | Object(_))
                || matches!(b, Unknown | Array(_) | Object(_))
            {
                return Unknown;
            }
            let equal = if let (Number(a), Number(b)) = (&a, &b) {
                a.parse::<f64>().ok() == b.parse::<f64>().ok()
            } else {
                a == b
            };
            return Bool(equal == (op == "==="));
        }
        if op == "+" {
            match (a, b) {
                (String(mut a), String(b) | Number(b)) | (Number(mut a), String(b)) => {
                    if charge(self.budget, a.len() + b.len()) {
                        a.push_str(&b);
                        return String(a);
                    }
                    return Unknown;
                }
                (a, b) => return self.generated(arithmetic(op, &a, &b)),
            }
        }
        self.generated(arithmetic(op, &a, &b))
    }
}

fn charge(budget: &mut usize, bytes: usize) -> bool {
    if bytes > *budget {
        return false;
    }
    *budget -= bytes;
    true
}

fn numeric(value: &Value) -> Option<f64> {
    if let Value::Number(n) = value {
        n.parse().ok()
    } else {
        None
    }
}

fn finite_number(value: f64) -> Value {
    if value.is_finite() {
        Value::Number(value.to_string())
    } else {
        Value::Unknown
    }
}

fn arithmetic(op: &str, a: &Value, b: &Value) -> Value {
    let (Some(a), Some(b)) = (numeric(a), numeric(b)) else {
        return Value::Unknown;
    };
    match op {
        "<" => Value::Bool(a < b),
        "<=" => Value::Bool(a <= b),
        ">" => Value::Bool(a > b),
        ">=" => Value::Bool(a >= b),
        "+" => finite_number(a + b),
        "-" => finite_number(a - b),
        "*" => finite_number(a * b),
        "/" => finite_number(a / b),
        _ => Value::Unknown,
    }
}

fn math(method: &str, args: &[Value]) -> Value {
    let Some(values) = args.iter().map(numeric).collect::<Option<Vec<_>>>() else {
        return Value::Unknown;
    };
    finite_number(match (method, values.as_slice()) {
        ("round", [x]) => x.round(),
        ("floor", [x]) => x.floor(),
        ("ceil", [x]) => x.ceil(),
        ("abs", [x]) => x.abs(),
        ("min", [a, b]) => a.min(*b),
        ("max", [a, b]) => a.max(*b),
        _ => return Value::Unknown,
    })
}

fn format_number(value: &Value, method: &str, args: &[Value]) -> Value {
    let (Value::Number(raw), Some(number)) = (value, numeric(value)) else {
        return Value::Unknown;
    };
    match (method, args) {
        ("toFixed", [Value::Number(digits)]) => digits
            .parse::<usize>()
            .ok()
            .filter(|&n| n <= 6)
            .map_or(Value::Unknown, |digits| {
                Value::String(format!("{number:.digits$}"))
            }),
        ("toLocaleString", []) if number.abs() <= 9_007_199_254_740_991.0 => {
            let abs = raw.trim_start_matches('-');
            let (integer, fraction) = abs
                .split_once('.')
                .map_or((abs, ""), |(n, _)| (n, &abs[n.len()..]));
            if !integer.bytes().all(|b| b.is_ascii_digit()) {
                return Value::Unknown;
            }
            let mut out = String::from(if number < 0.0 { "-" } else { "" });
            for (i, digit) in integer.chars().enumerate() {
                if i > 0 && (integer.len() - i) % 3 == 0 {
                    out.push(',');
                }
                out.push(digit);
            }
            out.push_str(fraction);
            Value::String(out)
        }
        _ => Value::Unknown,
    }
}

fn value_text(v: Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::Number(v) | Value::String(v) => v,
        Value::Unknown => String::new(),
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
    delimiter_end(s, Delimiter::Tag(None), |_| false).ok()
}

const OPAQUE_MARKUP: &[(&str, &str)] = &[("<!--", "-->"), ("<![CDATA[", "]]>")];

fn opaque_markup(s: &str) -> Option<&'static str> {
    OPAQUE_MARKUP
        .iter()
        .find_map(|&(open, close)| s.starts_with(open).then_some(close))
}

fn tag_name_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        .count()
}

fn html_void(name: &str) -> bool {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    VOID.contains(&name)
}

fn svg_tag(name: &str) -> bool {
    #[rustfmt::skip]
    const SVG: &[&str] = &[
        "g", "rect", "circle", "ellipse", "line", "path", "polyline", "polygon", "tspan", "desc",
        "defs", "marker", "symbol", "use", "clipPath", "mask", "linearGradient", "radialGradient",
        "stop", "image",
    ];
    SVG.contains(&name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Prose,
    Element,
    Svg,
}

fn directive(s: &str) -> &str {
    s.strip_prefix('{')
        .unwrap_or("")
        .trim_start()
        .split(|c: char| c.is_whitespace() || matches!(c, '{' | '}'))
        .next()
        .unwrap_or("")
}

const DIRECTIVES: &[&str] = &["#if", "#each", "@body", "@module", "/if", "/each", ":else"];

fn display_name(s: &str) -> Option<&str> {
    let name = tag_name_len(s);
    let tail = &s[name..];
    (tail.is_empty() || tail.starts_with(|c: char| c.is_whitespace() || matches!(c, '/' | '>')))
        .then_some(&s[..name])
}

fn attribute(s: &str) -> Option<(&str, &str)> {
    let n = name_len(s);
    (n != 0).then(|| (&s[..n], s[n..].trim_start()))
}

fn attribute_value(s: &str) -> Option<(&str, &str)> {
    let end = match s.as_bytes().first()? {
        b'"' | b'\'' => quoted(s)?.0,
        b'{' => balanced(s)?,
        _ => s.find(char::is_whitespace).unwrap_or(s.len()),
    };
    Some((&s[..end], s[end..].trim_start()))
}

fn attrs(mut s: &str, locals: &Locals, budget: &mut usize) -> Option<Vec<(String, Value)>> {
    let mut result = Vec::new();
    while !s.is_empty() {
        let (key, rest) = attribute(s)?;
        s = rest;
        let value = if let Some(rest) = rest.strip_prefix('=') {
            let (raw, tail) = attribute_value(rest.trim_start())?;
            s = tail;
            match raw.as_bytes()[0] {
                b'"' | b'\'' => Value::String(quoted(raw)?.1),
                b'{' => eval_bounded(&raw[1..raw.len() - 1], locals, 0, budget),
                _ if !raw.contains(['<', '"', '\'']) => Value::String(raw.into()),
                _ => return None,
            }
        } else {
            Value::Bool(true)
        };
        result.push((key.into(), value));
    }
    Some(result)
}

fn chart_row(mut s: &str) -> Option<&str> {
    while let Some((key, rest)) = attribute(s.trim_start()) {
        s = rest;
        let Some(value) = rest.strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        if key == "content" {
            let object = value.strip_prefix('{')?.trim_start();
            let object = object.strip_prefix('{')?.trim_start();
            let (key, data) = object.split_once(':')?;
            matches!(key.trim(), "data" | "\"data\"" | "'data'").then_some(())?;
            let row = data.trim_start().strip_prefix('[')?.trim_start();
            return Some(&row[..balanced(row)?]);
        }
        let (raw, rest) = attribute_value(value)?;
        if !raw.starts_with(['{', '"', '\'']) && raw.contains(['{', '(', '`', '<']) {
            return None;
        }
        s = rest;
    }
    None
}

struct Frame<'a> {
    name: &'a str,
    margin: usize,
    context: Context,
    layout_indent: Option<usize>,
}

struct Parser<'a> {
    source: &'a str,
    pos: usize,
    streaming: bool,
    recovering: bool,
    frames: Vec<Frame<'a>>,
    // Frame indices paired with the largest margin through that entry.
    closers: HashMap<&'a str, Vec<(usize, usize)>>,
    line: Range<usize>,
    indent: usize,
    literal_closers: HashMap<&'a str, usize>,
    literal_ends: HashMap<usize, Option<usize>>,
    locals: Locals,
    repeat_budget: usize,
    repeat_bytes: usize,
    expansion_bytes: usize,
    recovery_bytes: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str, streaming: bool) -> Self {
        Self {
            source,
            streaming,
            pos: 0,
            recovering: false,
            frames: Vec::new(),
            closers: HashMap::new(),
            line: 0..0,
            indent: 0,
            literal_closers: HashMap::new(),
            literal_ends: HashMap::new(),
            locals: Vec::new(),
            repeat_budget: 256,
            repeat_bytes: MAX_EXPANSION_BYTES,
            expansion_bytes: MAX_EXPANSION_BYTES,
            recovery_bytes: source.len(),
        }
    }

    fn project_into(&mut self, out: &mut String, checkpoint: &mut (usize, usize)) {
        loop {
            *checkpoint = (self.pos, out.len());
            #[cfg(test)]
            if !self.recovering && self.rest().starts_with("<box audit-panic>") {
                panic!("injected presentation failure");
            }
            let Some(nodes) = self.next(0) else { break };
            for node in nodes {
                if !append_bounded(out, &render::render_node(&node)) {
                    return;
                }
            }
        }
    }

    fn rest(&self) -> &'a str {
        &self.source[self.pos..]
    }
    fn text(&mut self, n: usize) -> Vec<Node> {
        let text = &self.rest()[..n];
        self.pos += n;
        if self.frames.is_empty() {
            return vec![Node::Text(text.to_owned())];
        }
        let (text, newline) = text.strip_suffix('\n').map_or((text, false), |s| (s, true));
        let mut nodes = Vec::new();
        if !text.is_empty() {
            nodes.push(if !newline && text.bytes().all(|b| b == b' ') {
                Node::Layout(0)
            } else {
                Node::Text(text.to_owned())
            });
        }
        if newline {
            nodes.push(Node::Layout(1));
        }
        nodes
    }

    fn code(&mut self, len: usize) -> Vec<Node> {
        let source = self.rest()[..len].to_owned();
        self.pos += len;
        vec![Node::Verbatim(source, true)]
    }

    fn opener_margin(&mut self, pos: usize) -> usize {
        if !self.line.contains(&pos) {
            let start = self.source[..pos].rfind('\n').map_or(0, |i| i + 1);
            let line = self.source[start..].split('\n').next().unwrap_or("");
            let end = start + line.len();
            self.line = start..end;
            self.indent = line.len() - line.trim_start_matches(' ').len();
        }
        self.indent
    }

    fn enter_frame(&mut self, opener: usize, name: &'a str, context: Context) {
        let spaces = self.opener_margin(opener);
        let margin = if opener == self.line.start + spaces {
            spaces
        } else {
            spaces.max(self.margin())
        };
        let owners = self.closers.entry(name).or_default();
        let max_margin = owners.last().map_or(margin, |&(_, max)| max.max(margin));
        owners.push((self.frames.len(), max_margin));
        self.frames.push(Frame {
            name,
            margin,
            context,
            layout_indent: None,
        });
    }

    fn truncate_frames(&mut self, len: usize) {
        while self.frames.len() > len {
            let frame = self.frames.pop().unwrap();
            self.closers.get_mut(frame.name).unwrap().pop();
        }
    }

    fn margin(&self) -> usize {
        self.frames.last().map_or(0, |frame| frame.margin)
    }

    fn peek_frame_marker(&mut self, pos: usize, branch: bool) -> Option<(usize, usize, usize)> {
        let s = &self.source[pos..];
        let candidate = if self.line_start(pos) {
            s.trim_start_matches(' ')
        } else {
            s
        };
        let padding = s.len() - candidate.len();
        let at = pos + padding;
        if !candidate.starts_with(['<', '{']) || escaped_at(self.source, at) {
            return None;
        }
        let indent = self.opener_margin(at);
        let fits = |margin| indent <= margin || self.line.start + indent < at;
        if branch
            && fits(self.margin())
            && candidate.starts_with("{:else")
            && directive(candidate) == ":else"
        {
            let len = balanced(candidate).unwrap_or("{:else".len());
            return Some((self.frames.len() - 1, padding, len));
        }
        let (name, len) = if let Some(tail) = candidate.strip_prefix("</") {
            let n = tag_name_len(tail);
            tail[n..].strip_prefix('>')?;
            (&tail[..n], n + 3)
        } else {
            let close = ["{/if}", "{/each}"]
                .into_iter()
                .find(|close| candidate.starts_with(close))?;
            (close, close.len())
        };
        let owners = self.closers.get(name)?;
        fits(owners.last()?.1).then_some(())?;
        owners.iter().rev().find_map(|&(owner, _)| {
            fits(self.frames[owner].margin).then_some((owner, padding, len))
        })
    }

    fn next(&mut self, depth: usize) -> Option<Vec<Node>> {
        self.unit(depth).or_else(|| {
            let ch = self.rest().chars().next()?;
            let n = if self.frames.is_empty() && !self.recovering {
                self.rest().len()
            } else {
                ch.len_utf8()
            };
            (!self.streaming).then(|| self.text(n))
        })
    }

    fn display(
        &mut self,
        depth: usize,
        parse: impl FnOnce(&mut Self, &mut Vec<Node>) -> Option<Vec<Node>>,
    ) -> Option<Vec<Node>> {
        let (frames, locals) = (self.frames.len(), self.locals.len());
        let mut fallback = Vec::new();
        let parsed = parse(self, &mut fallback);
        if depth <= 128 || parsed.is_none() {
            self.truncate_frames(frames);
        }
        parsed.or_else(|| {
            self.locals.truncate(locals);
            if self.streaming {
                return None;
            }
            if fallback.is_empty() && self.source[..self.pos].ends_with("\n\n") {
                fallback.push(Node::Text("\n\n".into()));
            }
            Some(fallback)
        })
    }

    fn restart(&self, pos: usize, margin: usize, header: bool) -> bool {
        let s = &self.source[pos..];
        let trimmed = s.trim_start_matches(' ');
        if s.len() - trimmed.len() > margin
            || trimmed.is_empty()
            || trimmed.starts_with(['\n', '\r', '\t'])
        {
            return false;
        }
        let tag = trimmed.strip_prefix('<').and_then(display_name);
        if tag.is_some_and(|name| display_tag(name, Context::Prose))
            || DIRECTIVES.contains(&directive(trimmed))
        {
            return header;
        }
        let marker = trimmed.trim_start_matches('\\');
        !marker.starts_with("</")
            && !marker.starts_with("{/")
            && self.source[..pos - 1]
                .rsplit('\n')
                .next()
                .unwrap_or("")
                .trim()
                .is_empty()
    }

    fn protected_header_line(&self, pos: usize) -> bool {
        let line = self.source[pos..].split('\n').next().unwrap_or("");
        let trimmed = line.trim_start_matches(' ');
        if markdown_fence(line).0.is_some() {
            return true;
        }
        let context = self
            .frames
            .last()
            .map_or(Context::Prose, |frame| frame.context);
        trimmed
            .strip_prefix('<')
            .and_then(display_name)
            .is_some_and(|name| {
                name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && !display_tag(name, context)
                    && tag_end(trimmed).is_some()
            })
    }

    fn scan(&mut self, opener: usize, delimiter: Delimiter<'_>) -> Result<usize, DelimiterError> {
        let s = self.rest();
        let header = matches!(
            delimiter,
            Delimiter::Group | Delimiter::BranchHeader | Delimiter::Tag(None)
        );
        let margin = self.opener_margin(opener);
        let mut restart = None;
        delimiter_end(s, delimiter, |i| {
            let pos = self.pos + i;
            if pos > opener && restart.is_none() {
                if header && !self.streaming && self.line_start(pos) && self.protected_header_line(pos) {
                    // Keep the line break so a recovered Markdown fence can open.
                    restart = Some(pos - 1);
                } else if matches!(delimiter, Delimiter::Tag(Some(close)) if self.source[pos..].starts_with(close))
                    || self.peek_frame_marker(pos, false).is_some()
                    || self.line_start(pos) && self.restart(pos, margin, header) {
                    restart = Some(pos);
                }
            }
            restart.is_some_and(|at| pos - at >= self.recovery_bytes)
        })
        .inspect_err(|error| {
            self.pos += match *error {
                DelimiterError::Incomplete(end) | DelimiterError::Malformed(end) => end,
            };
            self.rewind(restart);
        })
    }

    fn rewind(&mut self, restart: Option<usize>) {
        if let Some(at) = restart {
            self.recovery_bytes = self.recovery_bytes.saturating_sub(self.pos - at);
            self.pos = at;
        }
    }

    fn nodes_until(
        &mut self,
        depth: usize,
        branches: bool,
        nodes: &mut Vec<Node>,
    ) -> Option<&'a str> {
        let frame = self.frames.len() - 1;
        let margin = self.margin();
        let (mut restart, mut tail, mut suppressed) = (None, Vec::new(), None);
        loop {
            let branch = branches && self.frames.len() == frame + 1;
            if let Some((owner, pad, n)) = self.peek_frame_marker(self.pos, branch) {
                if owner <= frame {
                    append_nodes(nodes, tail);
                    return (owner == frame).then(|| {
                        let marker = &self.rest()[pad..pad + n];
                        self.pos += pad + n;
                        marker
                    });
                }
                self.truncate_frames(owner);
                self.pos += pad + n;
                suppressed = suppressed.filter(|&i| i < owner);
                continue;
            }
            if restart.is_none()
                && self.pos > 0
                && self.line_start(self.pos)
                && self.restart(self.pos, margin, false)
            {
                restart = Some(self.pos);
            }
            if restart.is_some_and(|at| self.pos - at >= self.recovery_bytes) {
                break;
            }
            let before = self.frames.len();
            let Some(next) = self.next(depth) else {
                break;
            };
            if self
                .frames
                .get(before)
                .is_some_and(|frame| frame.name.starts_with('{'))
            {
                suppressed.get_or_insert(before);
            }
            if suppressed.is_none() {
                append_nodes(if restart.is_some() { &mut tail } else { nodes }, next);
            }
        }
        self.rewind(restart);
        None
    }

    fn line_start(&self, pos: usize) -> bool {
        pos == 0 || self.source.as_bytes()[pos - 1] == b'\n'
    }

    // Cache both matched spans and unresolved same-name openers from a scan.
    fn literal_element_end(&mut self, name: &str, opening: usize) -> Option<usize> {
        if let Some(&end) = self.literal_ends.get(&self.pos) {
            return end;
        }
        let mut pos = self.pos + opening;
        let mut openers = vec![self.pos];
        while let Some(offset) = self.source[pos..].find('<') {
            pos += offset;
            let rest = &self.source[pos..];
            if let Some(close) = opaque_markup(rest) {
                let Some(end) = rest.find(close) else { break };
                pos += end + close.len();
                continue;
            }
            let tail = rest.strip_prefix("</").unwrap_or(&rest[1..]);
            let Some(tag) = display_name(tail).filter(|name| !name.is_empty()) else {
                pos += 1;
                continue;
            };
            let Some(end) = tag_end(rest) else { break };
            if tag == name {
                if rest.starts_with("</") {
                    let start = openers.pop().unwrap();
                    let len = pos + end - start;
                    self.literal_ends.insert(start, Some(len));
                    if openers.is_empty() {
                        return Some(len);
                    }
                } else if !rest[..end - 1].trim_end().ends_with('/') {
                    openers.push(pos);
                }
            }
            pos += end;
        }
        self.literal_ends
            .extend(openers.into_iter().map(|start| (start, None)));
        None
    }

    fn unit(&mut self, depth: usize) -> Option<Vec<Node>> {
        let s = self.rest();
        let c = s.chars().next()?;
        let context = self
            .frames
            .last()
            .map_or(Context::Prose, |frame| frame.context);
        // At line boundaries, recognize Markdown container prefixes before fences.
        if self.line_start(self.pos) {
            let line = s.split_inclusive('\n').next()?;
            let display_frame = !self.frames.is_empty();
            let raw = line.trim_start_matches(' ');
            let indent = line.len() - raw.len();
            let (fence, partial) = markdown_fence(if display_frame { raw } else { line });
            if self.streaming && !line.ends_with('\n') && partial {
                return None;
            }
            let mut frame = self.frames.last_mut();
            // A padded display opener supplies the layout context for its
            // first tagged child, even after a blank separator. Unmarked
            // lines still use the frame's relative Markdown code margin.
            if let Some(frame) = frame.as_deref_mut().filter(|f| f.margin > 0) {
                if frame.layout_indent.is_none()
                    && indent > frame.margin
                    && (raw
                        .strip_prefix('<')
                        .and_then(display_name)
                        .is_some_and(|name| display_tag(name, context))
                        || DIRECTIVES.contains(&directive(raw)))
                {
                    frame.layout_indent = Some(indent);
                }
            }
            let code_indent =
                frame.map_or(0, |frame| frame.layout_indent.unwrap_or(frame.margin)) + 4;
            let is_code = |line: &str| {
                let trimmed = line.trim_start_matches(' ');
                trimmed.starts_with('\t') || line.len() - trimmed.len() >= code_indent
            };
            let previous_blank = display_frame
                && self.pos > 0
                && self.source[..self.pos - 1]
                    .rsplit('\n')
                    .next()
                    .is_some_and(|line| line.trim().is_empty());
            let indented_code = is_code(line)
                && !raw.trim().is_empty()
                && (!display_frame || previous_blank || raw.starts_with('\t'));
            if let Some(fence) = fence.filter(|_| !indented_code) {
                let mut end = line.len();
                let layout_indent = if display_frame { indent } else { 0 };
                for line in s[end..].split_inclusive('\n') {
                    let partial = self.streaming && !line.ends_with('\n');
                    let Some(content) = fence.content(strip_spaces(line, layout_indent), partial)
                    else {
                        return Some(self.code(end));
                    };
                    if partial {
                        return None;
                    }
                    end += line.len();
                    if fence.closes(content) {
                        return Some(self.code(end));
                    }
                }
                return (!self.streaming).then(|| self.code(end));
            }
            if indented_code {
                // An incomplete display line can still become a layout line.
                if self.streaming && display_frame && !line.ends_with('\n') {
                    return None;
                }
                let mut end = line.len();
                if display_frame {
                    let mut cursor = end;
                    for line in s[end..].split_inclusive('\n') {
                        cursor += line.len();
                        if line.trim().is_empty() {
                            continue;
                        }
                        if !is_code(line) {
                            break;
                        }
                        end = cursor;
                    }
                }
                return Some(self.code(end));
            }
            // A confirmed padded Markdown table owns its source spans,
            // including tag-shaped cell text that cannot close a display frame.
            if display_frame && indent > 0 && raw.starts_with('|') {
                if self.streaming && s.splitn(3, '\n').count() < 3 {
                    return None;
                }
                if let Some((len, table)) = layout_pipe_table(s) {
                    self.pos += len;
                    return Some(vec![Node::Text(table)]);
                }
            }
            if let Some(frame) = self.frames.last_mut().filter(|_| !raw.trim().is_empty()) {
                frame.layout_indent = Some(
                    frame
                        .layout_indent
                        .map_or(indent, |prior| prior.min(indent)),
                );
            }
            if display_frame && indent > 0 {
                // Only source layout padding is discarded. Literal code and
                // interpolated text never pass through this normalization.
                self.pos += indent;
                return Some(vec![]);
            }
        }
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
            if let Some(name) = s.strip_prefix("\\<").and_then(display_name) {
                if self.streaming && s.len() == name.len() + 2 {
                    return None;
                }
                if display_tag(name, context) {
                    *self.literal_closers.entry(name).or_default() += 1;
                }
            }
            let n = c.len_utf8() + s[1..].chars().next()?.len_utf8();
            return Some(self.text(n));
        }
        if c == '`' {
            let n = s.bytes().take_while(|&b| b == b'`').count();
            let mut i = n;
            while let Some(offset) = s[i..].find('`') {
                i += offset;
                let run = s[i..].bytes().take_while(|&b| b == b'`').count();
                i += run;
                if run == n && (i < s.len() || !self.streaming) {
                    return Some(self.text(i));
                }
            }
            // A shorter suffix inside this unmatched run is not a new opener.
            return (!self.streaming && !self.frames.is_empty() && n > 1).then(|| self.text(n));
        }
        if c == '<' {
            if let Some(close) = opaque_markup(s) {
                return Some(self.text(s.find(close)? + close.len()));
            }
            if OPAQUE_MARKUP.iter().any(|(open, _)| open.starts_with(s)) {
                return None;
            }
            if s.starts_with("<!") || s.starts_with("<?") {
                return Some(self.text(tag_end(s)?));
            }
            let closing = s.starts_with("</");
            let tail = s.strip_prefix("</").unwrap_or(&s[1..]);
            let prefix = s.len() - tail.len();
            if tail.is_empty() {
                return None;
            }
            if let Some(name) =
                display_name(tail).filter(|n| n.starts_with(|c: char| c.is_ascii_alphabetic()))
            {
                let after = &tail[name.len()..];
                let prev = self.source[..self.pos].chars().next_back().unwrap_or(' ');
                let adjacent = prev.is_alphanumeric() || matches!(prev, '_' | '>' | ']' | ')');
                let suppressed = suppressed_element(name);
                let generic = !closing
                    && !suppressed
                    && after.starts_with('>')
                    && (prev.is_ascii_alphanumeric() || prev == '_');
                if display_tag(name, context) {
                    if generic {
                        *self.literal_closers.entry(name).or_default() += 1;
                    } else if !closing {
                        return self.display(depth, |p, fallback| {
                            let parsed = p.element(name, depth, context, fallback);
                            if suppressed {
                                fallback.clear();
                                parsed.map(|_| vec![])
                            } else {
                                parsed
                            }
                        });
                    } else if let Some(count) =
                        self.literal_closers.get_mut(name).filter(|n| **n > 0)
                    {
                        *count -= 1;
                    } else {
                        return self.display(depth, |p, _| {
                            p.pos += p.scan(p.pos, Delimiter::Tag(None)).ok()?;
                            Some(vec![])
                        });
                    }
                }
                let end = tag_end(s)?;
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
                let end = self.literal_element_end(name, end)?;
                return Some(self.text(end));
            } else if tail[tag_name_len(tail)..].starts_with('@') {
                return Some(self.text(s.find('>')? + 1));
            }
        }
        if c == '{' {
            let directive = directive(s);
            if DIRECTIVES.contains(&directive) {
                return self.display(depth, |p, fallback| {
                    p.directive(directive, depth, context, fallback)
                });
            }
            if self.recovering && context != Context::Prose {
                if let Ok(n) = self.scan(self.pos, Delimiter::Group) {
                    self.pos += n;
                }
                return Some(vec![]);
            }
            let Some(n) = balanced(s) else {
                return if self.streaming {
                    None
                } else {
                    Some(self.text(1))
                };
            };
            if depth >= 128 {
                self.pos += n;
                return Some(vec![]);
            }
            let expr = s[1..n - 1].trim();
            let root = local_name_len(expr);
            let local = root > 0 && self.locals.iter().any(|(key, _)| key == &expr[..root]);
            let member = root > 0
                && expr.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                && expr[root..].starts_with('.')
                && !expr.contains([':', '\n']);
            if context != Context::Prose || local || member {
                self.pos += n;
                if self.recovering {
                    return Some(vec![]);
                }
                let value = eval_bounded(expr, &self.locals, 0, &mut self.expansion_bytes);
                return Some(vec![Node::Interpolated(value_text(value))]);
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

    fn directive(
        &mut self,
        kind: &str,
        depth: usize,
        context: Context,
        fallback: &mut Vec<Node>,
    ) -> Option<Vec<Node>> {
        let start = self.pos;
        let close = match kind {
            "#if" => Some("{/if}"),
            "#each" => Some("{/each}"),
            _ => None,
        };
        let delimiter = if close.is_some() {
            Delimiter::BranchHeader
        } else {
            Delimiter::Group
        };
        let n = match self.scan(start, delimiter) {
            Ok(n) => n,
            Err(DelimiterError::Malformed(end)) if !self.streaming && self.pos == start + end => {
                self.enter_frame(start, close?, context);
                if depth > 128 {
                    return Some(vec![]);
                }
                let _ = self.nodes_until(129, false, &mut Vec::new());
                return None;
            }
            Err(_) => return None,
        };
        let body = self.rest()[1..n - 1].trim_start()[kind.len()..].trim();
        self.pos += n;
        let Some(close) = close else {
            return match kind {
                "@module" | "@body" if depth < 128 => self.declaration(body),
                _ => Some(vec![]),
            };
        };
        self.enter_frame(start, close, context);
        if depth > 128 {
            return Some(vec![]);
        }
        let body_start = self.pos;
        let parsed = match kind {
            "#each" if depth < 128 => self.each(body, depth, fallback),
            "#if" if depth < 128 && !body.is_empty() => self.condition(Some(body), depth, fallback),
            _ => None,
        };
        if parsed.is_none() && body_start == self.pos {
            let _ = self.nodes_until(129, false, &mut Vec::new());
        }
        parsed
    }

    fn declaration(&mut self, body: &str) -> Option<Vec<Node>> {
        let (key, val) = body
            .strip_prefix("const ")
            .or_else(|| body.strip_prefix("let "))?
            .split_once('=')?;
        let (mut key, mut val) = (key.trim(), val.trim().trim_end_matches(';'));
        if let Some(keys) = key.strip_prefix('[').and_then(|k| k.strip_suffix(']')) {
            key = keys.split(',').next()?.trim();
            val = val.strip_prefix("DIL.useState(")?.strip_suffix(')')?;
        }
        if !local_ident(key) {
            return None;
        }
        if self.recovering {
            self.locals.push((key.into(), Value::Unknown));
            return Some(vec![]);
        }
        let value = eval_bounded(val, &self.locals, 0, &mut self.expansion_bytes);
        if matches!(value, Value::Unknown) {
            return None;
        }
        self.locals.push((key.into(), value));
        Some(vec![])
    }

    fn element(
        &mut self,
        name: &'a str,
        depth: usize,
        context: Context,
        children: &mut Vec<Node>,
    ) -> Option<Vec<Node>> {
        let s = self.rest();
        let (attrs_start, opener) = (1 + name.len(), self.pos);
        let opaque = OPAQUE_ELEMENTS
            .contains(&name)
            .then(|| format!("</{name}>"));
        let Ok(end) = self.scan(opener, Delimiter::Tag(opaque.as_deref())) else {
            if name == "Chart" && depth < 128 && !self.streaming && !self.recovering {
                let row = chart_row(&self.source[opener + attrs_start..self.pos])?;
                if let Value::Object(fields) =
                    eval_bounded(row, &Vec::new(), 0, &mut self.expansion_bytes)
                {
                    for (key, value) in fields {
                        if let (
                            "name" | "label" | "value",
                            Value::String(value) | Value::Number(value),
                        ) = (key.as_str(), value)
                        {
                            if !value.contains(['<', '>', '{', '}']) {
                                children.push(Node::Interpolated(format!(" {value}")));
                            }
                        }
                    }
                }
            }
            return None;
        };
        let raw = s[attrs_start..end - 1].trim();
        self.pos += end;
        let closed = raw.ends_with('/');
        let attributes = if depth >= 128 || self.recovering {
            Some(Vec::new())
        } else {
            attrs(
                raw.strip_suffix('/').unwrap_or(raw),
                &self.locals,
                &mut self.expansion_bytes,
            )
        };
        if let Some(close) = opaque.filter(|_| !closed) {
            let rest = self.rest();
            let end = self.scan(opener, Delimiter::Opaque(&close)).ok()?;
            self.pos += end;
            let literal = &rest[..end - close.len()];
            return attributes
                .map(|_| vec![Node::Verbatim(literal.into(), literal.contains('\n'))]);
        }
        if name == "input" && !closed {
            attributes.as_ref()?;
            return Some(if depth < 128 && !self.recovering {
                vec![Node::Text(s[..end].into())]
            } else {
                vec![]
            });
        }
        if !closed && !VOID_ELEMENTS.contains(&name) {
            let context = if name == "svg" || context == Context::Svg {
                Context::Svg
            } else {
                Context::Element
            };
            self.enter_frame(opener, name, context);
            if depth > 128 {
                return Some(vec![]);
            }
            if attributes.is_none() {
                if !self.streaming {
                    let _ = self.nodes_until(129, false, &mut Vec::new());
                }
                return None;
            }
            self.nodes_until(depth + 1, false, children)?;
        }
        let attributes = attributes?;
        let children = std::mem::take(children);
        if depth >= 128 || self.recovering {
            return Some(children);
        }
        Some(vec![Node::Element {
            name: name.into(),
            attrs: attributes,
            block: children.iter().any(Node::protected_block),
            children,
        }])
    }

    // Interpret only local literal arrays. Reuse the source-aware parser for
    // every body so nested markup, branches and protected code retain semantics.
    fn each(&mut self, iteration: &str, depth: usize, result: &mut Vec<Node>) -> Option<Vec<Node>> {
        let (source, bindings) = iteration.rsplit_once(" as ")?;
        let (name, index) = bindings
            .split_once(',')
            .map_or((bindings.trim(), None), |(a, b)| (a.trim(), Some(b.trim())));
        if !local_ident(name) || index.is_some_and(|i| !local_ident(i) || i == name) {
            return None;
        }
        let saved = self.locals.len();
        let values = if self.recovering {
            Value::Unknown
        } else {
            eval_bounded(source, &self.locals, 0, &mut self.expansion_bytes)
        };
        let (values, known) = match values {
            Value::Array(values) => (values, true),
            _ => (vec![Value::Unknown], false),
        };
        let body_start = self.pos;
        let empty = values.is_empty();
        let (mut body_end, mut branch, mut next_index) = (body_start, "", values.len());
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
            self.locals.truncate(saved);
            let value = values.get(i).cloned().unwrap_or(Value::Unknown);
            self.locals.push((name.into(), value));
            if let Some(index) = index {
                let value = if known && !empty {
                    Value::Number(i.to_string())
                } else {
                    Value::Unknown
                };
                self.locals.push((index.into(), value));
            }
            let mut empty_body = Vec::new();
            let children = if empty { &mut empty_body } else { &mut *result };
            branch = self.nodes_until(depth + 1, true, children)?;
            body_end = self.pos;
            self.repeat_bytes = self
                .repeat_bytes
                .saturating_sub(body_end - body_start - branch.len());
        }
        self.locals.truncate(saved);
        if branch != "{/each}" {
            if branch != "{:else}" {
                self.nodes_until(129, false, &mut Vec::new());
                return None;
            }
            let mut alternative = Vec::new();
            let marker = self.nodes_until(depth + 1, false, &mut alternative);
            if empty || !known {
                append_nodes(result, alternative);
            }
            marker?;
            self.locals.truncate(saved);
        }
        if next_index < values.len() {
            result.push(Node::Text(format!(
                "\n[Remaining iteration values: {}]\n",
                value_text(Value::Array(values.into_iter().skip(next_index).collect()))
            )));
        }
        Some(std::mem::take(result))
    }

    fn condition(
        &mut self,
        mut test: Option<&'a str>,
        depth: usize,
        result: &mut Vec<Node>,
    ) -> Option<Vec<Node>> {
        let saved = self.locals.len();
        let (mut chosen, mut ambiguous) = (false, false);
        loop {
            let choice = if chosen {
                Value::Bool(false)
            } else {
                test.map_or(Value::Bool(true), |expr| {
                    if self.recovering {
                        Value::Unknown
                    } else {
                        eval_bounded(expr, &self.locals, 0, &mut self.expansion_bytes)
                    }
                })
            };
            let mut nodes = Vec::new();
            let marker = self.nodes_until(depth + 1, true, &mut nodes);
            self.locals.truncate(saved);
            match choice {
                Value::Bool(false) => {}
                Value::Bool(true) => {
                    if ambiguous && !result.is_empty() {
                        result.push(Node::Layout(1));
                    }
                    append_nodes(result, nodes);
                    chosen = true;
                }
                _ => {
                    ambiguous = true;
                    append_nodes(result, nodes);
                }
            }
            if marker == Some("{/if}") {
                return Some(std::mem::take(result));
            }
            test = marker
                .and_then(|m| m.strip_prefix("{:else if "))
                .map(|expr| expr[..expr.len() - 1].trim())
                .filter(|expr| !expr.is_empty());
            if test.is_none() && marker != Some("{:else}") {
                if marker.is_some() {
                    self.nodes_until(129, false, &mut Vec::new());
                }
                if ambiguous {
                    result.clear();
                }
                return None;
            }
        }
    }
}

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

fn fence_marker(body: &str) -> Option<(char, usize)> {
    let marker = body.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let len = body.chars().take_while(|&c| c == marker).count();
    (len >= 3).then_some((marker, len))
}

enum MarkdownContainer {
    Quote,
    List(usize),
}

struct MarkdownFence {
    containers: Vec<MarkdownContainer>,
    marker: char,
    run: usize,
}

fn strip_spaces(line: &str, max: usize) -> &str {
    let spaces = line.bytes().take_while(|&b| b == b' ').take(max).count();
    &line[spaces..]
}

impl MarkdownFence {
    fn content<'a>(&self, mut line: &'a str, partial: bool) -> Option<&'a str> {
        for container in &self.containers {
            line = match *container {
                MarkdownContainer::Quote => {
                    let prefix = strip_spaces(line, 3);
                    if partial && prefix.is_empty() {
                        return Some(prefix);
                    }
                    let rest = prefix.strip_prefix('>')?;
                    rest.strip_prefix(' ').unwrap_or(rest)
                }
                MarkdownContainer::List(width) => {
                    let rest = strip_spaces(line, width);
                    if line.len() - rest.len() != width && !rest.trim().is_empty() {
                        return None;
                    }
                    rest
                }
            };
        }
        Some(line)
    }

    fn closes(&self, line: &str) -> bool {
        let line = strip_spaces(line, 3);
        let run = line.bytes().take_while(|&b| b == self.marker as u8).count();
        run >= self.run && line[run..].trim().is_empty()
    }
}

// The same prefix grammar recognizes a fence and tells streaming when a
// partial line could still become one.
fn markdown_fence(mut line: &str) -> (Option<MarkdownFence>, bool) {
    let mut containers = Vec::new();
    loop {
        let body = strip_spaces(line, 3);
        if let Some(rest) = body.strip_prefix('>') {
            containers.push(MarkdownContainer::Quote);
            line = rest.strip_prefix(' ').unwrap_or(rest);
            continue;
        }
        let digits = body.bytes().take_while(u8::is_ascii_digit).take(10).count();
        let marker = if (1..=9).contains(&digits) {
            &body[digits..]
        } else {
            body
        };
        let delimiters: &[char] = if digits > 0 {
            &['.', ')']
        } else {
            &['-', '+', '*']
        };
        if let Some(rest) = marker.strip_prefix(delimiters) {
            if let Some(rest) = rest.strip_prefix(' ') {
                containers.push(MarkdownContainer::List(line.len() - rest.len()));
                line = rest;
                continue;
            }
            if rest.is_empty() {
                return (None, true);
            }
        }
        if let Some((marker, run)) = fence_marker(body) {
            return (
                Some(MarkdownFence {
                    containers,
                    marker,
                    run,
                }),
                true,
            );
        }
        return (
            None,
            matches!(body, "" | "`" | "``" | "~" | "~~")
                || digits > 0 && digits <= 9 && marker.is_empty(),
        );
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
            !out.contains("Unknown condition") && out.contains("First") && out.contains("Second"),
            "{out:?}"
        );
        assert!(!out.contains("Never"));
        let locals = vec![];
        assert_eq!(eval("1 === 1.0", &locals, 0), Value::Bool(true));
        assert_eq!(eval("1 - 2 - 3", &locals, 0), Value::Number("-4".into()));
        assert_eq!(
            eval("(1290 / 1000).toFixed(3)", &locals, 0),
            Value::String("1.290".into())
        );
        assert_eq!(
            eval("Math.round(1.6)", &locals, 0),
            Value::Number("2".into())
        );
        assert_eq!(
            eval("`${(57 / 1000).toFixed(3)}초`", &locals, 0),
            Value::String("0.057초".into())
        );
        assert!(matches!(eval("1 == '1'", &locals, 0), Value::Unknown));
    }

    #[test]
    fn compact_and_spaced_expressions_share_precedence_and_formatting() {
        for (compact, spaced, expected) in [
            ("1+2*3-4/2", "1 + 2 * 3 - 4 / 2", "5"),
            ("1e-3+2", "1e-3 + 2", "2.001"),
            ("2===1<2", "2 === 1 < 2", "false"),
            (
                "-1234.5.toLocaleString()",
                "- 1234.5 . toLocaleString ( )",
                "-1,234.5",
            ),
            (
                "Math.max(2,3).toFixed(2)",
                "Math.max(2, 3).toFixed(2)",
                "3.00",
            ),
            (
                "true?`${1+2}초`:user.value",
                "true ? `${1 + 2}초` : user.value",
                "3초",
            ),
        ] {
            for expression in [compact, spaced] {
                let raw = format!("<text>{{{expression}}}</text>");
                let output = render_for_codex_tui(&raw);
                assert_eq!(output, expected, "{expression}");
                super::display_frame_tests::assert_scalar_prefixes(&raw, expected);
            }
        }
        assert_eq!(
            render_for_codex_tui("<text>Label {unknown.value}!</text>"),
            "Label !"
        );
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
            assert!(matches!(eval(raw, &locals, 0), Value::Unknown), "{raw:?}");
        }
        assert!(!local_ident("a-b"));
        assert_eq!(
            eval("[1,2,]", &locals, 0),
            Value::Array(vec![Value::Number("1".into()), Value::Number("2".into())])
        );
        assert_eq!(
            render_for_codex_tui("<bold>unfinished\x1b\x07"),
            "unfinished"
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
        assert_eq!(render_stream_prefix(&input), rendered);
        let literal = "y".repeat(100_000);
        let aliased = format!(
            "{{@body const x = \"{literal}\"}}{{@body const a = [x,x,x,x,x,x,x,x,x,x,x,x]}}{{a}}"
        );
        let rendered = render_for_codex_tui(&aliased);
        assert!(rendered.len() < 1024 * 1024 + aliased.len());
        assert!(!rendered.contains("Unavailable"));
        assert_eq!(render_stream_prefix(&aliased), rendered);
    }

    #[test]
    fn static_values() {
        assert_eq!(render_for_codex_tui("{@body const x = {n: 2}}{x.n}"), "2");
        assert_eq!(render_for_codex_tui("{#if true}yes{:else}no{/if}"), "yes");
        let v = render_for_codex_tui("{#if ready}yes{:else}no{/if}");
        assert!(!v.contains("Unknown") && v.contains("yes") && v.contains("no"));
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
        assert!(!rendered.contains("Unavailable"));
        assert!(!rendered.contains("Object.values(checked).length"));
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
        assert!(rendered.contains("**✓ 정상** · *2026-11-25 실제 Git 조회 기준*"));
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
        assert!(rendered.contains("> AppHost · Turn Assembly"));
        assert!(rendered.contains("---"));
        assert!(rendered.contains("- [x] 검증 완료"));
        assert!(rendered.contains("Done!"));
        assert!(!rendered.contains("unavailable"));
        assert!(!rendered.contains("[Diagram]"));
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

    pub(super) fn assert_scalar_prefixes(raw: &str, rendered: &str) {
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
        let code = "      ~~~~text\n    literal\n\n\n      ~~~\n      </card>\n      ~~~~\n";
        let raw = format!(
            concat!(
                "<box>\n    <card>\n",
                "      첫 줄 {{1+2}}  \n",
                "      <text>Metric 17</text>\n",
                "      <badge color=\"success\">정상</badge>\n",
                "      Fourth\n",
                "      <bold>Fifth</bold>\n",
                "      Sixth\n",
                "{}",
                "    </card>\n</box>\nAfter report."
            ),
            code
        );
        let rendered = render_for_codex_tui(&raw);
        let outside = rendered.replace(code, "");
        assert!(rendered.contains(code), "{rendered:?}");
        assert!(
            outside.contains("첫 줄 3  \nMetric 17\n**✓ 정상**\nFourth\n**Fifth**\nSixth"),
            "{rendered:?}"
        );
        assert!(
            !outside.lines().any(|line| line.starts_with("    ")),
            "{rendered:?}"
        );
        assert!(rendered.contains("After report."), "{rendered:?}");
        assert_no_display_tags(&outside);
        assert_eq!(render_stream_prefix(&raw), rendered);
        assert_scalar_prefixes(&raw, &rendered);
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

        let block = "    <badge>literal</badge>\n    한국어\n";
        let raw = format!("<row><text color=\"secondary\">\n\n{block}</text></row>");
        let rendered = render_for_codex_tui(&raw);
        assert_eq!(rendered, block);
        assert_scalar_prefixes(&raw, block);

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

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn presentation_bad_header_preserves_protected_blocks() {
        for literal in [
            "```xml\n<card>Literal</card>\n```",
            "  ~~~xml\n<card>Literal</card>\n  ~~~",
            "<custom><card>Literal</card></custom>",
            "<custom>\n<card>Literal</card>\n</custom>",
        ] {
            let raw = format!("<bold title=\"PRIVATE\n{literal}\nTail");
            let settled = format!("\n{literal}\nTail");
            assert_eq!(render_for_codex_tui(&raw), settled);
            display_frame_tests::assert_scalar_prefixes(&raw, &settled);
        }
    }

    #[test]
    fn presentation_rejected_element_isolates_declarations() {
        check(
            "<card !BAD>{@body const x = 731}</card> Tail {x}",
            &["Tail {x}"],
            &["731", "!BAD", "</card>"],
            true,
        );
    }

    #[test]
    fn presentation_depth_limit_strips_rejected_input() {
        let raw = format!(
            "{}<input !PRIVATE>Visible{} Tail",
            "<box>".repeat(130),
            "</box>".repeat(130)
        );
        check(&raw, &["Visible", "Tail"], &["<input", "PRIVATE"], true);
    }

    #[test]
    fn presentation_bad_directive_header_recovers_at_inline_closer() {
        let settled = render_for_codex_tui("<box> Tail</box> End");
        for raw in [
            "<box>{#if broken(}Hidden{/if} Tail</box> End",
            "<box>{#if broken(}`{/if}` {#if true}Hidden{/if} Hidden{/if} Tail</box> End",
        ] {
            assert_eq!(render_for_codex_tui(raw), settled);
            display_frame_tests::assert_scalar_prefixes(raw, &settled);
        }
    }

    #[test]
    fn presentation_round_two_recovery() {
        let korean = "안녕<bold>세계</bold>";
        assert_eq!(render_for_codex_tui(korean), "안녕**세계**");
        display_frame_tests::assert_scalar_prefixes(korean, "안녕**세계**");
        check(
            "<box>Visible `unclosed</box> Tail <card>OK</card>",
            &["Visible `unclosed", "Tail", "OK"],
            &[
                "[Presentation unavailable]",
                "<box",
                "</box>",
                "<card",
                "</card>",
            ],
            true,
        );
        for literal in ["`</box>`", "\n```xml\n</box>\n```", "\n```xml\n</box>"] {
            let raw = format!("<box>{literal}");
            let settled = literal.to_owned();
            assert_eq!(render_for_codex_tui(&raw), settled);
            display_frame_tests::assert_scalar_prefixes(&raw, &settled);
        }
        let ticks = "`".repeat(32_768);
        assert_eq!(
            render_for_codex_tui(&format!("<box>Visible {ticks}unclosed</box> Tail")),
            format!("\nVisible {ticks}unclosed\n Tail")
        );
        for raw in [
            "{#each [1] as x}<text>Readable {x}</text>\n\nTail {x}",
            "<box>{#each [1] as x}<text>Readable {x}</text></box> Tail {x}",
            "{#each [] as x}{:else}<text>Readable 1</text>\n\nTail {x}",
        ] {
            check(
                raw,
                &["Readable 1", "Tail {x}"],
                &["[Presentation unavailable]", "{#each", "<text", "</box>"],
                true,
            );
        }
        check(
            "{#if true}Good{:else if broken(}\n\nWrong{/if} Tail",
            &["Good", "Tail"],
            &[
                "[Presentation unavailable]",
                "Wrong",
                "broken",
                "{:else",
                "{/if}",
            ],
            true,
        );
        for name in OPAQUE_ELEMENTS {
            for header in ["!PRIVATE", "title=\"PRIVATE"] {
                check(
                    &format!(
                        "<{name} {header}>\n{{@body const x = 731}} Secret</{name}> Tail {{x}}"
                    ),
                    &["Tail {x}"],
                    &[
                        "[Presentation unavailable]",
                        "731",
                        "Secret",
                        "PRIVATE",
                        name,
                    ],
                    true,
                );
            }
        }
        for raw in [
            "<box><escape !PRIVATE>{@body const x = 731} Secret</box> Tail {x}",
            "<escape !PRIVATE>{@body const x = 731} Secret\n\nTail {x}",
        ] {
            check(
                raw,
                &["Tail {x}"],
                &["[Presentation unavailable]", "731", "Secret"],
                true,
            );
        }
        let chart = "<Chart content={{data:[{name:'PRIVATE',value:731}";
        check(
            &format!(
                "{}DEEP{chart}{} Tail",
                "<box>".repeat(130),
                "</box>".repeat(130)
            ),
            &["DEEP", "Tail"],
            &[
                "[Presentation unavailable]",
                "PRIVATE",
                "731",
                "<Chart",
                "</box>",
            ],
            false,
        );
    }

    #[test]
    fn presentation_over_indented_closers_keep_streaming_prefixes() {
        let raw = format!(
            "{}\n{}\nProse\n{} Tail",
            "<box>".repeat(5),
            "  </box>\n".repeat(68),
            "</box>".repeat(5),
        );
        assert_eq!(raw.len(), 680);
        check(
            &raw,
            &["Prose", "Tail"],
            &["[Presentation unavailable]", "</box>"],
            true,
        );
    }

    #[test]
    fn presentation_recovery_and_prefixes() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                "<box><card title=\"Literal </box> marker\"/>Tail</box>",
                &["Literal </box> marker", "Tail"],
                &["unavailable", "<card"],
            ),
            (
                "{#if true}<bold title=\"PRIVATE{/if} Tail",
                &["Tail"],
                &["[Presentation unavailable]", "PRIVATE", "{/if}"],
            ),
            (
                "<escape>private <bold>not projected</bold>\n\nTail",
                &["Tail"],
                &["[Presentation unavailable]", "private", "not projected"],
            ),
            (
                "{#each nonsense}{@body const x = 7}<bold>Hidden</bold>{/each} Tail {x}",
                &["Tail {x}"],
                &["[Presentation unavailable]", "Hidden", "7"],
            ),
            (
                "<input !PRIVATE>",
                &[],
                &["[Presentation unavailable]", "PRIVATE", "<input"],
            ),
            (
                "<bold>{PRIVATE_HANDLER('<box>')}</bold>",
                &[],
                &["Unavailable", "PRIVATE_HANDLER", "<box>"],
            ),
            (
                "<bold>Parent <title>Child</bold> Tail",
                &["**Parent Child** Tail"],
                &["[Presentation unavailable]", "<title", "</bold>"],
            ),
            (
                "<bold><escape></bold> Tail",
                &["Tail"],
                &["[Presentation unavailable]", "<escape", "</bold>"],
            ),
            (
                "<box><bold>Child</box></bold>Tail",
                &["Child", "Tail"],
                &["<bold", "</bold>", "</box>"],
            ),
            (
                "<card>Child</bold>Tail</card>",
                &["Child", "Tail"],
                &["</bold>"],
            ),
            (
                "<box><bold title=\"PRIVATE_HANDLER</box> Tail",
                &["Tail"],
                &["[Presentation unavailable]", "PRIVATE_HANDLER", "</box>"],
            ),
            (
                "<card !PRIVATE>",
                &[],
                &["[Presentation unavailable]", "PRIVATE", "<card"],
            ),
            (
                "<card>{@body const x = 7}{x}<badge>unclosed</card>",
                &["7", "unclosed"],
                &["{x}", "<badge"],
            ),
            (
                "<card>{@body const x = 7}First\n\n{x}",
                &["First\n\n{x}"],
                &["7", "FirstFirst", "{x}{x}"],
            ),
            (
                "<box>{#if false}Hidden{/if}<badge>unclosed</box>",
                &["unclosed"],
                &["Hidden", "<badge"],
            ),
            (
                "prose { <bold>unclosed",
                &["prose { ", "unclosed"],
                &["[Presentation unavailable]", "<bold"],
            ),
            ("<bold", &[], &["[Presentation unavailable]", "<bold"]),
            (
                "<input value=\"PRIVATE",
                &[],
                &["[Presentation unavailable]", "PRIVATE", "<input"],
            ),
            (
                "<Chart data={\"name\":한",
                &[],
                &["[Presentation unavailable]", "<Chart", "\"name\""],
            ),
            (
                "{@body UNSUPPORTED_HANDLER()}",
                &[],
                &["[Presentation unavailable]", "UNSUPPORTED_HANDLER"],
            ),
            ("{@module", &[], &["[Presentation unavailable]", "{@module"]),
            (
                "{#if\tprivate",
                &[],
                &["[Presentation unavailable]", "private"],
            ),
            ("{#each [1]", &[], &["[Presentation unavailable]", "{#each"]),
            (
                "{#each [1] as x}<text>{x}</text>",
                &[],
                &["[Presentation unavailable]", "{x}", "<text>"],
            ),
            (
                "<card>Before\n\n# Following prose\n<card><title>OK</title></card>",
                &["Before\n\n# Following prose", "OK"],
                &["<card", "<title"],
            ),
            (
                "<card>Before\n\nValid body\n</card>",
                &["Before\n\nValid body"],
                &["unavailable"],
            ),
            (
                "<card>\n  | H </card> |\n  |---|\n</card>",
                &["| H </card> |", "|---|"],
                &["unavailable", "<card>"],
            ),
            (
                "<box><bold title={a\n<card><title>OK</title></card>\n</box>",
                &["OK"],
                &["title={a", "<card", "</box>"],
            ),
        ];
        assert_eq!(
            render_for_codex_tui("<card>{@body const x = 7}First\n\n{x}"),
            "First\n\n{x}"
        );
        check(
            "<box><card title=\"Literal </box><box> marker\"/>Tail</box>",
            &["Literal </box><box> marker", "Tail"],
            &["unavailable", "<card"],
            true,
        );
        check(
            "<bold title=\"PRIVATE\n\nFollowing prose.\n<card><title>OK</title></card>",
            &["Following prose.", "OK"],
            &["PRIVATE", "<bold", "<card"],
            true,
        );
        for &(raw, required, forbidden) in cases {
            check(raw, required, forbidden, true);
        }
        check(
            &format!(
                "{}Following prose.\n<card><title>OK</title></card>",
                "{#if false}Secret\n\n".repeat(10)
            ),
            &["Following prose.", "OK"],
            &["Secret", "{#if", "<card"],
            true,
        );
        check(
            "<bold\n<card title=\"PRIVATE\n{#each [\n{@body broken(\n<card>\n  <title>OK</title>\n</card>",
            &["**OK**"],
            &["PRIVATE", "broken", "<title", "<card"],
            true,
        );
        let raw = format!("{}{{#if broken", "<box>".repeat(129));
        assert!(render_for_codex_tui(&raw).trim().is_empty());
        display_frame_tests::assert_scalar_prefixes(&raw, "");
    }

    #[test]
    fn presentation_lead_recovery_cases() {
        for raw in [
            "<bold title=\"line\n\nNext line\">Body</bold>",
            "<bold title={\"line\n\nNext line\"}>Body</bold>",
        ] {
            let settled = render_for_codex_tui(raw);
            assert_eq!(settled, "**Body**");
            display_frame_tests::assert_scalar_prefixes(raw, &settled);
        }
        for raw in [
            "<box><bold title=\"PRIVATE\\</box> HIDDEN</box> Tail",
            "<box><bold title=\"PRIVATE\n\n\\</box> HIDDEN</box> Tail",
            "<box><bold title=\"PRIVATE\n  </box> HIDDEN</box> Tail",
        ] {
            check(raw, &["Tail"], &["PRIVATE", "HIDDEN", "</box>"], true);
        }
        for raw in [
            "<Chart onClick={{name:'<bold>RAW</bold>', value:7}",
            "<Chart onClick={{name:'PRIVATE', value:7}",
            "<Chart onClick=handler({ content={{data:[{name:'PRIVATE'}",
            "<Chart title=\"content={{data:[{name:'PRIVATE'}]\" onClick={{name:'HANDLER'}",
            "<Chart content={{data:[{name:'<bold>RAW</bold>', label:'{x}'}",
        ] {
            assert_eq!(render_for_codex_tui(raw), "");
            display_frame_tests::assert_scalar_prefixes(raw, "");
        }
        check(
            "<Chart title='Safe' content={{data:[{name:'label', value:42}",
            &["label", "42"],
            &["title", "content", "<Chart"],
            true,
        );
        check(
            "{#if true}Good{:else BROKEN}Wrong{/if} Tail",
            &["Good", "Tail"],
            &["Wrong", "{:else", "{/if}"],
            true,
        );
        assert_eq!(
            render_for_codex_tui("{#if true}Good\n\nProse"),
            "Good\n\nProse"
        );
        check(
            "{#if true}Good\n\nProse",
            &["Good", "Prose"],
            &["{#if"],
            true,
        );
    }

    fn check(raw: &str, required: &[&str], forbidden: &[&str], every_prefix: bool) {
        let settled = render_for_codex_tui(raw);
        for expected in required {
            assert!(
                settled.contains(expected),
                "{expected:?} missing from {settled:?}"
            );
        }
        for unexpected in forbidden {
            assert!(
                !settled.contains(unexpected),
                "{unexpected:?} leaked in {settled:?}"
            );
        }
        if every_prefix {
            display_frame_tests::assert_scalar_prefixes(raw, &settled);
        } else {
            assert!(settled.starts_with(&render_stream_prefix(raw)));
        }
    }

    #[test]
    fn presentation_recovery_depth_and_report() {
        let literals = concat!(
            "`<box>code</box>` <custom><box>xml</box></custom> ",
            "<escape><box>esc</box></escape> <!-- <box>comment</box> -->",
            "\n```xml\n<box>fence</box>\n```\n",
            "<svg><svg><path d=\"SVG_PATH\"/>DEEP</svg><path d=\"OUTER_PATH\"/></svg>",
            "<path d=\"LITERAL_PATH\"/>"
        );
        let raw = format!(
            "{{@body const x = 731}}{}{literals}{{#if false}}Hidden{{/if}}{{x}}DEEP_VALUE{}",
            "<box>".repeat(512),
            "</box>".repeat(512)
        );
        check(
            &raw,
            &[
                "`<box>code</box>`",
                "<custom><box>xml</box></custom>",
                "<box>esc</box>",
                "<!-- <box>comment</box> -->",
                "```xml\n<box>fence</box>\n```\n",
                "DEEP<path d=\"LITERAL_PATH\"/>DEEP_VALUE",
            ],
            &[
                "Hidden",
                "{#if",
                "731",
                "{x}",
                "<escape>",
                "<svg>",
                "SVG_PATH",
                "OUTER_PATH",
            ],
            false,
        );
        assert_eq!(render_for_codex_tui(&raw).matches("<box>").count(), 5);

        let block = "<box>\n    <card>\n      <title>Metric summary</title>\n      {#each [13,42] as metric}<badge>{metric}</badge>{/each}\n    </card>\n</box>\n";
        let raw = format!(
            "{}<card><badge>Interrupted\n\n## Following prose\n<card><title>Final report</title></card>",
            block.repeat(85)
        );
        assert!(raw.chars().count() >= 10_518);
        check(
            &raw,
            &[
                "Metric summary",
                "13",
                "42",
                "Interrupted",
                "## Following prose",
                "Final report",
            ],
            &[
                "<box", "</box", "<card", "</card", "<badge", "</badge", "<title", "</title",
                "{#each",
            ],
            false,
        );
    }
}
