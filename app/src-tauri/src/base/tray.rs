//! The tray/menu-bar icon and its menu, in a build whose `brand.json` `tray` is true ([`ENABLED`]):
//! a product that lives in the background serving pages. There the tray is what is left when the
//! last window has closed (IST-86-3). Without it — the template's default — the app is its windows,
//! the Dock icon and the app menu (`shell::menu`), which has every item below but 창 열기 (the Dock
//! icon's job), the job count and the version row.
//!
//! The menu holds app-level items only. What each server is doing, and pausing or disconnecting
//! one, is the settings window's (IST-86-3), so nothing here changes after startup. The layout is
//! produced by `menu_entries`, a pure function, so it can be asserted in a unit test without a
//! running app.

use tauri::menu::{IsMenuItem, MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Wry};

use crate::state::{AppState, SharedState};

/// `brand.json` `tray`: whether the app has a tray icon at all. Without one nothing here is built, a
/// launch always opens the window, and closing the last window leaves the app in the Dock.
pub const ENABLED: bool = !env!("BRAND_TRAY").is_empty();

/// The one tray icon, looked up by id when its icon is swapped.
pub const TRAY_ID: &str = concat!(env!("BRAND_SLUG"), "-tray");

/// IST-86-3 — the app's window, which closing leaves the tray running without.
pub const ID_OPEN_WINDOW: &str = "open-window";
pub const ID_JOBS_RUNNING: &str = "jobs-running";
pub const ID_STOP_ALL: &str = "stop-all";
/// RLY-5-5's update check, here as in the app menu.
pub const ID_UPDATE_CHECK: &str = "update-check";
pub const ID_SETTINGS: &str = "settings";
/// The app's own windows, by name; 창 열기 above them is what a launch opens (the app's feature's
/// window, and with `servers` the saved server windows). The feature's item is its window's label
/// (`feature::AppFeature`).
pub const ID_AGENT: &str = "agent";
/// Today's home: the server windows and their picker (`servers` module). Not when a launch opens
/// the server windows alone (`brand.json` `launch`): 창 열기 is then the same thing.
#[cfg(feature = "servers")]
pub const ID_SERVERS: &str = "servers";
/// RLY-5-16 — opens the 활동 로그 window. Its own item because the log is looked for when something
/// is wrong, and hunting for it inside 설정 is the wrong moment to make a user hunt.
pub const ID_LOGS: &str = "logs";
pub const ID_QUIT: &str = "quit";
/// The version row (RLY-5-81). Disabled: it is a label, not a command.
pub const ID_VERSION: &str = "version";
pub const ID_PROTECTED_STORE: &str = "protected-store";

const TITLE_OPEN_WINDOW: &str = "창 열기";
const TITLE_UPDATE_CHECK: &str = "업데이트 확인";

/// Shown above everything else when the OS credential store could not provide the storage key. The
/// app stays up — there is no window to put a message in, and quitting silently would leave the
/// user wondering why nothing answers — but it runs nothing (design §7.2).
const PROTECTED_STORE_UNAVAILABLE: &str = "보호 저장소 사용 불가 — 명령 거부 중";

/// Which build is running, for the menu bar (RLY-5-81).
///
/// `RELAY_BUILD_ID` is baked in by `build.rs` — the build script's own stamp when there is one,
/// otherwise the git commit and whether the tree was dirty. The release version alone cannot answer
/// "am I looking at the app I just built", and on a development day that is the question: two fixes
/// in this series looked broken because the previous bundle was still running.
pub fn version_label() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match build_id().map(short_build) {
        Some(build) => format!("v{version} · {build}"),
        None => format!("v{version}"),
    }
}

