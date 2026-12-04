//! ChatGPT Desktop model catalog normalization, Codex `model-catalog.json`
//! generation with server-owned context (not dispatch authority).

use crate::config::{ensure_private_dir, random_hex, ModelConfig};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    pub slug: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub supported_efforts: Option<Vec<String>>,
    pub default_effort: Option<String>,
}

const CANONICAL_EFFORT_ORDER: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

fn canonical_catalog_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "zero" => Some("none"),
        "minimal" | "min" | "low" => Some("low"),
        "medium" | "standard" => Some("medium"),
        "high" | "extended" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" | "ultra" => Some("max"),
        _ => None,
    }
}

fn normalize_supported_efforts(arr: &[Value]) -> Vec<String> {
    let present: HashSet<&'static str> = arr
        .iter()
        .filter_map(Value::as_str)
        .filter_map(canonical_catalog_effort)
        .collect();
    CANONICAL_EFFORT_ORDER
        .iter()
        .copied()
        .filter(|effort| present.contains(effort))
        .map(str::to_owned)
        .collect()
}

pub fn catalog_models_from_status(st: &Value) -> Vec<CatalogModel> {
    if st["state"] != "ok" || st["backend_error"].is_string() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(arr) = st.get("models").and_then(Value::as_array) {
        for m in arr {
            let Some(slug) = m
                .get("slug")
                .and_then(Value::as_str)
                .or_else(|| m.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let title = m
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let description = m
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let tags = m
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let supported_efforts = m
                .get("supported_efforts")
                .and_then(Value::as_array)
                .map(|arr| normalize_supported_efforts(arr));
            let default_effort = m
                .get("default_effort")
                .and_then(Value::as_str)
                .and_then(canonical_catalog_effort)
                .map(str::to_owned);
            out.push(CatalogModel {
                slug: slug.to_owned(),
                title,
                description,
                tags,
                supported_efforts,
                default_effort,
            });
        }
    }
    out
}

pub fn fallback_catalog_models(model_cfg: &ModelConfig) -> Vec<CatalogModel> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let candidates = std::iter::once(model_cfg.default.as_str())
        .chain(model_cfg.available.iter().map(String::as_str));
    for slug in candidates {
        let trimmed = slug.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_owned()) {
            continue;
        }
        out.push(CatalogModel {
            slug: trimmed.to_owned(),
            title: None,
            description: None,
            tags: Vec::new(),
            supported_efforts: None,
            default_effort: None,
        });
    }
    out
}

fn is_codex_only_slug(slug: &str) -> bool {
    let lower = slug.to_ascii_lowercase();
    lower.ends_with("-wm") || lower.contains("-codex") || lower.starts_with("codex-")
}

fn is_hidden_catalog_slug(slug: &str, tags: &[String]) -> bool {
    let lower = slug.to_ascii_lowercase();
    tags.iter().any(|t| t.eq_ignore_ascii_case("hidden"))
        || lower.contains("reserved_gate")
        || lower.starts_with("chatgpt_alpha_model_external_access_")
        || lower == "auto"
        || is_codex_only_slug(slug)
}

fn canonical_family_slug(slug: &str) -> String {
    let lower = slug.trim().to_ascii_lowercase();
    if let Some(base) = lower.strip_suffix("-instant") {
        return base.to_owned();
    }
    if let Some(base) = lower.strip_suffix("-thinking") {
        return base.to_owned();
    }
    if let Some(base) = lower.strip_suffix("-t-mini") {
        return format!("{base}-mini");
    }
    lower
}

struct ParsedGptFamily {
    major: u32,
    minor: u32,
    patch: u32,
    minor_present: bool,
    tier: Option<String>,
}

fn parse_gpt_family(family_slug: &str) -> Option<ParsedGptFamily> {
    let rest = family_slug.strip_prefix("gpt-")?;
    let mut nums: Vec<u32> = Vec::new();
    let mut tier_parts: Vec<&str> = Vec::new();
    let mut in_tier = false;
    for part in rest.split('-') {
        if !in_tier {
            let parsed: Option<Vec<u32>> = if part.is_empty() {
                None
            } else {
                part.split('.')
                    .map(|seg| {
                        if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) {
                            seg.parse::<u32>().ok()
                        } else {
                            None
                        }
                    })
                    .collect()
            };
            if let Some(seg_nums) = parsed {
                nums.extend(seg_nums);
                continue;
            }
            in_tier = true;
        }
        if !part.is_empty() {
            tier_parts.push(part);
        }
    }
    let &major = nums.first()?;
    let minor_present = nums.len() > 1;
    let minor = nums.get(1).copied().unwrap_or(0);
    let patch = nums.get(2).copied().unwrap_or(0);
    let tier = if tier_parts.is_empty() {
        None
    } else {
        Some(tier_parts.join("-"))
    };
    Some(ParsedGptFamily {
        major,
        minor,
        patch,
        minor_present,
        tier,
    })
}

