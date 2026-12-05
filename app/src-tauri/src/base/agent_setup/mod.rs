//! The app's first-run setup of an agent: what the setup window (`shell::runner_guide`, the guide
//! window) offers a person who has no agent yet, and does for them with one press.
//!
//! Three ways in, in the window's order:
//!
//! - **The app's built-in model** (`crate::localmodel`, in every build). The window drives it with
//!   the module's own commands (`command_names::LOCALMODEL_GUIDE`: its state, its download, a pause,
//!   using the file it already has); once a model is selected, [`use_built_in`] makes its runner the
//!   default for conversations.
//! - **Use what is already here** ([`offers`], [`use_found`]). Detection (`runtime::probe`) finds a
//!   CLI agent on a path it vouches for, or a local model server answering with a model. One press
//!   registers it as a runner, picks a model and makes it the default for conversations. The rules
//!   of `runners::vet` stand: a CLI is one detection returned (so it is a preset, no dialog); a
//!   server that wants a key is not offered here — the settings window's "add with a key" is.
//! - **Sign in** (`shell::claude_code_setup`): Claude Code's installer and a window for its sign-in.
//!
//! Nothing here starts, automates or shows a vendor's sign-in.

pub mod commands;

use serde::Serialize;

use crate::commands_settings::IpcError;
use crate::runtime::probe::Candidate;
use crate::runtime::runners::{self, CliRunner, HttpRunner, Runner};
use crate::runtime::{RuntimeContext, SharedRuntime};

/// The codes a setup command fails with (`IpcError::code`), one per thing a person can do something
/// about. The window words each; `message` goes to the log.
pub mod codes {
    /// What was asked for is not on this computer (any more).
    pub const NOT_FOUND: &str = "NOT_FOUND";
    /// A server that answers only with a key: added in the settings window, with one.
    pub const NEEDS_KEY: &str = "NEEDS_KEY";
    /// Anything else; the log has the detail.
    pub const FAILED: &str = "FAILED";
}

fn error(code: &str, detail: impl std::fmt::Display) -> IpcError {
    IpcError::new(code, detail.to_string())
}

fn failed(detail: impl std::fmt::Display) -> IpcError {
    error(codes::FAILED, detail)
}

// ---------- What is already here ----------

/// Something detection found that one press can put to use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    /// `cli:<type>` or `server:<type>` — what [`use_found`] is handed back.
    pub key: String,
    /// `cli` (an agent program) or `server` (a local model server).
    pub kind: &'static str,
    /// The preset's display name. Never a path or an address.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A server's model count.
    pub models: usize,
    /// A server's model names, the first [`OFFER_NAMES`] that pass [`shown_name`].
    pub model_names: Vec<String>,
    /// A server answering only that it wants a key: shown, but added in the settings window.
    pub needs_key: bool,
    /// The person has used one of this type with this app before.
    pub used_before: bool,
}

/// How many of a server's model names an offer carries.
pub const OFFER_NAMES: usize = 8;
/// The longest model name shown.
const NAME_MAX: usize = 100;

/// A model name another process reported, if it may be shown: printable ASCII of the characters
/// model names use, up to [`NAME_MAX`] bytes. Anything else (control or invisible characters, other
/// scripts, a page of text) is not shown at all rather than cut.
pub fn shown_name(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name.len() <= NAME_MAX
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/+-@".contains(&b));
    ok.then(|| name.to_string())
}

