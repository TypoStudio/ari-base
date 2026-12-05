// Ported from desktop/src-tauri/src/lib.rs @ 2e25a5d9
//
// The window app's menu, and what its items do. The tab, server-window and picker items are the
// `servers` module's; every build has the app's own windows, the edit and zoom items and the window
// controls.

#[cfg(feature = "servers")]
use super::servers;
use super::app_windows::AppWindow;
use super::zoom;

/// Korean menu when the OS is set to Korean, English otherwise.
pub fn menu_in_korean() -> bool {
    sys_locale::get_locale()
        .map(|l| l.to_ascii_lowercase().starts_with("ko"))
        .unwrap_or(false)
}

#[cfg(feature = "servers")]
const MENU_NEW_WINDOW: &str = "new-server-window";
/// Cmd+T. AppKit only offers a native new-tab affordance (the tab bar's "+") to windows that
/// implement `newWindowForTab:`, which tao does not, so the shortcut is provided here.
#[cfg(feature = "servers")]
const MENU_NEW_TAB: &str = "new-tab";
/// The Help submenu, looked up after the menu is attached so AppKit can be told which one it is.
#[cfg(target_os = "macos")]
const MENU_HELP_SUBMENU: &str = "help-submenu";
const MENU_RELOAD: &str = "reload";
/// Cmd/Ctrl +, - and 0. The webview binds none of them itself.
const MENU_ZOOM_IN: &str = "zoom-in";
const MENU_ZOOM_OUT: &str = "zoom-out";
const MENU_ZOOM_RESET: &str = "zoom-reset";
#[cfg(feature = "servers")]
const MENU_DUP_TAB: &str = "duplicate-tab";
#[cfg(feature = "servers")]
const MENU_DUP_WINDOW: &str = "duplicate-tab-window";
/// Shift+Cmd+\, matching macOS's own Show All Tabs.
#[cfg(all(target_os = "macos", feature = "servers"))]
const MENU_SHOW_ALL_TABS: &str = "show-all-tabs";
/// Ctrl+Tab / Ctrl+Shift+Tab, the tab-cycling shortcuts every tabbed app has.
#[cfg(all(target_os = "macos", feature = "servers"))]
const MENU_NEXT_TAB: &str = "next-tab";
#[cfg(all(target_os = "macos", feature = "servers"))]
const MENU_PREV_TAB: &str = "prev-tab";
/// Cmd+1…9. The id carries the 1-based tab number after this prefix.
#[cfg(all(target_os = "macos", feature = "servers"))]
const MENU_SELECT_TAB_PREFIX: &str = "select-tab-";
/// Gather every separate window into one window's tabs.
#[cfg(all(target_os = "macos", feature = "servers"))]
const MENU_MERGE_WINDOWS: &str = "merge-all-windows";
/// Escape hatch: a window that landed on an unreachable page has no in-page way back. Asked from a
/// window that is not a server window (settings, Standalone, …) or from none, it brings the server
/// windows up instead (`open_main_window`): the one menu item for "the servers", so the menu has no
/// separate 서버 목록 beside it.
#[cfg(feature = "servers")]
const MENU_PICKER: &str = "back-to-picker";
/// The app-level items the tray also carries. Ids of their own, so the tray's handler (which sees
/// every menu event too) does not act on them as well; both end in the same functions.
const MENU_SETTINGS: &str = "app-settings";
/// The app's feature's window (`feature::AppFeature`), and its 새 탭: another of its windows, on
/// macOS a tab of the one on screen (`app_windows`).
const MENU_APP_WINDOW: &str = "app-feature";
const MENU_APP_WINDOW_TAB: &str = "app-feature-tab";
/// 다음 탭 · 이전 탭 among the app windows' own tabs (`tabs`), on ⇧⌘] and ⇧⌘[ — the other pair
/// every tabbed app answers. Not Ctrl+Tab: WKWebView answers that key first while the page has the
/// keyboard, so every other press was lost; the `servers` module, whose items these are in a build
/// with it, installs a key monitor for it.
#[cfg(all(target_os = "macos", not(feature = "servers")))]
const MENU_APP_NEXT_TAB: &str = "app-next-tab";
#[cfg(all(target_os = "macos", not(feature = "servers")))]
const MENU_APP_PREV_TAB: &str = "app-prev-tab";
/// AI 에이전트 준비…, right after 설정…: opens the guide window, which sets up an agent.
const MENU_GUIDE: &str = "app-guide";
const MENU_AGENT: &str = "app-agent";
#[cfg(feature = "standalone")]
const MENU_STANDALONE: &str = "app-standalone";
const MENU_LOGS: &str = "app-logs";
const MENU_UPDATE_CHECK: &str = "app-update-check";
/// 전체 작업 중단, here so that it exists with or without a tray (`shell::stop_all_work`).
const MENU_STOP_ALL: &str = "app-stop-all";
/// Quit, as an item of our own rather than `PredefinedMenuItem::quit`. That one sends AppKit's
/// `terminate:`, which tao 0.37 answers in `applicationWillTerminate:` with `LoopDestroyed` →
/// `RunEvent::Exit` and no `ExitRequested` at all — it works only because nothing in that path asks
/// the app. This one calls `app.exit(0)`, whose `ExitRequested` carries a code, which
/// `shell::keeps_running` never refuses: the same path as the tray's 종료.
const MENU_QUIT: &str = "app-quit";
/// Identifies the Window submenu so it can be handed to AppKit, which is what fills in the list of
/// open windows. Without that designation the menu shows only the items declared here.
const MENU_WINDOW_SUBMENU: &str = "window-submenu";

