//! Putting the engine and a model on this computer, in two folders only this user can open. The
//! engine and the model files are shared by every Ari app of this user (this template and the apps
//! made from it, each with its own identifier), so a model one app downloaded is not downloaded again:
//!
//! ```text
//! <user data folder>/Ari/localmodel/  0700, shared (`SHARED_FOLDER`)
//!   engine/<tag>/<top folder>/    an unpacked engine, LICENSE and all; moved in whole once unpacked
//!                                 (llama.cpp's, and on Apple Silicon the MLX one beside it)
//!   models/<file>                 downloaded models: catalog files, or `hub-<16 hex>.gguf`
//!   users/<app id>.json           the model files each app uses; a file another app lists is not deleted
//!
//! <app data folder>/localmodel/   0700, this app's own
//!   downloads/<archive>.tar.gz    the engine archive while it downloads (`.zip` on Windows); gone once unpacked
//!   downloads/<file>.part         a model while it downloads; moved into the shared `models/` once checked
//!   state.json                    which model is selected (`selection`)
//!   server.pid                    the running server's pid (`server::cleanup_orphan`)
//!   run/                          the server's own folder: its socket while it runs, its TMPDIR —
//!                                 the one place it may write (`server::SANDBOX_PROFILE`)
//!   mlx.pid, run-mlx/             the same for the MLX engine, which may run beside it: its HOME and
//!                                 TMPDIR (`server::MLX_PROFILE`)
//! ```
//!
//! Each app keeps one downloaded model, but deletes a shared file only when no other app's
//! `users/` marker names it, and goes on when a file cannot be deleted (on Windows, one another
//! app's server has open). An unreadable marker deletes nothing.
//!
//! Size and SHA-256 are matched against the catalog — or, for a hub file, against what Hugging
//! Face's API reported for a fixed commit — as the files download (`download::fetch`). At launch,
//! as for the Standalone package (S-33), only the pinned tag's engine folder runs, with the model
//! file of the recorded name and size; the hash is not taken again.
//!
//! The archive is checked entry by entry as it is unpacked: regular files, folders and symbolic
//! links only, all under its one top folder, no absolute path and no `..`, a link only to a name
//! in its own folder, and a cap on the unpacked size. Modes are not the archive's — folders 0700,
//! files 0600, 0700 for a file that had an execute bit — and no extended attribute is carried over,
//! so no quarantine flag comes in with it.
//!
//! On Windows the engine is a `.zip` with no top folder, unpacked into `<top folder>` by the same
//! rules: regular files and folders only (no link of any kind), relative names without `..`, a
//! drive or a root, and the same cap. The folder's access is the app data folder's, which is this
//! user's; no zone mark is written, so no "downloaded from the internet" flag comes in either.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::download::{self, DownloadError, Pin};
use crate::storage::create_private_dir;

use super::catalog::{Engine, EngineKind, Model, Packing, ENGINE, MODELS};
use super::selection::HubPin;
/// The shared folder, under the OS's per-user data folder: `%APPDATA%\Ari\localmodel` on
/// Windows, `~/Library/Application Support/Ari/localmodel` on macOS, `~/.local/share/Ari/localmodel`
/// on Linux.
pub const SHARED_FOLDER: [&str; 2] = ["Ari", "localmodel"];
/// More than any marker an app writes.
const MAX_MARKER_BYTES: u64 = 64 << 10;
const MARKER_VERSION: u32 = 1;

/// The module's two folders — the shared one (engine, models, markers) and this app's own (state,
/// partial downloads, the server's run folder) — and the app's identifier, which names its marker.
#[derive(Clone)]
pub struct Layout {
    shared: PathBuf,
    own: PathBuf,
    app: String,
}

impl Layout {
    /// `shared`: the folder every Ari app uses; `own`: this app's; `app`: its identifier.
    pub fn new(shared: PathBuf, own: PathBuf, app: &str) -> Self {
        Layout { shared, own, app: marker_name(app) }
    }

    /// Both folders under `dir`, for an app called `test.app`.
    #[cfg(test)]
    pub fn in_dir(dir: &Path) -> Self {
        Layout::new(dir.join("shared"), dir.join("app"), "test.app")
    }

    /// This app's folder.
    pub fn root(&self) -> &Path {
        &self.own
    }

    /// The folder every Ari app shares.
    pub fn shared_root(&self) -> &Path {
        &self.shared
    }

    fn engines(&self) -> PathBuf {
        self.shared.join("engine")
    }

    /// Where the engine runs: `llama-server` with its libraries and LICENSE beside it.
    pub fn engine_home(&self) -> PathBuf {
        self.engine_home_of(&ENGINE)
    }

    pub fn engine_bin(&self) -> PathBuf {
        self.engine_bin_of(&ENGINE)
    }

    /// Where `engine` runs: its binary with its libraries and LICENSE beside it.
    pub fn engine_home_of(&self, engine: &Engine) -> PathBuf {
        self.engines().join(engine.tag).join(engine.dir)
    }

    pub fn engine_bin_of(&self, engine: &Engine) -> PathBuf {
        self.engine_home_of(engine).join(engine.binary)
    }

    pub fn engine_installed_of(&self, engine: &Engine) -> bool {
        is_file(&self.engine_bin_of(engine))
    }

    /// Downloaded model files (catalog and hub ones), shared by every Ari app.
    pub fn models_dir(&self) -> PathBuf {
        self.shared.join("models")
    }

    pub fn model_file(&self, model: &Model) -> PathBuf {
        self.models_dir().join(model.file)
    }

    /// Whether `model` is in the shared `models/` at its pinned size (this app or another Ari app
    /// downloaded it): adding it then fetches nothing.
    pub fn model_on_disk(&self, model: &Model) -> bool {
        has_size(&self.model_file(model), model.bytes)
    }

    /// The apps' markers: `<app id>.json`, the model files each uses.
    fn users_dir(&self) -> PathBuf {
        self.shared.join("users")
    }

    fn marker(&self) -> PathBuf {
        self.users_dir().join(format!("{}.json", self.app))
    }

    /// This app's downloads while they come: the engine archive, and a model before it moves to
    /// the shared `models/`.
    pub fn downloads(&self) -> PathBuf {
        self.own.join("downloads")
    }

    /// Where model `file`'s download keeps its bytes until they are all there and checked.
    pub fn partial(&self, file: &str) -> PathBuf {
        download::part_of(&self.downloads().join(file))
    }

    /// The running server's own folder: its socket and temporary files, and the only place under
    /// the module's folders it may write.
    pub fn run_dir(&self) -> PathBuf {
        self.run_dir_of(EngineKind::Llama)
    }

