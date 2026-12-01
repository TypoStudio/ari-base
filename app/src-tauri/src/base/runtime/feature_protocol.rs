//! The commands, events and capability rows an app feature adds to the protocol (protocol/README.md
//! §3.8, §4.5).
//!
//! The base's 33 commands and 13 events are a closed table (`runtime::protocol`): a type it does not
//! name is refused at decode. A feature that needs messages of its own hands the base a
//! [`FeatureProtocol`] through `AppFeature.protocol`. Every name in it starts with the feature's label
//! and a dot (`<label>.<name>`), so it can never be read as a base command, and the base table stays
//! exactly as it is.
//!
//! A feature command is not a second road into the app. It is decoded in the same place as a base
//! command ([`IncomingCommand::decode`], called by `transport::envelope::run_command`), and the core
//! runs it through the same gates — de-duplication, scope, the pause, the lease, `expectedRevision`
//! and the generation, the S-01 question — in the same order (`runtime::commands`). What the core
//! needs to know about a base command it reads off the variant; about a feature command it reads it
//! off the [`CommandClass`] the feature declared. Only execution differs: the feature's
//! [`FeatureProtocol::run`] answers instead of the runtime backend.
//!
//! A feature event is recorded in a conversation's log like any other (`outbox::EventLog::record_feature`)
//! and is read back through `GET /v1/conversations/:id/events`. It needs a conversation with a row:
//! the control envelope `-` has no event feed, so a control command's answer is its `command.completed`.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::commands::BackendFuture;
use super::context::RuntimeContext;
use super::ids::{CommandId, ConversationId, RequestId};
use super::permissions::Elevation;
use super::protocol::{CommandCommon, InnerCommand, InnerEvent, CONTROL_CONVERSATION_ID};
use crate::capabilities::Support;

/// What the core needs to know about a feature command to gate it as it gates a base one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandClass {
    /// The command belongs to a conversation (`conversationId` is a `conv_…` of this origin), not to
    /// the control envelope `-`. Decode holds the envelope to it: a bound command under `-`, or a
    /// control command naming a conversation, is refused.
    pub conversation_bound: bool,
    /// The command starts new work: a paused origin or an inactive lease refuses it,
    /// and a conversation-bound one waits on the conversation's lane behind a running turn.
    pub starts_work: bool,
    /// Accepting the command moves the conversation's revision (§3.3), so `expectedRevision` is
    /// compared first. Conversation-bound only.
    pub changes_state: bool,
    /// The command needs the conversation's tool approval (S-01, [`Elevation::Approve`]): from a
    /// page that does not hold it, this computer is asked first, as for an approval of a write tool.
    /// Conversation-bound only — a grant is held by a conversation.
    pub needs_elevation: bool,
}

/// One command in a feature's table.
#[derive(Clone, Copy)]
pub struct FeatureCommandSpec {
    /// `<label>.<name>`.
    pub type_name: &'static str,
    pub class: CommandClass,
    /// Checks the command's own fields — everything but the seven common ones of §3.0 — at decode,
    /// and refuses a field it does not know, as the base's `deny_unknown_fields` does. A refusal is
    /// the same 403 `frame-inner-schema` an unknown base field gets. [`check_fields`] does it with a
    /// serde type.
    pub check: fn(&Map<String, Value>) -> Result<(), String>,
}

impl std::fmt::Debug for FeatureCommandSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeatureCommandSpec")
            .field("type_name", &self.type_name)
            .field("class", &self.class)
            .finish()
    }
}

/// A [`FeatureCommandSpec::check`] made from a serde type: the fields must deserialise as `T`. Give
/// `T` `#[serde(deny_unknown_fields)]` (and `rename_all = "camelCase"`) to refuse what it does not name.
pub fn check_fields<T: DeserializeOwned>(fields: &Map<String, Value>) -> Result<(), String> {
    serde_json::from_value::<T>(Value::Object(fields.clone()))
        .map(drop)
        .map_err(|e| e.to_string())
}

