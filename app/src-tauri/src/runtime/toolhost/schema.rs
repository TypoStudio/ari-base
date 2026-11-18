//! The JSON Schema subset tool arguments are written in (P4 plan §1.5) — the Rust twin of
//! `server/schema.js` and `packages/agent-client/src/ask/schema.ts`.
//!
//! Keywords: `type` (one name or a list, `"null"` among them), `properties`, `required`,
//! `additionalProperties` (must be `false`, and must be present on `type: "object"`), `enum`,
//! `minLength`, `maxLength`, `minimum`, `maximum`, `items`, `maxItems`, `description`, `title`.
//! [`Schema::load`] refuses a schema that uses anything else, so a check is never silently
//! skipped; the gate then leaves that tool out of the list rather than offering it unvalidated.
//!
//! [`Schema::validate`] gives, for a schema that loads, the same first error, word for word, as
//! the JavaScript `validate` — that sentence goes back to the model so it can call again.
//!
//! Where this is stricter than the JavaScript twins. Each is a schema the twins accept but that
//! uses something outside the subset, or a keyword value they would read loosely; refusing it is
//! the subset's own rule ("a check is never silently skipped"). `protocol/schema-cases.json`
//! carries one case for each:
//! - every sub-schema must be a JSON object (the twins take `true`, `false`, a number);
//! - `properties` and `items` are checked whatever `type` says (the twins look into
//!   `properties` only when `type` is exactly `"object"`, so `type: ["object", "null"]` or no
//!   `type` at all let `pattern` or `format` through, unchecked);
//! - `type` names are strings (`type: null` and `type: [null]` pass the twins);
//! - each keyword's value has its one shape: lengths and `maxItems` non-negative integers,
//!   `minimum` / `maximum` numbers, `required` a list of strings, `enum` a list of scalars,
//!   `additionalProperties` exactly `false`, `description` / `title` strings, `properties` an
//!   object, `items` one schema. (The server coerces `minLength: "3"` to 3, the TypeScript
//!   twin ignores it; `enum: "abc"` admits `"b"` as a substring in both.)
//!
//! One difference that is not the validator's: `serde_json`'s map is ordered by key, a
//! JavaScript object by insertion (integer-like keys first). With two bad fields in one object
//! the two may name different ones first; with one they agree. The shared cases have one each.

use serde_json::{Map, Value};

/// A schema that is inside the subset. Built only by [`Schema::load`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Schema {
    node: Node,
    /// The schema as given — inside the subset, so it is what a model is shown.
    raw: Value,
}

#[derive(Clone, Debug, PartialEq)]
struct Node {
    types: Vec<Kind>,
    properties: Option<Vec<(String, Node)>>,
    required: Vec<String>,
    choices: Option<Vec<Value>>,
    min_length: Option<f64>,
    max_length: Option<f64>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    items: Option<Box<Node>>,
    max_items: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Object,
    Array,
    String,
    Integer,
    Number,
    Boolean,
    Null,
}

/// Why a schema was refused: the first thing outside the subset, with where it is
/// (`schema`, `schema.title`, `schema.tags[]`) — the TypeScript twin's wording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SchemaError(pub String);

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

const KEYWORDS: [&str; 13] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "enum",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "items",
    "maxItems",
    "description",
    "title",
];

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

impl Schema {
    /// Accept `raw` only if every part of it is inside the subset.
    pub(crate) fn load(raw: &Value) -> Result<Schema, SchemaError> {
        Ok(Schema { node: node(raw, "schema")?, raw: raw.clone() })
    }

    /// The schema as it was given, to declare a tool to a model or to a client.
    pub(crate) fn raw(&self) -> &Value {
        &self.raw
    }

    /// The first thing wrong with `value`, as a sentence a model can act on, or `None`.
    /// `at` names the root (`"arguments"` for a tool call, as the server says).
    pub(crate) fn validate(&self, value: &Value, at: &str) -> Option<String> {
        check(&self.node, value, at)
    }
}

