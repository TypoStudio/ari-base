//! GGUF files other programs already keep on this computer — Ollama, LM Studio, the Hugging Face
//! cache, llama.cpp's cache — or one the user picks, offered to run where they are. Nothing here
//! copies, changes or deletes them; only their headers are read (`gguf`).
//!
//! Scanning happens on a click only (`localmodel_found { rescan: true }`), in a blocking task; the
//! list is kept for the session and headers by what each file was ([`Stamp`]). Only each program's
//! model folders are looked in — the defaults of [`SOURCES`] and any the person moved them to
//! ([`places`]: the program's own setting, or an environment variable such as `OLLAMA_MODELS` or
//! `HF_HOME`, as this app, launchd or the login shell has it) — at fixed depths, at most [`MAX_EXAMINED`] files examined
//! and [`MAX_LISTED`] listed, directory links not followed. A file link is followed only to a
//! regular file inside that store's own folder; the module's folders are skipped; one file found
//! twice (a hard link, two stores) is listed once, by the store first in the table. What another
//! program wrote is untrusted: an Ollama manifest is read to at most [`MAX_MANIFEST`], and a blob
//! is named only from a digest of the one shape `sha256:<64 hex>`.
//!
//! An Ollama model kept for its MLX runner (safetensors, one tensor a blob) is listed too, and on a
//! Mac with Apple Silicon it runs on the MLX engine (`catalog::MLX_ENGINE`), which reads the store
//! where it is: its path is the manifest's, and with it go the store and the name Ollama knows it by.
//!
//! A page gets ids (`f_<16 hex>`, new at each scan), labels, sizes and reasons — never a path.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::catalog::{self, EngineKind};
use super::gguf::{self, Header};
use super::machine;
use super::selection::{HubPin, OllamaRef, Stamp};

const MAX_EXAMINED: usize = 500;
const MAX_LISTED: usize = 200;
/// Directory entries looked at in one scan, whatever they are.
const MAX_ENTRIES_SEEN: usize = 20_000;
const MAX_MANIFEST: u64 = 4 << 20;
/// More than any model's `config.json` is read to.
const MAX_MODEL_CONFIG: u64 = 1 << 20;
/// What the found list says an MLX model's quantisation is: the engine, not a GGUF type.
const MLX_QUANT: &str = "MLX";
const MAX_LABEL: usize = 120;

const OLLAMA_LAYER: &str = "application/vnd.ollama.image.";
const OLLAMA_LIST: &str = "application/vnd.ollama.manifest.list.v2+json";


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Ollama,
    Lmstudio,
    Huggingface,
    Llamacpp,
    Picked,
    /// Another Ari app's download, in the module's shared folder.
    Ari,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Ollama => "ollama",
            Source::Lmstudio => "lmstudio",
            Source::Huggingface => "huggingface",
            Source::Llamacpp => "llamacpp",
            Source::Picked => "picked",
            Source::Ari => "ari",
        }
    }
}

/// Why a file is listed but cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NotGguf,
    /// An Ollama model kept as one tensor per layer (safetensors), or a list whose GGUF was never pulled.
    OllamaTensors,
    Projector,
    Adapter,
    Embedding,
    Split,
    /// No `tokenizer.chat_template`: the server is run with `--jinja` and could not chat with it.
    NoTemplate,
    /// Its own context is under `machine::MIN_CONTEXT`: the app's instructions and tools do not fit.
    SmallContext,
    TooLarge,
}

impl Reason {
    /// The error code a refused pick answers with.
    pub fn code(self) -> &'static str {
        match self {
            Reason::NotGguf => "NOT_GGUF",
            Reason::OllamaTensors => "OLLAMA_TENSORS",
            Reason::Projector => "PROJECTOR",
            Reason::Adapter => "ADAPTER",
            Reason::Embedding => "EMBEDDING",
            Reason::Split => "SPLIT",
            Reason::NoTemplate => "NO_TEMPLATE",
            Reason::SmallContext => "SMALL_CONTEXT",
            Reason::TooLarge => "TOO_LARGE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Walk {
    Ollama,
    /// `*.gguf` exactly this many levels below the folder.
    Files(usize),
    /// `models--<org>--<repo>/snapshots/<commit>/` and one folder below it.
    HfCache,
}

struct Store {
    source: Source,
    /// Under the home folder.
    root: &'static str,
    walk: Walk,
}

/// Where each program keeps its models by default, in the order a file found twice is credited.
const SOURCES: &[Store] = &[
    Store { source: Source::Ollama, root: ".ollama/models", walk: Walk::Ollama },
    Store { source: Source::Lmstudio, root: ".lmstudio/models", walk: Walk::Files(3) },
    Store { source: Source::Lmstudio, root: ".cache/lm-studio/models", walk: Walk::Files(3) },
    Store { source: Source::Huggingface, root: ".cache/huggingface/hub", walk: Walk::HfCache },
    Store { source: Source::Llamacpp, root: "Library/Caches/llama.cpp", walk: Walk::Files(1) },
];

/// Variables that move a program's models, read by [`env`].
pub const ENV_NAMES: &[&str] = &["OLLAMA_MODELS", "HF_HUB_CACHE", "HUGGINGFACE_HUB_CACHE", "HF_HOME", "XDG_CACHE_HOME", "LLAMA_CACHE"];
/// The most a program's own settings file is read to.
const MAX_SETTINGS: u64 = 1 << 20;

/// Values of [`ENV_NAMES`], each as every place that has one gives it.
pub type Env = HashMap<String, Vec<String>>;

/// [`ENV_NAMES`] as this app's environment, launchd's (macOS: what `launchctl setenv` gave the
/// Ollama app) and the login shell's have them. Blocking: it can start a shell.
pub fn env() -> Env {
    let mut env = Env::new();
    let mut add = |name: &str, value: String| {
        let values = env.entry(name.to_string()).or_default();
        if !value.trim().is_empty() && !values.contains(&value) {
            values.push(value);
        }
    };
    for name in ENV_NAMES {
        if let Ok(value) = std::env::var(name) {
            add(name, value);
        }
        #[cfg(target_os = "macos")]
        if let Ok(out) = std::process::Command::new("/bin/launchctl").args(["getenv", name]).output() {
            add(name, String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string());
        }
    }
    for (name, value) in crate::runtime::shellenv::login_vars(ENV_NAMES) {
        add(&name, value);
    }
    env
}

/// A folder one program keeps its models in, and how it is laid out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    source: Source,
    root: PathBuf,
    walk: Walk,
}

