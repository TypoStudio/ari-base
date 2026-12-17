//! Getting the Standalone package from its public release (design §6.4).
//!
//! What to fetch is decided here and not by any server: the manifest has a fixed name per platform
//! and the manifest names the archive by its file name alone. Every hop has to be https to GitHub, a
//! redirect anywhere else is refused, and the archive is bounded by the manifest and by an absolute
//! cap while it streams to a temp file.
//!
//! The network is not trusted for the content. The manifest is unsigned, but the minisign signature
//! over the archive must verify against the app's updater key before anything is unpacked, and the
//! manifest inside the signed archive has to agree with the one downloaded
//! (`package::replace_package`). So a forged manifest can at most offer an old signed package, which
//! is what the downgrade refusal is for.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::Url;

use crate::download::{self, DownloadError};

use super::package::{self, Layout, Manifest, PackageError, Phase, Progress, ChangelogEntry, SignatureCheck};

/// Where the packages are published.
pub const RELEASE_BASE: &str = concat!("https://github.com/", env!("BRAND_STANDALONE_REPO"), "/releases/latest/download");
/// Far above any real package, so a broken or hostile manifest cannot fill the disk.
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_ENTRIES: usize = 20;
const MAX_ENTRY_CHARS: usize = 4000;
/// Directional overrides, which can make displayed text read differently from what it is.
const BIDI_CONTROLS: [char; 9] = [
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Between chunks, so a slow connection can take as long as it needs and a dead one cannot.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// `RELEASE_BASE`, or in a debug build the test server named by `STANDALONE_RELEASE_BASE`.
pub fn release_base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("STANDALONE_RELEASE_BASE") {
        return base.trim_end_matches('/').to_string();
    }
    RELEASE_BASE.to_string()
}

/// This platform's manifest, next to the archive in the release.
pub fn manifest_name() -> String {
    let (platform, arch) = package::platform_here();
    format!("standalone-{platform}-{arch}.json")
}

fn is_github_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

/// Whether a request may go to `url`. `test_origin` is the debug override's server and nothing else.
fn is_allowed(url: &Url, test_origin: Option<&str>) -> bool {
    if test_origin == Some(url.origin().ascii_serialization().as_str()) {
        return true;
    }
    url.scheme() == "https" && url.host_str().is_some_and(is_github_host)
}

/// A file name to put after the base URL: one plain path segment.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn network_error(e: reqwest::Error) -> PackageError {
    if e.is_redirect() {
        PackageError::RedirectRefused
    } else if e.is_connect() || e.is_timeout() {
        PackageError::Offline(e.to_string())
    } else {
        PackageError::Download(e.to_string())
    }
}

/// One release location.
pub struct Release {
    base: String,
    client: reqwest::Client,
}

impl Release {
    pub fn new(base: &str) -> Result<Self, PackageError> {
        let base = base.trim_end_matches('/').to_string();
        let parsed = Url::parse(&base).map_err(|e| PackageError::Download(e.to_string()))?;
        // Anything but the published location is the debug override, allowed exactly that server.
        let test_origin = (base != RELEASE_BASE).then(|| parsed.origin().ascii_serialization());
        if !is_allowed(&parsed, test_origin.as_deref()) {
            return Err(PackageError::RedirectRefused);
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
            .map_err(|e| PackageError::Download(e.to_string()))?;
        Ok(Release { base, client })
    }

    /// GitHub's download host answers 502/503/504 in bursts, so those are asked again a few times.
    async fn get(&self, file: &str) -> Result<reqwest::Response, PackageError> {
        let url = format!("{}/{file}", self.base);
        let mut delays = download::RETRY_DELAYS.iter();
        loop {
            let response = self.client.get(&url).send().await.map_err(network_error)?;
            let status = response.status();
            let passing = matches!(status.as_u16(), 502..=504);
            match delays.next() {
                Some(delay) if passing => tokio::time::sleep(*delay).await,
                _ if status.is_success() => return Ok(response),
                _ if status == reqwest::StatusCode::NOT_FOUND => return Err(PackageError::NoRelease),
                _ => return Err(PackageError::Download(format!("HTTP {status}"))),
            }
        }
    }

    /// The release's manifest for this platform.
    pub async fn manifest(&self) -> Result<Manifest, PackageError> {
        let mut response = self.get(&manifest_name()).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_MANIFEST_BYTES {
                return Err(PackageError::TooLarge);
            }
        }
        serde_json::from_slice(&body).map_err(|e| PackageError::Unreadable(e.to_string()))
    }

