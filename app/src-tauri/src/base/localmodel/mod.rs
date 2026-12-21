//! The optional `localmodel` module: a local model server the app runs with a key of its own each
//! launch — on a Unix socket only this user can reach, or on Windows on a loopback port checked to
//! be the server's own (`server`) — offered as an HTTP runner through
//! `runtime::managed_http`. Off by default; it needs no other module.
//!
//! The user adds models (`selection`) — as many as they like, the first the default — of three
//! kinds: a catalog entry (`catalog`) or a Hugging Face file from the live list (`hub`), downloaded
//! into the folder every Ari app of this user shares (`install`), or a GGUF another program keeps on
//! this computer or the user picked (`found`), run where it is. The settings window asks
//! (`commands`); while any model is added this module writes the one runner record of type
//! `localmodel` — the placeholder address, no key, the added models' aliases as its models, so a
//! conversation picks one like any runner's model. When a conversation calls that runner,
//! `managed_http::live` asks [`LocalModel`] where the model it named answers, which starts that
//! model's server (`server`). This module is the only way such a record comes and goes: the pages'
//! runner commands and the settings window's account commands can neither add, change nor remove
//! one.
//!
//! Adding a model starts nothing: `use` checks a found file (still the file it was, the engine in
//! place) and adds it as the default, and a download adds what it fetched. `use` of a model
//! already added makes it the default. A model's server starts only when a conversation's turn
//! first names it.
//!
//! Every added model has a server of its own (a [`Supervisor`] each, with its own run folder, pid
//! file and address: `install::Layout::slot_dir`), so several run at once — two sizes of one family,
//! one for a conversation and one for a helper, say. They start when a turn first asks for them,
//! one start at a time, and as many run as RAM holds (`machine::budget`): before a model starts,
//! the models asked for longest ago are stopped until it fits beside the rest. Two engines: llama.cpp's
//! `llama-server` for GGUF files, and on a Mac with Apple Silicon the MLX engine for the models
//! Ollama keeps for its MLX runner (fetched on the first `use` of one).

pub mod catalog;
pub mod commands;
pub mod found;
pub mod gguf;
pub mod hub;
pub mod install;
pub mod machine;
pub mod selection;
pub mod server;
#[cfg(windows)]
mod win;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use futures::future::BoxFuture;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::commands_settings::IpcError;
use crate::download::Pin;
use crate::runtime::managed_http::{self, Endpoint, ManagedHttp, PLACEHOLDER_BASE_URL};
use crate::runtime::runners::{self, HttpRunner, Runner};
use crate::runtime::{RuntimeContext, SharedRuntime};

use catalog::{EngineKind, ENGINE, MLX_ENGINE, MODELS};
use install::{InstallError, Layout};
use machine::{Choice, Machine};
use selection::{Adapter, Chosen, HubPin, Kind, Paused, Selection, Stamp};
use server::{Spec, State, Supervisor};

/// This module's runner type.
pub const RUNNER_TYPE: &str = "localmodel";
/// Its record's name.
const RECORD_NAME: &str = "내장 모델";
/// What must still be free on the disk once a download is done.
const SPARE_DISK: u64 = 1 << 30;
const GONE: &str = "모델 파일이 없어졌거나 바뀌었습니다 — 다시 검색하십시오.";
const PICK_TITLE: &str = "내장 모델로 쓸 GGUF 파일 선택";
const PICK_LORA_TITLE: &str = "모델에 추가할 LoRA 어댑터(GGUF) 파일 선택";

pub type SharedLocalModel = Arc<LocalModel>;

pub struct LocalModel {
    layout: Layout,
    /// A server each model, by alias: those a turn asked for.
    servers: Mutex<HashMap<String, Slot>>,
    /// One start at a time, so two never make room for themselves from the same free RAM.
    starting: tokio::sync::Mutex<()>,
    /// This computer's RAM, which the models running at once share (`machine::budget`).
    ram: AtomicU64,
    job: Mutex<Job>,
    cancel: AtomicBool,
    chosen: Mutex<Chosen>,
    found: Mutex<found::Cache>,
    hub: Mutex<hub::Cache>,
    /// One fetch of the live list at a time.
    hub_fetch: tokio::sync::Mutex<()>,
    /// Each added model's `general.architecture` (`None`: unreadable), read once from its file: a
    /// LoRA runs only on a model of its own.
    archs: Mutex<HashMap<String, Option<String>>>,
    /// Each added model's quantisation as its file's header says, read with its architecture:
    /// for a file whose name does not say it (an Ollama blob).
    quants: Mutex<HashMap<String, &'static str>>,
}

/// One model's server.
struct Slot {
    server: Arc<Supervisor>,
    /// What it takes of RAM while it runs (`machine::need`).
    need: u64,
    /// When a turn last asked for it: the one asked for longest ago makes room first.
    used: Instant,
}

/// One download, removal or addition at a time.
#[derive(Default)]
struct Job {
    busy: bool,
    progress: Option<Progress>,
    /// Why the last download or addition failed, until the next one or a stop.
    failure: Option<String>,
    /// A candidate is being added (`use`), not downloaded.
    adding: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum What {
    Engine,
    Model,
    Adapter,
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    what: What,
    received: u64,
    total: u64,
    /// The bytes kept from an earlier run are being checked: `received` of `total` of them.
    checking: bool,
}

/// Where the built-in model stands, for the settings window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Phase {
    Unsupported,
    Absent,
    /// `checking`: what an earlier run kept is read back before the download goes on; `received`
    /// of `total` of it.
    Downloading { what: What, received: u64, total: u64, checking: bool },
    Ready,
    Starting,
    Running,
    Failed { message: String },
}

/// `localmodel_status`'s answer. No key, socket or path.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub supported: bool,
    /// Why it is not supported.
    pub reason: Option<&'static str>,
    pub ram_bytes: u64,
    pub free_disk_bytes: Option<u64>,
    pub engine: EngineView,
    /// The MLX engine, on a computer that can run it.
    pub mlx_engine: Option<EngineView>,
    pub models: Vec<ModelView>,
    /// The default model: the first added.
    pub selected: Option<AddedView>,
    /// Every model added, the default first.
    pub added: Vec<AddedView>,
    /// A download stopped part-way, while no download runs.
    pub paused: Option<PausedView>,
    pub phase: Phase,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineView {
    pub tag: &'static str,
    pub license: &'static str,
    pub installed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelView {
    pub id: &'static str,
    pub label: &'static str,
    pub bytes: u64,
    pub min_ram_bytes: u64,
    /// As its file's name says (`Q4_K_M`).
    pub quant: Option<String>,
    pub license: &'static str,
    pub page: String,
    pub fits: bool,
    pub recommended: bool,
    /// In the shared model folder already: adding it downloads nothing.
    pub on_disk: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddedView {
    pub kind: Kind,
    pub id: String,
    pub label: String,
    pub bytes: u64,
    pub ctx: u32,
    /// `yes`, `no`, or `unknown` until its server said.
    pub tools: &'static str,
    pub source: String,
    /// Its file is not there as it was chosen.
    pub missing: bool,
    pub engine: EngineKind,
    /// Its server: `stopped`, `starting`, `running` or `failed`.
    pub server: &'static str,
    /// Why its server failed.
    pub failure: Option<String>,
    /// What removing it does to its file, so the confirmation says so: [`Removal`].
    pub removal: Removal,
    /// Its `general.architecture`, once read (llama.cpp models): which LoRA adapters fit it.
    pub arch: Option<String>,
    /// Its quantisation (`Q4_K_M`): as its file's name says, else its header once read; `MLX` for
    /// a model of the MLX engine.
    pub quant: Option<String>,
    /// The LoRA adapters added to it; each is a model a conversation can pick.
    pub adapters: Vec<AdapterView>,
}

/// A LoRA adapter of an added model, as the page sees it. No path.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterView {
    /// The model name a conversation picks it by, and the id `localmodel_lora_remove` takes.
    pub id: String,
    pub kind: Kind,
    pub label: String,
    pub bytes: u64,
    pub source: String,
    pub missing: bool,
}

/// What [`LocalModel::remove`] does to a model's file, as it stands now. The removal itself checks
/// again, and keeps the file whenever it is unsure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    /// The file is deleted with it.
    DeletesFile,
    /// Another Ari app uses the same file: only this app's list loses it.
    SharedFile,
    /// Another program's file, used in place: only the list loses it.
    FoundFile,
    /// The other apps' use could not be read: the file stays.
    Unsure,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PausedView {
    /// What `localmodel_download` takes to go on: the catalog id, or the hub id.
    pub id: String,
    pub label: String,
    /// The bytes its `.part` holds.
    pub received: u64,
    pub total: u64,
    pub kind: Kind,
}

/// One file a job fetches, owned so the job's task can hold it.
#[derive(Debug)]
pub struct Fetch {
    url: String,
    bytes: u64,
    sha256: String,
}

impl Fetch {
    fn pin(&self) -> Pin<'_> {
        Pin { url: &self.url, bytes: self.bytes, sha256: Some(&self.sha256) }
    }
}

/// What a download makes the selection, the file it fetches for it and, for a hub file, that
/// file's name in its repository.
pub struct Target {
    selection: Selection,
    fetch: Fetch,
    remote: Option<String>,
}

/// What removing `s` does to its file, given the files other apps use (`None`: unreadable). The
/// same rule as [`LocalModel::remove`] and `install::remove_model`.
fn removal(s: &Selection, others: Option<&HashSet<String>>) -> Removal {
    match (s.is_ours(), s.file.as_deref(), others) {
        (false, ..) => Removal::FoundFile,
        (true, None, _) => Removal::DeletesFile,
        (true, Some(_), None) => Removal::Unsure,
        (true, Some(file), Some(others)) if others.contains(file) => Removal::SharedFile,
        (true, Some(_), Some(_)) => Removal::DeletesFile,
    }
}

fn refused(code: &str, message: &str) -> IpcError {
    IpcError::new(code, message.to_string())
}

fn unsupported(machine: &Machine) -> Result<(), IpcError> {
    machine::unsupported(machine).map_or(Ok(()), |reason| Err(refused("UNSUPPORTED", reason)))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Gives the job back however its task ends — a panic included.
struct Claimed<'a> {
    state: &'a LocalModel,
    failure: Option<String>,
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        *self.state.job() = Job { failure: self.failure.take(), ..Job::default() };
    }
}

impl LocalModel {
    pub fn new(layout: Layout) -> Self {
        let chosen = selection::load(&layout);
        LocalModel {
            layout,
            servers: Mutex::default(),
            starting: tokio::sync::Mutex::new(()),
            ram: AtomicU64::new(machine::this().ram),
            job: Mutex::default(),
            cancel: AtomicBool::new(false),
            chosen: Mutex::new(chosen),
            found: Mutex::default(),
            hub: Mutex::default(),
            hub_fetch: tokio::sync::Mutex::new(()),
            archs: Mutex::default(),
            quants: Mutex::default(),
        }
    }

