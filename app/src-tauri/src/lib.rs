//! The desktop app — a tray-resident host for local AI agents, and the windows that talk to it.
//!
//! The process puts a tray icon up, runs the agent runtime (sessions, runners, transports, storage)
//! behind it, and opens the app's windows (`shell`). Its identity — product name, bundle identifier,
//! keychain service, deep-link scheme — comes from `brand.json` at the repo root (design §8), via
//! `build.rs` and the generated `tauri.conf.json`.
//!
//! The source is in two parts: `base/` is the base, `notes/` is the sample a fork replaces. The base
//! never names the sample; this file is where the two meet. It hands the sample to the base
//! ([`APP_FEATURE`]), registers the sample's commands beside the base's (the invoke handler below, with
//! `build.rs` reading the sample's command group), and wires what the sample tells its windows. It
//! re-exports every base module at the crate root, so `crate::runtime::…` and
//! `ari_base_lib::runtime::…` keep working.

pub mod base;
/// The sample feature (the memo window): domain, screen commands and agent tools — dev guide §6.2.
pub mod notes;

pub use base::{
    agent_setup, auth, capabilities, command_names, commands_settings, crypto, download, external, feature, http, logbuf, metrics, runtime, shell,
    state, storage, transport, tray, ui_update, updater, user_folders,
};

/// The app's access control as it runs — the base's capability files and the feature's together.
#[cfg(test)]
mod acl_tests;

/// The app's own feature, as the base takes it (`feature::AppFeature`): its window, commands, tools
/// and schema steps. A fork puts its own feature here.
pub static APP_FEATURE: &feature::AppFeature = &notes::FEATURE;
#[cfg(feature = "standalone")]
pub use base::standalone;
pub use base::localmodel;

use tauri::{AppHandle, Manager, RunEvent};
#[cfg(feature = "servers")]
use tauri_plugin_deep_link::DeepLinkExt;

use crate::state::{AppState, SharedState, SharedStorage};
use crate::storage::{Storage, StorageError};

/// The settings window's label.
pub(crate) const SETTINGS_LABEL: &str = "settings";
/// The 활동 로그 window (RLY-5-19). Its own window rather than a section of 설정: it is read
/// *while* something is wrong — usually beside the browser that is stuck — and a log living three
/// sections down a settings page is one that gets scrolled away from the moment anything changes.
pub(crate) const LOGS_LABEL: &str = "logs";
/// `brand.json` `deepLinkScheme` as `<scheme>://`, or empty when it is null — and then nothing is a
/// deep link: no scheme is registered (`tauri.conf.json` has no `deep-link` entry), no handler is
/// attached, and no argument is read as one. A link's one action, `open`, is the `servers` module's:
/// without it a link is recognised (and kept out of the log) but nothing acts on it.
const DEEP_LINK_SCHEME: &str = env!("BRAND_DEEP_LINK_PREFIX");

/// The first path segment of a deep link, lowercased.
#[cfg(feature = "servers")]
fn deep_link_action(url: &str) -> Option<String> {
    deep_link_action_in(DEEP_LINK_SCHEME, url)
}

/// [`deep_link_action`] for the scheme prefix `prefix` (`<scheme>://`); `None` for any url when the
/// prefix is empty.
///
/// Custom schemes have no authority, so `<scheme>://open?url=1` parses with "open" as the host
/// in some stacks and as the first path segment in others. Both spellings mean the same thing
/// here, so the string is taken apart directly rather than through a URL parser.
fn deep_link_action_in(prefix: &str, url: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let rest = url.strip_prefix(prefix)?;
    let rest = rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_matches('/');
    let first = rest.split('/').next().unwrap_or_default();
    if first.is_empty() {
        None
    } else {
        Some(first.to_ascii_lowercase())
    }
}

/// A second launch's arguments, for the log. A deep link in them is cut to its action: on Windows
/// and Linux the link arrives here, and `<scheme>://oauth?code=…` is a credential the settings
/// window's 활동 로그 must not show.
fn redacted_argv(argv: &[String]) -> Vec<String> {
    redacted_argv_in(DEEP_LINK_SCHEME, argv)
}

/// [`redacted_argv`] for the scheme prefix `prefix`.
fn redacted_argv_in(prefix: &str, argv: &[String]) -> Vec<String> {
    argv.iter()
        .map(|arg| {
            if is_deep_link_in(prefix, arg) {
                format!("{prefix}{}", deep_link_action_in(prefix, arg).unwrap_or_default())
            } else {
                arg.clone()
            }
        })
        .collect()
}

/// Whether `arg` is a deep link of the scheme prefix `prefix` — never when there is no scheme.
fn is_deep_link_in(prefix: &str, arg: &str) -> bool {
    !prefix.is_empty() && arg.starts_with(prefix)
}

/// Handles one incoming deep link. One action: `open` (IST-86-3).
#[cfg(feature = "servers")]
fn handle_deep_link(app: &AppHandle, url: &str) {
    let action = deep_link_action(url);
    // Scheme and action only: a link's query can carry a credential (an OAuth code did), and this
    // line goes into the log the settings window shows.
    eprintln!("[relay] deep link: {DEEP_LINK_SCHEME}{}", action.as_deref().unwrap_or_default());
    match action.as_deref() {
        Some(shell::OPEN_ACTION) => shell::route_open_link(app, url),
        other => eprintln!("[relay] deep link action {other:?} is not handled"),
    }
}

/// Opens the settings window, or focuses it if it is already there (`shell::app_windows`).
pub fn open_settings_window(app: &AppHandle) {
    shell::app_windows::open(app, shell::app_windows::AppWindow::Settings, None);
}

/// The settings window on its 업데이트 section.
pub fn open_update_settings(app: &AppHandle) {
    shell::app_windows::open(
        app,
        shell::app_windows::AppWindow::Settings,
        Some(shell::app_windows::Signal::show_updates()),
    );
}

/// Opens the 활동 로그 window, or focuses it if it is already there.
pub fn open_logs_window(app: &AppHandle) {
    shell::app_windows::open(app, shell::app_windows::AppWindow::Logs, None);
}

