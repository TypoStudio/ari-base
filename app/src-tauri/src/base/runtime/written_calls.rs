//! Tool calls a model wrote into its text instead of the reply's native field — read, for the
//! built-in model only (`managed_http`), and run through the same checks and gate as any call.
//!
//! The models the app ships (Gemma 4) sometimes write a call as text: the server's grammar engages
//! only after the model's own call token, and a model that writes the call without it leaves the
//! whole call in the reply's text. Those calls are read here (accepted risk S-54, security review
//! §8): only a call that stands at a line's start outside a code block, a quote or an inline code
//! span, naming a tool the request offered. What is read is a
//! name and arguments; the loop then makes the same checks (`toolloop::admissible`), the same
//! budget and the same gate (approval included) as for a structured call. A call that cannot be
//! read is answered as a failed call — the model is asked to call again — and its text is not shown.
//!
//! The forms: Gemma 4's `call:<name>{key:value,…}` (with or without its `<|tool_call>` …
//! `<tool_call|>` tokens; string values in `<|"|>` or, when the server drops those tokens, bare),
//! Hermes / Qwen `<tool_call>{"name": …, "arguments": …}</tool_call>`, and Qwen's
//! `<function=<name>><parameter=<key>>value</parameter></function>`.

use serde_json::{Map, Value};

use super::toolhost::ToolSpec;

/// Gemma's string quote, as its template writes it.
const QUOTE: &str = "<|\"|>";
const GEMMA_OPEN: &str = "<|tool_call>";
const GEMMA_CLOSE: &str = "<tool_call|>";
const GEMMA_CALL: &str = "call:";
const HERMES_OPEN: &str = "<tool_call>";
const HERMES_CLOSE: &str = "</tool_call>";
const FUNCTION_OPEN: &str = "<function=";
const FUNCTION_CLOSE: &str = "</function>";

/// One call found in a reply's text: where it stands (bytes, so the text can be shown without it)
/// and what it says — its arguments, or why they could not be read.
#[derive(Debug, PartialEq)]
pub(crate) struct Written {
    pub start: usize,
    pub end: usize,
    pub name: String,
    pub arguments: Result<Map<String, Value>, String>,
}

/// Where a written call may begin in `text`, for a reply being streamed: the first opening of one
/// at or after `from` — or, when the text ends in what may become one, where that begins. What is
/// before it may be shown now; what is after waits for the reply's end.
pub(crate) fn hold_from(text: &str, from: usize) -> usize {
    let mut at = text.len();
    for open in [GEMMA_OPEN, HERMES_OPEN, FUNCTION_OPEN] {
        if let Some(i) = text.get(from..).and_then(|t| t.find(open)) {
            at = at.min(from + i);
        }
        // A text that ends in the start of one.
        for n in (1..open.len()).rev() {
            if text.len() >= from + n && text.ends_with(&open[..n]) {
                at = at.min(text.len() - n);
                break;
            }
        }
    }
    // `call:` after anything but a letter, a digit or `_`, followed by a name or by nothing yet.
    let bytes = text.as_bytes();
    for p in from..at {
        if bytes[p] != b'c' || (p > 0 && (bytes[p - 1].is_ascii_alphanumeric() || bytes[p - 1] == b'_')) {
            continue;
        }
        let rest = &text[p..];
        let held = match rest.strip_prefix(GEMMA_CALL) {
            Some(after) => after.is_empty() || after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'),
            None => GEMMA_CALL.starts_with(rest),
        };
        if held {
            at = p;
            break;
        }
    }
    at.max(from).min(text.len())
}

/// The calls written in `text` that name one of `offered`, in order. A call in a code block, a
/// quote or an inline code span is an example, not a call; so is one that does not stand at a
/// line's start.
pub(crate) fn find(text: &str, offered: &[ToolSpec]) -> Vec<Written> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some((start, form)) = next_opening(text, at) else { break };
        let written = if example(text, start) { None } else { read(text, start, form, offered) };
        match written {
            Some(written) => {
                at = written.end.max(start + 1);
                found.push(written);
            }
            None => at = start + 1,
        }
        while !text.is_char_boundary(at) && at < text.len() {
            at += 1;
        }
    }
    found
}

/// `text` without the spans of `calls`, trimmed.
pub(crate) fn removed(text: &str, calls: &[Written]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for call in calls {
        out.push_str(&text[from..call.start]);
        from = call.end;
    }
    out.push_str(&text[from..]);
    out.trim().to_string()
}

