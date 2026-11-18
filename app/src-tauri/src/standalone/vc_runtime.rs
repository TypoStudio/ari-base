//! Microsoft's Visual C++ runtime, as a step of installing and starting (IST-86-5).
//!
//! The Windows PostgreSQL programs need it and its licence does not let us ship it, so the app fetches
//! Microsoft's own installer and runs it when the package reports it missing: after unpacking, and
//! before a start from the 단독버전 page. That page always shows the notice and the licence link beside
//! the action that leads here; the UAC prompt is the one elevation, and it is never silent.
//!
//! The network is not trusted for the content: every hop has to be https to a Microsoft host, and the
//! file runs only after its Authenticode signature verifies and names Microsoft Corporation. A hash
//! pin is not possible, because Microsoft moves this URL to each new version.
//!
//! The order of things lives in `install`, behind `InstallerSteps`, so it can be tested without Windows.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use reqwest::Url;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub const DOWNLOAD_URL: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";
pub const LICENSE_URL: &str = "https://visualstudio.microsoft.com/license-terms/vs2022-cruntime/";
/// What Windows must say signed the installer, as `CERT_NAME_SIMPLE_DISPLAY_TYPE` reads it.
pub const SIGNER: &str = "Microsoft Corporation";
/// The installer is about 25 MB.
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Two programs, each given up to a minute by `start.js`.
const CHECK_TIMEOUT: Duration = Duration::from_secs(130);
const INSTALLER_FILE: &str = "vc_redist.x64.exe";

/// How the installer is told to run: a progress bar, no questions, and no restart behind the user's back.
#[cfg(windows)]
const INSTALLER_ARGS: &str = "/install /passive /norestart";

const ERROR_SUCCESS: u32 = 0;
/// The user pressed cancel in the installer's window.
const ERROR_INSTALL_USEREXIT: u32 = 1602;
const ERROR_INSTALL_ALREADY_RUNNING: u32 = 1618;
/// A newer version is already there, which is all that was needed.
const ERROR_PRODUCT_VERSION: u32 = 1638;
const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuntimePhase {
    Checking,
    Downloading,
    Verifying,
    Installing,
}

/// What the page shows while the install runs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RuntimeProgress {
    pub phase: RuntimePhase,
    pub done: u64,
    pub total: u64,
}

/// How the install ended, when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInstalled {
    pub restart_required: bool,
    /// Still not loadable: normal until the restart when `restart_required`.
    pub missing: bool,
}

/// Why the runtime is still in the way, for the retry card. Held by the app and replaced only by the
/// next outcome, so neither a poll nor a page state change can lose it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeProblem {
    pub code: String,
    pub detail: String,
}

