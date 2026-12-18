//! The supervisor of one model's server, after the Standalone one (`standalone/server.rs`): of
//! `llama-server`, or on Apple Silicon of the MLX engine (`ollama serve`). The module keeps one a
//! model it added; each has its own run folder, pid file and address (`install::Layout::slot_dir`),
//! so any number run side by side — in one app, or in several Ari apps at once — without meeting.
//!
//! The server starts the first time it is asked for (`ensure`): one model each. It
//! listens on a Unix socket in a folder only this user can open — the module's own, or a private
//! one under the temp folder when that path would not fit in `sun_path` — never on a TCP port,
//! which another local process could take first or share. Every launch also gets a new 32-byte
//! key, kept in this process only: the child is given it through `LLAMA_API_KEY` and nothing else
//! (not argv, not a file, not a log, not a page), and its environment is otherwise cleared down to
//! `INHERITED_ENV`.
//!
//! The launch runs in a task of its own, so a turn that gives up waiting (a cancel) leaves it to
//! finish; whoever asks meanwhile waits for the same launch. The child leads its own process group,
//! and a stop asks the group to end (SIGTERM) and kills it after `GRACE`. A start waits for `/health` to answer 200 (120 s; at once if the
//! child exits). A server that exits while running is `Crashed`, and the next `ensure` starts it
//! again; a second exit within 60 s is `Failed` until the user acts (`stop`). A stop — or a
//! [`Block`] while the module swaps or removes the model — also ends a launch under way, whenever
//! it lands. The last 50 lines of output are kept in memory for the failure message only. A server
//! left by an app that died is found at the next launch by its pid file and binary
//! (`cleanup_orphan`).
//!
//! The child runs under `sandbox-exec` with [`SANDBOX_PROFILE`] — the model is data from wherever
//! it came, and a file that exploits the engine's parser must find nothing to do: no IP connection
//! or bound IP address, no file written outside the launch's own folders (`run_dir`, the socket's,
//! given as parameters, never formatted into the profile), no other program forked or executed, no
//! LaunchServices `open`, no Apple event. Reading stays open: a model can be anywhere. Metal's
//! shared shader cache is read, not written (`MTL_SHADER_CACHE_READ_ONLY`). `sandbox-exec` replaces
//! itself with the engine, so the pid, the process group and the binary `cleanup_orphan` looks for
//! are the engine's. A launch that cannot be confined does not run. Once healthy, the server is asked what its chat template supports (`/props`): the
//! run's `tools` is what decides whether turns are offered the app's tools.
//!
//! `llama-server` keeps its KV cache in 8 bits (`QUANTIZED_KV`; a model or device where flash
//! attention cannot run starts again with 16) and a disk prompt cache in its run folder
//! (`PROMPT_CACHE`, `--cache-disk`, at most `PROMPT_CACHE_MAX_MIB`): a conversation taken up again,
//! after a restart too, loads its saved state instead of reading its history through. The cache is
//! emptied when the model file, context or KV type it was written for changes.
//!
//! The MLX engine is Ollama's server, which listens on TCP only and takes no key. It is given a
//! loopback port free a moment before (`OLLAMA_HOST`), and before anything is sent the port is
//! looked up (`lsof`): the child's own pid must listen on it, or the server is not used. Its
//! confinement is [`MLX_PROFILE`]: like the one above, but it may connect and bind on loopback only
//! (its runner is a child of its own on another loopback port), run its own folder's programs, and
//! write only its run folder, which is its `HOME` and `TMPDIR`. The models are the user's Ollama store
//! (`OLLAMA_MODELS`), read in place and never written: no pruning (`OLLAMA_NOPRUNE`), no cloud
//! (`OLLAMA_NO_CLOUD`), and the sandbox would refuse a write anyway. Any process of this computer
//! could call that port while it runs, as it can Ollama's own: the platform's limit, in the
//! developer guide. Once healthy, the model is loaded (`/api/generate` with no prompt), so a model
//! that cannot load fails the start, and `/api/show` says whether it takes tools.
//!
//! On Windows there is neither a Unix socket the HTTP client can reach nor `sandbox-exec`. The
//! server listens on `127.0.0.1` at a port free a moment before, and before the key is first sent
//! — and again each time a running server is handed out — the port's listeners are looked up: only
//! the child's own pid may hold it, or the server is not used. It runs in a Job Object
//! (`win::Job`) that ends it with the app however the app ends, lets it start no other process and
//! keeps it from the clipboard, the desktop and other programs' windows. Its environment is cleared
//! the same way, `TMP`/`TEMP` are `run_dir`, and no console window opens. What `sandbox-exec` adds
//! on macOS — no outbound connection, writes only in its own folders, no reads of credential
//! folders — Windows does not give it here: that is the platform's limit, written down in the
//! developer guide.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

use crate::runtime::managed_http::Endpoint;
use crate::runtime::transports::util::{kill_process_group, INHERITED_ENV};

use super::catalog::EngineKind;

#[cfg(windows)]
use super::win;

const HEALTH_TIMEOUT: Duration = Duration::from_secs(120);
const HEALTH_EVERY: Duration = Duration::from_millis(250);
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const TAIL_LINES: usize = 50;
/// How much of one output line a failure message carries.
const TAIL_LINE_CHARS: usize = 300;
#[cfg(unix)]
const SOCKET_NAME: &str = "l.sock";
/// `sun_path` is 104 bytes on macOS; this leaves room for its terminating NUL and then some.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;
/// The host part of every URL sent over the socket. Nothing resolves it.
const SOCKET_BASE: &str = "http://localhost/v1";
#[cfg(unix)]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// `CREATE_NO_WINDOW`: the engine is a console program.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// What the engine may do. `RUN` and `SOCKETS` are the launch's folders, `ENGINE` the engine binary,
/// `HOME` the user's home folder (each canonical, passed with `-D`). Its own Unix socket, reads but
/// of credentials, Metal and the rest as usual.
pub const SANDBOX_PROFILE: &str = concat!(
    "(version 1)",
    "(allow default)",
    // No connection out at all — IP, DNS through mDNSResponder's socket, any other Unix socket
    // (docker, ssh-agent) — and no IP address bound; its own Unix socket it still binds.
    "(deny network-outbound)",
    "(deny network-bind (local ip))",
    "(deny mach-lookup (global-name \"com.apple.dnssd.service\") (global-name \"com.apple.pasteboard.1\"))",
    "(deny file-write*)",
    "(allow file-write* (subpath (param \"RUN\")) (subpath (param \"SOCKETS\")))",
    "(deny user-preference-write)",
    "(deny process-fork)",
    "(deny process-exec*)",
    "(allow process-exec* (literal (param \"ENGINE\")))",
    "(deny job-creation)",
    "(deny lsopen)",
    "(deny appleevent-send)",
    // Reading stays open (a model can be anywhere) but for the places that hold credentials.
    "(deny file-read*",
    " (subpath (string-append (param \"HOME\") \"/.ssh\"))",
    " (subpath (string-append (param \"HOME\") \"/.aws\"))",
    " (subpath (string-append (param \"HOME\") \"/.gnupg\"))",
    " (subpath (string-append (param \"HOME\") \"/.docker\"))",
    " (subpath (string-append (param \"HOME\") \"/.config\"))",
    " (subpath (string-append (param \"HOME\") \"/Library/Keychains\"))",
    " (literal (string-append (param \"HOME\") \"/.cache/huggingface/token\")))",
);
/// What the MLX engine may do: [`SANDBOX_PROFILE`]'s rules, but loopback connections and binds
/// (its runner listens on a port of its own), forks, and running the programs of its own folder
/// (`ENGINEDIR`). `RUN` is its run folder (its `HOME` and `TMPDIR`), the one place it writes; `HOME`
/// is the user's, whose credentials — Ollama's own key among them — it may not read.
pub const MLX_PROFILE: &str = concat!(
    "(version 1)",
    "(allow default)",
    "(deny network-outbound)",
    "(allow network-outbound (remote ip \"localhost:*\"))",
    "(deny network-bind)",
    "(allow network-bind (local ip \"localhost:*\"))",
    "(deny mach-lookup (global-name \"com.apple.dnssd.service\") (global-name \"com.apple.pasteboard.1\"))",
    "(deny file-write*)",
    "(allow file-write* (subpath (param \"RUN\")) (literal \"/dev/null\"))",
    "(deny user-preference-write)",
    "(deny process-exec*)",
    "(allow process-exec* (subpath (param \"ENGINEDIR\")))",
    "(deny job-creation)",
    "(deny lsopen)",
    "(deny appleevent-send)",
    "(deny file-read*",
    " (subpath (string-append (param \"HOME\") \"/.ssh\"))",
    " (subpath (string-append (param \"HOME\") \"/.aws\"))",
    " (subpath (string-append (param \"HOME\") \"/.gnupg\"))",
    " (subpath (string-append (param \"HOME\") \"/.docker\"))",
    " (subpath (string-append (param \"HOME\") \"/.config\"))",
    " (subpath (string-append (param \"HOME\") \"/Library/Keychains\"))",
    " (literal (string-append (param \"HOME\") \"/.ollama/id_ed25519\"))",
    " (literal (string-append (param \"HOME\") \"/.cache/huggingface/token\")))",
);
/// How long the MLX engine may take to load its model once it answers.
const LOAD_TIMEOUT: Duration = Duration::from_secs(600);
#[cfg(target_os = "macos")]
const LSOF: &str = "/usr/sbin/lsof";
/// What llama.cpp prints when a GPU backend cannot allocate the model or its cache (Vulkan, and
/// the generic buffer failure of every backend).
const OUT_OF_DEVICE_MEMORY: [&str; 2] = ["ErrorOutOfDeviceMemory", "failed to allocate"];
/// The KV cache in 8 bits (`q8_0`) rather than 16: about half the memory for the same context.
/// A quantized V cache needs flash attention, which the engine turns on for it.
const QUANTIZED_KV: [&str; 4] = ["--cache-type-k", "q8_0", "--cache-type-v", "q8_0"];
/// What llama.cpp prints when flash attention, and so a quantized V cache, cannot run for a model
/// or device: such a launch is tried once more with the 16-bit cache.
const NO_QUANTIZED_KV: [&str; 2] = ["quantized V cache requires", "quantized V cache was requested"];
/// The disk prompt cache (`--cache-disk`), a folder in the server's run folder (the one place it
/// may write): prompts dropped from its RAM cache are saved there and loaded back when needed,
/// after a restart too, so a long conversation taken up again is not read through anew.
const PROMPT_CACHE: &str = "prompt-cache";
/// Beside it: the model file, context and KV type it was written for.
const PROMPT_CACHE_STAMP: &str = "prompt-cache.stamp";
/// Its size limit in MiB, a model each; the oldest files go first. A prompt's state is large — on
/// a 26B model with the 8-bit cache, about 370 MiB for 4,800 tokens — so this holds a few dozen conversations.
const PROMPT_CACHE_MAX_MIB: u32 = 8192;
/// How long a stopped server may take to end by itself: `llama-server` asked to end (SIGTERM) saves
/// the prompts in its RAM cache to the disk cache first, which a kill would lose. Then it is killed.
const GRACE: Duration = Duration::from_secs(3);
const PROPS_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PROPS: usize = 4 << 20;

/// What to run, and how.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Which engine `program` is.
    pub engine: EngineKind,
    pub program: PathBuf,
    /// The engine folder: the child's working directory.
    pub dir: PathBuf,
    pub model: PathBuf,
    /// `--alias`: the model name `/v1/models` answers.
    pub alias: String,
    pub ctx_size: u32,
    pub pidfile: PathBuf,
    /// The user's home folder, whose credential folders the child may not read.
    pub home: PathBuf,
    /// The launch's private folder (made 0700 when missing): the socket goes here when its path is
    /// short enough, and it is the child's `TMPDIR` and, with the socket's, the only place it may
    /// write. Nothing else may be under it.
    pub run_dir: PathBuf,
    /// The MLX engine: the Ollama store it reads (`OLLAMA_MODELS`) and the model's name there.
    pub store: Option<PathBuf>,
    pub served: Option<String>,
    /// llama.cpp: the LoRA adapters loaded beside the model, in the order a request's `lora`
    /// numbers them, each at scale 0 until a request turns it on (`--lora-init-without-apply`).
    pub loras: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Stopped,
    Starting,
    Running,
    /// It was running and exited by itself. The next `ensure` starts it again.
    Crashed,
    /// Nothing starts until the user acts (`stop`).
    Failed(String),
}

