//! The live list: GGUF chat models on Hugging Face from a few publishers, fetched only when the
//! page asks (`localmodel_hub { refresh: true }`, at most once a minute), most popular lately first,
//! and only chat models (a chat template, an architecture that chats, at least
//! [`MIN_FILE_BYTES`], no draft) that fit this computer. A model picked from it is downloaded like
//! a catalog one (`download::fetch`), against the size and LFS SHA-256 the API reported for a
//! fixed commit at fetch time.
//!
//! Everything the API answers is untrusted: bodies are capped while they stream, every field that
//! goes into a URL, a file name or the screen is validated against a narrow shape first, and a URL
//! is only ever built here from those validated pieces. Calls are anonymous (no cookie, no token),
//! redirects are not followed, and a publisher or repository whose call fails is skipped and
//! counted. A page gets ids (`h_<16 hex>`, new at each fetch) — never a URL.
//!
//! A search (`localmodel_hub { query }`) asks the whole Hub for repositories whose id matches —
//! by trend and by downloads, each of [`PUBLISHERS`] by itself (so their builds of a model are not
//! crowded out by others' tuned copies), and for an `owner/name` also the quantisations of that
//! model and its name alone ([`search_paths`]) — with the same checks, every repository once, a
//! publisher's first ([`ranked`]), at most [`SEARCH_DETAILS`] asked about, and a budget of calls
//! over five minutes ([`BUDGET`]) so typing never runs into the API's limit. The query goes into
//! the URL only in the shape [`query_of`] gives it. The last [`MAX_SEARCHES`] searches are kept,
//! so their ids still download.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::machine;

// ---------------------------------------------------------------------------
// What is asked of Hugging Face, of whom, and what is kept
// ---------------------------------------------------------------------------

pub const API: &str = "https://huggingface.co";
/// Whose repositories the list of what is popular shows, in the order a model two of them publish
/// is credited. A search asks the whole Hub, and credits these first.
const PUBLISHERS: &[&str] = &["ggml-org", "google", "lmstudio-community", "unsloth", "bartowski", "LiquidAI"];
/// Most new chat GGUFs are tagged the second.
const PIPELINES: &[&str] = &["text-generation", "image-text-to-text"];
/// `filter=gguf`, not `library=gguf` (which the API ignores); `full=true` brings `sha`, `gated`,
/// `trendingScore`, `tags` and `siblings` (names only). Trending: popular lately, not merely new.
fn list_path(publisher: &str) -> String {
    format!("/api/models?author={publisher}&filter=gguf&sort=trendingScore&direction=-1&limit=20&full=true")
}
/// `query` (from [`query_of`]: words of `[A-Za-z0-9._/-]`, one space apart) as it goes in a URL.
fn encoded(query: &str) -> String {
    query.replace(' ', "%20").replace('/', "%2F")
}
/// A search of GGUF repositories whose id (`owner/name`) matches `query`: every author's, or with
/// `author` (one of [`PUBLISHERS`]) that publisher's; `sort` is `trendingScore` or `downloads`.
fn search_path(query: &str, sort: &str, author: Option<&str>, limit: usize) -> String {
    let author = author.map(|a| format!("author={a}&")).unwrap_or_default();
    format!("/api/models?{author}search={}&filter=gguf&sort={sort}&direction=-1&limit={limit}&full=true", encoded(query))
}
/// The GGUF quantisations of the model `repo` (`owner/name`, as the Hub spells it: the tag is
/// matched exactly).
fn quantized_path(repo: &str) -> String {
    format!(
        "/api/models?filter=gguf&filter=base_model%3Aquantized%3A{}&sort=trendingScore&direction=-1&limit={SEARCH_LIMIT}&full=true",
        encoded(repo)
    )
}
/// What a search asks for, at most [`SEARCH_LISTS`] lists: `query` by trend and by downloads; for
/// a query that is a repository id (`Qwen/Qwen4-35B-A3B` — mostly a model that is not a GGUF
/// itself), that model's quantisations and its name alone; and the name of each of
/// [`PUBLISHERS`].
fn search_paths(query: &str) -> Vec<String> {
    let model = split_repo(query).map(|(_, name)| name);
    let name = model.unwrap_or(query);
    let mut paths = vec![search_path(query, "trendingScore", None, SEARCH_LIMIT), search_path(query, "downloads", None, SEARCH_LIMIT)];
    if let Some(name) = model {
        paths.push(quantized_path(query));
        paths.push(search_path(name, "trendingScore", None, SEARCH_LIMIT));
    }
    paths.extend(PUBLISHERS.iter().map(|p| search_path(name, "trendingScore", Some(p), PUBLISHER_SEARCH_LIMIT)));
    paths
}
/// One repository at one commit, with each file's size and LFS SHA-256 (and, on GGUF
/// repositories, a `gguf` summary).
fn detail_path(repo: &str, commit: &str) -> String {
    format!("/api/models/{repo}/revision/{commit}?blobs=true")
}
/// Where a file of a commit is downloaded from (it redirects to a CDN that honours `Range`).
pub fn file_url(repo: &str, commit: &str, file: &str) -> String {
    format!("{API}/{repo}/resolve/{commit}/{file}")
}
pub fn page(repo: &str) -> String {
    format!("{API}/{repo}")
}
/// The quantisations a file is chosen from, best first: 4-bit, then — for a repository that has
/// none — the larger ones.
const QUANTS: &[&str] = &["Q4_K_M", "UD-Q4_K_XL", "Q4_0", "Q4_K_S", "IQ4_XS", "Q5_K_M", "Q6_K", "Q8_0"];
/// Files (and, `draft`, repositories) that are not a chat model by themselves.
const DROPPED: &[&str] = &["mmproj", "imatrix", "mtp-", "embed", "rerank", "lora", "draft"];
/// Smaller is a draft model for speculative decoding, of no use on its own.
const MIN_FILE_BYTES: u64 = 6 * (1 << 30) / 10;
const MAX_LISTED: usize = 30;
const MAX_DETAILS: usize = 48;
const MAX_FILE_BYTES: u64 = 64 << 30;
/// A LoRA adapter is a small part of its model: more than this is not one.
const MAX_ADAPTER_BYTES: u64 = 4 << 30;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const OVERALL: Duration = Duration::from_secs(45);
const IN_FLIGHT: usize = 4;
const MAX_BODY: usize = 2 << 20;
/// The anonymous limit is 500 calls in 5 minutes per address (downloads are counted apart); one
/// refresh makes at most 54.
pub const MIN_REFRESH: Duration = Duration::from_secs(60);
/// A search asks the whole Hub for this many repositories in each of its lists, each publisher for
/// [`PUBLISHER_SEARCH_LIMIT`], and about at most [`SEARCH_DETAILS`] (and lists as many): at most
/// [`SEARCH_CALLS`] calls.
const SEARCH_LIMIT: usize = 50;
const PUBLISHER_SEARCH_LIMIT: usize = 10;
const SEARCH_DETAILS: usize = 32;
const SEARCH_LISTS: usize = 4 + PUBLISHERS.len();
pub const SEARCH_CALLS: usize = SEARCH_LISTS + SEARCH_DETAILS;
/// Calls this app makes in [`BUDGET_WINDOW`], under the anonymous limit: a search that could go
/// past it is not made.
pub const BUDGET: usize = 400;
pub const BUDGET_WINDOW: Duration = Duration::from_secs(5 * 60);
pub const MAX_SEARCHES: usize = 8;
const MAX_QUERY: usize = 64;

/// A search as typed, in the shape it may take in a URL: its words, one space apart — `Ok(None)`
/// for no words, `Err` (readable) for a character other than `[A-Za-z0-9._/-]` or too long a query.
/// A `/` lets a repository be found by its id (`owner/name`).
pub fn query_of(typed: &str) -> Result<Option<String>, String> {
    let query = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Ok(None);
    }
    if query.len() > MAX_QUERY || !query.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-' | b'/')) {
        return Err(format!("검색어는 영문, 숫자, 공백과 . _ - / 로 {MAX_QUERY}자까지 쓸 수 있습니다"));
    }
    Ok(Some(query))
}