/// The full build stamp, or `None` when nothing was baked in.
pub fn build_id() -> Option<&'static str> {
    option_env!("RELAY_BUILD_ID")
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// What the menu bar shows of it (RLY-5-82).
///
/// A menu row is read at a glance, and `260917.0427.1b877a8-dirty` is not read at a glance. The
/// first two dot-separated parts are the part that differs between two builds of one version —
/// `260917.0427` for a local build, `ci.42` for a CI one — and a trailing `*` keeps the one bit the
/// rest of the stamp carried: the tree had uncommitted changes. The whole string is in the settings
/// window, where there is room for it.
fn short_build(id: &str) -> String {
    let dirty = id.ends_with("-dirty");
    let head: Vec<&str> = id.trim_end_matches("-dirty").split('.').take(2).collect();
    format!("{}{}", head.join("."), if dirty { "*" } else { "" })
}

fn version_entry() -> MenuEntry {
    disabled(ID_VERSION, version_label())
}

/// The work the app's feature runs outside any conversation turn right now
/// (`FeatureProtocol::running_work`) — `0` for a feature that runs none.
fn running_jobs() -> usize {
    crate::feature::app().protocol.map_or(0, |feature| feature.running_work())
}

fn jobs_label(count: usize) -> String {
    format!("실행 중 작업 {count}건")
}

/// The running-work row of the menu, kept so the busy indicator can update its count.
static JOBS_ITEM: std::sync::OnceLock<tauri::menu::MenuItem<Wry>> = std::sync::OnceLock::new();

/// One line of the tray menu, in reading order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
}

fn item(id: impl Into<String>, label: impl Into<String>) -> MenuEntry {
    MenuEntry {
        id: id.into(),
        label: label.into(),
        enabled: true,
    }
}

fn disabled(id: impl Into<String>, label: impl Into<String>) -> MenuEntry {
    MenuEntry {
        id: id.into(),
        label: label.into(),
        enabled: false,
    }
}

/// The rows, shared by `menu_entries` and `build_menu` so each id and label is written once.
fn open_window_entry() -> MenuEntry {
    item(ID_OPEN_WINDOW, TITLE_OPEN_WINDOW)
}

/// The app's feature's window, by its Korean name, as every tray item is.
fn app_window_entry(feature: &crate::feature::AppFeature) -> MenuEntry {
    item(feature.label, feature.name.ko)
}

fn agent_entry() -> MenuEntry {
    item(ID_AGENT, "대화")
}

#[cfg(feature = "servers")]
fn servers_entry() -> MenuEntry {
    item(ID_SERVERS, "서버 목록")
}

fn jobs_entry() -> MenuEntry {
    disabled(ID_JOBS_RUNNING, jobs_label(running_jobs()))
}

fn stop_all_entry() -> MenuEntry {
    item(ID_STOP_ALL, "전체 작업 중단")
}

/// RLY-5-5's 업데이트 확인, next to 설정 because both are "the app itself" rather than a server.
fn update_check_entry() -> MenuEntry {
    item(ID_UPDATE_CHECK, TITLE_UPDATE_CHECK)
}

fn settings_entry() -> MenuEntry {
    item(ID_SETTINGS, "설정")
}

fn logs_entry() -> MenuEntry {
    item(ID_LOGS, "활동 로그")
}

fn quit_entry() -> MenuEntry {
    item(ID_QUIT, "종료")
}

/// The warning row, present only while the protected store is unavailable.
fn protected_store_entry() -> MenuEntry {
    disabled(ID_PROTECTED_STORE, PROTECTED_STORE_UNAVAILABLE)
}

/// The whole tray menu as a list, in this order:
/// 창 열기 · (the app's feature's window) · 대화 · (서버 목록) · 실행 중 작업 · 전체 작업 중단 · 업데이트 확인 · 활동 로그 · 설정 ·
/// 버전 · 종료. 서버 목록 only with the `servers` module, and not when a launch opens the servers.
/// 창 열기 comes first, as the thing most people came to the menu for, and the protected-store
/// warning, when there is one, goes above all of it. Design §1's per-server submenus (브라우저 열기 ·
/// 연결 상태 · 연결 일시 중지) are gone: the settings window lists every server with its status,
/// pause and 연결 해제, and the app's own window is how a server is opened.
pub fn menu_entries(state: &AppState) -> Vec<MenuEntry> {
    entries_for(state, crate::feature::app())
}

