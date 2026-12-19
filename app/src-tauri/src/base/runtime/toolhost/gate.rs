//! The gate (plan P4 §1.5): the one enforcement point between a conversation and its tool host,
//! for the MCP proxy and the tool loop alike. A host's `call` needs a [`GateToken`](super::GateToken),
//! which only this module makes, so neither path can reach a host around it.
//!
//! [`ToolGate::call`], in order — every refusal is a [`ToolOutcome`] the model reads, never an `Err`:
//!
//! 1. the host the app resolves for the origin now ([`resolve`](super::resolve)); none → no tools;
//! 2. rate and concurrency for the conversation: 60 calls a minute, 4 in flight, 4 open prompts;
//! 3. the name is in the host's list for this conversation (cached per `(origin, conversation)` for
//!    30 s, refetched once on a miss) — or, for the tool loop in a conversation with a chosen work
//!    folder that the app does not hold to its own tools (`SessionRule::app_tools_only`), one of the
//!    [folder tools](super::folder) the host does not list itself; steps 4–9 are then the same for it;
//! 4. the arguments are one JSON object, at most 64 KiB and 32 deep;
//! 5. the arguments validate against the tool's schema — before any prompt, so a person is never
//!    asked about a call that could not run;
//! 6. approval of a write tool: an ordinary prompt through [`PermissionTable::raise`] as
//!    [`Gate::Elevated`], so who may approve is `PermissionTable::decide`'s answer and nobody
//!    else's (review §4.1: no second gate). Skipped ([`ToolGate::unasked`]) when the conversation's
//!    mode is exactly `bypassPermissions` **and** this computer granted [`Elevation::Bypass`] (owner
//!    question Q2) and the app does not hold the conversation to its own tools — and, for the folder
//!    tools' `edit_file` and `write_file` only, when it is an edit-tier mode (`acceptEdits`) and this
//!    computer granted [`Elevation::Approve`]. In `plan` the folder's writes are neither listed nor
//!    run (step 3 refuses them).
//!    For [`EXTERNAL_ORIGIN`] — agents on this computer the app did not launch, which have no
//!    conversation and no permission box — the question is this computer's confirmation window
//!    instead (`approve_here`), never skipped;
//! 7. after a yes, the conversation still exists and its elevation was not ended since the prompt
//!    went up ([`Elevations::generation`], P2 verify P-2) — not for [`EXTERNAL_ORIGIN`], which has
//!    none: its grant's cancel ends a pending call when the setting is turned off;
//! 8. the host's call within the tool's timeout, raced with `cancel`;
//! 9. the result cut to 64 KiB.
//!
//! **The answer.** `permission.respond` is decided and claimed by the command core as for any
//! prompt; the backend's arm sees `{"toolGate": id}` in the sealed reference and calls
//! [`ToolGate::answered`], which wakes the waiting call. The gate believes only that: never the
//! row, which `claim_by_internal_ref` can write as `allow`. The arguments that run are the ones the
//! prompt's hash covers — the waiting call holds them; nothing the page sends is an argument.
//!
//! **A prompt nobody can answer is closed.** Dropping the waiting call (the proxy's client went
//! away) or cancelling it (the turn was interrupted) closes its row and records
//! `permission.decided` as closed. A row closed by someone else — `bridge::close_prompts` when the
//! session settles — wakes the call as a refusal: it watches its conversation's events for that
//! decision.
//!
//! Who holds it: [`CommandCore`](crate::runtime::commands::CommandCore) builds it from its own
//! [`Elevations`] and hands it to the session store (`SessionStore::set_tool_gate`), which is how
//! the MCP proxy and the one-shot runner reach the same instance. The loop holds it as an
//! `Arc<dyn ToolAccess>`, so that its tests can pass [`UncheckedGate`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::Value;
use tokio::sync::oneshot;

use super::folder::{self, FolderTools};
use super::limits::{self, Refusal};
use super::{CallPath, GateToken, ToolCaller, ToolError, ToolHost, ToolName, ToolOutcome, ToolSpec};
use crate::base::external::EXTERNAL_ORIGIN;
use crate::runtime::cancel::Cancel;
use crate::runtime::events::{EventFilter, RuntimeEvent};
use crate::runtime::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
use crate::runtime::permissions::{
    self, Elevation, Elevations, Gate, PermissionTable, RaisedPermission, DECIDED_BY_CLOSED,
};
use crate::runtime::protocol::{ChangeTool, Decision, PermissionOption};
use crate::runtime::SharedRuntime;

/// How long a host's list is reused before it is asked again.
const LIST_TTL: Duration = Duration::from_secs(30);
/// The most conversations whose list is held at once. Lists expire after [`LIST_TTL`] and are
/// dropped then; this caps what a burst of conversations within one TTL can hold.
const LIST_ENTRIES: usize = 256;
/// The window of the per-conversation call rate.
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// The mode under which a write tool runs without a prompt — exactly this name, and only with a
/// native bypass grant. Not `permissions::mode_needs(..) == Bypass`, which also answers for
/// `dontAsk`, `manual` and any unknown name.
pub(crate) const BYPASS_MODE: &str = "bypassPermissions";
/// The mode in which a conversation's work folder is read-only: the folder tools that write are
/// neither listed nor run. The host's own tools are unchanged — a feature's write is still asked.
pub(crate) const PLAN_MODE: &str = "plan";
/// A prompt's summary: each argument's value clipped to this many characters…
const SUMMARY_VALUE_CHARS: usize = 500;
/// …and all of them together to this many.
const SUMMARY_CHARS: usize = 4000;

pub struct ToolGate {
    ctx: SharedRuntime,
    elevations: Arc<Elevations>,
    permissions: PermissionTable,
    /// Per `(origin, conversation)`: which host answered (held, so its address cannot be reused by
    /// another), when, and what it listed. Per conversation because a host may offer each
    /// conversation its own tools (`ToolHost::list` is given the caller): one list per origin would
    /// offer a conversation another's tools and admit a call against them.
    lists: Mutex<HashMap<(String, String), (Arc<dyn ToolHost>, Instant, Vec<ToolSpec>)>>,
    /// The calls waiting on a prompt, by the id sealed in the prompt's `internal_ref`, with the
    /// `(origin, conversation)` the prompt was raised in.
    waiting: Mutex<HashMap<String, Waiter>>,
    /// Per `(origin, conversation)`: the rate window and what is open now.
    usage: Mutex<HashMap<(String, String), Usage>>,
    /// The app feature's protocol, told of every answered call (`FeatureProtocol::after_tool_call`).
    /// The app's own by default.
    feature: Option<&'static dyn crate::runtime::feature_protocol::FeatureProtocol>,
    /// The folder tools, added for the tool loop where a conversation has a chosen work folder.
    /// Never cached with a host's list: whether a conversation has a folder is its own, and is
    /// derived at every list and call.
    folder: Arc<FolderTools>,
    /// `(origin, name)` of folder tools an origin's host lists itself, said once each.
    shadowed: Mutex<HashSet<(String, String)>>,
}

struct Waiter {
    key: (String, String),
    answer: oneshot::Sender<Decision>,
}

#[derive(Default)]
struct Usage {
    window_started: Option<Instant>,
    calls_in_window: u32,
    in_flight: u32,
    open_prompts: u32,
}

/// One call in flight; gives its place back however the call ends.
struct InFlight<'a> {
    gate: &'a ToolGate,
    key: (String, String),
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.gate.with_usage(&self.key, |u| u.in_flight = u.in_flight.saturating_sub(1));
    }
}

/// One open question of [`ToolGate::approve_here`]'s: gives its place among the open prompts back
/// however the call ends. There is no row to close — the question is in the confirmation window.
struct OpenQuestion<'a> {
    gate: &'a ToolGate,
    key: (String, String),
}

impl Drop for OpenQuestion<'_> {
    fn drop(&mut self) {
        self.gate.with_usage(&self.key, |u| u.open_prompts = u.open_prompts.saturating_sub(1));
    }
}

/// One open prompt of the gate's. Unless [`settle`](OpenPrompt::settle)d — the call was answered
/// or the row was closed by someone else — dropping it closes the row and tells every tab.
struct OpenPrompt<'a> {
    gate: &'a ToolGate,
    key: (String, String),
    id: String,
    settled: bool,
}

impl OpenPrompt<'_> {
    fn settle(mut self) {
        self.settled = true;
    }
}

impl Drop for OpenPrompt<'_> {
    fn drop(&mut self) {
        let gate = self.gate;
        if let Ok(mut waiting) = gate.waiting.lock() {
            waiting.remove(&self.id);
        }
        gate.with_usage(&self.key, |u| u.open_prompts = u.open_prompts.saturating_sub(1));
        if self.settled {
            return;
        }
        let (origin, conversation) = (&self.key.0, &self.key.1);
        match gate.permissions.close_by_internal_ref(origin, conversation, &internal_ref(&self.id)) {
            Ok(Some(closed)) => {
                let event = gate.permissions.decided_event(conversation, &closed, "", DECIDED_BY_CLOSED);
                gate.permissions.record(origin, conversation, event);
            }
            Ok(None) => {}
            Err(e) => eprintln!("[relay] tool prompt not closed: {e}"),
        }
    }
}

fn internal_ref(id: &str) -> Value {
    serde_json::json!({ "toolGate": id })
}

impl ToolGate {
    /// `elevations` is the core's own table — the gate reads the level through it and never caches
    /// it (plan §1.9, P-1/P-2).
    pub fn new(ctx: SharedRuntime, elevations: Arc<Elevations>) -> ToolGate {
        ToolGate {
            permissions: PermissionTable::new(Arc::clone(&ctx)),
            folder: FolderTools::new(Arc::clone(&ctx)),
            ctx,
            elevations,
            lists: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            usage: Mutex::new(HashMap::new()),
            feature: crate::feature::app().protocol,
            shadowed: Mutex::new(HashSet::new()),
        }
    }

    /// Puts another feature's protocol in place of the app's — for a test of the seam.
    pub fn with_feature_protocol(
        mut self,
        feature: Option<&'static dyn crate::runtime::feature_protocol::FeatureProtocol>,
    ) -> ToolGate {
        self.feature = feature;
        self
    }

    /// The tools offered to this caller: the host's list, admitted and capped at 64 (plan §2.5),
    /// then — for the tool loop in a conversation with a chosen work folder — the folder tools the
    /// host does not list itself. Empty when the origin has no host; the folder tools too, since an
    /// origin the app gives no tools gets none of the app's.
    pub async fn list(&self, caller: &ToolCaller<'_>) -> Vec<ToolSpec> {
        let account = conversation_account(self.ctx.as_ref(), caller);
        let caller = &ToolCaller { principal: account.as_deref(), ..*caller };
        match super::resolve(self.ctx.as_ref(), caller.origin) {
            Some(host) => {
                let mut tools = self.listed(&host, caller, false).await;
                self.add_folder_tools(caller, &mut tools).await;
                tools
            }
            None => Vec::new(),
        }
    }

