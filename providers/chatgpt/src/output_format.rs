//! Request-local output contract. Schema compilation cannot fetch resources;
//! validation never rewrites the completed text or creates another native turn.
use crate::error::{ProviderError, Result};
use jsonschema::{PatternOptions, Retrieve, Uri, Validator};
use serde_json::Value;
use std::borrow::Cow;

const FORMAT_LIMIT: usize = 65_536;
const REGEX_BACKTRACK_LIMIT: usize = 20_000;
const REGEX_SIZE_LIMIT: usize = 1_048_576;
const OBJECT_INSTRUCTION: &str = "[Response output contract]\nThe final answer must be exactly one JSON object, with no Markdown fences or surrounding prose. Keep commentary and reasoning summaries separate from the final answer.";

// Use the supported retriever boundary even with built-in retrieval features
// disabled. Local references resolve within the supplied schema; missing
// resources never cause network or filesystem effects.
struct UnavailableResources;

impl Retrieve for UnavailableResources {
    fn retrieve(
        &self,
        _uri: &Uri<String>,
    ) -> std::result::Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("schema resource unavailable".into())
    }
}

pub enum OutputFormat {
    Text,
    JsonObject,
    JsonSchema {
        validator: Validator,
        instruction: String,
    },
}

fn invalid_format() -> ProviderError {
    ProviderError::bad_request(
        "response_format_invalid",
        "text.format must be a bounded supported output format",
    )
}

fn invalid_output() -> ProviderError {
    ProviderError::unavailable(
        "structured_output_invalid",
        "the completed final answer does not satisfy the requested JSON output contract",
    )
}

impl OutputFormat {
    pub fn parse(body: &Value) -> Result<Self> {
        let text = match body.get("text") {
            None | Some(Value::Null) => return Ok(Self::Text),
            Some(Value::Object(text)) => text,
            _ => return Err(invalid_format()),
        };
        let format = match text.get("format") {
            None | Some(Value::Null) => return Ok(Self::Text),
            Some(Value::Object(format)) => format,
            _ => return Err(invalid_format()),
        };
        let encoded = serde_json::to_string(format).map_err(|_| invalid_format())?;
        if encoded.len() > FORMAT_LIMIT {
            return Err(invalid_format());
        }
        match format.get("type").and_then(Value::as_str) {
            Some("text") if format.len() == 1 => Ok(Self::Text),
            Some("json_object") if format.len() == 1 => Ok(Self::JsonObject),
            Some("json_schema") => {
                if format.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "type" | "name" | "description" | "schema" | "strict"
                    )
                }) || !format
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| {
                        !name.is_empty()
                            && name.len() <= 64
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                    })
                    || format
                        .get("description")
                        .is_some_and(|v| !v.is_null() && !v.is_string())
                    || format
                        .get("strict")
                        .is_some_and(|v| !v.is_null() && !v.is_boolean())
                {
                    return Err(invalid_format());
                }
                let schema = format.get("schema").ok_or_else(invalid_format)?;
                let validator = jsonschema::options()
                    .with_retriever(UnavailableResources)
                    .with_pattern_options(
                        PatternOptions::fancy_regex()
                            .backtrack_limit(REGEX_BACKTRACK_LIMIT)
                            .size_limit(REGEX_SIZE_LIMIT)
                            .dfa_size_limit(REGEX_SIZE_LIMIT),
                    )
                    .build(schema)
                    .map_err(|_| {
                        ProviderError::bad_request(
                            "response_schema_invalid",
                            "the JSON Schema is invalid or references an unavailable resource",
                        )
                    })?;
                Ok(Self::JsonSchema {
                    validator,
                    instruction: format!(
                        "[Response output contract]\nThe final answer must be exactly one JSON value satisfying the requested JSON Schema, with no Markdown fences or surrounding prose. Keep commentary and reasoning summaries separate from the final answer. The following text.format object describes the output contract; do not include that contract itself in the answer:\n{encoded}"
                    ),
                })
            }
            Some("text" | "json_object") | None => Err(invalid_format()),
            Some(_) => Err(ProviderError::bad_request(
                "response_format_unsupported",
                "supported output formats are text, json_object and json_schema",
            )),
        }
    }

    pub fn structured(&self) -> bool {
        !matches!(self, Self::Text)
    }

    /// Only the planner sees the added one-turn instruction. The producer's
    /// original fingerprint, source input identities and committed prefix keep
    /// their existing owners and do not acquire generated instruction items.
    pub fn planning_body<'a>(&self, body: &'a Value) -> Result<Cow<'a, Value>> {
        let instruction = match self {
            Self::Text => return Ok(Cow::Borrowed(body)),
            Self::JsonObject => OBJECT_INSTRUCTION,
            Self::JsonSchema { instruction, .. } => instruction,
        };
        let instructions = match body.get("instructions") {
            None | Some(Value::Null) => instruction.to_owned(),
            Some(Value::String(existing)) => format!("{existing}\n\n{instruction}"),
            _ => {
                return Err(ProviderError::bad_request(
                    "native_input_unsupported",
                    "instructions must be a string",
                ))
            }
        };
        let mut planned = body.clone();
        planned["instructions"] = Value::String(instructions);
        Ok(Cow::Owned(planned))
    }

    pub fn validate_response(&self, response: &Value) -> Result<()> {
        if !self.structured() {
            return Ok(());
        }
        let mut parts = Vec::new();
        for item in response["output"].as_array().ok_or_else(invalid_output)? {
            if item["type"] != "message" || item["phase"] != "final_answer" {
                continue;
            }
            for part in item["content"].as_array().ok_or_else(invalid_output)? {
                if part["type"] != "output_text" {
                    return Err(invalid_output());
                }
                parts.push(part["text"].as_str().ok_or_else(invalid_output)?);
            }
        }
        self.validate_answer(parts.into_iter())
    }

    pub fn validate_answer<'a>(&self, parts: impl Iterator<Item = &'a str>) -> Result<()> {
        if !self.structured() {
            return Ok(());
        }
        let text: String = parts.collect();
        // Reuse the strict JSON reader so duplicate keys cannot silently
        // choose a different value. No fence stripping, trimming or coercion.
        let value = crate::producer::strict_json(text.as_bytes()).map_err(|_| invalid_output())?;
        let valid = match self {
            Self::Text => true,
            Self::JsonObject => value.is_object(),
            Self::JsonSchema { validator, .. } => validator.is_valid(&value),
        };
        if valid {
            Ok(())
        } else {
            Err(invalid_output())
        }
    }
}
