//! Simple Issue Tracker — tray-resident agent execution host.
//!
//! This crate (`standalone/`) is a fork of the relay app in `relay/` (IST-86-2). The relay keeps
//! shipping on its own identifiers; this app takes the old desktop shell's.
//!
//! The process puts a tray icon up, runs the agent runtime (sessions, runners, transports, storage)
//! behind it, and since IST-86-3 opens the old desktop shell's windows (`shell`) as well. Nothing
//! under `desktop/` is touched. Since IST-86-2 the identifiers are the old desktop shell's — bundle
//! `kr.typostudio.issue-tracker`, deep link `sitk://` — while the relay app in `relay/` keeps
//! `…-relay` and `sitk-relay://`.

pub mod capabilities;
pub mod command_names;
pub mod commands_settings;
pub mod auth;
pub mod crypto;
pub mod http;
/// RLY-5-6 — the four numbers design §9 gates the rollout on. In-process, counts only.
pub mod logbuf;
pub mod metrics;
pub mod runtime;
pub mod shell;
pub mod standalone;
pub mod state;
pub mod storage;
pub mod transport;
pub mod tray;
pub mod ui_update;
pub mod updater;

use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_deep_link::DeepLinkExt;

use crate::state::{AppState, SharedState, SharedStorage};
use crate::storage::{Storage, StorageError};

/// The settings window's label.
pub(crate) const SETTINGS_LABEL: &str = "settings";
const SETTINGS_TITLE: &str = concat!(env!("BRAND_PRODUCT_NAME"), " 설정");
/// The 활동 로그 window (RLY-5-19). Its own window rather than a section of 설정: it is read
/// *while* something is wrong — usually beside the browser that is stuck — and a log living three
/// sections down a settings page is one that gets scrolled away from the moment anything changes.
pub(crate) const LOGS_LABEL: &str = "logs";
const LOGS_TITLE: &str = concat!(env!("BRAND_PRODUCT_NAME"), " — 활동 로그");
const DEEP_LINK_SCHEME: &str = "sitk://";

/// The first path segment of a `sitk://` link, lowercased.
///
/// Custom schemes have no authority, so `sitk://pair?code=1` parses with "pair" as the host
/// in some stacks and as the first path segment in others. Both spellings mean the same thing
/// here, so the string is taken apart directly rather than through a URL parser.
fn deep_link_action(url: &str) -> Option<String> {
    let rest = url.strip_prefix(DEEP_LINK_SCHEME)?;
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
/// and Linux the link arrives here, and `sitk://oauth?code=…` is a credential the settings window's
/// 활동 로그 must not show.
fn redacted_argv(argv: &[String]) -> Vec<String> {
    argv.iter()
        .map(|arg| {
            if arg.starts_with(DEEP_LINK_SCHEME) {
                format!("{DEEP_LINK_SCHEME}{}", deep_link_action(arg).unwrap_or_default())
            } else {
                arg.clone()
            }
        })
        .collect()
}

/// Handles one incoming deep link. Four actions: `pair` (RLY-2-4), `draft` (RLY-3-9), `open`
/// (IST-86-3) and `oauth`, an app window's system-browser sign-in coming back (IST-86-4).
fn handle_deep_link(app: &AppHandle, url: &str) {
    let action = deep_link_action(url);
    if action.as_deref() == Some(shell::oauth::OAUTH_ACTION) {
        // The query is an authorization code: it does not go into the log the settings window shows.
        eprintln!("[relay] deep link: sitk://oauth");
        shell::oauth::deliver(url);
        return;
    }
    eprintln!("[relay] deep link: {url}");
    match action.as_deref() {
        Some(auth::pairing::PAIR_ACTION) => handle_pair_deep_link(app, url),
        Some(auth::deeplink::DRAFT_ACTION) => handle_draft_deep_link(app, url),
        Some(shell::OPEN_ACTION) => shell::route_open_link(app, url),
        other => eprintln!("[relay] deep link action {other:?} is not handled"),
    }
}

/// The `pair` half.
///
/// The work happens on its own thread. `auth::pairing` blocks twice over — on the native
/// confirmation windows, and on the two HTTP calls to the deployment server — and both would
/// deadlock if run here: this is called from the Tauri setup hook and from the deep-link
/// callback, which are the main thread, and `tauri-plugin-dialog`'s blocking calls need the main
/// thread free to pump the dialog.
fn handle_pair_deep_link(app: &AppHandle, url: &str) {
    let app = app.clone();
    let url = url.to_string();
    std::thread::spawn(move || {
        let Some(runtime) = app
            .try_state::<runtime::SharedRuntime>()
            .map(|state| state.inner().clone())
        else {
            eprintln!("[relay] pairing refused: 런타임이 아직 준비되지 않았습니다");
            return;
        };
        // Without the loopback listener there is no port to register and nothing for the browser
        // to connect to, so the flow refuses rather than putting a device on the server's list
        // that nobody can reach.
        let (browsers, port) = match app.try_state::<transport::LocalTransportHandle>() {
            Some(handle) => (
                std::sync::Arc::clone(&handle.transport().browsers),
                Some(handle.port()),
            ),
            None => (std::sync::Arc::new(transport::ApprovedBrowsers::new()), None),
        };

        match auth::handle_pair_link(
            runtime.as_ref(),
            &auth::HttpPairingApi,
            &auth::RuntimeRegistrar,
            &browsers,
            port,
            &url,
        ) {
            // RLY-4-10/RLY-4-11: the pairing is also the sign-in, so there is no `NeedsLogin`
            // branch and nothing for the user to go and do in the settings window first — the
            // authority comes from the browser session that started the enrolment, and this app
            // collects what that session approved. `mcp_configured` says whether the deployment
            // handed over an agent credential — a server older than RLY-4-10 sends none, and the
            // pairing still stands, with no issue tools.
            Ok(paired) => {
                eprintln!(
                    "[relay] paired with {} as {} (account {}, mcp {})",
                    paired.deployment_id,
                    paired.device_id,
                    paired.account_user_id,
                    if paired.mcp_configured { "configured" } else { "none" }
                );
                start_lease_for(
                    &app,
                    runtime.as_ref(),
                    &paired.deployment_id,
                    &paired.account_user_id,
                );
            }
            Err(e) => eprintln!("[relay] pairing refused: {e}"),
        }
    });
}

/// Starts the permission lease for an account that has just paired with a server (RLY-5-22).
///
/// The renewal loops are otherwise started once, at boot, from the `enrollments` table — which is
/// right for a server that was already there and wrong for one added since. A pairing done while
/// the app is running left the deployment with no lease at all, and the first command the browser
/// sent came back `lease_inactive: 이 서버의 권한 임대가 유효하지 않아 새 작업을 받지 않습니다`.
/// The registration was fine; nothing had asked for the lease.
///
/// Per account (IST-75): only the account that just paired gets (re)started loops. The server's
/// other accounts are separate devices with their own leases and trigger loops, and restarting them
/// would only drop their state.
///
/// Reads the row back rather than taking the values from `Paired`, so the lease is started from the
/// same record boot would start it from — including the org id, which the pairing result does not
/// carry.
pub(crate) fn start_lease_for(
    app: &AppHandle,
    runtime: &dyn runtime::RuntimeContext,
    deployment_id: &str,
    account_user_id: &str,
) {
    let Some(leases) = app.try_state::<std::sync::Arc<auth::LeaseManager>>() else {
        eprintln!("[relay] 임대 관리자가 없어 {deployment_id} 의 임대를 시작하지 않습니다");
        return;
    };
    let row = runtime
        .storage()
        .map_err(|e| e.to_string())
        .and_then(|s| auth::load_enrollments(s.conn()).map_err(|e| e.to_string()));
    let rows = match row {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("[relay] {deployment_id} 의 등록을 읽지 못했습니다: {e}");
            return;
        }
    };
    let live_on_server = rows
        .iter()
        .filter(|row| row.deployment_id == deployment_id)
        .count();
    let Some(lease) = auth::lease_for_deployment(
        rows,
        deployment_id,
        account_user_id,
        runtime::deployments::SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
    ) else {
        eprintln!("[relay] {deployment_id} 의 등록이 없거나 조직이 없어 임대를 시작하지 않습니다");
        return;
    };
    // The trigger loop and the relayed-conversation loop sign with the device id too, and they were
    // only ever started at boot. A re-pairing replaces this computer's device on the server and
    // revokes the old one, so a loop left on the old id was answered `410 DEVICE_REVOKED` on every
    // poll — trigger jobs stayed `queued` until the app was restarted, with the lease reading fine.
    let triggers = app
        .try_state::<std::sync::Arc<runtime::triggers::TriggerWorker>>()
        .map(|state| std::sync::Arc::clone(state.inner()));
    // Only a loop that is already running: 원격 접근 is switched on separately (design §7), and a
    // pairing must not start it.
    let remote = app
        .try_state::<std::sync::Arc<transport::remote::RemoteLoop>>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .filter(|remote| remote.is_registered(deployment_id));
    // A tokio context: the loops are spawned tasks.
    let leases = std::sync::Arc::clone(leases.inner());
    tauri::async_runtime::block_on(async move {
        if let Some(triggers) = triggers {
            triggers.start_for(runtime::triggers::TriggerDeployment {
                deployment_id: lease.deployment_id.clone(),
                device_id: lease.device_id.clone(),
                org_id: lease.org_id.clone(),
                account_user_id: lease.account_user_id.clone(),
            });
        }
        if let Some(remote) = remote {
            // 원격 접근 runs one loop per server on one device (IST-75). With a second account now
            // connected there is no single device left to sign it with, so it stops rather than
            // carrying on as whichever account happened to start it.
            if live_on_server > 1 {
                remote.stop_for(&lease.deployment_id);
                eprintln!(
                    "[relay] {} 에 계정이 둘 이상 연결되어 원격 접근을 멈췄습니다",
                    lease.deployment_id
                );
            } else {
                remote.start_for(transport::remote::RemoteDeployment {
                    deployment_id: lease.deployment_id.clone(),
                    device_id: lease.device_id.clone(),
                    org_id: lease.org_id.clone(),
                });
            }
        }
        leases.start_for(lease);
    });
    eprintln!("[relay] {deployment_id} 의 {account_user_id} 계정 권한 임대를 시작했습니다");
}

