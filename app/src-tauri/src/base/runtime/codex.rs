// Ported from desktop/src-tauri/src/codex.rs @ 1b877a8
// Codex app-server — JSON-RPC over the child's stdin/stdout, one object per line.
//
// Why a third transport: Codex speaks neither Claude's stream-json nor ACP. Its only
// bidirectional interface is `codex app-server`, which is the same shape of problem ACP
// solves — a resident agent that streams items and stops to ask the client for approval —
// with different method names and payloads.
//
// Message shapes are taken from the protocol definitions the CLI generates itself
// (`codex app-server generate-ts --out <dir>` / `generate-json-schema`), and the flow below
// was verified end to end against codex-cli 0.147.0.
//
// Flow:
//   → initialize            {clientInfo, capabilities}
//   ← result                {userAgent, codexHome, …}
//   → initialized           notification — no reply
//   → thread/start          {cwd, approvalPolicy, sandbox, model?}   (thread/resume to reattach)
//   ← result                {thread:{id}} — the id `--resume`-style reattachment needs
//   → turn/start            {threadId, input:[{type:"text",…}]}
//   ← notifications         item/agentMessage/delta | item/reasoning/summaryTextDelta |
//                           item/started | item/completed | turn/started |
//                           thread/tokenUsage/updated | turn/completed
//   ← item/*/requestApproval   request — the client must answer with a decision
//
// Mind the framing: codex omits the `"jsonrpc"` member on everything it writes, and ignores
// it on everything it reads. Requests are `{id, method, params}`, notifications drop the id.
//
// Like `acp`, this module is pure message construction and classification; the process, the
// store and the event plumbing live in sessions.rs.

use serde_json::{json, Value};

/// Request ids we originate for the handshake. Codex numbers its own requests
/// independently, so incoming ids are never compared against these. Turns and interrupts
/// are numbered by the session store from `acp::ID_PROMPT_BASE` upward, well clear of both.
pub const ID_INITIALIZE: i64 = 1;
pub const ID_THREAD: i64 = 2;

/// Approval policy and sandbox the sessions run under.
///
/// `on-request` is what routes a command outside the sandbox to the client as an approval
/// request, which is the whole reason this transport is worth having; `workspace-write`
/// keeps unattended edits inside the project directory. Both are per-thread launch
/// parameters, so changing them means restarting the thread.
const APPROVAL_POLICY: &str = "on-request";
const SANDBOX: &str = "workspace-write";

/// Maps a permission mode onto the approval policy codex understands.
///
/// The picker offers Claude's vocabulary because that is what the work dialog has always shown,
/// and codex only knows three policies (`untrusted` | `on-request` | `never`), so this is lossy by
/// construction. What it preserves is the only distinction the user is actually making at that
/// chip: *do I get asked before it acts?*
///
///   plan, "" (default)                  → on-request. Ask. The unset mode is codex's own default.
///   acceptEdits                         → on-request. Edits inside the project need no approval
///                                         under `workspace-write` anyway; anything leaving it
///                                         still should.
///   auto, dontAsk, bypassPermissions    → never. The user said stop asking.
pub fn approval_policy_for(mode: &str) -> &'static str {
    match mode.trim() {
        "auto" | "dontAsk" | "bypassPermissions" => "never",
        _ => APPROVAL_POLICY,
    }
}