/// App menu, built item by item rather than from `Menu::default`. Two reasons: the default already
/// carries a "File" submenu, so adding another produced two of them side by side, and its labels are
/// hard-coded English. Every standard item is recreated here with localised text — dropping any of
/// them would silently remove Quit, the clipboard shortcuts and the window controls.
///
/// The language follows the OS locale: the menu exists before any server is picked, so there is no
/// account or app setting to read yet.
pub fn build_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    // AboutMetadata is only used by the macOS application menu.
    #[allow(unused_imports)]
    use tauri::menu::{
        AboutMetadata, Menu, MenuItemBuilder, PredefinedMenuItem as P, Submenu, SubmenuBuilder,
    };

    let ko = menu_in_korean();
    let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
    // Only the macOS application menu uses these.
    #[cfg(target_os = "macos")]
    let name = app.package_info().name.clone();
    let about = AboutMetadata {
        version: Some(env!("CARGO_PKG_VERSION").into()),
        ..Default::default()
    };

    // 설정 takes the standard Cmd/Ctrl+, — nothing else here binds a comma.
    let settings = MenuItemBuilder::with_id(MENU_SETTINGS, tr("설정…", "Settings…"))
        .accelerator("CmdOrCtrl+,")
        .build(app)?;
    let guide = MenuItemBuilder::with_id(MENU_GUIDE, tr("AI 에이전트 준비…", "Set Up an AI Agent…")).build(app)?;
    #[cfg(feature = "standalone")]
    let standalone = MenuItemBuilder::with_id(MENU_STANDALONE, tr("단독버전…", "Standalone…")).build(app)?;
    // The app's main window and the conversation window have shortcuts of their own: the feature's
    // window has no bar leading to the others (it is the app's own screen), so the menu is the way
    // there.
    let feature = crate::feature::app();
    let app_window =
        MenuItemBuilder::with_id(MENU_APP_WINDOW, feature.name.get()).accelerator(feature.shortcut).build(app)?;
    let agent =
        MenuItemBuilder::with_id(MENU_AGENT, tr("대화", "Conversations")).accelerator(AGENT_SHORTCUT).build(app)?;
    let logs = MenuItemBuilder::with_id(MENU_LOGS, tr("활동 로그", "Activity Log")).build(app)?;
    let update_check =
        MenuItemBuilder::with_id(MENU_UPDATE_CHECK, tr("업데이트 확인…", "Check for Updates…"))
            .build(app)?;
    let stop_all = MenuItemBuilder::with_id(MENU_STOP_ALL, tr("전체 작업 중단", "Stop All Work")).build(app)?;
    #[cfg(target_os = "macos")]
    let quit = MenuItemBuilder::with_id(MENU_QUIT, format!("{name} {}", tr("종료", "Quit")))
        .accelerator("CmdOrCtrl+Q")
        .build(app)?;
    #[cfg(not(target_os = "macos"))]
    let quit = MenuItemBuilder::with_id(MENU_QUIT, tr("종료", "Quit")).build(app)?;

    // The application menu — About/Services/Hide/Quit — is a macOS convention. Windows and Linux
    // have no such menu, and those items render as dead entries there ("서비스" with nothing behind
    // it), so Quit lives in the File menu instead on those platforms.
    #[cfg(target_os = "macos")]
    let app_menu = Submenu::with_items(
        app,
        name.clone(),
        true,
        &[
            &P::about(app, Some(&format!("{name} {}", tr("정보", "Info"))), Some(about))?,
            // Check for Updates with About, where macOS apps keep it.
            &update_check,
            &P::separator(app)?,
            // Then the app's setup: Settings, where every macOS app keeps it, and the guide.
            &settings,
            &guide,
            &P::separator(app)?,
            // The windows the app opens.
            &app_window,
            &agent,
            #[cfg(feature = "standalone")]
            &standalone,
            &logs,
            &P::separator(app)?,
            &stop_all,
            &P::separator(app)?,
            &P::services(app, Some(tr("서비스", "Services")))?,
            &P::separator(app)?,
            &P::hide(app, Some(&format!("{name} {}", tr("가리기", "Hide"))))?,
            &P::hide_others(app, Some(tr("다른 항목 가리기", "Hide Others")))?,
            &P::separator(app)?,
            &quit,
        ],
    )?;
    #[cfg(target_os = "macos")]
    if !feature.in_menus {
        app_menu.remove(&app_window)?;
    }

    // Tabs are a macOS window feature; elsewhere this opens a plain window, so it is named for
    // what it actually does — and is the only new-window item there: 새 서버 창 would be the same.
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let new_tab_label = tr("새 탭", "New Tab");
    #[cfg(all(not(target_os = "macos"), feature = "servers"))]
    let new_tab_label = tr("새 창", "New Window");
    #[cfg(feature = "servers")]
    let new_tab = MenuItemBuilder::with_id(MENU_NEW_TAB, new_tab_label)
        .accelerator("CmdOrCtrl+T")
        .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let new_window = MenuItemBuilder::with_id(MENU_NEW_WINDOW, tr("새 서버 창", "New Server Window"))
        .accelerator("CmdOrCtrl+Shift+N")
        .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let (dup_tab_label, dup_window_label) = (
        tr("탭 복제", "Duplicate Tab"),
        tr("탭을 새 창으로 복제", "Duplicate Tab in New Window"),
    );
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let merge_windows =
        MenuItemBuilder::with_id(MENU_MERGE_WINDOWS, tr("모든 창 통합", "Merge All Windows"))
            .build(app)?;
    #[cfg(feature = "servers")]
    let picker = MenuItemBuilder::with_id(MENU_PICKER, tr("서버 선택 화면", "Server Picker"))
        .accelerator("CmdOrCtrl+Shift+O")
        .build(app)?;
    // Cmd+T is this item's in the app as it ships. With `servers` the key is that module's 새 탭,
    // which opens a tab of the feature's window itself when it is asked from one.
    let app_window_tab = MenuItemBuilder::with_id(MENU_APP_WINDOW_TAB, feature.new_window.get());
    #[cfg(not(feature = "servers"))]
    let app_window_tab = app_window_tab.accelerator("CmdOrCtrl+T");
    let app_window_tab = app_window_tab.build(app)?;
    let close_window = P::close_window(app, Some(tr("창 닫기", "Close Window")))?;
    // The File menu in groups, a separator between two groups and none around an empty one:
    // what opens a new window, then — off macOS, where there is no application menu — the windows
    // the app opens, its setup and Stop All Work, and last, Close Window (with Quit off macOS),
    // where Windows apps keep them. Check for Updates goes to Help there (below).
    type Group<'a> = Vec<&'a dyn tauri::menu::IsMenuItem<tauri::Wry>>;
    let mut new_items: Group = Vec::new();
    // A feature kept out of the menus (`AppFeature::in_menus`) has neither item.
    if feature.in_menus {
        new_items.push(&app_window_tab);
    }
    #[cfg(feature = "servers")]
    new_items.push(&new_tab);
    #[cfg(all(target_os = "macos", feature = "servers"))]
    new_items.push(&new_window);
    #[cfg(feature = "servers")]
    new_items.push(&picker);
    #[cfg(not(target_os = "macos"))]
    let mut windows: Group = Vec::new();
    #[cfg(not(target_os = "macos"))]
    {
        if feature.in_menus {
            windows.push(&app_window);
        }
        windows.push(&agent);
        #[cfg(feature = "standalone")]
        windows.push(&standalone);
        windows.push(&logs);
    }
    #[cfg(not(target_os = "macos"))]
    let groups: [Group; 5] =
        [new_items, windows, vec![&settings, &guide], vec![&stop_all], vec![&close_window, &quit]];
    #[cfg(target_os = "macos")]
    let groups: [Group; 2] = [new_items, vec![&close_window]];
    let mut file_menu = SubmenuBuilder::new(app, tr("파일", "File"));
    for (i, group) in groups.iter().filter(|g| !g.is_empty()).enumerate() {
        if i > 0 {
            file_menu = file_menu.separator();
        }
        for item in group {
            file_menu = file_menu.item(*item);
        }
    }
    let file_menu = file_menu.build()?;

    let edit_menu = Submenu::with_items(
        app,
        tr("편집", "Edit"),
        true,
        &[
            &P::undo(app, Some(tr("실행 취소", "Undo")))?,
            &P::redo(app, Some(tr("다시 실행", "Redo")))?,
            &P::separator(app)?,
            &P::cut(app, Some(tr("오려두기", "Cut")))?,
            &P::copy(app, Some(tr("복사하기", "Copy")))?,
            &P::paste(app, Some(tr("붙여넣기", "Paste")))?,
            &P::select_all(app, Some(tr("전체 선택", "Select All")))?,
        ],
    )?;

    // AppKit inserts Show Tab Bar, Show All Tabs, Merge All Windows and Move Tab to New Window into
    // the Window submenu itself once the windows are tabbable. Its Show All Tabs did not respond to
    // its shortcut in this app, so an item that drives the tab group directly is declared here.
    let reload = MenuItemBuilder::with_id(MENU_RELOAD, tr("새로고침", "Reload"))
        .accelerator("CmdOrCtrl+R")
        .build(app)?;
    // The accelerator shown is the unshifted key, which is also the one AppKit can match: ⌘+ is
    // Shift+⌘+= and never reaches a menu item bound to =. `servers::install_tab_key_monitor`
    // catches that one before the menu sees it.
    let zoom_in = MenuItemBuilder::with_id(MENU_ZOOM_IN, tr("확대", "Zoom In"))
        .accelerator("CmdOrCtrl+=")
        .build(app)?;
    let zoom_out = MenuItemBuilder::with_id(MENU_ZOOM_OUT, tr("축소", "Zoom Out"))
        .accelerator("CmdOrCtrl+-")
        .build(app)?;
    let zoom_reset = MenuItemBuilder::with_id(MENU_ZOOM_RESET, tr("실제 크기", "Actual Size"))
        .accelerator("CmdOrCtrl+0")
        .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let show_all_tabs =
        MenuItemBuilder::with_id(MENU_SHOW_ALL_TABS, tr("모든 탭 보기", "Show All Tabs"))
            .accelerator("CmdOrCtrl+Shift+Backslash")
            .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let next_tab = MenuItemBuilder::with_id(MENU_NEXT_TAB, tr("다음 탭", "Show Next Tab"))
        .accelerator("Control+Tab")
        .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let prev_tab = MenuItemBuilder::with_id(MENU_PREV_TAB, tr("이전 탭", "Show Previous Tab"))
        .accelerator("Control+Shift+Tab")
        .build(app)?;
    // Cmd+1…9 needs a menu item each — an accelerator only fires through the item that owns it.
    // They live in a submenu so the View menu does not grow nine entries.
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let tab_items = (1..=9)
        .map(|n| {
            // `tr` only takes static strings, and these labels are built per item.
            let label = if ko {
                format!("탭 {n}")
            } else {
                format!("Tab {n}")
            };
            MenuItemBuilder::with_id(format!("{MENU_SELECT_TAB_PREFIX}{n}"), label)
                .accelerator(format!("CmdOrCtrl+{n}"))
                .build(app)
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let select_tab_menu = {
        let mut builder = SubmenuBuilder::new(app, tr("탭 선택", "Select Tab"));
        for item in &tab_items {
            builder = builder.item(item);
        }
        builder.build()?
    };
    // The duplicate commands sit with the rest of the tab commands rather than under File, and the
    // tab bar's own context menu offers them too.
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let dup_tab_view = MenuItemBuilder::with_id(MENU_DUP_TAB, dup_tab_label)
        .accelerator("CmdOrCtrl+D")
        .build(app)?;
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let dup_window_view = MenuItemBuilder::with_id(MENU_DUP_WINDOW, dup_window_label)
        .accelerator("CmdOrCtrl+Shift+D")
        .build(app)?;
    #[cfg(all(target_os = "macos", not(feature = "servers")))]
    let (app_next_tab, app_prev_tab) = (
        MenuItemBuilder::with_id(MENU_APP_NEXT_TAB, tr("다음 탭", "Show Next Tab"))
            .accelerator("CmdOrCtrl+Shift+BracketRight")
            .build(app)?,
        MenuItemBuilder::with_id(MENU_APP_PREV_TAB, tr("이전 탭", "Show Previous Tab"))
            .accelerator("CmdOrCtrl+Shift+BracketLeft")
            .build(app)?,
    );
    #[cfg(target_os = "macos")]
    let view_menu = Submenu::with_items(
        app,
        tr("보기", "View"),
        true,
        &[
            &reload,
            &P::separator(app)?,
            &zoom_in,
            &zoom_out,
            &zoom_reset,
            &P::separator(app)?,
            &P::fullscreen(app, Some(tr("전체 화면", "Full Screen")))?,
            #[cfg(not(feature = "servers"))]
            &P::separator(app)?,
            #[cfg(not(feature = "servers"))]
            &app_next_tab,
            #[cfg(not(feature = "servers"))]
            &app_prev_tab,
            #[cfg(feature = "servers")]
            &P::separator(app)?,
            #[cfg(feature = "servers")]
            &show_all_tabs,
            #[cfg(feature = "servers")]
            &next_tab,
            #[cfg(feature = "servers")]
            &prev_tab,
            #[cfg(feature = "servers")]
            &select_tab_menu,
            #[cfg(feature = "servers")]
            &P::separator(app)?,
            #[cfg(feature = "servers")]
            &dup_tab_view,
            #[cfg(feature = "servers")]
            &dup_window_view,
        ],
    )?;
    #[cfg(not(target_os = "macos"))]
    let view_menu = Submenu::with_items(
        app,
        tr("보기", "View"),
        true,
        &[
            &reload,
            &P::separator(app)?,
            &zoom_in,
            &zoom_out,
            &zoom_reset,
            &P::separator(app)?,
            &P::fullscreen(app, Some(tr("전체 화면", "Full Screen")))?,
        ],
    )?;

    #[cfg(target_os = "macos")]
    let window_menu = Submenu::with_id_and_items(
        app,
        MENU_WINDOW_SUBMENU,
        tr("윈도우", "Window"),
        true,
        &[
            &P::minimize(app, Some(tr("최소화", "Minimize")))?,
            &P::maximize(app, Some(tr("확대/축소", "Zoom")))?,
            &P::separator(app)?,
            #[cfg(feature = "servers")]
            &merge_windows,
            #[cfg(feature = "servers")]
            &P::separator(app)?,
            &P::close_window(app, Some(tr("창 닫기", "Close Window")))?,
        ],
    )?;
    #[cfg(not(target_os = "macos"))]
    let window_menu = Submenu::with_id_and_items(
        app,
        MENU_WINDOW_SUBMENU,
        tr("윈도우", "Window"),
        true,
        &[
            &P::minimize(app, Some(tr("최소화", "Minimize")))?,
            &P::maximize(app, Some(tr("확대/축소", "Zoom")))?,
            &P::separator(app)?,
            &P::close_window(app, Some(tr("창 닫기", "Close Window")))?,
        ],
    )?;

    // A Help submenu with nothing of our own in it. AppKit fills it with the system's menu search
    // field, which searches every menu in the app — without a Help menu there is nowhere for it to
    // live, so the search was missing entirely. Handing it to NSApp happens in `install`, once the
    // menu is attached.
    #[cfg(target_os = "macos")]
    let help_menu =
        Submenu::with_id_and_items(app, MENU_HELP_SUBMENU, tr("도움말", "Help"), true, &[])?;
    #[cfg(target_os = "macos")]
    return Menu::with_items(
        app,
        &[
            &app_menu,
            &file_menu,
            &edit_menu,
            &view_menu,
            &window_menu,
            &help_menu,
        ],
    );
    #[cfg(not(target_os = "macos"))]
    {
        // No application menu on these platforms, so About lives under Help — otherwise there is
        // nowhere to see which version is running — with Check for Updates above it, where Windows
        // apps keep both.
        let help_menu = Submenu::with_items(
            app,
            tr("도움말", "Help"),
            true,
            &[&update_check, &P::separator(app)?, &P::about(
                app,
                Some(&format!("{} {}", app.package_info().name, tr("정보", "Info"))),
                Some(about),
            )?],
        )?;
        return Menu::with_items(
            app,
            &[&file_menu, &edit_menu, &view_menu, &window_menu, &help_menu],
        );
    }
}

/// The icon for each menu item the shell declares itself, by title. AppKit puts one on everything
/// it owns, so these keep the menus lined up. Titles come from `build_menu`, in whichever language
/// the menu was built in.
#[cfg(all(target_os = "macos", feature = "servers"))]
fn menu_symbols() -> Vec<(&'static str, &'static str)> {
    let ko = menu_in_korean();
    let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
    vec![
        (tr("새로고침", "Reload"), "arrow.clockwise"),
        (tr("확대", "Zoom In"), "plus.magnifyingglass"),
        (tr("축소", "Zoom Out"), "minus.magnifyingglass"),
        (tr("실제 크기", "Actual Size"), "1.magnifyingglass"),
        (
            tr("전체 화면", "Full Screen"),
            "arrow.up.left.and.arrow.down.right",
        ),
        (tr("새 탭", "New Tab"), "plus"),
        (tr("새 서버 창", "New Server Window"), "macwindow"),
        (tr("서버 선택 화면", "Server Picker"), "server.rack"),
        (tr("모든 탭 보기", "Show All Tabs"), "square.grid.2x2"),
        (tr("다음 탭", "Show Next Tab"), "chevron.right"),
        (tr("이전 탭", "Show Previous Tab"), "chevron.left"),
        (tr("탭 선택", "Select Tab"), "rectangle.stack"),
        (tr("탭 복제", "Duplicate Tab"), "plus.square.on.square"),
        (
            tr("탭을 새 창으로 복제", "Duplicate Tab in New Window"),
            "macwindow.badge.plus",
        ),
        (tr("모든 창 통합", "Merge All Windows"), "rectangle.stack"),
        (tr("설정…", "Settings…"), "gearshape"),
        (crate::feature::app().name.get(), crate::feature::app().symbol),
        (tr("대화", "Conversations"), "bubble.left.and.bubble.right"),
        (tr("서버 목록", "Servers"), "server.rack"),
        #[cfg(feature = "standalone")]
        (tr("단독버전…", "Standalone…"), "internaldrive"),
        (tr("활동 로그", "Activity Log"), "list.bullet.rectangle"),
        (tr("업데이트 확인…", "Check for Updates…"), "arrow.down.circle"),
    ]
}

/// Attach the menu and start answering it.
///
/// macOS has one menu bar for the whole app. Elsewhere a menu belongs to a window: `set_menu` makes
/// this one the app-wide menu, which Tauri puts on every window that has none of its own — the
/// existing ones and every one opened later (the feature's, the agent module's, the guide, the
/// confirmation and mini chat windows). The shell's windows (`servers::build_shell_window`) carry
/// their own copy.
pub fn install(app: &tauri::AppHandle) {
    #[cfg(not(target_os = "macos"))]
    match build_menu(app) {
        Ok(menu) => {
            if let Err(e) = app.set_menu(menu) {
                eprintln!("[shell] 메뉴를 붙이지 못했습니다: {e}");
            }
        }
        Err(e) => eprintln!("[shell] 메뉴를 만들 수 없습니다: {e}"),
    }
    #[cfg(target_os = "macos")]
    match build_menu(app) {
        Ok(menu) => {
            let window_submenu = menu
                .get(MENU_WINDOW_SUBMENU)
                .and_then(|item| item.as_submenu().cloned());
            let help_submenu = menu
                .get(MENU_HELP_SUBMENU)
                .and_then(|item| item.as_submenu().cloned());
            let _ = app.set_menu(menu);
            // Naming the Help submenu is what puts the system's menu search field in it.
            if let Some(submenu) = help_submenu {
                let _ = submenu.set_as_help_menu_for_nsapp();
            }
            // Only after the menu is attached: AppKit then takes the submenu over and keeps the list
            // of open windows in it up to date.
            if let Some(submenu) = window_submenu {
                let _ = submenu.set_as_windows_menu_for_nsapp();
            }
            // AppKit adds its own Show All Tabs, without a shortcut, next to the one declared
            // above. Handing over the Window submenu is what triggers it, so this runs after.
            // The AppKit menu work lives with the tabs, in the `servers` module.
            #[cfg(feature = "servers")]
            servers::strip_appkit_tab_menu_items();
            // And it adds them again while opening a menu, which is the only moment early
            // enough to catch — so the cleanup is hooked there too.
            #[cfg(feature = "servers")]
            servers::install_menu_watcher();
            // The shell's own items carry no image, and AppKit's do, which leaves the two at
            // different indents in the same menu.
            #[cfg(feature = "servers")]
            servers::apply_menu_symbols(&menu_symbols());
        }
        Err(e) => eprintln!("[shell] 메뉴를 만들 수 없습니다: {e}"),
    }
    app.on_menu_event(on_menu_event);
}

/// Answers the items above. The tray menu's events arrive here too and match nothing: its ids are
/// its own (`tray.rs`). Everything that acts on "the window" means a shell window — with the settings
/// window in front these find nothing to act on rather than acting on it.
fn on_menu_event(app: &tauri::AppHandle, event: tauri::menu::MenuEvent) {
    // What the tray's 설정 · 활동 로그 · 업데이트 확인 call.
    if event.id() == MENU_SETTINGS {
        crate::open_settings_window(app);
    }
    if event.id() == MENU_GUIDE {
        super::app_windows::open(app, AppWindow::Guide, None);
    }
    #[cfg(feature = "standalone")]
    if event.id() == MENU_STANDALONE {
        crate::open_standalone_window(app);
    }
    if event.id() == MENU_LOGS {
        crate::open_logs_window(app);
    }
    if event.id() == MENU_APP_WINDOW {
        super::app_windows::open(app, AppWindow::App, None);
    }
    if event.id() == MENU_APP_WINDOW_TAB {
        super::app_windows::open_app_tab(app);
    }
    #[cfg(all(target_os = "macos", not(feature = "servers")))]
    if event.id() == MENU_APP_NEXT_TAB || event.id() == MENU_APP_PREV_TAB {
        super::tabs::select_adjacent(app, event.id() == MENU_APP_NEXT_TAB);
    }
    if event.id() == MENU_AGENT {
        super::app_windows::open(app, AppWindow::Agent, None);
    }
    if event.id() == MENU_UPDATE_CHECK {
        crate::updater::check_now(app);
    }
    if event.id() == MENU_STOP_ALL {
        super::stop_all_work(app);
    }
    if event.id() == MENU_QUIT {
        app.exit(0);
    }
    #[cfg(feature = "servers")]
    on_servers_menu_event(app, &event);
    if event.id() == MENU_ZOOM_IN {
        zoom::step(app, zoom::Step::In);
    }
    if event.id() == MENU_ZOOM_OUT {
        zoom::step(app, zoom::Step::Out);
    }
    if event.id() == MENU_ZOOM_RESET {
        zoom::step(app, zoom::Step::Reset);
    }
    if event.id() == MENU_RELOAD {
        if let Some(window) = focused_main_window(app) {
            if let Err(e) = window.reload() {
                eprintln!("[shell] 새로고침 실패: {e}");
            }
        }
    }
}

/// The main window with keyboard focus — a server or external window, or the feature's or agent
/// window.
/// None while the settings, confirmation or log window has it, which keep their own page.
fn focused_main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    use tauri::Manager;
    app.webview_windows()
        .into_iter()
        .find(|(label, window)| super::is_main_window(label) && window.is_focused().unwrap_or(false))
        .map(|(_, window)| window)
}