/// What an app feature adds to the protocol. Handed to the base as `AppFeature.protocol`.
///
/// `'static` and `Sync`: the base keeps one reference for the life of the process and reads it from
/// every connection. State a feature keeps lives behind its own statics, or in the store it reaches
/// through the context [`run`](Self::run) is given.
pub trait FeatureProtocol: Send + Sync {
    /// The feature's commands. Names start with the feature's label and a dot ([`validate`]).
    fn commands(&self) -> &[FeatureCommandSpec];

    /// The event types the feature records (`EventLog::record_feature` refuses any other).
    fn events(&self) -> &[&'static str] {
        &[]
    }

    /// The feature's rows in the capability table, added to `features` beside the base's rows
    /// (`capabilities::answer`). Keys start with the label and a dot, like the commands.
    fn capabilities(&self) -> &[(&'static str, Support)] {
        &[]
    }

    /// Runs one decoded and gated command and returns the `command.completed.result` body, or why it
    /// failed — a plain message is `runtime_error`, `commands::coded_rejection` names the code. The
    /// core has already recorded `command.accepted`.
    fn run(&self, ctx: Arc<dyn RuntimeContext>, request: FeatureRequest) -> BackendFuture<'static, Result<Value, String>>;

    /// The command of this name, if the feature has one.
    fn spec(&self, type_name: &str) -> Option<&FeatureCommandSpec> {
        self.commands().iter().find(|spec| spec.type_name == type_name)
    }

    /// Whether the feature runs conversations started with this `context.kind` itself.
    ///
    /// Such a conversation is still the base's: `conversation.start` creates its row (run path
    /// `oneshot::RUN_PATH_ONESHOT`, the column's CHECK allowing no other) and records its start
    /// arguments, account and context with the mark `conversations::StartMeta::run_by_feature`, and
    /// every gate runs as for any other — S-01 included. What the base does not do is launch a runner
    /// for it: its `conversation.start`, `prompt`, `interrupt`, `stop` and `resume` go to
    /// [`run_conversation`](Self::run_conversation) instead, after the base has recorded what it
    /// records for any conversation (the question, the attachments made readable); its
    /// `conversation.remove` sends [`ConversationCall::Stop`] first, then removes the row. `false` by
    /// default: nothing is claimed.
    fn claims_context_kind(&self, _kind: &str) -> bool {
        false
    }

    /// Runs one of a claimed conversation's commands. Answers the `command.completed.result` body,
    /// as [`run`](Self::run) does. A feature that launches a runner for it does so under
    /// [`FeatureConversationRequest::elevation`] (`oneshot::launch_form` for an unrestricted one)
    /// and records the turn's events itself (`outbox::EventLog`).
    fn run_conversation(
        &self,
        _ctx: Arc<dyn RuntimeContext>,
        request: FeatureConversationRequest,
    ) -> BackendFuture<'static, Result<Value, String>> {
        Box::pin(async move { Err(format!("{} is not a conversation this feature runs", request.conversation_id)) })
    }

    /// Work the feature is running outside any conversation turn right now — work it took on itself
    /// — counted on the tray's "running" row and in its busy indicator. `0` by default.
    fn running_work(&self) -> usize {
        0
    }

    /// 전체 작업 중단 (stop all work): ends the work [`running_work`](Self::running_work) counts,
    /// beside the sessions the base stops. Answers how many it ended.
    fn stop_all_work(&self) -> BackendFuture<'static, usize> {
        Box::pin(async { 0 })
    }

    /// Hears one tool call a conversation made through its origin's tool host, after the host
    /// answered (`toolhost::gate`). For follow-up work the feature owes the result — never to change
    /// what the model reads, which has already been decided. Called on the call's own task; a
    /// feature that needs to do more than look spawns its own.
    fn after_tool_call(&self, _ctx: Arc<dyn RuntimeContext>, _call: ToolCallSeen) {}
}

/// One of a claimed conversation's commands, as [`FeatureProtocol::run_conversation`] gets it.
#[derive(Debug, Clone)]
pub struct FeatureConversationRequest {
    pub deployment_id: String,
    pub conversation_id: String,
    /// The command's own id — a prompt's turn is named after it.
    pub command_id: String,
    pub call: ConversationCall,
    /// The account the sending page acts as (`ScopeCheck::principal`), when the origin has accounts.
    pub principal: Option<String>,
    /// What the sending page holds in this conversation (S-01) — what a runner the feature launches
    /// for it may run as.
    pub elevation: Elevation,
    /// A prompt's attachments, made readable for its turn: the files go when the last holder drops
    /// this, so the feature keeps it for as long as its turn reads them (S-18).
    pub attachments: Option<Arc<super::attachments::TurnCopies>>,
}

