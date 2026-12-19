//! The tool vocabulary of P4 plan §1.2: [`ToolName`], [`ToolSpec`], [`ToolOutcome`], [`ToolError`].
//!
//! One vocabulary for every host (P4 lane S unified the MCP client's copy into this one): the MCP
//! client's `ListedTool` is the raw projection of a listing, and [`ToolSpec::admit`] is the step
//! from it to a tool that may be offered. `pub`, because a fork's own host (Ari Deck's entry point,
//! `RuntimeContext::tool_host`) builds these.

use std::time::Duration;

use serde_json::Value;

use super::limits;
use super::schema::Schema;

/// `^[A-Za-z][A-Za-z0-9_-]{0,63}$` — inside Anthropic's `^[a-zA-Z0-9_-]{1,128}$` and the
/// OpenAI-style 64-character `[a-zA-Z0-9_-]` rule, so a name is never rewritten for a vendor.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolName(String);

impl ToolName {
    pub fn parse(name: &str) -> Option<Self> {
        let bytes = name.as_bytes();
        (bytes.len() <= 64
            && bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-'))
        .then(|| Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A tool as it is offered to a model: listed by the host, and admitted by [`ToolSpec::admit`].
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: ToolName,
    /// At most [`limits::DESCRIPTION_BYTES`], control characters stripped.
    pub description: String,
    pub input_schema: Schema,
    /// `false` only when the host said read-only; the host decides how (MCP: `readOnlyHint === true`).
    pub write: bool,
    /// App-owned; never read from a server's list.
    pub timeout: Duration,
}

/// Why a listed tool is not offered. Logged once by the gate; the model never sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListRefusal {
    BadName,
    Duplicate,
    SchemaTooLarge,
    /// The root of `inputSchema` is not `type: "object"`: arguments are always one object, and
    /// Anthropic refuses any other root.
    NotAnObject,
    Schema(String),
    TooMany,
}

impl ToolSpec {
    /// One entry of a host's list, checked against plan §2.5: the name rule, a description cut to
    /// 2 KiB without control characters, a schema of at most 16 KiB inside the subset whose root
    /// is an object. The timeout is the default; a host that declares more sets it afterwards.
    pub fn admit(name: &str, description: &str, input_schema: &Value, write: bool) -> Result<ToolSpec, ListRefusal> {
        let name = ToolName::parse(name).ok_or(ListRefusal::BadName)?;
        if input_schema.to_string().len() > limits::SCHEMA_BYTES {
            return Err(ListRefusal::SchemaTooLarge);
        }
        let schema = Schema::load(input_schema).map_err(|e| ListRefusal::Schema(e.0))?;
        if input_schema.get("type") != Some(&Value::String("object".into())) {
            return Err(ListRefusal::NotAnObject);
        }
        Ok(ToolSpec {
            name,
            description: limits::clip(&description.replace(char::is_control, ""), limits::DESCRIPTION_BYTES).0,
            input_schema: schema,
            write,
            timeout: limits::TOOL_TIMEOUT,
        })
    }

    /// A whole list: each entry admitted or refused, and nothing after the 64th offered tool. A
    /// name listed twice is refused both times — which schema or which `write` the host would
    /// apply is not knowable from here.
    pub fn admit_all<'a>(
        listed: impl IntoIterator<Item = (&'a str, &'a str, &'a Value, bool)>,
    ) -> (Vec<ToolSpec>, Vec<(String, ListRefusal)>) {
        let listed: Vec<_> = listed.into_iter().collect();
        let mut seen = std::collections::HashMap::<&str, usize>::new();
        for (name, ..) in &listed {
            *seen.entry(name).or_default() += 1;
        }
        let twice = |name: &str| seen[name] > 1;
        let (mut offered, mut refused) = (Vec::<ToolSpec>::new(), Vec::new());
        for &(name, description, schema, write) in &listed {
            let verdict = if twice(name) {
                Err(ListRefusal::Duplicate)
            } else if offered.len() == limits::TOOLS_OFFERED {
                Err(ListRefusal::TooMany)
            } else {
                ToolSpec::admit(name, description, schema, write)
            };
            match verdict {
                Ok(spec) => offered.push(spec),
                Err(why) => refused.push((name.to_owned(), why)),
            }
        }
        (offered, refused)
    }
}

/// What the model reads back from a call — every refusal of the gate is one of these too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolOutcome {
    pub ok: bool,
    pub text: String,
    pub truncated: bool,
    /// Pictures that go with the text — a screen the tool drew, say. None by default. A host makes
    /// each with [`crate::runtime::pictures::tool_picture`]; the gate checks them again from their
    /// bytes and keeps at most two (`pictures::bound_tool_pictures`). Each path writes them in its own
    /// form, and no stored history keeps them (developer guide §6.2, "Pictures in a tool result").
    pub pictures: Vec<crate::runtime::pictures::Picture>,
}

impl ToolOutcome {
    /// A result of text alone.
    pub fn plain(ok: bool, text: impl Into<String>) -> Self {
        ToolOutcome { ok, text: text.into(), truncated: false, pictures: Vec::new() }
    }
}

/// What a write tool would change, as its host describes it before the call (`ToolHost::preview`):
/// the thing changed, its text now (`None` when the call makes it new) and its text after. Raw: the
/// gate bounds it (`permissions::bounded_change`) before it goes on the prompt as `change` —
/// `edit` with an `old_text`, `write` without.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolChange {
    /// What the person knows the thing by — a file's path, a record's title.
    pub label: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

/// A host that could not answer. The gate turns each into a [`ToolOutcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolError {
    Unavailable,
    Timeout,
    TooLarge,
    Protocol(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object() -> Value {
        json!({ "type": "object", "properties": { "title": { "type": "string" } }, "additionalProperties": false })
    }

    #[test]
    fn a_name_is_inside_both_vendors_rules() {
        for good in ["add_item", "A", "list-items", &"a".repeat(64)] {
            assert!(ToolName::parse(good).is_some(), "{good}");
        }
        for bad in ["", "1item", "_item", "ui.show", "add item", "노트", &"a".repeat(65), "mcp__x__y\n"] {
            assert!(ToolName::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_listed_tool_is_admitted_only_inside_the_limits() {
        let spec = ToolSpec::admit("add_item", "Adds\u{7}\nan item.", &object(), true).unwrap();
        assert_eq!(spec.description, "Addsan item.");
        assert_eq!(spec.timeout, Duration::from_secs(60));
        assert!(spec.write);
        let long = ToolSpec::admit("t", &"é".repeat(2000), &object(), false).unwrap();
        assert!(long.description.len() <= limits::DESCRIPTION_BYTES);

        assert_eq!(ToolSpec::admit("ui.show", "", &object(), false), Err(ListRefusal::BadName));
        assert_eq!(ToolSpec::admit("t", "", &json!({ "type": "string" }), false), Err(ListRefusal::NotAnObject));
        assert!(matches!(
            ToolSpec::admit("t", "", &json!({ "type": "object", "additionalProperties": false, "$ref": "#" }), false),
            Err(ListRefusal::Schema(m)) if m.contains("$ref")
        ));
        let mut big = object();
        big["description"] = json!("x".repeat(limits::SCHEMA_BYTES));
        assert_eq!(ToolSpec::admit("t", "", &big, false), Err(ListRefusal::SchemaTooLarge));
    }

    #[test]
    fn a_list_drops_a_name_listed_twice_and_offers_at_most_sixty_four() {
        let schema = object();
        let names: Vec<String> = (0..70).map(|i| format!("t{i}")).collect();
        let mut listed: Vec<(&str, &str, &Value, bool)> = vec![("t0", "read", &schema, false), ("t0", "write", &schema, true)];
        listed.extend(names.iter().skip(1).map(|n| (n.as_str(), "", &schema, false)));
        let (offered, refused) = ToolSpec::admit_all(listed);
        assert_eq!(offered.len(), 64);
        assert!(offered.iter().all(|t| t.name.as_str() != "t0"));
        assert_eq!(refused[..2], [("t0".into(), ListRefusal::Duplicate), ("t0".into(), ListRefusal::Duplicate)]);
        assert_eq!(refused.iter().filter(|(_, r)| *r == ListRefusal::TooMany).count(), 5);
    }
}
