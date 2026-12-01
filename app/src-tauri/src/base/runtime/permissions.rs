//! The permission table (RLY-2-7) — opaque ids out, the CLI's own request id in.
//!
//! Design §8: "로컬 도구 권한은 원본 요청·해시·턴·세대·만료·허용 선택지를 앱이 다시 검증한다.
//! 첫 응답만 적용하고 다른 탭에는 결정 상태를 전달한다. … 브라우저를 닫아도 승인은 대기하며 만료
//! 시 거부된다."
//!
//! ## Why the CLI's request id never leaves this table
//!
//! §4.2 is explicit — "CLI 원본 요청 ID 는 앱 내부에만 둔다" — and §1 gives the browser a
//! `perm_` + 22 char opaque id instead. The reason is that the CLI's id is a *capability*: whoever
//! holds it can answer the agent's control request directly, and the agent has no way to tell that
//! answer apart from the app's. So the id is sealed into `internal_ref_blob` (migration v3), and
//! the only thing that can turn a `perm_…` back into it is [`PermissionTable::internal_ref`],
//! which is reached only after the decision has already been claimed.
//!
//! ## First answer wins, and it is the database that decides
//!
//! §3.3 settles a permission race with "첫 응답만 적용" rather than with `expectedRevision`. Two
//! tabs answering at once is the ordinary case, not the exotic one, so the claim is a conditional
//! `UPDATE … WHERE decision IS NULL` — one statement, so the loser sees zero rows changed and is
//! told `permission_already_decided`. Checking and then writing would leave a window where both
//! tabs read "undecided".

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use super::context::{RuntimeContext, RuntimeError};
use super::origins::TrustKind;
use super::outbox::EventLog;
use super::protocol::{
    reject, ChangeOmitted, ChangeTool, Decision, InnerEvent, PermissionChange, PermissionDecided, PermissionOption,
    PermissionRequested, MAX_CHANGE_RAW_BYTES, MAX_CHANGE_TEXT_BYTES,
};

/// The table name, as used for the blob AAD. Must match the schema.
const PERMISSIONS_TABLE: &str = "permissions";

/// `permissionId`'s prefix (§1).
const PERMISSION_ID_PREFIX: &str = "perm_";

/// `decidedBy` on the `permission.decided` that closes a prompt nobody can answer any more.
pub const DECIDED_BY_CLOSED: &str = "closed";

/// Why a `permission.respond` was refused. Each maps to one `command.rejected.code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionError {
    /// No such prompt under `(deployment, conversation)`. One answer for "never existed", "another
    /// conversation's" and "another server's" — telling them apart is a probe (D8).
    NotFound,
    /// §3.3 — someone else answered first.
    AlreadyDecided,
    /// The echoed `requestHash` or `turnId` is not the one the prompt was raised with.
    Mismatch,
    /// The chosen `optionId` is not one of the offered ones.
    OptionUnknown,
    /// The prompt needs this computer's own dialog (RLY-4-7, design §8's last line). No browser can
    /// answer it — not a relayed one, and not a loopback one either: the point of the question is
    /// that the person at this machine agreed.
    NativeOnly,
    /// S-01. An approval of a write or exec tool ([`Gate::Elevated`]) from a page whose conversation
    /// holds no [`Elevation::Approve`]. The command core asks this computer for the elevation and
    /// decides again; the page cannot satisfy it by itself.
    NeedsElevation,
    Storage(String),
}

impl PermissionError {
    pub fn code(&self) -> &'static str {
        match self {
            PermissionError::NotFound => reject::PERMISSION_NOT_FOUND,
            PermissionError::AlreadyDecided => reject::PERMISSION_ALREADY_DECIDED,
            PermissionError::Mismatch => reject::PERMISSION_REQUEST_MISMATCH,
            PermissionError::OptionUnknown => reject::PERMISSION_OPTION_UNKNOWN,
            PermissionError::NativeOnly | PermissionError::NeedsElevation => {
                reject::NATIVE_CONFIRM_REQUIRED
            }
            PermissionError::Storage(_) => reject::STORAGE_UNAVAILABLE,
        }
    }

    /// The text that travels in `command.rejected.message`. No ids and no tool arguments: a
    /// refusal is read by a page, and design §7.1 keeps business data out of one.
    pub fn message(&self) -> String {
        match self {
            PermissionError::NotFound => "이 권한 요청을 찾을 수 없습니다.".into(),
            PermissionError::AlreadyDecided => "이 권한 요청은 이미 처리되었습니다.".into(),
            PermissionError::Mismatch => "권한 요청의 내용이 달라졌습니다. 다시 확인해 주세요.".into(),
            PermissionError::OptionUnknown => "제시되지 않은 선택지입니다.".into(),
            PermissionError::NativeOnly => {
                "대상 컴퓨터에서 확인해야 하는 요청입니다. 원격으로 승인할 수 없습니다.".into()
            }
            PermissionError::NeedsElevation => {
                "이 도구를 승인하려면 이 컴퓨터에서 먼저 허용해야 합니다.".into()
            }
            PermissionError::Storage(e) => e.clone(),
        }
    }
}

impl std::fmt::Display for PermissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl From<RuntimeError> for PermissionError {
    fn from(e: RuntimeError) -> Self {
        PermissionError::Storage(e.to_string())
    }
}

/// Who may answer a prompt (S-01). Stored in the `permissions.native` column as its number; the
/// wire flag `native` is `true` for [`Gate::NativeOnly`] only, so fixtures and the page's "no
/// approve button" rule are unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// The page may approve or refuse: questions put to the user and the agent's to-do list.
    Page = 0,
    /// Only this computer's own dialog answers (RLY-4-7). The page may not even refuse.
    NativeOnly = 1,
    /// A write or exec tool. The page may refuse; approving needs [`Elevation::Approve`].
    Elevated = 2,
}

impl Gate {
    /// The column's value read back. Anything this build did not write is `NativeOnly`, the gate
    /// no page passes (fail closed).
    fn from_column(value: i64) -> Gate {
        match value {
            0 => Gate::Page,
            2 => Gate::Elevated,
            _ => Gate::NativeOnly,
        }
    }
}

/// What a page may do in one conversation beyond the read-only floor (S-01). Ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Elevation {
    /// Refuse anything, approve [`Gate::Page`] prompts, set the safe modes.
    None,
    /// Also approve [`Gate::Elevated`] prompts and set the edit-tier modes.
    Approve,
    /// Also set every other mode; only a launch at this level carries the CLI's skip flag.
    Bypass,
}

/// What a page holds before this computer has granted it anything (S-01, owner decision
/// 2026-12-01).
///
/// The app's own screens hold `Bypass`: the bundled page (T1), and the running Standalone server's
/// (T2) — only while it is live (`standalone_live`), as attaching a window to it already requires.
/// The app made both ends of either, so a native question would ask the person whether to trust the
/// app itself; bypass-type modes and unrestricted one-shot runners (S-11) run there unasked. Every
/// other origin starts at `None` and is asked natively, once per runner ([`Elevations`]). An origin
/// with no readable kind is `None` (fail closed).
///
/// `principal` is the account the asking page — or the conversation — acts as ([`account_of`]). Only
/// the app's own account (`origins::LOCAL_ACCOUNT`) holds the baseline: it is what the app's own
/// windows act as, and nothing else can act as it — a T3 grant and a stored browser approval both
/// name a real server account (`origins::server_principal_ok`). So a browser approved outside an app
/// window (`transport::StoredBrowsers`, S-69) on the Standalone origin starts at `None` like any
/// server's page (second security review M-A), and so do the conversations it starts, whose record
/// names its account.
pub fn baseline(ctx: &dyn RuntimeContext, deployment_id: &str, principal: Option<&str>) -> Elevation {
    if account_of(principal) != super::origins::LOCAL_ACCOUNT {
        return Elevation::None;
    }
    match super::origins::trust_kind_of(ctx, deployment_id) {
        Some(TrustKind::Bundled) if deployment_id == super::origins::BUNDLED_ORIGIN => Elevation::Bypass,
        Some(TrustKind::Standalone) if ctx.standalone_live(deployment_id) => Elevation::Bypass,
        _ => Elevation::None,
    }
}

/// The key a grant for an unrestricted one-shot runner is held under (plan §3.3, S-11), in place
/// of a mode. A bypass grant for a mode never lets such a runner spawn, and this grant never stands
/// for a mode: the key carries a control character, and a mode with one is refused before any
/// question is asked (S-12), so no mode a page sets can name it.
pub const UNRESTRICTED_RUNNER_GRANT: &str = "\u{0}unrestricted-oneshot";

/// What setting `mode` needs (S-01). An allow-list: the safe modes need nothing, the edit-tier modes
/// need [`Elevation::Approve`], and every other name — `bypassPermissions`, `dontAsk`, `auto`, and
/// any name this build does not know — needs [`Elevation::Bypass`].
pub fn mode_needs(mode: &str) -> Elevation {
    match mode {
        "" | "default" | "plan" => Elevation::None,
        "acceptEdits" | "autoEdit" => Elevation::Approve,
        _ => Elevation::Bypass,
    }
}

/// How long a refused elevation is not asked again (S-01). A page that asks again at once — in this
/// conversation or any other of its origin — gets the refusal without a window, so a hostile page
/// cannot keep the confirm window up.
pub const REFUSAL_COOLDOWN: Duration = Duration::from_secs(60);

/// The account a grant is held for: the one a conversation was started as (`StartMeta::principal`),
/// or the app's own (`origins::LOCAL_ACCOUNT`) for a conversation that records none — the same
/// reading `conversations::seen_by` gives, so a grant follows exactly who may see the conversation.
pub fn account_of(principal: Option<&str>) -> &str {
    principal.filter(|p| !p.is_empty()).unwrap_or(super::origins::LOCAL_ACCOUNT)
}

/// What one grant is for (S-01, owner decision 2026-12-01): a runner, on one origin, for one
/// account of it, in the working folder the question named, under one grant key — the mode the
/// question named, or [`UNRESTRICTED_RUNNER_GRANT`]. Not a conversation: a new conversation of the
/// same account with the same runner in the same folder and mode is not asked again. The account is
/// part of the key, so a yes one account's page got is never used by another account's window on the
/// same origin — its conversations are its own (`StartMeta::principal`), and so are its grants.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GrantKey {
    pub deployment_id: String,
    /// [`account_of`] the conversation's (or the asking page's) principal.
    pub account: String,
    pub runner_id: String,
    pub folder: String,
    pub key: String,
}

/// The key space of the grants a feature's own question remembers ([`NativeAsk::ask`]): a control
/// character first, like [`UNRESTRICTED_RUNNER_GRANT`], so no mode a page sets can name one, and a
/// prefix of its own, so neither a mode nor the unrestricted key is one.
pub const FEATURE_GRANT_PREFIX: &str = "\u{0}feature:";

impl GrantKey {
    /// This grant with its key in the feature's own space ([`FEATURE_GRANT_PREFIX`]) — as it is
    /// already when the key starts with the prefix.
    pub fn in_feature_space(self) -> GrantKey {
        if self.key.starts_with(FEATURE_GRANT_PREFIX) {
            return self;
        }
        GrantKey { key: format!("{FEATURE_GRANT_PREFIX}{}", self.key), ..self }
    }

    /// `principal` is read with [`account_of`]: none, or empty, is the app's own account.
    pub fn new(deployment_id: &str, principal: Option<&str>, runner_id: &str, folder: &str, key: &str) -> GrantKey {
        GrantKey {
            deployment_id: deployment_id.to_string(),
            account: account_of(principal).to_string(),
            runner_id: runner_id.to_string(),
            folder: folder.to_string(),
            key: key.to_string(),
        }
    }
}

/// The elevations this computer granted, per [`GrantKey`] (S-01). In memory only: never written
/// and never read from storage, so every grant ends with the process — and earlier with
/// 전체 작업 중단 ([`end_all`](Elevations::end_all)), the origin's removal
/// ([`end_origin`](Elevations::end_origin)), the end of the account's connection
/// ([`end_account`](Elevations::end_account)) or an edit or removal of the runner
/// ([`end_runner`](Elevations::end_runner)).
///
/// A grant is for the working folder the question named, and holds only while a conversation still
/// resolves to it (P2 verify P-1). A yes given after the asking conversation was stopped or removed,
/// or after any of the ends above, while the question was on screen is not recorded (P2 verify P-2):
/// see [`grant_generation`](Elevations::grant_generation).
///
/// Refusals and the question in flight are per account of a deployment: a page cannot get a fresh
/// window by opening a fresh conversation, and one account's page cannot quiet or hold up another
/// account's questions. A page cannot choose its account — that is the window's approval.
#[derive(Default)]
pub struct Elevations {
    state: Mutex<ElevationState>,
}

#[derive(Default)]
struct ElevationState {
    granted: HashMap<GrantKey, Elevation>,
    /// How many times each conversation was stopped or removed.
    ended: HashMap<(String, String), u64>,
    /// How many times every grant of one deployment was ended at once (its origin removed).
    ended_origin: HashMap<String, u64>,
    /// How many times every grant of one account of a deployment was ended (its connection ended).
    ended_account: HashMap<(String, String), u64>,
    /// How many times every grant of one runner was ended (it was edited or removed).
    ended_runner: HashMap<String, u64>,
    ended_all: u64,
    /// The last refusal per (deployment, account): the level that was refused and when.
    refused: HashMap<(String, String), (Elevation, Instant)>,
    /// (Deployment, account)s with an elevation question on screen ([`Elevations::begin_ask`]).
    asking: HashSet<(String, String)>,
}

/// One account's elevation question in flight on one deployment. Dropping it — on every exit, a
/// panic included — lets that account ask again.
pub struct Asking {
    table: Arc<Elevations>,
    asker: (String, String),
}

impl Drop for Asking {
    fn drop(&mut self) {
        if let Ok(mut s) = self.table.state.lock() {
            s.asking.remove(&self.asker);
        }
    }
}

