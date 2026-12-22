//! The folder tools: what an HTTP runner (the built-in model, Ollama, an OpenAI-compatible or an
//! Anthropic server — every runner the app's own tool loop drives) is given to work in the
//! conversation's work folder, as a CLI runner works there with tools of its own.
//!
//! Six tools: `list_files`, `search_files`, `read_file` read; `edit_file`, `write_file`,
//! `run_command` are writes, so the gate follows the conversation's permission mode, as Claude
//! Code does: in the default mode it asks the person about every one of them, with what an edit
//! would change shown as a diff ([`ToolHost::preview`]); in `acceptEdits` the two file edits run
//! unasked and a command is still asked; in `bypassPermissions` (with this computer's grant)
//! nothing is asked; in `plan` the writes are neither offered nor run (`ToolGate::unasked`).
//!
//! **Which conversations.** Only one in the app's own tool loop (`CallPath::Loop` — a CLI runner on
//! the proxy has its own tools, and agents on this computer come only by the proxy) whose start
//! record names a work folder the person chose (a `wks_` workspace). Never the app's default
//! folder: that one was chosen by the app, not handed over for work.
//!
//! **The folder is derived at every list and every call** (S-29), exactly as a CLI runner's is at
//! its spawn: the start record's workspace → [`sandbox::root_for`], which canonicalises the root
//! now and checks it against the origin's allowed folders now. A workspace removed, moved, or
//! turned into a link since the turn began gives no folder, and the call is refused.
//!
//! **Paths.** Every `path` is relative to the folder (an absolute one is taken only when it is
//! inside). It is normalised without touching the disk, then the nearest part of it that exists is
//! canonicalised — following every link — and must be inside the folder; what is left must not
//! exist yet, so a link that points out, or points nowhere, is refused rather than written through.
//! `.git` (in any letter case — macOS and Windows folders ignore it) is never written by
//! `edit_file` or `write_file`. Only regular files are opened: a FIFO, a device or a socket would
//! block a read or never end it. The residual is `sandbox`'s: a same-user process that swaps a
//! component for a link between this check and the write still wins.
//!
//! **Commands.** `run_command` runs `/bin/sh -c` (Windows: `cmd /C`) in the folder with the login
//! shell's `PATH`, no input, without the credentials the app's own environment may hold
//! ([`secret_variable`]), in a process group of its own that is killed whole on timeout, when the
//! call is dropped (the turn was interrupted), and once the command has ended. The control is the
//! person: every command is shown and approved first, unless they chose bypass mode. On macOS it
//! also runs under `sandbox-exec` with [`COMMAND_PROFILE`], a guard against accidents rather than a
//! boundary (what it does and does not stop is in its comment). Windows and Linux have no such
//! guard here (neither is a target).

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use super::{CallPath, GateToken, ToolCaller, ToolChange, ToolError, ToolHost, ToolName, ToolOutcome, ToolSpec};
use crate::runtime::SharedRuntime;

/// The six tools' names, in the order they are offered.
pub(crate) const NAMES: [&str; 6] = ["list_files", "search_files", "read_file", "edit_file", "write_file", "run_command"];

/// Whether `name` is one of the folder tools.
pub(crate) fn is_folder_tool(name: &str) -> bool {
    NAMES.contains(&name)
}

/// Whether `name` is one of the folder tools that only change files — what an edit-tier mode
/// (`acceptEdits`) lets run unasked. `run_command` is not one: a command can do anything.
pub(crate) fn edits_files(name: &str) -> bool {
    matches!(name, "edit_file" | "write_file")
}

/// `run_command`'s own time, as the gate's timeout for it: past the longest `timeout_seconds` a
/// call may ask for, so the command's own timer — which kills the group and says so — fires first.
const COMMAND_TOOL_TIMEOUT: Duration = Duration::from_secs(610);
const COMMAND_DEFAULT_SECONDS: u64 = 120;
const COMMAND_MAX_SECONDS: u64 = 600;
/// What a command's output keeps: its start and its end, which is where errors are.
const OUTPUT_HEAD_BYTES: usize = 4 * 1024;
const OUTPUT_TAIL_BYTES: usize = 12 * 1024;

const LIST_ENTRIES: usize = 400;
const LIST_DEFAULT_DEPTH: u64 = 2;
const SEARCH_MATCHES: usize = 200;
const SEARCH_BYTES: usize = 16 * 1024;
const SEARCH_LINE_CHARS: usize = 300;
const SEARCH_FILE_BYTES: u64 = 1024 * 1024;
/// How many entries one search walks before it stops: a folder with a vendored tree must not make
/// one call take minutes.
const SEARCH_WALK_ENTRIES: usize = 20_000;
const READ_DEFAULT_LINES: u64 = 400;
const READ_MAX_LINES: u64 = 2000;
const READ_BYTES: usize = 24 * 1024;
const READ_LINE_CHARS: usize = 2000;
/// What `read_file` keeps of one line: enough bytes for [`READ_LINE_CHARS`] characters of any
/// width. The rest of a longer line is passed over, never held — a minified file can be one line.
const READ_LINE_KEEP_BYTES: usize = READ_LINE_CHARS * 4 + 4;
/// How much of a file `read_file` goes through in one call, wherever `offset` points: past it, it
/// stops and says so. A call must not read gigabytes to find line two million.
const READ_SCAN_BYTES: u64 = 64 * 1024 * 1024;
/// How many lines before the first change and after the last an approval shows.
const PREVIEW_CONTEXT_LINES: usize = 20;
/// Most a `search_files` glob may be, and how many `*`/`**` it may hold: matching is linear, but
/// each file of a walk pays for it.
const GLOB_CHARS: usize = 256;
const GLOB_WILDCARDS: usize = 8;
/// Most patterns a glob's `{a,b}` groups may expand to.
const GLOB_ALTERNATIVES: usize = 32;
/// How long the output of a command that has ended is still read: a process it left in the
/// background can hold the output open for ever.
const AFTER_EXIT_READ: Duration = Duration::from_secs(2);
/// What `edit_file` loads whole, and what a preview shows whole.
const EDIT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// How much of a file's start decides that it is binary.
const SNIFF_BYTES: usize = 8 * 1024;

/// Folders a walk does not go into: dependencies and build output, large and never the answer.
const SKIP_DIRS: [&str; 10] = [".git", "node_modules", "target", "dist", "build", ".venv", "venv", "__pycache__", ".next", ".gradle"];
/// Hidden names a walk still shows: project files a model needs to see.
const SHOWN_DOTFILES: [&str; 10] = [
    ".gitignore", ".gitattributes", ".github", ".editorconfig", ".env.example", ".nvmrc", ".prettierrc", ".eslintrc",
    ".dockerignore", ".gitlab-ci.yml",
];

/// The tools that work in a conversation's work folder. Holds the runtime, not a folder: the
/// folder is derived at every use.
pub struct FolderTools {
    ctx: SharedRuntime,
}

impl FolderTools {
    pub fn new(ctx: SharedRuntime) -> Arc<FolderTools> {
        Arc::new(FolderTools { ctx })
    }

    /// The canonical work folder `caller` may use now, or `None`: not the tool loop, no chosen
    /// workspace, or one `sandbox::root_for` refuses now.
    pub(crate) async fn folder(&self, caller: &ToolCaller<'_>) -> Option<PathBuf> {
        folder_of(self.ctx.as_ref(), caller).await
    }
}

/// [`FolderTools::folder`] for any runtime.
pub(crate) async fn folder_of(ctx: &dyn crate::runtime::RuntimeContext, caller: &ToolCaller<'_>) -> Option<PathBuf> {
    if caller.path != CallPath::Loop || caller.origin == crate::base::external::EXTERNAL_ORIGIN {
        return None;
    }
    let start = crate::runtime::conversations::load_start(ctx, caller.origin, caller.conversation_id.as_str()).ok()?;
    let workspace = start.workspace()?;
    crate::runtime::sandbox::root_for(ctx, caller.origin, &workspace).await.ok()
}

// ---- a conversation's documents, for the person's eyes

/// The most of a document the conversation window is given: longer ones come cut, and say so.
pub(crate) const DOCUMENT_BYTES: usize = 1024 * 1024;

/// A document as the conversation window's panel shows it.
#[derive(Debug, serde::Serialize)]
pub struct Document {
    pub text: String,
    /// Only the start: the file is longer than [`DOCUMENT_BYTES`].
    pub partial: bool,
}

/// Whether `path` names a document: Markdown or plain text, by its name. The only files
/// [`conversation_document`] reads — not source, not configuration, not a key.
pub(crate) fn is_document(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase();
    [".md", ".markdown", ".mdx", ".txt"].iter().any(|ext| name.len() > ext.len() && name.ends_with(ext))
}

/// The document at `path` in the folder the conversation works in, as it is now — what the panel
/// beside a conversation shows of a file its agent wrote. This is a read for the person, not a
/// tool: nothing a model asks reaches it.
///
/// The folder is the one the conversation's child is started in, derived now as at every spawn
/// ([`sandbox::conversation_cwd`]): its work folder, the app's default folder, or its rule's. The
/// path is resolved as a tool's is ([`locate`]) — inside that folder, whatever links it goes
/// through — and must name a document both as given and as resolved, so a link called `a.md` to
/// something else reads nothing. A failure is a short code, never a path.
pub(crate) async fn conversation_document(
    ctx: &dyn crate::runtime::RuntimeContext,
    origin: &str,
    conversation_id: &str,
    path: &str,
) -> Result<Document, &'static str> {
    if !is_document(path) {
        return Err("not_a_document");
    }
    // A conversation there is, with a start record that reads: one that is missing has no folder —
    // not the default one.
    let start = {
        let storage = ctx.storage().map_err(|_| "document_no_conversation")?;
        crate::runtime::conversations::load_start_strict_in(&storage, origin, conversation_id)
            .map_err(|_| "document_no_conversation")?
            .ok_or("document_no_conversation")?
    };
    let rule = ctx.session_rule(origin, start.context.as_ref());
    let root = crate::runtime::sandbox::conversation_cwd(ctx, origin, start.workspace().as_deref(), &rule).await.map_err(|_| "document_no_folder")?;
    read_document(&root, path)
}

/// [`conversation_document`] in a folder already derived. `root` is canonical.
fn read_document(root: &Path, path: &str) -> Result<Document, &'static str> {
    use std::io::Read;
    if !is_document(path) {
        return Err("not_a_document");
    }
    let at = locate(root, Some(path), false).map_err(|_| "document_outside_folder")?;
    if !at.exists || at.full.is_dir() {
        return Err("document_not_found");
    }
    if !is_document(&at.full.to_string_lossy()) {
        return Err("not_a_document");
    }
    let file = open_regular(&at.full, &at.shown).map_err(|_| "document_not_found")?;
    let mut bytes = Vec::new();
    file.take(DOCUMENT_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| "document_unreadable")?;
    if looks_binary(&bytes[..bytes.len().min(SNIFF_BYTES)]) {
        return Err("document_not_text");
    }
    let partial = bytes.len() > DOCUMENT_BYTES;
    bytes.truncate(DOCUMENT_BYTES);
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => {
            // A cut can land inside a character; anything else that is not UTF-8 is shown as it can be.
            let valid = e.utf8_error().valid_up_to();
            let bytes = e.into_bytes();
            if partial && bytes.len() - valid < 4 {
                String::from_utf8_lossy(&bytes[..valid]).into_owned()
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            }
        }
    };
    Ok(Document { text, partial })
}

