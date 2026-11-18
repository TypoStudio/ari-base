//! The inner messages of `desktop/protocol/README.md` §3 and §4, as Rust types (RLY-2-6).
//!
//! The envelope (`crypto::envelope`, `crypto::frame`) is the outside of a message and is already
//! typed. This file is the **inside** — the plaintext the AEAD protects — and it is the one place
//! where the protocol's 17 commands and 11 events become something the runtime can match on.
//!
//! Three rules, all taken straight from the contract:
//!
//! 1. **`#[serde(tag = "type")]` with the exact strings.** §3.2/§4.2 list them; a typo here would
//!    make a command silently unroutable rather than loudly wrong, so the strings live in one
//!    table (the `commands!`/`events!` invocations below) and the `type_name()` accessors are
//!    generated from that same table.
//! 2. **`deny_unknown_fields` on every command.** §1: "접두사는 필드마다 고정이다. 다른 접두사가
//!    오면 파싱 단계에서 거부한다." A command is an instruction this machine executes; a field the
//!    app does not understand is a field it cannot have checked, and accepting it would let a
//!    future (or forged) argument ride along unexamined. Events are the opposite case — §7 says a
//!    receiver ignores unknown fields so that adding an optional one does not bump the protocol
//!    version — so events are *not* denied.
//! 3. **The common fields are repeated in every variant rather than flattened.** `#[serde(flatten)]`
//!    and `deny_unknown_fields` cannot both apply to one struct (serde refuses to combine them),
//!    and rule 2 is the one that matters. The `commands!` macro writes the repetition so the source
//!    does not.
//!
//! `Option<T>` is what makes a field optional on the way in — serde's derive treats a missing
//! field as `None`. On the way out, a field the contract prints as an explicit `null`
//! (`expectedRevision`, `endedAtMs`, `truncatedBeforeSeq`) is serialised even when absent, and
//! everything else carries `skip_serializing_if`. That asymmetry is what makes every
//! `desktop/protocol/fixtures/*.json` round-trip byte-for-byte, which is the test at the bottom.

use serde::{Deserialize, Serialize};

/// §2.3 — the reserved `conversationId` for envelopes that belong to no conversation.
///
/// Re-stated here rather than imported from `transport::envelope` so that the protocol types do
/// not depend on a transport; the two constants are checked against each other in the tests.
pub const CONTROL_CONVERSATION_ID: &str = "-";

/// §3.0 — the fields every command carries, as a borrowed view.
///
/// Borrowed rather than owned because the caller already has the command and only wants to read
/// the routing values off it; cloning six fields per dispatch would be for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandCommon<'a> {
    pub command_id: &'a str,
    pub client_request_id: &'a str,
    pub conversation_id: &'a str,
    pub generation: u32,
    pub issued_at_ms: u64,
    pub expected_revision: Option<u32>,
}

/// §4.1 — the fields every event carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventCommon<'a> {
    pub conversation_id: &'a str,
    pub generation: u32,
    pub seq: u64,
    pub emitted_at_ms: u64,
}

/// `conversation.start`'s `kind`. §3.2 fixes the two values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationKind {
    Issue,
    Quick,
}

/// `permission.respond`'s `decision`, and `permission.decided`'s. §3.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Deny,
}

/// One choice offered by `permission.requested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub label: String,
}

/// `false` for a `native` flag, so it is left off the wire entirely (RLY-4-7).
///
/// The flag is an exception, not a property every prompt has: writing `"native": false` on the
/// overwhelming majority of prompts would change every recorded fixture to say nothing.
fn not_native(native: &bool) -> bool {
    !*native
}

/// Same idea as [`not_native`] for the truncation flags (RLY-5-66): trimming is the exception, so
/// `false` stays off the wire rather than appearing on every tool call that fitted.
fn is_false(flag: &bool) -> bool {
    !*flag
}

/// One entry of `conversation.snapshot.pendingPermissions[]` (RLY-3-11, D-8).
///
/// The same fields `permission.requested` carries, and for the reason that defect exists: a tab
/// that opens *after* the prompt was raised never sees that event, and `pendingPermissionIds` alone
/// is a list of ids with nothing to draw and nothing to echo back — so the browser showed no prompt
/// and the agent looked stopped for no reason. A snapshot is what a fresh tab reads, so the records
/// travel with it rather than only on the stream.
///
/// No new information class: every field here is already on `permission.requested`. The CLI's own
/// request id is **not** among them (§4.2) and stays in the app's table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermission {
    pub permission_id: String,
    pub turn_id: String,
    pub request_hash: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<PermissionOption>,
    pub expires_at_ms: u64,
    /// The prompt can only be answered at this computer (RLY-4-7). Same meaning and same default as
    /// `permission.requested`'s — a tab that reads the prompt from the snapshot rather than from the
    /// stream has to draw the same box.
    #[serde(default, skip_serializing_if = "not_native")]
    pub native: bool,
    /// Same as `permission.requested`'s: a tab that reads the prompt from the snapshot has to draw
    /// the same choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<serde_json::Value>,
}

/// One entry of `conversation.snapshot.turns[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSummary {
    pub turn_id: String,
    pub role: String,
    pub started_at_ms: u64,
    /// Explicit `null` while the turn is still running — see the module note on optionality.
    pub ended_at_ms: Option<u64>,
    /// Every text piece of the turn joined in order — what a browser that predates `parts` shows.
    pub text: String,
    /// The turn in the order the runner produced it: text pieces with the tool calls between them
    /// (IST-37). `text` alone glued the pieces into one paragraph and lost the calls, so a reloaded
    /// conversation looked nothing like the live one. Absent from an older app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<TurnPart>,
}

/// One entry of [`TurnSummary::parts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TurnPart {
    /// Consecutive deltas of the turn's own channel, up to the next tool call.
    Text { text: String },
    /// A `conversation.tool-call`, as it was recorded.
    ToolCall {
        tool_use_id: String,
        name: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "is_false")]
        input_truncated: bool,
        /// Whether the call's result reported success; absent while no result is recorded. The
        /// result's text is left out for the same reason `conversation.tool-result` is not
        /// relayed — and a snapshot is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
    },
}

/// A position in a conversation's whole transcript, across generations (IST-26).
///
/// `seq` restarts at 0 on every generation, so a point in the history is the pair (§4.3) — `seq`
/// alone would read an older generation's events as newer ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryCursor {
    pub generation: u32,
    pub seq: u64,
}

/// What a browser may say about a runner it wants registered (RLY-3-1).
///
/// **Not** `runtime::runners::Runner`. That struct is what this app will spawn — a resolved binary
/// path, an argument template, a stdin mode — and letting a page compose one is the arbitrary
/// local execution `runners::vet` exists to stop. What a page gets to say is *which* agent and,
/// when it insists on one this app does not ship, the exact command line it wants; the shell fills
/// in the rest from the preset table, and anything outside it goes to a dialog on this computer.
///
/// `apiKey` and secret `env` values travel **in** and never back out: they are written to the OS
/// credential store and the answer is the masked list item (§3.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunnerSpec {
    /// A preset type (`claude`, `ollama`, …) or `custom`. `type` is a Rust keyword.
    #[serde(rename = "type")]
    pub r#type: String,
    pub name: String,
    /// One model to offer — the original single-model form, kept for a browser that still sends it.
    ///
    /// The comment here used to say "the model editor is a separate call", and there has never been
    /// one: the editor saves through `runners.update` like everything else, so this field **was**
    /// the whole list. Ticking three models in it stored one (RLY-5-75). [`models`](Self::models)
    /// is the list; this is read only when that is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Every model this runner offers, in the order the picker should list them (RLY-5-75).
    ///
    /// Absent means "the browser did not say", and then [`model`](Self::model) is read instead. An
    /// **empty list is a decision** — the user cleared them all — and is stored as one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    /// HTTP runners. Its presence is also what marks this spec as an HTTP one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// CLI runners: the program to run. A preset type ignores anything but its own install.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// A full command line, argv-style, for a runner outside the presets. Always a
    /// [`NativeConfirmKind::RunnerExecCommand`](super::native::NativeConfirmKind) question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec_command: Option<Vec<String>>,
    /// Child-process environment. Credential-shaped keys are stored as secrets; anything else is
    /// a [`NativeConfirmKind::RunnerEnvVars`](super::native::NativeConfirmKind) question, and the
    /// keys that redirect execution are refused outright.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<std::collections::BTreeMap<String, String>>,
    /// An HTTP runner's credential. Written to the credential store; never echoed back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// IST-111 — the thinking effort a conversation on this runner starts at, unless the project
    /// names one. Absent or empty is the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// IST-111 — the permission mode a new conversation starts in when the browser names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
}

