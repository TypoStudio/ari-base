//! The real [`RuntimeContext`], wired to Tauri (RLY-1-3).
//!
//! Everything specific to running inside the app is here, and it is not much: the app data
//! directory, the OS credential store, the managed storage slot, and an OS dialog. The rest of the
//! trait has one shared implementation in `context.rs` so that the test context cannot drift from
//! this one.

use std::path::PathBuf;

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::storage::secrets::{KeyringSecretStore, SecretStore};

use super::context::{
    app_file_path, origin_file_path, lock_storage, AppFile, OriginFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use super::events::EventSink;
use super::native::{NativeConfirm, NativeDecision, NativeUi};

pub struct TauriRuntimeContext {
    /// `storage::data_dir` (the `agent` folder under the bundle data dir), resolved once. It cannot change while the process runs, and
    /// resolving it per call would mean every path method could fail.
    data_dir: PathBuf,
    secrets: KeyringSecretStore,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: TauriNativeUi,
}

impl TauriRuntimeContext {
    pub fn new(app: &AppHandle, data_dir: PathBuf, storage: SharedStorageSlot) -> Self {
        TauriRuntimeContext {
            data_dir,
            secrets: KeyringSecretStore::new(),
            storage,
            events: EventSink::new(),
            ui: TauriNativeUi { app: app.clone() },
        }
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }
}

impl RuntimeContext for TauriRuntimeContext {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(&self.data_dir, &f)
    }

    fn origin_file(&self, deployment_id: &str, f: OriginFile) -> PathBuf {
        origin_file_path(&self.data_dir, deployment_id, &f)
    }

    fn secrets(&self) -> &dyn SecretStore {
        &self.secrets
    }

    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError> {
        lock_storage(&self.storage)
    }

    fn ui(&self) -> &dyn NativeUi {
        &self.ui
    }
}

/// OS dialogs through `tauri-plugin-dialog`.
///
/// The `blocking_*` calls deadlock when made from the main thread, so every method here has to run
/// on a worker (`tokio::task::spawn_blocking`). That is a property of the caller, not of this type,
/// and it is why [`NativeUi`] is a blocking trait rather than an async one — an async signature
/// would hide the requirement instead of stating it.
struct TauriNativeUi {
    app: AppHandle,
}

impl NativeUi for TauriNativeUi {
    fn confirm(&self, req: NativeConfirm) -> NativeDecision {
        // The app's own window (RLY-5-18): an OS alert cannot give the comparison code a line of
        // its own, and that code is the whole question.
        //
        // The alert below is **not** the second-question path any more (RLY-5-83) — a question that
        // arrives while another is on screen waits for the window. What is left here is the one
        // case the window cannot cover: it failing to build at all, where refusing instead would
        // mean nothing on this computer could ever be approved again.
        if let Some(decision) = super::confirm_window::ask(&self.app, &req) {
            return decision;
        }

        // The server is named in the body, not just the title: a user with three servers connected
        // is being asked a different question by each of them (D8).
        // Through the same `visible` as the window: an invisible character must not reorder what
        // the alert shows either.
        let body = super::confirm_window::visible(&format!(
            "{}\n\n{}\n\n서버: {}",
            req.summary, req.detail, req.deployment_id
        ));
        let approved = self
            .app
            .dialog()
            .message(body)
            .title(concat!(env!("BRAND_PRODUCT_NAME"), " — 확인 필요"))
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "허용".into(),
                "거부".into(),
            ))
            .blocking_show();
        if approved {
            NativeDecision::Approved
        } else {
            NativeDecision::Denied
        }
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        self.app
            .dialog()
            .file()
            .set_title(title)
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
    }

    fn pick_files(&self, title: &str) -> Vec<PathBuf> {
        self.app
            .dialog()
            .file()
            .set_title(title)
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .collect()
    }
}

/// Builds the context for a running app and hands back an owned handle.
///
/// Called from `setup` after the store has been opened. When the credential store refused, the
/// context is still built — `storage()` then answers [`RuntimeError::StorageUnavailable`], which is
/// what lets the tray keep saying 보호 저장소 사용 불가 instead of the app having no context at all.
pub fn build(app: &AppHandle, data_dir: PathBuf) -> super::SharedRuntime {
    let storage = app.state::<crate::state::SharedStorage>().slot();
    std::sync::Arc::new(TauriRuntimeContext::new(app, data_dir, storage))
}
