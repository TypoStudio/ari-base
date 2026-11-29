//! Updating the app's own screens without reinstalling it (IST-86-7).
//!
//! The picker, settings, logs, confirm and Standalone pages are built into the executable. A signed
//! bundle can replace them: [`OverlayAssets`] serves it through Tauri's own asset hook, so the
//! origin stays `tauri://localhost` (`http://tauri.localhost` on Windows) and the capabilities, the
//! committed-origin gate and the configured CSP see no difference.
//!
//! ## What is trusted, and when
//!
//! The signature is the updater key's, the same trust root as an app update, and it is checked
//! every time a bundle is opened: at every launch as well as at download. Nothing is unpacked to
//! disk, so a bundle's file names only ever serve as lookup keys. Any failure means the embedded
//! screens and a line in the log, never a failed start.
//!
//! ## Which bundle applies
//!
//! `ui-version.json` (read by this file and by `scripts/build-ui-bundle.sh`) holds an `api`, the
//! native-command contract the screens need, and a `build` that only goes up. The same two numbers
//! travel inside the signed archive. A bundle is used only if its `api` equals this app's and its
//! `build` is above the embedded one, and downloaded only if its `build` is above anything already
//! here, so a replayed older bundle goes nowhere. When an app update embeds an equal or newer
//! screen, the stored bundle is stale and is deleted.
//!
//! A new bundle applies at the next launch. The check runs in Rust (`updater::run_check`), started
//! by a timer and by the native menu, so a signed bundle with a broken page can still be replaced
//! by publishing a newer one.
//!
//! ## A bundle that does not start
//!
//! Serving a page of a bundle leaves a `boot-pending` mark, and the page's first act once started is
//! `ui_booted`, which clears it. A mark still there at the next launch is a missed boot. One miss may
//! only be the app being quit or crashing during startup, so it is noted in `boot-missed` and the
//! build is tried again. A second miss in a row means that build never comes up: it is recorded in
//! `boot-failed` and the embedded screens are used until a newer build arrives. A boot clears the
//! miss, and storing a bundle clears all of them. The mark goes down only when a page is actually
//! served, because a login launch (`--background`) opens no window and proves nothing either way.
//!
//! The main window starts on the picker and a restored session navigates it away, which would take
//! the page with it before it could report. [`wait_for_first_page`] holds the restore back for that.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;
use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::{App, AppHandle, Assets, Manager, Runtime};

/// Under the identifier's data folder, beside `agent/`.
const UI_SUBDIR: &str = "ui";
pub(crate) const MANIFEST_NAME: &str = "ui-latest.json";
const BOOT_PENDING: &str = "boot-pending";
const BOOT_MISSED: &str = "boot-missed";
const BOOT_FAILED: &str = "boot-failed";
/// Inside the archive: the signed `api` and `build`, then the Vite output under `dist/`.
const META_FILE: &str = "ui.json";
const DIST_PREFIX: &str = "dist/";
/// The base's pages: the core ones, then `home` with `servers` and `standalone` with that module.
#[cfg(not(feature = "servers"))]
const BASE_PAGES: &[&str] = &["/agent.html", "/settings.html", "/logs.html", "/confirm.html", "/guide.html", "/chat.html"];
#[cfg(all(feature = "servers", not(feature = "standalone")))]
const BASE_PAGES: &[&str] = &["/agent.html", "/settings.html", "/logs.html", "/confirm.html", "/guide.html", "/chat.html", "/home.html"];
#[cfg(feature = "standalone")]
const BASE_PAGES: &[&str] =
    &["/agent.html", "/settings.html", "/logs.html", "/confirm.html", "/guide.html", "/chat.html", "/home.html", "/standalone.html"];

/// The entry points in `vite.config.ts` for this build's modules (`scripts/modules.mjs` `pages`, which
/// a test holds to this list): the app's feature's page (`feature::AppFeature`), then the base's. A
/// bundle without one of them is not a whole set of screens, and one with a page of a module this
/// build does not carry is not this build's.
pub(crate) fn pages() -> Vec<String> {
    std::iter::once(crate::feature::app().page_path()).chain(BASE_PAGES.iter().map(|p| p.to_string())).collect()
}

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Far above a real bundle (about 60 KB), so a hostile manifest cannot fill the disk.
const MAX_BUNDLE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(300);
#[cfg(not(test))]
const RETRY_DELAYS: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10)];
#[cfg(test)]
const RETRY_DELAYS: [Duration; 3] = [Duration::from_millis(1); 3];
/// How long a session restore waits for the first page to report. Past this the page is not coming
/// and the restore goes ahead; the missed boot is then counted at the next launch.
#[cfg(not(test))]
const FIRST_PAGE_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const FIRST_PAGE_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct UiVersion {
    pub api: u64,
    pub build: u64,
}

/// What this executable has built in. A test holds the file valid, so this cannot fail in a release.
pub fn embedded_version() -> UiVersion {
    serde_json::from_str(include_str!("../../../ui-version.json")).expect("ui-version.json")
}

/// A bundle whose signature has been checked, held in memory.
struct Bundle {
    version: UiVersion,
    files: HashMap<String, Vec<u8>>,
}

/// `signature` is what `tauri signer sign` writes: base64 around minisign's text form, as is the key.
fn verify_signature(data: &[u8], signature: &str, public_key: &str) -> Result<(), String> {
    let text = |encoded: &str| STANDARD.decode(encoded.trim()).ok().and_then(|bytes| String::from_utf8(bytes).ok());
    let key = text(public_key)
        .and_then(|t| minisign_verify::PublicKey::decode(&t).ok())
        .ok_or("공개키를 읽을 수 없습니다")?;
    let signature = text(signature)
        .and_then(|t| minisign_verify::Signature::decode(&t).ok())
        .ok_or("서명을 읽을 수 없습니다")?;
    key.verify(data, &signature, true).map_err(|e| format!("서명이 맞지 않습니다: {e}"))
}