/// `~/…` as the home folder; an absolute path as it is; anything else, nothing.
fn absolute(home: &Path, text: &str) -> Option<PathBuf> {
    let text = text.trim();
    let path = match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if text == "~" => home.to_path_buf(),
        None => PathBuf::from(text),
    };
    path.is_absolute().then_some(path)
}

/// A small text file another program wrote, read to at most [`MAX_SETTINGS`].
fn small_text(path: &Path) -> Option<String> {
    let (file, _) = gguf::open_regular(path).ok()?;
    String::from_utf8(read_bounded(&file, MAX_SETTINGS)?).ok()
}

/// The models folder the Ollama app was told to use (its settings, `Model location`), if any.
fn ollama_app_models(home: &Path) -> Option<String> {
    #[cfg(target_os = "macos")]
    let db = home.join("Library/Application Support/Ollama/db.sqlite");
    #[cfg(target_os = "windows")]
    let db = home.join("AppData/Local/Ollama/db.sqlite");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let db = home.join(".ollama/db.sqlite");
    if !db.is_file() {
        return None;
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(&db, flags).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
    conn.query_row("SELECT models FROM settings WHERE id = 1", [], |row| row.get::<_, String>(0)).ok()
}

/// LM Studio's own folders: `~/.lmstudio-home-pointer` (the folder it was moved to), then the two
/// defaults. Each may name, in its `settings.json`, a models folder of its own (`downloadsFolder`).
fn lmstudio_models(home: &Path) -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    if let Some(pointer) = small_text(&home.join(".lmstudio-home-pointer")).and_then(|t| absolute(home, t.lines().next().unwrap_or(""))) {
        homes.push(pointer);
    }
    homes.push(home.join(".lmstudio"));
    homes.push(home.join(".cache/lm-studio"));
    let mut out = Vec::new();
    for dir in homes {
        out.push(dir.join("models"));
        let moved = small_text(&dir.join("settings.json"))
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("downloadsFolder").and_then(|d| d.as_str()).and_then(|d| absolute(home, d)));
        out.extend(moved);
    }
    out
}

/// Every folder to look in, canonical and each once (by the first program that names it): the
/// defaults first, then where the person moved them.
pub fn places(home: &Path, env: &Env) -> Vec<Place> {
    let values = |name: &str| env.get(name).cloned().unwrap_or_default();
    let mut wanted: Vec<(Source, PathBuf, Walk)> = SOURCES.iter().map(|s| (s.source, home.join(s.root), s.walk)).collect();
    // Ollama: `OLLAMA_MODELS`, then the app's own setting.
    for v in values("OLLAMA_MODELS").into_iter().chain(ollama_app_models(home)) {
        wanted.extend(absolute(home, &v).map(|p| (Source::Ollama, p, Walk::Ollama)));
    }
    for p in lmstudio_models(home) {
        wanted.push((Source::Lmstudio, p, Walk::Files(3)));
    }
    // The Hugging Face cache: `HF_HUB_CACHE` (and its old name), else `HF_HOME/hub`, else
    // `XDG_CACHE_HOME/huggingface/hub`.
    let hub = values("HF_HUB_CACHE")
        .into_iter()
        .chain(values("HUGGINGFACE_HUB_CACHE"))
        .filter_map(|v| absolute(home, &v))
        .chain(values("HF_HOME").into_iter().filter_map(|v| absolute(home, &v)).map(|p| p.join("hub")))
        .chain(values("XDG_CACHE_HOME").into_iter().filter_map(|v| absolute(home, &v)).map(|p| p.join("huggingface/hub")));
    wanted.extend(hub.map(|p| (Source::Huggingface, p, Walk::HfCache)));
    for v in values("LLAMA_CACHE") {
        wanted.extend(absolute(home, &v).map(|p| (Source::Llamacpp, p, Walk::Files(1))));
    }
    let mut seen = HashSet::new();
    wanted
        .into_iter()
        .filter_map(|(source, root, walk)| {
            let root = root.canonicalize().ok().filter(|r| r.is_dir())?;
            seen.insert((root.clone(), walk)).then_some(Place { source, root, walk })
        })
        .collect()
}

/// One file found, with what a page is never sent: its path.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: String,
    pub label: String,
    pub source: Source,
    /// Canonical.
    pub path: PathBuf,
    pub stamp: Stamp,
    pub bytes: u64,
    pub reason: Option<Reason>,
    pub ctx: Option<u32>,
    pub quant: Option<&'static str>,
    /// An Ollama MLX model: its store and its name there. It runs on the MLX engine.
    pub ollama: Option<OllamaRef>,
    /// Another Ari app's Hugging Face download: added as the same shared file, not run in place.
    pub shared: Option<Shared>,
}

/// A Hugging Face file another Ari app downloaded into the shared `models/`.
#[derive(Debug, Clone)]
pub struct Shared {
    pub file: String,
    pub hub: HubPin,
}

