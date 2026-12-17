//! Installing and removing the Standalone server package (design §6.4).
//!
//! What ends up on disk, under the app data folder:
//!
//! ```text
//! standalone/package/   the unpacked package, replaced whole on install
//! standalone/data/      STANDALONE_DATA_DIR: the user's database and files
//! ```
//!
//! The package runs with the user's rights, so what may be unpacked is decided before anything is
//! written: the archive has to match its manifest's sha256, a package from the network has to carry
//! a signature that verifies against the updater key ([`SignatureCheck`]), and the manifest has to
//! name a run contract, platform and app version this build can use.
//!
//! Nothing here touches Gatekeeper's quarantine attribute, and that is the point: Gatekeeper only
//! inspects files carrying `com.apple.quarantine`, these files are written by this process, and
//! `tar`'s xattr unpacking stays off so an archive cannot carry one in either.

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The run contract this build implements (`docs/public/standalone-run-contract.md`).
pub const RUN_CONTRACT: u64 = 1;
const PACKAGE_NAME: &str = concat!(env!("BRAND_SLUG"), "-standalone");
/// Free space wanted beyond the unpacked size, so a full disk is said up front and the database
/// has somewhere to start.
const SPARE_BYTES: u64 = 256 * 1024 * 1024;

/// Where the package and its data live.
#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: PathBuf) -> Self {
        Layout { root }
    }

    pub fn package(&self) -> PathBuf {
        self.root.join("package")
    }

    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn staging(&self) -> PathBuf {
        self.root.join("package.installing")
    }

    fn retired(&self) -> PathBuf {
        self.root.join("package.old")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where an archive sits while it downloads: on the same disk as the package.
    pub fn download(&self) -> PathBuf {
        self.root.join("package.download")
    }

    fn manifest(&self) -> PathBuf {
        self.package().join("manifest.json")
    }

    /// The highest version a release install has put here (security review S-33). Beside the package
    /// rather than in it, so deleting the package — or the data — does not reopen older signed ones.
    fn highest(&self) -> PathBuf {
        self.root.join("highest-version")
    }

    pub fn highest_installed(&self) -> Option<String> {
        let text = fs::read_to_string(self.highest()).ok()?;
        let version = text.trim();
        semver::Version::parse(version).is_ok().then(|| version.to_string())
    }

    /// Raises the mark to `version`; never lowers it.
    pub fn record_installed(&self, version: &str) -> io::Result<()> {
        if self.highest_installed().is_some_and(|highest| !is_newer(version, &highest)) {
            return Ok(());
        }
        fs::write(self.highest(), version)
    }

    /// Whether a package is unpacked here. Install swaps directories, so this is never half true.
    pub fn is_installed(&self) -> bool {
        self.manifest().is_file()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub node: String,
    pub script: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveInfo {
    /// The archive's name in the release: a file name, never a path or URL.
    #[serde(default)]
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub unpacked_size: u64,
}

/// `manifest.json` in the package, and the same plus `archive`/`signature` beside the archive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub platform: String,
    pub arch: String,
    pub run_contract: u64,
    pub app_version_range: String,
    pub entry: Entry,
    #[serde(default)]
    pub archive: Option<ArchiveInfo>,
    /// What `tauri signer sign` writes to a `.sig` file. `null` for an unsigned development build.
    #[serde(default)]
    pub signature: Option<String>,
    /// What changed, newest first. Only for showing: a broken entry must not stop an install. Named
    /// by the manifest format, which the release scripts write.
    #[serde(rename = "notes", default, deserialize_with = "lenient_changelog", skip_serializing_if = "Vec::is_empty")]
    pub changelog: Vec<ChangelogEntry>,
}

/// One version's entry from `CHANGELOG.md`, in both languages. Plain text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangelogEntry {
    pub version: String,
    #[serde(default)]
    pub ko: String,
    #[serde(default)]
    pub en: String,
}

