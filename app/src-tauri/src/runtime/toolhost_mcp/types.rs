use serde_json::Value;
use std::time::Duration;

/// P4 §1.2 vocabulary. Unify with `toolhost` when its schema module lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolName(String);

impl ToolName {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        let bytes = name.as_bytes();
        (bytes.len() <= 64
            && bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-'))
        .then(|| Self(name.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolSpec {
    pub name: ToolName,
    pub description: String,
    /// Transport projection only: the gate MUST parse the schema subset and drop
    /// unsupported schemas before offering a tool. This is not a validated Schema.
    pub input_schema: Value,
    pub write: bool,
    /// App-owned; never read from a server's list.
    pub timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolOutcome {
    pub ok: bool,
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolError {
    Unavailable,
    Timeout,
    TooLarge,
    Protocol(String),
}

pub(super) fn protocol(message: &str) -> ToolError {
    ToolError::Protocol(message.to_owned())
}

pub(super) fn bounded_text(text: &str, bytes: usize) -> String {
    let mut out = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > bytes {
            break;
        }
        out.push(c);
    }
    out
}