impl ElevationState {
    /// How many times `(deployment_id, conversation_id)` was ended, by any of the ways that reach a
    /// conversation: its own stop or remove, its origin's removal, 전체 작업 중단.
    fn generation(&self, deployment_id: &str, conversation_id: &str) -> u64 {
        self.ended_all
            + self.ended_origin.get(deployment_id).copied().unwrap_or(0)
            + self.ended.get(&key(deployment_id, conversation_id)).copied().unwrap_or(0)
    }

    /// [`generation`](ElevationState::generation), and the ends of the account and the runner a
    /// question asks for.
    fn grant_generation(&self, deployment_id: &str, account: &str, runner_id: &str, conversation_id: &str) -> u64 {
        self.generation(deployment_id, conversation_id)
            + self.ended_account.get(&key(deployment_id, account)).copied().unwrap_or(0)
            + self.ended_runner.get(runner_id).copied().unwrap_or(0)
    }
}

impl Elevations {
    pub fn new() -> Elevations {
        Elevations::default()
    }

    /// What this computer granted for `grant`. `None` when nothing was.
    pub fn level(&self, grant: &GrantKey) -> Elevation {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.granted.get(grant).copied())
            .unwrap_or(Elevation::None)
    }

    /// Whether anything is granted on `deployment_id`, for any account or runner.
    pub fn holds(&self, deployment_id: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| s.granted.keys().any(|g| g.deployment_id == deployment_id))
    }

    /// Changes whenever the conversation is stopped or removed ([`end`](Elevations::end)), its
    /// origin is removed or every elevation ends. What a tool call waiting on its prompt compares
    /// (`toolhost::gate`): an answer after that runs nothing.
    pub fn generation(&self, deployment_id: &str, conversation_id: &str) -> u64 {
        self.state.lock().map_or(u64::MAX, |s| s.generation(deployment_id, conversation_id))
    }

    /// [`generation`](Elevations::generation), and also changes when the account's connection ends
    /// or the runner is edited. Read before an elevation question goes up and handed back to
    /// [`grant`](Elevations::grant) with the key that question was for. A question that belongs to
    /// no conversation passes `""`.
    pub fn grant_generation(&self, deployment_id: &str, account: &str, runner_id: &str, conversation_id: &str) -> u64 {
        self.state
            .lock()
            .map_or(u64::MAX, |s| s.grant_generation(deployment_id, account, runner_id, conversation_id))
    }

    /// Records a yes for `grant`, asked in `conversation_id`, unless its
    /// [`grant_generation`](Elevations::grant_generation) moved since `generation` was read — then
    /// nothing, and `false`. A grant never lowers what is held.
    pub fn grant(&self, grant: &GrantKey, conversation_id: &str, level: Elevation, generation: u64) -> bool {
        let Ok(mut s) = self.state.lock() else {
            return false;
        };
        if s.grant_generation(&grant.deployment_id, &grant.account, &grant.runner_id, conversation_id) != generation {
            return false;
        }
        let held = s.granted.get(grant).copied().unwrap_or(Elevation::None).max(level);
        s.granted.insert(grant.clone(), held);
        true
    }

    /// Records a no to `level` at `now`, for every conversation of `account` on the deployment.
    pub fn refuse(&self, deployment_id: &str, account: &str, level: Elevation, now: Instant) {
        if let Ok(mut s) = self.state.lock() {
            s.refused.insert(key(deployment_id, account), (level, now));
        }
    }

    /// Whether asking `deployment_id` for `level` on behalf of `account` now would repeat a refusal
    /// inside [`REFUSAL_COOLDOWN`], in any of that account's conversations. A refusal of a lower
    /// level covers a higher one too; a refused `Bypass` does not stop an ask for `Approve`. Another
    /// account's refusal does not count. A table that cannot be read answers yes, so nothing is
    /// asked (fail closed).
    pub fn recently_refused(&self, deployment_id: &str, account: &str, level: Elevation, now: Instant) -> bool {
        let Ok(s) = self.state.lock() else {
            return true;
        };
        s.refused.get(&key(deployment_id, account)).is_some_and(|(refused, at)| {
            *refused <= level && now.saturating_duration_since(*at) < REFUSAL_COOLDOWN
        })
    }

    /// Marks an elevation question of `account` on `deployment_id` as on screen. `None` while
    /// another one of that account is, or when the table cannot be read (fail closed): the caller
    /// refuses without a window.
    pub fn begin_ask(self: &Arc<Self>, deployment_id: &str, account: &str) -> Option<Asking> {
        let mut s = self.state.lock().ok()?;
        let asker = key(deployment_id, account);
        if !s.asking.insert(asker.clone()) {
            return None;
        }
        Some(Asking { table: Arc::clone(self), asker })
    }

    /// A conversation was stopped or removed (`conversation.stop`, `conversation.remove`), or its
    /// mode changed to one nothing is granted for: a yes to a question it has on screen grants
    /// nothing. What was granted for its runner stays — it is the runner's, not the conversation's.
    /// The deployment's refusal stays too: a stop is the page's to send.
    pub fn end(&self, deployment_id: &str, conversation_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            *s.ended.entry(key(deployment_id, conversation_id)).or_insert(0) += 1;
        }
    }

    /// Ends every grant of one deployment — its origin was removed (`Lifecycle::origin_removed`).
    /// A question of it still on screen grants nothing when answered. Its refusal stays.
    pub fn end_origin(&self, deployment_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.granted.retain(|g, _| g.deployment_id != deployment_id);
            *s.ended_origin.entry(deployment_id.to_string()).or_insert(0) += 1;
        }
    }

    /// Ends every grant of one account of a deployment — that account's connection ended
    /// (`shell::agent_window::end_principal_on`). The origin's other accounts keep theirs; a
    /// question of this account still on screen grants nothing. The origin's refusal stays.
    pub fn end_account(&self, deployment_id: &str, principal: Option<&str>) {
        let account = account_of(principal).to_string();
        if let Ok(mut s) = self.state.lock() {
            s.granted.retain(|g, _| !(g.deployment_id == deployment_id && g.account == account));
            *s.ended_account.entry(key(deployment_id, &account)).or_insert(0) += 1;
        }
    }

    /// Ends every grant of one runner, on every origin and account: it was edited or removed, so it
    /// is no longer the runner the question named. A question about it still on screen grants
    /// nothing.
    pub fn end_runner(&self, runner_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.granted.retain(|g, _| g.runner_id != runner_id);
            *s.ended_runner.entry(runner_id.to_string()).or_insert(0) += 1;
        }
    }

    /// Ends every elevation and refusal: the tray's 전체 작업 중단 (`Lifecycle::abort_all_work`).
    /// A question still on screen keeps its marker until it is answered.
    pub fn end_all(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.granted.clear();
            s.refused.clear();
            s.ended_all += 1;
        }
    }
}

/// What a page of `deployment_id` holds in `conversation_id` (S-01): the origin's [`baseline`] or
/// what this computer granted the conversation's account and runner, whichever is higher. Read
/// afresh at every use and never cached, by the command core and the tool gate alike (plan P4 §1.9:
/// whichever P-1 fix holds for one holds for the other).
///
/// A grant counts only while the conversation still works in the folder its question named (P2
/// verify P-1). `start` describes a conversation whose record does not exist yet (a
/// `conversation.start` — its `principal` the asking page's); otherwise the account, the runner
/// and the folder come from the start record, resolved now. `mode` is the grant key to look up,
/// else the conversation's mode.
pub async fn elevation_of(
    ctx: &dyn RuntimeContext,
    elevations: &Elevations,
    deployment_id: &str,
    conversation_id: &str,
    start: Option<&super::conversations::StartMeta>,
    mode: Option<&str>,
) -> Elevation {
    let start = match start {
        Some(start) => start.clone(),
        None => super::conversations::load_start(ctx, deployment_id, conversation_id).unwrap_or_default(),
    };
    let baseline = baseline(ctx, deployment_id, start.principal.as_deref());
    if baseline == Elevation::Bypass || !elevations.holds(deployment_id) {
        return baseline;
    }
    let mode = match mode {
        Some(mode) => mode.to_string(),
        None => super::sessions::initial_mode(ctx, &start.runner_id, &start.mode).await,
    };
    let folder = folder_shown(ctx, deployment_id, &start.workspace_id).await;
    baseline.max(held(
        ctx,
        elevations,
        &GrantKey::new(deployment_id, start.principal.as_deref(), &start.runner_id, &folder, &mode),
    ))
}

/// What this computer granted `grant` (S-01), held to its account's connection (second security
/// review L1): a server account's grant counts only while `RuntimeContext::account_live` says its
/// connection stands, and is ended the first time it is found otherwise — so it does not come back
/// with a later connection of that account, whether or not the feature told the base the first one
/// ended (`shell::agent_window::end_principal_on`). The app's own account is always connected.
pub fn held(ctx: &dyn RuntimeContext, elevations: &Elevations, grant: &GrantKey) -> Elevation {
    if !ctx.account_live(&grant.deployment_id, &grant.account) {
        elevations.end_account(&grant.deployment_id, Some(&grant.account));
        return Elevation::None;
    }
    elevations.level(grant)
}

/// Ends `account`'s grants on `deployment_id` if its connection no longer stands — read just before
/// a yes is recorded, so a yes given after the connection ended grants nothing (the generation the
/// question read is gone).
pub fn end_account_unless_live(ctx: &dyn RuntimeContext, elevations: &Elevations, deployment_id: &str, account: &str) {
    if !ctx.account_live(deployment_id, account) {
        elevations.end_account(deployment_id, Some(account));
    }
}

/// A native question a feature command puts to this computer (S-01), under the same safeguards as
/// the base's own elevation questions: a refusal quiets the deployment for [`REFUSAL_COOLDOWN`], and
/// while one question of the deployment is on screen another is refused without a window. Both are
/// shared with the conversations' questions, so a page cannot get a second window by switching
/// between a conversation and a feature command. The app's own screens are not asked
/// ([`baseline`]).
#[derive(Clone)]
pub struct NativeAsk {
    ctx: Arc<dyn RuntimeContext>,
    elevations: Arc<Elevations>,
}

impl std::fmt::Debug for NativeAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeAsk").finish_non_exhaustive()
    }
}

impl NativeAsk {
    pub fn new(ctx: Arc<dyn RuntimeContext>, elevations: Arc<Elevations>) -> NativeAsk {
        NativeAsk { ctx, elevations }
    }

    /// Puts `question` up for `level` on behalf of `principal` (the asking page's account,
    /// `FeatureRequest::principal`) on `deployment_id`, unless the origin's baseline covers `level`
    /// already. With `remember`, a yes is recorded as that grant — and a grant held for it answers
    /// without a question — as a conversation's yes is; without, a yes answers this one ask.
    /// `remember` must be for `deployment_id` and that account: it is held, and ends, like a
    /// conversation's grant — under the feature's own key ([`GrantKey::in_feature_space`]), so no
    /// conversation's mode or unrestricted-runner lookup ever finds it, and at most at `Approve`
    /// (`level` is capped). The question goes up with the base's rows first ([`framed`](Self::framed)). `Ok` is a yes; the error is the `command.rejected` code and sentence —
    /// `native_denied` for a no, a refusal of that account still cooling down or a question of it
    /// already on screen, `native_confirm_required` when nobody could answer, when `remember` is for
    /// another origin or account, or when its grant ended while the question was up.
    pub async fn ask(
        &self,
        deployment_id: &str,
        principal: Option<&str>,
        level: Elevation,
        remember: Option<GrantKey>,
        question: super::native::NativeConfirm,
    ) -> Result<(), (&'static str, String)> {
        let denied = || (reject::NATIVE_DENIED, "이 컴퓨터에서 허용하지 않았습니다.".to_string());
        let account = account_of(principal);
        // What a feature asks for is the feature's own (second security review L3): its grant is
        // held under its own key space — never a mode or `UNRESTRICTED_RUNNER_GRANT` a conversation
        // looks up — and at most `Approve`, so nothing the base reads can take it for a bypass.
        let level = level.min(Elevation::Approve);
        let remember = remember.map(GrantKey::in_feature_space);
        if remember.as_ref().is_some_and(|grant| grant.deployment_id != deployment_id || grant.account != account) {
            return Err((reject::NATIVE_CONFIRM_REQUIRED, "다른 출처나 계정의 허용은 기억하지 않습니다.".to_string()));
        }
        if baseline(self.ctx.as_ref(), deployment_id, principal) >= level
            || remember.as_ref().is_some_and(|grant| held(self.ctx.as_ref(), &self.elevations, grant) >= level)
        {
            return Ok(());
        }
        if self.elevations.recently_refused(deployment_id, account, level, self.ctx.monotonic()) {
            return Err(denied());
        }
        let generation = remember
            .as_ref()
            .map(|g| self.elevations.grant_generation(deployment_id, &g.account, &g.runner_id, ""));
        let asking = self.elevations.begin_ask(deployment_id, account).ok_or_else(denied)?;
        let question = self.framed(deployment_id, account, remember.as_ref(), question).await;
        let ctx = Arc::clone(&self.ctx);
        // The in-flight marker travels with the question, so it is held while the window is up even
        // if the command that asked is dropped.
        let decision = tokio::task::spawn_blocking(move || {
            let decision = ctx.ui().confirm(question);
            drop(asking);
            decision
        })
        .await
        .unwrap_or(super::native::NativeDecision::Unavailable);
        end_account_unless_live(self.ctx.as_ref(), &self.elevations, deployment_id, account);
        match decision {
            super::native::NativeDecision::Approved => match (remember, generation) {
                (Some(grant), Some(generation)) if !self.elevations.grant(&grant, "", level, generation) => Err((
                    reject::NATIVE_CONFIRM_REQUIRED,
                    "허용하기 전에 이 컴퓨터의 허용이 끝나 적용하지 않았습니다.".to_string(),
                )),
                _ => Ok(()),
            },
            super::native::NativeDecision::Denied => {
                self.elevations.refuse(deployment_id, account, level, self.ctx.monotonic());
                Err(denied())
            }
            super::native::NativeDecision::Unavailable => Err((
                reject::NATIVE_CONFIRM_REQUIRED,
                "이 컴퓨터에서 확인해야 합니다. 확인할 수 있는 사람이 없습니다.".to_string(),
            )),
        }
    }