fn lenient_changelog<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<ChangelogEntry>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq)]
pub enum PackageError {
    /// The manifest is missing, not JSON, or lacks a field.
    Unreadable(String),
    NotAPackage,
    WrongPlatform { package: String, here: String },
    /// A run contract this build does not implement: the package must not run.
    Contract { package: u64 },
    /// The app is outside the range the package says it works with.
    AppVersion { app: String, range: String },
    Checksum { expected: String, actual: String },
    SizeMismatch { expected: u64, actual: u64 },
    Signature(String),
    SignatureMissing,
    NoSpace { needed: u64, available: u64 },
    /// Nothing is published at the release location.
    NoRelease,
    Offline(String),
    Download(String),
    /// More than the manifest promised, or more than any package should be.
    TooLarge,
    RedirectRefused,
    /// Below `floor`: the installed version, the highest a release installed here, or the one this
    /// app was built knowing of, whichever is highest (security review S-33).
    Downgrade { floor: String, offered: String },
    Cancelled,
    Io(String),
}

impl PackageError {
    /// Stable, matched on by the settings window.
    pub fn code(&self) -> &'static str {
        match self {
            PackageError::Unreadable(_) => "MANIFEST_UNREADABLE",
            PackageError::NotAPackage => "NOT_A_PACKAGE",
            PackageError::WrongPlatform { .. } => "WRONG_PLATFORM",
            PackageError::Contract { .. } => "CONTRACT_UNSUPPORTED",
            PackageError::AppVersion { .. } => "APP_VERSION_UNSUPPORTED",
            PackageError::Checksum { .. } => "CHECKSUM_MISMATCH",
            PackageError::SizeMismatch { .. } => "SIZE_MISMATCH",
            PackageError::Signature(_) => "SIGNATURE_INVALID",
            PackageError::SignatureMissing => "SIGNATURE_MISSING",
            PackageError::NoSpace { .. } => "NO_SPACE",
            PackageError::NoRelease => "NO_RELEASE",
            PackageError::Offline(_) => "OFFLINE",
            PackageError::Download(_) => "DOWNLOAD_FAILED",
            PackageError::TooLarge => "TOO_LARGE",
            PackageError::RedirectRefused => "REDIRECT_REFUSED",
            PackageError::Downgrade { .. } => "DOWNGRADE",
            PackageError::Cancelled => "CANCELLED",
            PackageError::Io(_) => "UNPACK_FAILED",
        }
    }
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackageError::Unreadable(why) => write!(f, "패키지 정보를 읽을 수 없습니다: {why}"),
            PackageError::NotAPackage => write!(f, "단독버전 패키지가 아닙니다"),
            PackageError::WrongPlatform { package, here } => {
                write!(f, "이 컴퓨터용 패키지가 아닙니다 (패키지 {package}, 이 컴퓨터 {here})")
            }
            PackageError::Contract { package } => write!(
                f,
                "이 앱이 실행할 수 없는 패키지입니다 (실행 계약 {package}, 앱 {RUN_CONTRACT}). 앱을 업데이트하세요"
            ),
            PackageError::AppVersion { app, range } => write!(
                f,
                "이 앱 버전({app})에서 쓸 수 없는 패키지입니다 (필요: {range}). 앱을 업데이트하세요"
            ),
            PackageError::Checksum { expected, actual } => write!(
                f,
                "패키지가 손상되었거나 변조되었습니다 (sha256 기대 {expected}, 실제 {actual})"
            ),
            PackageError::SizeMismatch { expected, actual } => {
                write!(f, "패키지 크기가 맞지 않습니다 (기대 {expected}, 실제 {actual})")
            }
            PackageError::Signature(why) => write!(f, "패키지 서명을 확인하지 못했습니다: {why}"),
            PackageError::SignatureMissing => write!(f, "패키지에 서명이 없어 설치하지 않습니다"),
            PackageError::NoRelease => write!(f, "아직 배포된 패키지가 없습니다"),
            PackageError::Offline(why) => write!(f, "인터넷에 연결할 수 없습니다: {why}"),
            PackageError::Download(why) => write!(f, "패키지를 다운로드하지 못했습니다: {why}"),
            PackageError::TooLarge => write!(f, "패키지가 허용된 크기보다 큽니다"),
            PackageError::RedirectRefused => write!(f, "허용되지 않은 주소로 연결되어 다운로드를 중지했습니다"),
            PackageError::Downgrade { floor, offered } => write!(
                f,
                "설치했던 버전이나 이 앱이 아는 배포 버전({floor})보다 오래된 패키지({offered})는 설치하지 않습니다"
            ),
            PackageError::Cancelled => write!(f, "다운로드를 취소했습니다"),
            PackageError::NoSpace { needed, available } => write!(
                f,
                "디스크 공간이 부족합니다 (필요 {} MB, 남은 공간 {} MB)",
                needed / 1_048_576,
                available / 1_048_576
            ),
            PackageError::Io(why) => write!(f, "패키지를 풀지 못했습니다: {why}"),
        }
    }
}