/// Checks the signature first; only signed bytes reach the decompressor and the tar reader.
fn open_bundle(archive: &[u8], signature: &str, public_key: &str) -> Result<Bundle, String> {
    verify_signature(archive, signature, public_key)?;
    let malformed = |e: std::io::Error| format!("번들을 읽을 수 없습니다: {e}");
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(archive).take(MAX_UNPACKED_BYTES));
    let mut version = None;
    let mut files = HashMap::new();
    for entry in tar.entries().map_err(malformed)? {
        let mut entry = entry.map_err(malformed)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry.path().map_err(malformed)?.to_string_lossy().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(malformed)?;
        if name == META_FILE {
            version = Some(serde_json::from_slice(&data).map_err(|e| format!("{META_FILE}: {e}"))?);
        } else if let Some(path) = name.strip_prefix(DIST_PREFIX) {
            files.insert(String::from(AssetKey::from(path)), data);
        }
    }
    let version = version.ok_or_else(|| format!("{META_FILE} 이 없습니다"))?;
    let pages = pages();
    if let Some(page) = pages.iter().find(|page| !files.contains_key(page.as_str())) {
        return Err(format!("{page} 이 없습니다"));
    }
    if let Some(page) = files.keys().find(|path| path.ends_with(".html") && !pages.contains(path)) {
        return Err(format!("unexpected bundled page: {page}"));
    }
    Ok(Bundle { version, files })
}

/// The `ui.json` of an archive whose signature has been checked. Stops at that entry, which the build
/// script writes first, so finding it decompresses a few hundred bytes and not the screens.
fn read_meta(archive: &[u8]) -> Result<UiVersion, String> {
    let malformed = |e: std::io::Error| format!("번들을 읽을 수 없습니다: {e}");
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(archive).take(MAX_UNPACKED_BYTES));
    for entry in tar.entries().map_err(malformed)? {
        let mut entry = entry.map_err(malformed)?;
        if entry.header().entry_type().is_file() && entry.path().map_err(malformed)?.as_ref() == Path::new(META_FILE) {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(malformed)?;
            return serde_json::from_slice(&data).map_err(|e| format!("{META_FILE}: {e}"));
        }
    }
    Err(format!("{META_FILE} 이 없습니다"))
}

fn archive_name(build: u64) -> String {
    format!("ui-{build}.tar.xz")
}

fn signature_name(build: u64) -> String {
    format!("{}.sig", archive_name(build))
}

/// The highest build stored. The name only says which file to open; the signed `ui.json` decides.
fn newest_stored(dir: &Path) -> Option<u64> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.strip_prefix("ui-")?.strip_suffix(".tar.xz")?.parse().ok())
        .max()
}

fn read_stored(dir: &Path, public_key: &str) -> Result<Option<Bundle>, String> {
    let Some(build) = newest_stored(dir) else { return Ok(None) };
    let archive = std::fs::read(dir.join(archive_name(build))).map_err(|e| e.to_string())?;
    let signature = std::fs::read_to_string(dir.join(signature_name(build))).map_err(|e| e.to_string())?;
    let bundle = open_bundle(&archive, &signature, public_key)?;
    if bundle.version.build != build {
        return Err(format!("파일 이름의 빌드 {build} 와 서명된 빌드 {} 가 다릅니다", bundle.version.build));
    }
    Ok(Some(bundle))
}

fn read_mark(dir: &Path, name: &str) -> Option<u64> {
    std::fs::read_to_string(dir.join(name)).ok()?.trim().parse().ok()
}

fn clear_boot_marks(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(BOOT_PENDING));
    let _ = std::fs::remove_file(dir.join(BOOT_MISSED));
}

