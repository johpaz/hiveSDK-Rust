//! A tool's parameter schema as it goes on the wire: the "flat" JSON Schema every provider accepts.
//!
//! The same normalization the TypeScript Hive applies before every call (`schema-normalizer.ts` and
//! `ensureArrayItems`). MCP servers in particular publish constructions many APIs refuse with a 400:
//!   - `$ref` with `$defs` / `definitions` are expanded in place (capped, for circular references);
//!   - `$schema`, `$id`, `$comment` and `x-*` extensions are dropped;
//!   - an array without `items` gets an open `items: {}` (Gemini and others refuse a bare array).
//!
//! Property NAMES are kept (`properties.x-rate` stays), and so are the values of `enum`, `default`,
//! `const` and `example(s)`: they are data, not schema.
use serde_json::{Map, Value};

const DATA_KEYS: [&str; 5] = ["enum", "default", "const", "example", "examples"];
const DROP_KEYS: [&str; 5] = ["$schema", "$id", "$comment", "$defs", "definitions"];
const MAX_REF_DEPTH: usize = 6;

pub(crate) fn wire_schema(schema: &Value) -> Value {
    if !schema.is_object() {
        return schema.clone();
    }
    ensure_array_items(walk(schema, schema, &mut Vec::new()))
}

/// What llama.cpp would compile into repetitions and regular expressions of a grammar.
const GRAMMAR_LIMITS: [&str; 6] = [
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "pattern",
    "format",
];