impl std::error::Error for PackageError {}

fn io_err(e: io::Error) -> PackageError {
    PackageError::Io(e.to_string())
}

/// What the install is doing, for the progress bar. `done`/`total` are bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Downloading,
    Verifying,
    Unpacking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

/// This computer in the manifest's vocabulary: Node's names, with `darwin` and `windows`.
pub fn platform_here() -> (&'static str, &'static str) {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match (std::env::consts::OS, std::env::consts::ARCH) {
        // One Windows package, x64: Windows on Arm runs it emulated.
        ("windows", _) => "x64",
        (_, "aarch64") => "arm64",
        (_, "x86_64") => "x64",
        (_, other) => other,
    };
    (platform, arch)
}

/// A semver range as the build script writes it (`>=0.1.0 <1.0.0`), which `semver` wants with commas.
fn in_range(version: &str, range: &str) -> bool {
    let comparators = range.split_whitespace().collect::<Vec<_>>().join(", ");
    match (
        semver::Version::parse(version),
        semver::VersionReq::parse(&comparators),
    ) {
        (Ok(version), Ok(req)) => req.matches(&version),
        _ => false,
    }
}

/// Whether `candidate` is a later version than `current`. False when either is not a version.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!(
        (semver::Version::parse(candidate), semver::Version::parse(current)),
        (Ok(candidate), Ok(current)) if candidate > current
    )
}

/// Whether `candidate` is an earlier version than `current`.
pub fn is_older(candidate: &str, current: &str) -> bool {
    is_newer(current, candidate)
}

/// Whether this build may run the package. Checked before unpacking and again before every start,
/// because the app can be updated (or rolled back) under an installed package.
pub fn check_compatible(manifest: &Manifest, app_version: &str) -> Result<(), PackageError> {
    if manifest.name != PACKAGE_NAME {
        return Err(PackageError::NotAPackage);
    }
    let (platform, arch) = platform_here();
    if manifest.platform != platform || manifest.arch != arch {
        return Err(PackageError::WrongPlatform {
            package: format!("{}-{}", manifest.platform, manifest.arch),
            here: format!("{platform}-{arch}"),
        });
    }
    if manifest.run_contract != RUN_CONTRACT {
        return Err(PackageError::Contract {
            package: manifest.run_contract,
        });
    }
    if !in_range(app_version, &manifest.app_version_range) {
        return Err(PackageError::AppVersion {
            app: app_version.to_string(),
            range: manifest.app_version_range.clone(),
        });
    }
    Ok(())
}