/// Where a launch listens.
#[derive(Clone, Debug)]
enum Addr {
    /// A Unix socket, and the private folder under the temp folder it is in when it is not in
    /// `run_dir`.
    #[cfg_attr(windows, allow(dead_code))]
    Socket { path: PathBuf, temp_dir: Option<PathBuf> },
    /// A port on `127.0.0.1` (Windows, and the MLX engine).
    Tcp(u16),
}

impl Addr {
    /// The `/v1` base URL.
    fn base(&self) -> String {
        match self {
            Addr::Socket { .. } => SOCKET_BASE.to_string(),
            Addr::Tcp(port) => format!("http://127.0.0.1:{port}/v1"),
        }
    }

    fn url(&self, path: &str) -> String {
        self.base().replace("/v1", path)
    }

    fn socket(&self) -> Option<&Path> {
        match self {
            Addr::Socket { path, .. } => Some(path),
            Addr::Tcp(_) => None,
        }
    }

    /// A client for it. Never through a proxy: the server is on this computer.
    fn client(&self, timeout: Duration) -> reqwest::Result<reqwest::Client> {
        crate::http::over_socket(crate::http::builder().no_proxy().timeout(timeout), self.socket()).build()
    }

    /// The socket file and its folder under the temp folder, if any. Nothing for a port.
    fn remove(&self) {
        if let Addr::Socket { path, temp_dir } = self {
            remove_socket(path, temp_dir.as_deref());
        }
    }
}

struct Run {
    /// Which launch this is, so a late exit of one cannot touch the next.
    serial: u64,
    pid: u32,
    addr: Addr,
    job: Holder,
    /// What the child takes requests with: none for the MLX engine, which takes no key.
    key: Option<String>,
    alias: String,
    /// The name requests give the model (the MLX engine's), when not the alias.
    served: Option<String>,
    /// macOS, a port: the child was seen listening on it (`listens`). It holds it while it runs.
    held: bool,
    /// What it loaded, so another file or context under the same alias is no reuse.
    model: PathBuf,
    ctx_size: u32,
    loras: Vec<PathBuf>,
    /// Whether its chat template takes tools (`/props`), once it is healthy.
    tools: bool,
    exited: watch::Receiver<bool>,
    /// The app is ending it: its exit is no crash.
    killed: bool,
}

/// One launch's answer, shared by everyone waiting for it.
type Launch = watch::Receiver<Option<Result<Endpoint, String>>>;

struct Inner {
    state: State,
    run: Option<Run>,
    serial: u64,
    last_crash: Option<Instant>,
    /// Moved on by every stop and block: a launch begun before it ends instead of running.
    epoch: u64,
    /// Blocks held (`block`): nothing starts while there is one.
    blocked: u32,
    /// The launch under way: the epoch it began in, its number, and its answer.
    launching: Option<(u64, u64, Launch)>,
    launches: u64,
    /// The model file whose GPU launch ran out of device memory this app run: it starts on the CPU
    /// from then on, without trying the GPU again first.
    cpu_only: Option<PathBuf>,
    /// The model file whose launch could not quantize its KV cache this app run: it starts with
    /// the 16-bit cache from then on.
    f16_kv: Option<PathBuf>,
}

/// How one launch runs the engine.
#[derive(Clone, Copy, Debug, Default)]
struct Mode {
    /// The model stays off every GPU.
    cpu: bool,
    /// The KV cache stays 16-bit.
    f16_kv: bool,
}

/// One server under this app, of one engine: one model at most. The module keeps one a model.
pub struct Supervisor {
    inner: Mutex<Inner>,
    tail: Arc<Mutex<VecDeque<String>>>,
    health_timeout: Duration,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

/// `n` random bytes, hex.
pub(super) fn random_hex(n: usize) -> String {
    use rand_core::RngCore;
    let mut raw = vec![0u8; n];
    rand_core::OsRng.fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where a launch's socket goes: in `run_dir` when that path fits `sun_path`, else in a new private
/// folder `temp/ari-lm-<nonce>` (answered second, for the launch to make and remove).
#[cfg(unix)]
fn socket_place(run_dir: &Path, temp: &Path, nonce: &str) -> Result<(PathBuf, Option<PathBuf>), String> {
    let here = run_dir.join(SOCKET_NAME);
    if here.as_os_str().len() <= MAX_SOCKET_PATH {
        return Ok((here, None));
    }
    let dir = temp.join(format!("ari-lm-{nonce}"));
    let there = dir.join(SOCKET_NAME);
    if there.as_os_str().len() <= MAX_SOCKET_PATH {
        return Ok((there, Some(dir)));
    }
    Err("내장 모델 서버의 소켓 경로가 너무 깁니다.".to_string())
}

/// Where a launch listens and what made it so (made here, removed by `Addr::remove`): a socket for
/// `llama-server`, a port for the MLX engine, which listens on nothing else.
#[cfg(unix)]
fn place(spec: &Spec) -> Result<Addr, String> {
    if spec.engine == EngineKind::Mlx {
        return free_port();
    }
    let (path, temp_dir) = socket_place(&spec.run_dir, &std::env::temp_dir(), &random_hex(8))?;
    if let Some(dir) = &temp_dir {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(dir).map_err(|e| format!("소켓 폴더를 만들지 못했습니다: {e}"))?;
    }
    // The server leaves its socket file behind when it exits.
    let _ = std::fs::remove_file(&path);
    Ok(Addr::Socket { path, temp_dir })
}

/// A loopback port nothing listened on a moment ago. Another program could take it meanwhile; the
/// launch finds that out (`is_ours`) before anything is sent.
fn free_port() -> Result<Addr, String> {
    let free = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr());
    free.map(|a| Addr::Tcp(a.port())).map_err(|e| format!("내장 모델 서버의 포트를 고르지 못했습니다: {e}"))
}

#[cfg(windows)]
fn place(_spec: &Spec) -> Result<Addr, String> {
    free_port()
}

/// Whether what answers at `run`'s address is `run`'s own process: always for a socket in a folder
/// only this user can open; for a port, when every IPv4 listener on it is the child (Windows), or
/// when the child was seen listening on it (macOS: no other socket can share a port another holds
/// on `127.0.0.1` without `SO_REUSEPORT` on both, which the engine does not set).
fn is_ours(run: &Run) -> bool {
    match run.addr {
        Addr::Socket { .. } => true,
        #[cfg(windows)]
        Addr::Tcp(port) => {
            win::listeners(port).is_some_and(|l| !l.is_empty() && l.iter().all(|(ip, pid)| ip.is_loopback() && *pid == run.pid))
        }
        #[cfg(not(windows))]
        Addr::Tcp(_) => run.held,
    }
}

/// Whether `pid` listens on `127.0.0.1:port`, as `lsof` sees it.
#[cfg(target_os = "macos")]
async fn listens(pid: u32, port: u16) -> bool {
    let mut lsof = Command::new(LSOF);
    lsof.args(["-nP", "-a", "-p", &pid.to_string(), &format!("-iTCP@127.0.0.1:{port}"), "-sTCP:LISTEN", "-t"])
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(5), lsof.output()).await else { return false };
    String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == pid.to_string())
}

#[cfg(not(target_os = "macos"))]
async fn listens(_pid: u32, _port: u16) -> bool {
    false
}

fn endpoint(run: &Run) -> Endpoint {
    Endpoint { base_url: run.addr.base(), api_key: run.key.clone(), socket: run.addr.socket().map(Path::to_path_buf), model: run.served.clone(), body: None }
}

/// What holds a launch's process besides its pid: on Windows its Job Object, which ending ends it.
#[cfg(windows)]
type Holder = Arc<win::Job>;
#[cfg(not(windows))]
type Holder = ();

/// Ends a launch's process and anything it started: its group, or on Windows its job, which holds
/// it and nothing else.
#[cfg(not(windows))]
fn end(pid: u32, _job: &Holder) {
    if pid != 0 {
        kill_process_group(pid);
    }
}

#[cfg(windows)]
fn end(_pid: u32, job: &Holder) {
    job.terminate();
}