/// The tab, server-window and picker items (`servers` module).
#[cfg(feature = "servers")]
fn on_servers_menu_event(app: &tauri::AppHandle, event: &tauri::menu::MenuEvent) {
    /// The group a new tab joins: the window it was asked from, a settings tab included.
    fn focused_tab_group(app: &tauri::AppHandle) -> Option<String> {
        #[cfg(target_os = "macos")]
        let window = servers::focused_tab_window(app);
        #[cfg(not(target_os = "macos"))]
        let window = servers::focused_shell_window(app);
        window.and_then(|w| servers::tab_group_of(&w))
    }

    if event.id() == MENU_PICKER {
        // An external-link window has no server session, so there is nothing to disconnect from —
        // it is left alone.
        match servers::focused_shell_window(app) {
            Some(window) if servers::is_external_window(window.label()) => {}
            Some(window) => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = servers::disconnect(&app, &window).await {
                        eprintln!("[shell] 선택 화면 복귀 실패: {e}");
                    }
                });
            }
            None => super::open_main_window(app),
        }
    }
    if event.id() == MENU_DUP_TAB || event.id() == MENU_DUP_WINDOW {
        // Moving a tab to its own window is macOS's job; duplicating is not, so the window in front
        // is opened again — same page, same session.
        if let Some(window) = servers::focused_shell_window(app) {
            servers::duplicate(app, &window, event.id() == MENU_DUP_TAB);
        }
    }
    // Tab commands act on the tab group of whichever window is in front.
    #[cfg(target_os = "macos")]
    {
        let id = event.id().0.as_str();
        let tab_index = id
            .strip_prefix(MENU_SELECT_TAB_PREFIX)
            .and_then(|n| n.parse::<usize>().ok());
        if id == MENU_SHOW_ALL_TABS
            || id == MENU_NEXT_TAB
            || id == MENU_PREV_TAB
            || id == MENU_MERGE_WINDOWS
            || tab_index.is_some()
        {
            // "Merge" sweeps up the shell's windows, so it starts from one of them. The rest apply to a
            // settings tab as much as to any other.
            let window = if id == MENU_MERGE_WINDOWS {
                servers::focused_shell_window(app)
            } else {
                servers::focused_tab_window(app)
            };
            if let Some(window) = window {
                let result = if let Some(n) = tab_index {
                    servers::select_tab_at(&window, n.saturating_sub(1))
                } else if id == MENU_SHOW_ALL_TABS {
                    servers::toggle_tab_overview(&window)
                } else if id == MENU_MERGE_WINDOWS {
                    servers::merge_all_windows(&window)
                } else {
                    servers::select_adjacent_tab(&window, id == MENU_NEXT_TAB)
                };
                if let Err(e) = result {
                    eprintln!("[shell] 탭 명령 실패: {e}");
                }
            }
        }
    }
    // Asked from one of the feature's windows, 새 탭 is a tab of it: that window's tabs are the
    // feature's own.
    if event.id() == MENU_NEW_TAB {
        use tauri::Manager;
        let in_feature = app.webview_windows().iter().any(|(label, window)| {
            crate::feature::app().is_window(label) && window.is_focused().unwrap_or(false)
        });
        if in_feature {
            return super::app_windows::open_app_tab(app);
        }
    }
    if event.id() == MENU_NEW_TAB || event.id() == MENU_NEW_WINDOW {
        let tabbed = event.id() == MENU_NEW_TAB;
        // A new tab belongs to the window it was asked for, not to whichever group the shell
        // happened to open first.
        let group = tabbed
            .then(|| focused_tab_group(app))
            .flatten();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = servers::open_window(&app, None, tabbed, group).await {
                eprintln!("[shell] 창 열기 실패: {e}");
            }
        });
    }
}