/// What a list entry is: a model that runs by itself, or a LoRA adapter that runs on top of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HubKind {
    Model,
    Lora,
}

// ---------------------------------------------------------------------------

/// One model of the list, with what a page is never sent: the commit, file and hash.
#[derive(Debug, Clone)]
pub struct HubModel {
    pub kind: HubKind,
    pub id: String,
    pub repo: String,
    pub publisher: String,
    pub commit: String,
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub license: String,
    pub label: String,
    pub updated: String,
    pub quant: &'static str,
    pub tools_hint: Option<bool>,
    /// The model's own context length, when the API said.
    pub model_ctx: Option<u64>,
    /// `general.architecture`, as the API said: a LoRA runs only on a model of the same.
    pub arch: Option<String>,
    /// A LoRA's base model, as its repository names it (`owner/name`).
    pub base_model: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubEntry {
    pub kind: HubKind,
    pub id: String,
    pub label: String,
    pub repo: String,
    pub publisher: String,
    pub bytes: u64,
    pub license: String,
    pub page: String,
    pub updated: String,
    pub quant: &'static str,
    pub tools_hint: Option<bool>,
    pub arch: Option<String>,
    pub base_model: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubList {
    /// The search this is the answer to; `None` for the list of what is popular.
    pub query: Option<String>,
    pub fetched_at: Option<u64>,
    pub failure: Option<String>,
    pub skipped: usize,
    pub entries: Vec<HubEntry>,
}

/// One search's last fetch.
pub struct Search {
    pub query: String,
    pub attempted: Instant,
    pub fetched_at: Option<u64>,
    pub failure: Option<String>,
    pub skipped: usize,
    pub models: Vec<HubModel>,
}

/// The last fetch, and the last searches, for the session.
#[derive(Default)]
pub struct Cache {
    pub fetched_at: Option<u64>,
    pub attempted: Option<Instant>,
    pub failure: Option<String>,
    pub skipped: usize,
    pub models: Vec<HubModel>,
    /// Newest first, at most [`MAX_SEARCHES`].
    pub searches: VecDeque<Search>,
    /// The calls made, and when, over the last [`BUDGET_WINDOW`].
    pub spent: VecDeque<(Instant, usize)>,
}

/// The models of `models` that fit a computer of `ram` bytes, and the LoRA adapters, as a page
/// sees them.
fn entries(models: &[HubModel], ram: u64) -> Vec<HubEntry> {
    models
        .iter()
        .filter(|m| m.kind == HubKind::Lora || machine::fit_ctx(m.bytes, ram, m.model_ctx).is_some())
        .map(|m| HubEntry {
            kind: m.kind,
            id: m.id.clone(),
            label: m.label.clone(),
            repo: m.repo.clone(),
            publisher: m.publisher.clone(),
            bytes: m.bytes,
            license: m.license.clone(),
            page: page(&m.repo),
            updated: m.updated.clone(),
            quant: m.quant,
            tools_hint: m.tools_hint,
            arch: m.arch.clone(),
            base_model: m.base_model.clone(),
        })
        .collect()
}

impl HubList {
    pub fn failed(query: Option<String>, failure: String) -> Self {
        HubList { query, fetched_at: None, failure: Some(failure), skipped: 0, entries: Vec::new() }
    }
}

impl Cache {
    /// Whether a refresh asked for now is honoured.
    pub fn due(&self) -> bool {
        self.attempted.is_none_or(|at| at.elapsed() >= MIN_REFRESH)
    }

    /// Whether a search for `query` asked for now is made: not within a minute of the last one.
    pub fn search_due(&self, query: &str) -> bool {
        self.search(query).is_none_or(|s| s.attempted.elapsed() >= MIN_REFRESH)
    }

    fn search(&self, query: &str) -> Option<&Search> {
        self.searches.iter().find(|s| s.query == query)
    }

    /// Calls that may still be made in this [`BUDGET_WINDOW`].
    pub fn budget_left(&mut self) -> usize {
        while self.spent.front().is_some_and(|(at, _)| at.elapsed() >= BUDGET_WINDOW) {
            self.spent.pop_front();
        }
        BUDGET.saturating_sub(self.spent.iter().map(|(_, n)| n).sum())
    }

    pub fn spend(&mut self, calls: usize) {
        self.spent.push_back((Instant::now(), calls));
    }

    /// Keeps `search` as the newest, in place of an older one of the same query. A failed one
    /// keeps what the last one of its query found.
    pub fn keep(&mut self, mut search: Search) {
        if let Some(at) = self.searches.iter().position(|s| s.query == search.query) {
            let old = self.searches.remove(at).expect("found");
            if search.failure.is_some() {
                search.models = old.models;
                search.skipped = old.skipped;
            }
        }
        self.searches.push_front(search);
        self.searches.truncate(MAX_SEARCHES);
    }

    /// The models that fit a computer of `ram` bytes.
    pub fn list(&self, ram: u64) -> HubList {
        HubList { query: None, fetched_at: self.fetched_at, failure: self.failure.clone(), skipped: self.skipped, entries: entries(&self.models, ram) }
    }

    /// What the last search for `query` found that fits; not yet fetched when there was none.
    pub fn list_search(&self, query: &str, ram: u64) -> HubList {
        match self.search(query) {
            Some(s) => HubList { query: Some(s.query.clone()), fetched_at: s.fetched_at, failure: s.failure.clone(), skipped: s.skipped, entries: entries(&s.models, ram) },
            None => HubList { query: Some(query.to_string()), fetched_at: None, failure: None, skipped: 0, entries: Vec::new() },
        }
    }

    pub fn get(&self, id: &str) -> Option<&HubModel> {
        self.models.iter().chain(self.searches.iter().flat_map(|s| &s.models)).find(|m| m.id == id)
    }
}

/// One fetch's result.
pub struct Fetched {
    pub models: Vec<HubModel>,
    pub skipped: usize,
    /// HTTP calls made.
    pub calls: usize,
    pub failure: Option<String>,
}

#[derive(Deserialize)]
struct ListItem {
    id: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    gated: serde_json::Value,
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(rename = "trendingScore", default)]
    trending_score: Option<f64>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "lastModified", default)]
    last_modified: Option<String>,
    #[serde(default)]
    pipeline_tag: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    siblings: Vec<Sibling>,
}

#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Detail {
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    siblings: Vec<Sibling>,
    #[serde(default)]
    gguf: serde_json::Value,
}

/// A repository kept from a list, before its detail is asked for.
struct Repo {
    repo: String,
    name: String,
    publisher: String,
    /// Where the publisher stands in [`PUBLISHERS`]; any other comes after them.
    priority: usize,
    /// It holds a LoRA adapter, not a model.
    lora: bool,
    commit: String,
    base: Option<String>,
    trending: f64,
    created: String,
    updated: String,
    license: String,
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn name_like(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.contains("..")
}

/// `owner/name`, both of the shape the Hub gives them: the owner and the name.
fn split_repo(id: &str) -> Option<(&str, &str)> {
    let (owner, name) = id.split_once('/')?;
    (name_like(owner, 96) && name_like(name, 96)).then_some((owner, name))
}

/// Whether `arch` has the shape of a `general.architecture` (`llama`, `qwen4exp`, `gemma3n`, …).
pub fn arch_shaped(arch: &str) -> bool {
    (1..=40).contains(&arch.len()) && arch.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
}

/// A date as the API writes it (`2026-11-20T09:15:00.000Z`), or nothing.
fn date(s: Option<String>) -> String {
    s.filter(|s| s.len() <= 40 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'T' | b':' | b'.' | b'Z' | b'+' | b'-'))).unwrap_or_default()
}