    fn servers(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        self.servers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The server of model `sel`, made when it has none, and marked as asked for now. `ctx` is the
    /// context it runs at (`Spec::ctx_size`), `None` to keep what the slot counts.
    fn slot(&self, sel: &Selection, ctx: Option<u32>) -> Arc<Supervisor> {
        let mut servers = self.servers();
        let slot = servers
            .entry(sel.alias.clone())
            .or_insert_with(|| Slot { server: Arc::new(Supervisor::new()), need: need_of(sel, sel.ctx), used: Instant::now() });
        if let Some(ctx) = ctx {
            slot.need = need_of(sel, ctx);
        }
        slot.used = Instant::now();
        Arc::clone(&slot.server)
    }

    /// Model `alias`'s server, when it has one.
    fn server_of(&self, alias: &str) -> Option<Arc<Supervisor>> {
        self.servers().get(alias).map(|s| Arc::clone(&s.server))
    }

    /// Every server stopped.
    async fn stop_all(&self) {
        let all: Vec<Arc<Supervisor>> = self.servers().values().map(|s| Arc::clone(&s.server)).collect();
        for server in all {
            server.stop().await;
        }
    }

    /// Stops the servers asked for longest ago until model `alias`'s, which takes `need`, fits beside
    /// the rest in the budget — or no other runs.
    async fn make_room(&self, alias: &str, need: u64) {
        let budget = machine::budget(self.ram.load(Ordering::Relaxed));
        loop {
            let oldest = {
                let servers = self.servers();
                let others: Vec<(&String, &Slot)> =
                    servers.iter().filter(|(a, s)| *a != alias && matches!(s.server.state(), State::Running | State::Starting)).collect();
                let taken: u64 = others.iter().map(|(_, s)| s.need).fold(0, u64::saturating_add);
                if taken.saturating_add(need) <= budget {
                    return;
                }
                match others.into_iter().min_by_key(|(_, s)| s.used) {
                    Some((a, s)) => (a.clone(), Arc::clone(&s.server)),
                    None => return,
                }
            };
            eprintln!("[localmodel] RAM 이 모자라 {} 의 서버를 멈춥니다", oldest.0);
            oldest.1.stop().await;
        }
    }

    /// Where `sel`'s server answers — started, after room is made for it, when it does not run —
    /// with the name requests give the model.
    async fn ensure(&self, sel: &Selection) -> Result<Endpoint, String> {
        self.engine_for(sel).await?;
        let spec = self.spec(sel).await?;
        let server = self.slot(sel, Some(spec.ctx_size));
        let running = server.state() == State::Running;
        let _one = if running { None } else { Some(self.starting.lock().await) };
        if !running {
            self.make_room(&sel.alias, need_of(sel, spec.ctx_size)).await;
        }
        let mut up = server.ensure(&spec).await?;
        up.model.get_or_insert_with(|| sel.alias.clone());
        self.learn(&sel.alias);
        Ok(up)
    }

    /// Fetches `sel`'s engine when it is not in place: after an update pins a newer llama.cpp, the
    /// models added before run on it from their next turn, with no step of the user's.
    async fn engine_for(&self, sel: &Selection) -> Result<(), String> {
        let Some(engine) = catalog::engine(sel.engine()) else { return Ok(()) };
        if self.layout.engine_installed_of(engine) {
            return Ok(());
        }
        let _one = self.starting.lock().await;
        if self.layout.engine_installed_of(engine) {
            return Ok(());
        }
        eprintln!("[localmodel] 엔진 {} 을 받습니다", engine.tag);
        let client = crate::download::client().map_err(|e| format!("엔진을 다운로드하지 못했습니다: {e}"))?;
        let cancel = AtomicBool::new(false);
        match install::engine(&client, engine, &engine.pin(), &self.layout, &cancel, &mut |_, _, _| {}).await {
            Ok(()) => Ok(()),
            Err(InstallError::Failed(message)) => {
                eprintln!("[localmodel] 엔진 {} 을 받지 못했습니다: {message}", engine.tag);
                Err(format!("엔진을 다운로드하지 못했습니다: {message}"))
            }
            Err(InstallError::Cancelled) => Err("엔진 다운로드가 중지되었습니다".into()),
        }
    }

    /// The added model `model` names — itself, or one of its LoRA adapters (with its place) — else
    /// the default: a conversation that names a model since removed is served by the default.
    fn pick(&self, model: &str) -> Option<(Selection, Option<usize>)> {
        let chosen = self.chosen();
        chosen.resolve(model).or(chosen.first().map(|s| (s, None))).map(|(s, at)| (s.clone(), at))
    }

    /// What a conversation may pick: the added models and their adapters, the default first.
    fn aliases(&self) -> Vec<String> {
        self.chosen().aliases()
    }

    /// Refused when `alias` is not added and the list is full.
    fn room_for(&self, alias: &str) -> Result<(), IpcError> {
        let chosen = self.chosen();
        if chosen.get(alias).is_none() && chosen.models.len() >= selection::MAX_MODELS {
            return Err(refused("TOO_MANY", "내장 모델은 32개까지 추가할 수 있습니다. 쓰지 않는 모델을 삭제하십시오."));
        }
        Ok(())
    }

    fn job(&self) -> MutexGuard<'_, Job> {
        self.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn chosen(&self) -> MutexGuard<'_, Chosen> {
        self.chosen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn found(&self) -> MutexGuard<'_, found::Cache> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hub(&self) -> MutexGuard<'_, hub::Cache> {
        self.hub.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the selection state and saves it.
    fn update(&self, change: impl FnOnce(&mut Chosen)) -> Result<(), String> {
        let mut chosen = self.chosen();
        change(&mut chosen);
        selection::save(&self.layout, &chosen)
    }

    /// Whether `s`'s file is not there as it was chosen: one `stat`.
    fn missing(&self, s: &Selection) -> bool {
        match (s.kind, &s.path, &s.file) {
            (Kind::Found, Some(path), _) => !std::fs::metadata(path).is_ok_and(|md| md.is_file() && Some(Stamp::of(&md)) == s.stamp),
            (Kind::Pinned | Kind::Hub, _, Some(file)) => {
                !std::fs::symlink_metadata(self.layout.models_dir().join(file)).is_ok_and(|md| md.is_file() && md.len() == s.bytes)
            }
            _ => true,
        }
    }

    /// Whether adapter `a`'s file is not there as it was added: one `stat`.
    fn adapter_missing(&self, a: &Adapter) -> bool {
        match (a.kind, &a.path, &a.file) {
            (Kind::Found, Some(path), _) => !std::fs::metadata(path).is_ok_and(|md| md.is_file() && Some(Stamp::of(&md)) == a.stamp),
            (Kind::Hub, _, Some(file)) => !std::fs::symlink_metadata(self.layout.models_dir().join(file)).is_ok_and(|md| md.is_file() && md.len() == a.bytes),
            _ => true,
        }
    }

    /// What `file`'s `.part` in this app's `downloads/` holds: one `stat`.
    /// The kept bytes of a download of `total` bytes. A part longer than that is not kept: the
    /// download deletes it and starts over, so it counts as nothing here.
    fn part_bytes(&self, file: Option<&str>, total: u64) -> u64 {
        file.and_then(|f| std::fs::symlink_metadata(self.layout.partial(f)).ok())
            .filter(std::fs::Metadata::is_file)
            .map(|md| md.len())
            .filter(|len| *len <= total)
            .unwrap_or(0)
    }

    /// What the page shows of `s`, with its server as it is.
    /// `others` is the files other apps use (`install::used_by_others`), read once for the list.
    fn added_view(&self, s: &Selection, others: Option<&HashSet<String>>) -> AddedView {
        let state = self.server_of(&s.alias).map_or(State::Stopped, |server| server.state());
        AddedView {
            kind: s.kind,
            id: s.alias.clone(),
            label: s.label.clone(),
            bytes: s.bytes,
            ctx: s.ctx,
            tools: match s.takes_tools() {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            },
            source: s.source.clone(),
            missing: self.missing(s),
            engine: s.engine(),
            server: match state {
                State::Starting => "starting",
                State::Running => "running",
                State::Failed(_) => "failed",
                State::Stopped | State::Crashed => "stopped",
            },
            failure: match state {
                State::Failed(message) => Some(message),
                _ => None,
            },
            removal: removal(s, others),
            arch: self.archs().get(&s.alias).cloned().flatten(),
            quant: self.quant_of(s),
            adapters: s
                .adapters
                .iter()
                .map(|a| AdapterView { id: a.alias.clone(), kind: a.kind, label: a.label.clone(), bytes: a.bytes, source: a.source.clone(), missing: self.adapter_missing(a) })
                .collect(),
        }
    }

    /// [`AddedView::quant`] of `s`.
    fn quant_of(&self, s: &Selection) -> Option<String> {
        if s.ollama.is_some() {
            return Some("MLX".into());
        }
        let name = match (s.kind, &s.path, &s.file) {
            (Kind::Found, Some(path), _) => path.file_name().and_then(|n| n.to_str()).map(str::to_string),
            (_, _, Some(file)) => Some(file.clone()),
            _ => None,
        };
        name.as_deref().and_then(gguf::quant_in_name).or_else(|| self.quants().get(&s.alias).map(|q| q.to_string()))
    }

    fn quants(&self) -> MutexGuard<'_, HashMap<String, &'static str>> {
        self.quants.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn archs(&self) -> MutexGuard<'_, HashMap<String, Option<String>>> {
        self.archs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Model `sel`'s `general.architecture`, lower case: read from its file once (off the async
    /// runtime), then kept. `None` for a model of the MLX engine or a file that cannot be read.
    async fn arch_of(&self, sel: &Selection) -> Option<String> {
        if let Some(known) = self.archs().get(&sel.alias) {
            return known.clone();
        }
        let path = match (&sel.ollama, sel.kind, &sel.path, &sel.file) {
            (Some(_), ..) => None,
            (None, Kind::Found, Some(path), _) => Some(path.clone()),
            (None, Kind::Pinned | Kind::Hub, _, Some(file)) => Some(self.layout.models_dir().join(file)),
            _ => None,
        };
        let read = match path {
            Some(path) => tokio::task::spawn_blocking(move || header_facts(&path)).await.ok().flatten(),
            None => None,
        };
        let read = read.and_then(|(arch, quant)| {
            if let Some(quant) = quant {
                self.quants().insert(sel.alias.clone(), quant);
            }
            arch
        });
        self.archs().insert(sel.alias.clone(), read.clone());
        read
    }

    /// Reads the architecture of every added model not read yet, so the page can say which
    /// adapters fit which model.
    async fn learn_archs(&self) {
        let unread: Vec<Selection> = {
            let archs = self.archs();
            self.chosen().models.iter().filter(|s| !archs.contains_key(&s.alias)).cloned().collect()
        };
        for sel in unread {
            self.arch_of(&sel).await;
        }
    }

    pub fn status(&self, machine: &Machine) -> Status {
        let reason = machine::unsupported(machine);
        let recommended = match machine::recommend(MODELS, machine) {
            Choice::Pick(model) => Some(model.id),
            _ => None,
        };
        let chosen = self.chosen().clone();
        let others = chosen.models.iter().any(Selection::is_ours).then(|| install::used_by_others(&self.layout)).flatten();
        let added: Vec<AddedView> = chosen.models.iter().map(|s| self.added_view(s, others.as_ref())).collect();
        let selected = added.first().cloned();
        let engine_installed = self.layout.engine_installed();
        let ready = chosen.first().is_some_and(|s| catalog::engine(s.engine()).is_some_and(|e| self.layout.engine_installed_of(e)))
            && selected.as_ref().is_some_and(|s| !s.missing);
        let (progress, failure, downloading) = {
            let job = self.job();
            (job.progress, job.failure.clone(), job.busy && !job.adding)
        };
        let paused = chosen.paused.filter(|_| !downloading).map(|p| PausedView {
            id: p.id(),
            received: self.part_bytes(p.target.file.as_deref(), p.target.bytes),
            total: p.target.bytes,
            label: p.target.label,
            kind: p.target.kind,
        });
        // Every server a turn started.
        let states: Vec<State> = self.servers().values().map(|s| s.server.state()).collect();
        let failed = states.iter().find_map(|s| match s {
            State::Failed(message) => Some(message.clone()),
            _ => None,
        });
        // A download that failed does not hide a server that works.
        let phase = match (reason, progress, failed, failure) {
            (Some(_), ..) => Phase::Unsupported,
            (_, Some(p), ..) => Phase::Downloading { what: p.what, received: p.received, total: p.total, checking: p.checking },
            (_, _, Some(message), _) => Phase::Failed { message },
            _ if states.contains(&State::Starting) => Phase::Starting,
            _ if states.contains(&State::Running) => Phase::Running,
            (_, _, _, Some(message)) => Phase::Failed { message },
            _ if ready => Phase::Ready,
            _ => Phase::Absent,
        };
        Status {
            supported: reason.is_none(),
            reason,
            ram_bytes: machine.ram,
            free_disk_bytes: machine::free_disk(self.layout.shared_root()),
            engine: EngineView { tag: ENGINE.tag, license: ENGINE.license, installed: engine_installed },
            mlx_engine: catalog::engine(EngineKind::Mlx).map(|e| EngineView { tag: e.tag, license: e.license, installed: self.layout.engine_installed_of(e) }),
            models: MODELS
                .iter()
                .map(|m| ModelView {
                    id: m.id,
                    label: m.label,
                    bytes: m.bytes,
                    min_ram_bytes: m.min_ram,
                    quant: gguf::quant_in_name(m.file),
                    license: m.license,
                    page: m.page(),
                    fits: machine::fits(m, machine),
                    recommended: recommended == Some(m.id),
                    on_disk: self.layout.model_on_disk(m),
                })
                .collect(),
            selected,
            added,
            paused,
            phase,
        }
    }

    /// Whether `id` — a catalog id, a hub id of the last fetch, or the paused download's — may be
    /// downloaded; what it becomes when it may. A paused hub download goes on from its record, with
    /// no list fetched.
    pub fn check_download(&self, id: &str, machine: &Machine, free_disk: Option<u64>) -> Result<Target, IpcError> {
        unsupported(machine)?;
        let unknown = || refused("UNKNOWN_MODEL", "모르는 모델입니다. 목록을 새로 고치십시오.");
        let too_large = || refused("TOO_LARGE", "이 컴퓨터의 RAM 으로는 이 모델을 돌리기 어렵습니다.");
        let target = if let Some(model) = catalog::model(id) {
            if !machine::fits(model, machine) {
                return Err(too_large());
            }
            Target { selection: Selection::pinned(model), fetch: Fetch { url: model.url(), bytes: model.bytes, sha256: model.sha256.into() }, remote: None }
        } else if let Some(Paused { target, remote: Some(remote) }) = self.chosen().paused.clone().filter(|p| p.id() == id) {
            let pin = target.hub.clone().ok_or_else(unknown)?;
            let fetch = Fetch { url: hub::file_url(&pin.repo, &pin.commit, &remote), bytes: target.bytes, sha256: pin.sha256 };
            Target { selection: target, fetch, remote: Some(remote) }
        } else if id.starts_with("h_") {
            let hub = self.hub();
            let m = hub.get(id).filter(|m| m.kind == hub::HubKind::Model).ok_or_else(unknown)?;
            let ctx = machine::fit_ctx(m.bytes, machine.ram, m.model_ctx).ok_or_else(too_large)?;
            let selection = Selection {
                kind: Kind::Hub,
                alias: selection::hub_alias(&m.repo, &m.sha256),
                label: m.label.clone(),
                path: None,
                file: Some(selection::hub_file(&m.sha256)),
                bytes: m.bytes,
                ctx,
                tools: None,
                stamp: None,
                hub: Some(HubPin { repo: m.repo.clone(), commit: m.commit.clone(), sha256: m.sha256.clone(), license: m.license.clone() }),
                source: m.repo.clone(),
                ollama: None,
                adapters: Vec::new(),
            };
            Target { selection, fetch: Fetch { url: hub::file_url(&m.repo, &m.commit, &m.file), bytes: m.bytes, sha256: m.sha256.clone() }, remote: Some(m.file.clone()) }
        } else {
            return Err(unknown());
        };
        self.room_for(&target.selection.alias)?;
        let there = target.selection.file.as_ref().is_some_and(|f| {
            std::fs::symlink_metadata(self.layout.models_dir().join(f)).is_ok_and(|md| md.is_file() && md.len() == target.fetch.bytes)
        });
        let model_bytes = if there { 0 } else { target.fetch.bytes - self.part_bytes(target.selection.file.as_deref(), target.fetch.bytes) };
        let engine_bytes = if self.layout.engine_installed() { 0 } else { ENGINE.bytes };
        if free_disk.is_some_and(|free| free < model_bytes + engine_bytes + SPARE_DISK) {
            return Err(refused("NO_SPACE", "디스크 공간이 모자랍니다."));
        }
        Ok(target)
    }

    /// Takes the job, unless a download, removal or addition holds it — `adding` when it only adds, which
    /// the status does not show as a download. A [`Claimed`] gives it back.
    fn claim(&self, progress: Option<Progress>, adding: bool) -> Result<(), IpcError> {
        let mut job = self.job();
        if job.busy {
            return Err(refused("BUSY", "다운로드, 삭제 또는 모델 변경이 진행 중입니다."));
        }
        *job = Job { busy: true, progress, adding, failure: None };
        self.cancel.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn report(&self, what: What) -> impl FnMut(u64, u64, bool) + Send + '_ {
        move |received: u64, total: u64, checking: bool| {
            if let Some(progress) = self.job().progress.as_mut() {
                *progress = Progress { what, received, total, checking };
            }
        }
    }

    /// The engine, then the model; once the model is checked, it is added (the default) and the
    /// runner record written — in that order, so a crash between leaves a state `reconcile`
    /// completes at the next launch.
    async fn download(&self, ctx: &dyn RuntimeContext, target: &Selection, engine: &Fetch, file: &Fetch) -> Result<(), InstallError> {
        let client = crate::download::client()?;
        install::engine(&client, &ENGINE, &engine.pin(), &self.layout, &self.cancel, &mut self.report(What::Engine)).await?;
        let name = target.file.as_deref().ok_or_else(|| InstallError::Failed("파일 이름이 없습니다".into()))?;
        install::model(&client, &file.pin(), &self.layout, name, &self.cancel, &mut self.report(What::Model)).await?;
        self.archs().remove(&target.alias);
        self.quants().remove(&target.alias);
        self.update(|c| {
            c.add(target.clone());
            c.paused = None;
        })
        .map_err(InstallError::Failed)?;
        write_record(ctx, &self.aliases()).await.map_err(InstallError::Failed)
    }

    /// `localmodel_download`'s work: takes the job and downloads in the background. Progress is read
    /// from `status`.
    pub fn start_download(self: &Arc<Self>, ctx: SharedRuntime, target: Target) -> Result<(), IpcError> {
        let engine = Fetch { url: ENGINE.url.into(), bytes: ENGINE.bytes, sha256: ENGINE.sha256.into() };
        self.start_job(ctx, target, engine)
    }

    /// The download is recorded as `paused` first, so a pause (`cancel`) or a quit leaves it to go
    /// on from its `.part`; another model's paused download is discarded, its `.part` with it. A
    /// pause in the engine step keeps the model's record (at what its `.part` holds, maybe nothing)
    /// and the engine archive's own `.part`, which the next run goes on from. A failure keeps the
    /// record only while the model's `.part` is there to go on from.
    fn start_job(self: &Arc<Self>, ctx: SharedRuntime, target: Target, engine: Fetch) -> Result<(), IpcError> {
        let Target { selection: target, fetch: file, remote } = target;
        let name = target.file.clone();
        // What is fetched first: an engine already in place is not fetched again; a model's kept
        // bytes show at once.
        let first = if self.layout.engine_installed() {
            Progress { what: What::Model, received: self.part_bytes(name.as_deref(), file.bytes), total: file.bytes, checking: false }
        } else {
            Progress { what: What::Engine, received: 0, total: engine.bytes, checking: false }
        };
        self.claim(Some(first), false)?;
        let this = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mut claimed = Claimed { state: &this, failure: None };
            let paused = Paused { target: target.clone(), remote };
            let recorded = this.forget_paused(name.as_deref()).and_then(|()| this.update(|c| c.paused = Some(paused)));
            let done = match recorded {
                Ok(()) => this.download(ctx.as_ref(), &target, &engine, &file).await,
                Err(message) => Err(InstallError::Failed(message)),
            };
            if let Err(InstallError::Failed(message)) = done {
                if this.part_bytes(name.as_deref(), file.bytes) == 0 {
                    let _ = this.update(|c| c.paused = None);
                }
                claimed.failure = Some(message);
            }
        });
        Ok(())
    }

    /// Deletes the paused download's `.part` unless it is `keep`'s.
    fn forget_paused(&self, keep: Option<&str>) -> Result<(), String> {
        let Some(file) = self.chosen().paused.clone().and_then(|p| p.target.file).filter(|f| keep != Some(f.as_str())) else {
            return Ok(());
        };
        match std::fs::remove_file(self.layout.partial(&file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    /// `localmodel_discard`'s work: deletes the paused download's `.part` and its record. Refused
    /// while a job runs.
    pub fn discard(&self) -> Result<(), IpcError> {
        self.claim(None, false)?;
        let _claimed = Claimed { state: self, failure: None };
        self.forget_paused(None).and_then(|()| self.update(|c| c.paused = None)).map_err(|e| refused("FAILED", &e))
    }

    /// What `use` of `id` would add: a found file of the last scan (or a pick) that runs here, or a
    /// model added already (made the default).
    pub fn candidate(&self, id: &str, machine: &Machine) -> Result<Selection, IpcError> {
        unsupported(machine)?;
        let unknown = || refused("UNKNOWN_MODEL", "모르는 모델입니다. 다시 검색하십시오.");
        if !id.starts_with("f_") {
            return self.chosen().get(id).cloned().ok_or_else(unknown);
        }
        let cache = self.found();
        let found = cache.get(id).ok_or_else(unknown)?;
        let Some(ctx) = found.ctx.filter(|_| found.reason.is_none()) else {
            return Err(refused("UNUSABLE", "이 파일은 내장 모델로 쓸 수 없습니다."));
        };
        if let Some(shared) = &found.shared {
            let alias = selection::hub_alias(&shared.hub.repo, &shared.hub.sha256);
            self.room_for(&alias)?;
            return Ok(Selection {
                kind: Kind::Hub,
                alias,
                label: found.label.clone(),
                path: None,
                file: Some(shared.file.clone()),
                bytes: found.bytes,
                ctx,
                tools: None,
                stamp: None,
                hub: Some(shared.hub.clone()),
                source: shared.hub.repo.clone(),
                ollama: None,
                adapters: Vec::new(),
            });
        }
        let alias = match &found.ollama {
            Some(o) => selection::ollama_alias(&o.name, &found.path),
            None => selection::found_alias(&found.path),
        };
        self.room_for(&alias)?;
        Ok(Selection {
            kind: Kind::Found,
            alias,
            label: found.label.clone(),
            path: Some(found.path.clone()),
            file: None,
            bytes: found.bytes,
            ctx,
            tools: None,
            stamp: Some(found.stamp),
            hub: None,
            source: found.source.name().into(),
            ollama: found.ollama.clone(),
            adapters: Vec::new(),
        })
    }

    /// `localmodel_use`'s work: takes the job and adds `candidate` — at once when its engine is in
    /// place, so the status returned shows it; else in the background, after fetching the engine
    /// (a download the status shows). No server starts here: a turn starts it.
    pub async fn start_use(self: &Arc<Self>, ctx: SharedRuntime, candidate: Selection) -> Result<(), IpcError> {
        let engine = catalog::engine(candidate.engine()).ok_or_else(|| refused("UNSUPPORTED", "이 컴퓨터에서는 이 모델을 돌리는 엔진을 쓸 수 없습니다."))?;
        let engine_missing = !self.layout.engine_installed_of(engine);
        if !engine_missing {
            self.claim(None, true)?;
            let mut claimed = Claimed { state: self, failure: None };
            claimed.failure = self.adopt(ctx.as_ref(), candidate).await.err();
            return Ok(());
        }
        self.claim(engine_missing.then_some(Progress { what: What::Engine, received: 0, total: engine.bytes, checking: false }), true)?;
        let this = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mut claimed = Claimed { state: &this, failure: None };
            let engine = async {
                if engine_missing {
                    let client = crate::download::client()?;
                    install::engine(&client, engine, &engine.pin(), &this.layout, &this.cancel, &mut this.report(What::Engine)).await?;
                    this.job().progress = None;
                }
                Ok::<(), InstallError>(())
            };
            claimed.failure = match engine.await {
                Ok(()) => this.adopt(ctx.as_ref(), candidate).await.err(),
                Err(InstallError::Failed(message)) => Some(message),
                Err(InstallError::Cancelled) => None,
            };
        });
        Ok(())
    }

    /// Adds `candidate` as the default and writes the record, once its file and engine check out
    /// (`spec`) — without starting it: its server starts with the first turn that names it. A
    /// model added before keeps what its server said of tools, unless its file changed; a server
    /// of it that failed is stopped, so that turn tries again. Not: the list stays as it was.
    async fn adopt(&self, ctx: &dyn RuntimeContext, mut candidate: Selection) -> Result<(), String> {
        self.spec(&candidate).await?;
        if let Some(before) = self.chosen().get(&candidate.alias).filter(|b| b.path == candidate.path && b.stamp == candidate.stamp) {
            candidate.tools = candidate.tools.or(before.tools);
        }
        if let Some(server) = self.server_of(&candidate.alias) {
            if matches!(server.state(), State::Failed(_)) {
                server.stop().await;
            }
        }
        self.archs().remove(&candidate.alias);
        self.quants().remove(&candidate.alias);
        self.update(|c| c.add(candidate))?;
        write_record(ctx, &self.aliases()).await
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Stops model `alias`'s server and takes it off the list (and the runner record, which goes
    /// with the last one): a downloaded file is deleted unless another Ari app uses it, a found one
    /// is only forgotten. The engine stays.
    pub async fn remove(&self, ctx: &dyn RuntimeContext, alias: &str) -> Result<(), IpcError> {
        self.claim(None, false)?;
        let _claimed = Claimed { state: self, failure: None };
        let sel = self.chosen().get(alias).cloned().ok_or_else(|| refused("UNKNOWN_MODEL", "모르는 모델입니다."))?;
        let server = self.slot(&sel, None);
        // No turn starts it while it goes.
        let block = server.block().await;
        let result = async {
            self.update(|c| c.models.retain(|s| s.alias != alias))?;
            if let Some(file) = sel.file.as_deref().filter(|_| sel.is_ours()) {
                install::remove_model(&self.layout, file)?;
            }
            // Its adapters' files, unless another model has the same adapter.
            let kept: Vec<String> = self.chosen().shared_files().into_iter().map(str::to_string).collect();
            for file in sel.adapters.iter().filter(|a| a.is_ours()).filter_map(|a| a.file.as_deref()).filter(|f| !kept.iter().any(|k| k == f)) {
                install::remove_model(&self.layout, file)?;
            }
            write_record(ctx, &self.aliases()).await
        }
        .await;
        if result.is_ok() {
            self.servers().remove(alias);
            self.archs().remove(alias);
            self.quants().remove(alias);
            let _ = std::fs::remove_dir_all(self.layout.slot_dir(sel.engine(), alias));
        }
        drop(block);
        result.map_err(|e| refused("FAILED", &e))
    }

    /// Stops model `alias`'s server, or every one, and clears a failure — that server's, and the
    /// last job's: the next turn starts it again.
    pub async fn stop(&self, alias: Option<&str>) {
        match alias {
            Some(alias) => {
                if let Some(server) = self.server_of(alias) {
                    server.stop().await;
                }
            }
            None => self.stop_all().await,
        }
        let mut job = self.job();
        if !job.busy {
            job.failure = None;
        }
    }

    /// The found list as it is: no scan.
    pub fn found_list(&self) -> found::FoundList {
        self.found().list()
    }

    /// Scans the stores again (in a blocking task) for a computer of `ram` bytes.
    pub async fn rescan(&self, ram: u64) -> Result<found::FoundList, IpcError> {
        self.rescan_in(found::home(), ram).await
    }

    /// The module's two folders, canonical: neither is scanned nor picked from — a downloaded
    /// model shows in its own row.
    fn own_folders(&self) -> Vec<std::path::PathBuf> {
        [self.layout.root(), self.layout.shared_root()].iter().filter_map(|p| p.canonicalize().ok()).collect()
    }

    async fn rescan_in(&self, home: Option<std::path::PathBuf>, ram: u64) -> Result<found::FoundList, IpcError> {
        let mut headers = std::mem::take(&mut self.found().headers);
        let own = self.own_folders();
        let layout = self.layout.clone();
        let added: Vec<String> = self.chosen().models.iter().filter_map(|s| s.file.clone()).collect();
        let scanned = tokio::task::spawn_blocking(move || {
            // Other Ari apps' Hugging Face downloads first: no download to add them.
            let mut entries: Vec<found::Found> = install::shared_by_others(&layout)
                .into_iter()
                .filter(|(file, _)| !added.contains(file))
                .filter_map(|(file, s)| found::shared(&layout.models_dir(), &file, &s.label, s.hub, ram, &mut headers))
                .collect();
            if let Some(home) = home {
                entries.extend(found::scan(&found::places(&home, &found::env()), &own, ram, &mut headers));
            }
            (entries, headers)
        })
        .await;
        let (entries, headers) = scanned.map_err(|_| refused("FAILED", "검색하지 못했습니다."))?;
        let mut cache = self.found();
        *cache = found::Cache { scanned: true, entries, picked: std::mem::take(&mut cache.picked), headers };
        Ok(cache.list())
    }

    /// The file dialog, from a blocking task: one GGUF that runs here, outside the module's
    /// folders, added to the found list. A cancel leaves the list as it was.
    pub async fn pick_file(&self, ctx: SharedRuntime, ram: u64) -> Result<found::FoundList, IpcError> {
        let own = self.own_folders();
        let picked = tokio::task::spawn_blocking(move || {
            let Some(_slot) = crate::runtime::picked::open_dialog(ctx.as_ref()) else {
                return Err(refused("BUSY", "다른 선택 창이 열려 있습니다."));
            };
            match &ctx.ui().pick_files(PICK_TITLE)[..] {
                [] => Ok(None),
                [one] => found::pick(one, &own, ram, &mut found::Headers::new()).map(Some).map_err(|code| refused(code, pick_refusal(code))),
                _ => Err(refused("ONE_FILE", "파일을 하나만 선택하십시오.")),
            }
        })
        .await
        .map_err(|_| refused("FAILED", "파일을 선택하지 못했습니다."))??;
        let mut cache = self.found();
        if let Some(found) = picked {
            cache.picked.retain(|f| f.path != found.path);
            cache.picked.insert(0, found);
        }
        Ok(cache.list())
    }

    /// The live list for a computer of `ram` bytes; fetched again first when `refresh` asks and
    /// the last fetch is a minute old.
    /// The list of what is popular, or with `query` (as typed) a search's.
    pub async fn hub_list(&self, refresh: bool, query: Option<&str>, ram: u64) -> hub::HubList {
        // A search may list adapters: the page matches them to the added models by architecture.
        self.learn_archs().await;
        match hub::query_of(query.unwrap_or("")) {
            Ok(None) => self.hub_list_from(hub::API, refresh, ram).await,
            Ok(Some(query)) => self.hub_search_from(hub::API, refresh, query, ram).await,
            Err(why) => hub::HubList::failed(None, why),
        }
    }

    /// A search, made when `refresh`, not within a minute of the last one of the same query, and
    /// only while the budget of calls allows it.
    async fn hub_search_from(&self, base: &str, refresh: bool, query: String, ram: u64) -> hub::HubList {
        if refresh {
            let _one = self.hub_fetch.lock().await;
            if self.hub().search_due(&query) {
                if self.hub().budget_left() < hub::SEARCH_CALLS {
                    let mut list = self.hub().list_search(&query, ram);
                    list.failure = Some("검색을 너무 자주 했습니다. 몇 분 뒤에 다시 검색하십시오.".into());
                    return list;
                }
                let attempted = std::time::Instant::now();
                let fetched = hub::fetch(base, ram, Some(&query)).await;
                let mut cache = self.hub();
                cache.spend(fetched.calls);
                let search = hub::Search { query: query.clone(), attempted, fetched_at: Some(now_ms()), failure: fetched.failure, skipped: fetched.skipped, models: fetched.models };
                cache.keep(search);
            }
        }
        self.hub().list_search(&query, ram)
    }

    async fn hub_list_from(&self, base: &str, refresh: bool, ram: u64) -> hub::HubList {
        if refresh {
            let _one = self.hub_fetch.lock().await;
            if self.hub().due() {
                let attempted = Some(std::time::Instant::now());
                self.hub().attempted = attempted;
                let fetched = hub::fetch(base, ram, None).await;
                let mut cache = self.hub();
                cache.spend(fetched.calls);
                cache.fetched_at = Some(now_ms());
                cache.failure = fetched.failure;
                // A failed refresh keeps what the last one listed (and its ids, still valid).
                if cache.failure.is_none() {
                    cache.skipped = fetched.skipped;
                    cache.models = fetched.models;
                }
            }
        }
        self.hub().list(ram)
    }

    /// [`Self::spec_for`], off the async runtime: it opens and reads the model file.
    async fn spec(&self, sel: &Selection) -> Result<Spec, String> {
        let (layout, sel, ram) = (self.layout.clone(), sel.clone(), self.ram.load(Ordering::Relaxed));
        tokio::task::spawn_blocking(move || Self::spec_for(&layout, &sel, ram)).await.map_err(|_| GONE.to_string())?
    }

    /// How `sel` is launched — after the checks of its kind: a catalog file of its name and size,
    /// a hub file of the module's at its recorded size, a found file still the regular file it was
    /// (same inode, size and time, opened without following a link or waiting on a FIFO) with a
    /// GGUF magic.
    /// The context is [`machine::run_ctx`]'s for a computer of `ram`, from the file's own
    /// `context_length`.
    fn spec_for(layout: &Layout, sel: &Selection, ram: u64) -> Result<Spec, String> {
        if let Some(ollama) = &sel.ollama {
            return Self::mlx_spec_for(layout, sel, ollama);
        }
        if !layout.engine_installed() {
            return Err("내장 모델의 엔진이 설치되어 있지 않습니다".into());
        }
        let home = found::home().ok_or("홈 폴더를 찾지 못해 내장 모델을 가두지 못합니다")?;
        let (model, own_ctx) = match sel.kind {
            Kind::Pinned | Kind::Hub => {
                let file = sel.file.as_deref().ok_or(GONE)?;
                let named = match sel.kind {
                    Kind::Pinned => catalog::model(&sel.alias).is_some_and(|m| m.file == file && m.bytes == sel.bytes),
                    _ => selection::is_hub_file(file),
                };
                let path = layout.models_dir().join(file);
                if !named || !std::fs::symlink_metadata(&path).is_ok_and(|md| md.is_file() && md.len() == sel.bytes) {
                    return Err(GONE.into());
                }
                let own = gguf::open_regular(&path).ok().and_then(|(file, _)| gguf::read_from(&file).ok()).and_then(|h| h.context_length);
                (path, own)
            }
            Kind::Found => {
                let path = sel.path.as_ref().ok_or(GONE)?;
                let opened = (path.canonicalize().ok().as_ref() == Some(path)).then(|| gguf::open_regular(path).ok()).flatten();
                let Some(file) = opened.and_then(|(mut file, md)| (Some(Stamp::of(&md)) == sel.stamp && gguf::looks_like(&mut file)).then_some(file)) else {
                    return Err(GONE.into());
                };
                (path.clone(), gguf::read_from(&file).ok().and_then(|h| h.context_length))
            }
        };
        let loras = sel.adapters.iter().map(|a| Self::adapter_path(layout, a)).collect::<Result<Vec<_>, _>>()?;
        Ok(Spec {
            engine: EngineKind::Llama,
            program: layout.engine_bin(),
            dir: layout.engine_home(),
            model,
            alias: sel.alias.clone(),
            ctx_size: machine::run_ctx(sel.bytes, ram, sel.ctx, own_ctx),
            pidfile: layout.slot_pidfile(EngineKind::Llama, &sel.alias),
            run_dir: layout.slot_dir(EngineKind::Llama, &sel.alias),
            home,
            store: None,
            served: None,
            loras,
        })
    }

    /// Where adapter `a` is loaded from — after the checks of its kind, those of a model's file: a
    /// hub file of the module's at its recorded size, a picked file still the regular GGUF it was.
    fn adapter_path(layout: &Layout, a: &Adapter) -> Result<std::path::PathBuf, String> {
        let gone = || format!("LoRA '{}' 의 파일이 없어졌거나 바뀌었습니다. 설정 › 내장 모델에서 이 LoRA 를 삭제하거나 다시 추가하십시오.", a.label);
        match a.kind {
            Kind::Hub => {
                let file = a.file.as_deref().filter(|f| selection::is_hub_file(f)).ok_or_else(gone)?;
                let path = layout.models_dir().join(file);
                if !std::fs::symlink_metadata(&path).is_ok_and(|md| md.is_file() && md.len() == a.bytes) {
                    return Err(gone());
                }
                Ok(path)
            }
            Kind::Found => {
                let path = a.path.as_ref().ok_or_else(gone)?;
                let opened = (path.canonicalize().ok().as_ref() == Some(path)).then(|| gguf::open_regular(path).ok()).flatten();
                if !opened.is_some_and(|(mut file, md)| Some(Stamp::of(&md)) == a.stamp && gguf::looks_like(&mut file)) {
                    return Err(gone());
                }
                Ok(path.clone())
            }
            Kind::Pinned => Err(gone()),
        }
    }

    /// How an Ollama MLX model is launched: on the MLX engine, its manifest still the regular file
    /// it was (same inode, size and time) inside the store it was found in.
    fn mlx_spec_for(layout: &Layout, sel: &Selection, ollama: &selection::OllamaRef) -> Result<Spec, String> {
        let engine = catalog::engine(EngineKind::Mlx).ok_or("이 컴퓨터에서는 MLX 엔진을 쓸 수 없습니다")?;
        if !layout.engine_installed_of(engine) {
            return Err("MLX 엔진이 설치되어 있지 않습니다".into());
        }
        let home = found::home().ok_or("홈 폴더를 찾지 못해 내장 모델을 가두지 못합니다")?;
        let path = sel.path.as_ref().ok_or(GONE)?;
        let in_store = ollama.store.canonicalize().ok().as_ref() == Some(&ollama.store) && path.starts_with(&ollama.store);
        let opened = (in_store && path.canonicalize().ok().as_ref() == Some(path)).then(|| gguf::open_regular(path).ok()).flatten();
        if !opened.is_some_and(|(_, md)| Some(Stamp::of(&md)) == sel.stamp) {
            return Err(GONE.into());
        }
        Ok(Spec {
            engine: EngineKind::Mlx,
            program: layout.engine_bin_of(engine),
            dir: layout.engine_home_of(engine),
            model: path.clone(),
            alias: sel.alias.clone(),
            ctx_size: sel.ctx,
            pidfile: layout.slot_pidfile(EngineKind::Mlx, &sel.alias),
            run_dir: layout.slot_dir(EngineKind::Mlx, &sel.alias),
            home,
            store: Some(ollama.store.clone()),
            served: Some(ollama.name.clone()),
            loras: Vec::new(),
        })
    }

    /// Added model `model`, which may take one more adapter: refused for a model not added, one
    /// of the MLX engine, or one with [`selection::MAX_ADAPTERS`] already.
    fn lora_target(&self, model: &str) -> Result<Selection, IpcError> {
        let sel = self.chosen().get(model).cloned().ok_or_else(|| refused("UNKNOWN_MODEL", "모르는 모델입니다."))?;
        if sel.ollama.is_some() {
            return Err(refused("UNSUPPORTED", "MLX 엔진으로 도는 모델에는 LoRA 를 추가할 수 없습니다."));
        }
        if sel.adapters.len() >= selection::MAX_ADAPTERS {
            return Err(refused("TOO_MANY", "한 모델에는 LoRA 를 8개까지 추가할 수 있습니다."));
        }
        Ok(sel)
    }

    /// Refused when adapter `arch` is not model `sel`'s architecture, or that cannot be read.
    async fn lora_fits(&self, sel: &Selection, arch: &str) -> Result<(), IpcError> {
        match self.arch_of(sel).await {
            Some(own) if own == arch => Ok(()),
            Some(own) => Err(refused("MISMATCH", &format!("이 LoRA 는 {arch} 구조의 모델용이라 이 모델({own})에는 추가할 수 없습니다."))),
            None => Err(refused("UNREADABLE", "모델 파일의 구조를 읽지 못해 LoRA 를 추가할 수 없습니다.")),
        }
    }

    /// Whether `lora` — a hub id of the last search, a LoRA adapter — may be downloaded for added
    /// model `model`; what it becomes when it may.
    pub async fn check_lora(&self, model: &str, lora: &str, free_disk: Option<u64>) -> Result<(Adapter, Fetch), IpcError> {
        let sel = self.lora_target(model)?;
        let m = self.hub().get(lora).filter(|m| m.kind == hub::HubKind::Lora).cloned().ok_or_else(|| refused("UNKNOWN_LORA", "모르는 LoRA 입니다. 다시 검색하십시오."))?;
        let arch = m.arch.clone().ok_or_else(|| refused("UNKNOWN_LORA", "모르는 LoRA 입니다. 다시 검색하십시오."))?;
        self.lora_fits(&sel, &arch).await?;
        let alias = selection::adapter_alias(&sel.alias, &m.label, m.sha256.as_bytes());
        if sel.adapter(&alias).is_some() {
            return Err(refused("ADDED", "이 모델에 이미 추가한 LoRA 입니다."));
        }
        let file = selection::hub_file(&m.sha256);
        let there = std::fs::symlink_metadata(self.layout.models_dir().join(&file)).is_ok_and(|md| md.is_file() && md.len() == m.bytes);
        let needed = if there { 0 } else { m.bytes - self.part_bytes(Some(&file), m.bytes) };
        if free_disk.is_some_and(|free| free < needed + SPARE_DISK) {
            return Err(refused("NO_SPACE", "디스크 공간이 모자랍니다."));
        }
        let adapter = Adapter {
            kind: Kind::Hub,
            alias,
            label: m.label.clone(),
            path: None,
            file: Some(file),
            bytes: m.bytes,
            stamp: None,
            hub: Some(HubPin { repo: m.repo.clone(), commit: m.commit.clone(), sha256: m.sha256.clone(), license: m.license.clone() }),
            source: m.repo.clone(),
            arch,
        };
        Ok((adapter, Fetch { url: hub::file_url(&m.repo, &m.commit, &m.file), bytes: m.bytes, sha256: m.sha256 }))
    }

    /// `localmodel_lora_download`'s work: takes the job and, in the background, downloads the
    /// adapter into the shared `models/` (checked against its size and SHA-256), checks it is an
    /// adapter of the model's architecture, and adds it to model `model`. Progress is read from
    /// `status`. A pause or a failure adds nothing; a `.part` stays for the next try.
    pub fn start_lora_download(self: &Arc<Self>, ctx: SharedRuntime, model: String, adapter: Adapter, fetch: Fetch) -> Result<(), IpcError> {
        let name = adapter.file.clone().ok_or_else(|| refused("FAILED", "파일 이름이 없습니다."))?;
        let first = Progress { what: What::Adapter, received: self.part_bytes(Some(&name), fetch.bytes), total: fetch.bytes, checking: false };
        self.claim(Some(first), false)?;
        let this = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mut claimed = Claimed { state: &this, failure: None };
            let fetched = async {
                let client = crate::download::client()?;
                install::model(&client, &fetch.pin(), &this.layout, &name, &this.cancel, &mut this.report(What::Adapter)).await
            };
            claimed.failure = match fetched.await {
                Ok(()) => {
                    let path = this.layout.models_dir().join(&name);
                    let read = tokio::task::spawn_blocking(move || header_arch(&path)).await.ok().flatten();
                    if read.as_ref().is_some_and(|(kind, arch)| kind.as_deref() == Some("adapter") && *arch == adapter.arch) {
                        this.attach(ctx.as_ref(), &model, adapter).await.err()
                    } else {
                        // Not what the list said: it goes, unless something else uses it.
                        let in_use = this.chosen().shared_files().contains(&name.as_str());
                        if !in_use {
                            let _ = install::remove_model(&this.layout, &name);
                        }
                        Some("받은 파일이 이 모델의 LoRA 어댑터가 아닙니다.".into())
                    }
                }
                Err(InstallError::Failed(message)) => Some(message),
                Err(InstallError::Cancelled) => None,
            };
        });
        Ok(())
    }

    /// `localmodel_lora_pick`'s work: the file dialog, from a blocking task, for one LoRA adapter
    /// GGUF (`general.type` `adapter`) of model `model`'s architecture, outside the module's
    /// folders; added to the model where it is. A cancel changes nothing.
    pub async fn pick_lora(&self, ctx: SharedRuntime, model: &str) -> Result<(), IpcError> {
        let sel = self.lora_target(model)?;
        let own = self.own_folders();
        let dialog = Arc::clone(&ctx);
        let picked = tokio::task::spawn_blocking(move || {
            let Some(_slot) = crate::runtime::picked::open_dialog(dialog.as_ref()) else {
                return Err(refused("BUSY", "다른 선택 창이 열려 있습니다."));
            };
            let path = match &dialog.ui().pick_files(PICK_LORA_TITLE)[..] {
                [] => return Ok(None),
                [one] => one.clone(),
                _ => return Err(refused("ONE_FILE", "파일을 하나만 선택하십시오.")),
            };
            let not_adapter = || refused("NOT_ADAPTER", "LoRA 어댑터 GGUF 파일이 아닙니다.");
            let real = path.canonicalize().map_err(|_| not_adapter())?;
            if own.iter().any(|o| real.starts_with(o)) {
                return Err(refused("OWN_FOLDER", "Ari 앱이 다운로드한 파일은 선택할 수 없습니다."));
            }
            let (file, md) = gguf::open_regular(&real).map_err(|_| not_adapter())?;
            let header = gguf::read_from(file).map_err(|_| not_adapter())?;
            let arch = header.architecture.map(|a| a.to_ascii_lowercase()).filter(|a| hub::arch_shaped(a)).ok_or_else(not_adapter)?;
            if header.kind.as_deref() != Some("adapter") || md.len() > (4 << 30) {
                return Err(not_adapter());
            }
            Ok(Some((real, md, arch)))
        })
        .await
        .map_err(|_| refused("FAILED", "파일을 선택하지 못했습니다."))??;
        let Some((real, md, arch)) = picked else { return Ok(()) };
        self.lora_fits(&sel, &arch).await?;
        let stem = real.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let alias = selection::adapter_alias(&sel.alias, &stem, real.as_os_str().as_encoded_bytes());
        if sel.adapter(&alias).is_some() {
            return Err(refused("ADDED", "이 모델에 이미 추가한 LoRA 입니다."));
        }
        let adapter = Adapter {
            kind: Kind::Found,
            alias,
            label: crate::runtime::confirm_window::visible(&stem),
            path: Some(real),
            file: None,
            bytes: md.len(),
            stamp: Some(Stamp::of(&md)),
            hub: None,
            source: "picked".into(),
            arch,
        };
        self.claim(None, true)?;
        let mut claimed = Claimed { state: self, failure: None };
        let result = self.attach(ctx.as_ref(), model, adapter).await;
        claimed.failure = result.as_ref().err().cloned();
        result.map_err(|e| refused("FAILED", &e))
    }

    /// Adds `adapter` to model `model` and writes the record (a conversation may pick it now). The
    /// server loads its adapters when it starts, so a running one is stopped: the next turn starts
    /// it with them.
    async fn attach(&self, ctx: &dyn RuntimeContext, model: &str, adapter: Adapter) -> Result<(), String> {
        let mut refusal = None;
        self.update(|c| match c.models.iter_mut().find(|s| s.alias == model) {
            None => refusal = Some("LoRA 를 추가할 모델이 목록에 없습니다."),
            Some(s) if s.adapter(&adapter.alias).is_some() => refusal = Some("이 모델에 이미 추가한 LoRA 입니다."),
            Some(s) if s.adapters.len() >= selection::MAX_ADAPTERS => refusal = Some("한 모델에는 LoRA 를 8개까지 추가할 수 있습니다."),
            Some(s) => s.adapters.push(adapter),
        })?;
        if let Some(why) = refusal {
            return Err(why.into());
        }
        if let Some(server) = self.server_of(model) {
            server.stop().await;
        }
        write_record(ctx, &self.aliases()).await
    }

    /// `localmodel_lora_remove`'s work: takes adapter `lora` off model `model` (and off the
    /// conversations' list); a downloaded file is deleted unless another model or Ari app uses it,
    /// a picked one only forgotten. The model's server is stopped: the next turn starts it without.
    pub async fn remove_lora(&self, ctx: &dyn RuntimeContext, model: &str, lora: &str) -> Result<(), IpcError> {
        self.claim(None, false)?;
        let _claimed = Claimed { state: self, failure: None };
        let adapter = self
            .chosen()
            .get(model)
            .and_then(|s| s.adapter(lora).map(|(_, a)| a.clone()))
            .ok_or_else(|| refused("UNKNOWN_LORA", "모르는 LoRA 입니다."))?;
        let result = async {
            self.update(|c| {
                if let Some(s) = c.models.iter_mut().find(|s| s.alias == model) {
                    s.adapters.retain(|a| a.alias != lora);
                }
            })?;
            if let Some(file) = adapter.file.as_deref().filter(|_| adapter.is_ours()) {
                if !self.chosen().shared_files().contains(&file) {
                    install::remove_model(&self.layout, file)?;
                }
            }
            if let Some(server) = self.server_of(model) {
                server.stop().await;
            }
            write_record(ctx, &self.aliases()).await
        }
        .await;
        result.map_err(|e| refused("FAILED", &e))
    }

    /// What model `alias`'s running server said of tools, into its entry.
    fn learn(&self, alias: &str) {
        let Some((_, tools)) = self.server_of(alias).and_then(|s| s.loaded()).filter(|(a, _)| a == alias) else { return };
        if self.chosen().get(alias).is_none_or(|s| s.tools == Some(tools)) {
            return;
        }
        let saved = self.update(|c| {
            for s in c.models.iter_mut().filter(|s| s.alias == alias) {
                s.tools = Some(tools);
            }
        });
        if let Err(e) = saved {
            eprintln!("[localmodel] {e}");
        }
    }
}

fn pick_refusal(code: &str) -> &'static str {
    match code {
        "OWN_FOLDER" => "Ari 앱이 다운로드한 파일은 선택할 수 없습니다.",
        "SPLIT" => "여러 조각으로 나뉜 모델은 쓸 수 없습니다.",
        "PROJECTOR" | "ADAPTER" | "EMBEDDING" => "대화 모델이 아닙니다.",
        "TOO_LARGE" => "이 컴퓨터의 RAM 으로는 이 모델을 돌리기 어렵습니다.",
        _ => "GGUF 모델 파일이 아닙니다.",
    }
}

