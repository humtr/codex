use super::{append_bounded, Node, Value};

type Attrs = [(String, Value)];

fn get<'a>(attrs: &'a Attrs, key: &str) -> Option<&'a Value> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn value(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(s) | Value::String(s) => clean(s),
        Value::Unknown => String::new(),
        Value::Array(a) => a
            .iter()
            .map(value)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| format!("{}: {}", clean(k), value(v)))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

// Only parser-identified layout separators can be collapsed. Rendered
// content (including interpolation and protected code) is opaque here.
fn render_container_children(ns: &[Node]) -> String {
    let mut out = String::new();
    let mut separator: Option<u8> = None;
    for node in ns {
        if let Node::Layout(lines) = node {
            separator = Some((separator.unwrap_or(0) + lines).min(2));
            continue;
        }
        let rendered = render_node(node);
        if rendered.is_empty() {
            continue;
        }
        if let Some(lines) = separator.take().filter(|_| !out.is_empty()) {
            if lines == 0 {
                if !out.ends_with(['\n', ' ']) && !rendered.starts_with(['\n', ' ']) {
                    out.push(' ');
                }
            } else {
                let adjacent = usize::from(out.ends_with('\n'))
                    + usize::from(out.ends_with("\n\n"))
                    + usize::from(rendered.starts_with('\n'))
                    + usize::from(rendered.starts_with("\n\n"));
                out.extend(std::iter::repeat_n(
                    '\n',
                    usize::from(lines).saturating_sub(adjacent),
                ));
            }
        }
        if !append_bounded(&mut out, &rendered) {
            break;
        }
    }
    out
}

fn layout_part(node: &Node) -> String {
    if matches!(node, Node::Layout(_)) {
        return String::new();
    }
    render_node(node).trim_matches('\n').to_owned()
}

fn attr(a: &Attrs, k: &str) -> String {
    get(a, k).map(value).unwrap_or_default()
}

fn object(v: &Value) -> &Attrs {
    match v {
        Value::Object(o) => o,
        _ => &[],
    }
}

fn array(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

fn named(n: &Node, tag: &str) -> bool {
    matches!(n, Node::Element { name, .. } if name == tag)
}

fn children(n: &Node) -> &[Node] {
    match n {
        Node::Element { children, .. } => children,
        _ => &[],
    }
}

fn body(ns: &[Node]) -> String {
    let mut out = String::new();
    for node in ns {
        if !append_bounded(&mut out, &render_node(node)) {
            break;
        }
    }
    out
}

fn layout_parts(ns: &[Node]) -> impl Iterator<Item = String> + '_ {
    ns.chunk_by(|a, b| {
        let inline = |n: &Node| {
            matches!(
                n,
                Node::Text(_) | Node::Interpolated(_) | Node::Verbatim(_, false) | Node::Layout(0)
            )
        };
        inline(a) && inline(b)
    })
    .filter_map(|run| {
        let text = if let [node] = run {
            layout_part(node)
        } else {
            body(run)
        };
        (!text.trim().is_empty()).then_some(text)
    })
}

fn grouped(ns: &[Node], sep: &str) -> String {
    let mut out = String::new();
    for part in layout_parts(ns) {
        if (!out.is_empty() && !append_bounded(&mut out, sep))
            || !append_bounded(&mut out, part.trim())
        {
            break;
        }
    }
    out
}

fn cell(s: &str) -> String {
    // Preserve existing escaped pipes, including odd/even backslash runs.
    let mut out = String::new();
    let mut slashes = 0;
    for c in s.trim().chars() {
        if c == '|' && slashes % 2 == 0 {
            out.push('\\');
        }
        out.push(if matches!(c, '\n' | '\r') { ' ' } else { c });
        slashes = if c == '\\' { slashes + 1 } else { 0 };
    }
    out
}

fn table_row(out: &mut String, cells: impl IntoIterator<Item = String>) -> bool {
    if !append_bounded(out, "| ") {
        return false;
    }
    for (i, text) in cells.into_iter().enumerate() {
        if (i != 0 && !append_bounded(out, " | ")) || !append_bounded(out, &cell(&text)) {
            return false;
        }
    }
    append_bounded(out, " |\n")
}

