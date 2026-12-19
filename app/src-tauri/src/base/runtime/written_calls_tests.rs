use serde_json::json;

use super::*;

fn offered() -> Vec<ToolSpec> {
    let write = json!({ "type": "object", "additionalProperties": false, "required": ["path", "content"], "properties": {
        "path": { "type": "string" }, "content": { "type": "string" } } });
    let spec = json!({ "type": "object", "additionalProperties": false, "properties": {
        "users": { "type": "string" }, "jobs": { "type": "array", "items": { "type": "string" } }, "count": { "type": "number" } } });
    vec![ToolSpec::admit("write_file", "Writes a file.", &write, true).unwrap(), ToolSpec::admit("write_spec", "Writes the spec.", &spec, true).unwrap()]
}

fn one(text: &str) -> Written {
    let mut found = find(text, &offered());
    assert_eq!(found.len(), 1, "{text}: {found:?}");
    found.remove(0)
}

/// Gemma 4's form as the eval saw it: the server dropped the quote tokens, so `path` is bare, and
/// the file's content is JSON.
#[test]
fn gemma_with_bare_strings_and_json_content() {
    let text = "먼저 뼈대를 만들겠습니다.\n\ncall:write_file{content:{\n  \"en\": {\"a\": \"A, b\"},\n  \"ko\": {\"a\": \"가\"}\n},path:strings.json}<tool_call|>";
    let call = one(text);
    assert_eq!(call.name, "write_file");
    let args = call.arguments.clone().unwrap();
    assert_eq!(args["path"], "strings.json");
    assert_eq!(args["content"], json!({ "en": { "a": "A, b" }, "ko": { "a": "가" } }));
    assert_eq!(removed(text, &[call]), "먼저 뼈대를 만들겠습니다.");
}

#[test]
fn gemma_with_its_tokens_and_quoted_strings() {
    let text = "<|tool_call>call:write_spec{users:<|\"|>Staff, daily<|\"|>,jobs:[<|\"|>a<|\"|>,<|\"|>b<|\"|>],count:3}<tool_call|>";
    let args = one(text).arguments.unwrap();
    assert_eq!(args["users"], "Staff, daily");
    assert_eq!(args["jobs"], json!(["a", "b"]));
    assert_eq!(args["count"], json!(3));
}

/// A bare string with commas runs to the next of the tool's own keys.
#[test]
fn a_bare_string_runs_to_the_next_key() {
    let args = one("call:write_spec{users:Staff, every day, at the desk,count:2}").arguments.unwrap();
    assert_eq!(args["users"], "Staff, every day, at the desk");
    assert_eq!(args["count"], json!(2));
}

#[test]
fn hermes_and_qwen_forms() {
    let args = one("<tool_call>\n{\"name\": \"write_file\", \"arguments\": {\"path\": \"a.json\", \"content\": \"{}\"}}\n</tool_call>").arguments.unwrap();
    assert_eq!(args["path"], "a.json");
    let args = one("<function=write_spec>\n<parameter=users>\nStaff\n</parameter>\n<parameter=count>\n4\n</parameter>\n</function>").arguments.unwrap();
    assert_eq!(args["users"], "Staff");
    assert_eq!(args["count"], json!(4));
}

/// Not calls: a tool that was not offered, an example in a code block, in a code span or a quote,
/// and `call:` inside a sentence.
#[test]
fn examples_and_other_names_are_not_calls() {
    for text in [
        "call:delete_everything{path:/}",
        "예를 들면:\n```\ncall:write_file{path:a,content:b}\n```",
        "이렇게 씁니다: `call:write_file{path:a,content:b}`",
        "> call:write_file{path:a,content:b}",
        "a phone call:write_file{path:a,content:b}",
        "<tool_call>{\"name\": \"rm\", \"arguments\": {}}</tool_call>",
    ] {
        assert!(find(text, &offered()).is_empty(), "{text}");
    }
    // After a closed code block, a call is one again.
    assert_eq!(find("```\nx\n```\ncall:write_spec{count:1}", &offered()).len(), 1);
}

/// A call that cannot be read is still found — so it is answered as a failed call, not shown.
#[test]
fn an_unreadable_call_is_found_with_why() {
    let call = one("call:write_file{content:{\"a\": 1, path:x");
    assert!(call.arguments.is_err());
    let call = one("<tool_call>{\"name\": \"write_file\", \"arguments\": {\"path\": }</tool_call>");
    assert!(call.arguments.is_err());
}

#[test]
fn text_is_held_from_where_a_call_may_begin() {
    assert_eq!(hold_from("hello", 0), 5);
    assert_eq!(hold_from("hello\ncal", 0), 6);
    assert_eq!(hold_from("hello\ncall:write_file{", 3), 6);
    assert_eq!(hold_from("hello <|tool", 0), 6);
    assert_eq!(hold_from("a recall: b", 0), 11);
    assert_eq!(hold_from("hello\n", 2), 6);
}

#[test]
fn a_string_parameter_given_json_is_its_text() {
    let offered = offered();
    let mut args = Map::new();
    args.insert("content".into(), json!({ "a": 1 }));
    args.insert("path".into(), json!("x"));
    strings_as_declared(&mut args, &offered[0]);
    assert_eq!(args["content"], json!("{\n  \"a\": 1\n}"));
    let mut args = Map::new();
    args.insert("jobs".into(), json!(["a"]));
    strings_as_declared(&mut args, &offered[1]);
    assert_eq!(args["jobs"], json!(["a"]), "a list parameter is left as it is");
}