fn read_manifest(path: &Path) -> Result<Manifest, PackageError> {
    let text = fs::read_to_string(path)
        .map_err(|e| PackageError::Unreadable(format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| PackageError::Unreadable(e.to_string()))
}

/// The manifest of the unpacked package.
pub fn installed_manifest(layout: &Layout) -> Result<Manifest, PackageError> {
    read_manifest(&layout.manifest())
}

/// Resolves a manifest path inside the package. The manifest is trusted only as far as the archive
/// was verified, and an entry that leaves the package would be somebody else's program.
pub fn entry_path(package: &Path, relative: &str) -> Result<PathBuf, PackageError> {
    let path = Path::new(relative);
    if path.components().any(|c| !matches!(c, Component::Normal(_))) || relative.is_empty() {
        return Err(PackageError::Unreadable(format!("잘못된 실행 경로: {relative}")));
    }
    Ok(package.join(path))
}

fn sha256_of(path: &Path, size: u64, progress: &dyn Fn(Progress)) -> Result<String, PackageError> {
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path).map_err(io_err)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(Progress {
            phase: Phase::Verifying,
            done,
            total: size,
        });
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Whether a package has to prove where it came from.
pub enum SignatureCheck<'a> {
    /// From the network: `public_key` is the updater key, as `tauri.conf.json` holds it.
    Required { public_key: &'a str },
    /// A file picked in a debug build. Only its manifest vouches for it.
    LocalFile,
}

/// Decodes the base64 wrapper Tauri puts around minisign's text formats.
fn minisign_text(what: &str, encoded: &str) -> Result<String, PackageError> {
    STANDARD
        .decode(encoded.trim())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| PackageError::Signature(format!("{what}을 읽을 수 없습니다")))
}

/// The same check the updater plugin makes on an app update, with the same key. Whole-file: the
/// archive is bounded by the download cap, and a legacy (non-prehashed) signature has no other way.
fn verify_signature(signature: Option<&str>, archive: &Path, public_key: &str) -> Result<(), PackageError> {
    let signature = signature
        .filter(|s| !s.trim().is_empty())
        .ok_or(PackageError::SignatureMissing)?;
    let key = minisign_verify::PublicKey::decode(&minisign_text("공개키", public_key)?)
        .map_err(|e| PackageError::Signature(e.to_string()))?;
    let signature = minisign_verify::Signature::decode(&minisign_text("서명", signature)?)
        .map_err(|e| PackageError::Signature(e.to_string()))?;
    let data = fs::read(archive).map_err(io_err)?;
    key.verify(&data, &signature, true)
        .map_err(|e| PackageError::Signature(e.to_string()))
}

/// Counts the archive's bytes as the decoder reads them, so the unpack moves with the work instead
/// of standing still through a large entry.
struct Counted<'a, R> {
    inner: R,
    done: u64,
    reported: u64,
    total: u64,
    progress: &'a dyn Fn(Progress),
}

/// How much of the archive is read between two reports.
const REPORT_EVERY: u64 = 256 * 1024;

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done += n as u64;
        if self.done - self.reported >= REPORT_EVERY {
            self.reported = self.done;
            (self.progress)(Progress { phase: Phase::Unpacking, done: self.done, total: self.total });
        }
        Ok(n)
    }
}

fn unpack(archive: &Path, dest: &Path, progress: &dyn Fn(Progress)) -> Result<(), PackageError> {
    fs::create_dir_all(dest).map_err(io_err)?;
    let file = File::open(archive).map_err(io_err)?;
    let total = file.metadata().map_err(io_err)?.len();
    progress(Progress { phase: Phase::Unpacking, done: 0, total });
    let counted = Counted { inner: file, done: 0, reported: 0, total, progress };
    let reader = BufReader::with_capacity(1 << 20, counted);
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(reader));
    tar.set_preserve_permissions(true);
    tar.set_preserve_mtime(true);
    // Never: a quarantine attribute in the archive would stop the bundled node from launching.
    tar.set_unpack_xattrs(false);
    for entry in tar.entries().map_err(io_err)? {
        let mut entry = entry.map_err(io_err)?;
        // `unpack_in` refuses a path that leaves `dest`, by answering false.
        if !entry.unpack_in(dest).map_err(io_err)? {
            return Err(PackageError::Io(format!(
                "패키지 밖을 가리키는 항목: {}",
                entry.path().map(|p| p.display().to_string()).unwrap_or_default()
            )));
        }
    }
    // The decoder stops at the end of the stream, which may be before a read that comes back empty.
    progress(Progress { phase: Phase::Unpacking, done: total, total });
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), PackageError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// Installs a local package file against the manifest beside it, with no signature to check: for
/// debug builds. The server must be stopped first. The data folder is not touched.
pub fn install(
    archive: &Path,
    manifest_path: &Path,
    layout: &Layout,
    app_version: &str,
    progress: &dyn Fn(Progress),
) -> Result<Manifest, PackageError> {
    let manifest = read_manifest(manifest_path)?;
    verify_archive(archive, &manifest, app_version, SignatureCheck::LocalFile, progress)?;
    replace_package(archive, &manifest, layout, progress)
}