/// What a model's server takes of RAM while it runs at context `ctx`: its file and its adapters'
/// (`machine::need`).
fn need_of(sel: &Selection, ctx: u32) -> u64 {
    let adapters = sel.adapters.iter().map(|a| a.bytes).fold(0, u64::saturating_add);
    machine::need(sel.bytes.saturating_add(adapters), ctx)
}

/// The `lora` field of every request to a model with adapters: each adapter by its place, the one
/// at `on` at full scale and the rest off — so the server, which loads them all at scale 0
/// (`--lora-init-without-apply`), runs exactly what the conversation picked.
fn lora_body(adapters: usize, on: Option<usize>) -> Option<serde_json::Map<String, serde_json::Value>> {
    if adapters == 0 {
        return None;
    }
    let list: Vec<serde_json::Value> = (0..adapters).map(|i| serde_json::json!({ "id": i, "scale": if Some(i) == on { 1.0 } else { 0.0 } })).collect();
    let mut body = serde_json::Map::new();
    body.insert("lora".into(), serde_json::Value::Array(list));
    Some(body)
}

/// A GGUF's `general.type` and `general.architecture` (lower case), read through a handle opened
/// on a regular file only.
fn header_arch(path: &std::path::Path) -> Option<(Option<String>, String)> {
    let (file, _) = gguf::open_regular(path).ok()?;
    let header = gguf::read_from(file).ok()?;
    let arch = header.architecture?.to_ascii_lowercase();
    hub::arch_shaped(&arch).then_some((header.kind, arch))
}