fn key_of(candidate: &Candidate) -> String {
    match candidate {
        Candidate::Cli(c) => format!("cli:{}", c.r#type),
        Candidate::Http(h) => format!("server:{}", h.r#type),
    }
}

fn used_before(candidate: &Candidate, stored: &[Runner]) -> bool {
    stored.iter().any(|r| match (r, candidate) {
        (Runner::Cli(r), Candidate::Cli(c)) => r.r#type == c.r#type,
        (Runner::Http(r), Candidate::Http(h)) => r.r#type == h.r#type,
        _ => false,
    })
}

/// What the setup window lists, in its order: what the person already used with this app, then
/// local model servers, then CLI agents (detection's order within each). A server with no model is
/// not offered — there is nothing to talk to yet — and one address found under several presets
/// (several share port 8080) is offered once.
pub fn offers(found: &[Candidate], stored: &[Runner]) -> Vec<Offer> {
    let mut seen_addresses: Vec<&str> = Vec::new();
    let mut list: Vec<Offer> = Vec::new();
    for candidate in found {
        let offer = match candidate {
            Candidate::Cli(c) => Offer {
                key: key_of(candidate),
                kind: "cli",
                name: c.display_name.clone(),
                version: c.version_output.as_deref().and_then(runners::safe_version).map(str::to_string),
                models: 0,
                model_names: Vec::new(),
                needs_key: false,
                used_before: used_before(candidate, stored),
            },
            Candidate::Http(h) => {
                if (h.models.is_empty() && !h.needs_key) || seen_addresses.contains(&h.base_url.as_str()) {
                    continue;
                }
                seen_addresses.push(&h.base_url);
                Offer {
                    key: key_of(candidate),
                    kind: "server",
                    name: h.display_name.clone(),
                    version: None,
                    models: h.models.len(),
                    model_names: h.models.iter().filter_map(|m| shown_name(m)).take(OFFER_NAMES).collect(),
                    needs_key: h.needs_key,
                    used_before: used_before(candidate, stored),
                }
            }
        };
        if !list.iter().any(|o| o.key == offer.key) {
            list.push(offer);
        }
    }
    let rank = |o: &Offer| (!o.used_before, o.kind != "server");
    list.sort_by_key(rank);
    list
}

/// Registers what detection found under `key` (from `found`, never from the page), picks its
/// model (a server's first) and makes it the default for conversations. A runner of the same type
/// at the same program or address that is already registered is used rather than added twice.
/// Answers its id.
pub async fn use_found(ctx: &SharedRuntime, key: &str, found: &[Candidate]) -> Result<String, IpcError> {
    let candidate = found
        .iter()
        .find(|c| key_of(c) == key)
        .ok_or_else(|| error(codes::NOT_FOUND, format!("{key} is not found any more")))?;
    let stored = runners::load(ctx.as_ref()).await.map_err(failed)?;
    let (runner, model) = match candidate {
        Candidate::Http(h) if h.needs_key => return Err(error(codes::NEEDS_KEY, &h.display_name)),
        Candidate::Http(h) => {
            let runner = Runner::Http(HttpRunner {
                r#type: h.r#type.clone(),
                name: h.display_name.clone(),
                base_url: h.base_url.clone(),
                models: h.models.clone(),
                ..Default::default()
            });
            (runner, h.models.first().cloned())
        }
        Candidate::Cli(c) => {
            let runner = Runner::Cli(CliRunner {
                r#type: c.r#type.clone(),
                name: c.display_name.clone(),
                binary: c.binary_path.clone(),
                stdin_mode: "stdin".into(),
                cwd_required: true,
                ..Default::default()
            });
            // The CLI's own default model: nothing is picked for it.
            (runner, None)
        }
    };
    let existing = stored.iter().find(|r| match (r, &runner) {
        (Runner::Cli(a), Runner::Cli(b)) => a.r#type == b.r#type && a.binary == b.binary,
        (Runner::Http(a), Runner::Http(b)) => a.r#type == b.r#type && a.base_url == b.base_url,
        _ => false,
    });
    let id = match existing {
        Some(r) => r.id().to_string(),
        None => runners::add_runner(ctx, crate::runtime::origins::BUNDLED_ORIGIN, runner)
            .await
            .map_err(failed)?
            .id()
            .to_string(),
    };
    // As the settings window's adopt does: a CLI gets the models it can be asked for. Having none
    // is no failure of the setup.
    if let Candidate::Cli(_) = candidate {
        if let Ok(models) = crate::runtime::accounts::manage::models(ctx.as_ref(), &id).await {
            if !models.is_empty() {
                let _ = crate::runtime::accounts::manage::set_models(ctx.as_ref(), &id, models).await;
            }
        }
    }
    if let Some(model) = model {
        crate::runtime::accounts::manage::set_defaults_with_model(ctx.as_ref(), &id, None, None, Some(model))
            .await
            .map_err(|e| failed(e.message()))?;
    }
    make_default(ctx.as_ref(), &id).await?;
    Ok(id)
}

// ---------- The built-in model ----------

/// Makes the built-in model's runner (`localmodel::RUNNER_TYPE`, the record the module writes once
/// a model is selected) the default for conversations. `NOT_FOUND` while none is selected. Answers
/// its id.
pub async fn use_built_in(ctx: &dyn RuntimeContext) -> Result<String, IpcError> {
    let stored = runners::load(ctx).await.map_err(failed)?;
    let id = stored
        .iter()
        .find(|r| matches!(r, Runner::Http(h) if h.r#type == crate::localmodel::RUNNER_TYPE))
        .map(|r| r.id().to_string())
        .ok_or_else(|| error(codes::NOT_FOUND, "no built-in model is selected"))?;
    make_default(ctx, &id).await?;
    Ok(id)
}

/// The default for conversations: what the settings window's "use by default" writes
/// (`defaultRunnerId`, the role choices cleared).
pub async fn make_default(ctx: &dyn RuntimeContext, id: &str) -> Result<(), IpcError> {
    let mut settings = crate::runtime::sessions::load_settings(ctx).await.map_err(failed)?;
    settings.default_runner_id = Some(id.to_string());
    settings.roles = None;
    crate::runtime::sessions::save_settings(ctx, settings).await.map_err(failed)
}

#[cfg(test)]
mod tests;