/// The bundle to serve this launch, if any. Everything but a stale bundle is left where it is: the
/// next download replaces it.
fn load(dir: &Path, public_key: &str, embedded: UiVersion) -> Option<Bundle> {
    let bundle = match read_stored(dir, public_key) {
        Ok(bundle) => bundle?,
        Err(e) => {
            eprintln!("[relay] 내려받은 화면을 쓰지 않습니다: {e}");
            return None;
        }
    };
    if bundle.version.build <= embedded.build {
        if let Err(e) = std::fs::remove_dir_all(dir) {
            eprintln!("[relay] 지난 화면 번들을 지우지 못했습니다: {e}");
        }
        return None;
    }
    if bundle.version.api != embedded.api {
        eprintln!("[relay] 내려받은 화면을 쓰지 않습니다: api {} ≠ 앱 {}", bundle.version.api, embedded.api);
        return None;
    }
    let build = bundle.version.build;
    if read_mark(dir, BOOT_FAILED) == Some(build) {
        eprintln!("[relay] 화면 빌드 {build} 은 시작에 실패했던 빌드라 쓰지 않습니다");
        return None;
    }
    if read_mark(dir, BOOT_PENDING) == Some(build) {
        if read_mark(dir, BOOT_MISSED) == Some(build) {
            eprintln!("[relay] 화면 빌드 {build} 이 연달아 시작되지 않아 내장 화면을 씁니다");
            if let Err(e) = std::fs::write(dir.join(BOOT_FAILED), build.to_string()) {
                eprintln!("[relay] 시작 실패를 기록하지 못했습니다: {e}");
            }
            clear_boot_marks(dir);
            return None;
        }
        eprintln!("[relay] 화면 빌드 {build} 이 지난번에 시작되지 않았습니다. 한 번 더 시도합니다");
        // The mark goes first: a crash between the two then forgets a miss rather than inventing one.
        let _ = std::fs::remove_file(dir.join(BOOT_PENDING));
        if let Err(e) = std::fs::write(dir.join(BOOT_MISSED), build.to_string()) {
            eprintln!("[relay] 시작 실패를 기록하지 못했습니다: {e}");
        }
    }
    Some(bundle)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension(format!("{}.part", uuid::Uuid::new_v4()));
    let result = std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Puts a verified bundle in place. Two files cannot be renamed at once, so they carry the build in
/// their names and the archive goes last: until it appears, nothing has changed for [`newest_stored`].
fn store(dir: &Path, build: u64, archive: &[u8], signature: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_atomic(&dir.join(signature_name(build)), signature.as_bytes())?;
    write_atomic(&dir.join(archive_name(build)), archive)?;
    let keep = [archive_name(build), signature_name(build)];
    for entry in std::fs::read_dir(dir)?.flatten() {
        if !keep.iter().any(|name| entry.file_name() == name.as_str()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// A bundle being served, and where to leave its [`BOOT_PENDING`] mark.
struct Active {
    bundle: Bundle,
    dir: PathBuf,
    marked: AtomicBool,
}

impl Active {
    /// Once a process. Later pages find the mark gone or already there, and either is right.
    fn mark_boot_pending(&self) {
        if !self.marked.swap(true, Ordering::SeqCst) {
            if let Err(e) = std::fs::write(self.dir.join(BOOT_PENDING), self.bundle.version.build.to_string()) {
                eprintln!("[relay] 화면 시작 표시를 남기지 못했습니다: {e}");
            }
        }
    }
}

/// The embedded screens, unless a stored bundle passes [`load`].
pub struct OverlayAssets<R: Runtime> {
    embedded: Box<dyn Assets<R>>,
    public_key: String,
    version: UiVersion,
    overlay: OnceLock<Active>,
}

impl<R: Runtime> OverlayAssets<R> {
    fn new(embedded: Box<dyn Assets<R>>, public_key: String, version: UiVersion) -> Self {
        OverlayAssets { embedded, public_key, version, overlay: OnceLock::new() }
    }

    /// Loads the stored bundle, if one is valid, and answers the build now being served.
    fn activate(&self, dir: &Path) -> u64 {
        match load(dir, &self.public_key, self.version) {
            Some(bundle) => {
                let build = bundle.version.build;
                let _ = self.overlay.set(Active { bundle, dir: dir.to_path_buf(), marked: AtomicBool::new(false) });
                build
            }
            None => self.version.build,
        }
    }
}

impl<R: Runtime> Assets<R> for OverlayAssets<R> {
    fn setup(&self, app: &App<R>) {
        self.embedded.setup(app);
        let dir = match app.path().app_data_dir() {
            Ok(root) => root.join(UI_SUBDIR),
            Err(e) => {
                eprintln!("[relay] 화면 업데이트를 쓸 수 없습니다: {e}");
                return;
            }
        };
        let build = self.activate(&dir);
        app.manage(UiRunning {
            dir,
            public_key: self.public_key.clone(),
            version: UiVersion { api: self.version.api, build },
            downloaded: self.overlay.get().is_some(),
            booted: tokio::sync::watch::channel(false).0,
        });
    }

    /// A bundle is a complete set of screens, so a file it lacks is not looked for in the embedded
    /// ones: a page from one build must not load a script from another.
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        match self.overlay.get() {
            Some(active) => {
                let bytes = active.bundle.files.get(key.as_ref())?;
                if key.as_ref().ends_with(".html") {
                    active.mark_boot_pending();
                }
                Some(Cow::Borrowed(bytes.as_slice()))
            }
            None => self.embedded.get(key),
        }
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        match self.overlay.get() {
            Some(active) => Box::new(
                active.bundle.files.iter().map(|(key, bytes)| (Cow::Borrowed(key.as_str()), Cow::Borrowed(bytes.as_slice()))),
            ),
            None => self.embedded.iter(),
        }
    }

    /// The embedded hashes also for a bundle: Vite emits no inline scripts, so there is nothing of
    /// the bundle's own to hash, and `AppManager::get_asset` applies the configured CSP regardless.
    fn csp_hashes(&self, html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        self.embedded.csp_hashes(html_path)
    }
}

/// Stands in while the context's assets are being moved into the overlay.
struct Swapping;

impl<R: Runtime> Assets<R> for Swapping {
    fn get(&self, _key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }
    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }
    fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

/// Puts the overlay in front of the context's embedded assets.
pub fn install<R: Runtime>(context: &mut tauri::Context<R>) {
    let public_key = context
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|updater| updater.get("pubkey")?.as_str())
        .unwrap_or_default()
        .to_string();
    let embedded = context.set_assets(Box::new(Swapping));
    context.set_assets(Box::new(OverlayAssets::new(embedded, public_key, embedded_version())));
}

/// Managed from [`OverlayAssets::setup`], so it is absent in a dev build and the check does nothing:
/// `tauri dev` shares the real data folder and must not write a bundle into it.
struct UiRunning {
    dir: PathBuf,
    public_key: String,
    version: UiVersion,
    downloaded: bool,
    /// Whether a page of the downloaded bundle has reported in during this run.
    booted: tokio::sync::watch::Sender<bool>,
}

/// The screens this process is showing: their build, and whether they were downloaded.
pub fn running(app: &AppHandle) -> (u64, bool) {
    app.try_state::<UiRunning>()
        .map_or((embedded_version().build, false), |running| (running.version.build, running.downloaded))
}

/// Same transport rules as the app updater and `standalone::release`: retries on the gateway errors
/// GitHub answers in bursts, a size cap, and https after the first hop. The base has already passed
/// `updater::parse_update_address`; plain http can only be its own loopback origin in a debug build.
struct Fetcher {
    base: String,
    client: reqwest::Client,
}

impl Fetcher {
    fn new(base: &str) -> Result<Self, String> {
        let base = base.trim_end_matches('/').to_string();
        let origin = tauri::Url::parse(&base).map_err(|e| e.to_string())?.origin().ascii_serialization();
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            let allowed = attempt.url().scheme() == "https" || attempt.url().origin().ascii_serialization() == origin;
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if allowed {
                attempt.follow()
            } else {
                attempt.error("redirect to plain http")
            }
        });
        let client = crate::http::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .redirect(policy)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Fetcher { base, client })
    }

    /// A whole file, or `None` when nothing is published under that name.
    async fn get(&self, file: &str, max: u64) -> Result<Option<Vec<u8>>, String> {
        let url = format!("{}/{file}", self.base);
        let mut delays = RETRY_DELAYS.iter();
        let mut response = loop {
            let response = self.client.get(&url).send().await.map_err(|e| e.to_string())?;
            let status = response.status();
            match delays.next() {
                Some(delay) if matches!(status.as_u16(), 502..=504) => tokio::time::sleep(*delay).await,
                _ if status == reqwest::StatusCode::NOT_FOUND => return Ok(None),
                _ if status.is_success() => break response,
                _ => return Err(format!("{file}: HTTP {status}")),
            }
        };
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() as u64 > max {
                return Err(format!("{file}: {max} 바이트를 넘습니다"));
            }
        }
        Ok(Some(body))
    }
}

/// `ui-latest.json`. Unsigned, so it only decides whether to download; the signed archive decides
/// whether the download is any good.
#[derive(Deserialize)]
struct UiManifest {
    api: u64,
    build: u64,
    file: String,
    size: u64,
    signature: String,
}

/// One plain path segment to put after the base URL.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The signed version of the stored files for `build`. Only as far as `ui.json`: this sets the bar a
/// download has to clear, and every launch still opens the bundle in full.
fn stored_version(dir: &Path, build: u64, public_key: &str) -> Result<UiVersion, String> {
    let archive = std::fs::read(dir.join(archive_name(build))).map_err(|e| e.to_string())?;
    let signature = std::fs::read_to_string(dir.join(signature_name(build))).map_err(|e| e.to_string())?;
    verify_signature(&archive, &signature, public_key)?;
    let version = read_meta(&archive)?;
    if version.build != build {
        return Err(format!("파일 이름의 빌드 {build} 와 서명된 빌드 {} 가 다릅니다", version.build));
    }
    Ok(version)
}

