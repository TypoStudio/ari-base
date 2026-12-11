//! IST-86-3. What a remote page can reach, asked of the ACL the app actually runs with.
//!
//! Server windows load web code from elsewhere, so this is the line between that code and the
//! runtime, the pairing and the credential store. These tests go through `RuntimeAuthority` — the
//! object Tauri consults on every IPC call — resolved from the real `tauri.conf.json` and capability
//! files, with the real runtime grant added on top. Only `generate_context!` is involved: no window
//! and no webview, so nothing here needs a GUI.
//!
//! At the crate root rather than in the base: the ACL the app runs with is the base's capability
//! files and the app's feature's (the memo sample's `capabilities/notes.json`) together, and so is
//! the command list. The gate's own mechanism is tested in the base with a made-up feature
//! (`shell::window_login`).

use tauri::ipc::{Origin, RuntimeAuthority};
use tauri::Url;

#[cfg(feature = "servers")]
use crate::shell::servers::server_capability;
use crate::command_names as names;
/// The app's feature's own group: the memo sample's screen commands.
use crate::notes::command_names::COMMANDS as NOTES;

/// Every command some build registers: the base's and the feature's.
fn all_commands() -> Vec<&'static str> {
    names::ALL.iter().chain(NOTES).copied().collect()
}

/// The commands this build registers: the base's for its modules, and the feature's.
fn this_build() -> Vec<&'static str> {
    let mut commands = names::this_build();
    commands.extend(NOTES);
    commands
}

const SERVER: &str = "https://issue.example.com";

/// Runs `test` against the app's ACL. The context owns the authority, so it has to outlive it. The
/// optional modules' capabilities go in first, as `setup` grants them. `grant` is the servers connected
/// to, each with the runtime grant `connect` gives it; a build without the `servers` module has no
/// way to connect to one, and so no such grant.
fn with_authority(_grant: &[&str], test: impl FnOnce(&RuntimeAuthority)) {
    let mut context = crate::tauri_context();
    let authority = context.runtime_authority_mut();
    for capability in crate::shell::module_capabilities() {
        authority.add_capability(capability).unwrap_or_else(|e| panic!("a module capability: {e}"));
    }
    #[cfg(feature = "servers")]
    for origin in _grant {
        let url = Url::parse(origin).unwrap();
        authority
            .add_capability(server_capability(&url).to_string())
            .unwrap_or_else(|e| panic!("granting {origin}: {e}"));
    }
    test(authority);
}

fn remote(url: &str) -> Origin {
    Origin::Remote {
        url: Url::parse(url).unwrap(),
    }
}

fn allowed(authority: &RuntimeAuthority, command: &str, window: &str, origin: &Origin) -> bool {
    authority
        .resolve_access(command, window, window, origin)
        .is_some()
}

/// Commands no remote page should reach through any plugin. `core:default`, which the old desktop
/// granted, would have opened most of these.
const REMOTE_NEVER: &[&str] = &[
    // Tray and menus: a page could rebuild the app's own menu or put an icon up.
    "plugin:tray|new",
    "plugin:tray|set_menu",
    "plugin:menu|new",
    "plugin:menu|set_as_app_menu",
    "plugin:menu|popup",
    // Reading image files by path; resolving the app's directories.
    "plugin:image|from_path",
    "plugin:path|resolve_directory",
    // Talking to the app's own windows.
    "plugin:event|emit",
    "plugin:event|emit_to",
    "plugin:window|close",
    "plugin:window|set_title",
    "plugin:window|get_all_windows",
    "plugin:webview|create_webview",
    "plugin:webview|get_all_webviews",
    // Plugins this app registers for its own screens.
    "plugin:dialog|open",
    "plugin:dialog|message",
    "plugin:notification|notify",
    "plugin:opener|open_path",
    "plugin:opener|reveal_item_in_dir",
    "plugin:updater|check",
    "plugin:updater|download_and_install",
    "plugin:autostart|enable",
    "plugin:deep-link|register",
    "plugin:window-state|save_window_state",
];

/// A page of the connected server gets its list, in the windows that show servers, and nothing else.
#[cfg(feature = "servers")]
#[test]
fn a_connected_servers_page_reaches_the_window_commands_and_nothing_else() {
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/acme/issues");
        for window in ["main", "server-1", "server-12"] {
            // `standalone_renew_login` is in the list only in a build with that module.
            for command in names::CONNECTED_SERVER.iter().filter(|c| this_build().contains(c)) {
                assert!(allowed(authority, command, window, &page), "{command} in {window}");
            }
            for command in &all_commands() {
                if !names::CONNECTED_SERVER.contains(command) {
                    assert!(!allowed(authority, command, window, &page), "{command} in {window}");
                }
            }
            for command in REMOTE_NEVER {
                assert!(!allowed(authority, command, window, &page), "{command} in {window}");
            }
            // Security review S-27: nothing this app emits is meant for a remote page.
            assert!(!allowed(authority, "plugin:event|listen", window, &page));
            assert!(!allowed(authority, "plugin:event|unlisten", window, &page));
            assert!(allowed(authority, "plugin:opener|open_url", window, &page));
        }
    });
}

/// Spelled out, because these are the ones that matter most: settings, pairing and credentials.
#[cfg(feature = "servers")]
#[test]
fn a_connected_servers_page_cannot_touch_settings_pairing_or_credentials() {
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/");
        for command in [
            "settings_get",
            "settings_set_autostart",
            "deployments_remove",
            "runners_authenticate",
            "confirm_answer",
            "logs_recent",
            // And the one that would let it grant another origin.
            "connect_server",
            "list_servers",
            "remove_server",
            "open_server_window",
        ] {
            assert!(!allowed(authority, command, "main", &page), "{command}");
            assert!(!allowed(authority, command, "server-1", &page), "{command}");
        }
    });
}

/// The grant is one origin. Another host, scheme or port gets nothing, even in the same window —
/// which is where a page lands when a link is followed in it.
#[cfg(feature = "servers")]
#[test]
fn the_grant_does_not_reach_any_other_origin() {
    with_authority(&[SERVER], |authority| {
        for url in [
            "https://evil.example.net/",
            "https://issue.example.com.evil.example.net/",
            "https://evil.example.net/issue.example.com/",
            "http://issue.example.com/",
            "https://issue.example.com:8443/",
            "https://sub.issue.example.com/",
        ] {
            let page = remote(url);
            for command in all_commands().iter().chain(REMOTE_NEVER) {
                assert!(!allowed(authority, command, "main", &page), "{command} from {url}");
            }
            assert!(!allowed(authority, "plugin:event|listen", "main", &page), "{url}");
            assert!(!allowed(authority, "plugin:opener|open_url", "main", &page), "{url}");
        }
    });
}

/// Before anything is connected, no remote page reaches anything at all in a server window.
#[test]
fn nothing_is_open_to_a_remote_page_before_a_connect() {
    with_authority(&[], |authority| {
        let page = remote("https://issue.example.com/");
        for command in all_commands().iter().chain(REMOTE_NEVER) {
            assert!(!allowed(authority, command, "main", &page), "{command}");
        }
        assert!(!allowed(authority, "plugin:event|listen", "main", &page));
    });
}

/// A third-party page in an external window is granted nothing (the site widget's one command went
/// in P1). A server's grant does not follow its pages there either: the window list is what separates
/// the two.
#[cfg(feature = "servers")]
#[test]
fn an_external_page_has_no_ipc() {
    with_authority(&[SERVER], |authority| {
        for url in ["https://admin.customer.example/orders", SERVER, "http://localhost:8080/orders"] {
            let page = remote(url);
            for command in &all_commands() {
                assert!(!allowed(authority, command, "ext-1", &page), "{command} from {url}");
            }
            for command in REMOTE_NEVER {
                assert!(!allowed(authority, command, "ext-1", &page), "{command} from {url}");
            }
            assert!(!allowed(authority, "plugin:event|listen", "ext-1", &page), "{url}");
        }
    });
}

/// IST-86-4. The app window's agent connection: a connected server's own windows, answered to the
/// committed document only, and never an external window — not even one showing that server.
#[cfg(feature = "servers")]
#[test]
fn the_agent_connection_is_a_server_windows_and_nothing_elses() {
    const AGENT: [&str; 3] = [
        "agent_window_status",
        "agent_window_attach",
        "agent_loopback_frame",
    ];
    for command in AGENT {
        assert!(names::CONNECTED_SERVER.contains(&command), "{command}");
        assert!(!names::PICKER.contains(&command), "{command}");
        assert!(!names::APP_WINDOWS.contains(&command), "{command}");
        assert!(crate::shell::window_login::GATED_COMMANDS.contains(&command), "{command}");
    }
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/acme");
        for command in AGENT {
            assert!(allowed(authority, command, "main", &page), "{command}");
            assert!(allowed(authority, command, "server-2", &page), "{command}");
            assert!(!allowed(authority, command, "ext-1", &page), "{command} in ext");
            assert!(!allowed(authority, command, "settings", &page), "{command} in settings");
            let third = remote("https://admin.customer.example/");
            assert!(!allowed(authority, command, "ext-1", &third), "{command} third party");
            assert!(!allowed(authority, command, "main", &third), "{command} third party in main");
        }
    });
}