/// The six tools as offered. Each is admitted like any host's, so a schema outside the subset
/// would show here in a test rather than be offered unchecked.
pub(crate) fn specs() -> Vec<ToolSpec> {
    let path = |what: &str| json!({ "type": "string", "description": what });
    let tools = [
        (
            "list_files",
            "List files and folders in the work folder as an indented tree (folders end with /). \
             Dependency and build folders (node_modules, target, dist, .git, …) are named but not opened, \
             and most hidden files are left out. Use it first to see how a project is laid out.",
            json!({ "type": "object", "properties": {
                "path": path("Folder to list, relative to the work folder. Default: the work folder itself."),
                "depth": { "type": "integer", "minimum": 1, "maximum": 4, "description": "How many levels to show (1-4). Default 2." }
            }, "additionalProperties": false }),
            false,
        ),
        (
            "search_files",
            "Search the text of files in the work folder, like grep -n. The pattern is plain text, matched \
             exactly (case-sensitive). Returns path:line: text for each matching line. Skips dependency and \
             build folders, binary files and files over 1 MiB. Use it to find where something is defined or used.",
            json!({ "type": "object", "properties": {
                "pattern": { "type": "string", "minLength": 1, "description": "The exact text to find." },
                "path": path("File or folder to search in, relative to the work folder. Default: the whole work folder."),
                "glob": { "type": "string", "description": "Only files whose name matches, e.g. *.rs or src/**/*.{ts,tsx}." }
            }, "required": ["pattern"], "additionalProperties": false }),
            false,
        ),
        (
            "read_file",
            "Read a text file in the work folder, with line numbers. Long files come in pieces: the answer says \
             which lines it shows and the offset to continue from. Read only the parts you need.",
            json!({ "type": "object", "properties": {
                "path": path("File to read, relative to the work folder."),
                "offset": { "type": "integer", "minimum": 1, "description": "First line to show (1-based). Default 1." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "How many lines to show. Default 400." }
            }, "required": ["path"], "additionalProperties": false }),
            false,
        ),
        (
            "edit_file",
            "Change part of an existing file: replace old_text with new_text. old_text must be copied exactly \
             from the file (spaces and indentation included) and must occur exactly once — include a few \
             surrounding lines to make it unique, or set replace_all to change every occurrence. The user \
             may be asked to approve it.",
            json!({ "type": "object", "properties": {
                "path": path("File to change, relative to the work folder."),
                "old_text": { "type": "string", "minLength": 1, "description": "The exact text to replace." },
                "new_text": { "type": "string", "description": "The text to put in its place." },
                "replace_all": { "type": "boolean", "description": "Replace every occurrence. Default false." }
            }, "required": ["path", "old_text", "new_text"], "additionalProperties": false }),
            true,
        ),
        (
            "write_file",
            "Create a file, or replace a whole file, with content. Missing folders are created. Use it for new \
             files; to change part of a file use edit_file. The user may be asked to approve it.",
            json!({ "type": "object", "properties": {
                "path": path("File to write, relative to the work folder."),
                "content": { "type": "string", "description": "The file's whole new content." }
            }, "required": ["path", "content"], "additionalProperties": false }),
            true,
        ),
        (
            "run_command",
            "Run a shell command in the work folder (sh -c on macOS and Linux, cmd /C on Windows) and get its \
             exit code and output (start and end kept when long). No input can be typed. Use it for the \
             project's own build, test and lint commands. Do not start servers or watchers that never end. \
             The user approves each command unless they allowed everything.",
            json!({ "type": "object", "properties": {
                "command": { "type": "string", "minLength": 1, "description": "The command line to run." },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 600, "description": "Stop it after this many seconds. Default 120." }
            }, "required": ["command"], "additionalProperties": false }),
            true,
        ),
    ];
    tools
        .iter()
        .map(|(name, description, schema, write)| {
            let mut spec = ToolSpec::admit(name, description, schema, *write).unwrap_or_else(|why| panic!("folder tool {name}: {why:?}"));
            if *name == "run_command" {
                spec.timeout = COMMAND_TOOL_TIMEOUT;
            }
            spec
        })
        .collect()
}

/// What a model in a conversation with a work folder is told about working there, after the
/// app's own system text. Short: a small local model has a small context. Names the folder by its
/// last component only — the full path says where the person keeps things and helps nothing.
/// `read_only` is plan mode, where the gate offers only the reads: the guide names those and asks
/// for a proposal instead of a change.
pub(crate) fn coding_guide(root: &Path, read_only: bool) -> String {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "the work folder".into());
    let tools = if read_only {
        "list_files, search_files, read_file"
    } else {
        "list_files, search_files, read_file, edit_file, write_file, run_command"
    };
    let mut guide = format!(
        "You are working in the folder \"{name}\". Your tools there: {tools}. Paths are relative to that \
         folder.\n\
         - Look before you change anything: list_files and search_files first, then read_file for only the \
         parts you need. Never guess what a file contains.\n\
         - Make the smallest change that does the job with edit_file. Copy old_text exactly from read_file \
         (without the line numbers), with enough lines to occur once. Use write_file only for new files or \
         full rewrites.\n\
         - After changing code, run the project's own checks or tests with run_command if it has any, and \
         fix what fails.\n\
         - Do not run destructive commands, or long-running ones (servers, watchers), unless asked.\n\
         - Answer in the user's language. Finish by saying what you changed and how you checked it."
    );
    if read_only {
        guide.push_str(
            "\n- Plan mode: you can only read here. Do not try to change files or run commands; propose the \
             changes (which files, what and why) and the person can switch the mode to let you make them.",
        );
    }
    for file in ["AGENTS.md", "CLAUDE.md"] {
        if root.join(file).is_file() {
            guide.push_str(&format!("\n- This folder has {file}: read it first, and follow it."));
            break;
        }
    }
    guide
}

impl ToolHost for FolderTools {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Result<Vec<ToolSpec>, ToolError>> {
        Box::pin(async move { Ok(if self.folder(caller).await.is_some() { specs() } else { Vec::new() }) })
    }

    fn preview<'a>(&'a self, caller: &'a ToolCaller<'a>, name: &'a ToolName, args: &'a Value) -> BoxFuture<'a, Option<ToolChange>> {
        Box::pin(async move {
            let root = self.folder(caller).await?;
            let (name, args) = (name.as_str().to_string(), args.clone());
            tokio::task::spawn_blocking(move || preview(&root, &name, &args)).await.ok().flatten()
        })
    }

    fn call<'a>(
        &'a self,
        _gate: &'a GateToken,
        caller: &'a ToolCaller<'a>,
        name: &'a ToolName,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let Some(root) = self.folder(caller).await else {
                return Ok(failed("This conversation has no usable work folder now, so the folder tools cannot run."));
            };
            let answer = match name.as_str() {
                "run_command" => run_command(&root, &args, crate::runtime::picked::app_data_dir(self.ctx.as_ref())).await,
                other => {
                    let other = other.to_string();
                    tokio::task::spawn_blocking(move || run_file_tool(&root, &other, &args))
                        .await
                        .unwrap_or_else(|_| Err("The tool stopped unexpectedly.".into()))
                }
            };
            Ok(match answer {
                Ok(text) => ToolOutcome { ok: true, text, truncated: false, pictures: Vec::new() },
                Err(why) => failed(&why),
            })
        })
    }
}

fn failed(why: &str) -> ToolOutcome {
    ToolOutcome { ok: false, text: why.to_string(), truncated: false, pictures: Vec::new() }
}

/// One of the five file tools, on a blocking thread. `Err` is a sentence for the model.
fn run_file_tool(root: &Path, name: &str, args: &Value) -> Result<String, String> {
    match name {
        "list_files" => list_files(root, args),
        "search_files" => search_files(root, args),
        "read_file" => read_file(root, args),
        "edit_file" => edit_file(root, args, true).map(|e| e.summary),
        "write_file" => write_file(root, args, true).map(|w| w.summary),
        other => Err(format!("Unknown folder tool: {other}.")),
    }
}

/// What an edit or a write would change, computed exactly as the call would and written nowhere.
///
/// The prompt bounds each text from its start (`permissions::bounded_change`), so a whole file
/// would show an edit at its end as nothing at all: an edit shows the lines around what changes,
/// and so does a write that replaces a file too large to show whole.
fn preview(root: &Path, name: &str, args: &Value) -> Option<ToolChange> {
    match name {
        "edit_file" => edit_file(root, args, false).ok().map(|e| change_window(&e.shown, &e.old, &e.new)),
        "write_file" => write_file(root, args, false).ok().map(|w| match w.old {
            Some(old) if old.len() + w.new.len() > crate::runtime::protocol::MAX_CHANGE_TEXT_BYTES => change_window(&w.shown, &old, &w.new),
            old => ToolChange { label: w.shown, old_text: old, new_text: w.new },
        }),
        _ => None,
    }
}

/// `old` and `new` cut to the lines from [`PREVIEW_CONTEXT_LINES`] before the first line that
/// differs to as many after the last, labelled `path (lines A–B)` with the old file's numbers;
/// both whole, labelled `path`, when that window is the whole of both.
fn change_window(shown: &str, old: &str, new: &str) -> ToolChange {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let most_tail = a.len().min(b.len()) - head;
    let tail = a.iter().rev().zip(b.iter().rev()).take(most_tail).take_while(|(x, y)| x == y).count();
    let start = head.saturating_sub(PREVIEW_CONTEXT_LINES);
    let old_end = (a.len() - tail + PREVIEW_CONTEXT_LINES).min(a.len());
    let new_end = (b.len() - tail + PREVIEW_CONTEXT_LINES).min(b.len());
    if start == 0 && old_end == a.len() && new_end == b.len() {
        return ToolChange { label: shown.to_string(), old_text: Some(old.to_string()), new_text: new.to_string() };
    }
    let label = if old_end <= start + 1 { format!("{shown} (line {})", start + 1) } else { format!("{shown} (lines {}–{old_end})", start + 1) };
    ToolChange { label, old_text: Some(a[start..old_end].concat()), new_text: b[start..new_end].concat() }
}

// ---- arguments

fn text_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn number_arg(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| v.as_u64().or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)))
}

