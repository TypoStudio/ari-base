//! The base: everything that is not the sample. A fork keeps this directory and replaces `notes`
//! (the memo sample, `src/notes/`) with its own feature; the crate root (`lib.rs`) wires the two
//! together and re-exports each module here under its old path (`crate::runtime`, …).

pub mod capabilities;
pub mod command_names;
pub mod commands_settings;
pub mod auth;
pub mod crypto;
pub mod http;
/// RLY-5-6 — the four numbers design §9 gates the rollout on. In-process, counts only.
pub mod logbuf;
pub mod metrics;
pub mod runtime;
pub mod shell;
/// The optional `standalone` module (Cargo feature, `brand.json` `modules`): not compiled at all
/// without it, so nothing of T2, the supervisor or the MCP client is in a default build.
#[cfg(feature = "standalone")]
pub mod standalone;
pub mod state;
pub mod storage;
pub mod transport;
pub mod tray;
pub mod ui_update;
pub mod updater;