impl Found {
    pub fn engine(&self) -> EngineKind {
        if self.ollama.is_some() { EngineKind::Mlx } else { EngineKind::Llama }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundEntry {
    pub id: String,
    pub label: String,
    pub source: Source,
    pub bytes: u64,
    pub usable: bool,
    pub reason: Option<Reason>,
    pub ctx: Option<u32>,
    pub quant: Option<&'static str>,
    pub engine: EngineKind,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundList {
    pub scanned: bool,
    pub entries: Vec<FoundEntry>,
}

/// Headers read this session, by the file's device and what it was.
pub type Headers = HashMap<(u64, Stamp), Option<Header>>;

/// What the session knows: the last scan, the files picked, the headers read.
#[derive(Default)]
pub struct Cache {
    pub scanned: bool,
    pub entries: Vec<Found>,
    pub picked: Vec<Found>,
    pub headers: Headers,
}

impl Cache {
    pub fn list(&self) -> FoundList {
        let entries = self
            .picked
            .iter()
            .chain(&self.entries)
            .map(|f| FoundEntry {
                id: f.id.clone(),
                label: f.label.clone(),
                source: f.source,
                bytes: f.bytes,
                usable: f.reason.is_none(),
                reason: f.reason,
                ctx: f.ctx,
                quant: f.quant,
                engine: f.engine(),
            })
            .collect();
        FoundList { scanned: self.scanned, entries }
    }

    pub fn get(&self, id: &str) -> Option<&Found> {
        self.picked.iter().chain(&self.entries).find(|f| f.id == id)
    }
}

/// Text another program wrote, as a person may be shown it: invisible characters written out, cut short.
fn label(text: &str) -> String {
    crate::runtime::confirm_window::visible(text).chars().take(MAX_LABEL).collect()
}

fn new_id() -> String {
    format!("f_{}", super::server::random_hex(8))
}

/// `-00001-of-00003`, the name llama.cpp gives the parts of a split file.
pub fn split_name(name: &str) -> bool {
    let digits = |w: &[u8]| w.iter().all(u8::is_ascii_digit);
    name.as_bytes().windows(15).any(|w| w[0] == b'-' && digits(&w[1..6]) && &w[6..10] == b"-of-" && digits(&w[10..15]))
}

fn is_gguf_name(name: &str) -> bool {
    name.len() > 5 && name.as_bytes()[name.len() - 5..].eq_ignore_ascii_case(b".gguf")
}

/// Why a GGUF of this header, name and size cannot run here; or the context it runs at.
fn classify(header: Option<&Header>, name: &str, bytes: u64, ram: u64) -> Result<u32, Reason> {
    let header = header.ok_or(Reason::NotGguf)?;
    let lower = |s: &Option<String>| s.as_deref().unwrap_or("").to_ascii_lowercase();
    let (kind, arch, title, name) = (lower(&header.kind), lower(&header.architecture), lower(&header.name), name.to_ascii_lowercase());
    if header.split_count.is_some_and(|n| n > 1) || split_name(&name) {
        return Err(Reason::Split);
    }
    if matches!(kind.as_str(), "mmproj" | "projector") || arch == "clip" {
        return Err(Reason::Projector);
    }
    if kind == "adapter" {
        return Err(Reason::Adapter);
    }
    // `clip` is a projector, above; any other architecture that is not chat is said as this one.
    if gguf::NOT_CHAT_ARCHS.contains(&arch.as_str()) || [&name, &title].iter().any(|s| s.contains("embed") || s.contains("rerank")) {
        return Err(Reason::Embedding);
    }
    if !header.chat_template {
        return Err(Reason::NoTemplate);
    }
    if header.context_length.is_some_and(|c| c < machine::MIN_CONTEXT) {
        return Err(Reason::SmallContext);
    }
    machine::fit_ctx(bytes, ram, header.context_length).ok_or(Reason::TooLarge)
}

/// Paths `depths` levels below `root` whose names `file_ok` takes, not following directory links;
/// `dir_ok(level, name)` says which folders at each level are gone into.
fn walk(
    root: &Path,
    depths: std::ops::RangeInclusive<usize>,
    dir_ok: &dyn Fn(usize, &str) -> bool,
    file_ok: &dyn Fn(&str) -> bool,
    seen: &mut usize,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut queue = vec![(root.to_path_buf(), 1usize)];
    while let Some((dir, level)) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<_> = entries.flatten().take(MAX_ENTRIES_SEEN.saturating_sub(*seen)).collect();
        *seen += names.len();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let (Ok(kind), Some(name)) = (entry.file_type(), entry.file_name().to_str().map(str::to_string)) else { continue };
            if kind.is_dir() {
                if level < *depths.end() && dir_ok(level, &name) {
                    queue.push((entry.path(), level + 1));
                }
            } else if depths.contains(&level) && file_ok(&name) {
                out.push(entry.path());
            }
        }
    }
    out
}

/// The regular file `path` leads to inside `root` (canonical), opened (`gguf::open_regular`): its
/// real path, the handle everything is read through, and what it is.
fn inside(path: &Path, root: &Path) -> Option<(PathBuf, File, std::fs::Metadata)> {
    let real = path.canonicalize().ok().filter(|real| real.starts_with(root))?;
    let (file, md) = gguf::open_regular(&real).ok()?;
    Some((real, file, md))
}

fn read_bounded(file: &File, cap: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

/// The header of an opened file, read once per file this session.
fn header_of(headers: &mut Headers, file: &File, md: &std::fs::Metadata) -> Option<Header> {
    headers.entry((device(md), Stamp::of(md))).or_insert_with(|| gguf::read_from(file).ok()).clone()
}

#[cfg(unix)]
fn device(md: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::dev(md)
}

/// Not in `Metadata` on Windows (unstable in std); the stamp's creation time stands for the file.
#[cfg(not(unix))]
fn device(_md: &std::fs::Metadata) -> u64 {
    0
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(rename = "mediaType", default)]
    media_type: String,
    #[serde(default)]
    layers: Vec<Layer>,
    #[serde(default)]
    manifests: Vec<Child>,
}

#[derive(Deserialize)]
struct Layer {
    #[serde(rename = "mediaType", default)]
    media_type: String,
    #[serde(default)]
    digest: String,
    #[serde(default)]
    size: u64,
    /// A tensor's or a file's name, on the layers of an MLX model.
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct Child {
    #[serde(default)]
    digest: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    runner: String,
}

/// The name Ollama knows a tag by: `model:tag` in its own library, `namespace/model:tag` elsewhere
/// on its registry, `host/namespace/model:tag` on another host.
fn ollama_name(host: &str, namespace: &str, model: &str, tag: &str) -> String {
    match (host, namespace) {
        ("registry.ollama.ai" | "ollama.com", "library") => format!("{model}:{tag}"),
        ("registry.ollama.ai" | "ollama.com", _) => format!("{namespace}/{model}:{tag}"),
        _ => format!("{host}/{namespace}/{model}:{tag}"),
    }
}

/// The context an MLX model was made for, from its `config.json` (or its text model's).
fn model_context(config: &[u8]) -> Option<u64> {
    let config: serde_json::Value = serde_json::from_slice(config).ok()?;
    let of = |v: &serde_json::Value| v["max_position_embeddings"].as_u64();
    of(&config).or_else(|| of(&config["text_config"]))
}

/// `blobs/sha256-<hex>` for `sha256:<64 lowercase hex>`, nothing for any other digest.
fn blob_path(root: &Path, digest: &str) -> Option<PathBuf> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then(|| root.join("blobs").join(format!("sha256-{hex}")))
}

struct Scan<'a> {
    ram: u64,
    own: &'a [PathBuf],
    headers: &'a mut Headers,
    examined: usize,
    seen: usize,
    inodes: HashSet<(u64, u64)>,
    out: Vec<Found>,
}

