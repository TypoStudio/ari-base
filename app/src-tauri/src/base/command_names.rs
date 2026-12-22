// Ported from desktop/src-tauri/src/command_names.rs @ 2e25a5d9
//
// Single source of truth for the IPC command names, and for who may call which.
//
// Declaring the app's commands in `build.rs` (`AppManifest::commands`) is what turns Tauri's ACL on
// for them: from then on nothing reaches a command without a capability naming its `allow-<command>`
// permission, local pages included. So each command here belongs to the group of pages it exists
// for, and each group is the permission list of one capability — a test holds them equal (the agent
// and guide windows' files, and the app's feature's, are the union of the groups their page uses):
//
//   APP_WINDOWS       capabilities/default.json                   settings          local pages
//   APP_NAV           capabilities/app-nav.json                   settings          local pages
//                     capabilities/agent.json, guide.json         agent, guide      local pages
//   CHAT_NAV          the feature's capability file               its windows       local pages
//   CHAT_WINDOW       capabilities/chat.json (with AGENT_LOCAL,   chat              local pages
//                     UI_BOOT)
//   RUNNER_GUIDE      capabilities/guide.json (with APP_NAV,      guide             local pages
//                     LOCALMODEL_GUIDE, UI_BOOT)
//   CONFIRM           capabilities/confirm.json                   confirm           local pages
//   LOGS              capabilities/logs.json                      logs              local pages
//   UI_BOOT           capabilities/ui-boot.json                   settings, confirm, logs (and
//                     agent.json, guide.json, the feature's; modules/servers/…/ui-boot.json: main, server-*)
//   AGENT_LOCAL       capabilities/agent-local.json               settings          local pages
//                     (agent.json, chat.json, the feature's: agent, chat, its windows; modules/servers/…/agent-local.json: main, server-*)
//   PICKER            modules/servers/…/shell-picker.json         main, server-*    local pages
//   CONNECTED_SERVER  servers::server_capability                  main, server-*    one remote origin
//   STANDALONE_PAGE   modules/standalone/…/standalone.json        main, server-*    local pages
//   STANDALONE_ENTRY  modules/standalone/…/standalone-entry.json  main, server-*    local pages
//   LOCALMODEL_COMMANDS modules/localmodel/…/localmodel.json      settings          local pages
//   LOCALMODEL_GUIDE  capabilities/guide.json (a part of          guide             local pages
//                     LOCALMODEL_COMMANDS)
//   EXTERNAL_AGENTS   capabilities/external-agents.json           settings          local pages
//
// `modules/<module>/capabilities/` is outside the folder tauri-build reads: those files are the
// optional modules', granted at startup only in a build with the module (`shell::module_capabilities`).
// `modules/localmodel/` is the one exception: the built-in model is in every build now, and its file is
// granted at startup always.
//
// AGENT_LOCAL is the one overlap: its three commands are also CONNECTED_SERVER's, because the app's
// own bundled page (T1) and the live Standalone server's page (T2) both attach to the agent.
//
// An external window (`ext-*`) shows a third-party page and is granted nothing.
//
// The app's own feature (`feature::AppFeature`) has one more group, its page's commands, listed in
// a file of its own beside its code and granted by its own capability file; `crate::APP_FEATURE`
// names it, and `build.rs` includes that file too.
//
// `build.rs` reads the `generate_handler!` list out of lib.rs and compares it with ALL below and the
// feature's group, so adding a command without listing it stops the build. A listed command nobody
// is granted is refused at runtime.
//
// Included by build.rs with `include!`, so it must stay free of `use` statements and anything
// that needs the crate around it.

/// Every command of the base `generate_handler!` registers in some configuration. A build registers
/// [`registered`] for its modules — these minus the commands of every optional module that is off —
/// and the app's feature's.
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
    "deployments_clear_history",
    "deployments_set_label",
    "deployments_pause",
    "runners_authenticate",
    "accounts_add",
    "accounts_sign_in",
    "accounts_cancel_sign_in",
    "accounts_status",
    "accounts_remove",
    "accounts_set_name",
    "accounts_set_credential",
    "accounts_set_tools",
    "accounts_set_prices",
    "accounts_models",
    "accounts_set_models",
    "accounts_set_defaults",
    "accounts_env",
    "accounts_set_env",
    "accounts_test",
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
    "agent_window_enroll",
    "agent_window_retry",
    "open_app_window",
    "open_chat_window",
    "chat_window_grow",
    "subject_chat",
    "conversation_document",
    "runner_guide_close",
    "setup_status",
    "setup_use_found",
    "setup_use_built_in",
    "setup_open_install_page",
    "runner_guide_install_claude_code",
    "runner_guide_sign_in_claude_code",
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
    "localmodel_status",
    "localmodel_download",
    "localmodel_cancel",
    "localmodel_discard",
    "localmodel_remove",
    "localmodel_stop",
    "localmodel_found",
    "localmodel_pick_file",
    "localmodel_use",
    "localmodel_hub",
    "localmodel_lora_download",
    "localmodel_lora_pick",
    "localmodel_lora_remove",
    "external_agents_status",
    "external_agents_set_enabled",
    "external_agents_register",
    "external_agents_unregister",
];