/// What an outcome leaves for the page: nothing, or the reason to keep the card up.
pub fn problem_of(outcome: &Result<RuntimeInstalled, RuntimeError>) -> Option<RuntimeProblem> {
    match outcome {
        Ok(RuntimeInstalled { missing: false, .. }) => None,
        Ok(_) => Some(RuntimeProblem { code: "RUNTIME_RESTART_REQUIRED".to_string(), detail: String::new() }),
        Err(error) => Some(RuntimeProblem { code: error.code().to_string(), detail: error.detail() }),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeError {
    Offline(String),
    Download(String),
    RedirectRefused,
    TooLarge,
    /// Not signed, or not by Microsoft. The file has been deleted.
    NotVerified(String),
    /// The UAC prompt was declined.
    Declined,
    NotAdmin,
    /// The installer's own cancel button.
    Cancelled,
    AnotherInstallRunning,
    /// The installer ended with this code.
    InstallFailed(u32),
    /// It reported success and the programs still do not load.
    StillMissing,
    Other(String),
}

impl RuntimeError {
    pub fn code(&self) -> &'static str {
        match self {
            RuntimeError::Offline(_) => "OFFLINE",
            RuntimeError::Download(_) => "RUNTIME_DOWNLOAD_FAILED",
            RuntimeError::RedirectRefused => "REDIRECT_REFUSED",
            RuntimeError::TooLarge => "TOO_LARGE",
            RuntimeError::NotVerified(_) => "RUNTIME_NOT_VERIFIED",
            RuntimeError::Declined => "RUNTIME_DECLINED",
            RuntimeError::NotAdmin => "RUNTIME_NOT_ADMIN",
            RuntimeError::Cancelled => "RUNTIME_CANCELLED",
            RuntimeError::AnotherInstallRunning => "RUNTIME_INSTALL_BUSY",
            RuntimeError::InstallFailed(_) => "RUNTIME_INSTALL_FAILED",
            RuntimeError::StillMissing => "RUNTIME_STILL_MISSING",
            RuntimeError::Other(_) => "RUNTIME_ERROR",
        }
    }

    /// Details for the codes whose text the page cannot write by itself.
    pub fn detail(&self) -> String {
        match self {
            RuntimeError::Offline(d) | RuntimeError::Download(d) | RuntimeError::NotVerified(d) | RuntimeError::Other(d) => d.clone(),
            RuntimeError::InstallFailed(code) => code.to_string(),
            _ => String::new(),
        }
    }
}

/// The steps that touch the network, Windows and the package. Everything between them is `install`.
pub trait InstallerSteps {
    /// Proof the file was verified. `run` cannot be called without one, and on Windows it also keeps
    /// the file from being replaced between the check and the launch.
    type Verified: Send;

    fn download(&self, dest: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> impl Future<Output = Result<(), RuntimeError>> + Send;
    fn verify(&self, file: &Path) -> impl Future<Output = Result<Self::Verified, RuntimeError>> + Send;
    /// The installer's exit code.
    fn run(&self, verified: Self::Verified, file: &Path) -> impl Future<Output = Result<u32, RuntimeError>> + Send;
    fn still_missing(&self) -> impl Future<Output = bool> + Send;
}

/// Whether the code means the runtime is there now, and if a restart is owed.
fn restart_required(exit_code: u32) -> Result<bool, RuntimeError> {
    match exit_code {
        ERROR_SUCCESS | ERROR_PRODUCT_VERSION => Ok(false),
        ERROR_SUCCESS_REBOOT_REQUIRED => Ok(true),
        ERROR_INSTALL_USEREXIT => Err(RuntimeError::Cancelled),
        ERROR_INSTALL_ALREADY_RUNNING => Err(RuntimeError::AnotherInstallRunning),
        other => Err(RuntimeError::InstallFailed(other)),
    }
}

/// The step itself: asks the package, and fetches the runtime only if the answer is that it is missing.
pub async fn ensure<S>(steps: &S, dir: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<RuntimeInstalled, RuntimeError>
where
    S: InstallerSteps + Sync,
{
    progress(RuntimeProgress { phase: RuntimePhase::Checking, done: 0, total: 0 });
    if !steps.still_missing().await {
        return Ok(RuntimeInstalled { restart_required: false, missing: false });
    }
    install(steps, dir, progress).await
}

/// Downloads, verifies, runs, asks again, and leaves no installer behind however it ended.
pub async fn install<S>(steps: &S, dir: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<RuntimeInstalled, RuntimeError>
where
    S: InstallerSteps + Sync,
{
    tokio::fs::create_dir_all(dir).await.map_err(|e| RuntimeError::Other(e.to_string()))?;
    let file = dir.join(INSTALLER_FILE);
    let result = fetch_and_run(steps, &file, progress).await;
    let _ = tokio::fs::remove_file(&file).await;
    let _ = tokio::fs::remove_dir(dir).await;
    result
}

async fn fetch_and_run<S>(steps: &S, file: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<RuntimeInstalled, RuntimeError>
where
    S: InstallerSteps + Sync,
{
    steps.download(file, progress).await?;
    progress(RuntimeProgress { phase: RuntimePhase::Verifying, done: 0, total: 0 });
    let verified = steps.verify(file).await?;
    progress(RuntimeProgress { phase: RuntimePhase::Installing, done: 0, total: 0 });
    let restart_required = restart_required(steps.run(verified, file).await?)?;
    let missing = steps.still_missing().await;
    if missing && !restart_required {
        return Err(RuntimeError::StillMissing);
    }
    Ok(RuntimeInstalled { restart_required, missing })
}

/// https to Microsoft's download hosts, the only places this chain goes: `aka.ms` answers with a
/// redirect to `download.visualstudio.microsoft.com`. `test_origin` is exactly one server, for tests.
fn is_allowed(url: &Url, test_origin: Option<&str>) -> bool {
    if test_origin.is_some_and(|origin| url.origin().ascii_serialization() == origin) {
        return true;
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    url.scheme() == "https"
        && (host == "aka.ms" || host == "download.microsoft.com" || host.ends_with(".visualstudio.microsoft.com"))
}

fn network_error(e: reqwest::Error) -> RuntimeError {
    if e.is_redirect() {
        RuntimeError::RedirectRefused
    } else if e.is_connect() || e.is_timeout() {
        RuntimeError::Offline(e.to_string())
    } else {
        RuntimeError::Download(e.to_string())
    }
}

/// Fetches the installer.
pub struct Downloader {
    url: String,
    client: reqwest::Client,
}

impl Downloader {
    pub fn new(url: &str) -> Result<Self, RuntimeError> {
        let parsed = Url::parse(url).map_err(|e| RuntimeError::Download(e.to_string()))?;
        let test_origin = (url != DOWNLOAD_URL).then(|| parsed.origin().ascii_serialization());
        if !is_allowed(&parsed, test_origin.as_deref()) {
            return Err(RuntimeError::RedirectRefused);
        }
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if is_allowed(attempt.url(), test_origin.as_deref()) {
                attempt.follow()
            } else {
                attempt.error("redirect to a host that is not allowed")
            }
        });
        let client = crate::http::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .redirect(policy)
            .build()
            .map_err(|e| RuntimeError::Download(e.to_string()))?;
        Ok(Downloader { url: url.to_string(), client })
    }

    pub async fn download(&self, dest: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<(), RuntimeError> {
        let mut response = self.client.get(&self.url).send().await.map_err(network_error)?;
        if !response.status().is_success() {
            return Err(RuntimeError::Download(format!("HTTP {}", response.status())));
        }
        let total = response.content_length().unwrap_or(0);
        if total > MAX_INSTALLER_BYTES {
            return Err(RuntimeError::TooLarge);
        }
        let mut file = tokio::fs::File::create(dest).await.map_err(|e| RuntimeError::Download(e.to_string()))?;
        let mut done = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            done += chunk.len() as u64;
            if done > MAX_INSTALLER_BYTES {
                return Err(RuntimeError::TooLarge);
            }
            file.write_all(&chunk).await.map_err(|e| RuntimeError::Download(e.to_string()))?;
            progress(RuntimeProgress { phase: RuntimePhase::Downloading, done, total });
        }
        file.flush().await.map_err(|e| RuntimeError::Download(e.to_string()))
    }
}

/// Run from the package's server folder, so it finds Postgres where `start.js` does. Carried here
/// rather than asked of `start.js`: package 0.1.0 has no such question and would answer with a config
/// error, read as "nothing is missing".
const RUNTIME_PROBE: &str = concat!(
    r#"import("node:child_process").then(({ spawnSync }) => "#,
    r#"import(`@embedded-postgres/${process.platform === "win32" ? "windows" : process.platform}-${process.arch}`).then(({ pg_ctl, initdb }) => { "#,
    r#"const missing = [pg_ctl, initdb].some((p) => spawnSync(p, ["--version"], { stdio: "ignore", windowsHide: true, timeout: 60000 }).status === 0xc0000135); "#,
    r#"console.log(JSON.stringify({ event: "runtime", missing })); }));"#,
);

/// Asks the package's programs whether they load. Through its `node`, not directly: a program that
/// cannot find a DLL raises a blocking dialog unless its parent turned that off, and Node does.
/// False when it cannot tell: the start will say.
pub async fn package_says_missing(node: &Path, script: &Path, inherited: &[&str]) -> bool {
    run_probe(node, script, inherited, RUNTIME_PROBE).await
}

async fn run_probe(node: &Path, script: &Path, inherited: &[&str], probe: &str) -> bool {
    let mut command = Command::new(node);
    command
        .arg("-e")
        .arg(probe)
        .current_dir(script.parent().unwrap_or(Path::new(".")))
        .env_clear()
        .envs(inherited.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    match tokio::time::timeout(CHECK_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => says_missing(&String::from_utf8_lossy(&output.stdout)),
        _ => false,
    }
}

fn says_missing(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|event| event["event"] == "runtime" && event["missing"] == true)
    })
}

/// Where the installer waits while it is in use: under the app's own data, deleted right after.
pub fn download_dir(root: &Path) -> PathBuf {
    root.join("runtime-download")
}

#[cfg(windows)]
pub struct WindowsSteps {
    downloader: Downloader,
    node: PathBuf,
    script: PathBuf,
    inherited: &'static [&'static str],
}

#[cfg(windows)]
impl WindowsSteps {
    pub fn new(node: PathBuf, script: PathBuf, inherited: &'static [&'static str]) -> Result<Self, RuntimeError> {
        Ok(WindowsSteps { downloader: Downloader::new(DOWNLOAD_URL)?, node, script, inherited })
    }
}