/// A model file's `general.architecture` (`None` when it has none of that shape) and quantisation
/// (`None` when unknown), from its header; `None` when the file cannot be read.
fn header_facts(path: &std::path::Path) -> Option<(Option<String>, Option<&'static str>)> {
    let (file, _) = gguf::open_regular(path).ok()?;
    let header = gguf::read_from(file).ok()?;
    let arch = header.architecture.as_deref().map(str::to_ascii_lowercase).filter(|a| hub::arch_shaped(a));
    Some((arch, header.quant().filter(|q| *q != "other")))
}

impl ManagedHttp for LocalModel {
    fn resolve<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<Endpoint, String>> {
        Box::pin(async move {
            let (sel, lora) = self.pick(model).ok_or("내장 모델이 설치되어 있지 않습니다")?;
            let mut up = self.ensure(&sel).await?;
            up.body = lora_body(sel.adapters.len(), lora);
            Ok(up)
        })
    }

    /// What is loaded decides — the model's running server's answer, else its entry's — for the
    /// model a turn is served by (`pick`); an adapter takes what its model takes.
    fn takes_tools(&self, model: &str) -> bool {
        let Some((sel, _)) = self.pick(model) else { return false };
        match self.server_of(&sel.alias).and_then(|s| s.loaded()) {
            Some((alias, tools)) if alias == sel.alias => tools,
            _ => sel.takes_tools().unwrap_or(false),
        }
    }

    /// The name the settings card shows: the model's, and an adapter's after it.
    fn label(&self, model: &str) -> Option<String> {
        let chosen = self.chosen();
        let (sel, at) = chosen.resolve(model)?;
        Some(match at {
            Some(i) => format!("{} + {}", sel.label, sel.adapters.get(i)?.label),
            None => sel.label.clone(),
        })
    }
}

