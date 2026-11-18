//! The Standalone server process (IST-86-5): the app's side of the run contract in
//! `standalone/server/README.md`, with no Tauri in it so it can be driven by a test.
//!
//! The child gets a cleared environment and its secrets through it (never argv). stdout carries one
//! JSON event per line, stdin is the control channel, and losing the app closes stdin, which the
//! server takes as an order to stop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};

/// How long a window token lasts; the server's own session length (`JWT_EXPIRES_IN=30d`).
const TOKEN_TTL_SECS: u64 = 30 * 24 * 3600;
/// README: wait for the server to stop for this long, then it may be killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// Migrations on a large database are the slow case; a first run takes seconds.
const START_TIMEOUT: Duration = Duration::from_secs(180);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// What the child needs from this process's environment. Everything else is left behind, so a
/// shell-exported `DATABASE_URL` or `AWS_*` has no way into the api; `start.js` scrubs those too.
pub(super) const INHERITED_ENV: [&str; 9] = [
    "PATH", "HOME", "TMPDIR", "LANG", "USER", "LOGNAME", "SystemRoot", "TEMP", "USERPROFILE",
];

/// The account and org a first start creates. The server ignores these on a data folder that has
/// already been through one, and the app does not pass them there.
#[derive(Clone, Debug, PartialEq)]
pub struct FirstRun {
    pub name: String,
    pub org_name: String,
    /// Also the account id. The server's placeholder when absent.
    pub email: Option<String>,
    /// `ko` or `en`.
    pub org_lang: Option<String>,
}

/// How to run one server.
#[derive(Clone)]
pub struct ServerSpec {
    pub node: PathBuf,
    pub script: PathBuf,
    pub data_dir: PathBuf,
    pub jwt_secret: String,
    /// For a first start only; the server picks its defaults when absent.
    pub first_run: Option<FirstRun>,
    /// Force a port (tests); normally the server keeps its own.
    pub port: Option<u16>,
}

/// The `ready` event, in the fields the app uses.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ready {
    pub contract: u64,
    pub version: String,
    pub origin: String,
    pub port: u16,
    #[serde(default)]
    pub port_changed: bool,
    #[serde(default)]
    pub previous_port: Option<u16>,
    pub pid: u32,
    pub data_dir: String,
    #[serde(default)]
    pub log_file: Option<String>,
    #[serde(default)]
    pub first_run: bool,
    pub admin: Value,
    #[serde(default)]
    pub org: Option<Value>,
}

/// What the settings window shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Status {
    Stopped,
    /// `stage` is the server's latest `progress` line, for the page to name what it is doing. None
    /// until the first one, and for good with a package from before those lines (0.1.0).
    Starting {
        #[serde(skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Running { origin: String, version: String },
    Stopping,
    /// It would not start. `code` is the contract's: `LOCKED`, `PORT_IN_USE`, `DATA_TOO_NEW`, …
    Failed { code: String, message: String },
    /// It was running and went away by itself.
    Crashed { message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for StartError {}

/// Package 0.1.0 predates `PG_DLL_MISSING` and passes on initdb's raw exit code, 0xC0000135. It runs
/// fine once the runtime is there, so the page offers the same install for it.
fn contract_code<'a>(code: &'a str, message: &str) -> &'a str {
    if message.contains("(code: 3221225781,") {
        "PG_DLL_MISSING"
    } else {
        code
    }
}

fn start_error(code: &str, message: impl Into<String>) -> StartError {
    StartError {
        code: code.to_string(),
        message: message.into(),
    }
}