    /// The feature's question with the base's own rows first (second security review L3): the
    /// origin it is on behalf of, the account when it is a server's, and — for a grant to remember —
    /// the runner, the folder and the key it is held under. The feature's text follows; the rows the
    /// person reads first are not the feature's to word.
    async fn framed(
        &self,
        deployment_id: &str,
        account: &str,
        remember: Option<&GrantKey>,
        question: super::native::NativeConfirm,
    ) -> super::native::NativeConfirm {
        use super::commands::one_line;
        let mut rows = format!("요청한 곳\t{}\n", one_line(deployment_id, 120));
        if account != super::origins::LOCAL_ACCOUNT {
            rows.push_str(&format!("계정\t{}\n", one_line(account, 120)));
        }
        if let Some(grant) = remember {
            let runner = runner_shown(self.ctx.as_ref(), &grant.runner_id).await;
            rows.push_str(&format!(
                "에이전트\t{}\n작업 폴더\t{}\n허용 항목\t{}\n",
                if runner.trim().is_empty() { "(없음)".to_string() } else { one_line(&runner, 120) },
                one_line(&grant.folder, 240),
                one_line(grant.key.trim_start_matches(FEATURE_GRANT_PREFIX), 120),
            ));
        }
        super::native::NativeConfirm {
            deployment_id: deployment_id.to_string(),
            detail: format!("{rows}{}", question.detail),
            ..question
        }
    }
}

/// The working folder of `workspace_id` as the elevation question shows it, and as a grant is
/// bound to: a registered workspace's checkout, or the default.
pub async fn folder_shown(ctx: &dyn RuntimeContext, deployment_id: &str, workspace_id: &str) -> String {
    if workspace_id.trim().is_empty() {
        return "기본 작업 폴더".to_string();
    }
    super::sandbox::root_for(ctx, deployment_id, workspace_id)
        .await
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "알 수 없음".to_string())
}

/// The runner as an elevation question shows it: its name, else its id — a page-chosen id alone
/// tells the person at this computer nothing. Empty when the conversation names no runner.
pub async fn runner_shown(ctx: &dyn RuntimeContext, runner_id: &str) -> String {
    let name = match super::runners::find(ctx, runner_id).await {
        Ok(super::runners::Runner::Cli(cli)) => cli.name,
        Ok(super::runners::Runner::Http(http)) => http.name,
        Err(_) => String::new(),
    };
    if name.trim().is_empty() { runner_id.to_string() } else { name }
}

fn key(deployment_id: &str, conversation_id: &str) -> (String, String) {
    (deployment_id.to_string(), conversation_id.to_string())
}

/// The tool names (stream-json, `toolCall.kind == "other"`) a page may approve by itself: only the
/// agent's own to-do list. Claude asks about `Read`/`Glob`/`Grep`/`LS`/`NotebookRead` only when the
/// path is outside the working folders, so those are [`Gate::Elevated`] like everything not here.
/// No ACP kind is the page's: `read` has the same reach, `search` includes web search (data going
/// out) and `think` may write the agent's memory.
const READ_ONLY_TOOLS: &[&str] = &["TodoWrite"];

/// The gate of a prompt, from the params the runtime raised it with (S-01).
///
/// `NativeOnly` exactly when the runtime says so (see [`needs_native_confirm`]); `Page` for a
/// question put to the user and for the to-do list; `Elevated` for everything else — reads outside
/// the working folders, `Bash`, `Write`, `Edit`, `WebFetch`, `WebSearch`, `ExitPlanMode`, every
/// `mcp__*` tool, every ACP kind, codex's approval methods and its MCP elicitation, and any name or
/// kind this build does not know.
pub fn gate_for(params: &serde_json::Value) -> Gate {
    if needs_native_confirm(params) {
        return Gate::NativeOnly;
    }
    let kind = params
        .get("toolCall")
        .and_then(|c| c.get("kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let tool = params.get("toolName").and_then(|v| v.as_str()).unwrap_or("");
    // The question tool only: `questions` alone is a key of the tool's input, which the model writes.
    if tool == "AskUserQuestion" && params.get("questions").is_some_and(|q| q.is_array()) {
        return Gate::Page;
    }
    if kind == "other" && READ_ONLY_TOOLS.contains(&tool) {
        Gate::Page
    } else {
        Gate::Elevated
    }
}

/// Whether this prompt has to be answered at this computer (RLY-4-7).
///
/// Two spellings, because two things raise prompts. A runtime that already knows the answer says so
/// with `"native": true` on the params; one that describes the *option* instead — an ACP option whose
/// `kind` names a native confirmation — is read the same way, since a prompt is native-only exactly
/// when one of the things it offers needs the machine's own dialog (design §8's last line).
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

/// One prompt the CLI raised, on its way into the table.
#[derive(Debug, Clone)]
pub struct RaisedPermission {
    /// The turn this prompt belongs to, when the runtime knows one. Empty means "not tracked", and
    /// then the turn is not re-verified on the way back — a check that compares against nothing
    /// would refuse every honest answer.
    pub turn_id: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<PermissionOption>,
    /// The CLI's own JSON-RPC request id. Sealed; never sent.
    pub internal_ref: serde_json::Value,
    /// What `requestHash` is taken over — the original request as the runtime received it.
    pub request: serde_json::Value,
    /// What the call would change, when the raiser knows it better than the request says — an app
    /// tool's preview of its own effect (`toolhost::app::AppTool::preview`), already bounded.
    /// `None` leaves it to [`change_of_request`].
    pub change: Option<PermissionChange>,
    /// Who may answer this prompt — see [`Gate`]. Classified at raise by [`gate_for`].
    ///
    /// [`Gate::NativeOnly`] is RLY-4-7: design §8's last line — "대상 컴퓨터의 네이티브 확인이
    /// 필요한 동작은 원격 승인으로 우회하지 않는다" — is a statement about the *question*, not about
    /// the transport, so it is recorded with the question rather than decided by whoever reads it
    /// later. A browser is told (the `native` flag rides on `permission.requested` and on the
    /// snapshot record) and draws no approve button; the answer comes from this machine's own
    /// dialog, which arrives through `claim_by_internal_ref`.
    ///
    /// Hiding the button is not the enforcement — [`decide`](PermissionTable::decide) refuses every
    /// `permission.respond` for such a prompt with `native_confirm_required`, because a UI rule can
    /// be skipped by sending the frame directly. The app's own answer is unaffected: it arrives
    /// through [`claim_by_internal_ref`](PermissionTable::claim_by_internal_ref), not as a command.
    pub gate: Gate,
}

/// One waiting prompt as [`pending_records`](PermissionTable::pending_records) reads it back.
///
/// The same seven values `permission.requested` put on the wire — which is why it converts straight
/// into [`protocol::PendingPermission`](super::protocol::PendingPermission) and carries nothing
/// this table holds privately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecord {
    pub permission_id: String,
    pub turn_id: String,
    pub request_hash: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<PermissionOption>,
    /// Always `0` from this app — a prompt waits until it is answered or closed (IST-22). Kept on
    /// the wire because the browser reads `0` as "no expiry".
    pub expires_at_ms: u64,
    /// Answerable only at this computer — see [`RaisedPermission::gate`].
    pub native: bool,
    /// `AskUserQuestion`'s choices, when the prompt is one.
    pub questions: Option<serde_json::Value>,
    /// What a write or edit would change, when the prompt is for one.
    pub change: Option<PermissionChange>,
}

/// A claimed decision, on its way to the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub permission_id: String,
    pub turn_id: String,
    pub option_id: String,
    pub decision: Decision,
}

/// `permissions`, keyed by `(deploymentId, permissionId)` and always read with the conversation.
#[derive(Clone)]
pub struct PermissionTable {
    ctx: Arc<dyn RuntimeContext>,
}

impl PermissionTable {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> PermissionTable {
        PermissionTable { ctx }
    }

    /// Records a prompt and returns the `permission.requested` event for it.
    ///
    /// The event carries the opaque id, the hash and the offered options — and nothing else of the
    /// original request (§4.2).
    ///
    /// No expiry (IST-22). An expiry was only ever checked when an answer arrived, and nothing handed
    /// an expired prompt back to the CLI as a refusal — so a late answer was refused while the CLI
    /// kept waiting, and the conversation stalled for good. A prompt now waits until it is answered,
    /// or until [`close_pending`](PermissionTable::close_pending) closes it because the turn or the
    /// process behind it is gone. `expiresAtMs` stays on the wire as `0`, which browsers read as
    /// "no expiry". The caller records it through [`EventLog`], which is
    /// what gives it a `seq` and hands it to every attached tab.
    pub fn raise(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        raised: RaisedPermission,
    ) -> Result<InnerEvent, RuntimeError> {
        let permission_id = opaque_id();
        let request_hash = hash_request(&raised.request);
        let expires_at_ms: u64 = 0;
        let options_json = serde_json::to_string(&raised.options).unwrap_or_else(|_| "[]".into());
        let internal = serde_json::to_vec(&raised.internal_ref).unwrap_or_else(|_| b"null".to_vec());
        // Only `AskUserQuestion` has these; every other prompt is an allow/deny on its options.
        let questions = raised
            .request
            .get("questions")
            .filter(|q| q.is_array())
            .cloned();
        // The raiser's own description when it has one (an app tool's preview), else the request's.
        let change = raised.change.clone().or_else(|| change_of_request(&raised.tool_name, &raised.request));

        {
            let storage = self.ctx.storage()?;
            // Three sealed columns of one row: the column is part of each blob's associated data,
            // so none of them can be read back as another (plan P3 §2.3).
            let key = [deployment_id, permission_id.as_str()];
            let blob = storage.encrypt_blob(PERMISSIONS_TABLE, "internal_ref_blob", &key, &internal)?;
            // S-18: the summary is the CLI's description of what it wants to do — a command line,
            // a file path — and is sealed like the rest of the conversation.
            let summary_blob =
                storage.encrypt_blob(PERMISSIONS_TABLE, "summary_blob", &key, raised.summary.as_bytes())?;
            // S-47: the offered choices (their labels are the CLI's words) and the tool's name too.
            // Neither is compared in SQL, so neither needs a clear lookup column.
            let options_blob =
                storage.encrypt_blob(PERMISSIONS_TABLE, "options_blob", &key, options_json.as_bytes())?;
            let tool_name_blob =
                storage.encrypt_blob(PERMISSIONS_TABLE, "tool_name_blob", &key, raised.tool_name.as_bytes())?;
            // The prompt's own content beside its summary, sealed in the same column (no schema
            // change): `questions` alone stays the bare array it always was; with a `change` the
            // blob is `{ questions?, change }`. See [`prompt_content`].
            let content = match (&questions, &change) {
                (Some(q), None) => Some(q.clone()),
                (q, Some(c)) => Some(serde_json::json!({ "questions": q, "change": c })),
                (None, None) => None,
            };
            let questions_blob = match &content {
                Some(content) => Some(storage.encrypt_blob(
                    PERMISSIONS_TABLE,
                    "questions_blob",
                    &key,
                    &serde_json::to_vec(content).unwrap_or_else(|_| b"null".to_vec()),
                )?),
                None => None,
            };
            storage
                .conn()
                .execute(
                    "INSERT INTO permissions
                         (origin, conversation_id, permission_id, request_hash, options_blob,
                          decision, turn_id, internal_ref_blob, option_id,
                          expires_at_ms, decided_at, tool_name_blob, summary_blob, native, questions_blob)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, NULL, ?8, NULL, ?9, ?10, ?11, ?12)",
                    rusqlite::params![
                        deployment_id,
                        conversation_id,
                        permission_id,
                        request_hash,
                        options_blob,
                        raised.turn_id,
                        blob,
                        expires_at_ms as i64,
                        tool_name_blob,
                        summary_blob,
                        raised.gate as i64,
                        questions_blob,
                    ],
                )
                .map_err(|e| sql("insert permission", e))?;
        }