fn is_ours(runner: &Runner) -> bool {
    matches!(runner, Runner::Http(h) if h.r#type == RUNNER_TYPE)
}

/// Writes this type's one record with `aliases` as its models, keeping the id and place of one
/// already there — or removes it when there are none.
async fn write_record(ctx: &dyn RuntimeContext, aliases: &[String]) -> Result<(), String> {
    if aliases.is_empty() {
        return remove_record(ctx).await;
    }
    let _write = runners::write_lock().await;
    let mut list = runners::load(ctx).await?;
    let at = list.iter().position(is_ours);
    let mut record = Runner::Http(HttpRunner {
        id: at.map(|i| list[i].id().to_string()).unwrap_or_default(),
        r#type: RUNNER_TYPE.into(),
        name: RECORD_NAME.into(),
        base_url: PLACEHOLDER_BASE_URL.into(),
        models: aliases.to_vec(),
        ..Default::default()
    });
    record.ensure_id();
    match at {
        Some(i) => list[i] = record,
        None => list.push(record),
    }
    let mut first = true;
    list.retain(|r| !is_ours(r) || std::mem::replace(&mut first, false));
    runners::save(ctx, &list).await.map_err(|e| e.to_string())
}

/// Removes this type's record, and a default that named it (`remove_runner_locked`).
async fn remove_record(ctx: &dyn RuntimeContext) -> Result<(), String> {
    let _write = runners::write_lock().await;
    let ours: Vec<String> = runners::load(ctx).await?.iter().filter(|r| is_ours(r)).map(|r| r.id().to_string()).collect();
    for id in ours {
        runners::remove_runner_locked(ctx, &id).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl LocalModel {
    /// Makes this app's marker, the runner record and the shared `models/` agree with the list, as
    /// a launch finds them after a crash or a damaged `state.json`: the marker names the files the
    /// state does; a record only while a model is added, naming them all; in `models/`, no file but
    /// the added ones', unless another Ari app uses it (a `.part` in `downloads/` stays for its
    /// download to resume). A list with no file of the module's deletes nothing: a damaged state
    /// costs no download.
    pub async fn reconcile(&self, ctx: &dyn RuntimeContext) -> Result<(), String> {
        let chosen = self.chosen().clone();
        if let Err(e) = install::write_marker(&self.layout, &chosen.shared_files(), &chosen.shared_hub()) {
            eprintln!("[localmodel] {e}");
        }
        let own: Vec<&str> = chosen.models.iter().filter(|s| s.is_ours()).filter_map(|s| s.file.as_deref()).chain(chosen.adapter_files()).collect();
        if !own.is_empty() {
            install::keep_only(&self.layout, &own)?;
        }
        let aliases: Vec<String> = chosen.aliases();
        let list = runners::load(ctx).await?;
        let ours: Vec<&Runner> = list.iter().filter(|r| is_ours(r)).collect();
        match &ours[..] {
            [] if aliases.is_empty() => Ok(()),
            [Runner::Http(one)] if one.models == aliases && one.name == RECORD_NAME => Ok(()),
            _ => write_record(ctx, &aliases).await,
        }
    }
}

/// At launch: moves what this app kept in its own folder into the shared one, ends a server a run
/// that died left, registers the runner type, keeps the state, and brings the runner record in
/// line with the selection.
pub fn setup(app: &AppHandle) {
    let (own, shared) = match (app.path().app_data_dir(), app.path().data_dir()) {
        (Ok(own), Ok(data)) => (own.join("localmodel"), install::SHARED_FOLDER.iter().fold(data, |dir, name| dir.join(name))),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("[localmodel] 앱 데이터 폴더를 찾지 못했습니다: {e}");
            return;
        }
    };
    let layout = Layout::new(shared, own, &app.config().identifier);
    // Before the engine may move: a server left from an earlier run may run the old one.
    server::cleanup_orphan(&layout.pidfile(), &layout.old_engine_bin().unwrap_or_else(|| layout.engine_bin()));
    server::cleanup_orphan(&layout.pidfile_of(EngineKind::Mlx), &layout.engine_bin_of(&MLX_ENGINE));
    for (kind, program) in [(EngineKind::Llama, layout.engine_bin()), (EngineKind::Mlx, layout.engine_bin_of(&MLX_ENGINE))] {
        for pidfile in layout.slot_pidfiles(kind) {
            server::cleanup_orphan(&pidfile, &program);
        }
    }
    install::migrate(&layout);
    let state: SharedLocalModel = Arc::new(LocalModel::new(layout));
    managed_http::register(RUNNER_TYPE, state.clone());
    if let Some(ctx) = app.try_state::<SharedRuntime>().map(|c| c.inner().clone()) {
        let state = state.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = state.reconcile(ctx.as_ref()).await {
                eprintln!("[localmodel] 러너 기록을 선택과 맞추지 못했습니다: {e}");
            }
        });
    }
    app.manage(state);
}