fn node(raw: &Value, at: &str) -> Result<Node, SchemaError> {
    let refuse = |what: String| Err(SchemaError(format!("{at}: {what}")));
    let Some(map) = raw.as_object() else {
        return refuse("a schema must be an object".into());
    };
    if let Some(key) = map.keys().find(|k| !KEYWORDS.contains(&k.as_str())) {
        return refuse(format!("unsupported schema keyword {key}"));
    }
    let named: Vec<&Value> = match map.get("type") {
        None => Vec::new(),
        Some(Value::Array(list)) => list.iter().collect(),
        Some(one) => vec![one],
    };
    let mut types = Vec::new();
    for name in named {
        match kind(name) {
            Some(k) => types.push(k),
            None => return refuse(format!("unknown type {}", shown(name))),
        }
    }
    if map.get("type").and_then(Value::as_str) == Some("object") && !map.contains_key("additionalProperties") {
        return refuse("objects must set additionalProperties: false".into());
    }
    if map.get("additionalProperties").is_some_and(|v| v != &Value::Bool(false)) {
        return refuse("objects must set additionalProperties: false".into());
    }
    for word in ["description", "title"] {
        if map.get(word).is_some_and(|v| !v.is_string()) {
            return refuse(format!("{word} must be a string"));
        }
    }
    let count = |word: &str| -> Result<Option<f64>, SchemaError> {
        match map.get(word) {
            None => Ok(None),
            Some(v) => match v.as_f64() {
                Some(n) if n >= 0.0 && n.fract() == 0.0 => Ok(Some(n)),
                _ => Err(SchemaError(format!("{at}: {word} must be a non-negative integer"))),
            },
        }
    };
    let bound = |word: &str| -> Result<Option<f64>, SchemaError> {
        match map.get(word) {
            None => Ok(None),
            Some(v) => v.as_f64().map(Some).ok_or_else(|| SchemaError(format!("{at}: {word} must be a number"))),
        }
    };
    let required = match map.get("required") {
        None => Vec::new(),
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => {
            list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
        }
        Some(_) => return refuse("required must be a list of names".into()),
    };
    let choices = match map.get("enum") {
        None => None,
        Some(Value::Array(list)) if list.iter().all(|v| !v.is_array() && !v.is_object()) => Some(list.clone()),
        Some(_) => return refuse("enum must be a list of strings, numbers, booleans or null".into()),
    };
    let properties = match map.get("properties") {
        None => None,
        Some(Value::Object(props)) => Some(
            props
                .iter()
                .map(|(name, sub)| Ok((name.clone(), node(sub, &format!("{at}.{name}"))?)))
                .collect::<Result<Vec<_>, SchemaError>>()?,
        ),
        Some(_) => return refuse("properties must be an object".into()),
    };
    let items = match map.get("items") {
        None => None,
        Some(sub) => Some(Box::new(node(sub, &format!("{at}[]"))?)),
    };
    Ok(Node {
        types,
        properties,
        required,
        choices,
        min_length: count("minLength")?,
        max_length: count("maxLength")?,
        minimum: bound("minimum")?,
        maximum: bound("maximum")?,
        items,
        max_items: count("maxItems")?,
    })
}

fn kind(name: &Value) -> Option<Kind> {
    Some(match name.as_str()? {
        "object" => Kind::Object,
        "array" => Kind::Array,
        "string" => Kind::String,
        "integer" => Kind::Integer,
        "number" => Kind::Number,
        "boolean" => Kind::Boolean,
        "null" => Kind::Null,
        _ => return None,
    })
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl Kind {
    fn holds(self, v: &Value) -> bool {
        match self {
            Kind::Object => v.is_object(),
            Kind::Array => v.is_array(),
            Kind::String => v.is_string(),
            Kind::Integer => v.as_f64().is_some_and(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE),
            Kind::Number => v.is_number(),
            Kind::Boolean => v.is_boolean(),
            Kind::Null => v.is_null(),
        }
    }

    fn article(self) -> &'static str {
        match self {
            Kind::Object => "a object",
            Kind::Array => "a array",
            Kind::String => "a string",
            Kind::Integer => "an integer",
            Kind::Number => "a number",
            Kind::Boolean => "a boolean",
            Kind::Null => "null",
        }
    }
}

