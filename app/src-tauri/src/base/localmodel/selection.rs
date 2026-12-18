//! The models this app added — each one runs under its own server, as many at once as RAM holds —
//! kept in this app's `localmodel/state.json` (0600, written whole to a temporary name and renamed).
//! The first is the default: the runner's first model. A file the module downloaded into the shared
//! `models/` folder belongs to the model it was downloaded for, and goes with it.
//!
//! Three kinds: `pinned` (a catalog entry, downloaded), `hub` (a Hugging Face file fetched on a
//! click, downloaded against the size and SHA-256 the API gave for a fixed commit) and `found` (a
//! GGUF another program keeps on this computer, or the user picked, run where it is: never copied,
//! changed or deleted). The path of a found file is kept here and nowhere a page can read it. A found
//! Ollama model in its MLX form keeps its manifest's path, its store and its name there, and runs
//! on the MLX engine.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::catalog::{self, EngineKind, Model};
use super::install::{self, Layout};
use super::{hub, machine};

pub(crate) const STATE_FILE: &str = "state.json";
/// 1 held one `selected` model and one `downloaded` file; 2 holds the list.
const VERSION: u32 = 2;
/// More models than anyone keeps at hand.
pub const MAX_MODELS: usize = 32;
const MAX_SLUG: usize = 64;
const MAX_LABEL: usize = 120;
/// More than any state the module writes.
const MAX_STATE_BYTES: u64 = 256 << 10;
/// LoRA adapters on one model: more than anyone switches between.
pub const MAX_ADAPTERS: usize = 8;
/// An adapter's alias: its model's, then `.lora-<slug>-<8 hex>`. A new one is kept to
/// [`NEW_ADAPTER_ALIAS`], what a model name may be elsewhere (`ids::ModelName`).
const MAX_ADAPTER_ALIAS: usize = 160;
const NEW_ADAPTER_ALIAS: usize = 127;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Pinned,
    Found,
    Hub,
}

/// What a found file was when it was chosen: a launch runs it only while it still is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp {
    /// Not the device: an external volume mounted again may get another number.
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
}

impl Stamp {
    #[cfg(unix)]
    pub fn of(md: &std::fs::Metadata) -> Stamp {
        use std::os::unix::fs::MetadataExt;
        Stamp { ino: md.ino(), size: md.len(), mtime: md.mtime(), mtime_nsec: md.mtime_nsec() }
    }

    /// On Windows the file index is not in `Metadata` (unstable in std): `ino` is the creation
    /// time instead, which a file replaced by another under the same name does not keep, and the
    /// last-write time is in 100 ns ticks since 1601.
    #[cfg(windows)]
    pub fn of(md: &std::fs::Metadata) -> Stamp {
        use std::os::windows::fs::MetadataExt;
        let written = md.last_write_time();
        Stamp {
            ino: md.creation_time(),
            size: md.len(),
            mtime: (written / 10_000_000) as i64,
            mtime_nsec: (written % 10_000_000) as i64 * 100,
        }
    }
}

/// An Ollama model the MLX engine runs: the store it is in (canonical) and the name Ollama knows it by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaRef {
    pub store: PathBuf,
    pub name: String,
}

impl OllamaRef {
    /// What Ollama's names are made of: `[host/][namespace/]model:tag`, no more than 300 characters.
    fn shaped(&self) -> bool {
        let name_shaped = (3..=300).contains(&self.name.len())
            && self.name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
            && self.name.as_bytes()[0].is_ascii_alphanumeric()
            && self.name.contains(':')
            && !self.name.contains("..")
            && !self.name.contains("//");
        name_shaped && plain_absolute(&self.store)
    }
}

