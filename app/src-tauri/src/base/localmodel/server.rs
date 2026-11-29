//! The `llama-server` supervisor, after the Standalone one (`standalone/server.rs`).
//!
//! The server starts the first time it is asked for (`ensure`): one at a time, one model. It
//! listens on a Unix socket in a folder only this user can open — the module's own, or a private
//! one under the temp folder when that path would not fit in `sun_path` — never on a TCP port,
//! which another local process could take first or share. Every launch also gets a new 32-byte
//! key, kept in this process only: the child is given it through `LLAMA_API_KEY` and nothing else
//! (not argv, not a file, not a log, not a page), and its environment is otherwise cleared down to
//! `INHERITED_ENV`.
//!
//! The launch runs in a task of its own, so a turn that gives up waiting (a cancel) leaves it to
//! finish; whoever asks meanwhile waits for the same launch. The child leads its own process group,
//! and a stop kills the group. A start waits for `/health` to answer 200 (120 s; at once if the
//! child exits). A server that exits while running is `Crashed`, and the next `ensure` starts it
//! again; a second exit within 60 s is `Failed` until the user acts (`stop`). A stop — or a
//! [`Block`] while the module swaps or removes the model — also ends a launch under way, whenever
//! it lands. The last 50 lines of output are kept in memory for the failure message only. A server
//! left by an app that died is found at the next launch by its pid file and binary
//! (`cleanup_orphan`).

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

const HEALTH_TIMEOUT: Duration = Duration::from_secs(120);
const HEALTH_EVERY: Duration = Duration::from_millis(250);
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const TAIL_LINES: usize = 50;
/// How much of one output line a failure message carries.
const TAIL_LINE_CHARS: usize = 300;
const SOCKET_NAME: &str = "l.sock";
/// `sun_path` is 104 bytes on macOS; this leaves room for its terminating NUL and then some.
const MAX_SOCKET_PATH: usize = 100;
/// The host part of every URL sent over the socket. Nothing resolves it.
const SOCKET_BASE: &str = "http://localhost/v1";