/// Asks a launch's process group to end (SIGTERM), so it can save what it would lose. On Windows
/// nothing: a windowless child cannot be asked, and its job ends it at once.
#[cfg(not(windows))]
fn ask_to_end(pid: u32) {
    if pid != 0 {
        // SAFETY: a signal to the group the child leads; nothing is read or written.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}

#[cfg(windows)]
fn ask_to_end(_pid: u32) {}

fn remove_socket(socket: &Path, temp_dir: Option<&Path>) {
    let _ = std::fs::remove_file(socket);
    if let Some(dir) = temp_dir {
        let _ = std::fs::remove_dir(dir);
    }
}

/// One output line as a failure message may show it: the home folder as `~`, and cut short.
fn shown_line(line: &str, home: Option<&str>) -> String {
    let line = match home.filter(|h| h.len() > 1) {
        Some(home) => line.replace(home, "~"),
        None => line.to_string(),
    };
    line.chars().take(TAIL_LINE_CHARS).collect()
}

/// Keeps the supervisor from starting anything while it lives (`Supervisor::block`).
pub struct Block(Arc<Supervisor>);

impl Drop for Block {
    fn drop(&mut self) {
        let mut inner = self.0.lock();
        inner.blocked = inner.blocked.saturating_sub(1);
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Supervisor {
            inner: Mutex::new(Inner {
                state: State::Stopped,
                run: None,
                serial: 0,
                last_crash: None,
                epoch: 0,
                blocked: 0,
                launching: None,
                launches: 0,
                cpu_only: None,
                f16_kv: None,
            }),
            tail: Arc::new(Mutex::new(VecDeque::new())),
            health_timeout: HEALTH_TIMEOUT,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self) -> State {
        self.lock().state.clone()
    }

    /// The running server's alias and whether its model takes tools.
    pub fn loaded(&self) -> Option<(String, bool)> {
        let inner = self.lock();
        inner.run.as_ref().filter(|_| inner.state == State::Running).map(|r| (r.alias.clone(), r.tools))
    }

    /// The last lines of output, for a test to look at.
    #[cfg(all(test, any(target_os = "macos", windows)))]
    pub(crate) fn tail_lines(&self) -> Vec<String> {
        self.tail.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }

    /// `message`, then the last lines of output.
    fn with_tail(&self, message: &str) -> String {
        let tail = self.tail.lock().unwrap_or_else(|e| e.into_inner());
        if tail.is_empty() {
            return message.to_string();
        }
        let home = std::env::home_dir().map(|h| h.display().to_string());
        let lines: Vec<String> = tail.iter().map(|l| shown_line(l, home.as_deref())).collect();
        format!("{message}\n\n{}", lines.join("\n"))
    }

    /// Where `spec`'s server answers, and its key. Started when it is not running (a running server
    /// of another model — another alias, file or context — is ended first); a launch under way since
    /// the last stop is waited for, not repeated. Dropping this future leaves the launch to finish.
    pub async fn ensure(self: &Arc<Self>, spec: &Spec) -> Result<Endpoint, String> {
        let mut launch = {
            let mut inner = self.lock();
            if inner.blocked > 0 {
                return Err("내장 모델을 바꾸는 중입니다. 잠시 뒤에 다시 하십시오.".to_string());
            }
            let epoch = inner.epoch;
            // A launch begun before a stop is ending: it is not joined.
            let current = inner.launching.as_ref().filter(|(e, ..)| *e == epoch).map(|(_, _, launch)| launch.clone());
            let loaded = |run: &Run| run.alias == spec.alias && run.model == spec.model && run.ctx_size == spec.ctx_size && run.loras == spec.loras;
            match (current, &inner.state, &inner.run) {
                (Some(launch), ..) => launch,
                // A port taken over by another program is no reuse: it is launched again.
                (None, State::Running, Some(run)) if loaded(run) && is_ours(run) => return Ok(endpoint(run)),
                (None, State::Failed(message), _) => return Err(message.clone()),
                (None, ..) => {
                    let (tx, rx) = watch::channel(None);
                    inner.launches += 1;
                    let id = inner.launches;
                    inner.launching = Some((epoch, id, rx.clone()));
                    let (this, spec) = (Arc::clone(self), spec.clone());
                    tokio::spawn(async move {
                        let result = this.launch(&spec, epoch).await;
                        let mut inner = this.lock();
                        if inner.launching.as_ref().is_some_and(|(_, own, _)| *own == id) {
                            inner.launching = None;
                        }
                        drop(inner);
                        let _ = tx.send(Some(result));
                    });
                    rx
                }
            }
        };
        let result = match launch.wait_for(Option::is_some).await {
            Ok(result) => result.clone(),
            Err(_) => None,
        };
        result.unwrap_or_else(|| Err("서버를 띄우지 못했습니다".to_string()))
    }

    /// One launch, begun at `epoch`: ends with `Running`, or with `Failed` unless a stop or a block
    /// came meanwhile (which leave the state theirs).
    async fn launch(self: &Arc<Self>, spec: &Spec, epoch: u64) -> Result<Endpoint, String> {
        let stopped = || Err("서버를 멈췄습니다".to_string());
        // Another model's server.
        self.kill_current().await;
        {
            let mut inner = self.lock();
            if inner.epoch != epoch {
                return stopped();
            }
            inner.state = State::Starting;
        }
        let mut mode = {
            let inner = self.lock();
            Mode { cpu: inner.cpu_only.as_ref() == Some(&spec.model), f16_kv: inner.f16_kv.as_ref() == Some(&spec.model) }
        };
        let why = loop {
            self.tail.lock().unwrap_or_else(|e| e.into_inner()).clear();
            match self.start(spec, epoch, mode).await {
                Ok(Some(up)) => return Ok(up),
                Ok(None) => return stopped(),
                // A GPU without room for the model (an integrated one sharing a small RAM, say):
                // once more on the CPU, and the CPU for this file from then on.
                Err(_) if !mode.cpu && spec.engine == EngineKind::Llama && self.said(&OUT_OF_DEVICE_MEMORY) => {
                    eprintln!("[localmodel] GPU 의 VRAM 이 모자라 CPU 로 다시 띄웁니다");
                    mode.cpu = true;
                    self.lock().cpu_only = Some(spec.model.clone());
                }
                // No flash attention for this model or device, so no quantized V cache: once more
                // with the 16-bit cache, and that for this file from then on.
                Err(_) if !mode.f16_kv && spec.engine == EngineKind::Llama && self.said(&NO_QUANTIZED_KV) => {
                    eprintln!("[localmodel] 이 모델은 KV 캐시를 8비트로 줄일 수 없어 16비트로 다시 띄웁니다");
                    mode.f16_kv = true;
                    self.lock().f16_kv = Some(spec.model.clone());
                }
                Err(why) => break why,
            }
        };
        let message = self.with_tail(&why);
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return stopped();
        }
        inner.state = State::Failed(message.clone());
        drop(inner);
        // The activity log is stderr's: a failed start shows there with what the server said.
        eprintln!("[localmodel] {} 모델 서버를 띄우지 못했습니다: {message}", spec.alias);
        Err(message)
    }

    /// Whether the last launch's output has one of `words` (`OUT_OF_DEVICE_MEMORY`: a GPU had no
    /// room for the model or its cache).
    fn said(&self, words: &[&str]) -> bool {
        let tail = self.tail.lock().unwrap_or_else(|e| e.into_inner());
        tail.iter().any(|l| words.iter().any(|w| l.contains(w)))
    }

    /// Spawns the child and waits for it to be healthy. `Ok(None)` when a stop came meanwhile.
    async fn start(self: &Arc<Self>, spec: &Spec, epoch: u64, mode: Mode) -> Result<Option<Endpoint>, String> {
        crate::storage::create_private_dir(&spec.run_dir).map_err(|e| format!("실행 폴더를 만들지 못했습니다: {e}"))?;
        let addr = place(spec)?;
        let Some((serial, mut exited)) = self.spawn(spec, &addr, epoch, mode)? else {
            addr.remove();
            return Ok(None);
        };
        let mut health = wait_healthy(&addr, health_path(spec.engine), &mut exited, self.health_timeout).await;
        // macOS, a port: it is the child's before anything is sent there.
        if let (Ok(()), Addr::Tcp(port)) = (&health, &addr) {
            let pid = self.lock().run.as_ref().filter(|r| r.serial == serial).map(|r| r.pid);
            if cfg!(target_os = "macos") && pid.is_some_and(|pid| pid != 0) && listens(pid.unwrap_or(0), *port).await {
                if let Some(run) = self.lock().run.as_mut().filter(|r| r.serial == serial) {
                    run.held = true;
                }
            }
        }
        // Before the key is sent: the port is the child's.
        let ours = self.lock().run.as_ref().filter(|r| r.serial == serial).is_some_and(is_ours);
        if health.is_ok() && !ours {
            health = Err(Health::Taken);
        }
        // The MLX engine loads its model only when asked: asked now, so one that cannot load fails here.
        if let (Ok(()), Some(served)) = (&health, &spec.served) {
            if let Err(why) = load(&addr, served, &mut exited).await {
                health = Err(Health::Load(why));
            }
        }
        if health.is_err() {
            self.kill_current().await;
        }
        let key = self.lock().run.as_ref().filter(|r| r.serial == serial).map(|r| r.key.clone());
        let tools = match (&health, key) {
            (Ok(()), Some(key)) => match (&spec.served, key) {
                (Some(served), _) => shows_tools(&addr, served).await,
                (None, Some(key)) => takes_tools(&addr, &key).await,
                (None, None) => false,
            },
            _ => false,
        };
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return Ok(None);
        }
        match health {
            Ok(()) => match inner.run.as_mut().filter(|r| r.serial == serial && !*r.exited.borrow()) {
                Some(run) => {
                    run.tools = tools;
                    let up = endpoint(run);
                    inner.state = State::Running;
                    Ok(Some(up))
                }
                None => Err("서버가 시작하자마자 종료되었습니다".to_string()),
            },
            Err(Health::Exited) => Err("서버가 시작 중에 종료되었습니다".to_string()),
            Err(Health::Timeout) => Err("서버가 제한 시간 안에 시작하지 못했습니다".to_string()),
            Err(Health::Taken) => Err("다른 프로그램이 내장 모델 서버의 포트를 쓰고 있어 서버를 쓰지 않습니다".to_string()),
            Err(Health::Load(why)) => Err(format!("모델을 올리지 못했습니다: {why}")),
        }
    }

    /// Spawns the child and watches it. Its launch number and what turns `true` when it is gone;
    /// `None` when a stop came before it could be registered (it is killed at once).
    fn spawn(self: &Arc<Self>, spec: &Spec, addr: &Addr, epoch: u64, mode: Mode) -> Result<Option<(u64, watch::Receiver<bool>)>, String> {
        // The MLX engine takes no key: it gets none, and none is sent.
        let key = (spec.engine == EngineKind::Llama).then(|| random_hex(32));
        let mut command = command(spec, addr, key.as_deref().unwrap_or_default())?;
        if spec.engine == EngineKind::Llama {
            if mode.cpu {
                command.args(["--device", "none"]);
            }
            if !mode.f16_kv {
                command.args(QUANTIZED_KV);
            }
            for lora in &spec.loras {
                #[cfg(windows)]
                command.arg("--lora").arg(win::plain(lora));
                #[cfg(not(windows))]
                command.arg("--lora").arg(lora);
            }
            if !spec.loras.is_empty() {
                command.arg("--lora-init-without-apply");
            }
            // Without it the server runs as before: the cache only spares time.
            match ready_prompt_cache(spec, mode) {
                Ok(cache) => {
                    command.arg("--cache-disk").arg(cache).arg("--cache-disk-max-size").arg(PROMPT_CACHE_MAX_MIB.to_string());
                }
                Err(e) => eprintln!("[localmodel] 디스크 프롬프트 캐시 없이 띄웁니다: {e}"),
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Should the task watching it be dropped with its runtime (its owner ending abnormally),
            // the child goes too.
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|e| format!("서버를 실행하지 못했습니다: {e}"))?;
        let pid = child.id().unwrap_or(0);
        // In its job before it has loaded anything; one that cannot be put there does not run.
        #[cfg(windows)]
        let job = {
            let job = win::Job::new().and_then(|job| match child.raw_handle() {
                Some(handle) => job.assign(handle).map(|()| job),
                None => Err("서버가 시작하자마자 종료되었습니다".to_string()),
            });
            match job {
                Ok(job) => Arc::new(job),
                Err(e) => {
                    let _ = child.start_kill();
                    return Err(e);
                }
            }
        };
        #[cfg(not(windows))]
        let job: Holder = ();
        let mut readers = Vec::new();
        for out in [child.stdout.take().map(|o| Box::new(o) as Box<dyn AsyncRead + Send + Unpin>), child.stderr.take().map(|e| Box::new(e) as _)]
            .into_iter()
            .flatten()
        {
            let tail = Arc::clone(&self.tail);
            readers.push(tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
                    if tail.len() == TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            }));
        }
        let (exited_tx, exited) = watch::channel(false);
        let serial = {
            let mut inner = self.lock();
            // A stop that came before this point would not have found it to kill.
            let current = inner.epoch == epoch;
            inner.serial += 1;
            if current {
                inner.run = Some(Run {
                    serial: inner.serial,
                    pid,
                    addr: addr.clone(),
                    job,
                    key,
                    alias: spec.alias.clone(),
                    served: spec.served.clone(),
                    held: false,
                    model: spec.model.clone(),
                    ctx_size: spec.ctx_size,
                    loras: spec.loras.clone(),
                    tools: false,
                    exited: exited.clone(),
                    killed: false,
                });
                write_pidfile(&spec.pidfile, pid);
            } else {
                end(pid, &job);
            }
            current.then_some(inner.serial)
        };
        let (this, pidfile) = (Arc::clone(self), spec.pidfile.clone());
        tokio::spawn(async move {
            let _ = child.wait().await;
            // Its last lines into the tail before anyone reads it — but no more than a second when
            // something it started holds the pipe.
            for reader in readers {
                let _ = tokio::time::timeout(Duration::from_secs(1), reader).await;
            }
            if let Some(serial) = serial {
                let _ = std::fs::remove_file(&pidfile);
                this.on_exit(serial);
            }
            let _ = exited_tx.send(true);
        });
        Ok(serial.map(|serial| (serial, exited)))
    }
}

/// `spec`'s disk prompt cache, ready for a launch in `mode`: emptied first when it was written for
/// another model file, context or KV type, whose saved states would not fit this one.
fn ready_prompt_cache(spec: &Spec, mode: Mode) -> std::io::Result<PathBuf> {
    let dir = spec.run_dir.join(PROMPT_CACHE);
    let file = std::fs::metadata(&spec.model)?;
    let modified = file.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let kv = if mode.f16_kv { "f16" } else { "q8_0" };
    let mut stamp = format!("{}\n{}\n{modified}\n{}\n{kv}\n", spec.model.display(), file.len(), spec.ctx_size);
    // A request names an adapter by its place: states cached under another set of adapters are
    // not used.
    for lora in &spec.loras {
        let md = std::fs::metadata(lora)?;
        let modified = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        stamp.push_str(&format!("lora {} {} {modified}\n", lora.display(), md.len()));
    }
    let at = spec.run_dir.join(PROMPT_CACHE_STAMP);
    if dir.is_dir() && std::fs::read_to_string(&at).is_ok_and(|s| s == stamp) {
        return Ok(dir);
    }
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    crate::storage::create_private_dir(&dir)?;
    std::fs::write(&at, stamp)?;
    Ok(dir)
}

