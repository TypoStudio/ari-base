// Ported from desktop/src-tauri/src/zoom.rs @ 2e25a5d9
//
// Page zoom for the shell's windows.
//
// The webviews host a web app, and neither WKWebView nor WebView2 binds ⌘/Ctrl +/-/0 on its own,
// so the shell owns the shortcut: the View menu drives it, and on macOS a key monitor catches the
// shifted `+` the menu cannot (see `servers::install_tab_key_monitor`).
//
// One level for the whole app rather than one per window — the reason to zoom is eyesight, not
// this particular window — and it is remembered across restarts in the same `zoom.json` the old
// desktop used. It applies to the feature's windows, the agent module's three (대화, 설정, 활동 로그 —
// tabs of one window on macOS) and with `servers` the shell's; the confirmation window, the runner
// guide and the chat keep 100%.

use std::sync::Mutex;

use tauri::Manager;

/// Zoom stops, in the order the shortcut walks them. 100% has to be one of them: reset lands there.
const STEPS: [f64; 12] = [
    0.5, 0.67, 0.75, 0.85, 1.0, 1.15, 1.3, 1.5, 1.75, 2.0, 2.5, 3.0,
];
const DEFAULT_LEVEL: f64 = 1.0;
/// Floating point comparison slack — the stops are read back from a file and re-parsed.
const EPS: f64 = 0.001;

static LEVEL: Mutex<f64> = Mutex::new(DEFAULT_LEVEL);

pub fn current() -> f64 {
    LEVEL.lock().map(|level| *level).unwrap_or(DEFAULT_LEVEL)
}

/// Put the current level on one window. Every webview starts at 100% of its own, so this runs for
/// each window the shell opens and again after it navigates to a server — WebView2 drops the zoom
/// factor when the origin changes.
pub fn apply(window: &tauri::WebviewWindow) {
    if let Err(e) = window.set_zoom(current()) {
        eprintln!("[shell] 확대/축소 적용 실패: {e}");
    }
}

/// One stop in (`Step::In`), one stop out, or back to 100%.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    In,
    Out,
    Reset,
}

/// Where a step lands from `level`. Equal to `level` at either end of the ladder.
fn next_level(level: f64, step: Step) -> f64 {
    match step {
        Step::Reset => DEFAULT_LEVEL,
        Step::In => STEPS
            .iter()
            .copied()
            .find(|stop| *stop > level + EPS)
            .unwrap_or(level),
        Step::Out => STEPS
            .iter()
            .rev()
            .copied()
            .find(|stop| *stop < level - EPS)
            .unwrap_or(level),
    }
}

pub fn step(app: &tauri::AppHandle, step: Step) {
    let level = current();
    let next = next_level(level, step);
    if (next - level).abs() < EPS {
        return;
    }
    if let Ok(mut current) = LEVEL.lock() {
        *current = next;
    }
    apply_all(app);
    save(app);
}

/// The level in a `zoom.json`. A hand-edited or half-written file must not leave the app at a size
/// nothing can be read at, so anything outside the ladder's range is ignored.
fn parse_level(text: &str) -> Option<f64> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| value.get("level").and_then(serde_json::Value::as_f64))
        .filter(|level| *level >= STEPS[0] - EPS && *level <= STEPS[STEPS.len() - 1] + EPS)
}

/// Bring back the level from the last run. Called from `setup`, before any window is on screen.
pub fn restore(app: &tauri::AppHandle) {
    let Ok(path) = super::zoom_path(app) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(level) = parse_level(&text) else {
        return;
    };
    if let Ok(mut current) = LEVEL.lock() {
        *current = level;
    }
    apply_all(app);
}

fn apply_all(app: &tauri::AppHandle) {
    for (label, window) in app.webview_windows() {
        let zooms = super::app_windows::AppWindow::from_label(&label).is_some_and(|w| w.zooms());
        if zooms || super::is_shell_window(&label) {
            apply(&window);
        }
    }
}

fn save(app: &tauri::AppHandle) {
    let Ok(path) = super::zoom_path(app) else {
        return;
    };
    let text = serde_json::json!({ "level": current() }).to_string();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = tokio::fs::write(&path, text).await {
            eprintln!("[shell] 확대/축소 설정 저장 실패: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_desktops_zoom_file_reads_as_it_is() {
        assert_eq!(parse_level(r#"{"level":1.3}"#), Some(1.3));
    }

    #[test]
    fn a_bad_zoom_file_leaves_the_level_alone() {
        assert_eq!(parse_level(r#"{"level":9.0}"#), None);
        assert_eq!(parse_level(r#"{"level":0.1}"#), None);
        assert_eq!(parse_level(r#"{"level":"big"}"#), None);
        assert_eq!(parse_level("{}"), None);
        assert_eq!(parse_level("not json"), None);
    }

    #[test]
    fn a_step_walks_the_ladder_and_stops_at_its_ends() {
        assert_eq!(next_level(1.0, Step::In), 1.15);
        assert_eq!(next_level(1.0, Step::Out), 0.85);
        assert_eq!(next_level(2.5, Step::Reset), 1.0);
        assert_eq!(next_level(3.0, Step::In), 3.0);
        assert_eq!(next_level(0.5, Step::Out), 0.5);
        // A level between two stops, from a hand-edited file, lands on the next one along.
        assert_eq!(next_level(1.2, Step::In), 1.3);
        assert_eq!(next_level(1.2, Step::Out), 1.15);
        assert!(STEPS.contains(&DEFAULT_LEVEL), "reset has to land on a stop");
    }
}