/// Shows the 단독버전 page from the menu or a link: in a window already on one of the app's own
/// pages, or else a new one. It has no window of its own, so the first run stays in one window.
#[cfg(feature = "standalone")]
pub fn open_standalone_window(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = shell::servers::open_standalone_page(&handle).await {
            eprintln!("[standalone] 단독버전 페이지를 열지 못했습니다: {e}");
        }
    });
}

/// Opens the protected store at startup and records what happened.
///
/// Returns `false` when the process is on its way out, so `setup` stops rather than putting a tray
/// icon up for an app that is about to disappear.
fn open_storage(app: &AppHandle) -> bool {
    match Storage::open(app) {
        Ok(storage) => {
            eprintln!("[relay] storage open at {}", storage.dir().display());
            // The usage ledger keeps 400 days (plan P4 §5.6).
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            if let Err(e) = runtime::usage::prune(&storage, now_ms) {
                eprintln!("[relay] 오래된 사용량을 지우지 못했습니다: {e}");
            }
            let managed = app.state::<SharedStorage>();
            let mut slot = managed.0.lock().expect("storage lock");
            *slot = Some(storage);
            // Runner keys and login tokens are sealed rows of this database (plan P4 §5.5).
            storage::secrets::attach_sealed_storage(std::sync::Arc::clone(&managed.0));
            true
        }
        // A key entry that exists but is unusable lands here too: from the user's side it is the
        // same fact — the protected store cannot produce the key — and the same answer. So does a
        // database whose key is gone (S-35): the log names the reason, and storage stays shut
        // rather than starting empty beside rows nobody can read.
        Err(
            e @ (StorageError::ProtectedStoreUnavailable(_)
            | StorageError::MalformedStorageKey
            | StorageError::StorageKeyLost { .. }),
        ) => {
            // The one failure the app stays up for. There is no window to explain it in, so the
            // tray carries the message and every command is refused until a restart finds the
            // credential store working. Nothing is written in the clear in the meantime.
            eprintln!("[relay] {e}");
            let managed = app.state::<SharedState>();
            let mut state = managed.0.lock().expect("state lock");
            state.protected_store_unavailable = true;
            true
        }
        Err(e) => {
            // `AlreadyRunning` means a second process owns the data directory — the single-instance
            // plugin missed it, so this one leaves. Anything else (a broken database, an unwritable
            // directory) is not something a tray icon can usefully offer to work around.
            eprintln!("[relay] storage unavailable, exiting: {e}");
            app.exit(1);
            false
        }
    }
}

/// The compile-time context: the config, the assets and the resolved ACL. A function of its own so
/// the ACL tests can resolve against what the app actually runs with.
fn tauri_context() -> tauri::Context {
    tauri::generate_context!()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Whether this process is running from a `.app` bundle (RLY-5-89).
///
/// On macOS the answer decides whether a deep link can reach it at all: a bare binary out of
/// `target/debug` has no `Info.plist`, so LaunchServices does not know it is this app and hands
/// every link to a freshly launched bundle instead. Everywhere else there is no such thing, and the
/// answer is `true` so nothing is warned about.
fn running_from_bundle() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    std::env::current_exe()
        .map(|path| is_bundle_path(&path.to_string_lossy()))
        .unwrap_or(true)
}

/// The path test behind [`running_from_bundle`], separated so it can be checked without moving the
/// running executable. A macOS bundle always runs its binary from `<name>.app/Contents/MacOS/`.
fn is_bundle_path(path: &str) -> bool {
    path.contains(".app/Contents/MacOS/")
}