    /// Runs one call, or says why not. Never `Err`: every refusal is a result the model can read.
    pub async fn call(&self, caller: &ToolCaller<'_>, name: &str, args: Value, cancel: &Cancel) -> ToolOutcome {
        // 0. The account is the conversation's, from its start record — not the path's.
        let account = conversation_account(self.ctx.as_ref(), caller);
        let caller = &ToolCaller { principal: account.as_deref(), ..*caller };
        // 1. The host the app gives this origin now.
        let Some(host) = super::resolve(self.ctx.as_ref(), caller.origin) else {
            return Refusal::NoTools.outcome();
        };
        // 2. Rate and concurrency.
        let Some(_in_flight) = self.begin_call(caller) else {
            return Refusal::TooManyCalls.outcome();
        };
        // 3. A listed name, compared exactly: the host's, or a folder tool the host does not list.
        // `target` is who runs it; `host` stays the origin's, for the recheck after a prompt.
        let (target, spec, folder_tool) = match self.folder_tool(&host, caller, name).await {
            Some(spec) => (Arc::clone(&self.folder) as Arc<dyn ToolHost>, spec, true),
            None => match self.find(&host, caller, name).await {
                Ok(spec) => (Arc::clone(&host), spec, false),
                Err(mut known) => {
                    let mut offered = Vec::new();
                    self.add_folder_tools(caller, &mut offered).await;
                    for tool in offered {
                        let name = tool.name.as_str().to_string();
                        if !known.contains(&name) {
                            known.push(name);
                        }
                    }
                    return Refusal::UnknownTool { name: name.to_string(), known }.outcome();
                }
            },
        };
        // In plan mode the folder is read-only: a folder write is refused, not asked about. Read
        // now, so a mode changed mid-turn applies from the next call.
        if folder_tool && spec.write && self.mode(caller) == PLAN_MODE {
            return Refusal::PlanMode.outcome();
        }
        // 4. One object within the limits.
        if let Err(refusal) = limits::check_arguments(&args) {
            return refusal.outcome();
        }
        // 5. The tool's own schema, before anyone is asked.
        if let Some(error) = spec.input_schema.validate(&args, "arguments") {
            return Refusal::InvalidArguments { name: spec.name.as_str().to_string(), error }.outcome();
        }
        // 6–7. Approval of a write — and the host is still the one the app gives this origin: a
        // prompt can wait minutes, during which the standalone may have stopped or moved. An
        // external agent's write is asked in the confirmation window, always.
        let external = caller.origin == EXTERNAL_ORIGIN;
        if spec.write && (external || !self.unasked(caller, &spec, folder_tool).await) {
            let approved = if external {
                self.approve_here(&target, caller, &spec, &args, cancel).await
            } else {
                self.approve(&target, caller, &spec, &args, cancel).await
            };
            if let Err(refusal) = approved {
                return refusal.outcome();
            }
            if !super::resolve(self.ctx.as_ref(), caller.origin).is_some_and(|now| Arc::ptr_eq(&now, &host)) {
                return Refusal::NoTools.outcome();
            }
        }
        // 8. The call itself, within the tool's time and the turn's cancel.
        let token = GateToken::new();
        let heard = self.feature.map(|feature| (feature, args.clone()));
        let run = tokio::time::timeout(spec.timeout, target.call(&token, caller, &spec.name, args));
        let answer = tokio::select! {
            biased;
            () = cancel.cancelled() => return Refusal::Cancelled.outcome(),
            answer = run => answer,
        };
        match answer {
            Err(_) | Ok(Err(ToolError::Timeout)) => Refusal::TimedOut.outcome(),
            Ok(Err(error)) => host_failed(&error),
            // 9. What the model receives.
            Ok(Ok(outcome)) => {
                // The app's feature hears what the host answered, after the fact: it cannot change
                // what the model reads.
                if let Some((feature, arguments)) = heard {
                    feature.after_tool_call(
                        Arc::clone(&self.ctx),
                        crate::runtime::feature_protocol::ToolCallSeen {
                            origin: caller.origin.to_string(),
                            conversation_id: caller.conversation_id.as_str().to_string(),
                            principal: account.clone(),
                            tool: spec.name.as_str().to_string(),
                            arguments,
                            ok: outcome.ok,
                            text: outcome.text.clone(),
                        },
                    );
                }
                let mut bounded = limits::bound_result(outcome.ok, &outcome.text);
                bounded.truncated |= outcome.truncated;
                // Its pictures, checked again from their bytes: at most two, PNG or JPEG, within
                // the size caps; a line says what was left out.
                let (pictures, left_out) = crate::runtime::pictures::bound_tool_pictures(outcome.pictures);
                bounded.pictures = pictures;
                if let Some(line) = left_out {
                    bounded.text = if bounded.text.is_empty() { line } else { format!("{}\n{line}", bounded.text) };
                }
                bounded
            }
        }
    }

    /// From `permission.respond`, after `PermissionTable::decide` claimed the row of
    /// `(deployment_id, conversation_id)`: wakes the call waiting on the prompt whose sealed
    /// `internal_ref` is `{"toolGate": <id>}` — only if that call's prompt was raised in the same
    /// conversation, so no other row can wake it. `false` when no such call was waiting: it went
    /// away, and nothing runs.
    pub fn answered(&self, deployment_id: &str, conversation_id: &str, internal_ref: &Value, decision: Decision) -> bool {
        let Some(id) = internal_ref.get("toolGate").and_then(Value::as_str) else {
            return false;
        };
        let waiter = self.waiting.lock().ok().and_then(|mut waiting| {
            let ours = waiting
                .get(id)
                .is_some_and(|w| w.key.0 == deployment_id && w.key.1 == conversation_id);
            if ours { waiting.remove(id) } else { None }
        });
        waiter.is_some_and(|waiter| waiter.answer.send(decision).is_ok())
    }

    /// Whether `internal_ref` names one of this gate's prompts rather than a CLI's own request. The
    /// `permission.respond` arm branches on it before it looks for a session — a one-shot
    /// conversation has none.
    pub fn owns(internal_ref: &Value) -> bool {
        internal_ref.get("toolGate").is_some_and(Value::is_string)
    }

    // ---- steps

    /// Appends the folder tools for a tool-loop caller whose conversation has a usable work folder
    /// now, after `tools` (the host's) and never in place of one: a name the host lists is the
    /// host's, said once in the log. Still capped at 64 in all. In plan mode, the reads only.
    async fn add_folder_tools(&self, caller: &ToolCaller<'_>, tools: &mut Vec<ToolSpec>) {
        if caller.path != CallPath::Loop || self.confined(caller) || self.folder.folder(caller).await.is_none() {
            return;
        }
        // Plan mode offers the reads only: a model is not shown tools it may not use.
        let read_only = self.mode(caller) == PLAN_MODE;
        for spec in folder::specs().into_iter().filter(|spec| !(read_only && spec.write)) {
            if tools.iter().any(|t| t.name == spec.name) {
                let key = (caller.origin.to_string(), spec.name.as_str().to_string());
                if self.shadowed.lock().is_ok_and(|mut said| said.insert(key)) {
                    eprintln!("[relay] {} lists {} itself; its own is offered, not the folder tool", caller.origin, spec.name.as_str());
                }
                continue;
            }
            if tools.len() >= limits::TOOLS_OFFERED {
                break;
            }
            tools.push(spec);
        }
    }

    /// Whether the app holds this conversation to its own tools (`SessionRule::app_tools_only` — a
    /// conversation whose instructions someone else wrote): such a conversation never gets the folder tools, whatever its
    /// start record names, and never runs a write unasked by its mode. Unreadable counts as held.
    fn confined(&self, caller: &ToolCaller<'_>) -> bool {
        crate::runtime::sessions::stored_rule(self.ctx.as_ref(), caller.origin, caller.conversation_id.as_str())
            .map_or(true, |rule| rule.app_tools_only)
    }

    /// Step 3 for a folder tool: its spec when `name` is one, the caller is the tool loop, the
    /// origin's host does not list that name (from its cached list — a folder call never makes the
    /// host list again), and the conversation has a usable work folder now.
    async fn folder_tool(&self, host: &Arc<dyn ToolHost>, caller: &ToolCaller<'_>, name: &str) -> Option<ToolSpec> {
        if caller.path != CallPath::Loop || !folder::is_folder_tool(name) || self.confined(caller) {
            return None;
        }
        if self.listed(host, caller, false).await.iter().any(|t| t.name.as_str() == name) {
            return None;
        }
        self.folder.folder(caller).await?;
        folder::specs().into_iter().find(|t| t.name.as_str() == name)
    }

    /// The host's list for this caller's conversation, from the cache when it is the same host and
    /// fresh, else asked now. Entries past [`LIST_TTL`] are dropped whenever one is written, and at
    /// most [`LIST_ENTRIES`] are held, so conversations that come and go leave nothing behind.
    async fn listed(&self, host: &Arc<dyn ToolHost>, caller: &ToolCaller<'_>, fresh: bool) -> Vec<ToolSpec> {
        let now = Instant::now();
        let key = (caller.origin.to_string(), caller.conversation_id.to_string());
        if !fresh {
            let cached = self.lists.lock().ok().and_then(|lists| {
                lists
                    .get(&key)
                    .filter(|(held, at, _)| Arc::ptr_eq(held, host) && now.saturating_duration_since(*at) < LIST_TTL)
                    .map(|(_, _, tools)| tools.clone())
            });
            if let Some(tools) = cached {
                return tools;
            }
        }
        match host.list(caller).await {
            Ok(mut tools) => {
                tools.truncate(limits::TOOLS_OFFERED);
                if let Ok(mut lists) = self.lists.lock() {
                    lists.retain(|_, (_, at, _)| now.saturating_duration_since(*at) < LIST_TTL);
                    if lists.len() >= LIST_ENTRIES && !lists.contains_key(&key) {
                        let oldest = lists.iter().min_by_key(|(_, (_, at, _))| *at).map(|(k, _)| k.clone());
                        if let Some(oldest) = oldest {
                            lists.remove(&oldest);
                        }
                    }
                    lists.insert(key, (Arc::clone(host), now, tools.clone()));
                }
                tools
            }
            Err(e) => {
                eprintln!("[relay] tool list of {} unavailable: {e:?}", caller.origin);
                Vec::new()
            }
        }
    }

    /// The listed tool called `name`, or the names that are listed.
    async fn find(&self, host: &Arc<dyn ToolHost>, caller: &ToolCaller<'_>, name: &str) -> Result<ToolSpec, Vec<String>> {
        let Some(name) = ToolName::parse(name) else {
            return Err(self.listed(host, caller, false).await.iter().map(|t| t.name.as_str().to_string()).collect());
        };
        let mut tools = self.listed(host, caller, false).await;
        if !tools.iter().any(|t| t.name == name) {
            tools = self.listed(host, caller, true).await;
        }
        tools
            .iter()
            .find(|t| t.name == name)
            .cloned()
            .ok_or_else(|| tools.iter().map(|t| t.name.as_str().to_string()).collect())
    }

    /// The conversation's permission mode as its start record holds it now — read at every list and
    /// call, so a mode changed mid-turn applies from the next one.
    fn mode(&self, caller: &ToolCaller<'_>) -> String {
        crate::runtime::conversations::load_start(self.ctx.as_ref(), caller.origin, caller.conversation_id.as_str())
            .map(|start| start.mode)
            .unwrap_or_default()
    }

