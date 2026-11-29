//! The optional `localmodel` module: a local model server the app downloads after the user asks,
//! runs with a key of its own each launch on a Unix socket only this user can reach, and offers as
//! an HTTP runner through `runtime::managed_http`. Off by default; it needs no other module.
//!
//! When the settings window downloads a model (`commands`), the engine and the model are put under
//! the app data folder (`install`) and this module writes the one runner record of type
//! `localmodel` — the placeholder address and no key. When a conversation calls that runner,
//! `managed_http::live` asks [`LocalModel`] for where it answers, which starts the server
//! (`server`). This module is the only way such a record comes and goes: the pages' runner commands
//! and the settings window's account commands can neither add, change nor remove one.

pub mod catalog;
pub mod commands;
pub mod install;
pub mod machine;
pub mod server;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::commands_settings::IpcError;
use crate::download::Pin;
use crate::runtime::managed_http::{self, Endpoint, ManagedHttp, PLACEHOLDER_BASE_URL};
use crate::runtime::runners::{self, HttpRunner, Runner};
use crate::runtime::RuntimeContext;

use catalog::{Model, ENGINE, MODELS};
use install::{InstallError, Layout};
use machine::{Choice, Machine};
use server::{Spec, State, Supervisor};

/// This module's runner type.
pub const RUNNER_TYPE: &str = "localmodel";
/// What must still be free on the disk once a download is done.
const SPARE_DISK: u64 = 1 << 30;

pub type SharedLocalModel = Arc<LocalModel>;

pub struct LocalModel {
    layout: Layout,
    supervisor: Arc<Supervisor>,
    job: Mutex<Job>,
    cancel: AtomicBool,
}

/// One download (or removal) at a time.
#[derive(Default)]
struct Job {
    busy: bool,
    progress: Option<Progress>,
    /// Why the last download failed, until the next one or a stop.
    failure: Option<String>,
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
    pub models: Vec<ModelView>,
    /// The installed model's id.
    pub installed: Option<&'static str>,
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

/// One file a job fetches: the catalog's pin, owned so the job's task can hold it.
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

fn refused(code: &str, message: &str) -> IpcError {
    IpcError::new(code, message.to_string())
}

/// Gives the job back however its task ends — a panic included.
struct Claimed<'a> {
    state: &'a LocalModel,
    failure: Option<String>,
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        *self.state.job() = Job { busy: false, progress: None, failure: self.failure.take() };
    }
}

impl LocalModel {
    pub fn new(layout: Layout) -> Self {
        LocalModel { layout, supervisor: Arc::new(Supervisor::new()), job: Mutex::default(), cancel: AtomicBool::new(false) }
    }