/// ⇧⌘A: bound nowhere else in these menus, nor by WebKit's text editing. The feature's window has
/// its own (`feature::AppFeature::shortcut`).
const AGENT_SHORTCUT: &str = "CmdOrCtrl+Shift+A";

#[cfg(test)]
mod tests {
    use super::*;

    /// Each window shortcut is bound once: the agent window's by its own item in this file, and the
    /// feature's, which is the feature's to say, by nothing in this file.
    #[test]
    fn the_window_shortcuts_are_bound_once() {
        let source = include_str!("menu.rs");
        let literal = format!("\"{AGENT_SHORTCUT}\"");
        assert_eq!(source.matches(&literal).count(), 1, "{AGENT_SHORTCUT}");
        let shortcut = crate::feature::app().shortcut;
        assert_ne!(shortcut, AGENT_SHORTCUT);
        assert!(!source.contains(&format!("\"{shortcut}\"")), "{shortcut}");
    }

    /// Quit is this file's own item, which exits through `app.exit(0)` (see `MENU_QUIT`), and never
    /// AppKit's `terminate:`: no predefined Quit is built anywhere in the menu.
    #[test]
    fn quit_is_our_own_item_and_exits_with_a_code() {
        let source = include_str!("menu.rs").replace("\r\n", "\n");
        assert!(!source.contains(concat!("P::", "quit(")), "a predefined Quit is back");
        assert_eq!(source.matches(concat!("MenuItemBuilder::with_id(", "MENU_QUIT")).count(), 2, "one per platform");
        let handler = source.split("fn on_menu_event").nth(1).expect("handler");
        assert!(handler.contains("if event.id() == MENU_QUIT {\n        app.exit(0);"), "Quit calls app.exit(0)");
        assert!(!super::super::keeps_running(Some(0)), "and that exit is let through");
    }

