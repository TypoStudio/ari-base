//! IST-86-3. What a remote page can reach, asked of the ACL the app actually runs with.
//!
//! Server windows load web code from elsewhere, so this is the line between that code and the
//! runtime, the pairing and the credential store. These tests go through `RuntimeAuthority` — the
//! object Tauri consults on every IPC call — resolved from the real `tauri.conf.json` and capability
//! files, with the real runtime grant added on top. Only `generate_context!` is involved: no window
//! and no webview, so nothing here needs a GUI.

use tauri::ipc::{Origin, RuntimeAuthority};
use tauri::Url;

use super::servers::server_capability;
use crate::command_names as names;

const SERVER: &str = "https://issue.example.com";

/// Runs `test` against the app's ACL. The context owns the authority, so it has to outlive it.
fn with_authority(grant: &[&str], test: impl FnOnce(&RuntimeAuthority)) {
    let mut context = crate::tauri_context();
    let authority = context.runtime_authority_mut();
    for origin in grant {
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
    "plugin:opener|open_path",
    "plugin:opener|reveal_item_in_dir",
    "plugin:updater|check",
    "plugin:updater|download_and_install",
    "plugin:autostart|enable",
    "plugin:deep-link|register",
    "plugin:window-state|save_window_state",
];

/// A page of the connected server gets its list, in the windows that show servers, and nothing else.
#[test]
fn a_connected_servers_page_reaches_the_window_commands_and_nothing_else() {
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/acme/issues");
        for window in ["main", "server-1", "server-12"] {
            for command in names::CONNECTED_SERVER {
                assert!(allowed(authority, command, window, &page), "{command} in {window}");
            }
            for command in names::ALL {
                if !names::CONNECTED_SERVER.contains(command) {
                    assert!(!allowed(authority, command, window, &page), "{command} in {window}");
                }
            }
            for command in REMOTE_NEVER {
                assert!(!allowed(authority, command, window, &page), "{command} in {window}");
            }
            assert!(allowed(authority, "plugin:event|listen", window, &page));
            assert!(allowed(authority, "plugin:event|unlisten", window, &page));
            assert!(allowed(authority, "plugin:opener|open_url", window, &page));
        }
    });
}