impl Scan<'_> {
    /// One more file looked at, while the budget lasts.
    fn examine(&mut self) -> bool {
        self.examined += 1;
        self.examined <= MAX_EXAMINED
    }

    /// The GGUF opened at `real` (canonical, a regular file), listed once.
    fn push_gguf(&mut self, source: Source, (real, file, md): (PathBuf, File, std::fs::Metadata), name: &str, shown: &str) {
        if self.own.iter().any(|own| real.starts_with(own)) || !self.inodes.insert((device(&md), Stamp::of(&md).ino)) {
            return;
        }
        let stamp = Stamp::of(&md);
        let header = header_of(self.headers, &file, &md);
        let fit = classify(header.as_ref(), name, md.len(), self.ram);
        self.out.push(Found {
            id: new_id(),
            label: label(shown),
            source,
            path: real,
            stamp,
            bytes: md.len(),
            reason: fit.err(),
            ctx: fit.ok(),
            quant: header.as_ref().and_then(Header::quant),
            ollama: None,
            shared: None,
        });
    }

    fn file(&mut self, source: Source, root: &Path, path: &Path) {
        if !self.examine() {
            return;
        }
        let Some(opened) = inside(path, root) else { return };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let stem = name[..name.len() - 5].to_string();
        self.push_gguf(source, opened, &name, &stem);
    }

    /// An entry Ollama cannot hand over as one GGUF: listed, never run.
    fn push_unusable(&mut self, real: PathBuf, md: &std::fs::Metadata, shown: &str, bytes: u64, reason: Reason) {
        self.out.push(Found {
            id: new_id(),
            label: label(shown),
            source: Source::Ollama,
            path: real,
            stamp: Stamp::of(md),
            bytes,
            reason: Some(reason),
            ctx: None,
            quant: None,
            ollama: None,
            shared: None,
        });
    }

    /// An Ollama model in its MLX form: run by the MLX engine where there is one, at the context
    /// its `config.json` and this computer allow; listed as Ollama's own format elsewhere.
    #[allow(clippy::too_many_arguments)]
    fn push_mlx(&mut self, root: &Path, real: PathBuf, md: &std::fs::Metadata, manifest: &Manifest, shown: &str, name: &str, total: u64) {
        if catalog::engine(EngineKind::Mlx).is_none() {
            return self.push_unusable(real, md, shown, total, Reason::OllamaTensors);
        }
        let config = manifest
            .layers
            .iter()
            .find(|l| l.media_type.strip_prefix(OLLAMA_LAYER) == Some("json") && l.name == "config.json")
            .and_then(|l| blob_path(root, &l.digest))
            .and_then(|b| inside(&b, root))
            .and_then(|(_, file, _)| read_bounded(&file, MAX_MODEL_CONFIG));
        let model_ctx = config.as_deref().and_then(model_context);
        if model_ctx.is_some_and(|c| c < machine::MIN_CONTEXT) {
            return self.push_unusable(real, md, shown, total, Reason::SmallContext);
        }
        let fit = machine::fit_ctx(total, self.ram, model_ctx).ok_or(Reason::TooLarge);
        self.out.push(Found {
            id: new_id(),
            label: label(shown),
            source: Source::Ollama,
            path: real,
            stamp: Stamp::of(md),
            bytes: total,
            reason: fit.err(),
            ctx: fit.ok(),
            quant: Some(MLX_QUANT),
            ollama: Some(OllamaRef { store: root.to_path_buf(), name: name.to_string() }),
            shared: None,
        });
    }

    fn manifest(&self, root: &Path, path: &Path) -> Option<(PathBuf, std::fs::Metadata, Manifest)> {
        let (real, file, md) = inside(path, root)?;
        let manifest = serde_json::from_slice(&read_bounded(&file, MAX_MANIFEST)?).ok()?;
        Some((real, md, manifest))
    }

    /// `manifests-v2/<host>/<namespace>/<model>/<tag>` (links into `blobs/`, each a list naming a
    /// manifest per runner) and the older `manifests/…` (the manifest itself); one entry a tag.
    fn ollama(&mut self, root: &Path) {
        let mut tags = HashSet::new();
        for tree in ["manifests-v2", "manifests"] {
            let top = root.join(tree);
            for path in walk(&top, 4..=4, &|_, _| true, &|_| true, &mut self.seen) {
                let parts: Vec<String> = path.strip_prefix(&top).map(|p| p.iter().map(|c| c.to_string_lossy().into_owned()).collect()).unwrap_or_default();
                let [host, namespace, model, tag] = &parts[..] else { continue };
                let name = ollama_name(host, namespace, model, tag);
                let host = if host == "registry.ollama.ai" { "ollama.com" } else { host.as_str() };
                if !tags.insert((host.to_string(), namespace.clone(), model.clone(), tag.clone())) || !self.examine() {
                    continue;
                }
                let shown = if namespace == "library" { format!("{model}:{tag}") } else { format!("{namespace}/{model}:{tag}") };
                self.ollama_tag(root, &path, &shown, &name);
            }
        }
    }

    /// One tag: its GGUF when it has one (`llama-server`), else its MLX form (the MLX engine).
    fn ollama_tag(&mut self, root: &Path, path: &Path, shown: &str, name: &str) {
        let Some((mut real, mut md, mut manifest)) = self.manifest(root, path) else { return };
        if manifest.media_type == OLLAMA_LIST {
            let pulled = |m: &&Child, want: &dyn Fn(&Child) -> bool| want(m) && blob_path(root, &m.digest).is_some_and(|b| std::fs::symlink_metadata(b).is_ok());
            let gguf = manifest.manifests.iter().find(|m| pulled(m, &|c| c.format == "gguf"));
            let mlx = manifest.manifests.iter().find(|m| pulled(m, &|c| c.runner == "mlx" || c.format == "safetensors"));
            // Listed, but no form either engine runs was pulled.
            let Some(child) = gguf.or(mlx) else {
                return self.push_unusable(real, &md, shown, 0, Reason::OllamaTensors);
            };
            let Some(blob) = blob_path(root, &child.digest) else { return };
            let Some(inner) = self.manifest(root, &blob) else { return };
            (real, md, manifest) = inner;
        }
        let is = |l: &&Layer, kind: &str| l.media_type.strip_prefix(OLLAMA_LAYER) == Some(kind);
        let models: Vec<&Layer> = manifest.layers.iter().filter(|l| is(l, "model")).collect();
        let total = manifest.layers.iter().fold(0u64, |sum, l| sum.saturating_add(l.size));
        if manifest.layers.iter().any(|l| is(&l, "tensor")) {
            return self.push_mlx(root, real, &md, &manifest, shown, name, total);
        }
        match &models[..] {
            [] => self.push_unusable(real, &md, shown, total, Reason::NotGguf),
            [one] => {
                let Some(opened) = blob_path(root, &one.digest).and_then(|b| inside(&b, root)) else { return };
                self.push_gguf(Source::Ollama, opened, shown, shown);
            }
            _ => self.push_unusable(real, &md, shown, total, Reason::Split),
        }
    }
}