/// Registered only with the `servers` module (Cargo feature, `brand.json` `modules`): the picker's
/// address book and windows, what a connected server's page calls about its own window, and the
/// window logins. `app_version`, `connect_server` and `server_to_prefill` are granted to no page
/// (`UNEXPOSED`) but live in `shell::commands`, which is the module's.
pub const SERVERS_COMMANDS: &[&str] = &[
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
    // T3: connecting a server window's account, as the app's feature decides (`shell::server_trust`).
    "agent_window_enroll",
    "agent_window_retry",
];

/// Registered only with the `standalone` module: its page's, the picker's way to that page, the
/// renewal a Standalone server's page asks for, and the old card's state.
pub const STANDALONE_COMMANDS: &[&str] = &[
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

/// The settings window's page alone: the built-in
/// model's state, its download, the models found on this computer or listed by Hugging Face, and its
/// server. They download and run a program on this computer, so they are a capability of their own
/// (`modules/localmodel/capabilities/localmodel.json`, window `settings`), and `window_login::passes_gate` answers them only while that window's committed
/// document is the bundled `settings.html` and the caller is local.
pub const LOCALMODEL_COMMANDS: &[&str] = &[
    "localmodel_status",
    "localmodel_download",
    "localmodel_cancel",
    "localmodel_discard",
    "localmodel_remove",
    "localmodel_stop",
    "localmodel_found",
    "localmodel_pick_file",
    "localmodel_use",
    "localmodel_hub",
    "localmodel_lora_download",
    "localmodel_lora_pick",
    "localmodel_lora_remove",
];

/// The settings window's page alone: agents on this computer using the app's feature's tools
/// (`external::commands`) — the setting, and putting the app into an agent's settings or taking it
/// out. They run another program's CLI and edit another program's settings file, so they are a
/// capability of their own (`capabilities/external-agents.json`, window `settings`), and
/// `window_login::passes_gate` answers them only while that window's committed document is the
/// bundled `settings.html` and the caller is local.
pub const EXTERNAL_AGENTS: &[&str] = &[
    "external_agents_status",
    "external_agents_set_enabled",
    "external_agents_register",
    "external_agents_unregister",
];

/// The base commands a build with these modules registers (`build.rs` checks `generate_handler!`
/// against it and the feature's group, and declares exactly those to tauri-build, so a module that
/// is off has no permission to grant).
pub fn registered(servers: bool, standalone: bool) -> Vec<&'static str> {
    ALL.iter()
        .copied()
        .filter(|c| servers || !SERVERS_COMMANDS.contains(c))
        .filter(|c| standalone || !STANDALONE_COMMANDS.contains(c))
        .collect()
}

/// The base commands this build registers.
pub fn this_build() -> Vec<&'static str> {
    registered(cfg!(feature = "servers"), cfg!(feature = "standalone"))
}

/// The tray's own screens. These reach the storage, the runtime and the credential store, and none
/// of them may ever be granted to a window that can load a remote page.
pub const APP_WINDOWS: &[&str] = &[
    "settings_get",
    "settings_capabilities",
    "settings_metrics",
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
    "deployments_clear_history",
    "deployments_set_label",
    "deployments_pause",
    // The account model's writers (plan P4 §5.3): this computer's settings window only.
    "accounts_add",
    "accounts_sign_in",
    "accounts_cancel_sign_in",
    "accounts_status",
    "accounts_remove",
    "accounts_set_name",
    "accounts_set_credential",
    "accounts_set_tools",
    "accounts_set_prices",
    "accounts_models",
    "accounts_set_models",
    "accounts_set_defaults",
    "accounts_env",
    "accounts_set_env",
    "accounts_test",
    "accounts_usage",
];

/// The 단독버전 page, and nothing else. These install and run a program on this computer, so they
/// are a capability of their own: not the settings screens', and never a remote page's, though the
/// page shares its windows with servers (`window_login::local_page_may_run`). Settings, confirmation
/// and log windows have no standalone-management grant.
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
/// The address book and opening another server window belong here and nowhere else. Home keeps
/// its own page; it no longer uses the legacy current-window connect or prefill commands.
pub const PICKER: &[&str] = &[
    "list_servers",
    "remove_server",
    "probe_server",
    "open_server_window",
    "content_filter_error",
];

