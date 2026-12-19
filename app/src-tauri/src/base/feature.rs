//! What the app's own feature hands the base: one [`AppFeature`] value, filled in by the feature and
//! named at the crate root (`crate::APP_FEATURE`), which is where a fork puts its own. The base reads
//! it through [`app`] and never names the feature itself.
//!
//! What the base does with it:
//! - **Its window** (`shell::app_windows::AppWindow::App`): window `label` on the bundled page
//!   `label.html`, the one a launch opens first (unless brand.json `launch` is `servers`), with
//!   further windows `label-2` … `label-<max_windows>` beside it (on macOS tabs of it, in the app's
//!   own tab group). Its name is the window's title after
//!   the product's name, its tab's title, its menu item (with `shortcut` and `symbol`) and, in Korean,
//!   its tray item; `new_window` is the menu item that opens a further window (⌘T). `in_menus` false
//!   leaves both menu items and the tray item out.
//! - **Its commands**: every registered command that is not the base's is the feature's, and is
//!   answered only to a local caller in one of its windows while that window's committed document is
//!   its page (`shell::window_login::passes_gate`) — listed in `commands` or not. `commands` is the
//!   group `build.rs` registers beyond the base, and a test holds the two equal. The capability file
//!   that grants them, and the chat window's way in (`command_names::CHAT_NAV`), is the feature's own.
//! - **Its schema steps** keep their numbers on every install that ran them: the store matches steps
//!   by number alone (`storage::db`). A product that drops or renumbers a feature's steps changes its
//!   identifier, and so its data folder.
//! - **Its tools**: the in-app tool host of the app's own conversations, behind the one tool gate.
//! - **How its conversations run** (`session`): from a conversation's `context`, whether the runner
//!   gets the app's tools and nothing of its own, and the folder it runs in
//!   (`runtime::sessions`). Asked at every launch, for conversations of the app's own screens only.
//! - **Its protocol** (optional): commands, events and capability rows of its own, every name
//!   `label.<name>` (`runtime::feature_protocol`, protocol/README.md §3.8, §4.5). Its commands pass
//!   the same gates as the base's; the base's own table does not change.
//! - **Its servers** (optional, `servers` module): its rules for the windows of other servers, which
//!   the base otherwise refuses `not_trusted` (`server_trust`, `shell::server_trust`, T3), and the
//!   commands it gives a server window's committed document on its own origin (`server_commands`).

use std::time::Duration;

use crate::runtime::feature_protocol::FeatureProtocol;
use crate::runtime::toolhost::app::AppTool;
use crate::shell::server_trust::ServerTrust;
use crate::storage::db::Migration;

/// A text in the app's two languages: Korean when the OS is set to Korean, English otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text {
    pub ko: &'static str,
    pub en: &'static str,
}

impl Text {
    pub fn get(self) -> &'static str {
        if crate::shell::menu::menu_in_korean() {
            self.ko
        } else {
            self.en
        }
    }
}

/// A feature object whose conversation can be assigned a new work folder.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectRef { pub kind: String, pub id: String }

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubjectChatChange {
    pub expected_chat_id: Option<String>,
    pub chat_id: String,
    pub workspace_key: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectChat {
    pub chat_id: Option<String>,
    pub title: String,
    pub workspace_key: String,
    pub instructions: String,
}

pub type SubjectChatHandler = fn(&crate::storage::Storage, &SubjectRef, Option<&SubjectChatChange>) -> Result<SubjectChat, String>;

/// How the feature wants one conversation of the app's own screens to run. `Default::default()` is
/// how every conversation runs without a rule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRule {
    /// The runner gets the app's tool host and **nothing of its own**: no built-in tools, none of
    /// the person's MCP servers, memory or instruction files, hooks, skills, plugins or slash
    /// commands. For a conversation whose instructions someone else wrote. A runner that cannot be
    /// held to this is refused (`app_tools_only_unsupported`), at the start and at every launch.
    pub app_tools_only: bool,
    /// Run in this folder instead of the default work folder or the conversation's workspace. It
    /// must be **inside the app's own data directory** (`storage::data_dir`, not that directory
    /// itself): absolute, no `.` or `..`, no symlink in it; created owner-only when missing; checked
    /// again at every spawn (`runtime::sandbox::rule_folder`). Anything else refuses the launch.
    pub folder: Option<std::path::PathBuf>,
}