/// Every place of [`places`], for a computer of `ram` bytes; files under `own` (the module's
/// folders, canonical) are skipped.
pub fn scan(places: &[Place], own: &[PathBuf], ram: u64, headers: &mut Headers) -> Vec<Found> {
    let mut scan = Scan { ram, own, headers, examined: 0, seen: 0, inodes: HashSet::new(), out: Vec::new() };
    for place in places {
        let root = place.root.clone();
        let paths = match place.walk {
            Walk::Ollama => {
                scan.ollama(&root);
                continue;
            }
            Walk::Files(depth) => walk(&root, depth..=depth, &|_, _| true, &is_gguf_name, &mut scan.seen),
            Walk::HfCache => {
                let dir_ok = |level: usize, name: &str| match level {
                    1 => name.starts_with("models--"),
                    2 => name == "snapshots",
                    _ => true,
                };
                walk(&root, 4..=5, &dir_ok, &is_gguf_name, &mut scan.seen)
            }
        };
        for path in paths {
            scan.file(place.source, &root, &path);
        }
    }
    let mut out = scan.out;
    out.truncate(MAX_LISTED);
    out
}

/// The one file the user picked: a GGUF that runs here, not under `own`. The refusal is a code.
pub fn pick(path: &Path, own: &[PathBuf], ram: u64, headers: &mut Headers) -> Result<Found, &'static str> {
    let real = path.canonicalize().map_err(|_| Reason::NotGguf.code())?;
    if own.iter().any(|own| real.starts_with(own)) {
        return Err("OWN_FOLDER");
    }
    let (file, md) = gguf::open_regular(&real).map_err(|_| Reason::NotGguf.code())?;
    let stamp = Stamp::of(&md);
    let header = header_of(headers, &file, &md);
    let name = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ctx = classify(header.as_ref(), &name, md.len(), ram).map_err(Reason::code)?;
    let stem = real.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Found {
        id: new_id(),
        label: label(&stem),
        source: Source::Picked,
        path: real,
        stamp,
        bytes: md.len(),
        reason: None,
        ctx: Some(ctx),
        quant: header.as_ref().and_then(Header::quant),
        ollama: None,
        shared: None,
    })
}

/// `file` in the shared `models/` (`models`), which another Ari app downloaded and calls `shown`,
/// classified as a found file is; `None` when it is not a regular file there.
pub fn shared(models: &Path, file: &str, shown: &str, hub: HubPin, ram: u64, headers: &mut Headers) -> Option<Found> {
    let path = models.join(file);
    let (handle, md) = gguf::open_regular(&path).ok()?;
    let real = path.canonicalize().ok()?;
    let header = header_of(headers, &handle, &md);
    let fit = classify(header.as_ref(), file, md.len(), ram);
    Some(Found {
        id: new_id(),
        label: label(shown),
        source: Source::Ari,
        path: real,
        stamp: Stamp::of(&md),
        bytes: md.len(),
        reason: fit.err(),
        ctx: fit.ok(),
        quant: header.as_ref().and_then(Header::quant),
        ollama: None,
        shared: Some(Shared { file: file.to_string(), hub }),
    })
}

/// The home folder, canonical.
pub fn home() -> Option<PathBuf> {
    #[allow(deprecated)]
    std::env::home_dir().and_then(|h| h.canonicalize().ok())
}