/// An absolute path of plain parts: no `.`, `..` or NUL (on Windows, a drive first).
fn plain_absolute(path: &Path) -> bool {
    let mut parts = path.components().peekable();
    let _drive = parts.next_if(|c| {
        matches!(c, std::path::Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    });
    path.is_absolute()
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && parts.next() == Some(std::path::Component::RootDir)
        && parts.all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Where a hub file came from, as the API said at fetch time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubPin {
    pub repo: String,
    pub commit: String,
    pub sha256: String,
    pub license: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub kind: Kind,
    /// The server's `--alias` and the runner's one model name.
    pub alias: String,
    pub label: String,
    /// Found: the canonical path of the file, where it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Pinned and hub: the file's name in `models/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub bytes: u64,
    pub ctx: u32,
    /// Whether the loaded model takes tools, as its server said (`/props`). `None` until it ran.
    #[serde(default)]
    pub tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubPin>,
    /// Found: which program's store it is in (`ollama`, `lmstudio`, `huggingface`, `llamacpp`,
    /// `picked`); hub: the repository; pinned: `pinned`.
    pub source: String,
    /// Found in Ollama's store in its MLX form: run by the MLX engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ollama: Option<OllamaRef>,
    /// The LoRA adapters added to it (llama.cpp only): its server loads them all, and a turn that
    /// names an adapter's alias runs with that one on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<Adapter>,
}

/// A LoRA adapter added to a model: a small GGUF (`general.type` `adapter`) of the model's
/// architecture. `hub`: downloaded from Hugging Face into the shared `models/` like a model's file,
/// and deleted with it unless another app or model uses it. `found`: a file the user picked, run
/// where it is and never deleted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Adapter {
    pub kind: Kind,
    /// The model name a conversation picks it by: [`adapter_alias`].
    pub alias: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubPin>,
    /// Hub: the repository; found: `picked`.
    pub source: String,
    /// Its `general.architecture`, which was the model's when it was added.
    pub arch: String,
}

impl Adapter {
    /// Whether the file is in the module's own folder.
    pub fn is_ours(&self) -> bool {
        self.kind == Kind::Hub
    }

    /// `self` as `state.json` may hold it for model `model`, or `None`.
    fn checked(mut self, model: &str) -> Option<Adapter> {
        let alias_shaped = self.alias.len() <= MAX_ADAPTER_ALIAS
            && self.alias.strip_prefix(model).and_then(|rest| rest.strip_prefix(".lora-")).is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
            });
        let kind_shaped = match self.kind {
            Kind::Hub => {
                let pin = self.hub.as_ref()?;
                hub::pin_shaped(&pin.repo, &pin.commit, &pin.sha256, &pin.license)
                    && self.file.as_deref() == Some(hub_file(&pin.sha256).as_str())
                    && self.source == pin.repo
                    && self.path.is_none()
                    && self.stamp.is_none()
            }
            Kind::Found => {
                plain_absolute(self.path.as_deref()?) && self.stamp.is_some() && self.file.is_none() && self.hub.is_none() && self.source == "picked"
            }
            Kind::Pinned => false,
        };
        self.label = crate::runtime::confirm_window::visible(&self.label).chars().take(MAX_LABEL).collect();
        (alias_shaped && kind_shaped && hub::arch_shaped(&self.arch) && self.bytes > 0 && !self.label.trim().is_empty()).then_some(self)
    }
}

/// `<model>.lora-<slug of the adapter's name>-<8 hex of its SHA-256 (hub) or path (found)>`: the
/// model's alias first, so a conversation's model list says what it runs on.
pub fn adapter_alias(model: &str, name: &str, unique: &[u8]) -> String {
    let digest = Sha256::digest(unique);
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    let mut name = slug(name);
    // `.lora-`, `-` and the hex take 15.
    name.truncate(40.min(NEW_ADAPTER_ALIAS.saturating_sub(model.len() + 15)).max(1));
    format!("{model}.lora-{}-{hex}", name.trim_end_matches(['.', '_', '-']))
}

impl Selection {
    pub fn pinned(model: &Model) -> Selection {
        Selection {
            kind: Kind::Pinned,
            alias: model.id.into(),
            label: model.label.into(),
            path: None,
            file: Some(model.file.into()),
            bytes: model.bytes,
            ctx: model.ctx_size,
            tools: None,
            stamp: None,
            hub: None,
            source: "pinned".into(),
            ollama: None,
            adapters: Vec::new(),
        }
    }

    /// Adapter `alias` of this model, with its place in the list (its number in a request's `lora`).
    pub fn adapter(&self, alias: &str) -> Option<(usize, &Adapter)> {
        self.adapters.iter().enumerate().find(|(_, a)| a.alias == alias)
    }

    /// The engine that runs it.
    pub fn engine(&self) -> EngineKind {
        if self.ollama.is_some() { EngineKind::Mlx } else { EngineKind::Llama }
    }

    /// Whether the file is in the module's own folder (it is deleted on removal).
    pub fn is_ours(&self) -> bool {
        self.kind != Kind::Found
    }