fn license_shaped(l: &str) -> bool {
    (1..=40).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn license_of(tags: &[String]) -> String {
    tags.iter().find_map(|t| t.strip_prefix("license:")).filter(|l| license_shaped(l)).unwrap_or("unknown").to_string()
}

/// Whether a hub pin read back from `state.json` has the shape this module gives one.
pub fn pin_shaped(repo: &str, commit: &str, sha256: &str, license: &str) -> bool {
    split_repo(repo).is_some() && lower_hex(commit, 40) && lower_hex(sha256, 64) && license_shaped(license)
}

/// `h_<16 hex>` of the repository, commit and file: the same file has the same id in every fetch.
pub fn id_of(repo: &str, commit: &str, file: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{repo}\n{commit}\n{file}").as_bytes());
    format!("h_{}", digest[..8].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The model a repository quantises: the `base_model:quantized:` target, else the plain
/// `base_model:` one.
fn base_of(tags: &[String]) -> Option<String> {
    let valid = |s: &str| s.split_once('/').is_some_and(|(o, n)| name_like(o, 96) && name_like(n, 96));
    let quantized = tags.iter().filter_map(|t| t.strip_prefix("base_model:quantized:")).find(|s| valid(s));
    let plain = tags.iter().filter_map(|t| t.strip_prefix("base_model:")).find(|s| !s.contains(':') && valid(s));
    quantized.or(plain).map(str::to_ascii_lowercase)
}

/// Whether `token` is in `name` (upper case) as a part of its own: after `-`, `_` or `.` and
/// before `.` or `-`.
fn has_token(name: &str, token: &str) -> bool {
    name.match_indices(token).any(|(at, _)| {
        let before = name[..at].bytes().last();
        let after = name[at + token.len()..].bytes().next();
        matches!(before, Some(b'-' | b'_' | b'.')) && matches!(after, Some(b'.' | b'-'))
    })
}

/// Where a file name stands in [`QUANTS`]; `None` for a name that is not a top-level chat GGUF of
/// one of them.
fn file_rank(name: &str) -> Option<usize> {
    let stem = name.strip_suffix(".gguf").or_else(|| name.strip_suffix(".GGUF"))?;
    let shaped = (1..=128).contains(&stem.len())
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        && !stem.starts_with('.');
    let lower = name.to_ascii_lowercase();
    if !shaped || DROPPED.iter().any(|d| lower.contains(d)) || super::found::split_name(&lower) {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    QUANTS.iter().position(|q| has_token(&upper, q))
}

/// Whether `name`, read back from `state.json`, is a file name the list would have taken.
pub fn file_shaped(name: &str) -> bool {
    file_rank(name).is_some()
}

/// Whether `name` is a top-level LoRA adapter GGUF: its name says `lora` or `adapter`, and it is
/// not a split part, a projector or an importance matrix.
fn adapter_file(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".gguf").or_else(|| name.strip_suffix(".GGUF")) else { return false };
    let shaped = (1..=128).contains(&stem.len())
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        && !stem.starts_with('.');
    let lower = name.to_ascii_lowercase();
    shaped
        && (lower.contains("lora") || lower.contains("adapter"))
        && !["mmproj", "imatrix"].iter().any(|d| lower.contains(d))
        && !super::found::split_name(&lower)
}

/// Whether a repository's tags say it holds an adapter.
fn adapter_tags(tags: &[String]) -> bool {
    tags.iter().any(|t| t == "lora" || t == "peft" || t.starts_with("base_model:adapter:"))
}

/// The model a LoRA repository adapts, as it names it: the `base_model:adapter:` target, else the
/// plain `base_model:` one.
fn adapter_base_of(tags: &[String]) -> Option<String> {
    let valid = |s: &str| s.split_once('/').is_some_and(|(o, n)| name_like(o, 96) && name_like(n, 96));
    let adapter = tags.iter().filter_map(|t| t.strip_prefix("base_model:adapter:")).find(|s| valid(s));
    let plain = tags.iter().filter_map(|t| t.strip_prefix("base_model:")).find(|s| !s.contains(':') && valid(s));
    adapter.or(plain).map(str::to_string)
}

fn label(name: &str) -> String {
    let len = name.len();
    let shown = if len > 5 && name[len - 5..].eq_ignore_ascii_case("-gguf") { &name[..len - 5] } else { name };
    crate::runtime::confirm_window::visible(shown)
}

/// A list item worth asking about: under its own author's name, at a commit, open, and either a
/// chat model with a file of one of [`QUANTS`] or — in a search — a LoRA adapter with a GGUF of
/// it. `curated`: the item is from the list of [`PUBLISHERS`]`[i]`, and must be that publisher's
/// model; `None`: from a search of the whole Hub, where an item with no pipeline tag is asked
/// about too (its detail says whether it chats).
fn candidate(item: ListItem, curated: Option<usize>) -> Option<Repo> {
    let (publisher, name) = split_repo(&item.id)?;
    let priority = match curated {
        Some(i) if publisher == PUBLISHERS[i] => i,
        Some(_) => return None,
        None => PUBLISHERS.iter().position(|p| *p == publisher).unwrap_or(PUBLISHERS.len()),
    };
    let open = item.gated == serde_json::Value::Bool(false) && item.private == Some(false) && item.disabled != Some(true);
    let commit = item.sha.filter(|s| lower_hex(s, 40))?;
    let chat = item.pipeline_tag.as_deref().map_or(curated.is_none(), |p| PIPELINES.contains(&p));
    let has_file = item.siblings.iter().any(|s| file_rank(&s.rfilename).is_some());
    let lora = curated.is_none() && !has_file && adapter_tags(&item.tags) && item.siblings.iter().any(|s| adapter_file(&s.rfilename));
    let draft = name.to_ascii_lowercase().contains("draft");
    if item.author.as_deref() != Some(publisher) || !open || !(chat && has_file || lora) || draft {
        return None;
    }
    Some(Repo {
        name: name.to_string(),
        repo: item.id.clone(),
        publisher: publisher.to_string(),
        priority,
        lora,
        commit,
        base: if lora { adapter_base_of(&item.tags) } else { base_of(&item.tags) },
        trending: item.trending_score.filter(|t| t.is_finite()).unwrap_or(0.0),
        created: date(item.created_at),
        updated: date(item.last_modified),
        license: license_of(&item.tags),
    })
}

/// One repository per base model, the publisher first in [`PUBLISHERS`] (then the more trending);
/// the most trending first, then the newest.
fn dedupe(mut repos: Vec<Repo>) -> Vec<Repo> {
    let order = |a: &Repo, b: &Repo| b.trending.total_cmp(&a.trending).then(b.created.cmp(&a.created));
    repos.sort_by(|a, b| a.priority.cmp(&b.priority).then(order(a, b)));
    let mut bases = std::collections::HashSet::new();
    // Adapters of one base are different adapters, each kept.
    repos.retain(|r| r.lora || r.base.as_ref().is_none_or(|b| bases.insert(b.clone())));
    repos.sort_by(order);
    repos
}

/// A search's repositories, each once: one whose id begins with the `owner/name` searched for
/// first, then [`PUBLISHERS`]', then the rest. A publisher's build of the model the most found
/// repositories are built on (mostly the original — `Qwen/Qwen4-35B-A3B`, not its tuned copies)
/// comes before its other builds; otherwise the more trending, then the newest. Tuned copies of
/// one model are each kept: a search shows them all.
fn ranked(mut repos: Vec<Repo>, query: &str) -> Vec<Repo> {
    let mut seen = std::collections::HashSet::new();
    repos.retain(|r| seen.insert(r.repo.to_ascii_lowercase()));
    let mut built_on = std::collections::HashMap::<String, usize>::new();
    for base in repos.iter().filter_map(|r| r.base.as_ref()) {
        *built_on.entry(base.to_ascii_lowercase()).or_default() += 1;
    }
    let named = split_repo(query).map(|_| query.to_ascii_lowercase());
    let group = |r: &Repo| match &named {
        Some(q) if r.repo.to_ascii_lowercase().starts_with(q.as_str()) => 0,
        _ if r.priority < PUBLISHERS.len() => 1,
        _ => 2,
    };
    // How many found repositories share this one's base: counted for a publisher's only.
    let original = |r: &Repo| match (group(r), &r.base) {
        (1, Some(base)) => built_on.get(&base.to_ascii_lowercase()).copied().unwrap_or(0),
        _ => 0,
    };
    repos.sort_by(|a, b| {
        group(a).cmp(&group(b)).then(original(b).cmp(&original(a))).then(b.trending.total_cmp(&a.trending)).then(b.created.cmp(&a.created))
    });
    repos
}

/// The model of `repo` from its detail: `Ok(None)` when it is not a chat model on its own (no
/// `gguf` summary, no chat template, an architecture of [`gguf::NOT_CHAT_ARCHS`], a file under
/// [`MIN_FILE_BYTES`], a context under `machine::MIN_CONTEXT`) or no file of it fits `ram`; the
/// file is the best of [`QUANTS`] that fits.
fn model_of(repo: &Repo, detail: Detail, ram: u64) -> Result<Option<HubModel>, String> {
    if detail.sha.as_deref().is_some_and(|s| s != repo.commit) {
        return Err("another commit".into());
    }
    let template = detail.gguf.get("chat_template").and_then(serde_json::Value::as_str).filter(|t| !t.trim().is_empty());
    let arch = detail.gguf.get("architecture").and_then(serde_json::Value::as_str).unwrap_or("").to_ascii_lowercase();
    let Some(template) = template.filter(|_| detail.gguf.is_object() && !super::gguf::NOT_CHAT_ARCHS.contains(&arch.as_str())) else {
        return Ok(None);
    };
    let mut files: Vec<(usize, &Sibling)> = detail.siblings.iter().filter_map(|s| Some((file_rank(&s.rfilename)?, s))).collect();
    files.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then(a.size.unwrap_or(u64::MAX).cmp(&b.size.unwrap_or(u64::MAX))).then(a.rfilename.cmp(&b.rfilename)));
    // A file whose size and hash have the shape this module downloads against.
    let shaped = |file: &Sibling| -> Option<(u64, String)> {
        let (bytes, lfs) = file.size.zip(file.lfs.as_ref())?;
        ((1..=MAX_FILE_BYTES).contains(&bytes) && lfs.size == bytes && lower_hex(&lfs.sha256, 64)).then(|| (bytes, lfs.sha256.clone()))
    };
    let first = files.first().ok_or("no file")?;
    let (first_bytes, _) = shaped(first.1).ok_or("a size or hash out of shape")?;
    let model_ctx = detail.gguf.get("context_length").and_then(serde_json::Value::as_u64);
    let small_context = model_ctx.is_some_and(|c| c < machine::MIN_CONTEXT);
    if first_bytes < MIN_FILE_BYTES || small_context {
        return Ok(None);
    }
    // The best quantisation that fits: when the first does not, a smaller 4-bit file of the same
    // repository may.
    let Some((rank, file, bytes, sha256)) = files
        .iter()
        .filter_map(|(rank, file)| shaped(file).map(|(bytes, sha)| (*rank, *file, bytes, sha)))
        .find(|(_, _, bytes, _)| *bytes >= MIN_FILE_BYTES && machine::fit_ctx(*bytes, ram, model_ctx).is_some())
    else {
        return Ok(None);
    };
    Ok(Some(HubModel {
        kind: HubKind::Model,
        id: id_of(&repo.repo, &repo.commit, &file.rfilename),
        repo: repo.repo.clone(),
        publisher: repo.publisher.clone(),
        commit: repo.commit.clone(),
        file: file.rfilename.clone(),
        bytes,
        sha256,
        license: repo.license.clone(),
        label: label(&repo.name),
        updated: repo.updated.clone(),
        quant: QUANTS[rank],
        tools_hint: Some(template.contains("tools")),
        model_ctx,
        arch: arch_shaped(&arch).then_some(arch),
        base_model: None,
    }))
}

/// The LoRA adapter of `repo` from its detail: `Ok(None)` when the API gives no architecture of
/// it or no adapter file of a size and hash this module downloads against. The smallest file
/// (then by name) is taken.
fn adapter_of(repo: &Repo, detail: Detail) -> Result<Option<HubModel>, String> {
    if detail.sha.as_deref().is_some_and(|s| s != repo.commit) {
        return Err("another commit".into());
    }
    let arch = detail.gguf.get("architecture").and_then(serde_json::Value::as_str).unwrap_or("").to_ascii_lowercase();
    if !arch_shaped(&arch) {
        return Ok(None);
    }
    let mut files: Vec<(&Sibling, u64, String)> = detail
        .siblings
        .iter()
        .filter(|s| adapter_file(&s.rfilename))
        .filter_map(|s| {
            let (bytes, lfs) = s.size.zip(s.lfs.as_ref())?;
            ((1..=MAX_ADAPTER_BYTES).contains(&bytes) && lfs.size == bytes && lower_hex(&lfs.sha256, 64)).then(|| (s, bytes, lfs.sha256.clone()))
        })
        .collect();
    files.sort_by(|(a, ab, _), (b, bb, _)| ab.cmp(bb).then(a.rfilename.cmp(&b.rfilename)));
    let Some((file, bytes, sha256)) = files.into_iter().next() else { return Ok(None) };
    Ok(Some(HubModel {
        kind: HubKind::Lora,
        id: id_of(&repo.repo, &repo.commit, &file.rfilename),
        repo: repo.repo.clone(),
        publisher: repo.publisher.clone(),
        commit: repo.commit.clone(),
        file: file.rfilename.clone(),
        bytes,
        sha256,
        license: repo.license.clone(),
        label: label(&repo.name),
        updated: repo.updated.clone(),
        quant: "LoRA",
        tools_hint: None,
        model_ctx: None,
        arch: Some(arch),
        base_model: repo.base.clone(),
    }))
}

/// No redirect is followed, so every request goes to an address built from `base`, which
/// `download::may_go` has passed.
fn client() -> reqwest::Result<reqwest::Client> {
    crate::http::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(CONNECT_TIMEOUT).timeout(REQUEST_TIMEOUT).build()
}

/// One GET: a 2xx whose body, at most [`MAX_BODY`], is the JSON of `T` — before `deadline`.
async fn get_json<T: DeserializeOwned>(client: &reqwest::Client, url: String, deadline: Instant, calls: &AtomicUsize) -> Result<T, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("시간이 다 되었습니다".into());
    }
    calls.fetch_add(1, Ordering::SeqCst);
    let call = async {
        let mut response = client.get(&url).send().await.map_err(|e| e.without_url().to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url().to_string())? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err("답이 너무 큽니다".into());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| "JSON 이 아닌 답입니다".to_string())
    };
    tokio::time::timeout(left, call).await.unwrap_or_else(|_| Err("시간이 다 되었습니다".into()))
}