fn flag_arg(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

// ---- paths

/// A path inside the work folder, resolved for one use.
#[derive(Debug)]
struct Located {
    /// Canonical where it exists; its existing part canonical where it does not.
    full: PathBuf,
    /// Relative to the folder, `/`-separated; `.` for the folder itself.
    shown: String,
    exists: bool,
}

/// Resolves `path` (relative to `root`, or absolute inside it) for reading or writing, by the rule
/// in the module's comment. `root` is canonical.
fn locate(root: &Path, path: Option<&str>, write: bool) -> Result<Located, String> {
    let raw = path.map(str::trim).unwrap_or("");
    if raw.contains('\0') {
        return Err("The path contains a NUL character.".into());
    }
    if raw.starts_with('~') {
        return Err(format!("Paths are relative to the work folder; \"~\" is not understood: {raw}. Use a path such as src/main.rs."));
    }
    let given = Path::new(raw);
    let lexical = if given.is_absolute() {
        normalize(given, true).map_err(|_| outside(raw))?
    } else {
        root.join(normalize(given, false).map_err(|_| outside(raw))?)
    };
    // The nearest part that exists — a link counts as existing, so one that points nowhere is not
    // taken for a new file and written through.
    let mut existing = lexical.as_path();
    let mut missing = Vec::new();
    loop {
        if std::fs::symlink_metadata(existing).is_ok() {
            break;
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return Err(outside(raw));
        };
        missing.push(name);
        existing = parent;
    }
    let rest: PathBuf = missing.into_iter().rev().collect();
    let canonical = existing.canonicalize().map_err(|_| format!("{raw} is a link that points nowhere. Use another path."))?;
    if !crate::runtime::sandbox::is_within(&canonical, root) {
        return Err(outside(raw));
    }
    let exists = rest.as_os_str().is_empty();
    let full = if exists { canonical } else { canonical.join(&rest) };
    let relative = full.strip_prefix(root).map_err(|_| outside(raw))?;
    let shown = shown(relative);
    // In any case: on a folder that ignores it (macOS, Windows) `.GIT/hooks` is `.git/hooks`.
    if write && relative.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(".git")) {
        return Err(format!("{shown} is inside .git, which these tools do not change. Use run_command with git if a git operation is needed."));
    }
    Ok(Located { full, shown, exists })
}

/// `path` without `.` and `..`, not touching the disk. A relative path that climbs above where it
/// starts is refused; an absolute one stops at the root, as the OS would.
fn normalize(path: &Path, absolute: bool) -> Result<PathBuf, ()> {
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    if absolute {
                        continue;
                    }
                    return Err(());
                }
                out.pop();
                depth -= 1;
            }
            Component::Normal(name) => {
                out.push(name);
                depth += 1;
            }
        }
    }
    Ok(out)
}

fn outside(raw: &str) -> String {
    format!("{raw} is outside the work folder. Use a path relative to the work folder, such as src/main.rs.")
}

fn shown(relative: &Path) -> String {
    let parts: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

// ---- reading

/// Whether a walk shows this entry: not hidden, or a hidden project file a model needs.
fn visible(name: &str) -> bool {
    !name.starts_with('.') || SHOWN_DOTFILES.contains(&name) || name.starts_with(".eslintrc") || name.starts_with(".prettierrc")
}

/// One folder's entries, folders first, each group by name.
fn entries(dir: &Path) -> Vec<(String, std::fs::FileType)> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, std::fs::FileType)> = read
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?)))
        .filter(|(name, _)| visible(name))
        .collect();
    out.sort_by(|a, b| b.1.is_dir().cmp(&a.1.is_dir()).then_with(|| a.0.cmp(&b.0)));
    out
}

fn list_files(root: &Path, args: &Value) -> Result<String, String> {
    let at = locate(root, text_arg(args, "path"), false)?;
    if !at.exists {
        return Err(format!("{} does not exist. Call list_files without a path to see the work folder.", at.shown));
    }
    if !at.full.is_dir() {
        return Err(format!("{} is a file, not a folder. Use read_file to read it.", at.shown));
    }
    let depth = number_arg(args, "depth").unwrap_or(LIST_DEFAULT_DEPTH).clamp(1, 4) as usize;
    let mut lines = Vec::new();
    let mut cut = false;
    walk_tree(&at.full, 0, depth, &mut lines, &mut cut);
    let mut out = format!("{}/ ({} entries shown)\n", at.shown, lines.len());
    if lines.is_empty() {
        out.push_str("(empty)\n");
    }
    for line in &lines {
        out.push_str(line);
        out.push('\n');
    }
    if cut {
        out.push_str(&format!("… stopped at {LIST_ENTRIES} entries. List a subfolder with path to see more.\n"));
    }
    Ok(out)
}

fn walk_tree(dir: &Path, level: usize, depth: usize, lines: &mut Vec<String>, cut: &mut bool) {
    for (name, kind) in entries(dir) {
        if lines.len() == LIST_ENTRIES {
            *cut = true;
            return;
        }
        let indent = "  ".repeat(level);
        if kind.is_symlink() {
            lines.push(format!("{indent}{name}@"));
        } else if kind.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                lines.push(format!("{indent}{name}/ (not opened)"));
            } else {
                lines.push(format!("{indent}{name}/"));
                if level + 1 < depth {
                    walk_tree(&dir.join(&name), level + 1, depth, lines, cut);
                    if *cut {
                        return;
                    }
                }
            }
        } else {
            lines.push(format!("{indent}{name}"));
        }
    }
}

/// Whether these bytes, a file's start, look binary: a NUL among them.
fn looks_binary(start: &[u8]) -> bool {
    start.contains(&0)
}

fn search_files(root: &Path, args: &Value) -> Result<String, String> {
    let pattern = text_arg(args, "pattern").unwrap_or_default();
    if pattern.is_empty() {
        return Err("pattern is empty. Give the text to find.".into());
    }
    if pattern.contains('\n') {
        return Err("pattern must be one line: search_files matches line by line.".into());
    }
    let glob = text_arg(args, "glob").map(str::trim).filter(|g| !g.is_empty()).map(Glob::new).transpose()?;
    let at = locate(root, text_arg(args, "path"), false)?;
    if !at.exists {
        return Err(format!("{} does not exist. Call list_files to see what is there.", at.shown));
    }
    let mut search = Search { root, pattern, glob, out: String::new(), matches: 0, files: 0, walked: 0, stopped: None };
    if at.full.is_dir() {
        search.dir(&at.full);
    } else {
        regular_only(&at.full, &at.shown)?;
        search.file(&at.full);
    }
    let Search { mut out, matches, files, stopped, .. } = search;
    if matches == 0 && stopped.is_none() {
        return Ok(format!("No matches for \"{pattern}\" in {}.", at.shown));
    }
    match stopped {
        Some(why) => out.push_str(&format!("… stopped: {why}. Narrow the search with path or glob.\n")),
        None => out.push_str(&format!("{matches} matching lines in {files} files.\n")),
    }
    Ok(out)
}

struct Search<'a> {
    root: &'a Path,
    pattern: &'a str,
    glob: Option<Glob>,
    out: String,
    matches: usize,
    files: usize,
    walked: usize,
    stopped: Option<&'static str>,
}

impl Search<'_> {
    fn dir(&mut self, dir: &Path) {
        for (name, kind) in entries(dir) {
            if self.stopped.is_some() {
                return;
            }
            self.walked += 1;
            if self.walked > SEARCH_WALK_ENTRIES {
                self.stopped = Some("too many files to look through");
                return;
            }
            let path = dir.join(&name);
            if kind.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    self.dir(&path);
                }
            } else if kind.is_file() {
                self.file(&path);
            }
        }
    }

    fn file(&mut self, path: &Path) {
        let relative = shown(path.strip_prefix(self.root).unwrap_or(path));
        if let Some(glob) = &self.glob {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let subject = if glob.paths { relative.as_str() } else { name.as_str() };
            if !glob.matches(subject) {
                return;
            }
        }
        // Only regular files: a walk's entry is one, but a named path or a swap may not be.
        let Ok(file) = open_regular(path, &relative) else { return };
        if file.metadata().map(|m| m.len() > SEARCH_FILE_BYTES).unwrap_or(true) {
            return;
        }
        let mut bytes = Vec::new();
        if std::io::Read::read_to_end(&mut std::io::Read::take(file, SEARCH_FILE_BYTES), &mut bytes).is_err() {
            return;
        }
        if looks_binary(&bytes[..bytes.len().min(SNIFF_BYTES)]) {
            return;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut found = false;
        for (index, line) in text.lines().enumerate() {
            if !line.contains(self.pattern) {
                continue;
            }
            if self.matches == SEARCH_MATCHES || self.out.len() >= SEARCH_BYTES {
                self.stopped = Some(if self.matches == SEARCH_MATCHES { "200 matching lines shown" } else { "16 KiB of matches shown" });
                return;
            }
            found = true;
            self.matches += 1;
            let (line, _) = clip_chars(line.trim_end_matches('\r'), SEARCH_LINE_CHARS);
            self.out.push_str(&format!("{relative}:{}: {line}\n", index + 1));
        }
        if found {
            self.files += 1;
        }
    }
}

/// A glob over one name or a `/`-separated path: `*` (not across `/`), `**` (across), `?`, and
/// `{a,b}` groups (not nested). The model writes it, so its size is capped and matching is linear:
/// a set of positions in the pattern stepped over the name once, never a backtracking search.
struct Glob {
    /// Each `{a,b}` choice spelled out.
    alternatives: Vec<Vec<GlobToken>>,
    /// It names a path (holds a `/`), so it is matched against the path from the folder.
    paths: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlobToken {
    Star,
    AnyDepth,
    One,
    Char(char),
}

impl Glob {
    fn new(glob: &str) -> Result<Glob, String> {
        if glob.chars().count() > GLOB_CHARS {
            return Err(format!("glob is longer than {GLOB_CHARS} characters. Use a shorter one, such as *.rs or src/**/*.ts."));
        }
        let wildcards = glob.split("**").map(|part| part.matches('*').count()).sum::<usize>() + glob.matches("**").count();
        if wildcards > GLOB_WILDCARDS {
            return Err(format!("glob has more than {GLOB_WILDCARDS} * or ** in it. Use a simpler one, such as *.rs or src/**/*.ts."));
        }
        Glob::spelled_out(glob, GLOB_ALTERNATIVES)
            .ok_or_else(|| format!("glob's {{a,b}} groups make more than {GLOB_ALTERNATIVES} patterns. Use fewer choices."))
    }

    /// `glob` with each `{a,b}` group spelled out, or `None` past `most` patterns.
    fn spelled_out(glob: &str, most: usize) -> Option<Glob> {
        let mut spelled = vec![glob.to_string()];
        let mut alternatives = Vec::new();
        while let Some(one) = spelled.pop() {
            let group = one.find('{').and_then(|open| one[open..].find('}').map(|close| (open, open + close)));
            let Some((open, close)) = group else {
                alternatives.push(GlobToken::parse(&one));
                continue;
            };
            let (before, inside, after) = (&one[..open], &one[open + 1..close], &one[close + 1..]);
            spelled.extend(inside.split(',').map(|choice| format!("{before}{choice}{after}")));
            if spelled.len() + alternatives.len() > most {
                return None;
            }
        }
        Some(Glob { alternatives, paths: glob.contains('/') })
    }

    fn matches(&self, subject: &str) -> bool {
        let text: Vec<char> = subject.chars().collect();
        self.alternatives.iter().any(|tokens| GlobToken::matches(tokens, &text))
    }
}

impl GlobToken {
    fn parse(glob: &str) -> Vec<GlobToken> {
        let mut tokens = Vec::new();
        let mut chars = glob.chars().peekable();
        while let Some(c) = chars.next() {
            tokens.push(match c {
                '*' if chars.peek() == Some(&'*') => {
                    chars.next();
                    GlobToken::AnyDepth
                }
                '*' => GlobToken::Star,
                '?' => GlobToken::One,
                c => GlobToken::Char(c),
            });
        }
        tokens
    }