    pub fn pidfile(&self) -> PathBuf {
        self.pidfile_of(EngineKind::Llama)
    }

    /// The run folder of `kind`'s server: one each, so both may run at once.
    pub fn run_dir_of(&self, kind: EngineKind) -> PathBuf {
        match kind {
            EngineKind::Llama => self.own.join("run"),
            EngineKind::Mlx => self.own.join("run-mlx"),
        }
    }

    /// The pid file of `kind`'s one server from before a server ran a model each.
    pub fn pidfile_of(&self, kind: EngineKind) -> PathBuf {
        match kind {
            EngineKind::Llama => self.own.join("server.pid"),
            EngineKind::Mlx => self.own.join("mlx.pid"),
        }
    }

    /// The run folder of model `alias`'s server: one a model, under its engine's, so any number run
    /// at once. Named by a hash, so the socket's path stays short.
    pub fn slot_dir(&self, kind: EngineKind, alias: &str) -> PathBuf {
        self.run_dir_of(kind).join(slot_name(alias))
    }

    /// The pid file of model `alias`'s server, beside its run folder (which the child may write; this
    /// it may not).
    pub fn slot_pidfile(&self, kind: EngineKind, alias: &str) -> PathBuf {
        self.run_dir_of(kind).join(format!("{}.pid", slot_name(alias)))
    }

    /// The pid files of `kind`'s servers a run left.
    pub fn slot_pidfiles(&self, kind: EngineKind) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.run_dir_of(kind)) else { return Vec::new() };
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "pid") && is_file(p)).collect()
    }

    pub fn engine_installed(&self) -> bool {
        is_file(&self.engine_bin())
    }

    /// The engine binary in this app's own folder from before the shared one, when it is there: a
    /// server a run that died left may still run it.
    pub fn old_engine_bin(&self) -> Option<PathBuf> {
        Some(self.own.join("engine").join(ENGINE.tag).join(ENGINE.dir).join(ENGINE.binary)).filter(|p| is_file(p))
    }

    /// The model folder of this app's own from before the shared folder; [`migrate`] empties it.
    fn old_models_dir(&self) -> PathBuf {
        self.own.join("models")
    }

    /// A catalog file of the catalog's size in this app's old `models/`: what an install from
    /// before `state.json` implies. A file in the shared folder implies nothing — another app may
    /// have put it there.
    pub fn installed_model(&self) -> Option<&'static Model> {
        MODELS.iter().find(|m| has_size(&self.old_models_dir().join(m.file), m.bytes))
    }
}

/// 12 hex of the SHA-256 of a model's alias.
fn slot_name(alias: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(alias.as_bytes())[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// A regular file, not a link.
fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_file())
}

/// A regular file of `bytes` bytes.
fn has_size(path: &Path, bytes: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_file() && md.len() == bytes)
}

/// An app identifier as a file name: `[A-Za-z0-9._-]`, anything else `_`, no leading dot, at most
/// 128 characters; `app` when nothing is left.
fn marker_name(id: &str) -> String {
    let name: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .skip_while(|c| *c == '.')
        .take(128)
        .collect();
    if name.is_empty() { "app".into() } else { name }
}

/// What a marker holds.
#[derive(Serialize, Deserialize)]
struct Marker {
    version: u32,
    models: Vec<String>,
    /// For each Hugging Face file of `models`, where it came from: another Ari app lists it in its
    /// found list and adds it as the same shared file. Absent from markers of older apps, which
    /// read a marker with it as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hub: BTreeMap<String, SharedHub>,
}

/// What a marker says of a Hugging Face file it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedHub {
    pub label: String,
    pub bytes: u64,
    pub hub: HubPin,
}

/// Writes this app's marker: the shared model files it uses (`files`), and what `hub` says of
/// those of them from Hugging Face. Written whole to a temporary name and renamed.
pub fn write_marker(layout: &Layout, files: &[&str], hub: &[(&str, SharedHub)]) -> Result<(), String> {
    use std::io::Write;
    let users = layout.users_dir();
    create_private_dir(&users).map_err(|e| e.to_string())?;
    let mut models: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    models.sort();
    models.dedup();
    let hub = hub.iter().filter(|(f, _)| files.contains(f)).map(|(f, h)| (f.to_string(), h.clone())).collect();
    let bytes = serde_json::to_vec_pretty(&Marker { version: MARKER_VERSION, models, hub }).map_err(|e| e.to_string())?;
    let temp = users.join(format!(".{}.{}", layout.app, uuid::Uuid::new_v4()));
    let written = new_file(&temp, false)
        .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&temp, layout.marker()));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map_err(|e| format!("내장 모델의 사용 표시를 쓰지 못했습니다: {e}"))
}

/// The model files other apps' markers name; `None` when one cannot be read, so nothing is deleted.
pub fn used_by_others(layout: &Layout) -> Option<HashSet<String>> {
    let mut used = HashSet::new();
    let entries = match fs::read_dir(layout.users_dir()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(used),
        Err(_) => return None,
    };
    let own = format!("{}.json", layout.app);
    for entry in entries {
        let name = entry.ok()?.file_name().to_string_lossy().into_owned();
        // A marker being written, or not a marker.
        if name.starts_with('.') || !name.ends_with(".json") || name == own {
            continue;
        }
        let path = layout.users_dir().join(&name);
        let md = fs::symlink_metadata(&path).ok()?;
        if !md.is_file() || md.len() > MAX_MARKER_BYTES {
            return None;
        }
        let marker: Marker = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
        if marker.version != MARKER_VERSION {
            return None;
        }
        used.extend(marker.models);
    }
    Some(used)
}

/// The Hugging Face files other Ari apps use, as their markers describe them, by file name: each
/// a well-formed entry of a file that marker names, its name the one its SHA-256 gives, and in
/// `models/` a regular file of the size it says. A marker that cannot be read is passed over.
pub fn shared_by_others(layout: &Layout) -> BTreeMap<String, SharedHub> {
    let mut out = BTreeMap::new();
    let Ok(entries) = fs::read_dir(layout.users_dir()) else { return out };
    let own = format!("{}.json", layout.app);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".json") || name == own {
            continue;
        }
        let path = layout.users_dir().join(&name);
        let Ok(md) = fs::symlink_metadata(&path) else { continue };
        if !md.is_file() || md.len() > MAX_MARKER_BYTES {
            continue;
        }
        let Some(marker) = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Marker>(&b).ok()) else { continue };
        if marker.version != MARKER_VERSION {
            continue;
        }
        for (file, shared) in marker.hub {
            let sha = &shared.hub.sha256;
            let well_formed = sha.len() == 64
                && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && super::selection::hub_file(sha) == file
                && marker.models.contains(&file)
                && !shared.label.trim().is_empty()
                && !shared.hub.repo.is_empty();
            let in_place = || fs::symlink_metadata(layout.models_dir().join(&file)).is_ok_and(|m| m.is_file() && m.len() == shared.bytes);
            if well_formed && !out.contains_key(&file) && in_place() {
                out.insert(file, shared);
            }
        }
    }
    out
}