    /// `self` as `state.json` may hold it, or `None`: a file can be edited by hand or damaged, and a
    /// selection that is not exactly the shape the module writes is dropped, not half used. The
    /// label is cleaned as text shown to a person.
    fn checked(mut self) -> Option<Selection> {
        let alias_shaped = (1..=96).contains(&self.alias.len())
            && self.alias.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
            && self.alias.as_bytes()[0].is_ascii_alphanumeric();
        let ctx_shaped = (machine::MIN_CONTEXT..=16384).contains(&(self.ctx as u64));
        let kind_shaped = match self.kind {
            Kind::Pinned => {
                let model = catalog::model(&self.alias)?;
                self.file.as_deref() == Some(model.file)
                    && self.bytes == model.bytes
                    && self.source == "pinned"
                    && self.path.is_none()
                    && self.hub.is_none()
                    && self.ollama.is_none()
            }
            Kind::Hub => {
                let pin = self.hub.as_ref()?;
                hub::pin_shaped(&pin.repo, &pin.commit, &pin.sha256, &pin.license)
                    && self.alias == hub_alias(&pin.repo, &pin.sha256)
                    && self.file.as_deref() == Some(hub_file(&pin.sha256).as_str())
                    && self.source == pin.repo
                    && self.path.is_none()
                    && self.ollama.is_none()
            }
            Kind::Found => {
                // On Windows a drive first (`C:` or, canonical, `\\?\C:`).
                plain_absolute(self.path.as_deref()?)
                    && self.ollama.as_ref().is_none_or(|o| o.shaped() && self.source == "ollama")
                    && self.alias.starts_with("local-")
                    && self.stamp.is_some()
                    && self.file.is_none()
                    && self.hub.is_none()
                    && ["ollama", "lmstudio", "huggingface", "llamacpp", "picked"].contains(&self.source.as_str())
            }
        };
        self.label = crate::runtime::confirm_window::visible(&self.label).chars().take(MAX_LABEL).collect();
        // An adapter not of the module's shape is dropped, not the model; none on the MLX engine.
        let alias = self.alias.clone();
        let mut adapters: Vec<Adapter> = Vec::new();
        for a in std::mem::take(&mut self.adapters).into_iter().filter_map(|a| a.checked(&alias)) {
            if self.ollama.is_none() && adapters.len() < MAX_ADAPTERS && adapters.iter().all(|b| b.alias != a.alias) {
                adapters.push(a);
            }
        }
        self.adapters = adapters;
        (alias_shaped && ctx_shaped && kind_shaped && self.bytes > 0 && !self.label.trim().is_empty()).then_some(self)
    }

    /// Whether the model takes tools: what its server said, else a catalog entry's own value.
    pub fn takes_tools(&self) -> Option<bool> {
        self.tools.or_else(|| (self.kind == Kind::Pinned).then(|| catalog::model(&self.alias).is_some_and(|m| m.tools)))
    }
}

/// A download under way or stopped part-way (`localmodel_cancel`), kept so it goes on after a
/// restart without the live list: what it makes the selection and, for a hub file, its name in the
/// repository (with the pin, all its address and check need).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paused {
    pub target: Selection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

impl Paused {
    /// The id a page knows it by: the catalog id, or the hub id of its repository, commit and file.
    pub fn id(&self) -> String {
        match (&self.target.hub, &self.remote) {
            (Some(pin), Some(remote)) => hub::id_of(&pin.repo, &pin.commit, remote),
            _ => self.target.alias.clone(),
        }
    }

    /// `self` as `state.json` may hold it: a pinned or hub selection of the module's shape, a hub
    /// one with a file name the list would have taken.
    fn checked(self) -> Option<Paused> {
        let target = self.target.checked()?;
        let shaped = match target.kind {
            Kind::Pinned => self.remote.is_none(),
            Kind::Hub => self.remote.as_deref().is_some_and(hub::file_shaped),
            Kind::Found => false,
        };
        shaped.then_some(Paused { target, remote: self.remote })
    }
}

/// What `state.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Chosen {
    /// The models added, one an alias, the default first.
    pub models: Vec<Selection>,
    /// The download whose `.part` is in `models/`, once one started and until it is done or
    /// discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
}

impl Chosen {
    /// The default model: the runner's first.
    pub fn first(&self) -> Option<&Selection> {
        self.models.first()
    }

    pub fn get(&self, alias: &str) -> Option<&Selection> {
        self.models.iter().find(|s| s.alias == alias)
    }