/// The engine's command line under `sandbox-exec`, listening on its socket.
#[cfg(unix)]
fn command(spec: &Spec, addr: &Addr, key: &str) -> Result<Command, String> {
    if spec.engine == EngineKind::Mlx {
        return mlx_command(spec, addr);
    }
    let socket = addr.socket().ok_or("내장 모델 서버는 소켓에서만 띄웁니다")?;
    // `sandbox-exec` would start and then fail to find it: said here, before anything runs. The
    // profile's paths are the real ones: the sandbox matches resolved paths.
    let canonical = |p: &Path| p.canonicalize().map_err(|e| format!("서버를 실행하지 못했습니다: {}: {e}", p.display()));
    let engine = canonical(&spec.program)?;
    if !std::fs::metadata(&engine).is_ok_and(|md| md.is_file()) {
        return Err(format!("서버를 실행하지 못했습니다: {} 가 파일이 아닙니다", spec.program.display()));
    }
    let run_dir = canonical(&spec.run_dir)?;
    let sockets = canonical(socket.parent().unwrap_or(&spec.run_dir))?;
    let home = canonical(&spec.home)?;
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-D")
        .arg(param("RUN", &run_dir))
        .arg("-D")
        .arg(param("SOCKETS", &sockets))
        .arg("-D")
        .arg(param("ENGINE", &engine))
        .arg("-D")
        .arg(param("HOME", &home))
        .args(["-p", SANDBOX_PROFILE])
        .arg(&engine)
        .arg("--model")
        .arg(&spec.model)
        .arg("--host")
        .arg(socket)
        .args(["--alias", &spec.alias, "--jinja", "--ctx-size", &spec.ctx_size.to_string(), "--parallel", "1", "--no-ui"])
        .current_dir(&spec.dir)
        .env_clear()
        .envs(INHERITED_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .env("TMPDIR", &run_dir)
        .env("MTL_SHADER_CACHE_READ_ONLY", "1")
        .env("LLAMA_API_KEY", key);
    command.process_group(0);
    Ok(command)
}

/// `ollama serve` under `sandbox-exec` with [`MLX_PROFILE`], on its loopback port, reading the
/// user's Ollama store and writing only its run folder (its `HOME` and `TMPDIR`).
#[cfg(unix)]
fn mlx_command(spec: &Spec, addr: &Addr) -> Result<Command, String> {
    let Addr::Tcp(port) = addr else {
        return Err("MLX 엔진은 루프백 포트에서만 띄웁니다".to_string());
    };
    let canonical = |p: &Path| p.canonicalize().map_err(|e| format!("서버를 실행하지 못했습니다: {}: {e}", p.display()));
    let engine = canonical(&spec.program)?;
    if !std::fs::metadata(&engine).is_ok_and(|md| md.is_file()) {
        return Err(format!("서버를 실행하지 못했습니다: {} 가 파일이 아닙니다", spec.program.display()));
    }
    let engine_dir = canonical(&spec.dir)?;
    if !engine.starts_with(&engine_dir) {
        return Err("서버를 실행하지 못했습니다: 엔진이 엔진 폴더 밖에 있습니다".to_string());
    }
    let store = canonical(spec.store.as_deref().ok_or("MLX 모델의 Ollama 저장소를 모릅니다")?)?;
    let run_dir = canonical(&spec.run_dir)?;
    let home = canonical(&spec.home)?;
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-D")
        .arg(param("RUN", &run_dir))
        .arg("-D")
        .arg(param("ENGINEDIR", &engine_dir))
        .arg("-D")
        .arg(param("HOME", &home))
        .args(["-p", MLX_PROFILE])
        .arg(&engine)
        .arg("serve")
        .current_dir(&engine_dir)
        .env_clear()
        .envs(INHERITED_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .env("HOME", &run_dir)
        .env("TMPDIR", &run_dir)
        .env("MTL_SHADER_CACHE_READ_ONLY", "1")
        .env("OLLAMA_HOST", format!("127.0.0.1:{port}"))
        .env("OLLAMA_MODELS", &store)
        .env("OLLAMA_NOPRUNE", "1")
        .env("OLLAMA_NO_CLOUD", "1")
        .env("OLLAMA_KEEP_ALIVE", "-1")
        .env("OLLAMA_MAX_LOADED_MODELS", "1")
        .env("OLLAMA_NUM_PARALLEL", "1")
        .env("OLLAMA_CONTEXT_LENGTH", spec.ctx_size.to_string());
    command.process_group(0);
    Ok(command)
}

/// The engine itself on `127.0.0.1` at its port, in no console window; `spawn` puts it in its job.
/// Paths go without the `\\?\` prefix `canonicalize` gives them.
#[cfg(windows)]
fn command(spec: &Spec, addr: &Addr, key: &str) -> Result<Command, String> {
    let Addr::Tcp(port) = addr else {
        return Err("Windows 에서 내장 모델 서버는 루프백 포트에서만 띄웁니다".to_string());
    };
    let engine = spec.program.canonicalize().map_err(|e| format!("서버를 실행하지 못했습니다: {}: {e}", spec.program.display()))?;
    if !std::fs::metadata(&engine).is_ok_and(|md| md.is_file()) {
        return Err(format!("서버를 실행하지 못했습니다: {} 가 파일이 아닙니다", spec.program.display()));
    }
    let run_dir = win::plain(&spec.run_dir.canonicalize().map_err(|e| format!("서버를 실행하지 못했습니다: {}: {e}", spec.run_dir.display()))?);
    let mut command = Command::new(win::plain(&engine));
    command
        .arg("--model")
        .arg(win::plain(&spec.model))
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--alias", &spec.alias, "--jinja", "--ctx-size", &spec.ctx_size.to_string(), "--parallel", "1", "--no-ui"])
        .current_dir(win::plain(&spec.dir))
        .env_clear()
        .envs(INHERITED_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .env("TMP", &run_dir)
        .env("TEMP", &run_dir)
        .env("LLAMA_API_KEY", key)
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

impl Supervisor {
    fn on_exit(&self, serial: u64) {
        let mut inner = self.lock();
        let Some(run) = inner.run.take_if(|r| r.serial == serial) else {
            return;
        };
        run.addr.remove();
        match inner.state {
            // Ended by the app: a stop, or a launch replacing it.
            State::Running if run.killed => inner.state = State::Stopped,
            State::Running => {
                let again = inner.last_crash.is_some_and(|at| at.elapsed() < CRASH_WINDOW);
                inner.last_crash = Some(Instant::now());
                drop(inner);
                let next = if again {
                    let message = self.with_tail("서버가 1 분 안에 두 번 예기치 않게 종료되었습니다");
                    eprintln!("[localmodel] 모델 서버가 멈췄습니다: {message}");
                    State::Failed(message)
                } else {
                    eprintln!("[localmodel] 모델 서버가 예기치 않게 종료되어 다음 요청에서 다시 띄웁니다");
                    State::Crashed
                };
                self.lock().state = next;
            }
            // While starting, the launch (always running in its own task) says what it came to.
            _ => {}
        }
    }

    /// Ends the running child's group, if there is one, and waits for it to be gone: asked first and
    /// given [`GRACE`] to save its prompt cache (not on Windows), then killed.
    async fn kill_current(&self) {
        // Signalled under the lock: neither a signal nor a job's end waits.
        let Some((serial, mut exited)) = self.lock().run.as_mut().map(|r| {
            r.killed = true;
            ask_to_end(r.pid);
            (r.serial, r.exited.clone())
        }) else {
            return;
        };
        if cfg!(not(windows)) && matches!(tokio::time::timeout(GRACE, exited.wait_for(|gone| *gone)).await, Ok(Ok(_))) {
            return;
        }
        // Still the same launch: the exit has not been seen, so its pid is not yet another's.
        if let Some(run) = self.lock().run.as_ref().filter(|r| r.serial == serial) {
            end(run.pid, &run.job);
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), exited.wait_for(|gone| *gone)).await;
    }

    /// Stops it, and a launch under way. The user's act too: `Failed` and the last crash are forgotten.
    pub async fn stop(&self) {
        {
            let mut inner = self.lock();
            inner.epoch += 1;
            inner.last_crash = None;
        }
        self.kill_current().await;
        self.lock().state = State::Stopped;
    }

    /// Stops it and starts nothing until the answer is dropped: for the module while it swaps or
    /// removes the model, so no turn starts the server on what is being taken away.
    pub async fn block(self: &Arc<Self>) -> Block {
        self.lock().blocked += 1;
        let block = Block(Arc::clone(self));
        self.stop().await;
        block
    }
}

enum Health {
    Exited,
    Timeout,
    /// Healthy, but its port is not the child's alone.
    Taken,
    /// Up, but its model did not load: what it said.
    Load(String),
}

/// What answers 200 once the engine's server is up.
fn health_path(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Llama => "/health",
        EngineKind::Mlx => "/api/version",
    }
}

/// Until `path` answers 200 at `addr` (503 while loading) — or at once, if the child exits.
async fn wait_healthy(addr: &Addr, path: &str, exited: &mut watch::Receiver<bool>, limit: Duration) -> Result<(), Health> {
    let client = addr.client(Duration::from_secs(2)).map_err(|_| Health::Exited)?;
    let url = addr.url(path);
    let poll = async {
        loop {
            if *exited.borrow() {
                return Err(Health::Exited);
            }
            if client.get(&url).send().await.is_ok_and(|r| r.status() == reqwest::StatusCode::OK) {
                return Ok(());
            }
            tokio::select! {
                _ = exited.changed() => {}
                () = tokio::time::sleep(HEALTH_EVERY) => {}
            }
        }
    };
    tokio::time::timeout(limit, poll).await.unwrap_or(Err(Health::Timeout))
}

/// `NAME=value` for `sandbox-exec -D`.
#[cfg(unix)]
fn param(name: &str, path: &Path) -> std::ffi::OsString {
    let mut out = std::ffi::OsString::from(format!("{name}="));
    out.push(path);
    out
}

/// What `/props` says of the chat template: tools only when it takes both tool definitions and
/// tool calls. Anything else — no answer in 2 s, more than 4 MiB, no such field — is no tools.
async fn takes_tools(addr: &Addr, key: &str) -> bool {
    let Ok(client) = addr.client(PROPS_TIMEOUT) else {
        return false;
    };
    let Ok(mut response) = client.get(addr.url("/props")).bearer_auth(key).send().await else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len() + chunk.len() > MAX_PROPS {
            return false;
        }
        body.extend_from_slice(&chunk);
    }
    let Ok(props) = serde_json::from_slice::<serde_json::Value>(&body) else { return false };
    let caps = &props["chat_template_caps"];
    caps["supports_tools"] == true && caps["supports_tool_calls"] == true
}

/// The MLX engine's model loaded (`/api/generate`, no prompt, kept loaded): `Ok` once it says so,
/// or what it said instead — at once, if the child exits.
async fn load(addr: &Addr, served: &str, exited: &mut watch::Receiver<bool>) -> Result<(), String> {
    let client = addr.client(LOAD_TIMEOUT).map_err(|e| e.to_string())?;
    let body = serde_json::json!({ "model": served, "keep_alive": -1, "stream": false });
    let asked = async {
        let response = client.post(addr.url("/api/generate")).json(&body).send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if status.is_success() {
            return Ok(());
        }
        let said = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v["error"].as_str().map(str::to_string));
        Err(said.unwrap_or_else(|| format!("HTTP {status}")).chars().take(TAIL_LINE_CHARS).collect())
    };
    tokio::select! {
        done = asked => done,
        _ = exited.wait_for(|gone| *gone) => Err("서버가 모델을 올리다 종료되었습니다".to_string()),
    }
}

/// Whether the MLX engine's `/api/show` lists `tools` among the model's capabilities. Anything else
/// — no answer in 2 s, more than 4 MiB, no such field — is no tools.
async fn shows_tools(addr: &Addr, served: &str) -> bool {
    let Ok(client) = addr.client(PROPS_TIMEOUT) else { return false };
    let Ok(mut response) = client.post(addr.url("/api/show")).json(&serde_json::json!({ "model": served })).send().await else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len() + chunk.len() > MAX_PROPS {
            return false;
        }
        body.extend_from_slice(&chunk);
    }
    let Ok(show) = serde_json::from_slice::<serde_json::Value>(&body) else { return false };
    show["capabilities"].as_array().is_some_and(|caps| caps.iter().any(|c| c == "tools"))
}

fn write_pidfile(path: &Path, pid: u32) {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    if let Err(e) = options.open(path).and_then(|mut f| writeln!(f, "{pid}")) {
        eprintln!("[localmodel] pid 파일을 쓰지 못했습니다: {e}");
    }
}

/// A server left by an app that died: when the pid file's process is running `program`, its group
/// is ended. The pid file goes either way.
pub fn cleanup_orphan(pidfile: &Path, program: &Path) {
    let Ok(text) = std::fs::read_to_string(pidfile) else {
        return;
    };
    let _ = std::fs::remove_file(pidfile);
    let Ok(pid) = text.trim().parse::<u32>() else {
        return;
    };
    let ours = |path: PathBuf| path.canonicalize().ok().zip(program.canonicalize().ok()).is_some_and(|(a, b)| a == b);
    if pid > 1 && executable_of(pid).is_some_and(ours) {
        eprintln!("[localmodel] 지난 실행에서 남은 서버(pid {pid})를 끝냅니다");
        kill_process_group(pid);
    }
}

/// The file `pid` is running.
#[cfg(target_os = "macos")]
fn executable_of(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for its whole length, and the kernel writes within it.
    let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..n as usize])))
}