    /// Whether this write runs without asking, by the conversation's mode now, as Claude Code's own
    /// modes do:
    ///
    /// - `bypassPermissions` with this computer's [`Elevation::Bypass`] for it (in its current
    ///   folder), in a conversation the app does not hold to its own tools
    ///   (`SessionRule::app_tools_only`: one whose instructions someone else wrote is asked about
    ///   every write, whatever its mode says): every write;
    /// - an edit-tier mode (`acceptEdits`, `autoEdit` — [`permissions::mode_needs`] says
    ///   [`Elevation::Approve`]) with at least that: the folder tools' file edits only
    ///   ([`folder::edits_files`]). A command is not an edit, and neither is a host's write — a
    ///   feature's tool changes the app's data, which the person did not hand over as files;
    /// - anything else (`default`, `plan`, any other name): none.
    ///
    /// The level is the one the mode needed when it was set: the app's own screens hold it from the
    /// start, another page got it through the confirmation window ([`permissions::elevation_of`]).
    async fn unasked(&self, caller: &ToolCaller<'_>, spec: &ToolSpec, folder_tool: bool) -> bool {
        let mode = self.mode(caller);
        if self.confined(caller) {
            return false;
        }
        let needs = if mode == BYPASS_MODE {
            Elevation::Bypass
        } else if folder_tool && folder::edits_files(spec.name.as_str()) && permissions::mode_needs(&mode) == Elevation::Approve {
            Elevation::Approve
        } else {
            return false;
        };
        let conversation = caller.conversation_id.to_string();
        permissions::elevation_of(self.ctx.as_ref(), &self.elevations, caller.origin, &conversation, None, None).await >= needs
    }

    /// Step 6–7: raises the prompt and waits for its answer; `Ok` only for a yes given while the
    /// conversation is still the one the prompt was raised in. The prompt carries what the call
    /// would change when the host can say ([`ToolHost::preview`]), bounded like every `change`.
    async fn approve(&self, host: &Arc<dyn ToolHost>, caller: &ToolCaller<'_>, spec: &ToolSpec, args: &Value, cancel: &Cancel) -> Result<(), Refusal> {
        let change = host.preview(caller, &spec.name, args).await.map(|c| {
            let label = if c.label.trim().is_empty() { spec.name.as_str().to_string() } else { c.label };
            let tool = if c.old_text.is_some() { ChangeTool::Edit } else { ChangeTool::Write };
            permissions::bounded_change(tool, label, c.old_text.as_deref(), &c.new_text)
        });
        let key = (caller.origin.to_string(), caller.conversation_id.to_string());
        let (origin, conversation) = (key.0.as_str(), key.1.as_str());
        let generation = self.elevations.generation(origin, conversation);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        // The place among the open prompts, and the waiter, before the row exists: an answer can
        // only follow the row.
        if !self.with_usage(&key, |u| {
            let free = u.open_prompts < limits::PROXY_OPEN_PROMPTS;
            if free {
                u.open_prompts += 1;
            }
            free
        }) {
            return Err(Refusal::TooManyCalls);
        }
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.insert(id.clone(), Waiter { key: key.clone(), answer: tx });
        }
        let prompt = OpenPrompt { gate: self, key: key.clone(), id: id.clone(), settled: false };
        // Subscribed before the row exists, so a close cannot slip between the two.
        let mut events = self.ctx.events().subscribe(EventFilter::Conversation {
            deployment_id: origin.to_string(),
            conversation_id: conversation.to_string(),
        });
        let raised = RaisedPermission {
            turn_id: self.turn_for_prompt(caller, conversation),
            tool_name: spec.name.as_str().to_string(),
            summary: summary_of(args),
            options: vec![
                PermissionOption { option_id: "allow".into(), label: "허용".into() },
                PermissionOption { option_id: "deny".into(), label: "거부".into() },
            ],
            internal_ref: internal_ref(&id),
            request: serde_json::json!({ "toolName": spec.name.as_str(), "input": args }),
            change,
            gate: Gate::Elevated,
        };
        let event = match self.permissions.raise(origin, conversation, raised) {
            Ok(event) => event,
            Err(e) => {
                eprintln!("[relay] tool prompt not raised: {e}");
                prompt.settle();
                return Err(Refusal::NotAllowed);
            }
        };
        let permission_id = match &event {
            crate::runtime::protocol::InnerEvent::PermissionRequested(requested) => requested.permission_id.clone(),
            _ => String::new(),
        };
        self.permissions.record(origin, conversation, event);

        let decision = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Refusal::Cancelled), // `prompt` closes the row
            decision = rx => decision.ok(),
            () = closed_elsewhere(&mut events, &permission_id) => {
                prompt.settle();
                return Err(Refusal::NotAllowed);
            }
        };
        prompt.settle();
        match decision {
            Some(Decision::Allow) => {}
            _ => return Err(Refusal::NotAllowed),
        }
        // 7. The conversation the yes was for.
        let exists = crate::runtime::turns::read(self.ctx.as_ref(), origin, conversation).ok().flatten().is_some();
        if !exists || self.elevations.generation(origin, conversation) != generation {
            return Err(Refusal::ConversationEnded);
        }
        Ok(())
    }

    /// Step 6 for [`EXTERNAL_ORIGIN`]: one write call, asked in this computer's confirmation window
    /// — the tool, every argument ([`summary_of`]) and what it would change when the host can say.
    /// `Ok` only for [`NativeDecision::Approved`]; a no, nobody to ask, the grant ending (`cancel`)
    /// or the caller going away runs nothing. Counted among the open prompts like any other, so the
    /// four-at-once cap holds for all external agents together; the window itself shows one
    /// question at a time (`confirm_window`).
    ///
    /// The question runs on a blocking thread (`NativeUi` blocks). When the call is cancelled or
    /// dropped, that thread still waits for the window, and whatever the person answers then decides
    /// nothing: the future that would have run the tool is gone.
    async fn approve_here(&self, host: &Arc<dyn ToolHost>, caller: &ToolCaller<'_>, spec: &ToolSpec, args: &Value, cancel: &Cancel) -> Result<(), Refusal> {
        let key = (caller.origin.to_string(), caller.conversation_id.to_string());
        if !self.with_usage(&key, |u| {
            let free = u.open_prompts < limits::PROXY_OPEN_PROMPTS;
            if free {
                u.open_prompts += 1;
            }
            free
        }) {
            return Err(Refusal::TooManyCalls);
        }
        let _open = OpenQuestion { gate: self, key };
        let change = host.preview(caller, &spec.name, args).await;
        let question = external_write_question(spec, args, change);
        let ctx = Arc::clone(&self.ctx);
        let asked = tokio::task::spawn_blocking(move || ctx.ui().confirm(question));
        let decision = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Refusal::Cancelled),
            decision = asked => decision.unwrap_or(NativeDecision::Unavailable),
        };
        if decision.is_approved() { Ok(()) } else { Err(Refusal::NotAllowed) }
    }

    /// The turn a prompt is filed under. `permission.respond` must name a valid turn id, so a prompt
    /// with none could never be answered: the caller's turn, else the turn open in the
    /// conversation now (a CLI's, as the bridge recorded it — the proxy cannot know it), else a new
    /// id of the same shape.
    fn turn_for_prompt(&self, caller: &ToolCaller<'_>, conversation: &str) -> String {
        if !caller.turn_id.is_empty() {
            return caller.turn_id.to_string();
        }
        let log = crate::runtime::outbox::EventLog::new(Arc::clone(&self.ctx));
        let mut open: Option<String> = None;
        if let Ok((recent, _)) = log.history_page(caller.origin, conversation, None, 200) {
            for event in recent {
                let turn = event.payload.get("turnId").and_then(Value::as_str).map(str::to_string);
                match event.kind.as_str() {
                    "turn.started" => open = turn,
                    "turn.ended" if open == turn => open = None,
                    _ => {}
                }
            }
        }
        open.unwrap_or_else(|| {
            use base64::Engine as _;
            use rand_core::RngCore as _;
            let mut raw = [0u8; 16];
            rand_core::OsRng.fill_bytes(&mut raw);
            format!("turn_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
        })
    }

    /// Step 2: a place for one more call of this conversation now, or `None`.
    fn begin_call(&self, caller: &ToolCaller<'_>) -> Option<InFlight<'_>> {
        let key = (caller.origin.to_string(), caller.conversation_id.to_string());
        let now = self.ctx.monotonic();
        if let Ok(mut usage) = self.usage.lock() {
            // Conversations with nothing open and no call in the last window are forgotten.
            usage.retain(|_, u| {
                u.in_flight > 0
                    || u.open_prompts > 0
                    || u.window_started.is_some_and(|at| now.saturating_duration_since(at) < RATE_WINDOW)
            });
        }
        let admitted = self.with_usage(&key, |u| {
            if u.window_started.is_none_or(|at| now.saturating_duration_since(at) >= RATE_WINDOW) {
                u.window_started = Some(now);
                u.calls_in_window = 0;
            }
            if u.calls_in_window >= limits::PROXY_CALLS_PER_MINUTE || u.in_flight >= limits::PROXY_CALLS_IN_FLIGHT {
                return false;
            }
            u.calls_in_window += 1;
            u.in_flight += 1;
            true
        });
        admitted.then_some(InFlight { gate: self, key })
    }

    fn with_usage<T: Default>(&self, key: &(String, String), f: impl FnOnce(&mut Usage) -> T) -> T {
        match self.usage.lock() {
            Ok(mut usage) => f(usage.entry(key.clone()).or_default()),
            Err(_) => T::default(),
        }
    }
}

/// Returns when `permission_id`'s row is recorded as closed by the app (`bridge::close_prompts`).
/// Any other decision is not believed here: a yes comes only through [`ToolGate::answered`].
async fn closed_elsewhere(events: &mut tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>, permission_id: &str) {
    while let Some(event) = events.recv().await {
        if event.name == "permission.decided"
            && event.payload.get("permissionId").and_then(Value::as_str) == Some(permission_id)
            && event.payload.get("decidedBy").and_then(Value::as_str) == Some(DECIDED_BY_CLOSED)
        {
            return;
        }
    }
    std::future::pending().await
}

/// What a host failure reads as. The host's own words are not repeated: they are the app's
/// (`ToolError::Protocol`), but say nothing a model can act on.
fn host_failed(error: &ToolError) -> ToolOutcome {
    let why = match error {
        ToolError::Unavailable => "the tool server is not available",
        ToolError::TooLarge => "its answer was too large",
        ToolError::Timeout => "it did not answer in time",
        ToolError::Protocol(_) => "the tool server's answer could not be read",
    };
    ToolOutcome { ok: false, text: format!("The tool could not be run: {why}."), truncated: false, pictures: Vec::new() }
}

/// The prompt's body (plan §1.5): one `key: value` line for **every** top-level argument — a
/// write's harmful part may be its second field — with each value as JSON (so a line break inside
/// one cannot draw a line of its own) and invisible characters written out. Each value is clipped
/// at 500 characters and the whole at 4,000; a closing line says so when anything was.
pub(crate) fn summary_of(args: &Value) -> String {
    let Some(map) = args.as_object().filter(|m| !m.is_empty()) else {
        return "(인자 없음)".to_string();
    };
    let mut lines = Vec::new();
    let (mut used, mut clipped, mut left_out) = (0usize, false, 0usize);
    for (key, value) in map {
        let key = crate::runtime::confirm_window::visible(&serde_json::to_string(key).unwrap_or_default());
        let value = crate::runtime::confirm_window::visible(&value.to_string());
        let (value, cut) = clip_chars(&value, SUMMARY_VALUE_CHARS);
        let (key, key_cut) = clip_chars(&key, SUMMARY_VALUE_CHARS);
        let line = format!("{key}: {value}");
        let length = line.chars().count();
        if used + length > SUMMARY_CHARS {
            left_out += 1;
            continue;
        }
        used += length;
        clipped |= cut || key_cut;
        lines.push(line);
    }
    if left_out > 0 {
        lines.push(format!("… 인자 {}개 중 {left_out}개는 길이 제한으로 보이지 않습니다. 허용하기 전에 확인할 수 없으면 거부하십시오.", map.len()));
    } else if clipped {
        lines.push("… 긴 값은 앞부분만 보입니다. 나머지를 확인할 수 없으면 거부하십시오.".to_string());
    }
    lines.join("\n")
}

/// The confirmation window's question for one external agent's write: what the tool is, every
/// argument, and — when the host can say ([`ToolHost::preview`]) — the text before and after, each
/// clipped. The window writes out every invisible character (`confirm_window::visible`).
fn external_write_question(spec: &ToolSpec, args: &Value, change: Option<super::ToolChange>) -> NativeConfirm {
    const CHANGE_CHARS: usize = 2000;
    let product = env!("BRAND_PRODUCT_NAME");
    let mut detail = format!(
        "요청한 곳\t이 컴퓨터에서 실행 중인 에이전트 ({product}가 실행하지 않은 것)\n도구\t{}\n\n{}",
        spec.name.as_str(),
        summary_of(args),
    );
    if let Some(change) = change {
        let label = if change.label.trim().is_empty() { spec.name.as_str().to_string() } else { change.label };
        detail.push_str(&format!("\n\n바뀌는 것\t{label}"));
        if let Some(old) = change.old_text {
            let (old, cut) = clip_chars(&old, CHANGE_CHARS);
            detail.push_str(&format!("\n\n— 지금{}\n{old}", if cut { " (앞부분)" } else { "" }));
        }
        let (new, cut) = clip_chars(&change.new_text, CHANGE_CHARS);
        detail.push_str(&format!("\n\n— 바뀐 뒤{}\n{new}", if cut { " (앞부분)" } else { "" }));
    }
    NativeConfirm {
        kind: NativeConfirmKind::ExternalAgent { write: true },
        deployment_id: EXTERNAL_ORIGIN.to_string(),
        summary: format!("이 컴퓨터의 에이전트가 {product}의 데이터를 바꾸려고 합니다. 허용할까요?"),
        detail,
    }
}

fn clip_chars(text: &str, chars: usize) -> (String, bool) {
    match text.char_indices().nth(chars) {
        Some((at, _)) => (format!("{}…", &text[..at]), true),
        None => (text.to_string(), false),
    }
}

/// What the tool loop and the proxy need of the gate, as a trait so that the loop can be built and
/// tested before lane H fills [`ToolGate`] (plan §7.2: L "works against `FakeToolHost` and the gate's
/// public signature"). The app passes its one `ToolGate`; tests may pass [`UncheckedGate`].
pub trait ToolAccess: Send + Sync {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>>;
    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome>;
}

impl ToolAccess for ToolGate {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>> {
        Box::pin(ToolGate::list(self, caller))
    }

    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(ToolGate::call(self, caller, name, args, cancel))
    }
}