/// The feature's [`SessionRule`] for a conversation, from the `context` it was started with — read
/// back from the store at every launch, so a page cannot change it after the start.
pub type SessionRules = fn(&tauri::AppHandle, Option<&crate::runtime::protocol::ConversationContext>) -> SessionRule;

/// How the feature reads a document attached to a conversation as text, for a conversation that
/// gets its attachments written into the message rather than as files: one on an HTTP runner, and
/// one held to the app's tools (`SessionRule::app_tools_only`), which has no file tool. Asked only
/// for the app's own screens' conversations, before the base's own rule (UTF-8 text of a text type).
#[derive(Clone, Copy)]
pub struct AttachmentText {
    /// The kinds `read` turns into text, as the person calls them ("PDF", "Word(docx)"): the
    /// sentence that refuses another kind lists them after the base's own (text, Markdown).
    pub kinds: &'static [&'static str],
    /// The text of one attachment, from its name, its type as the page gave it and its bytes (opened
    /// in memory — nothing of it is on the disk in the clear). `Ok(None)`: not a kind it reads (the
    /// base's rule is asked next); `Err`: a kind it reads that it could not read, with a sentence
    /// for the person.
    pub read: fn(name: &str, mime: &str, bytes: &[u8]) -> Result<Option<String>, String>,
}

/// A feature's own folder: `name` in the place `user_folders` gives that kind of folder — the
/// applications folder for the apps a feature makes, the Documents folder for everything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureFolder {
    pub place: crate::user_folders::Place,
    pub name: &'static str,
}

impl FeatureFolder {
    /// `name` in the Documents folder.
    pub const fn documents(name: &'static str) -> FeatureFolder {
        FeatureFolder { place: crate::user_folders::Place::Documents, name }
    }

    /// `name` in the applications folder: for a folder of apps the feature makes.
    pub const fn apps(name: &'static str) -> FeatureFolder {
        FeatureFolder { place: crate::user_folders::Place::Apps, name }
    }
}

/// The app's own feature, as the base needs it. See the module documentation.
#[derive(Clone, Copy)]
pub struct AppFeature {
    /// The window's label and its page's name: window `label` shows the bundled `label.html`.
    pub label: &'static str,
    /// The feature's own folder, which the person sees: where a conversation from the app's own
    /// screens that names no work folder runs (the base creates it), and where the feature keeps
    /// the files the person opens. A feature that sets this owns the folder; the default work
    /// folder set in Settings does not apply to those conversations.
    pub folder: Option<FeatureFolder>,
    /// Feature-owned metadata bridge; the base never reads feature tables directly.
    pub subject_chat: Option<SubjectChatHandler>,
    /// What the window is called.
    pub name: Text,
    /// Inner size and minimum inner size, logical.
    pub size: (f64, f64),
    pub min_size: (f64, f64),
    /// The most windows at once: the first and its further windows. 1 is the first alone.
    pub max_windows: u32,
    /// How long a closed further window's page keeps running, unseen, before the window is
    /// destroyed: time for the page to write what it still holds.
    pub closes_after: Duration,
    /// Whether a window's tab reads what its page puts in `document.title` (macOS).
    pub tab_reads_page_title: bool,
    /// The menu item's shortcut and its SF Symbol (macOS).
    pub shortcut: &'static str,
    pub symbol: &'static str,
    /// The menu item that opens a further window.
    pub new_window: Text,
    /// Whether the app menu and the tray offer the window: its item, and the item that opens a
    /// further window. A product whose launch opens the server windows (brand.json `launch`) may
    /// leave them out when nothing in the feature's window is worth going back to.
    pub in_menus: bool,
    /// The page's own commands: exactly what the app registers beyond the base's (a test holds them
    /// equal). The gate holds every command that is not the base's to the feature's page anyway.
    pub commands: &'static [&'static str],
    /// The tools of the in-app tool host.
    pub tools: fn() -> Vec<AppTool>,
    /// How the feature's conversations run, if any must run otherwise than by default.
    pub session: Option<SessionRules>,
    /// Documents beyond plain text that the feature's conversations take as attachments, read as
    /// text ([`AttachmentText`]). `None`: plain text only.
    pub attachment_text: Option<AttachmentText>,
    /// The schema steps, in the store's one version sequence. A step's number never changes once it
    /// has run on an install.
    pub migrations: &'static [Migration],
    /// The feature's own protocol commands, events and capability rows, or none. Every name starts
    /// with `label` and a dot (a test holds it to that, `runtime::feature_protocol::validate`).
    pub protocol: Option<&'static dyn FeatureProtocol>,
    /// The feature's rules for the windows of other servers, or none: then every server but the
    /// app's own Standalone is refused `not_trusted` (`shell::server_trust`, T3).
    pub server_trust: Option<&'static dyn ServerTrust>,
    /// Commands the feature gives the server windows (`servers` module): answered only to a server
    /// window's committed document on its own origin, which they act for, and granted with the
    /// connected server's capability (`shell::servers::server_capability`). Never a window of the
    /// feature's own, never an external window. Distinct from `commands`, and from the base's.
    pub server_commands: &'static [&'static str],
    /// Commands the feature gives a **third-party page** in an external window (`ext-*`, `servers`
    /// module) — a site widget handing something to the app, say. Empty by default, and then an
    /// external window has no IPC at all (security review S-27). A command here is answered only to
    /// the external window's committed document, from its own origin, and granted with
    /// `shell::servers::external_capability` — to **every** site such a window shows: the feature
    /// treats every argument as a stranger's (S-72). Also `EXTERNAL_COMMANDS` in the feature's
    /// command-name file, registered under `#[cfg(feature = "servers")]`.
    pub external_commands: &'static [&'static str],
    /// Called after the event log records an event of any conversation (`outbox::EventLog`), outside
    /// the storage lock, with the numbers the row was given — for a feature that copies some
    /// conversations' events elsewhere (sharing a conversation, say). Must be cheap for the
    /// conversations it does not copy, and cannot fail the event: the record is already written. It
    /// sees every event of every origin and account, like `after_tool_call` sees every call (S-71).
    /// `None` by default: nothing is told.
    pub event_recorded: Option<crate::runtime::outbox::EventRecordedHook>,
    /// Browser keys the feature approved **outside an app window** and keeps across restarts
    /// (`transport::StoredBrowsers`), read beside the window approvals on every request. `None` by
    /// default: window approvals only. Reopens design Q9 in part — the product decides how a key
    /// gets in, and must have this computer's person confirm it (security review S-69).
    pub stored_browsers: Option<&'static dyn crate::transport::StoredBrowsers>,
}