/// Spelled out, because these are the ones that matter most: settings, pairing and credentials.
#[test]
fn a_connected_servers_page_cannot_touch_settings_pairing_or_credentials() {
    with_authority(&[SERVER], |authority| {
        let page = remote("https://issue.example.com/");
        for command in [
            "settings_get",
            "settings_set_autostart",
            "deployments_add",
            "deployments_remove",
            "deployments_logout",
            "runners_authenticate",
            "browsers_list",
            "browsers_revoke",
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
            for command in names::ALL.iter().chain(REMOTE_NEVER) {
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
        for command in names::ALL.iter().chain(REMOTE_NEVER) {
            assert!(!allowed(authority, command, "main", &page), "{command}");
        }
        assert!(!allowed(authority, "plugin:event|listen", "main", &page));
    });
}

/// A third-party page in an external window has the widget's one command. A server's grant does not
/// follow its pages there: the window list is what separates the two.
#[test]
fn an_external_page_has_only_the_widget_bridge() {
    with_authority(&[SERVER], |authority| {
        for url in ["https://admin.customer.example/orders", SERVER] {
            let page = remote(url);
            assert!(allowed(authority, "widget_open_agent", "ext-1", &page), "{url}");
            for command in names::ALL {
                if !names::EXTERNAL_PAGE.contains(command) {
                    assert!(!allowed(authority, command, "ext-1", &page), "{command} from {url}");
                }
            }
            for command in REMOTE_NEVER {
                assert!(!allowed(authority, command, "ext-1", &page), "{command} from {url}");
            }
            assert!(!allowed(authority, "plugin:event|listen", "ext-1", &page), "{url}");
        }
        // And it does not reach a server window's page.
        let page = remote("https://admin.customer.example/orders");
        assert!(!allowed(authority, "widget_open_agent", "main", &page));
    });
}

/// IST-87. A host on a non-default port is an ordinary admin page (an intranet tool, a dev server):
/// the bridge's patterns have to cover it. Nothing but http(s), and nothing outside `ext-*`.
#[test]
fn the_widget_bridge_reaches_pages_on_any_port_and_nothing_else() {
    with_authority(&[], |authority| {
        for url in [
            "http://localhost:8080/orders",
            "http://10.0.0.5:3000/",
            "https://admin.customer.example:8443/x?y=1",
            "http://[::1]:5173/",
            "https://admin.customer.example/orders",
            "http://admin.customer.example/",
        ] {
            let page = remote(url);
            assert!(allowed(authority, "widget_open_agent", "ext-1", &page), "{url}");
            assert!(!allowed(authority, "widget_open_agent", "main", &page), "{url} in main");
            assert!(!allowed(authority, "widget_open_agent", "settings", &page), "{url} in settings");
        }
        for url in ["tauri://localhost/", "file:///etc/passwd", "data:text/html,x"] {
            assert!(!allowed(authority, "widget_open_agent", "ext-1", &remote(url)), "{url}");
        }
        assert!(!allowed(authority, "widget_open_agent", "ext-1", &Origin::Local));
    });
}

/// IST-87 (M1). Who can fetch a widget request filed for a server window. A third-party page — in an
/// external window, or loaded later in the server window itself — is not granted the command at
/// all, and another connected server's page that is granted it in the same window (framed, or the
/// document before a navigation) is turned away by the committed-origin gate.
#[test]
fn only_the_server_windows_own_document_can_fetch_a_widget_request() {
    use super::window_login::caller_is_on_committed_origin as passes;
    const OTHER: &str = "https://other.example.com";
    const TAKE: &str = super::widget::TAKE_COMMAND;
    assert!(super::window_login::GATED_COMMANDS.contains(&TAKE));
    with_authority(&[SERVER, OTHER], |authority| {
        let third_party = remote("https://admin.customer.example/orders");
        for window in ["main", "server-1", "ext-1"] {
            assert!(!allowed(authority, TAKE, window, &third_party), "third party in {window}");
        }
        assert!(!allowed(authority, TAKE, "ext-1", &remote("https://issue.example.com/")));

        let on_server = Url::parse("https://issue.example.com/acme").unwrap();
        let from_other = authority
            .resolve_access(TAKE, "main", "main", &remote("https://other.example.com/"))
            .expect("the other server is granted it in its own right");
        assert!(!passes(&from_other, Some(&on_server)));
        let from_server = authority
            .resolve_access(TAKE, "main", "main", &remote("https://issue.example.com/acme"))
            .unwrap();
        assert!(passes(&from_server, Some(&on_server)));
    });
}

/// IST-86-4. The app window's agent connection: a connected server's own windows, answered to the
/// committed document only, and never an external window — not even one showing that server.
#[test]
fn the_agent_connection_is_a_server_windows_and_nothing_elses() {
    const AGENT: [&str; 8] = [
        "agent_window_retry",
        "agent_window_status",
        "agent_window_enroll",
        "agent_window_attach",
        "agent_loopback_frame",
        "start_google_oauth",
        "start_slack_oauth",
        "cancel_oauth",
    ];
    for command in AGENT {
        assert!(names::CONNECTED_SERVER.contains(&command), "{command}");
        assert!(!names::EXTERNAL_PAGE.contains(&command), "{command}");
        assert!(!names::PICKER.contains(&command), "{command}");
        assert!(!names::APP_WINDOWS.contains(&command), "{command}");
        assert!(super::window_login::GATED_COMMANDS.contains(&command), "{command}");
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
        for window in ["settings", "confirm", "logs"] {
            for command in names::ALL {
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
        for window in ["settings", "confirm", "logs"] {
            for command in names::APP_WINDOWS {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for command in names::PICKER {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
        }
        for window in ["main", "server-1"] {
            for command in names::PICKER {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for command in names::APP_WINDOWS {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
        }
        for command in names::ALL {
            assert!(!allowed(authority, command, "ext-1", &local), "{command} in ext-1");
        }
        // What a connected server gets stays with its pages: the picker has its own list.
        assert!(!allowed(authority, "disconnect_server", "main", &local));
        assert!(!allowed(authority, "plugin:event|listen", "main", &local));
    });
}

/// An unparseable grant panics inside Tauri, and the release profile aborts on panic — taking the
/// running agents with it. So every kind of address the picker accepts has to produce a valid one.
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
#[test]
fn no_host_the_picker_accepts_can_break_or_widen_a_grant() {
    for c in (0x21u8..0x7f).map(char::from) {
        let address = format!("https://a{c}b.example.com");
        let Ok(normalized) = super::servers::normalize(&address) else {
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

    let default = include_str!("../../capabilities/default.json");
    let picker = include_str!("../../capabilities/shell-picker.json");
    let widget = include_str!("../../capabilities/widget-bridge.json");
    let standalone = include_str!("../../capabilities/standalone.json");
    let ui_boot = include_str!("../../capabilities/ui-boot.json");
    assert_eq!(app_permissions(ui_boot), expected(names::UI_BOOT));
    assert_eq!(app_permissions(default), expected(names::APP_WINDOWS));
    assert_eq!(app_permissions(standalone), expected(names::STANDALONE_PAGE));
    assert_eq!(app_permissions(picker), expected(names::PICKER));
    assert_eq!(app_permissions(widget), expected(names::EXTERNAL_PAGE));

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
    assert_eq!(sorted, expected(names::CONNECTED_SERVER));

    for (file, windows) in [
        (default, vec!["settings", "confirm", "logs"]),
        (picker, vec!["main", "server-*"]),
        (widget, vec!["ext-*"]),
        (standalone, vec!["main", "server-*", "settings"]),
        (ui_boot, vec!["settings", "confirm", "logs", "main", "server-*"]),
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
    // The two local files stay local. A `remote` key is the one edit that would put the runtime
    // within reach of the web.
    for file in [default, picker, standalone, ui_boot] {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        assert!(value.get("remote").is_none());
    }
    // And the remote ones stay remote.
    let value: serde_json::Value = serde_json::from_str(widget).unwrap();
    assert_eq!(value["local"], false);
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

/// The caller's own origin passes the ACL by itself, so a connected server framed in another one's
/// window would be answered for that window. These go through the entries Tauri actually resolves
/// for each caller: only the committed document's own origin gets past the token gate.
#[test]
fn only_the_committed_documents_origin_passes_the_token_gate() {
    use super::window_login::caller_is_on_committed_origin as passes;
    const OTHER: &str = "https://other.example.com";
    with_authority(&[SERVER, OTHER], |authority| {
        let on_server = Url::parse("https://issue.example.com/acme/issues").unwrap();
        let on_other = Url::parse("https://other.example.com/").unwrap();
        for command in super::window_login::GATED_COMMANDS {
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
/// with nothing to say why. `src/api.ts` is where those screens name every command they use.
#[test]
fn the_settings_screens_call_exactly_what_they_are_granted() {
    let called = super::picker_tests::invoked_commands(include_str!("../../../src/api.ts"));
    // A wrapper with no command behind it in any build, and no caller.
    let called: Vec<&str> = called.into_iter().filter(|c| *c != "logs_focus_requested").collect();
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
    for group in [names::APP_WINDOWS, names::PICKER, names::STANDALONE_PAGE, names::CONNECTED_SERVER, names::EXTERNAL_PAGE] {
        assert!(!group.contains(&COMMAND));
    }
    with_authority(&[SERVER], |authority| {
        for window in ["settings", "confirm", "logs", "main", "server-1"] {
            assert!(allowed(authority, COMMAND, window, &Origin::Local), "{window}");
        }
        assert!(!allowed(authority, COMMAND, "ext-1", &Origin::Local));
        for url in ["https://issue.example.com/acme", "https://evil.example.net/"] {
            for window in ["settings", "confirm", "logs", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, COMMAND, window, &remote(url)), "{url} in {window}");
            }
        }
    });
}

/// A Vue page that reported straight after `mount()` would report even when its setup threw, since
/// a production `mount()` does not throw. The behaviour is tested in `scripts/test-boot.mjs`; this
/// keeps every Vue entry going through the code that is tested there.
#[test]
fn the_vue_pages_report_boot_only_through_the_guarded_mount() {
    for (file, source) in [
        ("main.ts", include_str!("../../../src/main.ts")),
        ("standalone.ts", include_str!("../../../src/standalone.ts")),
    ] {
        assert!(source.contains("mountAndReportBoot(createApp("), "{file}");
        assert!(!source.contains("ui_booted") && !source.contains(".mount("), "{file}");
    }
    let boot = include_str!("../../../src/boot.ts");
    let (handler, mount, report) =
        (boot.find("errorHandler").unwrap(), boot.find(".mount(").unwrap(), boot.find("invoke('ui_booted')").unwrap());
    assert!(handler < mount && mount < report);
    assert!(boot.contains("if (!failed) void invoke('ui_booted')"));
}

/// `tauri-plugin-dialog` replaces these two with async versions, and `window.confirm` then answers
/// with a Promise, which is truthy, for a command the plugin does not even register. So every
/// "are you sure" written with them proceeds without asking.
#[test]
fn no_screen_relies_on_the_browser_dialogs() {
    for (file, source) in [
        ("App.vue", include_str!("../../../src/App.vue")),
        ("Confirm.vue", include_str!("../../../src/Confirm.vue")),
        ("Logs.vue", include_str!("../../../src/Logs.vue")),
        ("Standalone.vue", include_str!("../../../src/Standalone.vue")),
        ("picker.ts", include_str!("../../../src/picker.ts")),
        ("main.ts", include_str!("../../../src/main.ts")),
        ("standalone.ts", include_str!("../../../src/standalone.ts")),
        ("boot.ts", include_str!("../../../src/boot.ts")),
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
    for group in [names::STANDALONE_PAGE, names::PICKER, names::CONNECTED_SERVER, names::EXTERNAL_PAGE] {
        assert!(!group.contains(&COMMAND));
    }
    with_authority(&[SERVER], |authority| {
        let (local, page) = (Origin::Local, remote("https://issue.example.com/"));
        assert!(allowed(authority, COMMAND, "settings", &local));
        for window in ["main", "server-1", "ext-1"] {
            assert!(!allowed(authority, COMMAND, window, &local), "{window}");
        }
        for window in ["settings", "main", "server-1", "ext-1"] {
            assert!(!allowed(authority, COMMAND, window, &page), "remote in {window}");
        }
    });
}

/// The 단독버전 commands install and run a program on this computer. Only that page holds them, in
/// the windows it shares with the picker and in the settings window that shows it as a card
/// (IST-86-5), and a server's page in those same windows does not.
#[test]
fn only_the_standalone_page_holds_the_standalone_commands() {
    assert!(names::PICKER.contains(&"open_standalone_page"));
    for group in [names::APP_WINDOWS, names::CONNECTED_SERVER, names::EXTERNAL_PAGE, names::STANDALONE_PAGE] {
        assert!(!group.contains(&"open_standalone_page"));
    }
    for command in names::STANDALONE_PAGE {
        for group in [names::APP_WINDOWS, names::PICKER, names::CONNECTED_SERVER, names::EXTERNAL_PAGE] {
            assert!(!group.contains(command), "{command}");
        }
    }
    with_authority(&[SERVER], |authority| {
        let (local, page) = (Origin::Local, remote("https://issue.example.com/"));
        for command in names::STANDALONE_PAGE {
            for window in ["main", "server-1", "settings"] {
                assert!(allowed(authority, command, window, &local), "{command} in {window}");
            }
            for window in ["confirm", "logs", "ext-1"] {
                assert!(!allowed(authority, command, window, &local), "{command} in {window}");
            }
            for window in ["settings", "main", "server-1", "ext-1"] {
                assert!(!allowed(authority, command, window, &page), "{command} remote in {window}");
                for url in ["https://evil.example.net/", "http://127.0.0.1:20000/", "http://tauri.localhost.evil.example/"] {
                    assert!(!allowed(authority, command, window, &remote(url)), "{command} from {url} in {window}");
                }
            }
        }
        assert!(allowed(authority, "standalone_card_state", "main", &local));
        assert!(!allowed(authority, "standalone_card_state", "main", &page), "a server's page");
        assert!(!allowed(authority, "standalone_card_state", "server-1", &page), "a server's page");
        assert!(allowed(authority, "open_standalone_page", "main", &local));
        assert!(!allowed(authority, "open_standalone_page", "main", &page), "a server's page");
        assert!(!allowed(authority, "open_standalone_page", "server-1", &page), "a server's page");
    });
}

/// The gate behind the ACL. The ACL goes by the sending frame, so a bundled page framed in something
/// else would pass as local; only a window whose own committed document is a bundled page opens it.
/// Commits go through `note_commit` as `on_page_load` calls it.
#[test]
fn only_a_committed_bundled_page_opens_the_standalone_commands() {
    use super::servers::is_picker_url;
    use super::window_login::{forget_window, note_commit, on_bundled_page, set_window_token, window_token_record, TokenRecord};
    let label = "t-standalone-gate";
    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        note_commit(label, &url, is_picker_url(&url));
    };
    assert!(!on_bundled_page(label), "nothing committed yet");

    for url in [
        "tauri://localhost/standalone.html",
        "tauri://localhost/picker.html",
        "http://tauri.localhost/standalone.html",
        "http://tauri.localhost/picker.html",
    ] {
        commit("https://issue.example.com/");
        assert!(!on_bundled_page(label), "a server is the document");
        commit(url);
        assert!(on_bundled_page(label), "{url}");
    }

    for url in [
        "blob:https://issue.example.com/1f6c0c5e-uuid",
        "blob:http://tauri.localhost/1f6c0c5e-uuid",
        "about:blank",
        "about:srcdoc",
        "data:text/html,x",
        "file:///etc/passwd",
        "https://tauri.localhost/standalone.html",
        "http://tauri.localhost:8080/standalone.html",
        "http://tauri.localhost.evil.example/standalone.html",
        "tauri://evil/standalone.html",
        "https://issue.example.com/standalone.html",
    ] {
        commit("tauri://localhost/standalone.html");
        assert!(on_bundled_page(label));
        commit(url);
        assert!(!on_bundled_page(label), "{url}");
    }
    assert_eq!(cfg!(debug_assertions), {
        commit("http://localhost:1420/standalone.html");
        on_bundled_page(label)
    }, "only `yarn dev` trusts the dev server");

    // Windows opens a server window through about:blank carrying its login, which has to survive.
    let record = TokenRecord { token: "t".into(), origin: "https://issue.example.com".into() };
    set_window_token(label, record.clone());
    commit("about:blank");
    assert_eq!(window_token_record(label), Some(record));
    assert!(!on_bundled_page(label));

    commit("tauri://localhost/standalone.html");
    forget_window(label);
    assert!(!on_bundled_page(label), "labels are handed out again");
}

/// The settings window shows the 단독버전 page as a card (IST-86-5), so its commits reach the gate
/// too, and only its own bundled page opens it there. The confirmation and log windows hold none of
/// these commands, and the picker's way in is still the picker's alone.
#[test]
fn the_settings_window_opens_the_standalone_commands_only_on_its_bundled_page() {
    use super::notes_commits;
    use super::servers::is_picker_url;
    use super::window_login::{note_commit, on_bundled_page};
    let label = crate::SETTINGS_LABEL;
    assert_eq!(label, "settings");
    assert!(notes_commits(label), "on_page_load tells window_login about the settings window");
    assert!(notes_commits("main") && notes_commits("server-3") && notes_commits("ext-1"));
    assert!(!notes_commits("confirm") && !notes_commits("logs"));

    let commit = |url: &str| {
        let url = Url::parse(url).unwrap();
        note_commit(label, &url, is_picker_url(&url));
    };
    for page in ["tauri://localhost/index.html", "tauri://localhost/index.html#standalone", "http://tauri.localhost/index.html"] {
        commit("about:blank");
        assert!(!on_bundled_page(label), "{page}: nothing bundled yet");
        commit(page);
        assert!(on_bundled_page(label), "{page}");
    }
    for url in ["https://issue.example.com/", "blob:http://tauri.localhost/1f6c0c5e-uuid", "about:blank", "http://tauri.localhost:8080/index.html"] {
        commit("tauri://localhost/index.html");
        commit(url);
        assert!(!on_bundled_page(label), "{url}");
    }
    commit("tauri://localhost/index.html");

    with_authority(&[SERVER], |authority| {
        for command in ["standalone_card_state", "open_standalone_page"] {
            assert!(!allowed(authority, command, "settings", &Origin::Local), "{command}");
        }
        for command in names::STANDALONE_PAGE {
            assert!(allowed(authority, command, "settings", &Origin::Local), "{command}");
            assert!(!allowed(authority, command, "settings", &remote("tauri://localhost/index.html")), "{command}");
        }
    });
}

/// `src/standaloneApi.ts` is where the page names every command it uses, as `api.ts` is for settings.
#[test]
fn the_standalone_page_calls_exactly_what_it_is_granted() {
    let called = super::picker_tests::invoked_commands(include_str!("../../../src/standaloneApi.ts"));
    let mut granted: Vec<&str> = names::STANDALONE_PAGE.to_vec();
    granted.sort();
    assert_eq!(called, granted);
}

/// Every command belongs to a group, and only a remote-safe group overlaps with the picker.
#[test]
fn the_groups_cover_every_command() {
    let in_a_group = |c: &&str| {
        names::APP_WINDOWS.contains(c)
            || names::STANDALONE_PAGE.contains(c)
            || names::PICKER.contains(c)
            || names::UI_BOOT.contains(c)
            || names::CONNECTED_SERVER.contains(c)
            || names::EXTERNAL_PAGE.contains(c)
    };
    for command in names::ALL {
        assert!(in_a_group(command), "{command} is registered but belongs to nobody");
    }
    for group in [names::APP_WINDOWS, names::STANDALONE_PAGE, names::PICKER, names::UI_BOOT, names::CONNECTED_SERVER, names::EXTERNAL_PAGE] {
        for command in group {
            assert!(names::ALL.contains(command), "{command} is listed but not registered");
        }
    }
    for command in names::APP_WINDOWS {
        assert!(!names::CONNECTED_SERVER.contains(command), "{command}");
        assert!(!names::EXTERNAL_PAGE.contains(command), "{command}");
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