    fn job(&self) -> std::sync::MutexGuard<'_, Job> {
        self.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self, machine: &Machine) -> Status {
        let reason = machine::unsupported(machine);
        let recommended = match machine::recommend(MODELS, machine) {
            Choice::Pick(model) => Some(model.id),
            _ => None,
        };
        let installed = self.layout.installed_model();
        let engine_installed = self.layout.engine_installed();
        let (progress, failure) = {
            let job = self.job();
            (job.progress, job.failure.clone())
        };
        // A download that failed does not hide a server that works.
        let phase = match (reason, progress, self.supervisor.state(), failure) {
            (Some(_), ..) => Phase::Unsupported,
            (_, Some(p), ..) => Phase::Downloading { what: p.what, received: p.received, total: p.total },
            (_, _, State::Failed(message), _) => Phase::Failed { message },
            (_, _, State::Starting, _) => Phase::Starting,
            (_, _, State::Running, _) => Phase::Running,
            (_, _, _, Some(message)) => Phase::Failed { message },
            _ if installed.is_some() && engine_installed => Phase::Ready,
            _ => Phase::Absent,
        };
        Status {
            supported: reason.is_none(),
            reason,
            ram_bytes: machine.ram,
            free_disk_bytes: machine::free_disk(self.layout.root()),
            engine: EngineView { tag: ENGINE.tag, license: ENGINE.license, installed: engine_installed },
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
            installed: installed.map(|m| m.id),
            phase,
        }
    }

    /// Whether `id` may be downloaded; the model when it may.
    pub fn check_download(&self, id: &str, machine: &Machine, free_disk: Option<u64>) -> Result<&'static Model, IpcError> {
        if let Some(reason) = machine::unsupported(machine) {
            return Err(refused("UNSUPPORTED", reason));
        }
        let model = catalog::model(id).ok_or_else(|| refused("UNKNOWN_MODEL", "모르는 모델입니다."))?;
        if !machine::fits(model, machine) {
            return Err(refused("TOO_LARGE", "이 컴퓨터의 RAM 으로는 이 모델을 돌리기 어렵습니다."));
        }
        let model_bytes = if self.layout.installed_model().is_some_and(|m| m.id == model.id) { 0 } else { model.bytes };
        let engine_bytes = if self.layout.engine_installed() { 0 } else { ENGINE.bytes };
        if free_disk.is_some_and(|free| free < model_bytes + engine_bytes + SPARE_DISK) {
            return Err(refused("NO_SPACE", "디스크 공간이 모자랍니다."));
        }
        Ok(model)
    }

    /// Takes the job, unless a download or removal holds it. A [`Claimed`] gives it back.
    fn claim(&self, progress: Option<Progress>) -> Result<(), IpcError> {
        let mut job = self.job();
        if job.busy {
            return Err(refused("BUSY", "내려받거나 지우는 중입니다."));
        }
        *job = Job { busy: true, progress, failure: None };
        self.cancel.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// The engine, then the model. Once the model is checked, a different model's server is
    /// stopped and nothing starts (`Supervisor::block`) while the other files go and the runner
    /// record is written for this one.
    async fn download(&self, ctx: &dyn RuntimeContext, model: &'static Model, engine: &Fetch, file: &Fetch) -> Result<(), InstallError> {
        let client = crate::download::client()?;
        let report = |what: What| {
            move |received: u64, total: u64| {
                if let Some(progress) = self.job().progress.as_mut() {
                    *progress = Progress { what, received, total };
                }
            }
        };
        install::engine(&client, &engine.pin(), &self.layout, &self.cancel, &mut report(What::Engine)).await?;
        let before = self.layout.installed_model().map(|m| m.id);
        install::model(&client, &file.pin(), &self.layout, model.file, &self.cancel, &mut report(What::Model)).await?;
        let _block = match before {
            Some(id) if id == model.id => None,
            _ => Some(self.supervisor.block().await),
        };
        install::keep_only(&self.layout, model.file).map_err(InstallError::Failed)?;
        write_record(ctx, model).await.map_err(InstallError::Failed)
    }

    /// `localmodel_download`'s work: takes the job and downloads in the background. Progress is read
    /// from `status`.
    pub fn start_download(self: &Arc<Self>, ctx: crate::runtime::SharedRuntime, model: &'static Model) -> Result<(), IpcError> {
        let engine = Fetch { url: ENGINE.url.into(), bytes: ENGINE.bytes, sha256: ENGINE.sha256.into() };
        let file = Fetch { url: model.url(), bytes: model.bytes, sha256: model.sha256.into() };
        self.start_job(ctx, model, engine, file)
    }

    fn start_job(self: &Arc<Self>, ctx: crate::runtime::SharedRuntime, model: &'static Model, engine: Fetch, file: Fetch) -> Result<(), IpcError> {
        // What is fetched first: an engine already in place is not fetched again.
        let first = if self.layout.engine_installed() {
            Progress { what: What::Model, received: 0, total: file.bytes }
        } else {
            Progress { what: What::Engine, received: 0, total: engine.bytes }
        };
        self.claim(Some(first))?;
        let this = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mut claimed = Claimed { state: &this, failure: None };
            if let Err(InstallError::Failed(message)) = this.download(ctx.as_ref(), model, &engine, &file).await {
                claimed.failure = Some(message);
            }
        });
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Stops the server and removes the model file and the runner record. The engine stays.
    pub async fn remove(&self, ctx: &dyn RuntimeContext) -> Result<(), IpcError> {
        self.claim(None)?;
        let _claimed = Claimed { state: self, failure: None };
        let _block = self.supervisor.block().await;
        let result = async {
            install::remove_models(&self.layout)?;
            remove_record(ctx).await
        }
        .await;
        result.map_err(|e| refused("FAILED", &e))
    }

    /// Stops the server and clears a failure — the server's, and the last download's.
    pub async fn stop(&self) {
        self.supervisor.stop().await;
        let mut job = self.job();
        if !job.busy {
            job.failure = None;
        }
    }

    fn spec(&self) -> Result<Spec, String> {
        let model = self.layout.installed_model().ok_or("내장 모델이 설치되어 있지 않습니다")?;
        if !self.layout.engine_installed() {
            return Err("내장 모델의 엔진이 설치되어 있지 않습니다".into());
        }
        Ok(Spec {
            program: self.layout.engine_bin(),
            dir: self.layout.engine_home(),
            model: self.layout.model_file(model),
            alias: model.id.into(),
            ctx_size: model.ctx_size,
            pidfile: self.layout.pidfile(),
            run_dir: self.layout.root().to_path_buf(),
        })
    }
}