/// The tray's own windows answer to local pages only, whatever has been connected.
#[test]
fn the_settings_windows_take_no_remote_page() {
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/");
        for window in ["settings", "confirm", "logs", "notes", "agent", "guide", "chat"] {
            for command in &all_commands() {
                assert!(!allowed(authority, command, window, &page), "{command} in {window}");
            }
        }
    });
}

/// Local pages get what they were written for, and a window's capabilities still bound them: a
/// remote page can send a server window to the bundled settings page, and that page must find itself
/// without the settings commands there.
#[test]
fn local_pages_are_bounded_by_their_window_too() {
    with_authority(&[SERVER], |authority| {
        let local = Origin::Local;
        for window in ["settings"] {
            for command in names::APP_WINDOWS {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for command in names::PICKER {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
        }
        #[cfg(feature = "servers")]
        for window in ["main", "server-1"] {
            for command in names::PICKER {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for command in names::APP_WINDOWS {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
        }
        for command in &all_commands() {
            assert!(!allowed(authority, command, "ext-1", &local), "{command} in ext-1");
        }
        // What a connected server gets stays with its pages: the picker has its own list.
        assert!(!allowed(authority, "disconnect_server", "main", &local));
        assert!(!allowed(authority, "plugin:event|listen", "main", &local));
    });
}

/// An unparseable grant panics inside Tauri, and the release profile aborts on panic — taking the
/// running agents with it. So every kind of address the picker accepts has to produce a valid one.
#[cfg(feature = "servers")]
#[test]
fn every_kind_of_origin_makes_a_valid_grant() {
    with_authority(
        &[
            "http://localhost:5173",
            "http://127.0.0.1:4000",
            "http://[::1]:5173",
            "https://issue.example.com:8443",
            "https://xn--9n2bp8q.example.com",
        ],
        |authority| {
            let page = remote("http://[::1]:5173/acme");
            assert!(allowed(authority, "set_window_title", "main", &page));
            let page = remote("http://localhost:5173/acme");
            assert!(allowed(authority, "set_window_title", "server-3", &page));
            assert!(!allowed(authority, "settings_get", "server-3", &page));
        },
    );
}

/// The grant covers exactly one host even when that host is written in characters a pattern reads as
/// syntax, and none of them can stop it compiling. Every printable ASCII character `normalize` lets
/// through a host is tried, because a host is the user's to type and a panic here is an abort.
#[cfg(feature = "servers")]
#[test]
fn no_host_the_picker_accepts_can_break_or_widen_a_grant() {
    for c in (0x21u8..0x7f).map(char::from) {
        let address = format!("https://a{c}b.example.com");
        let Ok(normalized) = crate::shell::servers::normalize(&address) else {
            continue;
        };
        let Ok(url) = Url::parse(&normalized) else {
            continue;
        };
        let mut context = crate::tauri_context();
        let authority = context.runtime_authority_mut();
        authority
            .add_capability(server_capability(&url).to_string())
            .unwrap_or_else(|e| panic!("granting {url}: {e}"));
        let page = remote(url.as_str());
        assert!(allowed(authority, "set_window_title", "main", &page), "{url} refused itself");
        let other = remote("https://axxb.example.com/");
        assert!(!allowed(authority, "set_window_title", "main", &other), "{url} reaches further");
        let other = remote("https://evil.example.net/");
        assert!(!allowed(authority, "set_window_title", "main", &other), "{url} reaches further");
    }
}

/// Each group is the permission list of one capability. Files and constants drift silently otherwise,
/// and in both directions a drift is a bug: a page refused what it needs, or given what it should not.
#[test]
fn the_capability_files_say_what_the_groups_say() {
    fn app_permissions(file: &str) -> Vec<String> {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        let mut list: Vec<String> = value["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .filter(|p| p.starts_with("allow-"))
            .map(str::to_string)
            .collect();
        list.sort();
        list
    }
    fn expected(group: &[&str]) -> Vec<String> {
        let mut list: Vec<String> = group.iter().map(|c| names::permission_of(c)).collect();
        list.sort();
        list
    }

    let confirm = include_str!("../capabilities/confirm.json");
    let logs = include_str!("../capabilities/logs.json");
    let default = include_str!("../capabilities/default.json");
    let app_nav = include_str!("../capabilities/app-nav.json");
    let notes = include_str!("../capabilities/notes.json");
    let agent = include_str!("../capabilities/agent.json");
    let guide = include_str!("../capabilities/guide.json");
    let chat = include_str!("../capabilities/chat.json");
    let ui_boot = include_str!("../capabilities/ui-boot.json");
    let agent_local = include_str!("../capabilities/agent-local.json");
    // The optional modules' files, read whether or not this build carries them: they are checked in.
    let opener = include_str!("../modules/servers/capabilities/bundled-opener.json");
    let picker = include_str!("../modules/servers/capabilities/shell-picker.json");
    let servers_agent_local = include_str!("../modules/servers/capabilities/agent-local.json");
    let servers_ui_boot = include_str!("../modules/servers/capabilities/ui-boot.json");
    let standalone = include_str!("../modules/standalone/capabilities/standalone.json");
    let standalone_entry = include_str!("../modules/standalone/capabilities/standalone-entry.json");
    let localmodel = include_str!("../modules/localmodel/capabilities/localmodel.json");
    let external_agents = include_str!("../capabilities/external-agents.json");
    assert_eq!(app_permissions(confirm), expected(names::CONFIRM));
    assert_eq!(app_permissions(logs), expected(names::LOGS));
    assert_eq!(app_permissions(ui_boot), expected(names::UI_BOOT));
    assert_eq!(app_permissions(servers_ui_boot), expected(names::UI_BOOT));
    assert_eq!(app_permissions(agent_local), expected(names::AGENT_LOCAL));
    assert_eq!(app_permissions(servers_agent_local), expected(names::AGENT_LOCAL));
    assert_eq!(app_permissions(default), expected(names::APP_WINDOWS));
    assert_eq!(app_permissions(app_nav), expected(names::APP_NAV));
    assert_eq!(app_permissions(standalone), expected(names::STANDALONE_PAGE));
    assert_eq!(app_permissions(picker), expected(names::PICKER));
    assert_eq!(app_permissions(standalone_entry), expected(names::STANDALONE_ENTRY));
    assert_eq!(app_permissions(localmodel), expected(names::LOCALMODEL_COMMANDS));
    assert_eq!(app_permissions(external_agents), expected(names::EXTERNAL_AGENTS));
    // The notes, agent and guide windows' files are the union of their page's groups (contract.md).
    // The memo window's: its own commands, the way to the chat window, the agent connection and boot — no app navigation.
    let page_groups = [names::APP_NAV, names::AGENT_LOCAL, names::UI_BOOT, names::SUBJECT_CHAT].concat();
    assert_eq!(app_permissions(notes), expected(&[NOTES, names::CHAT_NAV, names::AGENT_LOCAL, names::UI_BOOT, names::SUBJECT_CHAT].concat()));
    // The chat window's: the agent connection, its own window's height, and boot — no navigation, no notes.
    assert_eq!(app_permissions(chat), expected(&[names::AGENT_LOCAL, names::CHAT_WINDOW, names::UI_BOOT, names::SUBJECT_CHAT].concat()));
    assert_eq!(app_permissions(agent), expected(&page_groups));
    // The runner guide's: its own, the built-in model's card, opening the settings window and boot —
    // not the agent connection.
    assert_eq!(app_permissions(guide), expected(&[names::RUNNER_GUIDE, names::LOCALMODEL_GUIDE, names::APP_NAV, names::UI_BOOT].concat()));
    assert!(names::LOCALMODEL_GUIDE.iter().all(|c| names::LOCALMODEL_COMMANDS.contains(c)), "a part of the built-in model's commands");

    #[cfg(feature = "servers")]
    {
        let runtime = server_capability(&Url::parse(SERVER).unwrap());
        let granted: Vec<String> = runtime["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .filter(|p| p.starts_with("allow-"))
            .map(str::to_string)
            .collect();
        let mut sorted = granted.clone();
        sorted.sort();
        let this_build: Vec<&str> =
            names::CONNECTED_SERVER.iter().copied().filter(|c| this_build().contains(c)).collect();
        assert_eq!(sorted, expected(&this_build));
        // The remote one stays remote.
        assert_eq!(runtime["local"], false);
        // And no group permission crept into what a remote page gets.
        for permission in runtime["permissions"].as_array().unwrap() {
            let id = permission
                .as_str()
                .or_else(|| permission["identifier"].as_str())
                .unwrap();
            assert!(!id.ends_with(":default"), "{id}");
        }
    }

    for (file, windows) in [
        (default, vec!["settings"]),
        (app_nav, vec!["settings"]),
        (notes, vec!["notes", "notes-*"]),
        (agent, vec!["agent"]),
        (guide, vec!["guide"]),
        (chat, vec!["chat", "chat-*"]),
        (confirm, vec!["confirm"]),
        (logs, vec!["logs"]),
        (opener, vec!["main", "server-*"]),
        (picker, vec!["main", "server-*"]),
        (standalone, vec!["main", "server-*"]),
        (standalone_entry, vec!["main", "server-*"]),
        (ui_boot, vec!["settings", "confirm", "logs"]),
        (servers_ui_boot, vec!["main", "server-*"]),
        (agent_local, vec!["settings"]),
        (servers_agent_local, vec!["main", "server-*"]),
    ] {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        let listed: Vec<&str> = value["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap())
            .collect();
        assert_eq!(listed, windows);
    }
    // The local files stay local. A `remote` key is the one edit that would put the runtime within
    // reach of the web.
    for file in [
        default, app_nav, notes, agent, guide, chat, picker, standalone, standalone_entry, ui_boot, servers_ui_boot,
        agent_local, servers_agent_local, confirm, logs, opener,
    ] {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        assert!(value.get("remote").is_none());
    }
    // The modules' files are granted by `setup`, never listed for tauri-build: an identifier of
    // theirs in `tauri.conf.json` would be a capability the build could not resolve without them.
    let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let listed = conf["app"]["security"]["capabilities"].as_array().unwrap();
    for file in [opener, picker, servers_agent_local, servers_ui_boot, standalone, standalone_entry] {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        assert!(!listed.contains(&value["identifier"]), "{}", value["identifier"]);
    }
}

/// The caller's own origin passes the ACL by itself, so a connected server framed in another one's
/// window would be answered for that window. These go through the entries Tauri actually resolves
/// for each caller: only the committed document's own origin gets past the token gate.
#[cfg(feature = "servers")]
#[test]
fn only_the_committed_documents_origin_passes_the_token_gate() {
    use crate::shell::window_login::caller_is_on_committed_origin as passes;
    const OTHER: &str = "https://other.example.com";
    with_authority(&[SERVER, OTHER], |authority| {
        let on_server = Url::parse("https://issue.example.com/acme/issues").unwrap();
        let on_other = Url::parse("https://other.example.com/").unwrap();
        // `standalone_renew_login` is gated too, and exists only with its module.
        for command in crate::shell::window_login::GATED_COMMANDS.into_iter().filter(|c| this_build().contains(c)) {
            let resolved = |caller: &str| {
                authority
                    .resolve_access(command, "main", "main", &remote(caller))
                    .unwrap_or_else(|| panic!("{command} from {caller} is granted"))
            };
            let from_server = resolved("https://issue.example.com/acme");
            let from_other = resolved("https://other.example.com/widget");
            assert!(passes(&from_server, Some(&on_server)), "{command}: its own document");
            assert!(passes(&from_other, Some(&on_other)), "{command}: its own document");
            // Framed, or the old document while the window has moved on: both pass the ACL.
            assert!(!passes(&from_other, Some(&on_server)), "{command}: a frame of another server");
            assert!(!passes(&from_server, Some(&on_other)), "{command}: the document before");
            // Nothing committed, or the picker.
            assert!(!passes(&from_server, None), "{command}: no server document");
        }
    });
}

/// Turning the ACL on makes a command the settings screens call but are not granted fail at runtime,
/// with nothing to say why. `app/src/base/platform/tauri.ts` names the calls in the shared typed adapter.
#[test]
fn the_settings_screens_call_exactly_what_they_are_granted() {
    let called = crate::shell::page_tests::calls_between("getCapabilities:", "getAgentSettings:");
    let mut granted: Vec<&str> = names::APP_WINDOWS.to_vec();
    granted.sort();
    assert_eq!(called, granted);
}

/// A remote page that could call this could clear the mark that gets a broken screen bundle skipped.
/// `main` and `server-*` show servers as well as the picker, so the origin is what has to refuse it.
#[test]
fn only_the_apps_own_pages_may_report_boot() {
    const COMMAND: &str = "ui_booted";
    assert_eq!(names::UI_BOOT, [COMMAND]);
    for group in [names::APP_WINDOWS, names::APP_NAV, names::PICKER, names::STANDALONE_PAGE, names::CONNECTED_SERVER] {
        assert!(!group.contains(&COMMAND));
    }
    with_authority(&[SERVER], |authority| {
        for window in ["settings", "confirm", "logs", "notes", "agent", "guide"] {
            assert!(allowed(authority, COMMAND, window, &Origin::Local), "{window}");
        }
        #[cfg(feature = "servers")]
        for window in ["main", "server-1"] {
            assert!(allowed(authority, COMMAND, window, &Origin::Local), "{window}");
        }
        assert!(!allowed(authority, COMMAND, "ext-1", &Origin::Local));
        for url in ["https://issue.example.com/acme", "https://evil.example.net/"] {
            for window in ["settings", "confirm", "logs", "notes", "agent", "guide", "chat", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, COMMAND, window, &remote(url)), "{url} in {window}");
            }
        }
    });
}

/// The sample's page loads its one entry, `app/src/notes/main.tsx`, and nothing inline — the rule
/// the base holds its own pages to (`shell::page_tests`).
#[test]
fn the_samples_page_has_no_inline_script() {
    // The page sits beside its entry, in the sample's folder.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/notes");
    let html = std::fs::read_to_string(root.join(crate::feature::app().page())).unwrap();
    assert_eq!(html.matches("<script").count(), 1);
    assert!(html.contains("<script type=\"module\" src=\"/src/notes/main.tsx\">"));
    for forbidden in ["<style", "style=", "onload=", "onclick="] {
        assert!(!html.contains(forbidden), "{forbidden}");
    }
}

/// Every production entry uses the same commit/error guard, behavior-tested with production React.
#[test]
fn the_react_pages_report_boot_only_through_the_guarded_mount() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
    for page in crate::ui_update::pages() {
        let name = page.trim_start_matches('/').trim_end_matches(".html");
        // The sample's entry is `app/src/notes/main.tsx`, which passes the base's mount its options;
        // every other page's is `app/src/base/<page>.tsx`.
        let (file, call) = if name == "notes" {
            ("notes/main.tsx".to_string(), "mount('notes'".to_string())
        } else {
            (format!("base/{name}.tsx"), format!("mount('{name}')"))
        };
        let entry = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(entry.contains(&call), "{page}");
        assert!(!entry.contains("ui_booted") && !entry.contains("createRoot"), "{page}");
    }
    let mount = include_str!("../../src/base/mount.tsx");
    assert!(mount.contains("mountAndReportBoot("));
    let boot = include_str!("../../src/base/boot.tsx");
    assert!(boot.contains("onUncaughtError") && boot.contains("onCaughtError"));
    assert!(boot.contains("if (!failed)"));
}

/// `tauri-plugin-dialog` replaces these two with async versions, and `window.confirm` then answers
/// with a Promise, which is truthy, for a command the plugin does not even register. So every
/// "are you sure" written with them proceeds without asking.
#[test]
fn no_screen_relies_on_the_browser_dialogs() {
    for (file, source) in [
        ("App", include_str!("../../src/base/App.tsx")),
        ("Home", include_str!("../../src/base/screens/Home.tsx")),
        ("Agent", include_str!("../../src/base/screens/Agent.tsx")),
        ("Settings", include_str!("../../src/base/screens/Settings.tsx")),
        ("Confirm", include_str!("../../src/base/screens/Confirm.tsx")),
        ("Logs", include_str!("../../src/base/screens/Logs.tsx")),
        ("Standalone", include_str!("../../src/base/screens/Standalone.tsx")),
        ("mount", include_str!("../../src/base/mount.tsx")),
        ("boot", include_str!("../../src/base/boot.tsx")),
    ] {
        for call in ["window.confirm(", "window.alert(", "window.prompt("] {
            assert!(!source.contains(call), "{file} uses {call}");
        }
    }
}

/// Where updates come from is the settings window's to say. A page that could set it could point
/// the app at its own server (the bundled key would still refuse the build, but it would decide what
/// the user is told).
#[test]
fn only_the_settings_window_may_set_the_update_address() {
    const COMMAND: &str = "settings_set_update_address";
    assert!(names::APP_WINDOWS.contains(&COMMAND));
    for group in [names::STANDALONE_PAGE, names::PICKER, names::CONNECTED_SERVER] {
        assert!(!group.contains(&COMMAND));
    }
    with_authority(&[SERVER], |authority| {
        let (local, page) = (Origin::Local, remote("https://issue.example.com/"));
        assert!(allowed(authority, COMMAND, "settings", &local));
        for window in ["main", "server-1", "ext-1", "notes", "agent"] {
            assert!(!allowed(authority, COMMAND, window, &local), "{window}");
        }
        for window in ["settings", "main", "server-1", "ext-1", "notes", "agent"] {
            assert!(!allowed(authority, COMMAND, window, &page), "remote in {window}");
        }
    });
}

/// The 단독버전 commands install and run a program on this computer. Only that page holds them, in
/// the windows it shares with home. Settings no longer has the old standalone card, and remote
/// pages in those same windows hold none of these commands.
#[cfg(feature = "standalone")]
#[test]
fn only_the_standalone_page_holds_the_standalone_commands() {
    assert!(names::STANDALONE_ENTRY.contains(&"open_standalone_page"));
    for group in [names::APP_WINDOWS, names::CONNECTED_SERVER, names::STANDALONE_PAGE, names::PICKER] {
        assert!(!group.contains(&"open_standalone_page"));
    }
    for command in names::STANDALONE_PAGE {
        for group in [names::APP_WINDOWS, names::PICKER, names::STANDALONE_ENTRY, names::CONNECTED_SERVER] {
            assert!(!group.contains(command), "{command}");
        }
    }
    with_authority(&[SERVER], |authority| {
        let (local, page) = (Origin::Local, remote("https://issue.example.com/"));
        for command in names::STANDALONE_PAGE {
            for window in ["main", "server-1"] {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for window in ["settings", "confirm", "logs", "ext-1"] {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
            for window in ["settings", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &page), "{command} remote in {window}");
                for url in ["https://evil.example.net/", "http://127.0.0.1:20000/", "http://tauri.localhost.evil.example/"] {
                    assert!(!allowed(authority, command, window, &remote(url)), "{command} from {url} in {window}");
                }
            }
        }
        assert!(!allowed(authority, "standalone_card_state", "main", &local));
        assert!(!allowed(authority, "standalone_card_state", "main", &page), "a server's page");
        assert!(!allowed(authority, "standalone_card_state", "server-1", &page), "a server's page");
        assert!(allowed(authority, "open_standalone_page", "main", &local));
        assert!(!allowed(authority, "open_standalone_page", "main", &page), "a server's page");
        assert!(!allowed(authority, "open_standalone_page", "server-1", &page), "a server's page");
    });
}

/// The gate behind the ACL. The ACL goes by the sending frame, so a bundled page framed in something
/// else would pass as local; only a window whose own committed document is a bundled page opens it.
/// Commits go through `record_commit` as `on_page_load` calls it.
#[test]
fn only_a_committed_bundled_page_opens_the_standalone_commands() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{forget_window, record_commit, on_bundled_page};
    let label = "t-standalone-gate";
    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    assert!(!on_bundled_page(label), "nothing committed yet");
    // The 단독버전 page where this build has one, else another of the app's own pages: the gate is
    // the same for every bundled page, and a page this build does not carry is not one.
    let page = if cfg!(feature = "standalone") { "standalone.html" } else { "notes.html" };
    let at = |prefix: &str| format!("{prefix}{page}");

    for url in [at("tauri://localhost/"), "tauri://localhost/settings.html".to_string()] {
        commit("https://issue.example.com/");
        assert!(!on_bundled_page(label), "a server is the document");
        commit(&url);
        assert!(on_bundled_page(label), "{url}");
    }
    // WebView2 serves the bundle from `http://tauri.localhost`; anywhere else that is a network host
    // (P2 verify T-1).
    for url in [at("http://tauri.localhost/"), "http://tauri.localhost/settings.html".to_string()] {
        commit("https://issue.example.com/");
        commit(&url);
        assert_eq!(on_bundled_page(label), cfg!(windows), "{url}");
    }

    for url in [
        "blob:https://issue.example.com/1f6c0c5e-uuid".to_string(),
        "blob:http://tauri.localhost/1f6c0c5e-uuid".to_string(),
        "about:blank".to_string(),
        "about:srcdoc".to_string(),
        "data:text/html,x".to_string(),
        "file:///etc/passwd".to_string(),
        at("https://tauri.localhost/"),
        at("http://tauri.localhost:8080/"),
        at("http://tauri.localhost.evil.example/"),
        at("tauri://evil/"),
        at("https://issue.example.com/"),
    ] {
        commit(&at("tauri://localhost/"));
        assert!(on_bundled_page(label));
        commit(&url);
        assert!(!on_bundled_page(label), "{url}");
    }
    assert_eq!(cfg!(debug_assertions), {
        commit(&at("http://localhost:1420/"));
        on_bundled_page(label)
    }, "only `yarn dev` trusts the dev server");

    // Windows opens a server window through about:blank carrying its login, which has to survive.
    #[cfg(feature = "servers")]
    {
        use crate::shell::window_login::{set_window_token, window_token_record, TokenRecord};
        let record = TokenRecord { token: "t".into(), origin: "https://issue.example.com".into() };
        set_window_token(label, record.clone());
        commit("about:blank");
        assert_eq!(window_token_record(label), Some(record));
    }
    commit("about:blank");
    assert!(!on_bundled_page(label));

    commit(&at("tauri://localhost/"));
    forget_window(label);
    assert!(!on_bundled_page(label), "labels are handed out again");
}

/// Settings still records commits for T1, but its old standalone card has gone. The standalone
/// commands and the home entry command are now refused there even on a bundled document.
#[test]
fn the_settings_window_notes_its_commits_but_has_no_standalone_grant() {
    use crate::shell::tracks_commits;
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{record_commit, on_bundled_page};
    let label = crate::SETTINGS_LABEL;
    assert_eq!(label, "settings");
    assert!(tracks_commits(label), "on_page_load tells window_login about the settings window");
    assert!(tracks_commits("notes"), "and the memo window, whose commands answer only its own page");
    assert!(tracks_commits("agent"), "and the agent window, which takes the agent");
    assert!(tracks_commits("guide"), "and the runner guide, whose commands answer only its own page");
    assert!(tracks_commits("chat"), "and the chat window, which takes the agent");
    assert_eq!(tracks_commits("main") && tracks_commits("server-3") && tracks_commits("ext-1"), cfg!(feature = "servers"));
    assert!(!tracks_commits("confirm") && !tracks_commits("logs"));

    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    for page in ["tauri://localhost/notes.html", "tauri://localhost/settings.html"] {
        commit("about:blank");
        assert!(!on_bundled_page(label), "{page}: nothing bundled yet");
        commit(page);
        assert!(on_bundled_page(label), "{page}");
    }
    commit("about:blank");
    commit("http://tauri.localhost/notes.html");
    assert_eq!(on_bundled_page(label), cfg!(windows), "WebView2's bundle origin, and only there");
    for url in ["https://issue.example.com/", "blob:http://tauri.localhost/1f6c0c5e-uuid", "about:blank", "http://tauri.localhost:8080/notes.html"] {
        commit("tauri://localhost/notes.html");
        commit(url);
        assert!(!on_bundled_page(label), "{url}");
    }
    commit("tauri://localhost/notes.html");

    with_authority(&[SERVER], |authority| {
        for command in ["standalone_card_state", "open_standalone_page"] {
            assert!(!allowed(authority, command, "settings", &Origin::Local), "{command}");
        }
        for command in names::STANDALONE_PAGE {
            assert!(!allowed(authority, command, "settings", &Origin::Local), "{command}");
            assert!(!allowed(authority, command, "settings", &remote("tauri://localhost/notes.html")), "{command}");
        }
    });
}

/// The standalone slice of the typed React adapter must exactly match its native grant.
#[test]
fn the_standalone_page_calls_exactly_what_it_is_granted() {
    // The built-in model's calls sit in the same stretch of the adapter; they are the settings page's.
    let called: Vec<&str> = crate::shell::page_tests::calls_between("standaloneStatus:", "openLink:")
        .into_iter()
        .filter(|c| !names::LOCALMODEL_COMMANDS.contains(c))
        .collect();
    let mut granted: Vec<&str> = names::STANDALONE_PAGE.to_vec();
    granted.sort();
    assert_eq!(called, granted);
}

/// Every command belongs to a group, and only a remote-safe group overlaps with the picker.
#[test]
fn the_groups_cover_every_command() {
    let in_a_group = |c: &&str| {
        names::APP_WINDOWS.contains(c)
            || names::CONFIRM.contains(c)
            || names::LOGS.contains(c)
            || names::UNEXPOSED.contains(c)
            || names::STANDALONE_PAGE.contains(c)
            || names::PICKER.contains(c)
            || names::STANDALONE_ENTRY.contains(c)
            || names::UI_BOOT.contains(c)
            || names::APP_NAV.contains(c)
            || NOTES.contains(c)
            || names::CHAT_NAV.contains(c)
            || names::SUBJECT_CHAT.contains(c)
            || names::CHAT_WINDOW.contains(c)
            || names::RUNNER_GUIDE.contains(c)
            || names::CONNECTED_SERVER.contains(c)
            || names::AGENT_LOCAL.contains(c)
            || names::LOCALMODEL_COMMANDS.contains(c)
            || names::EXTERNAL_AGENTS.contains(c)
    };
    for command in &all_commands() {
        assert!(in_a_group(command), "{command} is registered but belongs to nobody");
    }
    for group in [
        names::APP_WINDOWS,
        names::CONFIRM,
        names::LOGS,
        names::UNEXPOSED,
        names::STANDALONE_PAGE,
        names::PICKER,
        names::STANDALONE_ENTRY,
        names::UI_BOOT,
        names::APP_NAV,
        NOTES,
        names::CHAT_NAV,
        names::CHAT_WINDOW,
        names::SUBJECT_CHAT,
        names::RUNNER_GUIDE,
        names::CONNECTED_SERVER,
        names::AGENT_LOCAL,
        names::LOCALMODEL_COMMANDS,
        names::EXTERNAL_AGENTS,
    ] {
        for command in group {
            assert!(all_commands().contains(command), "{command} is listed but not registered");
        }
    }
    // The one named overlap: the agent commands of T1 are T2's, and gated and bound to the document
    // in both (`window_login::passes_gate`).
    for command in names::AGENT_LOCAL {
        assert!(names::CONNECTED_SERVER.contains(command), "{command}");
        assert!(crate::shell::window_login::GATED_COMMANDS.contains(command), "{command}");
        assert!(crate::shell::window_login::DOCUMENT_BOUND_COMMANDS.contains(command), "{command}");
        for group in [names::APP_WINDOWS, names::STANDALONE_PAGE, names::PICKER, names::UI_BOOT] {
            assert!(!group.contains(command), "{command}");
        }
    }
    for command in names::APP_WINDOWS {
        assert!(!names::CONNECTED_SERVER.contains(command), "{command}");
        assert!(!names::PICKER.contains(command), "{command}");
    }
    // The address book never goes remote: `connect_server` is what hands out IPC.
    for command in [
        "connect_server",
        "list_servers",
        "remove_server",
        "probe_server",
        "open_server_window",
        "content_filter_error",
        "server_to_prefill",
    ] {
        assert!(!names::CONNECTED_SERVER.contains(&command), "{command}");
    }
}

/// T1 (security review §4.2, S-10). The agent commands reach a local caller in the windows that take
/// the agent, and the gate behind the ACL lets one through only while that window's committed
/// document is a bundled page: a local frame under a server's document, a server's frame inside a
/// bundled page, and every other gated command from a local caller are refused. Commits go through
/// `record_commit` as `on_page_load` calls it; the ACL entries are the ones Tauri resolves.
#[cfg(feature = "servers")]
#[test]
fn a_bundled_page_reaches_the_agent_commands_only_as_the_committed_local_document() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{caller_is_local, forget_window, record_commit, passes_gate, GATED_COMMANDS};
    let label = "server-t1-gate";
    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    with_authority(&[SERVER], |authority| {
        let resolve = |command: &str, window: &str, origin: &Origin| {
            authority
                .resolve_access(command, window, window, origin)
                .unwrap_or_else(|| panic!("{command} in {window} is granted"))
        };
        for command in names::AGENT_LOCAL {
            for window in ["main", "server-1", "settings"] {
                assert!(caller_is_local(&resolve(command, window, &Origin::Local)), "{command} in {window}");
            }
            for window in ["confirm", "logs", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            let from_server = resolve(command, "main", &remote("https://issue.example.com/acme"));
            assert!(!caller_is_local(&from_server), "{command}: a server's page is not local");
            assert!(!caller_is_local(&[]), "nothing resolved is nobody");
        }

        let local = resolve("agent_window_attach", "main", &Origin::Local);
        let from_server = resolve("agent_window_attach", "main", &remote("https://issue.example.com/acme"));

        commit("tauri://localhost/home.html");
        for command in names::AGENT_LOCAL {
            assert!(passes_gate(command, label, &local), "{command}: the bundled page itself");
            assert!(!passes_gate(command, label, &from_server), "{command}: a server's frame in it");
            assert!(!passes_gate(command, label, &[]), "{command}: nothing resolved");
        }
        // The 단독버전 commands too: only a local caller on the bundled page (P2 verify T-1).
        #[cfg(feature = "standalone")]
        for command in names::STANDALONE_PAGE {
            let standalone_local = resolve(command, "main", &Origin::Local);
            assert!(passes_gate(command, label, &standalone_local), "{command}: the bundled page itself");
            assert!(!passes_gate(command, label, &from_server), "{command}: a server's frame in it");
            assert!(!passes_gate(command, label, &[]), "{command}: nothing resolved");
        }
        for command in GATED_COMMANDS {
            if !names::AGENT_LOCAL.contains(&command) {
                assert!(!passes_gate(command, label, &local), "{command}: not an agent command");
            }
        }

        commit("https://issue.example.com/acme");
        for command in names::AGENT_LOCAL {
            assert!(!passes_gate(command, label, &local), "{command}: a local frame under a server");
            assert!(passes_gate(command, label, &from_server), "{command}: the server's own page");
        }

        for url in ["about:blank", "blob:http://tauri.localhost/1f6c0c5e-uuid", "http://tauri.localhost:8080/home.html"] {
            commit("tauri://localhost/home.html");
            commit(url);
            for command in names::AGENT_LOCAL {
                assert!(!passes_gate(command, label, &local), "{command} on {url}");
            }
        }
        commit("tauri://localhost/home.html");
        forget_window(label);
        for command in names::AGENT_LOCAL {
            assert!(!passes_gate(command, label, &local), "{command}: the window is gone");
        }
    });
}

/// Confirmation is a separate capability, never settings, logs, opener, events or window control.
#[test]
fn confirm_and_logs_hold_only_their_own_commands_and_boot() {
    with_authority(&[SERVER], |authority| {
        for (window, group) in [("confirm", names::CONFIRM), ("logs", names::LOGS)] {
            for command in &all_commands() {
                assert_eq!(allowed(authority, command, window, &Origin::Local),
                    group.contains(command) || names::UI_BOOT.contains(command), "{window}: {command}");
                assert!(!allowed(authority, command, window, &remote(SERVER)), "{window}: {command}");
            }
            for command in REMOTE_NEVER.iter().copied().chain([
                "plugin:event|listen", "plugin:event|unlisten", "plugin:window|destroy", "plugin:opener|open_url",
            ]) {
                assert!(!allowed(authority, command, window, &Origin::Local), "{window}: {command}");
            }
        }
        for window in ["main", "server-1", "settings", "confirm", "logs", "notes", "agent", "guide", "chat", "ext-1"] {
            for command in names::UNEXPOSED {
                assert!(!allowed(authority, command, window, &Origin::Local), "{window}: {command}");
                assert!(!allowed(authority, command, window, &remote(SERVER)), "{window}: {command}");
            }
        }
    });
    for (start, end, group) in [
        ("confirmPending:", "standaloneStatus:", names::CONFIRM),
        ("logsRecent:", "copyText:", names::LOGS),
    ] {
        let mut expected = group.to_vec(); expected.sort();
        assert_eq!(crate::shell::page_tests::calls_between(start, end), expected);
    }
}

#[test]
fn bundled_recognition_accepts_only_exact_production_pages() {
    use crate::shell::pages::is_bundled_page;
    for page in crate::ui_update::pages() {
        let base = format!("tauri://localhost{page}");
        assert!(is_bundled_page(&Url::parse(&base).unwrap()));
        for bad in [format!("{base}?origin=evil"), format!("{base}#agent"),
            format!("tauri://user@localhost{page}"), format!("tauri://localhost:1420{page}"),
            format!("tauri://localhost/nested{page}"), format!("http://localhost:1421{page}"),
            format!("https://localhost:1420{page}")] {
            assert!(!is_bundled_page(&Url::parse(&bad).unwrap()), "{bad}");
        }
    }
    for path in ["/", "/index.html", "/picker.html", "/astryx-check.html", "/gallery/index.html", "/assets/x.js", "/unknown.html"] {
        assert!(!is_bundled_page(&Url::parse(&format!("tauri://localhost{path}")).unwrap()), "{path}");
    }
}

#[test]
fn every_react_ipc_name_is_registered_or_an_explicit_disabled_proposal() {
    let source = crate::shell::page_tests::ADAPTER;
    // The sample's own calls are in its own adapter, beside its screen.
    let sample = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/notes/tauri.ts"))
        .expect("app/src/notes/tauri.ts");
    let mut called = crate::shell::page_tests::invoked_commands(source);
    called.extend(crate::shell::page_tests::invoked_commands(&sample));
    called.sort();
    called.dedup();
    let mut expected: Vec<_> = [names::PICKER, names::STANDALONE_ENTRY, names::APP_WINDOWS, names::APP_NAV, names::CONFIRM,
        names::LOGS, names::STANDALONE_PAGE, names::UI_BOOT, NOTES, names::CHAT_NAV, names::CHAT_WINDOW, names::SUBJECT_CHAT, names::RUNNER_GUIDE,
        names::LOCALMODEL_COMMANDS, names::EXTERNAL_AGENTS].into_iter().flatten().copied().collect();
    expected.push("plugin:opener|open_url");
    expected.sort();
    assert_eq!(called, expected, "no unknown invoke and no unneeded native grant");
    for command in ["settings_reset_storage"] {
        assert!(!called.contains(&command), "provisional {command} must never invoke");
        assert!(source.contains(&format!("unavailableCommand('{command}')")), "{command} must fail closed explicitly");
    }
    let shared = include_str!("../../../packages/agent-client/src/relay/appWindow.ts");
    // The window's agent connection, and a T3 server window's two ways to connect its account
    // (server-window commands, `CONNECTED_SERVER`, registered only with the `servers` module).
    let t3 = ["agent_window_enroll", "agent_window_retry"];
    assert_eq!(shared.matches("invoke<").count(), names::AGENT_LOCAL.len() + t3.len());
    for command in names::AGENT_LOCAL.iter().chain(&t3) {
        assert!(shared.contains(&format!("('{command}'")), "shared window transport: {command}");
    }
    for command in t3 {
        assert!(names::CONNECTED_SERVER.contains(&command) && names::SERVERS_COMMANDS.contains(&command), "{command}");
    }
}

/// Login progress may be received only by the local settings window; pages cannot forge events.
#[test]
fn account_progress_listeners_are_only_granted_to_local_settings() {
    with_authority(&[SERVER], |authority| {
        for window in ["settings", "main", "server-1", "confirm", "logs", "notes", "agent", "guide", "chat", "standalone", "ext-1"] {
            for command in ["plugin:event|listen", "plugin:event|unlisten"] {
                assert_eq!(allowed(authority, command, window, &Origin::Local), window == "settings", "{window}: {command}");
                assert!(!allowed(authority, command, window, &remote(SERVER)), "{window}: {command}");
            }
            for command in ["plugin:event|emit", "plugin:event|emit_to"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{window}: {command}");
            }
        }
    });
}

/// A module that is off has no handler and no permission: every one of its commands is absent from
/// what this build registers, and resolves to nothing for every window and for a local page, a
/// server's page and the bundle's own origin alike — with every server grant there is in place.
#[test]
fn an_absent_modules_commands_are_neither_registered_nor_granted() {
    let mut off: Vec<&str> = Vec::new();
    if !cfg!(feature = "servers") {
        off.extend(names::SERVERS_COMMANDS);
    }
    if !cfg!(feature = "standalone") {
        off.extend(names::STANDALONE_COMMANDS);
    }
    let built = this_build();
    for command in &off {
        assert!(!built.contains(command), "{command} is registered");
    }
    with_authority(&[SERVER, "http://127.0.0.1:20000"], |authority| {
        let origins = [
            ("local", Origin::Local),
            ("a server", remote(SERVER)),
            ("a loopback server", remote("http://127.0.0.1:20000/")),
            ("the bundle's origin", remote("tauri://localhost/")),
        ];
        let windows = ["main", "server-1", "settings", "notes", "agent", "guide", "chat", "logs", "confirm", "ext-1", "standalone", "t-x"];
        for command in &off {
            for window in windows {
                for (from, origin) in &origins {
                    assert!(!allowed(authority, command, window, origin), "{command} in {window} from {from}");
                }
            }
        }
    });
}

/// Each of the app's own windows, on a local page, reaches exactly what its page is given
/// (contract.md) among every command this build registers — nothing more, nothing less — and a
/// remote page in it reaches nothing. The plugin side too: the system browser for the agent,
/// settings and chat pages, events for settings alone, and none of the commands no page should hold.
#[test]
fn each_app_window_reaches_exactly_its_pages_commands() {
    let page = [names::APP_NAV, names::AGENT_LOCAL, names::UI_BOOT, names::SUBJECT_CHAT].concat();
    let cases: [(&str, Vec<&str>); 7] = [
        ("notes", [NOTES, names::CHAT_NAV, names::AGENT_LOCAL, names::UI_BOOT, names::SUBJECT_CHAT].concat()),
        ("agent", page),
        ("chat", [names::AGENT_LOCAL, names::CHAT_WINDOW, names::UI_BOOT, names::SUBJECT_CHAT].concat()),
        ("guide", [names::RUNNER_GUIDE, names::LOCALMODEL_GUIDE, names::APP_NAV, names::UI_BOOT].concat()),
        // The built-in model's commands too, in a build that registers them.
        ("settings", [names::APP_WINDOWS, names::AGENT_LOCAL, names::APP_NAV, names::UI_BOOT, names::LOCALMODEL_COMMANDS, names::EXTERNAL_AGENTS].concat()),
        ("logs", [names::LOGS, names::UI_BOOT].concat()),
        ("confirm", [names::CONFIRM, names::UI_BOOT].concat()),
    ];
    with_authority(&[SERVER], |authority| {
        for (window, granted) in &cases {
            for command in this_build() {
                assert_eq!(
                    allowed(authority, command, window, &Origin::Local),
                    granted.contains(&command),
                    "{window}: {command}"
                );
                for url in [SERVER, "https://evil.example.net/", "http://127.0.0.1:20000/"] {
                    assert!(!allowed(authority, command, window, &remote(url)), "{window}: {command} from {url}");
                }
            }
            assert_eq!(
                allowed(authority, "plugin:opener|open_url", window, &Origin::Local),
                matches!(*window, "agent" | "settings" | "chat"),
                "{window}: opener"
            );
            for command in ["plugin:event|listen", "plugin:event|unlisten"] {
                assert_eq!(allowed(authority, command, window, &Origin::Local), *window == "settings", "{window}: {command}");
            }
            for command in REMOTE_NEVER.iter().copied().chain(["plugin:window|destroy", "plugin:webview|set_webview_focus"]) {
                assert!(!allowed(authority, command, window, &Origin::Local), "{window}: {command}");
            }
        }
    });
}

/// T1 in the app's own windows (security review §4.2, S-10): the agent commands reach a local caller
/// there, and the gate behind the ACL lets one through only while the window's committed document is
/// a bundled page — not a server it was sent to, `about:blank`, a `blob:` or a lookalike host, and not
/// once the window is gone. A remote page in these windows resolves nothing at all.
#[test]
fn an_app_windows_bundled_page_reaches_the_agent_commands_only_as_the_committed_local_document() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{caller_is_local, forget_window, record_commit, passes_gate, GATED_COMMANDS};
    let label = "agent";
    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    with_authority(&[], |authority| {
        let resolve = |command: &str, window: &str| {
            authority
                .resolve_access(command, window, window, &Origin::Local)
                .unwrap_or_else(|| panic!("{command} in {window} is granted"))
        };
        for command in names::AGENT_LOCAL {
            for window in ["agent", "settings", "notes", "chat"] {
                assert!(caller_is_local(&resolve(command, window)), "{command} in {window}");
                assert!(!allowed(authority, command, window, &remote("https://issue.example.com/")), "{command} remote in {window}");
            }
            // The runner guide holds no agent command.
            assert!(!allowed(authority, command, "guide", &Origin::Local), "{command} in guide");
        }
        // The memo window holds the agent but no app navigation.
        assert!(!allowed(authority, "open_app_window", "notes", &Origin::Local), "open_app_window in notes");
        // The way to the chat window is the memo window's alone: no other window of the app holds it, and
        // the chat window opens no window and reads no note.
        for window in ["notes", "notes-2"] {
            assert!(allowed(authority, "open_chat_window", window, &Origin::Local), "open_chat_window in {window}");
        }
        for window in ["agent", "settings", "logs", "confirm", "guide", "chat", "main", "server-1", "ext-1"] {
            assert!(!allowed(authority, "open_chat_window", window, &Origin::Local), "open_chat_window in {window}");
        }
        for command in NOTES.iter().chain(names::APP_NAV).chain(names::CHAT_NAV) {
            assert!(!allowed(authority, command, "chat", &Origin::Local), "{command} in chat");
        }
        let local = resolve("agent_window_attach", label);

        commit("tauri://localhost/agent.html");
        for command in names::AGENT_LOCAL {
            assert!(passes_gate(command, label, &local), "{command}: the bundled page itself");
            assert!(!passes_gate(command, label, &[]), "{command}: nothing resolved");
        }
        for command in GATED_COMMANDS {
            if !names::AGENT_LOCAL.contains(&command) {
                assert!(!passes_gate(command, label, &local), "{command}: not an agent command");
            }
        }
        for url in [
            "https://issue.example.com/acme",
            "about:blank",
            "blob:http://tauri.localhost/1f6c0c5e-uuid",
            "http://tauri.localhost:8080/agent.html",
            "tauri://localhost/agent.html?conversation=conv_a",
        ] {
            commit("tauri://localhost/agent.html");
            commit(url);
            for command in names::AGENT_LOCAL {
                assert!(!passes_gate(command, label, &local), "{command} on {url}");
            }
        }
        commit("tauri://localhost/agent.html");
        forget_window(label);
        for command in names::AGENT_LOCAL {
            assert!(!passes_gate(command, label, &local), "{command}: the window is gone");
        }
    });
}

/// The sample feature's screen commands (`notes::command_names::COMMANDS`) and the way to the chat window
/// (`command_names::CHAT_NAV`) are the memo windows' page's alone:
/// granted to window `notes` and the tabs beside it (`notes-2` …) only, and answered only while the
/// calling window's committed document is the bundled `notes.html` and the caller is local — not
/// another bundled page that window went to, not the same page in another window, not a remote
/// document, not nothing. The capability's `notes-*` is wider than the labels the app makes; the
/// gate is what holds it to those.
#[test]
fn the_notes_commands_answer_only_the_memo_windows_own_page() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{forget_window, record_commit, passes_gate};
    let feature = crate::feature::app();
    assert_eq!((feature.label, feature.page_path().as_str(), feature.commands), ("notes", "/notes.html", NOTES));
    let commit = |label: &str, url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    // The way to the chat window is held to the memo page exactly as the notes commands are.
    let memo_commands: Vec<&str> = [NOTES, names::CHAT_NAV].concat();
    with_authority(&[], |authority| {
        for command in &memo_commands {
            assert!(this_build().contains(command), "{command} is registered in every build");
            for window in ["agent", "settings", "logs", "confirm", "guide", "chat", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            assert!(!allowed(authority, command, "notes", &remote("https://evil.example.net/")), "{command} from a remote page");
        }
        let local = authority.resolve_access("notes_add", "notes", "notes", &Origin::Local).expect("granted to the memo window");

        commit("notes", "tauri://localhost/notes.html");
        for command in &memo_commands {
            assert!(passes_gate(command, "notes", &local), "{command}: the memo page itself");
            assert!(!passes_gate(command, "notes", &[]), "{command}: nothing resolved");
        }
        for url in ["tauri://localhost/settings.html", "tauri://localhost/agent.html", "tauri://localhost/notes.html?x=1", "about:blank", "https://evil.example.net/notes.html"] {
            commit("notes", "tauri://localhost/notes.html");
            commit("notes", url);
            for command in &memo_commands {
                assert!(!passes_gate(command, "notes", &local), "{command} on {url}");
            }
        }
        // The memo page in another window is not the memo window's page.
        commit("agent-notes-probe", "tauri://localhost/notes.html");
        for command in &memo_commands {
            assert!(!passes_gate(command, "agent-notes-probe", &local), "{command} in another window");
        }
        forget_window("agent-notes-probe");
        // A memo tab is a memo window: its own commit, its own page.
        let tab = authority.resolve_access("notes_add", "notes-2", "notes-2", &Origin::Local).expect("granted to a memo tab");
        for command in &memo_commands {
            assert!(!passes_gate(command, "notes-2", &tab), "{command}: the tab has committed nothing");
            assert!(!allowed(authority, command, "notes-2", &remote("https://evil.example.net/")), "{command} from a remote page");
        }
        commit("notes-2", "tauri://localhost/notes.html");
        for command in &memo_commands {
            assert!(passes_gate(command, "notes-2", &tab), "{command}: the memo page in its tab");
        }
        commit("notes-2", "tauri://localhost/settings.html");
        for command in &memo_commands {
            assert!(!passes_gate(command, "notes-2", &tab), "{command}: the tab on another page");
        }
        forget_window("notes-2");
        // What the capability's pattern lets through and the app never makes.
        for label in ["notes-1", "notes-13", "notes-02", "notes-x", "notes-", "notes-2-3", "notes-agent"] {
            let wide = authority.resolve_access("notes_add", label, label, &Origin::Local).unwrap_or_default();
            commit(label, "tauri://localhost/notes.html");
            for command in &memo_commands {
                assert!(!passes_gate(command, label, &wide), "{command} in {label}");
            }
            forget_window(label);
        }
        commit("notes", "tauri://localhost/notes.html");
        forget_window("notes");
        for command in &memo_commands {
            assert!(!passes_gate(command, "notes", &local), "{command}: the window is gone");
        }
    });
}

/// The chat window's height (`command_names::CHAT_WINDOW`) is its page's alone, as the runner
/// guide's commands are the guide's: granted to the chat windows (`chat`, `chat-*`) only, and answered
/// only while that window's committed document is the bundled `chat.html` and the caller is local.
#[test]
fn the_chat_window_command_answers_only_the_chat_windows_own_page() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{forget_window, record_commit, passes_gate, CHAT_PAGE};
    assert_eq!(CHAT_PAGE, "/chat.html");
    let commit = |label: &str, url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    with_authority(&[], |authority| {
        for command in names::CHAT_WINDOW {
            assert!(this_build().contains(command), "{command} is registered in every build");
            for window in ["notes", "notes-2", "agent", "settings", "logs", "confirm", "guide", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            assert!(!allowed(authority, command, "chat", &remote("https://evil.example.net/")), "{command} from a remote page");
        }
        let local = authority
            .resolve_access("chat_window_grow", "chat", "chat", &Origin::Local)
            .expect("granted to the chat window");

        commit("chat", "tauri://localhost/chat.html");
        for command in names::CHAT_WINDOW {
            assert!(passes_gate(command, "chat", &local), "{command}: the chat page itself");
            assert!(!passes_gate(command, "chat", &[]), "{command}: nothing resolved");
        }
        for url in ["tauri://localhost/notes.html", "tauri://localhost/agent.html", "tauri://localhost/chat.html#x", "about:blank", "https://evil.example.net/chat.html"] {
            commit("chat", "tauri://localhost/chat.html");
            commit("chat", url);
            for command in names::CHAT_WINDOW {
                assert!(!passes_gate(command, "chat", &local), "{command} on {url}");
            }
        }
        let multi="chat-0123456789abcdef0123456789abcdef";
        let multi_local=authority.resolve_access("chat_window_grow",multi,multi,&Origin::Local).expect("topic chat grant");
        commit(multi,"tauri://localhost/chat.html");
        for command in names::CHAT_WINDOW.iter().chain(names::SUBJECT_CHAT) {
            assert!(allowed(authority,command,multi,&Origin::Local));
            assert!(passes_gate(command,multi,&multi_local));
            assert!(!allowed(authority,command,multi,&remote("https://evil.example.net/")));
        }
        commit(multi,"tauri://localhost/agent.html");
        assert!(!passes_gate("chat_window_grow",multi,&multi_local));
        forget_window(multi);
        commit("chat-probe", "tauri://localhost/chat.html");
        for command in names::CHAT_WINDOW {
            assert!(!passes_gate(command, "chat-probe", &local), "{command} in another window");
        }
        forget_window("chat-probe");
        commit("chat", "tauri://localhost/chat.html");
        forget_window("chat");
        for command in names::CHAT_WINDOW {
            assert!(!passes_gate(command, "chat", &local), "{command}: the window is gone");
        }
    });
}

/// The runner guide's commands (`command_names::RUNNER_GUIDE`) are its page's alone, as the notes
/// commands are the memo page's: granted to window `guide` only, and answered only while that
/// window's committed document is the bundled `guide.html` and the caller is local. The guide window
/// holds no agent command (`each_app_window_reaches_exactly_its_pages_commands`).
#[test]
fn the_runner_guide_commands_answer_only_the_guide_windows_own_page() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::runner_guide::{LABEL, PAGE};
    use crate::shell::window_login::{forget_window, record_commit, passes_gate};
    assert_eq!((LABEL, PAGE), ("guide", "/guide.html"));
    let commit = |label: &str, url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    with_authority(&[], |authority| {
        for command in names::RUNNER_GUIDE {
            assert!(this_build().contains(command), "{command} is registered in every build");
            for window in ["notes", "agent", "settings", "logs", "confirm", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            assert!(!allowed(authority, command, "guide", &remote("https://evil.example.net/")), "{command} from a remote page");
        }
        for command in names::AGENT_LOCAL.iter().chain(NOTES).chain(names::CHAT_NAV) {
            assert!(!allowed(authority, command, "guide", &Origin::Local), "{command} in the guide");
        }
        let local = authority
            .resolve_access("setup_status", "guide", "guide", &Origin::Local)
            .expect("granted to the guide window");

        commit("guide", "tauri://localhost/guide.html");
        for command in names::RUNNER_GUIDE {
            assert!(passes_gate(command, "guide", &local), "{command}: the guide page itself");
            assert!(!passes_gate(command, "guide", &[]), "{command}: nothing resolved");
        }
        for url in ["tauri://localhost/notes.html", "tauri://localhost/agent.html", "tauri://localhost/guide.html#x", "about:blank", "https://evil.example.net/guide.html"] {
            commit("guide", "tauri://localhost/guide.html");
            commit("guide", url);
            for command in names::RUNNER_GUIDE {
                assert!(!passes_gate(command, "guide", &local), "{command} on {url}");
            }
        }
        commit("guide-probe", "tauri://localhost/guide.html");
        for command in names::RUNNER_GUIDE {
            assert!(!passes_gate(command, "guide-probe", &local), "{command} in another window");
        }
        forget_window("guide-probe");
        commit("guide", "tauri://localhost/guide.html");
        forget_window("guide");
        for command in names::RUNNER_GUIDE {
            assert!(!passes_gate(command, "guide", &local), "{command}: the window is gone");
        }

        // The setup window answers its part on its own page only — and never the rest.
        let guide = authority
            .resolve_access("localmodel_status", "guide", "guide", &Origin::Local)
            .expect("granted to the guide window");
        commit("guide", "tauri://localhost/guide.html");
        for command in names::LOCALMODEL_COMMANDS {
            assert_eq!(passes_gate(command, "guide", &guide), names::LOCALMODEL_GUIDE.contains(command), "{command}: the guide page");
            assert!(!passes_gate(command, "guide", &[]), "{command}: nothing resolved");
        }
        commit("guide", "tauri://localhost/settings.html");
        for command in names::LOCALMODEL_GUIDE {
            assert!(!passes_gate(command, "guide", &guide), "{command}: the settings page in the guide window");
        }
        commit("guide", "tauri://localhost/guide.html");
        forget_window("guide");
        for command in names::LOCALMODEL_GUIDE {
            assert!(!passes_gate(command, "guide", &guide), "{command}: the guide window is gone");
        }
    });
}

/// The commands for agents on this computer (`command_names::EXTERNAL_AGENTS`) are the settings
/// window's page's alone: granted to window `settings` only, local callers only, and answered only
/// while that window's committed document is the bundled `settings.html` — they run another
/// program's CLI and edit another program's settings file.
#[test]
fn the_external_agent_commands_answer_only_the_settings_windows_own_page() {
    with_authority(&[SERVER], |authority| {
        for command in names::EXTERNAL_AGENTS {
            assert!(this_build().contains(command), "{command} is registered in every build");
            assert!(allowed(authority, command, "settings", &Origin::Local), "{command} in settings");
            for window in ["notes", "notes-2", "agent", "guide", "chat", "chat-1", "logs", "confirm", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            for url in [SERVER, "https://evil.example.net/", "http://127.0.0.1:20000/", "tauri://localhost/settings.html"] {
                assert!(!allowed(authority, command, "settings", &remote(url)), "{command} from {url}");
            }
        }
        // Which document may call them is held with the built-in model's, in the one test that
        // commits documents in window `settings` (`the_localmodel_commands_answer_only_the_settings_windows_own_page`).
    });
}

/// The settings page's slice of the typed adapter for agents on this computer calls exactly its group.
#[test]
fn the_external_agents_card_calls_exactly_what_it_is_granted() {
    let called = crate::shell::page_tests::calls_between("externalAgentsStatus:", "pendingAgentSettings");
    let mut granted: Vec<&str> = names::EXTERNAL_AGENTS.to_vec();
    granted.sort();
    assert_eq!(called, granted);
}

/// The built-in model's commands (`command_names::LOCALMODEL_COMMANDS`), and the ones for agents on this
/// computer (`EXTERNAL_AGENTS`), are the settings window's page's
/// alone: granted to window `settings` only, local callers only, and answered only while that window's
/// committed document is the bundled `settings.html` — they download and run a program on this computer.
#[test]
fn the_localmodel_commands_answer_only_the_settings_windows_own_page() {
    use crate::shell::pages::is_picker_url;
    use crate::shell::window_login::{forget_window, record_commit, passes_gate, SETTINGS_PAGE};
    assert_eq!((crate::SETTINGS_LABEL, SETTINGS_PAGE), ("settings", "/settings.html"));
    let commit = |label: &str, url: &str| {
        let url = Url::parse(url).unwrap();
        record_commit(label, &url, is_picker_url(&url));
    };
    with_authority(&[SERVER], |authority| {
        for command in names::LOCALMODEL_COMMANDS {
            assert!(this_build().contains(command), "{command} is registered with the module");
            assert!(allowed(authority, command, "settings", &Origin::Local), "{command} in settings");
            for window in ["notes", "notes-2", "agent", "chat", "logs", "confirm", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &Origin::Local), "{command} in {window}");
            }
            // The setup window's card: its part, and nothing else.
            assert_eq!(allowed(authority, command, "guide", &Origin::Local), names::LOCALMODEL_GUIDE.contains(command), "{command} in guide");
            assert!(!allowed(authority, command, "guide", &remote("https://evil.example.net/")), "{command} in guide from a remote page");
            for url in [SERVER, "https://evil.example.net/", "http://127.0.0.1:20000/", "tauri://localhost/settings.html"] {
                assert!(!allowed(authority, command, "settings", &remote(url)), "{command} from {url}");
            }
        }
        let local = authority
            .resolve_access("localmodel_status", "settings", "settings", &Origin::Local)
            .expect("granted to the settings window");
        // The commands for agents on this computer (`EXTERNAL_AGENTS`) are bound to the same page
        // the same way, and held here: this is the one test that commits documents in `settings`.
        let settings_page: Vec<&str> = [names::LOCALMODEL_COMMANDS, names::EXTERNAL_AGENTS].concat();

        commit("settings", "tauri://localhost/settings.html");
        for command in &settings_page {
            assert!(passes_gate(command, "settings", &local), "{command}: the settings page itself");
            assert!(!passes_gate(command, "settings", &[]), "{command}: nothing resolved");
        }
        for url in ["tauri://localhost/agent.html", "tauri://localhost/settings.html#x", "about:blank", "https://evil.example.net/settings.html"] {
            commit("settings", "tauri://localhost/settings.html");
            commit("settings", url);
            for command in &settings_page {
                assert!(!passes_gate(command, "settings", &local), "{command} on {url}");
            }
        }
        commit("settings-probe", "tauri://localhost/settings.html");
        for command in &settings_page {
            assert!(!passes_gate(command, "settings-probe", &local), "{command} in another window");
        }
        forget_window("settings-probe");
        commit("settings", "tauri://localhost/settings.html");
        forget_window("settings");
        for command in &settings_page {
            assert!(!passes_gate(command, "settings", &local), "{command}: the window is gone");
        }
    });
}