#[cfg(windows)]
impl InstallerSteps for WindowsSteps {
    type Verified = super::vc_runtime_win::LockedFile;

    async fn download(&self, dest: &Path, progress: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<(), RuntimeError> {
        self.downloader.download(dest, progress).await
    }

    async fn verify(&self, file: &Path) -> Result<Self::Verified, RuntimeError> {
        let file = file.to_path_buf();
        tokio::task::spawn_blocking(move || super::vc_runtime_win::verify_signed_by(&file, SIGNER))
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?
            .map_err(RuntimeError::NotVerified)
    }

    async fn run(&self, verified: Self::Verified, file: &Path) -> Result<u32, RuntimeError> {
        use super::vc_runtime_win::{run_elevated, ElevatedError};
        let file = file.to_path_buf();
        let outcome = tokio::task::spawn_blocking(move || {
            let code = run_elevated(&file, INSTALLER_ARGS);
            drop(verified);
            code
        })
        .await
        .map_err(|e| RuntimeError::Other(e.to_string()))?;
        outcome.map_err(|e| match e {
            ElevatedError::Declined => RuntimeError::Declined,
            ElevatedError::NotAdmin => RuntimeError::NotAdmin,
            ElevatedError::Other(detail) => RuntimeError::Other(detail),
        })
    }

    async fn still_missing(&self) -> bool {
        package_says_missing(&self.node, &self.script, self.inherited).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::commands::{note_runtime_check, note_runtime_failure, package_then_runtime, settle_runtime, view_of};
    use super::super::package::Layout;
    use super::super::server::StartError;
    use super::super::{SharedStandalone, Standalone};
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct Fake {
        download_error: Option<RuntimeError>,
        verify_error: Option<RuntimeError>,
        run: Option<Result<u32, RuntimeError>>,
        missing_before: bool,
        missing_after: bool,
        ran: AtomicBool,
        rechecked: AtomicBool,
        file_seen_by_run: Mutex<Option<bool>>,
    }

    struct Token;

    impl InstallerSteps for Fake {
        type Verified = Token;

        async fn download(&self, dest: &Path, _: &(dyn Fn(RuntimeProgress) + Send + Sync)) -> Result<(), RuntimeError> {
            if let Some(error) = &self.download_error {
                return Err(error.clone());
            }
            std::fs::write(dest, b"installer").unwrap();
            Ok(())
        }

        async fn verify(&self, _: &Path) -> Result<Token, RuntimeError> {
            match &self.verify_error {
                Some(error) => Err(error.clone()),
                None => Ok(Token),
            }
        }

        async fn run(&self, _: Token, file: &Path) -> Result<u32, RuntimeError> {
            self.ran.store(true, Ordering::SeqCst);
            *self.file_seen_by_run.lock().unwrap() = Some(file.exists());
            self.run.clone().unwrap_or(Ok(0))
        }

        async fn still_missing(&self) -> bool {
            self.rechecked.store(true, Ordering::SeqCst);
            if self.ran.load(Ordering::SeqCst) {
                self.missing_after
            } else {
                self.missing_before
            }
        }
    }

    async fn run_install(fake: &Fake, dir: &Path) -> (Result<RuntimeInstalled, RuntimeError>, Vec<RuntimePhase>) {
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = phases.clone();
        let result = install(fake, &dir.join("dl"), &move |p| seen.lock().unwrap().push(p.phase)).await;
        assert!(!dir.join("dl").exists(), "the installer and its folder are gone");
        let phases = phases.lock().unwrap().clone();
        (result, phases)
    }

    #[tokio::test]
    async fn verifies_before_it_runs_then_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let (result, phases) = run_install(&fake, dir.path()).await;
        assert_eq!(result, Ok(RuntimeInstalled { restart_required: false, missing: false }));
        assert_eq!(phases, [RuntimePhase::Verifying, RuntimePhase::Installing]);
        assert_eq!(*fake.file_seen_by_run.lock().unwrap(), Some(true));
        assert!(fake.rechecked.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_file_that_fails_verification_never_runs_and_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { verify_error: Some(RuntimeError::NotVerified("Someone Else".into())), ..Fake::default() };
        let (result, _) = run_install(&fake, dir.path()).await;
        assert_eq!(result.unwrap_err().code(), "RUNTIME_NOT_VERIFIED");
        assert!(!fake.ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_failed_download_goes_no_further() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { download_error: Some(RuntimeError::TooLarge), ..Fake::default() };
        let (result, _) = run_install(&fake, dir.path()).await;
        assert_eq!(result, Err(RuntimeError::TooLarge));
        assert!(!fake.ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_newer_version_already_installed_is_success() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { run: Some(Ok(1638)), ..Fake::default() };
        let (result, _) = run_install(&fake, dir.path()).await;
        assert_eq!(result, Ok(RuntimeInstalled { restart_required: false, missing: false }));
    }

    #[tokio::test]
    async fn a_reboot_is_reported_even_while_the_programs_still_do_not_load() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { run: Some(Ok(3010)), missing_after: true, ..Fake::default() };
        let (result, _) = run_install(&fake, dir.path()).await;
        assert_eq!(result, Ok(RuntimeInstalled { restart_required: true, missing: true }));
    }

    #[tokio::test]
    async fn success_with_programs_still_failing_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { missing_after: true, ..Fake::default() };
        let (result, _) = run_install(&fake, dir.path()).await;
        assert_eq!(result, Err(RuntimeError::StillMissing));
    }

    #[tokio::test]
    async fn declined_and_not_admin_end_without_asking_again() {
        for error in [RuntimeError::Declined, RuntimeError::NotAdmin] {
            let dir = tempfile::tempdir().unwrap();
            let fake = Fake { run: Some(Err(error.clone())), ..Fake::default() };
            let (result, _) = run_install(&fake, dir.path()).await;
            assert_eq!(result, Err(error));
            assert!(!fake.rechecked.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn installer_exit_codes_mean_what_they_should() {
        assert_eq!(restart_required(0), Ok(false));
        assert_eq!(restart_required(1638), Ok(false));
        assert_eq!(restart_required(3010), Ok(true));
        assert_eq!(restart_required(1602), Err(RuntimeError::Cancelled));
        assert_eq!(restart_required(1618), Err(RuntimeError::AnotherInstallRunning));
        assert_eq!(restart_required(5100), Err(RuntimeError::InstallFailed(5100)));
    }

    #[test]
    fn only_https_to_microsoft_download_hosts() {
        let ok = |u: &str| is_allowed(&Url::parse(u).unwrap(), None);
        assert!(ok(DOWNLOAD_URL));
        assert!(ok("https://download.visualstudio.microsoft.com/download/pr/x/VC_redist.x64.exe"));
        assert!(ok("https://download.microsoft.com/x.exe"));
        assert!(!ok("http://aka.ms/vs/17/release/vc_redist.x64.exe"));
        assert!(!ok("https://aka.ms.evil.example/x.exe"));
        assert!(!ok("https://evilvisualstudio.microsoft.com/x.exe"));
        assert!(!ok("https://visualstudio.microsoft.com.evil.example/x.exe"));
        assert!(!ok("https://example.com/x.exe"));
    }

    #[test]
    fn reads_the_packages_answer() {
        assert!(says_missing("{\"event\":\"runtime\",\"missing\":true,\"url\":\"u\"}\n"));
        assert!(!says_missing("{\"event\":\"runtime\",\"missing\":false,\"url\":\"u\"}\n"));
        assert!(!says_missing("{\"event\":\"error\",\"code\":\"CONFIG\"}\nnot json\n"));
        assert!(!says_missing(""));
    }

    /// Answers each connection with the response for its path.
    async fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                let body = routes.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone());
                let reply = body.unwrap_or_else(|| b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
                let _ = socket.write_all(&reply).await;
                let _ = socket.shutdown().await;
            }
        });
        base
    }

    fn ok_body(body: &[u8]) -> Vec<u8> {
        let mut reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
        reply.extend_from_slice(body);
        reply
    }

    #[tokio::test]
    async fn downloads_to_the_file_with_progress() {
        let dir = tempfile::tempdir().unwrap();
        let base = serve(vec![("/vc.exe", ok_body(b"PE-bytes"))]).await;
        let dest = dir.path().join("vc.exe");
        let last = Arc::new(Mutex::new(None));
        let seen = last.clone();
        Downloader::new(&format!("{base}/vc.exe")).unwrap().download(&dest, &move |p| *seen.lock().unwrap() = Some(p)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"PE-bytes");
        assert_eq!(*last.lock().unwrap(), Some(RuntimeProgress { phase: RuntimePhase::Downloading, done: 8, total: 8 }));
    }

    #[tokio::test]
    async fn a_redirect_off_the_allowed_hosts_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let moved = b"HTTP/1.1 302 Found\r\nLocation: https://evil.example.com/x.exe\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let base = serve(vec![("/vc.exe", moved)]).await;
        let result = Downloader::new(&format!("{base}/vc.exe")).unwrap().download(&dir.path().join("x"), &|_| {}).await;
        assert_eq!(result, Err(RuntimeError::RedirectRefused));
    }