fn check(s: &Node, value: &Value, at: &str) -> Option<String> {
    if !s.types.is_empty() && !s.types.iter().any(|k| k.holds(value)) {
        let names: Vec<_> = s.types.iter().map(|k| k.article()).collect();
        return Some(format!("{at} must be {}", names.join(" or ")));
    }
    if let Some(choices) = &s.choices {
        if !choices.iter().any(|c| same_value_zero(c, value)) {
            let shown: Vec<_> = choices.iter().map(json_stringify).collect();
            return Some(format!("{at} must be one of {}", shown.join(", ")));
        }
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as f64;
        if s.min_length.is_some_and(|n| length < n) {
            return Some(format!("{at} must be at least {} characters", js_number(s.min_length?)));
        }
        if s.max_length.is_some_and(|n| length > n) {
            return Some(format!("{at} must be at most {} characters", js_number(s.max_length?)));
        }
    }
    if let Some(n) = value.as_f64() {
        if s.minimum.is_some_and(|m| n < m) {
            return Some(format!("{at} must be at least {}", js_number(s.minimum?)));
        }
        if s.maximum.is_some_and(|m| n > m) {
            return Some(format!("{at} must be at most {}", js_number(s.maximum?)));
        }
    }
    if let Some(list) = value.as_array() {
        if s.max_items.is_some_and(|n| list.len() as f64 > n) {
            return Some(format!("{at} must have at most {} items", js_number(s.max_items?)));
        }
        if let Some(items) = &s.items {
            for (i, item) in list.iter().enumerate() {
                if let Some(error) = check(items, item, &format!("{at}[{i}]")) {
                    return Some(error);
                }
            }
        }
    }
    if let Some(object) = value.as_object() {
        return check_object(s, object, at);
    }
    None
}

fn check_object(s: &Node, object: &Map<String, Value>, at: &str) -> Option<String> {
    if let Some(name) = s.required.iter().find(|n| !object.contains_key(n.as_str())) {
        return Some(format!("{at}.{name} is required"));
    }
    for (name, item) in object {
        let sub = s.properties.as_ref().and_then(|p| p.iter().find(|(n, _)| n == name)).map(|(_, sub)| sub);
        let Some(sub) = sub else {
            return Some(format!("{at}.{name} is not a known field"));
        };
        if let Some(error) = check(sub, item, &format!("{at}.{name}")) {
            return Some(error);
        }
    }
    None
}

/// `Array.prototype.includes` on JSON scalars (the only `enum` members a schema may have).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Number(_), _) | (_, Value::Number(_)) => false,
        _ => a == b,
    }
}

/// `JSON.stringify` of an `enum` member.
fn json_stringify(v: &Value) -> String {
    match v.as_f64() {
        Some(n) => js_number(n),
        None => v.to_string(),
    }
}

/// `Number.prototype.toString()` for a finite number (ECMA-262 §6.1.6.1.20), so a bound reads
/// the same here as in the server's message: `10`, `1.5`, `1e+21`, `1e-7`.
pub(crate) fn js_number(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    if x < 0.0 {
        return format!("-{}", js_number(-x));
    }
    // Shortest round-trip digits: "d.ddde±x".
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().unwrap_or(0) + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let sign = if n - 1 < 0 { '-' } else { '+' };
        let (first, rest) = digits.split_at(1);
        let point = if rest.is_empty() { String::new() } else { format!(".{rest}") };
        format!("{first}{point}e{sign}{}", (n - 1).abs())
    }
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