    /// One item per destination: off macOS 새 창 is the only new-window item (새 서버 창 there opened
    /// the same window), and 서버 선택 화면 is the menu's one way to the servers on every platform —
    /// asked from a window that is not a server window it opens them — with no 서버 목록 beside it.
    #[test]
    fn the_menu_has_one_item_per_destination() {
        let source = include_str!("menu.rs");
        let build = source.split("pub fn build_menu").nth(1).expect("build_menu");
        let build = build.split("\nfn ").next().expect("its body");
        assert!(!build.contains(concat!("\"서버 ", "목록\"")), "no 서버 목록 item");
        let new_window = concat!("let new_window = MenuItemBuilder::with_id(", "MENU_NEW_WINDOW");
        assert_eq!(build.matches(new_window).count(), 1);
        let before = build.split(new_window).next().expect("before it").trim_end();
        assert!(before.ends_with(r#"#[cfg(all(target_os = "macos", feature = "servers"))]"#), "새 서버 창 is macOS only");
        let handler = source.split("if event.id() == MENU_PICKER {").nth(1).expect("picker handler");
        let handler = handler.split("\n    }\n").next().expect("its body");
        assert!(handler.contains("None => super::open_main_window(app)"), "from no server window, the servers");
    }

    /// AI 에이전트 준비… sits right after 설정… in both menus and opens the guide window.
    #[test]
    fn the_guide_item_follows_settings_and_opens_the_guide() {
        let source = include_str!("menu.rs").replace("\r\n", "\n");
        assert!(source.contains("            &settings,\n            &guide,\n"), "macOS app menu");
        assert!(source.contains("vec![&settings, &guide],"), "file menu");
        let handler = source.split("fn on_menu_event").nth(1).expect("handler");
        assert!(handler.contains("if event.id() == MENU_GUIDE {\n        super::app_windows::open(app, AppWindow::Guide, None);"));
    }

    /// The tray's handler and this one both see every menu event, so an id in both would run twice.
    #[test]
    fn no_menu_id_is_also_a_tray_id() {
        let mine = [
            MENU_APP_WINDOW_TAB,
            #[cfg(all(target_os = "macos", not(feature = "servers")))]
            MENU_APP_NEXT_TAB,
            #[cfg(all(target_os = "macos", not(feature = "servers")))]
            MENU_APP_PREV_TAB,
            #[cfg(feature = "servers")]
            MENU_NEW_WINDOW,
            #[cfg(feature = "servers")]
            MENU_NEW_TAB,
            MENU_RELOAD,
            MENU_ZOOM_IN,
            MENU_ZOOM_OUT,
            MENU_ZOOM_RESET,
            #[cfg(feature = "servers")]
            MENU_DUP_TAB,
            #[cfg(feature = "servers")]
            MENU_DUP_WINDOW,
            #[cfg(feature = "servers")]
            MENU_PICKER,
            #[cfg(feature = "standalone")]
            MENU_STANDALONE,
            MENU_WINDOW_SUBMENU,
            MENU_SETTINGS,
            MENU_GUIDE,
            MENU_APP_WINDOW,
            MENU_AGENT,
            MENU_LOGS,
            MENU_UPDATE_CHECK,
            MENU_STOP_ALL,
            MENU_QUIT,
        ];
        let state = crate::state::AppState::default();
        for entry in crate::tray::menu_entries(&state) {
            assert!(!mine.contains(&entry.id.as_str()), "{} is in both menus", entry.id);
        }
    }
}
