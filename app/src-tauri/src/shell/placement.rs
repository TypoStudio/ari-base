// Ported from desktop/src-tauri/src/lib.rs @ 2e25a5d9
//
// Where a shell window goes when it opens. The settings, confirmation and log windows size
// themselves and are not placed here.

use tauri::Manager;
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

#[cfg(feature = "servers")]
use super::servers;

/// Geometry and maximised state, kept beside the other window files. Not the plugin's default name:
/// that one is the old desktop's own file, and this app does not overwrite what the old install
/// left behind beyond the three files it shares on purpose (servers, session, zoom). The first
/// launch therefore starts from the two-thirds rule rather than from the old window size.
pub const WINDOW_STATE_FILE: &str = "window-geometry.json";

/// Places a shell window as it opens. Registered as a plugin so it runs from `on_window_ready`,
/// after tauri-plugin-window-state has restored the remembered state — plugin hooks fire in
/// registration order, and this must be registered after it.
pub fn window_placement_plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("window-placement")
        .on_window_ready(|window| {
            // The server windows only: without that module this places nothing.
            if !super::is_shell_window(window.label()) {
                return;
            }
            // A window that opened as a tab shares the host window's frame; sizing or moving it
            // would drag the whole tab group around, so its geometry is left to macOS.
            #[cfg(feature = "servers")]
            if servers::opened_as_tab(window.label()) {
                return;
            }
            let app = window.app_handle().clone();
            match saved_geometry(&app, window.label()) {
                Some(rect) => restore_geometry(&app, &window, rect),
                None => fit_two_thirds_centred(&app, &window),
            }
        })
        .build()
}

/// Geometry as physical pixels: one desktop-wide coordinate space shared with `Monitor::work_area`.
/// Logical values would be converted using the scale factor of whichever display the window happens
/// to sit on, which is not necessarily the one being measured.
type Rect = (i64, i64, i64, i64);

fn work_area_of(monitor: &tauri::Monitor) -> Rect {
    let a = monitor.work_area();
    (
        a.position.x as i64,
        a.position.y as i64,
        a.size.width as i64,
        a.size.height as i64,
    )
}

/// The rect to give a window with remembered geometry `rect` on a display with work area `area`.
///
/// A remembered size that no longer fits — quit on a large display, reopened on the laptop — used to
/// be clamped to the work area, which made the window fill the screen. Falling back to the same
/// two-thirds-centred rule as a first run gives something usable instead.
fn fitted_rect((x, y, w, h): Rect, (ax, ay, aw, ah): Rect) -> Rect {
    if w <= aw && h <= ah {
        (x.clamp(ax, ax + aw - w), y.clamp(ay, ay + ah - h), w, h)
    } else {
        let width = aw * 2 / 3;
        let height = ah * 2 / 3;
        (ax + (aw - width) / 2, ay + (ah - height) / 2, width, height)
    }
}

/// Apply remembered geometry, confined to a monitor that still exists. A window last closed on an
/// external display would otherwise return at that display's size and coordinates — oversized and
/// off the edge once the laptop is undocked.
///
/// Every value is physical pixels in the desktop-wide coordinate space, the same units the state
/// file and `Monitor::work_area` use, so no scale conversion is involved.
fn restore_geometry<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::Window<R>,
    (x, y, w, h): Rect,
) {
    // The monitor holding most of the remembered rect; none means it is off-screen entirely, and
    // the primary monitor is then the only sensible place for it.
    let area = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let a = work_area_of(m);
            let ow = (x + w).min(a.0 + a.2) - x.max(a.0);
            let oh = (y + h).min(a.1 + a.3) - y.max(a.1);
            (ow.max(0) * oh.max(0), (a, m.scale_factor()))
        })
        .max_by_key(|(overlap, _)| *overlap)
        .filter(|(overlap, _)| *overlap > 0)
        .map(|(_, a)| a)
        .or_else(|| {
            app.primary_monitor()
                .ok()
                .flatten()
                .map(|m| (work_area_of(&m), m.scale_factor()))
        });
    let Some((area, scale)) = area else { return };
    apply_geometry(window, fitted_rect((x, y, w, h), area), scale);
}