/// An HS256 JWT of `claims` under `secret`: the shape `authService.signAccessToken` makes.
fn sign_hs256(claims: &Value, secret: &str) -> String {
    let encode = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let body = format!("{}.{}", encode(&json!({ "alg": "HS256", "typ": "JWT" })), encode(claims));
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(body.as_bytes());
    format!("{body}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

/// The admin token, from `ready.admin`'s claims plus its lifetime.
pub fn sign_admin_token(admin: &Value, secret: &str, now_secs: u64) -> Option<String> {
    let mut claims = admin.as_object()?.clone();
    claims.insert("iat".into(), json!(now_secs));
    claims.insert("exp".into(), json!(now_secs + TOKEN_TTL_SECS));
    Some(sign_hs256(&Value::Object(claims), secret))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Default)]
struct Current {
    ready: Option<Ready>,
    /// The latest `admin` claims. `tokenVersion` moves on, so it is not `ready`'s copy for long.
    admin: Option<Value>,
    secret: Option<String>,
    stdin: Option<ChildStdin>,
    /// Asks the task holding the child to kill it.
    kill: Option<mpsc::Sender<()>>,
    /// The process has exited, though its pipe may still be draining (security review S-23).
    exited: bool,
}

/// One server, at most, running under this app. Created once and reused across restarts.
pub struct Supervisor {
    status: watch::Sender<Status>,
    current: Mutex<Current>,
    /// A `tokio` mutex because writing to the stdin pipe awaits.
    stdin_lock: tokio::sync::Mutex<()>,
    stopping: AtomicBool,
    waiters: Mutex<HashMap<String, oneshot::Sender<Result<(String, Value), String>>>>,
    next_id: AtomicU64,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Supervisor {
            status: watch::Sender::new(Status::Stopped),
            current: Mutex::new(Current::default()),
            stdin_lock: tokio::sync::Mutex::new(()),
            stopping: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// The running server's `ready` line.
    pub fn ready(&self) -> Option<Ready> {
        self.current.lock().ok()?.ready.clone()
    }

    /// Whether `origin` is the server this app is running right now.
    pub fn is_origin(&self, origin: &str) -> bool {
        self.current
            .lock()
            .is_ok_and(|c| !c.exited && c.ready.as_ref().is_some_and(|ready| ready.origin == origin))
    }

    /// [`is_origin`](Self::is_origin), and the server is running rather than starting or stopping:
    /// what an app window is given the agent on (T2). A stop under way is already leaving.
    pub fn is_live_origin(&self, origin: &str) -> bool {
        // Read and released before `current` is locked.
        let running = matches!(&*self.status.borrow(), Status::Running { origin: running, .. } if running == origin);
        running && self.is_origin(origin)
    }

    /// A token for the local admin, signed here with the latest claims. No HTTP and no await.
    pub fn sign_token(&self) -> Option<String> {
        let current = self.current.lock().ok()?;
        if current.exited {
            return None;
        }
        sign_admin_token(current.admin.as_ref()?, current.secret.as_deref()?, now_secs())
    }

    /// Spawns the server and waits for its `ready` line. The caller keeps this to one at a time.
    pub async fn start(self: &Arc<Self>, spec: ServerSpec) -> Result<Ready, StartError> {
        self.stopping.store(false, Ordering::SeqCst);
        self.status.send_replace(Status::Starting { stage: None });
        let (settled_tx, settled_rx) = oneshot::channel();
        if let Err(error) = self.spawn(spec, settled_tx) {
            self.status.send_replace(Status::Failed {
                code: error.code.clone(),
                message: error.message.clone(),
            });
            return Err(error);
        }
        match tokio::time::timeout(START_TIMEOUT, settled_rx).await {
            Ok(Ok(result)) => result,
            // The task only drops this sender after settling, so this one is unreachable in practice.
            Ok(Err(_)) => Err(start_error("BOOT_FAILED", "서버 시작을 확인하지 못했습니다")),
            Err(_) => {
                self.request_kill();
                let error = start_error("BOOT_FAILED", "서버가 제한 시간 안에 시작하지 못했습니다");
                self.status.send_replace(Status::Failed {
                    code: error.code.clone(),
                    message: error.message.clone(),
                });
                Err(error)
            }
        }
    }

    fn spawn(
        self: &Arc<Self>,
        spec: ServerSpec,
        settled: oneshot::Sender<Result<Ready, StartError>>,
    ) -> Result<(), StartError> {
        let mut command = Command::new(&spec.node);
        command
            .arg(&spec.script)
            .env_clear()
            .envs(INHERITED_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
            .env("STANDALONE_DATA_DIR", &spec.data_dir)
            .env("STANDALONE_JWT_SECRET", &spec.jwt_secret)
            .env("STANDALONE_CONTROL", "stdin")
            // IST-86-4's review §7: the app window's agent connection needs the relay surface.
            .env("RELAY_AGENT_ENABLED", "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(first_run) = &spec.first_run {
            command
                .env("STANDALONE_ADMIN_NAME", &first_run.name)
                .env("STANDALONE_ORG_NAME", &first_run.org_name);
            if let Some(email) = &first_run.email {
                command.env("STANDALONE_ADMIN_EMAIL", email);
            }
            if let Some(lang) = &first_run.org_lang {
                command.env("STANDALONE_ORG_LANG", lang);
            }
        }
        if let Some(port) = spec.port {
            command.env("STANDALONE_PORT", port.to_string());
        }
        // A console window for a server the user never asked to see.
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);

        let mut child = command
            .spawn()
            .map_err(|e| start_error("BOOT_FAILED", format!("서버를 실행하지 못했습니다: {e}")))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let (kill_tx, mut kill_rx) = mpsc::channel(1);
        {
            let mut current = self.current.lock().expect("standalone lock");
            *current = Current {
                ready: None,
                admin: None,
                secret: Some(spec.jwt_secret.clone()),
                stdin: child.stdin.take(),
                kill: Some(kill_tx),
                exited: false,
            };
        }

        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut settled = Some(settled);
            let mut failure: Option<(String, String)> = None;
            let mut stream_open = true;
            let exit = loop {
                tokio::select! {
                    line = lines.next_line(), if stream_open => match line {
                        Ok(Some(line)) => this.on_line(&line, &mut settled, &mut failure),
                        // The pipe ended: the process is on its way out, only the status is left.
                        _ => stream_open = false,
                    },
                    status = child.wait() => break status.ok().and_then(|s| s.code()),
                    Some(()) = kill_rx.recv() => {
                        let _ = child.start_kill();
                    }
                }
            };
            // Gone now, so nobody's origin from here — not once the drain below has given up, which
            // can take two seconds (security review S-23).
            if let Ok(mut current) = this.current.lock() {
                current.exited = true;
            }
            // A line can still be sitting in the pipe when the process has already gone.
            if stream_open {
                let drain = async {
                    while let Ok(Some(line)) = lines.next_line().await {
                        this.on_line(&line, &mut settled, &mut failure);
                    }
                };
                let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
            }
            this.on_exit(exit, settled, failure);
        });
        Ok(())
    }

    fn on_line(
        &self,
        line: &str,
        settled: &mut Option<oneshot::Sender<Result<Ready, StartError>>>,
        failure: &mut Option<(String, String)>,
    ) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match event.get("event").and_then(Value::as_str) {
            Some("progress") => {
                // Only while starting: a stop already under way is not undone by a late line.
                let stage = event.get("stage").and_then(Value::as_str).map(str::to_string);
                self.status.send_if_modified(|status| match status {
                    Status::Starting { stage: current } if *current != stage => {
                        *current = stage;
                        true
                    }
                    _ => false,
                });
            }
            Some("ready") => match serde_json::from_value::<Ready>(event.clone()) {
                // Security review S-24. Only the start reads a `ready` line: a later one would move
                // the origin the app hands tokens and windows to, and one during a stop would undo it.
                Ok(_) if settled.is_none() || !matches!(*self.status.borrow(), Status::Starting { .. }) => {}
                // The server is this machine's, on the port it reports, and nothing else.
                Ok(ready) if ready.origin != format!("http://127.0.0.1:{}", ready.port) => {
                    *failure = Some((
                        "BOOT_FAILED".to_string(),
                        format!("ready 줄의 origin 이 이 컴퓨터의 서버 주소가 아닙니다: {}", ready.origin),
                    ));
                    self.request_kill();
                }
                Ok(ready) => {
                    {
                        let mut current = self.current.lock().expect("standalone lock");
                        current.admin = Some(ready.admin.clone());
                        current.ready = Some(ready.clone());
                    }
                    self.status.send_replace(Status::Running {
                        origin: ready.origin.clone(),
                        version: ready.version.clone(),
                    });
                    if let Some(tx) = settled.take() {
                        let _ = tx.send(Ok(ready));
                    }
                }
                Err(e) => {
                    *failure = Some(("BOOT_FAILED".to_string(), format!("ready 줄을 읽지 못했습니다: {e}")));
                    self.request_kill();
                }
            },
            Some("error") => {
                let code = event.get("code").and_then(Value::as_str).unwrap_or("BOOT_FAILED");
                let message = event.get("message").and_then(Value::as_str).unwrap_or_default();
                *failure = Some((contract_code(code, message).to_string(), message.to_string()));
            }
            Some("admin-token") => {
                let id = event.get("id").and_then(Value::as_str).unwrap_or_default();
                let reply = match (event.get("token").and_then(Value::as_str), event.get("admin")) {
                    (Some(token), Some(admin)) => Ok((token.to_string(), admin.clone())),
                    _ => Err("admin-token 응답을 읽지 못했습니다".to_string()),
                };
                if let Ok((_, admin)) = &reply {
                    if let Ok(mut current) = self.current.lock() {
                        current.admin = Some(admin.clone());
                    }
                }
                self.answer(id, reply);
            }
            Some("command-error") => {
                let id = event.get("id").and_then(Value::as_str).unwrap_or_default();
                let message = event.get("message").and_then(Value::as_str).unwrap_or_default();
                self.answer(id, Err(message.to_string()));
            }
            _ => {}
        }
    }

    fn answer(&self, id: &str, reply: Result<(String, Value), String>) {
        let waiter = self.waiters.lock().ok().and_then(|mut map| map.remove(id));
        if let Some(tx) = waiter {
            let _ = tx.send(reply);
        }
    }

    fn on_exit(
        &self,
        exit: Option<i32>,
        settled: Option<oneshot::Sender<Result<Ready, StartError>>>,
        failure: Option<(String, String)>,
    ) {
        let was_running = {
            let mut current = self.current.lock().expect("standalone lock");
            let was_running = current.ready.is_some();
            *current = Current::default();
            was_running
        };
        if let Ok(mut map) = self.waiters.lock() {
            map.clear();
        }
        if let Some(tx) = settled {
            // Never got as far as `ready`.
            let (code, message) = failure.unwrap_or_else(|| {
                (
                    "BOOT_FAILED".to_string(),
                    format!("서버가 시작 중에 종료되었습니다 (exit {})", exit_text(exit)),
                )
            });
            self.status.send_replace(if self.stopping.load(Ordering::SeqCst) {
                Status::Stopped
            } else {
                Status::Failed {
                    code: code.clone(),
                    message: message.clone(),
                }
            });
            let _ = tx.send(Err(StartError { code, message }));
            return;
        }
        let next = if self.stopping.load(Ordering::SeqCst) || !was_running {
            Status::Stopped
        } else {
            Status::Crashed {
                message: format!("서버가 예기치 않게 종료되었습니다 (exit {})", exit_text(exit)),
            }
        };
        self.status.send_replace(next);
    }

    fn request_kill(&self) {
        if let Some(kill) = self.current.lock().ok().and_then(|c| c.kill.clone()) {
            let _ = kill.try_send(());
        }
    }

    async fn send(&self, line: Value) -> Result<(), String> {
        let _guard = self.stdin_lock.lock().await;
        // Taken out for the write: the guard on `current` cannot be held across an await.
        let stdin = self.current.lock().ok().and_then(|mut c| c.stdin.take());
        let Some(mut stdin) = stdin else {
            return Err("서버가 실행 중이 아닙니다".to_string());
        };
        let result = async {
            stdin.write_all(format!("{line}\n").as_bytes()).await?;
            stdin.flush().await
        }
        .await;
        if let Ok(mut current) = self.current.lock() {
            // Not if a restart has put its own there meanwhile.
            if current.stdin.is_none() {
                current.stdin = Some(stdin);
            }
        }
        result.map_err(|e| e.to_string())
    }

    /// A fresh token from the server itself. For a token the server has revoked: the app's copy of
    /// `tokenVersion` is stale then, and only the server knows the new one.
    pub async fn request_admin_token(&self) -> Result<String, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst).to_string();
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.waiters.lock() {
            map.insert(id.clone(), tx);
        }
        if let Err(e) = self.send(json!({ "cmd": "admin-token", "id": id })).await {
            self.answer(&id, Err(e));
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply.map(|(token, _)| token),
            Ok(Err(_)) => Err("서버가 응답하지 않았습니다".to_string()),
            Err(_) => {
                if let Ok(mut map) = self.waiters.lock() {
                    map.remove(&id);
                }
                Err("서버가 제한 시간 안에 응답하지 않았습니다".to_string())
            }
        }
    }

    /// Asks the server to stop and waits, killing it past the contract's deadline. Answers once the
    /// process is gone. Nothing running is not an error.
    pub async fn stop(&self) {
        let mut status = self.status.subscribe();
        if !matches!(*status.borrow(), Status::Running { .. } | Status::Starting { .. }) {
            return;
        }
        self.stopping.store(true, Ordering::SeqCst);
        self.status.send_replace(Status::Stopping);
        if self.send(json!({ "cmd": "stop" })).await.is_err() {
            self.request_kill();
        }
        let gone = |s: &Status| !matches!(s, Status::Stopping);
        if tokio::time::timeout(STOP_TIMEOUT, status.wait_for(gone)).await.is_err() {
            eprintln!("[standalone] 서버가 제때 종료되지 않아 강제로 끝냅니다");
            self.request_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), status.wait_for(gone)).await;
        }
    }
}

