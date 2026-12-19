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
/// The account model: managed config directories, templates, environment (plan P4 §5).
pub mod accounts;
pub mod codex;
pub mod config;
pub mod origins;
pub mod probe;
pub mod runner_ask;
pub mod runners;
pub mod sessions;
pub mod shellenv;
pub mod transports;

// ---- RLY-1-5: 프로젝트·Git·작업·첨부·MCP ----
pub mod mcp;
pub mod mcp_proxy;
pub mod picked;
pub mod sandbox;
pub mod vault;

// ---- RLY-2-6: 명령·이벤트 코어 ----
pub mod commands;
pub mod dedupe;
/// The commands, events and capability rows an app feature adds (protocol/README.md §3.8, §4.5).
pub mod feature_protocol;
pub mod outbox;
/// Ids that validate themselves at decode (plan P3 §1.8).
pub mod ids;
pub mod protocol;
pub mod turns;

// ---- RLY-2-7: 대화·권한 ----
/// `agent://session/*` → the §4 inner events a browser reads.
pub mod bridge;
/// The conversation record: start arguments, the CLI-session join, the snapshot.
pub mod conversations;
/// The permission table — opaque ids out, the CLI's own request id in.
pub mod permissions;

/// One-shot conversations: one model call per prompt, for a runner that holds no session.
pub mod oneshot;

// ---- RLY-3-2: 워크스페이스 ----
/// The `wks_` registry: the id a browser names instead of an absolute path.
pub mod workspaces;

// ---- RLY-3-5: 첨부 업로드·미리보기 ----
/// The `att_` store: uploaded bytes and picked files, referred to by id and never by path.
pub mod attachments;
/// Attached pictures sent as a model's image input, never as a path.
pub mod pictures;

// ---- RLY-5-3: 비정상 종료·재시작·절전 ----
/// What a crash leaves behind, and what waking from sleep invalidates.
pub mod recovery;

// ---- P4: 도구 호스트·도구 루프·계정 ----
/// The tool host, its gate, and the MCP client and termination (plan P4 §1).
pub mod toolhost;
/// The tool-calling dialects of the HTTP runners (plan P4 §2.2).
pub mod providers;
/// HTTP runners whose address and key are known only when called — a server a module starts.
pub mod managed_http;
/// One turn's cancellation, raced by the dialects, the gate and the loop (plan P4 §2.7).
pub mod cancel;
/// A conversation's `instructions`, as each path applies them (plan P4 §4.4).
pub mod instructions;
/// The usage ledger (plan P4 §5.6).
pub mod usage;
/// The tool loop of the HTTP runners and its sealed history (plan P4 §2.3–2.8).
pub mod toolloop;
pub(crate) mod written_calls;
/// Fitting the tool loop's requests into the model's context window.
pub(crate) mod fit;

// The in-memory `RuntimeContext`. `test-support` is a dev-only feature the self dev-dependency in
// `Cargo.toml` turns on, so integration tests get the same fixture the unit tests use instead of
// copying one per file; a release build has neither this nor `tempfile`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_ctx;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub use context::{
    AppFile, OriginFile, EventScope, RuntimeContext, RuntimeError, SharedStorageSlot,
    StorageRef, ORIGINS_DIR,
};
pub use events::{EventFilter, EventSink, RuntimeEvent};
pub use native::{NativeConfirm, NativeConfirmKind, NativeDecision, NativeUi};
pub use tauri_ctx::TauriRuntimeContext;

/// The context as the app hands it around: one instance, shared, behind the trait.
///
/// Managed by Tauri under this exact type, so `app.state::<SharedRuntime>()` finds it.
pub type SharedRuntime = Arc<dyn RuntimeContext>;