fn table_header(out: &mut String, header: &[String]) -> bool {
    append_bounded(out, "\n")
        && table_row(out, header.iter().cloned())
        && (0..header.len()).all(|_| append_bounded(out, "|---"))
        && append_bounded(out, "|\n")
}

fn table(header: &[String], rows: Vec<Vec<String>>) -> String {
    let mut out = String::new();
    if table_header(&mut out, header) && rows.into_iter().all(|r| table_row(&mut out, r)) {
        append_bounded(&mut out, "\n");
    }
    out
}

fn layout_table(ns: &[Node]) -> String {
    // GFM cannot represent spans, mixed header cells or later header rows.
    fn collect(ns: &[Node], rows: &mut Vec<(bool, Vec<String>)>) -> bool {
        for n in ns {
            match n {
                Node::Layout(_) => {}
                Node::Element {
                    name,
                    attrs,
                    children,
                    ..
                } if name == "table-section" => {
                    if get(attrs, "header").is_some() || !collect(children, rows) {
                        return false;
                    }
                }
                Node::Element {
                    name,
                    attrs,
                    children,
                    ..
                } if name == "table-row" => {
                    let header = get(attrs, "header");
                    if get(attrs, "label").is_some()
                        || get(attrs, "labelColSpan").is_some()
                        || header.is_some_and(|v| !matches!(v, Value::Bool(_)))
                        || (!rows.is_empty() && matches!(header, Some(Value::Bool(true))))
                    {
                        return false;
                    }
                    let mut cells = Vec::new();
                    for cell in children {
                        match cell {
                            Node::Layout(_) => {}
                            Node::Element {
                                name,
                                attrs,
                                children,
                                ..
                            } if name == "table-cell" => {
                                if ["rowSpan", "colSpan", "header"]
                                    .iter()
                                    .any(|k| get(attrs, k).is_some())
                                {
                                    return false;
                                }
                                cells.push(body(children));
                            }
                            _ => return false,
                        }
                    }
                    if cells.is_empty()
                        || rows
                            .first()
                            .is_some_and(|(_, row)| row.len() != cells.len())
                    {
                        return false;
                    }
                    rows.push((matches!(header, Some(Value::Bool(true))), cells));
                }
                _ => return false,
            }
        }
        true
    }
    fn records(ns: &[Node], out: &mut String, depth: usize) {
        for n in ns {
            if let Node::Element {
                name,
                attrs,
                children,
                ..
            } = n
            {
                if matches!(name.as_str(), "table-section" | "table-row" | "table-cell") {
                    let indent = "  ".repeat(depth);
                    let fields = ["header", "label", "labelColSpan", "rowSpan", "colSpan"]
                        .iter()
                        .filter_map(|k| get(attrs, k).map(|v| format!("{k}: {}", value(v))))
                        .collect::<Vec<_>>()
                        .join("; ");
                    let kind = name.trim_start_matches("table-");
                    out.push_str(&format!("{indent}- {kind}"));
                    if !fields.is_empty() {
                        out.push_str(&format!(" [{fields}]"));
                    }
                    if kind == "cell" {
                        out.push_str(&format!(
                            ": {}",
                            body(children)
                                .trim()
                                .replace('\n', &format!("\n{indent}  "))
                        ));
                    }
                    out.push('\n');
                    if kind != "cell" {
                        records(children, out, depth + 1);
                    }
                    continue;
                }
            }
            let content = render_node(n);
            if !content.trim().is_empty() {
                out.push_str(&format!("{}- {}\n", "  ".repeat(depth), content.trim()));
            }
        }
    }
    let mut rows = Vec::new();
    if !collect(ns, &mut rows) || rows.is_empty() {
        let mut out = "\n".to_owned();
        records(ns, &mut out, 0);
        out.push('\n');
        return out;
    }
    let width = rows[0].1.len();
    let header = if rows[0].0 {
        rows.remove(0).1
    } else {
        (1..=width).map(|i| format!("Column {i}")).collect()
    };
    table(&header, rows.into_iter().map(|(_, r)| r).collect())
}