/// What to run, and how.
#[derive(Clone, Debug)]
pub struct Spec {
    pub program: PathBuf,
    /// The engine folder: the child's working directory.
    pub dir: PathBuf,
    pub model: PathBuf,
    /// `--alias`: the model name `/v1/models` answers.
    pub alias: String,
    pub ctx_size: u32,
    pub pidfile: PathBuf,
    /// The module's own private folder, where the socket goes when its path is short enough.
    pub run_dir: PathBuf,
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

struct Run {
    /// Which launch this is, so a late exit of one cannot touch the next.
    serial: u64,
    pid: u32,
    socket: PathBuf,
    /// The private folder under the temp folder the socket is in, when it is not in `run_dir`.
    temp_dir: Option<PathBuf>,
    key: String,
    alias: String,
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
    launching: Option<Launch>,
}

/// The `llama-server` under this app: one at most.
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
fn random_hex(n: usize) -> String {
    use rand_core::RngCore;
    let mut raw = vec![0u8; n];
    rand_core::OsRng.fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where a launch's socket goes: in `run_dir` when that path fits `sun_path`, else in a new private
/// folder `temp/ari-lm-<nonce>` (answered second, for the launch to make and remove).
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

fn endpoint(run: &Run) -> Endpoint {
    Endpoint { base_url: SOCKET_BASE.to_string(), api_key: Some(run.key.clone()), socket: Some(run.socket.clone()) }
}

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

    /// `message`, then the last lines of output.
    fn with_tail(&self, message: &str) -> String {
        let tail = self.tail.lock().unwrap_or_else(|e| e.into_inner());
        if tail.is_empty() {
            return message.to_string();
        }
        let home = std::env::var("HOME").ok();
        let lines: Vec<String> = tail.iter().map(|l| shown_line(l, home.as_deref())).collect();
        format!("{message}\n\n{}", lines.join("\n"))
    }

    /// Where `spec`'s server answers, and its key. Started when it is not running (a running server
    /// of another model is ended first); a launch under way is waited for, not repeated. Dropping
    /// this future leaves the launch to finish.
    pub async fn ensure(self: &Arc<Self>, spec: &Spec) -> Result<Endpoint, String> {
        let mut launch = {
            let mut inner = self.lock();
            if inner.blocked > 0 {
                return Err("내장 모델을 바꾸는 중입니다. 잠시 뒤에 다시 하십시오.".to_string());
            }
            match (&inner.launching, &inner.state, &inner.run) {
                (Some(launch), ..) => launch.clone(),
                (None, State::Running, Some(run)) if run.alias == spec.alias => return Ok(endpoint(run)),
                (None, State::Failed(message), _) => return Err(message.clone()),
                (None, ..) => {
                    let (tx, rx) = watch::channel(None);
                    inner.launching = Some(rx.clone());
                    let (this, spec, epoch) = (Arc::clone(self), spec.clone(), inner.epoch);
                    tokio::spawn(async move {
                        let result = this.launch(&spec, epoch).await;
                        this.lock().launching = None;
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
        self.tail.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let why = match self.start(spec, epoch).await {
            Ok(Some(up)) => return Ok(up),
            Ok(None) => return stopped(),
            Err(why) => why,
        };
        let message = self.with_tail(&why);
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return stopped();
        }
        inner.state = State::Failed(message.clone());
        Err(message)
    }

    /// Spawns the child and waits for it to be healthy. `Ok(None)` when a stop came meanwhile.
    async fn start(self: &Arc<Self>, spec: &Spec, epoch: u64) -> Result<Option<Endpoint>, String> {
        let (socket, temp_dir) = socket_place(&spec.run_dir, &std::env::temp_dir(), &random_hex(8))?;
        if let Some(dir) = &temp_dir {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(dir).map_err(|e| format!("소켓 폴더를 만들지 못했습니다: {e}"))?;
        }
        // The server leaves its socket file behind when it exits.
        let _ = std::fs::remove_file(&socket);
        let Some((serial, mut exited)) = self.spawn(spec, &socket, temp_dir.clone(), epoch)? else {
            remove_socket(&socket, temp_dir.as_deref());
            return Ok(None);
        };
        let health = wait_healthy(&socket, &mut exited, self.health_timeout).await;
        if health.is_err() {
            self.kill_current().await;
        }
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return Ok(None);
        }
        match health {
            Ok(()) => match inner.run.as_ref().filter(|r| r.serial == serial && !*r.exited.borrow()) {
                Some(run) => {
                    let up = endpoint(run);
                    inner.state = State::Running;
                    Ok(Some(up))
                }
                None => Err("서버가 시작하자마자 종료되었습니다".to_string()),
            },
            Err(Health::Exited) => Err("서버가 시작 중에 종료되었습니다".to_string()),
            Err(Health::Timeout) => Err("서버가 제한 시간 안에 시작하지 못했습니다".to_string()),
        }
    }

    /// Spawns the child and watches it. Its launch number and what turns `true` when it is gone;
    /// `None` when a stop came before it could be registered (it is killed at once).
    fn spawn(
        self: &Arc<Self>,
        spec: &Spec,
        socket: &Path,
        temp_dir: Option<PathBuf>,
        epoch: u64,
    ) -> Result<Option<(u64, watch::Receiver<bool>)>, String> {
        let key = random_hex(32);
        let mut command = Command::new(&spec.program);
        command
            .arg("--model")
            .arg(&spec.model)
            .arg("--host")
            .arg(socket)
            .args(["--alias", &spec.alias, "--jinja", "--ctx-size", &spec.ctx_size.to_string(), "--parallel", "1", "--no-ui"])
            .current_dir(&spec.dir)
            .env_clear()
            .envs(INHERITED_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
            .env("LLAMA_API_KEY", &key)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Should the task watching it be dropped with its runtime (its owner ending abnormally),
            // the child goes too.
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|e| format!("서버를 실행하지 못했습니다: {e}"))?;
        let pid = child.id().unwrap_or(0);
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
                    socket: socket.to_path_buf(),
                    temp_dir,
                    key,
                    alias: spec.alias.clone(),
                    exited: exited.clone(),
                    killed: false,
                });
                write_pidfile(&spec.pidfile, pid);
            } else if pid != 0 {
                kill_process_group(pid);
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

    fn on_exit(&self, serial: u64) {
        let mut inner = self.lock();
        let Some(run) = inner.run.take_if(|r| r.serial == serial) else {
            return;
        };
        remove_socket(&run.socket, run.temp_dir.as_deref());
        match inner.state {
            // Ended by the app: a stop, or a launch replacing it.
            State::Running if run.killed => inner.state = State::Stopped,
            State::Running => {
                let again = inner.last_crash.is_some_and(|at| at.elapsed() < CRASH_WINDOW);
                inner.last_crash = Some(Instant::now());
                drop(inner);
                let next = if again {
                    State::Failed(self.with_tail("서버가 1 분 안에 두 번 예기치 않게 종료되었습니다"))
                } else {
                    State::Crashed
                };
                self.lock().state = next;
            }
            // While starting, the launch (always running in its own task) says what it came to.
            _ => {}
        }
    }

    /// Kills the running child's group, if there is one, and waits for it to be gone.
    async fn kill_current(&self) {
        let Some((pid, mut exited)) = self.lock().run.as_mut().map(|r| {
            r.killed = true;
            (r.pid, r.exited.clone())
        }) else {
            return;
        };
        if pid != 0 {
            kill_process_group(pid);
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
}

/// Until `/health` answers 200 over `socket` (503 while loading) — or at once, if the child exits.
async fn wait_healthy(socket: &Path, exited: &mut watch::Receiver<bool>, limit: Duration) -> Result<(), Health> {
    let client = crate::http::over_socket(crate::http::builder().timeout(Duration::from_secs(2)), Some(socket))
        .build()
        .map_err(|_| Health::Exited)?;
    let url = SOCKET_BASE.replace("/v1", "/health");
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

#[cfg(not(target_os = "macos"))]
fn executable_of(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(all(test, target_os = "macos"))]
pub(super) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for `llama-server`, in perl (on every Mac): it refuses to run if the key is on its
    /// command line, if anything but the inherited environment and the key reached it, or if it is
    /// asked for a TCP port; writes what it got to `seen` beside itself; then listens on the Unix
    /// socket `--host` names and answers `/health` (503 once, then 200), and with the key
    /// `/v1/models` and one streamed `/v1/chat/completions`. Like the real one it leaves its socket
    /// file behind. A file beside it changes its behaviour: `die-after-health` exits just after the
    /// first 200, `spawn-child` starts a `sleep` of its own (pid to `child.pid`), `slow-start` waits
    /// 1.5 s before it listens, `never-healthy` answers 503 for ever.
    pub(crate) const FAKE: &str = r#"#!/usr/bin/perl
use strict; use warnings; use IO::Socket::UNIX; use Socket;
my %arg; for (my $i = 0; $i < @ARGV; $i++) { $arg{$ARGV[$i]} = $ARGV[$i + 1] if $ARGV[$i] =~ /^--/; }
my $key = $ENV{LLAMA_API_KEY} // '';
open(my $seen, '>', 'seen') or die; print $seen "ARGV @ARGV\n"; print $seen "ENV $_\n" for sort keys %ENV; close $seen;
exit 3 if length($key) != 64 || grep { index($_, $key) >= 0 } @ARGV;
my %ok = map { $_ => 1 } qw(PATH HOME TMPDIR LANG USER LOGNAME SystemRoot TEMP USERPROFILE LLAMA_API_KEY);
for (keys %ENV) { exit 4 unless $ok{$_}; }
exit 5 if exists $arg{'--port'};
for (qw(--model --host --alias --jinja --ctx-size --parallel --no-ui)) { exit 6 unless exists $arg{$_}; }
exit 6 unless $arg{'--host'} =~ m{^/.*/l\.sock$};
if (-e 'spawn-child') { my $c = fork(); if ($c == 0) { exec('/bin/sleep', '30'); } open(my $f, '>', 'child.pid'); print $f $c; close $f; }
select(undef, undef, undef, 1.5) if -e 'slow-start';
my $srv = IO::Socket::UNIX->new(Type => SOCK_STREAM(), Local => $arg{'--host'}, Listen => 5) or exit 7;
print STDERR "fake llama-server listening on unix://$arg{'--host'}\n";
my $healthy = 0;
sub reply { my ($c, $status, $body) = @_; print $c "HTTP/1.1 $status X\r\nContent-Type: application/json\r\nContent-Length: " . length($body) . "\r\nConnection: close\r\n\r\n$body"; }
while (my $c = $srv->accept) {
  my $head = ''; while (my $l = <$c>) { $head .= $l; last if $l eq "\r\n"; }
  my ($len) = $head =~ /^content-length:\s*(\d+)/mi; my $body = ''; read($c, $body, $len) if $len;
  my ($path) = $head =~ /^\w+ (\S+)/;
  my $authed = $head =~ /^authorization: Bearer \Q$key\E\r?$/mi;
  if ($path eq '/health') {
    if ($healthy++ == 0 || -e 'never-healthy') { reply($c, 503, '{"error":"loading"}'); }
    else { reply($c, 200, '{"status":"ok"}'); close $c; if (-e 'die-after-health') { select(undef, undef, undef, 0.3); exit 0; } }
  } elsif (!$authed) { reply($c, 401, '{"error":"Invalid API Key"}'); }
  elsif ($path eq '/v1/models') { reply($c, 200, qq({"object":"list","data":[{"id":"$arg{'--alias'}","object":"model"}]})); }
  elsif ($path eq '/v1/chat/completions') {
    print $c "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    print $c qq(data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"\xeb\x84\xa4."}}]}\n\n);
    print $c qq(data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n);
    print $c "data: [DONE]\n\n";
  } else { reply($c, 404, '{}'); }
  close $c;
}
"#;

    /// An engine folder holding the fake, and a spec to run it with its socket beside it.
    pub(crate) fn fake_engine(dir: &Path) -> Spec {
        let program = dir.join("llama-server");
        std::fs::write(&program, FAKE).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Spec {
            program,
            dir: dir.to_path_buf(),
            model: dir.join("m.gguf"),
            alias: "gemma-4-e2b".into(),
            ctx_size: 8192,
            pidfile: dir.join("server.pid"),
            run_dir: dir.to_path_buf(),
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

    fn pid_of(sup: &Supervisor) -> Option<u32> {
        sup.lock().run.as_ref().map(|r| r.pid)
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
    async fn it_starts_when_asked_on_its_socket_with_a_fresh_key_and_stops_with_its_group() {
        let dir = tempfile::tempdir().unwrap();
        let spec = fake_engine(dir.path());
        mark(&spec, "spawn-child");
        // What a server that died left behind is no obstacle.
        std::fs::write(dir.path().join("l.sock"), "").unwrap();
        let sup = Arc::new(Supervisor::new());
        assert_eq!(sup.state(), State::Stopped);
        assert!(!dir.path().join("seen").exists(), "nothing runs before it is asked for");

        let first = sup.ensure(&spec).await.unwrap();
        assert_eq!(sup.state(), State::Running);
        let key = first.api_key.clone().unwrap();
        assert_eq!(key.len(), 64);
        assert_eq!(first.socket.as_deref(), Some(dir.path().join("l.sock").as_path()));
        let again = sup.ensure(&spec).await.unwrap();
        assert_eq!((again.socket, again.api_key), (first.socket.clone(), Some(key.clone())), "one server");
        let pid: u32 = std::fs::read_to_string(&spec.pidfile).unwrap().trim().parse().unwrap();
        assert_eq!(Some(pid), pid_of(&sup));
        let seen = std::fs::read_to_string(dir.path().join("seen")).unwrap();
        assert!(!seen.contains(&key) && !seen.contains("--port"), "{seen}");
        assert!(seen.contains("--alias gemma-4-e2b") && seen.contains("--parallel 1") && seen.contains("--ctx-size 8192"), "{seen}");

        let child: i32 = std::fs::read_to_string(dir.path().join("child.pid")).unwrap().trim().parse().unwrap();
        sup.stop().await;
        assert_eq!(sup.state(), State::Stopped);
        assert!(!spec.pidfile.exists() && !dir.path().join("l.sock").exists());
        assert!(gone(child).await, "the server's own child went with its group");

        let next = sup.ensure(&spec).await.unwrap();
        assert_ne!(next.api_key, Some(key), "every launch has its own key");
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
        std::fs::write(&spec.program, "#!/bin/sh\necho 'error: no model' >&2\nexit 1\n").unwrap();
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
        assert_eq!(sup.ensure(&spec).await.unwrap().socket, Some(dir.path().join("l.sock")));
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
        let started = sup.spawn(&spec, &dir.path().join("l.sock"), None, epoch).unwrap();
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
        let mut cc = std::process::Command::new("cc")
            .args(["-x", "c", "-", "-o"])
            .arg(&program)
            .stdin(Stdio::piped())
            .spawn()
            .expect("cc, as every Rust build on macOS has");
        std::io::Write::write_all(cc.stdin.as_mut().unwrap(), b"#include <unistd.h>\nint main(void){sleep(30);return 0;}\n").unwrap();
        drop(cc.stdin.take());
        assert!(cc.wait().unwrap().success());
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
    /// `ARI_MODULES=localmodel ARI_LOCALMODEL_GGUF=/path/to.gguf ARI_LOCALMODEL_ENGINE_DIR=/path/to/llama-b12844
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
            fn resolve(&self) -> BoxFuture<'_, Result<Endpoint, String>> {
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
            program: engine.join("llama-server"),
            dir: engine,
            model: gguf.into(),
            alias: id.clone(),
            ctx_size: entry.ctx_size,
            pidfile: dir.path().join("server.pid"),
            run_dir: dir.path().to_path_buf(),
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
        let tcp = std::process::Command::new("/usr/sbin/lsof").args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP"]).output().unwrap();
        let tcp = String::from_utf8_lossy(&tcp.stdout);
        println!("TCP sockets of the server: {:?}", tcp.trim());
        assert!(tcp.trim().is_empty(), "the server listens on no TCP port");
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
        };
        let reply = providers::complete(&record, &req, &crate::runtime::cancel::Cancel::new()).await;
        sup.stop().await;
        let reply = reply.expect("a reply");
        println!("text: {:?}\nstop: {:?}\ncalls: {:?}", reply.text, reply.stop, reply.calls);
        println!("tool call came back: {}", !reply.calls.is_empty());
    }
}