/// **Tests only.** Lists and calls the resolved host with no check at all — no list membership, no

/// The account `caller`'s conversation runs as, from its start record (`StartMeta::principal`, the
/// gate's step 0). `None` for the app's own account and for a record that cannot be read.
fn conversation_account(ctx: &dyn crate::runtime::context::RuntimeContext, caller: &ToolCaller<'_>) -> Option<String> {
    crate::runtime::conversations::load_start(ctx, caller.origin, caller.conversation_id.as_str())
        .ok()
        .and_then(|start| start.principal)
        .filter(|p| !p.is_empty())
}

/// schema, no limits, no approval. For testing what drives the gate (the loop) apart from the gate.
#[cfg(any(test, feature = "test-support"))]
pub struct UncheckedGate {
    ctx: SharedRuntime,
}

#[cfg(any(test, feature = "test-support"))]
impl UncheckedGate {
    pub fn new(ctx: SharedRuntime) -> UncheckedGate {
        UncheckedGate { ctx }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ToolAccess for UncheckedGate {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>> {
        Box::pin(async move {
            match super::resolve(self.ctx.as_ref(), caller.origin) {
                Some(host) => host.list(caller).await.unwrap_or_default(),
                None => Vec::new(),
            }
        })
    }

    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let (Some(host), Some(name)) = (super::resolve(self.ctx.as_ref(), caller.origin), super::ToolName::parse(name))
            else {
                return Refusal::NoTools.outcome();
            };
            let token = super::GateToken::new();
            tokio::select! {
                answer = host.call(&token, caller, &name, args) => match answer {
                    Ok(outcome) => outcome,
                    Err(_) => Refusal::TimedOut.outcome(),
                },
                () = cancel.cancelled() => Refusal::Cancelled.outcome(),
            }
        })
    }
}

