//! The questions only the machine in front of the user can answer (RLY-1-3).
//!
//! Design §8, last paragraph: **"대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로
//! 우회하지 않는다."** Every request in this file is one of those. A browser — local or relayed,
//! paired or not — can *trigger* one, but it can never *satisfy* one: the answer has to come from a
//! dialog on this desktop, because the whole point of the question is that the person sitting at
//! this computer agrees. A transport that replied on the user's behalf would erase the only
//! boundary between "the server asked" and "the owner allowed".
//!
//! So there is no remote path here, and callers must not invent one. When there is nobody to ask —
//! a headless session, a locked screen, a platform without a dialog — the answer is
//! [`NativeDecision::Unavailable`], which the caller reports to the browser as "대상 컴퓨터에서
//! 확인이 필요합니다". Design §3 again: 조용히 실패시키지 않는다. It is never turned into an
//! approval, and never into a silent denial either.
//!
//! The trait is deliberately synchronous and blocking: `tauri-plugin-dialog`'s `blocking_*` calls
//! are what actually put an OS dialog up, and they deadlock if run on the main thread. Call these
//! from a worker thread (`tokio::task::spawn_blocking`), never from the Tauri setup hook or an
//! event callback.

use std::path::PathBuf;

/// Which of the native confirmations this is. The kind, not the wording, is what a caller branches
/// on and what an audit line records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeConfirmKind {
    /// A runner wants to run a command line this app has not seen approved before
    /// (`runners::vet` returns `Ask`). `desktop-trust-model.md` keeps this at the machine.
    RunnerExecCommand,
    /// A runner definition carries environment variables, which can carry secrets into a child
    /// process. Approved separately from the command line because the risk is different.
    RunnerEnvVars,
    /// A deployment server address the app has never connected to. Adding a server is what grants
    /// it everything else, so it cannot be self-service from a page that server itself served.
    NewServerAddress,
    /// A browser is asking to be paired with this app. `confirm_code` is shown in both places and
    /// the user compares them, which is what stops a page the user never opened from pairing.
    BrowserPairing { confirm_code: String },
    /// A window of this app is about to register this computer with a server for the account signed
    /// in there, for the first time (IST-86-4). The page that asked cannot answer it.
    WindowEnrollment,
    /// A page asks to approve tools in one conversation (S-01). `bypass` is the larger ask: setting
    /// a mode that runs without asking. After a yes the page holds it in that conversation until
    /// the app quits, the conversation stops, or 전체 작업 중단.
    Elevation { bypass: bool },
}

/// One confirmation to put in front of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeConfirm {
    pub kind: NativeConfirmKind,
    /// Which server this is on behalf of (D8). The user is told, because "고객사 서버가 요청함" and
    /// "로컬 도커가 요청함" are not the same question.
    pub deployment_id: String,
    /// One line, the dialog's title.
    pub summary: String,
    /// The exact thing being approved — the command line, the variable names, the address. Shown
    /// verbatim; never a paraphrase, or the user is approving something they did not read.
    pub detail: String,
}

/// What came back. Three states, not two: "nobody could be asked" is not a denial, and the caller
/// has to be able to say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeDecision {
    Approved,
    Denied,
    /// No dialog could be shown. The caller refuses the operation *and* tells the requester that
    /// the confirmation has to happen on the target computer.
    Unavailable,
}

impl NativeDecision {
    pub fn is_approved(self) -> bool {
        matches!(self, NativeDecision::Approved)
    }
}

/// Native dialogs on this machine. See the module comment: never satisfiable remotely.
pub trait NativeUi: Send + Sync {
    /// Blocks until the user answers. Must be called off the main thread.
    fn confirm(&self, req: NativeConfirm) -> NativeDecision;
    /// One directory, or `None` if the user cancelled or no picker could be shown.
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    /// Zero or more files. An empty vector is a cancellation.
    fn pick_files(&self, title: &str) -> Vec<PathBuf>;
}