    /// The model `alias` names — itself, or one of its adapters — and that adapter's place.
    pub fn resolve(&self, alias: &str) -> Option<(&Selection, Option<usize>)> {
        self.models.iter().find_map(|s| {
            if s.alias == alias {
                return Some((s, None));
            }
            s.adapter(alias).map(|(i, _)| (s, Some(i)))
        })
    }

    /// Every name a conversation may pick: each model, then its adapters; the default first.
    pub fn aliases(&self) -> Vec<String> {
        self.models.iter().flat_map(|s| std::iter::once(s.alias.clone()).chain(s.adapters.iter().map(|a| a.alias.clone()))).collect()
    }

    /// `model` added — in place of one of the same alias, whose adapters it keeps — and made the
    /// default.
    pub fn add(&mut self, mut model: Selection) {
        if let Some(before) = self.models.iter().position(|s| s.alias == model.alias) {
            let before = self.models.remove(before);
            if model.adapters.is_empty() && model.ollama.is_none() {
                model.adapters = before.adapters;
            }
        }
        self.models.insert(0, model);
        self.models.truncate(MAX_MODELS);
    }

    /// The shared model files this app uses — the added models' and the one a paused download
    /// makes — which its marker lists so no other app deletes them.
    pub fn shared_files(&self) -> Vec<&str> {
        let paused = self.paused.as_ref().map(|p| &p.target);
        let models = self.models.iter().chain(paused).filter(|s| s.is_ours()).filter_map(|s| s.file.as_deref());
        models.chain(self.adapter_files()).collect()
    }

    /// The module's own adapter files the added models use.
    pub fn adapter_files(&self) -> impl Iterator<Item = &str> {
        self.models.iter().flat_map(|s| &s.adapters).filter(|a| a.is_ours()).filter_map(|a| a.file.as_deref())
    }

    /// What the marker says of the added Hugging Face files, for other Ari apps to add them too.
    pub fn shared_hub(&self) -> Vec<(&str, install::SharedHub)> {
        self.models
            .iter()
            .filter(|s| s.kind == Kind::Hub)
            .filter_map(|s| Some((s.file.as_deref()?, install::SharedHub { label: s.label.clone(), bytes: s.bytes, hub: s.hub.clone()? })))
            .collect()
    }
}

#[derive(Serialize)]
struct Saved<'a> {
    version: u32,
    #[serde(flatten)]
    chosen: &'a Chosen,
}

/// `state.json` of either version.
#[derive(Deserialize)]
struct Read {
    version: u32,
    #[serde(default)]
    models: Vec<Selection>,
    /// Version 1.
    #[serde(default)]
    selected: Option<Selection>,
    /// Version 1.
    #[serde(default)]
    downloaded: Option<Selection>,
    #[serde(default)]
    paused: Option<Paused>,
}

impl Read {
    /// The list: version 1's selection first, then its downloaded file when that was another model.
    /// Entries not of the module's shape are dropped, and a second one of an alias.
    fn chosen(self) -> Option<Chosen> {
        let listed = match self.version {
            1 => self.selected.into_iter().chain(self.downloaded.filter(Selection::is_ours)).collect(),
            VERSION => self.models,
            _ => return None,
        };
        let mut models: Vec<Selection> = Vec::new();
        for s in listed.into_iter().filter_map(Selection::checked) {
            if models.len() < MAX_MODELS && models.iter().all(|m| m.alias != s.alias) {
                models.push(s);
            }
        }
        Some(Chosen { models, paused: self.paused.and_then(Paused::checked) })
    }
}

/// `[a-z0-9._-]`, starting with a letter or digit, at most 64 characters; `model` when nothing is
/// left.
pub fn slug(text: &str) -> String {
    let mapped: String = text
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .skip_while(|c| !c.is_ascii_alphanumeric())
        .take(MAX_SLUG)
        .collect();
    if mapped.is_empty() { "model".into() } else { mapped }
}

/// `hf-<slug of the repository>-<8 hex of the file's SHA-256>`: one alias a file, so another file
/// of the same repository is another model.
pub fn hub_alias(repo: &str, sha256: &str) -> String {
    format!("hf-{}-{}", slug(repo), &sha256[..8])
}

/// The name a hub download gets in `models/`: `hub-<16 hex of its SHA-256>.gguf`.
pub fn hub_file(sha256: &str) -> String {
    format!("hub-{}.gguf", &sha256[..16])
}