/// Which base command reached a claimed conversation.
#[derive(Debug, Clone, PartialEq)]
pub enum ConversationCall {
    /// The row, start record and context are written; nothing was launched.
    Start,
    /// The question as a runner should read it: attachments already listed above it (or inlined for
    /// an HTTP runner). The base has recorded the typed text as the user's line.
    Prompt { text: String },
    Interrupt,
    Stop,
    Resume,
}

/// A tool call [`FeatureProtocol::after_tool_call`] hears about.
#[derive(Debug, Clone)]
pub struct ToolCallSeen {
    pub origin: String,
    pub conversation_id: String,
    /// The account the conversation runs as (`ToolCaller::principal`), as the gate read it.
    pub principal: Option<String>,
    /// The host's own name for the tool.
    pub tool: String,
    pub arguments: Value,
    /// Whether the host answered the call as done, and its answer as the host gave it (before the
    /// gate bounds what the model reads).
    pub ok: bool,
    pub text: String,
}

/// Names the table, so a value that carries a feature's protocol (`commands::BackendRequest`) can
/// still be printed.
impl std::fmt::Debug for dyn FeatureProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeatureProtocol")
            .field("commands", &self.commands().iter().map(|spec| spec.type_name).collect::<Vec<_>>())
            .field("events", &self.events())
            .finish()
    }
}

/// One feature command on its way to [`FeatureProtocol::run`] — the same facts the runtime backend
/// gets for a base command (`commands::BackendRequest`).
#[derive(Debug, Clone)]
pub struct FeatureRequest {
    pub deployment_id: String,
    pub command: FeatureCommand,
    /// The approved browser key whose signature carried the frame, not a claim from the payload.
    pub browser_key_id: String,
    /// Whether a browser on this computer asked (`commands::CommandMeta::local`).
    pub local: bool,
    /// The account the sending page acts as (`ScopeCheck::principal`) — what a control command
    /// about one account's own things (its work, its queue) is scoped by. `None` for a scope that
    /// records no accounts.
    pub principal: Option<String>,
    /// What the sending page holds in the command's conversation (S-01) when it runs.
    pub elevation: Elevation,
    /// The trust kind stored for the sending origin (`origins::trust_kind_of`): `Bundled` for the
    /// app's own page, `Standalone`, `Server`; `None` when it cannot be read. A control command that
    /// must not be a remote page's — one that changes the app itself rather than one conversation —
    /// checks it here (security review L4): `needs_elevation` is a conversation's, and a control
    /// command has none.
    pub trust: Option<super::origins::TrustKind>,
    /// Whether the origin takes new work right now: not paused and its lease active. The gate
    /// already refused a `starts_work` command when this is false; a read whose own fields ask for
    /// more than a read (a refresh over the network, say) checks it here.
    pub new_work_allowed: bool,
    /// The app window whose approval the sending key is (`ScopeCheck::window`), or none — a key that
    /// is no app window's. For a command whose answer belongs to one window and nobody else.
    pub window: Option<String>,
    /// How a command that needs this computer's yes asks for it (S-01): through the core's own
    /// elevation table, so its refusal cooldown and its one question at a time cover the feature's
    /// questions as well, and a grant it asks to remember is keyed and ended as a conversation's
    /// (by origin, account, runner, folder and key — pass [`principal`](FeatureRequest::principal)
    /// as the key's account).
    pub native: super::permissions::NativeAsk,
}