    /// Whether `tokens` match all of `text`: the positions the pattern can be at, stepped one
    /// character at a time — `O(pattern × text)` whatever the pattern.
    fn matches(tokens: &[GlobToken], text: &[char]) -> bool {
        // Adds `at` and every position reachable from it without a character: past a `*`, past a
        // `**`, and past `**/` — so `src/**/*.rs` takes `src/main.rs`.
        fn reach(tokens: &[GlobToken], at: usize, set: &mut Vec<bool>) {
            let mut stack = vec![at];
            while let Some(at) = stack.pop() {
                if set[at] {
                    continue;
                }
                set[at] = true;
                match tokens.get(at) {
                    Some(GlobToken::Star) => stack.push(at + 1),
                    Some(GlobToken::AnyDepth) => {
                        stack.push(at + 1);
                        if tokens.get(at + 1) == Some(&GlobToken::Char('/')) {
                            stack.push(at + 2);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut now = vec![false; tokens.len() + 1];
        reach(tokens, 0, &mut now);
        for &c in text {
            let mut next = vec![false; tokens.len() + 1];
            for at in (0..tokens.len()).filter(|&at| now[at]) {
                match tokens[at] {
                    GlobToken::Star if c != '/' => reach(tokens, at, &mut next),
                    GlobToken::AnyDepth => reach(tokens, at, &mut next),
                    GlobToken::One if c != '/' => reach(tokens, at + 1, &mut next),
                    GlobToken::Char(want) if want == c => reach(tokens, at + 1, &mut next),
                    _ => {}
                }
            }
            if !next.contains(&true) {
                return false;
            }
            now = next;
        }
        now[tokens.len()]
    }
}

/// Whether `glob` matches `subject`, uncapped: for the tests of the matcher itself.
#[cfg(test)]
fn glob_matches(glob: &str, subject: &str) -> bool {
    Glob::spelled_out(glob, usize::MAX).is_some_and(|g| g.matches(subject))
}

fn read_file(root: &Path, args: &Value) -> Result<String, String> {
    read_file_within(root, args, READ_SCAN_BYTES)
}

/// [`read_file`], going through at most `scan` bytes of the file.
fn read_file_within(root: &Path, args: &Value, scan: u64) -> Result<String, String> {
    use std::io::Read;
    let at = locate(root, text_arg(args, "path"), false)?;
    if !at.exists {
        return Err(format!("{} does not exist. Use list_files or search_files to find the file.", at.shown));
    }
    if at.full.is_dir() {
        return Err(format!("{} is a folder. Use list_files to see what is in it.", at.shown));
    }
    let file = open_regular(&at.full, &at.shown)?;
    let mut reader = std::io::BufReader::new(file);
    let mut start = Vec::new();
    reader.by_ref().take(SNIFF_BYTES.min(scan as usize) as u64).read_to_end(&mut start).map_err(|e| format!("{} could not be read: {e}", at.shown))?;
    if looks_binary(&start) {
        return Err(format!("{} is a binary file, which read_file does not show.", at.shown));
    }
    let mut reader = std::io::Cursor::new(start).chain(reader);
    let offset = number_arg(args, "offset").unwrap_or(1).max(1);
    let limit = number_arg(args, "limit").unwrap_or(READ_DEFAULT_LINES).clamp(1, READ_MAX_LINES);
    let mut out = String::new();
    let mut last_shown = 0u64;
    let scanned = scan_lines(&mut reader, scan, |number, kept, cut| {
        if number < offset || number >= offset + limit || out.len() >= READ_BYTES {
            return;
        }
        let text = String::from_utf8_lossy(kept);
        let (mut text, clipped) = clip_chars(text.trim_end_matches(['\n', '\r']), READ_LINE_CHARS);
        if cut && !clipped {
            text.push('…');
        }
        out.push_str(&format!("{number:>6}│{text}\n"));
        last_shown = number;
    })
    .map_err(|e| format!("{} could not be read: {e}", at.shown))?;
    let Scanned { lines: total, stopped } = scanned;
    let total_text = if stopped { format!("at least {total}") } else { total.to_string() };
    let scan_text = size_text(scan);
    if last_shown == 0 {
        return if stopped {
            Err(format!(
                "{} is larger than {scan_text}, and read_file goes through only its first {scan_text} ({total} lines); \
                 offset {offset} is past them. Use run_command (such as sed -n or tail) for later parts.",
                at.shown
            ))
        } else if total == 0 {
            Ok(format!("{} is empty.", at.shown))
        } else {
            Err(format!("{} has only {total_text} lines; offset {offset} is past the end.", at.shown))
        };
    }
    if last_shown < total {
        out.push_str(&format!("(Lines {offset}–{last_shown} of {total_text}. Call read_file with offset={} to read on.)\n", last_shown + 1));
    } else if stopped {
        out.push_str(&format!(
            "(Lines {offset}–{last_shown}. read_file goes through only a file's first {scan_text}; use run_command (such as sed -n or tail) for the rest.)\n"
        ));
    } else {
        out.push_str(&format!("(Lines {offset}–{last_shown} of {total_text}; end of file.)\n"));
    }
    Ok(out)
}

/// What [`scan_lines`] went through.
#[derive(Debug, PartialEq, Eq)]
struct Scanned {
    lines: u64,
    /// It stopped at its byte limit with more of the file left.
    stopped: bool,
}

/// Goes through `reader` line by line, at most `scan` bytes in all, handing `each` the line's
/// number (from 1), at most [`READ_LINE_KEEP_BYTES`] of its bytes, and whether more were passed
/// over. Memory stays bounded however long a line is. A line cut by the limit still counts.
fn scan_lines(reader: &mut impl std::io::BufRead, scan: u64, mut each: impl FnMut(u64, &[u8], bool)) -> std::io::Result<Scanned> {
    let (mut lines, mut read) = (0u64, 0u64);
    let mut line: Vec<u8> = Vec::new();
    let (mut pending, mut cut) = (false, false);
    let stopped = loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            break false;
        }
        if read == scan {
            break true;
        }
        let room = usize::try_from(scan - read).unwrap_or(usize::MAX);
        let chunk = &chunk[..chunk.len().min(room)];
        let (taken, ended) = match chunk.iter().position(|b| *b == b'\n') {
            Some(at) => (at + 1, true),
            None => (chunk.len(), false),
        };
        let keep = READ_LINE_KEEP_BYTES.saturating_sub(line.len()).min(taken);
        line.extend_from_slice(&chunk[..keep]);
        cut |= keep < taken;
        pending = true;
        reader.consume(taken);
        read += taken as u64;
        if ended {
            lines += 1;
            each(lines, &line, cut);
            line.clear();
            (pending, cut) = (false, false);
        }
    };
    if pending {
        lines += 1;
        each(lines, &line, cut || stopped);
    }
    Ok(Scanned { lines, stopped })
}

/// A byte count as a person reads it: whole MiB, or bytes below one.
fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 { format!("{} MiB", bytes / (1024 * 1024)) } else { format!("{bytes} bytes") }
}

/// Refuses what is not a regular file: a FIFO waits for a writer, a device can be endless.
fn regular_only(path: &Path, shown: &str) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(meta) if meta.is_dir() => Err(format!("{shown} is a folder, not a file.")),
        Ok(_) => Err(not_regular(shown)),
        Err(e) => Err(format!("{shown} could not be read: {e}")),
    }
}

fn not_regular(shown: &str) -> String {
    format!("{shown} is not a regular file (a pipe, device or socket), which these tools do not open.")
}

/// Opens `path` for reading when it is a regular file: checked before it is opened (opening a FIFO
/// waits for a writer), and again on what was opened — on Unix opened without waiting
/// (`O_NONBLOCK`, which changes nothing for a regular file), so a swap in between is caught too.
fn open_regular(path: &Path, shown: &str) -> Result<std::fs::File, String> {
    regular_only(path, shown)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| format!("{shown} could not be opened: {e}"))?;
    if !file.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return Err(not_regular(shown));
    }
    Ok(file)
}

/// Writes `bytes` as the whole of `path`, a regular file or a new one — checked as
/// [`open_regular`] does, and emptied only once what was opened is known to be one.
fn write_regular(path: &Path, bytes: &[u8], shown: &str) -> Result<(), String> {
    use std::io::Write;
    if std::fs::symlink_metadata(path).is_ok() {
        regular_only(path, shown)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let written = |e: std::io::Error| format!("{shown} could not be written: {e}");
    let mut file = options.open(path).map_err(written)?;
    if !file.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return Err(not_regular(shown));
    }
    file.set_len(0).map_err(written)?;
    file.write_all(bytes).map_err(written)
}

fn clip_chars(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((at, _)) => (format!("{}…", &text[..at]), true),
        None => (text.to_string(), false),
    }
}

// ---- writing

/// An edit worked out: the file's text before and after.
#[derive(Debug)]
struct Edit {
    shown: String,
    old: String,
    new: String,
    summary: String,
}

/// `edit_file`: works the edit out, and writes it when `apply` — the preview runs the very same
/// code with `apply` false, so what the person is shown is what the call would write.
fn edit_file(root: &Path, args: &Value, apply: bool) -> Result<Edit, String> {
    let at = locate(root, text_arg(args, "path"), true)?;
    if !at.exists {
        return Err(format!("{} does not exist. Use write_file to create a new file.", at.shown));
    }
    regular_only(&at.full, &at.shown)?;
    let old = read_text(&at)?;
    let mut find = text_arg(args, "old_text").unwrap_or_default().to_string();
    let mut replace = text_arg(args, "new_text").unwrap_or_default().to_string();
    if find.is_empty() {
        return Err("old_text is empty. Copy the exact text to replace from read_file.".into());
    }
    if find == replace {
        return Err("old_text and new_text are the same, so nothing would change.".into());
    }
    let mut count = old.matches(find.as_str()).count();
    // A file with Windows line ends, and text written with plain ones: match it as the file has it.
    if count == 0 && old.contains("\r\n") && find.contains('\n') && !find.contains("\r\n") {
        let crlf = |s: &str| s.replace('\n', "\r\n");
        let (f, r) = (crlf(&find), crlf(&replace));
        count = old.matches(f.as_str()).count();
        if count > 0 {
            (find, replace) = (f, r);
        }
    }
    let all = flag_arg(args, "replace_all");
    if count == 0 {
        return Err(format!(
            "old_text was not found in {}. Read the file again with read_file and copy the text exactly, \
             with the same spaces and indentation and without the line numbers.",
            at.shown
        ));
    }
    if count > 1 && !all {
        return Err(format!(
            "old_text occurs {count} times in {}. Include more of the surrounding lines so it occurs once, \
             or set replace_all to true to change all {count}.",
            at.shown
        ));
    }
    let new = if all { old.replace(find.as_str(), &replace) } else { old.replacen(find.as_str(), &replace, 1) };
    if apply {
        write_regular(&at.full, new.as_bytes(), &at.shown)?;
    }
    let summary = format!("Edited {}: replaced {count} occurrence{}.", at.shown, if count == 1 { "" } else { "s" });
    Ok(Edit { shown: at.shown, old, new, summary })
}