/// `settings.put`'s payload and `settings.get`'s answer (RLY-3-1, D8 — app-wide, not per server).
///
/// **`defaultCwd` is deliberately absent.** `runtime::sessions::SessionSettings` holds one, and it
/// is an absolute path: design §5 keeps those off the protocol in both directions, so the browser
/// is told `hasDefaultCwd` and the stored value is carried through a `put` untouched. A directory
/// is granted by the folder dialog on the target computer (`workspace.register-root`) and by
/// nothing a page can type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSettingsSpec {
    /// Minutes of inactivity before an idle session is ended. `0` is never.
    pub idle_timeout_min: u32,
    /// Whether a new session is given this app's own MCP server.
    pub connect_mcp: bool,
    /// Which registered runner the agent entry points reach for first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_runner_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Commands (§3)
// ---------------------------------------------------------------------------

/// Declares the command structs, the tagged enum over them, and the accessors, from one table.
///
/// The six §3.0 fields are written into every struct. That is the repetition rule 3 in the module
/// note describes; it is here rather than in the source so that adding a command cannot forget one.
macro_rules! commands {
    ($(
        $(#[$vattr:meta])*
        $variant:ident => $type_str:literal { $(
            $(#[$fattr:meta])*
            $field:ident : $ty:ty
        ),* $(,)? }
    ),* $(,)?) => {
        $(
            $(#[$vattr])*
            #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            pub struct $variant {
                pub command_id: String,
                pub client_request_id: String,
                pub conversation_id: String,
                pub generation: u32,
                pub issued_at_ms: u64,
                /// §3.3. Never skipped on the way out: `null` means "run unconditionally" and is a
                /// different statement from "the sender forgot to say".
                pub expected_revision: Option<u32>,
                $( $(#[$fattr])* pub $field: $ty, )*
            }
        )*

        /// Every inner command of §3.2, tagged by its `type` string.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "type")]
        pub enum InnerCommand {
            $( #[serde(rename = $type_str)] $variant($variant), )*
        }

        impl InnerCommand {
            /// The `type` string this command serialises as.
            pub fn type_name(&self) -> &'static str {
                match self { $( InnerCommand::$variant(_) => $type_str, )* }
            }

            /// The §3.0 fields, whichever variant this is.
            pub fn common(&self) -> CommandCommon<'_> {
                match self {
                    $( InnerCommand::$variant(c) => CommandCommon {
                        command_id: &c.command_id,
                        client_request_id: &c.client_request_id,
                        conversation_id: &c.conversation_id,
                        generation: c.generation,
                        issued_at_ms: c.issued_at_ms,
                        expected_revision: c.expected_revision,
                    }, )*
                }
            }

            /// Every `type` string this enum knows, in declaration order. For the fixture test and
            /// for `capabilities.get`.
            pub fn type_names() -> &'static [&'static str] {
                &[ $( $type_str, )* ]
            }
        }
    };
}

commands! {
    /// `null` `expectedRevision` is fixed by §3.2 — a new conversation has no revision to compare.
    ConversationStart => "conversation.start" {
        kind: ConversationKind,
        org_id: String,
        workspace_id: String,
        runner_id: String,
        model: String,
        mode: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    ConversationPrompt => "conversation.prompt" {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        attachment_ids: Option<Vec<String>>,
        /// RLY-3-6 — which browser tab asked, for the answers that belong to one screen.
        ///
        /// A quick chat's `navigate_to` moves the page that asked and no other (design §5), and
        /// the app cannot tell two tabs of the same browser apart on its own: they share a
        /// browser key, a session and a conversation. So the tab names itself, and the app puts
        /// the name back on `quick.navigate`. Optional because it is a hint, not a credential —
        /// nothing is authorised by it, and a command without one simply moves no screen.
        #[serde(skip_serializing_if = "Option::is_none")]
        browser_tab_id: Option<String>,
    },
    ConversationInterrupt => "conversation.interrupt" {
        turn_id: String,
        reason: String,
    },
    ConversationStop => "conversation.stop" {
        reason: String,
    },
    ConversationResume => "conversation.resume" {
        runner_id: String,
        resume_from_event_seq: u64,
    },
    ConversationSetModel => "conversation.set-model" {
        model: String,
    },
    ConversationSetMode => "conversation.set-mode" {
        mode: String,
    },
    /// IST-111 — the thinking effort for the conversation's next turns. Empty is the runner's own
    /// default. Which values mean anything depends on the runner (claude `--effort`, codex
    /// `turn/start.effort`); the app passes the value through rather than keeping a second list.
    ConversationSetEffort => "conversation.set-effort" {
        effort: String,
    },
    /// RLY-3-11 — forgets a conversation: the row, its events, its open prompts and the session
    /// transcript on disk.
    ///
    /// **No field.** The conversation it removes is the envelope's own `conversationId` (§3.0), so
    /// it goes through exactly the ownership check every other `conversation.*` command gets
    /// (`ScopeCheck::owns_conversation`) rather than naming a target the check would have to be
    /// repeated for. `expectedRevision` is `null`: there is no later state for a revision to
    /// protect, and refusing a delete because another tab typed something is the wrong answer.
    ConversationRemove => "conversation.remove" {},
    /// RLY-4-5 — whether this conversation's records may be copied to its deployment server.
    ///
    /// The decision is a command to the *app* rather than a call the browser makes, because the
    /// plaintext only exists here: turning sharing on means the app seals its snapshot and backlog
    /// with the conversation's record key and uploads them, and turning it off means the app stops
    /// uploading **and then** asks the server to delete its copy. A browser doing either half would
    /// be reporting a delivery as an outcome (design §8) and could not order the two.
    ///
    /// `expectedRevision` is `null` by rule (§3.2): 공유 여부 is not part of the conversation's
    /// content, so there is no next state for a revision to protect, and refusing to un-share because
    /// another tab typed something is the wrong answer.
    ConversationShare => "conversation.share" {
        enabled: bool,
    },
    /// §3.3 — the one command whose `expectedRevision` is `null` by rule: races are settled by
    /// "first response wins", not by the revision.
    PermissionRespond => "permission.respond" {
        permission_id: String,
        turn_id: String,
        request_hash: String,
        decision: Decision,
        option_id: String,
        /// The picks for a prompt that carried `questions`, question text → chosen label. Written
        /// into the tool's input as `answers`, which is how `AskUserQuestion` hands them to the
        /// model. Absent for every other prompt, so the older shape is unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<serde_json::Value>,
    },
    /// §3.2 lists "작업별 인자" without fixing them. `deny_unknown_fields` means they cannot be an
    /// open bag, so every one of them is named here (RLY-3-4).
    ///
    /// The directory is `workspaceId` and nothing else — there is no `cwd` field, so a browser
    /// cannot name a place to run in; [`sandbox::root_for`](super::sandbox::root_for) turns the id
    /// into the checkout on this disk (design §5).
    ///
    /// A follow-up turn carries `previousSessionId`, not a transcript: the runner resumes its own
    /// session, so the conversation does not have to travel back to the machine that holds it.
    JobDispatch => "job.dispatch" {
        job_id: String,
        job_kind: String,
        workspace_id: String,
        runner_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        task_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        previous_session_id: Option<String>,
    },
    JobCancel => "job.cancel" {
        job_id: String,
        reason: String,
    },
    /// RLY-3-2. No arguments: the list is "this server's workspaces", and the server is the one
    /// the session is bound to (D8) rather than anything the command could name.
    WorkspaceList => "workspace.list" {},
    /// A field left out is left **unchanged**, not cleared — a browser that sends two of the three
    /// must not silently wipe the third.
    WorkspaceSetDefaults => "workspace.set-defaults" {
        workspace_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        default_runner_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        default_model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        extra_prompt: Option<String>,
        /// IST-111 — the thinking effort conversations here start at. Same rule as the others:
        /// absent keeps, empty clears.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_effort: Option<String>,
    },
    /// Deliberately **has no path field.** The directory comes from the folder dialog on the
    /// target computer and from nowhere else (design §8, trust model "접근할 경로"); a command that
    /// could carry one would be a remote way to satisfy a native confirmation.
    /// RLY-5-53 — addressed by id, or by prefix for a mapping that has no workspace yet.
    ///
    /// Still no path argument: the folder dialog on the target computer remains the only input, so
    /// naming a prefix grants nothing a browser did not already have (it can list and name prefixes
    /// through `workspace.list`). What it adds is the first registration — a new mapping had no
    /// `workspaceId` to send, so the only screen that could create one was on the target computer,
    /// and that screen was never built.
    WorkspaceRegisterRoot => "workspace.register-root" {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_prefix: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org_id: Option<String>,
    },
    /// IST-6 — a working folder for a quick chat that is not a registered project's checkout.
    ///
    /// No arguments, and no path in the answer either: the folder dialog on the target computer is
    /// the only input, and what comes back is a `fld_` id to name in `conversation.start`'s
    /// `workspaceId` (plus the folder's name for this computer's own browser). The id lives in the
    /// app's memory, so a restart asks for the folder again.
    WorkspacePickFolder => "workspace.pick-folder" {},
    WorkspaceRemove => "workspace.remove" {
        workspace_id: String,
    },
    /// RLY-3-11 — the conversations the CLI itself already has on disk for one workspace, so a
    /// session can be resumed into one instead of started from nothing.
    ///
    /// The desktop original took a **`cwd` string and checked nothing** (`sessions::cli_sessions_dir`
    /// only encodes it into `~/.claude/projects/<encoded>`), which meant the titles and first
    /// messages of any directory's CLI history could be read by whoever asked. Design §3 allows
    /// "승인된 작업 범위의 CLI 기록만", so the argument here is a `wks_` id and the directory comes
    /// from [`sandbox::root_for`](super::sandbox::root_for) — the check the original did not have.
    WorkspaceCliSessions => "workspace.cli-sessions" {
        workspace_id: String,
        /// How many of the most recent to answer with. The app caps it whatever is asked for.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// RLY-3-3. `issueCode` rather than a repository path: the branches of one issue are what the
    /// screen asks about, and design §5 leaves the browser nothing else to name them by.
    WorkspaceGitStatus => "workspace.git-status" {
        workspace_id: String,
        issue_code: String,
        /// Refresh remote-tracking refs first. The one thing in this group that touches a network.
        #[serde(skip_serializing_if = "Option::is_none")]
        fetch: Option<bool>,
    },
    WorkspaceGitDiff => "workspace.git-diff" {
        workspace_id: String,
        /// Repository-relative. An absolute path or a `..` is refused before git is invoked
        /// (`gitroutes::check_path` → `filediff::resolve_within`).
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        staged: Option<bool>,
        /// `ref` is a Rust keyword; the wire name is what the contract says.
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
        /// A ceiling the caller may lower, never raise: `gitroutes::MAX_DIFF_BYTES` is the app's
        /// own limit on what it will seal into one envelope.
        #[serde(skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },
    /// RLY-3-3. One workspace, many issue codes — the issue list asks for a screenful at a time,
    /// and a command per row would walk every repository per row.
    WorkspaceGitStages => "workspace.git-stages" {
        workspace_id: String,
        issue_codes: Vec<String>,
        /// IST-115-4. Branches whose history counts as released, replacing the app's own rule
        /// (`release/*`, else `main`/`master`). An entry is a branch name, or a prefix ending in
        /// `/*`; `gitstatus::ReleaseBranch` is the matching. Absent, empty or all blank keeps the
        /// app's rule.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release_branches: Option<Vec<String>>,
    },
    /// RLY-3-3. The changed-file tree behind one issue's branches.
    WorkspaceGitChanges => "workspace.git-changes" {
        workspace_id: String,
        issue_code: String,
    },
    /// RLY-3-3. One file's unified diff.
    ///
    /// `repo` and `branch` are the **handles** `workspace.git-changes` answered with — a directory
    /// name inside the workspace, and a branch name. Neither is a path, and `repo` is checked
    /// against the workspace root before it becomes one. `side` picks which of the three pictures
    /// is wanted, replacing the desktop command's worktree path.
    WorkspaceGitFileDiff => "workspace.git-file-diff" {
        workspace_id: String,
        issue_code: String,
        path: String,
        /// `committed` · `worktree` · `commit`. An unknown value is refused, not defaulted.
        side: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Required when `side` is `commit`, meaningless otherwise.
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// RLY-3-3. The files one commit touched — how already-merged work is reached.
    WorkspaceGitCommitFiles => "workspace.git-commit-files" {
        workspace_id: String,
        sha: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// IST-33. The repository's commit graph — commits with their parents and refs, plus the
    /// worktree list — for the Git graph popup. Paged, because an answer is one sealed envelope.
    WorkspaceGitLog => "workspace.git-log" {
        workspace_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// A ceiling the caller may lower, never raise past `gitroutes::MAX_LOG_LIMIT`.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// Commits to skip from the newest — how the next page is asked for.
        #[serde(skip_serializing_if = "Option::is_none")]
        skip: Option<u32>,
    },
    /// RLY-3-5. One chunk of one file, and the whole file's `sha256` on every chunk so the last
    /// one can be verified without the sender getting a second chance to name the digest.
    ///
    /// The envelope's `conversationId` is the owner — attachments are quota'd per conversation,
    /// and the control conversation (`"-"`) is the composer's bucket for a file attached before a
    /// conversation exists. `data` is this chunk's bytes, base64url, and is the one field the
    /// README's row did not spell out: §3.2 fixes the metadata, and bytes have to ride *somewhere*
    /// for a transport whose only route is a sealed JSON frame.
    AttachmentPut => "attachment.put" {
        attachment_id: String,
        filename: String,
        mime_type: String,
        byte_length: u64,
        sha256: String,
        chunk_index: u32,
        chunk_count: u32,
        data: String,
    },
    /// What the envelope's conversation has, masked: no path, no digest, no bytes (design §5).
    AttachmentList => "attachment.list" {},
    /// A text excerpt or a small image, by id. There is deliberately **no path argument** — the
    /// desktop original read whatever path it was handed and leaned on `picked::was_picked_file`
    /// to keep that honest; here the id itself is the whitelist, since only an upload or a native
    /// pick can mint one.
    AttachmentPreview => "attachment.preview" {
        attachment_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },
    AttachmentRemove => "attachment.remove" {
        attachment_id: String,
    },
    /// A file that is already **on the agent computer**. Design §3: "허용된 프로젝트 안에서
    /// 별도로 선택" — the native picker is the only input, and what it returns is still checked
    /// against the registered roots before a byte is copied. No path in, no path out.
    AttachmentPick => "attachment.pick" {},
    /// RLY-4-6. A file a **remote** browser sealed and uploaded to the object store itself.
    ///
    /// The relayed counterpart of `attachment.put`, and deliberately not the same command. Over the
    /// loopback the bytes ride in the frame (`data`, base64url, 256 KiB at a time); over the relay
    /// they would be megabytes through a command queue that caps an envelope at 256 KiB, so they go
    /// to S3 instead — sealed with the conversation's **record key**, chunk by chunk, with the name
    /// and the media type inside the sealed manifest that is chunk 0. What reaches this command is
    /// therefore only the shape of what is waiting: how many chunks, how many ciphertext bytes, and
    /// the digest of the ciphertext.
    ///
    /// **Nothing here is trusted.** The app presigns a GET for the same id, downloads, checks the
    /// digest, opens every chunk under the record key, and then re-runs every RLY-3-5 check against
    /// the plaintext — the 10/25 MiB/100 MiB ceilings, the media type, the declared size, the final
    /// digest — before a byte reaches the store. Design §7.1: 크기·형식·경로 검사는 복호화하는
    /// 앱에서 다시 수행한다. A failure answers `attachment_limit` or
    /// `attachment_checksum_mismatch` and **deletes the object**, so a refused upload does not go
    /// on costing the owner's quota.
    AttachmentPutRemote => "attachment.put-remote" {
        attachment_id: String,
        /// Including chunk 0, the sealed manifest. At least 2 for a file with any bytes in it.
        chunk_count: u32,
        /// Ciphertext bytes of the whole object, as the browser uploaded it. Compared with what is
        /// actually downloaded, so a short object is caught before it is opened.
        size_bytes: u64,
        /// base64url, no padding, of SHA-256 over the **ciphertext** object. The browser computes it
        /// over what it uploads and the app over what it downloads; the relay is between the two.
        sha256_of_ciphertext: String,
    },
    CapabilitiesGet => "capabilities.get" {},
    /// RLY-5-6. This server's diagnostics, as numbers: the p50/p95 of 명령→첫 이벤트, the poll
    /// rate, the outbox backlog and the reconnection counts (design §9).
    ///
    /// A **control** command (`conversationId: "-"`, §2.3) — it is about the connection, not about
    /// any conversation — and a read with no arguments. The answer is
    /// [`metrics::Snapshot`](crate::metrics::Snapshot) for the deployment the command arrived on
    /// and for no other: every field is a `u64`, there is no id in it, and there is nothing in the
    /// registry that could put one there. That is what lets a status chip show it and a user paste
    /// it into a bug report without a second thought about what else came along.
    MetricsGet => "metrics.get" {},
    // RLY-3-7. Approval state of personal triggers on this machine; a read with no arguments.
    TriggerList => "trigger.list" {},
    // IST-28. "List this server's queue now" — sent by a browser on this computer right after its
    // user changed an issue. No arguments; answers `{ accepted }`.
    TriggerPollNow => "trigger.poll-now" {},
    RunnersList => "runners.list" {
        #[serde(skip_serializing_if = "Option::is_none")]
        include_unavailable: Option<bool>,
    },
    TemplatesGet => "templates.get" {
        template_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fallback_to_default: Option<bool>,
    },
    TemplatesPut => "templates.put" {
        template_id: String,
        scope: String,
        body: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// RLY-3-9. Collects the text a `sitk://draft` link left in the app
    /// (`auth::deeplink`). A read, once: the draft is deleted as it is handed over, so two tabs
    /// racing for the same id means one of them gets it and the other is told it is gone.
    ///
    /// The command is what keeps the draft off the URL — only a browser this machine already
    /// approved for this deployment holds a session, so only it can ask.
    DraftTake => "draft.take" {
        draft_id: String,
    },
    // ---- RLY-3-1: 러너·설정·템플릿 ----
    /// What agent CLIs and local model servers this computer has. A **read of this machine**, so
    /// it is `direct` rather than native — but a masked one: the answer says a candidate exists
    /// and what version it reports, never where its binary lives (design §5).
    RunnersProbe => "runners.probe" {},
    /// Registers a runner. `direct` to *call*; whether it is stored is decided by
    /// [`runners::vet`](super::runners::vet) and, when that says so, by a dialog on this computer
    /// (§3.4's runtime elevation). No dialog possible → `native_confirm_required`; refused →
    /// `native_denied`; a credential store that will not take the secret → `secret_store_unavailable`.
    RunnersAdd => "runners.add" {
        runner: RunnerSpec,
    },
    /// The same question as `runners.add`: an approved runner can be edited into any other command
    /// line, so the vetting and the dialog are not skipped because the id already exists.
    RunnersUpdate => "runners.update" {
        runner_id: String,
        runner: RunnerSpec,
    },
    /// Direct, with no confirmation — the desktop original has no delete dialog either
    /// (`docs/relay-command-map.md`, 러너). The runner's secrets go with it.
    RunnersRemove => "runners.remove" {
        runner_id: String,
    },
    /// Runs the runner's own liveness check. `{ ok, message }`, masked: no path, no key, no
    /// environment value ever reaches the message.
    RunnersTest => "runners.test" {
        runner_id: String,
    },
    /// What models this runner can be asked for (RLY-5-74).
    ///
    /// An HTTP runner's list comes from its endpoint and `runners.probe` already carries it. A CLI
    /// runner has no such route in general — but codex does: `codex app-server` answers
    /// `model/list` with the catalogue for the account it is logged in as. So this runs the
    /// runner's own binary, asks it, and answers `{ models: […] }`; a runner with nothing to ask
    /// answers an empty list rather than an error, because "this one cannot say" is not a failure.
    RunnersModels => "runners.models" {
        runner_id: String,
    },
    /// One question to a runner, one answer back (RLY-5-106).
    ///
    /// For work that is a single model call rather than a conversation — tidying an issue draft
    /// before it is filed. Nothing is recorded as a conversation or a job, so nothing appears in
    /// 에이전트 관리 for it. `attachmentIds` name files already uploaded to the control
    /// conversation's bucket; the runner reads them from its own working directory. Answers
    /// `{ text }`, or a rejection carrying the runner's own last words when it answered nothing.
    RunnersAsk => "runners.ask" {
        runner_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        prompt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        attachment_ids: Option<Vec<String>>,
        /// `low` | `medium` | `high` (RLY-5-112). How hard the runner should think; anything else is
        /// ignored and the runner keeps its own default.
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// App-wide session defaults (D8: 앱 공용, not 배포 서버별).
    SettingsGet => "settings.get" {},
    SettingsPut => "settings.put" {
        session: SessionSettingsSpec,
    },
    /// RLY-5-122 — the default working folder, which `settings.put` cannot carry (design §5).
    ///
    /// Same rule as `workspace.register-root`: no path argument. The folder dialog on the target
    /// computer is the only input, so asking grants nothing; `clear` goes back to the app's own
    /// scratch directory and needs no dialog. Answered like `settings.get`, the path itself only
    /// for this computer's own browser.
    SettingsPickDefaultCwd => "settings.pick-default-cwd" {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Which prompt templates exist and which of them this server has edited. The bodies come from
    /// `templates.get`; this is the index, so a settings screen can draw the list in one call.
    TemplatesList => "templates.list" {},
    // ---- RLY-3-4: 작업 명령·브랜치·파일 변경 제안 ----
    /// One of the project's **own** commands, named rather than written.
    ///
    /// `command` is not a shell line and is never handed to a shell. It is checked against
    /// [`tasks::ALWAYS_ALLOWED`](super::tasks) ∪ the workspace's `package.json` scripts, and
    /// against `has_shell_metachars`, **before anything spawns**; anything else is
    /// `task_not_allowed`. That is design §3's "브라우저 요청을 범용 셸 실행으로 변환하지
    /// 않는다" expressed as a schema: there is no field in which an arbitrary program could
    /// arrive, because the only field is compared against a list the user wrote.
    WorkspaceRunTask => "workspace.run-task" {
        workspace_id: String,
        command: String,
    },
    /// Creates a branch, and only that. No checkout, no commit, no push — see
    /// [`gitwrite`](super::gitwrite): adding a ref cannot lose work, and everything past it can.
    /// A name git would read as an option or as a ref expression is `branch_name_invalid`.
    WorkspaceCreateBranch => "workspace.create-branch" {
        workspace_id: String,
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Diffs proposed content against what is on disk and **writes nothing**.
    ///
    /// There is deliberately no `workspace.apply-file-change` in v1. 설계서 §3 keeps 제안과 적용의
    /// 구분, and applying is the larger decision: it stays on the desktop/native path until a
    /// ticket gives it its own approval step. `path` is workspace-relative — absolute or `..` is
    /// `path_outside_workspace`, checked before the filesystem is touched.
    WorkspaceProposeFileChange => "workspace.propose-file-change" {
        workspace_id: String,
        path: String,
        content: String,
    },
    /// This server's jobs, newest first. Masked: `workspaceId` stands in for the directory, and the
    /// log files' paths are not in the answer at all (design §5).
    JobList => "job.list" {},
    JobGet => "job.get" {
        job_id: String,
    },
    /// A job's captured output. The path comes from the job record, never from the command
    /// (`docs/relay-command-map.md`, 작업), and the tail is capped whatever is asked for.
    JobLog => "job.log" {
        job_id: String,
        /// `stdout` | `stderr`.
        stream: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tail_bytes: Option<u64>,
    },
    // ---- RLY-3-6: 빠른대화 조정기 ----
    /// Decides a held write of a quick chat (`quick.proposal`).
    ///
    /// The app applies it with **its own** login, so the browser is deciding rather than acting —
    /// which is why there is no run id, no token and no payload here: everything that will be
    /// applied was already shown in the proposal the app is holding.
    ///
    /// `expectedRevision` is `null` for the reason `permission.respond`'s is (§3.3): two tabs
    /// answering at once are settled by "first decision wins", not by the revision, and bumping it
    /// would make the other tab's *unrelated* prompt fail for the wrong reason.
    QuickApprove => "quick.approve" {
        proposal_id: String,
        decision: Decision,
        /// RLY-5-2. The tab that pressed the button, echoed back on `quick.decided` so the other
        /// tabs can tell "somebody else decided this" from their own answer landing. Optional and
        /// authorising nothing, for the reason `conversation.prompt.browserTabId` is (§3.2).
        #[serde(skip_serializing_if = "Option::is_none")]
        browser_tab_id: Option<String>,
    },
    /// Carries out an approved `start_issue_work` — the one approved change that finishes on this
    /// computer rather than on the server.
    ///
    /// Separate from `quick.approve` because it is the launch, and because the `commandId` is what
    /// makes it happen once: two tabs watching the same approval and sending the same command id
    /// dispatch one job (design §5, "동일한 명령 ID로 한 번만").
    QuickStartIssueWork => "quick.start-issue-work" {
        proposal_id: String,
        /// RLY-5-2. As on `quick.approve`: the launcher's own name, echoed on the `quick.decided`
        /// that carries the `jobId`.
        #[serde(skip_serializing_if = "Option::is_none")]
        browser_tab_id: Option<String>,
    },
    // ---- RLY-4-4: 기록 키 수신자 등록 ----
    /// Hands the app the long-term ECDH key this browser wants its **record keys** wrapped to, with
    /// the browser's own signature over it.
    ///
    /// A control command (`conversationId: "-"`, §2.3): it is about the browser, not about any one
    /// conversation, and the keys it unlocks are per conversation.
    ///
    /// **Why this travels on the loopback rather than through the relay.** The app will not wrap a
    /// record key to a public key it has not verified, so this claim has to reach it somehow — and
    /// design §7.2 says a key the deployment server offered is not a key to trust ("서버가 보내 준
    /// 공개 키만으로 새 상대를 자동 신뢰하거나 키 변경을 자동 수락하지 않는다"). Routing the key that
    /// decides who may read records through the party the encryption guards against would be
    /// defensible only by the signature; the loopback is the path §7.2 already calls the trusted one
    /// ("최초 연결 승인은 대상 앱 또는 이미 신뢰한 별도 경로를 통해 수행한다").
    ///
    /// The signature is the whole payload. `browserKeyId` is **not** a field: the transport already
    /// knows which approved key signed this frame (`CommandMeta.browser_key_id`), and a claim that
    /// named its own subject would let one approved browser register a key for another.
    BrowserRegisterAgreement => "browser.register-agreement" {
        /// The browser's long-term record agreement public key, as a P-256 JWK.
        agree_public_jwk: crate::crypto::keys::PublicJwk,
        /// base64url of the 64-byte `r ‖ s` the browser's **identity** key made over
        /// `"SITKRELAY-RECAGREE-v1" ‖ lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(agreePub SEC1)`.
        claim: String,
    },
}

impl InnerCommand {
    /// True for the two commands design §8 puts ahead of the queue: "턴 중단·세션 종료는 대기
    /// 메시지보다 우선한다".
    pub fn preempts_queue(&self) -> bool {
        matches!(
            self,
            InnerCommand::ConversationInterrupt(_) | InnerCommand::ConversationStop(_)
        )
    }

    /// True for the six `attachment.*` commands (RLY-3-5, plus RLY-4-6's `attachment.put-remote`).
    ///
    /// They carry a `conversationId` — that is what a file belongs to and what its quota is
    /// counted against — but they are **not turns**, and `CommandCore` must not put them on the
    /// conversation's lane: uploading a screenshot while the agent is mid-answer would otherwise
    /// block until the answer finished, and the chip in the composer would sit at 0% for a minute
    /// with nothing wrong. Same standing as a control command, without giving up the ownership
    /// check that the conversation id buys.
    pub fn is_attachment(&self) -> bool {
        matches!(
            self,
            InnerCommand::AttachmentPut(_)
                | InnerCommand::AttachmentPutRemote(_)
                | InnerCommand::AttachmentList(_)
                | InnerCommand::AttachmentPreview(_)
                | InnerCommand::AttachmentRemove(_)
                | InnerCommand::AttachmentPick(_)
        )
    }

    /// True when this command belongs to a conversation rather than to the control envelope (§2.3).
    ///
    /// Read off the `conversationId` rather than off the variant, because that is the value the
    /// signature covers and the transport already cross-checked against the envelope.
    pub fn is_conversation_scoped(&self) -> bool {
        self.common().conversation_id != CONTROL_CONVERSATION_ID
    }
}

// ---------------------------------------------------------------------------
// Events (§4)
// ---------------------------------------------------------------------------

/// The event half of [`commands!`].
///
/// No `deny_unknown_fields`: §7 — "안쪽 메시지에 선택 필드를 더하는 것은 버전을 올리지 않는다.
/// 수신자는 모르는 필드를 무시한다." An app that refused an event carrying a field a newer browser
/// added would break on an upgrade it was told to tolerate.
macro_rules! events {
    ($(
        $(#[$vattr:meta])*
        $variant:ident => $type_str:literal { $(
            $(#[$fattr:meta])*
            $field:ident : $ty:ty
        ),* $(,)? }
    ),* $(,)?) => {
        $(
            $(#[$vattr])*
            #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
            #[serde(rename_all = "camelCase")]
            pub struct $variant {
                pub conversation_id: String,
                pub generation: u32,
                /// §4.3 — per `(deploymentId, conversationId, generation)`, from 0, no gaps.
                pub seq: u64,
                pub emitted_at_ms: u64,
                $( $(#[$fattr])* pub $field: $ty, )*
            }
        )*

        /// Every inner event of §4.2, tagged by its `type` string.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "type")]
        pub enum InnerEvent {
            $( #[serde(rename = $type_str)] $variant($variant), )*
        }

        impl InnerEvent {
            pub fn type_name(&self) -> &'static str {
                match self { $( InnerEvent::$variant(_) => $type_str, )* }
            }

            pub fn common(&self) -> EventCommon<'_> {
                match self {
                    $( InnerEvent::$variant(e) => EventCommon {
                        conversation_id: &e.conversation_id,
                        generation: e.generation,
                        seq: e.seq,
                        emitted_at_ms: e.emitted_at_ms,
                    }, )*
                }
            }

            /// Stamps the sequence number and generation the event log assigned.
            ///
            /// An event is built before it is stored, and `seq` is only known once the row is
            /// written — see `outbox::EventLog::record`, which is the only caller.
            pub fn stamp(&mut self, generation: u32, seq: u64, emitted_at_ms: u64) {
                match self {
                    $( InnerEvent::$variant(e) => {
                        e.generation = generation;
                        e.seq = seq;
                        e.emitted_at_ms = emitted_at_ms;
                    }, )*
                }
            }

            pub fn type_names() -> &'static [&'static str] {
                &[ $( $type_str, )* ]
            }
        }
    };
}

events! {
    ConversationSnapshot => "conversation.snapshot" {
        revision: u32,
        state: String,
        kind: String,
        org_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue_code: Option<String>,
        workspace_id: String,
        runner_id: String,
        model: String,
        mode: String,
        /// IST-111 — the effort picked with `conversation.set-effort`. Absent until one is picked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        turns: Vec<TurnSummary>,
        pending_permission_ids: Vec<String>,
        /// The same prompts as `pendingPermissionIds`, with everything needed to draw one and to
        /// answer it (RLY-3-11, D-8). Kept alongside the id list rather than replacing it: a
        /// browser built against the older shape reads the ids and ignores this (§7).
        pending_permissions: Vec<PendingPermission>,
        /// Explicit `null`: §4.3 uses it to mark a retention-trimmed prefix, and "no gap" has to be
        /// stated rather than inferred from a missing key.
        truncated_before_seq: Option<u64>,
        /// The first event `turns` was built from, when older events exist before it (IST-26).
        /// `GET /v1/conversations/:id/history?generation=&seq=` reads the page before this point.
        /// Absent when `turns` reaches back to the start — and from an app that predates the route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history_before: Option<HistoryCursor>,
    },
    ConversationDelta => "conversation.delta" {
        turn_id: String,
        channel: String,
        text_delta: String,
    },
    /// One tool the runner called, with the arguments it called it with (RLY-5-66).
    ///
    /// The `tool` channel of [`ConversationDelta`] carried a display string — `이름 · 인자` — built
    /// from the arguments and then throwing them away, so the browser had a row it could not
    /// expand and no way to tell a finished call from a running one. This carries the call itself.
    ///
    /// `input` is trimmed by the app: a `Bash` heredoc or a whole file can arrive here, and an
    /// event is not the place for it. `inputTruncated` says so rather than leaving the reader to
    /// wonder whether the arguments really ended there.
    ConversationToolCall => "conversation.tool-call" {
        turn_id: String,
        /// The runner's own id for this call. [`ConversationToolResult`] quotes it, which is how a
        /// result finds the row it belongs to.
        tool_use_id: String,
        name: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "is_false")]
        input_truncated: bool,
    },
    /// What that call answered (RLY-5-66).
    ///
    /// **Not delivered over the relay.** Tool output is file contents and command output; §7.1
    /// counts it as end-to-end encrypted content, so carrying it would be *permitted* — but it is
    /// also the bulkiest thing a turn produces and a browser on another computer has no use for it
    /// that is worth the upload. `share::record_event` drops this one kind, so the loopback sees
    /// results and the relayed road sees the calls without them.
    ConversationToolResult => "conversation.tool-result" {
        turn_id: String,
        tool_use_id: String,
        ok: bool,
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    TurnStarted => "turn.started" {
        turn_id: String,
        command_id: String,
        role: String,
        revision: u32,
    },
    TurnEnded => "turn.ended" {
        turn_id: String,
        command_id: String,
        /// `completed` | `interrupted` | `failed` | `unknown` (§4.2).
        outcome: String,
        revision: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<serde_json::Value>,
    },
    /// RLY-5-3, design §8 — the app died between starting the CLI and recording the turn's end, so
    /// whether the outside world changed cannot be established.
    ///
    /// Deliberately **not** a `turn.ended { outcome: "unknown" }`. An `outcome` is a statement about
    /// what the turn did; this event's whole content is that no such statement can be made, and the
    /// browser's answer to it is a person deciding rather than a retry. Recording it as an end would
    /// also close the turn for a reader that only watches `turn.started`/`turn.ended` pairs, which is
    /// the opposite of "중단·확인 불가".
    ///
    /// Never followed by an automatic re-run: §8 forbids re-sending the prompt and forbids handing
    /// the conversation to another device.
    TurnUnverified => "turn.unverified" {
        turn_id: String,
        /// Why it cannot be verified. `app_restart` is the only value this app emits.
        reason: String,
        /// `true` when the CLI still has a session of its own for this conversation, so the browser
        /// can offer a **manual** resume. Absent when there was nothing to compare against — a
        /// missing field and `false` mean the same thing to a reader (§7).
        #[serde(skip_serializing_if = "Option::is_none")]
        native_session_found: Option<bool>,
    },
    PermissionRequested => "permission.requested" {
        permission_id: String,
        turn_id: String,
        request_hash: String,
        tool_name: String,
        summary: String,
        options: Vec<PermissionOption>,
        expires_at_ms: u64,
        /// The answer has to be given at the target computer (RLY-4-7, design §8 last line:
        /// "대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지 않는다").
        ///
        /// Optional and absent when false, so a browser built against the older shape reads the
        /// prompt exactly as before and no recorded fixture changes. A browser that *does* read it
        /// draws the prompt with no approve button: the decision belongs to the machine's own
        /// dialog, and a remote approval would be the bypass that sentence forbids.
        #[serde(default, skip_serializing_if = "not_native")]
        native: bool,
        /// `AskUserQuestion`'s `questions`, as the CLI sent them. Without them the browser can only
        /// draw 허용/거부 over a prompt whose whole point is its choices. Absent for every other
        /// prompt, so a browser built against the older shape reads it exactly as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        questions: Option<serde_json::Value>,
    },
    PermissionDecided => "permission.decided" {
        permission_id: String,
        turn_id: String,
        decision: Decision,
        option_id: String,
        decided_by: String,
        command_id: String,
    },
    JobProgress => "job.progress" {
        job_id: String,
        job_kind: String,
        state: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        percent: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        log_delta: Option<String>,
    },
    /// §4.2 — "수락이지 실행 완료가 아니다".
    CommandAccepted => "command.accepted" {
        command_id: String,
        client_request_id: String,
        revision: u32,
        duplicate: bool,
    },
    CommandRejected => "command.rejected" {
        command_id: String,
        client_request_id: String,
        code: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        current_revision: Option<u32>,
        retryable: bool,
    },
    CommandCompleted => "command.completed" {
        command_id: String,
        client_request_id: String,
        outcome: String,
        revision: u32,
        result: serde_json::Value,
    },
    RuntimeErrorEvent => "runtime.error" {
        code: String,
        message: String,
        fatal: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        command_id: Option<String>,
    },
    // ---- RLY-3-6: 빠른대화 조정기 ----
    /// A write the model asked for, executed by the server as a preview and held for a decision.
    ///
    /// `payload` is the server's own preview of the change — tracker data, which is what the
    /// approval box has to show. It is never a local path and never a credential: the loop's
    /// summaries are built from tool names and counts (`quickchat::describe_result`).
    QuickProposal => "quick.proposal" {
        proposal_id: String,
        /// The tool that would run — `create_issue`, `start_issue_work`, …
        kind: String,
        summary: String,
        payload: serde_json::Value,
    },
    /// Where the screen that asked should go.
    ///
    /// `targetTabId` is the `browserTabId` of the `conversation.prompt` that produced it, and a
    /// tab that does not recognise it ignores the event. Design §5: "`navigate_to` 결과는 요청한
    /// 화면에만" — one question must not move every open tab.
    QuickNavigate => "quick.navigate" {
        target_tab_id: String,
        /// The **route name** the tracker's `navigate_to` answered with, not a URL.
        route: String,
        /// The arguments that route needs, as the same tool answered them. Optional and carried
        /// rather than dropped: `issue-detail` without its code is not a screen, so an event with
        /// only a name would be a move the browser cannot make. §7 lets an event grow optional
        /// fields, which is why these are not a second event type.
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        params: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        filters: Option<serde_json::Value>,
    },
    /// One tool call of a quick chat, settled.
    ///
    /// A summary, not a result: the answer's body belongs in the conversation, and this event is
    /// read by every tab of every browser approved for this server.
    QuickToolResult => "quick.tool-result" {
        tool_call_id: String,
        ok: bool,
        summary: String,
    },
    // ---- RLY-5-2: 다중 탭 ----
    /// A held write of a quick chat, settled — announced to **every** tab.
    ///
    /// `quick.approve` answers the tab that sent it and nothing else, so a second tab kept showing
    /// an approval box for a change that had already been applied, and learned otherwise only by
    /// pressing the button and reading `permission_already_decided`. This is the `quick.*` half of
    /// what `permission.decided` does for a permission prompt (§3.3, design §8 "첫 응답만 적용하고
    /// 다른 탭에는 결정 상태를 전달한다"): first decision wins, and the decision itself is an event.
    ///
    /// Recorded **once per settled thing**: once when the decision is applied (the refused second
    /// answer records nothing), and once more — carrying `jobId` — when an approved
    /// `start_issue_work` is actually launched, which is the other button a second tab has to stop
    /// offering. A tab that has already cleared the proposal ignores the second.
    QuickDecided => "quick.decided" {
        proposal_id: String,
        decision: Decision,
        /// The `browserTabId` of the command that decided it, when it named itself. A receiver
        /// compares it with its own id to tell its own answer from somebody else's; it is a
        /// recipient name, not a credential (§3.2, 빠른대화).
        #[serde(skip_serializing_if = "Option::is_none")]
        decided_by_tab_id: Option<String>,
        /// The job an approved `start_issue_work` launched. Absent on the decision itself.
        #[serde(skip_serializing_if = "Option::is_none")]
        job_id: Option<String>,
    },
    // ---- RLY-4-6: 암호화 첨부 ----
    /// An attachment of a shared conversation is now on the server, sealed (design §7: 해당 대화의
    /// 스냅샷·이벤트·필요한 첨부를 단말에서 암호화한 뒤 암호문만 서버에 동기화한다).
    ///
    /// Recorded by the app when it seals a stored attachment into a shared conversation, so a remote
    /// browser learns the id exists without asking — the event log is the only channel it has, and
    /// `attachment.list` over the relay would otherwise be the only way to notice.
    ///
    /// **Three fields, and no name.** The name, the media type and the plaintext size are inside
    /// chunk 0, which is ciphertext by the time this event is sealed; a browser that wants the chip's
    /// label downloads the object and opens the manifest. Putting the name here would put it in the
    /// event log, which is the one place on the server design §7.1 says it must not be.
    AttachmentShared => "attachment.shared" {
        attachment_id: String,
        /// Including chunk 0, the sealed manifest.
        chunk_count: u32,
        /// Ciphertext bytes of the object the browser will download.
        size_bytes: u64,
    },
}

// ---------------------------------------------------------------------------
// Rejection codes (§3.3, §3.4, design §8)
// ---------------------------------------------------------------------------

/// The `command.rejected.code` values this app emits.
///
/// Constants rather than an enum: the field is an open string on the wire (a newer app may reject
/// for a reason this build has no name for), and a browser matches on the text. Naming them here
/// keeps the three producers — the core, the turn gate and the outbox — from drifting.
pub mod reject {
    /// §3.3. Note the contract's spelling: `revision_conflict`, not `revision_mismatch`.
    pub const REVISION_CONFLICT: &str = "revision_conflict";
    /// §4.8/§5 step 9 — the command names an execution generation that is no longer current.
    pub const STALE_GENERATION: &str = "stale_generation";
    /// §5 step 9 — the conversation is not this deployment's, or this browser key is not approved
    /// for it. Deliberately one code for both: telling them apart is a probe.
    pub const SCOPE: &str = "scope";
    /// Design §8 — the app died between accepting a command and recording its result, so whether
    /// the outside world changed cannot be established. Never retried automatically.
    pub const UNVERIFIED_AFTER_RESTART: &str = "unverified_after_restart";
    /// Design §8 — "출력 저장 공간이 부족하면 중단 후 알린다".
    pub const STORAGE_FULL: &str = "storage_full";
    /// §3.3 — a second answer to a permission request that is already decided.
    pub const PERMISSION_ALREADY_DECIDED: &str = "permission_already_decided";
    /// RLY-3-2 — no such workspace under this `(deployment, workspaceId)`. One code for "never
    /// existed" and "another server's": telling them apart is a probe (D8).
    pub const WORKSPACE_NOT_FOUND: &str = "workspace_not_found";
    /// §3.4's runtime elevation — the operation needs a dialog on the target computer that could
    /// not be put up, or has not been answered. The browser shows "대상 컴퓨터에서 폴더 선택 필요"
    /// and offers no way around it (design §8).
    pub const NATIVE_CONFIRM_REQUIRED: &str = "native_confirm_required";
    /// RLY-3-1 — the dialog on the target computer was put up and the person there said no. A
    /// different fact from [`NATIVE_CONFIRM_REQUIRED`], which means nobody could be asked: one is
    /// answerable by going to that computer, the other has already been answered.
    pub const NATIVE_DENIED: &str = "native_denied";
    /// RLY-3-1, design §7.2 — the OS credential store would not take the secret, so **nothing was
    /// written**: not the secret, not the runner. The desktop app fell back to a plaintext file
    /// here; this one refuses and says so.
    pub const SECRET_STORE_UNAVAILABLE: &str = "secret_store_unavailable";
    /// RLY-3-1 — no such runner on this computer. Runners are 앱 공용 (D8), so there is no
    /// "another server's" case to hide.
    pub const RUNNER_NOT_FOUND: &str = "runner_not_found";
    /// RLY-2-7 — no such prompt under this `(deployment, conversation)`. One code for "never
    /// existed", "another conversation's" and "another server's": telling them apart is a probe.
    pub const PERMISSION_NOT_FOUND: &str = "permission_not_found";
    /// RLY-2-7, design §8 — the echoed `requestHash` or `turnId` is not the one the prompt was
    /// raised with, so the answer is to a different question than the one asked.
    pub const PERMISSION_REQUEST_MISMATCH: &str = "permission_request_mismatch";
    /// RLY-2-7, design §8 — "허용 선택지를 앱이 다시 검증한다". The chosen option was not offered.
    pub const PERMISSION_OPTION_UNKNOWN: &str = "permission_option_unknown";
    /// RLY-2-7, design §8 — "브라우저를 닫아도 승인은 대기하며 만료 시 거부된다".
    pub const PERMISSION_EXPIRED: &str = "permission_expired";
    /// RLY-3-9 — no such draft: never existed, already taken, expired, or another deployment's.
    /// One code for all four, because telling them apart is a probe over a value a page chose.
    pub const DRAFT_NOT_FOUND: &str = "draft_not_found";
    /// This build parses the command but has nowhere to send it yet (RLY-2-7, RLY-3-*).
    pub const NOT_ROUTED_YET: &str = "not_routed_yet";
    /// The runtime refused it. `message` carries the runtime's own text.
    pub const RUNTIME: &str = "runtime_error";
    /// A `conversation.*` command for a conversation that was never started.
    pub const NO_CONVERSATION: &str = "no_conversation";
    /// The protected store is closed (design §7.2). Retryable: a restart may fix it.
    pub const STORAGE_UNAVAILABLE: &str = "storage_unavailable";
    /// The lane was pre-empted by an interrupt or a stop before this turn ran (design §8).
    pub const PREEMPTED: &str = "preempted";
    /// RLY-2-11 — this server's permission lease is not active, so no new turn and no auto-resume.
    /// Retryable: a renewal a few seconds later may well restore it.
    pub const LEASE_INACTIVE: &str = "lease_inactive";
    /// RLY-5-4 — the user paused this server's connection from the tray (design §8: 연결 일시 중지는
    /// 신규 요청을 차단하되 실행 중 작업을 임의로 끊지 않는다). New turns only: reads, stops and
    /// interrupts still work, because the way out of a pause is to look and to stop. Retryable — the
    /// same command succeeds the moment the user resumes.
    pub const PAUSED: &str = "paused";
    /// RLY-3-4 — `workspace.run-task` named something that is neither on the fixed list nor a
    /// script this project declares, or the string carried a shell metacharacter. Emitted **before
    /// any process is spawned**; there is no retry that would make it allowed, so the browser
    /// shows the reason rather than a retry button.
    pub const TASK_NOT_ALLOWED: &str = "task_not_allowed";
    /// RLY-3-4 — a branch name git would read as an option (`--upload-pack=…`) or as a ref
    /// expression (`a..b`, `a@{0}`), or one carrying whitespace or shell characters.
    pub const BRANCH_NAME_INVALID: &str = "branch_name_invalid";
    /// RLY-3-4 — a proposed path that is absolute, contains `..`, or resolves outside the
    /// workspace root. One code for all three: they are the same mistake and the same fix.
    pub const PATH_OUTSIDE_WORKSPACE: &str = "path_outside_workspace";
    /// RLY-3-4 — no such job under this `(deployment, jobId)`. Also the answer for another
    /// server's job id, for the reason `workspace_not_found` is (D8).
    pub const JOB_NOT_FOUND: &str = "job_not_found";
    /// RLY-3-5 — the upload would take the conversation past one of its ceilings (10 files,
    /// 25 MiB per file, 100 MiB in total). Refused **before any byte is written**, so a caller
    /// that loops on it cannot fill the volume one rejected request at a time.
    pub const ATTACHMENT_LIMIT: &str = "attachment_limit";
    /// RLY-3-5 — the last chunk arrived and the digest of what was written is not the `sha256`
    /// the sender declared. The partial file is deleted: half a file with the right name is worse
    /// than none, because a runner would read it.
    pub const ATTACHMENT_CHECKSUM_MISMATCH: &str = "attachment_checksum_mismatch";
    /// RLY-3-5 — no such attachment under this `(deployment, attachmentId)`. Also the answer for
    /// another server's id, for the reason `workspace_not_found` is (D8), and for an id whose
    /// upload never completed.
    pub const ATTACHMENT_NOT_FOUND: &str = "attachment_not_found";
    /// RLY-5-7 (결함 B-2) — the frame is addressed to some other device: its outer `targetId`, or
    /// the `targetDeviceId` the signature covers, is not this deployment's enrolled `deviceId`.
    ///
    /// Today such a frame also fails AEAD, because record keys are minted by the device that owns
    /// the conversation and no two devices hold the same one. That is a property of the key layout,
    /// not a check — the day two devices share a conversation's key it disappears silently. This
    /// code is the check written down beside §5 step 2, so the invariant lives in the code rather
    /// than in the arrangement.
    ///
    /// Like [`crate::transport::remote::REJECT_ROUTING_MISMATCH`] it is refused **before** any key
    /// is derived, so nothing is sealed back: the frame names a target this app is not, and there
    /// is no target to seal an answer for without making the substitution the check refuses.
    pub const TARGET_MISMATCH: &str = "target_mismatch";
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures")
    }

    /// Every `*.json` in the fixture directory, as `(file stem, inner object)`.
    fn fixtures() -> Vec<(String, serde_json::Value)> {
        fixtures_in(&fixtures_dir())
    }

    /// Every `*.json` directly in `dir`, as `(file stem, inner object)`.
    fn fixtures_in(dir: &Path) -> Vec<(String, serde_json::Value)> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).expect("fixture dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read fixture");
            let value: serde_json::Value = serde_json::from_str(&text).expect("fixture is json");
            let inner = value
                .get("inner")
                .unwrap_or_else(|| panic!("{path:?} has no `inner`"))
                .clone();
            out.push((
                path.file_stem().unwrap().to_string_lossy().into_owned(),
                inner,
            ));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        assert!(!out.is_empty(), "no fixtures found at {dir:?}");
        out
    }

    /// The contract test. Every fixture's `inner` has to parse into the enum its `type` names and
    /// come back out unchanged — which is what makes `deny_unknown_fields` and the
    /// `skip_serializing_if` choices above verifiable rather than asserted.
    #[test]
    fn every_fixture_inner_round_trips() {
        let command_types = InnerCommand::type_names();
        let event_types = InnerEvent::type_names();
        let (mut commands_seen, mut events_seen) = (Vec::new(), Vec::new());

        for (name, inner) in fixtures() {
            let type_name = inner
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{name}: fixture inner has no `type`"))
                .to_string();

            let back = if command_types.contains(&type_name.as_str()) {
                let parsed: InnerCommand = serde_json::from_value(inner.clone())
                    .unwrap_or_else(|e| panic!("{name}: command did not parse: {e}"));
                assert_eq!(parsed.type_name(), type_name, "{name}");
                commands_seen.push(type_name.clone());
                serde_json::to_value(&parsed).expect("serialise")
            } else if event_types.contains(&type_name.as_str()) {
                let parsed: InnerEvent = serde_json::from_value(inner.clone())
                    .unwrap_or_else(|e| panic!("{name}: event did not parse: {e}"));
                assert_eq!(parsed.type_name(), type_name, "{name}");
                events_seen.push(type_name.clone());
                serde_json::to_value(&parsed).expect("serialise")
            } else {
                panic!("{name}: `{type_name}` is in no §3.2/§4.2 list");
            };

            assert_eq!(back, inner, "{name}: round trip changed the message");
        }

        commands_seen.sort();
        events_seen.sort();
        let mut want_commands: Vec<String> = command_types.iter().map(|s| s.to_string()).collect();
        let mut want_events: Vec<String> = event_types.iter().map(|s| s.to_string()).collect();
        want_commands.sort();
        want_events.sort();
        // Not just "the fixtures parse" but "there is a fixture for each" — a command with no
        // fixture is a command whose shape nothing checks.
        assert_eq!(commands_seen, want_commands, "§3.2 coverage");
        assert_eq!(events_seen, want_events, "§4.2 coverage");
    }

    /// IST-115-4. `variants/` holds a second message of a type the top level already has, with an
    /// optional field filled in. The same round trip, kept out of the coverage count above, which
    /// is one fixture per type.
    #[test]
    fn every_variant_fixture_inner_round_trips() {
        for (name, inner) in fixtures_in(&fixtures_dir().join("variants")) {
            let type_name = inner["type"].as_str().unwrap_or_default();
            let back = if InnerCommand::type_names().contains(&type_name) {
                let parsed: InnerCommand = serde_json::from_value(inner.clone())
                    .unwrap_or_else(|e| panic!("{name}: command did not parse: {e}"));
                serde_json::to_value(&parsed).expect("serialise")
            } else {
                let parsed: InnerEvent = serde_json::from_value(inner.clone())
                    .unwrap_or_else(|e| panic!("{name}: not a command, nor an event: {e}"));
                serde_json::to_value(&parsed).expect("serialise")
            };
            assert!(
                name.starts_with(&format!("{type_name}.")),
                "{name}: names its type"
            );
            assert_eq!(back, inner, "{name}: round trip changed the message");
        }
    }

    #[test]
    fn the_contract_has_fortynine_commands_and_sixteen_events() {
        // 17 at RLY-0-4, plus RLY-3-2's four `workspace.*` registry commands, RLY-3-9's
        // `draft.take`, RLY-3-7's `trigger.list`, RLY-3-1's eight — five `runners.*`, two
        // `settings.*` and `templates.list` — and RLY-3-5's four new `attachment.*`
        // (`attachment.put` was already among the 17), and RLY-3-3's four `workspace.git-*`
        // reads, and RLY-3-4's six — three `workspace.*` (run-task, create-branch,
        // propose-file-change) and three `job.*` reads (list, get, log), and RLY-3-6's two
        // `quick.*` commands with the three `quick.*` events that go with them, and RLY-3-11's two
        // — `conversation.remove` and `workspace.cli-sessions`, the last two rows of
        // `docs/relay-command-map.md` that had no command at all, and RLY-5-3's one event —
        // `turn.unverified`, which has no command because nothing asks for it, and RLY-5-2's
        // `quick.decided` — also event-only, because the decision is a command that already
        // exists. Several tickets add variants at once; the number is whatever `type_names().len()` is, and this
        // assertion is here to make a change to it deliberate rather than to fix it forever.
        // RLY-4-6 adds one of each — `attachment.put-remote`, because a relayed upload cannot ride
        // in a 256 KiB envelope and goes to the object store instead, and `attachment.shared`,
        // because a remote browser has no other way to learn that an id exists. RLY-4-3's
        // `conversation.share` and RLY-4-4's `browser.register-agreement` are in the count too.
        // RLY-5-6 adds `metrics.get`: the diagnostics design §9 gates the rollout on, asked for over
        // the same channel everything else is, because the browser has no other way to see them.
        // IST-6 adds `workspace.pick-folder`: the quick chat's 폴더 선택.
        // IST-28 adds `trigger.poll-now`: a browser's hint that a trigger may just have queued a job.
        // IST-33 adds `workspace.git-log`: the commit graph and worktree list for the Git graph popup.
        // IST-111 adds `conversation.set-effort`: the composer's 사고모드 picker.
        assert_eq!(InnerCommand::type_names().len(), 60);
        assert_eq!(InnerEvent::type_names().len(), 19);
    }

    #[test]
    fn an_unknown_field_on_a_command_is_refused_and_on_an_event_is_ignored() {
        let mut command = serde_json::json!({
            "type": "conversation.stop",
            "commandId": "cmd_a", "clientRequestId": "req_a",
            "conversationId": "conv_a", "generation": 1,
            "issuedAtMs": 1, "expectedRevision": 2, "reason": "user_requested",
        });
        serde_json::from_value::<InnerCommand>(command.clone()).expect("baseline parses");
        command["elevate"] = serde_json::json!(true);
        assert!(
            serde_json::from_value::<InnerCommand>(command).is_err(),
            "§3: an argument the app cannot check must not ride along"
        );

        let event = serde_json::json!({
            "type": "conversation.delta",
            "conversationId": "conv_a", "generation": 1, "seq": 4, "emittedAtMs": 1,
            "turnId": "turn_a", "channel": "assistant", "textDelta": "hi",
            "somethingNewer": 1,
        });
        serde_json::from_value::<InnerEvent>(event).expect("§7: events tolerate new fields");
    }

    #[test]
    fn the_prefix_of_a_typed_id_is_not_checked_but_the_value_type_is() {
        // §1 asks for prefix checking at parse time. It is *not* done here: the fields are typed as
        // strings, and the one place a wrong prefix could matter — a `jobId` where a
        // `conversationId` belongs — is caught by `check_inner_binding` comparing the plaintext
        // against the signed frame. What the types do rule out is a wrong *shape*.
        let bad = serde_json::json!({
            "type": "conversation.resume",
            "commandId": "cmd_a", "clientRequestId": "req_a",
            "conversationId": "conv_a", "generation": 2,
            "issuedAtMs": 1, "expectedRevision": 5,
            "runnerId": "rnr_a", "resumeFromEventSeq": "118",
        });
        assert!(serde_json::from_value::<InnerCommand>(bad).is_err(), "a string is not a u64");
    }

    #[test]
    fn interrupt_and_stop_are_the_two_commands_that_jump_the_queue() {
        let jumps = |type_str: &str, extra: serde_json::Value| {
            let mut v = serde_json::json!({
                "type": type_str,
                "commandId": "cmd_a", "clientRequestId": "req_a",
                "conversationId": "conv_a", "generation": 1,
                "issuedAtMs": 1, "expectedRevision": 1,
            });
            let map = v.as_object_mut().unwrap();
            for (k, val) in extra.as_object().unwrap() {
                map.insert(k.clone(), val.clone());
            }
            serde_json::from_value::<InnerCommand>(v)
                .expect("parses")
                .preempts_queue()
        };

        assert!(jumps(
            "conversation.interrupt",
            serde_json::json!({ "turnId": "turn_a", "reason": "user_requested" })
        ));
        assert!(jumps(
            "conversation.stop",
            serde_json::json!({ "reason": "user_requested" })
        ));
        assert!(!jumps(
            "conversation.prompt",
            serde_json::json!({ "text": "hi" })
        ));
    }

    #[test]
    fn stamping_an_event_sets_the_three_values_the_log_owns() {
        let mut event = InnerEvent::CommandAccepted(CommandAccepted {
            conversation_id: "conv_a".into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            command_id: "cmd_a".into(),
            client_request_id: "req_a".into(),
            revision: 3,
            duplicate: false,
        });
        event.stamp(2, 41, 1_789_000_000_000);

        let common = event.common();
        assert_eq!((common.generation, common.seq, common.emitted_at_ms), (2, 41, 1_789_000_000_000));
        assert_eq!(common.conversation_id, "conv_a", "stamping leaves routing alone");
    }

    #[test]
    fn the_control_conversation_id_agrees_with_the_transport() {
        assert_eq!(
            CONTROL_CONVERSATION_ID,
            crate::transport::envelope::CONTROL_CONVERSATION_ID
        );
    }
}
