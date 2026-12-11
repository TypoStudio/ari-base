// The memo window's screen commands (`commands`): the feature's command group. Who may call them is
// the base's rule for a feature's commands (`shell::window_login::passes_gate`): a local caller in a
// memo window — `notes` or a tab beside it — while its committed document is the bundled
// `notes.html`. `capabilities/notes.json` grants them, with the base's groups the page also uses.
//
// Included by build.rs with `include!` (with the base's `command_names.rs`), so it must stay free of
// `use` statements and anything that needs the crate around it.

/// The memo window's page's own commands.
pub const COMMANDS: &[&str] = &["notes_list", "notes_get", "notes_add", "notes_update", "notes_delete", "notes_set_chat", "notes_restore"];

/// Commands the feature gives the windows of servers (`AppFeature::server_commands`), registered only
/// with the `servers` module. The sample has none.
pub const SERVER_COMMANDS: &[&str] = &[];

/// What a third-party page in an external window may call (`AppFeature::external_commands`): none.
pub const EXTERNAL_COMMANDS: &[&str] = &[];
