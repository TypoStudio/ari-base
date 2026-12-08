//! The optional `localmodel` module: a local model server the app runs with a key of its own each
//! launch — on a Unix socket only this user can reach, or on Windows on a loopback port checked to
//! be the server's own (`server`) — offered as an HTTP runner through
//! `runtime::managed_http`. Off by default; it needs no other module.
//!
//! One model is selected at a time (`selection`), of three kinds: a catalog entry (`catalog`) or a
//! Hugging Face file from the live list (`hub`), downloaded into the folder every Ari app of this
//! user shares (`install`),
//! or a GGUF another program keeps on this computer or the user picked (`found`), run where it is.
//! The settings window asks (`commands`); when a model is selected this module writes the one
//! runner record of type `localmodel` — the placeholder address, no key, the selection's alias as
//! its one model. When a conversation calls that runner, `managed_http::live` asks [`LocalModel`]
//! for where it answers, which starts the server (`server`). This module is the only way such a
//! record comes and goes: the pages' runner commands and the settings window's account commands
//! can neither add, change nor remove one.
//!
//! A found model is selected only once it ran: `use` starts it, and only a healthy server makes it
//! the selection (a trial); one that fails leaves the previous selection as it was.
//!
//! Two engines, each under its own supervisor: llama.cpp's `llama-server` for GGUF files, and on a
//! Mac with Apple Silicon the MLX engine for the models Ollama keeps for its MLX runner (fetched on
//! the first `use` of one). The selection's engine serves turns; a trial stops both first, so a
//! model swap frees the memory of whichever ran. Their folders, pid files and addresses are apart
//! (`install::Layout::run_dir_of`), so both can run at once without meeting.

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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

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
use selection::{Chosen, HubPin, Kind, Paused, Selection, Stamp};
use server::{Spec, State, Supervisor};

/// This module's runner type.
pub const RUNNER_TYPE: &str = "localmodel";
/// What must still be free on the disk once a download is done.
const SPARE_DISK: u64 = 1 << 30;
const SWAPPING: &str = "내장 모델을 바꾸는 중입니다. 잠시 뒤에 다시 하십시오.";
const GONE: &str = "모델 파일이 없어졌거나 바뀌었습니다 — 다시 찾으십시오.";
const PICK_TITLE: &str = "내장 모델로 쓸 GGUF 파일 선택";

pub type SharedLocalModel = Arc<LocalModel>;

pub struct LocalModel {
    layout: Layout,
    /// `llama-server`'s.
    supervisor: Arc<Supervisor>,
    /// The MLX engine's.
    mlx: Arc<Supervisor>,
    job: Mutex<Job>,
    cancel: AtomicBool,
    chosen: Mutex<Chosen>,
    found: Mutex<found::Cache>,
    hub: Mutex<hub::Cache>,
    /// One fetch of the live list at a time.
    hub_fetch: tokio::sync::Mutex<()>,
}

/// One download, removal or trial at a time.
#[derive(Default)]
struct Job {
    busy: bool,
    progress: Option<Progress>,
    /// Why the last download or trial failed, until the next one or a stop.
    failure: Option<String>,
    /// A candidate is being started (`use`): no turn starts the server meanwhile.
    trial: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum What {
    Engine,
    Model,
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    what: What,
    received: u64,
    total: u64,
}

/// Where the built-in model stands, for the settings window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Phase {
    Unsupported,
    Absent,
    Downloading { what: What, received: u64, total: u64 },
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
    pub selected: Option<SelectedView>,
    /// This app's one downloaded file, in the shared `models/` folder.
    pub downloaded: Option<DownloadedView>,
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
    pub license: &'static str,
    pub page: String,
    pub fits: bool,
    pub recommended: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedView {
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
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedView {
    pub id: String,
    pub label: String,
    pub bytes: u64,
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
struct Fetch {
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
            supervisor: Arc::new(Supervisor::new()),
            mlx: Arc::new(Supervisor::new()),
            job: Mutex::default(),
            cancel: AtomicBool::new(false),
            chosen: Mutex::new(chosen),
            found: Mutex::default(),
            hub: Mutex::default(),
            hub_fetch: tokio::sync::Mutex::new(()),
        }
    }

    /// The supervisor of `kind`'s server.
    fn server(&self, kind: EngineKind) -> &Arc<Supervisor> {
        match kind {
            EngineKind::Llama => &self.supervisor,
            EngineKind::Mlx => &self.mlx,
        }
    }

    /// Both supervisors' servers stopped.
    async fn stop_both(&self) {
        self.supervisor.stop().await;
        self.mlx.stop().await;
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

    pub fn status(&self, machine: &Machine) -> Status {
        let reason = machine::unsupported(machine);
        let recommended = match machine::recommend(MODELS, machine) {
            Choice::Pick(model) => Some(model.id),
            _ => None,
        };
        let chosen = self.chosen().clone();
        let selected = chosen.selected.as_ref().map(|s| SelectedView {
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
        });
        let engine_installed = self.layout.engine_installed();
        let kind = chosen.selected.as_ref().map_or(EngineKind::Llama, Selection::engine);
        let selected_engine = catalog::engine(kind).is_some_and(|e| self.layout.engine_installed_of(e));
        let ready = selected_engine && selected.as_ref().is_some_and(|s| !s.missing);
        let (progress, failure, downloading) = {
            let job = self.job();
            (job.progress, job.failure.clone(), job.busy && !job.trial)
        };
        let paused = chosen.paused.filter(|_| !downloading).map(|p| PausedView {
            id: p.id(),
            received: self.part_bytes(p.target.file.as_deref(), p.target.bytes),
            total: p.target.bytes,
            label: p.target.label,
            kind: p.target.kind,
        });
        // A download that failed does not hide a server that works.
        let phase = match (reason, progress, self.server(kind).state(), failure) {
            (Some(_), ..) => Phase::Unsupported,
            (_, Some(p), ..) => Phase::Downloading { what: p.what, received: p.received, total: p.total },
            (_, _, State::Failed(message), _) => Phase::Failed { message },
            (_, _, State::Starting, _) => Phase::Starting,
            (_, _, State::Running, _) => Phase::Running,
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
                    license: m.license,
                    page: m.page(),
                    fits: machine::fits(m, machine),
                    recommended: recommended == Some(m.id),
                })
                .collect(),
            selected,
            downloaded: chosen.downloaded.map(|d| DownloadedView { id: d.alias, label: d.label, bytes: d.bytes }),
            paused,
            phase,
        }
    }