/// The `draft` half (RLY-3-9): a third-party page filling a composer, and nothing else.
///
/// Its own thread for the same reason as `pair` — `opener` and the SQLite read both block — but
/// with none of its powers: no native window, no server call, no registration. A link naming a
/// server this app does not know is logged and dropped, because a page on somebody else's site
/// must not be able to raise a window here.
fn handle_draft_deep_link(app: &AppHandle, url: &str) {
    let app = app.clone();
    let url = url.to_string();
    std::thread::spawn(move || {
        let Some(runtime) = app
            .try_state::<runtime::SharedRuntime>()
            .map(|state| state.inner().clone())
        else {
            eprintln!("[relay] 초안 링크 거부: 런타임이 아직 준비되지 않았습니다");
            return;
        };
        match auth::handle_draft_link(
            runtime.as_ref(),
            auth::drafts().as_ref(),
            &auth::SystemBrowser(app.clone()),
            &url,
        ) {
            Ok(opened) => eprintln!("[relay] draft opened at {opened}"),
            Err(e) => eprintln!("[relay] 초안 링크 거부: {e}"),
        }
    });
}

/// Opens the settings window, or focuses it if it is already there. Built at runtime rather than
/// declared in `tauri.conf.json` so the app can start with nothing on screen.
pub fn open_settings_window(app: &AppHandle) {
    open_settings(app, None);
}

/// The settings window on its 업데이트 section.
pub fn open_update_settings(app: &AppHandle) {
    open_settings(app, Some("update"));
}