    /// Streams the manifest's archive to `dest` (`download::fetch`), stopping as soon as it is more
    /// than promised. The signature and checksum are `package::verify_archive`'s.
    async fn download(&self, manifest: &Manifest, dest: &Path, job: &Job) -> Result<(), PackageError> {
        let info = manifest
            .archive
            .as_ref()
            .ok_or_else(|| PackageError::Unreadable("archive 항목이 없습니다".to_string()))?;
        if !is_plain_file_name(&info.file) {
            return Err(PackageError::Unreadable(format!("잘못된 파일 이름: {}", info.file)));
        }
        if info.size > MAX_ARCHIVE_BYTES {
            return Err(PackageError::TooLarge);
        }
        // Never resumed: a `.part` a crashed run left may be another release's archive.
        let _ = tokio::fs::remove_file(download::part_of(dest)).await;
        let pin = download::Pin { url: &format!("{}/{}", self.base, info.file), bytes: info.size, sha256: None };
        let mut progress = |done, total, _checking| (job.progress)(Progress { phase: Phase::Downloading, done, total });
        download::fetch(&self.client, &pin, dest, &job.cancel, &mut progress).await.map_err(|e| match e {
            DownloadError::Cancelled => PackageError::Cancelled,
            DownloadError::Refused => PackageError::RedirectRefused,
            DownloadError::Offline(e) => PackageError::Offline(e),
            DownloadError::Status(404) => PackageError::NoRelease,
            DownloadError::TooLarge => PackageError::TooLarge,
            DownloadError::SizeMismatch { expected, actual } => PackageError::SizeMismatch { expected, actual },
            other => PackageError::Download(other.to_string()),
        })
    }
}

/// What the release location last said. Kept whole, so what it means follows the installed version.
#[derive(Debug, Clone, Default)]
pub enum Checked {
    #[default]
    NotYet,
    Found(Box<Manifest>),
    NoRelease,
    Failed,
}

/// Asks for the manifest. Never an error: not being able to find out is an answer the page shows.
pub async fn check(release: &Release) -> Checked {
    match release.manifest().await {
        Ok(manifest) => Checked::Found(Box::new(manifest)),
        Err(PackageError::NoRelease) => Checked::NoRelease,
        Err(_) => Checked::Failed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReleaseState {
    NotChecked,
    Latest,
    Update,
    /// Published, and nothing is installed yet.
    Available,
    NoRelease,
    Unknown,
}

/// The page's view of the release.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub state: ReleaseState,
    pub latest_version: Option<String>,
    /// The archive's size, for the download button.
    pub download_size: Option<u64>,
    pub compatible: bool,
    /// What changed, as the 단독버전 page reads it.
    pub changelog: Vec<ChangelogEntry>,
}

/// Plain lines at a bounded length. The page renders text only; this is so an unsigned manifest
/// cannot fill the screen or smuggle in terminal or bidi controls.
fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !(c.is_control() || BIDI_CONTROLS.contains(c)))
        .take(MAX_ENTRY_CHARS)
        .collect()
}

/// The entries that are real versions, cleaned, newest first and bounded.
fn clean_changelog(entries: &[ChangelogEntry]) -> Vec<ChangelogEntry> {
    let mut kept: Vec<ChangelogEntry> = entries
        .iter()
        .filter(|entry| semver::Version::parse(&entry.version).is_ok())
        .take(MAX_ENTRIES)
        .map(|entry| ChangelogEntry {
            version: entry.version.clone(),
            ko: clean_text(&entry.ko),
            en: clean_text(&entry.en),
        })
        .filter(|entry| !entry.ko.trim().is_empty() || !entry.en.trim().is_empty())
        .collect();
    kept.sort_by(|a, b| {
        let version = |n: &ChangelogEntry| semver::Version::parse(&n.version).ok();
        version(b).cmp(&version(a))
    });
    kept
}

/// What to show: what changed since `installed` when the release is newer, otherwise the latest
/// version's own entry.
fn changelog_to_show(entries: &[ChangelogEntry], installed: Option<&str>, latest: &str) -> Vec<ChangelogEntry> {
    let cleaned = clean_changelog(entries);
    match installed.filter(|version| package::is_newer(latest, version)) {
        Some(version) => cleaned
            .into_iter()
            .filter(|entry| package::is_newer(&entry.version, version) && !package::is_newer(&entry.version, latest))
            .collect(),
        None => cleaned.into_iter().filter(|entry| entry.version == latest).collect(),
    }
}