/// The offered tool a code block in `text` stands for a call of — never run (an example is not a
/// call), only named, so the model can be told that it ran nothing: a block holding `call:<name>{`
/// or `<tool_call>` naming one, a JSON object `{"<name>": {…}}`, a JSON object under a `//` comment
/// naming the tool, or a JSON object whose keys are one tool's own and hold every key it requires
/// (`//` comment lines left out).
pub(crate) fn fenced(text: &str, offered: &[ToolSpec]) -> Option<String> {
    let mut blocks = Vec::new();
    let mut open: Option<usize> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let fence = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");
        if fence {
            match open.take() {
                Some(from) => blocks.push(&text[from..at]),
                None => open = Some(at + line.len()),
            }
        }
        at += line.len();
    }
    if let Some(from) = open {
        blocks.push(&text[from..]);
    }
    for block in blocks {
        let block = block.trim();
        for opening in [GEMMA_CALL, HERMES_OPEN, FUNCTION_OPEN] {
            if let Some(i) = block.find(opening) {
                let rest = &block[i + opening.len()..];
                let rest = rest.trim_start_matches(|c: char| c == '{' || c == '"' || c.is_whitespace()).trim_start_matches("\"name\"").trim_start_matches([':', ' ', '"']);
                if let Some(spec) = offered.iter().find(|s| rest.starts_with(s.name.as_str())) {
                    return Some(spec.name.as_str().to_string());
                }
            }
        }
        // JSON with comments ("// 1. write_spec 호출"): the comment may name the tool.
        let comment = |line: &str| line.trim_start().starts_with("//");
        let named = block.lines().filter(|line| comment(line)).find_map(|line| offered.iter().find(|s| line.contains(s.name.as_str())));
        let json: String = block.lines().filter(|line| !comment(line)).collect::<Vec<_>>().join("\n");
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&json) else { continue };
        if let Some(spec) = named {
            return Some(spec.name.as_str().to_string());
        }
        if object.len() == 1 {
            let (key, value) = object.iter().next().expect("one");
            if value.is_object() {
                if let Some(spec) = offered.iter().find(|s| s.name.as_str() == key.as_str()) {
                    return Some(spec.name.as_str().to_string());
                }
            }
        }
        let shaped = offered.iter().find(|spec| {
            let schema = spec.input_schema.raw();
            let Some(properties) = schema["properties"].as_object() else { return false };
            let required: Vec<&str> = schema["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            !object.is_empty() && object.keys().all(|k| properties.contains_key(k)) && required.iter().all(|r| object.contains_key(*r)) && (!required.is_empty() || object.len() >= 2)
        });
        if let Some(spec) = shaped {
            return Some(spec.name.as_str().to_string());
        }
    }
    None
}

/// Each argument as its schema declares it, where a model gave it in another type it plainly
/// stands for: a string given a list, an object, a number or a yes/no (a file's JSON written as
/// JSON) becomes that text; a yes/no given as `"true"`/`"false"` and a number given as digits
/// become those — through objects and lists, as deep as the schema goes. Anything else is left for
/// the schema check to refuse.
pub(crate) fn as_declared(arguments: &mut Map<String, Value>, spec: &ToolSpec) {
    let schema = spec.input_schema.raw();
    for (key, value) in arguments.iter_mut() {
        settle(value, &schema["properties"][key.as_str()]);
    }
}

fn settle(value: &mut Value, schema: &Value) {
    let declared: Vec<&str> = match &schema["type"] {
        Value::String(one) => vec![one.as_str()],
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
        _ => return,
    };
    let takes = |t: &str| declared.contains(&t);
    match value {
        Value::Object(map) if takes("object") => {
            for (key, item) in map.iter_mut() {
                settle(item, &schema["properties"][key.as_str()]);
            }
            return;
        }
        Value::Array(items) if takes("array") => {
            for item in items.iter_mut() {
                settle(item, &schema["items"]);
            }
            return;
        }
        Value::String(_) if takes("string") => return,
        Value::Number(_) if takes("number") || takes("integer") => return,
        Value::Bool(_) if takes("boolean") => return,
        Value::Null => return,
        _ => {}
    }
    let settled = if takes("string") {
        match value {
            Value::Object(_) | Value::Array(_) => serde_json::to_string_pretty(value).ok().map(Value::String),
            Value::Number(n) => Some(Value::String(n.to_string())),
            Value::Bool(b) => Some(Value::String(b.to_string())),
            _ => None,
        }
    } else if let Value::String(text) = value {
        let text = text.trim();
        if takes("boolean") && matches!(text, "true" | "false") {
            Some(Value::Bool(text == "true"))
        } else if takes("number") || takes("integer") {
            text.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map(|n| {
                // An integer as one.
                if n.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 9e15) { Value::from(n.as_f64().unwrap_or_default() as i64) } else { Value::Number(n) }
            })
        } else {
            None
        }
    } else {
        None
    };
    if let Some(settled) = settled {
        *value = settled;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Gemma,
    Hermes,
    Function,
}