/// The list from `base` (the API's address; a test server in the tests) for a computer of `ram`
/// bytes: [`PUBLISHERS`]' models, newest first, until [`MAX_LISTED`] fit or [`MAX_DETAILS`]
/// repositories were asked about. With `query` (from [`query_of`]), every author's repositories
/// matching it ([`search_paths`], [`ranked`]) — models and LoRA adapters — and at most
/// [`SEARCH_DETAILS`] asked about.
pub async fn fetch(base: &str, ram: u64, query: Option<&str>) -> Fetched {
    let failed = |message: String| Fetched { models: Vec::new(), skipped: 0, calls: 0, failure: Some(message) };
    if !url::Url::parse(base).is_ok_and(|u| crate::download::may_go(&u)) {
        return failed("https 가 아닌 주소로는 묻지 않습니다".into());
    }
    let Ok(client) = client() else { return failed("HTTP 클라이언트를 만들지 못했습니다".into()) };
    let deadline = Instant::now() + OVERALL;
    let calls = AtomicUsize::new(0);
    let paths: Vec<String> = match query {
        None => PUBLISHERS.iter().map(|publisher| list_path(publisher)).collect(),
        Some(q) => search_paths(q),
    };
    let asked = paths.len();
    let asks: Vec<_> = paths.into_iter().map(|path| get_json::<Vec<ListItem>>(&client, format!("{base}{path}"), deadline, &calls)).collect();
    let lists: Vec<Result<Vec<ListItem>, String>> = futures::stream::iter(asks).buffered(IN_FLIGHT).collect().await;
    let (mut skipped, mut first_error, mut repos) = (0, None, Vec::new());
    for (i, list) in lists.into_iter().enumerate() {
        match list {
            Ok(items) => repos.extend(items.into_iter().filter_map(|item| candidate(item, query.is_none().then_some(i)))),
            Err(e) => {
                skipped += 1;
                first_error.get_or_insert(e);
            }
        }
    }
    if skipped == asked {
        let why = first_error.unwrap_or_default();
        return Fetched { calls: calls.into_inner(), ..failed(format!("Hugging Face 에서 목록을 받지 못했습니다: {why}")) };
    }
    let repos = match query {
        None => dedupe(repos),
        Some(q) => ranked(repos, q),
    };
    let mut models = Vec::new();
    let (max_details, max_listed) = if query.is_some() { (SEARCH_DETAILS, SEARCH_DETAILS) } else { (MAX_DETAILS, MAX_LISTED) };
    for chunk in repos.chunks(IN_FLIGHT).take(max_details.div_ceil(IN_FLIGHT)) {
        if models.len() >= max_listed {
            break;
        }
        let details = futures::future::join_all(chunk.iter().map(|r| get_json::<Detail>(&client, format!("{base}{}", detail_path(&r.repo, &r.commit)), deadline, &calls))).await;
        for (repo, detail) in chunk.iter().zip(details) {
            let model = detail.and_then(|d| if repo.lora { adapter_of(repo, d) } else { model_of(repo, d, ram) });
            match model {
                Ok(Some(model)) => models.push(model),
                Ok(None) => {}
                Err(_) => skipped += 1,
            }
        }
    }
    models.truncate(max_listed);
    Fetched { models, skipped, calls: calls.into_inner(), failure: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const GIB: u64 = 1 << 30;

    /// A server answering each path (query included) from the table: `(status, extra headers, body)`;
    /// 404 for the rest. The paths asked are logged.
    async fn serve(routes: Vec<(String, (u16, String, Vec<u8>))>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let routes = Arc::new(routes);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (routes, log) = (routes.clone(), log.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 4096];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&head).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    log.lock().unwrap().push(path.clone());
                    let (status, headers, body) = routes.iter().find(|(p, _)| *p == path).map(|(_, a)| a.clone()).unwrap_or((404, String::new(), b"{}".to_vec()));
                    let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len());
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (base, asked)
    }

    fn ok(v: Value) -> (u16, String, Vec<u8>) {
        (200, String::new(), serde_json::to_vec(&v).unwrap())
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    /// A list item as `full=true` gives it.
    fn item(id: &str, commit: &str, created: &str, pipeline: &str, tags: &[&str], files: &[&str]) -> Value {
        json!({
            "id": id, "author": id.split('/').next().unwrap(), "sha": commit, "gated": false, "private": false,
            "createdAt": created, "lastModified": created, "pipeline_tag": pipeline, "tags": tags,
            "siblings": files.iter().map(|f| json!({ "rfilename": f })).collect::<Vec<_>>(),
        })
    }

    /// A detail with these files: `(name, size, lfs size, lfs sha256)`.
    fn detail(commit: &str, files: &[(&str, Value, Value, &str)], template: &str) -> Value {
        json!({
            "id": "x", "sha": commit,
            "siblings": files.iter().map(|(n, size, lfs, h)| json!({ "rfilename": n, "size": size, "lfs": { "sha256": h, "size": lfs } })).collect::<Vec<_>>(),
            "gguf": { "context_length": 32768, "chat_template": template, "architecture": "llama" },
        })
    }

    fn list_path_of(publisher: &str) -> String {
        list_path(publisher)
    }

    fn at(repo: &str, commit: &str) -> String {
        detail_path(repo, commit)
    }

    fn trending(mut item: Value, score: f64) -> Value {
        item["trendingScore"] = json!(score);
        item
    }

    #[tokio::test]
    async fn the_list_keeps_what_passes_every_check_and_counts_what_failed() {
        let h = "e".repeat(64);
        let g3 = json!(3 * GIB);
        let routes = vec![
            (list_path_of("ggml-org"), ok(Value::Array(vec![
                trending(item("ggml-org/Alpha-4B-GGUF", &sha('a'), "2026-11-20T00:00:00.000Z", "text-generation",
                    &["license:mit", "base_model:acme/Alpha-4B", "base_model:quantized:acme/Alpha-4B"],
                    &["Alpha-4B-Q8_0.gguf", "Alpha-4B-Q4_K_M.gguf", "mmproj-Alpha-f16.gguf", "README.md"]), 50.0),
                { let mut gated = item("ggml-org/Gated-GGUF", &sha('b'), "2026-11-21T00:00:00.000Z", "text-generation", &[], &["g-Q4_K_M.gguf"]); gated["gated"] = json!("manual"); gated },
                { let mut other = item("ggml-org/Theirs-GGUF", &sha('b'), "2026-11-21T00:00:00.000Z", "text-generation", &[], &["t-Q4_K_M.gguf"]); other["author"] = json!("google"); other },
                item("ggml-org/Embed-GGUF", &sha('b'), "2026-11-21T00:00:00.000Z", "feature-extraction", &[], &["e-Q4_K_M.gguf"]),
            ]))),
            (at("ggml-org/Alpha-4B-GGUF", &sha('a')), ok(detail(&sha('a'), &[
                ("Alpha-4B-Q8_0.gguf", json!(5 * GIB), json!(5 * GIB), &h),
                ("Alpha-4B-Q4_K_M.gguf", g3.clone(), g3.clone(), &h),
            ], "{% if tools %}{{ tools }}{% endif %}"))),
            (list_path_of("google"), ok(Value::Array(vec![
                // The same base model as ggml-org's, newer: ggml-org's is kept.
                trending(item("google/alpha-4b-gguf", &sha('c'), "2026-11-25T00:00:00.000Z", "text-generation", &["base_model:quantized:Acme/Alpha-4B"], &["a-q4_0.gguf"]), 99.0),
                // As trending as LFM-Good, and newer: before it.
                trending(item("google/Beta-1B-GGUF", &sha('d'), "2026-11-22T00:00:00.000Z", "image-text-to-text", &["license:gemma"],
                    &["beta-1b-q4_0.gguf", "beta-1b-UD-Q4_K_XL.gguf", "beta-1b-00001-of-00002-Q4_K_M.gguf", "beta-1b-draft-Q4_K_M.gguf"]), 40.0),
            ]))),
            (at("google/Beta-1B-GGUF", &sha('d')), ok(detail(&sha('d'), &[
                ("beta-1b-q4_0.gguf", json!(GIB), json!(GIB), &h),
                ("beta-1b-UD-Q4_K_XL.gguf", json!(6 * GIB), json!(6 * GIB), &h),
            ], "plain"))),
            (list_path_of("lmstudio-community"), (302, "Location: http://evil.example/list\r\n".into(), Vec::new())),
            (list_path_of("unsloth"), (200, String::new(), b"<html>not json</html>".to_vec())),
            (list_path_of("bartowski"), (200, String::new(), [b"[".as_slice(), &b"0,".repeat(5 << 20), b"0]"].concat())),
            (list_path_of("LiquidAI"), ok(Value::Array(vec![
                item("LiquidAI/../x", &sha('1'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["x-Q4_K_M.gguf"]),
                { let mut evil = item("evil/LFM", &sha('1'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["x-Q4_K_M.gguf"]); evil["author"] = json!("LiquidAI"); evil },
                item("LiquidAI/LFM-Names", &sha('1'), "2026-11-23T00:00:00.000Z", "text-generation", &[],
                    &["../x-Q4_K_M.gguf", "a/b-Q4_K_M.gguf", "a\\b-Q4_K_M.gguf", "x\u{202e}-Q4_K_M.gguf", ".hidden-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Big", &sha('2'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["big-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Mismatch", &sha('3'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["m-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Hex", &sha('4'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["h-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Short-Sha", "abc", "2026-11-23T00:00:00.000Z", "text-generation", &[], &["s-Q4_K_M.gguf"]),
                trending(item("LiquidAI/LFM-Good-GGUF", &sha('5'), "2026-11-19T00:00:00.000Z", "text-generation", &["license:lfm1.0"], &["LFM-Good-Q4_0.gguf"]), 40.0),
                // Not chat models on their own: never listed, never counted as failures.
                item("LiquidAI/LFM-Draft-GGUF", &sha('6'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["d-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-NoGguf", &sha('7'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["n-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-NoTemplate", &sha('8'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["t-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Image", &sha('9'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["i-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Tiny-DSpark", &sha('0'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["s-Q4_K_M.gguf"]),
                item("LiquidAI/LFM-Short", &sha('f'), "2026-11-23T00:00:00.000Z", "text-generation", &[], &["c-Q4_K_M.gguf"]),
            ]))),
            (at("LiquidAI/LFM-NoGguf", &sha('7')), ok({ let mut d = detail(&sha('7'), &[("n-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"); d.as_object_mut().unwrap().remove("gguf"); d })),
            (at("LiquidAI/LFM-NoTemplate", &sha('8')), ok(detail(&sha('8'), &[("t-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], " "))),
            (at("LiquidAI/LFM-Image", &sha('9')), ok({ let mut d = detail(&sha('9'), &[("i-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"); d["gguf"]["architecture"] = json!("Flux"); d })),
            (at("LiquidAI/LFM-Short", &sha('f')), ok({ let mut d = detail(&sha('f'), &[("c-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"); d["gguf"]["context_length"] = json!(2048); d })),
            (at("LiquidAI/LFM-Tiny-DSpark", &sha('0')), ok(detail(&sha('0'), &[("s-Q4_K_M.gguf", json!(MIN_FILE_BYTES - 1), json!(MIN_FILE_BYTES - 1), &h)], "x"))),
            (at("LiquidAI/LFM-Big", &sha('2')), ok(detail(&sha('2'), &[("big-Q4_K_M.gguf", json!(1u64 << 63), json!(1u64 << 63), &h)], "x"))),
            (at("LiquidAI/LFM-Mismatch", &sha('3')), ok(detail(&sha('3'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB + 1), &h)], "x"))),
            (at("LiquidAI/LFM-Hex", &sha('4')), ok(detail(&sha('4'), &[("h-Q4_K_M.gguf", json!(GIB), json!(GIB), "XYZ")], "x"))),
            (at("LiquidAI/LFM-Good-GGUF", &sha('5')), ok({ let mut d = detail(&sha('5'), &[("LFM-Good-Q4_0.gguf", json!(MIN_FILE_BYTES), json!(MIN_FILE_BYTES), &h)], "{{ messages }}"); d["gguf"].as_object_mut().unwrap().remove("context_length"); d })),
        ];
        let (base, asked) = serve(routes).await;
        let fetched = fetch(&base, 32 * GIB, None).await;
        assert_eq!(fetched.failure, None);
        let got: Vec<(&str, &str, &str, &str, u64, Option<bool>)> =
            fetched.models.iter().map(|m| (m.repo.as_str(), m.file.as_str(), m.quant, m.license.as_str(), m.bytes, m.tools_hint)).collect();
        assert_eq!(
            got,
            vec![
                ("ggml-org/Alpha-4B-GGUF", "Alpha-4B-Q4_K_M.gguf", "Q4_K_M", "mit", 3 * GIB, Some(true)),
                ("google/Beta-1B-GGUF", "beta-1b-UD-Q4_K_XL.gguf", "UD-Q4_K_XL", "gemma", 6 * GIB, Some(false)),
                ("LiquidAI/LFM-Good-GGUF", "LFM-Good-Q4_0.gguf", "Q4_0", "lfm1.0", MIN_FILE_BYTES, Some(false)),
            ],
            "the most trending first, then the newest"
        );
        assert_eq!(fetched.skipped, 3 + 3, "three publishers, three repositories");
        assert_eq!(fetched.calls, 6 + 11, "six lists, eleven details (not the draft repository's)");
        assert!(asked.lock().unwrap().iter().all(|p| !p.contains("Draft")));
        assert!(asked.lock().unwrap().iter().filter(|p| p.starts_with("/api/models?")).all(|p| p.contains("sort=trendingScore&direction=-1")));
        assert!(asked.lock().unwrap().iter().all(|p| !p.contains("evil") && !p.contains("..")), "{:?}", asked.lock().unwrap());
        let alpha = &fetched.models[0];
        assert_eq!(alpha.label, "Alpha-4B");
        assert_eq!((alpha.commit.as_str(), alpha.sha256.as_str(), alpha.model_ctx), (sha('a').as_str(), h.as_str(), Some(32768)));
        assert_eq!(file_url(&alpha.repo, &alpha.commit, &alpha.file), format!("https://huggingface.co/ggml-org/Alpha-4B-GGUF/resolve/{}/Alpha-4B-Q4_K_M.gguf", sha('a')));
        assert!(fetched.models.iter().all(|m| m.id.starts_with("h_") && m.id.len() == 18));
        let again = fetch(&base, 32 * GIB, None).await;
        assert_eq!(again.models.iter().map(|m| &m.id).collect::<Vec<_>>(), fetched.models.iter().map(|m| &m.id).collect::<Vec<_>>(), "the same ids each fetch");

        let cache = Cache { fetched_at: Some(1), models: fetched.models, skipped: fetched.skipped, ..Cache::default() };
        let small: Vec<String> = cache.list(8 * GIB).entries.into_iter().map(|e| e.repo).collect();
        assert_eq!(small, ["ggml-org/Alpha-4B-GGUF", "LiquidAI/LFM-Good-GGUF"], "a 6 GiB file does not fit 8 GiB");
        let shown = serde_json::to_value(cache.list(32 * GIB)).unwrap();
        assert_eq!(shown["entries"][0]["page"], "https://huggingface.co/ggml-org/Alpha-4B-GGUF");
        assert_eq!(shown["entries"][0]["toolsHint"], true);
        let text = shown.to_string();
        assert!(!text.contains(&sha('a')) && !text.contains(&h) && !text.contains("resolve"), "no commit, hash or URL: {text}");
    }

    #[tokio::test]
    async fn nothing_answering_is_a_readable_failure_and_an_empty_list() {
        let (base, _) = serve(Vec::new()).await;
        let fetched = fetch(&base, 32 * GIB, None).await;
        assert!(fetched.models.is_empty());
        assert!(fetched.failure.as_deref().is_some_and(|f| f.contains("HTTP 404")), "{:?}", fetched.failure);
        assert!(fetch("http://example.invalid", 32 * GIB, None).await.failure.is_some(), "plain http elsewhere is not asked");
    }

    #[test]
    fn a_file_is_chosen_by_its_quantisation_then_size_then_name() {
        assert_eq!(file_rank("Qwen3-4B-Q4_K_M.gguf"), Some(0));
        assert_eq!(file_rank("Qwen3-4B-UD-Q4_K_XL.gguf"), Some(1));
        assert_eq!(file_rank("gemma-4-E2B_q4_0-it.gguf"), Some(2));
        assert_eq!(file_rank("x-IQ4_XS.gguf"), Some(4));
        assert_eq!(file_rank("x-Q4_K_XL.gguf"), None, "only the listed quantisations");
        assert_eq!(file_rank("x-F16.gguf"), None);
        assert_eq!(file_rank("x-IQ4_K_S.gguf"), None, "Q4_K_S inside another name is not it");
        assert_eq!(file_rank("x-Q4_K_M-00001-of-00003.gguf"), None);
        assert_eq!(file_rank("x-Q4_K_M.imatrix.gguf"), None);
        assert_eq!(file_rank("mtp-x-Q4_K_M.gguf"), None);
        assert_eq!(file_rank("x-Draft-Q4_K_M.gguf"), None);
        assert_eq!(file_rank(&format!("{}-Q4_K_M.gguf", "a".repeat(130))), None, "too long a name");
        assert_eq!(license_of(&["license:apache-2.0".into()]), "apache-2.0");
        assert_eq!(license_of(&["license:<script>".into()]), "unknown");
        assert_eq!(base_of(&["base_model:Org/M".into(), "base_model:quantized:Org/M-it".into()]).as_deref(), Some("org/m-it"));
        assert_eq!(split_repo("ggml-org/a/b"), None);
        assert_eq!(split_repo("ggml-org/.x"), None);
    }

    #[tokio::test]
    async fn a_smaller_quantisation_is_taken_when_the_first_does_not_fit() {
        let h = "e".repeat(64);
        let routes = vec![
            (list_path("ggml-org"), ok(Value::Array(vec![item("ggml-org/Big-GGUF", &sha('a'), "2026-11-20T00:00:00.000Z", "text-generation", &[], &["b-Q4_K_M.gguf", "b-Q4_0.gguf"])]))),
            (at("ggml-org/Big-GGUF", &sha('a')), ok(detail(&sha('a'), &[("b-Q4_K_M.gguf", json!(35 * GIB), json!(35 * GIB), &h), ("b-Q4_0.gguf", json!(30 * GIB), json!(30 * GIB), &h)], "x"))),
        ];
        let (base, _) = serve(routes).await;
        let got = |ram: u64| {
            let base = base.clone();
            async move { fetch(&base, ram * GIB, None).await.models.iter().map(|m| (m.file.clone(), m.quant)).collect::<Vec<_>>() }
        };
        assert_eq!(got(64).await, [("b-Q4_K_M.gguf".to_string(), "Q4_K_M")]);
        assert_eq!(got(48).await, [("b-Q4_0.gguf".to_string(), "Q4_0")], "35 GiB is over 48 GiB's share, 30 GiB is not");
        assert!(got(32).await.is_empty());
    }

    #[test]
    fn a_query_takes_only_a_url_safe_shape() {
        assert_eq!(query_of("  qwen3   4B "), Ok(Some("qwen3 4B".into())));
        assert_eq!(query_of(" \t "), Ok(None));
        assert_eq!(query_of("darkdarkcocoa/Qwen4-35B"), Ok(Some("darkdarkcocoa/Qwen4-35B".into())), "a repository id");
        for bad in ["qwen&author=evil", "a%20b", "a?b", "큐웬", "a#b", "a\\b"] {
            assert!(query_of(bad).is_err(), "{bad}");
        }
        assert!(query_of(&"a".repeat(MAX_QUERY + 1)).is_err());
        assert_eq!(
            search_path("owner/qwen3 4B", "trendingScore", None, SEARCH_LIMIT),
            "/api/models?search=owner%2Fqwen3%204B&filter=gguf&sort=trendingScore&direction=-1&limit=50&full=true"
        );
        assert_eq!(
            search_path("qwen4", "trendingScore", Some("unsloth"), PUBLISHER_SEARCH_LIMIT),
            "/api/models?author=unsloth&search=qwen4&filter=gguf&sort=trendingScore&direction=-1&limit=10&full=true"
        );
        assert_eq!(
            quantized_path("Qwen/Qwen4-35B-A3B"),
            "/api/models?filter=gguf&filter=base_model%3Aquantized%3AQwen%2FQwen4-35B-A3B&sort=trendingScore&direction=-1&limit=50&full=true"
        );
    }

    #[test]
    fn a_search_asks_by_trend_downloads_and_publisher_and_a_model_id_also_for_its_quantisations() {
        let words = search_paths("qwen4 35b");
        assert_eq!(words.len(), 2 + PUBLISHERS.len());
        assert!(words[1].contains("search=qwen4%2035b&") && words[1].contains("sort=downloads"));
        assert!(!words.iter().any(|p| p.contains("base_model")));
        assert!(PUBLISHERS.iter().all(|p| words.contains(&search_path("qwen4 35b", "trendingScore", Some(p), PUBLISHER_SEARCH_LIMIT))));

        let id = search_paths("Qwen/Qwen4-35B-A3B");
        assert_eq!(id.len(), SEARCH_LISTS);
        assert!(id.contains(&quantized_path("Qwen/Qwen4-35B-A3B")), "the model's quantisations");
        assert!(id.contains(&search_path("Qwen4-35B-A3B", "trendingScore", None, SEARCH_LIMIT)), "its name alone, any owner");
        assert!(id.contains(&search_path("Qwen4-35B-A3B", "trendingScore", Some("unsloth"), PUBLISHER_SEARCH_LIMIT)), "a publisher, by the name");
        // Not an id: a path, words.
        assert_eq!(search_paths("a/b/c").len(), 2 + PUBLISHERS.len());
        assert_eq!(search_paths("owner/qwen3 4B").len(), 2 + PUBLISHERS.len());
    }

    #[tokio::test]
    async fn a_search_asks_for_its_query_and_fewer_details() {
        let h = "e".repeat(64);
        // Anyone's repositories, of one base model each, a curated publisher's last by trend.
        let owner = |i: usize| if i == 39 { "ggml-org" } else { "someone" };
        let items = (0..40)
            .map(|i| trending(item(&format!("{}/Q{i}-GGUF", owner(i)), &sha('a'), "2026-11-20T00:00:00.000Z", "text-generation", &["base_model:quantized:Org/Q"], &["q-Q4_K_M.gguf"]), (100 - i) as f64))
            .collect();
        let mut routes = vec![(search_path("q 4b", "trendingScore", None, SEARCH_LIMIT), ok(Value::Array(items)))];
        for i in 0..40 {
            routes.push((at(&format!("{}/Q{i}-GGUF", owner(i)), &sha('a')), ok(detail(&sha('a'), &[("q-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))));
        }
        let (base, asked) = serve(routes).await;
        let fetched = fetch(&base, 32 * GIB, Some("q 4b")).await;
        assert_eq!(fetched.failure, None);
        assert_eq!(fetched.models.len(), SEARCH_DETAILS, "tuned copies of one model are each listed");
        let lists = 2 + PUBLISHERS.len();
        assert_eq!(fetched.calls, lists + SEARCH_DETAILS);
        assert!(fetched.calls <= SEARCH_CALLS);
        assert_eq!(fetched.skipped, lists - 1, "the lists that did not answer");
        assert_eq!(fetched.models[0].publisher, "ggml-org", "a publisher's build first");
        assert!(fetched.models.iter().any(|m| m.publisher == "someone"));
        let asked = asked.lock().unwrap();
        let lists_asked: Vec<&String> = asked.iter().filter(|p| p.starts_with("/api/models?")).collect();
        assert_eq!(lists_asked.len(), lists);
        assert!(lists_asked.iter().all(|p| p.contains("search=q%204b&")), "{asked:?}");
    }

    #[tokio::test]
    async fn a_search_for_a_model_id_finds_its_quantisations_by_anyone() {
        let h = "e".repeat(64);
        let tags = ["base_model:Org/M-7B", "base_model:quantized:Org/M-7B"];
        let quant = |id: &str, score: f64| trending(item(id, &sha('a'), "2026-11-20T00:00:00.000Z", "text-generation", &tags, &["m-Q4_K_M.gguf"]), score);
        let routes = vec![
            // The id itself matches nothing that is a GGUF.
            (search_path("Org/M-7B", "trendingScore", None, SEARCH_LIMIT), ok(json!([]))),
            (quantized_path("Org/M-7B"), ok(json!([quant("someone/M-7B-GGUF", 50.0), quant("bartowski/Org_M-7B-GGUF", 5.0)]))),
            // Named otherwise, found by its tag only.
            (search_path("M-7B", "trendingScore", None, SEARCH_LIMIT), ok(json!([quant("someone/M-7B-GGUF", 50.0), quant("other/M-7B-Tuned-GGUF", 80.0)]))),
            (search_path("M-7B", "trendingScore", Some("unsloth"), PUBLISHER_SEARCH_LIMIT), ok(json!([quant("unsloth/M-7B-GGUF", 1.0)]))),
            // A publisher's build of a tuned copy, more trending: after its builds of the original.
            (search_path("M-7B", "trendingScore", Some("bartowski"), PUBLISHER_SEARCH_LIMIT), ok(json!([
                trending(item("bartowski/Tuner_M-7B-Fun-GGUF", &sha('a'), "2026-11-20T00:00:00.000Z", "text-generation", &["base_model:quantized:Tuner/M-7B-Fun"], &["m-Q4_K_M.gguf"]), 90.0),
                quant("bartowski/Org_M-7B-GGUF", 5.0),
            ]))),
            (at("bartowski/Tuner_M-7B-Fun-GGUF", &sha('a')), ok(detail(&sha('a'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))),
            (at("someone/M-7B-GGUF", &sha('a')), ok(detail(&sha('a'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))),
            (at("bartowski/Org_M-7B-GGUF", &sha('a')), ok(detail(&sha('a'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))),
            (at("other/M-7B-Tuned-GGUF", &sha('a')), ok(detail(&sha('a'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))),
            (at("unsloth/M-7B-GGUF", &sha('a')), ok(detail(&sha('a'), &[("m-Q4_K_M.gguf", json!(GIB), json!(GIB), &h)], "x"))),
        ];
        let (base, asked) = serve(routes).await;
        let fetched = fetch(&base, 32 * GIB, Some("Org/M-7B")).await;
        assert_eq!(fetched.failure, None);
        let repos: Vec<&str> = fetched.models.iter().map(|m| m.repo.as_str()).collect();
        assert_eq!(
            repos,
            ["bartowski/Org_M-7B-GGUF", "unsloth/M-7B-GGUF", "bartowski/Tuner_M-7B-Fun-GGUF", "other/M-7B-Tuned-GGUF", "someone/M-7B-GGUF"],
            "publishers' builds of the original first, then theirs of others, then the rest by trend, each once"
        );
        let asked = asked.lock().unwrap();
        assert_eq!(asked.iter().filter(|p| p.contains("someone%2FM-7B") || p.starts_with("/api/models/someone/")).count(), 1, "asked about once: {asked:?}");
    }

    #[tokio::test]
    async fn a_search_finds_a_lora_adapter_of_anyone_and_says_what_it_runs_on() {
        let (h, small) = ("e".repeat(64), json!(33 * (1u64 << 20)));
        let tags = ["peft", "gguf", "lora", "base_model:Qwen/Qwen4-35B-A3B", "base_model:adapter:Qwen/Qwen4-35B-A3B", "license:apache-2.0"];
        let routes = vec![
            (search_path("kococoa", "trendingScore", None, SEARCH_LIMIT), ok(Value::Array(vec![
                item("darkdarkcocoa/Qwen4-35B-A3B-KoCocoa-rsLoRA", &sha('a'), "2026-12-12T00:00:00.000Z", "text-generation", &tags,
                    &["README.md", "peft/adapter_model.safetensors", "qwen4-35b-a3b-kococoa-rslora-f16.gguf"]),
                // Not tagged as an adapter: a LoRA-named file alone is not enough.
                item("someone/Untagged", &sha('b'), "2026-12-12T00:00:00.000Z", "text-generation", &[], &["x-lora-f16.gguf"]),
                // A LoRA too big to be one.
                item("someone/Huge-LoRA", &sha('c'), "2026-12-12T00:00:00.000Z", "text-generation", &["lora"], &["huge-lora.gguf"]),
            ]))),
            (at("darkdarkcocoa/Qwen4-35B-A3B-KoCocoa-rsLoRA", &sha('a')), ok(json!({
                "sha": sha('a'),
                "siblings": [{ "rfilename": "qwen4-35b-a3b-kococoa-rslora-f16.gguf", "size": small, "lfs": { "sha256": h, "size": small } }],
                "gguf": { "architecture": "qwen4exp", "total": 17313792 },
            }))),
            (at("someone/Huge-LoRA", &sha('c')), ok(json!({
                "sha": sha('c'),
                "siblings": [{ "rfilename": "huge-lora.gguf", "size": 5 * GIB, "lfs": { "sha256": h, "size": 5 * GIB } }],
                "gguf": { "architecture": "llama" },
            }))),
        ];
        let (base, asked) = serve(routes).await;
        let fetched = fetch(&base, 48 * GIB, Some("kococoa")).await;
        assert_eq!(fetched.failure, None);
        assert_eq!(fetched.models.len(), 1, "{:?}", fetched.models);
        let lora = &fetched.models[0];
        assert_eq!((lora.kind, lora.publisher.as_str(), lora.quant), (HubKind::Lora, "darkdarkcocoa", "LoRA"));
        assert_eq!((lora.arch.as_deref(), lora.base_model.as_deref()), (Some("qwen4exp"), Some("Qwen/Qwen4-35B-A3B")));
        assert_eq!((lora.file.as_str(), lora.bytes), ("qwen4-35b-a3b-kococoa-rslora-f16.gguf", 33 << 20));
        assert!(!asked.lock().unwrap().iter().any(|p| p.contains("Untagged")));
        let cache = Cache { searches: [Search { query: "kococoa".into(), attempted: Instant::now(), fetched_at: Some(1), failure: None, skipped: 0, models: fetched.models }].into(), ..Cache::default() };
        let shown = serde_json::to_value(cache.list_search("kococoa", 8 * GIB)).unwrap();
        assert_eq!(shown["entries"][0]["kind"], "lora", "an adapter is listed whatever the RAM: {shown}");
        assert_eq!(shown["entries"][0]["baseModel"], "Qwen/Qwen4-35B-A3B");
    }

    /// By hand, with the network: `ARI_MODULES=localmodel cargo test --features localmodel --lib
    /// localmodel::hub::tests::the_real_list -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn the_real_list() {
        let started = Instant::now();
        let fetched = fetch(API, 32 * GIB, None).await;
        println!("{} calls, {} skipped, {:?}, failure {:?}", fetched.calls, fetched.skipped, started.elapsed(), fetched.failure);
        let cache = Cache { models: fetched.models, ..Cache::default() };
        for ram in [8, 16, 32] {
            let list = cache.list(ram * GIB);
            println!("\n{ram} GiB: {} entries", list.entries.len());
            for e in list.entries.into_iter().take(12) {
                println!("  {:<44} {:<18} {:>6.2} GiB {:<10} {:<14} tools {:?}", e.label, e.publisher, e.bytes as f64 / GIB as f64, e.quant, e.license, e.tools_hint);
            }
        }
        assert!(fetched.failure.is_none());
        let all = cache.list(32 * GIB).entries;
        assert!(all.iter().all(|e| e.bytes >= MIN_FILE_BYTES && !e.label.to_ascii_lowercase().contains("flux") && !e.label.contains("DSpark")), "no image or draft model");

        let query = std::env::var("HUB_QUERY").unwrap_or_else(|_| "qwen3 4b".into());
        let ram = std::env::var("HUB_RAM_GIB").ok().and_then(|g| g.parse().ok()).unwrap_or(32) * GIB;
        let searched = fetch(API, ram, Some(&query)).await;
        println!("\nsearch {query:?} at {} GiB: {} calls, {} skipped, failure {:?}", ram / GIB, searched.calls, searched.skipped, searched.failure);
        for m in &searched.models {
            println!("  {:<44} {:<18} {:>6.2} GiB {:<10}", m.label, m.publisher, m.bytes as f64 / GIB as f64, m.quant);
        }
        assert!(searched.failure.is_none() && searched.calls <= SEARCH_CALLS);
        // A model id also finds its quantisations, whatever their names.
        if split_repo(&query).is_none() {
            let first = query.split(' ').next().unwrap_or("").to_ascii_lowercase();
            assert!(searched.models.iter().all(|m| m.label.to_ascii_lowercase().contains(&first)), "only what matches");
        }
    }
}