        Ok(InnerEvent::PermissionRequested(PermissionRequested {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            permission_id,
            turn_id: raised.turn_id,
            request_hash,
            tool_name: raised.tool_name,
            summary: raised.summary,
            options: raised.options,
            expires_at_ms,
            native: raised.gate == Gate::NativeOnly,
            questions,
            change,
        }))
    }

    /// The open prompts of one conversation — §4.2's `pendingPermissionIds`.
    pub fn pending(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT permission_id FROM permissions
                  WHERE origin = ?1 AND conversation_id = ?2 AND decision IS NULL
                  ORDER BY rowid",
            )
            .map_err(|e| sql("prepare pending permissions", e))?;
        let rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| sql("read pending permissions", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read pending permissions", e))?;
        Ok(rows)
    }

    /// The same open prompts as [`pending`](PermissionTable::pending), as whole records
    /// (RLY-3-11, D-8).
    ///
    /// This is what closes the defect. The ids alone told a browser *that* something was waiting and
    /// gave it nothing to draw or to echo back, and the detail only ever existed on the
    /// `permission.requested` event — which a tab that opened afterwards never received. The table
    /// is the durable copy, so it answers from here and `conversation.snapshot` carries it.
    ///
    /// `internal_ref_blob` is deliberately not read: §4.2 keeps the CLI's own request id inside the
    /// app, and a function whose answer goes on the wire must not be able to reach it.
    pub fn pending_records(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<PendingRecord>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT permission_id, turn_id, request_hash, tool_name_blob, summary_blob, options_blob,
                        native, questions_blob
                   FROM permissions
                  WHERE origin = ?1 AND conversation_id = ?2 AND decision IS NULL
                  ORDER BY rowid",
            )
            .map_err(|e| sql("prepare pending permission records", e))?;
        let rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id],
                |row| {
                    let sealed: (Option<Vec<u8>>, Option<Vec<u8>>) = (row.get(3)?, row.get(5)?);
                    Ok((PendingRecord {
                        permission_id: row.get(0)?,
                        turn_id: row.get(1)?,
                        request_hash: row.get(2)?,
                        tool_name: String::new(),
                        summary: String::new(),
                        options: Vec::new(),
                        // Rows written before IST-22 still hold an expiry; it no longer means
                        // anything, and a stale number would draw the prompt as closed.
                        expires_at_ms: 0,
                        // `1` only: an `Elevated` prompt (`2`) has an approve button.
                        native: row.get::<_, i64>(6)? == Gate::NativeOnly as i64,
                        questions: None,
                        change: None,
                    }, row.get::<_, Option<Vec<u8>>>(4)?, row.get::<_, Option<Vec<u8>>>(7)?, sealed))
                },
            )
            .map_err(|e| sql("read pending permission records", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read pending permission records", e))?;
        // Opened after the rows are read: the blob is keyed by the row, and a question that cannot
        // be opened leaves the prompt as an allow/deny rather than failing the whole snapshot.
        Ok(rows
            .into_iter()
            .map(|(mut record, summary, questions, (tool_name, options))| {
                let key = [deployment_id, record.permission_id.as_str()];
                let open = |column: &str, blob: Option<Vec<u8>>| {
                    blob.and_then(|blob| storage.decrypt_blob(PERMISSIONS_TABLE, column, &key, &blob).ok())
                };
                record.summary = open("summary_blob", summary)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_default();
                record.tool_name = open("tool_name_blob", tool_name)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_default();
                // Options that cannot be opened or read answer with no choices rather than failing
                // the whole snapshot: the prompt is still worth showing, and the answer would be
                // refused by `decide` anyway.
                record.options = open("options_blob", options)
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or_default();
                let content = open("questions_blob", questions)
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                (record.questions, record.change) = prompt_content(content);
                record
            })
            .collect())
    }

    /// §5 step 9 for a `permission.respond`, and the claim that makes it the first answer.
    ///
    /// Every check design §8 lists except the generation, which the command core has already
    /// gated (`GenerationRule::Exact`) before this is reached.
    ///
    /// `elevation` is what the answering page holds in this conversation (S-01): its baseline
    /// plus whatever this computer granted. It decides whether an approval of an
    /// [`Gate::Elevated`] prompt is the page's to give.
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        permission_id: &str,
        request_hash: &str,
        turn_id: &str,
        option_id: &str,
        decision: Decision,
        elevation: Elevation,
    ) -> Result<Claimed, PermissionError> {
        let storage = self.ctx.storage()?;
        let conn = storage.conn();

        let row: Option<(String, String, Option<Vec<u8>>, Option<String>, i64)> = conn
            .query_row(
                "SELECT turn_id, request_hash, options_blob, decision, native
                   FROM permissions
                  WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                rusqlite::params![deployment_id, conversation_id, permission_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| PermissionError::Storage(sql("read permission", e).to_string()))?;

        let Some((stored_turn, stored_hash, options_blob, stored_decision, gate)) = row else {
            return Err(PermissionError::NotFound);
        };
        if stored_decision.is_some() {
            return Err(PermissionError::AlreadyDecided);
        }
        if stored_hash != request_hash {
            return Err(PermissionError::Mismatch);
        }
        // An untracked turn (empty) compares against nothing, so it is not compared.
        if !stored_turn.is_empty() && stored_turn != turn_id {
            return Err(PermissionError::Mismatch);
        }
        let options = open_options(&storage, deployment_id, permission_id, options_blob);
        if !options.iter().any(|o| o.option_id == option_id) {
            return Err(PermissionError::OptionUnknown);
        }
        // RLY-4-7, design §8's last line. Last of the checks and not first: an altered answer
        // is refused for what is actually wrong with it, and a native prompt is only reached by an answer that was otherwise correct. The refusal is the same for loopback and relay —
        // "원격으로 우회하지 않는다" is about the question, and no browser is the machine's own dialog.
        //
        // S-01, the same gate widened: a refusal passes everywhere but `NativeOnly`; an approval of
        // an `Elevated` prompt needs the conversation's elevation.
        match Gate::from_column(gate) {
            Gate::NativeOnly => return Err(PermissionError::NativeOnly),
            Gate::Elevated if decision == Decision::Allow && elevation < Elevation::Approve => {
                return Err(PermissionError::NeedsElevation)
            }
            Gate::Elevated | Gate::Page => {}
        }

        // The claim. One statement, so two tabs cannot both read "undecided" and both write.
        let changed = conn
            .execute(
                "UPDATE permissions
                    SET decision = ?4, option_id = ?5,
                        decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                  WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3
                    AND decision IS NULL",
                rusqlite::params![
                    deployment_id,
                    conversation_id,
                    permission_id,
                    decision_str(decision),
                    option_id,
                ],
            )
            .map_err(|e| PermissionError::Storage(sql("claim permission", e).to_string()))?;
        if changed == 0 {
            return Err(PermissionError::AlreadyDecided);
        }

        Ok(Claimed {
            permission_id: permission_id.to_string(),
            turn_id: stored_turn,
            option_id: option_id.to_string(),
            decision,
        })
    }

    /// The CLI's own request id for a prompt. The one place the opaque id is mapped back.
    pub fn internal_ref(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        permission_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let blob: Option<Option<Vec<u8>>> = storage
            .conn()
            .query_row(
                "SELECT internal_ref_blob FROM permissions
                  WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                rusqlite::params![deployment_id, conversation_id, permission_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| sql("read permission ref", e))?;
        let Some(Some(blob)) = blob else {
            return Ok(None);
        };
        let bytes = storage.decrypt_blob(
            PERMISSIONS_TABLE,
            "internal_ref_blob",
            &[deployment_id, permission_id],
            &blob,
        )?;
        Ok(serde_json::from_slice(&bytes).ok())
    }

    /// Claims the open prompt whose CLI request id is `internal_ref`, for a decision that was taken
    /// at this machine rather than through a `permission.respond`.
    ///
    /// `Ok(None)` covers both "no such prompt" and "already decided", which is what stops one
    /// decision from being announced twice: an answer that came through a command has already
    /// claimed the row by the time the runtime's own "resolved" event arrives.
    ///
    /// The lookup decrypts the open rows of one conversation, because the sealed column cannot be
    /// compared in SQL. That is a handful of rows — a CLI blocks on one prompt at a time — and the
    /// alternative is storing the CLI's id in the clear, which §4.2 forbids.
    pub fn claim_by_internal_ref(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        internal_ref: &serde_json::Value,
    ) -> Result<Option<Claimed>, RuntimeError> {
        let open = self.pending(deployment_id, conversation_id)?;
        for permission_id in open {
            let stored = self.internal_ref(deployment_id, conversation_id, &permission_id)?;
            if stored.as_ref() != Some(internal_ref) {
                continue;
            }
            let (turn_id, option_id) = {
                let storage = self.ctx.storage()?;
                let row: (String, Option<Vec<u8>>) = storage
                    .conn()
                    .query_row(
                        "SELECT turn_id, options_blob FROM permissions
                          WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                        rusqlite::params![deployment_id, conversation_id, permission_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|e| sql("read permission", e))?;
                let options = open_options(&storage, deployment_id, &permission_id, row.1);
                // The app answered; which option it picked is not in the runtime's "resolved"
                // event, so the record says only that it was answered. `allow` is the first
                // offered option, and the decision the browser is told is what the CLI was
                // actually sent — the app's own dialog is the one that sent it.
                let option_id = options
                    .first()
                    .map(|o| o.option_id.clone())
                    .unwrap_or_else(|| "allow".to_string());
                (row.0, option_id)
            };

            let storage = self.ctx.storage()?;
            let changed = storage
                .conn()
                .execute(
                    "UPDATE permissions
                        SET decision = 'allow', option_id = ?4,
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                      WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3
                        AND decision IS NULL",
                    rusqlite::params![deployment_id, conversation_id, permission_id, option_id],
                )
                .map_err(|e| sql("claim permission locally", e))?;
            if changed == 0 {
                return Ok(None);
            }
            return Ok(Some(Claimed {
                permission_id,
                turn_id,
                option_id,
                decision: Decision::Allow,
            }));
        }
        Ok(None)
    }

    /// Closes the one open prompt whose sealed reference is `internal_ref`, as refused, and returns
    /// it — or `None` when it was already decided. For a prompt whose asker went away (the tool
    /// gate's waiting call was dropped or cancelled, plan P4 §1.5): the same conditional `UPDATE`
    /// as [`decide`](Self::decide), so an answer racing the close either wins or is told
    /// `permission_already_decided`.
    pub fn close_by_internal_ref(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        internal_ref: &serde_json::Value,
    ) -> Result<Option<Claimed>, RuntimeError> {
        for permission_id in self.pending(deployment_id, conversation_id)? {
            if self.internal_ref(deployment_id, conversation_id, &permission_id)?.as_ref() != Some(internal_ref) {
                continue;
            }
            let storage = self.ctx.storage()?;
            let turn_id: String = storage
                .conn()
                .query_row(
                    "SELECT turn_id FROM permissions
                      WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                    rusqlite::params![deployment_id, conversation_id, permission_id],
                    |row| row.get(0),
                )
                .map_err(|e| sql("read permission", e))?;
            let changed = storage
                .conn()
                .execute(
                    "UPDATE permissions
                        SET decision = 'deny', option_id = '',
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                      WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3
                        AND decision IS NULL",
                    rusqlite::params![deployment_id, conversation_id, permission_id],
                )
                .map_err(|e| sql("close permission", e))?;
            return Ok((changed == 1).then(|| Claimed {
                permission_id,
                turn_id,
                option_id: String::new(),
                decision: Decision::Deny,
            }));
        }
        Ok(None)
    }

    /// Closes every open prompt of one conversation as refused, and returns what was closed.
    ///
    /// For prompts nobody can answer any more: the turn that raised them ended, or the CLI process
    /// behind them is gone (IST-22). While prompts had an expiry, the 10-minute filter also hid these
    /// rows; without one they would stay open for good, each holding a box whose only possible
    /// answer reaches no one. The caller announces each with [`decided_event`](Self::decided_event)
    /// so every tab takes the box down.
    ///
    /// The same conditional `UPDATE … WHERE decision IS NULL` as [`decide`](Self::decide), so an
    /// answer racing the close is either the one that wins or is told `permission_already_decided`.
    pub fn close_pending(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<Claimed>, RuntimeError> {
        let open: Vec<(String, String)> = {
            let storage = self.ctx.storage()?;
            let mut stmt = storage
                .conn()
                .prepare(
                    "SELECT permission_id, turn_id FROM permissions
                      WHERE origin = ?1 AND conversation_id = ?2 AND decision IS NULL
                      ORDER BY rowid",
                )
                .map_err(|e| sql("prepare open permissions", e))?;
            let rows = stmt
                .query_map(rusqlite::params![deployment_id, conversation_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(|e| sql("read open permissions", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| sql("read open permissions", e))?;
            rows
        };
        let storage = self.ctx.storage()?;
        let mut closed = Vec::new();
        for (permission_id, turn_id) in open {
            let changed = storage
                .conn()
                .execute(
                    "UPDATE permissions
                        SET decision = 'deny', option_id = '',
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                      WHERE origin = ?1 AND conversation_id = ?2 AND permission_id = ?3
                        AND decision IS NULL",
                    rusqlite::params![deployment_id, conversation_id, permission_id],
                )
                .map_err(|e| sql("close permission", e))?;
            if changed == 1 {
                closed.push(Claimed {
                    permission_id,
                    turn_id,
                    option_id: String::new(),
                    decision: Decision::Deny,
                });
            }
        }
        Ok(closed)
    }

    /// Every `(deployment, conversation)` with an open prompt, across all servers.
    ///
    /// For start-up: no CLI child outlives the app, so a prompt still open when the app starts has
    /// nobody waiting for its answer, and [`close_pending`](Self::close_pending) closes it.
    pub fn conversations_with_open_prompts(&self) -> Result<Vec<(String, String)>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT DISTINCT origin, conversation_id FROM permissions
                  WHERE decision IS NULL",
            )
            .map_err(|e| sql("prepare open prompt conversations", e))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| sql("read open prompt conversations", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read open prompt conversations", e))?;
        Ok(rows)
    }

    /// Marks a prompt answered at this machine rather than through a command, and returns the
    /// `permission.decided` that tells the tabs.
    ///
    /// The app's own settings window can answer a prompt, and design §8 wants every tab to learn
    /// the outcome whoever produced it. `commandId` is empty because no command exists.
    pub fn decided_event(
        &self,
        conversation_id: &str,
        claimed: &Claimed,
        command_id: &str,
        decided_by: &str,
    ) -> InnerEvent {
        InnerEvent::PermissionDecided(PermissionDecided {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            permission_id: claimed.permission_id.clone(),
            turn_id: claimed.turn_id.clone(),
            decision: claimed.decision,
            option_id: claimed.option_id.clone(),
            decided_by: decided_by.to_string(),
            command_id: command_id.to_string(),
        })
    }

    /// Records an event on this conversation through the shared log.
    pub fn record(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        event: InnerEvent,
    ) -> Option<u64> {
        match EventLog::new(Arc::clone(&self.ctx)).record(deployment_id, conversation_id, event) {
            Ok(recorded) => Some(recorded.seq),
            Err(e) => {
                eprintln!("[relay] permission event not recorded: {e}");
                None
            }
        }
    }
}

fn decision_str(decision: Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Deny => "deny",
    }
}

fn sql(context: &str, e: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite {
        context: context.to_string(),
        source: e,
    })
}

/// A prompt's offered options, opened from `options_blob` (S-47). A blob that is missing, cannot be
/// opened or does not parse is no options — every answer to such a prompt is `OptionUnknown`.
fn open_options(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    permission_id: &str,
    blob: Option<Vec<u8>>,
) -> Vec<PermissionOption> {
    blob.and_then(|blob| {
        storage.decrypt_blob(PERMISSIONS_TABLE, "options_blob", &[deployment_id, permission_id], &blob).ok()
    })
    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    .unwrap_or_default()
}

/// `perm_` + 22 base64url characters = 128 bits (§1).
fn opaque_id() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("{PERMISSION_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
}

/// `requestHash` — base64url of `SHA-256` over the request as `serde_json` prints it.
///
/// `serde_json::Value` keeps object keys sorted (its map is a `BTreeMap` unless the
/// `preserve_order` feature is on, which this build does not enable), so the same request hashes
/// the same on both sides of a restart. The hash is what lets the browser show *what* it is
/// approving and lets the app check that the answer is to the question it asked.
pub fn hash_request(request: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(request).unwrap_or_else(|_| b"null".to_vec());
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// The `questions_blob` column read back: a bare array is `questions` (every row before `change`),
/// an object is `{ questions?, change? }`. A part that does not parse is left out, so the prompt is
/// drawn as before rather than failing the snapshot.
fn prompt_content(content: Option<serde_json::Value>) -> (Option<serde_json::Value>, Option<PermissionChange>) {
    match content {
        Some(questions @ serde_json::Value::Array(_)) => (Some(questions), None),
        Some(serde_json::Value::Object(mut parts)) => (
            parts.remove("questions").filter(|q| q.is_array()),
            parts.remove("change").and_then(|c| serde_json::from_value(c).ok()),
        ),
        _ => (None, None),
    }
}

/// What a prompt's request would change, from whichever runner raised it — `None` when it says
/// nothing that can be shown faithfully. Bounded as [`PermissionChange`] says.
///
/// - claude (`can_use_tool`): the tool's own input — see [`change_of`];
/// - codex (app-server): `fileChanges`, the `changes` of the `fileChange` item the approval names,
///   put there by the session — see [`super::codex::patch_of`];
/// - ACP (gemini): the one `diff` block of `toolCall.content` (`path`, `oldText` — null for a new
///   file — and `newText`). The ACP schema does not say whether the texts are the whole file or a
///   fragment, so a block with an `oldText` is an `edit` (true either way) and one without is a
///   `write` of a new file. A request with several blocks carries none.
pub fn change_of_request(tool_name: &str, request: &serde_json::Value) -> Option<PermissionChange> {
    if let Some(change) = change_of(tool_name, request.get("input")) {
        return Some(change);
    }
    if let Some(changes) = request.get("fileChanges") {
        let (path, diff) = super::codex::patch_of(changes)?;
        return Some(bounded_change(ChangeTool::Patch, path, None, &diff));
    }
    let content = request.get("toolCall")?.get("content")?.as_array()?;
    let mut diffs = content.iter().filter(|block| block.get("type").and_then(|v| v.as_str()) == Some("diff"));
    let (Some(block), None) = (diffs.next(), diffs.next()) else {
        return None;
    };
    let text = |key: &str| block.get(key).and_then(|v| v.as_str());
    let path = text("path").filter(|p| !p.is_empty())?.to_string();
    let new = text("newText")?;
    Some(match text("oldText").filter(|old| !old.is_empty()) {
        Some(old) => bounded_change(ChangeTool::Edit, path, Some(old), new),
        None => bounded_change(ChangeTool::Write, path, None, new),
    })
}

/// What a Claude Code `Write`, `Edit`, `MultiEdit` or `NotebookEdit` call would change, from the
/// tool's input. `None` for every other tool, for input of another shape, and for a notebook cell
/// being deleted (there is no text to show; the summary names the call).
///
/// - `Write` → `write`; `Edit` → `edit`;
/// - `Edit` with `replace_all` → `patch` of one hunk marked `모든 곳` — a bare old/new pair would
///   read as one occurrence;
/// - `MultiEdit` → `patch`, one hunk per edit in order, marked `편집 k/N` (and `모든 곳`);
/// - `NotebookEdit` → `patch` of the cell's new source, all added, its header saying which cell and
///   that the current source is not shown — the input does not carry it, and the app does not read
///   the notebook to find it.
///
/// A hunk's line numbers count from 1 within the edit, as an `edit`'s do on screen: the file's own
/// line numbers are not in the input.
pub fn change_of(tool_name: &str, input: Option<&serde_json::Value>) -> Option<PermissionChange> {
    let input = input?;
    let text = |key: &str| input.get(key).and_then(|v| v.as_str());
    if tool_name == "NotebookEdit" {
        let path = text("notebook_path").filter(|p| !p.is_empty())?.to_string();
        let cell = text("cell_id").unwrap_or("");
        let heading = match (text("edit_mode").unwrap_or("replace"), cell.is_empty()) {
            ("insert", true) => "맨 앞에 넣을 새 셀".to_string(),
            ("insert", false) => format!("셀 {cell} 다음에 넣을 새 셀"),
            ("replace", true) => "첫 셀의 새 내용 — 지금 내용은 보이지 않습니다".to_string(),
            ("replace", false) => format!("셀 {cell} 의 새 내용 — 지금 내용은 보이지 않습니다"),
            _ => return None,
        };
        let mut diff = String::new();
        push_hunk(&mut diff, "", text("new_source")?, &heading);
        return Some(bounded_change(ChangeTool::Patch, path, None, &diff));
    }
    let path = text("file_path").filter(|p| !p.is_empty())?.to_string();
    let every = |edit: &serde_json::Value| edit.get("replace_all").and_then(|v| v.as_bool()) == Some(true);
    match tool_name {
        "Write" => Some(bounded_change(ChangeTool::Write, path, None, text("content")?)),
        "Edit" if !every(input) => {
            Some(bounded_change(ChangeTool::Edit, path, Some(text("old_string")?), text("new_string")?))
        }
        "Edit" => {
            let mut diff = String::new();
            push_hunk(&mut diff, text("old_string")?, text("new_string")?, "모든 곳");
            Some(bounded_change(ChangeTool::Patch, path, None, &diff))
        }
        "MultiEdit" => {
            let edits = input.get("edits")?.as_array().filter(|edits| !edits.is_empty())?;
            let mut diff = String::new();
            for (i, edit) in edits.iter().enumerate() {
                let side = |key: &str| edit.get(key).and_then(|v| v.as_str());
                let mut heading = format!("편집 {}/{}", i + 1, edits.len());
                if every(edit) {
                    heading.push_str(" · 모든 곳");
                }
                push_hunk(&mut diff, side("old_string")?, side("new_string")?, &heading);
            }
            Some(bounded_change(ChangeTool::Patch, path, None, &diff))
        }
        _ => None,
    }
}

/// Appends one hunk replacing `old` by `new`: the lines both share at the start and at the end as
/// context, the rest removed and added, under `@@ -1,<old lines> +1,<new lines> @@ <heading>`
/// (`0,0` for a side with no lines, as a unified diff writes it).
pub(crate) fn push_hunk(out: &mut String, old: &str, new: &str, heading: &str) {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(x, y)| x == y).count();
    let start = |n: usize| usize::from(n > 0);
    out.push_str(&format!("@@ -{},{} +{},{} @@ {heading}\n", start(a.len()), a.len(), start(b.len()), b.len()));
    let mut line = |sign: char, text: &str| {
        out.push(sign);
        out.push_str(text);
        out.push('\n');
    };
    a[..head].iter().for_each(|t| line(' ', t));
    a[head..a.len() - tail].iter().for_each(|t| line('-', t));
    b[head..b.len() - tail].iter().for_each(|t| line('+', t));
    a[a.len() - tail..].iter().for_each(|t| line(' ', t));
}

/// A change with its texts bounded: each cut at [`MAX_CHANGE_TEXT_BYTES`] on a character boundary
/// and marked `truncated`; none carried when one is over [`MAX_CHANGE_RAW_BYTES`] or holds a NUL.
/// Every source of a change goes through it — a runner's request and an app tool's preview alike.
pub fn bounded_change(tool: ChangeTool, path: String, old: Option<&str>, new: &str) -> PermissionChange {
    let texts = || old.into_iter().chain(Some(new));
    let omitted = if texts().any(|t| t.len() > MAX_CHANGE_RAW_BYTES) {
        Some(ChangeOmitted::TooLarge)
    } else if texts().any(|t| t.contains('\0')) {
        Some(ChangeOmitted::Binary)
    } else {
        None
    };
    if omitted.is_some() {
        return PermissionChange { tool, path, old_text: None, new_text: None, truncated: false, omitted };
    }
    let mut truncated = false;
    let mut bound = |t: &str| {
        let (kept, cut) = cut_at_char_boundary(t, MAX_CHANGE_TEXT_BYTES);
        truncated |= cut;
        kept.to_string()
    };
    let old_text = old.map(&mut bound);
    let new_text = Some(bound(new));
    PermissionChange { tool, path, old_text, new_text, truncated, omitted: None }
}

/// The longest prefix of `text` that is at most `max` bytes and ends on a character boundary.
fn cut_at_char_boundary(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app's own account, which every elevation test that is not about accounts asks as.
    const ME: &str = crate::runtime::origins::LOCAL_ACCOUNT;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns::{self, ConversationRow};

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    fn table() -> (Arc<InMemoryRuntimeContext>, PermissionTable) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        for deployment in [A, B] {
            turns::create(
                ctx.as_ref(),
                &ConversationRow {
                    deployment_id: deployment.into(),
                    conversation_id: CONV.into(),
                    run_path: "resident".into(),
                    revision: 1,
                    generation: 1,
                },
            )
            .expect("create conversation");
        }
        let table = PermissionTable::new(ctx.clone() as Arc<dyn RuntimeContext>);
        (ctx, table)
    }

    fn options() -> Vec<PermissionOption> {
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

    fn raised() -> RaisedPermission {
        RaisedPermission {
            turn_id: "turn_1".into(),
            tool_name: "Bash".into(),
            summary: "git status".into(),
            options: options(),
            internal_ref: serde_json::json!("req-42"),
            request: serde_json::json!({ "toolName": "Bash", "input": { "command": "git status" } }),
            change: None,
            gate: Gate::Page,
        }
    }

    fn asked(tool: &str, input: serde_json::Value) -> RaisedPermission {
        RaisedPermission {
            tool_name: tool.into(),
            summary: "todo.md".into(),
            request: serde_json::json!({ "toolName": tool, "input": input }),
            ..raised()
        }
    }

    /// A write or edit prompt carries what it would change, on the event and in the snapshot's
    /// record (sealed in the row with the rest of the prompt); every other prompt carries nothing.
    #[test]
    fn an_edit_or_write_prompt_carries_its_change_on_the_event_and_in_the_snapshot() {
        let (_ctx, table) = table();
        let edit = asked("Edit", serde_json::json!({ "file_path": "/w/todo.md", "old_string": "a", "new_string": "b" }));
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, edit).expect("raise") else { panic!() };
        let change = event.change.clone().expect("a change");
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({ "tool": "edit", "path": "/w/todo.md", "oldText": "a", "newText": "b" })
        );
        let write = asked("Write", serde_json::json!({ "file_path": "/w/new.md", "content": "whole file" }));
        let InnerEvent::PermissionRequested(written) = table.raise(A, CONV, write).expect("raise") else { panic!() };
        assert_eq!(
            serde_json::to_value(written.change.as_ref().unwrap()).unwrap(),
            serde_json::json!({ "tool": "write", "path": "/w/new.md", "newText": "whole file" }),
            "a write carries the new file only"
        );
        let InnerEvent::PermissionRequested(bash) = table.raise(A, CONV, raised()).expect("raise") else { panic!() };
        assert!(bash.change.is_none());

        let records = table.pending_records(A, CONV).expect("records");
        assert_eq!(records[0].change, Some(change));
        assert_eq!(records[1].change, written.change);
        assert!(records[2].change.is_none() && records[2].questions.is_none());
    }

    /// The bounds: a char-boundary cut at 64 KiB marked `truncated`; over 1 MiB or a NUL carries no
    /// text; `replace_all`, other tools and other shapes carry nothing.
    #[test]
    fn a_change_is_bounded_marked_and_left_out_where_it_would_mislead() {
        let edit = |old: &str, new: &str| serde_json::json!({ "file_path": "/w/f", "old_string": old, "new_string": new });
        // 3-byte characters, so 64 KiB does not fall on a boundary.
        let long = "가".repeat(MAX_CHANGE_TEXT_BYTES / 3 + 10);
        let c = change_of("Edit", Some(&edit("x", &long))).unwrap();
        let kept = c.new_text.as_deref().unwrap();
        assert!(c.truncated && kept.len() <= MAX_CHANGE_TEXT_BYTES && long.starts_with(kept), "{}", kept.len());
        assert_eq!(kept.len(), MAX_CHANGE_TEXT_BYTES / 3 * 3);
        assert_eq!(c.old_text.as_deref(), Some("x"));

        let huge = "a".repeat(MAX_CHANGE_RAW_BYTES + 1);
        let c = change_of("Write", Some(&serde_json::json!({ "file_path": "/w/f", "content": huge }))).unwrap();
        assert_eq!((c.omitted, c.old_text, c.new_text, c.truncated), (Some(ChangeOmitted::TooLarge), None, None, false));
        let c = change_of("Edit", Some(&edit("ok", "bin\0ary"))).unwrap();
        assert_eq!((c.omitted, c.old_text, c.new_text), (Some(ChangeOmitted::Binary), None, None));

        // Without `edits` / `notebook_path` these are of another shape (their own test is below).
        for tool in ["MultiEdit", "NotebookEdit", "Bash", "mcp__x__add_item"] {
            assert!(change_of(tool, Some(&edit("a", "b"))).is_none(), "{tool}");
        }
        assert!(change_of("Write", Some(&serde_json::json!({ "file_path": "", "content": "x" }))).is_none());
        assert!(change_of("Edit", Some(&serde_json::json!({ "file_path": "/w/f", "new_string": "b" }))).is_none());
        assert!(change_of("Write", None).is_none());
    }

    /// S-48: claude's other edits as a `patch` — `replace_all` marked as every occurrence, a
    /// `MultiEdit` one hunk per edit, a notebook cell's new source with its current one said to be
    /// unshown; a deleted cell and an edit of another shape carry nothing.
    #[test]
    fn claude_s_other_edits_carry_a_patch_that_says_what_it_is() {
        let every = change_of("Edit", Some(&serde_json::json!({
            "file_path": "/w/f", "old_string": "let a = 1;", "new_string": "let a = 2;", "replace_all": true,
        })))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&every).unwrap(),
            serde_json::json!({ "tool": "patch", "path": "/w/f", "newText": "@@ -1,1 +1,1 @@ 모든 곳\n-let a = 1;\n+let a = 2;\n" })
        );

        let multi = change_of("MultiEdit", Some(&serde_json::json!({ "file_path": "/w/f", "edits": [
            { "old_string": "fn a() {\n    1\n}", "new_string": "fn a() {\n    2\n}" },
            { "old_string": "x", "new_string": "y", "replace_all": true },
            { "old_string": "", "new_string": "added" },
        ] })))
        .unwrap();
        assert_eq!((multi.tool, multi.path.as_str(), multi.old_text.as_deref()), (ChangeTool::Patch, "/w/f", None));
        assert_eq!(
            multi.new_text.as_deref(),
            Some(concat!(
                "@@ -1,3 +1,3 @@ 편집 1/3\n fn a() {\n-    1\n+    2\n }\n",
                "@@ -1,1 +1,1 @@ 편집 2/3 · 모든 곳\n-x\n+y\n",
                "@@ -0,0 +1,1 @@ 편집 3/3\n+added\n",
            ))
        );
        let broken = serde_json::json!({ "file_path": "/w/f", "edits": [{ "old_string": "a", "new_string": "b" }, { "old_string": "c" }] });
        assert!(change_of("MultiEdit", Some(&broken)).is_none(), "one edit of another shape: nothing rather than part");
        assert!(change_of("MultiEdit", Some(&serde_json::json!({ "file_path": "/w/f", "edits": [] }))).is_none());

        let cell = |mode: &str| serde_json::json!({ "notebook_path": "/w/n.ipynb", "cell_id": "c2", "new_source": "print(1)\nprint(2)", "edit_mode": mode });
        let replaced = change_of("NotebookEdit", Some(&cell("replace"))).unwrap();
        assert_eq!(
            (replaced.tool, replaced.path.as_str(), replaced.new_text.as_deref()),
            (ChangeTool::Patch, "/w/n.ipynb", Some("@@ -0,0 +1,2 @@ 셀 c2 의 새 내용 — 지금 내용은 보이지 않습니다\n+print(1)\n+print(2)\n"))
        );
        let inserted = change_of("NotebookEdit", Some(&cell("insert"))).unwrap();
        assert!(inserted.new_text.unwrap().starts_with("@@ -0,0 +1,2 @@ 셀 c2 다음에 넣을 새 셀\n"));
        assert!(change_of("NotebookEdit", Some(&cell("delete"))).is_none());

        // The same bounds as every change: a patch is one text.
        let huge = "a".repeat(MAX_CHANGE_RAW_BYTES);
        let big = change_of("Edit", Some(&serde_json::json!({ "file_path": "/w/f", "old_string": "a", "new_string": huge, "replace_all": true }))).unwrap();
        assert_eq!((big.omitted, big.new_text), (Some(ChangeOmitted::TooLarge), None));
    }

    /// S-48: gemini's (ACP) one `diff` block — an `oldText` makes an `edit`, none (a new file) a
    /// `write`; several blocks carry nothing. codex's file change — the item's `changes` the
    /// session attached as `fileChanges` — as one patch.
    #[test]
    fn an_acp_diff_and_a_codex_file_change_carry_their_change() {
        let acp = |content: serde_json::Value| {
            serde_json::json!({ "sessionId": "s", "toolCall": { "toolCallId": "t", "title": "Edit", "kind": "edit", "content": content } })
        };
        let edit = change_of_request("tool", &acp(serde_json::json!([
            { "type": "content", "content": { "type": "text", "text": "why" } },
            { "type": "diff", "path": "/w/a.ts", "oldText": "a\nb\n", "newText": "a\nc\n" },
        ])))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&edit).unwrap(),
            serde_json::json!({ "tool": "edit", "path": "/w/a.ts", "oldText": "a\nb\n", "newText": "a\nc\n" })
        );
        for old in [serde_json::Value::Null, serde_json::json!("")] {
            let new_file = change_of_request("tool", &acp(serde_json::json!([{ "type": "diff", "path": "/w/n.ts", "oldText": old, "newText": "x" }]))).unwrap();
            assert_eq!((new_file.tool, new_file.old_text, new_file.new_text.as_deref()), (ChangeTool::Write, None, Some("x")));
        }
        let two = serde_json::json!({ "type": "diff", "path": "/w/a", "newText": "x" });
        assert!(change_of_request("tool", &acp(serde_json::json!([two.clone(), two]))).is_none());
        assert!(change_of_request("tool", &acp(serde_json::json!([{ "type": "diff", "path": "", "newText": "x" }]))).is_none());

        let codex = serde_json::json!({ "toolCall": { "title": "파일 변경", "kind": "item/fileChange/requestApproval" }, "itemId": "i",
            "fileChanges": [{ "path": "/w/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "@@ -1 +1 @@\n-a\n+b\n" }] });
        let patch = change_of_request("tool", &codex).unwrap();
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            serde_json::json!({ "tool": "patch", "path": "/w/a.rs", "newText": "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n" })
        );
        // An approval whose item was never seen carries nothing, as before.
        assert!(change_of_request("tool", &serde_json::json!({ "toolCall": { "title": "파일 변경" }, "itemId": "i" })).is_none());
    }

    /// A row written before `change` (a bare `questions` array) reads back as it did.
    #[test]
    fn a_stored_question_array_still_reads_as_questions() {
        let q = serde_json::json!([{ "question": "?" }]);
        assert_eq!(prompt_content(Some(q.clone())), (Some(q), None));
        assert_eq!(prompt_content(Some(serde_json::json!({ "change": { "tool": "nope" } }))), (None, None));
    }

    /// An `AskUserQuestion` prompt carries its choices on the event and again in the snapshot's
    /// record, so a tab opened after the question draws them too. Before, both said only 허용/거부.
    #[test]
    fn a_question_keeps_its_choices_on_the_event_and_in_the_snapshot() {
        let (_ctx, table) = table();
        let questions = serde_json::json!([{
            "question": "어떻게 할까요?",
            "options": [{ "label": "버리고 삭제" }, { "label": "커밋 후 삭제" }],
        }]);
        let mut asked = raised();
        asked.tool_name = "AskUserQuestion".into();
        asked.request = serde_json::json!({ "toolName": "AskUserQuestion", "questions": questions.clone() });
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, asked).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert_eq!(event.questions.as_ref(), Some(&questions));

        let records = table.pending_records(A, CONV).expect("pending");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].questions.as_ref(), Some(&questions));
    }

    /// The negative control: an ordinary prompt has no questions anywhere, so its wire shape and
    /// every recorded fixture stay as they were.
    #[test]
    fn an_ordinary_prompt_has_no_questions() {
        let (_ctx, table) = table();
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, raised()).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert!(event.questions.is_none());
        assert!(table.pending_records(A, CONV).expect("pending")[0].questions.is_none());
    }

    fn raise(table: &PermissionTable, deployment: &str) -> (String, String) {
        let event = table.raise(deployment, CONV, raised()).expect("raise");
        let InnerEvent::PermissionRequested(e) = &event else {
            panic!("permission.requested");
        };
        (e.permission_id.clone(), e.request_hash.clone())
    }

    #[test]
    fn the_raised_event_carries_the_opaque_id_and_never_the_cli_request_id() {
        let (_ctx, table) = table();
        let event = table.raise(A, CONV, raised()).expect("raise");
        let json = serde_json::to_string(&event).expect("serialise");

        assert!(json.contains("perm_"), "{json}");
        assert!(
            !json.contains("req-42"),
            "§4.2: the CLI's own request id must not travel: {json}"
        );
        assert!(!json.contains("git status") || json.contains("summary"));
    }

    #[test]
    fn the_cli_request_id_comes_back_only_through_the_table() {
        let (_ctx, table) = table();
        let (permission_id, _) = raise(&table, A);
        assert_eq!(
            table.internal_ref(A, CONV, &permission_id).expect("ref"),
            Some(serde_json::json!("req-42"))
        );
        // D8, and the conversation check: the same id under another server or another
        // conversation is not found at all.
        assert_eq!(table.internal_ref(B, CONV, &permission_id).expect("ref"), None);
        assert_eq!(
            table.internal_ref(A, "conv_other", &permission_id).expect("ref"),
            None
        );
    }

    #[test]
    fn the_first_answer_wins_and_the_second_is_told_so() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);

        let claimed = table
            .decide(A, CONV, &permission_id, &hash, "turn_1", "allow", Decision::Allow, Elevation::None)
            .expect("first answer");
        assert_eq!(claimed.option_id, "allow");

        let again = table.decide(A, CONV, &permission_id, &hash, "turn_1", "deny", Decision::Deny, Elevation::None);
        assert_eq!(again, Err(PermissionError::AlreadyDecided));
        assert_eq!(
            again.unwrap_err().code(),
            reject::PERMISSION_ALREADY_DECIDED
        );
    }

    #[test]
    fn an_option_that_was_never_offered_is_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(A, CONV, &permission_id, &hash, "turn_1", "allow_always", Decision::Allow, Elevation::None),
            Err(PermissionError::OptionUnknown)
        );
        // And the prompt is still open afterwards — a refused answer is not an answer.
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![permission_id]);
    }

    #[test]
    fn a_changed_request_hash_or_turn_is_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(A, CONV, &permission_id, "not-the-hash", "turn_1", "allow", Decision::Allow, Elevation::None),
            Err(PermissionError::Mismatch)
        );
        assert_eq!(
            table.decide(A, CONV, &permission_id, &hash, "turn_9", "allow", Decision::Allow, Elevation::None),
            Err(PermissionError::Mismatch)
        );
    }

    /// IST-22: a prompt waits until it is answered. A day later it is still pending, still in the
    /// snapshot with no expiry, and the answer is still accepted.
    #[test]
    fn a_prompt_can_still_be_answered_after_any_amount_of_time() {
        let (ctx, table) = table();
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, raised()).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert_eq!(event.expires_at_ms, 0, "0 is \"no expiry\" on the wire");

        ctx.advance_ms(24 * 60 * 60 * 1000);
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![event.permission_id.clone()]);
        assert_eq!(table.pending_records(A, CONV).expect("records")[0].expires_at_ms, 0);
        table
            .decide(A, CONV, &event.permission_id, &event.request_hash, "turn_1", "allow", Decision::Allow, Elevation::None)
            .expect("a late answer is still an answer");
    }

    /// A prompt nobody can answer any more is closed as refused, once, and only in its own
    /// conversation and server.
    #[test]
    fn closing_refuses_the_open_prompts_of_one_conversation_only() {
        let (_ctx, table) = table();
        let (open_a, hash_a) = raise(&table, A);
        let (answered_a, answered_hash) = raise(&table, A);
        let (open_b, _) = raise(&table, B);
        table
            .decide(A, CONV, &answered_a, &answered_hash, "turn_1", "allow", Decision::Allow, Elevation::None)
            .expect("answer");

        let closed = table.close_pending(A, CONV).expect("close");
        assert_eq!(closed.len(), 1, "the answered prompt is not closed again");
        assert_eq!(closed[0].permission_id, open_a);
        assert_eq!(closed[0].decision, Decision::Deny);
        assert!(table.pending(A, CONV).expect("pending").is_empty());
        assert_eq!(table.pending(B, CONV).expect("pending"), vec![open_b]);

        // A closed prompt is decided: an answer racing the close is told so.
        assert_eq!(
            table.decide(A, CONV, &open_a, &hash_a, "turn_1", "allow", Decision::Allow, Elevation::None),
            Err(PermissionError::AlreadyDecided)
        );
        assert!(table.close_pending(A, CONV).expect("close").is_empty());
        assert_eq!(
            table.conversations_with_open_prompts().expect("open"),
            vec![(B.to_string(), CONV.to_string())]
        );
    }

    #[test]
    fn a_prompt_of_another_server_is_not_found_rather_than_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(B, CONV, &permission_id, &hash, "turn_1", "allow", Decision::Allow, Elevation::None),
            Err(PermissionError::NotFound)
        );
        // A's prompt is untouched by B's attempt.
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![permission_id]);
    }

    #[test]
    fn answering_clears_it_from_the_pending_list() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        table
            .decide(A, CONV, &permission_id, &hash, "turn_1", "deny", Decision::Deny, Elevation::None)
            .expect("answer");
        assert!(table.pending(A, CONV).expect("pending").is_empty());
    }

    #[test]
    fn the_hash_is_over_the_request_and_changes_with_it() {
        let one = hash_request(&serde_json::json!({ "a": 1, "b": 2 }));
        // Same content, written in the other order: `serde_json::Value` sorts its keys, so the
        // hash a browser echoes cannot depend on how the CLI happened to print the request.
        let same = hash_request(&serde_json::json!({ "b": 2, "a": 1 }));
        let other = hash_request(&serde_json::json!({ "a": 1, "b": 3 }));
        assert_eq!(one, same);
        assert_ne!(one, other);
        assert_eq!(one.len(), 43, "base64url of 32 bytes, no padding");
    }

    fn raise_gated(table: &PermissionTable, gate: Gate) -> (String, String) {
        let mut asked = raised();
        asked.gate = gate;
        let InnerEvent::PermissionRequested(e) = table.raise(A, CONV, asked).expect("raise") else {
            panic!("permission.requested");
        };
        (e.permission_id, e.request_hash)
    }

    /// S-01, security review §4.1: the page may refuse any prompt it may see an answer button for,
    /// and approve only the read-only ones.
    #[test]
    fn the_page_may_refuse_any_prompt_and_approve_only_a_read_only_one() {
        let (_ctx, table) = table();
        let answer = |gate: Gate, option: &str, decision: Decision| {
            let (id, hash) = raise_gated(&table, gate);
            table.decide(A, CONV, &id, &hash, "turn_1", option, decision, Elevation::None)
        };

        assert!(answer(Gate::Page, "allow", Decision::Allow).is_ok());
        assert!(answer(Gate::Page, "deny", Decision::Deny).is_ok());
        assert!(answer(Gate::Elevated, "deny", Decision::Deny).is_ok(), "a refusal needs nothing");
        assert_eq!(
            answer(Gate::Elevated, "allow", Decision::Allow),
            Err(PermissionError::NeedsElevation)
        );
        // The decision is what counts, not which option it names: an allow naming the deny option
        // is still an allow.
        assert_eq!(
            answer(Gate::Elevated, "deny", Decision::Allow),
            Err(PermissionError::NeedsElevation)
        );
        assert_eq!(answer(Gate::NativeOnly, "deny", Decision::Deny), Err(PermissionError::NativeOnly));

        // A refused approval is not an answer: the prompt is still open.
        let (id, hash) = raise_gated(&table, Gate::Elevated);
        let _ = table.decide(A, CONV, &id, &hash, "turn_1", "allow", Decision::Allow, Elevation::None);
        assert!(table.pending(A, CONV).expect("pending").contains(&id));
        // And the wire flag stays "native-only": an elevated prompt has an approve button.
        let records = table.pending_records(A, CONV).expect("records");
        let record = records.iter().find(|r| r.permission_id == id).expect("listed");
        assert!(!record.native, "{record:?}");
    }

    #[test]
    fn an_elevated_conversation_lets_the_page_approve_a_write_tool() {
        let (_ctx, table) = table();
        for elevation in [Elevation::Approve, Elevation::Bypass] {
            let (id, hash) = raise_gated(&table, Gate::Elevated);
            let claimed = table
                .decide(A, CONV, &id, &hash, "turn_1", "allow", Decision::Allow, elevation)
                .expect("an elevated page approves");
            assert_eq!(claimed.decision, Decision::Allow);
        }
        // No elevation reaches past this computer's own dialog.
        let (id, hash) = raise_gated(&table, Gate::NativeOnly);
        assert_eq!(
            table.decide(A, CONV, &id, &hash, "turn_1", "allow", Decision::Allow, Elevation::Bypass),
            Err(PermissionError::NativeOnly)
        );
        // A value this build never writes is read as the strictest gate.
        assert_eq!(Gate::from_column(7), Gate::NativeOnly);
        assert_eq!(Gate::from_column(-1), Gate::NativeOnly);
    }

    /// The allow-list, by table: claude (stream-json) tool names, ACP kinds, codex methods, MCP
    /// tools and questions.
    #[test]
    fn which_requests_the_page_may_approve() {
        let claude = |tool: &str| {
            serde_json::json!({ "toolName": tool, "input": {}, "toolCall": { "title": tool, "kind": "other" },
                "options": [{ "optionId": "allow", "kind": "allow_once" }, { "optionId": "deny", "kind": "reject_once" }] })
        };
        assert_eq!(gate_for(&claude("TodoWrite")), Gate::Page);
        // Claude asks for a read only when the path is outside the working folders, so a read the
        // page approved alone would be exactly a read of the keys and secrets elsewhere.
        for tool in [
            "Read", "Glob", "Grep", "LS", "NotebookRead", "Bash", "Write", "Edit", "MultiEdit", "NotebookEdit", "WebFetch", "WebSearch", "ExitPlanMode",
            "Task", "KillShell", "mcp__tracker__search_issues", "mcp__fs__read_file", "read", "Unknown", "",
        ] {
            assert_eq!(gate_for(&claude(tool)), Gate::Elevated, "{tool}");
        }

        // ACP: no kind is the page's alone — `read` reaches outside the working folder, `search`
        // includes web search (data going out) and `think` may write the agent's memory.
        let acp = |kind: &str| serde_json::json!({ "toolCall": { "title": "x", "kind": kind },
            "options": [{ "optionId": "allow_once", "kind": "allow_once" }] });
        for kind in ["read", "search", "think", "edit", "delete", "move", "execute", "fetch", "switch_mode", "other", "Read", ""] {
            assert_eq!(gate_for(&acp(kind)), Gate::Elevated, "{kind}");
        }
        // The page's tool name means nothing outside stream-json's `other`.
        assert_eq!(
            gate_for(&serde_json::json!({ "toolName": "TodoWrite", "toolCall": { "kind": "execute" } })),
            Gate::Elevated
        );
        assert_eq!(gate_for(&serde_json::json!({ "toolName": "TodoWrite" })), Gate::Elevated);

        // Codex: both approval methods and MCP elicitation.
        for method in [
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval",
            "mcpServer/elicitation/request",
        ] {
            assert_eq!(gate_for(&acp(method)), Gate::Elevated, "{method}");
        }

        // A question put to the user is the page's to answer.
        assert_eq!(
            gate_for(&serde_json::json!({ "toolName": "AskUserQuestion", "questions": [{ "question": "?" }],
                "toolCall": { "kind": "other" } })),
            Gate::Page
        );
        // `questions` copied from some other tool's input is not a question: the model writes tool
        // input, so a write or exec tool must not become the page's by carrying that key.
        for tool in ["Bash", "Write", "mcp__any__run"] {
            assert_eq!(
                gate_for(&serde_json::json!({ "toolName": tool, "questions": [{ "question": "?" }],
                    "toolCall": { "kind": "other" } })),
                Gate::Elevated,
                "{tool}"
            );
        }
        // `questions` that is not a list is not a question.
        assert_eq!(
            gate_for(&serde_json::json!({ "toolName": "AskUserQuestion", "questions": "x", "toolCall": { "kind": "other" } })),
            Gate::Elevated
        );

        // Native-only wins over every other reading, as before.
        let mut native = claude("Read");
        native["native"] = serde_json::json!(true);
        assert_eq!(gate_for(&native), Gate::NativeOnly);
        assert_eq!(
            gate_for(&serde_json::json!({ "toolCall": { "kind": "read" },
                "options": [{ "optionId": "x", "kind": "native" }] })),
            Gate::NativeOnly
        );
    }

    /// A yes recorded the way the command core records one: the generation read for the key's
    /// account and runner, then the grant.
    fn granted(table: &Elevations, grant: &GrantKey, conversation: &str, level: Elevation) -> bool {
        let generation = table.grant_generation(&grant.deployment_id, &grant.account, &grant.runner_id, conversation);
        table.grant(grant, conversation, level, generation)
    }

    /// S-01, owner decision 2026-12-01: a grant is held per (origin, account, runner, folder, grant
    /// key), for every conversation of that account, and nowhere else. A conversation's stop or
    /// remove (`end`) leaves it; the origin's removal, the account's end, the runner's edit and
    /// 전체 작업 중단 end it. The core-level half is
    /// `tests/remote_permissions.rs::a_server_grant_is_the_runners_on_that_origin`.
    #[test]
    fn a_grant_belongs_to_a_runner_of_one_account_of_one_origin() {
        const DIR: &str = "/work/docs";
        let table = Elevations::new();
        let of = |d: &str, r: &str| GrantKey::new(d, None, r, DIR, "default");
        let grant = |d, c, r, level| assert!(granted(&table, &of(d, r), c, level));
        assert_eq!(table.level(&of(A, "rnr_a")), Elevation::None);

        grant(A, CONV, "rnr_a", Elevation::Approve);
        assert_eq!(table.level(&of(A, "rnr_a")), Elevation::Approve);
        assert_eq!(table.level(&of(A, "rnr_b")), Elevation::None, "another runner");
        assert_eq!(table.level(&of(B, "rnr_a")), Elevation::None, "the same runner on another origin");
        assert!(table.holds(A) && !table.holds(B));

        // A grant never lowers what is held.
        grant(A, CONV, "rnr_a", Elevation::Bypass);
        grant(A, "conv_other", "rnr_a", Elevation::Approve);
        assert_eq!(table.level(&of(A, "rnr_a")), Elevation::Bypass);

        // A stop or remove of a conversation is not the runner's end.
        table.end(A, CONV);
        assert_eq!(table.level(&of(A, "rnr_a")), Elevation::Bypass);

        grant(A, CONV, "rnr_b", Elevation::Approve);
        table.end_runner("rnr_a");
        assert_eq!(table.level(&of(A, "rnr_a")), Elevation::None, "an edited runner is not the one asked about");
        assert_eq!(table.level(&of(A, "rnr_b")), Elevation::Approve);

        grant(B, CONV, "rnr_b", Elevation::Approve);
        table.end_origin(A);
        assert_eq!(table.level(&of(A, "rnr_b")), Elevation::None, "a removed origin holds nothing");
        assert_eq!(table.level(&of(B, "rnr_b")), Elevation::Approve);

        grant(A, CONV, "rnr_b", Elevation::Approve);
        table.end_all();
        assert_eq!(table.level(&of(A, "rnr_b")), Elevation::None);
        assert_eq!(table.level(&of(B, "rnr_b")), Elevation::None);
    }

    /// Two accounts of one origin: a yes one account got is not the other's, ending one account
    /// leaves the other's, and no account and the app's own account are the same key.
    #[test]
    fn a_grant_is_one_accounts_and_ends_with_that_account() {
        use crate::runtime::origins::LOCAL_ACCOUNT;
        let table = Elevations::new();
        let of = |who: Option<&str>| GrantKey::new(A, who, "rnr_a", "/w", "bypassPermissions");
        assert!(granted(&table, &of(Some("alice")), CONV, Elevation::Bypass));
        assert_eq!(table.level(&of(Some("alice"))), Elevation::Bypass);
        assert_eq!(table.level(&of(Some("bob"))), Elevation::None, "another account of the same origin");
        assert_eq!(table.level(&of(None)), Elevation::None, "the app's own account");
        assert_eq!(of(None), of(Some("")), "an empty account is no account");
        assert_eq!(of(None), of(Some(LOCAL_ACCOUNT)));

        assert!(granted(&table, &of(Some("bob")), "conv_bob", Elevation::Approve));
        table.end_account(A, Some("alice"));
        assert_eq!(table.level(&of(Some("alice"))), Elevation::None, "alice's connection ended");
        assert_eq!(table.level(&of(Some("bob"))), Elevation::Approve, "bob's stays");
        table.end_account(B, Some("bob"));
        assert_eq!(table.level(&of(Some("bob"))), Elevation::Approve, "the same account name on another origin");
    }

    /// The baseline: the app's own screens hold `Bypass` — the bundled page, and a Standalone
    /// origin only while it is the running server's — and every other origin nothing.
    #[test]
    fn only_the_apps_own_screens_start_at_bypass() {
        use crate::runtime::origins::{ensure_origin, BUNDLED_ORIGIN, LOCAL_ACCOUNT};
        let ctx = InMemoryRuntimeContext::new();
        ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "app").unwrap();
        ensure_origin(&ctx, A, TrustKind::Server, "A").unwrap();
        ensure_origin(&ctx, B, TrustKind::Standalone, "B").unwrap();
        assert_eq!(baseline(&ctx, BUNDLED_ORIGIN, None), Elevation::Bypass);
        assert_eq!(baseline(&ctx, A, None), Elevation::None);
        assert_eq!(baseline(&ctx, B, None), Elevation::None, "a Standalone origin whose server is not running");
        ctx.set_standalone_live(B, true);
        assert_eq!(baseline(&ctx, B, None), Elevation::Bypass);
        ctx.set_standalone_live(A, true);
        assert_eq!(baseline(&ctx, A, None), Elevation::None, "liveness does not make a server origin the app's");
        assert_eq!(baseline(&ctx, "https://never.example.test", None), Elevation::None, "no row");
        // Only the app's own account holds it (second security review M-A): a page acting as a
        // server account — a browser approved outside an app window, say — starts at nothing on
        // the app's own origins too.
        assert_eq!(baseline(&ctx, BUNDLED_ORIGIN, Some(LOCAL_ACCOUNT)), Elevation::Bypass);
        assert_eq!(baseline(&ctx, BUNDLED_ORIGIN, Some("alice")), Elevation::None);
        assert_eq!(baseline(&ctx, B, Some("alice")), Elevation::None, "a live Standalone origin, another account");
        assert_eq!(baseline(&ctx, B, Some("")), Elevation::Bypass, "an empty account is the app's own");
    }

    /// P2 verify P-1, P-2. A grant is for the folder the question named and holds nowhere else. A
    /// yes that comes after the asking conversation was ended — by its stop or remove, the origin's
    /// removal, the account's end, the runner's edit or 전체 작업 중단 — while the question was up
    /// grants nothing.
    #[test]
    fn a_grant_is_for_one_folder_and_not_after_its_conversation_ended() {
        let table = Elevations::new();
        let docs = GrantKey::new(A, Some("alice"), "rnr_a", "/work/docs", "default");
        let secret = GrantKey::new(A, Some("alice"), "rnr_a", "/work/secret", "default");
        assert!(granted(&table, &docs, CONV, Elevation::Bypass));
        assert_eq!(table.level(&docs), Elevation::Bypass);
        assert_eq!(table.level(&secret), Elevation::None, "another folder");
        assert_eq!(
            table.level(&GrantKey::new(A, Some("alice"), "rnr_a", "/work/docs", "plan")),
            Elevation::None,
            "another mode"
        );

        let table = Elevations::new();
        let asked = |t: &Elevations| t.grant_generation(A, "alice", "rnr_a", CONV);
        for end in [
            &(|t: &Elevations| t.end(A, CONV)) as &dyn Fn(&Elevations),
            &|t: &Elevations| t.end_origin(A),
            &|t: &Elevations| t.end_account(A, Some("alice")),
            &|t: &Elevations| t.end_runner("rnr_a"),
            &|t: &Elevations| t.end_all(),
        ] {
            let asked_at = asked(&table);
            end(&table); // while the question is on screen
            assert!(!table.grant(&docs, CONV, Elevation::Bypass, asked_at));
            assert!(!table.holds(A), "nothing granted");
        }
        // Another conversation's stop, another origin's removal, another account's end and another
        // runner's edit change nothing for this one's question.
        let asked_at = asked(&table);
        table.end(A, "conv_other");
        table.end(B, CONV);
        table.end_origin(B);
        table.end_account(A, Some("bob"));
        table.end_runner("rnr_b");
        assert!(table.grant(&docs, CONV, Elevation::Approve, asked_at));
    }

    /// A refusal quiets the account on its origin for [`REFUSAL_COOLDOWN`], not just the
    /// conversation it was asked in: a page that opens conversation after conversation must not get
    /// a window each time. Another account of the origin is not quieted by it.
    #[test]
    fn a_refused_elevation_is_not_asked_again_at_once() {
        let table = Elevations::new();
        let t0 = Instant::now();
        table.refuse(A, ME, Elevation::Approve, t0);

        let soon = t0 + Duration::from_secs(1);
        assert!(table.recently_refused(A, ME, Elevation::Approve, soon));
        assert!(table.recently_refused(A, ME, Elevation::Bypass, soon), "a larger ask too");
        assert!(!table.recently_refused(B, ME, Elevation::Approve, soon), "another origin");
        assert!(!table.recently_refused(A, "alice", Elevation::Approve, soon), "another account of the origin");
        assert!(!table.recently_refused(A, ME, Elevation::Approve, t0 + REFUSAL_COOLDOWN));

        // A refused bypass does not stop the smaller question.
        table.refuse(B, ME, Elevation::Bypass, t0);
        assert!(!table.recently_refused(B, ME, Elevation::Approve, soon));
        assert!(table.recently_refused(B, ME, Elevation::Bypass, soon));

        // Neither a yes for one runner nor a stop lifts it: a page cannot stop a conversation,
        // start a new one and be asked again. 전체 작업 중단 at this computer does.
        let grant = GrantKey::new(B, None, "rnr_a", "/w", "default");
        assert!(granted(&table, &grant, CONV, Elevation::Approve));
        table.end(B, CONV);
        assert!(table.recently_refused(B, ME, Elevation::Bypass, soon));
        table.end_all();
        assert!(!table.recently_refused(B, ME, Elevation::Bypass, soon));
        assert!(!table.recently_refused(A, ME, Elevation::Approve, soon));
    }

    /// One question in flight per account of an origin. The marker goes when the asker lets go of it, a panic
    /// included.
    #[test]
    fn one_elevation_question_at_a_time_per_origin() {
        let table = Arc::new(Elevations::new());
        let first = table.begin_ask(A, ME).expect("nothing is being asked yet");
        assert!(table.begin_ask(A, ME).is_none(), "a second question from the same origin");
        assert!(table.begin_ask(B, ME).is_some(), "another origin asks on its own");
        assert!(table.begin_ask(A, "alice").is_some(), "another account of the origin asks on its own");
        drop(first);
        assert!(table.begin_ask(A, ME).is_some(), "released");

        let held = Arc::clone(&table);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _asking = held.begin_ask(A, ME).expect("free");
            panic!("the asker failed");
        }));
        assert!(unwound.is_err());
        assert!(table.begin_ask(A, ME).is_some(), "released by the panic");
    }

    /// A feature's question goes through the same table: one on screen per origin, and a no quiets
    /// the origin — for a conversation's question too — without another window.
    #[tokio::test]
    async fn a_features_question_shares_the_cooldown_and_the_one_window() {
        use crate::runtime::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let table = Arc::new(Elevations::new());
        let ask = NativeAsk::new(ctx.clone(), Arc::clone(&table));
        let question = || NativeConfirm {
            kind: NativeConfirmKind::Elevation { bypass: true },
            deployment_id: A.into(),
            summary: "s".into(),
            detail: "d".into(),
        };

        let on_screen = table.begin_ask(A, ME).expect("free");
        assert_eq!(ask.ask(A, None, Elevation::Bypass, None, question()).await.unwrap_err().0, reject::NATIVE_DENIED);
        drop(on_screen);
        assert!(ctx.ui_script().requests().is_empty(), "no window while another is up");

        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert!(ask.ask(A, None, Elevation::Bypass, None, question()).await.is_ok());
        ctx.ui_script().push_decision(NativeDecision::Denied);
        assert_eq!(ask.ask(A, None, Elevation::Bypass, None, question()).await.unwrap_err().0, reject::NATIVE_DENIED);
        for _ in 0..5 {
            assert_eq!(ask.ask(A, None, Elevation::Bypass, None, question()).await.unwrap_err().0, reject::NATIVE_DENIED);
        }
        assert_eq!(ctx.ui_script().requests().len(), 2, "the refusal is not asked again at once");
        assert!(table.recently_refused(A, ME, Elevation::Bypass, ctx.monotonic()), "for the conversations too");
        assert_eq!(ask.ask(B, None, Elevation::Bypass, None, question()).await.unwrap_err().0, reject::NATIVE_CONFIRM_REQUIRED);
    }

    /// A feature's question with a grant to remember: asked once per account, runner and folder on
    /// a server origin, never on the app's own screens, again for another account, and again once
    /// the grant ended. A grant for another origin is not remembered.
    #[tokio::test]
    async fn a_features_question_is_remembered_per_account_and_runner_and_skipped_for_the_apps_own_screens() {
        use crate::runtime::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
        use crate::runtime::origins::{ensure_origin, BUNDLED_ORIGIN};
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "app").unwrap();
        ensure_origin(ctx.as_ref(), A, TrustKind::Server, "A").unwrap();
        ensure_origin(ctx.as_ref(), B, TrustKind::Standalone, "B").unwrap();
        ctx.set_standalone_live(B, true);
        let table = Arc::new(Elevations::new());
        let ask = NativeAsk::new(ctx.clone(), Arc::clone(&table));
        let question = |origin: &str| NativeConfirm {
            kind: NativeConfirmKind::Elevation { bypass: true },
            deployment_id: origin.into(),
            summary: "s".into(),
            detail: "d".into(),
        };
        let grant = |origin: &str, who: &str, runner: &str| {
            Some(GrantKey::new(origin, Some(who), runner, "/w", UNRESTRICTED_RUNNER_GRANT))
        };

        for origin in [BUNDLED_ORIGIN, B] {
            assert!(ask.ask(origin, None, Elevation::Bypass, grant(origin, "", "rnr_a"), question(origin)).await.is_ok());
        }
        assert!(ctx.ui_script().requests().is_empty(), "the app's own screens are not asked");
        // A server account on the app's own origin — a browser approved outside an app window — is
        // not the app's own screen (second security review M-A).
        assert_eq!(
            ask.ask(B, Some("alice"), Elevation::Bypass, grant(B, "alice", "rnr_a"), question(B)).await.unwrap_err().0,
            reject::NATIVE_CONFIRM_REQUIRED
        );
        assert_eq!(ctx.ui_script().requests().len(), 1, "asked");

        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert!(ask.ask(A, Some("alice"), Elevation::Bypass, grant(A, "alice", "rnr_a"), question(A)).await.is_ok());
        assert!(ask.ask(A, Some("alice"), Elevation::Bypass, grant(A, "alice", "rnr_a"), question(A)).await.is_ok());
        assert_eq!(ctx.ui_script().requests().len(), 2, "held for alice's runner");
        let asked = |n| assert_eq!(ctx.ui_script().requests().len(), n);
        for (who, runner, why) in [("alice", "rnr_b", "another runner"), ("bob", "rnr_a", "another account")] {
            assert_eq!(
                ask.ask(A, Some(who), Elevation::Bypass, grant(A, who, runner), question(A)).await.unwrap_err().0,
                reject::NATIVE_CONFIRM_REQUIRED,
                "{why} is asked about"
            );
        }
        asked(4);
        assert_eq!(
            ask.ask(A, Some("alice"), Elevation::Bypass, grant(B, "alice", "rnr_a"), question(A)).await.unwrap_err().0,
            reject::NATIVE_CONFIRM_REQUIRED,
            "a grant for another origin"
        );
        asked(4);
        assert_eq!(
            ask.ask(A, Some("bob"), Elevation::Bypass, grant(A, "alice", "rnr_a"), question(A)).await.unwrap_err().0,
            reject::NATIVE_CONFIRM_REQUIRED,
            "a grant for another account than the asking page's"
        );
        asked(4);

        table.end_account(A, Some("alice"));
        ctx.ui_script().push_decision(NativeDecision::Denied);
        assert_eq!(
            ask.ask(A, Some("alice"), Elevation::Bypass, grant(A, "alice", "rnr_a"), question(A)).await.unwrap_err().0,
            reject::NATIVE_DENIED
        );
        asked(5);
    }

    /// Second security review L3: what a feature's question remembers is held in the feature's own
    /// key space and at most at `Approve` — a mode's or the unrestricted runner's key it names is not
    /// what a conversation looks up — and the question opens with the base's rows: origin, account,
    /// runner, folder and the key, whatever the feature wrote.
    #[tokio::test]
    async fn a_features_grant_is_its_own_key_at_most_approve_under_the_bases_rows() {
        use crate::runtime::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
        use crate::runtime::origins::ensure_origin;
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), A, TrustKind::Server, "A").unwrap();
        let table = Arc::new(Elevations::new());
        let ask = NativeAsk::new(ctx.clone(), Arc::clone(&table));
        let question = NativeConfirm {
            kind: NativeConfirmKind::Elevation { bypass: true },
            deployment_id: B.into(),
            summary: "s".into(),
            detail: "요청한 곳\t다른 곳\n".into(),
        };
        for key in ["bypassPermissions", UNRESTRICTED_RUNNER_GRANT] {
            let named = GrantKey::new(A, Some("alice"), "rnr_a", "/w", key);
            ctx.ui_script().push_decision(NativeDecision::Approved);
            assert!(ask.ask(A, Some("alice"), Elevation::Bypass, Some(named.clone()), question.clone()).await.is_ok());
            assert_eq!(table.level(&named), Elevation::None, "{key:?} is not what the feature got");
            assert_eq!(table.level(&named.clone().in_feature_space()), Elevation::Approve, "{key:?}");
        }
        let asked = &ctx.ui_script().requests()[0];
        assert_eq!(asked.deployment_id, A, "the origin is the base's");
        assert!(
            asked.detail.starts_with("요청한 곳\thttps://issue.example-a.test\n계정\talice\n에이전트\trnr_a\n작업 폴더\t/w\n허용 항목\tbypassPermissions\n요청한 곳\t다른 곳"),
            "{}",
            asked.detail
        );
    }

    /// Second security review L1: a yes for a server account whose connection no longer stands
    /// grants nothing, and a grant it held is ended — not merely hidden — when it is next looked at.
    #[tokio::test]
    async fn a_grant_of_an_account_whose_connection_ended_is_neither_kept_nor_used() {
        use crate::runtime::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
        use crate::runtime::origins::ensure_origin;
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), A, TrustKind::Server, "A").unwrap();
        let table = Arc::new(Elevations::new());
        let ask = NativeAsk::new(ctx.clone(), Arc::clone(&table));
        let question = NativeConfirm {
            kind: NativeConfirmKind::Elevation { bypass: false },
            deployment_id: A.into(),
            summary: "s".into(),
            detail: "d".into(),
        };
        let grant = GrantKey::new(A, Some("alice"), "rnr_a", "/w", "\u{0}feature:x");

        ctx.set_account_live(A, "alice", false);
        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert_eq!(
            ask.ask(A, Some("alice"), Elevation::Approve, Some(grant.clone()), question.clone()).await.unwrap_err().0,
            reject::NATIVE_CONFIRM_REQUIRED
        );
        assert_eq!(table.level(&grant), Elevation::None, "not recorded");

        ctx.set_account_live(A, "alice", true);
        assert!(granted(&table, &grant, "", Elevation::Approve));
        assert_eq!(held(ctx.as_ref(), &table, &grant), Elevation::Approve);
        ctx.set_account_live(A, "alice", false);
        assert_eq!(held(ctx.as_ref(), &table, &grant), Elevation::None);
        ctx.set_account_live(A, "alice", true);
        assert_eq!(held(ctx.as_ref(), &table, &grant), Elevation::None, "it does not come back with the connection");
    }

    #[test]
    fn only_the_safe_modes_need_nothing() {
        for mode in ["", "default", "plan"] {
            assert_eq!(mode_needs(mode), Elevation::None, "{mode:?}");
        }
        for mode in ["acceptEdits", "autoEdit"] {
            assert_eq!(mode_needs(mode), Elevation::Approve, "{mode:?}");
        }
        for mode in [
            "bypassPermissions", "dontAsk", "auto", "yolo", "Default", " default", "plan ", "PLAN",
            "acceptedits", "anything-else",
        ] {
            assert_eq!(mode_needs(mode), Elevation::Bypass, "{mode:?}");
        }
    }

    /// S-47. A prompt's tool name and offered options are sealed in its row like the rest of it:
    /// nothing under the data folder holds them in clear, and they still read back — on the
    /// snapshot, in `decide`'s option check and in the app's own claim.
    #[test]
    fn a_prompts_tool_name_and_options_are_sealed_at_rest() {
        const TOOL: &str = "TOOL-CANARY-91fe";
        const LABEL: &str = "OPTION-LABEL-CANARY-3c6b";
        let (ctx, table) = table();
        let offered = vec![PermissionOption { option_id: "allow".into(), label: LABEL.into() }];
        let raised = RaisedPermission { tool_name: TOOL.into(), options: offered.clone(), ..raised() };
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, raised).expect("raise") else { panic!() };
        // The WAL copied back into the main file, so both are looked at with what they hold.
        let _ = ctx.storage().expect("storage").conn().query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        for canary in [TOOL, LABEL] {
            let mut stack = vec![ctx.dir().to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).expect("dir").flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else {
                        let bytes = std::fs::read(&path).unwrap_or_default();
                        assert!(!bytes.windows(canary.len()).any(|w| w == canary.as_bytes()), "{canary} in clear in {path:?}");
                    }
                }
            }
        }
        let records = table.pending_records(A, CONV).expect("records");
        assert_eq!((records[0].tool_name.as_str(), &records[0].options), (TOOL, &offered));
        assert_eq!(
            table.decide(A, CONV, &event.permission_id, &event.request_hash, "turn_1", "deny", Decision::Deny, Elevation::None),
            Err(PermissionError::OptionUnknown),
            "the sealed options are what an answer is checked against"
        );
        let claimed = table.claim_by_internal_ref(A, CONV, &serde_json::json!("req-42")).expect("claim").expect("open");
        assert_eq!(claimed.option_id, "allow");
    }
}