pub fn is_hub_file(name: &str) -> bool {
    name.strip_prefix("hub-").and_then(|n| n.strip_suffix(".gguf")).is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// `local-<slug of the file's stem>-<8 hex of the SHA-256 of its canonical path>`.
pub fn found_alias(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("local-{}-{hex}", slug(&stem))
}

/// `local-<slug of the Ollama name>-<8 hex of the manifest's path>`: the alias of an Ollama MLX model.
pub fn ollama_alias(name: &str, path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("local-{}-{hex}", slug(name))
}

/// The state: `state.json` when there is one, else what an install from before it implies — a
/// catalog file in `models/` — and nothing else is touched.
pub fn load(layout: &Layout) -> Chosen {
    let path = layout.root().join(STATE_FILE);
    if let Ok(md) = std::fs::symlink_metadata(&path) {
        let read = (md.is_file() && md.len() <= MAX_STATE_BYTES).then(|| std::fs::read(&path).ok()).flatten();
        match read.and_then(|bytes| serde_json::from_slice::<Read>(&bytes).ok()).and_then(Read::chosen) {
            Some(chosen) => return chosen,
            None => eprintln!("[localmodel] state.json 을 읽지 못해 아무 모델도 고르지 않은 것으로 봅니다"),
        }
        return Chosen::default();
    }
    match layout.installed_model() {
        Some(model) => Chosen { models: vec![Selection::pinned(model)], paused: None },
        None => Chosen::default(),
    }
}

pub fn save(layout: &Layout, chosen: &Chosen) -> Result<(), String> {
    use std::io::Write;
    crate::storage::create_private_dir(layout.root()).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(&Saved { version: VERSION, chosen }).map_err(|e| e.to_string())?;
    let temp = layout.root().join(format!(".{STATE_FILE}.{}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&temp)
        .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&temp, layout.root().join(STATE_FILE)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map_err(|e| format!("내장 모델의 상태를 저장하지 못했습니다: {e}"))?;
    // The marker follows the state; one that could not be written leaves the state as saved.
    if let Err(e) = install::write_marker(layout, &chosen.shared_files(), &chosen.shared_hub()) {
        eprintln!("[localmodel] {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::localmodel::catalog::MODELS;

    /// A model's adapters are saved and read back with it — the module's own file named in the
    /// marker, a picked one not — and an adapter not of the module's shape is dropped, not the model.
    #[test]
    fn adapters_are_kept_with_their_model_and_a_tampered_one_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let mut model = Selection::pinned(&MODELS[0]);
        let sha = "ab".repeat(32);
        let pin = HubPin { repo: "someone/Ko-LoRA".into(), commit: "c".repeat(40), sha256: sha.clone(), license: "apache-2.0".into() };
        let hub_adapter = Adapter {
            kind: Kind::Hub,
            alias: adapter_alias(&model.alias, "Ko LoRA", sha.as_bytes()),
            label: "Ko LoRA".into(),
            path: None,
            file: Some(hub_file(&sha)),
            bytes: 10,
            stamp: None,
            hub: Some(pin.clone()),
            source: pin.repo.clone(),
            arch: "gemma3".into(),
        };
        let picked = Adapter {
            kind: Kind::Found,
            alias: adapter_alias(&model.alias, "mine", b"/x/mine.gguf"),
            label: "mine".into(),
            path: Some("/x/mine.gguf".into()),
            file: None,
            bytes: 10,
            stamp: Some(Stamp { ino: 1, size: 10, mtime: 1, mtime_nsec: 0 }),
            hub: None,
            source: "picked".into(),
            arch: "gemma3".into(),
        };
        let others = Adapter { alias: "someone-else.lora-mine-00000000".into(), ..picked.clone() };
        let bad_arch = Adapter { alias: adapter_alias(&model.alias, "b", b"b"), arch: "Bad Arch".into(), ..picked.clone() };
        let relative = Adapter { alias: adapter_alias(&model.alias, "c", b"c"), path: Some("../c.gguf".into()), ..picked.clone() };
        assert!(hub_adapter.alias.starts_with(&format!("{}.lora-ko-lora-", model.alias)), "{}", hub_adapter.alias);
        model.adapters = vec![hub_adapter.clone(), picked.clone(), others, bad_arch, relative];
        save(&layout, &Chosen { models: vec![model.clone()], paused: None }).unwrap();

        let chosen = load(&layout);
        assert_eq!(chosen.models[0].adapters, [hub_adapter.clone(), picked.clone()]);
        assert_eq!(chosen.aliases(), [model.alias.clone(), hub_adapter.alias.clone(), picked.alias.clone()]);
        let (sel, at) = chosen.resolve(&picked.alias).unwrap();
        assert_eq!((sel.alias.as_str(), at), (model.alias.as_str(), Some(1)));
        assert_eq!(chosen.resolve(&model.alias).map(|(_, at)| at), Some(None));
        assert!(chosen.resolve("nothing").is_none());
        assert_eq!(chosen.shared_files(), [MODELS[0].file, hub_file(&sha).as_str()], "a picked file is no file of the module's");
        assert!(chosen.shared_hub().iter().all(|(f, _)| *f != hub_file(&sha)), "other apps do not list an adapter as a model");

        // The same model added again keeps its adapters.
        let mut again = chosen.clone();
        again.add(Selection::pinned(&MODELS[0]));
        assert_eq!(again.models[0].adapters, chosen.models[0].adapters);

        // However long the model's alias, a new adapter's is a model name elsewhere too.
        let long = format!("local-{}-0123abcd", "x".repeat(64));
        let alias = adapter_alias(&long, &"y".repeat(80), b"z");
        assert!(alias.len() <= 127 && alias.starts_with(&format!("{long}.lora-")), "{alias}");
        let adapter = Adapter { alias, ..picked.clone() };
        assert!(adapter.clone().checked(&long).is_some());
    }

    #[test]
    fn slugs_and_aliases_keep_to_their_alphabet() {
        assert_eq!(slug("ggml-org/Qwen3-4B-GGUF"), "ggml-org-qwen3-4b-gguf");
        assert_eq!(slug("..-_Gemma 3 · 4B"), "gemma-3---4b");
        assert_eq!(slug("\u{202e}evil"), "evil");
        assert_eq!(slug("--"), "model");
        assert_eq!(slug(&"a".repeat(100)).len(), 64);
        assert_eq!(hub_alias("unsloth/Qwen3-4B-GGUF", &"0123456789abcdef".repeat(4)), "hf-unsloth-qwen3-4b-gguf-01234567");
        assert_eq!(hub_file(&"0123456789abcdef".repeat(4)), "hub-0123456789abcdef.gguf");
        assert!(is_hub_file("hub-0123456789abcdef.gguf") && !is_hub_file("hub-0123456789ABCDEF.gguf") && !is_hub_file("hub-../x.gguf"));
        let alias = found_alias(Path::new("/Users/x/.lmstudio/models/a/b/Gemma-3-4B-Q4_K_M.gguf"));
        assert!(alias.starts_with("local-gemma-3-4b-q4_k_m-") && alias.len() == "local-gemma-3-4b-q4_k_m-".len() + 8, "{alias}");
        assert_ne!(alias, found_alias(Path::new("/Users/x/other/Gemma-3-4B-Q4_K_M.gguf")), "another place, another alias");
    }

    #[test]
    fn the_state_is_saved_owner_only_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        assert_eq!(load(&layout), Chosen::default());
        let chosen = Chosen { models: vec![found(), Selection::pinned(&MODELS[1]), mlx()], paused: Some(Paused { target: hub(), remote: Some("Qwen3-4B-Q4_K_M.gguf".into()) }) };
        save(&layout, &chosen).unwrap();
        assert_eq!(load(&layout), chosen);
        let path = layout.root().join(STATE_FILE);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(layout.root()).unwrap().count(), 1, "no temporary file left");

        std::fs::write(&path, r#"{"version":99}"#).unwrap();
        assert_eq!(load(&layout), Chosen::default(), "another version is not read");
    }

    /// A found file's path: absolute on this platform.
    const ABSOLUTE: &str = if cfg!(windows) { r"\\?\C:\tmp\x.gguf" } else { "/tmp/x.gguf" };

    fn found() -> Selection {
        Selection {
            kind: Kind::Found,
            alias: found_alias(Path::new(ABSOLUTE)),
            label: "x".into(),
            path: Some(ABSOLUTE.into()),
            file: None,
            bytes: 3,
            ctx: 8192,
            tools: Some(false),
            stamp: Some(Stamp { ino: 2, size: 3, mtime: 4, mtime_nsec: 5 }),
            hub: None,
            source: "picked".into(),
            ollama: None,
            adapters: Vec::new(),
        }
    }

    fn mlx() -> Selection {
        let store = if cfg!(windows) { r"\\?\C:\o" } else { "/o" };
        Selection {
            alias: ollama_alias("qwen3.8:27b", Path::new(ABSOLUTE)),
            source: "ollama".into(),
            ollama: Some(OllamaRef { store: store.into(), name: "qwen3.8:27b".into() }),
            adapters: Vec::new(),
            ..found()
        }
    }

    fn hub() -> Selection {
        let sha = "ab".repeat(32);
        Selection {
            kind: Kind::Hub,
            alias: hub_alias("ggml-org/Qwen3-4B-GGUF", &sha),
            label: "Qwen3-4B".into(),
            path: None,
            file: Some(hub_file(&sha)),
            bytes: 1 << 30,
            ctx: 16384,
            tools: None,
            stamp: None,
            hub: Some(HubPin { repo: "ggml-org/Qwen3-4B-GGUF".into(), commit: "c".repeat(40), sha256: sha, license: "apache-2.0".into() }),
            source: "ggml-org/Qwen3-4B-GGUF".into(),
            ollama: None,
            adapters: Vec::new(),
        }
    }

    /// A `state.json` edited by hand or damaged: a selection not exactly of the module's shape is
    /// dropped whole; a label is cleaned.
    #[test]
    fn a_tampered_state_is_dropped_not_half_used() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let kept = |s: Selection| {
            save(&layout, &Chosen { models: vec![s], paused: None }).unwrap();
            load(&layout).models.pop()
        };
        assert!(kept(found()).is_some() && kept(hub()).is_some() && kept(Selection::pinned(&MODELS[0])).is_some());
        assert_eq!(kept(mlx()).map(|s| s.engine()), Some(EngineKind::Mlx));
        let with_name = |name: &str| {
            let mut m = mlx();
            m.ollama.as_mut().unwrap().name = name.into();
            m
        };
        let cases: Vec<(&str, Selection)> = vec![
            ("an alias starting with -", Selection { alias: "-local-x".into(), ..found() }),
            ("an alias in capitals", Selection { alias: "local-X".into(), ..found() }),
            ("a relative path", Selection { path: Some("tmp/x.gguf".into()), ..found() }),
            ("a path with ..", Selection { path: Some("/tmp/../etc/x.gguf".into()), ..found() }),
            ("a path with NUL", Selection { path: Some("/tmp/x\0y.gguf".into()), ..found() }),
            ("a found model with a file of ours", Selection { file: Some("a.gguf".into()), ..found() }),
            ("no stamp", Selection { stamp: None, ..found() }),
            ("another source", Selection { source: "elsewhere".into(), ..found() }),
            ("a context of 0", Selection { ctx: 0, ..found() }),
            ("an MLX model not from Ollama", Selection { source: "lmstudio".into(), ..mlx() }),
            ("an MLX model with a relative store", {
                let mut m = mlx();
                m.ollama.as_mut().unwrap().store = "o".into();
                m
            }),
            ("an Ollama name with ..", with_name("../x:1")),
            ("an Ollama name with a space", with_name("a b:1")),
            ("an Ollama name with no tag", with_name("qwen")),
            ("an MLX pinned model", Selection { ollama: mlx().ollama, ..Selection::pinned(&MODELS[0]) }),
            ("a huge context", Selection { ctx: 1 << 20, ..found() }),
            ("a pinned file of another name", Selection { file: Some("../x.gguf".into()), ..Selection::pinned(&MODELS[0]) }),
            ("a pinned model of another size", Selection { bytes: 1, ..Selection::pinned(&MODELS[0]) }),
            ("an unknown pinned id", Selection { alias: "gemma-9".into(), ..Selection::pinned(&MODELS[0]) }),
            ("a hub file of another name", Selection { file: Some("hub-../../x.gguf".into()), ..hub() }),
            ("a hub repository off the list", {
                let mut h = hub();
                h.hub.as_mut().unwrap().repo = "evil/Qwen3-4B-GGUF".into();
                h
            }),
            ("a hub hash out of shape", {
                let mut h = hub();
                h.hub.as_mut().unwrap().sha256 = "ZZ".repeat(32);
                h
            }),
            ("a blank label", Selection { label: " ".into(), ..found() }),
        ];
        for (what, selection) in cases {
            assert_eq!(kept(selection), None, "{what}");
        }
        let long = kept(Selection { label: format!("\u{202e}{}", "a".repeat(500)), ..found() }).unwrap();
        assert!(long.label.starts_with("⟨U+202E⟩") && long.label.chars().count() == MAX_LABEL, "{}", long.label);
        // One bad entry drops itself, not the list; a second of an alias is dropped.
        save(&layout, &Chosen { models: vec![found(), Selection { ctx: 0, ..hub() }, Selection::pinned(&MODELS[0]), found()], paused: None }).unwrap();
        assert_eq!(load(&layout).models.iter().map(|s| s.kind).collect::<Vec<_>>(), [Kind::Found, Kind::Pinned]);
    }

    /// A paused download read back: a pinned one by its catalog id, a hub one by the id of its
    /// repository, commit and file; one not of the module's shape is dropped.
    #[test]
    fn a_tampered_paused_record_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let kept = |p: Paused| {
            save(&layout, &Chosen { paused: Some(p), ..Chosen::default() }).unwrap();
            load(&layout).paused
        };
        let remote = Some("Qwen3-4B-Q4_K_M.gguf".to_string());
        let good = Paused { target: hub(), remote: remote.clone() };
        assert_eq!(kept(good.clone()).map(|p| p.id()), Some(hub::id_of("ggml-org/Qwen3-4B-GGUF", &"c".repeat(40), "Qwen3-4B-Q4_K_M.gguf")));
        assert_eq!(kept(Paused { target: Selection::pinned(&MODELS[0]), remote: None }).map(|p| p.id()), Some("gemma-4-e2b".to_string()));
        let cases: Vec<(&str, Paused)> = vec![
            ("a hub file with no name", Paused { remote: None, ..good.clone() }),
            ("a hub file name with a path", Paused { remote: Some("../x/Qwen3-4B-Q4_K_M.gguf".into()), ..good.clone() }),
            ("a hub file name that is no GGUF", Paused { remote: Some("Qwen3-4B-Q4_K_M.bin".into()), ..good.clone() }),
            ("a pinned model with a remote name", Paused { target: Selection::pinned(&MODELS[0]), remote: remote.clone() }),
            ("a pinned model of another size", Paused { target: Selection { bytes: 1, ..Selection::pinned(&MODELS[0]) }, remote: None }),
            ("a found file", Paused { target: found(), remote: None }),
            ("a hub selection out of shape", Paused { target: Selection { file: Some("hub-../../x.gguf".into()), ..hub() }, remote }),
        ];
        for (what, paused) in cases {
            assert_eq!(kept(paused), None, "{what}");
        }
    }

    #[test]
    fn an_install_from_before_the_state_file_is_the_pinned_selection() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let e2b = &MODELS[0];
        let old = layout.root().join("models").join(e2b.file);
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::File::create(&old).unwrap().set_len(e2b.bytes).unwrap();
        let chosen = load(&layout);
        assert_eq!(chosen.models.iter().map(|s| (s.kind, s.alias.as_str())).collect::<Vec<_>>(), [(Kind::Pinned, "gemma-4-e2b")]);
        assert!(!layout.root().join(STATE_FILE).exists(), "nothing is written by reading");
        std::fs::create_dir_all(layout.models_dir()).unwrap();
        std::fs::rename(&old, layout.model_file(e2b)).unwrap();
        assert_eq!(load(&layout), Chosen::default(), "a file in the shared folder implies nothing: another app may have put it there");
        assert_eq!(chosen.models[0].takes_tools(), Some(true), "the catalog's value until the server says");
    }

    /// Version 1's one selection and one downloaded file become the list, the selection first; a
    /// downloaded file of the same model is one entry.
    #[test]
    fn a_state_of_version_1_becomes_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let write = |selected: &Selection, downloaded: &Selection| {
            let v1 = serde_json::json!({ "version": 1, "selected": selected, "downloaded": downloaded });
            std::fs::create_dir_all(layout.root()).unwrap();
            std::fs::write(layout.root().join(STATE_FILE), v1.to_string()).unwrap();
            load(&layout).models.into_iter().map(|s| s.alias).collect::<Vec<_>>()
        };
        let (e2b, e4b) = (Selection::pinned(&MODELS[0]), Selection::pinned(&MODELS[1]));
        assert_eq!(write(&e2b, &e2b), ["gemma-4-e2b"]);
        assert_eq!(write(&found(), &e4b), [found().alias, "gemma-4-e4b".to_string()]);
        let mut chosen = load(&layout);
        chosen.add(e4b.clone());
        assert_eq!(chosen.models.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["gemma-4-e4b", found().alias.as_str()], "added again: first, once");
        assert_eq!(chosen.shared_files(), [MODELS[1].file]);
    }
}