impl ManagedHttp for LocalModel {
    fn resolve(&self) -> BoxFuture<'_, Result<Endpoint, String>> {
        Box::pin(async move {
            let spec = self.spec()?;
            self.supervisor.ensure(&spec).await
        })
    }

    fn takes_tools(&self, model: &str) -> bool {
        catalog::model(model).is_some_and(|m| m.tools)
    }
}

fn is_ours(runner: &Runner) -> bool {
    matches!(runner, Runner::Http(h) if h.r#type == RUNNER_TYPE)
}

/// Writes this type's one record for `model`, keeping the id and place of one already there.
async fn write_record(ctx: &dyn RuntimeContext, model: &Model) -> Result<(), String> {
    let _write = runners::write_lock().await;
    let mut list = runners::load(ctx).await?;
    let at = list.iter().position(is_ours);
    let mut record = Runner::Http(HttpRunner {
        id: at.map(|i| list[i].id().to_string()).unwrap_or_default(),
        r#type: RUNNER_TYPE.into(),
        name: model.label.into(),
        base_url: PLACEHOLDER_BASE_URL.into(),
        models: vec![model.id.into()],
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

/// At launch: ends a server a run that died left, registers the runner type, and keeps the state.
pub fn setup(app: &AppHandle) {
    let root = match app.path().app_data_dir() {
        Ok(dir) => dir.join("localmodel"),
        Err(e) => {
            eprintln!("[localmodel] 앱 데이터 폴더를 찾지 못했습니다: {e}");
            return;
        }
    };
    let state: SharedLocalModel = Arc::new(LocalModel::new(Layout::new(root)));
    server::cleanup_orphan(&state.layout.pidfile(), &state.layout.engine_bin());
    managed_http::register(RUNNER_TYPE, state.clone());
    app.manage(state);
}

/// The server ends with the app.
pub fn stop_on_exit(app: &AppHandle) {
    if let Some(state) = app.try_state::<SharedLocalModel>() {
        tauri::async_runtime::block_on(state.stop());
    }
}

/// The built-in model the runner guide may offer: on a supported computer with none installed, the
/// one that fits in RAM.
pub fn offer(app: &AppHandle) -> Option<&'static Model> {
    let state = app.try_state::<SharedLocalModel>()?;
    offer_for(&machine::this(), state.layout.installed_model().is_some())
}

fn offer_for(machine: &Machine, installed: bool) -> Option<&'static Model> {
    match machine::recommend(MODELS, machine) {
        Choice::Pick(model) if !installed => Some(model),
        _ => None,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const GIB: u64 = 1 << 30;

    fn mac(ram_gib: u64) -> Machine {
        Machine { macos: true, arm64: true, ram: ram_gib * GIB }
    }

    /// The module's folder with the fake engine where the real one goes and, when `model` is given,
    /// a sparse file of that entry's pinned size.
    fn installed(root: &std::path::Path, model: Option<&Model>) -> Arc<LocalModel> {
        let layout = Layout::new(root.to_path_buf());
        std::fs::create_dir_all(layout.engine_home()).unwrap();
        std::fs::write(layout.engine_bin(), server::tests::FAKE).unwrap();
        std::fs::set_permissions(layout.engine_bin(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(model) = model {
            std::fs::create_dir_all(layout.model_file(model).parent().unwrap()).unwrap();
            std::fs::File::create(layout.model_file(model)).unwrap().set_len(model.bytes).unwrap();
        }
        Arc::new(LocalModel::new(layout))
    }

    fn fail_job(state: &LocalModel, message: &str) {
        state.claim(None).unwrap();
        drop(Claimed { state, failure: Some(message.into()) });
    }

    #[test]
    fn the_status_says_what_fits_what_is_recommended_and_where_it_stands() {
        let dir = tempfile::tempdir().unwrap();
        let state = LocalModel::new(Layout::new(dir.path().join("localmodel")));
        let status = serde_json::to_value(state.status(&mac(16))).unwrap();
        assert_eq!(status["supported"], true);
        assert_eq!(status["reason"], serde_json::Value::Null);
        assert_eq!(status["phase"], serde_json::json!({ "state": "absent" }));
        assert_eq!(status["installed"], serde_json::Value::Null);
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

        state.claim(Some(Progress { what: What::Model, received: 5, total: 10 })).unwrap();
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
        let state = LocalModel::new(Layout::new(dir.path().join("localmodel")));
        let code = |r: Result<&Model, IpcError>| r.map(|m| m.id).map_err(|e| e.code);
        let plenty = Some(100 * GIB);
        assert_eq!(code(state.check_download("gemma-4-e4b", &Machine { macos: false, ..mac(64) }, plenty)), Err("UNSUPPORTED".into()));
        assert_eq!(code(state.check_download("gemma-5", &mac(64), plenty)), Err("UNKNOWN_MODEL".into()));
        assert_eq!(code(state.check_download("gemma-4-12b", &mac(16), plenty)), Err("TOO_LARGE".into()));
        // The model, the engine and a spare GiB.
        let e4b = catalog::model("gemma-4-e4b").unwrap();
        let needed = e4b.bytes + ENGINE.bytes + GIB;
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), Some(needed - 1))), Err("NO_SPACE".into()));
        assert_eq!(code(state.check_download("gemma-4-e4b", &mac(16), Some(needed))), Ok("gemma-4-e4b"));

        state.claim(None).unwrap();
        assert_eq!(state.claim(None).unwrap_err().code, "BUSY", "one download or removal at a time");
    }

    #[tokio::test]
    async fn the_module_writes_exactly_one_record_and_removes_it() {
        let ctx = InMemoryRuntimeContext::new();
        let other = Runner::Http(HttpRunner { id: "rnr_other".into(), r#type: "ollama".into(), name: "o".into(), base_url: "http://127.0.0.1:11434/v1".into(), ..Default::default() });
        runners::save(&ctx, std::slice::from_ref(&other)).await.unwrap();

        write_record(&ctx, &MODELS[0]).await.unwrap();
        let list = runners::load(&ctx).await.unwrap();
        let [_, Runner::Http(first)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((first.r#type.as_str(), first.name.as_str(), first.base_url.as_str()), (RUNNER_TYPE, "Gemma 4 E2B", PLACEHOLDER_BASE_URL));
        assert_eq!((first.api_key.as_deref(), &first.models[..]), (None, &["gemma-4-e2b".to_string()][..]));

        write_record(&ctx, &MODELS[1]).await.unwrap();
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
        assert_eq!(live.socket.as_deref(), Some(dir.path().join("l.sock").as_path()));
        let bare = crate::http::over_socket(crate::http::builder(), live.socket.as_deref()).build().unwrap();
        let answer = bare.get(format!("{}/models", live.base_url)).send().await.unwrap();
        assert_eq!(answer.status(), 401, "without the key nothing but /health answers");

        state.stop().await;
        assert_eq!(state.status(&mac(16)).phase, Phase::Ready);
        assert!(state.takes_tools("gemma-4-e2b") && !state.takes_tools("other"));
    }

    #[test]
    fn without_an_installed_model_nothing_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let state = installed(dir.path(), None);
        let err = futures::executor::block_on(state.resolve()).err().unwrap();
        assert!(err.contains("설치되어 있지 않습니다"), "{err}");
    }

    #[test]
    fn the_guide_is_offered_the_recommended_model_only_while_none_is_installed() {
        assert_eq!(offer_for(&mac(16), false).map(|m| m.id), Some("gemma-4-e4b"));
        assert!(offer_for(&mac(16), true).is_none());
        assert!(offer_for(&mac(4), false).is_none(), "nothing fits");
        assert!(offer_for(&Machine { arm64: false, ..mac(64) }, false).is_none());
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

    fn fetch_of(base: &str, body: &[u8]) -> Fetch {
        Fetch { url: format!("{base}/f"), bytes: body.len() as u64, sha256: Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect() }
    }

    /// An engine archive holding the fake `llama-server`.
    fn engine_archive() -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        header.set_size(server::tests::FAKE.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, format!("{}/{}", ENGINE.dir, ENGINE.binary), server::tests::FAKE.as_bytes()).unwrap();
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
        let state = Arc::new(LocalModel::new(Layout::new(dir.path().join("localmodel"))));
        let ctx: crate::runtime::SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let archive = engine_archive();
        let engine = fetch_of(&serve(archive.clone(), None).await, &archive);
        let body = vec![7u8; 300_000];
        let stalled = fetch_of(&serve(body.clone(), Some(100_000)).await, &body);

        state.start_job(ctx.clone(), &MODELS[0], engine, stalled).unwrap();
        assert!(matches!(state.status(&mac(16)).phase, Phase::Downloading { what: What::Engine, .. }));
        assert_eq!(state.claim(None).unwrap_err().code, "BUSY");
        phase_becomes(&state, |p| matches!(p, Phase::Downloading { what: What::Model, received: 100_000, total: 300_000 })).await;
        assert!(state.layout.engine_installed());
        state.cancel();
        assert_eq!(phase_becomes(&state, |p| !matches!(p, Phase::Downloading { .. })).await, Phase::Absent, "a cancel is no failure");
        assert!(runners::load(ctx.as_ref()).await.unwrap().is_empty());

        // The engine is in: the next job starts with the model.
        let whole = fetch_of(&serve(body.clone(), None).await, &body);
        let unused = Fetch { url: "http://127.0.0.1:9/never".into(), bytes: 1, sha256: "0".repeat(64) };
        state.start_job(ctx.clone(), &MODELS[0], unused, whole).unwrap();
        assert!(matches!(state.status(&mac(16)).phase, Phase::Downloading { what: What::Model, total: 300_000, .. }));
        phase_becomes(&state, |p| !matches!(p, Phase::Downloading { .. })).await;
        assert_eq!(std::fs::read(state.layout.model_file(&MODELS[0])).unwrap(), body);
        let list = runners::load(ctx.as_ref()).await.unwrap();
        assert!(matches!(&list[..], [Runner::Http(h)] if h.r#type == RUNNER_TYPE && h.models == ["gemma-4-e2b"]));

        state.remove(ctx.as_ref()).await.unwrap();
        assert!(!state.layout.model_file(&MODELS[0]).exists());
        assert!(runners::load(ctx.as_ref()).await.unwrap().is_empty());
        assert!(state.layout.engine_installed(), "the engine stays");
    }
}