fn exit_text(exit: Option<i32>) -> String {
    exit.map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for `start.js`: `/bin/sh <script>` speaking the same stdout and stdin lines.
    fn fake(dir: &std::path::Path, body: &str) -> ServerSpec {
        let script = dir.join("fake.sh");
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        ServerSpec {
            node: "/bin/sh".into(),
            script,
            data_dir: dir.join("data"),
            jwt_secret: "app-secret-that-is-long-enough-for-tests".into(),
            first_run: None,
            port: None,
        }
    }

    const READY: &str = r#"{"event":"ready","contract":1,"version":"0.1.0","origin":"http://127.0.0.1:23456","port":23456,"portChanged":false,"pid":1,"dataDir":"/d","logFile":"/l","firstRun":true,"admin":{"sub":"me@standalone.local","name":"Me","email":"me@standalone.local","tokenVersion":3},"org":{"id":"o","slug":"local"}}"#;

    fn ready_then(rest: &str) -> String {
        format!("#!/bin/sh\necho '{READY}'\n{rest}\n")
    }

    /// Reads stdin until the app says stop, then says `stopped`.
    const SERVES: &str = r#"
while read -r line; do
  case "$line" in
    *'"cmd":"stop"'*) echo '{"event":"stopped","reason":"stdin stop","stopMs":1}'; exit 0 ;;
    *'admin-token'*) id=$(printf '%s' "$line" | sed 's/.*"id":"\([^"]*\)".*/\1/')
      echo "{\"event\":\"admin-token\",\"id\":\"$id\",\"token\":\"tok-from-server\",\"admin\":{\"sub\":\"me@standalone.local\",\"tokenVersion\":4}}" ;;
  esac
