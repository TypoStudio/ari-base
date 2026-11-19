use serde_json::Value;
use std::time::Duration;

use super::super::types::{ListRefusal, ToolName, ToolSpec};
use super::ToolError;

/// One entry of a server's `tools/list`, as the client projects it: the four things it reads,
/// with the schema still the raw JSON of the listing. Not offered to anyone as it is — the
/// tool host admits it into a [`ToolSpec`] (name rule, schema subset, sizes) through
/// [`ListedTool::admit`], and a tool that is refused there is absent from the list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ListedTool {
    pub name: ToolName,
    pub description: String,
    pub input_schema: Value,
    pub write: bool,
    /// App-owned; never read from a server's list.
    pub timeout: Duration,
}

impl ListedTool {
    /// [`ToolSpec::admit`] for this entry, keeping the app-owned timeout.
    pub(crate) fn admit(&self) -> Result<ToolSpec, ListRefusal> {
        let mut spec = ToolSpec::admit(self.name.as_str(), &self.description, &self.input_schema, self.write)?;
        spec.timeout = self.timeout;
        Ok(spec)
    }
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

/// One entry of a `tools/list`, as the client reads it and the handler's tests write it.
pub(super) fn project_tool(entry: &Value) -> Option<ListedTool> {
    let name = ToolName::parse(entry["name"].as_str()?)?;
    let schema = entry.get("inputSchema")?.as_object()?;
    Some(ListedTool {
        name,
        description: bounded_text(entry["description"].as_str().unwrap_or(""), 2048),
        input_schema: Value::Object(schema.clone()),
        write: entry["annotations"]["readOnlyHint"] != true,
        timeout: Duration::from_secs(60),
    })
}