/// Why a feature's table cannot be handed to the base. Checked by a test of the app's feature
/// (`feature.rs`), so a bad table never reaches a build.
pub fn validate(label: &str, protocol: &dyn FeatureProtocol) -> Result<(), String> {
    // The label is the first part of every name: empty, or with a dot of its own, it would let a
    // name be read under two labels.
    if label.is_empty() || label.contains('.') {
        return Err(format!("the label {label:?} must be non-empty and have no '.'"));
    }
    let prefix = format!("{label}.");
    let named = |kind: &str, name: &str| -> Result<(), String> {
        let rest = name
            .strip_prefix(&prefix)
            .ok_or_else(|| format!("{kind} {name:?} does not start with {prefix:?}"))?;
        let well_formed = !rest.is_empty()
            && rest.split('.').all(|part| !part.is_empty())
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        if !well_formed {
            return Err(format!("{kind} {name:?} is not <label>.<name> of letters, digits, '.' and '-'"));
        }
        if InnerCommand::type_names().contains(&name) || InnerEvent::type_names().contains(&name) {
            return Err(format!("{kind} {name:?} is a base type"));
        }
        Ok(())
    };
    let mut seen: Vec<&str> = Vec::new();
    for spec in protocol.commands() {
        named("command", spec.type_name)?;
        let class = spec.class;
        if !class.conversation_bound && (class.changes_state || class.needs_elevation) {
            return Err(format!(
                "command {:?} changes a conversation or needs its elevation, so it must be conversation-bound",
                spec.type_name
            ));
        }
        if seen.contains(&spec.type_name) {
            return Err(format!("{:?} is declared twice", spec.type_name));
        }
        seen.push(spec.type_name);
    }
    for event in protocol.events() {
        named("event", event)?;
        if seen.contains(event) {
            return Err(format!("{event:?} is declared twice"));
        }
        seen.push(event);
    }
    let mut rows: Vec<&str> = Vec::new();
    for (row, _) in protocol.capabilities() {
        named("capability row", row)?;
        if rows.contains(row) {
            return Err(format!("capability row {row:?} is declared twice"));
        }
        rows.push(row);
    }
    Ok(())
}

/// A feature command as it was decoded: the common fields of §3.0, typed as the base types them, and
/// the feature's own fields, already checked by its [`FeatureCommandSpec::check`].
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureCommand {
    pub type_name: &'static str,
    pub class: CommandClass,
    pub command_id: CommandId,
    pub client_request_id: RequestId,
    pub conversation_id: ConversationId,
    pub generation: u32,
    pub issued_at_ms: u64,
    pub expected_revision: Option<u32>,
    pub fields: Map<String, Value>,
}

impl FeatureCommand {
    /// The inner message as it travelled: `type`, the common fields, then the feature's fields.
    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("type".into(), Value::from(self.type_name));
        object.insert("commandId".into(), Value::from(self.command_id.as_str()));
        object.insert("clientRequestId".into(), Value::from(self.client_request_id.as_str()));
        object.insert("conversationId".into(), Value::from(self.conversation_id.as_str()));
        object.insert("generation".into(), Value::from(self.generation));
        object.insert("issuedAtMs".into(), Value::from(self.issued_at_ms));
        object.insert("expectedRevision".into(), self.expected_revision.map(Value::from).unwrap_or(Value::Null));
        for (key, value) in &self.fields {
            object.insert(key.clone(), value.clone());
        }
        Value::Object(object)
    }
}

/// The common fields, and the rest gathered for the feature's check.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFeatureCommand {
    #[serde(rename = "type")]
    _type: String,
    command_id: CommandId,
    client_request_id: RequestId,
    conversation_id: ConversationId,
    generation: u32,
    issued_at_ms: u64,
    expected_revision: Option<u32>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

/// A command as the core takes it: one of the base's, or one of the app feature's.
#[derive(Debug, Clone, PartialEq)]
pub enum IncomingCommand {
    Base(InnerCommand),
    Feature(FeatureCommand),
}

impl From<InnerCommand> for IncomingCommand {
    fn from(command: InnerCommand) -> IncomingCommand {
        IncomingCommand::Base(command)
    }
}