/// Unix only: the stores are laid out with links and a FIFO, which Windows makes only with
/// developer mode on.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::localmodel::gguf::tests::{model_kvs, write_gguf, V};
    use std::os::unix::fs::symlink;

    const GIB: u64 = 1 << 30;

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn link(target: &Path, at: &Path) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        symlink(target, at).unwrap();
    }

    fn hex(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn layers(items: &[(&str, &str, u64)]) -> Vec<u8> {
        let layers: Vec<_> = items
            .iter()
            .map(|(kind, digest, size)| serde_json::json!({ "mediaType": format!("{OLLAMA_LAYER}{kind}"), "digest": digest, "size": size }))
            .collect();
        serde_json::to_vec(&serde_json::json!({ "schemaVersion": 2, "layers": layers })).unwrap()
    }

    fn gguf() -> Vec<u8> {
        write_gguf(&model_kvs(8192))
    }

    /// A home folder with every store in it: what each holds is in the test below.
    fn fake_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let ollama = h.join(".ollama/models");
        let blob = |hex: &str| ollama.join("blobs").join(format!("sha256-{hex}"));
        let legacy = |name: &str| ollama.join("manifests/registry.ollama.ai/library").join(name);
        let v2 = |name: &str| ollama.join("manifests-v2/ollama.com/library").join(name);
        // One GGUF layer: runs.
        put(&blob(&hex('a')), &gguf());
        put(&legacy("tiny/latest"), &layers(&[("model", &format!("sha256:{}", hex('a')), 300), ("template", &format!("sha256:{}", hex('e')), 10)]));
        // A layer a tensor, and its v2 list whose GGUF child was never pulled: one entry.
        put(&legacy("qwen3.5/4b"), &layers(&[("tensor", &format!("sha256:{}", hex('b')), 1000), ("tensor", &format!("sha256:{}", hex('c')), 2000)]));
        let list = |child: &str| {
            serde_json::to_vec(&serde_json::json!({ "mediaType": OLLAMA_LIST, "manifests": [
                { "digest": format!("sha256:{child}"), "runner": "llamacpp", "format": "gguf" },
                { "digest": format!("sha256:{}", hex('9')), "runner": "mlx", "format": "safetensors" },
            ] }))
            .unwrap()
        };
        put(&blob(&hex('1')), &list(&hex('2')));
        link(Path::new(&format!("../../../../blobs/sha256-{}", hex('1'))), &v2("qwen3.5/4b"));
        // A v2 list whose GGUF child is here.
        put(&blob(&hex('3')), &list(&hex('4')));
        put(&blob(&hex('4')), &layers(&[("model", &format!("sha256:{}", hex('5')), 300)]));
        put(&blob(&hex('5')), &gguf());
        link(Path::new(&format!("../../../../blobs/sha256-{}", hex('3'))), &v2("small/q4"));
        // A digest of another shape, a 5 MB manifest, a link out of the store: nothing.
        put(&legacy("bad/x"), &layers(&[("model", "sha256:../../../../etc/passwd", 1)]));
        put(&legacy("huge/x"), &vec![b' '; 5 << 20]);
        put(&h.join("outside/m"), &layers(&[("model", &format!("sha256:{}", hex('a')), 1)]));
        link(&h.join("outside/m"), &v2("escape/x"));

        let lms = h.join(".lmstudio/models/pub/repo");
        put(&lms.join("Model-Q4_K_M.gguf"), &gguf());
        put(&lms.join("mmproj-model-f16.gguf"), &write_gguf(&[("general.architecture", V::Str("clip")), ("general.type", V::Str("mmproj"))]));
        put(&lms.join("Big-00001-of-00002.gguf"), &gguf());
        put(&lms.join("junk.gguf"), b"not a gguf at all");
        put(&lms.join("lora-x.gguf"), &write_gguf(&[("general.architecture", V::Str("llama")), ("general.type", V::Str("adapter"))]));
        put(&lms.join("NoTpl-Q4_K_M.gguf"), &write_gguf(&model_kvs(8192)[..4]));
        put(&lms.join("Short-Q4_K_M.gguf"), &write_gguf(&model_kvs(2048)));
        // A FIFO is neither waited on nor listed.
        let fifo = std::ffi::CString::new(lms.join("Pipe-Q4_K_M.gguf").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let huge = lms.join("Huge-Q4_K_M.gguf");
        put(&huge, &gguf());
        std::fs::File::options().write(true).open(&huge).unwrap().set_len(100 * GIB).unwrap();
        // Ours: skipped.
        put(&h.join(".lmstudio/models/pub/ours/Mine.gguf"), &gguf());
        // A deeper file is not looked at.
        put(&h.join(".lmstudio/models/pub/repo/deeper/Deep.gguf"), &gguf());

        let hf = h.join(".cache/huggingface/hub/models--org--emb");
        put(&hf.join("blobs/0123"), &write_gguf(&[("general.architecture", V::Str("bert")), ("general.name", V::Str("bge"))]));
        link(Path::new("../../blobs/0123"), &hf.join(format!("snapshots/{}/emb-f16.gguf", "c".repeat(40))));

        let cache = h.join("Library/Caches/llama.cpp");
        std::fs::create_dir_all(&cache).unwrap();
        // A hard link of LM Studio's file: one file, credited to LM Studio.
        std::fs::hard_link(lms.join("Model-Q4_K_M.gguf"), cache.join("pub_repo_Model-Q4_K_M.gguf")).unwrap();
        put(&h.join("elsewhere/Out.gguf"), &gguf());
        link(&h.join("elsewhere/Out.gguf"), &cache.join("Out.gguf"));
        home
    }

    #[test]
    fn every_store_is_read_and_what_cannot_run_says_why() {
        let home = fake_home();
        let root = home.path().canonicalize().unwrap();
        let own = root.join(".lmstudio/models/pub/ours");
        let mut headers = Headers::new();
        let found = scan(&places(&root, &Env::new()), std::slice::from_ref(&own), 16 * GIB, &mut headers);
        let mut seen: Vec<(String, &str, Option<Reason>)> = found.iter().map(|f| (f.label.clone(), f.source.name(), f.reason)).collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        let want = |label: &str, source: &'static str, reason: Option<Reason>| (label.to_string(), source, reason);
        assert_eq!(
            seen,
            vec![
                want("Big-00001-of-00002", "lmstudio", Some(Reason::Split)),
                want("Huge-Q4_K_M", "lmstudio", Some(Reason::TooLarge)),
                want("Model-Q4_K_M", "lmstudio", None),
                want("NoTpl-Q4_K_M", "lmstudio", Some(Reason::NoTemplate)),
                want("Short-Q4_K_M", "lmstudio", Some(Reason::SmallContext)),
                want("emb-f16", "huggingface", Some(Reason::Embedding)),
                want("junk", "lmstudio", Some(Reason::NotGguf)),
                want("lora-x", "lmstudio", Some(Reason::Adapter)),
                want("mmproj-model-f16", "lmstudio", Some(Reason::Projector)),
                want("qwen3.5:4b", "ollama", Some(Reason::OllamaTensors)),
                want("small:q4", "ollama", None),
                want("tiny:latest", "ollama", None),
            ]
        );
        let tiny = found.iter().find(|f| f.label == "tiny:latest").unwrap();
        assert_eq!(tiny.path, root.join(format!(".ollama/models/blobs/sha256-{}", hex('a'))), "the blob, where it is");
        assert_eq!((tiny.ctx, tiny.quant), (Some(8192), Some("Q4_K_M")));
        assert!(found.iter().all(|f| f.id.starts_with("f_") && f.id.len() == 18));
        let tensors = found.iter().find(|f| f.label == "qwen3.5:4b").unwrap();
        assert_eq!(tensors.bytes, 0, "the list's entry, not the older manifest's");

        // Headers are kept by what each file was: a scan again reads none.
        let read = headers.len();
        let again = scan(&places(&root, &Env::new()), std::slice::from_ref(&own), 16 * GIB, &mut headers);
        assert_eq!((again.len(), headers.len()), (found.len(), read));
        assert!(again.iter().zip(&found).all(|(a, b)| a.id != b.id), "new ids each scan");
        let shown = serde_json::to_string(&Cache { scanned: true, entries: found, ..Cache::default() }.list()).unwrap();
        assert!(!shown.contains(root.to_str().unwrap()) && !shown.contains("sha256-"), "{shown}");
    }

    /// An Ollama model in its MLX form — a v2 list whose MLX child was pulled, or an older manifest
    /// of tensors — runs on the MLX engine on Apple Silicon, at the context its `config.json` and the
    /// RAM allow, named as Ollama names it; its GGUF form, when pulled, still goes to `llama-server`.
    #[test]
    fn an_ollama_mlx_model_goes_to_the_mlx_engine() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let store = root.join(".ollama/models");
        let blob = |hex: &str| store.join("blobs").join(format!("sha256-{hex}"));
        let tensors = |config: &str| {
            serde_json::to_vec(&serde_json::json!({ "schemaVersion": 2, "layers": [
                { "mediaType": format!("{OLLAMA_LAYER}tensor"), "digest": format!("sha256:{}", hex('b')), "size": 6 * GIB, "name": "lm_head.weight" },
                { "mediaType": format!("{OLLAMA_LAYER}json"), "digest": format!("sha256:{config}"), "size": 50, "name": "config.json" },
            ] }))
            .unwrap()
        };
        // v2: a list with only the MLX child pulled; its config says 4096.
        put(&blob(&hex('c')), br#"{"text_config":{"max_position_embeddings":4096}}"#);
        put(&blob(&hex('d')), &tensors(&hex('c')));
        let list = serde_json::to_vec(&serde_json::json!({ "mediaType": OLLAMA_LIST, "manifests": [
            { "digest": format!("sha256:{}", hex('d')), "runner": "mlx", "format": "safetensors" },
            { "digest": format!("sha256:{}", hex('e')), "runner": "llamacpp", "format": "gguf" },
        ] }))
        .unwrap();
        put(&blob(&hex('1')), &list);
        link(Path::new(&format!("../../../../blobs/sha256-{}", hex('1'))), &store.join("manifests-v2/ollama.com/library/qwen3.8/27b"));
        // An older manifest of another namespace, no config: the RAM decides the context.
        put(&store.join("manifests/registry.ollama.ai/someone/tiny/latest"), &tensors(&hex('f')));

        let found = scan(&places(&root, &Env::new()), &[], 32 * GIB, &mut Headers::new());
        let mut seen: Vec<_> = found.iter().map(|f| (f.label.clone(), f.reason, f.ctx, f.ollama.clone(), f.engine())).collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        let store_ref = |name: &str| Some(OllamaRef { store: store.clone(), name: name.into() });
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!(
                seen,
                vec![
                    ("qwen3.8:27b".into(), None, Some(4096), store_ref("qwen3.8:27b"), EngineKind::Mlx),
                    ("someone/tiny:latest".into(), None, machine::fit_ctx(6 * GIB + 50, 32 * GIB, None), store_ref("someone/tiny:latest"), EngineKind::Mlx),
                ]
            );
            let qwen = found.iter().find(|f| f.label == "qwen3.8:27b").unwrap();
            assert_eq!(qwen.path, blob(&hex('d')), "the MLX child's manifest, whose stamp a launch checks");
            assert_eq!(qwen.quant, Some(MLX_QUANT));
            assert_eq!(serde_json::to_value(Cache { entries: found.clone(), ..Default::default() }.list()).unwrap()["entries"][0]["engine"], "mlx");
        } else {
            assert!(seen.iter().all(|s| s.1 == Some(Reason::OllamaTensors) && s.3.is_none()), "{seen:?}");
        }
        // Too large for the RAM: listed, not run.
        let small = scan(&places(&root, &Env::new()), &[], 8 * GIB, &mut Headers::new());
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert!(small.iter().all(|f| f.reason == Some(Reason::TooLarge)));
        }
        assert_eq!(ollama_name("hf.co", "org", "repo", "q4"), "hf.co/org/repo:q4");
    }

    /// Each program's folder where the person moved it: the variables, the Ollama app's setting,
    /// LM Studio's pointer and its own setting. A folder named twice is looked in once.
    #[test]
    fn moved_folders_are_read_too() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let (h, e) = (home.path().canonicalize().unwrap(), elsewhere.path().canonicalize().unwrap());
        // OLLAMA_MODELS, and the app's own `Model location`.
        for (dir, name, c) in [("ollama-env", "envmodel", 'a'), ("ollama-app", "appmodel", 'b')] {
            let root = e.join(dir);
            put(&root.join(format!("blobs/sha256-{}", hex(c))), &gguf());
            put(&root.join(format!("manifests/registry.ollama.ai/library/{name}/latest")), &layers(&[("model", &format!("sha256:{}", hex(c)), 300)]));
        }
        #[cfg(target_os = "macos")]
        let db = h.join("Library/Application Support/Ollama/db.sqlite");
        #[cfg(not(target_os = "macos"))]
        let db = h.join(".ollama/db.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE settings (id INTEGER PRIMARY KEY, models TEXT NOT NULL DEFAULT '')").unwrap();
        conn.execute("INSERT INTO settings (id, models) VALUES (1, ?1)", [e.join("ollama-app").to_str().unwrap()]).unwrap();
        drop(conn);
        // LM Studio moved by its pointer, and a models folder set in its settings.
        put(&h.join(".lmstudio-home-pointer"), e.join("lms-home").to_str().unwrap().as_bytes());
        put(&e.join("lms-home/models/pub/repo/Pointed-Q4_K_M.gguf"), &gguf());
        put(&h.join(".lmstudio/settings.json"), serde_json::json!({ "downloadsFolder": e.join("lms-dl") }).to_string().as_bytes());
        put(&e.join("lms-dl/pub/repo/Downloaded-Q4_K_M.gguf"), &gguf());
        // HF_HOME and LLAMA_CACHE; HF_HUB_CACHE naming the same folder adds nothing.
        let hf = e.join("hf/hub/models--org--m");
        put(&hf.join("blobs/01"), &gguf());
        link(Path::new("../../blobs/01"), &hf.join(format!("snapshots/{}/Hf-Q4_K_M.gguf", "c".repeat(40))));
        put(&e.join("llama/Cached-Q4_K_M.gguf"), &gguf());

        let env: Env = [
            ("OLLAMA_MODELS", vec![e.join("ollama-env").display().to_string()]),
            ("HF_HOME", vec![e.join("hf").display().to_string()]),
            ("HF_HUB_CACHE", vec![e.join("hf/hub").display().to_string(), "relative/ignored".into()]),
            ("LLAMA_CACHE", vec![e.join("llama").display().to_string()]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let places = places(&h, &env);
        assert_eq!(places.iter().filter(|p| p.root == e.join("hf/hub")).count(), 1, "{places:?}");
        let mut seen: Vec<(String, &str)> = scan(&places, &[], 16 * GIB, &mut Headers::new())
            .into_iter()
            .map(|f| { assert!(f.reason.is_none(), "{}: {:?}", f.label, f.reason); (f.label, f.source.name()) })
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            vec![
                ("Cached-Q4_K_M".into(), "llamacpp"),
                ("Downloaded-Q4_K_M".into(), "lmstudio"),
                ("Hf-Q4_K_M".into(), "huggingface"),
                ("Pointed-Q4_K_M".into(), "lmstudio"),
                ("appmodel:latest".into(), "ollama"),
                ("envmodel:latest".into(), "ollama"),
            ]
        );
    }

    #[test]
    fn a_picked_file_is_checked_like_a_found_one() {
        let home = fake_home();
        let root = home.path().canonicalize().unwrap();
        let lms = root.join(".lmstudio/models/pub/repo");
        let pick = |p: &Path, own: &[PathBuf]| super::pick(p, own, 16 * GIB, &mut Headers::new()).map(|f| (f.label, f.source, f.ctx));
        assert_eq!(pick(&lms.join("Model-Q4_K_M.gguf"), &[]), Ok(("Model-Q4_K_M".into(), Source::Picked, Some(8192))));
        assert_eq!(pick(&lms.join("junk.gguf"), &[]), Err("NOT_GGUF"));
        assert_eq!(pick(&lms.join("mmproj-model-f16.gguf"), &[]), Err("PROJECTOR"));
        assert_eq!(pick(&lms.join("Big-00001-of-00002.gguf"), &[]), Err("SPLIT"));
        assert_eq!(pick(&lms.join("Huge-Q4_K_M.gguf"), &[]), Err("TOO_LARGE"));
        assert_eq!(pick(&lms.join("NoTpl-Q4_K_M.gguf"), &[]), Err("NO_TEMPLATE"));
        assert_eq!(pick(&lms.join("Short-Q4_K_M.gguf"), &[]), Err("SMALL_CONTEXT"));
        assert_eq!(pick(&lms.join("Pipe-Q4_K_M.gguf"), &[]), Err("NOT_GGUF"), "a FIFO, at once");
        assert_eq!(pick(&lms, &[]), Err("NOT_GGUF"), "a folder");
        assert_eq!(pick(&lms.join("Model-Q4_K_M.gguf"), std::slice::from_ref(&lms)), Err("OWN_FOLDER"));
        let blob = root.join(format!(".ollama/models/blobs/sha256-{}", hex('a')));
        assert!(pick(&blob, &[]).is_ok(), "a GGUF needs no .gguf name");
    }

    /// By hand, on this computer: `ARI_MODULES=localmodel cargo test --features localmodel --lib
    /// localmodel::found::tests::the_real_stores -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_real_stores() {
        let home = home().expect("a home folder");
        let ram = machine::this().ram;
        let places = places(&home, &env());
        for p in &places {
            println!("{:<12} {}", p.source.name(), p.root.display());
        }
        let found = scan(&places, &[], ram, &mut Headers::new());
        for f in &found {
            println!("{:<40} {:<12} {:?} ctx {:?} {:?}", f.label, f.source.name(), f.reason, f.ctx, f.quant);
        }
        let shown = serde_json::to_string(&Cache { scanned: true, entries: found.clone(), ..Cache::default() }.list()).unwrap();
        assert!(!shown.contains(home.to_str().unwrap()), "no path in what a page reads");
        for f in &found {
            assert_eq!(f.reason.is_none(), f.ctx.is_some(), "{}: usable exactly when it has a context", f.label);
            assert!(f.path.is_absolute());
        }
    }
}
