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

use crate::feature::FeatureFolder;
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
    /// The in-app tool host over this store: the conversations of the app's own pages get it
    /// (design §5.3, r9). Its tools are the app's feature's (`feature::AppFeature::tools`).
    app_tools: Arc<dyn ToolHost>,
    /// Whether the feature lists any in-app tool. A feature whose tools all live on its standalone
    /// (one that launches into server windows) lists none, and agents on this computer then get the
    /// running standalone's tools instead — see [`host_for`].
    app_has_tools: bool,
    /// How the context reaches the feature's session rules ([`RuntimeContext::session_rule`]) and,
    /// with the module, the standalone's supervisor for [`RuntimeContext::tool_host`]. `runtime/`
    /// names no standalone type: the accessor hands back the trait object.
    app: AppHandle,
}

impl TauriRuntimeContext {
    pub fn new(app: &AppHandle, data_dir: PathBuf, storage: SharedStorageSlot) -> Self {
        TauriRuntimeContext {
            data_dir,
            secrets: KeyringSecretStore::new(),
            app_tools: super::toolhost::app::AppToolHost::new(storage.clone(), (crate::feature::app().tools)()),
            app_has_tools: !(crate::feature::app().tools)().is_empty(),
            storage,
            events: EventSink::new(),
            ui: TauriNativeUi { app: app.clone() },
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

    fn default_cwd(&self, origin: &str) -> Option<PathBuf> {
        default_cwd_for(self, origin, crate::feature::app().folder)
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

    #[cfg(feature = "standalone")]
    fn standalone_live(&self, deployment_id: &str) -> bool {
        crate::standalone::is_live_origin(&self.app, deployment_id)
    }

    /// The app's own account always; a server account while the feature holds its connection (T3,
    /// none without `servers`) — the rule the guard answers a session with (`transport::account_live`).
    fn account_live(&self, deployment_id: &str, account: &str) -> bool {
        crate::transport::account_live(deployment_id, account, &|origin, principal| {
            crate::feature::server_trust().is_some_and(|server| server.holds(origin, principal))
        })
    }

    /// Plan P4 §1.4, design §5.3 (r9): the app's own pages get the in-app host; with the
    /// `standalone` module, the running standalone's own pages get its MCP host; agents on this
    /// computer (`base::external`) get the in-app host while that setting is on; a server the app's
    /// feature trusts (T3) gets whatever the feature answers (`ServerTrust::tool_host`); nothing else
    /// gets any. The app's decision alone, asked at every use.
    fn tool_host(&self, deployment_id: &str) -> Option<Arc<dyn ToolHost>> {
        #[cfg(feature = "standalone")]
        let standalone = |origin: &str| {
            let live = crate::standalone::live_origin(&self.app)?;
            if origin == live { crate::standalone::tool_host_for(&self.app, origin) } else { None }
        };
        #[cfg(not(feature = "standalone"))]
        let standalone = |_: &str| None;
        // For agents on this computer when the feature has no in-app tool: the standalone running now.
        #[cfg(feature = "standalone")]
        let live = || crate::standalone::live_origin(&self.app).and_then(|o| crate::standalone::tool_host_for(&self.app, &o));
        #[cfg(not(feature = "standalone"))]
        let live = || None;
        let external = ExternalHost { on: || crate::base::external::enabled(self), app_has_tools: self.app_has_tools, live };
        let server = |origin: &str| {
            crate::feature::server_trust().and_then(|server| server.tool_host(&self.ui.app, origin))
        };
        host_for(deployment_id, &self.app_tools, external, |origin| standalone(origin).or_else(|| server(origin)))
    }

    /// The feature's rule for the app's own screens' conversations; the default for every other
    /// origin, whatever its context says.
    fn session_rule(&self, deployment_id: &str, context: Option<&super::protocol::ConversationContext>) -> crate::feature::SessionRule {
        rule_for(deployment_id, || crate::feature::app().session.map(|rule| rule(&self.app, context)))
    }

    /// The feature's reader for the app's own screens' conversations; nothing for another origin.
    fn attachment_text(&self, deployment_id: &str) -> Option<crate::feature::AttachmentText> {
        (deployment_id == super::origins::BUNDLED_ORIGIN).then(|| crate::feature::app().attachment_text).flatten()
    }
}

/// The rule a conversation of `origin` runs under: what `feature` answers for the app's own screens
/// ([`BUNDLED_ORIGIN`](super::origins::BUNDLED_ORIGIN)), the default otherwise. The feature is not
/// even asked about another origin.
fn rule_for(origin: &str, feature: impl FnOnce() -> Option<crate::feature::SessionRule>) -> crate::feature::SessionRule {
    if origin != super::origins::BUNDLED_ORIGIN {
        return crate::feature::SessionRule::default();
    }
    feature().unwrap_or_default()
}

/// The feature's own folder takes precedence over obsolete global preferences only for bundled
/// conversations. Workspace-specific roots are still resolved first by sandbox::cwd_for.
fn default_cwd_for(ctx: &dyn RuntimeContext, origin: &str, folder: Option<FeatureFolder>) -> Option<PathBuf> {
    if origin == super::origins::BUNDLED_ORIGIN {
        if let Some(folder) = folder {
            let storage = ctx.storage().ok()?;
            let parent = storage.user_dir(folder.place);
            // Made first, so the place it is in exists when `feature_folder` makes it canonical.
            let _ = std::fs::create_dir_all(parent.join(folder.name));
            return Some(feature_folder(parent, folder.name));
        }
    }
    super::context::stored_default_cwd(ctx).ok().flatten().map(PathBuf::from)
}

/// `folder` inside `parent` (the Documents or the applications folder), in the form
/// `sandbox::allowed_roots` keeps a default in: the one `canonicalize` answers. On Windows that is
/// the `\\?\` form, which the plain path never equals, so the default would always be dropped. Only
/// `parent` is made canonical, so the feature's own folder turned into a link is still refused
/// there (S-29).
fn feature_folder(parent: &std::path::Path, folder: &str) -> PathBuf {
    #[cfg(windows)]
    if let Ok(canonical) = parent.canonicalize() {
        return canonical.join(folder);
    }
    parent.join(folder)
}

/// What [`host_for`] needs to answer for agents on this computer.
struct ExternalHost<On, Live> {
    /// Whether the setting is on — asked at every use, so turning it off takes the tools from the
    /// next request.
    on: On,
    /// Whether the feature lists any in-app tool.
    app_has_tools: bool,
    /// The running standalone's host, when one runs (a build with the module).
    live: Live,
}

/// Which host a conversation of `origin` gets: the in-app host `app` for the app's own pages
/// ([`BUNDLED_ORIGIN`](super::origins::BUNDLED_ORIGIN), T1); for agents on this computer
/// ([`EXTERNAL_ORIGIN`](crate::base::external::EXTERNAL_ORIGIN)), only while the setting is on, the
/// same in-app host — or, when the feature lists no in-app tool (its tools all live on its
/// standalone), the standalone running now, so that such an app does not offer them an empty list;
/// for any other origin whatever `standalone` answers — the running standalone's MCP host for its
/// own origin (T2) in a build with that module, none otherwise. The bundled screen no longer borrows
/// the standalone's tools (r9): both would offer the same writes, against two different stores. The
/// external origin never gets both either: one store, picked by whether the feature has in-app tools.
/// Every write of theirs is still asked in the confirmation window (`ToolGate::approve_here`).
fn host_for<On, Live>(
    origin: &str,
    app: &Arc<dyn ToolHost>,
    external: ExternalHost<On, Live>,
    standalone: impl FnOnce(&str) -> Option<Arc<dyn ToolHost>>,
) -> Option<Arc<dyn ToolHost>>
where
    On: FnOnce() -> bool,
    Live: FnOnce() -> Option<Arc<dyn ToolHost>>,
{
    if origin == super::origins::BUNDLED_ORIGIN {
        return Some(Arc::clone(app));
    }
    if origin == crate::base::external::EXTERNAL_ORIGIN {
        if !(external.on)() {
            return None;
        }
        return if external.app_has_tools { Some(Arc::clone(app)) } else { (external.live)() };
    }
    standalone(origin)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::origins::BUNDLED_ORIGIN;
    use crate::runtime::toolhost::FakeToolHost;

    #[test]
    fn the_features_own_folder_replaces_old_global_defaults_for_bundled_conversations() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        ctx.write_default_cwd("/obsolete/global/default");
        let (documents, apps) = (FeatureFolder::documents("Board Files"), FeatureFolder::apps("Board Apps"));
        let in_documents = feature_folder(ctx.storage().unwrap().documents_dir(), "Board Files");
        let in_apps = feature_folder(ctx.storage().unwrap().apps_dir(), "Board Apps");
        assert_ne!(in_documents.parent(), in_apps.parent());
        for (folder, expected) in [(documents, &in_documents), (apps, &in_apps)] {
            assert_eq!(default_cwd_for(&ctx, BUNDLED_ORIGIN, Some(folder)).as_ref(), Some(expected));
            assert!(expected.is_dir());
            // What `sandbox::allowed_roots` asks of a default before it grants it.
            #[cfg(windows)]
            assert_eq!(&expected.canonicalize().unwrap(), expected);
            assert_eq!(default_cwd_for(&ctx, LIVE, Some(folder)), Some(PathBuf::from("/obsolete/global/default")));
        }
        assert_eq!(default_cwd_for(&ctx, BUNDLED_ORIGIN, None), Some(PathBuf::from("/obsolete/global/default")));
    }

    const LIVE: &str = "http://127.0.0.1:23456";

    /// Only the app's own screens' conversations consult the feature's session rule; every other
    /// origin runs by default and the feature is not asked.
    #[test]
    fn only_the_bundled_origin_gets_the_features_session_rule() {
        use crate::feature::SessionRule;
        let strict = SessionRule { app_tools_only: true, folder: Some(PathBuf::from("/tmp/x")) };
        assert_eq!(rule_for(BUNDLED_ORIGIN, || Some(strict.clone())), strict);
        assert_eq!(rule_for(BUNDLED_ORIGIN, || None), SessionRule::default());
        for origin in [LIVE, "https://issue.example.com", "app://bundled/", "app://other", ""] {
            assert_eq!(rule_for(origin, || panic!("asked for {origin}")), SessionRule::default(), "{origin}");
        }
    }

    /// Which host `origin` gets: `"app"`, `"live"` or none, with a standalone running at `live`
    /// and the external agents setting off.
    fn resolve(origin: &str, live: Option<&str>) -> Option<&'static str> {
        resolve_with(origin, live, false)
    }

    fn resolve_with(origin: &str, live: Option<&str>, external_on: bool) -> Option<&'static str> {
        let app: Arc<dyn ToolHost> = FakeToolHost::new(Vec::new());
        let standalone: Arc<dyn ToolHost> = FakeToolHost::new(Vec::new());
        let external = ExternalHost { on: || external_on, app_has_tools: true, live: || None };
        let host = host_for(origin, &app, external, |o| (Some(o) == live).then(|| Arc::clone(&standalone)))?;
        Some(if Arc::ptr_eq(&host, &app) { "app" } else { "live" })
    }