/// What `checked` means to an install at `installed`.
pub fn release_info(checked: &Checked, installed: Option<&str>, app_version: &str) -> ReleaseInfo {
    let without = |state| ReleaseInfo { state, latest_version: None, download_size: None, compatible: true, changelog: Vec::new() };
    match checked {
        Checked::NotYet => without(ReleaseState::NotChecked),
        Checked::NoRelease => without(ReleaseState::NoRelease),
        Checked::Failed => without(ReleaseState::Unknown),
        Checked::Found(manifest) => ReleaseInfo {
            state: match installed {
                None => ReleaseState::Available,
                Some(version) if package::is_newer(&manifest.version, version) => ReleaseState::Update,
                Some(_) => ReleaseState::Latest,
            },
            latest_version: Some(manifest.version.clone()),
            download_size: manifest.archive.as_ref().map(|archive| archive.size),
            compatible: package::check_compatible(manifest, app_version).is_ok(),
            changelog: changelog_to_show(&manifest.changelog, installed, &manifest.version),
        },
    }
}

/// The lowest package version this build installs, on any computer (security review S-33): the
/// package last published when this app was built (`app/standalone-floor.json`, read by `build.rs`).
/// Part of the signed app, so a forged manifest cannot offer an older signed package even on a
/// first install, where `highest-version` does not exist yet. Empty before any package is published.
const BUILT_IN_FLOOR: &str = env!("ARI_STANDALONE_FLOOR");

/// [`BUILT_IN_FLOOR`], `None` when there is none.
pub fn built_in_floor() -> Option<String> {
    (!BUILT_IN_FLOOR.is_empty()).then(|| BUILT_IN_FLOOR.to_string())
}

/// What an install needs besides the release.
pub struct Job {
    pub layout: Layout,
    /// No package below this, whatever this computer has seen ([`built_in_floor`]).
    pub floor: Option<String>,
    pub app_version: String,
    /// The updater key, as `tauri.conf.json` holds it.
    pub public_key: String,
    pub progress: Arc<dyn Fn(Progress) + Send + Sync>,
    pub cancel: Arc<AtomicBool>,
}

/// Downloads and verifies the release's package, then runs `before_swap` (stop the server) and puts
/// it in place. Nothing before `before_swap` touches a running install, so any failure up to there
/// leaves it as it was. The temp file goes in every case.
pub async fn install_latest<F>(release: &Release, job: &Job, before_swap: F) -> Result<Manifest, PackageError>
where
    F: Future<Output = ()>,
{
    let temp = job.layout.download();
    let result = fetch_and_replace(release, job, &temp, before_swap).await;
    let _ = tokio::fs::remove_file(&temp).await;
    let _ = tokio::fs::remove_file(download::part_of(&temp)).await;
    result
}