/// `section` is the page's own hash, which it listens for (`App.vue`).
fn open_settings(app: &AppHandle, section: Option<&str>) {
    // A tab of the window the user is in. With none on screen it opens on its own.
    #[cfg(target_os = "macos")]
    let group = shell::servers::tab_group_for_app_window(app);

    if let Some(window) = app.get_webview_window(SETTINGS_LABEL) {
        if let Some(section) = section {
            let _ = window.eval(format!("window.location.hash = '#{section}'"));
        }
        let _ = window.unminimize();
        let _ = window.show();
        #[cfg(target_os = "macos")]
        if let Some(group) = group {
            shell::servers::join_app_window_to_group(app, &window, group);
        }
        let _ = window.set_focus();
        return;
    }

    let url = match section {
        Some(section) => WebviewUrl::App(format!("index.html#{section}").into()),
        None => WebviewUrl::default(),
    };
    let builder = WebviewWindowBuilder::new(app, SETTINGS_LABEL, url)
        .title(SETTINGS_TITLE)
        // Wide enough for the side menu next to the server table's eight columns.
        .inner_size(1100.0, 700.0)
        .min_inner_size(820.0, 480.0)
        .resizable(true);
    #[cfg(target_os = "macos")]
    let builder = match &group {
        Some(group) => builder.tabbing_identifier(group),
        None => builder,
    };
    let window = match builder.build() {
        Ok(window) => window,
        Err(e) => {
            eprintln!("[relay] failed to open settings window: {e}");
            return;
        }
    };

    // Closing the settings window must not end the app — the tray is the app. Hiding also keeps
    // the webview warm, so reopening is instant.
    let handle = app.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(window) = handle.get_webview_window(SETTINGS_LABEL) {
                let _ = window.hide();
            }
        }
    });

    #[cfg(target_os = "macos")]
    if group.is_some() {
        shell::servers::join_tab_group(app, &window);
    }
    let _ = window.set_focus();
}

/// Opens the 활동 로그 window, or focuses it if it is already there.
///
/// Same shape as the settings window — closing hides rather than quits, because the tray is the
/// app — but wider than tall: these lines are long and are read in sequence.
pub fn open_logs_window(app: &AppHandle) {
    // A tab of the window the user is in, as with settings. With none on screen it opens on its own.
    #[cfg(target_os = "macos")]
    let group = shell::servers::tab_group_for_app_window(app);

    if let Some(window) = app.get_webview_window(LOGS_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        #[cfg(target_os = "macos")]
        if let Some(group) = group {
            shell::servers::join_app_window_to_group(app, &window, group);
        }
        let _ = window.set_focus();
        return;
    }

    let builder =
        WebviewWindowBuilder::new(app, LOGS_LABEL, WebviewUrl::App("index.html#logs".into()))
            .title(LOGS_TITLE)
            .inner_size(980.0, 560.0)
            .min_inner_size(560.0, 320.0)
            .resizable(true);
    #[cfg(target_os = "macos")]
    let builder = match &group {
        Some(group) => builder.tabbing_identifier(group),
        None => builder,
    };
    let window = match builder.build() {
        Ok(window) => window,
        Err(e) => {
            eprintln!("[relay] 활동 로그 창을 열지 못했습니다: {e}");
            return;
        }
    };

    let handle = app.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(window) = handle.get_webview_window(LOGS_LABEL) {
                let _ = window.hide();
            }
        }
    });

    #[cfg(target_os = "macos")]
    if group.is_some() {
        shell::servers::join_tab_group(app, &window);
    }
    let _ = window.set_focus();
}