/// A model file name in the shared `models/`: not a temporary or partial file.
fn is_model_name(name: &str) -> bool {
    !name.starts_with('.') && !name.ends_with(".part")
}

/// Deletes the shared model files `doomed` picks, but none another app's marker names, and none
/// when a marker cannot be read. A file that cannot be deleted stays (on Windows, one a server has
/// open), and the rest go on.
fn remove_unused(layout: &Layout, doomed: impl Fn(&str) -> bool) -> Result<(), String> {
    let entries = match fs::read_dir(layout.models_dir()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| is_model_name(n) && doomed(n)).collect();
    if names.is_empty() {
        return Ok(());
    }
    let Some(used) = used_by_others(layout) else {
        eprintln!("[localmodel] 다른 앱의 사용 표시를 읽지 못해 모델 파일을 지우지 않습니다");
        return Ok(());
    };
    for name in names.iter().filter(|n| !used.contains(*n)) {
        if let Err(e) = fs::remove_file(layout.models_dir().join(name)) {
            eprintln!("[localmodel] 모델 파일 {name} 을 지우지 못했습니다: {e}");
        }
    }
    Ok(())
}

/// Moves `from` to `to`: a rename, else (another volume) a copy under a temporary name, renamed,
/// and `from` deleted.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = to.with_file_name(format!(".{name}.{}", uuid::Uuid::new_v4()));
    let copied = (|| {
        let mut out = new_file(&temp, false)?;
        io::copy(&mut File::open(from)?, &mut out)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp, to)
    })();
    if copied.is_err() {
        let _ = fs::remove_file(&temp);
    }
    copied?;
    fs::remove_file(from)
}

/// Moves a folder `from` to `to`: a rename, else a copy of its tree and `from` deleted.
fn move_dir(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let temp = to.with_file_name(format!(".move-{}", uuid::Uuid::new_v4()));
    let copied = copy_tree(from, &temp).and_then(|()| fs::rename(&temp, to));
    if copied.is_err() {
        let _ = fs::remove_dir_all(&temp);
    }
    copied?;
    fs::remove_dir_all(from)
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    create_private_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if kind.is_symlink() {
            symlink(&fs::read_link(entry.path())?, &dest)?;
        } else {
            #[cfg(unix)]
            let exec = std::os::unix::fs::PermissionsExt::mode(&entry.metadata()?.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let exec = false;
            io::copy(&mut File::open(entry.path())?, &mut new_file(&dest, exec)?)?;
        }
    }
    Ok(())
}