/// The picker's way to the 단독버전 page, in the same windows and as local as [`PICKER`]. A group of
/// its own because it exists only with the `standalone` module, whose capability files are granted at
/// startup (`shell::module_capabilities`) rather than listed in `tauri.conf.json`.
pub const STANDALONE_ENTRY: &[&str] = &["open_standalone_page"];

/// Moving between the app's own windows (`shell::app_windows`): the agent and settings pages' app
/// bar, and the runner guide's way to the settings. Opens or focuses one of the app's windows and
/// nothing else — never a server, a URL or another page in the caller's window.
pub const APP_NAV: &[&str] = &["open_app_window"];

/// Opening the small chat window from the app's feature (`shell::app_windows::open_chat_window`): the
/// feature's page alone, and not [`APP_NAV`] — the feature's window opens no other window of the
/// agent module. The feature's capability file grants it to the feature's windows only, and
/// `window_login::passes_gate` answers it only while the calling window's committed document is the
/// feature's bundled page.
pub const CHAT_NAV: &[&str] = &["open_chat_window"];

/// The chat window's page asking its own window for a little more height as its message box grows
/// (`shell::app_windows::chat_window_grow`, bounded there). `capabilities/chat.json` grants it to
/// the chat windows (`chat`, `chat-*`) only, and `window_login::passes_gate` answers it only while
/// that window's committed document is the bundled `chat.html`.
pub const CHAT_WINDOW: &[&str] = &["chat_window_grow"];

/// The runner guide's page, the setup window (`shell::runner_guide`, `agent_setup`): closing itself,
/// what is usable and found, using what was found, making the built-in model the default, a
/// vendor's install page in the browser, and setting up Claude Code (`shell::claude_code_setup`: its
/// installer, a window for its sign-in). `capabilities/guide.json` grants them to window `guide`
/// only, and `window_login::passes_gate` answers them only while that window's committed document is
/// the bundled `guide.html`.
pub const RUNNER_GUIDE: &[&str] = &[
    "runner_guide_close",
    "setup_status",
    "setup_use_found",
    "setup_use_built_in",
    "setup_open_install_page",
    "runner_guide_install_claude_code",
    "runner_guide_sign_in_claude_code",
];

/// The part of the built-in model (`LOCALMODEL_COMMANDS`) the setup window's card uses: its state,
/// downloading the recommended model (and continuing a paused download), pausing it, and using the
/// file this app already downloaded. Not scanning, the Hugging Face list, the file dialog, removing
/// or stopping — those stay the settings window's. `capabilities/guide.json` grants them to window
/// `guide` too, and `window_login::passes_gate` answers them there only while its committed document
/// is the bundled `guide.html`.
pub const LOCALMODEL_GUIDE: &[&str] = &["localmodel_status", "localmodel_download", "localmodel_cancel", "localmodel_use"];

/// Said once by every page of this app's own when it has started (`ui_update`).
pub const UI_BOOT: &[&str] = &["ui_booted"];

/// What a page of a server the user connected to may call. Each acts on the calling window alone.
/// The `agent_*` commands are the app window's agent connection: they hand out public values only
/// and are answered to the window's committed document alone (`window_login::GATED_COMMANDS`);
/// `shell::agent_window` refuses every server but the app's own Standalone one unless the app's
/// feature trusts it (T3, `shell::server_trust`) — `agent_window_enroll` and `agent_window_retry`
/// are that feature's way to connect the window's account. The feature's own server-window commands
/// (`feature::AppFeature::server_commands`) are granted beside these by the same capability.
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
    "agent_window_enroll",
    "agent_window_retry",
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

/// Only the native confirmation window may read or answer a question.
pub const CONFIRM: &[&str] = &["confirm_pending", "confirm_answer"];

/// Only the activity log window reads or clears captured logs.
pub const LOGS: &[&str] = &["logs_recent", "logs_clear"];

/// Legacy handlers retained for the native shell; no page is granted these commands.
pub const UNEXPOSED: &[&str] = &["app_version", "connect_server", "server_to_prefill", "standalone_card_state", "runners_authenticate"];

/// Feature conversation metadata, and a document a conversation's agent wrote in its folder (for the
/// panel beside the conversation), limited to bundled feature/agent/chat documents.
pub const SUBJECT_CHAT: &[&str] = &["subject_chat", "conversation_document"];