/// [`menu_entries`] for `feature`: its window's row only when it is in the menus
/// (`AppFeature::in_menus`).
fn entries_for(state: &AppState, feature: &crate::feature::AppFeature) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    if state.protected_store_unavailable {
        entries.push(protected_store_entry());
    }
    entries.push(open_window_entry());
    if feature.in_menus {
        entries.push(app_window_entry(feature));
    }
    entries.push(agent_entry());
    #[cfg(feature = "servers")]
    if !crate::shell::LAUNCH_SERVERS {
        entries.push(servers_entry());
    }
    entries.push(jobs_entry());
    entries.push(stop_all_entry());
    entries.push(update_check_entry());
    entries.push(logs_entry());
    entries.push(settings_entry());
    // Above 종료 rather than at the top: it is the thing you go looking for, not the thing you read
    // every time you open the menu.
    entries.push(version_entry());
    entries.push(quit_entry());
    entries
}

fn to_item(app: &AppHandle, entry: &MenuEntry) -> tauri::Result<Box<dyn IsMenuItem<Wry>>> {
    Ok(Box::new(
        MenuItemBuilder::with_id(&entry.id, &entry.label)
            .enabled(entry.enabled)
            .build(app)?,
    ))
}

fn build_menu(app: &AppHandle, state: &AppState) -> tauri::Result<tauri::menu::Menu<Wry>> {
    let open_window = to_item(app, &open_window_entry())?;
    let app_window = to_item(app, &app_window_entry(crate::feature::app()))?;
    let agent = to_item(app, &agent_entry())?;
    #[cfg(feature = "servers")]
    let servers = to_item(app, &servers_entry())?;
    let jobs = {
        let entry = jobs_entry();
        let item = MenuItemBuilder::with_id(&entry.id, &entry.label).enabled(entry.enabled).build(app)?;
        let _ = JOBS_ITEM.set(item.clone());
        Box::new(item) as Box<dyn IsMenuItem<Wry>>
    };
    let stop_all = to_item(app, &stop_all_entry())?;
    let update_check = to_item(app, &update_check_entry())?;
    let logs = to_item(app, &logs_entry())?;
    let settings = to_item(app, &settings_entry())?;
    let version = to_item(app, &version_entry())?;
    let quit = to_item(app, &quit_entry())?;

    let mut builder = MenuBuilder::new(app);
    if state.protected_store_unavailable {
        let warning = to_item(app, &protected_store_entry())?;
        builder = builder.items(&[warning.as_ref()]).separator();
    }
    // The order `menu_entries` fixes, which is what the layout test reads.
    let mut windows = vec![open_window.as_ref()];
    if crate::feature::app().in_menus {
        windows.push(app_window.as_ref());
    }
    windows.push(agent.as_ref());
    #[cfg(feature = "servers")]
    if !crate::shell::LAUNCH_SERVERS {
        windows.push(servers.as_ref());
    }
    builder
        .items(&windows)
        .separator()
        .items(&[jobs.as_ref(), stop_all.as_ref()])
        .separator()
        .items(&[
            update_check.as_ref(),
            logs.as_ref(),
            settings.as_ref(),
            version.as_ref(),
            quit.as_ref(),
        ])
        .build()
}

/// The macOS menu-bar glyph: black + alpha only, generated from the app icon by
/// `desktop/scripts/make-tray-icon.py`. Embedded at compile time so a missing file fails the build
/// rather than leaving an empty slot in the menu bar.
#[cfg(target_os = "macos")]
const MENU_BAR_TEMPLATE: tauri::image::Image<'static> = tauri::include_image!("icons/tray-template.png");

