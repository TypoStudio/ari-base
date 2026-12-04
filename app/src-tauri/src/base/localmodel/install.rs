//! Putting the engine and a model on this computer, under the app data folder in a folder only
//! this user can open:
//!
//! ```text
//! localmodel/                     0700
//!   downloads/<archive>.tar.gz    the engine archive while it downloads (`.zip` on Windows); gone once unpacked
//!   engine/<tag>/<top folder>/    the unpacked engine, LICENSE and all; moved in whole once unpacked
//!   models/<file>                 the one downloaded model: a catalog file, or `hub-<16 hex>.gguf`
//!   state.json                    which model is selected (`selection`)
//!   server.pid                    the running server's pid (`server::cleanup_orphan`)
//!   run/                          the server's own folder: its socket while it runs, its TMPDIR —
//!                                 the one place it may write (`server::SANDBOX_PROFILE`)
//! ```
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

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::download::{self, DownloadError, Pin};
use crate::storage::create_private_dir;

use super::catalog::{Model, Packing, ENGINE, MODELS};

/// The most the engine may unpack to. The real archive is far smaller.
const MAX_UNPACKED_BYTES: u64 = 512 << 20;
/// llama.cpp's licence at the pinned tag. Its Windows zip leaves it out; the module puts it beside
/// the binaries, as the macOS archive has it.
const ENGINE_LICENSE: &str = include_str!("llama-cpp-LICENSE");

/// The module's folder.
#[derive(Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: PathBuf) -> Self {
        Layout { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn engines(&self) -> PathBuf {
        self.root.join("engine")
    }

    /// Where the engine runs: `llama-server` with its libraries and LICENSE beside it.
    pub fn engine_home(&self) -> PathBuf {
        self.engines().join(ENGINE.tag).join(ENGINE.dir)
    }

    pub fn engine_bin(&self) -> PathBuf {
        self.engine_home().join(ENGINE.binary)
    }

    /// The one model file the module downloaded (a catalog or hub one) goes here.
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn model_file(&self, model: &Model) -> PathBuf {
        self.models_dir().join(model.file)
    }

    fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }

    /// The running server's own folder: its socket and temporary files, and the only place under
    /// the module's folder it may write.
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn pidfile(&self) -> PathBuf {
        self.root.join("server.pid")
    }

    pub fn engine_installed(&self) -> bool {
        is_file(&self.engine_bin())
    }

    /// The installed model: a catalog file of the catalog's size.
    pub fn installed_model(&self) -> Option<&'static Model> {
        MODELS.iter().find(|m| fs::symlink_metadata(self.model_file(m)).is_ok_and(|md| md.is_file() && md.len() == m.bytes))
    }
}

/// A regular file, not a link.
fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_file())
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

/// Downloads the engine into `engine/<tag>/`; nothing when it is there already. Engines of other
/// tags go once this one is in.
pub async fn engine(
    client: &reqwest::Client,
    pin: &Pin<'_>,
    layout: &Layout,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), InstallError> {
    if layout.engine_installed() {
        return Ok(());
    }
    create_private_dir(&layout.downloads()).map_err(failed)?;
    create_private_dir(&layout.engines()).map_err(failed)?;
    let archive = layout.downloads().join(format!("{}.{}", ENGINE.dir, ENGINE.packing.extension()));
    download::fetch(client, pin, &archive, cancel, progress).await?;
    let engines = layout.engines();
    let from = archive.clone();
    let placed = tokio::task::spawn_blocking(move || place(&from, &engines)).await.map_err(failed)?;
    let _ = fs::remove_file(&archive);
    placed.map_err(InstallError::Failed)
}