/// Shows the 단독버전 page from the menu or a link: in a window already on one of the app's own
/// pages, or else a new one. It has no window of its own, so the first run stays in one window.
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
            let managed = app.state::<SharedStorage>();
            let mut slot = managed.0.lock().expect("storage lock");
            *slot = Some(storage);
            true
        }
        // A key entry that exists but is unusable lands here too: from the user's side it is the
        // same fact — the protected store cannot produce the key — and the same answer.
        Err(
            e @ (StorageError::ProtectedStoreUnavailable(_) | StorageError::MalformedStorageKey),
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
/// On macOS the answer decides whether `sitk://` can reach it at all: a bare binary out of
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
    // Before anything writes a line: from here on every `[relay] …` message is also kept in memory
    // for the settings window's 활동 로그 (RLY-5-16). Started from Finder this process has no
    // terminal, so without it the account of what happened is lost.
    logbuf::install();
    // Once, at the top of the log: a bare binary cannot receive a deep link, which makes pairing
    // impossible in a way that looks like the browser's fault (RLY-5-89).
    if !running_from_bundle() {
        eprintln!(
            "[relay] 번들이 아닌 바이너리로 실행 중입니다 — sitk:// 링크가 이 프로세스에 도달하지 않아 브라우저의 ‘이 컴퓨터 연결’ 이 끝나지 않습니다. 페어링을 테스트하려면 desktop/scripts/dev-bundle.sh 로 실행하세요."
        );
    }
    let mut context = tauri_context();
    // A dev build loads from `devUrl`, and shares the real data folder with an installed app.
    if !cfg!(dev) {
        ui_update::install(&mut context);
    }
    tauri::Builder::default()
        // Must be registered before every other plugin so it runs first. Unlike `desktop/` this is
        // not platform-gated: the instance that owns the tray has to stay the only one, so a second
        // launch always hands its arguments over and exits. The `deep-link` feature
        // makes the plugin pass argv to the deep-link plugin before this callback runs, which is
        // what delivers the `sitk://` URL to `on_open_url` in the original instance.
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
            if !running_from_bundle() {
                eprintln!(
                    "[relay] 이 프로세스는 번들이 아니라 sitk:// 링크를 받지 못합니다 — 방금 전달된 연결 요청은 버려졌습니다. 이 프로세스를 끝내고 desktop/scripts/dev-bundle.sh 로 다시 실행하세요."
                );
            }
            // A second launch with no link in it is someone asking for the app (IST-86-3).
            let asked_for_a_window = !argv
                .iter()
                .any(|arg| arg == shell::BACKGROUND_ARG || arg.starts_with(DEEP_LINK_SCHEME));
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
                tauri::async_runtime::spawn(async move { shell::open_main_window(&app) });
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init())
        // The only way a tray app can ask the user anything. Design §8: 대상 컴퓨터의 네이티브
        // 확인이 필요한 동작은 원격 승인으로 우회하지 않는다 — see `runtime::native`.
        .plugin(tauri_plugin_dialog::init())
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
                .with_filter(shell::servers::is_shell_window)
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
        .manage(shell::WindowStateLastSave::new())
        .manage(shell::SessionRestored::new())
        .on_page_load(shell::on_page_load)
        .on_window_event(shell::on_window_event)
        // Empty until `setup` reads the `deployments` table (RLY-1-6). There is no seed: an app
        // that shows a server it is not registered with would offer to open a browser at it.
        .manage(SharedState::new(AppState::default()))
        .manage(SharedStorage::empty())
        .manage(updater::UpdateStatusStore::default())
        // The ACL decides who may call what. The guard adds, for the token commands and the widget
        // hand-off alone, that the caller has to be the document the window actually committed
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
            // IST-29. How many trigger jobs run at once is this computer's limit too.
            commands_settings::settings_set_trigger_max_concurrent,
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
            commands_settings::deployments_add,
            commands_settings::deployments_remove,
            commands_settings::deployments_set_label,
            commands_settings::deployments_set_remote,
            // IST-86-4 (U3). Whether the app's windows may register this computer by themselves.
            commands_settings::deployments_set_auto_connect,
            // RLY-5-4: 연결 일시 중지, from the settings window.
            commands_settings::deployments_pause,
            // RLY-4-10. Disconnecting this computer from a server is the computer's own action, so
            // it is IPC and not a relay command — a page elsewhere cannot end a connection here.
            // There is no sign-in command: pairing is the sign-in (see `auth::disconnect`).
            commands_settings::deployments_logout,
            commands_settings::runners_authenticate,
            // RLY-4-4. Approving a browser happens through the deep link and a native window;
            // listing and revoking one is the settings screen's, and revoking is the production
            // writer for `approved_browsers.revoked_at` that RLY-4-1's review recorded as missing.
            commands_settings::browsers_list,
            commands_settings::browsers_revoke,
            // IST-86-3. The window commands. Who may call which is `command_names.rs`.
            shell::commands::app_version,
            shell::commands::list_servers,
            shell::commands::remove_server,
            shell::commands::connect_server,
            shell::commands::probe_server,
            shell::commands::open_server_window,
            shell::commands::content_filter_error,
            shell::commands::server_to_prefill,
            shell::commands::set_window_title,
            shell::commands::disconnect_server,
            shell::commands::open_external_window,
            shell::commands::toggle_tab_overview,
            shell::window_login::save_auth_token,
            shell::window_login::resolve_window_login,
            shell::window_login::clear_auth_token,
            shell::widget::widget_open_agent,
            shell::widget::widget_take_pending,
            // IST-86-4. A server window's agent connection; see `shell::agent_window`.
            shell::agent_window::agent_window_status,
            shell::agent_window::agent_window_enroll,
            shell::agent_window::agent_window_attach,
            shell::agent_window::agent_loopback_frame,
            shell::agent_window::agent_window_retry,
            // IST-86-4. Google/Slack sign-in in the system browser, for the calling document.
            shell::oauth::start_google_oauth,
            shell::oauth::start_slack_oauth,
            shell::oauth::cancel_oauth,
            // IST-86-5. The Standalone server; the last one is a server window's, not the tray's.
            standalone::commands::standalone_status,
            standalone::commands::standalone_install,
            standalone::commands::standalone_delete_data,
            standalone::commands::standalone_delete_package,
            standalone::commands::standalone_start,
            standalone::commands::standalone_stop,
            standalone::commands::standalone_install_latest,
            standalone::commands::standalone_check_update,
            standalone::commands::standalone_cancel_install,
            standalone::commands::standalone_open_server,
            standalone::commands::standalone_reveal_data,
            standalone::commands::standalone_check_runtime,
            standalone::commands::standalone_install_runtime,
            standalone::commands::standalone_open_runtime_link,
            standalone::commands::open_standalone_page,
            standalone::commands::standalone_card_state,
            standalone::commands::standalone_renew_login,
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

            // A launch at login, or any launch with 시작할 때 창 없이 on, stays a menu-bar item: no
            // Dock icon and no app menu until a window opens. `shell::window_opening` and the last
            // window closing move between the two from there on. Decided before the store opens,
            // which can sit on a keychain prompt, so the Dock icon is gone from the start. A restart
            // from an open window (`shell::mark_reopen_after_restart`) overrides the setting only.
            let reopen = shell::take_reopen_mark(&data_dir);
            let background = std::env::args().any(|arg| arg == shell::BACKGROUND_ARG)
                || (shell::start_in_tray(&data_dir) && !reopen);
            #[cfg(target_os = "macos")]
            if background {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }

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
            // The browsers pairing approved, read back from `approved_browsers` (RLY-2-4). Empty
            // means every `/v1/*` origin is refused, which is the right answer on a machine that
            // has not paired — and, unlike before, a machine that *has* paired comes back up still
            // paired.
            let browsers = std::sync::Arc::new(transport::ApprovedBrowsers::new());
            match runtime_ref
                .storage()
                .map_err(|e| e.to_string())
                .and_then(|storage| {
                    auth::load_approved_browsers(storage.conn()).map_err(|e| e.to_string())
                }) {
                Ok(entries) => {
                    eprintln!("[relay] {} approved browser(s) restored", entries.len());
                    browsers.replace_all(entries);
                }
                Err(e) => eprintln!("[relay] 승인된 브라우저 목록을 읽지 못했습니다: {e}"),
            }
            // The command core's §5 step 9 check (RLY-2-6), reading the **same** registry the
            // handshake does (RLY-2-7). It used to be a second list filled from the same query,
            // which is how the two come to disagree: a key revoked at runtime left one of them
            // still approving commands. One registry, one revocation.
            let core_scope = std::sync::Arc::new(runtime::commands::RegistryScope::new(
                runtime_ref.clone(),
                std::sync::Arc::clone(&browsers),
            ));

            // The one long-lived key this machine has (RLY-2-1). Read once and shared: the
            // loopback route hands out its public half, and the lease loop signs every heartbeat
            // with its private half. A credential store that refused leaves both without it, and
            // both say so rather than working around it (design §7.2).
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
            // lease manager needs the *same* `SessionStore` — interrupting a different one when a
            // lease runs out would leave the real agents running (RLY-2-11).
            let backend = std::sync::Arc::new(runtime::commands::RuntimeBackend::new(
                runtime_ref.clone(),
            ));
            // RLY-3-8: `runners_authenticate` finishes a runner's own sign-in on this machine, and
            // it needs the *same* session store the conversations are running in.
            app.manage(std::sync::Arc::clone(&backend));

            // How a connection ends (RLY-5-4). Built before the leases because the lease manager
            // interrupts *through* it: design §8 wants one place that knows what stopping work
            // means, and the manager keeps only the decision of when.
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
                    backend.jobs().clone(),
                    // RLY-4-10: 이 서버 연결 해제 — a signed `DELETE /api/agent/devices/:id`,
                    // which revokes the device and the agent token pairing minted with it. There is
                    // no account sign-out any more because there is no separate account sign-in.
                    std::sync::Arc::new(auth::DeviceLogout::new(
                        runtime_ref.clone(),
                        std::sync::Arc::new(auth::HttpDisconnectApi),
                    )) as std::sync::Arc<dyn auth::AccountLogout>,
                    std::sync::Arc::new(move || {
                        runtime::deployments::list_deployments(ids.as_ref())
                            .map(|records| {
                                records.into_iter().map(|r| r.deployment_id).collect()
                            })
                            .unwrap_or_default()
                    }),
                )
            };
            let pauses = std::sync::Arc::clone(lifecycle.pauses());
            {
                // The settings window reads `AppState`; the coordinator writes it here rather than
                // each caller remembering to. `force_status` because a logout has to move a server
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

            // The permission lease (RLY-2-11). One renewal loop per registered server (D8); the
            // loops themselves are started further down, once the server list has been read.
            let leases = identity.as_ref().map(|identity| {
                auth::LeaseManager::new(
                    runtime_ref.clone(),
                    std::sync::Arc::new(transport::remote::HttpLeaseApi),
                    std::sync::Arc::clone(identity),
                    // RLY-5-4: the interrupt an expired lease causes now lives in the coordinator,
                    // so a lease running out and a logout end work the same way.
                    std::sync::Arc::clone(&lifecycle) as std::sync::Arc<dyn auth::SessionInterrupter>,
                )
            });
            if let Some(leases) = leases.as_ref() {
                lifecycle
                    .set_leases(std::sync::Arc::clone(leases) as std::sync::Arc<dyn auth::LeaseControl>);
            }

            // The quick-chat coordinator (RLY-3-6). The same session store and job store again:
            // a quick chat on a CLI runner holds a session like any other conversation, and an
            // approved `start_issue_work` dispatches through the job store the work-tree locks
            // are taken in.
            backend.set_quickchat(std::sync::Arc::new(runtime::quickchat::QuickChat::new(
                runtime_ref.clone(),
                std::sync::Arc::new(runtime::quickchat::HttpTrackerApi),
                std::sync::Arc::new(runtime::quickchat::RuntimeModelRunner::new(
                    runtime_ref.clone(),
                    backend.sessions().clone(),
                )),
                std::sync::Arc::new(runtime::quickchat::RuntimeJobDispatcher::new(
                    runtime_ref.clone(),
                    backend.jobs().clone(),
                )),
            )));

            // The personal-trigger worker (RLY-3-7). Built from the *same* backend as the leases,
            // for the same reason: its jobs run in the session store the lease loop interrupts, and
            // they queue behind the work-tree locks of the job store. It is gated on the lease —
            // a server whose lease is not Active is not polled at all — so it is only built when
            // there are leases to gate it with.
            let triggers = leases.as_ref().map(|leases| {
                let worker = runtime::triggers::TriggerWorker::new(
                    runtime_ref.clone(),
                    std::sync::Arc::new(transport::remote::HttpTriggerApi),
                    std::sync::Arc::new(runtime::triggers::RuntimeSessionLauncher::new(
                        runtime_ref.clone(),
                        backend.sessions().clone(),
                    )),
                    backend.jobs().clone(),
                    // RLY-5-4: a paused server is not polled either, and it stops being polled
                    // without the pause having to deregister the loop — see `PausableLeaseGate`.
                    std::sync::Arc::new(auth::PausableLeaseGate::new(
                        std::sync::Arc::clone(leases) as std::sync::Arc<dyn auth::LeaseGate>,
                        std::sync::Arc::clone(&pauses),
                    )) as std::sync::Arc<dyn auth::LeaseGate>,
                );
                // `trigger.list` is a read of this worker's state, and the command core reaches it
                // through the backend.
                backend.set_triggers(std::sync::Arc::clone(&worker));
                lifecycle.set_triggers(
                    std::sync::Arc::clone(&worker) as std::sync::Arc<dyn auth::TriggerControl>
                );
                worker
            });

            // What the relayed path (RLY-4-3) needs from the loopback block below: the *same* command
            // core, so there is one de-duplication store and one event log across both connection
            // paths (design §8), and the session registry, which is where a relayed command's
            // `senderId` is resolved to key material. Both stay `None` when loopback would not bind
            // — with no session registry there are no keys and a relayed command could only be
            // refused, so there is nothing for a loop to do.
            let mut relay_core: Option<std::sync::Arc<runtime::commands::CommandCore>> = None;
            let mut relay_sessions: Option<std::sync::Arc<dyn transport::remote::RemoteSessions>> =
                None;

            match tauri::async_runtime::block_on(async {
                let host: std::sync::Arc<dyn transport::TransportHost> = std::sync::Arc::new(
                    transport::StorageHost::new(app.state::<SharedStorage>().slot())
                        // RLY-5-4: what makes a session-bound request of a paused server a 503.
                        .with_pauses(std::sync::Arc::clone(&pauses)),
                );
                transport::start(
                    transport::LocalTransportConfig::default(),
                    host,
                    std::sync::Arc::clone(&browsers),
                )
            }) {
                Ok(handle) => {
                    eprintln!("[relay] loopback port {}", handle.port());
                    // What `/v1/pairings/complete` answers with, so a browser can check that the
                    // key the server listed for this device is the key this machine holds
                    // (design §2). A credential store that refused leaves it unset and the route
                    // answers 503 rather than a key it cannot stand behind.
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
                    // the runtime context, and the same instance will be handed to the remote
                    // transport (RLY-4-3): design §8 wants one de-duplication store and one event
                    // log across both connection paths, not one per path.
                    let mut core = runtime::commands::CommandCore::new(
                        runtime_ref.clone(),
                        core_scope.clone() as std::sync::Arc<dyn runtime::commands::ScopeCheck>,
                        backend.clone() as std::sync::Arc<dyn runtime::commands::CommandBackend>,
                    );
                    if let Some(leases) = leases.as_ref() {
                        core = core.with_lease_gate(
                            std::sync::Arc::clone(leases) as std::sync::Arc<dyn auth::LeaseGate>
                        );
                    }
                    // RLY-5-4: the same table the guard answers 503 from, so a paused server refuses
                    // a new turn with `command.rejected{paused}` instead of accepting one the
                    // browser could never see the result of.
                    core = core.with_pause_gate(std::sync::Arc::clone(&pauses));
                    let core = std::sync::Arc::new(core);
                    // RLY-4-3b: `conversation.share` needs the core's own outbox — so a shared
                    // conversation's uploads count against the same ceiling a turn does — and the one
                    // call that asks a server to delete its copy.
                    backend.set_share(
                        core.outbox().clone(),
                        std::sync::Arc::new(runtime::share::HttpShareApi)
                            as std::sync::Arc<dyn runtime::share::ShareApi>,
                    );
                    relay_core = Some(std::sync::Arc::clone(&core));
                    relay_sessions = Some(std::sync::Arc::clone(handle.transport())
                        as std::sync::Arc<dyn transport::remote::RemoteSessions>);
                    handle.attach_core(core);
                    // A logout closes this server's browser sessions (RLY-5-4); the registry lives
                    // on the transport, so the coordinator is given the transport.
                    lifecycle.set_loopback(std::sync::Arc::clone(handle.transport())
                        as std::sync::Arc<dyn auth::LoopbackSessions>);
                    // RLY-4-10: ending a registration drops the browser approvals that hung off it,
                    // and the in-memory registry has to be rebuilt for that to take effect before
                    // the next restart.
                    lifecycle.set_browsers(std::sync::Arc::clone(&handle.transport().browsers));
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
                // Not fatal: the tray, the settings window and the remote transport (RLY-2-11) do
                // not depend on the loopback listener, and a machine that cannot bind loopback at
                // all is better served by an app that says so than by one that exits.
                Err(e) => eprintln!("[relay] loopback transport unavailable: {e}"),
            }

            // The real server list, before the tray is built from it (RLY-1-6). An empty list is
            // the ordinary first-run state and the menu says 등록된 서버 없음; a store that could
            // not be opened has already set `protected_store_unavailable`, and the menu leads with
            // that instead.
            let deployments = match runtime::deployments::list_deployments(runtime_ref.as_ref()) {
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
            let recovery = std::sync::Arc::new(
                runtime::recovery::Recovery::new(
                    runtime_ref.clone(),
                    std::sync::Arc::new(runtime::recovery::SessionStoreProbe::new(
                        backend.sessions().clone(),
                    )),
                )
                .with_jobs(backend.jobs().clone()),
            );
            // A trigger job the last run had claimed is reported aborted through the worker's own
            // path (`triggers::abort_running` reports before it kills), so the server stops showing
            // it as running instead of waiting out its lease.
            if let Some(triggers) = triggers.as_ref() {
                recovery.set_triggers(
                    std::sync::Arc::clone(triggers) as std::sync::Arc<dyn runtime::recovery::TriggerAbort>
                );
            }
            for record in &deployments {
                let backend = std::sync::Arc::clone(&backend);
                let recovery = std::sync::Arc::clone(&recovery);
                let deployment_id = record.deployment_id.clone();
                tauri::async_runtime::spawn(async move {
                    match backend.restore(&deployment_id).await {
                        Ok(0) => {}
                        Ok(n) => eprintln!("[relay] {n} session(s) restored for {deployment_id}"),
                        Err(e) => eprintln!("[relay] 세션을 복원하지 못했습니다: {e}"),
                    }
                    // Design §8 — a turn the last run started and never finished is marked
                    // 중단·확인 불가 and its conversation's generation moves on. Nothing is re-run.
                    let report = recovery.reconcile_deployment(&deployment_id).await;
                    if !report.unverified_turns.is_empty()
                        || !report.failed_jobs.is_empty()
                        || report.unverified_commands > 0
                    {
                        eprintln!(
                            "[relay] 재시작 정리 {deployment_id}: 확인 불가 턴 {}건 · 확인 불가 명령 {}건 · 실패 처리한 작업 {}건 · 전송 대기 {}건",
                            report.unverified_turns.len(),
                            report.unverified_commands,
                            report.failed_jobs.len(),
                            report.outbox_pending,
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

            // The lease loops, after the server list so the tray already has a row to update
            // (RLY-2-11). One per server this app still holds a `deviceId` on; a server that was
            // added but never paired has nothing to renew and no lease to show.
            if let Some(leases) = leases.as_ref() {
                let handle = app.handle().clone();
                let revocations = std::sync::Arc::clone(&lifecycle);
                // Weak: the manager holds this observer, and a strong handle back would be a cycle.
                let status_leases = std::sync::Arc::downgrade(leases);
                leases.set_observer(std::sync::Arc::new(move |deployment_id: &str, account_user_id: &str, state| {
                    // The server's status is the best of its accounts' (IST-75): one account's lease
                    // lapsing does not make a server another account is connected to look down.
                    let server_state = status_leases
                        .upgrade()
                        .and_then(|leases| leases.state(deployment_id))
                        .unwrap_or(state);
                    {
                        let managed = handle.state::<SharedState>();
                        let mut guard = managed.0.lock().expect("state lock");
                        guard.set_status(deployment_id, server_state.connection_status());
                    }
                    // RLY-5-4: 기기 회수 and 조직 접근 상실 are not just a label change. The lease
                    // loop has already interrupted the running turns (through the coordinator); this
                    // is the rest of design §8's sentence — the connection and the derived
                    // credentials go too, because they are finished on that server whatever this app
                    // does. Spawned rather than awaited: the observer is synchronous and runs on the
                    // renewal task, which `logout` stops.
                    // Per account (IST-75): the revoked account's connection ends, and the server's
                    // other accounts stay unless it was the last one.
                    let deployment_id = deployment_id.to_string();
                    let account_user_id = account_user_id.to_string();
                    let revocations = std::sync::Arc::clone(&revocations);
                    match state {
                        auth::LeaseState::Revoked => {
                            tauri::async_runtime::spawn(async move {
                                revocations
                                    .account_device_revoked(&deployment_id, &account_user_id)
                                    .await;
                            });
                        }
                        auth::LeaseState::OrgAccessLost => {
                            tauri::async_runtime::spawn(async move {
                                revocations
                                    .account_org_access_lost(&deployment_id, &account_user_id)
                                    .await;
                            });
                        }
                        _ => {}
                    }
                }));

                let enrolled = runtime_ref
                    .storage()
                    .map_err(|e| e.to_string())
                    .and_then(|s| auth::load_enrollments(s.conn()).map_err(|e| e.to_string()));
                match enrolled {
                    Ok(rows) => {
                        // A tokio context, for the same reason `transport::start` needs one: the
                        // loops are spawned tasks and `tokio::spawn` panics without a runtime.
                        // One loop per live registration — per account per server (IST-75).
                        tauri::async_runtime::block_on(async {
                            for row in rows {
                                let (deployment_id, device_id) =
                                    (row.deployment_id.clone(), row.device_id.clone());
                                let Some(lease) = auth::lease_for_enrollment(
                                    row,
                                    runtime::deployments::SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
                                ) else {
                                    eprintln!(
                                        "[relay] {deployment_id} 의 등록에 조직이 없어 임대를 시작하지 않습니다"
                                    );
                                    continue;
                                };
                                // Logged, like the pairing-time start: a lease that never starts is
                                // otherwise invisible until a command comes back `lease_inactive`.
                                eprintln!(
                                    "[relay] {deployment_id} 의 권한 임대를 시작합니다 (기기 {device_id}, 계정 {})",
                                    lease.account_user_id
                                );
                                leases.start_for(lease);
                            }
                        });
                    }
                    Err(e) => eprintln!("[relay] 기기 등록 목록을 읽지 못했습니다: {e}"),
                }
                // RLY-5-3's sleep detector, after the renewal loops so it has something to re-check.
                // A suspended machine comes back with every server-granted deadline older than the
                // monotonic timers noticed — `tokio::time::sleep` stops with the machine and
                // `SystemTime` does not — so the gap between the two clocks is measured and a jump
                // past a minute re-checks the leases and polls the trigger queues at once instead of
                // waiting out the rest of the interval.
                let watcher_ctx = runtime_ref.clone();
                let watcher_leases =
                    std::sync::Arc::clone(leases) as std::sync::Arc<dyn runtime::recovery::LeaseRecheck>;
                let watcher_polls = triggers.as_ref().map(|triggers| {
                    std::sync::Arc::clone(triggers) as std::sync::Arc<dyn runtime::recovery::PollReset>
                });
                tauri::async_runtime::spawn(async move {
                    runtime::recovery::watch_for_sleep(watcher_ctx, watcher_leases, watcher_polls)
                        .await;
                });
                app.manage(std::sync::Arc::clone(leases));
            }
            // The tray's 전체 작업 중단 and the settings window's pause and 연결 해제 all reach the
            // coordinator through managed state (RLY-5-4).
            app.manage(std::sync::Arc::clone(&lifecycle));

            // The trigger loops, alongside the lease loops and over the same enrolment rows: a
            // server this app holds no `deviceId` on has nothing to sign a queue listing with.
            if let Some(triggers) = triggers.as_ref() {
                let enrolled = runtime_ref
                    .storage()
                    .map_err(|e| e.to_string())
                    .and_then(|s| auth::load_enrollments(s.conn()).map_err(|e| e.to_string()));
                match enrolled {
                    Ok(rows) => {
                        tauri::async_runtime::block_on(async {
                            for row in rows {
                                let Some(org_id) = row.org_ids.first().cloned() else {
                                    continue; // already reported by the lease loop above
                                };
                                triggers.start_for(runtime::triggers::TriggerDeployment {
                                    deployment_id: row.deployment_id,
                                    device_id: row.device_id,
                                    org_id,
                                    account_user_id: row.account_user_id,
                                });
                            }
                        });
                    }
                    Err(e) => eprintln!("[relay] 트리거 워커를 시작하지 못했습니다: {e}"),
                }
                app.manage(std::sync::Arc::clone(triggers));
            }

            // The server-relayed conversation path (RLY-4-3). One independent loop, outbox and
            // backoff state per server (D8), started only for a server that has `remote_enabled` set
            // *and* an enrolment to sign with. Four things have to exist for it to be worth starting:
            // the command core and the session registry (both from the loopback block), the device
            // identity key, and the leases that gate it — without any one of them a relayed command
            // could only be refused.
            if let (Some(core), Some(sessions), Some(identity), Some(leases)) =
                (relay_core, relay_sessions, identity.as_ref(), leases.as_ref())
            {
                let remote = transport::remote::RemoteLoop::new(
                    runtime_ref.clone(),
                    std::sync::Arc::new(transport::remote::HttpRemoteApi),
                    core,
                    sessions,
                    std::sync::Arc::clone(identity),
                    // The same gate the trigger worker uses: a lease that is not Active and a server
                    // the user paused both read as "do not poll" (RLY-2-11, RLY-5-4).
                    std::sync::Arc::new(auth::PausableLeaseGate::new(
                        std::sync::Arc::clone(leases) as std::sync::Arc<dyn auth::LeaseGate>,
                        std::sync::Arc::clone(&pauses),
                    )) as std::sync::Arc<dyn auth::LeaseGate>,
                );

                let handle = app.handle().clone();
                let status_leases = std::sync::Arc::clone(leases);
                remote.set_observer(std::sync::Arc::new(move |deployment_id: &str, active: bool| {
                    // 원격 연결 while a browser on another computer is driving this one. When it
                    // stops, the status goes back to whatever the *lease* says rather than to a
                    // status of its own — "no remote browser" is the ordinary state of a connected
                    // server, not a different kind of connection.
                    let status = if active {
                        state::ConnectionStatus::RemoteConnected
                    } else {
                        status_leases
                            .state(deployment_id)
                            .map(|lease| lease.connection_status())
                            .unwrap_or(state::ConnectionStatus::Disconnected)
                    };
                    {
                        let managed = handle.state::<SharedState>();
                        let mut guard = managed.0.lock().expect("state lock");
                        guard.set_status(deployment_id, status);
                    }
                }));

                let enrolled = runtime_ref
                    .storage()
                    .map_err(|e| e.to_string())
                    .and_then(|s| auth::load_enrollments(s.conn()).map_err(|e| e.to_string()));
                match enrolled {
                    Ok(rows) => {
                        let enabled: std::collections::HashSet<&str> = deployments
                            .iter()
                            .filter(|record| record.remote_enabled)
                            .map(|record| record.deployment_id.as_str())
                            .collect();
                        // 원격 접근 is one loop per server on one device (IST-75): a server with more
                        // than one account connected has no single device to run it as.
                        let mut per_server: std::collections::HashMap<String, usize> =
                            std::collections::HashMap::new();
                        for row in &rows {
                            *per_server.entry(row.deployment_id.clone()).or_default() += 1;
                        }
                        tauri::async_runtime::block_on(async {
                            for row in rows {
                                if !enabled.contains(row.deployment_id.as_str()) {
                                    continue; // 원격 접근은 별도 활성화 (design §7)
                                }
                                if per_server.get(&row.deployment_id).copied().unwrap_or(0) > 1 {
                                    eprintln!(
                                        "[relay] {} 에 계정이 둘 이상 연결되어 원격 접근을 시작하지 않습니다",
                                        row.deployment_id
                                    );
                                    continue;
                                }
                                let Some(org_id) = row.org_ids.first().cloned() else {
                                    continue; // already reported by the lease loop above
                                };
                                remote.start_for(transport::remote::RemoteDeployment {
                                    deployment_id: row.deployment_id,
                                    device_id: row.device_id,
                                    org_id,
                                });
                            }
                        });
                    }
                    Err(e) => eprintln!("[relay] 원격 전송을 시작하지 못했습니다: {e}"),
                }
                app.manage(remote);
            }
            {
                // The name the user gave this machine, so `AppState` is not stale from the first
                // frame. `settings_get` reads the file directly; this is for whoever shows it
                // without going through the window.
                let name = commands_settings::read_device_name(runtime_ref.as_ref());
                let managed = app.state::<SharedState>();
                managed.0.lock().expect("state lock").device_name = name;
            }

            tray::create_tray(app.handle())?;
            // IST-14. The same stores every conversation, trigger and quick chat runs in.
            tray::spawn_busy_indicator(
                app.handle(),
                backend.sessions().clone(),
                backend.jobs().clone(),
            );

            // RLY-5-5. After the tray, because the tray is where the user can also ask for a check
            // and the menu should exist before the first automatic one can put a dialog up. Startup
            // check plus every six hours; quiet unless there is something to install.
            updater::spawn_periodic(app.handle());

            // RLY-5-6. One line per server in the app log every ten minutes, counts only. It is
            // what makes a report from a machine nobody can attach a debugger to readable — and
            // it is the same numbers the 진단 section of the settings window shows.
            metrics::spawn_logger();

            // IST-86-5. Before the windows, so a restored session can wait for its server.
            standalone::setup(app.handle());

            // IST-86-3. The windows, last: nothing above needs them, and a store that refused has
            // already been recorded for the tray to say so. Before the deep links, so a link that
            // launched the app waits for the session the window is about to restore.
            shell::setup(app.handle(), background);

            // A link that launched the app is already waiting; `on_open_url` below only hears the
            // ones that arrive afterwards.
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

            Ok(())
        })
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            shell::on_run_event(app, &event);
            // Postgres shuts down cleanly with the app; stdin closing would do it too, but late.
            if let RunEvent::Exit = event {
                standalone::stop_on_exit(app);
            }
            // Closing the last window, or hiding the settings window, leaves zero visible windows,
            // which would otherwise end the process. Only the tray's 종료 (`app.exit`) may exit, and
            // that carries a code.
            if let RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}

#[cfg(test)]
mod bundle_tests {
    use super::is_bundle_path;

    /// RLY-5-89. A bare `target/debug` binary cannot receive `sitk://`, and the difference is
    /// visible in one place only: where it was started from.
    #[test]
    fn only_a_bundle_path_counts_as_a_bundle() {
        assert!(is_bundle_path(
            "/Users/x/target/debug/bundle/macos/Issue Tracker Desktop.app/Contents/MacOS/issue-tracker-desktop"
        ));
        assert!(is_bundle_path("/Applications/Issue Tracker Desktop.app/Contents/MacOS/relay"));
        // What `yarn dev` and the cargo runner start, which is the case this exists to catch.
        assert!(!is_bundle_path("/Users/x/desktop/src-tauri/target/debug/issue-tracker-desktop"));
        // A directory that merely has `.app` in its name is not one.
        assert!(!is_bundle_path("/Users/x/my.app.backup/issue-tracker-desktop"));
    }
}

#[cfg(test)]
mod tests {
    use super::{deep_link_action, redacted_argv};

    #[test]
    fn a_deep_link_in_the_second_instances_arguments_is_logged_without_its_query() {
        let argv = vec![
            "/Applications/App".to_string(),
            "sitk://oauth?state=sitk_a&code=SECRET".to_string(),
            "--background".to_string(),
        ];
        let logged = format!("{:?}", redacted_argv(&argv));
        assert!(!logged.contains("SECRET"), "{logged}");
        assert_eq!(redacted_argv(&argv)[1], "sitk://oauth");
        assert_eq!(redacted_argv(&argv)[2], "--background");
    }

    /// Every window this app opens has to be listed in the capability file, or its webview is
    /// granted nothing and the core APIs it calls are refused — silently, from the page's side.
    /// That is how `설정` came to be the only listed window while two more were being opened.
    #[test]
    fn every_window_label_is_covered_by_the_capability_file() {
        let capabilities = include_str!("../capabilities/default.json");
        for label in [
            super::SETTINGS_LABEL,
            super::LOGS_LABEL,
            crate::runtime::confirm_window::LABEL,
        ] {
            assert!(
                capabilities.contains(&format!("\"{label}\"")),
                "window `{label}` is opened but not in capabilities/default.json"
            );
        }
    }

    #[test]
    fn deep_link_action_reads_the_open_link() {
        assert_eq!(
            deep_link_action("sitk://open?url=https%3A%2F%2Fa.example.com"),
            Some(crate::shell::OPEN_ACTION.into())
        );
        // The old desktop's OAuth hand-off is told apart from it and handled by nothing.
        assert_eq!(deep_link_action("sitk://oauth?code=abc"), Some("oauth".into()));
    }

    #[test]
    fn deep_link_action_reads_the_first_segment() {
        assert_eq!(deep_link_action("sitk://pair"), Some("pair".into()));
        assert_eq!(
            deep_link_action("sitk://pair?code=abc"),
            Some("pair".into())
        );
        assert_eq!(
            deep_link_action("sitk:///pair/extra"),
            Some("pair".into())
        );
        assert_eq!(deep_link_action("sitk://PAIR"), Some("pair".into()));
        assert_eq!(deep_link_action("sitk://"), None);
        assert_eq!(deep_link_action("sitk-relay://pair"), None);
    }
}