done
"#;

    #[tokio::test]
    async fn a_missing_runtime_from_the_first_package_reads_as_the_contract_code() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let script = r#"#!/bin/sh
echo '{"event":"error","code":"BOOT_FAILED","message":"Postgres init script failed (code: 3221225781, signal: null). ERROR OUTPUT: "}'
exit 1
"#;
        let error = sup.start(fake(dir.path(), script)).await.unwrap_err();
        assert_eq!(error.code, "PG_DLL_MISSING");
    }

    #[tokio::test]
    async fn ready_stop_and_token() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let ready = sup.start(fake(dir.path(), &ready_then(SERVES))).await.unwrap();
        assert_eq!(ready.origin, "http://127.0.0.1:23456");
        assert_eq!(ready.admin["tokenVersion"], 3);
        assert!(matches!(sup.status(), Status::Running { .. }));
        assert!(sup.is_origin("http://127.0.0.1:23456"));
        assert!(!sup.is_origin("http://127.0.0.1:1"));

        let token = sup.sign_token().unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(claims["sub"], "me@standalone.local");
        assert_eq!(claims["tokenVersion"], 3);
        assert_eq!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(), TOKEN_TTL_SECS);

        sup.stop().await;
        assert_eq!(sup.status(), Status::Stopped);
        assert!(!sup.is_origin("http://127.0.0.1:23456"), "a stopped server is nobody's origin");
        assert_eq!(sup.sign_token(), None, "and signs nothing");
    }

    #[tokio::test]
    async fn a_revoked_token_is_renewed_through_stdin_and_later_signatures_follow() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        sup.start(fake(dir.path(), &ready_then(SERVES))).await.unwrap();
        assert_eq!(sup.request_admin_token().await.as_deref(), Ok("tok-from-server"));
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD.decode(sup.sign_token().unwrap().split('.').nth(1).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(claims["tokenVersion"], 4, "the server's new tokenVersion is kept");
        sup.stop().await;
    }

    /// The published app knows no `progress` event, and a package must run under it unchanged.
    #[tokio::test]
    async fn a_progress_line_does_not_get_in_the_way_of_ready() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let script = format!(
            "#!/bin/sh\necho '{{\"event\":\"progress\",\"stage\":\"db-start\"}}'\necho '{{\"event\":\"not-yet-invented\"}}'\necho '{READY}'\n{SERVES}\n"
        );
        let ready = sup.start(fake(dir.path(), &script)).await.unwrap();
        assert_eq!(ready.port, 23456);
        assert!(matches!(sup.status(), Status::Running { .. }));
        sup.stop().await;
    }

    /// A server that says a stage and then waits for the test to let it go on.
    fn says_stages_then_waits(stages: &[&str]) -> String {
        let lines: String = stages
            .iter()
            .map(|stage| format!("echo '{{\"event\":\"progress\",\"stage\":\"{stage}\"}}'\n"))
            .collect();
        format!("#!/bin/sh\n{lines}read -r line\necho '{READY}'\n{SERVES}\n")
    }

    #[tokio::test]
    async fn the_latest_stage_is_what_the_page_reads_while_starting() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let mut changed = sup.subscribe();
        let spec = fake(dir.path(), &says_stages_then_waits(&["db-init", "db-start"]));
        let starting = Arc::clone(&sup);
        let start = tokio::spawn(async move { starting.start(spec).await });

        let stage = |s: &Status| matches!(s, Status::Starting { stage: Some(stage) } if stage == "db-start");
        tokio::time::timeout(Duration::from_secs(5), changed.wait_for(stage)).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(sup.status()).unwrap(),
            json!({ "state": "starting", "stage": "db-start" }),
            "what the page polls"
        );

        sup.send(json!({ "cmd": "go on" })).await.unwrap();
        start.await.unwrap().unwrap();
        assert!(matches!(sup.status(), Status::Running { .. }), "ready replaces the stage");
        sup.stop().await;
    }

    /// Package 0.1.0 says nothing until `ready`, so the page has only its general message to show.
    #[tokio::test]
    async fn a_package_without_stages_stays_starting_with_no_stage() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let mut changed = sup.subscribe();
        let spec = fake(dir.path(), &says_stages_then_waits(&[]));
        let starting = Arc::clone(&sup);
        let start = tokio::spawn(async move { starting.start(spec).await });

        let is_starting = |s: &Status| matches!(s, Status::Starting { .. });
        tokio::time::timeout(Duration::from_secs(5), changed.wait_for(is_starting)).await.unwrap().unwrap();
        assert_eq!(sup.status(), Status::Starting { stage: None });
        assert_eq!(
            serde_json::to_value(sup.status()).unwrap(),
            json!({ "state": "starting" }),
            "no stage key at all, as an app from before this sent"
        );

        sup.send(json!({ "cmd": "go on" })).await.unwrap();
        start.await.unwrap().unwrap();
        sup.stop().await;
    }

    /// A restart must not open on the stage the previous run ended at.
    #[tokio::test]
    async fn a_new_start_forgets_the_last_runs_stage() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let script = format!(
            "#!/bin/sh\necho '{{\"event\":\"progress\",\"stage\":\"listen\"}}'\necho '{{\"event\":\"error\",\"code\":\"BOOT_FAILED\",\"message\":\"nope\"}}'\nexit 1\n"
        );
        sup.start(fake(dir.path(), &script)).await.unwrap_err();
        assert!(matches!(sup.status(), Status::Failed { .. }), "the stage does not outlive the run");

        let mut changed = sup.subscribe();
        let spec = fake(dir.path(), &says_stages_then_waits(&[]));
        let starting = Arc::clone(&sup);
        let start = tokio::spawn(async move { starting.start(spec).await });
        let is_starting = |s: &Status| matches!(s, Status::Starting { .. });
        tokio::time::timeout(Duration::from_secs(5), changed.wait_for(is_starting)).await.unwrap().unwrap();
        assert_eq!(sup.status(), Status::Starting { stage: None });
        sup.send(json!({ "cmd": "go on" })).await.unwrap();
        start.await.unwrap().unwrap();
        sup.stop().await;
    }

    #[tokio::test]
    async fn a_late_stage_does_not_undo_a_stop() {
        let sup = Arc::new(Supervisor::new());
        sup.status.send_replace(Status::Stopping);
        sup.on_line(r#"{"event":"progress","stage":"listen"}"#, &mut None, &mut None);
        assert_eq!(sup.status(), Status::Stopping);
    }

    #[tokio::test]
    async fn a_boot_error_is_reported_with_its_contract_code() {
        for (code, exit) in [("LOCKED", 3), ("PORT_IN_USE", 4), ("DATA_TOO_NEW", 1)] {
            let dir = tempfile::tempdir().unwrap();
            let sup = Arc::new(Supervisor::new());
            let script = format!(
                "#!/bin/sh\necho '{{\"event\":\"error\",\"code\":\"{code}\",\"message\":\"nope\"}}'\nexit {exit}\n"
            );
            let err = sup.start(fake(dir.path(), &script)).await.unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(err.message, "nope");
            assert!(matches!(sup.status(), Status::Failed { code: c, .. } if c == code));
        }
    }

    #[tokio::test]
    async fn a_server_that_dies_before_ready_is_a_boot_failure_with_its_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let err = sup.start(fake(dir.path(), "#!/bin/sh\nexit 7\n")).await.unwrap_err();
        assert_eq!(err.code, "BOOT_FAILED");
        assert!(err.message.contains('7'), "{}", err.message);
    }

    #[tokio::test]
    async fn a_program_that_cannot_run_is_a_boot_failure() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let mut spec = fake(dir.path(), "");
        spec.node = dir.path().join("no-such-node");
        let err = sup.start(spec).await.unwrap_err();
        assert_eq!(err.code, "BOOT_FAILED");
        assert!(matches!(sup.status(), Status::Failed { .. }));
    }

    #[tokio::test]
    async fn dying_after_ready_is_a_crash_and_it_can_be_started_again() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        let mut changed = sup.subscribe();
        sup.start(fake(dir.path(), &ready_then("exit 9"))).await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(5),
            changed.wait_for(|s| matches!(s, Status::Crashed { .. })),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(sup.ready(), None);

        sup.start(fake(dir.path(), &ready_then(SERVES))).await.unwrap();
        assert!(matches!(sup.status(), Status::Running { .. }));
        sup.stop().await;
    }

    /// Security review S-24. The origin a `ready` line names is the one the app trusts with
    /// tokens and windows, so it has to be this machine's loopback at the port the line reports.
    #[tokio::test]
    async fn a_ready_line_whose_origin_is_not_the_loopback_at_its_port_is_a_boot_failure() {
        for origin in ["https://evil.example", "http://127.0.0.1:1", "http://localhost:23456", "http://127.0.0.1:23456/"] {
            let dir = tempfile::tempdir().unwrap();
            let line = READY.replace("http://127.0.0.1:23456", origin);
            let script = format!("#!/bin/sh\necho '{line}'\n{SERVES}\n");
            let sup = Arc::new(Supervisor::new());
            let error = sup.start(fake(dir.path(), &script)).await.unwrap_err();
            assert_eq!(error.code, "BOOT_FAILED", "{origin}");
            assert!(!sup.is_origin(origin), "{origin}");
            assert!(matches!(sup.status(), Status::Failed { .. }), "{origin}");
        }
    }

    /// Security review S-24. Only the start reads a `ready` line: a later one does not move the
    /// origin the app trusts.
    #[tokio::test]
    async fn a_second_ready_line_does_not_replace_the_origin() {
        let dir = tempfile::tempdir().unwrap();
        let later = READY.replace("23456", "40000");
        let script = format!("#!/bin/sh\necho '{READY}'\nsleep 0.2\necho '{later}'\n{SERVES}\n");
        let sup = Arc::new(Supervisor::new());
        sup.start(fake(dir.path(), &script)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(sup.is_origin("http://127.0.0.1:23456"));
        assert!(!sup.is_origin("http://127.0.0.1:40000"), "a late ready line moved the origin");
        assert_eq!(sup.status(), Status::Running { origin: "http://127.0.0.1:23456".into(), version: "0.1.0".into() });
        sup.stop().await;
    }

    /// Security review S-23. A server that has exited is nobody's origin at once — not after the
    /// two seconds the app spends reading what is left in its pipe (here held open by a child of
    /// its own).
    #[tokio::test]
    async fn a_server_that_died_is_not_the_origin_while_its_pipe_drains() {
        let dir = tempfile::tempdir().unwrap();
        let sup = Arc::new(Supervisor::new());
        sup.start(fake(dir.path(), &ready_then("sleep 5 &\nsleep 0.2\nexit 9"))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!sup.is_origin("http://127.0.0.1:23456"), "the dead server still counts as the origin");
        assert_eq!(sup.sign_token(), None);
    }

    #[tokio::test]
    async fn a_port_move_is_read_from_the_ready_line() {
        let dir = tempfile::tempdir().unwrap();
        let moved = READY.replace(r#""portChanged":false"#, r#""portChanged":true,"previousPort":20001"#);
        let script = format!("#!/bin/sh\necho '{moved}'\n{SERVES}\n");
        let sup = Arc::new(Supervisor::new());
        let ready = sup.start(fake(dir.path(), &script)).await.unwrap();
        assert!(ready.port_changed);
        assert_eq!(ready.previous_port, Some(20001));
        sup.stop().await;
    }

    #[tokio::test]
    async fn the_child_gets_a_cleared_environment_with_the_secret_and_the_contract_variables() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env");
        std::env::set_var("DATABASE_URL", "postgres://should-not-leak");
        let script = format!(
            "#!/bin/sh\nenv > '{}'\necho '{READY}'\n{SERVES}\n",
            out.display()
        );
        let mut spec = fake(dir.path(), &script);
        spec.first_run = Some(FirstRun {
            name: "홍길동".into(),
            org_name: "우리 회사".into(),
            email: Some("hong@example.com".into()),
            org_lang: Some("en".into()),
        });
        let sup = Arc::new(Supervisor::new());
        sup.start(spec.clone()).await.unwrap();
        sup.stop().await;
        std::env::remove_var("DATABASE_URL");

        let env = std::fs::read_to_string(&out).unwrap();
        assert!(!env.contains("DATABASE_URL"));
        assert!(env.contains(&format!("STANDALONE_JWT_SECRET={}", spec.jwt_secret)));
        assert!(env.contains("STANDALONE_CONTROL=stdin"));
        assert!(env.contains("RELAY_AGENT_ENABLED=true"), "api/src/config/relay.js wants exactly true");
        assert!(env.contains("STANDALONE_ADMIN_NAME=홍길동"));
        assert!(env.contains("STANDALONE_ORG_NAME=우리 회사"));
        assert!(env.contains("STANDALONE_ADMIN_EMAIL=hong@example.com"));
        assert!(env.contains("STANDALONE_ORG_LANG=en"));
    }

    #[tokio::test]
    async fn a_start_that_is_not_a_first_run_passes_no_account_values() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env");
        let script = format!("#!/bin/sh\nenv > '{}'\necho '{READY}'\n{SERVES}\n", out.display());
        let sup = Arc::new(Supervisor::new());
        sup.start(fake(dir.path(), &script)).await.unwrap();
        sup.stop().await;
        let env = std::fs::read_to_string(&out).unwrap();
        for name in ["STANDALONE_ADMIN_NAME", "STANDALONE_ORG_NAME", "STANDALONE_ADMIN_EMAIL", "STANDALONE_ORG_LANG"] {
            assert!(!env.contains(name), "{name}");
        }
    }

    #[test]
    fn the_signature_is_hmac_sha256_over_the_first_two_parts() {
        let token = sign_admin_token(&json!({ "sub": "u" }), "k", 1000).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let mut mac = Hmac::<Sha256>::new_from_slice(b"k").unwrap();
        mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
        assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap(), mac.finalize().into_bytes().to_vec());
        assert_eq!(
            URL_SAFE_NO_PAD.decode(parts[0]).unwrap(),
            br#"{"alg":"HS256","typ":"JWT"}"#.to_vec(),
        );
    }

    #[test]
    fn claims_that_are_not_an_object_sign_nothing() {
        assert_eq!(sign_admin_token(&Value::Null, "k", 1), None);
    }
}
