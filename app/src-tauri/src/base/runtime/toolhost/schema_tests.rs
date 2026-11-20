use super::*;
use serde_json::json;

/// `protocol/schema-cases.json`, the file the server's and the TypeScript validators run too.
const CASES: &str = include_str!("../../../../../../protocol/schema-cases.json");

#[test]
fn every_shared_case() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let root = cases["root"].as_str().unwrap();
    let mut failures = Vec::new();
    for case in cases["schemas"].as_array().unwrap() {
        let ok = Schema::load(&case["schema"]).is_ok();
        if ok != case["ok"].as_bool().unwrap() {
            failures.push(format!("schema {:?}: loaded = {ok}", case["name"]));
        }
    }
    for case in cases["values"].as_array().unwrap() {
        let schema = match Schema::load(&case["schema"]) {
            Ok(schema) => schema,
            Err(e) => {
                failures.push(format!("value {:?}: schema refused: {e}", case["name"]));
                continue;
            }
        };
        let got = schema.validate(&case["value"], root);
        let want = case["error"].as_str().map(str::to_owned);
        if got != want {
            failures.push(format!("value {:?}: got {got:?}, want {want:?}", case["name"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(cases["schemas"].as_array().unwrap().len() >= 50 && cases["values"].as_array().unwrap().len() >= 40);
}

/// The TypeScript twin's refusal sentences (`schema.test.ts`), so a log line reads the same.
#[test]
fn a_refusal_names_the_keyword_and_where_it_is() {
    let problem = |v: Value| Schema::load(&v).unwrap_err().0;
    assert_eq!(problem(json!({ "type": "string", "pattern": "^a" })), "schema: unsupported schema keyword pattern");
    assert_eq!(
        problem(json!({ "type": "object", "additionalProperties": false, "properties": { "a": { "type": "string", "format": "email" } } })),
        "schema.a: unsupported schema keyword format"
    );
    assert_eq!(problem(json!({ "type": "array", "items": { "$ref": "#/x" } })), "schema[]: unsupported schema keyword $ref");
    assert_eq!(problem(json!({ "type": "object", "properties": {} })), "schema: objects must set additionalProperties: false");
    assert_eq!(problem(json!({ "type": "date" })), "schema: unknown type date");
    assert_eq!(problem(json!({ "type": ["string", 5] })), "schema: unknown type 5");
    assert_eq!(problem(json!({ "properties": { "a": true } })), "schema.a: a schema must be an object");
}

#[test]
fn the_schema_is_kept_as_given_for_the_model() {
    let raw = json!({ "type": "object", "additionalProperties": false, "properties": { "n": { "type": "integer", "minimum": 1.0 } } });
    assert_eq!(Schema::load(&raw).unwrap().raw(), &raw);
}

#[test]
fn the_root_path_is_the_callers() {
    let schema = Schema::load(&json!({ "type": "object", "additionalProperties": false, "required": ["a"] })).unwrap();
    assert_eq!(schema.validate(&json!({}), "answer").as_deref(), Some("answer.a is required"));
}

#[test]
fn numbers_are_written_as_javascript_writes_them() {
    for (n, s) in [
        (0.0, "0"),
        (-0.0, "0"),
        (10.0, "10"),
        (1.5, "1.5"),
        (-2.25, "-2.25"),
        (0.1, "0.1"),
        (100.0, "100"),
        (123456789012345680000.0, "123456789012345680000"),
        (1e21, "1e+21"),
        (1.5e300, "1.5e+300"),
        (0.000001, "0.000001"),
        (1e-7, "1e-7"),
        (1.25e-7, "1.25e-7"),
        (9007199254740992.0, "9007199254740992"),
        (f64::MAX, "1.7976931348623157e+308"),
        (5e-324, "5e-324"),
    ] {
        assert_eq!(js_number(n), s, "{n:e}");
    }
}

#[test]
fn a_schema_nested_as_deep_as_json_allows_loads_and_validates() {
    // serde_json refuses to parse deeper than 128; build 100 levels of `items` and check it.
    let mut schema = json!({ "type": "integer" });
    let mut value = json!("x");
    for _ in 0..100 {
        schema = json!({ "type": "array", "items": schema });
        value = json!([value]);
    }
    let schema = Schema::load(&schema).unwrap();
    let error = schema.validate(&value, "arguments").unwrap();
    assert!(error.starts_with("arguments[0][0]") && error.ends_with("must be an integer"), "{error}");
}