/// At launch, before the state is read: what this app kept in its own folder before the shared
/// one moves there — model files the shared folder lacks (one it has already is dropped), the
/// pinned tag's engine, and a model's `.part` into `downloads/` — and the emptied folders go. A
/// `state.json` is written first when only an install from before it implies the selection. Best
/// effort: a step that fails is logged and the launch goes on.
pub fn migrate(layout: &Layout) {
    let log = |what: &str, e: &dyn std::fmt::Display| eprintln!("[localmodel] {what}: {e}");
    let old_models = layout.old_models_dir();
    if old_models.is_dir() {
        let chosen = super::selection::load(layout);
        if !layout.root().join(super::selection::STATE_FILE).exists() && chosen != super::selection::Chosen::default() {
            if let Err(e) = super::selection::save(layout, &chosen) {
                log("예전 설치의 선택을 저장하지 못했습니다", &e);
            }
        }
        // The marker first, so no other app deletes a file as it arrives.
        if let Err(e) = write_marker(layout, &chosen.shared_files(), &chosen.shared_hub()) {
            log("사용 표시", &e);
        }
        for entry in fs::read_dir(&old_models).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let from = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let moved = if let Some(file) = name.strip_suffix(".part") {
                let to = layout.partial(file);
                create_private_dir(&layout.downloads()).and_then(|()| if to.exists() { fs::remove_file(&from) } else { move_file(&from, &to) })
            } else if name.starts_with('.') {
                fs::remove_file(&from)
            } else {
                let to = layout.models_dir().join(&name);
                let size = entry.metadata().map(|md| md.len()).unwrap_or(0);
                create_private_dir(&layout.models_dir()).and_then(|()| match fs::symlink_metadata(&to) {
                    Ok(md) if md.is_file() && md.len() == size => fs::remove_file(&from),
                    Ok(_) => Err(io::Error::other("공유 폴더에 크기가 다른 같은 이름의 파일이 있습니다")),
                    Err(_) => move_file(&from, &to),
                })
            };
            if let Err(e) = moved {
                log(&format!("예전 모델 파일 {name} 을 옮기지 못했습니다"), &e);
            }
        }
        let _ = fs::remove_dir(&old_models);
    }
    let old_engines = layout.root().join("engine");
    if old_engines.is_dir() {
        let old = old_engines.join(ENGINE.tag);
        let placed = if layout.engine_installed() || !is_file(&old.join(ENGINE.dir).join(ENGINE.binary)) {
            Ok(())
        } else {
            let target = layout.engines().join(ENGINE.tag);
            create_private_dir(&layout.engines())
                .and_then(|()| remove_dir_if_present(&target).map_err(io::Error::other))
                .and_then(|()| move_dir(&old, &target))
        };
        match placed {
            // Engines of other tags were only ever this app's.
            Ok(()) => {
                if let Err(e) = fs::remove_dir_all(&old_engines) {
                    log("예전 엔진 폴더를 지우지 못했습니다", &e);
                }
            }
            Err(e) => log("예전 엔진을 옮기지 못했습니다", &e),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallError {
    /// Cancelled. The `.part` stays for the next try.
    Cancelled,
    Failed(String),
}

impl From<DownloadError> for InstallError {
    fn from(e: DownloadError) -> Self {
        match e {
            DownloadError::Cancelled => InstallError::Cancelled,
            other => InstallError::Failed(other.to_string()),
        }
    }
}

fn failed(e: impl std::fmt::Display) -> InstallError {
    InstallError::Failed(e.to_string())
}

/// Downloads `which` into the shared `engine/<tag>/`; nothing when it is there already. Engines
/// of other tags stay: another Ari app may pin another tag, and the other engine has its own.
pub async fn engine(
    client: &reqwest::Client,
    which: &'static Engine,
    pin: &Pin<'_>,
    layout: &Layout,
    cancel: &AtomicBool,
    progress: &mut download::Report<'_>,
) -> Result<(), InstallError> {
    if layout.engine_installed_of(which) {
        return Ok(());
    }
    create_private_dir(&layout.downloads()).map_err(failed)?;
    create_private_dir(&layout.engines()).map_err(failed)?;
    let archive = layout.downloads().join(format!("{}.{}", which.dir, which.packing.extension()));
    download::fetch(client, pin, &archive, cancel, progress).await?;
    let engines = layout.engines();
    let from = archive.clone();
    let placed = tokio::task::spawn_blocking(move || place(&from, &engines, which)).await.map_err(failed)?;
    let _ = fs::remove_file(&archive);
    placed.map_err(InstallError::Failed)
}

/// Unpacks the archive into `engine/.staging-<uuid>` (one per attempt: another app may be
/// unpacking too) and, when it holds the engine, renames that to `engine/<tag>` — unless another
/// app put the engine there meanwhile, when this copy goes.
fn place(archive: &Path, engines: &Path, which: &Engine) -> Result<(), String> {
    let staging = engines.join(format!(".staging-{}", uuid::Uuid::new_v4()));
    create_private_dir(&staging).map_err(|e| e.to_string())?;
    let target = engines.join(which.tag);
    let there = || is_file(&target.join(which.dir).join(which.binary));
    let unpacked = match which.packing {
        Packing::TarGz => unpack(archive, &staging, which.dir, false, which.max_unpacked),
        Packing::FlatTarGz => unpack(archive, &staging, which.dir, true, which.max_unpacked),
        Packing::Zip => unpack_zip(archive, &staging.join(which.dir), which.max_unpacked),
    };
    // The engine's licence goes beside it when its archive leaves it out (llama.cpp's Windows zip,
    // Ollama's release).
    let unpacked = unpacked.and_then(|()| {
        let license = staging.join(which.dir).join("LICENSE");
        if is_file(&license) {
            return Ok(());
        }
        new_file(&license, false).and_then(|mut f| io::Write::write_all(&mut f, which.license_text.as_bytes())).map_err(|e| e.to_string())
    });
    let result = unpacked.and_then(|()| {
        if !is_file(&staging.join(which.dir).join(which.binary)) {
            return Err(format!("엔진 묶음에 {} 가 없습니다", which.binary));
        }
        if there() {
            return Ok(());
        }
        // A folder of that name without the binary (half removed by hand, say) goes.
        remove_dir_if_present(&target)?;
        match fs::rename(&staging, &target) {
            Err(_) if there() => Ok(()),
            moved => moved.map_err(|e| e.to_string()),
        }
    });
    // Gone already when it was renamed into place.
    let _ = fs::remove_dir_all(&staging);
    result
}

fn remove_dir_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn refused(path: &Path) -> String {
    format!("엔진 묶음에 받아들이지 않는 항목이 있습니다: {}", path.display())
}

/// `path` when it is relative and under `top`. `.` is skipped; anything else (`..`, a root) refuses.
fn inside(path: &Path, top: &str) -> Option<PathBuf> {
    let mut parts = path.components().filter(|c| !matches!(c, Component::CurDir));
    match parts.next() {
        Some(Component::Normal(first)) if first == top => {}
        _ => return None,
    }
    let mut out = PathBuf::from(top);
    for part in parts {
        match part {
            Component::Normal(name) => out.push(name),
            _ => return None,
        }
    }
    Some(out)
}

/// What a link may point at: one name in its own folder (`libllama.1.dylib -> libllama.1.1.0.dylib`).
fn sibling_name(target: &Path) -> bool {
    let mut parts = target.components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
}

/// Unpacks `archive` (.tar.gz) into `into`. Every entry has to be under `top/` — or, `flat`, the
/// archive has no top folder and every entry goes under `top/`.
fn unpack(archive: &Path, into: &Path, top: &str, flat: bool, cap: u64) -> Result<(), String> {
    let err = |e: io::Error| e.to_string();
    let reader = BufReader::with_capacity(1 << 20, File::open(archive).map_err(err)?);
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let mut total = 0u64;
    for entry in tar.entries().map_err(err)? {
        let mut entry = entry.map_err(err)?;
        let kind = entry.header().entry_type();
        // Metadata for the next entry, not a file.
        if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
            continue;
        }
        let path = entry.path().map_err(err)?.into_owned();
        let placed = if flat { Path::new(top).join(&path) } else { path.clone() };
        let dest = into.join(inside(&placed, top).ok_or_else(|| refused(&path))?);
        if kind.is_dir() {
            create_private_dir(&dest).map_err(err)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            create_private_dir(parent).map_err(err)?;
        }
        if kind.is_file() {
            total += entry.size();
            if total > cap {
                return Err("엔진 묶음이 풀면 너무 큽니다".to_string());
            }
            let exec = entry.header().mode().map_err(err)? & 0o111 != 0;
            // `create_new`: no name twice, and no writing through a link put there before.
            let mut out = new_file(&dest, exec).map_err(err)?;
            io::copy(&mut entry, &mut out).map_err(err)?;
        } else if kind.is_symlink() {
            let target = entry.link_name().map_err(err)?.ok_or_else(|| refused(&path))?.into_owned();
            if !sibling_name(&target) {
                return Err(refused(&path));
            }
            symlink(&target, &dest).map_err(err)?;
        } else {
            return Err(refused(&path));
        }
    }
    Ok(())
}

/// `create_new`: no name twice, and no writing through a link put there before. Owner-only on Unix.
fn new_file(dest: &Path, exec: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, if exec { 0o700 } else { 0o600 });
    #[cfg(not(unix))]
    let _ = exec;
    options.open(dest)
}

#[cfg(unix)]
fn symlink(target: &Path, dest: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, dest)
}

/// No engine archive this module takes for Windows has a link.
#[cfg(not(unix))]
fn symlink(_target: &Path, dest: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::InvalidData, refused(dest)))
}

