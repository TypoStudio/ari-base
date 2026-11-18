//! Session runtime events → protocol inner events (RLY-2-7).
//!
//! Two event vocabularies meet here, and until this file existed nothing joined them:
//!
//! | | `runtime::sessions` | `desktop/protocol` §4 |
//! |---|---|---|
//! | names | `agent://session/{update,event,permission,permission-resolved}` | `turn.started`, `conversation.delta`, `turn.ended`, `permission.requested`, … |
//! | partition | `(deploymentId, **sessionId**)` | `(deploymentId, **conversationId**, generation)` |
//! | writer | `RuntimeContext::emit` → `Storage::append_event`, `seq` from 1 | `outbox::EventLog::record`, `seq` from 0, no gaps (§4.3) |
//! | reader | the app itself | the browser, through `GET /v1/conversations/:id/events?after=` |
//!
//! A browser polling the `?after=` cursor reads the right-hand column only, so without a
//! translation a conversation would stream nothing at all: the CLI's output was being recorded,
//! under a partition the protocol has no name for.
//!
//! ## The two records are both kept
//!
//! `emit`'s row stays. It is keyed by the session id, which is a different partition of the same
//! table, so the two never collide and neither has to know about the other — and the session
//! record is what `sessions` itself replays (transcripts, the settings window, a job with no
//! conversation at all). What this adds is the protocol-shaped copy, written through the one
//! writer §4.3's gapless `seq` is defined over. Dropping `emit`'s copy would mean changing
//! `sessions.rs` to know about protocol conversations, which is the coupling `RuntimeContext` was
//! introduced to avoid.
//!
//! ## Turn boundaries come from the status, not from a guess
//!
//! `turn.started`/`turn.ended` (§4.2) have no counterpart in the session vocabulary; what there is
//! is the session's `status`, which `sessions` already moves to `Running` when a prompt goes out
//! and back to `Idle`/`Exited`/`Failed` when the CLI reports the end of a turn. So a turn is
//! opened on the first `Running` and closed on the first non-`Running`, and the `commandId` §4.2
//! wants is the last `command.accepted` this bridge saw on that conversation — which it hears
//! through the very same sink, because [`EventLog::record`] publishes there too.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};

use super::chat_attachments;
use super::context::{EventScope, RuntimeContext};
use super::conversations;
use super::events::{EventFilter, RuntimeEvent};
use super::outbox::EventLog;
use super::permissions::{PermissionTable, RaisedPermission, DECIDED_BY_CLOSED};
use super::protocol::{
    ConversationDelta, Decision, InnerEvent, PermissionOption, TurnEnded, TurnStarted,
};
use super::sessions;

/// What one conversation's translation needs to remember between events.
#[derive(Default)]
struct TurnState {
    /// The open turn, if any.
    turn_id: Option<String>,
    /// The command that opened it — §4.2's "어느 명령이 이 턴을 만들었는지".
    command_id: String,
    /// Whether this turn has already been streamed token by token (RLY-5-25).
    ///
    /// Claude Code's stream-json sends both: `stream_event` deltas while it writes, and then the
    /// finished `assistant` message containing the same text. Forwarding both sent the answer
    /// twice — and the copy arrived after `turn.ended`, so the browser drew it as a second row.
    /// The deltas win, because they are what makes the answer appear as it is written.
    streamed: bool,
}

/// Translates one app's session events for as long as it runs.
pub struct Bridge {
    ctx: Arc<dyn RuntimeContext>,
    log: EventLog,
    permissions: PermissionTable,
    turns: Mutex<HashMap<(String, String), TurnState>>,
    /// Inputs of the MCP calls whose result may ask for a conversation's files (IST-53), by
    /// `(deployment, conversation, toolUseId)` until the result arrives.
    upload_calls: Mutex<HashMap<(String, String, String), serde_json::Value>>,
    uploader: Arc<dyn chat_attachments::IssueUploader>,
}

impl Bridge {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> Bridge {
        Bridge {
            log: EventLog::new(Arc::clone(&ctx)),
            permissions: PermissionTable::new(Arc::clone(&ctx)),
            ctx,
            turns: Mutex::new(HashMap::new()),
            upload_calls: Mutex::new(HashMap::new()),
            uploader: Arc::new(chat_attachments::HttpIssueUploader),
        }
    }

    /// Translates one runtime event and records whatever it became.
    ///
    /// Returns the events it recorded, which is what the tests read. An event that translates to
    /// nothing — an app-scoped one, a session with no conversation, a CLI line with no text —
    /// returns an empty list and is not an error: most of what a CLI emits is not a protocol
    /// event, and treating that as a failure would fill the log with one line per token.
    pub fn absorb(&self, event: &RuntimeEvent) -> Vec<InnerEvent> {
        let EventScope::Conversation {
            deployment_id,
            conversation_id: partition,
        } = &event.scope
        else {
            return Vec::new();
        };

        // The protocol's own events come back through this sink (`EventLog::record` publishes),
        // and one of them is worth remembering: the command that is about to open a turn.
        if event.name == "command.accepted" {
            if let Some(command_id) = event.payload.get("commandId").and_then(|v| v.as_str()) {
                self.turns
                    .lock()
                    .expect("bridge lock")
                    .entry((deployment_id.clone(), partition.clone()))
                    .or_default()
                    .command_id = command_id.to_string();
            }
            return Vec::new();
        }

        if !matches!(
            event.name.as_str(),
            sessions::EVENT_SESSION_EVENT
                | sessions::EVENT_SESSION_UPDATE
                | sessions::EVENT_SESSION_PERMISSION
                | sessions::EVENT_SESSION_PERMISSION_DONE
        ) {
            return Vec::new();
        }

        // `partition` is a session id here. A session with no protocol conversation — a job, a
        // conversation started from the settings window — has nothing to translate *into*, and
        // inventing a conversation for it would put rows in a partition no browser may read.
        let conversation = match conversations::conversation_of_session(
            self.ctx.as_ref(),
            deployment_id,
            partition,
        ) {
            Ok(Some(conversation)) => conversation,
            Ok(None) => return Vec::new(),
            Err(e) => {
                eprintln!("[relay] session→conversation lookup failed: {e}");
                return Vec::new();
            }
        };

        // A quick conversation's turn is opened, answered and closed by `quickchat` itself — the
        // answer it records is the reply with the tool-call JSON stripped and the notes prepended,
        // under a turn id it minted. The session behind it is joined so that the *process* reaches
        // the browser: tool calls, thinking, permission prompts (RLY-5-25). Translating its text
        // and its status as well put the same answer on screen a second time, on a turn the
        // browser had never been told about — which it drew as 다른 탭에서 시작한 대화 (RLY-5-43).
        let quick = matches!(
            conversations::kind(self.ctx.as_ref(), deployment_id, &conversation),
            Ok(Some(ref kind)) if kind == "quick"
        );

        let produced = match event.name.as_str() {
            sessions::EVENT_SESSION_UPDATE if quick => {
                self.on_session_settled(deployment_id, &conversation, &event.payload)
            }
            sessions::EVENT_SESSION_UPDATE => {
                let mut produced = self.on_mode(deployment_id, &conversation, &event.payload);
                produced.extend(self.on_session_settled(deployment_id, &conversation, &event.payload));
                produced.extend(self.on_status(deployment_id, &conversation, &event.payload));
                produced
            }
            sessions::EVENT_SESSION_EVENT => {
                let mut produced = self.on_output(deployment_id, &conversation, &event.payload);
                if quick {
                    produced.retain(|event| {
                        !matches!(event, InnerEvent::ConversationDelta(delta) if delta.channel == "assistant")
                    });
                }
                produced
            }
            sessions::EVENT_SESSION_PERMISSION => {
                self.on_permission(deployment_id, &conversation, &event.payload)
            }
            _ => self.on_permission_resolved(deployment_id, &conversation, &event.payload),
        };

        produced
            .into_iter()
            .filter_map(|event| {
                match self.log.record(deployment_id, &conversation, event) {
                    Ok(recorded) => Some(recorded.event),
                    Err(e) => {
                        eprintln!("[relay] translated event not recorded: {e}");
                        None
                    }
                }
            })
            .collect()
    }

    /// Subscribes and translates until the app stops. One task for the whole app.
    pub async fn run(self: Arc<Self>) {
        let mut rx = self.ctx.events().subscribe(EventFilter::All);
        while let Some(event) = rx.recv().await {
            self.absorb(&event);
        }
    }

    // ---- the four translations ----