/// Apply a physical rect to a window. Sizes are set in logical units on purpose: `set_size` with a
/// `PhysicalSize` was applied as though it were logical here, which doubled the window on a scaled
/// display every launch. The scale comes from the target monitor rather than from the window: right
/// after a move the window still reports the old display's scale. The position is set again
/// afterwards because macOS anchors a resize to the bottom-left corner, shifting the top edge.
fn apply_geometry<R: tauri::Runtime>(window: &tauri::Window<R>, (x, y, w, h): Rect, scale: f64) {
    let position = tauri::PhysicalPosition::new(x as i32, y as i32);
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let _ = window.set_position(position);
    let _ = window.set_size(tauri::LogicalSize::new(w as f64 / scale, h as f64 / scale));
    let _ = window.set_position(position);
}

/// One window's rect in a state file, if it has an entry. Each window keeps its own, so a newly
/// opened second window is placed rather than left at the configured size.
fn parse_geometry(text: &str, label: &str) -> Option<Rect> {
    let state: serde_json::Value = serde_json::from_str(text).ok()?;
    let w = state.get(label)?;
    Some((
        w.get("x")?.as_i64()?,
        w.get("y")?.as_i64()?,
        w.get("width")?.as_i64()?,
        w.get("height")?.as_i64()?,
    ))
}

fn saved_geometry<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) -> Option<Rect> {
    let path = app.path().app_config_dir().ok()?.join(WINDOW_STATE_FILE);
    parse_geometry(&std::fs::read_to_string(path).ok()?, label)
}

/// First run only: size the window to two thirds of its monitor's work area and centre it. A fixed
/// size lands oversized on a laptop and cramped on a large display. Later runs belong to the
/// window-state plugin, whose saved size this would overwrite.
fn fit_two_thirds_centred<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::Window<R>,
) {
    // The display the window actually opened on — that is where the user is working.
    let monitor = match window.current_monitor() {
        Ok(Some(m)) => m,
        _ => match app.primary_monitor() {
            Ok(Some(m)) => m,
            _ => return,
        },
    };
    // Work area rather than full size, so the menu bar and dock are excluded.
    let (ax, ay, aw, ah) = work_area_of(&monitor);
    let scale = monitor.scale_factor();
    let width = aw * 2 / 3;
    let height = ah * 2 / 3;

    // The configured minimums still apply; the OS clamps if this lands below them.
    apply_geometry(
        window,
        (
            ax + (aw - width) / 2,
            ay + (ah - height) / 2,
            width,
            height,
        ),
        scale,
    );
    // Persist immediately: the throttle on the resize/move handler can swallow one of the two
    // events, which would leave the remembered position out of sync with the size.
    let _ = app.save_window_state(StateFlags::all());
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Rect = (0, 0, 2880, 1800);

    #[test]
    fn a_rect_that_fits_stays_where_it_was() {
        assert_eq!(fitted_rect((100, 200, 1280, 800), LAPTOP), (100, 200, 1280, 800));
    }

    #[test]
    fn a_rect_off_the_edge_is_brought_back() {
        assert_eq!(fitted_rect((5000, 200, 1280, 800), LAPTOP), (1600, 200, 1280, 800));
        assert_eq!(fitted_rect((-50, -50, 1280, 800), LAPTOP), (0, 0, 1280, 800));
    }

    #[test]
    fn a_rect_too_big_for_the_display_falls_back_to_two_thirds_centred() {
        assert_eq!(fitted_rect((0, 0, 5120, 2880), LAPTOP), (480, 300, 1920, 1200));
    }

    #[test]
    fn geometry_is_read_per_window() {
        let state = r#"{"main":{"x":10,"y":20,"width":1280,"height":800,"maximized":false},
                        "server-1":{"x":30,"y":40,"width":900,"height":700}}"#;
        assert_eq!(parse_geometry(state, "main"), Some((10, 20, 1280, 800)));
        assert_eq!(parse_geometry(state, "server-1"), Some((30, 40, 900, 700)));
        assert_eq!(parse_geometry(state, "server-2"), None);
        assert_eq!(parse_geometry("not json", "main"), None);
    }

    /// The file the old desktop's plugin wrote is not this app's to overwrite.
    #[test]
    fn the_state_file_is_not_the_old_desktops() {
        assert_ne!(WINDOW_STATE_FILE, tauri_plugin_window_state::DEFAULT_FILENAME);
    }
}