/// The servers end with the app.
pub fn stop_on_exit(app: &AppHandle) {
    if let Some(state) = app.try_state::<SharedLocalModel>() {
        tauri::async_runtime::block_on(state.stop(None));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use super::catalog::Model;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const GIB: u64 = 1 << 30;

    fn mac(ram_gib: u64) -> Machine {
        Machine { macos: true, arm64: true, windows: false, x64: false, ram: ram_gib * GIB }
    }

    /// The module's folder with the fake engine where the real one goes and, when `model` is given,
    /// a sparse file of that entry's pinned size.
    fn installed(root: &std::path::Path, model: Option<&Model>) -> Arc<LocalModel> {
        let layout = Layout::in_dir(root);
        std::fs::create_dir_all(layout.engine_home()).unwrap();
        std::fs::write(layout.engine_bin(), server::tests::fake_bytes()).unwrap();
        std::fs::set_permissions(layout.engine_bin(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(model) = model {
            std::fs::create_dir_all(layout.model_file(model).parent().unwrap()).unwrap();
            std::fs::File::create(layout.model_file(model)).unwrap().set_len(model.bytes).unwrap();
        }
        let state = Arc::new(LocalModel::new(layout));
        if let Some(model) = model {
            state.update(|c| c.add(Selection::pinned(model))).unwrap();
        }
        state
    }

    /// Model `alias`'s server.
    fn server(state: &LocalModel, alias: &str) -> Arc<Supervisor> {
        state.server_of(alias).unwrap_or_else(|| panic!("no server for {alias}"))
    }

    fn fail_job(state: &LocalModel, message: &str) {
        state.claim(None, false).unwrap();
        drop(Claimed { state, failure: Some(message.into()) });
    }

    #[test]
    fn the_status_says_what_fits_what_is_recommended_and_where_it_stands() {
        let dir = tempfile::tempdir().unwrap();
        let state = LocalModel::new(Layout::in_dir(dir.path()));
        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        assert_eq!(status["supported"], true);
        assert_eq!(status["reason"], serde_json::Value::Null);
        assert_eq!(status["phase"], serde_json::json!({ "state": "absent" }));
        assert_eq!(status["selected"], serde_json::Value::Null);
        assert!(status.get("installed").is_none(), "the field is gone");
        assert_eq!(status["engine"], serde_json::json!({ "tag": "b13409", "license": "MIT", "installed": false }));
        assert!(status["freeDiskBytes"].as_u64().is_some_and(|b| b > 0));
        let models = status["models"].as_array().unwrap();
        assert_eq!(models.len(), MODELS.len());
        assert_eq!(
            models[1],
            serde_json::json!({
                "id": "gemma-4-e4b", "label": "Gemma 4 E4B", "bytes": 5_154_941_280u64, "minRamBytes": 16 * GIB,
                "license": "Apache-2.0", "page": "https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf",
                "quant": "Q4_0", "fits": true, "recommended": true, "onDisk": false,
            })
        );
        assert_eq!(models.iter().filter(|m| m["fits"] == true).count(), 2);
        // A listed model another Ari app put in the shared folder, at its size, is on disk; adding it fetches nothing.
        std::fs::create_dir_all(state.layout.models_dir()).unwrap();
        let file = std::fs::File::create(state.layout.model_file(&MODELS[0])).unwrap();
        file.set_len(MODELS[0].bytes - 1).unwrap();
        assert!(!state.status(&mac(16)).models[0].on_disk, "a file of another size is not it");
        file.set_len(MODELS[0].bytes).unwrap();
        let on_disk: Vec<bool> = state.status(&mac(16)).models.iter().map(|m| m.on_disk).collect();
        assert_eq!(on_disk[0], true);
        assert!(on_disk[1..].iter().all(|d| !d));

        let intel = state.status(&Machine { arm64: false, ..mac(64) });
        assert_eq!(intel.phase, Phase::Unsupported);
        assert!(intel.reason.is_some() && intel.models.iter().all(|m| !m.recommended));

        state.claim(Some(Progress { what: What::Model, received: 5, total: 10, checking: false }), false).unwrap();
        assert_eq!(
            serde_json::to_value(state.status(&mac(16)).phase).unwrap(),
            serde_json::json!({ "state": "downloading", "what": "model", "received": 5, "total": 10, "checking": false })
        );
        drop(Claimed { state: &state, failure: Some("HTTP 404".into()) });
        assert_eq!(state.status(&mac(16)).phase, Phase::Failed { message: "HTTP 404".into() });
        futures::executor::block_on(state.stop(None));
        assert_eq!(state.status(&mac(16)).phase, Phase::Absent, "a stop clears the failure");
    }

    #[test]
    fn a_download_is_refused_before_anything_is_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let state = LocalModel::new(Layout::in_dir(dir.path()));
        let code = |r: Result<Target, IpcError>| r.map(|t| t.selection.alias).map_err(|e| e.code);
        let plenty = Some(100 * GIB);
        assert_eq!(code(state.check_download("gemma-4-e4b", &Machine { macos: false, ..mac(64) }, plenty)), Err("UNSUPPORTED".into()));
        assert_eq!(code(state.check_download("gemma-5", &mac(64), plenty)), Err("UNKNOWN_MODEL".into()));
        assert_eq!(code(state.check_download("gemma-4-12b", &mac(16), plenty)), Err("TOO_LARGE".into()));
        // The model, the engine and a spare GiB.
        let e4b = catalog::model("gemma-4-e4b").unwrap();
        let needed = e4b.bytes + ENGINE.bytes + GIB;
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), Some(needed - 1))), Err("NO_SPACE".into()));
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), Some(needed))), Ok("gemma-4-e4b".into()));
        assert_eq!(code(state.check_download("h_0011223344556677", &mac(16), plenty)), Err("UNKNOWN_MODEL".into()), "a stale hub id");

        // A full list takes no new model, but one of its own again.
        state.update(|c| c.models = (0..selection::MAX_MODELS).map(|i| Selection { alias: format!("m{i}"), ..Selection::pinned(e4b) }).collect()).unwrap();
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), plenty)), Err("TOO_MANY".into()));
        state.update(|c| c.models[0] = Selection::pinned(e4b)).unwrap();
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), plenty)), Ok("gemma-4-e4b".into()));

        state.claim(None, false).unwrap();
        assert_eq!(state.claim(None, false).unwrap_err().code, "BUSY", "one download or removal at a time");
    }

    #[tokio::test]
    async fn the_module_writes_exactly_one_record_and_removes_it() {
        let ctx = InMemoryRuntimeContext::new();
        let other = Runner::Http(HttpRunner { id: "rnr_other".into(), r#type: "ollama".into(), name: "o".into(), base_url: "http://127.0.0.1:11434/v1".into(), ..Default::default() });
        runners::save(&ctx, std::slice::from_ref(&other)).await.unwrap();

        write_record(&ctx, &[MODELS[0].id.to_string()]).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        let [_, Runner::Http(first)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((first.r#type.as_str(), first.name.as_str(), first.base_url.as_str()), (RUNNER_TYPE, RECORD_NAME, PLACEHOLDER_BASE_URL));
        assert_eq!((first.api_key.as_deref(), &first.models[..]), (None, &["gemma-4-e2b".to_string()][..]));

        write_record(&ctx, &[MODELS[1].id.to_string(), MODELS[0].id.to_string()]).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        let [_, Runner::Http(second)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((second.id.as_str(), &second.models[..]), (first.id.as_str(), &["gemma-4-e4b".to_string(), "gemma-4-e2b".to_string()][..]), "the same record, both models");

        write_record(&ctx, &[]).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.id == "rnr_other"));
    }

    /// The whole way: the stored record, `managed_http::live`, a lazy start of the engine on its
    /// socket, and the key it is started with — the only way in, as a request without it shows.
    #[tokio::test]
    async fn a_runner_of_the_module_starts_its_server_when_called_and_holds_it_to_the_key() {
        use crate::runtime::providers::{self, Message, ModelRequest, ToolChoice};
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), Some(&MODELS[0]));
        managed_http::register("test-localmodel-module", state.clone());
        let record = HttpRunner {
            id: "rnr_local".into(),
            r#type: "test-localmodel-module".into(),
            name: "Gemma 4 E2B".into(),
            base_url: PLACEHOLDER_BASE_URL.into(),
            models: vec!["gemma-4-e2b".into()],
            ..Default::default()
        };
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready);
        let pidfile = state.layout.slot_pidfile(EngineKind::Llama, "gemma-4-e2b");
        assert!(!pidfile.exists(), "nothing runs until a runner is called");

        // A failed download does not hide the server that runs.
        fail_job(&state, "HTTP 404");
        let models = crate::runtime::probe::http_models(&record).await.unwrap();
        assert_eq!(models, vec!["gemma-4-e2b".to_string()]);
        assert_eq!(state.status(&mac(16)).phase, Phase::Running);
        assert!(pidfile.exists());

        let req = ModelRequest {
            model: "gemma-4-e2b".into(),
            system: None,
            messages: vec![Message::User("안녕".into())],
            tools: vec![],
            choice: ToolChoice::Auto,
            max_output_tokens: 64,
            pictures: Vec::new(),
            result_pictures: Vec::new(),
        };
        let reply = providers::complete(&record, &req, &crate::runtime::cancel::Cancel::new()).await.unwrap();
        assert_eq!(reply.text, "네.");

        let live = managed_http::live(&record, "gemma-4-e2b").await.unwrap();
        assert_eq!(live.socket.as_deref(), Some(state.layout.slot_dir(EngineKind::Llama, "gemma-4-e2b").join("l.sock").as_path()));
        assert_eq!(live.served_model.as_deref(), Some("gemma-4-e2b"), "requests name the model served");
        let bare = crate::http::over_socket(crate::http::builder(), live.socket.as_deref()).build().unwrap();
        let answer = bare.get(format!("{}/models", live.base_url)).send().await.unwrap();
        assert_eq!(answer.status(), 401, "without the key nothing but /health answers");

        assert!(state.takes_tools("gemma-4-e2b") && state.takes_tools("other"), "a name not added is served by the default");
        state.stop(None).await;
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready);
    }

    #[test]
    fn without_an_installed_model_nothing_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let err = futures::executor::block_on(state.resolve("gemma-4-e2b")).err().unwrap();
        assert!(err.contains("설치되어 있지 않습니다"), "{err}");
    }

    /// Serves `body` to every request; after `stall` bytes, when given, it sends nothing more.
    async fn serve(body: Vec<u8>, stall: Option<usize>) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.write_all(&body[..stall.unwrap_or(body.len())]).await;
                    if stall.is_some() {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                });
            }
        });
        base
    }

    fn pinned(model: &Model, fetch: Fetch) -> Target {
        Target { selection: Selection::pinned(model), fetch, remote: None }
    }

    /// An engine that is never asked for: the test's engine is in place.
    fn unused() -> Fetch {
        Fetch { url: "http://127.0.0.1:9/never".into(), bytes: 1, sha256: "0".repeat(64) }
    }

    /// Serves `body`, a `Range: bytes=<n>-` from `n` with a 206; after offset `stall`, when given,
    /// it sends nothing more. Each request's range start is logged.
    async fn serve_ranges(body: Vec<u8>, stall: Option<usize>) -> (String, Arc<Mutex<Vec<Option<usize>>>>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (body, seen) = (body.clone(), Arc::clone(&seen));
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                    let start = head.lines().find_map(|l| l.strip_prefix("range: bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
                    seen.lock().unwrap().push(start);
                    let from = start.unwrap_or(0);
                    let reply = match start {
                        Some(n) => format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {n}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len() - 1, body.len(), body.len() - n),
                        None => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()),
                    };
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.write_all(&body[from..stall.unwrap_or(body.len()).max(from)]).await;
                    if stall.is_some() {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                });
            }
        });
        (base, log)
    }

    /// Bytes a hash notices out of place.
    fn varied(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn part_of(state: &LocalModel, file: &str) -> std::path::PathBuf {
        state.layout.partial(file)
    }

    fn fetch_of(base: &str, body: &[u8]) -> Fetch {
        Fetch { url: format!("{base}/f"), bytes: body.len() as u64, sha256: Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect() }
    }

    /// An engine archive holding the fake `llama-server`.
    fn engine_archive() -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        let fake = server::tests::fake_bytes();
        header.set_size(fake.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, format!("{}/{}", ENGINE.dir, ENGINE.binary), &fake[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    async fn phase_becomes(state: &LocalModel, want: impl Fn(&Phase) -> bool) -> Phase {
        for _ in 0..200 {
            let now = state.status(&mac(16)).phase;
            if want(&now) {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("still {:?}", state.status(&mac(16)).phase);
    }

    /// A download job from start to end: the engine, then the model; a cancel ends it with no
    /// failure and keeps what came; the next one finishes and writes the record; a removal takes
    /// the model and the record away.
    #[tokio::test]
    async fn a_download_job_runs_its_phases_can_be_cancelled_and_its_result_removed() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(LocalModel::new(Layout::in_dir(dir.path())));
        let ctx: crate::runtime::SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let archive = engine_archive();
        let engine = fetch_of(&serve(archive.clone(), None).await, &archive);
        let body = vec![7u8; 300_000];
        let stalled = fetch_of(&serve(body.clone(), Some(100_000)).await, &body);

        state.start_job(ctx.clone(), pinned(&MODELS[0], stalled), engine).unwrap();
        assert!(matches!(state.status(&mac(16)).phase, Phase::Downloading { what: What::Engine, .. }));
        assert_eq!(state.claim(None, false).unwrap_err().code, "BUSY");
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { what: What::Model, received: 100_000, total: 300_000, checking: false })).await;
        assert!(state.layout.engine_installed());
        assert!(state.status(&mac(16)).paused.is_none(), "not while it runs");
        state.cancel();
        assert_eq!(phase_becomes(&state, |p| !matches!(p, Phase::Downloading { .. })).await, Phase::Absent, "a cancel is no failure");
        idle(&state).await;
        assert_eq!(state.status(&mac(16)).paused.map(|p| (p.id, p.received)), Some(("gemma-4-e2b".to_string(), 100_000)), "paused");
        assert!(runners::load(ctx.as_ref()).await.unwrap().is_empty());

        // The engine is in: the next job starts with the model.
        let whole = fetch_of(&serve(body.clone(), None).await, &body);
        let unused = Fetch { url: "http://127.0.0.1:9/never".into(), bytes: 1, sha256: "0".repeat(64) };
        state.start_job(ctx.clone(), pinned(&MODELS[0], whole), unused).unwrap();
        assert!(matches!(state.status(&mac(16)).phase, Phase::Downloading { what: What::Model, total: 300_000, .. }));
        phase_becomes(&state, |p| !matches!(p, Phase::Downloading { .. })).await;
        assert_eq!(std::fs::read(state.layout.model_file(&MODELS[0])).unwrap(), body);
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.r#type == RUNNER_TYPE && h.models == ["gemma-4-e2b"]));
        let status = state.status(&mac(16));
        assert_eq!((status.selected.map(|s| s.id), status.added.len()), (Some("gemma-4-e2b".to_string()), 1));
        assert_eq!(selection::load(&state.layout).models.first().map(|s| s.alias.clone()), Some("gemma-4-e2b".to_string()), "saved");
        assert!(state.status(&mac(16)).paused.is_none() && selection::load(&state.layout).paused.is_none(), "done, not paused");

        assert_eq!(state.remove(ctx.as_ref(), "gemma-4-e4b").await.unwrap_err().code, "UNKNOWN_MODEL");
        state.remove(ctx.as_ref(), "gemma-4-e2b").await.unwrap();
        assert!(!state.layout.model_file(&MODELS[0]).exists());
        assert!(runners::load(ctx.as_ref()).await.unwrap().is_empty());
        assert!(state.layout.engine_installed(), "the engine stays");
        assert!(state.status(&mac(16)).selected.is_none());
    }

    /// A pause keeps the bytes and survives a restart; the download goes on from them — shown at
    /// once, asked of the server with `Range` — and ends with the right file; then nothing is paused.
    #[tokio::test]
    async fn a_paused_download_goes_on_from_its_bytes_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let body = varied(300_000);
        let (stalled, _) = serve_ranges(body.clone(), Some(120_000)).await;
        state.start_job(ctx.clone(), pinned(&MODELS[0], fetch_of(&stalled, &body)), unused()).unwrap();
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { received: 120_000, .. })).await;
        state.cancel();
        idle(&state).await;
        let shown = serde_json::to_value(state.status(&mac(16)).paused).unwrap();
        assert_eq!(shown, serde_json::json!({ "id": "gemma-4-e2b", "label": "Gemma 4 E2B", "received": 120_000, "total": MODELS[0].bytes, "kind": "pinned" }));

        let reopened = Arc::new(LocalModel::new(Layout::in_dir(dir.path())));
        assert_eq!(reopened.status(&mac(16)).paused.map(|p| p.received), Some(120_000), "after a restart");
        let mut target = reopened.check_download("gemma-4-e2b", &mac(16), Some(100 * GIB)).unwrap();
        let (whole, log) = serve_ranges(body.clone(), None).await;
        target.fetch = fetch_of(&whole, &body);
        reopened.start_job(ctx.clone(), target, unused()).unwrap();
        assert!(matches!(reopened.status(&mac(16)).phase, Phase::Downloading { what: What::Model, received: 120_000, .. }), "the kept bytes, at once");
        idle(&reopened).await;
        assert_eq!(*log.lock().unwrap(), [Some(120_000)], "asked from where it stopped");
        assert_eq!(std::fs::read(reopened.layout.model_file(&MODELS[0])).unwrap(), body);
        let status = reopened.status(&mac(16));
        assert_eq!((status.paused.is_none(), status.selected.map(|s| s.id)), (true, Some("gemma-4-e2b".to_string())));
        assert!(!part_of(&reopened, MODELS[0].file).exists());
    }

    /// A paused hub download is known after a restart by its record alone — no list fetched; a
    /// download of another model discards it; a discard deletes the bytes and the record, and is
    /// refused while a job runs.
    #[tokio::test]
    async fn a_paused_hub_download_outlives_a_restart_and_goes_with_another_download_or_a_discard() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let body = varied(200_000);
        let model = hub_model("ggml-org/M-GGUF", &body);
        let (id, file) = (model.id.clone(), selection::hub_file(&model.sha256));
        state.hub().models.push(model.clone());
        let mut target = state.check_download(&id, &mac(16), Some(100 * GIB)).unwrap();
        target.fetch.url = format!("{}/f", serve_ranges(body.clone(), Some(50_000)).await.0);
        state.start_job(ctx.clone(), target, unused()).unwrap();
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { received: 50_000, .. })).await;
        state.cancel();
        idle(&state).await;

        let reopened = Arc::new(LocalModel::new(Layout::in_dir(dir.path())));
        assert!(reopened.hub().models.is_empty());
        let paused = reopened.status(&mac(16)).paused.unwrap();
        assert_eq!((paused.id.as_str(), paused.label.as_str(), paused.received, paused.total, paused.kind), (id.as_str(), "M", 50_000, 200_000, Kind::Hub));
        let target = reopened.check_download(&id, &mac(16), Some(100 * GIB)).unwrap();
        assert_eq!((target.fetch.url, target.fetch.sha256, target.selection.file), (hub::file_url(&model.repo, &model.commit, &model.file), model.sha256.clone(), Some(file.clone())));

        // Another model: the paused one goes once that one starts.
        let other = varied(1000);
        let (whole, _) = serve_ranges(other.clone(), None).await;
        reopened.start_job(ctx.clone(), pinned(&MODELS[0], fetch_of(&whole, &other)), unused()).unwrap();
        idle(&reopened).await;
        assert!(!part_of(&reopened, &file).exists() && reopened.status(&mac(16)).paused.is_none());
        assert!(selection::load(&reopened.layout).paused.is_none());

        // Paused again, then discarded.
        let (stalled, _) = serve_ranges(body.clone(), Some(50_000)).await;
        reopened.hub().models.push(model);
        let mut target = reopened.check_download(&id, &mac(16), Some(100 * GIB)).unwrap();
        target.fetch.url = format!("{stalled}/f");
        reopened.start_job(ctx.clone(), target, unused()).unwrap();
        phase_becomes(&reopened, |p| matches!(p, Phase::Downloading { received: 50_000, .. })).await;
        assert_eq!(reopened.discard().unwrap_err().code, "BUSY", "not while it runs");
        reopened.cancel();
        idle(&reopened).await;
        assert!(part_of(&reopened, &file).exists());
        reopened.discard().unwrap();
        assert!(!part_of(&reopened, &file).exists() && reopened.status(&mac(16)).paused.is_none());
        assert!(selection::load(&reopened.layout).paused.is_none());
        assert_eq!(reopened.status(&mac(16)).selected.map(|s| s.id), Some("gemma-4-e2b".to_string()), "the selection stays");
    }

    /// A pause in the engine step: the model's download is paused at what it holds — nothing yet —
    /// and the engine archive's `.part` stays; the next run goes on with both.
    #[tokio::test]
    async fn a_pause_in_the_engine_step_is_a_paused_download_too() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(LocalModel::new(Layout::in_dir(dir.path())));
        let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let archive = engine_archive();
        let half = archive.len() / 2;
        let (stalled, _) = serve_ranges(archive.clone(), Some(half)).await;
        let body = varied(1000);
        let (model, _) = serve_ranges(body.clone(), None).await;
        state.start_job(ctx.clone(), pinned(&MODELS[0], fetch_of(&model, &body)), fetch_of(&stalled, &archive)).unwrap();
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { what: What::Engine, received, .. } if *received == half as u64)).await;
        state.cancel();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!((status.phase, status.paused.map(|p| (p.id, p.received))), (Phase::Absent, Some(("gemma-4-e2b".to_string(), 0))));
        let engine_part = state.layout.downloads().join(format!("{}.tar.gz.part", ENGINE.dir));
        assert_eq!(std::fs::metadata(&engine_part).unwrap().len(), half as u64);

        let (whole, log) = serve_ranges(archive.clone(), None).await;
        state.start_job(ctx.clone(), pinned(&MODELS[0], fetch_of(&model, &body)), fetch_of(&whole, &archive)).unwrap();
        idle(&state).await;
        assert_eq!(*log.lock().unwrap(), [Some(half)]);
        assert!(state.layout.engine_installed() && state.status(&mac(16)).paused.is_none());
        assert_eq!(std::fs::read(state.layout.model_file(&MODELS[0])).unwrap(), body);
    }

    /// A GGUF header of a plain chat model, as another program would keep it.
    fn a_gguf(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, gguf::tests::write_gguf(&gguf::tests::model_kvs(8192))).unwrap();
        path.canonicalize().unwrap()
    }

    /// A context whose file dialog answers `files` once.
    fn picking(files: Vec<std::path::PathBuf>) -> SharedRuntime {
        let mem = InMemoryRuntimeContext::new();
        mem.ui_script().push_files(files);
        Arc::new(mem)
    }

    async fn idle(state: &LocalModel) {
        for _ in 0..400 {
            if !state.job().busy {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("still busy: {:?}", state.status(&mac(16)).phase);
    }

    fn file_as_it_was(path: &std::path::Path) -> (u64, std::time::SystemTime) {
        let md = std::fs::metadata(path).unwrap();
        (md.len(), md.modified().unwrap())
    }

    /// A picked file: listed with no path, added without starting anything, started by the first
    /// turn that names it — run where it is, its tools learned from its server — and only
    /// forgotten on removal.
    #[tokio::test]
    async fn a_picked_file_is_added_unstarted_runs_in_place_on_a_turn_and_removal_only_forgets_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "Some-Model-Q4_K_M.gguf");
        let before = file_as_it_was(&file);
        let ctx = picking(vec![file.clone()]);

        let list = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap();
        let shown = serde_json::to_value(&list).unwrap();
        assert_eq!(
            shown["entries"][0],
            serde_json::json!({ "id": list.entries[0].id, "label": "Some-Model-Q4_K_M", "source": "picked", "bytes": before.0,
                "usable": true, "reason": null, "ctx": 8192, "quant": "Q4_K_M", "engine": "llama" })
        );
        assert!(!shown.to_string().contains(store.path().to_str().unwrap()));
        assert_eq!(state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries.len(), 1, "a cancelled dialog changes nothing");

        let candidate = state.candidate(&list.entries[0].id, &mac(16)).unwrap();
        assert_eq!(state.candidate("f_0000000000000000", &mac(16)).unwrap_err().code, "UNKNOWN_MODEL");
        state.start_use(ctx.clone(), candidate).await.unwrap();
        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        assert_eq!(status["phase"], serde_json::json!({ "state": "ready" }), "adding starts nothing");
        assert_eq!((&status["selected"]["server"], &status["selected"]["tools"]), (&serde_json::json!("stopped"), &serde_json::json!("unknown")));
        let alias = status["selected"]["id"].as_str().unwrap().to_string();
        assert!(alias.starts_with("local-some-model-q4_k_m-"), "{alias}");
        assert!(state.server_of(&alias).is_none() && !state.layout.slot_dir(EngineKind::Llama, &alias).join("seen").exists());

        // A conversation's turn starts it.
        state.resolve("anything").await.unwrap();
        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        assert_eq!(status["phase"], serde_json::json!({ "state": "running" }));
        assert_eq!(
            status["selected"],
            serde_json::json!({ "kind": "found", "id": alias, "label": "Some-Model-Q4_K_M", "bytes": before.0, "ctx": 8192,
                "tools": "yes", "source": "picked", "missing": false, "engine": "llama", "server": "running", "failure": null,
                "arch": null, "quant": "Q4_K_M", "adapters": [], "removal": "found_file" })
        );
        assert_eq!(status["added"], serde_json::json!([status["selected"]]));
        assert!(!status.to_string().contains(store.path().to_str().unwrap()), "no path in what a page reads");
        let seen = std::fs::read_to_string(state.layout.slot_dir(EngineKind::Llama, &alias).join("seen")).unwrap();
        assert!(seen.contains(&format!("--model {}", file.display())), "run where it is: {seen}");
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == [alias.clone()] && h.name == RECORD_NAME));
        assert!(state.takes_tools("anything"));

        state.remove(ctx.as_ref(), &alias).await.unwrap();
        assert!(state.status(&mac(16)).selected.is_none() && runners::load(ctx.as_ref()).await.unwrap().is_empty());
        assert_eq!(file_as_it_was(&file), before, "not touched");
    }

    /// A found file that changed is not added, and the list stays; a found model whose server takes
    /// no tools gets none once a turn started it, whatever model a conversation names; a file that
    /// changed after is not run.
    #[tokio::test]
    async fn a_changed_file_is_not_added_or_run_and_tools_are_learned_on_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), Some(&MODELS[0]));
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "m.gguf");
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        let candidate = state.candidate(&id, &mac(16)).unwrap();

        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"x").unwrap();
        state.start_use(ctx.clone(), candidate.clone()).await.unwrap();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!(status.phase, Phase::Failed { message: GONE.into() });
        assert_eq!(status.selected.map(|s| s.id), Some("gemma-4-e2b".to_string()), "the previous selection stays");
        assert!(state.takes_tools("gemma-4-e2b"));

        std::fs::write(&file, gguf::tests::write_gguf(&gguf::tests::model_kvs(8192))).unwrap();
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        std::fs::write(state.layout.engine_home().join("no-tools"), "").unwrap();
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).await.unwrap();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!((status.phase, status.selected.as_ref().map(|s| s.tools)), (Phase::Ready, Some("unknown")), "added, not started");
        let found = status.selected.unwrap().id;
        state.resolve(&found).await.unwrap();
        let status = state.status(&mac(16));
        assert_eq!((status.phase, status.selected.as_ref().map(|s| s.tools)), (Phase::Running, Some("no")));
        assert!(!state.takes_tools(&found) && !state.takes_tools("stale-name"), "a model whose server takes no tools gets none");
        assert!(state.takes_tools("gemma-4-e2b"), "each model its own");
        assert_eq!(status.added.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), [found.as_str(), "gemma-4-e2b"], "added beside it, the default");
        state.stop(None).await;
        assert!(!state.takes_tools(&found), "learned, and kept");
        assert_eq!(selection::load(&state.layout).models[0].tools, Some(false));

        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        assert!(state.status(&mac(16)).selected.unwrap().missing);
        assert_eq!(state.resolve(&found).await.err().as_deref(), Some(GONE));

        // A model added already: made the default, and not started.
        state.start_use(ctx.clone(), state.candidate("gemma-4-e2b", &mac(16)).unwrap()).await.unwrap();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!(status.selected.map(|s| (s.id, s.server)), Some(("gemma-4-e2b".to_string(), "stopped")));
        assert_eq!(status.phase, Phase::Ready);
        // Added again from a fresh pick of the same file, it keeps what was learned of tools.
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
        let id = state.pick_file(picking(vec![file.clone()]), 16 * GIB).await.unwrap().entries[0].id.clone();
        let again = state.candidate(&id, &mac(16)).unwrap();
        assert_eq!(again.alias, found);
        state.start_use(ctx.clone(), again).await.unwrap();
        idle(&state).await;
        assert_ne!(state.status(&mac(16)).selected.map(|s| s.tools), Some("no"), "a changed file is learned again");
        state.stop(None).await;
    }

    #[tokio::test]
    async fn the_dialog_takes_one_gguf_from_outside_the_modules_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), Some(&MODELS[0]));
        let store = tempfile::tempdir().unwrap();
        let (a, b) = (a_gguf(store.path(), "a.gguf"), a_gguf(store.path(), "b.gguf"));
        std::fs::write(store.path().join("c.gguf"), "text").unwrap();
        let code = |files: Vec<std::path::PathBuf>| {
            let state = state.clone();
            async move { state.pick_file(picking(files), 16 * GIB).await.err().map(|e| e.code) }
        };
        assert_eq!(code(vec![a.clone(), b]).await.as_deref(), Some("ONE_FILE"));
        assert_eq!(code(vec![store.path().join("c.gguf")]).await.as_deref(), Some("NOT_GGUF"));
        assert_eq!(code(vec![state.layout.model_file(&MODELS[0])]).await.as_deref(), Some("OWN_FOLDER"));
        assert_eq!(code(vec![a.clone()]).await, None);
        assert_eq!(code(vec![a]).await, None);
        assert_eq!(state.found_list().entries.len(), 1, "the same file once");
        assert!(!state.found_list().scanned, "a pick is no scan");
    }

    fn hub_model(repo: &str, body: &[u8]) -> hub::HubModel {
        let sha256: String = Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect();
        // Another file of the repository, another name — and so another id, as in the list.
        let file = format!("M-{}-Q4_K_M.gguf", &sha256[..8]);
        hub::HubModel {
            kind: hub::HubKind::Model,
            id: hub::id_of(repo, &"c".repeat(40), &file),
            repo: repo.into(),
            publisher: "ggml-org".into(),
            commit: "c".repeat(40),
            file,
            bytes: body.len() as u64,
            sha256,
            license: "mit".into(),
            label: "M".into(),
            updated: String::new(),
            quant: "Q4_K_M",
            tools_hint: Some(true),
            model_ctx: Some(32768),
            arch: Some("llama".into()),
            base_model: None,
        }
    }

    /// A LoRA adapter's GGUF header for models of `arch`.
    fn adapter_bytes(arch: &str) -> Vec<u8> {
        use gguf::tests::V;
        gguf::tests::write_gguf(&[("general.architecture", V::Str(arch)), ("general.type", V::Str("adapter")), ("adapter.type", V::Str("lora"))])
    }

    /// A found model added from `store`, with the context that adds it (and answers `files` to
    /// the next file dialogs): its alias.
    async fn found_model(state: &Arc<LocalModel>, store: &std::path::Path, dialogs: Vec<Vec<std::path::PathBuf>>) -> (String, SharedRuntime) {
        let mem = InMemoryRuntimeContext::new();
        mem.ui_script().push_files(vec![a_gguf(store, "Base-Q4_K_M.gguf")]);
        for files in dialogs {
            mem.ui_script().push_files(files);
        }
        let ctx: SharedRuntime = Arc::new(mem);
        let list = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap();
        let candidate = state.candidate(&list.entries[0].id, &mac(16)).unwrap();
        state.start_use(ctx.clone(), candidate).await.unwrap();
        (state.status(&mac(16)).selected.unwrap().id, ctx)
    }

    /// A LoRA file the user picks is added to a model only when it is an adapter of the model's
    /// architecture; it shows as a model of its own in the record, runs on the model's one server
    /// (loaded at scale 0), and a turn naming it turns it alone on; a turn naming the model turns
    /// every adapter off. Removing it forgets it, leaves the file, and the record loses it.
    #[tokio::test]
    async fn a_picked_lora_runs_on_its_models_server_when_a_turn_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let other = a_gguf(store.path(), "Other-Q4_K_M.gguf");
        let wrong = store.path().join("qwen-lora.gguf");
        std::fs::write(&wrong, adapter_bytes("qwen4exp")).unwrap();
        let lora = store.path().join("Ko-LoRA-F16.gguf");
        std::fs::write(&lora, adapter_bytes("llama")).unwrap();
        let lora = lora.canonicalize().unwrap();
        let (alias, ctx) = found_model(&state, store.path(), vec![vec![other], vec![wrong.clone()], vec![lora.clone()], vec![lora.clone()]]).await;

        assert_eq!(state.pick_lora(ctx.clone(), &alias).await.unwrap_err().code, "NOT_ADAPTER", "a model is no adapter");
        assert_eq!(state.pick_lora(ctx.clone(), &alias).await.unwrap_err().code, "MISMATCH");
        assert_eq!(state.pick_lora(ctx.clone(), "nobody").await.unwrap_err().code, "UNKNOWN_MODEL");
        state.pick_lora(ctx.clone(), &alias).await.unwrap();
        assert_eq!(state.pick_lora(ctx.clone(), &alias).await.unwrap_err().code, "ADDED");
        assert!(state.pick_lora(ctx.clone(), &alias).await.is_ok(), "a cancelled dialog changes nothing");

        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        let added = &status["selected"]["adapters"];
        let lora_alias = added[0]["id"].as_str().unwrap().to_string();
        assert!(lora_alias.starts_with(&format!("{alias}.lora-ko-lora-f16-")), "{lora_alias}");
        assert_eq!(added[0]["source"], "picked");
        assert_eq!(status["selected"]["arch"], "llama");
        assert!(!status.to_string().contains(store.path().to_str().unwrap()), "no path in what a page reads");
        let record = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&record[..], [Runner::Http(h)] if h.models == [alias.clone(), lora_alias.clone()]), "both are models a conversation picks");

        let with = state.resolve(&lora_alias).await.unwrap();
        assert_eq!(with.model.as_deref(), Some(alias.as_str()), "the request names the model the server loaded");
        assert_eq!(with.body.map(serde_json::Value::Object), Some(serde_json::json!({ "lora": [{ "id": 0, "scale": 1.0 }] })));
        let without = state.resolve(&alias).await.unwrap();
        assert_eq!(without.body.map(serde_json::Value::Object), Some(serde_json::json!({ "lora": [{ "id": 0, "scale": 0.0 }] })));
        assert_eq!(state.takes_tools(&lora_alias), state.takes_tools(&alias));
        // Shown by the names the settings card shows, never the made-up alias.
        let model_label = status["selected"]["label"].as_str().unwrap().to_string();
        let lora_label = added[0]["label"].as_str().unwrap().to_string();
        assert_eq!(ManagedHttp::label(state.as_ref(), &alias), Some(model_label.clone()));
        assert_eq!(ManagedHttp::label(state.as_ref(), &lora_alias), Some(format!("{model_label} + {lora_label}")));
        assert_eq!(ManagedHttp::label(state.as_ref(), "stale-name"), None);
        let seen = std::fs::read_to_string(state.layout.slot_dir(EngineKind::Llama, &alias).join("seen")).unwrap();
        assert!(seen.contains(&format!("--lora {} --lora-init-without-apply", lora.display())), "{seen}");
        assert!(state.server_of(&lora_alias).is_none(), "no server of its own");

        state.remove_lora(ctx.as_ref(), &alias, &lora_alias).await.unwrap();
        assert!(state.status(&mac(16)).selected.unwrap().adapters.is_empty());
        assert_eq!(server(&state, &alias).state(), State::Stopped, "the next turn starts it without the adapter");
        let record = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&record[..], [Runner::Http(h)] if h.models == [alias.clone()]));
        assert!(lora.exists(), "a picked file is only forgotten");
        assert!(state.resolve(&lora_alias).await.unwrap().body.is_none(), "a removed adapter's name gets the default, plain");
    }

    /// A LoRA from a search is downloaded into the shared folder, checked to be an adapter of the
    /// model's architecture, and added; removing the model deletes it with the model's own files.
    #[tokio::test]
    async fn a_hub_lora_is_downloaded_checked_and_goes_with_its_model() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let (alias, ctx) = found_model(&state, store.path(), Vec::new()).await;
        let body = adapter_bytes("llama");
        let sha256: String = Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
        let lora = hub::HubModel {
            kind: hub::HubKind::Lora,
            quant: "LoRA",
            tools_hint: None,
            model_ctx: None,
            base_model: Some("acme/Base".into()),
            file: "base-ko-lora-f16.gguf".into(),
            sha256: sha256.clone(),
            bytes: body.len() as u64,
            label: "Base-Ko-LoRA".into(),
            ..hub_model("someone/Base-Ko-LoRA", &body)
        };
        let mismatched = hub::HubModel { id: "h_0000000000000001".into(), arch: Some("qwen4exp".into()), ..lora.clone() };
        let model_entry = hub_model("ggml-org/M-GGUF", b"m");
        state.hub().models.extend([lora.clone(), mismatched.clone(), model_entry.clone()]);

        assert_eq!(state.check_lora(&alias, &mismatched.id, None).await.unwrap_err().code, "MISMATCH");
        assert_eq!(state.check_lora(&alias, &model_entry.id, None).await.unwrap_err().code, "UNKNOWN_LORA", "a model is no adapter");
        assert_eq!(state.check_lora(&alias, &lora.id, Some(0)).await.unwrap_err().code, "NO_SPACE");
        let (adapter, mut fetch) = state.check_lora(&alias, &lora.id, None).await.unwrap();
        fetch.url = format!("{}/f", serve(body.clone(), None).await);
        state.start_lora_download(ctx.clone(), alias.clone(), adapter, fetch).unwrap();
        idle(&state).await;
        let selected = state.status(&mac(16)).selected.unwrap();
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready, "{:?}", state.status(&mac(16)).phase);
        let [added] = &selected.adapters[..] else { panic!("one adapter: {:?}", selected.adapters) };
        assert_eq!((added.kind, added.source.as_str(), added.missing), (Kind::Hub, "someone/Base-Ko-LoRA", false));
        let file = selection::hub_file(&sha256);
        assert!(models_left(&state).contains(&file));
        let marker = std::fs::read_to_string(state.layout.shared_root().join("users").join("test.app.json")).unwrap();
        assert!(marker.contains(&file), "no other app deletes it: {marker}");
        assert!(!marker.contains("someone/Base-Ko-LoRA"), "other apps do not list an adapter as a model: {marker}");

        // A launch's cleanup keeps it.
        state.reconcile(ctx.as_ref()).await.unwrap();
        assert!(models_left(&state).contains(&file));

        state.remove(ctx.as_ref(), &alias).await.unwrap();
        assert!(!models_left(&state).contains(&file), "it goes with its model");
    }

    /// A hub model downloaded through its id from a test server in place of Hugging Face.
    async fn download_hub(state: &Arc<LocalModel>, ctx: &SharedRuntime, model: hub::HubModel, body: &[u8]) {
        let id = model.id.clone();
        state.hub().models.push(model);
        let mut target = state.check_download(&id, &mac(16), Some(100 * GIB)).unwrap();
        assert_eq!((target.selection.kind, target.selection.file.as_deref().map(selection::is_hub_file)), (Kind::Hub, Some(true)));
        target.fetch.url = format!("{}/f", serve(body.to_vec(), None).await);
        state.start_job(ctx.clone(), target, unused()).unwrap();
        idle(state).await;
    }

    fn models_left(state: &LocalModel) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(state.layout.models_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// Hub downloads, end to end, while a found model runs: each is added beside it as the default,
    /// nothing is stopped or deleted, another file of the same repository is another model, and each
    /// runs on its own server — at once while RAM holds them, and the one asked for longest ago
    /// makes room when it does not. A removal takes one model's file and server only.
    #[tokio::test]
    async fn added_models_run_side_by_side_as_ram_allows() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "Found-Q4_K_M.gguf");
        let before = file_as_it_was(&file);
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).await.unwrap();
        idle(&state).await;
        let found = state.aliases()[0].clone();
        state.resolve(&found).await.unwrap();
        assert_eq!(state.status(&mac(16)).phase, Phase::Running);

        let (a, b) = (vec![1u8; 4000], vec![2u8; 5000]);
        download_hub(&state, &ctx, hub_model("ggml-org/M-GGUF", &a), &a).await;
        let status = state.status(&mac(16));
        assert_eq!(status.phase, Phase::Running, "the found model's server runs on");
        let first = status.selected.unwrap();
        assert_eq!((first.kind, first.source.as_str(), first.tools), (Kind::Hub, "ggml-org/M-GGUF", "unknown"));
        let file_a = selection::hub_file(&hub_model("", &a).sha256);
        download_hub(&state, &ctx, hub_model("ggml-org/M-GGUF", &b), &b).await;
        let second = state.status(&mac(16)).selected.unwrap();
        assert_ne!(second.id, first.id, "same repository, another file, another alias");
        let file_b = selection::hub_file(&hub_model("", &b).sha256);
        assert_eq!(models_left(&state), { let mut m = vec![file_a.clone(), file_b.clone()]; m.sort(); m });
        assert_eq!(file_as_it_was(&file), before, "the found file is not the module's");
        assert_eq!(state.aliases(), [second.id.clone(), first.id.clone(), found.clone()]);
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == state.aliases()), "{list:?}");

        // A conversation's model picks its server; all three run at once.
        for (alias, file) in [(&first.id, &file_a), (&second.id, &file_b)] {
            let up = state.resolve(alias).await.unwrap();
            assert_eq!(up.model.as_deref(), Some(alias.as_str()));
            let seen = std::fs::read_to_string(state.layout.slot_dir(EngineKind::Llama, alias).join("seen")).unwrap();
            assert!(seen.contains(file.as_str()), "{seen}");
        }
        let running = |state: &LocalModel| {
            let mut on: Vec<String> = state.status(&mac(16)).added.into_iter().filter(|a| a.server == "running").map(|a| a.id).collect();
            on.sort();
            on
        };
        let mut all = state.aliases();
        all.sort();
        assert_eq!(running(&state), all);
        assert_ne!(server(&state, &first.id).loaded(), None);

        // RAM for one at a time: the one asked for longest ago is stopped first.
        state.stop(None).await;
        state.ram.store(5 * GIB, Ordering::Relaxed);
        state.resolve(&first.id).await.unwrap();
        state.resolve(&second.id).await.unwrap();
        assert_eq!(running(&state), [second.id.clone()]);
        state.resolve(&first.id).await.unwrap();
        assert_eq!(running(&state), [first.id.clone()]);

        state.remove(ctx.as_ref(), &first.id).await.unwrap();
        assert_eq!(models_left(&state), [file_b.clone()]);
        assert_eq!(state.aliases(), [second.id.clone(), found.clone()]);
        assert!(state.server_of(&first.id).is_none() && running(&state).is_empty());
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == [second.id.clone(), found.clone()]));
        assert!(state.takes_tools(&first.id) == state.takes_tools(&second.id), "a removed model's name is served by the default");
        state.stop(None).await;
    }

    /// A refresh that fails keeps the list and its ids; one within the minute is not made.
    #[tokio::test]
    async fn a_failed_refresh_keeps_the_list() {
        let state = LocalModel::new(Layout::in_dir(&tempfile::tempdir().unwrap().path().join("lm")));
        let model = hub_model("ggml-org/M-GGUF", b"m");
        state.hub().models.push(model.clone());
        let base = serve(b"not json".to_vec(), None).await;
        let list = state.hub_list_from(&base, true, 16 * GIB).await;
        assert!(list.failure.is_some() && list.fetched_at.is_some());
        assert_eq!(list.entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [model.id.as_str()]);
        assert!(state.check_download(&model.id, &mac(16), Some(100 * GIB)).is_ok(), "the id still downloads");
        let at = state.hub().attempted;
        state.hub_list_from("http://127.0.0.1:9", true, 16 * GIB).await;
        assert_eq!(state.hub().attempted, at, "at most once a minute");
        assert!(state.hub_list_from("http://127.0.0.1:9", false, 16 * GIB).await.failure.is_some(), "false only reads");
    }

    /// A search keeps its models apart from the popular list, its ids download, a failed one keeps
    /// what it found, and none is made past the budget or for a query out of shape.
    #[tokio::test]
    async fn a_search_is_kept_and_held_to_its_budget() {
        let state = LocalModel::new(Layout::in_dir(&tempfile::tempdir().unwrap().path().join("lm")));
        let model = hub_model("ggml-org/Found-GGUF", b"f");
        state.hub().keep(hub::Search { query: "found".into(), attempted: std::time::Instant::now() - hub::MIN_REFRESH, fetched_at: Some(1), failure: None, skipped: 0, models: vec![model.clone()] });
        assert!(state.hub().list(16 * GIB).entries.is_empty(), "the popular list is apart");
        assert!(state.check_download(&model.id, &mac(16), Some(100 * GIB)).is_ok(), "a searched id downloads");
        let base = serve(b"not json".to_vec(), None).await;
        let list = state.hub_search_from(&base, true, "found".into(), 16 * GIB).await;
        assert_eq!(list.query.as_deref(), Some("found"));
        assert!(list.failure.is_some());
        assert_eq!(list.entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [model.id.as_str()], "a failed search keeps what it found");
        assert!(state.hub().budget_left() < hub::BUDGET, "its calls are counted");
        assert!(state.hub_search_from(&base, false, "other".into(), 16 * GIB).await.fetched_at.is_none(), "false only reads");
        state.hub().spend(hub::BUDGET);
        let asked = state.hub_search_from(&base, true, "other".into(), 16 * GIB).await;
        assert!(asked.failure.is_some_and(|f| f.contains("너무 자주")));
        assert!(state.hub().searches.iter().all(|s| s.query != "other"), "not made past the budget");
        assert!(state.hub_list(true, Some("a&b"), 16 * GIB).await.failure.is_some());
        for i in 0..hub::MAX_SEARCHES + 2 {
            state.hub().keep(hub::Search { query: format!("q{i}"), attempted: std::time::Instant::now(), fetched_at: None, failure: None, skipped: 0, models: Vec::new() });
        }
        assert_eq!(state.hub().searches.len(), hub::MAX_SEARCHES);
    }

    #[tokio::test]
    async fn a_scan_and_a_pick_at_once_both_land() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let home = tempfile::tempdir().unwrap();
        let store = home.path().join(".lmstudio/models/p/r");
        std::fs::create_dir_all(&store).unwrap();
        a_gguf(&store, "Scanned-Q4_K_M.gguf");
        let picked = a_gguf(home.path(), "Picked-Q4_K_M.gguf");
        let (scanned, chosen) = tokio::join!(state.rescan_in(Some(home.path().to_path_buf()), 16 * GIB), state.pick_file(picking(vec![picked]), 16 * GIB));
        scanned.unwrap();
        chosen.unwrap();
        let list = state.found_list();
        let labels: Vec<&str> = list.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!((list.scanned, labels), (true, vec!["Picked-Q4_K_M", "Scanned-Q4_K_M"]));
    }

    /// A damaged `state.json` selects nothing, and the record that named a model goes; a crash in
    /// the middle of a swap (the new selection saved, the old file and record still there) is
    /// completed.
    #[tokio::test]
    async fn the_record_and_files_are_brought_in_line_with_the_selection_at_launch() {
        let ctx = InMemoryRuntimeContext::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lm");
        let state = installed(&root, Some(&MODELS[0]));
        write_record(&ctx, &[MODELS[0].id.to_string()]).await.unwrap();
        std::fs::write(state.layout.root().join("state.json"), "{ not json").unwrap();
        let reopened = LocalModel::new(Layout::in_dir(&root));
        assert!(reopened.status(&mac(16)).selected.is_none());
        reopened.reconcile(&ctx).await.unwrap();
        assert!(runners::load(&ctx).await.unwrap().is_empty());
        assert!(state.layout.model_file(&MODELS[0]).exists(), "a damaged state deletes no download");

        // The swap to E4B saved, then the app died: E2B's file and record are still there.
        std::fs::File::create(state.layout.model_file(&MODELS[1])).unwrap().set_len(MODELS[1].bytes).unwrap();
        let part = state.layout.partial(MODELS[2].file);
        std::fs::create_dir_all(state.layout.downloads()).unwrap();
        std::fs::write(&part, "half").unwrap();
        let e4b = Selection::pinned(&MODELS[1]);
        selection::save(&state.layout, &Chosen { models: vec![e4b], paused: None }).unwrap();
        write_record(&ctx, &[MODELS[0].id.to_string()]).await.unwrap();
        let reopened = LocalModel::new(Layout::in_dir(&root));
        reopened.reconcile(&ctx).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == ["gemma-4-e4b"] && h.name == RECORD_NAME));
        assert_eq!(models_left(&reopened), [MODELS[1].file.to_string()]);
        assert!(part.exists(), "a download to resume stays");
        reopened.reconcile(&ctx).await.unwrap();
        let masked = |l: &[Runner]| l.iter().map(runners::masked).collect::<Vec<_>>();
        assert_eq!(masked(&runners::load(&ctx).await.unwrap()), masked(&list), "nothing to change the second time");
    }

    /// A FIFO put where the selected found file was: the launch says it is gone, at once.
    #[tokio::test]
    async fn a_fifo_in_place_of_a_found_file_does_not_hang_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "m.gguf");
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).await.unwrap();
        idle(&state).await;
        state.stop(None).await;
        let alias = state.aliases()[0].clone();
        std::fs::remove_file(&file).unwrap();
        let c = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let answer = tokio::time::timeout(Duration::from_secs(3), state.resolve(&alias)).await.expect("no wait on a FIFO");
        assert_eq!(answer.err().as_deref(), Some(GONE));
    }

    /// By hand, with the network: the real download of the smallest pinned model, paused after about
    /// 50 MB, gone on with, paused again 50 MB on, then discarded — never the whole file. The fake
    /// engine stands in, so only the model is fetched.
    /// `ARI_MODULES=localmodel cargo test --features localmodel --lib
    /// localmodel::tests::the_real_download_pauses_and_resumes -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn the_real_download_pauses_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let here = machine::this();
        let step: u64 = 50 << 20;
        let mut kept = 0;
        for round in 1..=2 {
            let target = state.check_download("gemma-4-e2b", &here, machine::free_disk(dir.path())).unwrap();
            let started = std::time::Instant::now();
            state.start_download(ctx.clone(), target).unwrap();
            let mut lowest = u64::MAX;
            loop {
                let Phase::Downloading { what: What::Model, received, .. } = state.status(&here).phase else { panic!("{:?}", state.status(&here).phase) };
                lowest = lowest.min(received);
                if received >= kept + step {
                    break;
                }
                assert!(started.elapsed() < Duration::from_secs(600), "too slow");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            state.cancel();
            idle(&state).await;
            let paused = state.status(&here).paused.unwrap();
            let part = std::fs::metadata(part_of(&state, MODELS[0].file)).unwrap().len();
            println!("round {round}: from {kept}, lowest shown {lowest}, paused at {} of {} (.part {part}) after {:?}", paused.received, paused.total, started.elapsed());
            assert_eq!(paused.received, part);
            assert!(lowest >= kept, "the server answered 206: what was kept was not fetched again");
            kept = paused.received;
        }
        state.discard().unwrap();
        assert!(!part_of(&state, MODELS[0].file).exists() && state.status(&here).paused.is_none());
    }

    /// By hand, against the real engine and a real model, run as a picked file:
    /// `ARI_MODULES=localmodel ARI_LOCALMODEL_GGUF=/path/to.gguf ARI_LOCALMODEL_ENGINE_DIR=/path/to/llama-b13409
    /// cargo test --features localmodel --lib localmodel::tests::a_found_file_runs_in_place -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn a_found_file_runs_in_place() {
        use crate::runtime::providers::{self, Message, ModelRequest, ToolChoice};
        use crate::runtime::toolhost::ToolSpec;
        let gguf = std::path::PathBuf::from(std::env::var("ARI_LOCALMODEL_GGUF").expect("ARI_LOCALMODEL_GGUF")).canonicalize().unwrap();
        let engine = std::env::var("ARI_LOCALMODEL_ENGINE_DIR").expect("ARI_LOCALMODEL_ENGINE_DIR");
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(&dir.path().join("lm"));
        std::fs::create_dir_all(layout.engine_home().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&engine, layout.engine_home()).unwrap();
        let state = Arc::new(LocalModel::new(layout));
        struct Stop(Arc<Supervisor>);
        impl Drop for Stop {
            fn drop(&mut self) {
                if let Some(pid) = server::tests::pid_of(&self.0) {
                    crate::runtime::transports::util::kill_process_group(pid);
                }
            }
        }
        let before = file_as_it_was(&gguf);
        let ctx = picking(vec![gguf.clone()]);
        let here = machine::this();
        let list = state.pick_file(ctx.clone(), here.ram).await.unwrap();
        println!("picked: {:?}", serde_json::to_string(&list).unwrap());
        let started = std::time::Instant::now();
        state.start_use(ctx.clone(), state.candidate(&list.entries[0].id, &here).unwrap()).await.unwrap();
        while state.job().busy {
            assert!(started.elapsed() < Duration::from_secs(180), "{:?}", state.status(&here).phase);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let status = state.status(&here);
        println!("after {:?}: {:?} selected {:?}", started.elapsed(), status.phase, status.selected);
        assert_eq!(status.phase, Phase::Running);
        let selected = state.chosen().first().cloned().unwrap();
        let _stop = Stop(server(&state, &selected.alias));
        assert_eq!(selected.tools, Some(true), "/props: the template takes tools");

        let pid = server::tests::pid_of(&server(&state, &selected.alias)).unwrap();
        let (sandboxed, tcp, binary) = server::tests::confinement(pid);
        println!("sandboxed {sandboxed}, TCP {tcp:?}, binary {binary:?}");
        assert!(sandboxed && tcp.is_empty());
        let pidfile = state.layout.slot_pidfile(EngineKind::Llama, &selected.alias);
        assert!(binary.zip(state.layout.engine_bin().canonicalize().ok()).is_some_and(|(a, b)| a == b), "what cleanup_orphan matches");
        assert_eq!(std::fs::read_to_string(&pidfile).unwrap().trim(), pid.to_string());
        let metal: Vec<String> = server(&state, &selected.alias).tail_lines().into_iter().filter(|l| ["Metal", "MTL", "GPU", "offload"].iter().any(|w| l.contains(w))).collect();
        println!("GPU lines in the tail: {metal:#?}");
        let engine = state.layout.engine_bin().canonicalize().unwrap();
        let run = state.layout.slot_dir(EngineKind::Llama, &selected.alias).canonicalize().unwrap();
        let devices = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-D", &format!("RUN={}", run.display()), "-D", &format!("SOCKETS={}", run.display())])
            .args(["-D", &format!("ENGINE={}", engine.display()), "-D", &format!("HOME={}", found::home().unwrap().display())])
            .args(["-p", server::SANDBOX_PROFILE])
            .arg(&engine)
            .arg("--list-devices")
            .env("MTL_SHADER_CACHE_READ_ONLY", "1")
            .current_dir(state.layout.engine_home())
            .output()
            .unwrap();
        let devices = format!("{}{}", String::from_utf8_lossy(&devices.stdout), String::from_utf8_lossy(&devices.stderr));
        println!("under the profile: {}", devices.trim());
        assert!(devices.contains("MTL0"), "Metal is there under the profile");

        managed_http::register("test-localmodel-found", state.clone());
        let record = HttpRunner {
            id: "rnr_found".into(),
            r#type: "test-localmodel-found".into(),
            name: selected.label.clone(),
            base_url: PLACEHOLDER_BASE_URL.into(),
            models: vec![selected.alias.clone()],
            ..Default::default()
        };
        let tool = ToolSpec::admit(
            "get_weather",
            "Current weather for a city.",
            &serde_json::json!({ "type": "object", "properties": { "city": { "type": "string" } }, "required": ["city"], "additionalProperties": false }),
            false,
        )
        .unwrap();
        let ask = |model: &str, tools: Vec<ToolSpec>| ModelRequest {
            model: model.into(),
            system: Some(providers::system_text(None, None)),
            messages: vec![Message::User("What is the weather in Seoul right now? Use the get_weather tool.".into())],
            tools,
            choice: ToolChoice::Auto,
            max_output_tokens: 256,
            pictures: Vec::new(),
            result_pictures: Vec::new(),
        };
        let reply = providers::complete(&record, &ask(&selected.alias, vec![tool]), &crate::runtime::cancel::Cancel::new()).await.expect("a reply");
        println!("tool turn: text {:?} calls {:?}", reply.text, reply.calls);
        assert!(!reply.calls.is_empty(), "the tool was called");
        let other = providers::complete(&record, &ask("not-the-alias", vec![]), &crate::runtime::cancel::Cancel::new()).await;
        println!("a model name other than --alias: {:?}", other.as_ref().map(|r| r.text.chars().take(80).collect::<String>()).map_err(|e| format!("{e:?}")));

        state.remove(ctx.as_ref(), &selected.alias).await.unwrap();
        assert!(state.chosen().models.is_empty());
        assert_eq!(file_as_it_was(&gguf), before, "the file is where it was, as it was");
    }
}