/// The build a download has to beat: what is running, or a bundle already here that [`load`] could
/// use. A build skipped for not starting counts, so it is not fetched again. One for another `api`
/// does not, because this app will never serve it and it must not hold back one it could.
fn known_build(dir: &Path, public_key: &str, running: UiVersion) -> u64 {
    let stored = newest_stored(dir).and_then(|build| match stored_version(dir, build, public_key) {
        Ok(version) if version.api == running.api => Some(version.build),
        Ok(version) => {
            eprintln!("[relay] 내려받은 화면은 api {} 라 이 앱({})에서 쓸 수 없습니다", version.api, running.api);
            None
        }
        Err(e) => {
            eprintln!("[relay] 내려받은 화면을 읽을 수 없습니다: {e}");
            None
        }
    });
    stored.map_or(running.build, |build| build.max(running.build))
}

/// What a check concluded.
#[derive(Debug, PartialEq, Eq)]
pub enum UiCheck {
    /// Nothing at the address: no manifest, or a web page where one should be.
    NotPublished,
    Latest,
    /// Verified, stored and waiting for the next launch.
    Ready(u64),
    /// Stored, but it did not start last time; waiting for a newer build.
    Skipped(u64),
}

enum Fetched {
    NotPublished,
    Nothing,
    Stored(u64),
}

/// A markup document rather than a manifest. JSON cannot start with `<`, so a broken manifest does
/// not end up here and is reported instead.
fn looks_like_html(body: &[u8]) -> bool {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    body.trim_ascii_start().starts_with(b"<")
}

/// Downloads and stores the published bundle if it beats `known`.
async fn download_newer(
    fetcher: &Fetcher,
    dir: &Path,
    public_key: &str,
    api: u64,
    known: u64,
    on_downloading: &(dyn Fn() + Send + Sync),
) -> Result<Fetched, String> {
    let Some(body) = fetcher.get(MANIFEST_NAME, MAX_MANIFEST_BYTES).await? else { return Ok(Fetched::NotPublished) };
    // A self-hosted CloudFront answers a missing file with `index.html` and 200 (`deploy.example.sh`).
    if looks_like_html(&body) {
        return Ok(Fetched::NotPublished);
    }
    let manifest: UiManifest =
        serde_json::from_slice(&body).map_err(|e| format!("{MANIFEST_NAME} 을 읽을 수 없습니다: {e}"))?;
    if manifest.api != api || manifest.build <= known {
        return Ok(Fetched::Nothing);
    }
    if !is_plain_file_name(&manifest.file) {
        return Err(format!("잘못된 파일 이름: {}", manifest.file));
    }
    if manifest.size > MAX_BUNDLE_BYTES {
        return Err(format!("{}: {} 바이트는 너무 큽니다", manifest.file, manifest.size));
    }
    on_downloading();
    let archive = fetcher
        .get(&manifest.file, manifest.size)
        .await?
        .ok_or_else(|| format!("{} 이 배포되어 있지 않습니다", manifest.file))?;
    let bundle = open_bundle(&archive, &manifest.signature, public_key)?;
    if bundle.version.api != api {
        return Err(format!("서명된 api {} ≠ 앱 {api}", bundle.version.api));
    }
    if bundle.version.build <= known {
        return Err(format!("서명된 빌드 {} 는 {known} 보다 새롭지 않습니다", bundle.version.build));
    }
    store(dir, bundle.version.build, &archive, &manifest.signature).map_err(|e| e.to_string())?;
    Ok(Fetched::Stored(bundle.version.build))
}

async fn check_at(
    fetcher: &Fetcher,
    dir: &Path,
    public_key: &str,
    running: UiVersion,
    on_downloading: &(dyn Fn() + Send + Sync),
) -> Result<UiCheck, String> {
    let known = known_build(dir, public_key, running);
    let fetched = download_newer(fetcher, dir, public_key, running.api, known, on_downloading).await;
    let newest = if let Ok(Fetched::Stored(build)) = fetched { build } else { known };
    if newest > running.build {
        // A failed check does not undo a bundle already here.
        if let Err(e) = &fetched {
            eprintln!("[relay] 화면 업데이트 확인 실패: {e}");
        }
        return Ok(if read_mark(dir, BOOT_FAILED) == Some(newest) {
            UiCheck::Skipped(newest)
        } else {
            UiCheck::Ready(newest)
        });
    }
    match fetched? {
        Fetched::NotPublished => Ok(UiCheck::NotPublished),
        _ => Ok(UiCheck::Latest),
    }
}

/// Looks for a newer bundle under `base`.
pub async fn check<R: Runtime>(app: &AppHandle<R>, base: &str, on_downloading: &(dyn Fn() + Send + Sync)) -> Result<UiCheck, String> {
    let Some(running) = app.try_state::<UiRunning>() else { return Ok(UiCheck::Latest) };
    let fetcher = Fetcher::new(base)?;
    check_at(&fetcher, &running.dir, &running.public_key, running.version, on_downloading).await
}

/// A page of this app has started, so the bundle it came from works.
#[tauri::command]
pub fn ui_booted<R: Runtime>(app: AppHandle<R>) {
    if let Some(running) = app.try_state::<UiRunning>() {
        if running.downloaded {
            clear_boot_marks(&running.dir);
            running.booted.send_replace(true);
        }
    }
}

