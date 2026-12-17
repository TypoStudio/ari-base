//! Telling the person that something in the settings window needs them: one OS notification that
//! says what happened and where to look ("… 설정 › AI 에이전트에서 확인해 주세요"), for work the app
//! does on its own (at start, in the background) and could not finish. A press in a window answers
//! in that window instead; this is for when no window asked.
//!
//! Each notice has a key (`external-agents/codex`, …) and is shown **at most once per key per app
//! run**, so a step that fails on every retry does not notify on every retry. A click on the
//! notification opens the settings window on that section, where the platform reports clicks
//! (`tauri-plugin-notification`'s `on_action`); where it does not, the text alone says where.
//!
//! Rust only: no page may call the notification plugin (no capability grants it).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

use super::app_windows::{self, AppWindow, Signal};

const PRODUCT: &str = env!("BRAND_PRODUCT_NAME");

/// The notification's `extra` key that marks it as one of these, and carries the section.
const SECTION_KEY: &str = "settingsSection";

/// The settings window's section a notice points at — the tabs of `screens/Settings.tsx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    /// "AI 에이전트": accounts, the built-in model, agents on this computer.
    Agents,
    Updates,
}

impl Section {
    const ALL: [Section; 3] = [Section::General, Section::Agents, Section::Updates];

    fn key(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Agents => "agents",
            Section::Updates => "updates",
        }
    }

    /// The tab's name as the settings window shows it.
    fn name(self, korean: bool) -> &'static str {
        match (self, korean) {
            (Section::General, true) => "일반",
            (Section::General, false) => "General",
            (Section::Agents, true) => "AI 에이전트",
            (Section::Agents, false) => "AI agents",
            (Section::Updates, true) => "업데이트",
            (Section::Updates, false) => "Updates",
        }
    }

    fn signal(self) -> Option<Signal> {
        match self {
            Section::General => None,
            Section::Agents => Some(Signal::show_accounts()),
            Section::Updates => Some(Signal::show_updates()),
        }
    }
}

/// The notification's text: what happened (`what`, one sentence in each language), then where.
pub fn body(what: (&str, &str), section: Section, korean: bool) -> String {
    if korean {
        format!("{} 설정 › {}에서 확인해 주세요.", what.0, section.name(true))
    } else {
        format!("{} Check Settings › {}.", what.1, section.name(false))
    }
}

/// The keys already shown this run. `true` the first time `key` is seen.
fn first_time(shown: &Mutex<HashSet<String>>, key: &str) -> bool {
    shown.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_string())
}

fn shown() -> &'static Mutex<HashSet<String>> {
    static SHOWN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SHOWN.get_or_init(Default::default)
}

/// At app setup, after the notification plugin: a click on a notice opens the settings window on
/// its section. Clicks on any other notification are left alone.
pub fn install(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.notification().on_action(move |action| {
        if action.action_id() != "tap" {
            return;
        }
        let Some(key) = action.notification().and_then(|n| n.extra().get(SECTION_KEY)).and_then(|v| v.as_str()) else {
            return;
        };
        if let Some(section) = Section::ALL.into_iter().find(|s| s.key() == key) {
            app_windows::open(&handle, AppWindow::Settings, section.signal());
        }
    });
}

/// Tells the person that `section` of the settings needs them, unless `key` was already shown this
/// run. `what` says what happened, in Korean and in English (the OS language picks, as the menus).
pub fn settings_need_you(app: &AppHandle, key: &str, what: (&str, &str), section: Section) {
    if !first_time(shown(), key) {
        return;
    }
    let text = body(what, section, super::menu::menu_in_korean());
    eprintln!("[notice] {key}: {text}");
    let shown = app
        .notification()
        .builder()
        .title(PRODUCT)
        .body(text)
        .extra(SECTION_KEY, section.key())
        .show();
    if let Err(e) = shown {
        eprintln!("[notice] 알림을 띄우지 못했습니다: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_shown_once_per_run() {
        let shown = Mutex::new(HashSet::new());
        assert!(first_time(&shown, "external-agents/codex"));
        assert!(!first_time(&shown, "external-agents/codex"));
        assert!(first_time(&shown, "external-agents/gemini"));
    }

    #[test]
    fn the_text_says_what_and_where() {
        let what = ("Codex 등록을 수정하지 못했습니다.", "Could not update Codex.");
        assert_eq!(body(what, Section::Agents, true), "Codex 등록을 수정하지 못했습니다. 설정 › AI 에이전트에서 확인해 주세요.");
        assert_eq!(body(what, Section::Agents, false), "Could not update Codex. Check Settings › AI agents.");
        for s in Section::ALL {
            assert_eq!(Section::ALL.into_iter().find(|x| x.key() == s.key()), Some(s));
        }
    }
}
