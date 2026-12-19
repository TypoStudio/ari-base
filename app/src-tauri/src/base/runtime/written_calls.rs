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
    }
    // `call:` only at a line's start (after spaces) — or a last line that may still become one.
    let mut line = text[..from].rfind('\n').map_or(0, |i| i + 1);
    loop {
        let rest = &text[line..];
        let start = line + (rest.len() - rest.trim_start_matches([' ', '\t']).len());
        let head = &text[start..];
        let ends = head.find('\n');
        let head = &head[..ends.unwrap_or(head.len())];
        if head.starts_with(GEMMA_CALL) || (ends.is_none() && !head.is_empty() && GEMMA_CALL.starts_with(head)) {
            at = at.min(start.max(from));
            break;
        }
        match ends {
            Some(i) => line = start + i + 1,
            None => break,
        }
    }
    // A text that ends in the start of an opening.
    for open in [GEMMA_OPEN, HERMES_OPEN, FUNCTION_OPEN] {
        for n in (1..open.len()).rev() {
            if text.len() >= from + n && text.ends_with(&open[..n]) {
                at = at.min(text.len() - n);
                break;
            }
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

/// A string parameter given a list, an object, a number or a yes/no (a model writes a file's JSON
/// as JSON): written as the text it stands for. Nothing else is changed.
pub(crate) fn strings_as_declared(arguments: &mut Map<String, Value>, spec: &ToolSpec) {
    let properties = &spec.input_schema.raw()["properties"];
    for (key, value) in arguments.iter_mut() {
        let declared = &properties[key.as_str()]["type"];
        let string_only = declared == "string";
        if !string_only {
            continue;
        }
        let text = match value {
            Value::Object(_) | Value::Array(_) => serde_json::to_string_pretty(value).ok(),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        };
        if let Some(text) = text {
            *value = Value::String(text);
        }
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
    // `call:` at a line's start (after spaces).
    let mut line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    while line < text.len() {
        let lead = text[line..].len() - text[line..].trim_start_matches([' ', '\t']).len();
        let start = line + lead;
        if start >= at && text[start..].starts_with(GEMMA_CALL) {
            consider(Some(start - at), Form::Gemma);
            break;
        }
        match text[line..].find('\n') {
            Some(i) => line += i + 1,
            None => break,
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
    let keys: Vec<String> = spec.input_schema.raw()["properties"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
    let mut parser = Gemma { text: &text[..body_end], at: i, keys };
    let arguments = parser.top().and_then(|map| {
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
/// strings, Gemma objects and lists, or — where the server dropped the quote tokens — bare text.
struct Gemma<'t> {
    text: &'t str,
    at: usize,
    /// The tool's parameter names: where a bare top-level value ends (`,<key>:`).
    keys: Vec<String>,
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
    fn top(&mut self) -> Result<Map<String, Value>, String> {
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
            let value = self.value(Some(last))?;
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

    /// One value. `top` is the call's last `}` for a top-level value (a bare one runs to the next
    /// `,<key>:` or to it), `None` inside an object or a list.
    fn value(&mut self, top: Option<usize>) -> Result<Value, String> {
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
            return self.object();
        }
        if rest.starts_with('[') {
            return self.list();
        }
        // Bare text: the server dropped the quote tokens.
        let end = match top {
            Some(last) => {
                let mut end = last - self.at;
                for key in &self.keys {
                    let mut from = 0;
                    while let Some(i) = rest[from..end.min(rest.len())].find(',') {
                        let after = rest[from + i + 1..].trim_start();
                        if after.strip_prefix(key.as_str()).is_some_and(|a| a.trim_start().starts_with(':')) {
                            end = end.min(from + i);
                            break;
                        }
                        from += i + 1;
                    }
                }
                end
            }
            None => rest.find([',', '}', ']']).unwrap_or(rest.len()),
        };
        let value = rest[..end].trim().to_string();
        self.at += end;
        Ok(Value::String(value))
    }

    fn object(&mut self) -> Result<Value, String> {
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
            let value = self.value(None)?;
            map.insert(key, value);
            self.space();
            if !self.eat(",") && !self.text[self.at..].starts_with('}') {
                return Err(format!("expected , or }} at {:?}", clip(&self.text[self.at..])));
            }
        }
    }

    fn list(&mut self) -> Result<Value, String> {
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
            items.push(self.value(None)?);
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