pub fn initialize() -> Value {
    json!({
        "id": ID_INITIALIZE,
        "method": "initialize",
        "params": {
            // This product's own name (brand.json), which the app-server documents as how a rich
            // client identifies itself (plan P4 §5.7, S-37) — never another product's.
            "clientInfo": {
                "name": concat!(env!("BRAND_SLUG"), "-desktop"),
                "title": env!("BRAND_PRODUCT_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": null
        }
    })
}

/// Asks for the model catalogue (RLY-5-74).
///
/// `model/list` is codex's own answer to "what can I be asked for" — the list its picker shows,
/// for the account this installation is logged in as. It needs the initialize handshake first and
/// nothing else: no thread, no working directory, no prompt.
///
/// `includeHidden` is left off on purpose. A hidden model is one codex keeps out of its own picker,
/// and putting it in ours would offer people something codex itself does not.
pub fn model_list(id: i64) -> Value {
    json!({ "id": id, "method": "model/list", "params": {} })
}

/// The ids in a `model/list` reply, in the order codex gave them — which is its own ordering, with
/// the default first. Anything hidden or unnamed is dropped.
pub fn models_of(reply: &Value) -> Vec<String> {
    reply
        .get("result")
        .and_then(|result| result.get("data"))
        .and_then(|data| data.as_array())
        .map(|models| {
            models
                .iter()
                .filter(|model| model.get("hidden").and_then(|v| v.as_bool()) != Some(true))
                .filter_map(|model| {
                    model
                        .get("model")
                        .or_else(|| model.get("id"))
                        .and_then(|v| v.as_str())
                })
                .filter(|name| !name.trim().is_empty())
                .map(|name| name.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Sent once the initialize reply lands. Codex does not start a thread until it arrives.
pub fn initialized() -> Value {
    json!({ "method": "initialized" })
}

/// `instructions` — the conversation's (plan P4 §4.4) — go as `developerInstructions`, a parameter
/// of `thread/start` and `thread/resume` in the schema codex 0.160.0 generates for its own
/// app-server. Never on the command line (S-36).
pub fn thread_start(cwd: &str, model: &str, mode: &str, instructions: Option<&str>) -> Value {
    let mut params = json!({
        "cwd": cwd,
        "approvalPolicy": approval_policy_for(mode),
        "sandbox": SANDBOX,
    });
    if !model.trim().is_empty() {
        params["model"] = json!(model);
    }
    if let Some(text) = instructions.filter(|t| !t.trim().is_empty()) {
        params["developerInstructions"] = json!(text);
    }
    json!({ "id": ID_THREAD, "method": "thread/start", "params": params })
}

/// Reattaches to a thread codex stored on disk, so a resumed session continues the same
/// conversation instead of opening an empty one.
pub fn thread_resume(thread_id: &str, cwd: &str, model: &str, mode: &str, instructions: Option<&str>) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "cwd": cwd,
        "approvalPolicy": approval_policy_for(mode),
        "sandbox": SANDBOX,
    });
    if !model.trim().is_empty() {
        params["model"] = json!(model);
    }
    if let Some(text) = instructions.filter(|t| !t.trim().is_empty()) {
        params["developerInstructions"] = json!(text);
    }
    json!({ "id": ID_THREAD, "method": "thread/resume", "params": params })
}

/// Starts a turn, carrying the permission mode as this turn's approval policy.
///
/// `turn/start.approvalPolicy` is documented as "override the approval policy for this turn and
/// subsequent turns", which is what lets the chip take effect without restarting the child. It
/// used to be a launch parameter only — so changing the mode on an app-server session relaunched
/// the process, and the relaunch did not even pass the mode on (`--permission-mode` is stream-json
/// only), leaving the label changed and codex still asking exactly as before.
///
/// `effort` rides the same way (IST-111): `turn/start.effort` overrides the reasoning effort "for
/// this turn and subsequent turns". Left out when none was picked, so the model's default holds.
pub fn turn_start(id: i64, thread_id: &str, text: &str, mode: &str, effort: Option<&str>) -> Value {
    let mut msg = json!({
        "id": id,
        "method": "turn/start",
        "params": {
            "threadId": thread_id,
            "approvalPolicy": approval_policy_for(mode),
            "input": [{ "type": "text", "text": text, "text_elements": [] }]
        }
    });
    if let Some(e) = effort.filter(|e| !e.is_empty()) {
        msg["params"]["effort"] = json!(e);
    }
    msg
}

/// Aborts the running turn. The thread stays usable for the next prompt. Unlike ACP's
/// cancel this needs the turn id as well, which only arrives with `turn/started`.
pub fn turn_interrupt(id: i64, thread_id: &str, turn_id: &str) -> Value {
    json!({
        "id": id,
        "method": "turn/interrupt",
        "params": { "threadId": thread_id, "turnId": turn_id }
    })
}

/// Answer to an approval request, echoing codex's own request id.
/// `decision` is one of the option ids offered in [`approval_options`].
pub fn approval_response(request_id: &Value, decision: &str) -> Value {
    // MCP elicitation answers with {action}, codex's own approvals with {decision}. The prefix
    // on the option id carries them apart: the responder knows only which id the user picked,
    // and threading the request method back through the permission round trip would spread
    // knowledge of codex's wire format outside this file.
    if let Some(action) = decision.strip_prefix(ELICIT_PREFIX) {
        return json!({ "id": request_id, "result": { "action": action, "content": {} } });
    }
    json!({ "id": request_id, "result": { "decision": decision } })
}

/// Marks option ids that answer an MCP elicitation. See [`approval_response`].
const ELICIT_PREFIX: &str = "elicit:";

/// Reshapes an MCP elicitation into the permission payload the approval methods produce.
///
/// Codex puts the whole question in `message` ("Allow the tracker MCP server to run tool
/// \"search_issues\"?"), which reads better than anything reassembled from `_meta`, so that is
/// the title whenever it is there.
fn elicitation_params(params: &Value) -> Value {
    let text = |key: &str| params.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let title = match text("message") {
        "" => match text("serverName") {
            "" => "MCP 도구 호출".to_string(),
            server => format!("{server} MCP 도구 호출"),
        },
        message => message.to_string(),
    };
    json!({
        "options": [
            { "optionId": format!("{ELICIT_PREFIX}accept"), "name": "허용", "kind": "allow_once" },
            { "optionId": format!("{ELICIT_PREFIX}decline"), "name": "거부", "kind": "reject_once" },
        ],
        "toolCall": { "title": title, "kind": "mcpServer/elicitation/request" },
    })
}

/// Refusal for codex→client calls this client does not implement. Answering is not
/// optional: an unanswered request blocks the agent for the rest of the turn.
pub fn error_response(request_id: &Value, method: &str) -> Value {
    json!({
        "id": request_id,
        "error": { "code": -32601, "message": format!("method not supported by client: {method}") }
    })
}

/// Label and button style for one decision value, in the shape the permission UI already
/// renders for ACP. Returns None for decisions this client cannot express — the amendment
/// variants arrive as objects carrying a policy payload we would have to compose.
fn decision_option(decision: &str) -> Option<Value> {
    let (name, kind) = match decision {
        "accept" => ("허용", "allow_once"),
        "acceptForSession" => ("세션 동안 허용", "allow_always"),
        "decline" => ("거부", "reject_once"),
        "cancel" => ("중단", "reject_once"),
        _ => return None,
    };
    Some(json!({ "optionId": decision, "name": name, "kind": kind }))
}

/// The choices to offer for one request.
///
/// Codex states which decisions apply in `availableDecisions`, and the set varies per
/// prompt — an escalation offers accept/cancel, not the full list — so it is honoured when
/// present. A refusal is appended when the list has none: leaving the user unable to say no
/// would strand the agent on a request it is blocked on. (`decline` is accepted even when
/// unlisted; verified against codex-cli 0.147.0.)
pub(super) fn approval_options(params: &Value) -> Value {
    let listed = params.get("availableDecisions").and_then(|d| d.as_array());
    let Some(listed) = listed else {
        return json!([
            decision_option("accept"),
            decision_option("acceptForSession"),
            decision_option("decline"),
        ]);
    };
    let mut options: Vec<Value> = listed
        .iter()
        .filter_map(|d| d.as_str())
        .filter_map(decision_option)
        .collect();
    if !options.iter().any(|o| o["kind"] == "reject_once") {
        options.extend(decision_option("decline"));
    }
    Value::Array(options)
}

/// Reshapes an approval request into the permission payload the UI consumes: a title to
/// show and a set of options to answer with.
fn approval_params(method: &str, params: &Value) -> Value {
    let text = |key: &str| params.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let reason = text("reason");
    let title = match method {
        "item/commandExecution/requestApproval" => {
            let command = text("command");
            match (command.is_empty(), reason.is_empty()) {
                (false, false) => format!("{command} — {reason}"),
                (false, true) => command.to_string(),
                (true, false) => reason.to_string(),
                (true, true) => "명령 실행".to_string(),
            }
        }
        "item/fileChange/requestApproval" => match reason.is_empty() {
            // The patch itself arrives separately as a fileChange item, so it is already
            // on the timeline by the time this is asked.
            true => "파일 변경".to_string(),
            false => format!("파일 변경 — {reason}"),
        },
        other => other.to_string(),
    };
    let mut reshaped = json!({
        "options": approval_options(params),
        "toolCall": { "title": title, "kind": method },
    });
    // The item the approval is for: the session looks its `changes` up by this and attaches them
    // as `fileChanges` (`sessions::handle_app_server`), which is what the prompt's change is read
    // from (`permissions::change_of_request`). The approval itself carries no patch.
    if method == "item/fileChange/requestApproval" {
        if let Some(item) = params.get("itemId").filter(|v| v.is_string()) {
            reshaped["itemId"] = item.clone();
        }
    }
    reshaped
}

/// The `changes` of a `fileChange` item, by the item's id: from `item/started` and
/// `item/completed` (`params.item`, `type: "fileChange"`) and from `item/fileChange/patchUpdated`
/// (`params.itemId`, `params.changes`). Codex's v2 schema (`FileChangeRequestApprovalParams`)
/// gives the approval only `itemId`; the patch is on the item, announced before it is asked about.
pub fn file_changes_of(method: &str, params: &Value) -> Option<(String, Value)> {
    let (id, changes) = match method {
        "item/started" | "item/completed" => {
            let item = params.get("item").filter(|i| i.get("type").and_then(|t| t.as_str()) == Some("fileChange"))?;
            (item.get("id"), item.get("changes"))
        }
        "item/fileChange/patchUpdated" => (params.get("itemId"), params.get("changes")),
        _ => return None,
    };
    let changes = changes.filter(|c| c.is_array())?;
    Some((id?.as_str()?.to_string(), changes.clone()))
}

/// One unified diff of a `fileChange` item's `changes` (`FileUpdateChange[]`: `path`,
/// `kind: { type: add | delete | update, move_path? }`, `diff`) and the path it is shown under.
///
/// Codex fills `diff` with the new file's content for `add`, the old file's for `delete`, and the
/// unified diff (hunks only, `Moved to: …` after them for a move) for `update` — so `add` and
/// `delete` are written as hunks here and `update` is taken as it came, under file headers. With
/// several files each starts with a line naming it, since a reader drops the headers. `None` for
/// no changes or a change of another shape.
pub fn patch_of(changes: &Value) -> Option<(String, String)> {
    let changes = changes.as_array().filter(|c| !c.is_empty())?;
    let several = changes.len() > 1;
    let (mut paths, mut out) = (Vec::new(), String::new());
    for change in changes {
        let path = change.get("path").and_then(|v| v.as_str()).filter(|p| !p.is_empty())?;
        let kind = change.get("kind")?;
        let diff = change.get("diff").and_then(|v| v.as_str())?;
        if several {
            out.push_str(path);
            out.push('\n');
        }
        match kind.get("type").and_then(|v| v.as_str())? {
            "add" => {
                out.push_str(&format!("--- /dev/null\n+++ {path}\n"));
                super::permissions::push_hunk(&mut out, "", diff, "새 파일");
            }
            "delete" => {
                out.push_str(&format!("--- {path}\n+++ /dev/null\n"));
                super::permissions::push_hunk(&mut out, diff, "", "지움");
            }
            "update" => {
                let to = kind.get("move_path").and_then(|v| v.as_str()).unwrap_or(path);
                out.push_str(&format!("--- {path}\n+++ {to}\n{diff}"));
                if !diff.ends_with('\n') {
                    out.push('\n');
                }
            }
            _ => return None,
        }
        paths.push(path);
    }
    Some((paths.join(", "), out))
}

/// Notifications worth putting on the timeline. Everything else codex emits — MCP server
/// startup, hooks, rate limits, thread status — is bookkeeping, and forwarding it would
/// bury the conversation in noise. The raw stream is still written to the transcript log.
fn is_timeline_update(method: &str) -> bool {
    matches!(
        method,
        "item/agentMessage/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/started"
            | "item/completed"
    )
}

/// Input tokens the thread is carrying and the model's window, from
/// `thread/tokenUsage/updated`. `last.inputTokens` is the whole input side of the turn,
/// cached content included — that is what occupies the window.
fn token_usage(params: &Value) -> Option<(u64, Option<u64>)> {
    let usage = params.get("tokenUsage")?;
    let tokens = usage
        .get("last")
        .and_then(|l| l.get("inputTokens"))
        .and_then(|v| v.as_u64())?;
    let window = usage.get("modelContextWindow").and_then(|v| v.as_u64());
    Some((tokens, window))
}

/// What a decoded incoming line means to the session driver.
pub enum Incoming {
    /// Reply to `initialize`.
    Initialized,
    /// Reply to `thread/start` or `thread/resume`, carrying the codex-side thread id.
    ThreadReady { thread_id: String },
    /// A turn began — the id is what `turn/interrupt` has to name.
    TurnStarted { turn_id: String },
    /// A notification the timeline renders, passed through for normalization in the UI.
    Update { method: String, params: Value },
    /// Context occupancy after a turn: (input tokens, context window).
    TokenUsage { tokens: u64, window: Option<u64> },
    /// Codex is asking whether a command or file change may proceed.
    ApprovalRequest { request_id: Value, params: Value },
    /// A `fileChange` item's patch, updated before it is applied (`item/fileChange/patchUpdated`).
    FileChanges { item_id: String, changes: Value },
    /// Some other codex→client request that must still be answered.
    UnsupportedRequest { request_id: Value, method: String },
    /// A turn finished — the session is ready for the next one.
    TurnEnded,
    /// An error reply to one of our requests.
    Failed { message: String },
    /// Nothing the driver needs to act on.
    Ignored,
}

/// Classifies one decoded JSON-RPC line.
pub fn classify(v: &Value) -> Incoming {
    // codex → client request: has both a method and an id.
    if let (Some(method), Some(id)) = (v.get("method").and_then(|m| m.as_str()), v.get("id")) {
        return match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                Incoming::ApprovalRequest {
                    request_id: id.clone(),
                    params: approval_params(method, &params),
                }
            }
            // An MCP tool call. Codex asks through the MCP elicitation method rather than its
            // own approval methods, so leaving it out of this list did not merely skip a
            // prompt: the -32601 refusal below reaches the model as "user rejected MCP tool
            // call", denying a call nobody was ever asked about.
            "mcpServer/elicitation/request" => {
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                Incoming::ApprovalRequest {
                    request_id: id.clone(),
                    params: elicitation_params(&params),
                }
            }
            other => Incoming::UnsupportedRequest {
                request_id: id.clone(),
                method: other.to_string(),
            },
        };
    }

    // codex → client notification: method without id.
    if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        if method == "turn/started" {
            let turn_id = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(|i| i.as_str())
                .unwrap_or_default()
                .to_string();
            return match turn_id.is_empty() {
                true => Incoming::Ignored,
                false => Incoming::TurnStarted { turn_id },
            };
        }
        if method == "turn/completed" {
            return Incoming::TurnEnded;
        }
        // Not for the timeline, which has the item already; only what a later approval shows.
        if method == "item/fileChange/patchUpdated" {
            return match file_changes_of(method, &params) {
                Some((item_id, changes)) => Incoming::FileChanges { item_id, changes },
                None => Incoming::Ignored,
            };
        }
        if method == "thread/tokenUsage/updated" {
            return match token_usage(&params) {
                Some((tokens, window)) => Incoming::TokenUsage { tokens, window },
                None => Incoming::Ignored,
            };
        }
        if is_timeline_update(method) {
            return Incoming::Update { method: method.to_string(), params };
        }
        return Incoming::Ignored;
    }

    // Replies to our own requests.
    if let Some(err) = v.get("error") {
        let message = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown error")
            .to_string();
        return Incoming::Failed { message };
    }
    let Some(result) = v.get("result") else {
        return Incoming::Ignored;
    };
    match v.get("id").and_then(|i| i.as_i64()) {
        Some(ID_INITIALIZE) => Incoming::Initialized,
        Some(ID_THREAD) => match result
            .get("thread")
            .and_then(|t| t.get("id"))
            .and_then(|i| i.as_str())
        {
            Some(tid) => Incoming::ThreadReady { thread_id: tid.to_string() },
            None => Incoming::Failed {
                message: "codex app-server가 thread id를 반환하지 않았습니다".to_string(),
            },
        },
        // turn/start replies only confirm the turn was accepted; the turn ends with the
        // turn/completed notification, not here.
        _ => Incoming::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_carries_the_permission_mode_as_its_approval_policy() {
        // Why this is a turn parameter and not a launch one: codex documents
        // `turn/start.approvalPolicy` as an override "for this turn and subsequent turns", which
        // is what lets the chip take effect without stopping the child.
        let asking = turn_start(1, "t", "hi", "", None);
        assert_eq!(asking["params"]["approvalPolicy"], "on-request");
        let silent = turn_start(1, "t", "hi", "bypassPermissions", None);
        assert_eq!(silent["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn a_turn_carries_the_picked_effort_and_none_leaves_it_out() {
        assert_eq!(turn_start(1, "t", "hi", "", Some("high"))["params"]["effort"], "high");
        assert!(turn_start(1, "t", "hi", "", None)["params"].get("effort").is_none());
        assert!(turn_start(1, "t", "hi", "", Some(""))["params"].get("effort").is_none());
    }

    #[test]
    fn only_the_stop_asking_modes_map_to_never() {
        for mode in ["", "plan", "acceptEdits", "unknown-mode"] {
            assert_eq!(approval_policy_for(mode), "on-request", "mode {mode}");
        }
        for mode in ["auto", "dontAsk", "bypassPermissions"] {
            assert_eq!(approval_policy_for(mode), "never", "mode {mode}");
        }
    }

    /// Lines captured from a real `codex app-server` run (codex-cli 0.147.0), trimmed to the
    /// fields this module reads.
    fn line(text: &str) -> Value {
        serde_json::from_str(text).expect("valid json")
    }

    /// RLY-5-74. Captured from a real `codex app-server` run (codex-cli 0.154.0), trimmed to the
    /// fields this module reads.
    #[test]
    fn the_model_catalogue_is_read_in_the_order_codex_gave_it() {
        let reply = line(
            r#"{"id":900,"result":{"data":[
                {"id":"gpt-5.6-sol","model":"gpt-5.6-sol","displayName":"GPT-5.6-Sol","hidden":false,"isDefault":true},
                {"id":"gpt-5.6-terra","model":"gpt-5.6-terra","displayName":"GPT-5.6-Terra","hidden":false,"isDefault":false}
            ]}}"#,
        );
        assert_eq!(models_of(&reply), vec!["gpt-5.6-sol", "gpt-5.6-terra"]);
    }

    #[test]
    fn a_model_codex_hides_from_its_own_picker_is_not_offered_in_ours() {
        let reply = line(
            r#"{"id":900,"result":{"data":[
                {"id":"shown","model":"shown","hidden":false},
                {"id":"internal","model":"internal","hidden":true},
                {"id":"nameless","model":"","hidden":false}
            ]}}"#,
        );
        assert_eq!(models_of(&reply), vec!["shown"]);
    }

    #[test]
    fn anything_that_is_not_a_catalogue_reads_as_no_models() {
        // An error reply, a notification that happens to carry the id, a truncated line: all of
        // them mean the same thing to the caller, which is that nothing could be asked.
        for text in [
            r#"{"id":900,"error":{"code":-32601,"message":"unknown method"}}"#,
            r#"{"method":"remoteControl/status/changed","params":{}}"#,
            r#"{"id":900,"result":{}}"#,
        ] {
            assert!(models_of(&line(text)).is_empty(), "{text}");
        }
    }

    #[test]
    fn handshake_reply_is_recognized() {
        let v = line(r#"{"id":1,"result":{"userAgent":"x","codexHome":"/h"}}"#);
        assert!(matches!(classify(&v), Incoming::Initialized));
    }

    #[test]
    fn thread_reply_carries_the_thread_id() {
        let v = line(r#"{"id":2,"result":{"thread":{"id":"01a00a78-6bdc","sessionId":"01a00a78-6bdc"}}}"#);
        match classify(&v) {
            Incoming::ThreadReady { thread_id } => assert_eq!(thread_id, "01a00a78-6bdc"),
            _ => panic!("expected ThreadReady"),
        }
    }

    #[test]
    fn turn_lifecycle_is_tracked() {
        let started = line(r#"{"method":"turn/started","params":{"threadId":"t","turn":{"id":"01a00a78-6cb4","status":"inProgress"}}}"#);
        match classify(&started) {
            Incoming::TurnStarted { turn_id } => assert_eq!(turn_id, "01a00a78-6cb4"),
            _ => panic!("expected TurnStarted"),
        }
        let completed = line(r#"{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"01a00a78-6cb4","status":"completed"}}}"#);
        assert!(matches!(classify(&completed), Incoming::TurnEnded));
    }

    #[test]
    fn token_usage_reports_the_input_side_and_window() {
        let v = line(
            r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"t","tokenUsage":{"total":{"inputTokens":14070},"last":{"inputTokens":14070,"cachedInputTokens":9984,"outputTokens":5},"modelContextWindow":272000}}}"#,
        );
        match classify(&v) {
            Incoming::TokenUsage { tokens, window } => {
                assert_eq!(tokens, 14070);
                assert_eq!(window, Some(272_000));
            }
            _ => panic!("expected TokenUsage"),
        }
    }

    #[test]
    fn message_deltas_reach_the_timeline_and_bookkeeping_does_not() {
        let delta = line(r#"{"method":"item/agentMessage/delta","params":{"itemId":"msg_04","delta":"pong"}}"#);
        match classify(&delta) {
            Incoming::Update { method, params } => {
                assert_eq!(method, "item/agentMessage/delta");
                assert_eq!(params["delta"], "pong");
            }
            _ => panic!("expected Update"),
        }
        let noise = line(r#"{"method":"mcpServer/startupStatus/updated","params":{"name":"x","status":"ready"}}"#);
        assert!(matches!(classify(&noise), Incoming::Ignored));
    }

    /// The decision list here is the one codex actually sent for an escalation: no
    /// `decline`, and an amendment variant this client cannot compose.
    #[test]
    fn an_mcp_elicitation_is_an_approval_request() {
        // Regression: this arrived as UnsupportedRequest, was answered -32601, and codex
        // reported it to the model as "user rejected MCP tool call".
        let v = serde_json::json!({
            "id": 0,
            "method": "mcpServer/elicitation/request",
            "params": {
                "serverName": "tracker",
                "message": "Allow the tracker MCP server to run tool \"search_issues\"?"
            }
        });
        match classify(&v) {
            Incoming::ApprovalRequest { request_id, params } => {
                assert_eq!(request_id, serde_json::json!(0));
                assert!(params["toolCall"]["title"]
                    .as_str()
                    .unwrap()
                    .contains("search_issues"));
                assert_eq!(params["options"][0]["optionId"], "elicit:accept");
            }
            _ => panic!("expected an approval request"),
        }
    }

    #[test]
    fn elicitation_and_approval_answer_in_different_shapes() {
        let id = serde_json::json!(7);
        assert_eq!(approval_response(&id, "elicit:accept")["result"]["action"], "accept");
        assert_eq!(approval_response(&id, "accept")["result"]["decision"], "accept");
    }

    #[test]
    fn approval_request_is_reshaped_for_the_permission_ui() {
        let v = line(
            r#"{"id":0,"method":"item/commandExecution/requestApproval","params":{"threadId":"t","turnId":"u","itemId":"exec-7a","command":"printf probe >> ~/out.txt","cwd":"/w","reason":"May I write outside the workspace?","availableDecisions":["accept",{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["/bin/zsh"]}},"cancel"]}}"#,
        );
        match classify(&v) {
            Incoming::ApprovalRequest { request_id, params } => {
                // Zero is a valid id, and the reply has to echo it exactly.
                assert_eq!(request_id, serde_json::json!(0));
                assert_eq!(
                    params["toolCall"]["title"],
                    "printf probe >> ~/out.txt — May I write outside the workspace?"
                );
                let options = params["options"].as_array().expect("options");
                let ids: Vec<&str> = options.iter().filter_map(|o| o["optionId"].as_str()).collect();
                // The amendment variant is dropped; cancel already refuses, so no decline
                // is appended.
                assert_eq!(ids, ["accept", "cancel"]);
            }
            _ => panic!("expected ApprovalRequest"),
        }
    }

    #[test]
    fn a_request_with_no_refusal_offered_gets_one() {
        let v = line(
            r#"{"id":1,"method":"item/commandExecution/requestApproval","params":{"command":"ls","availableDecisions":["accept"]}}"#,
        );
        match classify(&v) {
            Incoming::ApprovalRequest { params, .. } => {
                let ids: Vec<&str> = params["options"]
                    .as_array()
                    .expect("options")
                    .iter()
                    .filter_map(|o| o["optionId"].as_str())
                    .collect();
                assert_eq!(ids, ["accept", "decline"]);
            }
            _ => panic!("expected ApprovalRequest"),
        }
    }

    /// File-change approvals carry no decision list at all.
    #[test]
    fn file_change_approval_falls_back_to_the_standard_choices() {
        let v = line(
            r#"{"id":2,"method":"item/fileChange/requestApproval","params":{"threadId":"t","turnId":"u","itemId":"i","startedAtMs":1}}"#,
        );
        match classify(&v) {
            Incoming::ApprovalRequest { params, .. } => {
                assert_eq!(params["toolCall"]["title"], "파일 변경");
                let ids: Vec<&str> = params["options"]
                    .as_array()
                    .expect("options")
                    .iter()
                    .filter_map(|o| o["optionId"].as_str())
                    .collect();
                assert_eq!(ids, ["accept", "acceptForSession", "decline"]);
            }
            _ => panic!("expected ApprovalRequest"),
        }
    }

    /// S-48. The approval names its item; the item's `changes` come on `item/started` (and again on
    /// `item/completed` and `item/fileChange/patchUpdated`) in the shape codex 0.160.0's generated
    /// schema gives (`FileUpdateChange`), and become one patch.
    #[test]
    fn a_file_change_approval_names_its_item_and_the_item_s_changes_become_one_patch() {
        let asked = line(r#"{"id":2,"method":"item/fileChange/requestApproval","params":{"threadId":"t","turnId":"u","itemId":"fc_1","startedAtMs":1}}"#);
        let Incoming::ApprovalRequest { params, .. } = classify(&asked) else { panic!("expected ApprovalRequest") };
        assert_eq!(params["itemId"], "fc_1");
        let command = line(r#"{"id":3,"method":"item/commandExecution/requestApproval","params":{"itemId":"x","command":"ls"}}"#);
        let Incoming::ApprovalRequest { params, .. } = classify(&command) else { panic!("expected ApprovalRequest") };
        assert!(params.get("itemId").is_none(), "only a file change is looked up");

        let started = line(r#"{"method":"item/started","params":{"threadId":"t","turnId":"u","item":{"type":"fileChange","id":"fc_1","status":"inProgress","changes":[
            {"path":"/w/new.md","kind":{"type":"add"},"diff":"one\ntwo\n"},
            {"path":"/w/old.md","kind":{"type":"delete"},"diff":"gone\n"},
            {"path":"/w/a.rs","kind":{"type":"update","move_path":"/w/b.rs"},"diff":"@@ -1 +1 @@\n-a\n+b\n\n\nMoved to: /w/b.rs"}
        ]}}}"#);
        let Incoming::Update { method, params } = classify(&started) else { panic!("expected Update") };
        let (id, changes) = file_changes_of(&method, &params).expect("a file change item");
        assert_eq!(id, "fc_1");
        let (path, diff) = patch_of(&changes).expect("a patch");
        assert_eq!(path, "/w/new.md, /w/old.md, /w/a.rs");
        assert_eq!(
            diff,
            concat!(
                "/w/new.md\n--- /dev/null\n+++ /w/new.md\n@@ -0,0 +1,2 @@ 새 파일\n+one\n+two\n",
                "/w/old.md\n--- /w/old.md\n+++ /dev/null\n@@ -1,1 +0,0 @@ 지움\n-gone\n",
                "/w/a.rs\n--- /w/a.rs\n+++ /w/b.rs\n@@ -1 +1 @@\n-a\n+b\n\n\nMoved to: /w/b.rs\n",
            )
        );

        let updated = line(r#"{"method":"item/fileChange/patchUpdated","params":{"threadId":"t","turnId":"u","itemId":"fc_1","changes":[]}}"#);
        assert!(matches!(classify(&updated), Incoming::FileChanges { item_id, .. } if item_id == "fc_1"));
        let other = line(r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"c"}}}"#);
        let Incoming::Update { method, params } = classify(&other) else { panic!("expected Update") };
        assert!(file_changes_of(&method, &params).is_none());
        assert!(patch_of(&serde_json::json!([])).is_none());
        assert!(patch_of(&serde_json::json!([{ "path": "/w/a", "kind": { "type": "rename" }, "diff": "" }])).is_none());
    }

    #[test]
    fn unknown_client_calls_are_answered_rather_than_dropped() {
        let v = line(r#"{"id":9,"method":"item/tool/requestUserInput","params":{"questions":[]}}"#);
        match classify(&v) {
            Incoming::UnsupportedRequest { request_id, method } => {
                assert_eq!(request_id, serde_json::json!(9));
                assert_eq!(method, "item/tool/requestUserInput");
            }
            _ => panic!("expected UnsupportedRequest"),
        }
    }
}