    /// Whether `id` — a catalog id, a hub id of the last fetch, or the paused download's — may be
    /// downloaded; what it becomes when it may. A paused hub download goes on from its record, with
    /// no list fetched.
    pub fn check_download(&self, id: &str, machine: &Machine, free_disk: Option<u64>) -> Result<Target, IpcError> {
        unsupported(machine)?;
        let unknown = || refused("UNKNOWN_MODEL", "모르는 모델입니다. 목록을 다시 받으십시오.");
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
            let m = hub.get(id).ok_or_else(unknown)?;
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
            };
            Target { selection, fetch: Fetch { url: hub::file_url(&m.repo, &m.commit, &m.file), bytes: m.bytes, sha256: m.sha256.clone() }, remote: Some(m.file.clone()) }
        } else {
            return Err(unknown());
        };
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

    /// Takes the job, unless a download, removal or trial holds it — for a trial when `trial`, so
    /// no turn starts the server from that moment on. A [`Claimed`] gives it back.
    fn claim(&self, progress: Option<Progress>, trial: bool) -> Result<(), IpcError> {
        let mut job = self.job();
        if job.busy {
            return Err(refused("BUSY", "내려받거나 지우거나 모델을 바꾸는 중입니다."));
        }
        *job = Job { busy: true, progress, trial, failure: None };
        self.cancel.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn report(&self, what: What) -> impl FnMut(u64, u64) + Send + '_ {
        move |received: u64, total: u64| {
            if let Some(progress) = self.job().progress.as_mut() {
                *progress = Progress { what, received, total };
            }
        }
    }

    /// The engine, then the model. Once the model is checked, another model's server is stopped
    /// and nothing starts (`Supervisor::block`) while the selection is saved, the other files go and
    /// the runner record is written — in that order, so a crash between leaves a state `reconcile`
    /// completes at the next launch.
    async fn download(&self, ctx: &dyn RuntimeContext, target: &Selection, engine: &Fetch, file: &Fetch) -> Result<(), InstallError> {
        let client = crate::download::client()?;
        install::engine(&client, &ENGINE, &engine.pin(), &self.layout, &self.cancel, &mut self.report(What::Engine)).await?;
        let name = target.file.as_deref().ok_or_else(|| InstallError::Failed("파일 이름이 없습니다".into()))?;
        let before = self.chosen().selected.as_ref().map(|s| s.alias.clone());
        install::model(&client, &file.pin(), &self.layout, name, &self.cancel, &mut self.report(What::Model)).await?;
        // The MLX engine's model too, when that was the selection.
        let _block = match before {
            Some(alias) if alias == target.alias => None,
            _ => Some((self.supervisor.block().await, self.mlx.block().await)),
        };
        self.update(|c| {
            c.selected = Some(target.clone());
            c.downloaded = Some(target.clone());
            c.paused = None;
        })
        .map_err(InstallError::Failed)?;
        install::keep_only(&self.layout, name).map_err(InstallError::Failed)?;
        write_record(ctx, &target.alias, &target.label).await.map_err(InstallError::Failed)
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
            Progress { what: What::Model, received: self.part_bytes(name.as_deref(), file.bytes), total: file.bytes }
        } else {
            Progress { what: What::Engine, received: 0, total: engine.bytes }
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

    /// What `use` of `id` would select: a found file of the last scan (or a pick) that runs here,
    /// or the file in `models/`.
    pub fn candidate(&self, id: &str, machine: &Machine) -> Result<Selection, IpcError> {
        unsupported(machine)?;
        let unknown = || refused("UNKNOWN_MODEL", "모르는 모델입니다. 다시 찾으십시오.");
        if !id.starts_with("f_") {
            return self.chosen().downloaded.clone().filter(|d| d.alias == id).ok_or_else(unknown);
        }
        let cache = self.found();
        let found = cache.get(id).ok_or_else(unknown)?;
        let Some(ctx) = found.ctx.filter(|_| found.reason.is_none()) else {
            return Err(refused("UNUSABLE", "이 파일은 내장 모델로 쓸 수 없습니다."));
        };
        Ok(Selection {
            kind: Kind::Found,
            alias: match &found.ollama {
                Some(o) => selection::ollama_alias(&o.name, &found.path),
                None => selection::found_alias(&found.path),
            },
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
        })
    }

    /// `localmodel_use`'s work: takes the job, fetches the engine when it is missing, and starts
    /// `candidate` in the background. Only a healthy server makes it the selection.
    pub fn start_use(self: &Arc<Self>, ctx: SharedRuntime, candidate: Selection) -> Result<(), IpcError> {
        let engine = catalog::engine(candidate.engine()).ok_or_else(|| refused("UNSUPPORTED", "이 컴퓨터에서는 이 모델을 돌리는 엔진을 쓸 수 없습니다."))?;
        let engine_missing = !self.layout.engine_installed_of(engine);
        self.claim(engine_missing.then_some(Progress { what: What::Engine, received: 0, total: engine.bytes }), true)?;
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
                Ok(()) => this.trial(ctx.as_ref(), candidate).await.err(),
                Err(InstallError::Failed(message)) => Some(message),
                Err(InstallError::Cancelled) => None,
            };
        });
        Ok(())
    }

    /// Starts `candidate` in place of whatever runs. Healthy: its record and selection are written
    /// and it keeps running. Not: it is stopped, and the previous selection stays.
    async fn trial(&self, ctx: &dyn RuntimeContext, mut candidate: Selection) -> Result<(), String> {
        let spec = self.spec(&candidate).await?;
        // Whichever engine ran the last model, its memory is given back first.
        self.stop_both().await;
        let server = self.server(candidate.engine());
        let started = server.ensure(&spec).await;
        candidate.tools = server.loaded().filter(|(alias, _)| *alias == candidate.alias).map(|(_, tools)| tools);
        let kept = match started {
            Ok(_) if candidate.tools.is_none() => Err("서버를 띄우지 못했습니다".to_string()),
            Ok(_) => write_record(ctx, &candidate.alias, &candidate.label).await,
            Err(message) => Err(message),
        };
        if let Err(message) = kept {
            server.stop().await;
            return Err(message);
        }
        self.update(|c| {
            if candidate.is_ours() {
                c.downloaded = Some(candidate.clone());
            }
            c.selected = Some(candidate);
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Stops the server and removes the runner record and the selection: a downloaded file is
    /// deleted unless another Ari app uses it, a found one is only forgotten. The engine stays.
    pub async fn remove(&self, ctx: &dyn RuntimeContext) -> Result<(), IpcError> {
        self.claim(None, false)?;
        let _claimed = Claimed { state: self, failure: None };
        let _block = (self.supervisor.block().await, self.mlx.block().await);
        let result = async {
            let found = self.chosen().selected.as_ref().is_some_and(|s| !s.is_ours());
            if found {
                self.update(|c| c.selected = None)?;
            } else {
                install::remove_models(&self.layout)?;
                self.update(|c| *c = Chosen::default())?;
            }
            remove_record(ctx).await
        }
        .await;
        result.map_err(|e| refused("FAILED", &e))
    }

    /// Stops the server and clears a failure — the server's, and the last job's.
    pub async fn stop(&self) {
        self.stop_both().await;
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
        let scanned = tokio::task::spawn_blocking(move || {
            let entries = home
                .map(|home| found::scan(&found::places(&home, &found::env()), &own, ram, &mut headers))
                .unwrap_or_default();
            (entries, headers)
        })
        .await;
        let (entries, headers) = scanned.map_err(|_| refused("FAILED", "찾지 못했습니다."))?;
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
                _ => Err(refused("ONE_FILE", "파일을 하나만 고르십시오.")),
            }
        })
        .await
        .map_err(|_| refused("FAILED", "파일을 고르지 못했습니다."))??;
        let mut cache = self.found();
        if let Some(found) = picked {
            cache.picked.retain(|f| f.path != found.path);
            cache.picked.insert(0, found);
        }
        Ok(cache.list())
    }

    /// The live list for a computer of `ram` bytes; fetched again first when `refresh` asks and
    /// the last fetch is a minute old.
    pub async fn hub_list(&self, refresh: bool, ram: u64) -> hub::HubList {
        self.hub_list_from(hub::API, refresh, ram).await
    }

    async fn hub_list_from(&self, base: &str, refresh: bool, ram: u64) -> hub::HubList {
        if refresh {
            let _one = self.hub_fetch.lock().await;
            if self.hub().due() {
                let attempted = Some(std::time::Instant::now());
                self.hub().attempted = attempted;
                let fetched = hub::fetch(base, ram).await;
                let mut cache = self.hub();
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
        let (layout, sel) = (self.layout.clone(), sel.clone());
        tokio::task::spawn_blocking(move || Self::spec_for(&layout, &sel)).await.map_err(|_| GONE.to_string())?
    }

    /// How `sel` is launched — after the checks of its kind: a catalog file of its name and size,
    /// a hub file of the module's at its recorded size, a found file still the regular file it was
    /// (same inode, size and time, opened without following a link or waiting on a FIFO) with a
    /// GGUF magic.
    fn spec_for(layout: &Layout, sel: &Selection) -> Result<Spec, String> {
        if let Some(ollama) = &sel.ollama {
            return Self::mlx_spec_for(layout, sel, ollama);
        }
        if !layout.engine_installed() {
            return Err("내장 모델의 엔진이 설치되어 있지 않습니다".into());
        }
        let home = found::home().ok_or("홈 폴더를 찾지 못해 내장 모델을 가두지 못합니다")?;
        let model = match sel.kind {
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
                path
            }
            Kind::Found => {
                let path = sel.path.as_ref().ok_or(GONE)?;
                let opened = (path.canonicalize().ok().as_ref() == Some(path)).then(|| gguf::open_regular(path).ok()).flatten();
                let same = opened.is_some_and(|(mut file, md)| Some(Stamp::of(&md)) == sel.stamp && gguf::looks_like(&mut file));
                if !same {
                    return Err(GONE.into());
                }
                path.clone()
            }
        };
        Ok(Spec {
            engine: EngineKind::Llama,
            program: layout.engine_bin(),
            dir: layout.engine_home(),
            model,
            alias: sel.alias.clone(),
            ctx_size: sel.ctx,
            pidfile: layout.pidfile(),
            run_dir: layout.run_dir(),
            home,
            store: None,
            served: None,
        })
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
            pidfile: layout.pidfile_of(EngineKind::Mlx),
            run_dir: layout.run_dir_of(EngineKind::Mlx),
            home,
            store: Some(ollama.store.clone()),
            served: Some(ollama.name.clone()),
        })
    }

    /// What the running server said of tools, into the selection.
    fn learn(&self, kind: EngineKind, alias: &str) {
        let Some((loaded, tools)) = self.server(kind).loaded().filter(|(a, _)| a == alias) else { return };
        if self.chosen().selected.as_ref().is_some_and(|s| s.alias == loaded && s.tools == Some(tools)) {
            return;
        }
        let saved = self.update(|c| {
            for s in [&mut c.selected, &mut c.downloaded].into_iter().flatten().filter(|s| s.alias == loaded) {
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
        "OWN_FOLDER" => "Ari 앱이 내려받은 파일은 고를 수 없습니다.",
        "SPLIT" => "여러 조각으로 나뉜 모델은 쓸 수 없습니다.",
        "PROJECTOR" | "ADAPTER" | "EMBEDDING" => "대화 모델이 아닙니다.",
        "TOO_LARGE" => "이 컴퓨터의 RAM 으로는 이 모델을 돌리기 어렵습니다.",
        _ => "GGUF 모델 파일이 아닙니다.",
    }
}

impl ManagedHttp for LocalModel {
    fn resolve(&self) -> BoxFuture<'_, Result<Endpoint, String>> {
        Box::pin(async move {
            if self.job().trial {
                return Err(SWAPPING.into());
            }
            let selected = self.chosen().selected.clone().ok_or("내장 모델이 설치되어 있지 않습니다")?;
            let spec = self.spec(&selected).await?;
            let up = self.server(selected.engine()).ensure(&spec).await?;
            self.learn(selected.engine(), &selected.alias);
            Ok(up)
        })
    }

    /// What is loaded decides — the running server's answer, else the selection's — not the model
    /// name a turn sends: a conversation that names another model is still served by this one.
    fn takes_tools(&self, _model: &str) -> bool {
        let Some(selected) = self.chosen().selected.clone() else { return false };
        match self.server(selected.engine()).loaded() {
            Some((alias, tools)) if alias == selected.alias => tools,
            _ => selected.takes_tools().unwrap_or(false),
        }
    }
}

fn is_ours(runner: &Runner) -> bool {
    matches!(runner, Runner::Http(h) if h.r#type == RUNNER_TYPE)
}

/// Writes this type's one record for model `alias`, keeping the id and place of one already there.
async fn write_record(ctx: &dyn RuntimeContext, alias: &str, label: &str) -> Result<(), String> {
    let _write = runners::write_lock().await;
    let mut list = runners::load(ctx).await?;
    let at = list.iter().position(is_ours);
    let mut record = Runner::Http(HttpRunner {
        id: at.map(|i| list[i].id().to_string()).unwrap_or_default(),
        r#type: RUNNER_TYPE.into(),
        name: label.into(),
        base_url: PLACEHOLDER_BASE_URL.into(),
        models: vec![alias.into()],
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
    /// Makes this app's marker, the runner record and the shared `models/` agree with the
    /// selection, as a launch finds them after a crash or a damaged `state.json`: the marker names
    /// the files the state does; a record only while a model is selected, naming it; in `models/`,
    /// no file but the downloaded one, unless another Ari app uses it (a `.part` in `downloads/`
    /// stays for its download to resume; the next finished download clears it).
    pub async fn reconcile(&self, ctx: &dyn RuntimeContext) -> Result<(), String> {
        let chosen = self.chosen().clone();
        if let Err(e) = install::write_marker(&self.layout, &chosen.shared_files()) {
            eprintln!("[localmodel] {e}");
        }
        if let Some(file) = chosen.downloaded.as_ref().and_then(|d| d.file.as_deref()) {
            install::keep_only(&self.layout, file)?;
        }
        let Some(selected) = chosen.selected else { return remove_record(ctx).await };
        let list = runners::load(ctx).await?;
        let ours: Vec<&Runner> = list.iter().filter(|r| is_ours(r)).collect();
        match &ours[..] {
            [Runner::Http(one)] if one.models == [selected.alias.clone()] && one.name == selected.label => Ok(()),
            _ => write_record(ctx, &selected.alias, &selected.label).await,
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

/// The server ends with the app.
pub fn stop_on_exit(app: &AppHandle) {
    if let Some(state) = app.try_state::<SharedLocalModel>() {
        tauri::async_runtime::block_on(state.stop());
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
        Arc::new(LocalModel::new(layout))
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
        assert_eq!(status["engine"], serde_json::json!({ "tag": "b12844", "license": "MIT", "installed": false }));
        assert!(status["freeDiskBytes"].as_u64().is_some_and(|b| b > 0));
        let models = status["models"].as_array().unwrap();
        assert_eq!(models.len(), MODELS.len());
        assert_eq!(
            models[1],
            serde_json::json!({
                "id": "gemma-4-e4b", "label": "Gemma 4 E4B", "bytes": 5_154_941_280u64, "minRamBytes": 16 * GIB,
                "license": "Apache-2.0", "page": "https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf",
                "fits": true, "recommended": true,
            })
        );
        assert_eq!(models.iter().filter(|m| m["fits"] == true).count(), 2);

        let intel = state.status(&Machine { arm64: false, ..mac(64) });
        assert_eq!(intel.phase, Phase::Unsupported);
        assert!(intel.reason.is_some() && intel.models.iter().all(|m| !m.recommended));

        state.claim(Some(Progress { what: What::Model, received: 5, total: 10 }), false).unwrap();
        assert_eq!(
            serde_json::to_value(state.status(&mac(16)).phase).unwrap(),
            serde_json::json!({ "state": "downloading", "what": "model", "received": 5, "total": 10 })
        );
        drop(Claimed { state: &state, failure: Some("HTTP 404".into()) });
        assert_eq!(state.status(&mac(16)).phase, Phase::Failed { message: "HTTP 404".into() });
        futures::executor::block_on(state.stop());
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

        state.claim(None, false).unwrap();
        assert_eq!(state.claim(None, false).unwrap_err().code, "BUSY", "one download or removal at a time");
    }

    #[tokio::test]
    async fn the_module_writes_exactly_one_record_and_removes_it() {
        let ctx = InMemoryRuntimeContext::new();
        let other = Runner::Http(HttpRunner { id: "rnr_other".into(), r#type: "ollama".into(), name: "o".into(), base_url: "http://127.0.0.1:11434/v1".into(), ..Default::default() });
        runners::save(&ctx, std::slice::from_ref(&other)).await.unwrap();

        write_record(&ctx, MODELS[0].id, MODELS[0].label).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        let [_, Runner::Http(first)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((first.r#type.as_str(), first.name.as_str(), first.base_url.as_str()), (RUNNER_TYPE, "Gemma 4 E2B", PLACEHOLDER_BASE_URL));
        assert_eq!((first.api_key.as_deref(), &first.models[..]), (None, &["gemma-4-e2b".to_string()][..]));

        write_record(&ctx, MODELS[1].id, MODELS[1].label).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        let [_, Runner::Http(second)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((second.id.as_str(), second.models[0].as_str()), (first.id.as_str(), "gemma-4-e4b"), "the same record, now the other model");

        remove_record(&ctx).await.unwrap();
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
        assert!(!state.layout.pidfile().exists(), "nothing runs until a runner is called");

        // A failed download does not hide the server that runs.
        fail_job(&state, "HTTP 404");
        let models = crate::runtime::probe::http_models(&record).await.unwrap();
        assert_eq!(models, vec!["gemma-4-e2b".to_string()]);
        assert_eq!(state.status(&mac(16)).phase, Phase::Running);
        assert!(state.layout.pidfile().exists());

        let req = ModelRequest {
            model: "gemma-4-e2b".into(),
            system: None,
            messages: vec![Message::User("안녕".into())],
            tools: vec![],
            choice: ToolChoice::Auto,
            max_output_tokens: 64,
        };
        let reply = providers::complete(&record, &req, &crate::runtime::cancel::Cancel::new()).await.unwrap();
        assert_eq!(reply.text, "네.");

        let live = managed_http::live(&record).await.unwrap();
        assert_eq!(live.socket.as_deref(), Some(dir.path().join("run/l.sock").as_path()));
        let bare = crate::http::over_socket(crate::http::builder(), live.socket.as_deref()).build().unwrap();
        let answer = bare.get(format!("{}/models", live.base_url)).send().await.unwrap();
        assert_eq!(answer.status(), 401, "without the key nothing but /health answers");

        assert!(state.takes_tools("gemma-4-e2b") && state.takes_tools("other"), "what is loaded decides, not the name a turn sends");
        state.stop().await;
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready);
    }

    #[test]
    fn without_an_installed_model_nothing_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let err = futures::executor::block_on(state.resolve()).err().unwrap();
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
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { what: What::Model, received: 100_000, total: 300_000 })).await;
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
        assert_eq!((status.selected.map(|s| s.id), status.downloaded.map(|d| d.id)), (Some("gemma-4-e2b".to_string()), Some("gemma-4-e2b".to_string())));
        assert_eq!(selection::load(&state.layout).selected.map(|s| s.alias), Some("gemma-4-e2b".to_string()), "saved");
        assert!(state.status(&mac(16)).paused.is_none() && selection::load(&state.layout).paused.is_none(), "done, not paused");

        state.remove(ctx.as_ref()).await.unwrap();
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

    /// A picked file: listed with no path, started as a trial (no turn starts the server
    /// meanwhile), selected once healthy with what its server said of tools, run where it is, and
    /// only forgotten on removal.
    #[tokio::test]
    async fn a_picked_file_runs_in_place_once_healthy_and_removal_only_forgets_it() {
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
        state.start_use(ctx.clone(), candidate).unwrap();
        assert_eq!(state.claim(None, false).unwrap_err().code, "BUSY");
        assert_eq!(state.resolve().await.err().as_deref(), Some(SWAPPING), "no turn while it is tried");
        idle(&state).await;

        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        assert_eq!(status["phase"], serde_json::json!({ "state": "running" }));
        let alias = status["selected"]["id"].as_str().unwrap().to_string();
        assert!(alias.starts_with("local-some-model-q4_k_m-"), "{alias}");
        assert_eq!(
            status["selected"],
            serde_json::json!({ "kind": "found", "id": alias, "label": "Some-Model-Q4_K_M", "bytes": before.0, "ctx": 8192,
                "tools": "yes", "source": "picked", "missing": false })
        );
        assert_eq!(status["downloaded"], serde_json::Value::Null);
        assert!(!status.to_string().contains(store.path().to_str().unwrap()), "no path in what a page reads");
        let seen = std::fs::read_to_string(state.layout.run_dir().join("seen")).unwrap();
        assert!(seen.contains(&format!("--model {}", file.display())), "run where it is: {seen}");
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == [alias.clone()] && h.name == "Some-Model-Q4_K_M"));
        assert!(state.takes_tools("anything"));

        state.remove(ctx.as_ref()).await.unwrap();
        assert!(state.status(&mac(16)).selected.is_none() && runners::load(ctx.as_ref()).await.unwrap().is_empty());
        assert_eq!(file_as_it_was(&file), before, "not touched");
    }

    /// A trial that fails leaves the selection it had; a found model whose server takes no tools
    /// gets none, whatever model a conversation names; a found file that changed is not run.
    #[tokio::test]
    async fn a_failed_trial_keeps_the_selection_and_a_changed_file_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), Some(&MODELS[0]));
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "m.gguf");
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        let candidate = state.candidate(&id, &mac(16)).unwrap();

        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"x").unwrap();
        state.start_use(ctx.clone(), candidate.clone()).unwrap();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!(status.phase, Phase::Failed { message: GONE.into() });
        assert_eq!(status.selected.map(|s| s.id), Some("gemma-4-e2b".to_string()), "the previous selection stays");
        assert!(state.takes_tools("gemma-4-e2b"));

        std::fs::write(&file, gguf::tests::write_gguf(&gguf::tests::model_kvs(8192))).unwrap();
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        std::fs::write(state.layout.engine_home().join("no-tools"), "").unwrap();
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).unwrap();
        idle(&state).await;
        let status = state.status(&mac(16));
        assert_eq!((status.phase, status.selected.as_ref().map(|s| s.tools)), (Phase::Running, Some("no")));
        assert!(!state.takes_tools("gemma-4-e2b"), "a stale conversation naming a model with tools gets none");
        assert_eq!(status.downloaded.map(|d| d.id), Some("gemma-4-e2b".to_string()), "the downloaded file stays");
        state.stop().await;
        assert!(!state.takes_tools("gemma-4-e2b"), "learned, and kept");
        assert_eq!(selection::load(&state.layout).selected.and_then(|s| s.tools), Some(false));

        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        assert!(state.status(&mac(16)).selected.unwrap().missing);
        assert_eq!(state.resolve().await.err().as_deref(), Some(GONE));

        // The downloaded file is a candidate too.
        state.start_use(ctx.clone(), state.candidate("gemma-4-e2b", &mac(16)).unwrap()).unwrap();
        idle(&state).await;
        assert_eq!(state.status(&mac(16)).selected.map(|s| (s.id, s.tools)), Some(("gemma-4-e2b".to_string(), "no")));
        state.stop().await;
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
            id: hub::id_of(repo, &"c".repeat(40), &file),
            repo: repo.into(),
            publisher: "ggml-org",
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
        }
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

    /// A hub download, end to end, while a found model runs: the found server is stopped, the
    /// selection switches, the module's earlier file goes and the found one stays. Another file of
    /// the same repository is another model: its own alias, and the server is started on it.
    #[tokio::test]
    async fn a_hub_download_replaces_what_runs_and_each_file_is_its_own_model() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(&dir.path().join("lm"), None);
        let store = tempfile::tempdir().unwrap();
        let file = a_gguf(store.path(), "Found-Q4_K_M.gguf");
        let before = file_as_it_was(&file);
        let ctx = picking(vec![file.clone()]);
        let id = state.pick_file(ctx.clone(), 16 * GIB).await.unwrap().entries[0].id.clone();
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).unwrap();
        idle(&state).await;
        assert_eq!(state.status(&mac(16)).phase, Phase::Running);
        std::fs::create_dir_all(state.layout.models_dir()).unwrap();
        std::fs::write(state.layout.models_dir().join("earlier.gguf"), "x").unwrap();

        let (a, b) = (vec![1u8; 4000], vec![2u8; 5000]);
        download_hub(&state, &ctx, hub_model("ggml-org/M-GGUF", &a), &a).await;
        let status = state.status(&mac(16));
        assert_eq!(status.phase, Phase::Ready, "the found model's server was stopped");
        let first = status.selected.unwrap();
        assert_eq!((first.kind, first.source.as_str(), first.tools), (Kind::Hub, "ggml-org/M-GGUF", "unknown"));
        assert_eq!(status.downloaded.map(|d| d.id), Some(first.id.clone()));
        let file_a = selection::hub_file(&hub_model("", &a).sha256);
        assert_eq!(models_left(&state), [file_a.clone()]);
        assert_eq!(file_as_it_was(&file), before, "the found file is not the module's");
        assert!(LocalModel::spec_for(&state.layout, &state.chosen().selected.clone().unwrap()).is_ok());
        state.resolve().await.unwrap();
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == [first.id.clone()]));

        download_hub(&state, &ctx, hub_model("ggml-org/M-GGUF", &b), &b).await;
        let second = state.status(&mac(16)).selected.unwrap();
        assert_ne!(second.id, first.id, "same repository, another file, another alias");
        let file_b = selection::hub_file(&hub_model("", &b).sha256);
        assert_eq!(models_left(&state), [file_b.clone()]);
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready, "A's server did not outlive its file");
        state.resolve().await.unwrap();
        let seen = std::fs::read_to_string(state.layout.run_dir().join("seen")).unwrap();
        assert!(seen.contains(&file_b) && !seen.contains(&file_a), "{seen}");
        state.stop().await;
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
        write_record(&ctx, MODELS[0].id, MODELS[0].label).await.unwrap();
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
        selection::save(&state.layout, &Chosen { selected: Some(e4b.clone()), downloaded: Some(e4b), paused: None }).unwrap();
        write_record(&ctx, MODELS[0].id, MODELS[0].label).await.unwrap();
        let reopened = LocalModel::new(Layout::in_dir(&root));
        reopened.reconcile(&ctx).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.models == ["gemma-4-e4b"] && h.name == "Gemma 4 E4B"));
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
        state.start_use(ctx.clone(), state.candidate(&id, &mac(16)).unwrap()).unwrap();
        idle(&state).await;
        state.stop().await;
        std::fs::remove_file(&file).unwrap();
        let c = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let answer = tokio::time::timeout(Duration::from_secs(3), state.resolve()).await.expect("no wait on a FIFO");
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
    /// `ARI_MODULES=localmodel ARI_LOCALMODEL_GGUF=/path/to.gguf ARI_LOCALMODEL_ENGINE_DIR=/path/to/llama-b12844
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
        let _stop = Stop(Arc::clone(&state.supervisor));
        let before = file_as_it_was(&gguf);
        let ctx = picking(vec![gguf.clone()]);
        let here = machine::this();
        let list = state.pick_file(ctx.clone(), here.ram).await.unwrap();
        println!("picked: {:?}", serde_json::to_string(&list).unwrap());
        let started = std::time::Instant::now();
        state.start_use(ctx.clone(), state.candidate(&list.entries[0].id, &here).unwrap()).unwrap();
        while state.job().busy {
            assert!(started.elapsed() < Duration::from_secs(180), "{:?}", state.status(&here).phase);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let status = state.status(&here);
        println!("after {:?}: {:?} selected {:?}", started.elapsed(), status.phase, status.selected);
        assert_eq!(status.phase, Phase::Running);
        let selected = state.chosen().selected.clone().unwrap();
        assert_eq!(selected.tools, Some(true), "/props: the template takes tools");

        let pid = server::tests::pid_of(&state.supervisor).unwrap();
        let (sandboxed, tcp, binary) = server::tests::confinement(pid);
        println!("sandboxed {sandboxed}, TCP {tcp:?}, binary {binary:?}");
        assert!(sandboxed && tcp.is_empty());
        let pidfile = state.layout.pidfile();
        assert!(binary.zip(state.layout.engine_bin().canonicalize().ok()).is_some_and(|(a, b)| a == b), "what cleanup_orphan matches");
        assert_eq!(std::fs::read_to_string(&pidfile).unwrap().trim(), pid.to_string());
        let metal: Vec<String> = state.supervisor.tail_lines().into_iter().filter(|l| ["Metal", "MTL", "GPU", "offload"].iter().any(|w| l.contains(w))).collect();
        println!("GPU lines in the tail: {metal:#?}");
        let engine = state.layout.engine_bin().canonicalize().unwrap();
        let run = state.layout.run_dir().canonicalize().unwrap();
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
        };
        let reply = providers::complete(&record, &ask(&selected.alias, vec![tool]), &crate::runtime::cancel::Cancel::new()).await.expect("a reply");
        println!("tool turn: text {:?} calls {:?}", reply.text, reply.calls);
        assert!(!reply.calls.is_empty(), "the tool was called");
        let other = providers::complete(&record, &ask("not-the-alias", vec![]), &crate::runtime::cancel::Cancel::new()).await;
        println!("a model name other than --alias: {:?}", other.as_ref().map(|r| r.text.chars().take(80).collect::<String>()).map_err(|e| format!("{e:?}")));

        state.remove(ctx.as_ref()).await.unwrap();
        assert!(state.chosen().selected.is_none());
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
        install::write_marker(&theirs, &["theirs.gguf"]).unwrap();
        std::fs::create_dir_all(layout.models_dir()).unwrap();
        for name in [MODELS[1].file, "theirs.gguf", "orphan.gguf"] {
            std::fs::write(layout.models_dir().join(name), "m").unwrap();
        }
        let e4b = Selection::pinned(&MODELS[1]);
        selection::save(&layout, &Chosen { selected: Some(e4b.clone()), downloaded: Some(e4b), paused: None }).unwrap();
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

    /// A paused download's file is named too, so no other app deletes it while it is fetched or
    /// once another app's copy is used in its place.
    #[test]
    fn the_marker_names_the_selected_downloaded_and_paused_files() {
        let (e2b, e4b) = (Selection::pinned(&MODELS[0]), Selection::pinned(&MODELS[1]));
        let chosen = Chosen { selected: Some(e2b.clone()), downloaded: Some(e2b), paused: Some(selection::Paused { target: e4b, remote: None }) };
        assert_eq!(chosen.shared_files(), [MODELS[0].file, MODELS[0].file, MODELS[1].file]);
    }
}
