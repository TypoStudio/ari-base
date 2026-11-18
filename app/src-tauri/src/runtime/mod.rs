//! The runtime seam (RLY-1-3) — what the ported agent modules are allowed to ask the app for.
//!
//! - [`context`] — [`RuntimeContext`], the scopes and file enums, the path layout.
//! - [`events`] — where an emitted event goes: the `events` table plus the in-process fan-out.
//! - [`native`] — the confirmations and pickers that can only be answered at this machine.
//! - [`tauri_ctx`] — the implementation the app runs.
//! - `test_ctx` — the in-memory implementation the tests run (`test-support` feature).
//!
//! RLY-1-4 and RLY-1-5 fill this module with the ported runtime itself (`sessions`, `runners`,
//! `projects`, `sandbox`, …); every one of them takes `&dyn RuntimeContext` where the desktop
//! original took an `&AppHandle`.

pub mod confirm_window;
pub mod context;
pub mod events;
pub mod native;
pub mod tauri_ctx;

// ---- RLY-1-4: 세션·러너 ----
pub mod acp;
pub mod codex;
pub mod config;
pub mod deployments;
pub mod dispatch;
pub mod probe;
pub mod runner_ask;
pub mod runners;
pub mod sessions;
pub mod shellenv;
pub mod transports;

// ---- RLY-1-5: 프로젝트·Git·작업·첨부·MCP ----
pub mod filediff;
pub mod gitdiff;
pub mod gitstatus;
pub mod gitwrite;
pub mod jobguard;
pub mod jobs;
pub mod logins;
pub mod mcp;
pub mod mcp_proxy;
pub mod picked;
pub mod quick_folders;
pub mod projects;
pub mod sandbox;
pub mod tasks;
pub mod templates;
pub mod vault;

// ---- RLY-2-6: 명령·이벤트 코어 ----
pub mod commands;
pub mod dedupe;
pub mod outbox;
pub mod protocol;
pub mod turns;

// ---- RLY-2-7: 대화·권한 ----
/// `agent://session/*` → the §4 inner events a browser reads.
pub mod bridge;
/// The conversation record: start arguments, the CLI-session join, the snapshot.
pub mod conversations;
/// The permission table — opaque ids out, the CLI's own request id in.
pub mod permissions;

// ---- RLY-4-3b: 대화 공유 ----
/// Whether a conversation's records may be copied to its server, and the upload that follows.
pub mod share;

// ---- RLY-3-6: 빠른대화 조정기 ----
/// The model↔tool loop of a `kind: "quick"` conversation, run in the app rather than in a tab.
pub mod quickchat;

// ---- RLY-3-7: 개인 트리거 워커 ----
/// The per-server loop that claims personal-trigger jobs.
pub mod triggers;

// ---- RLY-3-3: Git 상태·diff ----
/// The `workspace.git-*` routes: a `wks_` id in, a masked answer out.
pub mod gitroutes;

// ---- RLY-3-2: 워크스페이스 ----
/// The `wks_` registry: the id a browser names instead of an absolute path.
pub mod workspaces;

// ---- RLY-3-5: 첨부 업로드·미리보기 ----
/// The `att_` store: uploaded bytes and picked files, referred to by id and never by path.
pub mod attachments;

// ---- RLY-4-6: 암호화 첨부 ----
/// The same `att_` store, over the relay: sealed chunks in the object store, ids on the wire.
pub mod remote_attachments;

// ---- IST-53: 러너가 만든 이슈에 대화 첨부 등록 ----
/// A conversation's files onto the issue a runner created through MCP.
pub mod chat_attachments;

// ---- RLY-5-3: 비정상 종료·재시작·절전 ----
/// What a crash leaves behind, and what waking from sleep invalidates.
pub mod recovery;

// The in-memory `RuntimeContext`. `test-support` is a dev-only feature the self dev-dependency in
// `Cargo.toml` turns on, so integration tests get the same fixture the unit tests use instead of
// copying one per file; a release build has neither this nor `tempfile`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_ctx;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub use context::{
    AppFile, DeploymentFile, EventScope, RuntimeContext, RuntimeError, SharedStorageSlot,
    StorageRef, DEPLOYMENTS_DIR,
};
pub use events::{EventFilter, EventSink, RuntimeEvent};
pub use native::{NativeConfirm, NativeConfirmKind, NativeDecision, NativeUi};
pub use tauri_ctx::TauriRuntimeContext;

/// The context as the app hands it around: one instance, shared, behind the trait.
///
/// Managed by Tauri under this exact type, so `app.state::<SharedRuntime>()` finds it.
pub type SharedRuntime = Arc<dyn RuntimeContext>;