impl IncomingCommand {
    /// §5 step 7's schema check. A type of the base's table is always the base's, whatever a
    /// feature's table says; a type in `feature`'s table is decoded as that feature's command; every
    /// other type — a feature-looking name the table does not have included — goes to the base table,
    /// which refuses what it does not name. The error is the reason, for the log.
    pub fn decode(value: Value, feature: Option<&dyn FeatureProtocol>) -> Result<IncomingCommand, String> {
        let spec = value
            .get("type")
            .and_then(Value::as_str)
            .filter(|type_name| !InnerCommand::type_names().contains(type_name))
            .and_then(|type_name| feature.and_then(|feature| feature.spec(type_name)));
        let Some(spec) = spec else {
            return serde_json::from_value::<InnerCommand>(value)
                .map(IncomingCommand::Base)
                .map_err(|e| e.to_string());
        };
        let raw: RawFeatureCommand = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let control = raw.conversation_id.as_str() == CONTROL_CONVERSATION_ID;
        if spec.class.conversation_bound == control {
            return Err(format!(
                "{} {} a conversation",
                spec.type_name,
                if control { "belongs to" } else { "does not belong to" }
            ));
        }
        (spec.check)(&raw.fields).map_err(|e| format!("{}: {e}", spec.type_name))?;
        Ok(IncomingCommand::Feature(FeatureCommand {
            type_name: spec.type_name,
            class: spec.class,
            command_id: raw.command_id,
            client_request_id: raw.client_request_id,
            conversation_id: raw.conversation_id,
            generation: raw.generation,
            issued_at_ms: raw.issued_at_ms,
            expected_revision: raw.expected_revision,
            fields: raw.fields,
        }))
    }

    /// The base command, when this is one.
    pub fn base(&self) -> Option<&InnerCommand> {
        match self {
            IncomingCommand::Base(command) => Some(command),
            IncomingCommand::Feature(_) => None,
        }
    }

    pub fn type_name(&self) -> &str {
        match self {
            IncomingCommand::Base(command) => command.type_name(),
            IncomingCommand::Feature(command) => command.type_name,
        }
    }

    /// The §3.0 fields, whichever kind this is.
    pub fn common(&self) -> CommandCommon<'_> {
        match self {
            IncomingCommand::Base(command) => command.common(),
            IncomingCommand::Feature(command) => CommandCommon {
                command_id: &command.command_id,
                client_request_id: &command.client_request_id,
                conversation_id: &command.conversation_id,
                generation: command.generation,
                issued_at_ms: command.issued_at_ms,
                expected_revision: command.expected_revision,
            },
        }
    }
}

/// The base's made-up test feature's table (`feature::TEST_FEATURE`, label `board`): one
/// conversation-bound command that starts work, changes the conversation and needs its elevation, one
/// control read, one event and one capability row. Its fixtures are `protocol/fixtures/feature/`.
#[cfg(test)]
pub(crate) mod test_feature {
    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Move {
        #[allow(dead_code)]
        card_id: String,
        #[allow(dead_code)]
        column: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NoFields {}

    pub(crate) const MOVE: &str = "board.card.move";
    pub(crate) const LIST: &str = "board.card.list";
    pub(crate) const MOVED: &str = "board.card.moved";

    const COMMANDS: &[FeatureCommandSpec] = &[
        FeatureCommandSpec {
            type_name: MOVE,
            class: CommandClass { conversation_bound: true, starts_work: true, changes_state: true, needs_elevation: true },
            check: check_fields::<Move>,
        },
        FeatureCommandSpec { type_name: LIST, class: CommandClass { conversation_bound: false, starts_work: false, changes_state: false, needs_elevation: false }, check: check_fields::<NoFields> },
    ];

    pub(crate) struct Board;

    impl FeatureProtocol for Board {
        fn commands(&self) -> &[FeatureCommandSpec] {
            COMMANDS
        }

        fn events(&self) -> &[&'static str] {
            &[MOVED]
        }

        fn capabilities(&self) -> &[(&'static str, Support)] {
            &[("board.cards", Support::Direct)]
        }

        /// A move records the feature's event in its conversation and answers what it did; a list
        /// answers the elevation it ran under, which is what the tests about the S-01 gate read.
        fn run(&self, ctx: Arc<dyn RuntimeContext>, request: FeatureRequest) -> BackendFuture<'static, Result<Value, String>> {
            Box::pin(async move {
                let command = &request.command;
                if command.type_name == MOVE {
                    super::super::outbox::EventLog::new(ctx)
                        .record_feature(&Board, &request.deployment_id, &command.conversation_id, MOVED, command.fields.clone())
                        .map_err(|e| e.to_string())?;
                }
                Ok(serde_json::json!({
                    "type": command.type_name,
                    "elevation": format!("{:?}", request.elevation),
                    "trust": format!("{:?}", request.trust),
                }))
            })
        }

        /// A conversation started with `context.kind` `board` is the board's.
        fn claims_context_kind(&self, kind: &str) -> bool {
            kind == "board"
        }

        /// Answers which call reached it and what it was given — what the claimed-conversation
        /// tests read.
        fn run_conversation(&self, _ctx: Arc<dyn RuntimeContext>, request: FeatureConversationRequest) -> BackendFuture<'static, Result<Value, String>> {
            CALLS.lock().unwrap().push((request.command_id.clone(), format!("{:?}", request.call)));
            Box::pin(async move {
                Ok(serde_json::json!({
                    "call": format!("{:?}", request.call),
                    "principal": request.principal,
                    "elevation": format!("{:?}", request.elevation),
                    "attachments": request.attachments.as_ref().map_or(0, |a| a.paths().len()),
                }))
            })
        }
    }