/// What runs on every platform: the launch's cleanup of the shared folder.
#[cfg(test)]
mod shared_tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    /// At launch the shared `models/` is brought in line with this app's state — but a file
    /// another Ari app's marker names stays — and this app's marker names its downloaded file.
    #[tokio::test]
    async fn the_launch_cleanup_spares_a_file_another_app_uses() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let theirs = Layout::new(layout.shared_root().to_path_buf(), dir.path().join("deck"), "com.example.deck");
        install::write_marker(&theirs, &["theirs.gguf"], &[]).unwrap();
        std::fs::create_dir_all(layout.models_dir()).unwrap();
        for name in [MODELS[1].file, "theirs.gguf", "orphan.gguf"] {
            std::fs::write(layout.models_dir().join(name), "m").unwrap();
        }
        selection::save(&layout, &Chosen { models: vec![Selection::pinned(&MODELS[1])], paused: None }).unwrap();
        let ctx = InMemoryRuntimeContext::new();
        let state = LocalModel::new(layout);
        state.reconcile(&ctx).await.unwrap();
        let mut left: Vec<String> = std::fs::read_dir(state.layout.models_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let mut want = vec![MODELS[1].file.to_string(), "theirs.gguf".to_string()];
        want.sort();
        assert_eq!(left, want);
        let marker = std::fs::read_to_string(state.layout.shared_root().join("users").join("test.app.json")).unwrap();
        assert!(marker.contains(MODELS[1].file) && !marker.contains("theirs.gguf"), "{marker}");
        let list = runners::load(&ctx).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == [MODELS[1].id]));
    }

    /// A Hugging Face file another Ari app downloaded is listed by the scan as that app named it
    /// and added as the same shared file (a hub model, no download), which this app's marker then
    /// names too; a marker entry whose file is not in place lists nothing.
    #[tokio::test]
    async fn another_apps_hub_download_is_found_and_added_as_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let theirs = Layout::new(layout.shared_root().to_path_buf(), dir.path().join("deck"), "com.example.deck");
        let sha = "ab".repeat(32);
        let file = selection::hub_file(&sha);
        let pin = HubPin { repo: "bartowski/Some-GGUF".into(), commit: "c".repeat(40), sha256: sha.clone(), license: "apache-2.0".into() };
        std::fs::create_dir_all(layout.models_dir()).unwrap();
        let body = gguf::tests::write_gguf(&gguf::tests::model_kvs(8192));
        std::fs::write(layout.models_dir().join(&file), &body).unwrap();
        let hub = |bytes: u64| Selection {
            kind: Kind::Hub,
            alias: selection::hub_alias(&pin.repo, &sha),
            label: "Some Model".into(),
            path: None,
            file: Some(file.clone()),
            bytes,
            ctx: 8192,
            tools: None,
            stamp: None,
            hub: Some(pin.clone()),
            source: pin.repo.clone(),
            ollama: None,
            adapters: Vec::new(),
        };
        // Their marker says a size the file is not: nothing is listed.
        selection::save(&theirs, &Chosen { models: vec![hub(body.len() as u64 + 1)], paused: None }).unwrap();
        let state = LocalModel::new(layout);
        let list = state.rescan_in(None, 16 << 30).await.unwrap();
        assert!(list.entries.is_empty(), "{:?}", list.entries.iter().map(|e| &e.label).collect::<Vec<_>>());

        selection::save(&theirs, &Chosen { models: vec![hub(body.len() as u64)], paused: None }).unwrap();
        let list = state.rescan_in(None, 16 << 30).await.unwrap();
        let [entry] = &list.entries[..] else { panic!("one entry: {:?}", list.entries.len()) };
        assert_eq!((entry.label.as_str(), entry.source, entry.usable), ("Some Model", found::Source::Ari, true));
        let added = state.candidate(&entry.id, &Machine { macos: true, arm64: true, windows: false, x64: false, ram: 16 << 30 }).unwrap();
        assert_eq!((added.kind, added.file.as_deref(), added.hub.as_ref()), (Kind::Hub, Some(file.as_str()), Some(&pin)));
        assert_eq!(added.alias, hub(0).alias, "the alias their app gives it");
        state.update(|c| c.add(added)).unwrap();

        let marker = std::fs::read_to_string(state.layout.shared_root().join("users").join("test.app.json")).unwrap();
        assert!(marker.contains(&file) && marker.contains("bartowski/Some-GGUF"), "{marker}");
        assert!(state.rescan_in(None, 16 << 30).await.unwrap().entries.is_empty(), "an added file is not listed again");
    }

    /// The list says what removing a model does to its file: deleted, kept for another Ari app
    /// that uses it, kept as another program's file, or kept when the other apps' use is unknown.
    #[test]
    fn the_list_says_whether_removing_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let theirs = Layout::new(layout.shared_root().to_path_buf(), dir.path().join("deck"), "com.example.deck");
        install::write_marker(&theirs, &[MODELS[1].file], &[]).unwrap();
        let state = LocalModel::new(layout);
        let pinned = |i: usize| Selection::pinned(&MODELS[i]);
        state.update(|c| {
            c.add(pinned(0));
            c.add(pinned(1));
        })
        .unwrap();
        let machine = Machine { macos: true, arm64: true, windows: false, x64: false, ram: 16 << 30 };
        let removal = |id: &str| state.status(&machine).added.iter().find(|a| a.id == id).map(|a| a.removal);
        assert_eq!(removal(MODELS[0].id), Some(Removal::DeletesFile));
        assert_eq!(removal(MODELS[1].id), Some(Removal::SharedFile));
        let found = Selection { kind: Kind::Found, ..pinned(2) };
        assert_eq!(super::removal(&found, None), Removal::FoundFile);
        assert_eq!(super::removal(&pinned(0), None), Removal::Unsure);
    }

    /// A paused download's file is named too, so no other app deletes it while it is fetched or
    /// once another app's copy is used in its place.
    #[test]
    fn the_marker_names_the_added_and_paused_files() {
        let (e2b, e4b, e12b) = (Selection::pinned(&MODELS[0]), Selection::pinned(&MODELS[1]), Selection::pinned(&MODELS[2]));
        let chosen = Chosen { models: vec![e2b, e4b], paused: Some(selection::Paused { target: e12b, remote: None }) };
        assert_eq!(chosen.shared_files(), [MODELS[0].file, MODELS[1].file, MODELS[2].file]);
    }
}