pub fn run() {
    // `<binary> --mcp`: an agent on this computer runs the app's binary as its MCP server over stdio
    // (`external::shim`). Before everything else — no Tauri, no window, no single-instance hand-over
    // (which would give the running app this argv), and nothing that takes stderr or writes to
    // stdout, which carries only JSON-RPC from here.
    if std::env::args().nth(1).as_deref() == Some(external::SHIM_ARG) {
        std::process::exit(external::shim::run());
    }
    // Before anything writes a line: from here on every `[relay] …` message is also kept in memory
    // for the settings window's 활동 로그 (RLY-5-16). Started from Finder this process has no
    // terminal, so without it the account of what happened is lost.
    logbuf::install();
    // Every TLS connection on aws-lc-rs, post-quantum key exchange first (`base::http`), before a
    // plugin installs a provider of its own.
    base::http::install_tls_provider();
    // Once, at the top of the log: a bare binary cannot receive a deep link, which makes an
    // `open` link fail in a way that looks like the browser's fault (RLY-5-89). Only for a brand
    // that has deep links.
    if !DEEP_LINK_SCHEME.is_empty() && !running_from_bundle() {
        eprintln!(
            "[relay] 번들이 아닌 바이너리로 실행 중입니다 — 딥 링크가 이 프로세스에 도달하지 않습니다. 링크를 테스트하려면 번들(.app)로 빌드해 실행하세요."
        );
    }
    let mut context = tauri_context();
    // A dev build loads from `devUrl`, and shares the real data folder with an installed app.
    if !cfg!(dev) {
        ui_update::install(&mut context);
    }
    let builder = tauri::Builder::default();
    // The server windows' throttled geometry save and the restore a deep link waits on.
    #[cfg(feature = "servers")]
    let builder = builder.manage(shell::WindowStateLastSave::new()).manage(shell::SessionRestored::new());
    builder
        // Must be registered before every other plugin so it runs first. Unlike `desktop/` this is
        // not platform-gated: the instance that owns the tray has to stay the only one, so a second
        // launch always hands its arguments over and exits. The `deep-link` feature
        // makes the plugin pass argv to the deep-link plugin before this callback runs, which is
        // what delivers the brand's deep link to `on_open_url` in the original instance.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            eprintln!("[relay] second instance forwarded: {:?}", redacted_argv(&argv));
            // macOS never gets the URL through argv; there it arrives as an Apple event handled by
            // the deep-link plugin directly — **in the process LaunchServices started**, which is the
            // one that just handed over and exited. That is fine when the instance staying alive is
            // a bundle, because LaunchServices sends the event there instead of launching anything.
            // It is not fine when this process is a bare `target/debug` binary: it has no
            // `Info.plist`, so it is not the app as far as LaunchServices is concerned, every link
            // launches the bundle afresh, and the URL dies with it. Said out loud here because the
            // symptom otherwise is a browser waiting for ever on a window that never opens
            // (RLY-5-89).
            if !DEEP_LINK_SCHEME.is_empty() && !running_from_bundle() {
                eprintln!(
                    "[relay] 이 프로세스는 번들이 아니라 딥 링크를 받지 못합니다 — 방금 전달된 연결 요청은 버려졌습니다. 이 프로세스를 끝내고 번들(.app)로 빌드해 다시 실행하세요."
                );
            }
            // A second launch with no link in it is someone asking for the app (IST-86-3).
            let asked_for_a_window = !argv
                .iter()
                .any(|arg| arg == shell::BACKGROUND_ARG || is_deep_link_in(DEEP_LINK_SCHEME, arg));
            // Not inline: on Windows this callback runs inside the WM_COPYDATA handler of the plugin's
            // message window, on the main thread but outside tao's event handler. A window built here
            // runs the plugins' `on_window_ready` inline with the plugin store locked; the placement
            // plugin's `set_position` then sends WM_MOVE synchronously, tao delivers it straight into
            // the run loop (nothing tells it to buffer), and the run loop locks the plugin store again
            // on the same thread — the app froze. `run_on_main_thread` would not help: called on the
            // main thread it runs inline. From a worker, window creation and `on_window_ready` are
            // queued to the event loop instead, where tao buffers the WM_MOVE until the handler
            // returns. On macOS this callback already runs on a worker, so nothing changes there.
            if asked_for_a_window {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { shell::open_app(&app) });
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init())
        // The only way a tray app can ask the user anything. Design §8: 대상 컴퓨터의 네이티브
        // 확인이 필요한 동작은 원격 승인으로 우회하지 않는다 — see `runtime::native`.
        .plugin(tauri_plugin_dialog::init())
        // OS notifications, from Rust only (`shell::notice`: something in the settings needs the
        // person). No capability grants a page the plugin's commands.
        .plugin(tauri_plugin_notification::init())
        // RLY-5-5. The endpoints are not configured here: each registered server publishes its own
        // builds, so `updater::check_now` assembles `latest-{{target}}.json` per origin at
        // check time. `tauri.conf.json` carries only the public key the signatures verify against.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // RLY-5-5. Opt-in launch at login, default off; the only thing that ever switches it is
        // `settings_set_autostart`. `LaunchAgent` rather than the deprecated login-item API. The
        // argument is what keeps a login launch in the tray instead of opening a window on every
        // boot (IST-86-3).
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![shell::BACKGROUND_ARG]),
        ))
        // IST-86-3. Geometry is restored by the placement plugin instead: the plugin's own restore
        // came back at twice the size on a scaled display, and doing it there keeps one code path
        // that can also clamp the result to a monitor that still exists. Saving is unaffected — the
        // throttled save in `shell::on_window_event` records every flag.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_filename(shell::placement::WINDOW_STATE_FILE)
                .with_filter(shell::is_shell_window)
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        & !tauri_plugin_window_state::StateFlags::SIZE
                        & !tauri_plugin_window_state::StateFlags::POSITION
                        // Visibility is ours: windows start hidden and are revealed once their page
                        // is ready. Restoring a saved `visible: true` put the picker on screen
                        // before anything had loaded.
                        & !tauri_plugin_window_state::StateFlags::VISIBLE,
                )
                .build(),
        )
        .plugin(shell::placement::window_placement_plugin())
        .on_page_load(shell::on_page_load)
        .on_window_event(shell::on_window_event)
        // Empty until `setup` reads the `deployments` table (RLY-1-6). There is no seed: an app
        // that shows a server it is not registered with would offer to open a browser at it.
        .manage(SharedState::new(AppState::default()))
        .manage(SharedStorage::empty())
        .manage(updater::UpdateStatusStore::default())
        // The ACL decides who may call what. The guard adds, for the token commands alone, that the
        // caller has to be the document the window actually committed
        // (`shell::window_login`).
        .invoke_handler(shell::window_login::guard_token_commands(tauri::generate_handler![
            commands_settings::settings_get,
            commands_settings::settings_capabilities,
            // RLY-5-6. The 진단 table, so a user can read (and copy) the numbers design §9 gates
            // the rollout on without a debugger or a log file.
            commands_settings::settings_metrics,
            // RLY-5-16. What the app has been doing, for the same reason as the 진단 table above:
            // a stalled registration has to be readable without a terminal.
            commands_settings::logs_recent,
            commands_settings::logs_clear,
            commands_settings::confirm_pending,
            commands_settings::confirm_answer,
            commands_settings::settings_set_device_name,
            // RLY-5-5. Launch at login is a property of this computer, not of any server.
            commands_settings::settings_set_autostart,
            // IST-86-4 (U4). Whether window logins are kept across a restart.
            commands_settings::settings_set_keep_window_logins,
            // Whether a launch starts in the tray with no window.
            commands_settings::settings_set_start_in_tray,
            ui_update::ui_booted,
            commands_settings::settings_set_update_address,
            commands_settings::settings_update_status,
            commands_settings::settings_check_updates,
            commands_settings::settings_install_app_update,
            commands_settings::settings_restart_for_ui_update,
            commands_settings::deployments_remove,
            commands_settings::deployments_clear_history,
            commands_settings::deployments_set_label,
            // RLY-5-4: 연결 일시 중지, from the settings window.
            commands_settings::deployments_pause,
            commands_settings::runners_authenticate,
            commands_settings::accounts_add,
            commands_settings::accounts_sign_in,
            commands_settings::accounts_cancel_sign_in,
            commands_settings::accounts_status,
            commands_settings::accounts_remove,
            commands_settings::accounts_set_name,
            commands_settings::accounts_set_credential,
            commands_settings::accounts_set_tools,
            commands_settings::accounts_set_prices,
            commands_settings::accounts_models,
            commands_settings::accounts_set_models,
            commands_settings::accounts_set_defaults,
            commands_settings::accounts_env,
            commands_settings::accounts_set_env,
            commands_settings::accounts_test,
            commands_settings::accounts_usage,
            // IST-86-3. The window commands. Who may call which is `command_names.rs`.
            #[cfg(feature = "servers")]
            shell::commands::app_version,
            #[cfg(feature = "servers")]
            shell::commands::list_servers,
            #[cfg(feature = "servers")]
            shell::commands::remove_server,
            #[cfg(feature = "servers")]
            shell::commands::connect_server,
            #[cfg(feature = "servers")]
            shell::commands::probe_server,
            #[cfg(feature = "servers")]
            shell::commands::open_server_window,
            #[cfg(feature = "servers")]
            shell::commands::content_filter_error,
            #[cfg(feature = "servers")]
            shell::commands::server_to_prefill,
            #[cfg(feature = "servers")]
            shell::commands::set_window_title,
            #[cfg(feature = "servers")]
            shell::commands::disconnect_server,
            #[cfg(feature = "servers")]
            shell::commands::open_external_window,
            #[cfg(feature = "servers")]
            shell::commands::toggle_tab_overview,
            #[cfg(feature = "servers")]
            shell::window_login::save_auth_token,
            #[cfg(feature = "servers")]
            shell::window_login::resolve_window_login,
            #[cfg(feature = "servers")]
            shell::window_login::clear_auth_token,
            // IST-86-4. A server window's agent connection; see `shell::agent_window`.
            shell::agent_window::agent_window_status,
            shell::agent_window::agent_window_attach,
            shell::agent_window::agent_loopback_frame,
            // T3: connecting a server window's account, as the app's feature decides (`shell::server_trust`).
            #[cfg(feature = "servers")]
            shell::agent_window::agent_window_enroll,
            #[cfg(feature = "servers")]
            shell::agent_window::agent_window_retry,
            // Moving between the app's own windows (`shell::app_windows`).
            shell::app_windows::open_app_window,
            // The sample feature (dev guide §6.2). Who may call them: the feature's command group,
            // `notes::command_names::COMMANDS` (`APP_FEATURE.commands`).
            notes::commands::notes_list,
            notes::commands::notes_get,
            notes::commands::notes_add,
            notes::commands::notes_update,
            notes::commands::notes_delete,
            notes::commands::notes_set_chat,
            notes::commands::notes_restore,
            // The memo window's way to the small chat window. Who may call it: `command_names::CHAT_NAV`.
            shell::app_windows::open_chat_window,
            // The chat window's page growing its window with its message box. Who may call it: `command_names::CHAT_WINDOW`.
            shell::app_windows::chat_window_grow,
            shell::app_windows::subject_chat,
            shell::app_windows::conversation_document,
            // The runner guide's page (`shell::runner_guide`). Who may call them: `command_names::RUNNER_GUIDE`.
            shell::runner_guide::runner_guide_close,
            // The setup window's (`agent_setup`), the same page's.
            agent_setup::commands::setup_status,
            agent_setup::commands::setup_use_found,
            agent_setup::commands::setup_use_built_in,
            agent_setup::commands::setup_open_install_page,
            shell::runner_guide::runner_guide_install_claude_code,
            shell::runner_guide::runner_guide_sign_in_claude_code,
            // IST-86-5. The Standalone server; the last one is a server window's, not the tray's.
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_status,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_install,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_delete_data,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_delete_package,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_start,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_stop,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_install_latest,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_check_update,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_cancel_install,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_open_server,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_reveal_data,
            #[cfg(feature = "standalone")]
            standalone::commands::open_standalone_page,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_card_state,
            #[cfg(feature = "standalone")]
            standalone::commands::standalone_renew_login,
            localmodel::commands::localmodel_status,
            localmodel::commands::localmodel_download,
            localmodel::commands::localmodel_cancel,
            localmodel::commands::localmodel_discard,
            localmodel::commands::localmodel_remove,
            localmodel::commands::localmodel_stop,
            localmodel::commands::localmodel_found,
            localmodel::commands::localmodel_pick_file,
            localmodel::commands::localmodel_use,
            localmodel::commands::localmodel_hub,
            localmodel::commands::localmodel_lora_download,
            localmodel::commands::localmodel_lora_pick,
            localmodel::commands::localmodel_lora_remove,
            // Agents on this computer using the feature's tools. Who may call them: `command_names::EXTERNAL_AGENTS`.
            base::external::commands::external_agents_status,
            base::external::commands::external_agents_set_enabled,
            base::external::commands::external_agents_register,
            base::external::commands::external_agents_unregister,
        ]))
        .setup(|app| {
            // Resolved before the store so a failure here is reported once rather than twice;
            // `Storage::open` derives the same directory, and the runtime context needs it even on
            // the run where the store could not be opened.
            let data_dir = match storage::data_dir(app.handle()) {
                Ok(dir) => dir,
                Err(e) => {
                    eprintln!("[relay] no app data directory, exiting: {e}");
                    app.handle().exit(1);
                    return Ok(());
                }
            };

            // The optional modules' capabilities (`shell::module_capabilities`), before anything can
            // open a window that would need them. Not in `tauri.conf.json`: their commands and
            // permissions exist only in a build with the module, and only such a build grants them.
            for capability in shell::module_capabilities() {
                app.add_capability(capability)?;
            }

            // A launch at login, or any launch with 시작할 때 창 없이 on, stays a menu-bar item: no
            // Dock icon and no app menu until a window opens. `shell::window_opening` and the last
            // window closing move between the two from there on. Decided before the store opens,
            // which can sit on a keychain prompt, so the Dock icon is gone from the start. A restart
            // from an open window (`shell::mark_reopen_after_restart`) overrides the setting only.
            // Without a tray there is no setting (`shell::start_in_tray`), and a login launch opens
            // no window but keeps the Dock icon, which is then the way to the app.
            let reopen = shell::take_reopen_mark(&data_dir);
            let background = std::env::args().any(|arg| arg == shell::BACKGROUND_ARG)
                || (shell::start_in_tray(&data_dir) && !reopen);
            #[cfg(target_os = "macos")]
            if background && tray::ENABLED {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }

            // The folders the person sees go in Documents or the applications folder
            // (`user_folders`): the scratch folder an earlier build made in the home folder is
            // moved before any conversation can start in it.
            runtime::sandbox::move_scratch_out_of_home();

            // Before the tray, so the menu is built once already knowing whether the store is
            // usable rather than being rebuilt a moment later.
            if !open_storage(app.handle()) {
                return Ok(());
            }

            // After the store, so the context hands out an open one. When the credential store
            // refused, this is still built and `storage()` answers `StorageUnavailable` — the tray
            // keeps saying 보호 저장소 사용 불가 rather than the app having no context at all.
            let runtime: runtime::SharedRuntime = runtime::tauri_ctx::build(app.handle(), data_dir);
            let runtime_ref = runtime.clone();
            app.manage(runtime);

            // The loopback API (RLY-2-5). After the runtime context so the app is already in the
            // state the transport reports through `/v1/health`, and before the tray so the menu is
            // built with a port to show. `block_on` is only entered to get a tokio runtime context
            // — `start` binds synchronously and spawns its accept loops, so nothing is awaited here
            // and the chosen port is known by the time this line returns.
            // The app windows' approvals (IST-86-4). Empty at start: an approval belongs to one
            // document of one window and none outlives the run.
            // Window approvals, and the app feature's stored ones beside them if it keeps any
            // (`AppFeature::stored_browsers`; none by default).
            let browsers = std::sync::Arc::new(match feature::app().stored_browsers {
                Some(stored) => transport::ApprovedBrowsers::with_stored(stored),
                None => transport::ApprovedBrowsers::new(),
            });
            // The command core's §5 step 9 check (RLY-2-6), reading the **same** registry the
            // handshake does (RLY-2-7). It used to be a second list filled from the same query,
            // which is how the two come to disagree: a key revoked at runtime left one of them
            // still approving commands. One registry, one revocation.
            let core_scope = std::sync::Arc::new(runtime::commands::RegistryScope::new(
                runtime_ref.clone(),
                std::sync::Arc::clone(&browsers),
            ));

            // The one long-lived key this machine has (RLY-2-1). Read once: the loopback route
            // hands out its public half and signs the challenge transcript with its private half.
            // A credential store that refused leaves it unset, and the routes say so rather than
            // working around it (design §7.2).
            let identity = match crypto::device_identity::DeviceIdentity::load_or_create(
                runtime_ref.secrets(),
            ) {
                Ok(identity) => Some(std::sync::Arc::new(identity)),
                Err(e) => {
                    eprintln!("[relay] 기기 신원 키를 열 수 없습니다: {e}");
                    None
                }
            };

            // The runtime backend, built here rather than inside the loopback branch because the
            // lifecycle coordinator needs the *same* `SessionStore` — stopping a different one
            // would leave the real agents running.
            let backend = std::sync::Arc::new(runtime::commands::RuntimeBackend::new(
                runtime_ref.clone(),
            ));
            // RLY-3-8: `runners_authenticate` finishes a runner's own sign-in on this machine, and
            // it needs the *same* session store the conversations are running in.
            app.manage(std::sync::Arc::clone(&backend));

            // 연결 일시 중지 and 전체 작업 중단 (RLY-5-4): design §8 wants one place that knows what
            // stopping work means.
            //
            // The pause table it owns is shared with the loopback guard and the command core below,
            // so a paused server answers 503 and `command.rejected{paused}` from one fact.
            let lifecycle = {
                let ids = runtime_ref.clone();
                auth::Lifecycle::new(
                    runtime_ref.clone(),
                    std::sync::Arc::new(transport::PausedDeployments::new()),
                    std::sync::Arc::new(backend.sessions().clone())
                        as std::sync::Arc<dyn auth::SessionControl>,
                    std::sync::Arc::new(move || {
                        runtime::origins::list(ids.as_ref())
                            .map(|records| {
                                records.into_iter().map(|r| r.origin).collect()
                            })
                            .unwrap_or_default()
                    }),
                )
            };
            let pauses = std::sync::Arc::clone(lifecycle.pauses());
            {
                // The settings window reads `AppState`; the coordinator writes it here rather than
                // each caller remembering to. `force_status` because a resume has to move a server
                // that is *currently paused* — see `state::AppState`.
                let handle = app.handle().clone();
                lifecycle.set_status_sink(std::sync::Arc::new(
                    move |deployment_id: &str, status| {
                        let managed = handle.state::<SharedState>();
                        let mut guard = managed.0.lock().expect("state lock");
                        guard.force_status(deployment_id, status);
                    },
                ));
            }

            // The one-shot coordinator (plan P3 §1.7). The same session store again: a runner
            // that turns out to hold a session after all holds it in the backend's store.
            backend.set_oneshot(std::sync::Arc::new(runtime::oneshot::Oneshot::new(
                runtime_ref.clone(),
                std::sync::Arc::new(runtime::oneshot::RuntimeModelRunner::new(
                    runtime_ref.clone(),
                    backend.sessions().clone(),
                )),
            )));

            // What one-shot turns and asks left in each origin's `scratch/` when the app last ended
            // without its drop guards (P3 verification F1): before the transport admits any turn or ask.
            let swept = runtime::oneshot::sweep_scratch(runtime_ref.as_ref());
            if swept > 0 {
                eprintln!("[relay] 남은 단발 실행 폴더 {swept}개를 지웠습니다");
            }
            // What an earlier build kept in the clear in the data folder, sealed before anything reads
            // it (security review S-47, S-18): the default working folder in `settings.json`, and the
            // attachment files.
            if let Err(e) = runtime::context::seal_plaintext_default_cwd(runtime_ref.as_ref()) {
                eprintln!("[relay] 기본 작업 폴더를 봉인하지 못했습니다: {e}");
            }
            match runtime::attachments::seal_plaintext_files(runtime_ref.as_ref()) {
                Ok((0, 0)) => {}
                Ok((sealed, removed)) => {
                    eprintln!("[relay] 평문 첨부 {sealed}개를 봉인하고 {removed}개를 지웠습니다")
                }
                Err(e) => eprintln!("[relay] 평문 첨부 봉인 실패: {e}"),
            }
            // Records de-duplication no longer needs (P3 verification F2): a day-old control result,
            // or one whose conversation is gone, would otherwise be kept and replayable forever.
            match runtime::dedupe::prune_stale_records(runtime_ref.as_ref()) {
                Ok((0, 0)) => {}
                Ok((commands, events)) => {
                    eprintln!("[relay] 지난 명령 기록 {commands}개와 제어 이벤트 {events}개를 지웠습니다")
                }
                Err(e) => eprintln!("[relay] 지난 명령 기록 정리 실패: {e}"),
            }

            // App windows use this transport through IPC. A fork serving an external browser must
            // also provide browser approval, origin liveness and session cleanup; see the dev guide §2.3.
            match tauri::async_runtime::block_on(async {
                let host = transport::StorageHost::new(app.state::<SharedStorage>().slot())
                    // RLY-5-4: what makes a session-bound request of a paused server a 503.
                    .with_pauses(std::sync::Arc::clone(&pauses));
                // T2 ends with the child: a Standalone origin's sessions are served only while it
                // is the running server's (P2 verify T-2). Without the module the default answers
                // no for every origin, so only the bundled one is ever live.
                #[cfg(feature = "standalone")]
                let host = host.with_standalone_liveness({
                    let handle = app.handle().clone();
                    std::sync::Arc::new(move |origin: &str| standalone::is_live_origin(&handle, origin))
                });
                // T3: an origin the app's feature holds a connection to is served too
                // (`shell::server_trust::ServerTrust::live`). A feature without one serves none.
                let host = match feature::server_trust() {
                    Some(server) => host
                        .with_server_liveness(std::sync::Arc::new(move |origin: &str| server.live(origin)))
                        // And each account's sessions only while its own connection stands
                        // (security review L2), on the socket as through the window relay.
                        .with_account_liveness(std::sync::Arc::new(move |origin: &str, principal: &str| {
                            server.holds(origin, principal)
                        })),
                    None => host,
                };
                let host: std::sync::Arc<dyn transport::TransportHost> = std::sync::Arc::new(host);
                transport::start(
                    transport::LocalTransportConfig::default(),
                    host,
                    std::sync::Arc::clone(&browsers),
                )
            }) {
                Ok(handle) => {
                    eprintln!("[relay] loopback port {}", handle.port());
                    // What an app window's attach answer carries as `devicePublicJwk`. A
                    // credential store that refused leaves it unset.
                    if let Some(identity) = identity.as_ref() {
                        handle.transport().set_device_public_jwk(identity.public_jwk());
                        // And the private half, which signs the challenge transcript so a browser
                        // can tell this app apart from anything else answering on the port
                        // (RLY-4-1 결함 4). Without it `/v1/connections/challenge` answers 503.
                        handle
                            .transport()
                            .set_device_identity(identity.signing_key().clone());
                    }

                    // The shared command core (RLY-2-6). Attached after `start` because it needs
                    // the runtime context.
                    // No lease gate: the core's default `AlwaysActive` is the T3 seam (design §5.1).
                    let mut core = runtime::commands::CommandCore::new(
                        runtime_ref.clone(),
                        core_scope.clone() as std::sync::Arc<dyn runtime::commands::ScopeCheck>,
                        backend.clone() as std::sync::Arc<dyn runtime::commands::CommandBackend>,
                    );
                    // T3: a server whose connection lapsed refuses new work with `lease_inactive`;
                    // the app's own origins are not the feature's and always pass.
                    if let Some(server) = feature::server_trust() {
                        core = core.with_lease_gate(std::sync::Arc::new(shell::server_trust::ServerLeaseGate(server)));
                    }
                    // RLY-5-4: the same table the guard answers 503 from, so a paused server refuses
                    // a new turn with `command.rejected{paused}` instead of accepting one the
                    // browser could never see the result of.
                    core = core.with_pause_gate(std::sync::Arc::clone(&pauses));
                    let core = std::sync::Arc::new(core);
                    // S-01: 전체 작업 중단 ends every elevation the core holds.
                    lifecycle.set_elevations(std::sync::Arc::clone(core.elevations()));
                    // Plan P4 §1.5: the core's tool gate, for the MCP proxy and the one-shot runner.
                    backend.sessions().set_tool_gate(std::sync::Arc::clone(core.tool_gate()));
                    handle.attach_core(core);
                    // IST-86-4: an app window's agent connection ends with the document that made
                    // it — a commit, the window closing, or the page signing out.
                    {
                        let transport = std::sync::Arc::clone(handle.transport());
                        shell::window_login::on_document_gone(move |label| {
                            shell::agent_window::end_window(&transport, label);
                        });
                    }
                    app.manage(handle);

                    // The session→protocol translation (RLY-2-7). Without it a browser polling
                    // `GET /v1/conversations/:id/events?after=` would see command receipts and
                    // nothing else: the CLI's output is emitted under the session's own partition,
                    // in the runtime's own event vocabulary.
                    runtime::bridge::spawn(runtime_ref.clone());
                }
                // Not fatal: the tray and the settings window do
                // not depend on the loopback listener, and a machine that cannot bind loopback at
                // all is better served by an app that says so than by one that exits.
                Err(e) => eprintln!("[relay] loopback transport unavailable: {e}"),
            }

            // The real server list, before the tray is built from it (RLY-1-6). An empty list is
            // the ordinary first-run state and the menu says 등록된 서버 없음; a store that could
            // not be opened has already set `protected_store_unavailable`, and the menu leads with
            // that instead.
            let deployments = match runtime::origins::list(runtime_ref.as_ref()) {
                Ok(records) => {
                    let managed = app.state::<SharedState>();
                    let mut state = managed.0.lock().expect("state lock");
                    state.set_deployments(&records);
                    drop(state);
                    records
                }
                Err(e) => {
                    eprintln!("[relay] 서버 목록을 읽지 못했습니다: {e}");
                    Vec::new()
                }
            };

            // The sessions of the run before this one, and with them the conversation↔session join
            // (RLY-2-7). Their children are gone, so the records come back `Exited` and resumable;
            // what matters here is that a stored `conv_…` can still name the session it belongs to,
            // because without that every follow-up command on an existing conversation answers
            // "이 대화의 실행 세션을 찾을 수 없습니다" after a restart.
            // RLY-5-3's reconciliation runs in the same task, after the restore, because what it
            // compares against *is* the restored index: asked before, it would find no session for
            // any conversation and mark every open turn unverified on the strength of a read that
            // had not happened yet.
            let recovery = std::sync::Arc::new(runtime::recovery::Recovery::new(
                runtime_ref.clone(),
                std::sync::Arc::new(runtime::recovery::SessionStoreProbe::new(
                    backend.sessions().clone(),
                )),
            ));
            for record in &deployments {
                let backend = std::sync::Arc::clone(&backend);
                let recovery = std::sync::Arc::clone(&recovery);
                let deployment_id = record.origin.clone();
                tauri::async_runtime::spawn(async move {
                    match backend.restore(&deployment_id).await {
                        Ok(0) => {}
                        Ok(n) => eprintln!("[relay] {n} session(s) restored for {deployment_id}"),
                        Err(e) => eprintln!("[relay] 세션을 복원하지 못했습니다: {e}"),
                    }
                    // Design §8 — a turn the last run started and never finished is marked
                    // 중단·확인 불가 and its conversation's generation moves on. Nothing is re-run.
                    let report = recovery.reconcile_deployment(&deployment_id).await;
                    if !report.unverified_turns.is_empty() || report.unverified_commands > 0 {
                        eprintln!(
                            "[relay] 재시작 정리 {deployment_id}: 확인 불가 턴 {}건 · 확인 불가 명령 {}건",
                            report.unverified_turns.len(),
                            report.unverified_commands,
                        );
                    }
                });
            }

            // Attachments whose conversation is gone, and anything past a day (RLY-3-5). Uploaded
            // bytes have no other end: nothing refers to a file again once its turn has run, and
            // deleting on send would race the runner still reading it. So the sweep is at startup,
            // like the desktop app's `purge_staged_drops`.
            {
                let sweeper = std::sync::Arc::clone(&runtime_ref);
                tauri::async_runtime::spawn(async move {
                    runtime::attachments::sweep(sweeper.as_ref()).await;
                });
            }

            // The tray's 전체 작업 중단 and the settings window's pause reach the coordinator through
            // managed state (RLY-5-4).
            app.manage(std::sync::Arc::clone(&lifecycle));

            {
                // The name the user gave this machine, so `AppState` is not stale from the first
                // frame. `settings_get` reads the file directly; this is for whoever shows it
                // without going through the window.
                let name = commands_settings::read_device_name(runtime_ref.as_ref());
                let managed = app.state::<SharedState>();
                managed.0.lock().expect("state lock").device_name = name;
            }

            // Only a product that asks for one (`brand.json` `tray`) has a tray icon.
            if tray::ENABLED {
                tray::create_tray(app.handle())?;
                // IST-14. The same store every conversation and quick chat runs in.
                tray::spawn_busy_indicator(app.handle(), backend.sessions().clone());
            }

            // RLY-5-5. After the tray, because the tray is where the user can also ask for a check
            // and the menu should exist before the first automatic one can put a dialog up. Startup
            // check plus every six hours; quiet unless there is something to install.
            updater::spawn_periodic(app.handle());

            // RLY-5-6. One line per server in the app log every ten minutes, counts only. It is
            // what makes a report from a machine nobody can attach a debugger to readable — and
            // it is the same numbers the 진단 section of the settings window shows.
            metrics::spawn_logger();

            // IST-86-5. Before the windows, so a restored session can wait for its server.
            #[cfg(feature = "standalone")]
            standalone::setup(app.handle());
            // Before the windows: a server a run that died left is ended, and the runner type is
            // known before any conversation can call it.
            localmodel::setup(app.handle());
            // A click on a notice (`shell::notice`) opens the settings window on its section.
            shell::notice::install(app.handle());
            // Agents on this computer (`external`): the endpoint opens when that setting is on, and
            // the registrations are brought up to date in the background. After the command core
            // is attached, whose tool gate its grant answers from.
            external::start(app.handle());

            // IST-86-3. The windows, last: nothing above needs them, and a store that refused has
            // already been recorded for the tray to say so. Before the deep links, so a link that
            // launched the app waits for the session the window is about to restore.
            shell::setup(app.handle(), background);
            // An agent's tool changed the notes: the memo window reads them again.
            let handle = app.handle().clone();
            notes::on_change(move || shell::app_windows::tell_app_windows(&handle, None, notes::CHANGED_EVENT));

            // A link that launched the app is already waiting; `on_open_url` below only hears the
            // ones that arrive afterwards. Nothing at all when the brand has no scheme, or without
            // the `servers` module, whose windows are what a link opens.
            #[cfg(feature = "servers")]
            if !DEEP_LINK_SCHEME.is_empty() {
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    for url in urls {
                        handle_deep_link(app.handle(), url.as_ref());
                    }
                }
                let handle = app.handle().clone();
                app.deep_link().on_open_url(move |event| {
                    for url in event.urls() {
                        handle_deep_link(&handle, url.as_ref());
                    }
                });
                // macOS registers the scheme through the app bundle; the others need it at runtime,
                // which is also what makes `tauri dev` work there.
                #[cfg(any(windows, target_os = "linux"))]
                let _ = app.deep_link().register_all();
            }

            Ok(())
        })
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            shell::on_run_event(app, &event);
            // Postgres shuts down cleanly with the app; stdin closing would do it too, but late.
            #[cfg(feature = "standalone")]
            if let RunEvent::Exit = event {
                standalone::stop_on_exit(app);
            }
            if let RunEvent::Exit = event {
                localmodel::stop_on_exit(app);
            }
            // Closing the last window, or hiding the settings window, leaves zero visible windows,
            // which would otherwise end the process. Quit (`app.exit`) carries a code and is let
            // through (`shell::keeps_running`).
            if let RunEvent::ExitRequested { api, code, .. } = event {
                if shell::keeps_running(code) {
                    api.prevent_exit();
                }
            }
        });
}