/// The next place at or after `at` where a call may be written, and its form.
fn next_opening(text: &str, at: usize) -> Option<(usize, Form)> {
    let rest = &text[at..];
    let mut best: Option<(usize, Form)> = None;
    let mut consider = |i: Option<usize>, form: Form| {
        if let Some(i) = i {
            if best.is_none_or(|(b, _)| at + i < b) {
                best = Some((at + i, form));
            }
        }
    };
    consider(rest.find(GEMMA_OPEN), Form::Gemma);
    consider(rest.find(HERMES_OPEN), Form::Hermes);
    consider(rest.find(FUNCTION_OPEN), Form::Function);
    // `call:` at a line's start (after spaces), or within a line when the call's closing token
    // follows it — never inside a word.
    for (i, _) in rest.match_indices(GEMMA_CALL) {
        let p = at + i;
        let before = &text[..p];
        if before.ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let line_start = before.trim_end_matches([' ', '\t']).is_empty() || before.trim_end_matches([' ', '\t']).ends_with('\n');
        if line_start || text[p..].contains(GEMMA_CLOSE) {
            consider(Some(i), Form::Gemma);
            break;
        }
    }
    best
}

/// Whether the call at `start` is an example: inside a fenced code block, an inline code span or a
/// quoted line.
fn example(text: &str, start: usize) -> bool {
    let before = &text[..start];
    let fences = before.lines().filter(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")).count();
    if fences % 2 == 1 {
        return true;
    }
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    line.matches('`').count() % 2 == 1 || line.trim_start().starts_with('>')
}

fn read(text: &str, start: usize, form: Form, offered: &[ToolSpec]) -> Option<Written> {
    match form {
        Form::Gemma => read_gemma(text, start, offered),
        Form::Hermes => read_hermes(text, start, offered),
        Form::Function => read_function(text, start, offered),
    }
}

fn spec<'s>(offered: &'s [ToolSpec], name: &str) -> Option<&'s ToolSpec> {
    offered.iter().find(|t| t.name.as_str() == name)
}

fn read_gemma(text: &str, start: usize, offered: &[ToolSpec]) -> Option<Written> {
    let mut i = start;
    if text[i..].starts_with(GEMMA_OPEN) {
        i += GEMMA_OPEN.len();
        i += text[i..].len() - text[i..].trim_start().len();
    }
    if !text[i..].starts_with(GEMMA_CALL) {
        return None;
    }
    i += GEMMA_CALL.len();
    let name_len = text[i..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(text.len() - i);
    let name = &text[i..i + name_len];
    let spec = spec(offered, name)?;
    i += name_len;
    if !text[i..].starts_with('{') {
        return None;
    }
    // The call ends at its closing token, else where the reply does.
    let close = text[i..].find(GEMMA_CLOSE).map(|c| i + c);
    let body_end = close.unwrap_or(text.len());
    let end = close.map_or(text.len(), |c| c + GEMMA_CLOSE.len());
    let mut parser = Gemma { text: &text[..body_end], at: i };
    let arguments = parser.top(spec.input_schema.raw()).and_then(|map| {
        let rest = parser.text[parser.at..].trim();
        if rest.is_empty() { Ok(map) } else { Err(format!("text after the call's closing brace: {:?}", clip(rest))) }
    });
    let arguments = if close.is_none() && arguments.is_err() { Err("the call was cut off before its end".into()) } else { arguments };
    Some(Written { start, end, name: name.to_string(), arguments })
}

fn read_hermes(text: &str, start: usize, offered: &[ToolSpec]) -> Option<Written> {
    let body_start = start + HERMES_OPEN.len();
    let close = text[body_start..].find(HERMES_CLOSE).map(|c| body_start + c);
    let body = text[body_start..close.unwrap_or(text.len())].trim();
    let end = close.map_or(text.len(), |c| c + HERMES_CLOSE.len());
    // A `<function=…>` form inside: read as that.
    if body.starts_with(FUNCTION_OPEN) {
        let inner = start + HERMES_OPEN.len() + text[body_start..].find(FUNCTION_OPEN)?;
        let mut written = read_function(text, inner, offered)?;
        written.start = start;
        written.end = end.max(written.end);
        return Some(written);
    }
    let value: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(e) => {
            // The name, read without the rest, says whether it was meant for one of ours.
            let name = body.split("\"name\"").nth(1)?.split('"').nth(1)?.to_string();
            spec(offered, &name)?;
            return Some(Written { start, end, name, arguments: Err(e.to_string()) });
        }
    };
    let name = value["name"].as_str()?.to_string();
    spec(offered, &name)?;
    let arguments = match &value["arguments"] {
        Value::Object(map) => Ok(map.clone()),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err("arguments must be one JSON object".into()),
            Err(e) => Err(e.to_string()),
        },
        Value::Null => Ok(Map::new()),
        _ => Err("arguments must be one JSON object".into()),
    };
    Some(Written { start, end, name, arguments })
}