/// The same schema without the limits a llama.cpp server compiles into its grammar. It builds one grammar
/// from every tool offered, and a single repetition it finds too large (`"maxLength": 16000`) refuses the
/// whole request: "failed to parse grammar", whatever the person wrote. Nothing is lost by not sending
/// them: the engine checks every call against the tool's full schema before running it.
pub(crate) fn without_grammar_limits(schema: &Value) -> Value {
    match schema {
        Value::Array(items) => items.iter().map(without_grammar_limits).collect(),
        Value::Object(object) => {
            let mut out = Map::new();
            for (key, value) in object {
                if GRAMMAR_LIMITS.contains(&key.as_str()) {
                    continue;
                }
                let value = if DATA_KEYS.contains(&key.as_str()) {
                    value.clone()
                } else if let ("properties", Some(properties)) = (key.as_str(), value.as_object()) {
                    // Names, not keywords: a tool may well have a `pattern` or a `format` argument.
                    Value::Object(
                        properties
                            .iter()
                            .map(|(name, sub)| (name.clone(), without_grammar_limits(sub)))
                            .collect(),
                    )
                } else {
                    without_grammar_limits(value)
                };
                out.insert(key.clone(), value);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn resolve<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    // Only local references; an external one is left unresolved.
    let path = reference.strip_prefix('#')?;
    let mut node = root;
    for raw in path.split('/').filter(|p| !p.is_empty()) {
        let key = raw.replace("~1", "/").replace("~0", "~");
        node = node.as_object()?.get(&key)?;
    }
    Some(node)
}

fn walk(node: &Value, root: &Value, refs: &mut Vec<String>) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(|n| walk(n, root, refs)).collect()),
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                let reference = reference.to_owned();
                let mut siblings = object.clone();
                siblings.remove("$ref");
                let depth = refs.iter().filter(|r| **r == reference).count();
                return match resolve(root, &reference).filter(|t| t.is_object()) {
                    Some(target) if depth < MAX_REF_DEPTH => {
                        let mut merged = target.as_object().cloned().unwrap_or_default();
                        merged.extend(siblings);
                        refs.push(reference);
                        let out = walk(&Value::Object(merged), root, refs);
                        refs.pop();
                        out
                    }
                    // Unresolvable or circular: an open object is safer than a 400.
                    _ => walk(&Value::Object(siblings), root, refs),
                };
            }
            let mut out = Map::new();
            for (key, value) in object {
                if DROP_KEYS.contains(&key.as_str()) || key.starts_with("x-") {
                    continue;
                }
                if DATA_KEYS.contains(&key.as_str()) {
                    out.insert(key.clone(), value.clone());
                } else if key == "properties" && value.is_object() {
                    let props = value
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(name, sub)| (name.clone(), walk(sub, root, refs)))
                        .collect();
                    out.insert(key.clone(), Value::Object(props));
                } else {
                    out.insert(key.clone(), walk(value, root, refs));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn ensure_array_items(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(ensure_array_items).collect()),
        Value::Object(object) => {
            let mut out: Map<String, Value> = object
                .into_iter()
                .map(|(k, v)| (k, ensure_array_items(v)))
                .collect();
            if out.get("type").is_some_and(|t| t == "array") && !out.contains_key("items") {
                out.insert("items".into(), Value::Object(Map::new()));
            }
            Value::Object(out)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::{wire_schema, without_grammar_limits};
    use serde_json::json;

    #[test]
    fn references_are_expanded_and_extensions_dropped_but_names_and_data_kept() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "x-google-identifier": "q",
            "properties": {
                "x-rate": {"type": "number"},
                "when": {"$ref": "#/$defs/date", "description": "the day"},
                "tags": {"type": "array"},
                "mode": {"enum": ["x-a", "b"], "default": {"$ref": "kept as data"}}
            },
            "$defs": {"date": {"type": "string", "x-google-enum-descriptions": ["d"]}}
        });
        assert_eq!(
            wire_schema(&schema),
            json!({
                "type": "object",
                "properties": {
                    "x-rate": {"type": "number"},
                    "when": {"type": "string", "description": "the day"},
                    "tags": {"type": "array", "items": {}},
                    "mode": {"enum": ["x-a", "b"], "default": {"$ref": "kept as data"}}
                }
            })
        );
    }

    #[test]
    fn a_circular_or_missing_reference_ends_in_an_open_object() {
        let schema = json!({"type": "object", "properties": {
            "node": {"$ref": "#/definitions/node"},
            "gone": {"$ref": "#/definitions/nothing", "description": "kept"},
            "far": {"$ref": "https://example.com/s.json"}},
            "definitions": {"node": {"type": "object", "properties": {"next": {"$ref": "#/definitions/node"}}}}});
        let out = wire_schema(&schema);
        assert_eq!(out["properties"]["gone"], json!({"description": "kept"}));
        assert_eq!(out["properties"]["far"], json!({}));
        // Expanded a bounded number of times, then left open.
        let mut node = &out["properties"]["node"];
        let mut depth = 0;
        while let Some(next) = node["properties"].get("next") {
            node = next;
            depth += 1;
        }
        assert_eq!(depth, 6, "{out}");
        assert!(out.get("definitions").is_none());
    }

    #[test]
    fn grammar_limits_go_but_arguments_named_like_them_and_data_stay() {
        let schema = json!({"type":"object","required":["pattern"],"additionalProperties":false,"properties":{
            "pattern":{"type":"string","minLength":1,"maxLength":16000},
            "format":{"type":"string","pattern":"\\S","enum":["a","b"]},
            "tasks":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object",
                "properties":{"n":{"type":"integer","minimum":1,"maximum":9}}}},
            "either":{"anyOf":[{"type":"string","maxLength":5000},{"type":"null"}],"default":{"maxLength":1}}}});
        assert_eq!(
            without_grammar_limits(&schema),
            json!({
            "type":"object","required":["pattern"],"additionalProperties":false,"properties":{
            "pattern":{"type":"string"},
            "format":{"type":"string","enum":["a","b"]},
            "tasks":{"type":"array","items":{"type":"object",
                "properties":{"n":{"type":"integer","minimum":1,"maximum":9}}}},
            "either":{"anyOf":[{"type":"string"},{"type":"null"}],"default":{"maxLength":1}}}})
        );
    }

    #[test]
    fn a_plain_schema_is_unchanged() {
        let schema = json!({"type":"object","additionalProperties":false,"required":["q"],
            "properties":{"q":{"type":"string","minLength":1,"pattern":"^[a-z]+$"}}});
        assert_eq!(wire_schema(&schema), schema);
    }
}