    /// A feature with no in-app tool (its tools all live on its standalone): agents on this computer
    /// get the standalone running now while the setting is on, none when it is off or none runs. A
    /// feature with in-app tools never hands them the standalone's.
    #[test]
    fn external_agents_get_the_running_standalone_when_the_feature_has_no_in_app_tool() {
        use crate::base::external::EXTERNAL_ORIGIN;
        let app: Arc<dyn ToolHost> = FakeToolHost::new(Vec::new());
        let standalone: Arc<dyn ToolHost> = FakeToolHost::new(Vec::new());
        let pick = |on: bool, app_has_tools: bool, running: bool| {
            let live = || running.then(|| Arc::clone(&standalone));
            host_for(EXTERNAL_ORIGIN, &app, ExternalHost { on: || on, app_has_tools, live }, |_| None)
                .map(|h| if Arc::ptr_eq(&h, &app) { "app" } else { "live" })
        };
        assert_eq!(pick(true, false, true), Some("live"));
        assert_eq!(pick(true, false, false), None, "no standalone running: no tools");
        assert_eq!(pick(false, false, true), None, "the setting is off");
        assert_eq!(pick(true, true, true), Some("app"), "in-app tools win; never both stores");
    }

    /// Agents on this computer get the in-app host while the setting is on, and no host otherwise;
    /// never the standalone's, even when it answers for every origin. The setting changes nothing
    /// for any other origin.
    #[test]
    fn external_agents_get_the_in_app_host_only_while_the_setting_is_on() {
        use crate::base::external::{self, EXTERNAL_ORIGIN};
        assert_eq!(resolve_with(EXTERNAL_ORIGIN, None, true), Some("app"));
        assert_eq!(resolve_with(EXTERNAL_ORIGIN, None, false), None);
        assert_eq!(resolve_with(EXTERNAL_ORIGIN, Some(EXTERNAL_ORIGIN), false), None, "not the standalone's either");
        assert_eq!(resolve_with(EXTERNAL_ORIGIN, Some(EXTERNAL_ORIGIN), true), Some("app"));
        for on in [false, true] {
            assert_eq!(resolve_with(BUNDLED_ORIGIN, None, on), Some("app"));
            assert_eq!(resolve_with(LIVE, Some(LIVE), on), Some("live"));
            assert_eq!(resolve_with("https://issue.example.com", Some(LIVE), on), None);
            assert_eq!(resolve_with("app://external-agents/", None, on), None, "only the exact origin");
        }

        // What the app passes: the stored preference, read at every use.
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        let app: Arc<dyn ToolHost> = FakeToolHost::new(Vec::new());
        let ask = |ctx: &InMemoryRuntimeContext| {
            let external = ExternalHost { on: || external::enabled(ctx), app_has_tools: true, live: || None };
            host_for(EXTERNAL_ORIGIN, &app, external, |_| None).is_some()
        };
        assert!(!ask(&ctx), "off by default");
        external::store_enabled(&ctx, true).unwrap();
        assert!(ask(&ctx));
        external::store_enabled(&ctx, false).unwrap();
        assert!(!ask(&ctx), "turning it off takes the tools from the next request");
    }

    /// Design §5.3 (r9). The app's own pages get the in-app host whether or not a standalone runs;
    /// the page names no host, so the origin it is filed under is all there is to go on.
    #[test]
    fn the_bundled_screen_gets_the_in_app_host() {
        assert_eq!(resolve(BUNDLED_ORIGIN, None), Some("app"));
        assert_eq!(resolve(BUNDLED_ORIGIN, Some(LIVE)), Some("app"), "it does not borrow the standalone's");
    }

    /// Rule 4. The running standalone's own pages get its host while it runs (a build with the
    /// module; the default build's `standalone` answers none for every origin), and any other
    /// origin — a server (T3), another standalone origin, a stopped run's old origin while a new
    /// one is live — gets no host.
    #[test]
    fn only_the_live_standalone_gets_its_host_and_another_origin_gets_none() {
        assert_eq!(resolve(LIVE, Some(LIVE)), Some("live"));
        assert_eq!(resolve(LIVE, None), None, "stopped or stopping");
        for origin in ["https://issue.example.com", "http://127.0.0.1:23457", "http://localhost:23456", "app://other", "app://bundled/", ""] {
            assert_eq!(resolve(origin, Some(LIVE)), None, "{origin}");
        }
    }
}