fn read_function(text: &str, start: usize, offered: &[ToolSpec]) -> Option<Written> {
    let name_start = start + FUNCTION_OPEN.len();
    let name_end = name_start + text[name_start..].find('>')?;
    let name = text[name_start..name_end].trim().to_string();
    let spec = spec(offered, &name)?;
    let close = text[name_end..].find(FUNCTION_CLOSE).map(|c| name_end + c);
    let end = close.map_or(text.len(), |c| c + FUNCTION_CLOSE.len());
    let body = &text[name_end + 1..close.unwrap_or(text.len())];
    let properties = &spec.input_schema.raw()["properties"];
    let mut arguments = Map::new();
    let mut rest = body;
    let mut failed = None;
    while let Some(p) = rest.find("<parameter=") {
        let after = &rest[p + "<parameter=".len()..];
        let Some(gt) = after.find('>') else {
            failed = Some("a parameter's name is not closed".to_string());
            break;
        };
        let key = after[..gt].trim().to_string();
        let value_text = &after[gt + 1..];
        let Some(stop) = value_text.find("</parameter>") else {
            failed = Some(format!("parameter {key} is not closed"));
            break;
        };
        let raw = value_text[..stop].trim_matches('\n');
        let value = if properties[key.as_str()]["type"] == "string" {
            Value::String(raw.to_string())
        } else {
            serde_json::from_str(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_string()))
        };
        arguments.insert(key, value);
        rest = &value_text[stop + "</parameter>".len()..];
    }
    let arguments = match (failed, close) {
        (Some(why), _) => Err(why),
        (None, None) => Err("the call was cut off before its end".into()),
        (None, Some(_)) => Ok(arguments),
    };
    Some(Written { start, end, name, arguments })
}

fn clip(text: &str) -> String {
    text.chars().take(80).collect()
}

/// Gemma 4's call arguments: `{key:value,…}`, keys bare or quoted, values JSON, `<|"|>`-quoted
/// strings, Gemma objects and lists, or — where the server dropped the quote tokens — bare text,
/// which runs to the next key the tool's schema names there (`,<key>:`), or to the end of its
/// object or list.
struct Gemma<'t> {
    text: &'t str,
    at: usize,
}