/// A menu-bar icon on macOS is a *template image*: the system draws it in the menu bar's own colour,
/// so it reads on a light bar, a dark bar and a tinted wallpaper, and turns white while its menu is
/// open. The full-colour app icon is none of those — it sits as a blue square among monochrome
/// system glyphs.
///
/// Elsewhere the app icon stays: a Windows notification area has no template concept and a black
/// glyph would disappear on a dark taskbar.
fn with_platform_icon<R: tauri::Runtime>(
    app: &AppHandle<R>,
    builder: TrayIconBuilder<R>,
) -> TrayIconBuilder<R> {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        builder.icon(MENU_BAR_TEMPLATE).icon_as_template(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        match app.default_window_icon() {
            Some(icon) => builder.icon(icon.clone()),
            None => builder,
        }
    }
}

/// Frames of the "working" icon (IST-14): the same glyph with a spinning arc where the check is.
/// Generated by `desktop/scripts/make-tray-spinner.py`; the count must match its `FRAMES`.
const BUSY_FRAMES: usize = 12;
/// One turn per second. A menu-bar icon swap is a single image upload, so ~12 a second is cheap,
/// and it only happens while something is running.
const FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_millis(83);
/// How often the session and job stores are asked whether anything is running.
const BUSY_POLL: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(target_os = "macos")]
const BUSY_ICONS: [tauri::image::Image<'static>; BUSY_FRAMES] = [
    tauri::include_image!("icons/tray-busy/template-00.png"),
    tauri::include_image!("icons/tray-busy/template-01.png"),
    tauri::include_image!("icons/tray-busy/template-02.png"),
    tauri::include_image!("icons/tray-busy/template-03.png"),
    tauri::include_image!("icons/tray-busy/template-04.png"),
    tauri::include_image!("icons/tray-busy/template-05.png"),
    tauri::include_image!("icons/tray-busy/template-06.png"),
    tauri::include_image!("icons/tray-busy/template-07.png"),
    tauri::include_image!("icons/tray-busy/template-08.png"),
    tauri::include_image!("icons/tray-busy/template-09.png"),
    tauri::include_image!("icons/tray-busy/template-10.png"),
    tauri::include_image!("icons/tray-busy/template-11.png"),
];

/// The colour app icon with the arc, for trays without template images (see `with_platform_icon`).
#[cfg(not(target_os = "macos"))]
const BUSY_ICONS: [tauri::image::Image<'static>; BUSY_FRAMES] = [
    tauri::include_image!("icons/tray-busy/color-00.png"),
    tauri::include_image!("icons/tray-busy/color-01.png"),
    tauri::include_image!("icons/tray-busy/color-02.png"),
    tauri::include_image!("icons/tray-busy/color-03.png"),
    tauri::include_image!("icons/tray-busy/color-04.png"),
    tauri::include_image!("icons/tray-busy/color-05.png"),
    tauri::include_image!("icons/tray-busy/color-06.png"),
    tauri::include_image!("icons/tray-busy/color-07.png"),
    tauri::include_image!("icons/tray-busy/color-08.png"),
    tauri::include_image!("icons/tray-busy/color-09.png"),
    tauri::include_image!("icons/tray-busy/color-10.png"),
    tauri::include_image!("icons/tray-busy/color-11.png"),
];

/// Whether the app counts as working: any session starting or in a turn — on any server (D8),
/// since there is one icon for all of them — or any work the feature is running.
fn is_busy(statuses: &[crate::runtime::sessions::SessionStatus], running_work: usize) -> bool {
    use crate::runtime::sessions::SessionStatus;
    running_work > 0
        || statuses
            .iter()
            .any(|s| matches!(s, SessionStatus::Starting | SessionStatus::Running))
}

/// The frame to show next: `None` is the idle (check) icon, `Some(n)` a spinner frame.
fn next_frame(current: Option<usize>, busy: bool) -> Option<usize> {
    busy.then(|| current.map_or(0, |f| (f + 1) % BUSY_FRAMES))
}