#[cfg(test)]
mod bundle_tests {
    use super::is_bundle_path;

    /// RLY-5-89. A bare `target/debug` binary cannot receive a deep link, and the difference is
    /// visible in one place only: where it was started from.
    #[test]
    fn only_a_bundle_path_counts_as_a_bundle() {
        assert!(is_bundle_path(
            "/Users/x/target/debug/bundle/macos/Probe Desktop.app/Contents/MacOS/probe-desktop"
        ));
        assert!(is_bundle_path("/Applications/Probe Desktop.app/Contents/MacOS/relay"));
        // What `yarn dev` and the cargo runner start, which is the case this exists to catch.
        assert!(!is_bundle_path("/Users/x/desktop/src-tauri/target/debug/probe-desktop"));
        // A directory that merely has `.app` in its name is not one.
        assert!(!is_bundle_path("/Users/x/my.app.backup/probe-desktop"));
    }
}

#[cfg(test)]
mod tests {
    use super::{deep_link_action_in, redacted_argv_in, DEEP_LINK_SCHEME};

    /// A brand with a scheme, for the parsing tests: the template's own `brand.json` has none.
    const PROBE: &str = "probe://";

    #[test]
    fn a_deep_link_in_the_second_instances_arguments_is_logged_without_its_query() {
        let argv = vec![
            "/Applications/App".to_string(),
            "probe://oauth?state=probe_a&code=SECRET".to_string(),
            "--background".to_string(),
        ];
        let redacted = redacted_argv_in(PROBE, &argv);
        assert!(!format!("{redacted:?}").contains("SECRET"), "{redacted:?}");
        assert_eq!(redacted[1], "probe://oauth");
        assert_eq!(redacted[2], "--background");
    }