/// Everything that decides whether `archive` may be unpacked. Writes nothing.
pub fn verify_archive(
    archive: &Path,
    manifest: &Manifest,
    app_version: &str,
    signature: SignatureCheck,
    progress: &dyn Fn(Progress),
) -> Result<(), PackageError> {
    check_compatible(manifest, app_version)?;
    let info = manifest
        .archive
        .clone()
        .ok_or_else(|| PackageError::Unreadable("archive 항목이 없습니다".to_string()))?;

    let actual_size = fs::metadata(archive).map_err(io_err)?.len();
    if actual_size != info.size {
        return Err(PackageError::SizeMismatch {
            expected: info.size,
            actual: actual_size,
        });
    }
    let actual = sha256_of(archive, actual_size, progress)?;
    if !actual.eq_ignore_ascii_case(&info.sha256) {
        return Err(PackageError::Checksum {
            expected: info.sha256,
            actual,
        });
    }
    if let SignatureCheck::Required { public_key } = signature {
        verify_signature(manifest.signature.as_deref(), archive, public_key)?;
    }
    Ok(())
}

/// Unpacks a verified archive and swaps it in, replacing whatever package is there. The server must
/// be stopped first; a failure leaves the previous package in place. The data folder is not touched.
pub fn replace_package(
    archive: &Path,
    manifest: &Manifest,
    layout: &Layout,
    progress: &dyn Fn(Progress),
) -> Result<Manifest, PackageError> {
    let info = manifest
        .archive
        .clone()
        .ok_or_else(|| PackageError::Unreadable("archive 항목이 없습니다".to_string()))?;
    fs::create_dir_all(&layout.root).map_err(io_err)?;
    let needed = info.unpacked_size + SPARE_BYTES;
    let available = fs2::available_space(&layout.root).map_err(io_err)?;
    if available < needed {
        return Err(PackageError::NoSpace { needed, available });
    }

    // A previous attempt that died halfway left these.
    remove_if_present(&layout.staging())?;
    remove_if_present(&layout.retired())?;
    if let Err(e) = unpack(archive, &layout.staging(), progress) {
        let _ = remove_if_present(&layout.staging());
        return Err(e);
    }

    // The archive is what was verified; the manifest inside it is what later starts will read.
    let inner = read_manifest(&layout.staging().join("manifest.json"))?;
    if inner.name != manifest.name
        || inner.version != manifest.version
        || inner.platform != manifest.platform
        || inner.arch != manifest.arch
        || inner.run_contract != manifest.run_contract
        || inner.app_version_range != manifest.app_version_range
    {
        let _ = remove_if_present(&layout.staging());
        return Err(PackageError::NotAPackage);
    }
    for entry in [&inner.entry.node, &inner.entry.script] {
        if !entry_path(&layout.staging(), entry)?.is_file() {
            let _ = remove_if_present(&layout.staging());
            return Err(PackageError::NotAPackage);
        }
    }

    if layout.package().exists() {
        fs::rename(layout.package(), layout.retired()).map_err(io_err)?;
    }
    if let Err(e) = fs::rename(layout.staging(), layout.package()) {
        // Put the previous package back rather than leave none.
        let _ = fs::rename(layout.retired(), layout.package());
        return Err(io_err(e));
    }
    let _ = remove_if_present(&layout.retired());
    Ok(inner)
}

/// Removes the package. The data folder stays, and comes back with the next install.
pub fn delete_package(layout: &Layout) -> Result<(), PackageError> {
    remove_if_present(&layout.package())?;
    remove_if_present(&layout.staging())?;
    remove_if_present(&layout.retired())?;
    let _ = fs::remove_file(layout.download());
    Ok(())
}