fn capitalize_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn canonical_display_name(family_slug: &str, raw_title: Option<&str>) -> String {
    if let Some(parsed) = parse_gpt_family(family_slug) {
        let mut base = if parsed.patch > 0 {
            format!("GPT-{}.{}.{}", parsed.major, parsed.minor, parsed.patch)
        } else if parsed.minor_present {
            format!("GPT-{}.{}", parsed.major, parsed.minor)
        } else {
            format!("GPT-{}", parsed.major)
        };
        if let Some(tier) = parsed.tier.as_deref() {
            match tier {
                "pro" => base.push_str(" Pro"),
                "mini" => base.push_str(" Mini"),
                other => {
                    for word in other.split('-') {
                        if !word.is_empty() {
                            base.push(' ');
                            base.push_str(&capitalize_word(word));
                        }
                    }
                }
            }
        }
        return base;
    }
    raw_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| family_slug.to_owned())
}

fn family_sort_key(
    family_slug: &str,
) -> (
    u8,
    std::cmp::Reverse<u32>,
    std::cmp::Reverse<u32>,
    std::cmp::Reverse<u32>,
    u8,
    &str,
) {
    use std::cmp::Reverse;
    if let Some(parsed) = parse_gpt_family(family_slug) {
        let tier_rank = match parsed.tier.as_deref() {
            None => 0,
            Some("pro") => 1,
            Some("mini") => 2,
            Some(_) => 3,
        };
        (
            0,
            Reverse(parsed.major),
            Reverse(parsed.minor),
            Reverse(parsed.patch),
            tier_rank,
            family_slug,
        )
    } else {
        (1, Reverse(0), Reverse(0), Reverse(0), 0, family_slug)
    }
}

fn is_non_thinking_slug(slug: &str) -> bool {
    let lower = slug.to_ascii_lowercase();
    lower.contains("instant") || lower == "research"
}

fn normalize_catalog_default_effort(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "zero" => "none",
        "minimal" | "min" | "low" => "low",
        "high" | "extended" => "high",
        "xhigh" => "xhigh",
        "max" | "ultra" => "max",
        _ => "medium",
    }
}

fn effort_level_entry(effort: &str) -> Option<Value> {
    let description = match effort {
        "none" => "Direct response without extended thinking",
        "low" => "Lighter reasoning for fast replies",
        "medium" => "Balanced speed and reasoning depth",
        "high" => "Greater reasoning depth for complex tasks",
        "xhigh" => "Extra high reasoning depth for hard tasks",
        "max" => "Maximum ChatGPT reasoning depth",
        _ => return None,
    };
    Some(json!({ "effort": effort, "description": description }))
}

fn standard_reasoning_levels(include_none: bool) -> Value {
    let efforts: Vec<&str> = CANONICAL_EFFORT_ORDER
        .iter()
        .copied()
        .filter(|&e| include_none || e != "none")
        .collect();
    Value::Array(efforts.into_iter().filter_map(effort_level_entry).collect())
}

fn resolve_picker_efforts<'a>(
    picker_efforts: Option<&'a [String]>,
    picker_default: Option<&'a str>,
    cfg_default: &'a str,
    allow_none: bool,
) -> (&'a str, Value) {
    let Some(efforts) = picker_efforts else {
        let eff = if !allow_none && cfg_default == "none" {
            "medium"
        } else {
            cfg_default
        };
        return (eff, standard_reasoning_levels(allow_none));
    };
    let filtered: Vec<&str> = efforts
        .iter()
        .map(String::as_str)
        .filter(|&e| allow_none || e != "none")
        .collect();
    let has_thinking = filtered.iter().any(|&e| e != "none");
    if !has_thinking {
        return ("none", json!([]));
    }
    let chosen_default = if filtered.contains(&cfg_default) {
        cfg_default
    } else if let Some(def) = picker_default.filter(|d| filtered.contains(d)) {
        def
    } else {
        filtered
            .iter()
            .copied()
            .find(|&e| e != "none")
            .unwrap_or("none")
    };
    let levels = Value::Array(
        filtered
            .into_iter()
            .filter_map(effort_level_entry)
            .collect(),
    );
    (chosen_default, levels)
}

