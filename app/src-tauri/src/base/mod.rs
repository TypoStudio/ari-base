//! The base: everything that is not the app's own feature. It never names the feature: the feature
//! calls the base, and the crate root (`lib.rs`) hands the feature to the base (`feature`,
//! `crate::APP_FEATURE`) and re-exports each module here under its old path (`crate::runtime`, …).
//! A fork keeps this directory as it is and puts its own feature beside it.

pub mod agent_setup;
pub mod capabilities;
pub mod command_names;
pub mod commands_settings;
pub mod feature;
pub mod auth;
pub mod crypto;
pub mod download;
/// Agents on this computer that the app did not launch use the feature's tools over MCP: the
/// setting, the endpoint, and the app's own binary as their stdio server (`--mcp`).
pub mod external;
pub mod http;
/// RLY-5-6 — the four numbers design §9 gates the rollout on. In-process, counts only.
pub mod logbuf;
/// The built-in local model (`localmodel`): part of every build, no longer an optional module.
pub mod localmodel;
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
/// Where the folders the person sees go: apps in the applications folder, the rest in Documents.
pub mod user_folders;