    /// The scheme is `brand.json`'s; with none (null), nothing is a deep link and nothing is cut.
    #[test]
    fn the_scheme_is_the_brands_and_without_one_nothing_is_a_link() {
        let brand: serde_json::Value = serde_json::from_str(include_str!("../../../brand.json")).unwrap();
        let expected = brand["deepLinkScheme"].as_str().map(|s| format!("{s}://")).unwrap_or_default();
        assert_eq!(DEEP_LINK_SCHEME, expected);
        assert_eq!(deep_link_action_in("", "probe://open?url=x"), None);
        let argv = vec!["probe://oauth?code=SECRET".to_string()];
        assert_eq!(redacted_argv_in("", &argv), argv);
    }

    /// Every window this app opens has to be listed in the capability file, or its webview is
    /// granted nothing and the core APIs it calls are refused — silently, from the page's side.
    /// That is how `설정` came to be the only listed window while two more were being opened.
    #[test]
    fn every_window_label_is_covered_by_the_capability_file() {
        for (label, file) in [
            (super::SETTINGS_LABEL, include_str!("../capabilities/default.json")),
            (super::SETTINGS_LABEL, include_str!("../capabilities/app-nav.json")),
            (super::SETTINGS_LABEL, include_str!("../capabilities/external-agents.json")),
            ("agent", include_str!("../capabilities/agent.json")),
            ("guide", include_str!("../capabilities/guide.json")),
            (super::LOGS_LABEL, include_str!("../capabilities/logs.json")),
            (crate::runtime::confirm_window::LABEL, include_str!("../capabilities/confirm.json")),
        ] {
            let capability: serde_json::Value = serde_json::from_str(file).unwrap();
            assert_eq!(capability["windows"], serde_json::json!([label]));
        }
        // The small chat window and the ones opened beside it (`shell::app_windows::is_chat_label`).
        let chat: serde_json::Value = serde_json::from_str(include_str!("../capabilities/chat.json")).unwrap();
        assert_eq!(chat["windows"], serde_json::json!(["chat", "chat-*"]));
        // The memo window and the tabs opened beside it (`feature::AppFeature::is_window`).
        let notes: serde_json::Value = serde_json::from_str(include_str!("../capabilities/notes.json")).unwrap();
        assert_eq!(notes["windows"], serde_json::json!(["notes", "notes-*"]));
    }

    #[test]
    fn deep_link_action_reads_the_open_link() {
        assert_eq!(
            deep_link_action_in(PROBE, "probe://open?url=https%3A%2F%2Fa.example.com"),
            Some(crate::shell::OPEN_ACTION.into())
        );
        // The old desktop's OAuth hand-off is told apart from it and handled by nothing.
        assert_eq!(deep_link_action_in(PROBE, "probe://oauth?code=abc"), Some("oauth".into()));
    }

    #[test]
    fn deep_link_action_reads_the_first_segment() {
        assert_eq!(deep_link_action_in(PROBE, "probe://open"), Some("open".into()));
        assert_eq!(
            deep_link_action_in(PROBE, "probe://open?url=abc"),
            Some("open".into())
        );
        assert_eq!(
            deep_link_action_in(PROBE, "probe:///open/extra"),
            Some("open".into())
        );
        assert_eq!(deep_link_action_in(PROBE, "probe://OPEN"), Some("open".into()));
        assert_eq!(deep_link_action_in(PROBE, "probe://"), None);
        assert_eq!(deep_link_action_in(PROBE, "probe-other://open"), None);
    }
}