#[cfg(windows)]
fn executable_of(pid: u32) -> Option<PathBuf> {
    win::executable_of(pid)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn executable_of(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(all(test, target_os = "macos"))]
pub(super) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for `llama-server`, in C — a binary, as the engine is, since the sandbox lets
    /// exactly the engine's file be executed and nothing else (no script interpreter). It refuses
    /// to run if the key is on its command line, if anything but the inherited environment, the key
    /// and Metal's read-only switch reached it, or if it is asked for a TCP port; writes what it got
    /// to `seen` in its socket's folder (where it may write); then listens on the Unix socket
    /// `--host` names and answers `/health` (503 once, then 200), and with the key `/props` (tools,
    /// unless `no-tools` is beside it), `/v1/models` and one streamed `/v1/chat/completions`. Like
    /// the real one it leaves its socket file behind. A file beside it changes its behaviour:
    /// `die-after-health` exits just after the first 200, `no-flash-attn` exits as the engine does
    /// when asked for a quantized V cache it cannot have, `ignore-term` ignores SIGTERM (else it
    /// writes `term-result` and exits), `slow-start` waits 1.5 s before it
    /// listens, `never-healthy` answers 503 for ever. Others try what the sandbox forbids and write
    /// how it went to the socket's folder: `try-tcp` (holding a port) connects to that port on
    /// 127.0.0.1 (`tcp-result`), `try-dns` looks up a name (`dns-result`), `try-prefs` writes a
    /// preference (`prefs-result`), `try-read` (holding a path) reads that file and the one
    /// `may-read` names (`read-result`, `may-read-result`), `try-write` writes a file beside itself (`write-result`),
    /// `try-spawn` forks a `/bin/sh` (`spawn-result`), `try-exec` turns into `/bin/sh`
    /// (`exec-result`). Given `--cache-disk`, it writes a file there (`cache-result`).
    const FAKE_C: &str = r#"
#include <CoreFoundation/CoreFoundation.h>
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <signal.h>
#include <unistd.h>
extern char **environ;
static char out[1024];
static int exists(const char *p) { struct stat st; return stat(p, &st) == 0; }
static void result(const char *name, const char *text) {
  char p[1200]; snprintf(p, sizeof p, "%s/%s", out, name);
  FILE *f = fopen(p, "w"); if (f) { fputs(text, f); fclose(f); }
}
static void on_term(int s) { (void)s; result("term-result", "asked"); _exit(0); }
static void failed(const char *name) { char m[300]; snprintf(m, sizeof m, "blocked: %s", strerror(errno)); result(name, m); }
static const char *arg(int argc, char **argv, const char *name) {
  for (int i = 1; i < argc - 1; i++) if (!strcmp(argv[i], name)) return argv[i + 1];
  return NULL;
}
static int has(int argc, char **argv, const char *name) {
  for (int i = 1; i < argc; i++) if (!strcmp(argv[i], name)) return 1;
  return 0;
}
static void reply(int c, int status, const char *body) {
  dprintf(c, "HTTP/1.1 %d X\r\nContent-Type: application/json\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n%s", status, strlen(body), body);
}
int main(int argc, char **argv) {
  const char *host = arg(argc, argv, "--host"), *key = getenv("LLAMA_API_KEY");
  if (!host) return 6;
  size_t hl = strlen(host);
  if (hl < 8 || host[0] != '/' || strcmp(host + hl - 7, "/l.sock")) return 6;
  snprintf(out, sizeof out, "%.*s", (int)(hl - 7), host);
  char p[1200]; snprintf(p, sizeof p, "%s/seen", out);
  FILE *seen = fopen(p, "w"); if (!seen) return 2;
  fprintf(seen, "ARGV");
  for (int i = 1; i < argc; i++) fprintf(seen, " %s", argv[i]);
  fprintf(seen, "\n");
  for (char **e = environ; *e; e++) { const char *eq = strchr(*e, '='); fprintf(seen, "ENV %.*s\n", (int)(eq ? eq - *e : (long)strlen(*e)), *e); }
  fclose(seen);
  signal(SIGTERM, exists("ignore-term") ? SIG_IGN : on_term);
  if (!key || strlen(key) != 64) return 3;
  for (int i = 1; i < argc; i++) if (strstr(argv[i], key)) return 3;
  const char *ok[] = {"PATH", "HOME", "TMPDIR", "LANG", "USER", "LOGNAME", "SystemRoot", "TEMP", "USERPROFILE", "LLAMA_API_KEY", "MTL_SHADER_CACHE_READ_ONLY",
    /* set in this very process by CoreFoundation as it loads, not passed in */ "__CF_USER_TEXT_ENCODING", 0};
  for (char **e = environ; *e; e++) {
    int good = 0;
    for (int j = 0; ok[j]; j++) { size_t n = strlen(ok[j]); if (!strncmp(*e, ok[j], n) && (*e)[n] == '=') good = 1; }
    if (!good) return 4;
  }
  if (has(argc, argv, "--port")) return 5;
  const char *cv = arg(argc, argv, "--cache-type-v");
  if (exists("no-flash-attn") && cv && strcmp(cv, "f16")) {
    fprintf(stderr, "llama_init_from_model: quantized V cache requires flash_attn to be enabled\n");
    return 8;
  }
  const char *cd = arg(argc, argv, "--cache-disk");
  if (cd) { char q[1200]; snprintf(q, sizeof q, "%s/probe", cd); FILE *f = fopen(q, "w"); if (f) { fclose(f); result("cache-result", "written"); } else failed("cache-result"); }
  const char *need[] = {"--model", "--host", "--alias", "--jinja", "--ctx-size", "--parallel", "--no-ui", 0};
  for (int j = 0; need[j]; j++) if (!has(argc, argv, need[j])) return 6;
  if (exists("slow-start")) usleep(1500000);
  if (exists("try-tcp")) {
    int port = 0; FILE *f = fopen("try-tcp", "r"); if (f) { if (fscanf(f, "%d", &port) != 1) port = 0; fclose(f); }
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a; memset(&a, 0, sizeof a); a.sin_family = AF_INET; a.sin_port = htons(port); a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (fd >= 0 && connect(fd, (struct sockaddr *)&a, sizeof a) == 0) result("tcp-result", "connected"); else failed("tcp-result");
  }
  if (exists("try-dns")) {
    struct addrinfo *ai = NULL; int rc = getaddrinfo("example.com", "443", NULL, &ai);
    if (rc == 0) result("dns-result", "resolved"); else { char m[300]; snprintf(m, sizeof m, "blocked: %s", gai_strerror(rc)); result("dns-result", m); }
  }
  if (exists("try-prefs")) {
    CFStringRef app = CFSTR("com.example.ari-sandbox-probe");
    CFPreferencesSetAppValue(CFSTR("escaped"), kCFBooleanTrue, app);
    result("prefs-result", CFPreferencesAppSynchronize(app) ? "written" : "blocked");
  }
  if (exists("try-read")) {
    char target[1100] = {0}; FILE *f = fopen("try-read", "r"); if (f) { if (!fgets(target, sizeof target, f)) target[0] = 0; fclose(f); }
    FILE *r = fopen(target, "r"); if (r) { fclose(r); result("read-result", "read"); } else failed("read-result");
    char allowed[1100] = {0}; f = fopen("may-read", "r"); if (f) { if (!fgets(allowed, sizeof allowed, f)) allowed[0] = 0; fclose(f); }
    r = fopen(allowed, "r"); if (r) { fclose(r); result("may-read-result", "read"); } else failed("may-read-result");
  }
  if (exists("try-write")) { FILE *f = fopen("escaped", "w"); if (f) { fclose(f); result("write-result", "written"); } else failed("write-result"); }
  if (exists("try-spawn")) {
    pid_t c = fork();
    if (c < 0) failed("spawn-result");
    else if (c == 0) { execl("/bin/sh", "sh", "-c", "exit 0", (char *)0); _exit(9); }
    else { int st = 0; char m[64]; waitpid(c, &st, 0); snprintf(m, sizeof m, "spawned: %d", st); result("spawn-result", m); }
  }
  if (exists("try-exec")) {
    char cmd[1300]; snprintf(cmd, sizeof cmd, "echo escaped > '%s/exec-result'", out);
    execl("/bin/sh", "sh", "-c", cmd, (char *)0);
    failed("exec-result");
  }
  int srv = socket(AF_UNIX, SOCK_STREAM, 0);
  struct sockaddr_un u; memset(&u, 0, sizeof u); u.sun_family = AF_UNIX; snprintf(u.sun_path, sizeof u.sun_path, "%s", host);
  if (srv < 0 || bind(srv, (struct sockaddr *)&u, sizeof u) || listen(srv, 5)) return 7;
  fprintf(stderr, "fake llama-server listening on unix://%s\n", host);
  const char *alias = arg(argc, argv, "--alias");
  char auth[128]; snprintf(auth, sizeof auth, "Bearer %s\r\n", key);
  int healthy = 0;
  for (;;) {
    int c = accept(srv, 0, 0);
    if (c < 0) continue;
    static char buf[65536]; int n = 0, r; char *end = NULL;
    while (n < (int)sizeof buf - 1 && (r = read(c, buf + n, sizeof buf - 1 - n)) > 0) { n += r; buf[n] = 0; if ((end = strstr(buf, "\r\n\r\n"))) break; }
    buf[n] = 0;
    char *cl = strcasestr(buf, "content-length:");
    if (cl && end) { int left = atoi(cl + 15) - (int)(buf + n - (end + 4)); char tmp[4096]; while (left > 0 && (r = read(c, tmp, sizeof tmp)) > 0) left -= r; }
    char path[256] = {0}; sscanf(buf, "%*s %255s", path);
    char *line = strcasestr(buf, "\r\nauthorization: ");
    int authed = line && !strncmp(line + 17, auth, strlen(auth));
    if (!strcmp(path, "/health")) {
      if (healthy++ == 0 || exists("never-healthy")) reply(c, 503, "{\"error\":\"loading\"}");
      else { reply(c, 200, "{\"status\":\"ok\"}"); close(c); if (exists("die-after-health")) { usleep(300000); return 0; } continue; }
    } else if (!authed) reply(c, 401, "{\"error\":\"Invalid API Key\"}");
    else if (!strcmp(path, "/props")) {
      const char *t = exists("no-tools") ? "false" : "true"; char body[200];
      snprintf(body, sizeof body, "{\"chat_template_caps\":{\"supports_tools\":%s,\"supports_tool_calls\":%s}}", t, t); reply(c, 200, body);
    } else if (!strcmp(path, "/v1/models")) {
      char body[400]; snprintf(body, sizeof body, "{\"object\":\"list\",\"data\":[{\"id\":\"%s\",\"object\":\"model\"}]}", alias ? alias : ""); reply(c, 200, body);
    } else if (!strcmp(path, "/v1/chat/completions")) {
      dprintf(c, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
      dprintf(c, "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\xeb\x84\xa4.\"}}]}\n\n");
      dprintf(c, "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
      dprintf(c, "data: [DONE]\n\n");
    } else reply(c, 404, "{}");
    close(c);
  }
}
"#;

    /// `source` (C) built once per test run, by `cc` as every Rust build on macOS has.
    pub(crate) fn compiled(source: &'static str) -> PathBuf {
        static BUILT: Mutex<Vec<(&'static str, PathBuf)>> = Mutex::new(Vec::new());
        let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, path)) = built.iter().find(|(s, _)| std::ptr::eq(*s, source)) {
            return path.clone();
        }
        let dir = tempfile::tempdir().unwrap().keep();
        let program = dir.join("bin");
        let mut cc = std::process::Command::new("cc").args(["-x", "c", "-O1", "-w", "-framework", "CoreFoundation", "-", "-o"]).arg(&program).stdin(Stdio::piped()).spawn().expect("cc");
        std::io::Write::write_all(cc.stdin.as_mut().unwrap(), source.as_bytes()).unwrap();
        drop(cc.stdin.take());
        assert!(cc.wait().unwrap().success(), "the C fake builds");
        built.push((source, program.clone()));
        program
    }

    /// The fake engine's bytes.
    pub(crate) fn fake_bytes() -> Vec<u8> {
        std::fs::read(compiled(FAKE_C)).unwrap()
    }

    /// An engine folder holding the fake, and a spec to run it with its socket in `run/` below it.
    pub(crate) fn fake_engine(dir: &Path) -> Spec {
        let program = dir.join("llama-server");
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(&program, fake_bytes()).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Spec {
            engine: EngineKind::Llama,
            program,
            dir: dir.to_path_buf(),
            model: dir.join("m.gguf"),
            alias: "gemma-4-e2b".into(),
            ctx_size: 8192,
            pidfile: dir.join("server.pid"),
            run_dir: dir.join("run"),
            home: dir.join("home"),
            store: None,
            served: None,
            loras: Vec::new(),
        }
    }

    fn mark(spec: &Spec, name: &str) {
        std::fs::write(spec.dir.join(name), "").unwrap();
    }

    async fn state_becomes(sup: &Supervisor, want: impl Fn(&State) -> bool) -> State {
        for _ in 0..100 {
            let now = sup.state();
            if want(&now) {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("still {:?}", sup.state());
    }

    /// Whether `pid` is still a process.
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn gone(pid: i32) -> bool {
        for _ in 0..60 {
            if !alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    pub(crate) fn pid_of(sup: &Supervisor) -> Option<u32> {
        sup.lock().run.as_ref().map(|r| r.pid)
    }

    /// Whether `pid` runs under a sandbox profile (libsystem_sandbox's `sandbox_check` with no
    /// operation), its TCP sockets as `lsof` lists them, and the binary it runs.
    pub(crate) fn confinement(pid: u32) -> (bool, String, Option<PathBuf>) {
        extern "C" {
            fn sandbox_check(pid: libc::pid_t, operation: *const libc::c_char, kind: libc::c_int, ...) -> libc::c_int;
        }
        // SAFETY: no operation and filter type 0 (none) take no further argument.
        let sandboxed = unsafe { sandbox_check(pid as libc::pid_t, std::ptr::null(), 0) } != 0;
        let tcp = std::process::Command::new("/usr/sbin/lsof").args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP"]).output().unwrap();
        (sandboxed, String::from_utf8_lossy(&tcp.stdout).trim().to_string(), executable_of(pid))
    }

    #[test]
    fn the_socket_goes_in_the_modules_folder_when_it_fits_and_in_a_private_temp_folder_otherwise() {
        let temp = Path::new("/var/folders/ab/T");
        let (here, made) = socket_place(Path::new("/Users/someone/Library/Application Support/x/localmodel"), temp, "0011").unwrap();
        assert_eq!((here.as_path(), made), (Path::new("/Users/someone/Library/Application Support/x/localmodel/l.sock"), None));

        let long = PathBuf::from(format!("/Users/someone/{}", "a".repeat(90)));
        let (there, made) = socket_place(&long, temp, "0011").unwrap();
        assert_eq!(there, Path::new("/var/folders/ab/T/ari-lm-0011/l.sock"));
        assert_eq!(made.as_deref(), Some(Path::new("/var/folders/ab/T/ari-lm-0011")));

        let long_temp = PathBuf::from(format!("/private/{}", "t".repeat(90)));
        assert!(socket_place(&long, &long_temp, "0011").unwrap_err().contains("너무 깁니다"));
        // Exactly at the limit still fits.
        let edge = PathBuf::from(format!("/{}", "e".repeat(MAX_SOCKET_PATH - "/l.sock".len() - 1)));
        assert_eq!(socket_place(&edge, temp, "0011").unwrap().1, None);
    }

    #[test]
    fn a_failure_line_names_the_home_folder_as_tilde_and_is_cut_short() {
        assert_eq!(shown_line("loading /Users/someone/x.gguf", Some("/Users/someone")), "loading ~/x.gguf");
        assert_eq!(shown_line(&"가".repeat(400), None).chars().count(), TAIL_LINE_CHARS);
        assert_eq!(shown_line("/x", Some("/")), "/x", "a home of / is no prefix worth hiding");
    }

    #[tokio::test]
    async fn it_starts_when_asked_on_its_socket_with_a_fresh_key_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let run = dir.path().join("run");
        // What a server that died left behind is no obstacle.
        std::fs::create_dir(&run).unwrap();
        std::fs::write(run.join("l.sock"), "").unwrap();
        let sup = Arc::new(Supervisor::new());
        assert_eq!(sup.state(), State::Stopped);
        assert!(!run.join("seen").exists(), "nothing runs before it is asked for");

        let first = sup.ensure(&spec).await.unwrap();
        assert_eq!(sup.state(), State::Running);
        let key = first.api_key.clone().unwrap();
        assert_eq!(key.len(), 64);
        assert_eq!(first.socket.as_deref(), Some(run.join("l.sock").as_path()));
        let again = sup.ensure(&spec).await.unwrap();
        assert_eq!((again.socket, again.api_key), (first.socket.clone(), Some(key.clone())), "one server");
        let pid: u32 = std::fs::read_to_string(&spec.pidfile).unwrap().trim().parse().unwrap();
        assert_eq!(Some(pid), pid_of(&sup));
        let seen = std::fs::read_to_string(run.join("seen")).unwrap();
        assert!(!seen.contains(&key) && !seen.contains("--port"), "{seen}");
        assert!(seen.contains("ENV MTL_SHADER_CACHE_READ_ONLY") && seen.contains("ENV TMPDIR"), "{seen}");
        assert!(seen.contains("--alias gemma-4-e2b") && seen.contains("--parallel 1") && seen.contains("--ctx-size 8192"), "{seen}");

        assert_eq!(sup.loaded(), Some(("gemma-4-e2b".to_string(), true)), "its template takes tools, as /props said");

        sup.stop().await;
        assert_eq!(sup.loaded(), None);
        assert_eq!(sup.state(), State::Stopped);
        assert!(!spec.pidfile.exists() && !run.join("l.sock").exists());
        assert!(!alive(pid as i32));

        let next = sup.ensure(&spec).await.unwrap();
        assert_ne!(next.api_key, Some(key), "every launch has its own key");
        sup.stop().await;
    }

    /// The KV cache is 8-bit and the disk prompt cache is in the run folder, where the confined child
    /// can write it. What it saved stays for the same model file and goes for another; a model
    /// whose V cache cannot be quantized starts again with the 16-bit cache, and keeps it.
    #[tokio::test]
    async fn the_kv_cache_is_8_bit_and_prompts_are_cached_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        std::fs::write(&spec.model, "gguf").unwrap();
        let run = dir.path().join("run");
        let cache = run.join(PROMPT_CACHE);
        let sup = Arc::new(Supervisor::new());

        sup.ensure(&spec).await.unwrap();
        let seen = std::fs::read_to_string(run.join("seen")).unwrap();
        assert!(seen.contains("--cache-type-k q8_0 --cache-type-v q8_0"), "{seen}");
        assert!(seen.contains(&format!("--cache-disk {} --cache-disk-max-size {PROMPT_CACHE_MAX_MIB}", cache.display())), "{seen}");
        assert_eq!(std::fs::read_to_string(run.join("cache-result")).unwrap(), "written", "the sandbox lets it write there");
        sup.stop().await;

        std::fs::write(cache.join("saved"), "").unwrap();
        sup.ensure(&spec).await.unwrap();
        sup.stop().await;
        assert!(cache.join("saved").exists(), "the same model keeps what it saved");

        std::fs::write(&spec.model, "another gguf").unwrap();
        sup.ensure(&spec).await.unwrap();
        sup.stop().await;
        assert!(!cache.join("saved").exists(), "another file under the same name starts empty");

        mark(&spec, "no-flash-attn");
        sup.ensure(&spec).await.unwrap();
        let seen = std::fs::read_to_string(run.join("seen")).unwrap();
        assert!(!seen.contains("q8_0") && seen.contains("--cache-disk"), "{seen}");
        assert_eq!(sup.lock().f16_kv.as_ref(), Some(&spec.model));
        sup.stop().await;
        sup.ensure(&spec).await.unwrap();
        assert!(!std::fs::read_to_string(run.join("seen")).unwrap().contains("q8_0"), "not tried again this run");
        sup.stop().await;
    }

    /// A stop asks the server to end first, so it can save its prompt cache; one that does not end
    /// within the grace is killed.
    #[tokio::test]
    async fn a_stop_asks_first_and_then_kills() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let run = dir.path().join("run");
        let sup = Arc::new(Supervisor::new());
        sup.ensure(&spec).await.unwrap();
        let pid = pid_of(&sup).unwrap() as i32;
        sup.stop().await;
        assert_eq!(std::fs::read_to_string(run.join("term-result")).unwrap(), "asked");
        assert!(!alive(pid));
        std::fs::remove_file(run.join("term-result")).unwrap();

        mark(&spec, "ignore-term");
        sup.ensure(&spec).await.unwrap();
        let pid = pid_of(&sup).unwrap() as i32;
        let started = Instant::now();
        sup.stop().await;
        assert!(started.elapsed() >= GRACE && !alive(pid), "killed after {:?}", started.elapsed());
        assert!(!run.join("term-result").exists());
        assert_eq!(sup.state(), State::Stopped);
    }

    /// The child cannot reach an IP address — a listener on this computer's loopback included —
    /// write outside its folders, or start another program, while its Unix socket works; a server
    /// whose template takes no tools is said to take none.
    #[tokio::test]
    async fn the_child_is_confined_and_tools_come_from_props() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        std::fs::write(dir.path().join("try-tcp"), listener.local_addr().unwrap().port().to_string()).unwrap();
        for marker in ["no-tools", "try-write", "try-spawn", "try-dns", "try-prefs"] {
            mark(&spec, marker);
        }
        // A credential under the home folder is not read; the Hugging Face cache, where found
        // models live, is.
        let home = dir.path().join("home");
        for (path, text) in [(".ssh/id_ed25519", "secret"), (".cache/huggingface/token", "hf_secret"), (".cache/huggingface/hub/m.gguf", "GGUF")] {
            std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            std::fs::write(home.join(path), text).unwrap();
        }
        std::fs::write(dir.path().join("try-read"), home.join(".ssh/id_ed25519").to_str().unwrap()).unwrap();
        std::fs::write(dir.path().join("may-read"), home.join(".cache/huggingface/hub/m.gguf").to_str().unwrap()).unwrap();
        let sup = Arc::new(Supervisor::new());
        sup.ensure(&spec).await.unwrap();
        let result = |name: &str| std::fs::read_to_string(dir.path().join("run").join(name)).unwrap();
        for name in ["tcp-result", "write-result", "spawn-result", "dns-result", "prefs-result", "read-result"] {
            assert!(result(name).starts_with("blocked"), "{name}: {}", result(name));
        }
        assert_eq!(result("may-read-result"), "read");
        sup.stop().await;
        std::fs::write(dir.path().join("try-read"), home.join(".cache/huggingface/token").to_str().unwrap()).unwrap();
        sup.ensure(&spec).await.unwrap();
        assert!(result("read-result").starts_with("blocked"), "the token: {}", result("read-result"));
        assert!(listener.accept().is_err(), "nothing connected");
        assert!(!dir.path().join("escaped").exists());
        assert_eq!(sup.loaded(), Some(("gemma-4-e2b".to_string(), false)));
        sup.stop().await;

        // Nor become another program.
        std::fs::remove_file(dir.path().join("try-spawn")).unwrap();
        mark(&spec, "try-exec");
        sup.ensure(&spec).await.unwrap();
        assert!(result("exec-result").starts_with("blocked"), "{}", result("exec-result"));
        sup.stop().await;
    }

    /// A launch a stop ended is not joined by the next `ensure`, and its end does not clear the
    /// next launch's handle.
    #[tokio::test]
    async fn a_launch_a_stop_ended_is_not_joined() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "slow-start");
        let sup = Arc::new(Supervisor::new());
        let stale = tokio::spawn({
            let (sup, spec) = (Arc::clone(&sup), spec.clone());
            async move { sup.ensure(&spec).await }
        });
        state_becomes(&sup, |s| *s == State::Starting).await;
        sup.stop().await;
        // At once, while the stale launch's task may still be winding down.
        let fresh = sup.ensure(&spec).await;
        assert!(fresh.is_ok(), "{:?}", fresh.err());
        assert!(stale.await.unwrap().is_err());
        assert_eq!(sup.state(), State::Running);
        sup.stop().await;
    }

    /// The same alias on another file or context is another server.
    #[tokio::test]
    async fn the_same_alias_on_another_file_is_started_again() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let sup = Arc::new(Supervisor::new());
        sup.ensure(&spec).await.unwrap();
        let first = pid_of(&sup).unwrap();
        let other = Spec { model: dir.path().join("other.gguf"), ..spec.clone() };
        sup.ensure(&other).await.unwrap();
        let second = pid_of(&sup).unwrap();
        assert_ne!(first, second);
        sup.ensure(&Spec { ctx_size: 16384, ..other }).await.unwrap();
        assert_ne!(pid_of(&sup).unwrap(), second);
        sup.stop().await;
    }

    #[tokio::test]
    async fn a_crash_is_restarted_once_and_a_second_within_a_minute_fails_until_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "die-after-health");
        let sup = Arc::new(Supervisor::new());
        sup.ensure(&spec).await.unwrap();
        state_becomes(&sup, |s| *s == State::Crashed).await;
        sup.ensure(&spec).await.unwrap();
        let failed = state_becomes(&sup, |s| matches!(s, State::Failed(_))).await;
        let State::Failed(message) = failed else { unreachable!() };
        assert!(message.contains("fake llama-server listening"), "the output's tail is in the message: {message}");
        assert_eq!(sup.ensure(&spec).await.err().unwrap(), message, "nothing starts until the user acts");

        std::fs::remove_file(dir.path().join("die-after-health")).unwrap();
        sup.stop().await;
        sup.ensure(&spec).await.unwrap();
        assert_eq!(sup.state(), State::Running);
        sup.stop().await;
    }

    #[tokio::test]
    async fn a_server_that_will_not_start_fails_with_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = fake_engine(dir.path());
        let failing = compiled("#include <stdio.h>\nint main(void){fputs(\"error: no model\\n\", stderr);return 1;}\n");
        std::fs::copy(failing, &spec.program).unwrap();
        let sup = Arc::new(Supervisor::new());
        let err = sup.ensure(&spec).await.err().unwrap();
        assert!(err.contains("error: no model"), "{err}");
        assert!(matches!(sup.state(), State::Failed(_)));

        spec.program = dir.path().join("missing");
        sup.stop().await;
        assert!(sup.ensure(&spec).await.err().unwrap().contains("실행하지 못했습니다"));
    }

    #[tokio::test]
    async fn a_server_that_never_gets_healthy_is_ended_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "never-healthy");
        let sup = Arc::new(Supervisor { health_timeout: Duration::from_secs(1), ..Supervisor::new() });
        let err = sup.ensure(&spec).await.err().unwrap();
        assert!(err.contains("제한 시간"), "{err}");
        assert!(matches!(sup.state(), State::Failed(_)));
        assert!(pid_of(&sup).is_none() && !spec.pidfile.exists(), "the child is gone");
    }

    /// A turn that gives up waiting (its future dropped) leaves the launch to finish: the state does
    /// not stay `Starting`, and the next caller gets the server.
    #[tokio::test]
    async fn a_dropped_ensure_leaves_the_launch_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "slow-start");
        let sup = Arc::new(Supervisor::new());
        let gave_up = tokio::time::timeout(Duration::from_millis(300), sup.ensure(&spec)).await;
        assert!(gave_up.is_err());
        assert_eq!(sup.state(), State::Starting);
        state_becomes(&sup, |s| *s == State::Running).await;
        let pid = pid_of(&sup).unwrap();
        assert_eq!(sup.ensure(&spec).await.unwrap().socket, Some(dir.path().join("run/l.sock")));
        assert_eq!(pid_of(&sup), Some(pid), "the same server, not a second one");
        sup.stop().await;
    }

    /// A stop while it is starting ends the launch, and nothing comes up afterwards.
    #[tokio::test]
    async fn a_stop_during_the_start_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "slow-start");
        let sup = Arc::new(Supervisor::new());
        let waiting = tokio::spawn({
            let (sup, spec) = (Arc::clone(&sup), spec.clone());
            async move { sup.ensure(&spec).await.err() }
        });
        state_becomes(&sup, |s| *s == State::Starting).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let pid = pid_of(&sup).unwrap() as i32;
        sup.stop().await;
        assert!(waiting.await.unwrap().is_some_and(|e| e.contains("멈췄습니다")));
        assert!(gone(pid).await);
        tokio::time::sleep(Duration::from_millis(1_800)).await;
        assert_eq!(sup.state(), State::Stopped);
        assert!(pid_of(&sup).is_none());
    }

    /// A stop that lands after the launch was decided but before the child is registered is not
    /// lost: the child is ended as soon as it is spawned.
    #[tokio::test]
    async fn a_stop_before_the_spawn_is_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let sup = Arc::new(Supervisor::new());
        let epoch = sup.lock().epoch;
        sup.stop().await;
        let launched = sup.launch(&spec, epoch).await;
        assert!(launched.err().unwrap().contains("멈췄습니다"));
        assert_eq!(sup.state(), State::Stopped);
        std::fs::create_dir(&spec.run_dir).unwrap();
        let started = sup.spawn(&spec, &Addr::Socket { path: spec.run_dir.join("l.sock"), temp_dir: None }, epoch, Mode::default()).unwrap();
        assert!(started.is_none() && pid_of(&sup).is_none(), "spawned, then killed at once");
    }

    /// While a block is held nothing starts; it ends a running server and its launch.
    #[tokio::test]
    async fn nothing_starts_while_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        let sup = Arc::new(Supervisor::new());
        sup.ensure(&spec).await.unwrap();
        let block = sup.block().await;
        assert_eq!(sup.state(), State::Stopped);
        assert!(sup.ensure(&spec).await.err().unwrap().contains("바꾸는 중"));
        drop(block);
        sup.ensure(&spec).await.unwrap();
        sup.stop().await;
    }

    /// A server left by a run that died: found by its pid file and the binary it runs, and ended;
    /// a pid that runs anything else is left alone.
    #[test]
    fn an_orphan_of_our_engine_is_ended_and_nothing_else_is() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("llama-server");
        std::fs::copy(compiled("#include <unistd.h>\nint main(void){sleep(30);return 0;}\n"), &program).unwrap();
        let pidfile = dir.path().join("server.pid");
        let spawn = |program: &Path| {
            use std::os::unix::process::CommandExt;
            std::process::Command::new(program).process_group(0).spawn().unwrap()
        };

        let mut ours = spawn(&program);
        std::fs::write(&pidfile, format!("{}\n", ours.id())).unwrap();
        cleanup_orphan(&pidfile, &program);
        assert!(!pidfile.exists());
        let status = ours.wait().unwrap();
        assert!(!status.success(), "ended by a signal");

        // As the supervisor runs it: `sandbox-exec` becomes the engine, pid and binary.
        let mut sandboxed = {
            use std::os::unix::process::CommandExt;
            let real = program.canonicalize().unwrap();
            let run = real.parent().unwrap();
            std::process::Command::new(SANDBOX_EXEC)
                .arg("-D")
                .arg(param("RUN", run))
                .arg("-D")
                .arg(param("SOCKETS", run))
                .arg("-D")
                .arg(param("ENGINE", &real))
                .arg("-D")
                .arg(param("HOME", run))
                .args(["-p", SANDBOX_PROFILE])
                .arg(&real)
                .process_group(0)
                .spawn()
                .unwrap()
        };
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&pidfile, format!("{}\n", sandboxed.id())).unwrap();
        cleanup_orphan(&pidfile, &program);
        assert!(!sandboxed.wait().unwrap().success(), "a sandboxed engine is ours too");

        let mut other = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        std::fs::write(&pidfile, format!("{}\n", other.id())).unwrap();
        cleanup_orphan(&pidfile, &program);
        std::thread::sleep(Duration::from_millis(200));
        assert!(other.try_wait().unwrap().is_none(), "not our engine");
        other.kill().unwrap();
        let _ = other.wait();
        cleanup_orphan(&pidfile, &program);
    }

    /// By hand, against the real engine and a real model:
    /// `ARI_MODULES=localmodel ARI_LOCALMODEL_GGUF=/path/to.gguf ARI_LOCALMODEL_ENGINE_DIR=/path/to/llama-b13409
    /// cargo test --features localmodel --lib localmodel::server::tests::a_real_engine_answers_a_streamed_turn_with_a_tool
    /// -- --ignored --nocapture`. `ARI_LOCALMODEL_ID` names the catalog entry (default `gemma-4-e2b`).
    #[tokio::test]
    #[ignore]
    async fn a_real_engine_answers_a_streamed_turn_with_a_tool() {
        use crate::runtime::managed_http::{self, ManagedHttp, PLACEHOLDER_BASE_URL};
        use crate::runtime::providers::{self, Message, ModelRequest, ToolChoice};
        use crate::runtime::toolhost::ToolSpec;
        use futures::future::BoxFuture;

        struct Source(Arc<Supervisor>, Spec);
        impl ManagedHttp for Source {
            fn resolve<'a>(&'a self, _model: &'a str) -> BoxFuture<'a, Result<Endpoint, String>> {
                Box::pin(self.0.ensure(&self.1))
            }
            fn takes_tools(&self, _model: &str) -> bool {
                true
            }
        }
        let gguf = std::env::var("ARI_LOCALMODEL_GGUF").expect("ARI_LOCALMODEL_GGUF");
        let engine = PathBuf::from(std::env::var("ARI_LOCALMODEL_ENGINE_DIR").expect("ARI_LOCALMODEL_ENGINE_DIR"));
        let id = std::env::var("ARI_LOCALMODEL_ID").unwrap_or_else(|_| "gemma-4-e2b".into());
        let entry = super::super::catalog::model(&id).expect("a catalog id");
        let dir = tempfile::tempdir().unwrap();
        let spec = Spec {
            engine: EngineKind::Llama,
            program: engine.join("llama-server"),
            dir: engine,
            model: gguf.into(),
            alias: id.clone(),
            ctx_size: entry.ctx_size,
            pidfile: dir.path().join("server.pid"),
            run_dir: dir.path().to_path_buf(),
            #[allow(deprecated)]
            home: std::env::home_dir().unwrap(),
            store: None,
            served: None,
            loras: Vec::new(),
        };
        let sup = Arc::new(Supervisor::new());
        // Whatever ends the test, the real server goes with it.
        struct Stop(Arc<Supervisor>);
        impl Drop for Stop {
            fn drop(&mut self) {
                if let Some(pid) = pid_of(&self.0) {
                    kill_process_group(pid);
                }
            }
        }
        let _stop = Stop(Arc::clone(&sup));
        managed_http::register("test-localmodel-real", Arc::new(Source(Arc::clone(&sup), spec)));
        let record = crate::runtime::runners::HttpRunner {
            id: "rnr_real".into(),
            r#type: "test-localmodel-real".into(),
            name: entry.label.into(),
            base_url: PLACEHOLDER_BASE_URL.into(),
            models: vec![id.clone()],
            ..Default::default()
        };
        let started = Instant::now();
        println!("models: {:?} ({:?})", crate::runtime::probe::http_models(&record).await, started.elapsed());
        let pid = pid_of(&sup).expect("running");
        let (sandboxed, tcp, binary) = confinement(pid);
        println!("TCP sockets of the server: {tcp:?}; sandboxed: {sandboxed}; loaded: {:?}; running {binary:?}", sup.loaded());
        assert!(tcp.is_empty(), "the server listens on no TCP port");
        assert!(sandboxed, "the profile is in force");
        let tool = ToolSpec::admit(
            "get_weather",
            "Current weather for a city.",
            &serde_json::json!({ "type": "object", "properties": { "city": { "type": "string" } }, "required": ["city"], "additionalProperties": false }),
            false,
        )
        .unwrap();
        let req = ModelRequest {
            model: id,
            system: Some(providers::system_text(None, None)),
            messages: vec![Message::User("What is the weather in Seoul right now? Use the get_weather tool.".into())],
            tools: vec![tool],
            choice: ToolChoice::Auto,
            max_output_tokens: 512,
            pictures: Vec::new(),
            result_pictures: Vec::new(),
        };
        let reply = providers::complete(&record, &req, &crate::runtime::cancel::Cancel::new()).await;
        sup.stop().await;
        let reply = reply.expect("a reply");
        println!("text: {:?}\nstop: {:?}\ncalls: {:?}", reply.text, reply.stop, reply.calls);
        println!("tool call came back: {}", !reply.calls.is_empty());
    }

    /// `ollama serve` under the MLX profile, given its port, the store, its run folder as `HOME`
    /// and `TMPDIR`, and no key; refused on a socket, or with a binary outside its folder.
    #[test]
    fn the_mlx_engine_is_given_its_port_store_and_run_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let engine = root.join("engine");
        let (store, run, home) = (root.join("store"), root.join("run-mlx"), root.join("home"));
        for d in [&engine, &store, &run, &home] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(engine.join("ollama"), "").unwrap();
        let spec = Spec {
            engine: EngineKind::Mlx,
            program: engine.join("ollama"),
            dir: engine.clone(),
            model: store.join("manifest"),
            alias: "local-qwen".into(),
            ctx_size: 8192,
            pidfile: root.join("mlx.pid"),
            home: home.clone(),
            run_dir: run.clone(),
            store: Some(store.clone()),
            served: Some("qwen3.8:27b".into()),
            loras: Vec::new(),
        };
        let command = super::command(&spec, &Addr::Tcp(4242), "").unwrap();
        let std = command.as_std();
        assert_eq!(std.get_program(), SANDBOX_EXEC);
        let args: Vec<String> = std.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let param = |name: &str, path: &Path| format!("{name}={}", path.display());
        for want in [param("RUN", &run), param("ENGINEDIR", &engine), param("HOME", &home), MLX_PROFILE.into(), engine.join("ollama").display().to_string(), "serve".into()] {
            assert!(args.contains(&want), "{want} in {args:?}");
        }
        let envs: std::collections::HashMap<String, String> = std
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        let run_text = run.display().to_string();
        for (k, v) in [
            ("OLLAMA_HOST", "127.0.0.1:4242"),
            ("OLLAMA_MODELS", store.to_str().unwrap()),
            ("HOME", run_text.as_str()),
            ("TMPDIR", run_text.as_str()),
            ("OLLAMA_NOPRUNE", "1"),
            ("OLLAMA_NO_CLOUD", "1"),
            ("OLLAMA_CONTEXT_LENGTH", "8192"),
        ] {
            assert_eq!(envs.get(k).map(String::as_str), Some(v), "{k}");
        }
        assert!(!envs.contains_key("LLAMA_API_KEY"));
        assert!(envs.keys().all(|k| k.starts_with("OLLAMA_") || INHERITED_ENV.contains(&k.as_str()) || k == "MTL_SHADER_CACHE_READ_ONLY"), "{envs:?}");

        let socket = Addr::Socket { path: run.join("l.sock"), temp_dir: None };
        assert!(super::command(&spec, &socket, "").is_err(), "no socket: the engine listens on TCP only");
        let outside = Spec { program: root.join("ollama"), ..spec.clone() };
        std::fs::write(root.join("ollama"), "").unwrap();
        assert!(super::command(&outside, &Addr::Tcp(4242), "").is_err(), "only its own folder's binary");
    }

    /// `lsof` sees a listener of this very process on its port, and on no other.
    #[tokio::test]
    async fn a_port_is_held_only_by_whoever_listens_on_it() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listens(std::process::id(), port).await);
        assert!(!listens(1, port).await, "another process does not hold it");
        drop(listener);
        assert!(!listens(std::process::id(), port).await, "nobody listens");
    }

    /// By hand, against the MLX engine and a model Ollama keeps for its MLX runner, beside the fake
    /// `llama-server`: both run at once, each in its own folder with its own pid file and address;
    /// the MLX one answers a chat by the model's Ollama name and writes nothing to the store.
    /// `ARI_MLX_ENGINE_DIR` is the unpacked engine (default: the Ollama app's own `Resources`, the
    /// same release); `ARI_MLX_MODEL` the Ollama name (default: the first MLX model found).
    /// `cargo test --lib localmodel::server::tests::both_engines_run_at_once_without_meeting -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn both_engines_run_at_once_without_meeting() {
        use super::super::found;
        let engine = PathBuf::from(std::env::var("ARI_MLX_ENGINE_DIR").unwrap_or_else(|_| "/Applications/Ollama.app/Contents/Resources".into()));
        let home = found::home().unwrap();
        let mut headers = found::Headers::new();
        let models = found::scan(&found::places(&home, &found::env()), &[], 64 << 30, &mut headers);
        let want = std::env::var("ARI_MLX_MODEL").ok();
        let model = models
            .into_iter()
            .find(|f| f.ollama.as_ref().is_some_and(|o| want.as_deref().is_none_or(|w| w == o.name)) && f.reason.is_none())
            .expect("an MLX model in an Ollama store");
        let ollama = model.ollama.clone().unwrap();
        println!("model: {} ({} bytes) in {}", ollama.name, model.bytes, ollama.store.display());
        let snapshot = |store: &Path| -> Vec<(String, u64, std::time::SystemTime)> {
            let mut out = Vec::new();
            for sub in ["blobs", "manifests", "manifests-v2"] {
                for e in walkdir(&store.join(sub)) {
                    let md = std::fs::symlink_metadata(&e).unwrap();
                    out.push((e.display().to_string(), md.len(), md.modified().unwrap()));
                }
            }
            out.sort();
            out
        };
        let before = snapshot(&ollama.store);

        let dir = tempfile::tempdir().unwrap();
        let llama = fake_engine(&dir.path().join("llama"));
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let mlx = Spec {
            engine: EngineKind::Mlx,
            program: engine.join("ollama"),
            dir: engine.clone(),
            model: model.path.clone(),
            alias: "local-mlx".into(),
            ctx_size: model.ctx.unwrap_or(8192).min(8192),
            pidfile: app.join("mlx.pid"),
            run_dir: app.join("run-mlx"),
            home: home.clone(),
            store: Some(ollama.store.clone()),
            served: Some(ollama.name.clone()),
            loras: Vec::new(),
        };
        let (a, b) = (Arc::new(Supervisor::new()), Arc::new(Supervisor::new()));
        struct Stop(Vec<Arc<Supervisor>>);
        impl Drop for Stop {
            fn drop(&mut self) {
                for s in &self.0 {
                    if let Some(pid) = pid_of(s) {
                        kill_process_group(pid);
                    }
                }
            }
        }
        let _stop = Stop(vec![Arc::clone(&a), Arc::clone(&b)]);
        let started = Instant::now();
        let (up_llama, up_mlx) = tokio::join!(a.ensure(&llama), b.ensure(&mlx));
        let (up_llama, up_mlx) = (up_llama.expect("llama-server up"), up_mlx.unwrap_or_else(|e| panic!("MLX up: {e}")));
        println!("both up in {:?}; MLX at {}; tools: {:?}", started.elapsed(), up_mlx.base_url, b.loaded());
        let (pid_llama, pid_mlx) = (pid_of(&a).unwrap(), pid_of(&b).unwrap());
        assert_ne!(pid_llama, pid_mlx);
        let read_pid = |p: &Path| std::fs::read_to_string(p).unwrap().trim().parse::<u32>().unwrap();
        assert_eq!((read_pid(&llama.pidfile), read_pid(&mlx.pidfile)), (pid_llama, pid_mlx), "a pid file each");
        assert!(up_llama.socket.is_some() && up_mlx.socket.is_none() && up_mlx.api_key.is_none());
        assert_eq!(up_mlx.model.as_deref(), Some(ollama.name.as_str()));
        let (sandboxed, tcp, binary) = confinement(pid_mlx);
        println!("MLX: sandboxed {sandboxed}, TCP {tcp:?}, running {binary:?}");
        assert!(sandboxed, "the MLX profile is in force");

        let client = crate::http::builder().no_proxy().timeout(Duration::from_secs(300)).build().unwrap();
        let asked = Instant::now();
        let answer: serde_json::Value = client
            .post(format!("{}/chat/completions", up_mlx.base_url))
            .json(&serde_json::json!({ "model": ollama.name, "messages": [{ "role": "user", "content": "Reply with one word: hello." }], "max_tokens": 400 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        println!("answer in {:?}: {}", asked.elapsed(), answer["choices"][0]["message"]);
        assert!(answer["choices"][0]["message"].is_object(), "{answer}");
        // The fake still answers on its own socket meanwhile.
        let fake = Addr::Socket { path: up_llama.socket.clone().unwrap(), temp_dir: None };
        assert!(fake.client(Duration::from_secs(2)).unwrap().get(fake.url("/health")).send().await.unwrap().status().is_success());

        a.stop().await;
        b.stop().await;
        assert!(!llama.pidfile.exists() && !mlx.pidfile.exists(), "each pid file goes with its server");
        assert_eq!(snapshot(&ollama.store), before, "nothing in the store was written");
    }

    /// Every file under `dir`, links not followed.
    fn walkdir(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut queue = vec![dir.to_path_buf()];
        while let Some(d) = queue.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    queue.push(e.path());
                } else {
                    out.push(e.path());
                }
            }
        }
        out
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn run_on(port: u16, pid: u32) -> Run {
        Run {
            serial: 1,
            pid,
            addr: Addr::Tcp(port),
            job: Arc::new(win::Job::new().unwrap()),
            key: Some("k".into()),
            alias: "a".into(),
            served: None,
            held: false,
            model: PathBuf::from("m.gguf"),
            ctx_size: 4096,
            loras: Vec::new(),
            tools: false,
            exited: watch::channel(false).1,
            killed: false,
        }
    }

    #[test]
    fn a_port_is_ours_only_while_the_child_alone_listens_on_it() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(is_ours(&run_on(port, std::process::id())));
        assert!(!is_ours(&run_on(port, std::process::id() + 4)), "another process holds it");
        drop(listener);
        assert!(!is_ours(&run_on(port, std::process::id())), "nobody listens");
    }

    #[test]
    fn a_launch_picks_a_loopback_port() {
        let Addr::Tcp(port) = place(Path::new("unused")).unwrap() else { panic!("a port") };
        assert!(port > 0);
        let addr = Addr::Tcp(port);
        assert_eq!(addr.base(), format!("http://127.0.0.1:{port}/v1"));
        assert_eq!(addr.url("/health"), format!("http://127.0.0.1:{port}/health"));
        assert!(addr.socket().is_none());
    }

    /// By hand, with a real engine and model:
    /// `ARI_MODULES=localmodel ARI_LOCALMODEL_GGUF=C:\path\to.gguf ARI_LOCALMODEL_ENGINE_DIR=C:\path\to\llama-b13409
    /// cargo test --features localmodel --lib localmodel::server::windows_tests -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn a_real_engine_answers_on_its_own_port_with_its_key_and_ends_with_its_job() {
        let engine = PathBuf::from(std::env::var("ARI_LOCALMODEL_ENGINE_DIR").expect("ARI_LOCALMODEL_ENGINE_DIR"));
        let model = PathBuf::from(std::env::var("ARI_LOCALMODEL_GGUF").expect("ARI_LOCALMODEL_GGUF"));
        let dir = tempfile::tempdir().unwrap();
        let spec = Spec {
            program: engine.join("llama-server.exe"),
            dir: engine.clone(),
            model: model.canonicalize().unwrap(),
            alias: "test-model".into(),
            ctx_size: 4096,
            pidfile: dir.path().join("server.pid"),
            home: std::env::home_dir().unwrap(),
            run_dir: dir.path().join("run"),
        };
        let sup = Arc::new(Supervisor::new());
        let up = sup.ensure(&spec).await.unwrap_or_else(|e| panic!("{e}"));
        let started = Instant::now();
        let port: u16 = up.base_url.trim_start_matches("http://127.0.0.1:").trim_end_matches("/v1").parse().unwrap();
        let pid = sup.lock().run.as_ref().unwrap().pid;
        assert!(up.socket.is_none());
        assert_eq!(win::listeners(port).unwrap(), vec![(std::net::Ipv4Addr::LOCALHOST, pid)]);
        assert!(std::fs::read_to_string(&spec.pidfile).unwrap().trim() == pid.to_string());
        println!("loaded: {:?}", sup.loaded());
        // Where it put the model: the GPU through Vulkan when there is one, else the CPU.
        let devices: Vec<String> =
            sup.tail_lines().into_iter().filter(|l| ["Vulkan", "offload", "CPU", "device"].iter().any(|w| l.contains(w))).collect();
        println!("{}", devices.join("\n"));

        let client = crate::http::builder().no_proxy().build().unwrap();
        let bare = client.get(format!("{}/models", up.base_url)).send().await.unwrap();
        assert_eq!(bare.status(), reqwest::StatusCode::UNAUTHORIZED, "no key, no answer");
        let key = up.api_key.clone().unwrap();
        let models = client.get(format!("{}/models", up.base_url)).bearer_auth(&key).send().await.unwrap();
        assert!(models.text().await.unwrap().contains("test-model"));
        let reply = client
            .post(format!("{}/chat/completions", up.base_url))
            .bearer_auth(&key)
            .json(&serde_json::json!({ "model": "test-model", "max_tokens": 24, "messages": [{ "role": "user", "content": "Say hello in one word." }] }))
            .send()
            .await
            .unwrap();
        assert!(reply.status().is_success());
        let reply: serde_json::Value = reply.json().await.unwrap();
        println!("reply in {:?}: {}", started.elapsed(), reply["choices"][0]["message"]["content"]);

        // The same server is handed out again while it is ours.
        assert_eq!(sup.ensure(&spec).await.unwrap().base_url, up.base_url);

        // Its job lets it start nothing: the child is the only process in it, and ending the job ends it.
        sup.stop().await;
        assert_eq!(sup.state(), State::Stopped);
        assert!(win::executable_of(pid).is_none(), "gone");
        assert_eq!(win::listeners(port).unwrap(), vec![]);
        assert!(!spec.pidfile.exists());
    }
}