/// Unpacks the archive into `engine/.staging` and, when it holds the engine, renames that to
/// `engine/<tag>`.
fn place(archive: &Path, engines: &Path) -> Result<(), String> {
    let staging = engines.join(".staging");
    remove_dir_if_present(&staging)?;
    create_private_dir(&staging).map_err(|e| e.to_string())?;
    let unpacked = match ENGINE.packing {
        Packing::TarGz => unpack(archive, &staging, ENGINE.dir, MAX_UNPACKED_BYTES),
        Packing::Zip => unpack_zip(archive, &staging.join(ENGINE.dir), MAX_UNPACKED_BYTES).and_then(|()| {
            let license = staging.join(ENGINE.dir).join("LICENSE");
            if is_file(&license) {
                return Ok(());
            }
            new_file(&license, false).and_then(|mut f| io::Write::write_all(&mut f, ENGINE_LICENSE.as_bytes())).map_err(|e| e.to_string())
        }),
    };
    let result = unpacked.and_then(|()| {
        if !is_file(&staging.join(ENGINE.dir).join(ENGINE.binary)) {
            return Err(format!("엔진 묶음에 {} 가 없습니다", ENGINE.binary));
        }
        // A folder of that name without the binary (half removed by hand, say) goes.
        let target = engines.join(ENGINE.tag);
        remove_dir_if_present(&target)?;
        fs::rename(&staging, &target).map_err(|e| e.to_string())
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
        return result;
    }
    for entry in fs::read_dir(engines).map_err(|e| e.to_string())?.flatten() {
        if entry.file_name() != ENGINE.tag {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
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

/// Unpacks `archive` (.tar.gz) into `into`. Every entry has to be under `top/`.
fn unpack(archive: &Path, into: &Path, top: &str, cap: u64) -> Result<(), String> {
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
        let dest = into.join(inside(&path, top).ok_or_else(|| refused(&path))?);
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

/// Downloads a model to `models/<file>`, unless it is there already at its pinned size. Other
/// model files stay until [`keep_only`].
pub async fn model(
    client: &reqwest::Client,
    pin: &Pin<'_>,
    layout: &Layout,
    file: &str,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), InstallError> {
    let models = layout.models_dir();
    create_private_dir(&models).map_err(failed)?;
    let dest = models.join(file);
    if !fs::symlink_metadata(&dest).is_ok_and(|md| md.is_file() && md.len() == pin.bytes) {
        download::fetch(client, pin, &dest, cancel, progress).await?;
    }
    Ok(())
}

/// Removes every model file but `file`, other models' `.part`s included: one model is installed.
pub fn keep_only(layout: &Layout, file: &str) -> Result<(), String> {
    for entry in fs::read_dir(layout.models_dir()).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name() != file {
            fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Removes every model file. The engine stays.
pub fn remove_models(layout: &Layout) -> Result<(), String> {
    remove_dir_if_present(&layout.models_dir())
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

    const TOP: &str = "llama-b12844";

    #[cfg_attr(windows, allow(dead_code))]
    fn good_tar() -> Vec<u8> {
        tar_gz(&[
            Item::Dir("llama-b12844/"),
            Item::File("llama-b12844/llama-server", b"#!/bin/sh\n", 0o755),
            Item::File("llama-b12844/libllama.1.1.0.dylib", b"lib", 0o644),
            Item::Link("llama-b12844/libllama.1.dylib", "libllama.1.1.0.dylib"),
            Item::File("llama-b12844/LICENSE", b"MIT License", 0o644),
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
        tar_gz(&[Item::File("llama-b12844/LICENSE", b"MIT", 0o644)])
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
        unpack(&write(dir.path(), &good_tar()), &into, TOP, 1 << 20).unwrap();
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
            ("absolute", tar_gz(&[Item::File("/tmp/llama-b12844/x", b"x", 0o644)])),
            ("dot-dot", tar_gz(&[Item::File("llama-b12844/../x", b"x", 0o644)])),
            ("another top", tar_gz(&[Item::File("other/x", b"x", 0o644)])),
            ("escaping link", tar_gz(&[Item::Link("llama-b12844/x", "../../etc/passwd")])),
            ("absolute link", tar_gz(&[Item::Link("llama-b12844/x", "/etc/passwd")])),
            ("link into a folder", tar_gz(&[Item::Link("llama-b12844/x", "sub/y")])),
            ("link to the parent", tar_gz(&[Item::Link("llama-b12844/x", "..")])),
            ("hard link", tar_gz(&[Item::File("llama-b12844/a", b"x", 0o644), Item::Hard("llama-b12844/b", "llama-b12844/a")])),
            ("a name twice", tar_gz(&[Item::Link("llama-b12844/a", "b"), Item::File("llama-b12844/a", b"x", 0o644)])),
        ];
        for (what, bytes) in cases {
            let dir = tempfile::tempdir().unwrap();
            let into = dir.path().join("into");
            fs::create_dir(&into).unwrap();
            assert!(unpack(&write(dir.path(), &bytes), &into, TOP, 1 << 20).is_err(), "{what}");
            assert!(!dir.path().join("x").exists() && !Path::new("/tmp/llama-b12844/x").exists(), "{what}");
        }
    }

    #[test]
    fn more_than_the_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = vec![0u8; 4096];
        let archive = tar_gz(&[Item::File("llama-b12844/a", &big, 0o644), Item::File("llama-b12844/b", &big, 0o644)]);
        let into = dir.path().join("into");
        fs::create_dir(&into).unwrap();
        let err = unpack(&write(dir.path(), &archive), &into, TOP, 6000).unwrap_err();
        assert!(err.contains("너무 큽니다"), "{err}");
    }

    async fn install_engine(layout: &Layout, url: &str, archive: &[u8]) -> Result<(), InstallError> {
        let pin = Pin { url, bytes: archive.len() as u64, sha256: Some(&sha(archive)) };
        engine(&download::client().unwrap(), &pin, layout, &AtomicBool::new(false), &mut |_, _| {}).await
    }

    #[tokio::test]
    async fn the_engine_is_downloaded_checked_and_moved_in_whole() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().join("localmodel"));
        let archive = good();
        let base = serve(archive.clone()).await;
        install_engine(&layout, &format!("{base}/e.tar.gz"), &archive).await.unwrap();
        assert!(layout.engine_installed());
        assert!(layout.engine_home().join("LICENSE").is_file());
        assert!(!layout.engines().join(".staging").exists());
        assert_eq!(fs::read_dir(layout.downloads()).unwrap().count(), 0, "the archive goes once it is unpacked");
        #[cfg(unix)]
        assert_eq!(mode(layout.root()), 0o700);

        // Installed is reused: nothing is asked of the network.
        install_engine(&layout, "http://127.0.0.1:9/never", &archive).await.unwrap();
    }

    #[tokio::test]
    async fn an_engine_of_another_tag_goes_once_this_one_is_in() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().join("localmodel"));
        let old = layout.engines().join("b1");
        fs::create_dir_all(old.join("llama-b1")).unwrap();
        fs::write(old.join("llama-b1/llama-server"), "old").unwrap();
        let archive = good();
        let base = serve(archive.clone()).await;
        install_engine(&layout, &format!("{base}/e.tar.gz"), &archive).await.unwrap();
        let left: Vec<_> = fs::read_dir(layout.engines()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from(ENGINE.tag)]);
    }

    #[tokio::test]
    async fn an_archive_without_the_engine_or_with_a_wrong_hash_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().join("localmodel"));
        let empty = without_the_engine();
        let base = serve(empty.clone()).await;
        let err = install_engine(&layout, &format!("{base}/e.tar.gz"), &empty).await.unwrap_err();
        assert!(matches!(&err, InstallError::Failed(m) if m.contains("llama-server")), "{err:?}");
        assert!(!layout.engine_installed() && !layout.engines().join(ENGINE.tag).exists());
        assert!(!layout.engines().join(".staging").exists());

        let archive = good();
        let base = serve(archive.clone()).await;
        let pin = Pin { url: &format!("{base}/e.tar.gz"), bytes: archive.len() as u64, sha256: Some(&"0".repeat(64)) };
        let err = engine(&download::client().unwrap(), &pin, &layout, &AtomicBool::new(false), &mut |_, _| {}).await.unwrap_err();
        assert!(matches!(&err, InstallError::Failed(m) if m.contains("체크섬")), "{err:?}");
        assert!(!layout.engine_installed());
    }

    #[tokio::test]
    async fn a_new_model_replaces_the_old_one_only_once_it_is_verified() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().join("localmodel"));
        let client = download::client().unwrap();
        let never = AtomicBool::new(false);
        let (a, b) = (vec![1u8; 1000], vec![2u8; 2000]);
        let (base_a, base_b) = (serve(a.clone()).await, serve(b.clone()).await);
        let pin_a = Pin { url: &format!("{base_a}/a"), bytes: 1000, sha256: Some(&sha(&a)) };
        model(&client, &pin_a, &layout, "a.gguf", &never, &mut |_, _| {}).await.unwrap();
        assert_eq!(fs::read(layout.models_dir().join("a.gguf")).unwrap(), a);
        #[cfg(unix)]
        assert_eq!(mode(&layout.models_dir().join("a.gguf")), 0o600);

        // A wrong file leaves the installed one where it is.
        let wrong = Pin { url: &format!("{base_b}/b"), bytes: 2000, sha256: Some(&"0".repeat(64)) };
        assert!(model(&client, &wrong, &layout, "b.gguf", &never, &mut |_, _| {}).await.is_err());
        assert!(layout.models_dir().join("a.gguf").exists());

        let pin_b = Pin { url: &format!("{base_b}/b"), bytes: 2000, sha256: Some(&sha(&b)) };
        model(&client, &pin_b, &layout, "b.gguf", &never, &mut |_, _| {}).await.unwrap();
        assert!(layout.models_dir().join("a.gguf").exists(), "until the module swaps");
        keep_only(&layout, "b.gguf").unwrap();
        let left: Vec<_> = fs::read_dir(layout.models_dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("b.gguf")]);

        remove_models(&layout).unwrap();
        assert!(!layout.models_dir().exists());
    }

    #[test]
    fn only_a_catalog_file_at_its_pinned_size_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().to_path_buf());
        fs::create_dir(layout.models_dir()).unwrap();
        let e2b = &MODELS[0];
        let file = File::create(layout.model_file(e2b)).unwrap();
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
        let layout = Layout::new(dir.path().join("localmodel"));
        engine(&download::client().unwrap(), &ENGINE.pin(), &layout, &AtomicBool::new(false), &mut |_, _| {})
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
