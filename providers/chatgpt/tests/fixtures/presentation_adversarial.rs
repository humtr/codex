//! Additional independent settled-render semantic and adversarial oracle.
//! Run as a standalone binary without a live account.
#[path = "../../src/presentation.rs"]
mod presentation;

use presentation::render_for_codex_tui;
use std::time::Instant;

fn check(name: &str, input: &str, expect: impl FnOnce(&str) -> bool) -> bool {
    let settled = render_for_codex_tui(input);
    let passed = expect(&settled);
    println!(
        "{} {name}: semantics={passed}",
        if passed { "PASS" } else { "FAIL" }
    );
    if !passed {
        println!("  settled={settled:?}");
    }
    passed
}

fn contains_all(text: &str, expected: &[&str]) -> bool {
    expected.iter().all(|part| text.contains(part))
}

#[cfg_attr(test, test)]
fn main() {
    let mut results = Vec::new();

    // Ordinary source text stays exact, even when it contains recognized names.
    for (name, raw) in [
        (
            "escaped_literal",
            r"Literal: \<badge>literal</badge> after.",
        ),
        (
            "unknown_xml",
            "<example><badge>literal</badge></example> after.",
        ),
        (
            "html_comment",
            "<!-- <badge>literal</badge> -->\nAfter comment.",
        ),
        (
            "double_backtick",
            "Use ``<badge>`literal`</badge>`` then continue.",
        ),
        (
            "list_nested_fence",
            "- Example:\n  ```xml\n  <badge>literal</badge>\n  ```\n\nAfter list.",
        ),
        (
            "literal_indented_gfm_ko",
            "    | 작업 | 완료 건수 |\n    |---|---:|\n    | 구현 | 6 |",
        ),
        (
            "ordinary_gfm_ko",
            "| 작업 | 완료 건수 |\n|---|---:|\n| 구현 | 6 |",
        ),
        (
            "math_literal",
            "Math: $x^{2} + y^{2}$ and \\(a < b\\). End.",
        ),
        (
            "mermaid_fence",
            "```mermaid\nflowchart TD\n A[Input] --> B[Output]\n```\nAfter graph.",
        ),
    ] {
        results.push(check(name, raw, |out| out == raw));
    }

    let selector = r#"<segmented-control options={[{"label":"요약 보기","value":"summary"},{"label":"상세 보기","value":"detail"}]} value={view} onChange={setView}/>"#;
    results.push(check("historical_selector_ko", selector, |out| {
        contains_all(out, &["요약 보기", "상세 보기"])
            && out.to_ascii_lowercase().contains("unknown")
            && !out.contains("<segmented-control")
    }));
    let table = "<table><table-row><table-cell>구현 | 검증</table-cell><table-cell>6</table-cell></table-row></table>";
    results.push(check("gfm_pipe_escape", table, |out| {
        contains_all(out, &["구현 \\| 검증", "6", "|"]) && !out.contains("<table")
    }));
    let chart = r#"<Chart content={{"chartType":"bar","xKey":"name","series":[{"dataKey":"t","label":"Temperature","valueSuffix":" °C"}],"data":[{"name":"A","t":-2},{"name":"B","t":0},{"name":"C","t":null}]}}/>"#;
    results.push(check("chart_labels_units_sign_null", chart, |out| {
        let lower = out.to_ascii_lowercase();
        contains_all(
            out,
            &["Temperature", "°C", "| A |", "-2", "| B |", "0", "| C |"],
        ) && ["null", "missing", "unavailable"]
            .iter()
            .any(|s| lower.contains(s))
            && !out.contains("<Chart")
    }));
    let state = "{@body const [idx, setIdx] = DIL.useState(0)}\n{#if idx === 0}Selected initial{:else}Wrong branch{/if}";
    results.push(check("known_initial_state", state, |out| {
        out.contains("Selected initial") && !out.contains("Wrong branch")
    }));
    let control = "<slider min={0} max={3} value={1}/>";
    results.push(check("static_slider_bounds_default", control, |out| {
        contains_all(out, &["0", "3", "1"]) && out.to_ascii_lowercase().contains("static")
    }));
    let unsafe_link = r#"<Link url="javascript:alert(1)" title="Danger"/>"#;
    results.push(check("unsafe_link", unsafe_link, |out| {
        let lower = out.to_ascii_lowercase();
        out.contains("Danger")
            && !lower.contains("](javascript:")
            && ["unavailable", "unsafe", "unsupported"]
                .iter()
                .any(|s| lower.contains(s))
    }));
    let terminal = r#"<Link url="https://example.org/" title={"Safe\u001b[31mTitle"}/>"#;
    results.push(check("attribute_terminal_escape", terminal, |out| {
        contains_all(out, &["Safe", "Title"]) && !out.contains('\u{1b}') && !out.contains('\u{7}')
    }));
    results.push(check(
        "malformed_element",
        "Prefix <badge>Unclosed 끝",
        |out| contains_all(out, &["Prefix", "Unclosed 끝"]),
    ));
    results.push(check(
        "malformed_chart",
        r#"Prefix <Chart content={{"data":[{"name":"recoverable-label","value":42}"#,
        |out| contains_all(out, &["Prefix", "recoverable-label", "42"]),
    ));

    // Deep and large settled renders retain their public content.
    for (name, raw, sentinel) in [
        (
            "deep_128",
            format!("{}DEEP_VALUE{}", "<box>".repeat(128), "</box>".repeat(128)),
            "DEEP_VALUE",
        ),
        (
            "deep_512",
            format!("{}DEEP_VALUE{}", "<box>".repeat(512), "</box>".repeat(512)),
            "DEEP_VALUE",
        ),
        (
            "large_plain",
            format!("{}LARGE_VALUE", "한😀 A < 5 and {name}.\n".repeat(4096)),
            "LARGE_VALUE",
        ),
        (
            "large_repeated",
            format!("{}LARGE_VALUE", "<badge>한😀</badge> ".repeat(4096)),
            "LARGE_VALUE",
        ),
    ] {
        let t = Instant::now();
        let settled = render_for_codex_tui(&raw);
        let passed = settled.contains(sentinel);
        println!(
            "{} {name}: input_bytes={} settled_bytes={} elapsed_ms={}",
            if passed { "PASS" } else { "FAIL" },
            raw.len(),
            settled.len(),
            t.elapsed().as_millis()
        );
        results.push(passed);
    }

    let passed = results.iter().filter(|&&r| r).count();
    println!("{passed} / {} additional groups passed", results.len());
    if passed != results.len() {
        std::process::exit(1);
    }
}