/// Unpacks `archive` (.zip) into the folder `into`, which it makes: its entries are the folder's
/// contents (the zip has no top folder of its own).
#[cfg(windows)]
fn unpack_zip(archive: &Path, into: &Path, cap: u64) -> Result<(), String> {
    let err = |e: io::Error| e.to_string();
    let mut zip = zip::ZipArchive::new(BufReader::with_capacity(1 << 20, File::open(archive).map_err(err)?)).map_err(|e| e.to_string())?;
    create_private_dir(into).map_err(err)?;
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let raw = entry.name().map_err(|e| e.to_string())?.into_owned();
        let shown = Path::new(&raw);
        let dest = into.join(relative(&raw).ok_or_else(|| refused(shown))?);
        if entry.is_symlink() {
            return Err(refused(shown));
        }
        if entry.is_dir() {
            create_private_dir(&dest).map_err(err)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            create_private_dir(parent).map_err(err)?;
        }
        total += entry.size();
        if total > cap {
            return Err("엔진 묶음이 풀면 너무 큽니다".to_string());
        }
        let size = entry.size();
        let mut out = new_file(&dest, false).map_err(err)?;
        // What the entry says it is is checked as it is read: no more than its size comes out.
        let copied = io::copy(&mut io::Read::take(&mut entry, size + 1), &mut out).map_err(err)?;
        if copied != size {
            return Err(refused(shown));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn unpack_zip(_archive: &Path, _into: &Path, _cap: u64) -> Result<(), String> {
    Err("이 운영체제의 엔진 묶음은 zip 이 아닙니다".to_string())
}

/// A zip entry's name as a path under the folder it unpacks into: `/` or `\` separated, each part
/// a plain name — no drive, no root, no `..`, no `:` (an alternate data stream). `.` is skipped.
#[cfg_attr(not(windows), allow(dead_code))]
fn relative(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            p if p.contains(':') || p.ends_with([' ', '.']) => return None,
            p => out.push(p),
        }
    }
    (!out.as_os_str().is_empty() && !name.starts_with(['/', '\\'])).then_some(out)
}

/// Puts a model at the shared `models/<file>`: nothing to fetch when it is there already at its
/// pinned size (another Ari app has it), and this app's partial download of it goes. Else it is
/// downloaded into this app's `downloads/` (resuming a `.part`) and, once checked, moved in. Other
/// model files stay.
pub async fn model(
    client: &reqwest::Client,
    pin: &Pin<'_>,
    layout: &Layout,
    file: &str,
    cancel: &AtomicBool,
    progress: &mut download::Report<'_>,
) -> Result<(), InstallError> {
    let dest = layout.models_dir().join(file);
    let staged = layout.downloads().join(file);
    if has_size(&dest, pin.bytes) {
        let _ = fs::remove_file(layout.partial(file));
        let _ = fs::remove_file(&staged);
        return Ok(());
    }
    create_private_dir(&layout.downloads()).map_err(failed)?;
    // A file checked and renamed from its `.part` by an earlier run that stopped before the move.
    if !has_size(&staged, pin.bytes) {
        download::fetch(client, pin, &staged, cancel, progress).await?;
    }
    create_private_dir(&layout.models_dir()).map_err(failed)?;
    tokio::task::spawn_blocking(move || move_file(&staged, &dest)).await.map_err(failed)?.map_err(failed)
}

/// Removes every shared model file but `files` that no other app uses.
pub fn keep_only(layout: &Layout, files: &[&str]) -> Result<(), String> {
    remove_unused(layout, |name| !files.contains(&name))
}

/// Removes the shared model file `file` unless another app uses it.
pub fn remove_model(layout: &Layout, file: &str) -> Result<(), String> {
    remove_unused(layout, |name| name == file)
}