fn grid(ns: &[Node]) -> String {
    let items: Vec<_> = ns
        .iter()
        .filter(|n| !matches!(n, Node::Layout(_)))
        .collect();
    if !items.is_empty()
        && items
            .iter()
            .all(|n| named(n, "grid-item") && children(n).iter().any(|c| named(c, "caption")))
    {
        let rows = items
            .iter()
            .map(|n| {
                let cs = children(n);
                let captions = cs
                    .iter()
                    .filter(|c| named(c, "caption"))
                    .map(|c| body(children(c)).trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let rest = cs
                    .iter()
                    .filter(|c| !named(c, "caption"))
                    .map(layout_part)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                vec![captions, rest]
            })
            .collect::<Vec<_>>();
        table(&["항목".into(), "내용".into()], rows)
    } else {
        let parts: Vec<_> = layout_parts(ns).collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("\n{}\n", parts.join("\n\n"))
        }
    }
}

fn row_group(ns: &[Node]) -> String {
    let parts: Vec<_> = layout_parts(ns).collect();
    if parts.is_empty() {
        return String::new();
    }
    if parts.iter().all(|p| !p.contains('\n')) {
        return parts.join(" · ");
    }
    // Flatten compact 2-line label/value cards when placed side-by-side in a row.
    let compact: Option<Vec<String>> = parts
        .iter()
        .map(|p| {
            let lines: Vec<&str> = p.lines().filter(|l| !l.trim().is_empty()).collect();
            if lines.len() <= 2 && p.len() <= 120 {
                Some(lines.join(": "))
            } else {
                None
            }
        })
        .collect();
    if let Some(flat) = compact {
        flat.join(" · ")
    } else {
        format!("\n{}\n", parts.join("\n\n"))
    }
}