/// The feature this app is built with.
pub fn app() -> &'static AppFeature {
    crate::APP_FEATURE
}

/// The feature's rules for other servers' windows (T3) — in a build with the `servers` module only.
/// Every place that wires them (the guard's liveness, the lease gate, the tool host, the window
/// attach) asks here, so a build without server windows never serves a server origin however the
/// feature is filled in (security review L5).
pub fn server_trust() -> Option<&'static dyn crate::shell::server_trust::ServerTrust> {
    #[cfg(feature = "servers")]
    return app().server_trust;
    #[cfg(not(feature = "servers"))]
    None
}

/// The feature's label is brand.json `appFeature`, which the page set (`scripts/modules.mjs`), the
/// generated `tauri.conf.json` (the dev start page and the feature's capability) and the release
/// scripts take it from. Checked when the crate compiles, so the two cannot drift.
const _: () = assert!(
    same(crate::APP_FEATURE.label, env!("BRAND_APP_FEATURE")),
    concat!(
        "crate::APP_FEATURE.label is not brand.json \"appFeature\" (\"",
        env!("BRAND_APP_FEATURE"),
        "\"): set the feature's AppFeature.label to it, or brand.json \"appFeature\" to the label and run yarn gen:tauri-conf"
    )
);

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl AppFeature {
    /// Every field at its "nothing" value: no label, no commands, tools or steps, and every optional
    /// seam (`protocol`, …) off. A feature writes its own window, commands, tools and steps and ends
    /// its literal with `..AppFeature::NONE`, so a seam the base adds later arrives switched off
    /// instead of breaking the literal. The empty label never reaches a build: the crate does not
    /// compile unless `label` is brand.json `appFeature` (below).
    pub const NONE: AppFeature = AppFeature {
        label: "",
        folder: None,
        subject_chat: None,
        name: Text { ko: "", en: "" },
        size: (800.0, 600.0),
        min_size: (400.0, 300.0),
        max_windows: 1,
        closes_after: Duration::from_secs(1),
        tab_reads_page_title: false,
        shortcut: "",
        symbol: "",
        new_window: Text { ko: "", en: "" },
        in_menus: true,
        commands: &[],
        tools: Vec::new,
        session: None,
        attachment_text: None,
        migrations: &[],
        protocol: None,
        server_trust: None,
        server_commands: &[],
        external_commands: &[],
        event_recorded: None,
        stored_browsers: None,
    };

    /// The window's page: `label.html`.
    pub fn page(&self) -> String {
        format!("{}.html", self.label)
    }

    /// The page as a URL path: `/label.html`.
    pub fn page_path(&self) -> String {
        format!("/{}", self.page())
    }

    /// The label of the further window `n` (2 to [`Self::max_windows`]).
    pub fn window_label(&self, n: u32) -> String {
        format!("{}-{n}", self.label)
    }

    /// Whether `label` is one of the feature's windows: the first, or a further one — `label-2` to
    /// `label-<max_windows>` written as [`Self::window_label`] writes them, and nothing else that
    /// starts the same way. The capability file grants the feature's commands to `label` and
    /// `label-*`; this is what holds the second to the labels the app makes.
    pub fn is_window(&self, label: &str) -> bool {
        label == self.label
            || label
                .strip_prefix(self.label)
                .and_then(|rest| rest.strip_prefix('-'))
                .filter(|n| !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| (2..=self.max_windows).contains(&n))
    }
}

