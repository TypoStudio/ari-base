//! The real [`RuntimeContext`], wired to Tauri (RLY-1-3).
//!
//! Everything specific to running inside the app is here, and it is not much: the app data
//! directory, the OS credential store, the managed storage slot, and an OS dialog. The rest of the
//! trait has one shared implementation in `context.rs` so that the test context cannot drift from
//! this one.

use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::storage::secrets::{KeyringSecretStore, SecretStore};

use super::context::{
    app_file_path, origin_file_path, lock_storage, AppFile, OriginFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use super::events::EventSink;
use super::native::{NativeConfirm, NativeDecision, NativeUi};
use super::toolhost::ToolHost;

pub struct TauriRuntimeContext {
    /// `storage::data_dir` (the `agent` folder under the bundle data dir), resolved once. It cannot change while the process runs, and
    /// resolving it per call would mean every path method could fail.
    data_dir: PathBuf,
    secrets: KeyringSecretStore,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: TauriNativeUi,
    /// How the context reaches the standalone's supervisor for [`RuntimeContext::tool_host`].
    /// `runtime/` names no standalone type: the accessor hands back the trait object.
    #[cfg(feature = "standalone")]
    app: AppHandle,
}

impl TauriRuntimeContext {
    pub fn new(app: &AppHandle, data_dir: PathBuf, storage: SharedStorageSlot) -> Self {
        TauriRuntimeContext {
            data_dir,
            secrets: KeyringSecretStore::new(),
            storage,
            events: EventSink::new(),
            ui: TauriNativeUi { app: app.clone() },
            #[cfg(feature = "standalone")]
            app: app.clone(),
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

    /// Plan P4 §1.4: the live standalone's host, for the bundled screen and for that standalone's
    /// own origin; none for anything else. Asked at every use. A build without the `standalone`
    /// module has no such host, and so no host for any origin.
    fn tool_host(&self, _deployment_id: &str) -> Option<Arc<dyn ToolHost>> {
        #[cfg(feature = "standalone")]
        {
            let live = crate::standalone::live_origin(&self.app);
            host_for(_deployment_id, live.as_deref(), |origin| crate::standalone::tool_host_for(&self.app, origin))
        }
        #[cfg(not(feature = "standalone"))]
        None
    }
}

/// Which host a conversation of `origin` gets, given the origin of the standalone running now
/// (`live`, `None` while it is stopped, starting or stopping): the standalone's own for the bundled
/// screen (T1, design §5.3) and for the standalone's pages (T2); none for any other origin — a
/// stopped standalone's included — in v1. `host_of` makes or reuses the host for the live origin.
#[cfg(feature = "standalone")]
fn host_for(
    origin: &str,
    live: Option<&str>,
    host_of: impl FnOnce(&str) -> Option<Arc<dyn ToolHost>>,
) -> Option<Arc<dyn ToolHost>> {
    let live = live?;
    if origin == super::origins::BUNDLED_ORIGIN || origin == live {
        host_of(live)
    } else {
        None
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
    Arc::new(TauriRuntimeContext::new(app, data_dir, storage))
}

#[cfg(all(test, feature = "standalone"))]
mod tests {
    use super::*;
    use crate::runtime::origins::BUNDLED_ORIGIN;
    use crate::runtime::toolhost::FakeToolHost;

    const LIVE: &str = "http://127.0.0.1:23456";

    fn resolve(origin: &str, live: Option<&str>) -> Option<String> {
        let mut asked = None;
        let host = host_for(origin, live, |for_origin| {
            asked = Some(for_origin.to_string());
            Some(FakeToolHost::new(Vec::new()) as Arc<dyn ToolHost>)
        });
        host.and(asked)
    }

    /// Rule 4, design §5.3. The bundled screen borrows the standalone's tools while it runs, and
    /// gets none on the very next call once it is stopping or stopped (`live` is `None` then:
    /// `standalone::live_origin` answers only a running server).
    #[test]
    fn the_bundled_screen_borrows_the_standalones_tools_only_while_it_runs() {
        assert_eq!(resolve(BUNDLED_ORIGIN, Some(LIVE)).as_deref(), Some(LIVE), "the live server's host");
        assert_eq!(resolve(LIVE, Some(LIVE)).as_deref(), Some(LIVE), "and its own pages get the same");
        assert_eq!(resolve(BUNDLED_ORIGIN, None), None, "stopped or stopping");
        assert_eq!(resolve(LIVE, None), None);
    }

    /// Rule 4. Any other origin — a server (T3), another standalone origin, a stopped run's old
    /// origin while a new one is live — gets no host in v1.
    #[test]
    fn another_origin_gets_no_host() {
        for origin in ["https://issue.example.com", "http://127.0.0.1:23457", "http://localhost:23456", "app://other", ""] {
            assert_eq!(resolve(origin, Some(LIVE)), None, "{origin}");
        }
    }
}
