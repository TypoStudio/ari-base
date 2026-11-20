//! macOS window tabs for the app's own windows (`app_windows`). AppKit shows windows that share a
//! tabbing identifier as the tabs of one window, and never mixes two identifiers — which is the
//! whole of the separation here:
//!
//! - [`APP`]: the app's own screen — the app's feature's window and its further tabs (`<label>`, `<label>-2`, …).
//! - [`AGENT`]: the agent module's windows — 대화 · 설정 · 활동 로그.
//!
//! A shared identifier alone tabs windows only when the system preference "Prefer tabs" says so, so
//! a window is added to its group's window explicitly ([`join`]). Tauri has no binding for
//! `NSWindowTabGroup`; everything here talks to AppKit, on the main thread.

use objc2::runtime::{AnyObject, Bool};
use tauri::{AppHandle, Manager, WebviewWindow};

pub const APP: &str = "app-windows";
pub const AGENT: &str = "agent-windows";

/// Runs `f` on the main thread and waits for its answer: AppKit answers only there, and a command
/// runs on a worker. Already on it, `f` is simply called. None when it could not be reached.
fn on_main<T: Send + 'static>(app: &AppHandle, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let is_main: Bool = unsafe { objc2::msg_send![objc2::class!(NSThread), isMainThread] };
    if is_main.as_bool() {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .ok()?;
    rx.recv().ok()
}

fn ns_window(window: &WebviewWindow) -> Option<*mut AnyObject> {
    window.ns_window().ok().map(|w| w as *mut AnyObject).filter(|w| !w.is_null())
}

/// On the main thread: whether the window is on screen — itself, or as a tab behind the selected
/// one. AppKit orders the windows of unselected tabs out, so `isVisible` alone says no for those.
unsafe fn shown(ns: *mut AnyObject) -> bool {
    let visible: Bool = objc2::msg_send![ns, isVisible];
    if visible.as_bool() {
        return true;
    }
    let tabs: *mut AnyObject = objc2::msg_send![ns, tabbedWindows];
    if tabs.is_null() {
        return false;
    }
    let count: usize = objc2::msg_send![tabs, count];
    count > 1
}

/// Whether `window` is on screen, a tab behind another counted.
pub fn on_screen(app: &AppHandle, window: &WebviewWindow) -> bool {
    let window = window.clone();
    on_main(app, move || ns_window(&window).is_some_and(|ns| unsafe { shown(ns) })).unwrap_or(false)
}

/// The tab group a window is in: its tabbing identifier.
pub fn group_of(app: &AppHandle, window: &WebviewWindow) -> Option<String> {
    let window = window.clone();
    on_main(app, move || unsafe {
        let identifier: *mut AnyObject = objc2::msg_send![ns_window(&window)?, tabbingIdentifier];
        if identifier.is_null() {
            return None;
        }
        let utf8: *const std::ffi::c_char = objc2::msg_send![identifier, UTF8String];
        (!utf8.is_null()).then(|| std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
    })
    .flatten()
}

/// Puts `window` in `group` and makes it a tab of the group's window on screen, if there is one:
/// right before that window's tab (`before`) or right after it. Already a tab there, it stays where
/// it is. With no other window of the group on screen it is a window of its own, and the next one
/// joins it. The tab is not selected — showing or focusing the window does that.
pub fn join(app: &AppHandle, window: &WebviewWindow, group: &str, before: bool) {
    let (handle, window, group) = (app.clone(), window.clone(), group.to_string());
    let _ = on_main(app, move || unsafe {
        let Some(ns) = ns_window(&window) else { return };
        let identifier = objc2_foundation::NSString::from_str(&group);
        let _: () = objc2::msg_send![ns, setTabbingIdentifier: &*identifier];
        // The window in front when it is of this group; otherwise any of the group on screen.
        let host = handle
            .webview_windows()
            .into_values()
            .filter(|other| other.label() != window.label())
            .filter_map(|other| Some((ns_window(&other)?, other.is_focused().unwrap_or(false))))
            .filter(|(other, _)| {
                let theirs: *mut AnyObject = objc2::msg_send![*other, tabbingIdentifier];
                let same: Bool = if theirs.is_null() {
                    Bool::NO
                } else {
                    objc2::msg_send![theirs, isEqualToString: &*identifier]
                };
                same.as_bool() && shown(*other)
            })
            .max_by_key(|(_, focused)| *focused);
        let Some((host, _)) = host else { return };
        let tabs: *mut AnyObject = objc2::msg_send![host, tabbedWindows];
        if !tabs.is_null() {
            let joined: Bool = objc2::msg_send![tabs, containsObject: ns];
            if joined.as_bool() {
                return;
            }
        }
        // NSWindowAbove (1) is after the host's tab, NSWindowBelow (-1) before it.
        let ordered: isize = if before { -1 } else { 1 };
        let _: () = objc2::msg_send![host, addTabbedWindow: ns, ordered: ordered];
    });
}

/// What the window's tab reads: shorter than the window's title, which carries the product's name.
pub fn set_tab_title(app: &AppHandle, window: &WebviewWindow, title: &str) {
    let (window, title) = (window.clone(), title.to_string());
    let _ = on_main(app, move || unsafe {
        let Some(ns) = ns_window(&window) else { return };
        let tab: *mut AnyObject = objc2::msg_send![ns, tab];
        if !tab.is_null() {
            let title = objc2_foundation::NSString::from_str(&title);
            let _: () = objc2::msg_send![tab, setTitle: &*title];
        }
    });
}

/// 다음 탭 · 이전 탭, for the window with the keyboard: AppKit's own `selectNextTab:` and
/// `selectPreviousTab:`, which a menu built here does not get for nothing.
pub fn select_adjacent(app: &AppHandle, next: bool) {
    let _ = on_main(app, move || unsafe {
        let nsapp: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let key: *mut AnyObject = objc2::msg_send![nsapp, keyWindow];
        if key.is_null() {
            return;
        }
        let nil: *mut AnyObject = std::ptr::null_mut();
        if next {
            let _: () = objc2::msg_send![key, selectNextTab: nil];
        } else {
            let _: () = objc2::msg_send![key, selectPreviousTab: nil];
        }
    });
}