async fn fetch_and_replace<F>(
    release: &Release,
    job: &Job,
    temp: &Path,
    before_swap: F,
) -> Result<Manifest, PackageError>
where
    F: Future<Output = ()>,
{
    let manifest = release.manifest().await?;
    package::check_compatible(&manifest, &job.app_version)?;
    // Not below what is installed, nor below anything a release ever installed here, even if the
    // package has since been deleted, nor below what was published when this app was built — the
    // one that holds on a first install (security review S-33). Before anything is downloaded.
    let floor = [
        package::installed_manifest(&job.layout).ok().map(|m| m.version),
        job.layout.highest_installed(),
        job.floor.clone(),
    ]
    .into_iter()
    .flatten()
    .reduce(|a, b| if package::is_newer(&b, &a) { b } else { a });
    if let Some(floor) = floor {
        if package::is_older(&manifest.version, &floor) {
            return Err(PackageError::Downgrade {
                floor,
                offered: manifest.version,
            });
        }
    }
    tokio::fs::create_dir_all(job.layout.root())
        .await
        .map_err(|e| PackageError::Download(e.to_string()))?;
    release.download(&manifest, temp, job).await?;

    let verified = {
        let (temp, manifest) = (temp.to_path_buf(), manifest.clone());
        let (app_version, public_key, progress) =
            (job.app_version.clone(), job.public_key.clone(), job.progress.clone());
        tokio::task::spawn_blocking(move || {
            package::verify_archive(
                &temp,
                &manifest,
                &app_version,
                SignatureCheck::Required { public_key: &public_key },
                &*progress,
            )
        })
        .await
        .map_err(|e| PackageError::Io(e.to_string()))?
    };
    verified?;

    before_swap.await;
    let (temp, manifest, layout, progress) =
        (temp.to_path_buf(), manifest.clone(), job.layout.clone(), job.progress.clone());
    let installed = tokio::task::spawn_blocking(move || package::replace_package(&temp, &manifest, &layout, &*progress))
        .await
        .map_err(|e| PackageError::Io(e.to_string()))??;
    if let Err(e) = job.layout.record_installed(&installed.version) {
        eprintln!("[standalone] 설치한 버전을 기록하지 못했습니다: {e}");
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::package::tests::{manifest as package_manifest, write_package};
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use std::collections::HashMap;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use tokio::io::AsyncReadExt;

    const APP: &str = "0.3.0";
    const ARCHIVE: &str = "pkg.tar.xz";

    struct Key {
        pair: minisign::KeyPair,
        public: String,
    }

    /// A throwaway key, encoded the way `tauri.conf.json` holds one.
    fn key() -> Key {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let public = STANDARD.encode(pair.pk.to_box().unwrap().to_string());
        Key { pair, public }
    }

    /// What `tauri signer sign` writes to a `.sig` file.
    fn sign(key: &Key, data: &[u8]) -> String {
        let signature =
            minisign::sign(Some(&key.pair.pk), &key.pair.sk, std::io::Cursor::new(data), None, None).unwrap();
        STANDARD.encode(signature.to_string())
    }

    #[derive(Clone)]
    struct Route {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    fn ok(body: Vec<u8>) -> Route {
        Route { status: 200, headers: vec![], body }
    }

    /// A release server: answers each path from the table, 404 for the rest, one request a connection.
    async fn serve(routes: HashMap<String, Route>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}/download", listener.local_addr().unwrap().port());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (routes, log) = (routes.clone(), log.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&head).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    log.lock().unwrap().push(path.clone());
                    let route = routes.get(&path).cloned().unwrap_or(Route {
                        status: 404,
                        headers: vec![],
                        body: b"Not Found".to_vec(),
                    });
                    let mut response = format!(
                        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                        route.status,
                        route.body.len()
                    );
                    for (name, value) in &route.headers {
                        response.push_str(&format!("{name}: {value}\r\n"));
                    }
                    response.push_str("\r\n");
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, response.as_bytes()).await;
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, &route.body).await;
                });
            }
        });
        (base, asked)
    }

    /// Answers one status per connection, in order, and says how many were asked for.
    async fn serve_statuses(statuses: Vec<u16>) -> (String, Arc<Mutex<usize>>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}/download", listener.local_addr().unwrap().port());
        let asked = Arc::new(Mutex::new(0usize));
        let count = asked.clone();
        tokio::spawn(async move {
            let mut statuses = statuses.into_iter();
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                *count.lock().unwrap() += 1;
                let status = statuses.next().unwrap_or(500);
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, reply.as_bytes()).await;
            }
        });
        (base, asked)
    }

    #[tokio::test]
    async fn a_gateway_error_is_asked_again_until_it_passes() {
        let (base, asked) = serve_statuses(vec![504, 502, 200]).await;
        let release = Release::new(&base).unwrap();
        assert!(release.get("x").await.is_ok());
        assert_eq!(*asked.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn a_gateway_error_that_does_not_pass_is_reported_after_the_retries() {
        let (base, asked) = serve_statuses(vec![504; 9]).await;
        let release = Release::new(&base).unwrap();
        let error = release.get("x").await.err().expect("still failing");
        assert!(matches!(error, PackageError::Download(ref text) if text.contains("504")), "{error:?}");
        assert_eq!(*asked.lock().unwrap(), 4);
    }

    #[tokio::test]
    async fn a_missing_file_is_not_asked_again() {
        let (base, asked) = serve_statuses(vec![404, 200]).await;
        let release = Release::new(&base).unwrap();
        assert!(matches!(release.get("x").await, Err(PackageError::NoRelease)));
        assert_eq!(*asked.lock().unwrap(), 1);
    }

    struct Asset {
        archive: Vec<u8>,
        manifest: Manifest,
    }

    /// A signed release of `version`, as `build-package.sh` would publish it.
    fn asset(dir: &Path, version: &str, key: &Key) -> Asset {
        let inner = Manifest { version: version.into(), ..package_manifest() };
        let (archive_path, manifest_path) = write_package(dir, &inner);
        let archive = std::fs::read(archive_path).unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&std::fs::read(manifest_path).unwrap()).unwrap();
        manifest.archive.as_mut().unwrap().file = ARCHIVE.into();
        manifest.signature = Some(sign(key, &archive));
        Asset { archive, manifest }
    }

    fn routes(asset: &Asset) -> HashMap<String, Route> {
        HashMap::from([
            (format!("/download/{}", manifest_name()), ok(serde_json::to_vec(&asset.manifest).unwrap())),
            (format!("/download/{ARCHIVE}"), ok(asset.archive.clone())),
        ])
    }

    struct Run {
        job: Job,
        phases: Arc<Mutex<Vec<Phase>>>,
    }

    fn run(root: &Path, key: &Key) -> Run {
        let phases = Arc::new(Mutex::new(Vec::new()));
        let log = phases.clone();
        Run {
            job: Job {
                layout: Layout::new(root.join("standalone")),
                floor: None,
                app_version: APP.into(),
                public_key: key.public.clone(),
                progress: Arc::new(move |p| log.lock().unwrap().push(p.phase)),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            phases,
        }
    }

    async fn install(base: &str, job: &Job) -> Result<Manifest, PackageError> {
        install_latest(&Release::new(base).unwrap(), job, async {}).await
    }

    fn assert_nothing_left(job: &Job) {
        assert!(!job.layout.is_installed(), "nothing installed");
        assert!(!job.layout.download().exists(), "the temp file is gone");
    }

    #[tokio::test]
    async fn a_signed_release_downloads_verifies_and_installs() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (base, _) = serve(routes(&asset(dir.path(), "0.1.0", &key))).await;
        let run = run(dir.path(), &key);
        let installed = install(&base, &run.job).await.unwrap();

        assert_eq!(installed.version, "0.1.0");
        assert!(run.job.layout.is_installed());
        assert!(!run.job.layout.download().exists(), "the temp file is gone");
        let phases = run.phases.lock().unwrap();
        for phase in [Phase::Downloading, Phase::Verifying, Phase::Unpacking] {
            assert!(phases.contains(&phase), "{phase:?}");
        }
    }

    /// A `.part` left by a run that crashed is not resumed: it may be another release's.
    #[tokio::test]
    async fn a_stale_part_is_not_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (base, _) = serve(routes(&asset(dir.path(), "0.1.0", &key))).await;
        let run = run(dir.path(), &key);
        std::fs::create_dir_all(run.job.layout.root()).unwrap();
        std::fs::write(download::part_of(&run.job.layout.download()), b"another release's first bytes").unwrap();
        assert_eq!(install(&base, &run.job).await.unwrap().version, "0.1.0");
        assert!(!download::part_of(&run.job.layout.download()).exists());
    }

    #[tokio::test]
    async fn no_release_yet_is_a_404_on_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (base, _) = serve(HashMap::new()).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::NoRelease);
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn a_release_with_a_missing_archive_also_reads_as_no_release() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut table = routes(&asset(dir.path(), "0.1.0", &key));
        table.remove(&format!("/download/{ARCHIVE}"));
        let (base, _) = serve(table).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::NoRelease);
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn an_unreachable_server_is_being_offline() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://127.0.0.1:{}/download", closed.local_addr().unwrap().port());
        drop(closed);
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "OFFLINE");
    }

    #[tokio::test]
    async fn a_wrong_checksum_is_refused_and_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.archive.as_mut().unwrap().sha256 = "0".repeat(64);
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "CHECKSUM_MISMATCH");
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn no_signature_is_no_install() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.signature = None;
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::SignatureMissing);
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn a_signature_from_another_key_is_no_install_and_the_server_is_left_running() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (key(), key());
        let (base, _) = serve(routes(&asset(dir.path(), "0.1.0", &theirs))).await;
        let run = run(dir.path(), &ours);
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let err = install_latest(&Release::new(&base).unwrap(), &run.job, async move {
            flag.store(true, Ordering::SeqCst);
        })
        .await
        .unwrap_err();
        assert_eq!(err.code(), "SIGNATURE_INVALID");
        assert!(!stopped.load(Ordering::SeqCst), "verified before anything is stopped");
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn a_signature_over_other_bytes_is_no_install() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.signature = Some(sign(&key, b"some other file"));
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "SIGNATURE_INVALID");
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn an_archive_longer_than_promised_is_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.archive.as_mut().unwrap().size -= 1;
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::TooLarge);
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn a_manifest_over_the_absolute_cap_is_not_even_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.archive.as_mut().unwrap().size = MAX_ARCHIVE_BYTES + 1;
        let (base, asked) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::TooLarge);
        assert!(!asked.lock().unwrap().iter().any(|p| p.ends_with(ARCHIVE)));
    }

    #[tokio::test]
    async fn an_oversized_manifest_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let table = HashMap::from([(format!("/download/{}", manifest_name()), ok(vec![b' '; MAX_MANIFEST_BYTES + 1]))]);
        let (base, _) = serve(table).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::TooLarge);
    }

    fn redirect(to: &str) -> Route {
        Route { status: 302, headers: vec![("Location".into(), to.into())], body: vec![] }
    }

    #[tokio::test]
    async fn a_redirect_to_a_foreign_host_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut table = routes(&asset(dir.path(), "0.1.0", &key));
        table.insert(format!("/download/{ARCHIVE}"), redirect("https://evil.example.com/pkg.tar.xz"));
        let (base, _) = serve(table).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::RedirectRefused);
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn an_allowed_redirect_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let release = asset(dir.path(), "0.1.0", &key);
        let mut table = routes(&release);
        table.insert("/storage/blob".into(), ok(release.archive.clone()));
        table.insert(format!("/download/{ARCHIVE}"), redirect("/storage/blob"));
        let (base, _) = serve(table).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap().version, "0.1.0");
    }

    #[test]
    fn only_https_to_github_is_allowed() {
        let allowed = |u: &str| is_allowed(&Url::parse(u).unwrap(), None);
        assert!(allowed("https://github.com/TypoStudio/x/releases/latest/download/a.json"));
        assert!(allowed("https://objects.githubusercontent.com/a"));
        assert!(allowed("https://release-assets.githubusercontent.com/a"));
        for bad in [
            "http://github.com/a",
            "https://github.com.evil.example/a",
            "https://evilgithubusercontent.com/a",
            "https://githubusercontent.com.evil.example/a",
            "https://example.com/a",
            "http://127.0.0.1:1/a",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
        assert!(is_allowed(&Url::parse("http://127.0.0.1:1/a").unwrap(), Some("http://127.0.0.1:1")));
    }

    #[test]
    fn the_published_location_passes_its_own_check() {
        assert!(Release::new(RELEASE_BASE).is_ok());
    }

    #[test]
    fn the_archive_is_named_by_a_plain_file_name_only() {
        assert!(is_plain_file_name("probe-standalone-0.1.0-darwin-arm64.tar.xz"));
        for bad in ["", "../evil", "a/b", "a\\b", ".hidden", "https://evil.example/x", "a?b"] {
            assert!(!is_plain_file_name(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_manifest_that_names_a_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.archive.as_mut().unwrap().file = "../../evil.tar.xz".into();
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "MANIFEST_UNREADABLE");
    }

    #[tokio::test]
    async fn a_package_for_another_app_version_says_so_before_downloading() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.app_version_range = ">=9.0.0 <10.0.0".into();
        let (base, asked) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "APP_VERSION_UNSUPPORTED");
        assert!(!asked.lock().unwrap().iter().any(|p| p.ends_with(ARCHIVE)));
    }

    #[tokio::test]
    async fn a_new_contract_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.run_contract += 1;
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "CONTRACT_UNSUPPORTED");
    }

    /// The unsigned manifest cannot relabel a signed archive.
    #[tokio::test]
    async fn a_manifest_that_disagrees_with_the_signed_archive_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.version = "9.9.9".into();
        let (base, _) = serve(routes(&release)).await;
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "NOT_A_PACKAGE");
        assert_nothing_left(&run.job);
    }

    #[tokio::test]
    async fn an_update_replaces_the_package_and_keeps_the_data() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (old_dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let run = run(dir.path(), &key);

        let (base, _) = serve(routes(&asset(old_dir.path(), "0.1.0", &key))).await;
        install(&base, &run.job).await.unwrap();
        let data = run.job.layout.data();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("server.json"), br#"{"port":20000}"#).unwrap();
        std::fs::write(data.join("db"), b"mine").unwrap();

        let (base, _) = serve(routes(&asset(new_dir.path(), "0.2.0", &key))).await;
        let order = Arc::new(Mutex::new(None));
        let (seen, layout) = (order.clone(), run.job.layout.clone());
        let updated = install_latest(&Release::new(&base).unwrap(), &run.job, async move {
            // The old package is still in place when the server is asked to stop.
            *seen.lock().unwrap() = package::installed_manifest(&layout).ok().map(|m| m.version);
        })
        .await
        .unwrap();

        assert_eq!(updated.version, "0.2.0");
        assert_eq!(order.lock().unwrap().as_deref(), Some("0.1.0"));
        assert_eq!(package::installed_manifest(&run.job.layout).unwrap().version, "0.2.0");
        assert_eq!(std::fs::read(data.join("db")).unwrap(), b"mine");
        assert_eq!(std::fs::read(data.join("server.json")).unwrap(), br#"{"port":20000}"#, "the port, and so the origin, is kept");
    }

    #[tokio::test]
    async fn a_downgrade_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (old_dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let run = run(dir.path(), &key);
        let (base, _) = serve(routes(&asset(new_dir.path(), "0.2.0", &key))).await;
        install(&base, &run.job).await.unwrap();

        let (base, _) = serve(routes(&asset(old_dir.path(), "0.1.0", &key))).await;
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "DOWNGRADE");
        assert_eq!(package::installed_manifest(&run.job.layout).unwrap().version, "0.2.0");

        // Security review S-33: deleting the package does not make the older one installable.
        package::delete_package(&run.job.layout).unwrap();
        assert_eq!(install(&base, &run.job).await.unwrap_err().code(), "DOWNGRADE");
        assert!(!run.job.layout.is_installed());
        let (base, _) = serve(routes(&asset(new_dir.path(), "0.2.0", &key))).await;
        install(&base, &run.job).await.expect("the same version again is fine");
    }

    /// Security review S-33, the first install: nothing on this computer has seen a release yet, and
    /// the floor this app was built with still refuses an older signed package — before downloading it.
    #[tokio::test]
    async fn the_built_in_floor_refuses_an_older_package_on_a_first_install() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (old_dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut run = run(dir.path(), &key);
        run.job.floor = Some("0.2.0".into());

        let (base, asked) = serve(routes(&asset(old_dir.path(), "0.1.0", &key))).await;
        let err = install(&base, &run.job).await.unwrap_err();
        assert_eq!(err.code(), "DOWNGRADE");
        assert!(err.to_string().contains("0.2.0"), "{err}");
        assert!(!asked.lock().unwrap().iter().any(|p| p.ends_with(ARCHIVE)), "the archive is not even fetched");
        assert!(!run.job.layout.is_installed());
        assert_eq!(run.job.layout.highest_installed(), None);

        let (base, _) = serve(routes(&asset(new_dir.path(), "0.2.0", &key))).await;
        install(&base, &run.job).await.expect("the floor itself installs");
        let later_dir = tempfile::tempdir().unwrap();
        let (base, _) = serve(routes(&asset(later_dir.path(), "0.10.0", &key))).await;
        install(&base, &run.job).await.expect("compared as versions, not text");
    }

    /// `build.rs` lets only `x.y.z` or nothing through; this build's value reads as one.
    #[test]
    fn the_built_in_floor_is_a_version_or_nothing() {
        assert!(built_in_floor().is_none_or(|v| semver::Version::parse(&v).is_ok()), "{BUILT_IN_FLOOR:?}");
    }

    #[tokio::test]
    async fn cancelling_stops_the_download_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let (base, _) = serve(routes(&asset(dir.path(), "0.1.0", &key))).await;
        let run = run(dir.path(), &key);
        run.job.cancel.store(true, Ordering::SeqCst);
        assert_eq!(install(&base, &run.job).await.unwrap_err(), PackageError::Cancelled);
        assert_nothing_left(&run.job);
    }

    fn entry(version: &str) -> ChangelogEntry {
        ChangelogEntry { version: version.into(), ko: format!("{version} 변경"), en: format!("{version} changes") }
    }

    fn found(version: &str, changelog: Vec<ChangelogEntry>) -> Checked {
        Checked::Found(Box::new(Manifest { version: version.into(), changelog, ..package_manifest() }))
    }

    #[test]
    fn the_state_follows_what_is_installed() {
        let info = |c: &Checked, v| release_info(c, v, APP).state;
        assert_eq!(info(&found("0.2.0", vec![]), Some("0.1.0")), ReleaseState::Update);
        assert_eq!(info(&found("0.1.0", vec![]), Some("0.1.0")), ReleaseState::Latest);
        assert_eq!(info(&found("0.1.0", vec![]), Some("0.2.0")), ReleaseState::Latest);
        assert_eq!(info(&found("0.1.0", vec![]), None), ReleaseState::Available);
        assert_eq!(info(&Checked::NoRelease, Some("0.1.0")), ReleaseState::NoRelease);
        assert_eq!(info(&Checked::Failed, None), ReleaseState::Unknown);
        assert_eq!(info(&Checked::NotYet, None), ReleaseState::NotChecked);
    }

    #[test]
    fn a_release_this_app_cannot_run_says_so() {
        let checked = Checked::Found(Box::new(Manifest {
            version: "0.2.0".into(),
            app_version_range: ">=9.0.0".into(),
            ..package_manifest()
        }));
        let info = release_info(&checked, Some("0.1.0"), APP);
        assert_eq!(info.state, ReleaseState::Update);
        assert!(!info.compatible);
    }

    #[test]
    fn an_update_shows_what_changed_since_the_installed_version() {
        let entries = vec![entry("0.3.0"), entry("0.2.0"), entry("0.1.0"), entry("0.0.9")];
        let info = release_info(&found("0.3.0", entries), Some("0.1.0"), APP);
        let versions: Vec<&str> = info.changelog.iter().map(|n| n.version.as_str()).collect();
        assert_eq!(versions, ["0.3.0", "0.2.0"]);
    }

    #[test]
    fn otherwise_only_the_latest_entry_is_shown() {
        let entries = vec![entry("0.3.0"), entry("0.2.0")];
        let versions = |info: ReleaseInfo| info.changelog.iter().map(|n| n.version.clone()).collect::<Vec<_>>();
        assert_eq!(versions(release_info(&found("0.3.0", entries.clone()), Some("0.3.0"), APP)), ["0.3.0"]);
        assert_eq!(versions(release_info(&found("0.3.0", entries), None, APP)), ["0.3.0"]);
    }

    #[test]
    fn changelog_entries_are_bounded_plain_text() {
        let long = ChangelogEntry { version: "0.3.0".into(), ko: "가".repeat(MAX_ENTRY_CHARS + 50), en: "ok\u{202E}\u{1b}[31m\nline".into() };
        let info = release_info(&found("0.3.0", vec![long]), None, APP);
        assert_eq!(info.changelog[0].ko.chars().count(), MAX_ENTRY_CHARS);
        assert_eq!(info.changelog[0].en, "ok[31m\nline", "controls go, line breaks stay");

        let many: Vec<ChangelogEntry> = (0..MAX_ENTRIES + 30).rev().map(|i| entry(&format!("1.0.{i}"))).collect();
        assert_eq!(clean_changelog(&many).len(), MAX_ENTRIES);

        let odd = vec![entry("not-a-version"), ChangelogEntry { version: "0.3.0".into(), ko: "  ".into(), en: String::new() }];
        assert!(clean_changelog(&odd).is_empty());
    }

    #[tokio::test]
    async fn the_changelog_comes_through_from_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.changelog = vec![entry("0.1.0")];
        let (base, _) = serve(routes(&release)).await;
        let checked = check(&Release::new(&base).unwrap()).await;
        let info = release_info(&checked, None, APP);
        assert_eq!(info.latest_version.as_deref(), Some("0.1.0"));
        assert_eq!(info.changelog, vec![entry("0.1.0")]);
        assert_eq!(info.download_size, Some(release.archive.len() as u64));
    }

    /// The manifest format's name for the changelog: the one key a manifest with entries has and one
    /// without has not.
    fn changelog_key(manifest: &Manifest) -> String {
        let without = serde_json::to_value(Manifest { changelog: Vec::new(), ..manifest.clone() }).unwrap();
        let with = serde_json::to_value(Manifest { changelog: vec![entry("0.1.0")], ..manifest.clone() }).unwrap();
        let added: Vec<&String> = with.as_object().unwrap().keys().filter(|k| !without.as_object().unwrap().contains_key(*k)).collect();
        assert_eq!(added.len(), 1, "{added:?}");
        added[0].clone()
    }

    #[tokio::test]
    async fn a_release_without_a_changelog_still_reads_and_installs() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let release = asset(dir.path(), "0.1.0", &key);
        let written = serde_json::to_value(&release.manifest).unwrap();
        assert!(!written.as_object().unwrap().contains_key(&changelog_key(&release.manifest)));
        let (base, _) = serve(routes(&release)).await;
        assert!(release_info(&check(&Release::new(&base).unwrap()).await, None, APP).changelog.is_empty());
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap().version, "0.1.0");
    }

    /// The changelog is decoration: a malformed one is dropped, and the install carries on.
    #[tokio::test]
    async fn a_malformed_changelog_does_not_stop_an_install() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let release = asset(dir.path(), "0.1.0", &key);
        let mut value = serde_json::to_value(&release.manifest).unwrap();
        value[changelog_key(&release.manifest)] = serde_json::json!("<script>alert(1)</script>");
        let mut table = routes(&release);
        table.insert(format!("/download/{}", manifest_name()), ok(serde_json::to_vec(&value).unwrap()));
        let (base, _) = serve(table).await;
        let info = release_info(&check(&Release::new(&base).unwrap()).await, None, APP);
        assert_eq!(info.state, ReleaseState::Available);
        assert!(info.changelog.is_empty());
        let run = run(dir.path(), &key);
        assert_eq!(install(&base, &run.job).await.unwrap().version, "0.1.0");
    }

    #[tokio::test]
    async fn an_oversized_manifest_reads_as_could_not_check() {
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut release = asset(dir.path(), "0.1.0", &key);
        release.manifest.changelog = vec![ChangelogEntry { version: "0.1.0".into(), ko: "가".repeat(MAX_MANIFEST_BYTES), en: String::new() }];
        let (base, _) = serve(routes(&release)).await;
        assert!(matches!(check(&Release::new(&base).unwrap()).await, Checked::Failed));
    }

    #[tokio::test]
    async fn no_release_and_no_network_are_different_answers() {
        let (base, _) = serve(HashMap::new()).await;
        assert!(matches!(check(&Release::new(&base).unwrap()).await, Checked::NoRelease));
        let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://127.0.0.1:{}/download", closed.local_addr().unwrap().port());
        drop(closed);
        assert!(matches!(check(&Release::new(&base).unwrap()).await, Checked::Failed));
    }

    #[test]
    fn the_asset_name_is_fixed_by_this_platform() {
        let (platform, arch) = package::platform_here();
        assert_eq!(manifest_name(), format!("standalone-{platform}-{arch}.json"));
    }
}