/// A write worked out: the file's text before (`None` when it is new) and after.
#[derive(Debug)]
struct Write {
    shown: String,
    old: Option<String>,
    new: String,
    summary: String,
}

/// `write_file`, computed and — when `apply` — written. See [`edit_file`].
fn write_file(root: &Path, args: &Value, apply: bool) -> Result<Write, String> {
    let at = locate(root, text_arg(args, "path"), true)?;
    if at.shown == "." {
        return Err("path names the work folder itself. Give a file path, such as docs/todo.txt.".into());
    }
    let new = text_arg(args, "content").unwrap_or_default().to_string();
    let old = if at.exists {
        regular_only(&at.full, &at.shown)?;
        // An existing file that cannot be shown as text is not replaced blind.
        Some(read_text(&at)?)
    } else {
        None
    };
    if apply {
        if let Some(parent) = at.full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("The folder for {} could not be made: {e}", at.shown))?;
        }
        write_regular(&at.full, new.as_bytes(), &at.shown)?;
    }
    let lines = new.lines().count();
    let summary = format!("{} {} ({lines} lines).", if old.is_some() { "Replaced" } else { "Created" }, at.shown);
    Ok(Write { shown: at.shown, old, new, summary })
}

/// An existing file's whole text, for an edit: at most [`EDIT_FILE_BYTES`], UTF-8, not binary —
/// rewriting anything else through a lossy conversion would damage it.
fn read_text(at: &Located) -> Result<String, String> {
    use std::io::Read;
    let file = open_regular(&at.full, &at.shown)?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    if size > EDIT_FILE_BYTES {
        return Err(format!("{} is {} MiB, too large to change with these tools. Use run_command for it.", at.shown, size / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    file.take(EDIT_FILE_BYTES).read_to_end(&mut bytes).map_err(|e| format!("{} could not be read: {e}", at.shown))?;
    if looks_binary(&bytes[..bytes.len().min(SNIFF_BYTES)]) {
        return Err(format!("{} is a binary file, which these tools do not change.", at.shown));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text, which these tools do not change.", at.shown))
}

// ---- commands

/// `sandbox-exec`, which ships with macOS.
#[cfg(target_os = "macos")]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// What a command may do on macOS (`sandbox-exec -p`): **a guard against accidents, not a security
/// boundary.** The control is the person, who is shown every command and approves it (unless they
/// chose bypass mode); this catches what an approved command does by mistake.
///
/// Every path comes in as a parameter (`-D`), never formatted into the text, so no folder name can
/// change a rule. `WORK` is the work folder, `TMP` the app's temporary folder, `HOME` the home
/// folder, `APPDATA` the app's data folder — all canonical, as the sandbox matches resolved paths.
/// The last matching rule wins, so the denies come after the writes they cut into.
///
/// What it stops: writes anywhere but the work folder, the temporary folders, `/dev` and the
/// caches package managers and build tools keep under home; and reading or writing the files
/// and folders that hold credentials — SSH, GPG, the keychains, cloud and registry logins, other
/// agents' logins — and the app's own data.
///
/// What it does not stop: an approved command can still ask other processes to act for it
/// (`open`, `osascript`, `launchctl`, a running daemon), which this sandbox does not follow; the
/// network stays open (builds fetch packages); and the caches it may write can hold code that runs
/// later, outside it (a package in `~/.cargo` or `~/.npm`). Nor do the file tools' `.git` refusal
/// carry over: a command may run `git init` or `git config`, and so may change `.git`.
pub(crate) const COMMAND_PROFILE: &str = concat!(
    "(version 1)\n",
    "(allow default)\n",
    "(deny file-write*)\n",
    "(allow file-write*\n",
    " (subpath (param \"WORK\"))\n",
    " (subpath (param \"TMP\"))\n",
    " (subpath \"/private/tmp\")\n",
    " (subpath \"/private/var/folders\")\n",
    " (subpath \"/dev\")\n",
    " (subpath (string-append (param \"HOME\") \"/.cargo\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.rustup\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.npm\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.yarn\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.pnpm-store\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.bun\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.deno\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.cache\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.gradle\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.m2\"))\n",
    " (subpath (string-append (param \"HOME\") \"/Library/Caches\")))\n",
    "(deny file-read* file-write*\n",
    " (subpath (string-append (param \"HOME\") \"/.ssh\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.gnupg\"))\n",
    " (subpath (string-append (param \"HOME\") \"/Library/Keychains\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.aws\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.azure\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.config/gcloud\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.kube\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.docker\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.config/gh\"))\n",
    " (literal (string-append (param \"HOME\") \"/.git-credentials\"))\n",
    " (literal (string-append (param \"HOME\") \"/.netrc\"))\n",
    " (literal (string-append (param \"HOME\") \"/.npmrc\"))\n",
    " (literal (string-append (param \"HOME\") \"/.pypirc\"))\n",
    " (literal (string-append (param \"HOME\") \"/.cache/huggingface/token\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.password-store\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.claude\"))\n",
    " (subpath (string-append (param \"HOME\") \"/.codex\"))\n",
    " (subpath (string-append (param \"HOME\") \"/Library/Application Support/Claude\"))\n",
    " (subpath (param \"APPDATA\")))\n",
);

/// Whether a variable of the app's own environment is a credential a command must not inherit:
/// a key, token, secret or password by its name, and every vendor's and cloud's variables an
/// agent CLI is pointed with (`accounts::inherited_vendor_variable` — `ANTHROPIC_*`, `OPENAI_*`,
/// `AWS_*`, `GOOGLE_*` …). The app's own children get theirs set on their command, never in its
/// environment, so these are what the app was started with.
fn secret_variable(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    crate::runtime::accounts::environment::credential_key(&upper)
        || crate::runtime::accounts::inherited_vendor_variable(&upper)
        || ["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_PASSWD", "_CREDENTIALS"].iter().any(|end| upper.ends_with(end))
        || matches!(upper.as_str(), "GH_TOKEN" | "GITHUB_TOKEN" | "GOOGLE_APPLICATION_CREDENTIALS" | "NPM_TOKEN")
}

/// Takes from `command` every variable among `names` that [`secret_variable`] names. A name that
/// is not text cannot be judged, and goes too.
fn strip_secrets(command: &mut tokio::process::Command, names: impl Iterator<Item = std::ffi::OsString>) {
    for name in names {
        if name.to_str().is_none_or(secret_variable) {
            command.env_remove(&name);
        }
    }
}

/// `NAME=path`, for `sandbox-exec -D`.
#[cfg(target_os = "macos")]
fn param(name: &str, path: &Path) -> std::ffi::OsString {
    let mut out = std::ffi::OsString::from(format!("{name}="));
    out.push(path);
    out
}

/// The command line that runs `line` in `root`: under `sandbox-exec` on macOS.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn command_for(root: &Path, line: &str, app_data: Option<PathBuf>) -> Result<tokio::process::Command, String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        #[allow(deprecated)]
        let home = std::env::home_dir().and_then(|h| h.canonicalize().ok()).ok_or("The command was not run: the home folder could not be found.")?;
        let tmp = std::env::temp_dir().canonicalize().unwrap_or_else(|_| PathBuf::from("/private/tmp"));
        // No data folder to hide: the keychains' folder again, which is hidden anyway.
        let app_data = app_data.unwrap_or_else(|| home.join("Library/Keychains"));
        let mut command = tokio::process::Command::new(SANDBOX_EXEC);
        command
            .arg("-D")
            .arg(param("WORK", root))
            .arg("-D")
            .arg(param("TMP", &tmp))
            .arg("-D")
            .arg(param("HOME", &home))
            .arg("-D")
            .arg(param("APPDATA", &app_data))
            .args(["-p", COMMAND_PROFILE])
            .args(["/bin/sh", "-c", line]);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", line]);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("cmd");
        command.arg("/C").arg(line);
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    };
    command
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Nothing can be typed, so nothing should wait to be: no pager, no credential prompt.
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .kill_on_drop(true);
    strip_secrets(&mut command, std::env::vars_os().map(|(name, _)| name));
    #[cfg(unix)]
    command.process_group(0);
    Ok(command)
}

/// The output a command printed, both streams as they arrived: its start and its end.
#[derive(Default)]
struct Captured {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
}

impl Captured {
    fn push(&mut self, mut chunk: &[u8]) {
        self.total += chunk.len();
        let room = OUTPUT_HEAD_BYTES.saturating_sub(self.head.len());
        let into_head = room.min(chunk.len());
        self.head.extend_from_slice(&chunk[..into_head]);
        chunk = &chunk[into_head..];
        self.tail.extend_from_slice(chunk);
        if self.tail.len() > OUTPUT_TAIL_BYTES {
            let extra = self.tail.len() - OUTPUT_TAIL_BYTES;
            self.tail.drain(..extra);
        }
    }

    fn text(&self) -> String {
        if self.total == 0 {
            return "(no output)".into();
        }
        let cut = self.total - self.head.len() - self.tail.len();
        let mut out = String::from_utf8_lossy(&self.head).into_owned();
        if cut > 0 {
            out.push_str(&format!("\n… {cut} bytes cut …\n"));
        }
        out.push_str(&String::from_utf8_lossy(&self.tail));
        out
    }
}

/// The command's process group, killed whole when dropped — so a call that is dropped (the turn
/// was interrupted) or out of time leaves nothing of it running.
struct Group(Option<u32>);

impl Group {
    /// After the command has ended: kills what is left of its group, and says whether anything
    /// was. Afterwards the group is not killed again — its id could be reused.
    fn stop_if_running(&mut self) -> bool {
        let Some(pid) = self.0.take() else { return false };
        #[cfg(unix)]
        {
            // Signal 0 asks only whether the group has a member left.
            let running = unsafe { libc::killpg(pid as libc::pid_t, 0) } == 0;
            if running {
                crate::runtime::transports::util::kill_process_group(pid);
            }
            running
        }
        // Windows walks a tree by parent, and the parent has ended: nothing to find.
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            crate::runtime::transports::util::kill_process_group(pid);
        }
    }
}

async fn pump(stream: Option<impl tokio::io::AsyncRead + Unpin>, captured: &Mutex<Captured>) {
    use tokio::io::AsyncReadExt;
    let Some(mut stream) = stream else { return };
    let mut buf = vec![0u8; 8192];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            return;
        }
        if let Ok(mut captured) = captured.lock() {
            captured.push(&buf[..n]);
        }
    }
}