fn show_frame(app: &AppHandle, frame: Option<usize>) -> tauri::Result<()> {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    let icon = Some(frame.map_or(MENU_BAR_TEMPLATE, |f| BUSY_ICONS[f].clone()));
    #[cfg(not(target_os = "macos"))]
    let icon = match frame {
        Some(f) => Some(BUSY_ICONS[f].clone()),
        None => app.default_window_icon().cloned(),
    };
    // `set_icon` alone drops the template flag on macOS, and the glyph would turn solid black on
    // a dark menu bar. Elsewhere the flag is ignored.
    tray.set_icon_with_as_template(icon, true)
}

/// Spins the tray icon while an agent is working and puts the check back when it stops (IST-14).
///
/// Polled rather than signalled: sessions change state in a dozen places across the runtime, and a
/// missed notification would leave the icon spinning forever. While idle this is one lock-and-scan
/// call every half second and no icon traffic at all.
pub fn spawn_busy_indicator(app: &AppHandle, sessions: crate::runtime::sessions::SessionStore) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut frame: Option<usize> = None;
        let mut busy = false;
        let mut checked_at: Option<std::time::Instant> = None;
        let mut shown_jobs = 0usize;
        loop {
            if checked_at.is_none_or(|t| t.elapsed() >= BUSY_POLL) {
                let statuses: Vec<_> = sessions
                    .list_internal()
                    .await
                    .into_iter()
                    .map(|s| s.status)
                    .collect();
                let jobs = running_jobs();
                if jobs != shown_jobs {
                    if let Some(item) = JOBS_ITEM.get() {
                        if let Err(e) = item.set_text(jobs_label(jobs)) {
                            eprintln!("[relay] 트레이 메뉴를 바꾸지 못했습니다: {e}");
                        }
                    }
                    shown_jobs = jobs;
                }
                busy = is_busy(&statuses, jobs);
                checked_at = Some(std::time::Instant::now());
            }
            let next = next_frame(frame, busy);
            if next != frame {
                if let Err(e) = show_frame(&app, next) {
                    eprintln!("[relay] 트레이 아이콘을 바꾸지 못했습니다: {e}");
                }
                frame = next;
            }
            tokio::time::sleep(if busy { FRAME_INTERVAL } else { BUSY_POLL }).await;
        }
    });
}

/// Creates the tray icon once, at startup.
pub fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let menu = {
        let state = app.state::<SharedState>();
        let guard = state.0.lock().expect("state lock");
        build_menu(app, &guard)?
    };

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(env!("BRAND_PRODUCT_NAME"))
        .menu(&menu)
        // Left-clicking a menu-bar icon should drop the menu; without this only right-click does.
        .show_menu_on_left_click(true)
        .on_menu_event(on_menu_event);
    builder = with_platform_icon(app, builder);
    builder.build(app)?;
    Ok(())
}