struct CatalogEntrySpec<'a> {
    slug: &'a str,
    display_name: &'a str,
    description: &'a str,
    default_effort: &'a str,
    supported_efforts: Value,
    visibility: &'a str,
    priority: i64,
}

fn make_catalog_entry(spec: CatalogEntrySpec<'_>) -> Value {
    json!({
        "slug": spec.slug,
        "display_name": spec.display_name,
        "description": spec.description,
        "default_reasoning_level": spec.default_effort,
        "supported_reasoning_levels": spec.supported_efforts,
        "shell_type": "unified_exec",
        "visibility": spec.visibility,
        "supported_in_api": true,
        "priority": spec.priority,
        "base_instructions": "",
        "supports_reasoning_summaries": true,
        "supports_reasoning_summary_parameter": true,
        "default_reasoning_summary": "auto",
        "support_verbosity": false,
        "truncation_policy": { "mode": "tokens", "limit": 10000 },
        "input_modalities": ["text", "image"],
        "experimental_supported_tools": []
    })
}

/// Validate explicit HTTP intent without converting missing values to defaults.
pub fn selection_intent(
    model: &Value,
    effort: &Value,
) -> crate::error::Result<(Option<String>, Option<String>)> {
    fn field<'a>(value: &'a Value, code: &'static str) -> crate::error::Result<Option<&'a str>> {
        if value.is_null() {
            return Ok(None);
        }
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Some)
            .ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    code,
                    "explicit selection must be a nonempty string",
                )
            })
    }
    let model = field(model, "invalid_model")?.map(str::to_owned);
    let effort = validate_reasoning_effort(field(effort, "invalid_reasoning_effort")?)?;
    Ok((model, effort))
}

pub fn validate_reasoning_effort(raw: Option<&str>) -> crate::error::Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "none"
            | "zero"
            | "minimal"
            | "min"
            | "low"
            | "medium"
            | "standard"
            | "high"
            | "extended"
            | "xhigh"
            | "max"
            | "ultra"
    ) {
        Ok(Some(lower))
    } else {
        Err(crate::error::ProviderError::bad_request(
            "invalid_reasoning_effort",
            format!("unsupported reasoning_effort '{trimmed}'"),
        ))
    }
}