    /// The session's permission mode, when it has moved away from the one the conversation records.
    ///
    /// The browser reads a conversation's mode from its start record (`conversation.snapshot`'s
    /// `mode`), and nothing ever wrote that after the start. So a mode the agent switched to itself
    /// — `EnterPlanMode`, or leaving plan mode — or one set from the picker in place left the dialog
    /// showing the old one, and a relaunch (which starts from the record) went back to it.
    ///
    /// Pushed as a fresh snapshot because that is an event every browser already applies. A new
    /// event type would be refused outright by a page that predates it (`unknown inner.type`),
    /// breaking the poll for any deployment whose web lags this app.
    fn on_mode(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let Some(mode) = payload.get("permissionMode").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        let mut start = match conversations::load_start(self.ctx.as_ref(), deployment_id, conversation) {
            Ok(start) => start,
            Err(e) => {
                eprintln!("[relay] conversation start not readable: {e}");
                return Vec::new();
            }
        };
        // No runner means no start record (a conversation from before it existed); writing a mode
        // into an empty one would make it look like a start record it is not.
        if start.mode == mode || start.runner_id.is_empty() {
            return Vec::new();
        }
        start.mode = mode.to_string();
        if let Err(e) = conversations::save_start(self.ctx.as_ref(), deployment_id, conversation, &start) {
            eprintln!("[relay] conversation mode not stored: {e}");
            return Vec::new();
        }
        match conversations::snapshot(&self.ctx, deployment_id, conversation) {
            Ok(Some((event, _))) => vec![event],
            Ok(None) => Vec::new(),
            Err(e) => {
                eprintln!("[relay] conversation snapshot not built: {e}");
                Vec::new()
            }
        }
    }