fn on_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let id = event.id().as_ref().to_string();

    match id.as_str() {
        ID_STOP_ALL => crate::shell::stop_all_work(app),
        // RLY-5-5 owns the check itself; this is the one surface that can start it.
        ID_UPDATE_CHECK => crate::updater::check_now(app),
        ID_OPEN_WINDOW => crate::shell::open_app(app),
        feature if feature == crate::feature::app().label => {
            crate::shell::app_windows::open(app, crate::shell::app_windows::AppWindow::App, None)
        }
        ID_AGENT => crate::shell::app_windows::open(app, crate::shell::app_windows::AppWindow::Agent, None),
        #[cfg(feature = "servers")]
        ID_SERVERS => crate::shell::open_main_window(app),
        ID_SETTINGS => crate::open_settings_window(app),
        ID_LOGS => crate::open_logs_window(app),
        ID_QUIT => app.exit(0),
        // The disabled read-only rows land here and do nothing.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ConnectionStatus, Deployment};

    fn deployment(id: &str, label: &str, status: ConnectionStatus) -> Deployment {
        Deployment {
            deployment_id: id.to_string(),
            label: label.to_string(),
            status,
        }
    }

    /// Two registered servers, as `AppState::set_deployments` produces them from storage. Replaces
    /// RLY-1-1's placeholder seed, which is gone now that the list is real.
    fn two_servers() -> AppState {
        AppState {
            device_name: "작업용 맥북".to_string(),
            deployments: vec![
                deployment(
                    "https://issue.example-a.test",
                    "고객사 서버",
                    ConnectionStatus::Connected,
                ),
                deployment(
                    "http://localhost:5173",
                    "로컬 도커",
                    ConnectionStatus::Connected,
                ),
            ],
            paused_all: false,
            protected_store_unavailable: false,
        }
    }

    /// Flattens to `(id, label, enabled)` so a mismatch prints the whole layout.
    fn tuples(state: &AppState) -> Vec<(String, String, bool)> {
        menu_entries(state)
            .into_iter()
            .map(|e| (e.id, e.label, e.enabled))
            .collect()
    }

    #[test]
    fn menu_entries_lists_the_app_level_items_in_order() {
        let mut feature_row = vec![(crate::feature::app().label.into(), crate::feature::app().name.ko.into(), true)];
        // A feature out of the menus has no row (`a_feature_out_of_the_menus_has_no_tray_row`).
        feature_row.retain(|_| crate::feature::app().in_menus);
        // 서버 목록 is 창 열기 itself when a launch opens the servers.
        #[allow(unused_mut)]
        let mut servers_row: Vec<(String, String, bool)> = vec![];
        #[cfg(feature = "servers")]
        if !crate::shell::LAUNCH_SERVERS {
            servers_row.push(("servers".into(), "서버 목록".into(), true));
        }
        assert_eq!(
            tuples(&two_servers()),
            [
                vec![("open-window".into(), "창 열기".into(), true)],
                feature_row,
                vec![
                    ("agent".into(), "대화".into(), true),
                ],
                servers_row,
                vec![
                    ("jobs-running".into(), "실행 중 작업 0건".into(), false),
                    ("stop-all".into(), "전체 작업 중단".into(), true),
                    ("update-check".into(), "업데이트 확인".into(), true),
                    ("logs".into(), "활동 로그".into(), true),
                    ("settings".into(), "설정".into(), true),
                    // RLY-5-81. A label, so it is disabled; its text is whichever build this is.
                    ("version".into(), version_label(), false),
                    ("quit".into(), "종료".into(), true),
                ],
            ]
            .concat()
        );
    }

    /// A feature kept out of the menus has no row; the rest stay in their order.
    #[test]
    fn a_feature_out_of_the_menus_has_no_tray_row() {
        let hidden = crate::feature::AppFeature { in_menus: false, ..crate::feature::TEST_FEATURE };
        let shown = crate::feature::AppFeature { in_menus: true, ..crate::feature::TEST_FEATURE };
        let ids = |f| entries_for(&two_servers(), f).into_iter().map(|e| e.id).collect::<Vec<_>>();
        let mut without = ids(&shown);
        without.retain(|id| id != "board");
        assert_eq!(ids(&shown)[1], "board");
        assert_eq!(ids(&hidden), without);
    }

    /// IST-86-3. The servers are the settings window's to list, pause and remove; the tray does
    /// not change with them, which is also why it is never rebuilt.
    #[test]
    fn the_menu_is_the_same_whatever_servers_there_are() {
        let mut state = two_servers();
        state.deployments[0].status = ConnectionStatus::Connected;
        state.deployments[1].status = ConnectionStatus::Paused;
        assert_eq!(menu_entries(&state), menu_entries(&AppState::default()));
    }

    /// IST-86-3. Closing the last window leaves only the tray, so the tray has to offer one back,
    /// and it does so whatever state the servers are in.
    #[test]
    fn the_window_can_always_be_opened_from_the_tray() {
        for state in [AppState::default(), two_servers()] {
            let entries = menu_entries(&state);
            assert_eq!(entries[0].id, ID_OPEN_WINDOW);
            assert_eq!(entries[0].label, "창 열기");
            assert!(entries[0].enabled);
        }
    }

    /// RLY-5-5's entry, and where it sits: with 설정 and 종료, because it is about the app rather
    /// than about any one server.
    #[test]
    fn the_update_check_sits_with_the_app_level_items() {
        let entries = menu_entries(&two_servers());
        let at = entries
            .iter()
            .position(|e| e.id == ID_UPDATE_CHECK)
            .expect("업데이트 확인");
        assert_eq!(entries[at].label, TITLE_UPDATE_CHECK);
        assert!(entries[at].enabled);
        // 활동 로그 joins this group for the same reason: it is about the app, not a server.
        assert_eq!(entries[at + 1].id, ID_LOGS);
        assert_eq!(entries[at + 2].id, ID_SETTINGS);
        assert_eq!(entries[at + 3].id, ID_VERSION);
        assert_eq!(entries[at + 4].id, ID_QUIT);
    }

    /// RLY-5-81. Which build is running, in the one place that is always there.
    #[test]
    fn the_version_row_names_the_build_and_cannot_be_clicked() {
        let entries = menu_entries(&two_servers());
        let at = entries.iter().position(|e| e.id == ID_VERSION).expect("버전");

        assert!(!entries[at].enabled, "a label, not a command");
        assert!(
            entries[at].label.starts_with(&format!("v{}", env!("CARGO_PKG_VERSION"))),
            "the release version comes first: {}",
            entries[at].label
        );
        // And the build stamp is on it — the whole point is telling two builds of one version apart.
        assert!(
            entries[at].label.contains('·'),
            "the build id is missing from {}",
            entries[at].label
        );
    }

    /// RLY-5-82. The menu row is read at a glance; the full stamp is for the settings window.
    #[test]
    fn the_menu_shows_the_short_form_of_the_build_stamp() {
        assert_eq!(short_build("260917.0427.1b877a8-dirty"), "260917.0427*");
        assert_eq!(short_build("260917.0427.1b877a8"), "260917.0427");
        assert_eq!(short_build("ci.42.9f1c2e3"), "ci.42");
        // Nothing to shorten is not a reason to lose it.
        assert_eq!(short_build("1b877a8"), "1b877a8");
        assert_eq!(short_build("1b877a8-dirty"), "1b877a8*");
    }

    #[test]
    fn the_protected_store_warning_sits_on_top_and_is_not_clickable() {
        let mut state = two_servers();
        assert!(
            !menu_entries(&state)
                .iter()
                .any(|e| e.id == ID_PROTECTED_STORE),
            "no warning while the store works"
        );

        state.protected_store_unavailable = true;
        let entries = menu_entries(&state);
        let first = &entries[0];
        assert_eq!(first.id, ID_PROTECTED_STORE);
        assert_eq!(first.label, "보호 저장소 사용 불가 — 명령 거부 중");
        assert!(!first.enabled);

        // Nothing else moves: the rest of the menu is the same list, shifted down by one.
        state.protected_store_unavailable = false;
        assert_eq!(entries[1..], menu_entries(&state)[..]);
    }

    /// IST-14: one running thing anywhere spins the icon; nothing running puts the check back.
    #[test]
    fn the_icon_spins_while_anything_runs_and_rests_when_nothing_does() {
        use crate::runtime::sessions::SessionStatus::*;
        assert!(!is_busy(&[], 0));
        assert!(!is_busy(&[Idle, Exited, Failed], 0), "an open but quiet session is not work");
        assert!(is_busy(&[Idle, Running], 0), "one server's turn is enough (D8)");
        assert!(is_busy(&[Starting], 0));
        assert!(is_busy(&[Idle], 1), "work the feature runs counts");

        assert_eq!(next_frame(None, false), None);
        assert_eq!(next_frame(None, true), Some(0));
        assert_eq!(next_frame(Some(3), true), Some(4));
        assert_eq!(next_frame(Some(BUSY_FRAMES - 1), true), Some(0), "the arc wraps round");
        assert_eq!(next_frame(Some(5), false), None, "back to the check");
    }
}