/// Where a bare value stands: at the call's top (it runs at most to the call's last `}`), in an
/// object (with its keys), or in a list.
#[derive(Clone, Copy)]
enum Within<'s> {
    Top(usize, &'s Value),
    Object(&'s Value),
    List,
}

fn keys_of(schema: &Value) -> Vec<&str> {
    schema["properties"].as_object().map(|p| p.keys().map(String::as_str).collect()).unwrap_or_default()
}

impl Gemma<'_> {
    fn space(&mut self) {
        let rest = &self.text[self.at..];
        self.at += rest.len() - rest.trim_start().len();
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.text[self.at..].starts_with(s) {
            self.at += s.len();
            true
        } else {
            false
        }
    }

    /// The call's object: its top-level bare values end before `,<one of its keys>:` or at the
    /// last `}`.
    fn top(&mut self, schema: &Value) -> Result<Map<String, Value>, String> {
        self.space();
        if !self.eat("{") {
            return Err("the arguments do not begin with {".into());
        }
        let last = self.text.trim_end().len().checked_sub(1).filter(|i| self.text[*i..].starts_with('}')).ok_or("the arguments do not end with }")?;
        let mut map = Map::new();
        loop {
            self.space();
            if self.at >= last {
                self.at = last + 1;
                return Ok(map);
            }
            let key = self.key()?;
            self.space();
            if !self.eat(":") {
                return Err(format!("no : after {key}"));
            }
            self.space();
            let value = self.value(&schema["properties"][key.as_str()], Within::Top(last, schema))?;
            map.insert(key, value);
            self.space();
            if self.at >= last {
                self.at = last + 1;
                return Ok(map);
            }
            if !self.eat(",") {
                return Err(format!("expected , or }} at {:?}", clip(&self.text[self.at..])));
            }
        }
    }

    fn key(&mut self) -> Result<String, String> {
        if self.eat(QUOTE) {
            let end = self.text[self.at..].find(QUOTE).ok_or("a key's quote is not closed")?;
            let key = self.text[self.at..self.at + end].to_string();
            self.at += end + QUOTE.len();
            return Ok(key);
        }
        if self.text[self.at..].starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(&self.text[self.at..]).into_iter::<String>();
            let key = stream.next().ok_or("no key")?.map_err(|e| e.to_string())?;
            self.at += stream.byte_offset();
            return Ok(key);
        }
        let len = self.text[self.at..].find(|c: char| c == ':' || c == ',' || c == '}' || c.is_whitespace()).unwrap_or(0);
        if len == 0 {
            return Err(format!("expected a key at {:?}", clip(&self.text[self.at..])));
        }
        let key = self.text[self.at..self.at + len].to_string();
        self.at += len;
        Ok(key)
    }

    /// One value, declared by `schema` (`Value::Null` when the schema says nothing), standing
    /// `within` an object, a list or the call itself.
    fn value(&mut self, schema: &Value, within: Within<'_>) -> Result<Value, String> {
        if self.eat(QUOTE) {
            let end = self.text[self.at..].find(QUOTE).ok_or("a string's quote is not closed")?;
            let value = self.text[self.at..self.at + end].to_string();
            self.at += end + QUOTE.len();
            return Ok(Value::String(value));
        }
        let rest = &self.text[self.at..];
        // JSON as it is (a file's content written as JSON, a number, a quoted string).
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next() {
            let after = rest[stream.byte_offset()..].trim_start();
            if after.is_empty() || after.starts_with(',') || after.starts_with('}') || after.starts_with(']') {
                self.at += stream.byte_offset();
                return Ok(value);
            }
        }
        if rest.starts_with('{') {
            return self.object(schema);
        }
        if rest.starts_with('[') {
            return self.list(schema);
        }
        // Bare text: the server dropped the quote tokens.
        let next_key = |keys: Vec<&str>, limit: usize| {
            let mut end = limit;
            for (i, _) in rest[..limit].match_indices(',') {
                let after = rest[i + 1..].trim_start();
                if keys.iter().any(|k| after.strip_prefix(k).is_some_and(|a| a.trim_start().starts_with(':'))) {
                    end = end.min(i);
                    break;
                }
            }
            end
        };
        let end = match within {
            Within::Top(last, object) => next_key(keys_of(object), last - self.at),
            Within::Object(object) => next_key(keys_of(object), rest.find('}').unwrap_or(rest.len())),
            Within::List => rest.find([',', ']']).unwrap_or(rest.len()),
        };
        let value = rest[..end].trim().to_string();
        self.at += end;
        Ok(Value::String(value))
    }

    fn object(&mut self, schema: &Value) -> Result<Value, String> {
        self.eat("{");
        let mut map = Map::new();
        loop {
            self.space();
            if self.eat("}") {
                return Ok(Value::Object(map));
            }
            let key = self.key()?;
            self.space();
            if !self.eat(":") {
                return Err(format!("no : after {key}"));
            }
            self.space();
            let value = self.value(&schema["properties"][key.as_str()], Within::Object(schema))?;
            map.insert(key, value);
            self.space();
            if !self.eat(",") && !self.text[self.at..].starts_with('}') {
                return Err(format!("expected , or }} at {:?}", clip(&self.text[self.at..])));
            }
        }
    }

    fn list(&mut self, schema: &Value) -> Result<Value, String> {
        self.eat("[");
        let mut items = Vec::new();
        loop {
            self.space();
            if self.eat("]") {
                return Ok(Value::Array(items));
            }
            if self.at >= self.text.len() {
                return Err("a list is not closed".into());
            }
            items.push(self.value(&schema["items"], Within::List)?);
            self.space();
            if !self.eat(",") && !self.text[self.at..].starts_with(']') {
                return Err(format!("expected , or ] at {:?}", clip(&self.text[self.at..])));
            }
        }
    }
}

#[cfg(test)]
#[path = "written_calls_tests.rs"]
mod tests;