async fn run_command(root: &Path, args: &Value, app_data: Option<PathBuf>) -> Result<String, String> {
    let line = text_arg(args, "command").unwrap_or_default().trim();
    if line.is_empty() {
        return Err("command is empty.".into());
    }
    let seconds = number_arg(args, "timeout_seconds").unwrap_or(COMMAND_DEFAULT_SECONDS).clamp(1, COMMAND_MAX_SECONDS);
    let mut command = command_for(root, line, app_data)?;
    // The login shell's PATH, as CLI runners get it (a GUI app's own is the bare system one). The
    // first ask starts a shell, so off the async threads.
    if let Ok(Some(path)) = tokio::task::spawn_blocking(crate::runtime::shellenv::login_path).await {
        command.env("PATH", path);
    }
    let mut child = command.spawn().map_err(|e| format!("The command could not be started: {e}"))?;
    let mut group = Group(child.id());
    let captured = Mutex::new(Captured::default());
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let pumps = async {
        tokio::join!(pump(stdout, &captured), pump(stderr, &captured));
    };
    tokio::pin!(pumps);
    // Whether both streams reached their end. Polled only until they do.
    let mut read_all = false;
    let waited = tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            tokio::select! {
                status = child.wait() => return status,
                () = &mut pumps, if !read_all => read_all = true,
            }
        }
    })
    .await;
    let status = match waited {
        Err(_) => {
            drop(group);
            let output = captured.lock().map(|c| c.text()).unwrap_or_default();
            return Ok(format!(
                "Timed out after {seconds} s; the command and the processes it started in its process group were stopped.\nOutput so far:\n{output}"
            ));
        }
        Ok(Err(e)) => return Err(format!("The command could not be waited for: {e}")),
        Ok(Ok(status)) => status,
    };
    // The shell has ended. What it left in the background may still write, or hold the output open
    // for ever: read on a little, then stop the group and stop reading.
    if !read_all {
        read_all = tokio::time::timeout(AFTER_EXIT_READ, &mut pumps).await.is_ok();
    }
    let lingered = group.stop_if_running();
    if !read_all {
        // The stop closed what the group held open; what is still open is held by a process that
        // left the group (`setsid`, a daemon), which nothing here stops.
        read_all = tokio::time::timeout(Duration::from_millis(500), &mut pumps).await.is_ok();
    }
    let after_exit = if !read_all {
        "\nA process it started kept running in the background, outside the command's process group, so it was not stopped; \
         its output after the command ended was not read."
    } else if lingered {
        "\nA process it started was still running after the command ended; it was stopped."
    } else {
        ""
    };
    let output = captured.lock().map(|c| c.text()).unwrap_or_default();
    let code = match status.code() {
        Some(code) => format!("Exit code: {code}"),
        None => "Ended by a signal (no exit code).".to_string(),
    };
    Ok(format!("{code}{after_exit}\n{output}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A work folder with a small project in it, canonical as `root_for` hands it over.
    fn project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(dir.path().join("proj")).expect("proj");
        let root = dir.path().join("proj").canonicalize().expect("canonical");
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        fs::write(root.join("src/deep/lib.rs"), "pub fn hello() {}\n").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "hello\n").unwrap();
        fs::write(root.join(".gitignore"), "target\n").unwrap();
        fs::write(root.join(".secret"), "hello\n").unwrap();
        fs::write(root.join("README.md"), "# hello\n").unwrap();
        (dir, root)
    }

    #[test]
    fn the_six_tools_are_admitted_with_their_kinds() {
        let specs = specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, NAMES);
        for spec in &specs {
            assert_eq!(spec.write, matches!(spec.name.as_str(), "edit_file" | "write_file" | "run_command"), "{}", spec.name.as_str());
            assert!(spec.description.len() <= super::super::limits::DESCRIPTION_BYTES);
        }
        assert_eq!(specs[5].timeout, COMMAND_TOOL_TIMEOUT);
        assert_eq!(specs[0].timeout, super::super::limits::TOOL_TIMEOUT);
    }

    #[test]
    fn the_guide_is_short_names_the_folder_only_and_points_at_agents_md() {
        let (_dir, root) = project();
        let guide = coding_guide(&root, false);
        assert!(guide.contains("\"proj\"") && !guide.contains(&root.display().to_string()), "{guide}");
        assert!(guide.len() < 1300, "{}", guide.len());
        assert!(!guide.contains("AGENTS.md") && !guide.contains("Plan mode"));
        fs::write(root.join("AGENTS.md"), "x").unwrap();
        assert!(coding_guide(&root, false).contains("This folder has AGENTS.md: read it first"));
    }

    /// Plan mode: the guide names only the reads the gate offers, and asks for a proposal.
    #[test]
    fn the_plan_mode_guide_names_the_reads_and_asks_for_a_proposal() {
        let (_dir, root) = project();
        let guide = coding_guide(&root, true);
        assert!(guide.contains("Your tools there: list_files, search_files, read_file."), "{guide}");
        assert!(guide.contains("Plan mode: you can only read here."), "{guide}");
        assert!(guide.len() < 1500, "{}", guide.len());
    }

    #[test]
    fn only_the_two_file_edits_are_edits() {
        let edits: Vec<&str> = NAMES.into_iter().filter(|name| edits_files(name)).collect();
        assert_eq!(edits, ["edit_file", "write_file"]);
    }

    #[test]
    fn a_path_that_leaves_the_folder_is_refused() {
        let (dir, root) = project();
        fs::write(dir.path().join("outside.txt"), "secret").unwrap();
        for path in ["../outside.txt", "src/../../outside.txt", "~/x", "/etc/passwd"] {
            let err = locate(&root, Some(path), false).expect_err(path);
            assert!(err.contains("outside the work folder") || err.contains("relative to the work folder"), "{path}: {err}");
        }
        let absolute = dir.path().join("outside.txt").display().to_string();
        assert!(locate(&root, Some(&absolute), false).is_err());
        // Inside, however spelled.
        let inside = locate(&root, Some(&root.join("src/./main.rs").display().to_string()), false).unwrap();
        assert_eq!((inside.shown.as_str(), inside.exists), ("src/main.rs", true));
        assert_eq!(locate(&root, Some("src/deep/../main.rs"), false).unwrap().shown, "src/main.rs");
        assert_eq!(locate(&root, None, false).unwrap().shown, ".");
        let new = locate(&root, Some("src/new/file.rs"), true).unwrap();
        assert_eq!((new.shown.as_str(), new.exists), ("src/new/file.rs", false));
        // `.git` is never written.
        assert!(locate(&root, Some(".git/config"), true).unwrap_err().contains(".git"));
        assert!(locate(&root, Some(".git/config"), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_points_out_or_nowhere_is_refused() {
        let (dir, root) = project();
        fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        fs::write(dir.path().join("elsewhere/secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), root.join("out")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere/secret.txt"), root.join("secret.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing.txt"), root.join("dangling.txt")).unwrap();
        std::os::unix::fs::symlink(root.join("src/main.rs"), root.join("inside.rs")).unwrap();
        assert!(locate(&root, Some("out/secret.txt"), false).is_err());
        assert!(locate(&root, Some("out/new.txt"), true).is_err());
        assert!(locate(&root, Some("secret.txt"), false).is_err());
        assert!(locate(&root, Some("dangling.txt"), true).is_err(), "not written through");
        assert!(read_file(&root, &json!({ "path": "secret.txt" })).is_err());
        assert!(write_file(&root, &json!({ "path": "dangling.txt", "content": "x" }), true).is_err());
        assert!(!dir.path().join("missing.txt").exists());
        // A link that stays inside is followed.
        assert_eq!(locate(&root, Some("inside.rs"), false).unwrap().shown, "src/main.rs");
    }

    #[test]
    fn an_edit_needs_old_text_exactly_once() {
        let (_dir, root) = project();
        fs::write(root.join("a.txt"), "one\ntwo\ntwo\n").unwrap();
        let missing = edit_file(&root, &json!({ "path": "a.txt", "old_text": "three", "new_text": "x" }), true).err().unwrap();
        assert!(missing.contains("not found"), "{missing}");
        let twice = edit_file(&root, &json!({ "path": "a.txt", "old_text": "two", "new_text": "x" }), true).err().unwrap();
        assert!(twice.contains("occurs 2 times"), "{twice}");
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\ntwo\ntwo\n", "nothing written");

        // The preview is the edit, written nowhere.
        let args = json!({ "path": "a.txt", "old_text": "one\n", "new_text": "ONE\n" });
        let change = preview(&root, "edit_file", &args).expect("a change");
        assert_eq!(change, ToolChange { label: "a.txt".into(), old_text: Some("one\ntwo\ntwo\n".into()), new_text: "ONE\ntwo\ntwo\n".into() });
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\ntwo\ntwo\n");

        assert_eq!(edit_file(&root, &args, true).map(|e| e.summary).unwrap(), "Edited a.txt: replaced 1 occurrence.");
        let all = json!({ "path": "a.txt", "old_text": "two", "new_text": "2", "replace_all": true });
        assert!(edit_file(&root, &all, true).is_ok());
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "ONE\n2\n2\n");

        // Windows line ends match text written with plain ones.
        fs::write(root.join("w.txt"), "a\r\nb\r\n").unwrap();
        assert!(edit_file(&root, &json!({ "path": "w.txt", "old_text": "a\nb", "new_text": "a\nc" }), true).is_ok());
        assert_eq!(fs::read_to_string(root.join("w.txt")).unwrap(), "a\r\nc\r\n");
        assert!(edit_file(&root, &json!({ "path": "nope.txt", "old_text": "a", "new_text": "b" }), true).unwrap_err().contains("write_file"));
    }

    #[test]
    fn a_write_makes_its_folders_and_shows_what_it_replaces() {
        let (_dir, root) = project();
        let args = json!({ "path": "docs/new/guide.md", "content": "# Guide\n" });
        let change = preview(&root, "write_file", &args).unwrap();
        assert_eq!((change.label.as_str(), change.old_text.as_deref()), ("docs/new/guide.md", None));
        assert!(!root.join("docs").exists(), "a preview writes nothing");
        assert_eq!(write_file(&root, &args, true).map(|w| w.summary).unwrap(), "Created docs/new/guide.md (1 lines).");
        assert_eq!(fs::read_to_string(root.join("docs/new/guide.md")).unwrap(), "# Guide\n");
        let again = preview(&root, "write_file", &json!({ "path": "docs/new/guide.md", "content": "x" })).unwrap();
        assert_eq!(again.old_text.as_deref(), Some("# Guide\n"));
        assert!(write_file(&root, &json!({ "path": "src", "content": "x" }), true).is_err(), "a folder is not replaced");
        assert!(write_file(&root, &json!({ "path": ".git/HEAD", "content": "x" }), true).is_err());
    }

    #[test]
    fn a_document_is_read_whole_from_inside_the_folder_and_nothing_else_is() {
        let (_dir, root) = project();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/plan.md"), "# 계획\n\n본문\n").unwrap();
        fs::write(root.join("PLAIN.TXT"), "as typed").unwrap();
        // By a relative path, and by the absolute one a CLI agent names.
        let read = read_document(&root, "docs/plan.md").unwrap();
        assert_eq!((read.text.as_str(), read.partial), ("# 계획\n\n본문\n", false));
        assert_eq!(read_document(&root, &root.join("docs/plan.md").display().to_string()).unwrap().text, "# 계획\n\n본문\n");
        assert_eq!(read_document(&root, "PLAIN.TXT").unwrap().text, "as typed");
        // Not a document by its name: source, configuration, a name that only starts like one.
        for path in ["src/main.rs", "README.md.bak", ".env", "md", ".md", "docs"] {
            assert_eq!(read_document(&root, path).unwrap_err(), "not_a_document", "{path}");
        }
        assert_eq!(read_document(&root, "docs/none.md").unwrap_err(), "document_not_found");
        fs::create_dir_all(root.join("folder.md")).unwrap();
        assert_eq!(read_document(&root, "folder.md").unwrap_err(), "document_not_found");
        // Outside the folder, however it is spelled.
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().canonicalize().unwrap().join("secret.md");
        fs::write(&secret, "no").unwrap();
        for path in ["../secret.md", "docs/../../secret.md", "~/secret.md", &secret.display().to_string()] {
            assert_eq!(read_document(&root, path).unwrap_err(), "document_outside_folder", "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_called_a_document_reads_only_a_document_inside_the_folder() {
        let (_dir, root) = project();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().canonicalize().unwrap().join("secret.md");
        fs::write(&secret, "no").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("out.md")).unwrap();
        assert_eq!(read_document(&root, "out.md").unwrap_err(), "document_outside_folder");
        // Inside the folder, but not a document: the name of the link does not make it one.
        std::os::unix::fs::symlink(root.join("src/main.rs"), root.join("code.md")).unwrap();
        assert_eq!(read_document(&root, "code.md").unwrap_err(), "not_a_document");
        fs::write(root.join("real.txt"), "yes").unwrap();
        std::os::unix::fs::symlink(root.join("real.txt"), root.join("alias.md")).unwrap();
        assert_eq!(read_document(&root, "alias.md").unwrap().text, "yes");
    }

    #[test]
    fn a_long_document_comes_cut_at_a_character_and_a_binary_one_not_at_all() {
        let (_dir, root) = project();
        // Three bytes a character, so the cut lands inside one.
        let long = "가".repeat(DOCUMENT_BYTES / 3 + 10);
        fs::write(root.join("long.md"), &long).unwrap();
        let read = read_document(&root, "long.md").unwrap();
        assert!(read.partial);
        assert!(read.text.len() <= DOCUMENT_BYTES && read.text.len() > DOCUMENT_BYTES - 3);
        assert!(long.starts_with(&read.text) && !read.text.contains('\u{fffd}'));
        let exact = "a".repeat(DOCUMENT_BYTES);
        fs::write(root.join("exact.md"), &exact).unwrap();
        assert!(!read_document(&root, "exact.md").unwrap().partial);
        fs::write(root.join("image.md"), [b'a', 0, b'b']).unwrap();
        assert_eq!(read_document(&root, "image.md").unwrap_err(), "document_not_text");
    }

    #[tokio::test]
    async fn a_document_is_read_only_for_a_conversation_there_is() {
        let ctx = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        assert_eq!(conversation_document(&ctx, crate::runtime::origins::BUNDLED_ORIGIN, "conv_none", "a.md").await.unwrap_err(), "document_no_conversation");
        assert_eq!(conversation_document(&ctx, crate::runtime::origins::BUNDLED_ORIGIN, "conv_none", "a.rs").await.unwrap_err(), "not_a_document");
    }

    #[test]
    fn a_long_file_is_read_in_pages() {
        let (_dir, root) = project();
        let text: String = (1..=1000).map(|i| format!("line {i}\n")).collect();
        fs::write(root.join("long.txt"), text).unwrap();
        let first = read_file(&root, &json!({ "path": "long.txt" })).unwrap();
        assert!(first.starts_with("     1│line 1\n"), "{first}");
        assert!(first.contains("   400│line 400\n") && !first.contains("line 401\n"));
        assert!(first.ends_with("(Lines 1–400 of 1000. Call read_file with offset=401 to read on.)\n"), "{first}");
        let last = read_file(&root, &json!({ "path": "long.txt", "offset": 990, "limit": 50 })).unwrap();
        assert!(last.starts_with("   990│line 990") && last.ends_with("(Lines 990–1000 of 1000; end of file.)\n"), "{last}");
        assert!(read_file(&root, &json!({ "path": "long.txt", "offset": 2000 })).unwrap_err().contains("past the end"));
        fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
        assert!(read_file(&root, &json!({ "path": "bin.dat" })).unwrap_err().contains("binary"));
        // Wide lines: cut at 24 KiB, and it says where to go on.
        let wide: String = (1..=100).map(|i| format!("{i} {}\n", "x".repeat(1000))).collect();
        fs::write(root.join("wide.txt"), wide).unwrap();
        let page = read_file(&root, &json!({ "path": "wide.txt" })).unwrap();
        assert!(page.len() < READ_BYTES + 2048 && page.contains("of 100. Call read_file with offset="), "{}", page.len());
    }

    #[test]
    fn a_list_skips_dependencies_and_hidden_files() {
        let (_dir, root) = project();
        let tree = list_files(&root, &json!({})).unwrap();
        assert!(tree.contains("src/\n  deep/\n  main.rs\n"), "{tree}");
        assert!(!tree.contains("lib.rs"), "depth 2 stops there: {tree}");
        assert!(tree.contains("node_modules/ (not opened)") && !tree.contains("index.js"), "{tree}");
        assert!(tree.contains(".gitignore") && !tree.contains(".secret") && !tree.contains(".git/"), "{tree}");
        assert!(list_files(&root, &json!({ "depth": 3 })).unwrap().contains("    lib.rs"));
        assert!(list_files(&root, &json!({ "path": "node_modules" })).unwrap().contains("pkg/"), "named, it is opened");
        for i in 0..500 {
            fs::write(root.join(format!("src/f{i:03}.txt")), "").unwrap();
        }
        let cut = list_files(&root, &json!({})).unwrap();
        assert!(cut.contains("stopped at 400 entries"), "{cut}");
    }

    #[test]
    fn a_search_finds_lines_skips_what_a_walk_skips_and_stops_at_its_caps() {
        let (_dir, root) = project();
        let found = search_files(&root, &json!({ "pattern": "hello" })).unwrap();
        assert!(found.contains("src/main.rs:2:     println!(\"hello\");\n"), "{found}");
        assert!(found.contains("src/deep/lib.rs:1: pub fn hello() {}\n") && found.contains("README.md:1: # hello"), "{found}");
        assert!(!found.contains("node_modules") && !found.contains(".secret"), "{found}");
        assert!(found.ends_with("3 matching lines in 3 files.\n"), "{found}");
        let globbed = search_files(&root, &json!({ "pattern": "hello", "glob": "*.rs" })).unwrap();
        assert!(!globbed.contains("README") && globbed.contains("lib.rs"), "{globbed}");
        let nested = search_files(&root, &json!({ "pattern": "hello", "glob": "src/**/*.{rs,md}" })).unwrap();
        assert!(nested.contains("src/main.rs") && nested.contains("src/deep/lib.rs"), "{nested}");
        assert!(search_files(&root, &json!({ "pattern": "absent" })).unwrap().starts_with("No matches"));
        assert!(search_files(&root, &json!({ "pattern": "hello", "path": "src/main.rs" })).unwrap().contains("1 matching lines in 1 files"));

        let many: String = (0..300).map(|i| format!("needle {i}\n")).collect();
        fs::write(root.join("many.txt"), many).unwrap();
        let capped = search_files(&root, &json!({ "pattern": "needle" })).unwrap();
        assert_eq!(capped.lines().filter(|l| l.starts_with("many.txt:")).count(), SEARCH_MATCHES);
        assert!(capped.contains("stopped: 200 matching lines shown"), "{capped}");
        fs::write(root.join("big.txt"), format!("needle\n{}", "x".repeat(SEARCH_FILE_BYTES as usize))).unwrap();
        assert!(!search_files(&root, &json!({ "pattern": "needle", "path": "big.txt" })).unwrap().contains("big.txt:"));
    }

    #[test]
    fn globs_match_names_and_paths() {
        assert!(glob_matches("*.rs", "main.rs") && !glob_matches("*.rs", "main.rsx"));
        assert!(glob_matches("src/*.ts", "src/a.ts") && !glob_matches("src/*.ts", "src/x/a.ts"));
        assert!(glob_matches("src/**/*.ts", "src/x/y/a.ts") && glob_matches("src/**/*.ts", "src/a.ts"));
        assert!(glob_matches("*.{ts,tsx}", "a.tsx") && glob_matches("?.md", "a.md") && !glob_matches("?.md", "ab.md"));
    }

    /// Matching is linear: a pattern that makes a backtracking matcher try every split of the
    /// name answers at once.
    #[test]
    fn a_glob_never_explodes_and_is_capped() {
        let glob = format!("{}b", "*a".repeat(15));
        let name = "a".repeat(40);
        let begun = std::time::Instant::now();
        assert!(!glob_matches(&glob, &name));
        assert!(glob_matches(&glob, &format!("{name}b")));
        assert!(begun.elapsed() < Duration::from_millis(200), "{:?}", begun.elapsed());
        let deep = format!("{}x", "**/".repeat(8));
        assert!(glob_matches(&deep, &format!("{}x", "d/".repeat(200))) && !glob_matches(&deep, &"d/".repeat(200)));

        let (_dir, root) = project();
        let search = |glob: &str| search_files(&root, &json!({ "pattern": "hello", "glob": glob }));
        assert!(search(&glob).unwrap_err().contains("more than 8 * or **"));
        assert!(search(&format!("{}.rs", "a".repeat(GLOB_CHARS))).unwrap_err().contains("longer than 256"));
        assert!(search(&"{a,b}".repeat(6)).unwrap_err().contains("more than 32 patterns"));
        assert!(search("**/*.{rs,md}").unwrap().contains("src/deep/lib.rs"));
        assert!(search("*/*/*/*/*/*/*/**").is_ok(), "eight is allowed");
    }

    /// One line of many megabytes is shown clipped, and the rest of it is passed over, not held.
    #[test]
    fn a_long_line_is_clipped_without_being_held() {
        let (_dir, root) = project();
        let long = format!("{}\nsecond\n", "x".repeat(3 * 1024 * 1024));
        fs::write(root.join("min.js"), &long).unwrap();
        let page = read_file(&root, &json!({ "path": "min.js" })).unwrap();
        assert!(page.starts_with(&format!("     1│{}…\n", "x".repeat(READ_LINE_CHARS))), "{}", &page[..80]);
        assert!(page.contains("     2│second\n") && page.ends_with("(Lines 1–2 of 2; end of file.)\n"), "{page}");

        let mut widest = 0;
        let mut reader = std::io::Cursor::new(long.as_bytes());
        let scanned = scan_lines(&mut reader, u64::MAX, |_, kept, _| widest = widest.max(kept.len())).unwrap();
        assert_eq!(scanned, Scanned { lines: 2, stopped: false });
        assert!(widest <= READ_LINE_KEEP_BYTES, "{widest}");
    }

    /// The scan limit holds wherever `offset` points: past it the call stops and says so.
    #[test]
    fn a_read_stops_at_its_scan_limit_wherever_the_offset_is() {
        let (_dir, root) = project();
        let text: String = (1..=1000).map(|i| format!("line {i:04}\n")).collect(); // 10 bytes a line
        fs::write(root.join("big.txt"), text).unwrap();
        let far = read_file_within(&root, &json!({ "path": "big.txt", "offset": 500 }), 100).unwrap_err();
        assert!(far.contains("goes through only its first 100 bytes (10 lines); offset 500 is past them"), "{far}");
        let near = read_file_within(&root, &json!({ "path": "big.txt" }), 100).unwrap();
        assert!(near.contains("    10│line 0010\n") && !near.contains("line 0011"), "{near}");
        assert!(near.ends_with("(Lines 1–10. read_file goes through only a file's first 100 bytes; use run_command (such as sed -n or tail) for the rest.)\n"), "{near}");
        let some = read_file_within(&root, &json!({ "path": "big.txt", "limit": 3 }), 100).unwrap();
        assert!(some.ends_with("(Lines 1–3 of at least 10. Call read_file with offset=4 to read on.)\n"), "{some}");
        // Cut in the middle of a line: that line counts, clipped.
        let mid = read_file_within(&root, &json!({ "path": "big.txt", "offset": 10 }), 95).unwrap();
        assert!(mid.starts_with("    10│line …\n"), "{mid}");
    }

    /// A FIFO (or a device, a socket) is refused by every tool before it is opened: opening one
    /// waits for a writer, and the call would hang.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_never_opened() {
        let (_dir, root) = project();
        let made = std::process::Command::new("mkfifo").arg(root.join("pipe")).status().expect("mkfifo");
        assert!(made.success());
        let (send, answers) = std::sync::mpsc::channel();
        let at = root.clone();
        std::thread::spawn(move || {
            let read = read_file(&at, &json!({ "path": "pipe" }));
            let search = search_files(&at, &json!({ "pattern": "x", "path": "pipe" }));
            let walk = search_files(&at, &json!({ "pattern": "hello" }));
            let edit = edit_file(&at, &json!({ "path": "pipe", "old_text": "a", "new_text": "b" }), true).map(|e| e.summary);
            let write = write_file(&at, &json!({ "path": "pipe", "content": "x" }), true).map(|w| w.summary);
            let shown = preview(&at, "write_file", &json!({ "path": "pipe", "content": "x" }));
            let _ = send.send((read, search, walk, edit, write, shown));
        });
        let (read, search, walk, edit, write, shown) = answers.recv_timeout(Duration::from_secs(10)).expect("no tool waited on the pipe");
        for refused in [read, search, edit, write] {
            assert!(refused.unwrap_err().contains("not a regular file"));
        }
        assert!(walk.unwrap().contains("3 matching lines"), "a walk passes it by");
        assert!(shown.is_none());
    }

    #[test]
    fn git_is_not_written_in_any_case() {
        let (_dir, root) = project();
        for path in [".git/config", ".GIT/config", ".Git/hooks/pre-commit", "sub/.gIt/HEAD"] {
            assert!(locate(&root, Some(path), true).unwrap_err().contains(".git"), "{path}");
        }
        assert!(locate(&root, Some(".github/workflows/ci.yml"), true).is_ok());
    }

    /// An edit at the end of a file too large to show whole is shown — the lines around it, in
    /// both texts — even after the prompt bounds them.
    #[test]
    fn an_approval_shows_the_lines_that_change() {
        let (_dir, root) = project();
        let text: String = (1..=4000).map(|i| format!("line number {i:05} of the file, padded out\n")).collect();
        assert!(text.len() > 150 * 1024);
        fs::write(root.join("big.txt"), &text).unwrap();
        let args = json!({ "path": "big.txt", "old_text": "line number 03990 of", "new_text": "CHANGED 03990 of" });
        let change = preview(&root, "edit_file", &args).unwrap();
        assert_eq!(change.label, "big.txt (lines 3970–4000)");
        let old = change.old_text.as_deref().unwrap();
        assert!(old.starts_with("line number 03970") && old.contains("line number 03990 of") && old.ends_with("04000 of the file, padded out\n"), "{old}");
        assert!(change.new_text.contains("CHANGED 03990 of") && !change.new_text.contains("line number 03990"));
        let bounded = crate::runtime::permissions::bounded_change(crate::runtime::protocol::ChangeTool::Edit, change.label, change.old_text.as_deref(), &change.new_text);
        assert!(!bounded.truncated && bounded.new_text.unwrap().contains("CHANGED 03990 of"));

        // A change in the middle: 20 lines either side; one that adds lines shows them all.
        let middle = preview(&root, "edit_file", &json!({ "path": "big.txt", "old_text": "line number 02000 of", "new_text": "a\nb\nc" })).unwrap();
        assert_eq!(middle.label, "big.txt (lines 1980–2020)");
        assert_eq!(middle.old_text.unwrap().lines().count(), 41);
        assert_eq!(middle.new_text.lines().count(), 43);

        // A write: whole while small, the window once old and new are too large to show whole.
        let rewritten = text.replacen("line number 03999", "REWRITTEN 03999", 1);
        let write = preview(&root, "write_file", &json!({ "path": "big.txt", "content": rewritten })).unwrap();
        assert_eq!(write.label, "big.txt (lines 3979–4000)");
        assert!(write.new_text.contains("REWRITTEN 03999") && write.new_text.len() < 2048);
        fs::write(root.join("small.txt"), "a\n").unwrap();
        let small = preview(&root, "write_file", &json!({ "path": "small.txt", "content": "b\n" })).unwrap();
        assert_eq!((small.label.as_str(), small.old_text.as_deref(), small.new_text.as_str()), ("small.txt", Some("a\n"), "b\n"));
    }

    #[test]
    fn a_command_gets_no_credentials_from_the_apps_environment() {
        for name in [
            "ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "OPENAI_API_KEY", "OPENAI_ORG", "AWS_ACCESS_KEY_ID", "AWS_PROFILE",
            "GOOGLE_APPLICATION_CREDENTIALS", "GH_TOKEN", "GITHUB_TOKEN", "NPM_TOKEN", "STRIPE_SECRET", "DB_PASSWORD",
            "STANDALONE_JWT_SECRET", "LLAMA_API_KEY", "my_service_token", "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(secret_variable(name), "{name}");
        }
        for name in ["PATH", "HOME", "LANG", "TERM", "CARGO_HOME", "NODE_ENV", "TOKENIZERS_PARALLELISM", "SSH_AUTH_SOCK"] {
            assert!(!secret_variable(name), "{name}");
        }
        let mut command = tokio::process::Command::new("/bin/true");
        let fake = ["PATH", "OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY", "LANG", "GITHUB_TOKEN"];
        strip_secrets(&mut command, fake.iter().map(std::ffi::OsString::from));
        let removed: Vec<String> =
            command.as_std().get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert_eq!(removed, ["AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN", "OPENAI_API_KEY"]);
    }

    /// The profile is checked by `sandbox-exec` only on macOS; its shape is checked everywhere:
    /// balanced, the credential denies after the writes they cut into (the last rule wins), and
    /// none of the rules taken out on purpose back.
    #[test]
    fn the_command_profile_is_well_formed_and_denies_last() {
        let mut depth = 0i32;
        for c in COMMAND_PROFILE.chars() {
            depth += match c { '(' => 1, ')' => -1, _ => 0 };
            assert!(depth >= 0);
        }
        assert_eq!(depth, 0);
        let (writes, denies) = (COMMAND_PROFILE.find("(allow file-write*").unwrap(), COMMAND_PROFILE.find("(deny file-read* file-write*").unwrap());
        assert!(writes < denies && COMMAND_PROFILE.matches("(allow").count() == 2, "{COMMAND_PROFILE}");
        for gone in ["/.git/", "/.local", "/go\"", "{", "%"] {
            assert!(!COMMAND_PROFILE.contains(gone), "{gone}");
        }
        for kept in ["/.ssh\"", "/.netrc\"", "/.config/gh\"", "/Library/Application Support/Claude\"", "(param \"APPDATA\")"] {
            assert!(COMMAND_PROFILE[denies..].contains(kept), "{kept}");
        }
    }

    #[test]
    fn output_keeps_its_start_and_end() {
        let mut captured = Captured::default();
        assert_eq!(captured.text(), "(no output)");
        captured.push(&vec![b'a'; OUTPUT_HEAD_BYTES]);
        captured.push(&vec![b'b'; 50_000]);
        captured.push(b"END");
        let text = captured.text();
        assert!(text.starts_with(&"a".repeat(OUTPUT_HEAD_BYTES)) && text.ends_with("bbbEND"));
        assert!(text.contains(&format!("… {} bytes cut …", 50_003 - OUTPUT_TAIL_BYTES)), "{}", &text[..OUTPUT_HEAD_BYTES + 40]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_runs_in_the_folder_and_reports_its_exit_code() {
        let (_dir, root) = project();
        let out = run_command(&root, &json!({ "command": "pwd; echo out; echo err >&2; exit 3" }), None).await.unwrap();
        assert!(out.starts_with("Exit code: 3\n"), "{out}");
        assert!(out.contains(&root.display().to_string()) && out.contains("out\n") && out.contains("err\n"), "{out}");
        let quiet = run_command(&root, &json!({ "command": "true" }), None).await.unwrap();
        assert_eq!(quiet, "Exit code: 0\n(no output)");
    }

    /// Out of time, the whole group is killed — the background child too — and the call says so.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_out_of_time_is_killed_with_everything_it_started() {
        let (_dir, root) = project();
        let marker = root.join("survived");
        let line = format!("echo started; (sleep 3; touch '{}') & sleep 30", marker.display());
        let begun = std::time::Instant::now();
        let out = run_command(&root, &json!({ "command": line, "timeout_seconds": 1 }), None).await.unwrap();
        assert!(begun.elapsed() < Duration::from_secs(10));
        assert!(out.starts_with("Timed out after 1 s") && out.contains("started"), "{out}");
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!marker.exists(), "the background child was killed with the group");
    }

    /// A process the command leaves in the background is read for two seconds at most, then
    /// stopped with its group, and the answer says so.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_a_command_leaves_running_is_stopped_and_said() {
        let (_dir, root) = project();
        let begun = std::time::Instant::now();
        let held = run_command(&root, &json!({ "command": "(sleep 30; echo late) & echo now" }), None).await.unwrap();
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        assert!(held.starts_with("Exit code: 0\nA process it started was still running after the command ended; it was stopped.\nnow"), "{held}");
        let quiet = run_command(&root, &json!({ "command": "sleep 30 >/dev/null 2>&1 & echo now" }), None).await.unwrap();
        assert!(quiet.contains("it was stopped.\nnow"), "{quiet}");
        // One that left the group is not stopped, and the answer does not claim it was.
        if std::process::Command::new("setsid").arg("true").status().is_ok_and(|s| s.success()) {
            let begun = std::time::Instant::now();
            let away = run_command(&root, &json!({ "command": "setsid sleep 4 & echo now" }), None).await.unwrap();
            assert!(begun.elapsed() < Duration::from_secs(4), "{:?}", begun.elapsed());
            assert!(away.contains("outside the command's process group, so it was not stopped") && away.contains("now"), "{away}");
        }
    }

    /// A call that is dropped — the turn was interrupted — kills its command.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_command_is_killed() {
        let (_dir, root) = project();
        let marker = root.join("survived");
        let line = format!("sleep 2; touch '{}'", marker.display());
        let args = json!({ "command": line });
        let run = run_command(&root, &args, None);
        assert!(tokio::time::timeout(Duration::from_millis(500), run).await.is_err());
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!marker.exists());
    }
}