/// Removes the data folder: database, attachments, logs and `server.json`. The package stays.
pub fn delete_data(layout: &Layout) -> Result<(), PackageError> {
    remove_if_present(&layout.data())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const APP: &str = "0.3.0";

    /// A signature `tauri signer sign` (CLI 2.12.4) produced with a throwaway key, and that key's
    /// public half as `tauri.conf.json` would hold it. Proves the format the build script publishes.
    const REAL_CLI_DATA: &[u8] = b"standalone signature fixture\n";
    const REAL_CLI_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDI4QTRGQzc1ODk2QTYzRTkKUldUcFkycUpkZnlrS01zZTV3R1U4c1pzZ25BakwvdzR2L29HT0tYTDYzandNNHdsZS9YMVZmckkK";
    const REAL_CLI_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUcFkycUpkZnlrS09oQkE2cFpXU2tkVmhRMXJQdWVGdE1KblVWbmdRQW1XREtxTWN6MWNzVGNLaTMremswNUhYdWl5SEJwbTRKeUxJNURFMk4vYWg2bEdYdHNBR216SkFZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk0MjAxNjI1CWZpbGU6ZGF0YQo3SnRqbUZ6S1pzY2ZvTkI5UmxRdk5IekhadFVuOGpJcUhLdk9NUk0zRk4rZkpSMFp2NUY0ZVRSUCtjRlNlYUdtU1p6TTF4Q0IyQ3pndlY4NFRQMGJEQT09Cg==";

    #[test]
    fn a_signature_from_the_real_signer_verifies_and_only_for_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("signed");
        fs::write(&file, REAL_CLI_DATA).unwrap();
        assert_eq!(verify_signature(Some(REAL_CLI_SIGNATURE), &file, REAL_CLI_PUBLIC_KEY), Ok(()));

        fs::write(&file, b"changed").unwrap();
        assert_eq!(
            verify_signature(Some(REAL_CLI_SIGNATURE), &file, REAL_CLI_PUBLIC_KEY).unwrap_err().code(),
            "SIGNATURE_INVALID"
        );
    }

    #[test]
    fn a_broken_signature_or_key_is_a_refusal_rather_than_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("signed");
        fs::write(&file, REAL_CLI_DATA).unwrap();
        for bad in ["", "   "] {
            assert_eq!(
                verify_signature(Some(bad), &file, REAL_CLI_PUBLIC_KEY),
                Err(PackageError::SignatureMissing)
            );
        }
        assert_eq!(verify_signature(None, &file, REAL_CLI_PUBLIC_KEY), Err(PackageError::SignatureMissing));
        for bad in ["not base64!", "bm90IGEgc2lnbmF0dXJl"] {
            assert_eq!(
                verify_signature(Some(bad), &file, REAL_CLI_PUBLIC_KEY).unwrap_err().code(),
                "SIGNATURE_INVALID"
            );
            assert_eq!(
                verify_signature(Some(REAL_CLI_SIGNATURE), &file, bad).unwrap_err().code(),
                "SIGNATURE_INVALID"
            );
        }
    }

    pub(crate) fn manifest() -> Manifest {
        let (platform, arch) = platform_here();
        Manifest {
            name: PACKAGE_NAME.into(),
            version: "0.1.0".into(),
            platform: platform.into(),
            arch: arch.into(),
            run_contract: RUN_CONTRACT,
            app_version_range: ">=0.1.0 <1.0.0".into(),
            entry: Entry {
                node: "node/bin/node".into(),
                script: "server/start.js".into(),
            },
            archive: None,
            signature: None,
            changelog: vec![],
        }
    }

    /// A small real `.tar.xz` holding what an installer needs to find.
    pub(crate) fn write_package(dir: &Path, m: &Manifest) -> (PathBuf, PathBuf) {
        let archive_path = dir.join("pkg.tar.xz");
        let file = File::create(&archive_path).unwrap();
        let mut tar = tar::Builder::new(xz2::write::XzEncoder::new(file, 1));
        let inner = serde_json::to_vec(m).unwrap();
        let mut add = |name: &str, body: &[u8], mode: u32| {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            tar.append_data(&mut header, name, body).unwrap();
        };
        add("manifest.json", &inner, 0o644);
        add("node/bin/node", b"#!/bin/sh\n", 0o755);
        add("server/start.js", b"// entry\n", 0o644);
        tar.into_inner().unwrap().finish().unwrap();

        let bytes = fs::read(&archive_path).unwrap();
        let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        let mut outer = m.clone();
        outer.archive = Some(ArchiveInfo {
            file: "pkg.tar.xz".into(),
            sha256: sha,
            size: bytes.len() as u64,
            unpacked_size: 1024,
        });
        let manifest_path = dir.join("pkg.json");
        fs::write(&manifest_path, serde_json::to_vec(&outer).unwrap()).unwrap();
        (archive_path, manifest_path)
    }

    fn layout(dir: &Path) -> Layout {
        Layout::new(dir.join("standalone"))
    }

    #[test]
    fn this_build_runs_only_the_contract_platform_and_range_it_was_made_for() {
        let good = manifest();
        assert_eq!(check_compatible(&good, APP), Ok(()));

        let m = Manifest { run_contract: RUN_CONTRACT + 1, ..good.clone() };
        assert_eq!(check_compatible(&m, APP).unwrap_err().code(), "CONTRACT_UNSUPPORTED");

        let m = Manifest { platform: "beos".into(), ..good.clone() };
        assert_eq!(check_compatible(&m, APP).unwrap_err().code(), "WRONG_PLATFORM");

        let m = Manifest { name: "something-else".into(), ..good.clone() };
        assert_eq!(check_compatible(&m, APP).unwrap_err().code(), "NOT_A_PACKAGE");

        assert_eq!(check_compatible(&good, "1.0.0").unwrap_err().code(), "APP_VERSION_UNSUPPORTED");
        assert_eq!(check_compatible(&good, "0.0.9").unwrap_err().code(), "APP_VERSION_UNSUPPORTED");
        let m = Manifest { app_version_range: "not a range".into(), ..good };
        assert_eq!(check_compatible(&m, APP).unwrap_err().code(), "APP_VERSION_UNSUPPORTED");
    }

    #[test]
    fn a_verified_archive_is_unpacked_and_keeps_the_executable_bit() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let layout = layout(dir.path());
        let seen = std::cell::RefCell::new(Vec::new());
        install(&archive, &manifest_path, &layout, APP, &|p| seen.borrow_mut().push(p.phase)).unwrap();

        assert!(layout.is_installed());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(layout.package().join("node/bin/node")).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        let seen = seen.into_inner();
        assert!(seen.contains(&Phase::Verifying) && seen.contains(&Phase::Unpacking));
        assert!(!layout.staging().exists());
    }

    /// The unpack counts the archive as it is read: from nothing, never backwards, to all of it.
    #[test]
    fn the_unpack_reports_the_archive_read_so_far() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let size = fs::metadata(&archive).unwrap().len();
        let seen = std::cell::RefCell::new(Vec::new());
        install(&archive, &manifest_path, &layout(dir.path()), APP, &|p| {
            if p.phase == Phase::Unpacking {
                seen.borrow_mut().push((p.done, p.total));
            }
        })
        .unwrap();
        let seen = seen.into_inner();
        assert_eq!(seen.first(), Some(&(0, size)), "shown before the first byte");
        assert_eq!(seen.last(), Some(&(size, size)), "and finished at the end");
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn a_changed_archive_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        // Same length, so it gets as far as the hash.
        let mut bytes = fs::read(&archive).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&archive, bytes).unwrap();

        let layout = layout(dir.path());
        let err = install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap_err();
        assert_eq!(err.code(), "CHECKSUM_MISMATCH");
        assert!(!layout.is_installed());
        assert!(!layout.staging().exists());
    }

    #[test]
    fn a_wrong_size_is_refused_without_hashing() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let mut outer: Manifest = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        outer.archive.as_mut().unwrap().size += 1;
        fs::write(&manifest_path, serde_json::to_vec(&outer).unwrap()).unwrap();
        let err = install(&archive, &manifest_path, &layout(dir.path()), APP, &|_| {}).unwrap_err();
        assert_eq!(err.code(), "SIZE_MISMATCH");
    }

    #[test]
    fn reinstalling_replaces_the_package_and_leaves_the_data_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let layout = layout(dir.path());
        install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap();
        fs::create_dir_all(layout.data()).unwrap();
        fs::write(layout.data().join("db"), b"mine").unwrap();
        fs::write(layout.package().join("stale-file"), b"old").unwrap();

        install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap();
        assert!(!layout.package().join("stale-file").exists(), "the old package is gone whole");
        assert_eq!(fs::read(layout.data().join("db")).unwrap(), b"mine");
    }

    #[test]
    fn an_inner_manifest_that_disagrees_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &Manifest { version: "9.9.9".into(), ..manifest() });
        let mut outer: Manifest = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        outer.version = "0.1.0".into();
        fs::write(&manifest_path, serde_json::to_vec(&outer).unwrap()).unwrap();
        let layout = layout(dir.path());
        let err = install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap_err();
        assert_eq!(err.code(), "NOT_A_PACKAGE");
        assert!(!layout.is_installed());
    }

    #[cfg(windows)]
    #[test]
    fn windows_always_asks_for_the_x64_package() {
        assert_eq!(platform_here(), ("windows", "x64"));
    }

    #[test]
    fn an_entry_cannot_leave_the_package() {
        let pkg = Path::new("/pkg");
        assert_eq!(entry_path(pkg, "node/bin/node").unwrap(), pkg.join("node/bin/node"));
        for bad in ["../evil", "/usr/bin/env", "server/../../evil", ""] {
            assert!(entry_path(pkg, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn deleting_the_package_keeps_the_data_for_a_reinstall() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let layout = layout(dir.path());
        install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap();
        fs::create_dir_all(layout.data()).unwrap();
        fs::write(layout.data().join("app.db"), b"mine").unwrap();

        delete_package(&layout).unwrap();
        assert!(!layout.is_installed());
        assert_eq!(fs::read(layout.data().join("app.db")).unwrap(), b"mine", "the data is untouched");

        install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap();
        assert!(layout.is_installed());
        assert_eq!(fs::read(layout.data().join("app.db")).unwrap(), b"mine", "and the reinstall finds it");
    }

    #[test]
    fn the_highest_version_only_rises_and_outlives_both_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        assert_eq!(layout.highest_installed(), None);
        fs::create_dir_all(layout.root()).unwrap();
        layout.record_installed("0.2.0").unwrap();
        layout.record_installed("0.1.5").unwrap();
        assert_eq!(layout.highest_installed().as_deref(), Some("0.2.0"), "never lowered");
        layout.record_installed("0.10.0").unwrap();
        assert_eq!(layout.highest_installed().as_deref(), Some("0.10.0"), "compared as versions, not text");
        delete_package(&layout).unwrap();
        delete_data(&layout).unwrap();
        assert_eq!(layout.highest_installed().as_deref(), Some("0.10.0"));
        fs::write(layout.root().join("highest-version"), "not a version").unwrap();
        assert_eq!(layout.highest_installed(), None, "a damaged mark is no mark");
    }

    #[test]
    fn deleting_the_data_keeps_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, manifest_path) = write_package(dir.path(), &manifest());
        let layout = layout(dir.path());
        install(&archive, &manifest_path, &layout, APP, &|_| {}).unwrap();
        fs::create_dir_all(layout.data().join("logs")).unwrap();
        fs::write(layout.data().join("server.json"), br#"{"port":20000}"#).unwrap();

        delete_data(&layout).unwrap();
        assert!(layout.is_installed(), "the package stays");
        assert!(!layout.data().exists(), "all of the data goes");
    }

    #[test]
    fn data_can_be_deleted_with_no_package_installed_and_deleting_nothing_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.data()).unwrap();
        assert!(!layout.is_installed());
        delete_data(&layout).unwrap();
        assert!(!layout.data().exists());
        delete_data(&layout).unwrap();
        delete_package(&layout).unwrap();
    }
}