fn chart(a: &Attrs) -> String {
    let Some(content) = get(a, "content") else {
        return String::new();
    };
    let o = object(content);
    let x = get(o, "xKey")
        .or_else(|| get(o, "nameKey"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if get(o, "series").is_some_and(|v| !matches!(v, Value::Array(_))) {
        return value(content);
    }
    let series = array(get(o, "series"));
    let data = array(get(o, "data"));
    if x.is_empty() || data.is_empty() || (series.is_empty() && get(o, "valueKey").is_none()) {
        return value(content);
    }
    let mut keys = Vec::new();
    let mut header = vec![get(o, "xAxisLabel").map(value).unwrap_or_else(|| x.clone())];
    let mut specs = Vec::new();
    for s in series {
        let p = object(s);
        if !matches!(s, Value::Object(_)) {
            return value(content);
        }
        let key = get(p, "dataKey")
            .or_else(|| get(o, "valueKey"))
            .and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_default();
        if key.is_empty() {
            return value(content);
        }
        header.push(get(p, "label").map(value).unwrap_or_else(|| key.clone()));
        keys.push(key);
        specs.push((attr(p, "valuePrefix"), attr(p, "valueSuffix")));
    }
    if keys.is_empty() {
        let Some(Value::String(key)) = get(o, "valueKey") else {
            return value(content);
        };
        if key.is_empty() {
            return value(content);
        }
        let key = key.clone();
        header.push(key.clone());
        keys.push(key);
        specs.push((String::new(), String::new()));
    }
    let chart_type = attr(o, "chartType");
    let mut out = if chart_type.is_empty() {
        String::new()
    } else {
        format!("\n**Chart ({chart_type})**\n")
    };
    if !table_header(&mut out, &header) {
        return out;
    }
    for d in data {
        let p = object(d);
        let values = keys
            .iter()
            .zip(&specs)
            .map(|(key, (prefix, suffix))| match get(p, key) {
                Some(Value::Number(n)) => format!("{}{}{}", prefix, clean(n), suffix),
                Some(v) => value(v),
                None => "—".into(),
            });
        if !table_row(
            &mut out,
            std::iter::once(get(p, &x).map(value).unwrap_or_else(|| "—".into())).chain(values),
        ) {
            return out;
        }
    }
    if !append_bounded(&mut out, "\n") {
        return out;
    }
    for k in [
        "axisLabel",
        "valueSuffix",
        "yAxisMin",
        "yAxisMax",
        "xAxisScale",
        "layout",
    ] {
        if let Some(v) = get(o, k) {
            out.push_str(&format!("{k}: {}\n", value(v)));
        }
    }
    // Expose supplemental data rather than silently discarding it.
    for (i, d) in data.iter().enumerate() {
        let extras = object(d)
            .iter()
            .filter(|(k, _)| k != &x && !keys.contains(k))
            .map(|(k, v)| format!("{}: {}", clean(k), value(v)))
            .collect::<Vec<_>>();
        if !extras.is_empty() {
            out.push_str(&format!("Row {}: {}\n", i + 1, extras.join("; ")));
        }
        if !matches!(d, Value::Object(_)) {
            out.push_str(&format!("Row {}: {}\n", i + 1, value(d)));
        }
    }
    for s in series {
        for k in ["band", "axisLabel", "valueFormat"] {
            if let Some(v) = get(object(s), k) {
                out.push_str(&format!(
                    "{} {k}: {}\n",
                    attr(object(s), "dataKey"),
                    value(v)
                ));
            }
        }
    }
    out
}

fn control(_name: &str, a: &Attrs, ns: &[Node]) -> String {
    let b = grouped(ns, " · ");
    if !b.is_empty() {
        return b;
    }
    if let Some(Value::Array(opts)) = get(a, "options") {
        let labels: Vec<String> = opts
            .iter()
            .filter_map(|o| match o {
                Value::Object(fields) => get(fields, "label")
                    .or_else(|| get(fields, "value"))
                    .map(value)
                    .filter(|s| !s.is_empty()),
                other => {
                    let s = value(other);
                    (!s.is_empty()).then_some(s)
                }
            })
            .collect();
        if !labels.is_empty() {
            return labels.join(" · ");
        }
    }
    let min = attr(a, "min");
    let max = attr(a, "max");
    let cur = ["value", "defaultValue"]
        .into_iter()
        .map(|k| attr(a, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    if !min.is_empty() && !max.is_empty() {
        return if cur.is_empty() {
            format!("{min}–{max}")
        } else {
            format!("{cur} ({min}–{max})")
        };
    }
    for key in ["label", "value", "defaultValue", "placeholder", "name"] {
        let v = attr(a, key);
        if !v.is_empty() {
            return v;
        }
    }
    String::new()
}

fn diagram(ns: &[Node]) -> String {
    fn collect(ns: &[Node], labels: &mut Vec<String>) {
        for n in ns {
            if let Node::Element {
                name, children: cs, ..
            } = n
            {
                if matches!(name.as_str(), "text" | "title" | "desc") {
                    let s = body(cs).trim().to_owned();
                    if !s.is_empty() && labels.last().map(String::as_str) != Some(&s) {
                        labels.push(s);
                    }
                } else {
                    collect(cs, labels);
                }
            } else if let Node::Text(t) = n {
                let s = clean(t).trim().to_owned();
                if !s.is_empty() && labels.last().map(String::as_str) != Some(&s) {
                    labels.push(s);
                }
            }
        }
    }
    let mut labels = Vec::new();
    collect(ns, &mut labels);
    if labels.is_empty() {
        return String::new();
    }
    format!("\n> {}\n", labels.join(" · "))
}

fn icon_symbol(name: &str) -> &'static str {
    match name.trim().to_ascii_lowercase().as_str() {
        "arrow-down" | "chevron-down" => "↓",
        "arrow-up" | "chevron-up" => "↑",
        "arrow-right" | "chevron-right" => "→",
        "arrow-left" | "chevron-left" => "←",
        "check" | "check-circle" | "check-circle-2" => "✓",
        "alert" | "alert-triangle" | "alert-circle" | "warning" => "⚠",
        "x" | "x-circle" | "close" => "✕",
        "info" => "ℹ",
        _ => "",
    }
}

pub(super) fn render_node(node: &Node) -> String {
    let Node::Element {
        name,
        attrs: a,
        children: ns,
        block,
    } = node
    else {
        return match node {
            Node::Text(t) | Node::Interpolated(t) | Node::Verbatim(t, _) => clean(t),
            Node::Layout(0) => " ".into(),
            Node::Layout(n) => "\n".repeat(usize::from(*n)),
            Node::Element { .. } => unreachable!(),
        };
    };
    let b = || body(ns);
    let label = || {
        let s = b();
        if s.trim().is_empty() {
            attr(a, "label")
        } else {
            s.trim().to_owned()
        }
    };
    match name.as_str() {
        "grid-item" | "col" | "flow" | "flow-item" | "card" | "box" | "carousel-item" => {
            let title = attr(a, "title");
            let s = render_container_children(ns);
            if title.is_empty() && s.is_empty() {
                String::new()
            } else {
                format!(
                    "\n{}{}\n",
                    if title.is_empty() {
                        String::new()
                    } else {
                        format!("**{title}**\n")
                    },
                    s
                )
            }
        }
        "divider" => "\n\n---\n\n".into(),
        "icon" => icon_symbol(&attr(a, "name")).into(),
        "title" | "bold" | "caption" | "italic" | "strikethrough" | "badge" | "list-item"
        | "math"
            if *block =>
        {
            b()
        }
        "title" | "bold" => format!("**{}**", label()),
        "caption" | "italic" => format!("*{}*", label()),
        "text" if !*block && attr(a, "color") == "secondary" => {
            let s = label();
            if s.contains('\n') || s.starts_with(['*', '`']) {
                s
            } else {
                format!("*{s}*")
            }
        }
        "text" | "label" | "underline" if *block => render_container_children(ns),
        "text" | "label" | "underline" | "escape" => b(),
        "strikethrough" => format!("~~{}~~", label()),
        "badge" => {
            let p = match attr(a, "color").as_str() {
                "success" => "✓ ",
                "warning" => "⚠ ",
                "danger" | "error" => "✕ ",
                _ => "",
            };
            format!("**{p}{}**", label())
        }
        "Link" => {
            let url = get(a, "url").or_else(|| get(a, "href"));
            let mut title = attr(a, "title");
            if title.is_empty() && !block {
                title = label();
            }
            if let Some(Value::String(u)) = url {
                if (u.starts_with("https://") || u.starts_with("http://"))
                    && u.split_once("://")
                        .is_some_and(|(_, r)| !r.is_empty() && !r.starts_with('/'))
                    && !title.chars().any(|c| c.is_control())
                    && !u.chars().any(|c| {
                        c.is_whitespace()
                            || c.is_control()
                            || matches!(c, '(' | ')' | '<' | '>' | '\\')
                    })
                {
                    if title.is_empty() {
                        title = u.clone();
                    }
                    let link = format!(
                        "[{}]({u})",
                        title
                            .replace('\\', "\\\\")
                            .replace('[', "\\[")
                            .replace(']', "\\]")
                    );
                    return if *block {
                        format!("{link}\n\n{}", b())
                    } else {
                        link
                    };
                }
            }
            if *block {
                b()
            } else {
                title
            }
        }
        "row" | "grid" | "list" | "table" | "table-section" | "table-row" | "table-cell"
        | "radio-group" | "carousel"
            if *block =>
        {
            render_container_children(ns)
        }
        "row" => row_group(ns),
        "grid" => grid(ns),
        "list" => grouped(ns, "\n"),
        "radio-group" | "carousel" => control(name, a, ns),
        "list-item" => format!("- {}\n", label().replace('\n', "\n  ")),
        "checkbox" => {
            let v = get(a, "checked").or_else(|| get(a, "defaultChecked"));
            let mark = match v {
                Some(Value::Bool(true)) => "x",
                Some(Value::Bool(false)) | None => " ",
                _ => "?",
            };
            if *block {
                format!("- [{mark}]\n\n{}", b())
            } else {
                format!("- [{mark}] {}\n", label())
            }
        }
        "table" => layout_table(ns),
        "table-section" | "table-row" | "table-cell" => grouped(ns, " · "),
        "Chart" => {
            let mut chart = chart(a);
            if *block && append_bounded(&mut chart, "\n") {
                append_bounded(&mut chart, &render_container_children(ns));
            }
            chart
        }
        "svg" if *block => render_container_children(ns),
        "svg" => diagram(ns),
        "math" => {
            let s = get(a, "value").map(value).unwrap_or_else(b);
            if s.is_empty() {
                String::new()
            } else if matches!(get(a, "block"), Some(Value::Bool(true))) {
                format!("\n$$\n{s}\n$$\n")
            } else {
                format!("${s}$")
            }
        }
        "button" | "slider" | "segmented-control" | "select" | "input" | "textarea" | "radio"
        | "date-picker" | "form" | "pressable" | "popover" | "popover-trigger"
        | "popover-content"
            if *block =>
        {
            render_container_children(ns)
        }
        "button" | "slider" | "segmented-control" | "select" | "input" | "textarea" | "radio"
        | "date-picker" | "form" | "pressable" | "popover" | "popover-trigger"
        | "popover-content" => control(name, a, ns),
        // Do-no-harm default for any unknown or future display element: preserve
        // rendered children cleanly without injecting bracketed placeholder noise.
        _ => {
            let inner = render_container_children(ns);
            if !inner.is_empty() {
                inner
            } else {
                for key in ["title", "label", "text"] {
                    let v = attr(a, key);
                    if !v.is_empty() {
                        return v;
                    }
                }
                String::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(s: &str) -> Node {
        Node::Text(s.into())
    }
    fn s(s: &str) -> Value {
        Value::String(s.into())
    }
    fn e(name: &str, attrs: Vec<(&str, Value)>, children: Vec<Node>) -> Node {
        Node::Element {
            name: name.into(),
            attrs: attrs.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            block: children.iter().any(Node::protected_block),
            children,
        }
    }
    fn obj(fields: Vec<(&str, Value)>) -> Value {
        Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }
    #[test]
    fn selections_and_complex_tables() {
        let project = super::super::render_for_codex_tui;
        for (input, expected) in [
            (
                r#"<radio-group value="b"><radio value="a">A</radio><radio value="b">B</radio></radio-group>"#,
                vec!["A", "B"],
            ),
            (
                r#"<carousel activeIndex={1}><carousel-item>First</carousel-item><carousel-item>Second</carousel-item></carousel>"#,
                vec!["First", "Second"],
            ),
            (
                r#"<table><table-section header><table-row><table-cell colSpan={2}>Heading</table-cell></table-row><table-row><table-cell>Subhead</table-cell></table-row></table-section><table-row label="Record" labelColSpan={2}><table-cell rowSpan={2}>Value</table-cell></table-row></table>"#,
                vec![
                    "header: true",
                    "colSpan: 2",
                    "Heading",
                    "Subhead",
                    "label: Record",
                    "labelColSpan: 2",
                    "rowSpan: 2",
                    "Value",
                ],
            ),
        ] {
            let out = project(input);
            assert!(
                !out.contains("unavailable") && !out.contains("static;"),
                "leaked bracket placeholder: {out}"
            );
            for part in expected {
                assert!(out.contains(part), "missing {part}: {out}");
            }
        }
        // Invisible citation/icon metadata chips render cleanly without bracket leaks.
        assert_eq!(project("보류한다.<MemoryCite />"), "보류한다.");
        assert_eq!(project("<icon name=\"arrow-down\" />"), "↓");
        assert_eq!(project("<icon name=\"unlink\" />"), "");
        // Recognized non-specialized display elements pass children through cleanly (do-no-harm).
        assert_eq!(
            project("<MapWidgetV2 tone=\"info\"><bold>Safe</bold></MapWidgetV2>"),
            "**Safe**"
        );
    }

    #[test]
    fn malformed_chart_metadata_is_disclosed() {
        let project = super::super::render_for_codex_tui;
        let out = project(
            r#"<Chart content={{"nameKey":"name","valueKey":"count","series":"broken","data":[{"name":"A","count":42}]}}/>"#,
        );
        assert!(
            !out.contains("[Chart unavailable") && out.contains("broken") && out.contains("42"),
            "{out}"
        );
    }

    #[test]
    fn row_grid_and_badge() {
        let row = e(
            "row",
            vec![],
            vec![
                e("badge", vec![("color", s("success"))], vec![t("정상")]),
                e("text", vec![("color", s("secondary"))], vec![t("Now")]),
            ],
        );
        assert_eq!(render_node(&row), "**✓ 정상** · *Now*");
        let grid = e(
            "grid",
            vec![],
            vec![e(
                "grid-item",
                vec![],
                vec![
                    e("caption", vec![], vec![t("HEAD")]),
                    e("text", vec![], vec![t("`main`")]),
                ],
            )],
        );
        assert!(render_node(&grid).contains("| HEAD | `main` |"));
    }
    #[test]
    fn charts_keep_sign_zero_null_and_missing() {
        let data = vec![
            obj(vec![
                ("name", s("A")),
                ("count", Value::Number("-2".into())),
            ]),
            obj(vec![("name", s("B")), ("count", Value::Number("0".into()))]),
            obj(vec![("name", s("C")), ("count", Value::Null)]),
            obj(vec![("name", s("D"))]),
        ];
        let content = obj(vec![
            ("chartType", s("bar")),
            ("xKey", s("name")),
            (
                "series",
                Value::Array(vec![obj(vec![
                    ("dataKey", s("count")),
                    ("label", s("Count")),
                    ("valueSuffix", s(" kg")),
                ])]),
            ),
            ("data", Value::Array(data)),
        ]);
        let out = render_node(&e("Chart", vec![("content", content)], vec![]));
        for expected in [
            "Count",
            "| A | -2 kg |",
            "| B | 0 kg |",
            "| C | null |",
            "| D | — |",
        ] {
            assert!(out.contains(expected), "{out}");
        }
    }
    #[test]
    fn table_and_layout() {
        let row = e(
            "table-row",
            vec![],
            vec![
                e("table-cell", vec![], vec![t("A|B")]),
                e("table-cell", vec![], vec![t("6")]),
            ],
        );
        assert!(render_node(&e("table", vec![], vec![row])).contains("| A\\|B | 6 |"));
        // Container indentation (4-6 spaces) is stripped outside fenced code blocks so
        // nested KPI cards never degrade into CommonMark indented code blocks.
        let out = super::super::render_for_codex_tui(
            "<grid><card><col>\n      <caption >Wrapper 진단</caption>\n      <bold>Healthy</bold>\n      <italic>ok</italic>\n</col></card></grid>",
        );
        assert!(
            out.contains("*Wrapper 진단*\n**Healthy**\n*ok*") && !out.contains("    **Healthy**"),
            "{out:?}"
        );
        let fenced = super::super::render_for_codex_tui(
            "<box>\n    | Item | Count |\n    |---|---:|\n    | Done | 6 |\n\n```text\n    code\n```\n</box>",
        );
        assert!(fenced.contains("| Item | Count |\n|---|---:|\n| Done | 6 |"));
        assert!(fenced.contains("\n    code\n"));
    }
    #[test]
    fn static_and_safe_links() {
        let out = render_node(&e(
            "button",
            vec![("onClick", Value::Unknown)],
            vec![t("Details")],
        ));
        assert!(out == "Details" && !out.contains("callback") && !out.contains("static;"));
        let out = render_node(&e(
            "Link",
            vec![("url", Value::Unknown), ("title", s("Details"))],
            vec![],
        ));
        assert!(out == "Details" && !out.contains("](item.url)") && !out.contains("unavailable"));
        let out = render_node(&e("Link", vec![("url", s("javascript:alert(1)"))], vec![]));
        assert!(!out.contains("]("));
        assert_eq!(render_node(&t("a\x1b[31m\x07b")), "a[31mb");
    }
    #[test]
    fn diagram_and_math() {
        let d = e(
            "svg",
            vec![],
            vec![
                e("text", vec![], vec![t("AppHost")]),
                e("text", vec![], vec![t("Turn Assembly")]),
            ],
        );
        let rendered_d = render_node(&d);
        assert!(
            rendered_d.contains("> AppHost · Turn Assembly")
                && !rendered_d.contains("unavailable")
                && !rendered_d.contains("[Diagram]"),
            "{rendered_d}"
        );
        assert_eq!(
            render_node(&e("math", vec![("value", s("x^2"))], vec![])),
            "$x^2$"
        );
        let sl = render_node(&e(
            "slider",
            vec![
                ("min", Value::Number("0".into())),
                ("value", Value::Unknown),
                ("max", Value::Number("3".into())),
            ],
            vec![],
        ));
        assert_eq!(sl, "0–3");
        assert!(render_node(&e(
            "checkbox",
            vec![("checked", Value::Bool(true))],
            vec![t("Done")]
        ))
        .contains("- [x] Done"));
    }
}
