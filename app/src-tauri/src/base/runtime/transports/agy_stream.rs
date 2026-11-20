//! agy's progress, as the job screen shows it (RLY-5-116).
//!
//! With `--output-format json` agy prints one object when it is done and nothing before, so an
//! issue job on agy showed no progress at all for its whole run. `stream-json` prints one event per
//! line as it works — tool steps and the answer's text deltas — and a closing `result` event that
//! carries the same `{conversation_id, response}` the one-object form did. Shapes read off a real
//! agy 1.2.5 run: `init`, `step_update` (`step_type` `tool` with `tool_info.parameters`, or
//! `agent_response` with `text_delta`), and `result`.

/// The same command line, asking for events instead of one object at the end.
pub fn stream_args(mut args: Vec<String>) -> Vec<String> {
    if let Some(at) = args.iter().position(|a| a == "--output-format") {
        if let Some(value) = args.get_mut(at + 1) {
            if value == "json" {
                *value = "stream-json".to_string();
            }
        }
    }
    args
}

/// Whether the command line asks agy to read its prompt from stdin as events (S-36).
pub fn reads_stdin_events(args: &[String]) -> bool {
    args.windows(2).any(|w| w[0] == "--input-format" && w[1] == "stream-json")
}

/// The prompt as the one stdin line `--input-format stream-json` takes ("Headless mode",
/// antigravity.google/docs/cli/headless): a `user` event whose `content` is the text. One JSON
/// string, so nothing in the prompt can start a second line or a second turn.
pub fn input_line(prompt: &str) -> String {
    let mut line = serde_json::json!({ "event": "user", "message": { "content": prompt } }).to_string();
    line.push('\n');
    line
}

/// Turns chunks of the event stream into text a person can follow. Chunks arrive as the file
/// grows, so a line can be split across two; the unfinished part waits for the rest.
#[derive(Default)]
pub struct Formatter {
    pending: String,
}

impl Formatter {
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        while let Some(end) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=end).collect();
            if let Ok(event) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                if let Some(text) = line_text(&event) {
                    out.push_str(&text);
                }
            }
        }
        out
    }
}

/// What one event says: the answer's next words, or the tool the agent has just reached for.
fn line_text(event: &serde_json::Value) -> Option<String> {
    let step = event.get("step_update")?;
    match step.get("step_type").and_then(|v| v.as_str())? {
        "agent_response" => step.get("text_delta").and_then(|v| v.as_str()).map(str::to_string),
        "tool" if step.get("state").and_then(|v| v.as_str()) == Some("ACTIVE") => {
            let name = step.get("tool_name").and_then(|v| v.as_str()).unwrap_or("tool");
            let params = step.get("tool_info").and_then(|t| t.get("parameters"));
            let detail = ["CommandLine", "AbsolutePath", "TargetFile", "DirectoryPath", "Query"]
                .iter()
                .find_map(|k| params.and_then(|p| p.get(*k)).and_then(|v| v.as_str()))
                .map(|s| s.chars().take(160).collect::<String>())
                .unwrap_or_default();
            Some(if detail.is_empty() { format!("\n▸ {name}\n") } else { format!("\n▸ {name} {detail}\n") })
        }
        _ => None,
    }
}

/// The closing `result` event's object — `{conversation_id, status, response, …}` — which is what
/// the one-object output used to be, so the native-session reader takes it unchanged.
pub fn final_result(stdout: &str) -> Option<serde_json::Value> {
    stdout
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .find(|event| event.get("event").and_then(|v| v.as_str()) == Some("result"))
        .and_then(|event| event.get("result").cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as a real agy 1.2.5 run printed them (trimmed of fields nothing reads).
    const RUN: &str = concat!(
        r#"{"event":"init","conversation_id":"c1","init":{"cwd":"/w"}}"#, "\n",
        r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}"#, "\n",
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"view_file","tool_info":{"name":"view_file","parameters":{"AbsolutePath":"/w/a.txt"}}}}"#, "\n",
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"view_file"}}"#, "\n",
        r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"agent_response","text_delta":"읽고 "}}"#, "\n",
        r#"{"event":"step_update","step_update":{"step_index":5,"state":"DONE","step_type":"agent_response","text_delta":"저장했습니다.\n"}}"#, "\n",
        r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"읽고 저장했습니다.\n"}}"#, "\n",
    );

    #[test]
    fn the_stream_reads_as_steps_and_words() {
        let text = Formatter::default().push(RUN);
        assert_eq!(text, "\n▸ view_file /w/a.txt\n읽고 저장했습니다.\n");
    }

    /// A line cut in two by the file growing mid-write comes out once, whole, when the rest lands.
    #[test]
    fn a_line_split_across_chunks_is_read_once() {
        let mut f = Formatter::default();
        let (a, b) = RUN.split_at(RUN.find("읽고").unwrap());
        let text = f.push(a) + &f.push(b);
        assert_eq!(text, "\n▸ view_file /w/a.txt\n읽고 저장했습니다.\n");
    }

    #[test]
    fn the_answer_is_the_closing_result_event() {
        let result = final_result(RUN).expect("a result");
        assert_eq!(result["conversation_id"], "c1");
        assert_eq!(result["response"], "읽고 저장했습니다.\n");
        // The negative control: a stream that never closed has no result to read.
        assert!(final_result(&RUN[..RUN.find(r#"{"event":"result""#).unwrap()]).is_none());
    }

    #[test]
    fn only_the_json_output_format_is_switched() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            stream_args(v(&["-p", "q", "--output-format", "json"])),
            v(&["-p", "q", "--output-format", "stream-json"])
        );
        assert_eq!(stream_args(v(&["-p", "q"])), v(&["-p", "q"]), "no format asked: none added");
        assert_eq!(
            stream_args(v(&["--output-format", "text"])),
            v(&["--output-format", "text"]),
            "another format is the user's choice"
        );
    }
}
