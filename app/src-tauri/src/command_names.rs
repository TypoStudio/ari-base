// Ported from desktop/src-tauri/src/command_names.rs @ 2e25a5d9
//
// Single source of truth for the IPC command names, and for who may call which.
//
// Declaring the app's commands in `build.rs` (`AppManifest::commands`) is what turns Tauri's ACL on
// for them: from then on nothing reaches a command without a capability naming its `allow-<command>`
// permission, local pages included. So each command here belongs to the group of pages it exists
// for, and each group is the permission list of exactly one capability — a test holds them equal:
//
//   APP_WINDOWS       capabilities/default.json        settings, confirm, logs   local pages
//   STANDALONE_PAGE   capabilities/standalone.json     main, server-*, settings  local pages
//   UI_BOOT           capabilities/ui-boot.json        all of the app's pages    local pages
//   PICKER            capabilities/shell-picker.json   main, server-*            local pages
//   CONNECTED_SERVER  servers::server_capability       main, server-*            one remote origin
//   AGENT_LOCAL       capabilities/agent-local.json    main, server-*, settings  local pages
//
// AGENT_LOCAL is the one overlap: its three commands are also CONNECTED_SERVER's, because the app's
// own bundled page (T1) and the live Standalone server's page (T2) both attach to the agent.
//
// An external window (`ext-*`) shows a third-party page and is granted nothing.
//
// `build.rs` reads the `generate_handler!` list out of lib.rs and compares it with ALL below, so
// adding a command without listing it here stops the build. A listed command nobody is granted is
// refused at runtime.
//
// Included by build.rs with `include!`, so it must stay free of `use` statements and anything
// that needs the crate around it.

/// Every command registered in `generate_handler!`.
pub const ALL: &[&str] = &[
    "ui_booted",
    "settings_get",
    "settings_capabilities",
    "settings_metrics",
    "logs_recent",
    "logs_clear",
    "confirm_pending",
    "confirm_answer",
    "settings_set_device_name",
    "settings_set_autostart",
    "settings_set_keep_window_logins",
    "settings_set_start_in_tray",
    "settings_set_update_address",
    "settings_update_status",
    "settings_check_updates",
    "settings_install_app_update",
    "settings_restart_for_ui_update",
    "deployments_remove",
    "deployments_set_label",
    "deployments_pause",
    "runners_authenticate",
    "accounts_add",
    "accounts_sign_in",
    "accounts_cancel_sign_in",
    "accounts_status",
    "accounts_remove",
    "accounts_set_tools",
    "accounts_set_prices",
    "accounts_usage",
    "app_version",
    "list_servers",
    "remove_server",
    "connect_server",
    "probe_server",
    "open_server_window",
    "content_filter_error",
    "server_to_prefill",
    "set_window_title",
    "disconnect_server",
    "open_external_window",
    "toggle_tab_overview",
    "save_auth_token",
    "resolve_window_login",
    "clear_auth_token",
    "agent_window_status",
    "agent_window_attach",
    "agent_loopback_frame",
    "standalone_status",
    "standalone_install",
    "standalone_delete_data",
    "standalone_delete_package",
    "standalone_start",
    "standalone_stop",
    "standalone_install_latest",
    "standalone_check_update",
    "standalone_cancel_install",
    "standalone_open_server",
    "standalone_reveal_data",
    "standalone_renew_login",
    "open_standalone_page",
    "standalone_card_state",
];

/// The tray's own screens. These reach the storage, the runtime and the credential store, and none
/// of them may ever be granted to a window that can load a remote page.
pub const APP_WINDOWS: &[&str] = &[
    "settings_get",
    "settings_capabilities",
    "settings_metrics",
    "logs_recent",
    "logs_clear",
    "confirm_pending",
    "confirm_answer",
    "settings_set_device_name",
    "settings_set_autostart",
    "settings_set_keep_window_logins",
    "settings_set_start_in_tray",
    "settings_set_update_address",
    "settings_update_status",
    "settings_check_updates",
    "settings_install_app_update",
    "settings_restart_for_ui_update",
    "deployments_remove",
    "deployments_set_label",
    "deployments_pause",
    "runners_authenticate",
    // The account model's writers (plan P4 §5.3): this computer's settings window only.
    "accounts_add",
    "accounts_sign_in",
    "accounts_cancel_sign_in",
    "accounts_status",
    "accounts_remove",
    "accounts_set_tools",
    "accounts_set_prices",
    "accounts_usage",
];

/// The 단독버전 page, and nothing else. These install and run a program on this computer, so they
/// are a capability of their own: not the settings screens', and never a remote page's, though the
/// page shares its windows with servers (`window_login::local_page_may_run`). The settings window
/// holds them too, for the same page shown as its 단독버전 card; the confirmation and log windows do not.
pub const STANDALONE_PAGE: &[&str] = &[
    "standalone_status",
    "standalone_install",
    "standalone_delete_data",
    "standalone_delete_package",
    "standalone_start",
    "standalone_stop",
    "standalone_install_latest",
    "standalone_check_update",
    "standalone_cancel_install",
    "standalone_open_server",
    "standalone_reveal_data",
];

/// The server picker, a page of this app's own that runs in a server window before it goes anywhere.
/// The address book and connecting belong here and nowhere else: `connect_server` is what grants an
/// origin IPC, so a remote page that could call it could grant another.
pub const PICKER: &[&str] = &[
    "app_version",
    "list_servers",
    "remove_server",
    "connect_server",
    "probe_server",
    "open_server_window",
    "content_filter_error",
    "server_to_prefill",
    "set_window_title",
    "open_standalone_page",
    "standalone_card_state",
];

/// Said once by every page of this app's own when it has started (`ui_update`).
pub const UI_BOOT: &[&str] = &["ui_booted"];

/// What a page of a server the user connected to may call. Each acts on the calling window alone.
/// The three `agent_*` commands are the app window's agent connection: they hand out public values
/// only and are answered to the window's committed document alone (`window_login::GATED_COMMANDS`);
/// `shell::agent_window` refuses every server but the app's own Standalone one until T3.
pub const CONNECTED_SERVER: &[&str] = &[
    "set_window_title",
    "disconnect_server",
    "open_external_window",
    "toggle_tab_overview",
    "save_auth_token",
    "resolve_window_login",
    "clear_auth_token",
    "agent_window_status",
    "agent_window_attach",
    "agent_loopback_frame",
    "standalone_renew_login",
];

/// The agent connection for the app's own bundled page (T1, `shell::agent_window`). The same three
/// commands a connected server's page holds, granted to local pages; `window_login` lets a local
/// caller through only while its window's committed document is a bundled page, and they stay in
/// `window_login::GATED_COMMANDS` and `DOCUMENT_BOUND_COMMANDS`.
pub const AGENT_LOCAL: &[&str] = &[
    "agent_window_status",
    "agent_window_attach",
    "agent_loopback_frame",
];

/// The permission Tauri generates for a command (`set_window_title` → `allow-set-window-title`).
pub fn permission_of(command: &str) -> String {
    format!("allow-{}", command.replace('_', "-"))
}