/// Holds back whatever is about to navigate the first window until its page has said it started,
/// or [`FIRST_PAGE_WAIT`] has passed. Returns at once for the embedded screens, which have nothing
/// to report.
pub async fn wait_for_first_page<R: Runtime>(app: &AppHandle<R>) {
    let Some(running) = app.try_state::<UiRunning>() else { return };
    if !running.downloaded {
        return;
    }
    let mut booted = running.booted.subscribe();
    if tokio::time::timeout(FIRST_PAGE_WAIT, booted.wait_for(|done| *done)).await.is_err() {
        eprintln!("[relay] 첫 화면이 시작을 알리지 않아 세션 복원을 계속합니다");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
    use tauri::utils::config::Csp;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const EMBEDDED_PICKER: &[u8] = b"<html><body>embedded</body></html>";
    const EMBEDDED: UiVersion = UiVersion { api: 3, build: 10 };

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

    fn sign(key: &Key, data: &[u8]) -> String {
        let signature =
            minisign::sign(Some(&key.pair.pk), &key.pair.sk, std::io::Cursor::new(data), None, None).unwrap();
        STANDARD.encode(signature.to_string())
    }

    fn add(tar: &mut tar::Builder<xz2::write::XzEncoder<Vec<u8>>>, name: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    }

    fn archive_with(version: UiVersion, pages: &[&str]) -> Vec<u8> {
        let mut tar = tar::Builder::new(xz2::write::XzEncoder::new(Vec::new(), 1));
        add(&mut tar, META_FILE, format!(r#"{{"api":{},"build":{},"commit":"abc"}}"#, version.api, version.build).as_bytes());
        for page in pages {
            add(&mut tar, &format!("dist/{page}"), format!("<html><body>overlay {page}</body></html>").as_bytes());
        }
        add(&mut tar, "dist/assets/a.js", b"console.log(1)");
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn archive(version: UiVersion) -> Vec<u8> {
        let pages = pages();
        archive_with(version, &pages.iter().map(|page| &page[1..]).collect::<Vec<_>>())
    }

    fn place(dir: &Path, key: &Key, version: UiVersion) {
        let bytes = archive(version);
        store(dir, version.build, &bytes, &sign(key, &bytes)).unwrap();
    }

    /// One page — the launch page, the app's feature's, which every build has — to tell the embedded
    /// screens from a bundle's.
    struct TestEmbedded;

    impl Assets<MockRuntime> for TestEmbedded {
        fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
            (key.as_ref() == crate::feature::app().page_path()).then_some(Cow::Borrowed(EMBEDDED_PICKER))
        }
        fn iter(&self) -> Box<AssetsIter<'_>> {
            Box::new(std::iter::empty())
        }
        fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
            Box::new(std::iter::empty())
        }
    }

    /// The real asset path: `AppManager::get_asset`, through a mock app holding the overlay.
    /// The policy the app ships, so these prove what an overlay page is really served with.
    fn configured_csp() -> String {
        let config: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        config["app"]["security"]["csp"].as_str().unwrap().to_string()
    }

    fn app_over(dir: &Path, public_key: &str) -> (tauri::App<MockRuntime>, u64) {
        let overlay = OverlayAssets::new(Box::new(TestEmbedded), public_key.to_string(), EMBEDDED);
        let build = overlay.activate(dir);
        let mut context = mock_context(noop_assets());
        context.config_mut().app.security.csp = Some(Csp::Policy(configured_csp()));
        context.set_assets(Box::new(overlay));
        (mock_builder().build(context).unwrap(), build)
    }

    fn served_picker(app: &tauri::App<MockRuntime>) -> Vec<u8> {
        app.asset_resolver().get(crate::feature::app().page()).unwrap().bytes
    }

    fn assert_embedded(dir: &Path, public_key: &str) {
        let (app, build) = app_over(dir, public_key);
        assert_eq!(build, EMBEDDED.build);
        assert_eq!(served_picker(&app), EMBEDDED_PICKER);
    }

    #[test]
    fn the_version_file_is_valid() {
        let version = embedded_version();
        assert!(version.api > 0 && version.build > 0);
    }

    #[test]
    fn a_valid_overlay_is_served() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let (app, build) = app_over(dir.path(), &key.public);
        assert_eq!(build, 11);
        assert_eq!(served_picker(&app), format!("<html><body>overlay {}</body></html>", crate::feature::app().page()).as_bytes());
        assert_eq!(app.asset_resolver().get("assets/a.js".to_string()).unwrap().bytes, b"console.log(1)");
    }

    #[test]
    fn the_configured_csp_applies_to_overlay_html() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let (app, _) = app_over(dir.path(), &key.public);
        for page in pages() {
            let asset = app.asset_resolver().get(page[1..].to_string()).unwrap();
            assert_eq!(asset.bytes, format!("<html><body>overlay {}</body></html>", &page[1..]).as_bytes());
            let header = asset.csp_header().expect("a CSP header");
            for directive in ["default-src 'self'", "script-src 'self'", "object-src 'none'", "frame-ancestors 'none'"] {
                assert!(header.contains(directive), "{page}: {header}");
            }
        }
    }

    #[test]
    fn a_tampered_archive_falls_back() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let path = dir.path().join(archive_name(11));
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert_embedded(dir.path(), &key.public);
        assert!(path.exists(), "only a stale bundle is deleted");
    }

    #[test]
    fn a_missing_signature_falls_back() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        std::fs::remove_file(dir.path().join(signature_name(11))).unwrap();
        assert_embedded(dir.path(), &key.public);
    }

    #[test]
    fn another_key_falls_back() {
        let (dir, signer, other) = (tempfile::tempdir().unwrap(), key(), key());
        place(dir.path(), &signer, UiVersion { api: 3, build: 11 });
        assert_embedded(dir.path(), &other.public);
    }

    #[test]
    fn a_wrong_api_falls_back() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 4, build: 11 });
        assert_embedded(dir.path(), &key.public);
    }

    #[test]
    fn the_legacy_ui_api_cannot_replace_the_react_pages() {
        let current = embedded_version();
        assert!(current.api >= 4, "the six-page contract must not accept API 3 bundles");
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: current.build + 1 });
        assert!(load(dir.path(), &key.public, current).is_none());
    }

    #[test]
    fn a_lower_or_equal_build_falls_back() {
        for build in [EMBEDDED.build - 1, EMBEDDED.build] {
            let (dir, key) = (tempfile::tempdir().unwrap(), key());
            place(dir.path(), &key, UiVersion { api: 3, build });
            assert_embedded(dir.path(), &key.public);
        }
    }

    #[test]
    fn a_renamed_bundle_falls_back() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        std::fs::rename(dir.path().join(archive_name(11)), dir.path().join(archive_name(12))).unwrap();
        std::fs::rename(dir.path().join(signature_name(11)), dir.path().join(signature_name(12))).unwrap();
        assert_embedded(dir.path(), &key.public);
    }

    #[test]
    fn a_bundle_without_all_its_pages_falls_back() {
        let all = pages();
        for missing in &all {
            let (dir, key) = (tempfile::tempdir().unwrap(), key());
            let pages: Vec<_> = all.iter().filter(|page| *page != missing).map(|p| &p[1..]).collect();
            let bytes = archive_with(UiVersion { api: 3, build: 11 }, &pages);
            store(dir.path(), 11, &bytes, &sign(&key, &bytes)).unwrap();
            assert_embedded(dir.path(), &key.public);
        }
    }

    #[test]
    fn a_signed_gallery_or_legacy_page_is_not_a_screen_bundle() {
        for extra in ["gallery/index.html", "index.html", "picker.html", "astryx-check.html"] {
            let (dir, key) = (tempfile::tempdir().unwrap(), key());
            let all = pages();
            let mut pages: Vec<_> = all.iter().map(|p| &p[1..]).collect();
            pages.push(extra);
            let bytes = archive_with(UiVersion { api: 3, build: 11 }, &pages);
            store(dir.path(), 11, &bytes, &sign(&key, &bytes)).unwrap();
            assert_embedded(dir.path(), &key.public);
        }
    }

    #[test]
    fn garbage_with_a_good_signature_falls_back() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let bytes = b"not an archive".to_vec();
        store(dir.path(), 11, &bytes, &sign(&key, &bytes)).unwrap();
        assert_embedded(dir.path(), &key.public);
    }

    #[test]
    fn a_stale_overlay_is_removed_after_an_app_update() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let ui = dir.path().join("ui");
        place(&ui, &key, UiVersion { api: 3, build: 11 });
        // The app update embeds build 11.
        assert!(load(&ui, &key.public, UiVersion { api: 3, build: 11 }).is_none());
        assert!(!ui.exists());
    }

    #[test]
    fn storing_leaves_one_bundle_and_no_temp_files() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(dir.path().join("ui-9.tar.xz.abc.part"), b"left by a crash").unwrap();
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        place(dir.path(), &key, UiVersion { api: 3, build: 12 });
        let mut names: Vec<_> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, vec!["ui-12.tar.xz".to_string(), "ui-12.tar.xz.sig".to_string()]);
    }

    /// Paths mapped to one response each in turn; the last repeats. 404 for anything else.
    async fn serve(routes: HashMap<String, Vec<(u16, Vec<u8>)>>) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}/d", listener.local_addr().unwrap().port());
        let routes = Arc::new(Mutex::new(routes));
        let downloads = Arc::new(AtomicUsize::new(0));
        let counter = downloads.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut head = Vec::new();
                let mut buf = [0u8; 2048];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head).into_owned();
                let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                if path.ends_with(".tar.xz") {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let (status, body) = {
                    let mut routes = routes.lock().unwrap();
                    match routes.get_mut(&path) {
                        Some(list) if list.len() > 1 => list.remove(0),
                        Some(list) => list[0].clone(),
                        None => (404, Vec::new()),
                    }
                };
                let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        (base, downloads)
    }

    fn published(key: &Key, signed: UiVersion, claimed: UiVersion) -> HashMap<String, Vec<(u16, Vec<u8>)>> {
        let bytes = archive(signed);
        let manifest = serde_json::json!({
            "api": claimed.api, "build": claimed.build, "file": "ui-x.tar.xz",
            "size": bytes.len(), "signature": sign(key, &bytes),
        });
        HashMap::from([
            ("/d/ui-latest.json".to_string(), vec![(200, serde_json::to_vec(&manifest).unwrap())]),
            ("/d/ui-x.tar.xz".to_string(), vec![(200, bytes)]),
        ])
    }

    /// One launch: serves a page, and either reports boot or does not.
    fn launch(dir: &Path, public_key: &str, boots: bool) -> u64 {
        let (app, build) = app_over(dir, public_key);
        served_picker(&app);
        if boots {
            clear_boot_marks(dir);
        }
        build
    }

    #[test]
    fn a_bundle_that_boots_keeps_being_used() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        assert_eq!(launch(dir.path(), &key.public, true), 11);
        assert_eq!(launch(dir.path(), &key.public, true), 11);
    }

    #[test]
    fn a_bundle_that_never_booted_is_skipped_until_a_newer_one_arrives() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        assert_eq!(launch(dir.path(), &key.public, false), 11);
        assert_eq!(launch(dir.path(), &key.public, false), 11, "one miss is not enough");
        assert_eq!(launch(dir.path(), &key.public, true), EMBEDDED.build, "skipped");
        assert_eq!(launch(dir.path(), &key.public, true), EMBEDDED.build, "and not retried");
        assert!(dir.path().join(archive_name(11)).exists());
        place(dir.path(), &key, UiVersion { api: 3, build: 12 });
        assert_eq!(launch(dir.path(), &key.public, true), 12, "a newer build gets its chance");
    }

    /// A quit or crash during startup looks like a miss, so one has to be forgiven by the next boot.
    #[test]
    fn a_boot_between_two_misses_keeps_the_bundle() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        assert_eq!(launch(dir.path(), &key.public, false), 11);
        assert_eq!(launch(dir.path(), &key.public, true), 11);
        assert_eq!(read_mark(dir.path(), BOOT_MISSED), None);
        assert_eq!(launch(dir.path(), &key.public, false), 11);
        assert_eq!(launch(dir.path(), &key.public, true), 11, "these misses were not consecutive");
        assert_eq!(read_mark(dir.path(), BOOT_FAILED), None);
    }

    /// A launch with no window neither adds a miss nor forgets one.
    #[test]
    fn a_launch_without_a_window_does_not_count_as_a_second_miss() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        assert_eq!(launch(dir.path(), &key.public, false), 11);
        let (_background, build) = app_over(dir.path(), &key.public);
        assert_eq!(build, 11);
        let (_background, build) = app_over(dir.path(), &key.public);
        assert_eq!(build, 11);
        assert_eq!(read_mark(dir.path(), BOOT_MISSED), Some(11));
        assert_eq!(read_mark(dir.path(), BOOT_FAILED), None);
    }

    fn app_running(dir: &Path, downloaded: bool) -> tauri::App<MockRuntime> {
        let app = tauri::test::mock_app();
        app.manage(UiRunning {
            dir: dir.to_path_buf(),
            public_key: String::new(),
            version: EMBEDDED,
            downloaded,
            booted: tokio::sync::watch::channel(false).0,
        });
        app
    }

    #[tokio::test]
    async fn the_restore_waits_for_the_first_page_of_a_downloaded_bundle() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(BOOT_PENDING), "11").unwrap();
        let app = app_running(dir.path(), true);
        let wait = wait_for_first_page(app.handle());
        tokio::pin!(wait);
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut wait).await.is_err(), "has to wait");
        ui_booted(app.handle().clone());
        tokio::time::timeout(Duration::from_millis(500), &mut wait).await.expect("released by the report");
        assert_eq!(read_mark(dir.path(), BOOT_PENDING), None);
    }

    /// A report that arrived before anyone started waiting still counts.
    #[tokio::test]
    async fn a_page_that_already_reported_does_not_hold_up_the_restore() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_running(dir.path(), true);
        ui_booted(app.handle().clone());
        tokio::time::timeout(Duration::from_millis(500), wait_for_first_page(app.handle())).await.unwrap();
    }

    #[tokio::test]
    async fn a_page_that_never_reports_holds_up_the_restore_only_so_long() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_running(dir.path(), true);
        let started = std::time::Instant::now();
        tokio::time::timeout(FIRST_PAGE_WAIT * 2, wait_for_first_page(app.handle())).await.expect("bounded");
        assert!(started.elapsed() >= FIRST_PAGE_WAIT);
    }

    #[tokio::test]
    async fn the_embedded_screens_do_not_hold_up_the_restore() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_running(dir.path(), false);
        tokio::time::timeout(Duration::from_millis(500), wait_for_first_page(app.handle())).await.unwrap();
    }

    /// A login launch opens no window, so it says nothing about whether the screens work.
    #[test]
    fn a_launch_that_serves_no_page_leaves_no_mark() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let (_app, build) = app_over(dir.path(), &key.public);
        assert_eq!(build, 11);
        assert!(!dir.path().join(BOOT_PENDING).exists());
    }

    #[test]
    fn only_a_page_leaves_the_mark() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let (app, _) = app_over(dir.path(), &key.public);
        app.asset_resolver().get("assets/a.js".to_string()).unwrap();
        assert!(!dir.path().join(BOOT_PENDING).exists());
        served_picker(&app);
        assert_eq!(read_mark(dir.path(), BOOT_PENDING), Some(11));
    }

    #[test]
    fn a_page_opened_after_boot_does_not_mark_it_again() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        let (app, _) = app_over(dir.path(), &key.public);
        served_picker(&app);
        std::fs::remove_file(dir.path().join(BOOT_PENDING)).unwrap();
        served_picker(&app);
        assert!(!dir.path().join(BOOT_PENDING).exists());
    }

    /// The skipped build stays on disk and is not fetched again; the screen says what happened.
    #[tokio::test]
    async fn a_skipped_build_is_not_downloaded_again_or_offered() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let v = UiVersion { api: 3, build: 12 };
        place(dir.path(), &key, v);
        std::fs::write(dir.path().join(BOOT_FAILED), "12").unwrap();
        let (base, downloads) = serve(published(&key, v, v)).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::Skipped(12)));
        assert_eq!(downloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_newer_build_replaces_a_skipped_one() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 12 });
        std::fs::write(dir.path().join(BOOT_FAILED), "12").unwrap();
        let v = UiVersion { api: 3, build: 13 };
        let (base, _) = serve(published(&key, v, v)).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::Ready(13)));
        assert_eq!(read_mark(dir.path(), BOOT_FAILED), None);
    }

    /// Without unpacking, so a corrupt signature still has to count as nothing being here.
    #[test]
    fn a_stored_bundle_with_a_bad_signature_sets_no_bar() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 15 });
        assert_eq!(known_build(dir.path(), &key.public, RUNNING), 15);
        std::fs::write(dir.path().join(signature_name(15)), "broken").unwrap();
        assert_eq!(known_build(dir.path(), &key.public, RUNNING), RUNNING.build);
    }

    #[test]
    fn a_stored_bundle_for_another_api_sets_no_bar() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 2, build: 15 });
        assert_eq!(known_build(dir.path(), &key.public, RUNNING), RUNNING.build);
    }

    /// The name is not signed. Renamed upwards it must not block the builds below the fake number.
    #[test]
    fn a_renamed_bundle_sets_no_bar() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 11 });
        std::fs::rename(dir.path().join(archive_name(11)), dir.path().join(archive_name(99))).unwrap();
        std::fs::rename(dir.path().join(signature_name(11)), dir.path().join(signature_name(99))).unwrap();
        assert_eq!(known_build(dir.path(), &key.public, RUNNING), RUNNING.build);
    }

    #[test]
    fn signed_garbage_sets_no_bar() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let bytes = b"not an archive".to_vec();
        store(dir.path(), 15, &bytes, &sign(&key, &bytes)).unwrap();
        assert_eq!(known_build(dir.path(), &key.public, RUNNING), RUNNING.build);
    }

    /// The metadata comes from the front of the archive, so a corrupt screen after it goes unread:
    /// the check does not decompress the bundle.
    #[test]
    fn reading_the_version_stops_at_the_metadata() {
        let meta = br#"{"api":3,"build":11}"#;
        let mut header = tar::Header::new_gnu();
        header.set_path(META_FILE).unwrap();
        header.set_size(meta.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(meta);
        bytes.resize(1024, 0);
        // An entry claiming more bytes than there are: going past it would be an error.
        let mut bad = tar::Header::new_gnu();
        bad.set_path("dist/huge.js").unwrap();
        bad.set_size(MAX_UNPACKED_BYTES * 2);
        bad.set_mode(0o644);
        bad.set_cksum();
        bytes.extend_from_slice(bad.as_bytes());
        let mut xz = xz2::write::XzEncoder::new(Vec::new(), 1);
        std::io::Write::write_all(&mut xz, &bytes).unwrap();
        let archive = xz.finish().unwrap();
        assert_eq!(read_meta(&archive), Ok(UiVersion { api: 3, build: 11 }));
    }

    fn nothing() -> &'static (dyn Fn() + Send + Sync) {
        &|| {}
    }

    const RUNNING: UiVersion = EMBEDDED;

    #[tokio::test]
    async fn a_newer_bundle_is_downloaded_and_waits_for_the_next_launch() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let v = UiVersion { api: 3, build: 12 };
        let (base, _) = serve(published(&key, v, v)).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::Ready(12)));
        assert_eq!(load(dir.path(), &key.public, EMBEDDED).unwrap().version.build, 12);
    }

    #[tokio::test]
    async fn checking_again_before_a_restart_does_not_download_again_and_stays_ready() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let v = UiVersion { api: 3, build: 12 };
        let (base, downloads) = serve(published(&key, v, v)).await;
        let fetcher = Fetcher::new(&base).unwrap();
        check_at(&fetcher, dir.path(), &key.public, RUNNING, nothing()).await.unwrap();
        let again = check_at(&fetcher, dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(again, Ok(UiCheck::Ready(12)));
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_replayed_older_bundle_is_rejected_at_download() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 15 });
        // The manifest is unsigned and can claim anything; the archive inside is a real old bundle.
        let (base, _) =
            serve(published(&key, UiVersion { api: 3, build: 12 }, UiVersion { api: 3, build: 99 })).await;
        let fetcher = Fetcher::new(&base).unwrap();
        let known = known_build(dir.path(), &key.public, RUNNING);
        let found = download_newer(&fetcher, dir.path(), &key.public, 3, known, nothing()).await;
        assert!(found.err().unwrap().contains("새롭지 않습니다"));
        assert_eq!(newest_stored(dir.path()), Some(15), "the stored bundle stays");
    }

    #[tokio::test]
    async fn a_manifest_at_or_below_what_is_here_downloads_nothing() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        for build in [EMBEDDED.build - 1, EMBEDDED.build] {
            let v = UiVersion { api: 3, build };
            let (base, downloads) = serve(published(&key, v, v)).await;
            let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
            assert_eq!(found, Ok(UiCheck::Latest));
            assert_eq!(downloads.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn a_different_api_downloads_nothing() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let v = UiVersion { api: 4, build: 12 };
        let (base, downloads) = serve(published(&key, v, v)).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::Latest));
        assert_eq!(downloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_bundle_signed_by_another_key_is_not_stored() {
        let (dir, signer, other) = (tempfile::tempdir().unwrap(), key(), key());
        let v = UiVersion { api: 3, build: 12 };
        let (base, _) = serve(published(&signer, v, v)).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &other.public, RUNNING, nothing()).await;
        assert!(found.is_err());
        assert_eq!(newest_stored(dir.path()), None);
    }

    #[tokio::test]
    async fn a_path_in_the_manifest_file_name_is_refused() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let manifest = serde_json::json!({ "api": 3, "build": 12, "file": "../x", "size": 1, "signature": "" });
        let routes = HashMap::from([("/d/ui-latest.json".to_string(), vec![(200, serde_json::to_vec(&manifest).unwrap())])]);
        let (base, _) = serve(routes).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert!(found.unwrap_err().contains("../x"));
    }

    #[tokio::test]
    async fn nothing_published_is_its_own_answer() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let (base, _) = serve(HashMap::new()).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::NotPublished));
    }

    /// What a self-hosted CloudFront sends for a file that is not there.
    #[tokio::test]
    async fn a_web_page_where_the_manifest_should_be_counts_as_nothing_published() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        let routes = HashMap::from([("/d/ui-latest.json".to_string(), vec![(200, b"<!doctype html>".to_vec())])]);
        let (base, _) = serve(routes).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::NotPublished));
    }

    #[tokio::test]
    async fn a_web_page_after_whitespace_or_a_bom_counts_as_nothing_published() {
        for page in [b"\n  <html>".to_vec(), b"\xef\xbb\xbf<!doctype html>".to_vec()] {
            let (dir, key) = (tempfile::tempdir().unwrap(), key());
            let routes = HashMap::from([("/d/ui-latest.json".to_string(), vec![(200, page)])]);
            let (base, _) = serve(routes).await;
            let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
            assert_eq!(found, Ok(UiCheck::NotPublished));
        }
    }

    /// A manifest that exists and is broken is a publishing mistake to surface, not "nothing here".
    #[tokio::test]
    async fn a_malformed_manifest_is_a_failure() {
        for body in [b"{\"api\":3".to_vec(), b"not json".to_vec(), Vec::new()] {
            let (dir, key) = (tempfile::tempdir().unwrap(), key());
            let routes = HashMap::from([("/d/ui-latest.json".to_string(), vec![(200, body)])]);
            let (base, _) = serve(routes).await;
            let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
            assert!(found.unwrap_err().contains(MANIFEST_NAME));
        }
    }

    #[tokio::test]
    async fn a_bundle_waiting_stays_ready_when_the_check_fails() {
        let (dir, key) = (tempfile::tempdir().unwrap(), key());
        place(dir.path(), &key, UiVersion { api: 3, build: 12 });
        let routes = HashMap::from([("/d/ui-latest.json".to_string(), vec![(500, Vec::new())])]);
        let (base, _) = serve(routes).await;
        let found = check_at(&Fetcher::new(&base).unwrap(), dir.path(), &key.public, RUNNING, nothing()).await;
        assert_eq!(found, Ok(UiCheck::Ready(12)));
    }

    #[tokio::test]
    async fn gateway_errors_are_retried() {
        let routes = HashMap::from([(
            "/d/f".to_string(),
            vec![(502, Vec::new()), (503, Vec::new()), (200, b"ok".to_vec())],
        )]);
        let (base, _) = serve(routes).await;
        assert_eq!(Fetcher::new(&base).unwrap().get("f", 10).await, Ok(Some(b"ok".to_vec())));
    }

    #[tokio::test]
    async fn a_file_past_the_cap_is_refused() {
        let routes = HashMap::from([("/d/f".to_string(), vec![(200, vec![0u8; 11])])]);
        let (base, _) = serve(routes).await;
        assert!(Fetcher::new(&base).unwrap().get("f", 10).await.is_err());
    }

    /// `scripts/modules.mjs` is the list every other consumer builds pages from (Vite, the UI bundle
    /// and release scripts). Read here as text, so the two cannot drift: the app feature's page (its
    /// brand.json `appFeature`, which the crate holds `AppFeature.label` to), the base's pages in
    /// order, then each module's, for the modules this build carries.
    #[test]
    fn the_pages_are_the_ones_scripts_modules_mjs_gives_this_build() {
        let text = include_str!("../../../../scripts/modules.mjs");
        // The `[...]` right after `after` in `within`, as names.
        let list = |within: &str, after: &str| -> Vec<String> {
            let rest = &within[within.find(after).unwrap_or_else(|| panic!("{after} in modules.mjs")) + after.len()..];
            let inside = &rest[rest.find('[').unwrap() + 1..rest.find(']').unwrap()];
            inside.split(',').map(|p| p.trim().trim_matches('\'').to_string()).filter(|p| !p.is_empty()).collect()
        };
        let module_line = text.lines().find(|l| l.starts_with("export const MODULE_PAGES =")).expect("MODULE_PAGES");
        let mut expected = vec![env!("BRAND_APP_FEATURE").to_string()];
        expected.extend(list(text, "export const BASE_PAGES ="));
        if cfg!(feature = "servers") {
            expected.extend(list(module_line, "servers:"));
        }
        if cfg!(feature = "standalone") {
            expected.extend(list(module_line, "standalone:"));
        }
        let pages: Vec<String> = pages().iter().map(|p| p.trim_start_matches('/').trim_end_matches(".html").to_string()).collect();
        assert_eq!(pages, expected);
    }
}