/// Removes every shared model file no other app uses. The engine stays.
pub fn remove_models(layout: &Layout) -> Result<(), String> {
    remove_unused(layout, |_| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A download server answering `body` to every request, one a connection.
    async fn serve(body: Vec<u8>) -> String {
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
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        base
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// One entry of a hand-built archive. The name and link are written raw, so a shape `tar`'s own
    /// builder refuses (absolute, `..`) can be made.
    #[cfg_attr(windows, allow(dead_code))]
    enum Item<'a> {
        Dir(&'a str),
        File(&'a str, &'a [u8], u32),
        Link(&'a str, &'a str),
        Hard(&'a str, &'a str),
    }

    fn tar_gz(items: &[Item]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for item in items {
            let mut header = tar::Header::new_gnu();
            let (name, data): (&str, &[u8]) = match item {
                Item::Dir(name) => {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_mode(0o755);
                    (name, b"")
                }
                Item::File(name, data, mode) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_mode(*mode);
                    (name, data)
                }
                Item::Link(name, target) | Item::Hard(name, target) => {
                    let kind = if matches!(item, Item::Link(..)) { tar::EntryType::Symlink } else { tar::EntryType::Link };
                    header.set_entry_type(kind);
                    header.set_mode(0o777);
                    header.set_link_name_literal(target).unwrap();
                    (name, b"")
                }
            };
            let raw = &mut header.as_old_mut().name;
            raw.fill(0);
            raw[..name.len()].copy_from_slice(name.as_bytes());
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    const TOP: &str = "llama-b13409";

    #[cfg_attr(windows, allow(dead_code))]
    fn good_tar() -> Vec<u8> {
        tar_gz(&[
            Item::Dir("llama-b13409/"),
            Item::File("llama-b13409/llama-server", b"#!/bin/sh\n", 0o755),
            Item::File("llama-b13409/libllama.1.1.0.dylib", b"lib", 0o644),
            Item::Link("llama-b13409/libllama.1.dylib", "libllama.1.1.0.dylib"),
            Item::File("llama-b13409/LICENSE", b"MIT License", 0o644),
        ])
    }

    fn write(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join("a.tar.gz");
        fs::write(&path, bytes).unwrap();
        path
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// This platform's engine archive.
    #[cfg(not(windows))]
    fn good() -> Vec<u8> {
        good_tar()
    }

    /// An archive with no engine binary in it.
    #[cfg(not(windows))]
    fn without_the_engine() -> Vec<u8> {
        tar_gz(&[Item::File("llama-b13409/LICENSE", b"MIT", 0o644)])
    }

    #[cfg(windows)]
    enum Z<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Link(&'a str),
    }

    /// A zip of these entries, names written as they are: stored and deflated in turn.
    #[cfg(windows)]
    fn zip_of(items: &[Z]) -> Vec<u8> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (i, item) in items.iter().enumerate() {
            match item {
                Z::File(name, bytes) => {
                    zip.start_file(*name, if i % 2 == 0 { stored } else { deflated }).unwrap();
                    zip.write_all(bytes).unwrap();
                }
                Z::Dir(name) => zip.add_directory(*name, stored).unwrap(),
                Z::Link(name) => zip.add_symlink(*name, "llama-server.exe", stored).unwrap(),
            }
        }
        zip.finish().unwrap().into_inner()
    }

    /// This platform's engine archive: no top folder, no licence.
    #[cfg(windows)]
    fn good() -> Vec<u8> {
        zip_of(&[Z::File("llama-server.exe", b"MZ"), Z::Dir("sub/"), Z::File("sub/ggml.dll", &[7u8; 5000]), Z::File("ggml-base.dll", b"lib")])
    }

    #[cfg(windows)]
    fn without_the_engine() -> Vec<u8> {
        zip_of(&[Z::File("ggml.dll", b"lib")])
    }

    #[cfg(windows)]
    #[test]
    fn a_good_zip_unpacks_into_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("into").join(TOP);
        unpack_zip(&write(dir.path(), &good()), &into, 1 << 20).unwrap();
        assert_eq!(fs::read(into.join("llama-server.exe")).unwrap(), b"MZ");
        assert_eq!(fs::read(into.join("sub/ggml.dll")).unwrap(), vec![7u8; 5000]);
        assert_eq!(fs::read(into.join("ggml-base.dll")).unwrap(), b"lib");
    }

    #[cfg(windows)]
    #[test]
    fn every_zip_shape_outside_the_rules_is_refused() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("dot-dot", zip_of(&[Z::File("../x", b"x")])),
            ("dot-dot inside", zip_of(&[Z::File("a/../../x", b"x")])),
            ("backslash dot-dot", zip_of(&[Z::File(r"a\..\..\x", b"x")])),
            ("absolute", zip_of(&[Z::File("/x", b"x")])),
            ("drive", zip_of(&[Z::File("C:/x", b"x")])),
            ("alternate stream", zip_of(&[Z::File("llama-server.exe:evil", b"x")])),
            ("trailing dot", zip_of(&[Z::File("x.", b"x")])),
            ("link", zip_of(&[Z::Link("l.dll")])),
            ("a name twice", zip_of(&[Z::File("a", b"x"), Z::File("./a", b"y")])),
        ];
        for (what, bytes) in cases {
            let dir = tempfile::tempdir().unwrap();
            let into = dir.path().join("into").join(TOP);
            assert!(unpack_zip(&write(dir.path(), &bytes), &into, 1 << 20).is_err(), "{what}");
            assert!(!dir.path().join("x").exists() && !dir.path().join("into/x").exists(), "{what}");
        }
        let big = zip_of(&[Z::File("a", &[0u8; 4096]), Z::File("b", &[0u8; 4096])]);
        let dir = tempfile::tempdir().unwrap();
        let err = unpack_zip(&write(dir.path(), &big), &dir.path().join("into"), 6000).unwrap_err();
        assert!(err.contains("너무 큽니다"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn the_names_a_zip_may_hold() {
        assert_eq!(relative(r"a/b\c.dll"), Some(PathBuf::from("a").join("b").join("c.dll")));
        assert_eq!(relative("./a"), Some(PathBuf::from("a")));
        for bad in ["", ".", "/", "../a", "a/..", r"\a", "C:a", "a:b", "a.", "a "] {
            assert_eq!(relative(bad), None, "{bad:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_good_archive_unpacks_with_its_link_and_owner_only_modes() {
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("into");
        fs::create_dir(&into).unwrap();
        unpack(&write(dir.path(), &good_tar()), &into, TOP, false, 1 << 20).unwrap();
        let home = into.join(TOP);
        assert_eq!(fs::read_link(home.join("libllama.1.dylib")).unwrap(), Path::new("libllama.1.1.0.dylib"));
        assert_eq!(fs::read(home.join("libllama.1.dylib")).unwrap(), b"lib", "the link resolves beside it");
        assert_eq!(mode(&home.join("llama-server")), 0o700);
        assert_eq!(mode(&home.join("LICENSE")), 0o600);
        assert_eq!(mode(&home), 0o700);
    }

    #[test]
    fn every_shape_outside_the_rules_is_refused() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("absolute", tar_gz(&[Item::File("/tmp/llama-b13409/x", b"x", 0o644)])),
            ("dot-dot", tar_gz(&[Item::File("llama-b13409/../x", b"x", 0o644)])),
            ("another top", tar_gz(&[Item::File("other/x", b"x", 0o644)])),
            ("escaping link", tar_gz(&[Item::Link("llama-b13409/x", "../../etc/passwd")])),
            ("absolute link", tar_gz(&[Item::Link("llama-b13409/x", "/etc/passwd")])),
            ("link into a folder", tar_gz(&[Item::Link("llama-b13409/x", "sub/y")])),
            ("link to the parent", tar_gz(&[Item::Link("llama-b13409/x", "..")])),
            ("hard link", tar_gz(&[Item::File("llama-b13409/a", b"x", 0o644), Item::Hard("llama-b13409/b", "llama-b13409/a")])),
            ("a name twice", tar_gz(&[Item::Link("llama-b13409/a", "b"), Item::File("llama-b13409/a", b"x", 0o644)])),
        ];
        for (what, bytes) in cases {
            let dir = tempfile::tempdir().unwrap();
            let into = dir.path().join("into");
            fs::create_dir(&into).unwrap();
            assert!(unpack(&write(dir.path(), &bytes), &into, TOP, false, 1 << 20).is_err(), "{what}");
            assert!(!dir.path().join("x").exists() && !Path::new("/tmp/llama-b13409/x").exists(), "{what}");
        }
    }

    #[test]
    fn more_than_the_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = vec![0u8; 4096];
        let archive = tar_gz(&[Item::File("llama-b13409/a", &big, 0o644), Item::File("llama-b13409/b", &big, 0o644)]);
        let into = dir.path().join("into");
        fs::create_dir(&into).unwrap();
        let err = unpack(&write(dir.path(), &archive), &into, TOP, false, 6000).unwrap_err();
        assert!(err.contains("너무 큽니다"), "{err}");
    }

    /// Ollama's release: no top folder, a sub-folder of libraries, links beside their targets, and
    /// no licence of its own — which `place` writes in.
    #[test]
    #[cfg(unix)]
    fn a_flat_archive_goes_under_its_folder_and_gets_its_licence() {
        use super::super::catalog::MLX_ENGINE;
        let dir = tempfile::tempdir().unwrap();
        let archive = tar_gz(&[
            Item::File("ollama", b"#!/bin/sh\n", 0o755),
            Item::File("libggml.1.1.1.dylib", b"lib", 0o755),
            Item::Link("libggml.dylib", "libggml.1.1.1.dylib"),
            Item::File("MLX_LICENSE", b"MIT", 0o644),
            Item::Dir("mlx_metal_v3/"),
            Item::File("mlx_metal_v3/libmlx.dylib", b"mlx", 0o755),
        ]);
        let engines = dir.path().join("engine");
        fs::create_dir(&engines).unwrap();
        place(&write(dir.path(), &archive), &engines, &MLX_ENGINE).unwrap();
        let home = engines.join(MLX_ENGINE.tag).join(MLX_ENGINE.dir);
        assert_eq!(mode(&home.join("ollama")), 0o700);
        assert_eq!(fs::read(home.join("libggml.dylib")).unwrap(), b"lib");
        assert_eq!(fs::read(home.join("mlx_metal_v3/libmlx.dylib")).unwrap(), b"mlx");
        assert_eq!(fs::read_to_string(home.join("LICENSE")).unwrap(), MLX_ENGINE.license_text);
        assert!(fs::read_dir(&engines).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".staging")));

        for (what, bad) in [
            ("dot-dot", tar_gz(&[Item::File("../x", b"x", 0o644)])),
            ("absolute", tar_gz(&[Item::File("/tmp/x", b"x", 0o644)])),
            ("escaping link", tar_gz(&[Item::Link("x", "../../x")])),
        ] {
            let into = dir.path().join(format!("into-{what}"));
            fs::create_dir(&into).unwrap();
            assert!(unpack(&write(dir.path(), &bad), &into, TOP, true, 1 << 20).is_err(), "{what}");
        }
    }

    async fn install_engine(layout: &Layout, url: &str, archive: &[u8]) -> Result<(), InstallError> {
        let pin = Pin { url, bytes: archive.len() as u64, sha256: Some(&sha(archive)) };
        engine(&download::client().unwrap(), &ENGINE, &pin, layout, &AtomicBool::new(false), &mut |_, _, _| {}).await
    }

    /// No unpacking folder is left in the shared `engine/`.
    fn no_staging(layout: &Layout) -> bool {
        fs::read_dir(layout.engines()).into_iter().flatten().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".staging"))
    }

    #[tokio::test]
    async fn the_engine_is_downloaded_checked_and_moved_in_whole() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let archive = good();
        let base = serve(archive.clone()).await;
        install_engine(&layout, &format!("{base}/e.tar.gz"), &archive).await.unwrap();
        assert!(layout.engine_installed());
        assert!(layout.engine_home().join("LICENSE").is_file());
        assert!(layout.engine_home().starts_with(layout.shared_root()), "in the shared folder");
        assert!(no_staging(&layout));
        assert_eq!(fs::read_dir(layout.downloads()).unwrap().count(), 0, "the archive goes once it is unpacked");
        #[cfg(unix)]
        assert_eq!(mode(layout.root()), 0o700);

        // Installed is reused: nothing is asked of the network.
        install_engine(&layout, "http://127.0.0.1:9/never", &archive).await.unwrap();
    }

    /// Another Ari app may pin another tag: its engine stays.
    #[tokio::test]
    async fn an_engine_of_another_tag_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let old = layout.engines().join("b1");
        fs::create_dir_all(old.join("llama-b1")).unwrap();
        fs::write(old.join("llama-b1/llama-server"), "old").unwrap();
        let archive = good();
        let base = serve(archive.clone()).await;
        install_engine(&layout, &format!("{base}/e.tar.gz"), &archive).await.unwrap();
        let mut left: Vec<_> = fs::read_dir(layout.engines()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, vec![std::ffi::OsString::from("b1"), std::ffi::OsString::from(ENGINE.tag)]);
        assert_eq!(fs::read(old.join("llama-b1/llama-server")).unwrap(), b"old");
    }

    /// Another app put the engine in while this one downloaded: this copy goes, and that one stays.
    #[test]
    fn an_engine_another_app_put_in_meanwhile_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        fs::create_dir_all(layout.engine_home()).unwrap();
        fs::write(layout.engine_bin(), "theirs").unwrap();
        let archive = write(dir.path(), &good());
        place(&archive, &layout.engines(), &ENGINE).unwrap();
        assert_eq!(fs::read(layout.engine_bin()).unwrap(), b"theirs");
        assert!(no_staging(&layout));
    }

    #[tokio::test]
    async fn an_archive_without_the_engine_or_with_a_wrong_hash_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let empty = without_the_engine();
        let base = serve(empty.clone()).await;
        let err = install_engine(&layout, &format!("{base}/e.tar.gz"), &empty).await.unwrap_err();
        assert!(matches!(&err, InstallError::Failed(m) if m.contains("llama-server")), "{err:?}");
        assert!(!layout.engine_installed() && !layout.engines().join(ENGINE.tag).exists());
        assert!(no_staging(&layout));

        let archive = good();
        let base = serve(archive.clone()).await;
        let pin = Pin { url: &format!("{base}/e.tar.gz"), bytes: archive.len() as u64, sha256: Some(&"0".repeat(64)) };
        let err = engine(&download::client().unwrap(), &ENGINE, &pin, &layout, &AtomicBool::new(false), &mut |_, _, _| {}).await.unwrap_err();
        assert!(matches!(&err, InstallError::Failed(m) if m.contains("체크섬")), "{err:?}");
        assert!(!layout.engine_installed());
    }

    #[tokio::test]
    async fn a_new_model_replaces_the_old_one_only_once_it_is_verified() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let client = download::client().unwrap();
        let never = AtomicBool::new(false);
        let (a, b) = (vec![1u8; 1000], vec![2u8; 2000]);
        let (base_a, base_b) = (serve(a.clone()).await, serve(b.clone()).await);
        let pin_a = Pin { url: &format!("{base_a}/a"), bytes: 1000, sha256: Some(&sha(&a)) };
        model(&client, &pin_a, &layout, "a.gguf", &never, &mut |_, _, _| {}).await.unwrap();
        assert_eq!(fs::read(layout.models_dir().join("a.gguf")).unwrap(), a);
        assert_eq!(fs::read_dir(layout.downloads()).unwrap().count(), 0, "moved out of this app's downloads");
        #[cfg(unix)]
        assert_eq!(mode(&layout.models_dir().join("a.gguf")), 0o600);

        // A wrong file leaves the installed one where it is.
        let wrong = Pin { url: &format!("{base_b}/b"), bytes: 2000, sha256: Some(&"0".repeat(64)) };
        assert!(model(&client, &wrong, &layout, "b.gguf", &never, &mut |_, _, _| {}).await.is_err());
        assert!(layout.models_dir().join("a.gguf").exists());
        assert!(!layout.models_dir().join("b.gguf").exists() && !layout.models_dir().join("b.gguf.part").exists());

        let pin_b = Pin { url: &format!("{base_b}/b"), bytes: 2000, sha256: Some(&sha(&b)) };
        model(&client, &pin_b, &layout, "b.gguf", &never, &mut |_, _, _| {}).await.unwrap();
        assert!(layout.models_dir().join("a.gguf").exists(), "until the module swaps");
        keep_only(&layout, &["b.gguf"]).unwrap();
        let left: Vec<_> = fs::read_dir(layout.models_dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("b.gguf")]);

        remove_models(&layout).unwrap();
        assert_eq!(fs::read_dir(layout.models_dir()).unwrap().count(), 0);
    }

    /// A file another Ari app downloaded is used as it is: nothing is fetched, and this app's
    /// partial download of it goes.
    #[tokio::test]
    async fn a_model_in_the_shared_folder_is_not_downloaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        fs::create_dir_all(layout.models_dir()).unwrap();
        fs::write(layout.models_dir().join("a.gguf"), [1u8; 1000]).unwrap();
        fs::create_dir_all(layout.downloads()).unwrap();
        fs::write(layout.partial("a.gguf"), [1u8; 10]).unwrap();
        let pin = Pin { url: "http://127.0.0.1:9/never", bytes: 1000, sha256: Some(&"0".repeat(64)) };
        model(&download::client().unwrap(), &pin, &layout, "a.gguf", &AtomicBool::new(false), &mut |_, _, _| {}).await.unwrap();
        assert_eq!(fs::read(layout.models_dir().join("a.gguf")).unwrap(), vec![1u8; 1000]);
        assert!(!layout.partial("a.gguf").exists());
    }

    fn put(layout: &Layout, names: &[&str]) {
        fs::create_dir_all(layout.models_dir()).unwrap();
        for name in names {
            fs::write(layout.models_dir().join(name), "m").unwrap();
        }
    }

    fn left(layout: &Layout) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(layout.models_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A shared file another app's marker names is not deleted; this app's own marker protects
    /// nothing from itself; an unreadable marker deletes nothing.
    #[test]
    fn a_file_another_app_uses_survives_keep_only_and_remove_models() {
        let dir = tempfile::tempdir().unwrap();
        let ours = Layout::in_dir(dir.path());
        let theirs = Layout::new(ours.shared_root().to_path_buf(), dir.path().join("deck"), "com.example.deck");
        write_marker(&theirs, &["theirs.gguf"], &[]).unwrap();
        write_marker(&ours, &["mine.gguf", "old.gguf"], &[]).unwrap();
        put(&ours, &["mine.gguf", "old.gguf", "theirs.gguf", "orphan.gguf", "also.gguf"]);

        keep_only(&ours, &["mine.gguf", "also.gguf"]).unwrap();
        assert_eq!(left(&ours), ["also.gguf", "mine.gguf", "theirs.gguf"]);
        remove_model(&ours, "also.gguf").unwrap();
        remove_model(&ours, "theirs.gguf").unwrap();
        assert_eq!(left(&ours), ["mine.gguf", "theirs.gguf"], "one file, unless another app uses it");
        remove_models(&ours).unwrap();
        assert_eq!(left(&ours), ["theirs.gguf"]);
        remove_models(&theirs).unwrap();
        assert_eq!(left(&ours), Vec::<String>::new(), "no other app uses it");

        put(&ours, &["mine.gguf"]);
        fs::write(ours.users_dir().join("broken.json"), "{ not json").unwrap();
        remove_models(&ours).unwrap();
        assert_eq!(left(&ours), ["mine.gguf"], "an unreadable marker deletes nothing");
    }

    #[test]
    fn an_app_identifier_is_a_plain_file_name() {
        assert_eq!(marker_name("org.example.app-1"), "org.example.app-1");
        assert_eq!(marker_name("../a/b:c"), "_a_b_c");
        assert_eq!(marker_name(".."), "app");
        assert_eq!(marker_name(&"a".repeat(300)).len(), 128);
    }

    /// What this app kept in its own folder before the shared one moves there; a file the shared
    /// folder has already is dropped; the emptied folders go.
    #[test]
    fn migration_moves_an_old_model_and_the_engine_into_the_shared_folder() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let old_models = layout.root().join("models");
        fs::create_dir_all(&old_models).unwrap();
        fs::write(old_models.join("a.gguf"), "aaa").unwrap();
        fs::write(old_models.join("b.gguf"), "bbb").unwrap();
        fs::write(old_models.join("c.gguf.part"), "cc").unwrap();
        put(&layout, &["b.gguf"]);
        fs::write(layout.models_dir().join("b.gguf"), "BBB").unwrap();
        let old_engine = layout.root().join("engine").join(ENGINE.tag).join(ENGINE.dir);
        fs::create_dir_all(&old_engine).unwrap();
        fs::write(old_engine.join(ENGINE.binary), "engine").unwrap();
        fs::create_dir_all(layout.root().join("engine").join("b1")).unwrap();

        migrate(&layout);
        assert_eq!(left(&layout), ["a.gguf", "b.gguf"]);
        assert_eq!(fs::read(layout.models_dir().join("a.gguf")).unwrap(), b"aaa");
        assert_eq!(fs::read(layout.models_dir().join("b.gguf")).unwrap(), b"BBB", "the shared one stays");
        assert_eq!(fs::read(layout.partial("c.gguf")).unwrap(), b"cc", "a partial download is this app's");
        assert!(!old_models.exists() && !layout.root().join("engine").exists());
        assert_eq!(fs::read(layout.engine_bin()).unwrap(), b"engine");
        assert!(!layout.root().join("state.json").exists(), "no catalog file: nothing implied");

        migrate(&layout);
        assert_eq!(left(&layout), ["a.gguf", "b.gguf"], "a second launch changes nothing");
    }

    #[test]
    fn only_a_catalog_file_at_its_pinned_size_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        let old = layout.root().join("models");
        fs::create_dir_all(&old).unwrap();
        let e2b = &MODELS[0];
        let file = File::create(old.join(e2b.file)).unwrap();
        file.set_len(e2b.bytes - 1).unwrap();
        assert!(layout.installed_model().is_none());
        file.set_len(e2b.bytes).unwrap();
        assert_eq!(layout.installed_model().map(|m| m.id), Some(e2b.id));
    }

    /// By hand, with the network: `cargo test --features localmodel --lib
    /// localmodel::install::tests::the_real_engine_installs -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn the_real_engine_installs() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::in_dir(dir.path());
        engine(&download::client().unwrap(), &ENGINE, &ENGINE.pin(), &layout, &AtomicBool::new(false), &mut |_, _, _| {})
            .await
            .unwrap();
        let home = layout.engine_home();
        assert!(layout.engine_installed(), "{}", home.display());
        assert!(home.join("LICENSE").is_file(), "the licence stays beside the binaries");
        let links = fs::read_dir(&home).unwrap().filter(|e| e.as_ref().unwrap().file_type().unwrap().is_symlink()).count();
        println!("{} entries, {links} links", fs::read_dir(&home).unwrap().count());
        let out = std::process::Command::new(layout.engine_bin())
            .arg("--version")
            .current_dir(&home)
            .env_clear()
            .envs(["PATH", "SystemRoot"].iter().filter_map(|k| Some((k, std::env::var_os(k)?))))
            .output()
            .unwrap();
        println!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success());
    }
}