    fn on_status(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let status = payload.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let revision = self.revision(deployment_id, conversation);
        let key = (deployment_id.to_string(), conversation.to_string());
        let mut turns = self.turns.lock().expect("bridge lock");
        let state = turns.entry(key).or_default();

        match status {
            "running" if state.turn_id.is_none() => {
                let turn_id = turn_id();
                state.turn_id = Some(turn_id.clone());
                // Per turn, not per conversation: the next answer may come from a runner that does
                // not stream, and it has to be forwarded whole.
                state.streamed = false;
                vec![InnerEvent::TurnStarted(TurnStarted {
                    conversation_id: conversation.to_string(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    turn_id,
                    command_id: state.command_id.clone(),
                    role: "assistant".into(),
                    revision,
                })]
            }
            "idle" | "exited" | "failed" => match state.turn_id.take() {
                Some(turn_id) => vec![InnerEvent::TurnEnded(TurnEnded {
                    conversation_id: conversation.to_string(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    turn_id,
                    command_id: state.command_id.clone(),
                    // §4.2's four outcomes. `exited` is `unknown` rather than `completed`: the
                    // child went away, and design §8 refuses to claim a turn finished when what
                    // is known is only that the process is gone.
                    outcome: match status {
                        "idle" => "completed",
                        "failed" => "failed",
                        _ => "unknown",
                    }
                    .into(),
                    revision,
                    usage: usage_of(payload),
                })],
                None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// The turn these events belong to, or `""` when this conversation has none open.
    fn turn_id_for(&self, deployment_id: &str, conversation: &str) -> String {
        self.turns
            .lock()
            .expect("bridge lock")
            .get(&(deployment_id.to_string(), conversation.to_string()))
            .and_then(|state| state.turn_id.clone())
            .unwrap_or_default()
    }

    /// Fills in the conversation id the event is for. `generation`/`seq`/`emittedAtMs` are stamped
    /// by `EventLog::record`, which is the only thing that knows them.
    fn stamp_conversation(&self, conversation: &str, event: InnerEvent) -> InnerEvent {
        match event {
            InnerEvent::ConversationToolCall(mut call) => {
                call.conversation_id = conversation.to_string();
                InnerEvent::ConversationToolCall(call)
            }
            InnerEvent::ConversationToolResult(mut result) => {
                result.conversation_id = conversation.to_string();
                InnerEvent::ConversationToolResult(result)
            }
            other => other,
        }
    }

    fn on_output(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let Some(inner) = payload.get("event") else {
            return Vec::new();
        };

        // The tool calls and their results, as themselves (RLY-5-66). One CLI message can carry a
        // sentence *and* the call it introduces, so these are added to the text below rather than
        // replacing it — returning early here dropped "Let me check the tests" on the floor.
        let tools = tool_events_of(inner, &self.turn_id_for(deployment_id, conversation));
        for (turn_id, pending) in self.chat_uploads(deployment_id, conversation, &tools) {
            self.spawn_chat_upload(deployment_id, conversation, turn_id, pending);
        }

        let mut out: Vec<InnerEvent> = Vec::new();
        if let Some((channel, text)) = text_of(inner).filter(|(_, text)| !text.is_empty()) {
            let turn_id = {
                let mut turns = self.turns.lock().expect("bridge lock");
                let state = turns.get_mut(&(deployment_id.to_string(), conversation.to_string()));
                match state {
                    Some(state) => {
                        // The same answer arrives twice from a CLI that streams: as deltas, then
                        // whole. Keep the deltas and drop the summary, or the browser shows it
                        // twice. Only the text repeats — the tool events below still go out.
                        Some(state.turn_id.clone().unwrap_or_default())
                            .filter(|_| !repeats_streamed(inner, &mut state.streamed))
                    }
                    None => Some(String::new()),
                }
            };
            if let Some(turn_id) = turn_id {
                out.push(InnerEvent::ConversationDelta(ConversationDelta {
                    conversation_id: conversation.to_string(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    turn_id,
                    channel,
                    text_delta: text,
                }));
            }
        }

        out.extend(tools);
        out.into_iter()
            .map(|event| self.stamp_conversation(conversation, event))
            .collect()
    }

    /// The uploads this batch of tool events asks for (IST-53): a result of an upload tool whose
    /// call this bridge saw, read against that call's own `attachments`.
    fn chat_uploads(
        &self,
        deployment_id: &str,
        conversation: &str,
        tools: &[InnerEvent],
    ) -> Vec<(String, chat_attachments::Pending)> {
        let mut calls = self.upload_calls.lock().expect("bridge lock");
        let mut out = Vec::new();
        for event in tools {
            match event {
                InnerEvent::ConversationToolCall(call) if chat_attachments::is_upload_tool(&call.name) => {
                    let key = (deployment_id.to_string(), conversation.to_string(), call.tool_use_id.clone());
                    calls.insert(key, call.input.clone());
                }
                InnerEvent::ConversationToolResult(result) => {
                    let key = (deployment_id.to_string(), conversation.to_string(), result.tool_use_id.clone());
                    let Some(input) = calls.remove(&key) else { continue };
                    if !result.ok {
                        continue;
                    }
                    if let Some(pending) = chat_attachments::pending_of(&input, &result.text) {
                        out.push((result.turn_id.clone(), pending));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Uploads in the background and reports it as a tool row of its own, so the conversation shows
    /// which files reached the issue and which were skipped.
    fn spawn_chat_upload(
        &self,
        deployment_id: &str,
        conversation: &str,
        turn_id: String,
        pending: chat_attachments::Pending,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            eprintln!("[relay] chat attachments not uploaded: no runtime");
            return;
        };
        // The conversation's own account (IST-75): the files land on the issue as that person.
        let account = conversations::account_of(self.ctx.as_ref(), deployment_id, conversation);
        let Some(token) = self.ctx.account_token(deployment_id, &account) else {
            eprintln!("[relay] chat attachments not uploaded: not signed in");
            return;
        };
        let org_id = conversations::load_start(self.ctx.as_ref(), deployment_id, conversation)
            .map(|start| start.org_id)
            .unwrap_or_default();
        let ctx = Arc::clone(&self.ctx);
        let log = self.log.clone();
        let uploader = Arc::clone(&self.uploader);
        let deployment_id = deployment_id.to_string();
        let conversation = conversation.to_string();
        handle.spawn(async move {
            let target = chat_attachments::Target {
                deployment_id: deployment_id.clone(),
                token,
                org_id,
                project_id: pending.project_id.clone(),
                issue_id: pending.issue_id.clone(),
            };
            let tool_use_id = format!("{}_{}", chat_attachments::REPORT_TOOL, random_suffix());
            let call = InnerEvent::ConversationToolCall(super::protocol::ConversationToolCall {
                conversation_id: conversation.clone(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.clone(),
                tool_use_id: tool_use_id.clone(),
                name: chat_attachments::REPORT_TOOL.to_string(),
                input: serde_json::json!({ "code": pending.code, "attachments": pending.attachments }),
                input_truncated: false,
            });
            if let Err(e) = log.record(&deployment_id, &conversation, call) {
                eprintln!("[relay] chat attachment row not recorded: {e}");
            }
            let out = chat_attachments::upload(
                ctx.as_ref(),
                uploader.as_ref(),
                &target,
                &conversation,
                &pending.attachments,
            )
            .await;
            let result = InnerEvent::ConversationToolResult(super::protocol::ConversationToolResult {
                conversation_id: conversation.clone(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id,
                tool_use_id,
                ok: out.skipped.is_empty(),
                text: out.summary(&pending.code),
                truncated: false,
            });
            if let Err(e) = log.record(&deployment_id, &conversation, result) {
                eprintln!("[relay] chat attachment result not recorded: {e}");
            }
        });
    }

    fn on_permission(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let params = payload.get("params").cloned().unwrap_or(serde_json::Value::Null);
        let internal_ref = payload
            .get("requestId")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let turn_id = self
            .turns
            .lock()
            .expect("bridge lock")
            .get(&(deployment_id.to_string(), conversation.to_string()))
            .and_then(|s| s.turn_id.clone())
            .unwrap_or_default();

        let tool_name = params
            .get("toolName")
            .and_then(|v| v.as_str())
            .unwrap_or("tool")
            .to_string();
        let title = params
            .get("toolCall")
            .and_then(|c| c.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let raised = RaisedPermission {
            turn_id,
            summary: permission_summary(&tool_name, title, params.get("input")),
            tool_name,
            native: needs_native_confirm(&params),
            options: offered_options(&params),
            internal_ref,
            request: params,
        };
        match self.permissions.raise(deployment_id, conversation, raised) {
            Ok(event) => vec![event],
            Err(e) => {
                eprintln!("[relay] permission not recorded: {e}");
                Vec::new()
            }
        }
    }

    /// A prompt answered at this machine rather than through `permission.respond`.
    ///
    /// The settings window can answer one, and design §8 wants every tab to learn the outcome
    /// whoever produced it. An answer that *did* come through a command has already claimed the
    /// row, so the lookup finds nothing open and this records nothing — which is what keeps one
    /// decision from being announced twice.
    fn on_permission_resolved(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let Some(request_id) = payload.get("requestId") else {
            return Vec::new();
        };
        match self
            .permissions
            .claim_by_internal_ref(deployment_id, conversation, request_id)
        {
            Ok(Some(claimed)) => vec![self.permissions.decided_event(
                conversation,
                &claimed,
                "",
                "app",
            )],
            Ok(None) => Vec::new(),
            Err(e) => {
                eprintln!("[relay] local permission decision not recorded: {e}");
                Vec::new()
            }
        }
    }

    /// Closes the prompts a session can no longer answer (IST-22).
    ///
    /// A CLI blocks its turn on a prompt, so a session that went back to `idle` has none open, and
    /// one that `exited` or `failed` has nobody left to answer. Any row still open is dead: without an
    /// expiry it would stay on screen for good, and answering it would reach no one. Runs for quick
    /// conversations too — their turns are `quickchat`'s, but the prompts are the session's.
    fn on_session_settled(
        &self,
        deployment_id: &str,
        conversation: &str,
        payload: &serde_json::Value,
    ) -> Vec<InnerEvent> {
        let status = payload.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(status, "idle" | "exited" | "failed") {
            return Vec::new();
        }
        self.close_prompts(deployment_id, conversation)
    }

    /// Closes one conversation's open prompts and returns the `permission.decided` for each.
    fn close_prompts(&self, deployment_id: &str, conversation: &str) -> Vec<InnerEvent> {
        match self.permissions.close_pending(deployment_id, conversation) {
            Ok(closed) => closed
                .iter()
                .map(|claimed| {
                    self.permissions
                        .decided_event(conversation, claimed, "", DECIDED_BY_CLOSED)
                })
                .collect(),
            Err(e) => {
                eprintln!("[relay] open permissions not closed: {e}");
                Vec::new()
            }
        }
    }

    /// Closes every prompt left open by the previous run of the app, and records the decisions.
    ///
    /// No CLI child survives the app, so whatever was waiting on these prompts is gone — the next
    /// turn starts a new process that never asked them.
    pub fn close_orphaned_prompts(&self) -> Vec<InnerEvent> {
        let conversations = match self.permissions.conversations_with_open_prompts() {
            Ok(conversations) => conversations,
            Err(e) => {
                eprintln!("[relay] open permissions not readable: {e}");
                return Vec::new();
            }
        };
        let mut recorded = Vec::new();
        for (deployment_id, conversation) in conversations {
            for event in self.close_prompts(&deployment_id, &conversation) {
                match self.log.record(&deployment_id, &conversation, event) {
                    Ok(event) => recorded.push(event.event),
                    Err(e) => eprintln!("[relay] closed permission not recorded: {e}"),
                }
            }
        }
        recorded
    }

    fn revision(&self, deployment_id: &str, conversation: &str) -> u32 {
        super::turns::read(self.ctx.as_ref(), deployment_id, conversation)
            .ok()
            .flatten()
            .map(|row| row.revision)
            .unwrap_or(0)
    }
}

/// Starts the one translation task. Called once, after the runtime context exists.
pub fn spawn(ctx: Arc<dyn RuntimeContext>) {
    let bridge = Arc::new(Bridge::new(ctx));
    bridge.close_orphaned_prompts();
    tauri::async_runtime::spawn(bridge.run());
}

/// `turn_` + 22 base64url characters = 128 bits (§1).
fn turn_id() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("turn_{}", URL_SAFE_NO_PAD.encode(raw))
}

/// 22 base64url characters, for a tool row this app adds itself (IST-53).
fn random_suffix() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// `turn.ended.usage`, when the session reported one.
fn usage_of(payload: &serde_json::Value) -> Option<serde_json::Value> {
    let tokens = payload.get("contextTokens")?.as_u64()?;
    Some(serde_json::json!({
        "contextTokens": tokens,
        "contextWindow": payload.get("contextWindow").and_then(|v| v.as_u64()),
    }))
}

/// The options a permission prompt offered, as §4.2 spells them.
///
/// `sessions::incoming_tool_request` already normalises a plain tool call to `allow`/`deny`; an
/// `AskUserQuestion` carries `questions` instead and has no option list, and the same two choices
/// are what answering it means. A prompt with neither would otherwise be un-answerable, because
/// [`PermissionTable::decide`] refuses an option that was never offered.
/// Whether this prompt has to be answered at this computer (RLY-4-7).
///
/// Two spellings, because two things raise prompts. A runtime that already knows the answer says so
/// with `"native": true` on the params; one that describes the *option* instead — an ACP option whose
/// `kind` names a native confirmation — is read the same way, since a prompt is native-only exactly
/// when one of the things it offers needs the machine's own dialog (design §8's last line).
///
/// Nothing infers it from the tool name. "Which tools are dangerous" is a different question from
/// "which decisions cannot be delegated", and guessing would either lock out ordinary prompts or
/// silently let a native one through.
fn needs_native_confirm(params: &serde_json::Value) -> bool {
    if params.get("native").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    params
        .get("options")
        .and_then(|v| v.as_array())
        .is_some_and(|options| {
            options.iter().any(|option| {
                option.get("native").and_then(|v| v.as_bool()) == Some(true)
                    || option.get("kind").and_then(|v| v.as_str()) == Some("native")
            })
        })
}

fn offered_options(params: &serde_json::Value) -> Vec<PermissionOption> {
    let listed: Vec<PermissionOption> = params
        .get("options")
        .and_then(|v| v.as_array())
        .map(|options| {
            options
                .iter()
                .filter_map(|option| {
                    let option_id = option.get("optionId")?.as_str()?.to_string();
                    let label = option
                        .get("name")
                        .or_else(|| option.get("label"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&option_id)
                        .to_string();
                    Some(PermissionOption { option_id, label })
                })
                .collect()
        })
        .unwrap_or_default();

    if !listed.is_empty() {
        return listed;
    }
    vec![
        PermissionOption {
            option_id: "allow".into(),
            label: "허용".into(),
        },
        PermissionOption {
            option_id: "deny".into(),
            label: "거부".into(),
        },
    ]
}

/// Whether this CLI line repeats what the same turn has already streamed.
///
/// Claude Code's stream-json sends an answer twice: `stream_event` deltas while it writes, then the
/// whole `assistant` message. `streamed` is the caller's per-turn flag — set here when the first
/// shape is seen — and the answer is whether the second shape should be dropped. Shared between
/// [`Bridge::on_output`] and the quick chat's reply reader (`quickchat::read_reply`), which reads the
/// same raw lines and had its own copy of neither the flag nor the rule (RLY-5-41).
pub fn repeats_streamed(event: &serde_json::Value, streamed: &mut bool) -> bool {
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "stream_event" {
        *streamed = true;
        return false;
    }
    // Only a message *with text* repeats the stream. A tool-call-only message carries the one
    // thing the deltas did not, and dropping it once any text had streamed in the same turn is
    // what took the step rows away again mid-turn.
    kind == "assistant" && *streamed && has_text(event)
}

/// Whether a whole `assistant` message carries any text part.
fn has_text(event: &serde_json::Value) -> bool {
    event
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .is_some_and(|parts| {
            parts.iter().any(|part| {
                part.get("type").and_then(|v| v.as_str()) == Some("text")
                    && part.get("text").and_then(|v| v.as_str()).is_some_and(|t| !t.is_empty())
            })
        })
}

/// How much of a tool's arguments travels. Enough to see which file or command it was.
const MAX_TOOL_INPUT_CHARS: usize = 2_000;
/// How much of a tool's output travels. File contents and command output arrive here, and an event
/// is not a place to keep them whole — the browser caps its own display at 20,000 characters, so
/// this sits well inside what a reader would ever see.
const MAX_TOOL_RESULT_CHARS: usize = 8_000;

/// Cuts a string to `max` characters, on a character boundary, and says whether it cut.
/// Keys whose value is the substance of a tool call — what an approval is actually about.
const PERMISSION_SUBJECT_KEYS: &[&str] =
    &["command", "query", "sql", "script", "file_path", "path", "pattern", "url", "prompt"];
const MAX_PERMISSION_SUMMARY_CHARS: usize = 2000;

/// What the approval box says about a call (IST-7).
///
/// The CLI's title for a `can_use_tool` request is its display name — `Bash` — which is the tool,
/// not the call. Approving `Bash` without seeing the command is a guess, and the protocol carries
/// only `summary`, so when the title says no more than the tool name the call's own subject (the
/// command, the path, the query) is what goes out instead.
fn permission_summary(tool_name: &str, title: &str, input: Option<&serde_json::Value>) -> String {
    if !title.is_empty() && title != tool_name {
        return title.to_string();
    }
    let subject = input.and_then(|input| {
        PERMISSION_SUBJECT_KEYS
            .iter()
            .filter_map(|key| input.get(*key).and_then(|v| v.as_str()))
            .find(|v| !v.trim().is_empty())
    });
    if let Some(subject) = subject {
        let (text, cut) = clip(subject, MAX_PERMISSION_SUMMARY_CHARS);
        return if cut { format!("{text}…") } else { text };
    }
    // No key this function knows by name, but arguments all the same. Printed rather than dropped:
    // the alternative is a box that says `Edit` and nothing else, which is a name where a decision
    // should be. The browser reads `summary` as the body of the prompt, so this is the only place
    // the arguments can reach it — `permission.requested` carries no structured input.
    if let Some(args) = input.and_then(|v| v.as_object()).filter(|o| !o.is_empty()) {
        let rendered = serde_json::Value::Object(args.clone()).to_string();
        let (text, cut) = clip(&rendered, MAX_PERMISSION_SUMMARY_CHARS);
        return if cut { format!("{text}…") } else { text };
    }
    title.to_string()
}

fn clip(text: &str, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text.to_string(), false);
    }
    (text.chars().take(max).collect(), true)
}

/// Trims a tool's arguments without changing their shape.
///
/// Strings are the only thing that gets long — a heredoc, a patch, a file's contents — so each is
/// clipped in place and the object keeps its keys. A reader can still see *which* arguments there
/// were, which is most of what the row is for.
fn clip_input(value: &serde_json::Value) -> (serde_json::Value, bool) {
    match value {
        serde_json::Value::String(text) => {
            let (clipped, cut) = clip(text, MAX_TOOL_INPUT_CHARS);
            (serde_json::Value::String(clipped), cut)
        }
        serde_json::Value::Array(items) => {
            let mut cut = false;
            let out = items
                .iter()
                .map(|item| {
                    let (value, item_cut) = clip_input(item);
                    cut |= item_cut;
                    value
                })
                .collect();
            (serde_json::Value::Array(out), cut)
        }
        serde_json::Value::Object(fields) => {
            let mut cut = false;
            let mut out = serde_json::Map::new();
            for (key, item) in fields {
                let (value, item_cut) = clip_input(item);
                cut |= item_cut;
                out.insert(key.clone(), value);
            }
            (serde_json::Value::Object(out), cut)
        }
        other => (other.clone(), false),
    }
}

/// Whatever a `tool_result` part put in `content`, as text.
///
/// Claude Code sends a string for a simple result and a list of content blocks for a rich one; both
/// end up on screen as the same thing, so both are rendered here rather than in the browser.
fn result_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The tool calls and results in one CLI message (RLY-5-66).
///
/// Claude Code puts a call in an `assistant` message as a `tool_use` part, and its answer in the
/// *next* `user` message as a `tool_result` part quoting the same id. Both shapes are read here so
/// the browser gets a row it can expand and a result that completes it, instead of the display
/// string the `tool` channel used to carry.
fn tool_events_of(event: &serde_json::Value, turn_id: &str) -> Vec<InnerEvent> {
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    // Codex says the same things in its own words (RLY-5-77).
    if kind == "codex" {
        return codex_tool_events(event, turn_id);
    }
    if kind != "assistant" && kind != "user" {
        return Vec::new();
    }
    let Some(parts) = event
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(|v| v.as_str()) {
            Some("tool_use") => {
                let (input, input_truncated) =
                    clip_input(part.get("input").unwrap_or(&serde_json::Value::Null));
                out.push(InnerEvent::ConversationToolCall(
                    super::protocol::ConversationToolCall {
                        conversation_id: String::new(),
                        generation: 0,
                        seq: 0,
                        emitted_at_ms: 0,
                        turn_id: turn_id.to_string(),
                        tool_use_id: part
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        name: part
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string(),
                        input,
                        input_truncated,
                    },
                ));
            }
            Some("tool_result") => {
                let (text, truncated) = clip(
                    &result_text(part.get("content").unwrap_or(&serde_json::Value::Null)),
                    MAX_TOOL_RESULT_CHARS,
                );
                out.push(InnerEvent::ConversationToolResult(
                    super::protocol::ConversationToolResult {
                        conversation_id: String::new(),
                        generation: 0,
                        seq: 0,
                        emitted_at_ms: 0,
                        turn_id: turn_id.to_string(),
                        tool_use_id: part
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        // Absent means it worked: `is_error` is only written when it did not.
                        ok: !part
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        text,
                        truncated,
                    },
                ));
            }
            _ => {}
        }
    }
    out
}

/// The codex app-server's tool activity, as the same two events (RLY-5-77).
///
/// Claude's stream-json puts a call in an `assistant` message; codex reports items instead —
/// `item/started` opens one and `item/completed` settles it, with the same `id` on both. Three
/// item types are tool calls: a shell command, a file edit and an MCP call. Everything else
/// (`agentMessage`, `reasoning`, …) is text or bookkeeping and is handled elsewhere.
///
/// Field names are from the CLI's own generated schema (`codex app-server generate-json-schema`,
/// codex-cli 0.154.0), not from memory.
///
/// Without this, a codex runner on the relay road reported **nothing it was doing**: `text_of`
/// reads only the message deltas, so a run that spent minutes in shell commands showed an idle
/// spinner.
fn codex_tool_events(event: &serde_json::Value, turn_id: &str) -> Vec<InnerEvent> {
    let method = event.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let started = match method {
        "item/started" => true,
        "item/completed" => false,
        _ => return Vec::new(),
    };
    let Some(item) = event.get("params").and_then(|p| p.get("item")) else {
        return Vec::new();
    };
    let tool_use_id = item
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if tool_use_id.is_empty() {
        // The id is what pairs the two halves; a call that cannot be paired would open a row that
        // never settles, which reads as a command still running long after the turn ended.
        return Vec::new();
    }
    let str_of = |key: &str| item.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    // `failed` and `declined` are the two codex reports for "this did not do what was asked".
    let failed = matches!(str_of("status"), "failed" | "declined");

    let call = |name: &str, input: serde_json::Value| {
        let (input, input_truncated) = clip_input(&input);
        vec![InnerEvent::ConversationToolCall(
            super::protocol::ConversationToolCall {
                conversation_id: String::new(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.to_string(),
                tool_use_id: tool_use_id.clone(),
                name: name.to_string(),
                input,
                input_truncated,
            },
        )]
    };
    let result = |text: String| {
        let (text, truncated) = clip(&text, MAX_TOOL_RESULT_CHARS);
        vec![InnerEvent::ConversationToolResult(
            super::protocol::ConversationToolResult {
                conversation_id: String::new(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.to_string(),
                tool_use_id: tool_use_id.clone(),
                ok: !failed,
                text,
                truncated,
            },
        )]
    };

    match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "commandExecution" => {
            if started {
                // `cwd` is a path on this computer and design §5 keeps those off the wire; the
                // command itself is what the row is about.
                call("shell", serde_json::json!({ "command": str_of("command") }))
            } else {
                result(str_of("aggregatedOutput").to_string())
            }
        }
        "fileChange" => {
            let paths: Vec<String> = item
                .get("changes")
                .and_then(|v| v.as_array())
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|change| change.get("path").and_then(|v| v.as_str()))
                        .map(|path| path.to_string())
                        .collect()
                })
                .unwrap_or_default();
            if started {
                call("edit", serde_json::json!({ "paths": paths }))
            } else {
                // The diff is the file's contents; §7.1 counts that as conversation content, so it
                // travels on the loopback road and `share::record_event` keeps it off the other.
                let diff: Vec<String> = item
                    .get("changes")
                    .and_then(|v| v.as_array())
                    .map(|changes| {
                        changes
                            .iter()
                            .filter_map(|change| change.get("diff").and_then(|v| v.as_str()))
                            .map(|diff| diff.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                result(if diff.is_empty() { paths.join("\n") } else { diff.join("\n") })
            }
        }
        "mcpToolCall" | "dynamicToolCall" => {
            let name = match (str_of("server"), str_of("tool")) {
                ("", tool) => tool.to_string(),
                (server, tool) => format!("{server}/{tool}"),
            };
            if started {
                call(
                    &name,
                    item.get("arguments").cloned().unwrap_or(serde_json::Value::Null),
                )
            } else {
                let answer = item
                    .get("result")
                    .or_else(|| item.get("error"))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                result(result_text(&answer))
            }
        }
        _ => Vec::new(),
    }
}

/// The text of one CLI line, and which channel it belongs on.
///
/// Four shapes reach here, one per transport plus the fallback `sessions` uses for a line that is
/// not JSON at all. Anything with no text — a tool-call record, a usage report, the `result`
/// summary that repeats what was already streamed — returns `None` rather than an empty delta:
/// §4.3 numbers every recorded event, and a transcript padded with empty entries costs a
/// reconnecting browser real bytes.
pub fn text_of(event: &serde_json::Value) -> Option<(String, String)> {
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        // A line the CLI printed that was not JSON. Kept on its own channel so a page can show it
        // as diagnostics rather than as the agent speaking.
        "raw" => Some((
            "system".into(),
            event.get("text")?.as_str()?.to_string(),
        )),
        "acp" => {
            let update = event.get("update")?;
            let channel = match update.get("sessionUpdate").and_then(|v| v.as_str()) {
                Some("agent_thought_chunk") => "thought",
                _ => "assistant",
            };
            let text = update.get("content")?.get("text")?.as_str()?.to_string();
            Some((channel.into(), text))
        }
        "codex" => {
            let params = event.get("params")?;
            let text = params
                .get("delta")
                .or_else(|| params.get("message"))
                .or_else(|| params.get("msg").and_then(|m| m.get("message")))?
                .as_str()?
                .to_string();
            Some(("assistant".into(), text))
        }
        // Claude's stream-json: a whole assistant message…
        "assistant" => {
            let parts = event.get("message")?.get("content")?.as_array()?;
            let text: String = parts
                .iter()
                .filter(|part| part.get("type").and_then(|v| v.as_str()) == Some("text"))
                .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("");
            // A message that is only a tool call has no text, and its calls are already events of
            // their own (RLY-5-66). It used to be rendered here as a `tool` channel display string
            // — a row naming the tool that could not be expanded, because the arguments it was built
            // from were thrown away in the building.
            (!text.is_empty()).then_some(("assistant".into(), text))
        }
        // …or one delta of one, when the CLI streams.
        "stream_event" => {
            let delta = event.get("event")?.get("delta")?;
            let text = delta.get("text")?.as_str()?.to_string();
            Some(("assistant".into(), text))
        }
        _ => None,
    }
}

/// `permission.respond`'s `decision` from an option id, for the paths that only carry the option.
pub fn decision_of(option_id: &str) -> Decision {
    if option_id.starts_with("deny") || option_id.starts_with("reject") {
        Decision::Deny
    } else {
        Decision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns::{self, ConversationRow};

    const A: &str = "https://issue.example-a.test";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
    const SESSION: &str = "5f0d4e7a-session";

    fn bridge() -> (Arc<InMemoryRuntimeContext>, Bridge) {
        bridge_of_kind("issue")
    }

    fn bridge_of_kind(kind: &str) -> (Arc<InMemoryRuntimeContext>, Bridge) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: CONV.into(),
                kind: kind.into(),
                project_id: None,
                issue_id: None,
                revision: 4,
                generation: 1,
            },
        )
        .expect("create conversation");
        conversations::set_session_id(ctx.as_ref(), A, CONV, SESSION).expect("join");
        let bridge = Bridge::new(ctx.clone() as Arc<dyn RuntimeContext>);
        (ctx, bridge)
    }

    fn session_event(name: &str, payload: serde_json::Value) -> RuntimeEvent {
        RuntimeEvent {
            scope: EventScope::Conversation {
                deployment_id: A.into(),
                conversation_id: SESSION.into(),
            },
            name: name.into(),
            payload,
            seq: None,
        }
    }

    /// A mode the session moved to is written to the conversation and pushed to the browser.
    ///
    /// The browser reads the mode from the conversation's start record, which nothing updated after
    /// the start — so the agent entering plan mode, or a mode set in place from the picker, never
    /// showed in the dialog, and a relaunch went back to the old mode.
    #[test]
    fn a_mode_change_is_written_to_the_conversation_and_pushed_as_a_snapshot() {
        let (ctx, bridge) = bridge();
        conversations::save_start(
            ctx.as_ref(),
            A,
            CONV,
            &conversations::StartMeta {
                org_id: "org_1".into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_1".into(),
                model: "m".into(),
                mode: String::new(),
                effort: None,
                title: None,
            },
        )
        .expect("start record");
        let update = |mode: &str| {
            session_event(
                sessions::EVENT_SESSION_UPDATE,
                serde_json::json!({ "status": "running", "permissionMode": mode }),
            )
        };

        // The turn is under way, still in the mode it started with: nothing to push.
        let opened = bridge.absorb(&update(""));
        assert!(!opened.iter().any(|e| matches!(e, InnerEvent::ConversationSnapshot(_))));

        // The agent switches mid-turn.
        let produced = bridge.absorb(&update("plan"));
        let pushed = produced
            .iter()
            .find_map(|e| match e {
                InnerEvent::ConversationSnapshot(s) => Some(s),
                _ => None,
            })
            .expect("the change is pushed as a snapshot");
        assert_eq!(pushed.mode, "plan");
        assert_eq!(pushed.state, "running");
        assert_eq!(
            conversations::load_start(ctx.as_ref(), A, CONV).expect("start").mode,
            "plan",
            "a relaunch starts from the record, so it has to hold the mode the session is in"
        );

        // Reported again unchanged: nothing more to push.
        let again = bridge.absorb(&update("plan"));
        assert!(!again.iter().any(|e| matches!(e, InnerEvent::ConversationSnapshot(_))));

        // A snapshot built afterwards still reads the turn as running — the recorded snapshot is
        // the last event in the log, and says nothing about where the turn is.
        let shared: Arc<dyn RuntimeContext> = ctx.clone();
        let (fresh, _) = conversations::snapshot(&shared, A, CONV)
            .expect("snapshot")
            .expect("conversation");
        let InnerEvent::ConversationSnapshot(fresh) = fresh else {
            panic!("not a snapshot: {fresh:?}")
        };
        assert_eq!(fresh.state, "running");
        assert_eq!(fresh.mode, "plan");
    }

    #[test]
    fn a_session_with_no_conversation_translates_to_nothing() {
        let (_ctx, bridge) = bridge();
        let event = RuntimeEvent {
            scope: EventScope::Conversation {
                deployment_id: A.into(),
                conversation_id: "some-other-session".into(),
            },
            name: sessions::EVENT_SESSION_UPDATE.into(),
            payload: serde_json::json!({ "status": "running" }),
            seq: None,
        };
        assert!(bridge.absorb(&event).is_empty());
    }

    /// Claude Code's stream-json sends the answer twice: `stream_event` deltas as it writes, then
    /// the finished `assistant` message with the same text (RLY-5-25). Forwarding both put the
    /// answer on screen twice — and because the whole copy lands after `turn.ended`, the browser
    /// drew it as a second row labelled 다른 탭에서 시작한 대화.
    #[test]
    fn a_streamed_answer_is_not_repeated_when_the_finished_message_follows() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));

        let delta = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": { "type": "stream_event", "event": { "delta": { "text": "여기입니다." } } }
            }),
        ));
        let whole = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": {
                    "type": "assistant",
                    "message": { "content": [{ "type": "text", "text": "여기입니다." }] }
                }
            }),
        ));

        assert_eq!(delta.len(), 1, "the streamed text is forwarded");
        assert!(whole.is_empty(), "the same text is not forwarded a second time");
    }

    /// IST-53. The upload is asked for by the result of an upload tool, read against its own call —
    /// the same marker line in any other tool's output (an issue body read back) asks for nothing.
    #[test]
    fn only_an_upload_tools_own_result_asks_for_the_conversations_files() {
        let (_ctx, bridge) = bridge();
        let marker = format!(
            "{} {{\"issueId\":\"i_1\",\"projectId\":\"p_dev\",\"code\":\"DEV-1\",\"attachments\":[\"att_a\"]}}",
            chat_attachments::MARKER
        );
        let call = |id: &str, name: &str| {
            tool_events_of(
                &serde_json::json!({ "type": "assistant", "message": { "content": [{
                    "type": "tool_use", "id": id, "name": name, "input": { "attachments": ["att_a"] }
                }] } }),
                "turn_1",
            )
        };
        let result = |id: &str| {
            tool_events_of(
                &serde_json::json!({ "type": "user", "message": { "content": [{
                    "type": "tool_result", "tool_use_id": id, "content": marker
                }] } }),
                "turn_1",
            )
        };

        assert!(bridge.chat_uploads(A, CONV, &call("t_get", "mcp__issue-tracker__get_issue")).is_empty());
        assert!(bridge.chat_uploads(A, CONV, &result("t_get")).is_empty(), "not an upload tool");
        assert!(bridge.chat_uploads(A, CONV, &result("t_unseen")).is_empty(), "no call was seen");

        assert!(bridge.chat_uploads(A, CONV, &call("t_new", "mcp__issue-tracker__create_issue")).is_empty());
        let found = bridge.chat_uploads(A, CONV, &result("t_new"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "turn_1");
        assert_eq!(found[0].1.attachments, vec!["att_a"]);
        assert!(bridge.chat_uploads(A, CONV, &result("t_new")).is_empty(), "answered once");
    }

    /// A CLI run spends most of its time in tools, and all of it used to be invisible: the
    /// `assistant` arm kept `text` parts and dropped everything else, so the browser had nothing to
    /// show but 생각하는 중 (RLY-5-25). It then travelled as a display string, which is a row that
    /// cannot be expanded — now the arguments themselves go (RLY-5-66).
    #[test]
    fn a_tool_call_travels_as_its_arguments_and_not_as_a_sentence() {
        let message = serde_json::json!({
            "type": "assistant",
            "message": { "content": [{
                "type": "tool_use",
                "id": "toolu_1",
                "name": "Read",
                "input": { "file_path": "/Users/x/src/main.rs" }
            }] }
        });
        // Negative control: the old display string is gone, so a tool-only message has no text at
        // all. Were this still `Some(("tool", …))` the browser would draw the row twice.
        assert_eq!(text_of(&message), None);

        let events = tool_events_of(&message, "turn_1");
        assert_eq!(events.len(), 1);
        let InnerEvent::ConversationToolCall(call) = &events[0] else {
            panic!("a tool call");
        };
        assert_eq!(call.tool_use_id, "toolu_1");
        assert_eq!(call.name, "Read");
        assert_eq!(call.input["file_path"], "/Users/x/src/main.rs");
        assert!(!call.input_truncated);
        assert_eq!(call.turn_id, "turn_1");
    }

    /// RLY-5-77. Codex reports items, not messages, so none of the shapes above match and a codex
    /// run reported nothing it was doing — minutes of shell commands behind an idle spinner.
    #[test]
    fn a_codex_command_opens_a_row_and_its_completion_settles_it() {
        let started = tool_events_of(
            &serde_json::json!({
                "type": "codex",
                "method": "item/started",
                "params": { "item": {
                    "id": "item_1", "type": "commandExecution",
                    "command": "cargo test", "cwd": "/Users/x/project", "status": "inProgress"
                }}
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolCall(call) = &started[0] else {
            panic!("a tool call")
        };
        assert_eq!(call.tool_use_id, "item_1");
        assert_eq!(call.name, "shell");
        assert_eq!(call.input["command"], "cargo test");
        // §5: a path on the target computer is not the browser's business, and the command is what
        // the row is about.
        assert!(call.input.get("cwd").is_none());

        let done = tool_events_of(
            &serde_json::json!({
                "type": "codex",
                "method": "item/completed",
                "params": { "item": {
                    "id": "item_1", "type": "commandExecution",
                    "command": "cargo test", "aggregatedOutput": "ok. 830 passed", "status": "completed"
                }}
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolResult(result) = &done[0] else {
            panic!("a tool result")
        };
        assert_eq!(result.tool_use_id, "item_1", "the id is what pairs the halves");
        assert!(result.ok);
        assert_eq!(result.text, "ok. 830 passed");
    }

    #[test]
    fn a_codex_command_that_failed_or_was_declined_is_not_ok() {
        for status in ["failed", "declined"] {
            let done = tool_events_of(
                &serde_json::json!({
                    "type": "codex",
                    "method": "item/completed",
                    "params": { "item": {
                        "id": "item_1", "type": "commandExecution",
                        "aggregatedOutput": "permission denied", "status": status
                    }}
                }),
                "turn_1",
            );
            let InnerEvent::ConversationToolResult(result) = &done[0] else {
                panic!("a tool result")
            };
            assert!(!result.ok, "{status}");
        }
    }

    #[test]
    fn codex_edits_and_mcp_calls_are_rows_too_and_everything_else_is_not() {
        let edit = tool_events_of(
            &serde_json::json!({
                "type": "codex",
                "method": "item/started",
                "params": { "item": { "id": "item_2", "type": "fileChange", "changes": [
                    { "path": "src/main.rs", "kind": "update" }
                ]}}
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolCall(call) = &edit[0] else { panic!("a tool call") };
        assert_eq!(call.name, "edit");
        assert_eq!(call.input["paths"][0], "src/main.rs");

        let mcp = tool_events_of(
            &serde_json::json!({
                "type": "codex",
                "method": "item/started",
                "params": { "item": { "id": "item_3", "type": "mcpToolCall",
                    "server": "issue-tracker", "tool": "get_issue",
                    "arguments": { "code": "FON-2" } }}
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolCall(call) = &mcp[0] else { panic!("a tool call") };
        assert_eq!(call.name, "issue-tracker/get_issue");
        assert_eq!(call.input["code"], "FON-2");

        // Negative controls: text items are not tool rows, an unpaired item is not a row at all,
        // and a notification that is neither start nor completion says nothing.
        for event in [
            serde_json::json!({ "type": "codex", "method": "item/started",
                "params": { "item": { "id": "item_4", "type": "agentMessage", "text": "확인했습니다" }}}),
            serde_json::json!({ "type": "codex", "method": "item/started",
                "params": { "item": { "type": "commandExecution", "command": "ls" }}}),
            serde_json::json!({ "type": "codex", "method": "item/agentMessage/delta",
                "params": { "delta": "확인" }}),
        ] {
            assert!(tool_events_of(&event, "turn_1").is_empty(), "{event}");
        }
    }

    /// The answer quotes the call's id, which is what lets the browser fold the two into one row.
    #[test]
    fn a_tool_result_quotes_the_call_it_answers() {
        let events = tool_events_of(
            &serde_json::json!({
                "type": "user",
                "message": { "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [{ "type": "text", "text": "fn main() {}" }]
                }] }
            }),
            "turn_1",
        );
        assert_eq!(events.len(), 1);
        let InnerEvent::ConversationToolResult(result) = &events[0] else {
            panic!("a tool result");
        };
        assert_eq!(result.tool_use_id, "toolu_1");
        assert!(result.ok, "absent is_error means it worked");
        assert_eq!(result.text, "fn main() {}");
        assert!(!result.truncated);
    }

    /// A tool that failed says so, or the row reads as a success that produced an error message.
    #[test]
    fn a_failed_tool_result_is_marked_not_ok() {
        let events = tool_events_of(
            &serde_json::json!({
                "type": "user",
                "message": { "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "is_error": true,
                    "content": "No such file or directory"
                }] }
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolResult(result) = &events[0] else {
            panic!("a tool result");
        };
        assert!(!result.ok);
        assert_eq!(result.text, "No such file or directory");
    }

    /// 너무 길면 자르고 — a whole file read or a build log is not a timeline row, and the browser
    /// is not the place to find that out. The flag is what lets it say the text is a beginning.
    #[test]
    fn long_arguments_and_long_output_are_clipped_before_they_are_sent() {
        let long = "x".repeat(MAX_TOOL_RESULT_CHARS * 2);
        let events = tool_events_of(
            &serde_json::json!({
                "type": "assistant",
                "message": { "content": [{
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "Write",
                    "input": { "content": long }
                }] }
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolCall(call) = &events[0] else {
            panic!("a tool call");
        };
        assert!(call.input_truncated);
        assert!(
            serde_json::to_string(&call.input).unwrap().len() < MAX_TOOL_INPUT_CHARS * 2,
            "the arguments are cut, not merely flagged"
        );

        let events = tool_events_of(
            &serde_json::json!({
                "type": "user",
                "message": { "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": long
                }] }
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolResult(result) = &events[0] else {
            panic!("a tool result");
        };
        assert!(result.truncated);
        assert_eq!(result.text.chars().count(), MAX_TOOL_RESULT_CHARS);

        // Negative control: what fits is not flagged and not touched.
        let events = tool_events_of(
            &serde_json::json!({
                "type": "user",
                "message": { "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"
                }] }
            }),
            "turn_1",
        );
        let InnerEvent::ConversationToolResult(result) = &events[0] else {
            panic!("a tool result");
        };
        assert!(!result.truncated);
        assert_eq!(result.text, "ok");
    }

    /// Both halves of a mixed message survive. Returning the calls and stopping there dropped the
    /// sentence that introduced them — the answer itself, for a runner that does not stream.
    #[test]
    fn a_message_carrying_a_sentence_and_a_call_forwards_both() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        let events = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": {
                    "type": "assistant",
                    "message": { "content": [
                        { "type": "text", "text": "테스트를 돌리겠습니다." },
                        { "type": "tool_use", "id": "toolu_1", "name": "Bash",
                          "input": { "command": "cargo test" } }
                    ] }
                }
            }),
        ));
        assert_eq!(events.len(), 2, "the sentence and the call");
        let InnerEvent::ConversationDelta(delta) = &events[0] else {
            panic!("the sentence first");
        };
        assert_eq!(delta.text_delta, "테스트를 돌리겠습니다.");
        let InnerEvent::ConversationToolCall(call) = &events[1] else {
            panic!("then the call");
        };
        assert_eq!(call.conversation_id, CONV, "stamped like every other event");
        assert_eq!(call.input["command"], "cargo test");
    }

    #[test]
    fn a_message_with_both_text_and_a_tool_call_is_still_the_answer() {
        // The text is what the person asked for; the tool row is a detail of how it was reached.
        assert_eq!(
            text_of(&serde_json::json!({
                "type": "assistant",
                "message": { "content": [
                    { "type": "text", "text": "찾았습니다." },
                    { "type": "tool_use", "name": "Read", "input": { "file_path": "/x" } }
                ] }
            })),
            Some(("assistant".into(), "찾았습니다.".into()))
        );
    }

    /// RLY-5-43. The quick chat composes and records its own answer and its own turn; the session
    /// joined to it is there for the process. Text and status from that session must not be
    /// translated, or the answer lands a second time under a turn id the browser never saw.
    #[test]
    fn a_quick_conversation_gets_the_process_and_not_the_answer() {
        let (_ctx, bridge) = bridge_of_kind("quick");
        let started = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        assert!(started.is_empty(), "the quick loop opens its own turn");

        let text = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": { "type": "stream_event", "event": { "delta": { "text": "여기입니다." } } }
            }),
        ));
        assert!(text.is_empty(), "the quick loop records the answer itself");

        let tool = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": {
                    "type": "assistant",
                    "message": { "content": [{
                        "type": "tool_use", "name": "Read", "input": { "file_path": "/x" }
                    }] }
                }
            }),
        ));
        assert_eq!(tool.len(), 1, "the process still reaches the browser");
        let InnerEvent::ConversationToolCall(call) = &tool[0] else {
            panic!("a tool call");
        };
        assert_eq!(call.name, "Read");
        // No turn of the bridge's own: a foreign turn id is exactly what drew the second row.
        assert_eq!(call.turn_id, "");

        let ended = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "idle" }),
        ));
        assert!(ended.is_empty(), "the quick loop closes its own turn");
    }

    /// Only a message with text repeats the stream. A tool-call-only message after some streamed
    /// text is new information, and dropping it took the step rows away mid-turn.
    #[test]
    fn a_tool_call_after_streamed_text_is_still_forwarded() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": { "type": "stream_event", "event": { "delta": { "text": "먼저 읽겠습니다." } } }
            }),
        ));

        let tool = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": {
                    "type": "assistant",
                    "message": { "content": [{
                        "type": "tool_use", "name": "Read", "input": { "file_path": "/x" }
                    }] }
                }
            }),
        ));
        assert_eq!(tool.len(), 1);
        let InnerEvent::ConversationToolCall(call) = &tool[0] else {
            panic!("a tool call");
        };
        assert_eq!(call.name, "Read");
    }

    /// A runner that does not stream still has its one message delivered — the rule is "not twice",
    /// not "never the whole message".
    #[test]
    fn a_runner_that_never_streams_still_gets_its_answer_through() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));

        let whole = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "event": {
                    "type": "assistant",
                    "message": { "content": [{ "type": "text", "text": "한 번에 옵니다." }] }
                }
            }),
        ));

        assert_eq!(whole.len(), 1);
    }

    #[test]
    fn a_turn_opens_on_running_and_closes_once() {
        let (_ctx, bridge) = bridge();

        let started = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        assert_eq!(started.len(), 1);
        let InnerEvent::TurnStarted(start) = &started[0] else {
            panic!("turn.started");
        };
        assert_eq!(start.revision, 4);
        assert_eq!(start.seq, 0, "§4.3 — the first event of a generation is 0");

        // A second `running` does not open a second turn.
        assert!(bridge
            .absorb(&session_event(
                sessions::EVENT_SESSION_UPDATE,
                serde_json::json!({ "status": "running" }),
            ))
            .is_empty());

        let ended = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "idle" }),
        ));
        let InnerEvent::TurnEnded(end) = &ended[0] else {
            panic!("turn.ended");
        };
        assert_eq!(end.turn_id, start.turn_id);
        assert_eq!(end.outcome, "completed");
        // And a second `idle` closes nothing, because there is no open turn.
        assert!(bridge
            .absorb(&session_event(
                sessions::EVENT_SESSION_UPDATE,
                serde_json::json!({ "status": "idle" }),
            ))
            .is_empty());
    }

    #[test]
    fn the_turn_carries_the_command_that_opened_it() {
        let (_ctx, bridge) = bridge();
        // As `EventLog::record` publishes it, on the conversation's own partition.
        bridge.absorb(&RuntimeEvent {
            scope: EventScope::Conversation {
                deployment_id: A.into(),
                conversation_id: CONV.into(),
            },
            name: "command.accepted".into(),
            payload: serde_json::json!({ "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw" }),
            seq: Some(0),
        });

        let started = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        let InnerEvent::TurnStarted(start) = &started[0] else {
            panic!("turn.started");
        };
        assert_eq!(start.command_id, "cmd_zGXqvyeSkOnjFVYyQRmpxw");
    }

    #[test]
    fn cli_output_becomes_a_delta_on_the_open_turn() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));

        let produced = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({
                "sessionId": SESSION,
                "server": A,
                "event": {
                    "type": "assistant",
                    "message": { "content": [{ "type": "text", "text": "확인했습니다" }] },
                },
            }),
        ));
        let InnerEvent::ConversationDelta(delta) = &produced[0] else {
            panic!("conversation.delta");
        };
        assert_eq!(delta.text_delta, "확인했습니다");
        assert_eq!(delta.channel, "assistant");
        assert!(delta.turn_id.starts_with("turn_"));
    }

    #[test]
    fn a_cli_line_with_no_text_records_nothing() {
        let (_ctx, bridge) = bridge();
        for event in [
            serde_json::json!({ "type": "result", "result": "done" }),
            serde_json::json!({ "type": "system", "subtype": "init" }),
            serde_json::json!({ "type": "user" }),
        ] {
            assert!(
                bridge
                    .absorb(&session_event(
                        sessions::EVENT_SESSION_EVENT,
                        serde_json::json!({ "event": event }),
                    ))
                    .is_empty(),
                "no delta for a line with no text"
            );
        }
    }

    #[test]
    fn a_permission_titled_only_by_its_tool_names_the_call_instead() {
        assert_eq!(
            permission_summary("Bash", "Bash", Some(&serde_json::json!({ "command": "git status", "description": "x" }))),
            "git status"
        );
        // A title that says more than the tool name is kept as it is.
        assert_eq!(
            permission_summary("Bash", "yarn build 를 실행합니다", Some(&serde_json::json!({ "command": "yarn build" }))),
            "yarn build 를 실행합니다"
        );
        // Nothing to say beyond the name: the name.
        assert_eq!(permission_summary("Bash", "Bash", None), "Bash");
    }

    #[test]
    fn a_permission_prompt_becomes_the_protocol_event_and_a_row() {
        let (ctx, bridge) = bridge();
        let produced = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_PERMISSION,
            serde_json::json!({
                "sessionId": SESSION,
                "server": A,
                "requestId": 42,
                "params": {
                    "toolName": "Bash",
                    "input": { "command": "git status" },
                    "toolCall": { "title": "git status", "kind": "other" },
                    "options": [
                        { "optionId": "allow", "name": "허용", "kind": "allow_once" },
                        { "optionId": "deny", "name": "거부", "kind": "reject_once" },
                    ],
                },
            }),
        ));
        let InnerEvent::PermissionRequested(requested) = &produced[0] else {
            panic!("permission.requested");
        };
        assert!(requested.permission_id.starts_with("perm_"));
        assert_eq!(requested.tool_name, "Bash");
        assert_eq!(requested.options.len(), 2);

        // The row is there, and it is the only place the CLI's id lives.
        let table = PermissionTable::new(ctx.clone() as Arc<dyn RuntimeContext>);
        assert_eq!(
            table.pending(A, CONV).expect("pending"),
            vec![requested.permission_id.clone()]
        );
        assert_eq!(
            table
                .internal_ref(A, CONV, &requested.permission_id)
                .expect("ref"),
            Some(serde_json::json!(42))
        );
        // The CLI id is the JSON number 42, so look for it as a value (`:42`) — a bare "42"
        // substring can legitimately occur inside the random base64url `perm_` id.
        assert!(
            !serde_json::to_string(&produced[0]).unwrap().contains(":42"),
            "the CLI request id must not be in the event"
        );
    }

    #[test]
    fn a_prompt_answered_at_this_machine_is_announced_once() {
        let (_ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_PERMISSION,
            serde_json::json!({
                "sessionId": SESSION, "server": A, "requestId": 42,
                "params": { "toolName": "Bash" },
            }),
        ));

        let resolved = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_PERMISSION_DONE,
            serde_json::json!({ "sessionId": SESSION, "server": A, "requestId": 42 }),
        ));
        assert!(matches!(resolved[0], InnerEvent::PermissionDecided(_)));

        // The row is claimed, so a repeat announces nothing.
        let again = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_PERMISSION_DONE,
            serde_json::json!({ "sessionId": SESSION, "server": A, "requestId": 42 }),
        ));
        assert!(again.is_empty());
    }

    fn ask(bridge: &Bridge, request_id: u64) -> String {
        let produced = bridge.absorb(&session_event(
            sessions::EVENT_SESSION_PERMISSION,
            serde_json::json!({
                "sessionId": SESSION, "server": A, "requestId": request_id,
                "params": { "toolName": "Bash" },
            }),
        ));
        let InnerEvent::PermissionRequested(requested) = &produced[0] else {
            panic!("permission.requested");
        };
        requested.permission_id.clone()
    }

    fn closed_ids(produced: &[InnerEvent]) -> Vec<String> {
        produced
            .iter()
            .filter_map(|event| match event {
                InnerEvent::PermissionDecided(decided) => {
                    assert_eq!(decided.decision, Decision::Deny);
                    assert_eq!(decided.decided_by, DECIDED_BY_CLOSED);
                    Some(decided.permission_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// IST-22: prompts no longer expire, so a prompt whose session went back to idle or died is
    /// closed — announced to every tab — instead of staying on screen with no one to answer it.
    #[test]
    fn a_prompt_left_open_when_the_session_settles_is_closed() {
        for (kind, status) in [("issue", "idle"), ("issue", "exited"), ("quick", "failed"), ("quick", "idle")] {
            let (ctx, bridge) = bridge_of_kind(kind);
            let permission_id = ask(&bridge, 42);

            // Still running: the CLI is waiting on the answer, so nothing is closed.
            let running = bridge.absorb(&session_event(
                sessions::EVENT_SESSION_UPDATE,
                serde_json::json!({ "status": "running" }),
            ));
            assert!(closed_ids(&running).is_empty(), "{kind}/{status}");

            let settled = bridge.absorb(&session_event(
                sessions::EVENT_SESSION_UPDATE,
                serde_json::json!({ "status": status }),
            ));
            assert_eq!(closed_ids(&settled), vec![permission_id], "{kind}/{status}");
            let table = PermissionTable::new(ctx.clone() as Arc<dyn RuntimeContext>);
            assert!(table.pending(A, CONV).expect("pending").is_empty(), "{kind}/{status}");
        }
    }

    /// No CLI outlives the app, so a prompt still open at start-up is closed and announced.
    #[test]
    fn prompts_left_open_by_the_previous_run_are_closed_at_start() {
        let (ctx, bridge) = bridge();
        let permission_id = ask(&bridge, 7);

        let fresh = Bridge::new(ctx.clone() as Arc<dyn RuntimeContext>);
        assert_eq!(closed_ids(&fresh.close_orphaned_prompts()), vec![permission_id]);
        assert!(fresh.close_orphaned_prompts().is_empty(), "closed once");
    }

    #[test]
    fn the_translated_events_are_gapless_and_in_order() {
        let (ctx, bridge) = bridge();
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "running" }),
        ));
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_EVENT,
            serde_json::json!({ "event": { "type": "raw", "text": "warning: …" } }),
        ));
        bridge.absorb(&session_event(
            sessions::EVENT_SESSION_UPDATE,
            serde_json::json!({ "status": "idle" }),
        ));

        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);
        let events = log.events_after(A, CONV, 1, -1).expect("events");
        let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["turn.started", "conversation.delta", "turn.ended"]
        );
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2], "§4.3 — from 0, no gaps");
    }

    #[test]
    fn every_transports_output_shape_yields_its_text() {
        assert_eq!(
            text_of(&serde_json::json!({
                "type": "acp",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "안녕" } },
            })),
            Some(("assistant".into(), "안녕".into()))
        );
        assert_eq!(
            text_of(&serde_json::json!({
                "type": "acp",
                "update": { "sessionUpdate": "agent_thought_chunk", "content": { "text": "생각" } },
            })),
            Some(("thought".into(), "생각".into()))
        );
        assert_eq!(
            text_of(&serde_json::json!({ "type": "codex", "method": "x", "params": { "delta": "조금" } })),
            Some(("assistant".into(), "조금".into()))
        );
        assert_eq!(
            text_of(&serde_json::json!({
                "type": "stream_event",
                "event": { "type": "content_block_delta", "delta": { "text": "부분" } },
            })),
            Some(("assistant".into(), "부분".into()))
        );
        assert_eq!(text_of(&serde_json::json!({ "type": "result" })), None);
    }
}