    #[tokio::test]
    async fn a_body_declared_over_the_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let huge = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", MAX_INSTALLER_BYTES + 1).into_bytes();
        let base = serve(vec![("/vc.exe", huge)]).await;
        let result = Downloader::new(&format!("{base}/vc.exe")).unwrap().download(&dir.path().join("x"), &|_| {}).await;
        assert_eq!(result, Err(RuntimeError::TooLarge));
    }

    #[tokio::test]
    async fn a_runtime_already_there_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = phases.clone();
        let result = ensure(&fake, &dir.path().join("dl"), &move |p| seen.lock().unwrap().push(p.phase)).await;
        assert_eq!(result, Ok(RuntimeInstalled { restart_required: false, missing: false }));
        assert_eq!(*phases.lock().unwrap(), [RuntimePhase::Checking]);
        assert!(!fake.ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_missing_runtime_is_fetched_after_asking() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { missing_before: true, ..Fake::default() };
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = phases.clone();
        let result = ensure(&fake, &dir.path().join("dl"), &move |p| seen.lock().unwrap().push(p.phase)).await;
        assert_eq!(result, Ok(RuntimeInstalled { restart_required: false, missing: false }));
        assert_eq!(*phases.lock().unwrap(), [RuntimePhase::Checking, RuntimePhase::Verifying, RuntimePhase::Installing]);
        assert!(fake.ran.load(Ordering::SeqCst));
    }

    fn state_in(dir: &Path) -> SharedStandalone {
        Arc::new(Standalone::new(Layout::new(dir.join("standalone"))))
    }

    #[tokio::test]
    async fn the_runtime_is_a_further_step_of_the_same_install() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        state.installing.store(true, Ordering::SeqCst);
        let order = Mutex::new(Vec::new());
        let package = async {
            order.lock().unwrap().push("package");
            Ok::<_, ()>(())
        };
        let runtime = async {
            order.lock().unwrap().push("runtime");
            assert!(state.installing.load(Ordering::SeqCst), "the page is still on the install");
            assert!(state.progress.lock().unwrap().is_none(), "the bar is the runtime's now");
            false
        };
        let (result, ready) = package_then_runtime(&state, package, runtime).await;
        assert_eq!(result, Ok(()));
        assert!(!ready);
        assert_eq!(*order.lock().unwrap(), ["package", "runtime"]);
        assert!(!state.installing.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_package_that_did_not_land_has_no_runtime_step() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        state.installing.store(true, Ordering::SeqCst);
        let ran = AtomicBool::new(false);
        let runtime = async {
            ran.store(true, Ordering::SeqCst);
            false
        };
        let (result, ready) = package_then_runtime(&state, async { Err::<(), _>("bad") }, runtime).await;
        assert_eq!(result, Err("bad"));
        assert!(ready, "nothing about the runtime stops the old server coming back");
        assert!(!ran.load(Ordering::SeqCst));
        assert!(!state.installing.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_failure_stays_on_the_page_until_an_outcome_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        let declined = Fake { missing_before: true, run: Some(Err(RuntimeError::Declined)), ..Fake::default() };
        assert!(!settle_runtime(&state, Ok(declined)).await);
        for _ in 0..3 {
            let view = view_of(&state);
            assert_eq!(view.runtime_problem.as_ref().map(|p| p.code.as_str()), Some("RUNTIME_DECLINED"), "every poll");
            assert_eq!(view.runtime_install, None, "the step is over");
        }

        note_runtime_check(&state, true);
        assert!(view_of(&state).runtime_problem.is_some(), "still missing, so the reason stands");

        let retried = Fake { missing_before: true, ..Fake::default() };
        assert!(settle_runtime(&state, Ok(retried)).await);
        assert_eq!(view_of(&state).runtime_problem, None);
    }

    #[tokio::test]
    async fn an_installer_that_could_not_be_prepared_keeps_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        assert!(!settle_runtime(&state, Err::<Fake, _>(RuntimeError::RedirectRefused)).await);
        assert_eq!(view_of(&state).runtime_problem.map(|p| p.code), Some("REDIRECT_REFUSED".to_string()));
    }

    #[tokio::test]
    async fn a_restart_owed_keeps_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        let fake = Fake { missing_before: true, run: Some(Ok(3010)), missing_after: true, ..Fake::default() };
        assert!(!settle_runtime(&state, Ok(fake)).await);
        assert_eq!(view_of(&state).runtime_problem.map(|p| p.code), Some("RUNTIME_RESTART_REQUIRED".to_string()));
    }

    #[tokio::test]
    async fn a_check_that_finds_it_clears_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        note_runtime_failure(&state, &StartError { code: "BOOT_FAILED".into(), message: "m".into() });
        assert_eq!(view_of(&state).runtime_problem, None, "only the runtime's own failure");
        note_runtime_failure(&state, &StartError { code: "PG_DLL_MISSING".into(), message: "m".into() });
        assert_eq!(view_of(&state).runtime_problem.map(|p| p.code), Some("PG_DLL_MISSING".to_string()));
        note_runtime_check(&state, false);
        assert_eq!(view_of(&state).runtime_problem, None);
    }

    /// A package-shaped folder whose Postgres programs are `pg_ctl` and `initdb` scripts.
    #[cfg(unix)]
    fn probe_package(dir: &Path, program: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let plat = format!("{}-{}", if cfg!(target_os = "macos") { "darwin" } else { "linux" }, if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" });
        let module = dir.join("server/node_modules/@embedded-postgres").join(plat);
        std::fs::create_dir_all(&module).unwrap();
        let bin = dir.join("pg");
        std::fs::write(&bin, program).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            module.join("index.js"),
            format!("exports.pg_ctl = {path:?}; exports.initdb = {path:?};\n", path = bin.display().to_string()),
        )
        .unwrap();
        dir.join("server/start.js")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_runs_the_packages_own_programs() {
        if std::process::Command::new("node").arg("-v").output().is_err() {
            return;
        }
        let node = Path::new("node");
        let dir = tempfile::tempdir().unwrap();
        // POSIX exit codes are one byte, so the test stands 7 in for 0xC0000135.
        let probe = RUNTIME_PROBE.replace("0xc0000135", "7");
        let script = probe_package(dir.path(), "#!/bin/sh\nexit 7\n");
        assert!(run_probe(node, &script, &["PATH"], &probe).await, "cannot load");
        let script = probe_package(dir.path(), "#!/bin/sh\n[ \"$1\" = --version ]\n");
        assert!(!run_probe(node, &script, &["PATH"], &probe).await, "loads");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_package_that_cannot_be_asked_is_not_called_missing() {
        if std::process::Command::new("node").arg("-v").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("server")).unwrap();
        assert!(!package_says_missing(Path::new("node"), &dir.path().join("server/start.js"), &["PATH"]).await);
    }
}