/// A made-up feature for the base's own tests: its window, commands, tools and schema step are
/// nobody's.
#[cfg(test)]
pub(crate) const TEST_FEATURE: AppFeature = AppFeature {
    label: "board",
    folder: None,
    subject_chat: None,
    name: Text { ko: "보드", en: "Board" },
    size: (800.0, 600.0),
    min_size: (400.0, 300.0),
    max_windows: 12,
    closes_after: Duration::from_secs(1),
    tab_reads_page_title: false,
    shortcut: "CmdOrCtrl+Shift+B",
    symbol: "square.grid.2x2",
    new_window: Text { ko: "새 보드 탭", en: "New Board Tab" },
    in_menus: true,
    commands: &["board_list", "board_add"],
    tools: Vec::new,
    session: None,
    attachment_text: None,
    migrations: &[Migration { version: 3, sql: "CREATE TABLE cards (origin TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY (origin, id));" }],
    protocol: Some(&crate::runtime::feature_protocol::test_feature::BOARD),
    server_trust: None,
    server_commands: &[],
    external_commands: &[],
    event_recorded: None,
    stored_browsers: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A further window is a window of the feature; nothing else that starts the same way is.
    #[test]
    fn the_features_windows_are_the_first_and_its_numbered_ones() {
        let f = TEST_FEATURE;
        for label in ["board", "board-2", "board-9", "board-10", "board-12"] {
            assert!(f.is_window(label), "{label}");
        }
        for label in [
            "board-1", "board-0", "board-13", "board-02", "board-", "board-x", "board-2x", "board-2-3", "board-+2", "board2",
            "Board", "board ", "agent-2", "settings-2", "",
        ] {
            assert!(!f.is_window(label), "{label:?}");
        }
        assert_eq!(f.window_label(2), "board-2");
        assert_eq!((f.page(), f.page_path()), ("board.html".to_string(), "/board.html".to_string()));
        let single = AppFeature { max_windows: 1, ..TEST_FEATURE };
        assert!(single.is_window("board") && !single.is_window("board-2"));
        // The number of digits follows `max_windows`.
        let many = AppFeature { max_windows: 150, ..TEST_FEATURE };
        assert!(many.is_window("board-99") && many.is_window("board-150"));
        assert!(!many.is_window("board-151") && !many.is_window("board-0150") && !many.is_window("board-99999999999"));
    }

    /// Why `label` cannot be the feature's window label, if it cannot: it must be a page name of
    /// lowercase letters and hyphens, and neither it nor any `label-N` may be a window, page or tray
    /// item of the base — the app's own windows, the `servers` module's (`main`, `server-*`, `ext-*`,
    /// `home`, `standalone`), or a tray id, which the tray tells apart from the feature's by value.
    fn label_problem(label: &str) -> Option<String> {
        if label.is_empty() || !label.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') || label.starts_with('-') || label.ends_with('-') {
            return Some(format!("{label:?} is not a page name"));
        }
        let tray = [
            crate::tray::ID_OPEN_WINDOW,
            crate::tray::ID_JOBS_RUNNING,
            crate::tray::ID_STOP_ALL,
            crate::tray::ID_UPDATE_CHECK,
            crate::tray::ID_SETTINGS,
            crate::tray::ID_AGENT,
            #[cfg(feature = "servers")]
            crate::tray::ID_SERVERS,
            crate::tray::ID_LOGS,
            crate::tray::ID_QUIT,
            crate::tray::ID_VERSION,
            crate::tray::ID_PROTECTED_STORE,
        ];
        let windows = [
            crate::SETTINGS_LABEL,
            crate::LOGS_LABEL,
            crate::runtime::confirm_window::LABEL,
            crate::shell::runner_guide::LABEL,
            "agent",
            "chat",
            // The `servers` module's windows, pages and tray item, in every build: a fork may turn it on.
            "main",
            "server",
            "servers",
            "ext",
            "home",
            "standalone",
        ];
        if let Some(taken) = tray.iter().chain(&windows).find(|taken| **taken == label) {
            return Some(format!("{label:?} is the base's {taken:?}"));
        }
        // `server-*` and `ext-*` are the module's window patterns, in its capability files.
        if ["server-", "ext-"].iter().any(|prefix| label.starts_with(prefix)) {
            return Some(format!("{label:?} falls in a window pattern of the base"));
        }
        None
    }

    /// What the build registered beyond the base's commands (`build.rs`, read off the invoke handler)
    /// is exactly the feature's command group. The gate holds every such command to the feature's
    /// page either way; this keeps the group the feature declares honest.
    #[test]
    fn the_features_commands_are_what_the_build_registered_beyond_the_base() {
        let mut registered: Vec<&str> = env!("ARI_FEATURE_COMMANDS").split(',').filter(|c| !c.is_empty()).collect();
        let mut declared = app().commands.to_vec();
        if cfg!(feature = "servers") {
            declared.extend(app().server_commands);
            declared.extend(app().external_commands);
        }
        registered.sort_unstable();
        declared.sort_unstable();
        assert_eq!(registered, declared);
        for command in declared {
            assert!(!crate::command_names::ALL.contains(&command), "{command} is the base's");
        }
        for command in app().server_commands {
            assert!(!app().commands.contains(command), "{command} is the feature page's too");
        }
    }

    /// Second security review L7: `AppFeature::external_commands` is exactly the command-name file's
    /// `EXTERNAL_COMMANDS` in a `servers` build (and nothing is granted to external windows without
    /// one), and none of them is a command of the feature's page or of the server windows.
    #[test]
    fn the_features_external_commands_are_the_ones_its_command_name_file_registers() {
        let mut registered: Vec<&str> =
            env!("ARI_FEATURE_EXTERNAL_COMMANDS").split(',').filter(|c| !c.is_empty()).collect();
        let mut declared = if cfg!(feature = "servers") { app().external_commands.to_vec() } else { Vec::new() };
        registered.sort_unstable();
        declared.sort_unstable();
        assert_eq!(registered, declared);
        for command in app().external_commands {
            assert!(
                !app().commands.contains(command) && !app().server_commands.contains(command),
                "{command} is another group's too"
            );
        }
    }

    /// The app's feature's schema steps fit the base's: numbered from 1, none taking a number the
    /// base or another step has.
    #[test]
    fn the_apps_feature_steps_fit_the_base() {
        let steps = crate::storage::db::steps(app().migrations).expect("the feature's steps");
        assert_eq!(steps.len(), crate::storage::db::BASE_MIGRATIONS.len() + app().migrations.len());
    }

    /// The app's feature's protocol, when it has one, names everything under its label and declares
    /// classes the core can hold it to.
    #[test]
    fn the_apps_feature_protocol_is_named_under_its_label() {
        for f in [app(), &TEST_FEATURE] {
            if let Some(protocol) = f.protocol {
                assert_eq!(crate::runtime::feature_protocol::validate(f.label, protocol), Ok(()), "{}", f.label);
            }
        }
    }

    /// The app's feature has a window label that is a page name and none of the base's.
    #[test]
    fn the_apps_feature_is_not_a_window_of_the_base() {
        let f = app();
        assert_eq!(label_problem(f.label), None);
        assert!(f.max_windows >= 1);
        for bad in [
            "", "Board", "board_2", "-board", "agent", "settings", "logs", "confirm", "guide", "chat", "main", "server",
            "servers", "ext", "home", "standalone", "quit", "version", "jobs-running", "stop-all", "update-check",
            "open-window", "protected-store", "server-x", "ext-board",
        ] {
            assert!(label_problem(bad).is_some(), "{bad:?}");
        }
        assert_eq!(label_problem(TEST_FEATURE.label), None);
    }
}