    pub(crate) const BOARD: Board = Board;

    /// Every `(commandId, call)` the test feature's `run_conversation` was handed, by any test.
    pub(crate) static CALLS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
}

/// Checks a feature's fixtures against its table, for the base's test feature and a product's alike
/// (a product's tests call these over its own fixture folder).
#[cfg(test)]
pub(crate) mod fixture_checks {
    use super::*;
    use std::path::Path;

    /// A field no table names, added to a command to see it refused.
    const UNKNOWN_FIELD: &str = "fieldNoTableNames";

    /// Every command fixture in `dir` (`<type>.json`, `{ outer, inner }`, browser-to-device) is
    /// refused at decode once one field its table does not name is added — the feature's
    /// [`FeatureCommandSpec::check`] holds its fields as the base's `deny_unknown_fields` does.
    /// Answers how many fixtures it checked.
    pub(crate) fn an_unknown_field_is_refused(protocol: &dyn FeatureProtocol, dir: &Path) -> usize {
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.expect("entry").path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("readable")).expect("JSON");
            if doc["outer"]["direction"] != "browser-to-device" {
                continue;
            }
            let mut inner = doc["inner"].clone();
            let object = inner.as_object_mut().expect("inner is an object");
            assert!(!object.contains_key(UNKNOWN_FIELD), "{}", path.display());
            object.insert(UNKNOWN_FIELD.into(), Value::from("x"));
            assert!(
                IncomingCommand::decode(inner, Some(protocol)).is_err(),
                "{} decodes with a field its table does not name",
                path.display()
            );
            checked += 1;
        }
        checked
    }
}

#[cfg(test)]
mod tests {
    use super::test_feature::{BOARD, LIST, MOVE};
    use super::*;
    use std::path::PathBuf;