pub fn build_codex_model_catalog(
    models: &[CatalogModel],
    model_cfg: &ModelConfig,
    parallel_tool_calls: bool,
) -> Value {
    struct FamilyGroup {
        title: Option<String>,
        description: Option<String>,
        has_non_instant: bool,
        supported_efforts: Option<Vec<String>>,
        default_effort: Option<String>,
    }

    let mut families: BTreeMap<String, FamilyGroup> = BTreeMap::new();
    let mut raw_models: Vec<CatalogModel> = Vec::new();
    let mut seen_raw = HashSet::new();

    for m in models {
        let slug = m.slug.trim();
        if slug.is_empty() || !seen_raw.insert(slug.to_owned()) {
            continue;
        }
        raw_models.push(CatalogModel {
            slug: slug.to_owned(),
            title: m.title.clone(),
            description: m.description.clone(),
            tags: m.tags.clone(),
            supported_efforts: m.supported_efforts.clone(),
            default_effort: m.default_effort.clone(),
        });

        if is_hidden_catalog_slug(slug, &m.tags) {
            continue;
        }
        let family = canonical_family_slug(slug);
        let non_instant = !is_non_thinking_slug(slug);
        let group = families
            .entry(family.clone())
            .or_insert_with(|| FamilyGroup {
                title: m.title.clone(),
                description: m.description.clone(),
                has_non_instant: non_instant,
                supported_efforts: m.supported_efforts.clone(),
                default_effort: m.default_effort.clone(),
            });
        if group.title.is_none() && m.title.is_some() {
            group.title = m.title.clone();
        }
        if group.description.is_none() && m.description.is_some() {
            group.description = m.description.clone();
        }
        group.has_non_instant |= non_instant;
        if group.supported_efforts.is_none() && m.supported_efforts.is_some() {
            group.supported_efforts = m.supported_efforts.clone();
        }
        if group.default_effort.is_none() && m.default_effort.is_some() {
            group.default_effort = m.default_effort.clone();
        }
        if slug.eq_ignore_ascii_case(&family) {
            if m.description.is_some() {
                group.description = m.description.clone();
            }
            if m.supported_efforts.is_some() {
                group.supported_efforts = m.supported_efforts.clone();
            }
            if m.default_effort.is_some() {
                group.default_effort = m.default_effort.clone();
            }
        }
    }

    let mut sorted_families: Vec<(String, FamilyGroup)> = families.into_iter().collect();
    sorted_families.sort_by(|a, b| family_sort_key(&a.0).cmp(&family_sort_key(&b.0)));

    let default_effort = normalize_catalog_default_effort(&model_cfg.reasoning_effort);
    let mut entries = Vec::new();
    let mut emitted_slugs = HashSet::new();

    for (family_slug, group) in &sorted_families {
        let priority = (entries.len() + 1) as i64;
        let display_name = canonical_display_name(family_slug, group.title.as_deref());
        let description = group
            .description
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("ChatGPT Desktop model ({family_slug})"));
        let is_pro = family_slug.ends_with("-pro");
        let (eff_default, supported_efforts) =
            if !group.has_non_instant || family_slug == "research" {
                ("none", json!([]))
            } else {
                resolve_picker_efforts(
                    group.supported_efforts.as_deref(),
                    group.default_effort.as_deref(),
                    default_effort,
                    !is_pro,
                )
            };
        emitted_slugs.insert(family_slug.clone());
        entries.push(make_catalog_entry(CatalogEntrySpec {
            slug: family_slug,
            display_name: &display_name,
            description: &description,
            default_effort: eff_default,
            supported_efforts,
            visibility: "list",
            priority,
        }));
    }

    let mut hidden_idx = 0i64;
    for m in &raw_models {
        let lower = m.slug.to_ascii_lowercase();
        if emitted_slugs.contains(&lower) || !emitted_slugs.insert(m.slug.clone()) {
            continue;
        }
        hidden_idx += 1;
        let display_name = m
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&m.slug);
        let description = m
            .description
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("ChatGPT Desktop model ({})", m.slug));
        let (eff_default, supported_efforts) = if is_non_thinking_slug(&m.slug) {
            ("none", json!([]))
        } else {
            resolve_picker_efforts(
                m.supported_efforts.as_deref(),
                m.default_effort.as_deref(),
                default_effort,
                !lower.ends_with("-pro")
                    && !lower.ends_with("-thinking")
                    && !lower.ends_with("-t-mini"),
            )
        };
        entries.push(make_catalog_entry(CatalogEntrySpec {
            slug: &m.slug,
            display_name,
            description: &description,
            default_effort: eff_default,
            supported_efforts,
            visibility: "hide",
            priority: 100 + hidden_idx,
        }));
    }

    let mut catalog = json!({ "models": entries });
    normalize_catalog(&mut catalog, parallel_tool_calls);
    catalog
}

pub fn normalize_catalog(catalog: &mut Value, supported: bool) {
    if let Some(models) = catalog.get_mut("models").and_then(Value::as_array_mut) {
        for model in models.iter_mut().filter_map(Value::as_object_mut) {
            for key in [
                "context_window",
                "max_context_window",
                "auto_compact_token_limit",
                "effective_context_window_percent",
            ] {
                model.remove(key);
            }
            model.insert("supports_parallel_tool_calls".into(), json!(supported));
        }
    }
}

pub fn sync_model_catalog_file(path: &Path, catalog: &Value) -> io::Result<()> {
    let mut encoded = serde_json::to_vec_pretty(catalog)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    encoded.push(b'\n');
    if let Ok(existing) = fs::read(path) {
        if existing == encoded {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent).map_err(|err| io::Error::other(err.to_string()))?;
    }
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        random_hex(4).map_err(|err| io::Error::other(err.to_string()))?
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let write_res = file.write_all(&encoded).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn sync_catalog_from_status(
    catalog_path: Option<&Path>,
    st: &Value,
    model_cfg: &ModelConfig,
    parallel_tool_calls: bool,
) {
    if catalog_path.is_some() && st["host_running"] != false {
        let _ = catalog_from_status(catalog_path, st, model_cfg, parallel_tool_calls);
    }
}

// Display and persistence use the same normalized live catalog, even when
// persistence is unavailable or the stopped host supplied fallback models.
pub fn catalog_from_status(
    catalog_path: Option<&Path>,
    st: &Value,
    model_cfg: &ModelConfig,
    parallel_tool_calls: bool,
) -> Option<Value> {
    let models = catalog_models_from_status(st);
    if models.is_empty() {
        return None;
    }
    let catalog = build_codex_model_catalog(&models, model_cfg, parallel_tool_calls);
    if let Some(path) = catalog_path.filter(|_| st["host_running"] != false) {
        if let Err(err) = sync_model_catalog_file(path, &catalog) {
            eprintln!(
                "chatgpt-provider: warning: failed to update {}: {err}",
                path.display()
            );
        }
    }
    Some(catalog)
}