/// A gate over a scripted host, with one conversation: what this module's tests and a feature's
/// tests of its own tools behind the gate start from.
#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use crate::runtime::ids::ConversationId;
    use crate::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
    use crate::runtime::permissions::{PermissionError, PendingRecord};
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::toolhost::{CallPath, FakeToolHost};
    use crate::runtime::turns::{self, ConversationRow};
    use serde_json::json;

    pub(crate) const SERVER: &str = "https://issue.example-a.test";
    pub(crate) const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    pub(crate) struct Fixture {
        pub(crate) ctx: Arc<InMemoryRuntimeContext>,
        pub(crate) gate: Arc<ToolGate>,
        pub(crate) elevations: Arc<Elevations>,
        pub(crate) host: Arc<FakeToolHost>,
        pub(crate) table: PermissionTable,
    }

    pub(crate) fn item_schema() -> Value {
        json!({ "type": "object", "properties": { "title": { "type": "string", "minLength": 1 }, "body": { "type": "string" } },
                "required": ["title"], "additionalProperties": false })
    }

    /// A gate over a scripted host for `origin`, with one conversation in `mode`.
    pub(crate) fn fixture(origin: &str, mode: &str) -> Fixture {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        if origin == BUNDLED_ORIGIN {
            ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").expect("bundled");
        } else {
            ctx.register_deployment(origin);
        }
        turns::create(ctx.as_ref(), &ConversationRow {
            deployment_id: origin.into(), conversation_id: CONV.into(), run_path: "resident".into(), revision: 1, generation: 1,
        })
        .expect("conversation");
        let start = crate::runtime::conversations::StartMeta { runner_id: "r".into(), mode: mode.into(), ..Default::default() };
        crate::runtime::conversations::save_start(ctx.as_ref(), origin, CONV, &start).expect("start");
        let host = FakeToolHost::new(vec![
            FakeToolHost::tool("add_item", true, item_schema()),
            FakeToolHost::tool("list_items", false, json!({ "type": "object", "additionalProperties": false })),
        ]);
        ctx.set_tool_host(origin, Some(host.clone() as Arc<dyn ToolHost>));
        let elevations = Arc::new(Elevations::new());
        let shared: SharedRuntime = ctx.clone();
        let gate = Arc::new(ToolGate::new(shared.clone(), Arc::clone(&elevations)));
        Fixture { table: PermissionTable::new(shared), ctx, gate, elevations, host }
    }

    impl Fixture {
        /// Starts a call on its own task, as the proxy and the loop do.
        pub(crate) fn call(&self, origin: &'static str, name: &'static str, args: Value, cancel: Cancel) -> tokio::task::JoinHandle<ToolOutcome> {
            let gate = Arc::clone(&self.gate);
            tokio::spawn(async move {
                let conversation: ConversationId = CONV.parse().expect("id");
                let caller = ToolCaller { origin, conversation_id: &conversation, turn_id: "", path: CallPath::Proxy, principal: None };
                gate.call(&caller, name, args, &cancel).await
            })
        }

        pub(crate) async fn call_now(&self, origin: &'static str, name: &'static str, args: Value) -> ToolOutcome {
            self.call(origin, name, args, Cancel::new()).await.expect("task")
        }

        pub(crate) fn pending(&self, origin: &str) -> Vec<PendingRecord> {
            self.table.pending_records(origin, CONV).expect("pending")
        }

        /// The one prompt the call raised, once it is there.
        pub(crate) async fn prompt(&self, origin: &str) -> PendingRecord {
            for _ in 0..200 {
                if let Some(record) = self.pending(origin).into_iter().next() {
                    return record;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("no prompt was raised");
        }

        /// What the command core and the backend do with a `permission.respond`: decide at the
        /// page's elevation, then wake the call through the sealed reference.
        pub(crate) async fn respond(&self, origin: &str, record: &PendingRecord, hash: &str, decision: Decision) -> Result<bool, PermissionError> {
            let elevation = permissions::elevation_of(self.ctx.as_ref(), &self.elevations, origin, CONV, None, None).await;
            let option = if decision == Decision::Allow { "allow" } else { "deny" };
            self.table.decide(origin, CONV, &record.permission_id, hash, &record.turn_id, option, decision, elevation)?;
            let internal = self.table.internal_ref(origin, CONV, &record.permission_id).expect("ref").expect("sealed");
            assert!(ToolGate::owns(&internal));
            Ok(self.gate.answered(origin, CONV, &internal, decision))
        }
    }

}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;
    use crate::runtime::context::RuntimeContext;
    use crate::runtime::ids::ConversationId;
    use crate::runtime::origins::BUNDLED_ORIGIN;
    use crate::runtime::permissions::PermissionError;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::toolhost::{CallPath, FakeToolHost, Script};
    use serde_json::json;

    /// Rule 1. Nothing reaches the host while the prompt is open; a yes runs it once; a no never.
    #[tokio::test]
    async fn a_write_tool_is_not_called_before_its_prompt_is_approved() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.tool_name, "add_item");
        assert!(!record.native, "the page has a button for it");
        assert!(record.change.is_none(), "a host with no preview: the arguments alone");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(f.host.calls().is_empty(), "nothing ran while the prompt was open");
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await, Ok(true));
        assert!(call.await.unwrap().ok);
        assert_eq!(f.host.calls().len(), 1);

        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "y" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Deny).await, Ok(true));
        assert_eq!(call.await.unwrap().text, "The user did not allow this call.");
        assert_eq!(f.host.calls().len(), 1, "a no runs nothing");

        // A read tool asks nobody.
        assert!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.ok);
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());
    }

    /// Rule 1 for the tools that live in the app (r9): the in-app host (`AppToolHost`) gets no
    /// shortcut. A feature's write tool waits for its prompt with nothing run; a no runs nothing; a
    /// yes runs it once; a read asks nobody. The feature's own tools are tested the same way beside
    /// them.
    #[tokio::test]
    async fn an_in_app_write_tool_is_held_for_approval_like_any_other() {
        use crate::runtime::toolhost::app::{AppTool, AppToolHost};
        use crate::runtime::toolhost::ToolCaller;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static WRITES: AtomicUsize = AtomicUsize::new(0);
        fn write(_: &crate::storage::Storage, _: &ToolCaller<'_>, _: Value) -> Result<Value, String> {
            WRITES.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "written": true }))
        }
        fn read(_: &crate::storage::Storage, _: &ToolCaller<'_>, _: Value) -> Result<Value, String> {
            Ok(json!({ "items": [] }))
        }
        // S-48: what the write would change, from the store before anyone is asked.
        fn preview(_: &crate::storage::Storage, args: &Value) -> Option<crate::runtime::toolhost::ToolChange> {
            let title = args.get("title")?.as_str()?;
            Some(crate::runtime::toolhost::ToolChange { label: "items".into(), old_text: Some("a\n".into()), new_text: format!("a\n{title}\n") })
        }
        let f = fixture(BUNDLED_ORIGIN, "default");
        let tools = vec![
            AppTool { name: "add_item", description: "Add an item.", input_schema: item_schema, write: true, run: write, preview: Some(preview) },
            AppTool { name: "list_items", description: "List the items.", input_schema: || json!({ "type": "object", "additionalProperties": false }), write: false, run: read, preview: None },
        ];
        f.ctx.set_tool_host(BUNDLED_ORIGIN, Some(AppToolHost::new(f.ctx.storage_slot(), tools) as Arc<dyn ToolHost>));

        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "kept" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.tool_name, "add_item");
        assert_eq!(
            serde_json::to_value(record.change.as_ref().expect("the preview's change")).unwrap(),
            json!({ "tool": "edit", "path": "items", "oldText": "a\n", "newText": "a\nkept\n" }),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(WRITES.load(Ordering::SeqCst), 0, "nothing runs while the prompt is open");
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Deny).await, Ok(true));
        assert!(!call.await.unwrap().ok);
        assert_eq!(WRITES.load(Ordering::SeqCst), 0, "a no runs nothing");

        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "kept" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await, Ok(true));
        let outcome = call.await.unwrap();
        assert!(outcome.ok, "{}", outcome.text);
        assert_eq!(WRITES.load(Ordering::SeqCst), 1, "a yes runs it once");

        assert!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.ok);
        assert!(!f.call_now(BUNDLED_ORIGIN, "add_item", json!({})).await.ok, "past the schema nothing is asked");
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "a read asks nobody");
        assert_eq!(WRITES.load(Ordering::SeqCst), 1);
    }

    /// The app feature hears each answered call — its origin, conversation, tool, arguments and the
    /// host's answer — after the host answered, and nothing about a call the gate refused or a host
    /// that failed. What it hears changes nothing the model reads.
    #[tokio::test]
    async fn the_feature_hears_each_answered_call_after_the_host() {
        use crate::runtime::feature_protocol::{FeatureCommandSpec, FeatureProtocol, FeatureRequest, ToolCallSeen};
        use std::sync::Mutex as StdMutex;
        struct Listening(StdMutex<Vec<ToolCallSeen>>);
        impl FeatureProtocol for Listening {
            fn commands(&self) -> &[FeatureCommandSpec] {
                &[]
            }
            fn run(&self, _ctx: Arc<dyn RuntimeContext>, _request: FeatureRequest) -> crate::runtime::commands::BackendFuture<'static, Result<Value, String>> {
                Box::pin(async { Err("no commands".to_string()) })
            }
            fn after_tool_call(&self, _ctx: Arc<dyn RuntimeContext>, call: ToolCallSeen) {
                self.0.lock().unwrap().push(call);
            }
        }
        let listening: &'static Listening = Box::leak(Box::new(Listening(StdMutex::new(Vec::new()))));
        let mut f = fixture(BUNDLED_ORIGIN, "default");
        let shared: SharedRuntime = f.ctx.clone();
        let gate = ToolGate::new(shared, Arc::clone(&f.elevations)).with_feature_protocol(Some(listening));
        f.gate = Arc::new(gate);
        // The conversation's account (security review L6): the host and the feature are handed the
        // start record's, whatever the path passed.
        let start = crate::runtime::conversations::StartMeta {
            runner_id: "r".into(),
            mode: "default".into(),
            principal: Some("account-a".into()),
            ..Default::default()
        };
        crate::runtime::conversations::save_start(f.ctx.as_ref(), BUNDLED_ORIGIN, CONV, &start).expect("start");

        let answered = f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await;
        assert!(answered.ok);
        assert!(!f.call_now(BUNDLED_ORIGIN, "no_such_tool", json!({})).await.ok);
        assert!(!f.call_now(BUNDLED_ORIGIN, "add_item", json!({})).await.ok, "refused by the schema");

        let heard = listening.0.lock().unwrap().clone();
        assert_eq!(heard.len(), 1, "only the call the host answered: {heard:?}");
        assert_eq!((heard[0].origin.as_str(), heard[0].conversation_id.as_str(), heard[0].tool.as_str()), (BUNDLED_ORIGIN, CONV, "list_items"));
        assert_eq!(heard[0].arguments, json!({}));
        assert!(heard[0].ok);
        assert_eq!(heard[0].text, answered.text, "the host's own answer, which the model also read");
        assert_eq!(heard[0].principal.as_deref(), Some("account-a"), "the conversation's account");
        assert_eq!(f.host.calls()[0].principal.as_deref(), Some("account-a"), "and the host's");
    }

    /// Rule 1. On the app's own screen (T1, baseline `Approve`) the chat's button approves a write;
    /// on any other origin the page alone cannot, and nothing runs.
    #[tokio::test]
    async fn a_bundled_page_approves_a_write_tool_and_another_page_alone_cannot() {
        let f = fixture(SERVER, "default");
        let call = f.call(SERVER, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(SERVER).await;
        assert_eq!(
            f.respond(SERVER, &record, &record.request_hash, Decision::Allow).await,
            Err(PermissionError::NeedsElevation)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(f.host.calls().is_empty());
        assert!(!call.is_finished(), "still waiting for someone who may answer");
        // A refusal is the page's to give.
        assert_eq!(f.respond(SERVER, &record, &record.request_hash, Decision::Deny).await, Ok(true));
        assert!(!call.await.unwrap().ok);
        assert!(f.host.calls().is_empty());
    }

    /// Rule 1. A write is decided by what the host says; only an explicit read-only tool runs
    /// unasked. (`mcp_http` maps `readOnlyHint` absent, `false`, `null`, `"true"` to a write:
    /// `client_tests::only_an_explicit_boolean_read_only_hint_allows_reads`.)
    #[tokio::test]
    async fn a_tool_without_the_read_only_hint_is_a_write() {
        let f = fixture(BUNDLED_ORIGIN, "acceptEdits");
        f.host.set_tools(vec![FakeToolHost::tool("touch", true, json!({ "type": "object", "additionalProperties": false }))]);
        for _ in 0..2 {
            let call = f.call(BUNDLED_ORIGIN, "touch", json!({}), Cancel::new());
            let record = f.prompt(BUNDLED_ORIGIN).await;
            f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
            assert!(call.await.unwrap().ok);
        }
        assert_eq!(f.host.calls().len(), 2, "asked each time: no mode but bypass skips it, and no 'always'");
    }

    /// Rule 1. The page answers the hash of the call it was shown; the host receives that call.
    #[tokio::test]
    async fn what_runs_is_what_was_approved() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let args = json!({ "title": "shown", "body": "second field" });
        let call = f.call(BUNDLED_ORIGIN, "add_item", args.clone(), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.request_hash, permissions::hash_request(&json!({ "toolName": "add_item", "input": args })));
        let other = permissions::hash_request(&json!({ "toolName": "add_item", "input": { "title": "other" } }));
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &other, Decision::Allow).await, Err(PermissionError::Mismatch));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(f.host.calls().is_empty());
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        assert!(call.await.unwrap().ok);
        assert_eq!(f.host.calls()[0].args, args);
    }

    /// Rule 1, owner question Q2. Only `bypassPermissions` with this computer's bypass grant runs
    /// a write unasked; the mode alone, or another bypass-type mode with the grant, still asks.
    #[tokio::test]
    async fn bypass_skips_the_prompt_only_with_a_native_bypass_grant() {
        // The grant is for the mode the native question named: one for `dontAsk` does not let a
        // conversation now in `bypassPermissions` run unasked.
        for (mode, granted, asks) in [
            ("bypassPermissions", None, true),
            ("dontAsk", Some("dontAsk"), true),
            ("bypassPermissions", Some("dontAsk"), true),
            ("bypassPermissions", Some("bypassPermissions"), false),
        ] {
            let f = fixture(SERVER, mode);
            if let Some(granted_for) = granted {
                let generation = f.elevations.generation(SERVER, CONV);
                let grant = permissions::GrantKey::new(SERVER, None, "r", "기본 작업 폴더", granted_for);
                assert!(f.elevations.grant(&grant, CONV, Elevation::Bypass, generation));
            }
            let call = f.call(SERVER, "add_item", json!({ "title": "x" }), Cancel::new());
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(!f.pending(SERVER).is_empty(), asks, "{mode} granted={granted:?}");
            if asks {
                assert!(f.host.calls().is_empty());
                call.abort();
            } else {
                assert!(call.await.unwrap().ok);
                assert_eq!(f.host.calls().len(), 1);
            }
        }
    }

    /// Rule 2. A name outside the list is refused here, with the names that exist.
    #[tokio::test]
    async fn a_name_that_is_not_in_the_list_never_reaches_the_host() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        for name in ["rm", "add_item__x", "ADD_ITEM", "mcp__x__add_item", "add item"] {
            let out = f.call_now(BUNDLED_ORIGIN, name, json!({})).await;
            assert!(!out.ok);
            assert!(out.text.starts_with("Unknown tool:") && out.text.contains("add_item, list_items"), "{out:?}");
        }
        assert!(f.host.calls().is_empty());
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());
        // One list, then one refetch per call that names a valid but unlisted name — never more.
        assert_eq!(f.host.lists(), 1 + 4);
    }

    /// Rule 2. Schema errors are the model's to fix, and nobody is asked about a call that could
    /// not run.
    #[tokio::test]
    async fn arguments_outside_the_schema_come_back_as_an_error_the_model_can_read() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        for args in [json!({}), json!({ "title": 1 }), json!({ "title": "" }), json!({ "title": "x", "path": "/etc" })] {
            // Bounded: a call that reached the approval step would wait for a person.
            let out = tokio::time::timeout(Duration::from_secs(5), f.call_now(BUNDLED_ORIGIN, "add_item", args))
                .await
                .expect("refused before any prompt");
            assert!(out.text.starts_with("Invalid arguments: arguments") && out.text.ends_with("match its inputSchema."), "{out:?}");
        }
        assert!(f.host.calls().is_empty());
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "no prompt raised");
    }

    /// Step 9 for pictures: a host's pictures reach the caller checked from their bytes, at most two,
    /// with a line for what was left out; a refusal carries none.
    #[tokio::test]
    async fn a_hosts_pictures_are_checked_and_capped() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let picture = crate::runtime::pictures::tool_picture(&crate::runtime::pictures::png(32, 20)).unwrap();
        let mut answer = ToolOutcome::plain(true, "drawn");
        answer.pictures = vec![picture.clone(), picture.clone(), picture.clone()];
        f.host.script("list_items", Script::Answer(Ok(answer)));
        let out = f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await;
        assert_eq!(out.pictures, vec![picture.clone(), picture.clone()]);
        assert!(out.text.starts_with("drawn\n[1 picture(s) from this tool were left out"), "{}", out.text);
        // Negative control: a refused call has no pictures.
        let refused = f.call_now(BUNDLED_ORIGIN, "no_such_tool", json!({})).await;
        assert!(!refused.ok && refused.pictures.is_empty());
    }

    /// Rule 2. Each limit is a bounded refusal, not a hang or a flood.
    #[tokio::test]
    async fn the_caps_hold() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let big = f.call_now(BUNDLED_ORIGIN, "list_items", json!({ "a": "x".repeat(65 * 1024) })).await;
        assert_eq!(big.text, "Arguments must be one JSON object under 64 KiB.");

        // A result over 64 KiB reaches the model cut, and says so.
        f.host.script("list_items", Script::Answer(Ok(ToolOutcome { ok: true, text: "y".repeat(100 * 1024), truncated: false, pictures: Vec::new() })));
        let long = f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await;
        assert!(long.truncated && long.text.len() == limits::RESULT_BYTES);

        // Four in flight at once; the fifth is refused while they run.
        let quiet = json!({ "type": "object", "additionalProperties": false });
        let mut slow = FakeToolHost::tool("slow", false, quiet.clone());
        slow.timeout = Duration::from_millis(300);
        f.host.set_tools(vec![slow, FakeToolHost::tool("list_items", false, quiet)]);
        f.host.script("slow", Script::Hang);
        f.host.script("list_items", Script::Answer(Ok(ToolOutcome { ok: true, text: "ok".into(), truncated: false, pictures: Vec::new() })));
        let hanging: Vec<_> = (0..4).map(|_| f.call(BUNDLED_ORIGIN, "slow", json!({}), Cancel::new())).collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.text, "Too many tool calls.");

        // A host that never answers is out of time after the tool's own timeout.
        for hung in hanging {
            assert_eq!(hung.await.unwrap().text, "The tool did not answer in time.");
        }

        // Sixty a minute: so far 2 + 4 (the refused one is not counted) — fill to 60, then refuse.
        let used = 2 + 4;
        for _ in used..limits::PROXY_CALLS_PER_MINUTE {
            assert!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.ok);
        }
        assert_eq!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.text, "Too many tool calls.");
    }

    /// Rule 1. `permission.requested` carries no input, so the summary is where a person sees the
    /// call: every argument, each value whole up to its clip, the clip announced.
    #[tokio::test]
    async fn the_prompt_shows_every_argument() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "harmless", "body": format!("rm -rf ~\n{}\u{202E}", "z".repeat(800)) }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        let lines: Vec<&str> = record.summary.lines().collect();
        assert!(lines[0].starts_with("\"body\": \"rm -rf ~\\nzzz") && lines[0].ends_with("z…"), "{}", record.summary);
        assert_eq!(lines[0].chars().count(), "\"body\": ".len() + 500 + 1, "the value is clipped at 500 characters");
        assert_eq!(lines[1], "\"title\": \"harmless\"");
        assert_eq!(lines[2], "… 긴 값은 앞부분만 보입니다. 나머지를 확인할 수 없으면 거부하십시오.");
        assert_eq!(summary_of(&json!({ "b": "\u{202E}x" })), "\"b\": \"⟨U+202E⟩x\"");
        let many: serde_json::Map<String, Value> = (0..20).map(|i| (format!("k{i:02}"), json!("v".repeat(400)))).collect();
        let summary = summary_of(&Value::Object(many));
        assert!(summary.chars().count() < SUMMARY_CHARS + 200);
        assert!(summary.ends_with("확인할 수 없으면 거부하십시오."), "{summary}");
        call.abort();
    }

    /// A row closed elsewhere (the session settled: `bridge::close_prompts`) ends the waiting call as
    /// a refusal and frees its place; a row written `allow` without `answered` runs nothing.
    #[tokio::test]
    async fn a_prompt_closed_elsewhere_ends_the_waiting_call() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        f.prompt(BUNDLED_ORIGIN).await;
        for closed in f.table.close_pending(BUNDLED_ORIGIN, CONV).unwrap() {
            let event = f.table.decided_event(CONV, &closed, "", DECIDED_BY_CLOSED);
            f.table.record(BUNDLED_ORIGIN, CONV, event);
        }
        let out = tokio::time::timeout(Duration::from_secs(2), call).await.expect("woken").unwrap();
        assert_eq!(out.text, "The user did not allow this call.");
        assert_eq!(f.gate.with_usage(&(BUNDLED_ORIGIN.into(), CONV.into()), |u| u.open_prompts), 0);

        // The row says allow, the gate was never told: nothing runs.
        let cancel = Cancel::new();
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "y" }), cancel.clone());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        let internal = f.table.internal_ref(BUNDLED_ORIGIN, CONV, &record.permission_id).unwrap().unwrap();
        assert!(f.table.claim_by_internal_ref(BUNDLED_ORIGIN, CONV, &internal).unwrap().is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!call.is_finished());
        cancel.cancel();
        assert_eq!(call.await.unwrap().text, "Cancelled.");
        assert!(f.host.calls().is_empty());
    }

    /// P2 verify P-2. A stop between the prompt and the yes ends the elevation; the yes runs
    /// nothing.
    #[tokio::test]
    async fn an_approval_does_not_run_after_the_conversation_ended() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        f.elevations.end(BUNDLED_ORIGIN, CONV);
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        assert_eq!(call.await.unwrap().text, "The conversation ended.");
        assert!(f.host.calls().is_empty());
    }

    /// A call that goes away — the proxy's client hung up, the turn was cancelled — closes its
    /// prompt for every tab; a later yes is told it is decided and runs nothing.
    #[tokio::test]
    async fn a_call_that_goes_away_closes_its_prompt() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let mut events = f.ctx.events().subscribe(EventFilter::Conversation { deployment_id: BUNDLED_ORIGIN.into(), conversation_id: CONV.into() });
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        call.abort();
        let _ = call.await;
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "closed");
        let mut closed = false;
        while let Ok(event) = events.try_recv() {
            closed |= event.name == "permission.decided" && event.payload["decidedBy"] == DECIDED_BY_CLOSED
                && event.payload["permissionId"] == record.permission_id.as_str();
        }
        assert!(closed, "every tab is told");
        assert_eq!(
            f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await,
            Err(PermissionError::AlreadyDecided)
        );
        assert!(f.host.calls().is_empty());

        // Cancelled while waiting: the same.
        let cancel = Cancel::new();
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "y" }), cancel.clone());
        f.prompt(BUNDLED_ORIGIN).await;
        cancel.cancel();
        assert_eq!(call.await.unwrap().text, "Cancelled.");
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());
    }

    /// Rule 4. The host is the app's choice per origin and is asked at every call: an origin with
    /// none gets none, and a host taken away is gone on the very next call.
    #[tokio::test]
    async fn the_host_is_resolved_at_every_call() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        assert!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.ok);
        f.ctx.set_tool_host(BUNDLED_ORIGIN, None);
        assert_eq!(f.call_now(BUNDLED_ORIGIN, "list_items", json!({})).await.text, "No tools are available.");
        let conversation: ConversationId = CONV.parse().unwrap();
        let caller = ToolCaller { origin: BUNDLED_ORIGIN, conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
        assert!(f.gate.list(&caller).await.is_empty());
        let other = ToolCaller { origin: SERVER, ..caller };
        assert!(f.gate.list(&other).await.is_empty());
        assert_eq!(f.host.calls().len(), 1);
    }

    /// The test-only gate reaches a scripted host through `resolve`, and only for the origin it was
    /// scripted for.
    #[tokio::test]
    async fn the_unchecked_gate_reaches_the_scripted_host_of_that_origin_only() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let schema = json!({ "type": "object", "additionalProperties": false });
        let host = FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, schema)]);
        ctx.set_tool_host("app://bundled", Some(host.clone() as Arc<dyn ToolHost>));
        let shared: SharedRuntime = ctx.clone();
        let gate: Arc<dyn ToolAccess> = Arc::new(UncheckedGate::new(shared));
        let conversation: ConversationId = "conv_a".parse().expect("id");
        let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "turn_a", path: CallPath::Loop, principal: None };
        assert_eq!(gate.list(&caller).await.len(), 1);
        let outcome = gate.call(&caller, "add_item", json!({}), &Cancel::new()).await;
        assert!(outcome.ok, "{outcome:?}");
        let other = ToolCaller { origin: "https://elsewhere.test", ..caller };
        assert!(gate.list(&other).await.is_empty());
        assert_eq!(host.calls().len(), 1);
    }

    /// `permission.respond` names a valid turn id, so every prompt of the gate carries one: the
    /// conversation's open turn when the caller cannot say (the proxy), else a new one.
    #[tokio::test]
    async fn a_prompt_is_filed_under_an_answerable_turn() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let minted = f.prompt(BUNDLED_ORIGIN).await.turn_id;
        assert!(minted.parse::<crate::runtime::ids::TurnId>().is_ok(), "{minted}");
        call.abort();
        let _ = call.await;

        let open = "turn_AAAAAAAAAAAAAAAAAAAAAA";
        let log = crate::runtime::outbox::EventLog::new(f.ctx.clone());
        log.record(BUNDLED_ORIGIN, CONV, crate::runtime::protocol::InnerEvent::TurnStarted(crate::runtime::protocol::TurnStarted {
            conversation_id: CONV.into(), generation: 0, seq: 0, emitted_at_ms: 0, turn_id: open.into(),
            command_id: String::new(), role: "assistant".into(), revision: 1,
        }))
        .unwrap();
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "y" }), Cancel::new());
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.turn_id, open, "the CLI's open turn");
        call.abort();
    }

    /// A yes wakes only a call whose prompt was raised in the conversation the yes was decided in.
    #[tokio::test]
    async fn an_answer_wakes_only_its_own_conversations_call() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        let internal = f.table.internal_ref(BUNDLED_ORIGIN, CONV, &record.permission_id).unwrap().unwrap();
        assert!(!f.gate.answered(BUNDLED_ORIGIN, "conv_other", &internal, Decision::Allow));
        assert!(!f.gate.answered(SERVER, CONV, &internal, Decision::Allow));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!call.is_finished() && f.host.calls().is_empty());
        assert!(f.gate.answered(BUNDLED_ORIGIN, CONV, &internal, Decision::Deny));
        assert!(!call.await.unwrap().ok);
    }

    /// A host that offers each conversation one tool of its own, named after the conversation, and
    /// records who called what.
    #[derive(Default)]
    struct PerConversation {
        calls: std::sync::Mutex<Vec<(String, String)>>,
    }

    fn own_tool(conversation: &ConversationId) -> String {
        let id = conversation.to_string();
        format!("own_{}", &id[id.len() - 8..])
    }

    impl ToolHost for PerConversation {
        fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> futures::future::BoxFuture<'a, Result<Vec<ToolSpec>, super::ToolError>> {
            let name = own_tool(caller.conversation_id);
            Box::pin(async move { Ok(vec![FakeToolHost::tool(&name, false, json!({ "type": "object", "additionalProperties": false }))]) })
        }

        fn call<'a>(&'a self, _: &'a super::GateToken, caller: &'a ToolCaller<'a>, name: &'a ToolName, _: Value) -> futures::future::BoxFuture<'a, Result<ToolOutcome, super::ToolError>> {
            self.calls.lock().unwrap().push((caller.conversation_id.to_string(), name.as_str().to_string()));
            Box::pin(async { Ok(ToolOutcome { ok: true, text: "done".into(), truncated: false, pictures: Vec::new() }) })
        }
    }

    fn fresh_conversation() -> ConversationId {
        use base64::Engine as _;
        use rand_core::RngCore as _;
        let mut raw = [0u8; 16];
        rand_core::OsRng.fill_bytes(&mut raw);
        format!("conv_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)).parse().expect("id")
    }

    /// The list is the conversation's, not the origin's: within one TTL, two conversations of one
    /// origin each see only their own tools, and a call naming the other's is refused before it
    /// reaches the host.
    #[tokio::test]
    async fn each_conversation_sees_and_calls_only_its_own_tools() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let host = Arc::new(PerConversation::default());
        f.ctx.set_tool_host(BUNDLED_ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
        let (a, b): (ConversationId, ConversationId) = (CONV.parse().unwrap(), fresh_conversation());
        let caller_a = ToolCaller { origin: BUNDLED_ORIGIN, conversation_id: &a, turn_id: "", path: CallPath::Proxy, principal: None };
        let caller_b = ToolCaller { conversation_id: &b, ..caller_a };
        let names = |tools: Vec<ToolSpec>| tools.iter().map(|t| t.name.as_str().to_string()).collect::<Vec<_>>();
        assert_eq!(names(f.gate.list(&caller_a).await), [own_tool(&a)]);
        assert_eq!(names(f.gate.list(&caller_b).await), [own_tool(&b)], "not the list cached for the other");
        assert!(f.gate.call(&caller_a, &own_tool(&a), json!({}), &Cancel::new()).await.ok);
        for (caller, other) in [(&caller_a, own_tool(&b)), (&caller_b, own_tool(&a))] {
            let refused = f.gate.call(caller, &other, json!({}), &Cancel::new()).await;
            assert!(!refused.ok && refused.text.starts_with("Unknown tool:"), "{refused:?}");
        }
        assert!(f.gate.call(&caller_b, &own_tool(&b), json!({}), &Cancel::new()).await.ok);
        assert_eq!(
            *host.calls.lock().unwrap(),
            [(a.to_string(), own_tool(&a)), (b.to_string(), own_tool(&b))],
            "each call reached the host as its own conversation's, and nothing else did"
        );
    }

    /// Conversations come and go: the cache holds at most `LIST_ENTRIES` of them.
    #[tokio::test]
    async fn the_list_cache_does_not_grow_past_its_bound() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        f.ctx.set_tool_host(BUNDLED_ORIGIN, Some(Arc::new(PerConversation::default()) as Arc<dyn ToolHost>));
        let mut last = None;
        for _ in 0..LIST_ENTRIES + 40 {
            let conversation = fresh_conversation();
            let caller = ToolCaller { origin: BUNDLED_ORIGIN, conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
            assert_eq!(f.gate.list(&caller).await.len(), 1);
            last = Some(conversation);
        }
        assert_eq!(f.gate.lists.lock().unwrap().len(), LIST_ENTRIES);
        let last = last.unwrap();
        assert!(f.gate.lists.lock().unwrap().contains_key(&(BUNDLED_ORIGIN.to_string(), last.to_string())), "the newest is kept");
    }

    /// The host that runs an approved call is the one the app gives the origin after the yes: one
    /// taken away or replaced while the prompt was open runs nothing.
    #[tokio::test]
    async fn a_host_replaced_while_the_prompt_was_open_runs_nothing() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let call = f.call(BUNDLED_ORIGIN, "add_item", json!({ "title": "x" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        let replacement = FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, item_schema())]);
        f.ctx.set_tool_host(BUNDLED_ORIGIN, Some(replacement.clone() as Arc<dyn ToolHost>));
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        assert_eq!(call.await.unwrap().text, "No tools are available.");
        assert!(f.host.calls().is_empty() && replacement.calls().is_empty());
    }

    /// A gate over a scripted host for agents on this computer (`base::external`): no origin row,
    /// no conversation — there is none for them.
    fn external_fixture() -> (Arc<InMemoryRuntimeContext>, Arc<ToolGate>, Arc<FakeToolHost>) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let host = FakeToolHost::new(vec![
            FakeToolHost::tool("add_item", true, item_schema()),
            FakeToolHost::tool("list_items", false, json!({ "type": "object", "additionalProperties": false })),
        ]);
        ctx.set_tool_host(EXTERNAL_ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
        let shared: SharedRuntime = ctx.clone();
        let gate = Arc::new(ToolGate::new(shared, Arc::new(Elevations::new())));
        (ctx, gate, host)
    }

    fn external_call(gate: &Arc<ToolGate>, name: &'static str, args: Value, cancel: Cancel) -> tokio::task::JoinHandle<ToolOutcome> {
        let gate = Arc::clone(gate);
        tokio::spawn(async move {
            let conversation: ConversationId = "conv_externalAgentsTest".parse().expect("id");
            let caller = ToolCaller { origin: EXTERNAL_ORIGIN, conversation_id: &conversation, turn_id: "", path: CallPath::Proxy, principal: None };
            gate.call(&caller, name, args, &cancel).await
        })
    }

    /// External agents: every write is asked in this computer's confirmation window — the tool,
    /// every argument — and only a yes runs it; a no or nobody to ask runs nothing; a read asks
    /// nobody. No conversation exists, and none is needed.
    #[tokio::test]
    async fn an_external_agents_write_is_asked_in_the_confirmation_window() {
        let (ctx, gate, host) = external_fixture();
        let ui = ctx.ui_script();

        assert!(external_call(&gate, "list_items", json!({}), Cancel::new()).await.unwrap().ok);
        assert!(ui.requests().is_empty(), "a read asks nobody");

        ui.push_decision(NativeDecision::Denied);
        let outcome = external_call(&gate, "add_item", json!({ "title": "x", "body": "line" }), Cancel::new()).await.unwrap();
        assert_eq!(outcome.text, "The user did not allow this call.");
        // Nothing queued: nobody to ask, which is no yes either.
        let outcome = external_call(&gate, "add_item", json!({ "title": "x" }), Cancel::new()).await.unwrap();
        assert!(!outcome.ok);
        assert!(host.calls().iter().all(|c| c.name != "add_item"), "a no runs nothing");

        ui.push_decision(NativeDecision::Approved);
        let outcome = external_call(&gate, "add_item", json!({ "title": "kept" }), Cancel::new()).await.unwrap();
        assert!(outcome.ok, "{}", outcome.text);
        let writes: Vec<_> = host.calls().into_iter().filter(|c| c.name == "add_item").collect();
        assert_eq!(writes.len(), 1, "a yes runs it once");
        assert_eq!(writes[0].args, json!({ "title": "kept" }), "what runs is what was shown");

        let asked = ui.requests();
        assert_eq!(asked.len(), 3);
        for question in &asked {
            assert_eq!(question.kind, NativeConfirmKind::ExternalAgent { write: true });
            assert_eq!(question.deployment_id, EXTERNAL_ORIGIN);
            assert!(question.detail.contains("add_item"), "{}", question.detail);
        }
        assert!(asked[0].detail.contains("\"body\": \"line\""), "every argument: {}", asked[0].detail);

        // Past the schema nothing is asked.
        assert!(!external_call(&gate, "add_item", json!({}), Cancel::new()).await.unwrap().ok);
        assert_eq!(ui.requests().len(), 3);
    }

    /// A write waiting in the window ends when its grant is cancelled (the setting turned off), and a
    /// late yes then runs nothing.
    #[tokio::test]
    async fn an_external_write_cancelled_while_asked_runs_nothing() {
        let (ctx, gate, host) = external_fixture();
        let ui = ctx.ui_script();
        ui.hold();
        let cancel = Cancel::new();
        let call = external_call(&gate, "add_item", json!({ "title": "x" }), cancel.clone());
        for _ in 0..200 {
            if !ui.requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(ui.requests().len(), 1, "the question is up");
        cancel.cancel();
        assert_eq!(call.await.unwrap().text, "Cancelled.");
        ui.push_decision(NativeDecision::Approved);
        ui.release();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(host.calls().is_empty());
    }

    /// The external branch changes nothing for any other origin: a write there is the permission
    /// box's, and this computer's window is never asked.
    #[tokio::test]
    async fn other_origins_never_ask_the_confirmation_window_for_a_write() {
        for origin in [BUNDLED_ORIGIN, SERVER] {
            let f = fixture(origin, "default");
            let call = f.call(origin, "add_item", json!({ "title": "x" }), Cancel::new());
            let record = f.prompt(origin).await;
            assert_eq!(record.tool_name, "add_item");
            call.abort();
            let _ = call.await;
            assert!(f.ctx.ui_script().requests().is_empty(), "{origin}");
        }
    }

    /// A work folder chosen for the fixture's conversation, through the picker as the app does it.
    async fn with_work_folder(f: &Fixture) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).expect("proj");
        std::fs::write(root.join("a.txt"), "one\n").expect("file");
        let workspace = crate::runtime::workspaces::ensure(f.ctx.as_ref(), BUNDLED_ORIGIN, "proj").await.expect("ensure");
        f.ctx.ui_script().push_folder(Some(root.clone()));
        crate::runtime::workspaces::register_root(f.ctx.as_ref(), BUNDLED_ORIGIN, &workspace.workspace_id).await.expect("register");
        let mut start = crate::runtime::conversations::load_start(f.ctx.as_ref(), BUNDLED_ORIGIN, CONV).expect("start");
        start.workspace_id = workspace.workspace_id;
        crate::runtime::conversations::save_start(f.ctx.as_ref(), BUNDLED_ORIGIN, CONV, &start).expect("start");
        let canonical = root.canonicalize().expect("canonical");
        (dir, canonical)
    }

    fn loop_call(f: &Fixture, name: &'static str, args: Value) -> tokio::task::JoinHandle<ToolOutcome> {
        let gate = Arc::clone(&f.gate);
        tokio::spawn(async move {
            let conversation: ConversationId = CONV.parse().expect("id");
            let caller = ToolCaller { origin: BUNDLED_ORIGIN, conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
            gate.call(&caller, name, args, &Cancel::new()).await
        })
    }

    async fn names(f: &Fixture, path: CallPath) -> Vec<String> {
        let conversation: ConversationId = CONV.parse().unwrap();
        let caller = ToolCaller { origin: BUNDLED_ORIGIN, conversation_id: &conversation, turn_id: "", path, principal: None };
        f.gate.list(&caller).await.iter().map(|t| t.name.as_str().to_string()).collect()
    }

    /// The folder tools are the tool loop's, in a conversation with a work folder the person chose:
    /// after the host's own, never for the proxy (a CLI runner has tools of its own), never without
    /// a chosen folder, and gone as soon as the folder is.
    #[tokio::test]
    async fn the_folder_tools_are_listed_for_the_loop_in_a_chosen_work_folder_only() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        assert_eq!(names(&f, CallPath::Loop).await, ["add_item", "list_items"], "no folder chosen: the host's alone");
        let out = loop_call(&f, "read_file", json!({ "path": "a.txt" })).await.unwrap();
        assert!(out.text.starts_with("Unknown tool: read_file."), "{out:?}");

        let (dir, _root) = with_work_folder(&f).await;
        let mut expected = vec!["add_item".to_string(), "list_items".to_string()];
        expected.extend(folder::NAMES.iter().map(|n| n.to_string()));
        assert_eq!(names(&f, CallPath::Loop).await, expected);
        assert_eq!(names(&f, CallPath::Proxy).await, ["add_item", "list_items"], "a CLI runner has its own");
        let proxied = f.call_now(BUNDLED_ORIGIN, "read_file", json!({ "path": "a.txt" })).await;
        assert!(proxied.text.starts_with("Unknown tool: read_file."), "{proxied:?}");

        // A read runs unasked, in the folder.
        let read = loop_call(&f, "read_file", json!({ "path": "a.txt" })).await.unwrap();
        assert!(read.ok && read.text.contains("     1│one"), "{read:?}");
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());

        // A name the host lists is the host's.
        f.host.set_tools(vec![FakeToolHost::tool("read_file", false, json!({ "type": "object", "additionalProperties": false }))]);
        f.gate.lists.lock().unwrap().clear();
        assert_eq!(names(&f, CallPath::Loop).await.iter().filter(|n| *n == "read_file").count(), 1);
        assert!(loop_call(&f, "read_file", json!({})).await.unwrap().ok);
        assert_eq!(f.host.calls().last().map(|c| c.name.as_str()), Some("read_file"), "the host ran it");

        // The folder gone: the tools are too, at the very next list and call.
        drop(dir);
        assert!(!names(&f, CallPath::Loop).await.iter().any(|n| n == "list_files"));
        assert!(!loop_call(&f, "list_files", json!({})).await.unwrap().ok);
    }

    /// A conversation the app holds to its own tools (`SessionRule::app_tools_only`) gets no folder tools, even with a work folder chosen: not listed, not run.
    #[tokio::test]
    async fn a_conversation_held_to_the_apps_tools_gets_no_folder_tools() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let (_dir, _root) = with_work_folder(&f).await;
        f.ctx.set_session_rule(
            BUNDLED_ORIGIN,
            Some(Arc::new(|_| crate::feature::SessionRule { app_tools_only: true, ..Default::default() })),
        );
        assert_eq!(names(&f, CallPath::Loop).await, ["add_item", "list_items"], "the host's alone");
        let out = loop_call(&f, "read_file", json!({ "path": "a.txt" })).await.unwrap();
        assert!(out.text.starts_with("Unknown tool: read_file."), "{out:?}");
        assert!(!out.text.contains("list_files"), "no folder tool is named as known: {out:?}");

        f.ctx.set_session_rule(BUNDLED_ORIGIN, None);
        assert!(names(&f, CallPath::Loop).await.iter().any(|n| n == "read_file"), "the same conversation unheld has them");
    }

    /// A folder tool that writes is held for approval like any other: nothing changes while the
    /// prompt is open, the prompt shows the change as a diff, a no changes nothing, a yes once.
    #[tokio::test]
    async fn a_folder_write_is_held_for_approval_with_its_diff() {
        let f = fixture(BUNDLED_ORIGIN, "default");
        let (_dir, root) = with_work_folder(&f).await;
        let args = json!({ "path": "a.txt", "old_text": "one", "new_text": "two" });

        let call = loop_call(&f, "edit_file", args.clone());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.tool_name, "edit_file");
        assert_eq!(
            serde_json::to_value(record.change.as_ref().expect("a diff")).unwrap(),
            json!({ "tool": "edit", "path": "a.txt", "oldText": "one\n", "newText": "two\n" }),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n", "nothing while the prompt is open");
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Deny).await.unwrap();
        assert!(!call.await.unwrap().ok);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n", "a no changes nothing");

        let call = loop_call(&f, "edit_file", args);
        let record = f.prompt(BUNDLED_ORIGIN).await;
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        let out = call.await.unwrap();
        assert!(out.ok, "{out:?}");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two\n");

        // A command is a write too.
        let call = loop_call(&f, "run_command", json!({ "command": "echo hi" }));
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.tool_name, "run_command");
        call.abort();
        assert!(f.host.calls().is_empty(), "the origin's host ran none of it");
    }

    /// Moves the fixture's conversation to `mode`, as `set-mode` records it.
    fn set_mode(f: &Fixture, mode: &str) {
        let mut start = crate::runtime::conversations::load_start(f.ctx.as_ref(), BUNDLED_ORIGIN, CONV).expect("start");
        start.mode = mode.into();
        crate::runtime::conversations::save_start(f.ctx.as_ref(), BUNDLED_ORIGIN, CONV, &start).expect("start");
    }

    /// `acceptEdits`, as Claude Code's: the folder's file edits run unasked; a command is still
    /// asked, and so is a host's write — it is not a file edit. Read at every call: back in the
    /// default mode the next edit is asked again.
    #[tokio::test]
    async fn accept_edits_runs_the_file_edits_unasked_and_asks_the_rest() {
        let f = fixture(BUNDLED_ORIGIN, "acceptEdits");
        let (_dir, root) = with_work_folder(&f).await;
        let out = loop_call(&f, "edit_file", json!({ "path": "a.txt", "old_text": "one", "new_text": "two" })).await.unwrap();
        assert!(out.ok, "{out:?}");
        let out = loop_call(&f, "write_file", json!({ "path": "b.txt", "content": "new\n" })).await.unwrap();
        assert!(out.ok, "{out:?}");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "new\n");
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "no prompt for an edit");

        let call = loop_call(&f, "run_command", json!({ "command": "echo hi" }));
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.tool_name, "run_command");
        call.abort();
        let _ = call.await;
        let call = loop_call(&f, "add_item", json!({ "title": "x" }));
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.tool_name, "add_item");
        call.abort();
        let _ = call.await;
        assert!(f.host.calls().is_empty());

        // The alias is the same tier; `default` asks again at the very next call.
        set_mode(&f, "autoEdit");
        assert!(loop_call(&f, "write_file", json!({ "path": "c.txt", "content": "c" })).await.unwrap().ok);
        set_mode(&f, "default");
        let call = loop_call(&f, "edit_file", json!({ "path": "a.txt", "old_text": "two", "new_text": "three" }));
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.tool_name, "edit_file");
        call.abort();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two\n");
    }

    /// An edit-tier mode skips the prompt only with the level it needs: a page that does not hold
    /// [`Elevation::Approve`] for it is asked every time.
    #[tokio::test]
    async fn accept_edits_without_its_level_still_asks() {
        let conversation: ConversationId = CONV.parse().unwrap();
        let caller = ToolCaller { origin: SERVER, conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
        let spec = folder::specs().into_iter().find(|t| t.name.as_str() == "edit_file").unwrap();
        // A server's page in that mode, with nothing granted: `None`, below what the mode needs.
        let g = fixture(SERVER, "acceptEdits");
        assert!(!g.gate.unasked(&caller, &spec, true).await, "no grant, no skip");
        let generation = g.elevations.generation(SERVER, CONV);
        let grant = permissions::GrantKey::new(SERVER, None, "r", "기본 작업 폴더", "acceptEdits");
        assert!(g.elevations.grant(&grant, CONV, Elevation::Approve, generation));
        assert!(g.gate.unasked(&caller, &spec, true).await, "granted for the mode");
        assert!(!g.gate.unasked(&caller, &spec, false).await, "a host's tool of the same name is not a file edit");
        let command = folder::specs().into_iter().find(|t| t.name.as_str() == "run_command").unwrap();
        assert!(!g.gate.unasked(&caller, &command, true).await, "a command is never an edit");
    }

    /// Plan mode: the folder is read-only. The writes are not offered, a call to one is refused
    /// with a sentence the model can act on and changes nothing; reads run; the host's own write is
    /// asked as in any mode.
    #[tokio::test]
    async fn plan_mode_offers_and_runs_only_the_folder_reads() {
        let f = fixture(BUNDLED_ORIGIN, "plan");
        let (_dir, root) = with_work_folder(&f).await;
        assert_eq!(names(&f, CallPath::Loop).await, ["add_item", "list_items", "list_files", "search_files", "read_file"]);
        for (name, args) in [
            ("edit_file", json!({ "path": "a.txt", "old_text": "one", "new_text": "two" })),
            ("write_file", json!({ "path": "b.txt", "content": "x" })),
            ("run_command", json!({ "command": "touch c.txt" })),
        ] {
            let out = loop_call(&f, name, args).await.unwrap();
            assert!(!out.ok, "{name}");
            assert_eq!(out.text, "Plan mode: the work folder is read-only. Describe the change instead; the person can switch the mode.");
        }
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "refused, not asked");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert!(!root.join("b.txt").exists() && !root.join("c.txt").exists());
        assert!(loop_call(&f, "read_file", json!({ "path": "a.txt" })).await.unwrap().ok);

        let call = loop_call(&f, "add_item", json!({ "title": "x" }));
        assert_eq!(f.prompt(BUNDLED_ORIGIN).await.tool_name, "add_item", "the host's tools are unchanged");
        call.abort();
        let _ = call.await;

        // Out of plan mode, the writes are back at the next list.
        set_mode(&f, "default");
        assert!(names(&f, CallPath::Loop).await.iter().any(|n| n == "edit_file"));
    }

    /// `bypassPermissions` with the level for it (the app's own screens hold it): nothing is
    /// asked — the folder's edits and commands, and the host's writes.
    #[tokio::test]
    async fn bypass_runs_every_write_unasked() {
        let f = fixture(BUNDLED_ORIGIN, "bypassPermissions");
        let (_dir, root) = with_work_folder(&f).await;
        assert!(loop_call(&f, "edit_file", json!({ "path": "a.txt", "old_text": "one", "new_text": "two" })).await.unwrap().ok);
        let out = loop_call(&f, "run_command", json!({ "command": "echo hi" })).await.unwrap();
        assert!(out.ok && out.text.contains("hi"), "{out:?}");
        assert!(loop_call(&f, "add_item", json!({ "title": "x" })).await.unwrap().ok);
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two\n");
        assert_eq!(f.host.calls().len(), 1);
    }
}