    fn fixtures() -> Vec<(String, Value)> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/feature");
        let mut out: Vec<(String, Value)> = std::fs::read_dir(&dir)
            .expect("protocol/fixtures/feature")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .map(|path| {
                let text = std::fs::read_to_string(&path).expect("readable");
                (path.file_name().unwrap().to_string_lossy().into_owned(), serde_json::from_str(&text).expect("JSON"))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn inner(type_name: &str) -> Value {
        fixtures()
            .into_iter()
            .find(|(name, _)| name == &format!("{type_name}.json"))
            .map(|(_, doc)| doc["inner"].clone())
            .expect("a fixture")
    }

    /// The test feature's table is one the base takes, under its label.
    #[test]
    fn the_test_features_table_is_valid_under_its_label() {
        assert_eq!(validate(crate::feature::TEST_FEATURE.label, &BOARD), Ok(()));
        assert!(validate("cards", &BOARD).is_err(), "names must carry the feature's own label");
    }

    /// Every command fixture decodes as the feature's command and travels back unchanged; every
    /// event fixture is an event the feature declared; every name the table has has a fixture.
    #[test]
    fn every_feature_fixture_round_trips_and_every_name_has_one() {
        let mut seen = Vec::new();
        for (file, doc) in fixtures() {
            let inner = doc["inner"].clone();
            let type_name = inner["type"].as_str().expect("type").to_string();
            assert_eq!(file, format!("{type_name}.json"));
            if doc["outer"]["direction"] == "browser-to-device" {
                let decoded = IncomingCommand::decode(inner.clone(), Some(&BOARD)).unwrap_or_else(|e| panic!("{file}: {e}"));
                let IncomingCommand::Feature(command) = decoded else { panic!("{file} decoded as a base command") };
                assert_eq!(command.to_value(), inner, "{file}");
            } else {
                assert!(BOARD.events().contains(&type_name.as_str()), "{file}");
            }
            seen.push(type_name);
        }
        seen.sort();
        let mut names: Vec<String> = BOARD.commands().iter().map(|s| s.type_name.to_string()).collect();
        names.extend(BOARD.events().iter().map(|e| e.to_string()));
        names.sort();
        assert_eq!(seen, names);
    }

    /// Without the feature, its command is a type the base does not name: refused as before.
    #[test]
    fn a_feature_command_is_unknown_to_a_build_without_the_feature() {
        assert!(IncomingCommand::decode(inner(MOVE), None).is_err());
        assert!(IncomingCommand::decode(inner(LIST), None).is_err());
    }

    /// A name the table does not have is refused even when it carries the feature's prefix.
    #[test]
    fn an_unknown_feature_command_is_refused() {
        let mut unknown = inner(LIST);
        unknown["type"] = Value::from("board.card.burn");
        assert!(IncomingCommand::decode(unknown, Some(&BOARD)).is_err());
    }

    /// The feature's check refuses a field it does not know and a missing one, as
    /// `deny_unknown_fields` does for the base.
    #[test]
    fn the_features_own_fields_are_checked_at_decode() {
        let mut extra = inner(MOVE);
        extra["owner"] = Value::from("someone");
        assert!(IncomingCommand::decode(extra, Some(&BOARD)).is_err());
        let mut missing = inner(MOVE);
        missing.as_object_mut().unwrap().remove("column");
        assert!(IncomingCommand::decode(missing, Some(&BOARD)).is_err());
        let mut fields = inner(LIST);
        fields["cardId"] = Value::from("card-1");
        assert!(IncomingCommand::decode(fields, Some(&BOARD)).is_err());
    }

    /// Every command fixture of the test feature is refused with one unknown field added.
    #[test]
    fn every_feature_command_fixture_refuses_an_unknown_field() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/feature");
        assert_eq!(super::fixture_checks::an_unknown_field_is_refused(&BOARD, &dir), BOARD.commands().len());
    }

    /// The common fields are typed as the base types them: a malformed id fails at decode.
    #[test]
    fn the_common_fields_are_checked_as_the_bases() {
        let mut bad = inner(MOVE);
        bad["commandId"] = Value::from("not an id");
        assert!(IncomingCommand::decode(bad, Some(&BOARD)).is_err());
        let mut no_generation = inner(LIST);
        no_generation.as_object_mut().unwrap().remove("generation");
        assert!(IncomingCommand::decode(no_generation, Some(&BOARD)).is_err());
    }

    /// The envelope's conversation must be what the class says: a bound command under `-` and a
    /// control command naming a conversation are both refused.
    #[test]
    fn the_envelope_must_match_the_commands_binding() {
        let mut bound_under_control = inner(MOVE);
        bound_under_control["conversationId"] = Value::from(CONTROL_CONVERSATION_ID);
        assert!(IncomingCommand::decode(bound_under_control, Some(&BOARD)).is_err());
        let mut control_with_conversation = inner(LIST);
        control_with_conversation["conversationId"] = Value::from("conv_eBDSuDrJ2V6vMAmsykyHJg");
        assert!(IncomingCommand::decode(control_with_conversation, Some(&BOARD)).is_err());
    }

    /// A base command still decodes as the base's with a feature present.
    #[test]
    fn a_base_command_is_the_bases_with_a_feature_present() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/capabilities.get.json");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(dir).unwrap()).unwrap();
        let decoded = IncomingCommand::decode(doc["inner"].clone(), Some(&BOARD)).expect("decodes");
        assert!(matches!(decoded.base(), Some(InnerCommand::CapabilitiesGet(_))));
        assert_eq!(decoded.type_name(), "capabilities.get");
    }

    /// A base type is the base's even when a feature's table (one `validate` would refuse) names it.
    #[test]
    fn a_base_type_is_never_decoded_as_a_features() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/capabilities.get.json");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rogue = Table { commands: vec![command("capabilities.get", CommandClass::default())], events: vec![], rows: vec![] };
        let decoded = IncomingCommand::decode(doc["inner"].clone(), Some(&rogue)).expect("decodes");
        assert!(matches!(decoded.base(), Some(InnerCommand::CapabilitiesGet(_))));
    }

    struct Table {
        commands: Vec<FeatureCommandSpec>,
        events: Vec<&'static str>,
        rows: Vec<(&'static str, Support)>,
    }

    impl FeatureProtocol for Table {
        fn commands(&self) -> &[FeatureCommandSpec] {
            &self.commands
        }
        fn events(&self) -> &[&'static str] {
            &self.events
        }
        fn capabilities(&self) -> &[(&'static str, Support)] {
            &self.rows
        }
        fn run(&self, _: Arc<dyn RuntimeContext>, _: FeatureRequest) -> BackendFuture<'static, Result<Value, String>> {
            Box::pin(async { Ok(Value::Null) })
        }
    }

    fn command(type_name: &'static str, class: CommandClass) -> FeatureCommandSpec {
        FeatureCommandSpec { type_name, class, check: |_| Ok(()) }
    }

    /// What `validate` refuses: a name without the label, one that is a base type, a malformed
    /// one, a duplicate, and a control command that would change a conversation or ask for its grant.
    #[test]
    fn validate_refuses_names_outside_the_label_and_classes_that_cannot_hold() {
        let table = |commands: Vec<FeatureCommandSpec>, events: Vec<&'static str>, rows: Vec<(&'static str, Support)>| Table { commands, events, rows };
        let read = CommandClass::default();
        let ok = table(vec![command("board.a", read)], vec!["board.b"], vec![("board.c", Support::Direct)]);
        assert_eq!(validate("board", &ok), Ok(()));
        for bad in [
            table(vec![command("cards.a", read)], vec![], vec![]),
            table(vec![command("board", read)], vec![], vec![]),
            table(vec![command("board.", read)], vec![], vec![]),
            table(vec![command("board..a", read)], vec![], vec![]),
            table(vec![command("board.a b", read)], vec![], vec![]),
            table(vec![command("board.a", read), command("board.a", read)], vec![], vec![]),
            table(vec![command("board.a", read)], vec!["board.a"], vec![]),
            table(vec![], vec!["other.a"], vec![]),
            table(vec![], vec![], vec![("cards", Support::Direct)]),
            table(vec![], vec![], vec![("board.c", Support::Direct), ("board.c", Support::Native)]),
            table(vec![command("board.a", CommandClass { changes_state: true, ..read })], vec![], vec![]),
            table(vec![command("board.a", CommandClass { needs_elevation: true, ..read })], vec![], vec![]),
        ] {
            assert!(validate("board", &bad).is_err());
        }
        // A label that is also a base family cannot take the base's names.
        let clash = table(vec![command("conversation.start", read)], vec![], vec![]);
        assert!(validate("conversation", &clash).unwrap_err().contains("base type"));
        let clash = table(vec![], vec!["command.completed"], vec![]);
        assert!(validate("command", &clash).unwrap_err().contains("base type"));
        // The label itself: empty, or with a dot, it is not one label.
        assert!(validate("", &ok).is_err());
        assert!(validate("bo.ard", &table(vec![command("bo.ard.a", read)], vec![], vec![])).is_err());
        // A control command may start work: the pause and the lease gate it all the same.
        let starts = table(vec![command("board.a", CommandClass { starts_work: true, ..read })], vec![], vec![]);
        assert_eq!(validate("board", &starts), Ok(()));
    }
}
