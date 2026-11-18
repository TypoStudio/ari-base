//! The 작업 group over the loopback, end to end (RLY-3-4).
//!
//! `tasks.rs`, `gitwrite.rs` and `filediff.rs` have their own unit tests for the rules — which
//! strings are shell-shaped, which branch names git would read as options, which diff a change
//! produces. This file covers the two things those cannot:
//!
//!  1. **The rule is reached before anything happens.** A refused command must be refused *before*
//!     a process exists, and a proposal must leave the file exactly as it was. Both are asserted
//!     against the filesystem — a marker the command would have created or deleted — rather than
//!     against the reply, because a reply saying "refused" proves nothing about what already ran.
//!  2. **What leaves the machine.** Every assertion is made on the *sealed* plaintext, and each
//!     test ends in [`no_path_leaked`]: design §5 — "브라우저에 절대 경로를 보내지 않는다" — is a
//!     property of the bytes, not of the fields anyone remembered to check.

use std::sync::Arc;

use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::jobs::{Job, JobMode};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::workspaces;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
/// The control conversation (§2.3) — every command in this file rides it.
const CONTROL: &str = "-";

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
    backend: Arc<RuntimeBackend>,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
    next_command: std::cell::Cell<u32>,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        json_headers(DEPLOYMENT_A, Some(self.session_id.as_str()))
    }

    fn opened(&self, reply: &Reply) -> serde_json::Value {
        open_sealed(&self.keys, reply)
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A fresh `cmd_` each call — §3.4 turns a repeated one into a de-duplicated resend.
    fn command_id(&self) -> String {
        let n = self.next_command.get() + 1;
        self.next_command.set(n);
        format!("cmd_{n:0>22}")
    }

    /// Sends one control command and returns the terminal event the browser reads.
    async fn run(&self, mut inner: serde_json::Value) -> serde_json::Value {
        let command_id = self.command_id();
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(CONTROL));
        object.insert("generation".into(), serde_json::json!(0));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), serde_json::Value::Null);

        let frame = self.frame(&command_id, &inner);
        let reply = send(
            self.port(),
            "POST",
            "/v1/conversations/-/commands",
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        self.opened(&reply)
    }

    fn frame(&self, command_id: &str, inner: &serde_json::Value) -> Frame {
        let mut spec = FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_ID,
            DEVICE_ID,
            CONTROL,
            command_id,
            CLIENT_REQUEST_ID,
            self.next_seq(),
            self.handle.transport().host.now_ms(),
        );
        spec.generation = 0;
        common::seal(&spec, &self.keys, &self.browser.identity, inner)
    }

    /// Registers `path` as the checkout of a fresh workspace, through the picker the app would
    /// have put up. The returned id is the only handle the browser ever gets.
    async fn workspace_at(&self, prefix: &str, path: &std::path::Path) -> String {
        let workspace = workspaces::ensure(self.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), prefix)
            .await
            .expect("ensure");
        self.ctx.ui_script().push_folder(Some(path.to_path_buf()));
        workspaces::register_root(self.ctx.as_ref(), DEPLOYMENT_A, &workspace.workspace_id)
            .await
            .expect("register the root through the picker");
        workspace.workspace_id
    }
}

async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![browser.approval(
        DEPLOYMENT_A,
        BROWSER_KEY_ID,
        PAIRING_ID,
        DEVICE_ID,
    )]));
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        Arc::clone(&backend) as Arc<dyn CommandBackend>,
    ));
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());

    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: 400,
            ..LocalTransportConfig::default()
        },
        host as Arc<dyn TransportHost>,
        browsers,
    )
    .expect("start the loopback transport");
    // An app with no identity key cannot sign the challenge transcript, so the handshake answers 503
    // (RLY-4-1 결함 4). Every harness installs one right after the listener comes up.
    common::install_device_identity(&handle);
    assert!(handle.attach_core(core));

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID)
            .await;
    Harness {
        handle,
        ctx,
        backend,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        next_command: std::cell::Cell::new(0),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A project directory with a `package.json` the allow-list can read.
///
/// `"lint": "true"` is the shell builtin that exits 0 — the point of the positive test is that the
/// spawn path works, not that a linter does.
fn project(scripts: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("relay-task-tree");
    std::fs::create_dir_all(root.join("src")).expect("project dir");
    std::fs::write(
        root.join("package.json"),
        format!("{{\n  \"name\": \"relay-task-tree\",\n  \"scripts\": {scripts}\n}}\n"),
    )
    .expect("package.json");
    (dir, root)
}

/// A git repository with one commit, so a branch has something to point at.
fn git_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let (dir, root) = project("{ \"lint\": \"true\" }");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "--initial-branch=main"]);
    git(&["config", "user.email", "test@example.test"]);
    git(&["config", "user.name", "relay test"]);
    std::fs::write(root.join("README.md"), "one\n").expect("readme");
    git(&["add", "-A"]);
    git(&["commit", "-m", "first"]);
    (dir, root)
}

/// Design §5, as an assertion over the whole sealed reply.
fn no_path_leaked(reply: &serde_json::Value, roots: &[&std::path::Path]) {
    let text = serde_json::to_string(reply).expect("serialise");
    for root in roots {
        let path = root.display().to_string();
        assert!(!text.contains(&path), "the root reached the browser: {text}");
        if let Ok(canonical) = std::fs::canonicalize(root) {
            let canonical = canonical.display().to_string();
            assert!(
                !text.contains(&canonical),
                "the canonical root reached the browser: {text}"
            );
        }
    }
    for prefix in ["/Users/", "/tmp", "/private/var", "/var/folders", "\"cwd\""] {
        assert!(!text.contains(prefix), "`{prefix}` reached the browser: {text}");
    }
}

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

fn rejection(event: &serde_json::Value, code: &str) {
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], code, "{event}");
}

// ---------------------------------------------------------------------------
// workspace.run-task
// ---------------------------------------------------------------------------

/// The allowed half: a script the project itself declares runs, and its answer carries the output
/// and the exit code — and no directory.
#[tokio::test]
async fn an_allowed_script_runs_and_answers_without_naming_the_directory() {
    let harness = boot().await;
    let (_guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.run-task",
            "workspaceId": workspace_id,
            "command": "npm run lint",
        }))
        .await;

    let result = result_of(&event);
    assert_eq!(result["exitCode"], 0, "{event}");
    assert_eq!(result["truncated"], false);
    assert_eq!(result["timedOut"], false);
    assert!(result["durationMs"].is_number(), "{event}");
    // The shape README §3.2 fixes, and nothing more: `TaskResult` has a `cwd` and this does not.
    assert!(result.get("cwd").is_none(), "{event}");
    no_path_leaked(&event, &[&root]);
}

/// The whole point of the ticket. Three strings that would each do something if a shell saw them,
/// refused **before a process exists** — asserted against the filesystem, because the reply is
/// written by the same code that decided not to run and cannot testify about itself.
#[tokio::test]
async fn a_command_outside_the_allow_list_is_refused_before_anything_spawns() {
    let harness = boot().await;
    let (_guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    // The marker a `rm -rf` would have removed. It exists before, and has to exist after.
    let marker = root.join("marker.txt");
    std::fs::write(&marker, "still here\n").expect("marker");

    let cases = [
        // Not on the fixed list and not a script this project declares.
        "rm -rf marker.txt",
        // Passes a first-token check; everything after the `;` used to come along for free.
        "npm run lint; touch shell-marker.txt",
        // Command substitution — a second command hidden inside an argument.
        "echo $(touch subst-marker.txt)",
        // A script name the project does not have. The lookup is the project's own package.json.
        "npm run publish-everything",
    ];
    for command in cases {
        let event = harness
            .run(serde_json::json!({
                "type": "workspace.run-task",
                "workspaceId": workspace_id,
                "command": command,
            }))
            .await;
        rejection(&event, "task_not_allowed");
        assert_eq!(event["retryable"], false, "{command}: {event}");
        no_path_leaked(&event, &[&root]);
    }

    assert!(marker.exists(), "`rm -rf marker.txt` deleted the file it was refused for");
    assert_eq!(
        std::fs::read_to_string(&marker).expect("read marker"),
        "still here\n"
    );
    assert!(
        !root.join("shell-marker.txt").exists(),
        "a chained command ran: the `;` reached a shell"
    );
    assert!(
        !root.join("subst-marker.txt").exists(),
        "a substituted command ran: the `$(…)` reached a shell"
    );
}

/// Another server's workspace id, and a workspace with no folder, answer the workspace codes —
/// the command never gets as far as the allow-list.
#[tokio::test]
async fn an_unknown_workspace_is_refused_before_the_command_is_even_read() {
    let harness = boot().await;
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.run-task",
            "workspaceId": "wks_00000000000000000000AA",
            "command": "npm run lint",
        }))
        .await;
    rejection(&event, "workspace_not_found");
}

// ---------------------------------------------------------------------------
// workspace.create-branch
// ---------------------------------------------------------------------------

/// Creating a ref, and only that: the branch exists afterwards, `HEAD` has not moved, and the
/// `base` the command asked for is the one it was cut from.
#[tokio::test]
async fn a_branch_is_created_from_the_base_and_nothing_is_checked_out() {
    let harness = boot().await;
    let (_guard, root) = git_repo();
    let workspace_id = harness.workspace_at("DEV", &root).await;

    // A second commit on `main`, so "cut from the first commit" is a statement with a witness.
    let first = git_out(&root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("README.md"), "two\n").expect("readme");
    run_git(&root, &["commit", "-am", "second"]);
    let second = git_out(&root, &["rev-parse", "HEAD"]);

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.create-branch",
            "workspaceId": workspace_id,
            "name": "feat/DEV-1284-login",
            "base": first.clone(),
        }))
        .await;

    let result = result_of(&event);
    assert_eq!(result["branch"], "feat/DEV-1284-login");
    assert_eq!(result["alreadyExisted"], false);
    assert!(result.get("cwd").is_none(), "{event}");
    no_path_leaked(&event, &[&root]);

    // The base was honoured…
    assert_eq!(git_out(&root, &["rev-parse", "feat/DEV-1284-login"]), first);
    // …and the working tree was not touched: still on `main`, still at the second commit.
    assert_eq!(git_out(&root, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), second);

    // A repeat is reported rather than failed — a retry after a dropped reply must not turn a
    // success into an error.
    let again = harness
        .run(serde_json::json!({
            "type": "workspace.create-branch",
            "workspaceId": workspace_id,
            "name": "feat/DEV-1284-login",
        }))
        .await;
    assert_eq!(result_of(&again)["alreadyExisted"], true, "{again}");
}

/// A name git would read as something other than a branch. `../x` is the one the ticket names;
/// the option-shaped one is the one that would have been dangerous.
#[tokio::test]
async fn a_name_git_would_not_read_as_a_branch_is_refused() {
    let harness = boot().await;
    let (_guard, root) = git_repo();
    let workspace_id = harness.workspace_at("DEV", &root).await;

    for name in ["../x", "--upload-pack=/bin/sh", "a b", "a..b", "-f"] {
        let event = harness
            .run(serde_json::json!({
                "type": "workspace.create-branch",
                "workspaceId": workspace_id,
                "name": name,
            }))
            .await;
        rejection(&event, "branch_name_invalid");
    }

    // And the same rule applies to `base`, which is also handed to git as a ref.
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.create-branch",
            "workspaceId": workspace_id,
            "name": "fine-name",
            "base": "--upload-pack=/bin/sh",
        }))
        .await;
    rejection(&event, "branch_name_invalid");

    // Nothing was created by any of them.
    assert_eq!(
        git_out(&root, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]),
        "main"
    );
}

fn run_git(root: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn git_out(root: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// workspace.propose-file-change
// ---------------------------------------------------------------------------

/// 제안과 적용의 구분 (설계서 §3). The diff is real and the file is not: the bytes on disk after
/// the call are the bytes that were there before it.
#[tokio::test]
async fn a_proposal_answers_a_diff_and_leaves_the_file_alone() {
    let harness = boot().await;
    let (_guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    let target = root.join("src/session.ts");
    let before = "export const TTL_MS = 60_000\nexport const NAME = 'session'\n";
    std::fs::write(&target, before).expect("write target");

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.propose-file-change",
            "workspaceId": workspace_id,
            "path": "src/session.ts",
            "content": "export const TTL_MS = 900_000\nexport const NAME = 'session'\n",
        }))
        .await;

    let result = result_of(&event);
    assert_eq!(result["path"], "src/session.ts");
    assert_eq!(result["applied"], false, "a proposal is never a write: {event}");
    assert_eq!(result["isNew"], false);
    assert_eq!((result["addedLines"].as_u64(), result["removedLines"].as_u64()), (Some(1), Some(1)));
    let diff = result["diff"].as_str().expect("a diff");
    assert!(diff.contains("-export const TTL_MS = 60_000"), "{diff}");
    assert!(diff.contains("+export const TTL_MS = 900_000"), "{diff}");
    // `FileProposal` carries `resolvedPath`, which is absolute. It must not be in the answer.
    assert!(result.get("resolvedPath").is_none(), "{event}");
    no_path_leaked(&event, &[&root]);

    assert_eq!(
        std::fs::read_to_string(&target).expect("read back"),
        before,
        "the proposal wrote to the file it was only supposed to describe"
    );
}

/// A path that leaves the workspace, refused before the filesystem is touched — and the file it
/// aimed at is untouched either way.
#[tokio::test]
async fn a_path_outside_the_workspace_is_refused() {
    let harness = boot().await;
    let (guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    let outside = guard.path().join("outside.txt");
    std::fs::write(&outside, "untouched\n").expect("outside file");

    for path in ["../outside.txt", "src/../../outside.txt", "/etc/passwd"] {
        let event = harness
            .run(serde_json::json!({
                "type": "workspace.propose-file-change",
                "workspaceId": workspace_id,
                "path": path,
                "content": "owned\n",
            }))
            .await;
        rejection(&event, "path_outside_workspace");
        no_path_leaked(&event, &[&root]);
    }

    assert_eq!(
        std::fs::read_to_string(&outside).expect("read back"),
        "untouched\n"
    );
}

// ---------------------------------------------------------------------------
// job.list / job.get / job.log
// ---------------------------------------------------------------------------

/// The record on this machine holds two absolute paths and a pid. What the browser is given holds
/// neither — the checkout is named by the id it already has.
#[tokio::test]
async fn the_job_list_is_masked_and_names_the_workspace_instead_of_the_directory() {
    let harness = boot().await;
    let (_guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    let mut job = Job::new(
        DEPLOYMENT_A.to_string(),
        "DEV-1284".to_string(),
        JobMode::Execute,
        "rnr_8_YKxGubwT9Py97i4qTakQ".to_string(),
        "claude-opus-5".to_string(),
    );
    job.workspace_id = Some(workspace_id.clone());
    job.pid = Some(4242);
    job.stdout_log = Some(root.join("out.log").display().to_string());
    job.stderr_log = Some(root.join("err.log").display().to_string());
    let job_id = job.id.clone();
    harness.backend.jobs().insert(job).await;

    let event = harness.run(serde_json::json!({ "type": "job.list" })).await;
    let jobs = result_of(&event)["jobs"].as_array().expect("a list");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], job_id);
    assert_eq!(jobs[0]["issueCode"], "DEV-1284");
    assert_eq!(jobs[0]["workspaceId"], workspace_id);
    assert_eq!(jobs[0]["server"], DEPLOYMENT_A);
    assert!(jobs[0].get("stdoutLog").is_none(), "{event}");
    assert!(jobs[0].get("stderrLog").is_none(), "{event}");
    assert!(jobs[0].get("pid").is_none(), "{event}");
    no_path_leaked(&event, &[&root]);

    // `job.get` is the same record, one at a time.
    let one = harness
        .run(serde_json::json!({ "type": "job.get", "jobId": job_id }))
        .await;
    assert_eq!(result_of(&one)["id"], job_id);
    no_path_leaked(&one, &[&root]);

    // An id that is not this server's is `job_not_found`, told apart from nothing (D8).
    let missing = harness
        .run(serde_json::json!({ "type": "job.get", "jobId": "job_00000000000000000000AA" }))
        .await;
    rejection(&missing, "job_not_found");
}

/// The log is read from the path on the record, capped, and says so when it cut something off.
#[tokio::test]
async fn the_log_is_capped_and_reports_that_it_was_cut() {
    let harness = boot().await;
    let (_guard, root) = project("{ \"lint\": \"true\" }");
    let workspace_id = harness.workspace_at("DEV", &root).await;

    // Larger than the 256 KiB ceiling, so the answer is a tail whatever `tailBytes` asks for.
    let big = "x".repeat(300 * 1024);
    let log = root.join("out.log");
    std::fs::write(&log, &big).expect("log");

    let mut job = Job::new(
        DEPLOYMENT_A.to_string(),
        "DEV-1284".to_string(),
        JobMode::Execute,
        "rnr_8_YKxGubwT9Py97i4qTakQ".to_string(),
        "claude-opus-5".to_string(),
    );
    job.workspace_id = Some(workspace_id);
    job.stdout_log = Some(log.display().to_string());
    let job_id = job.id.clone();
    harness.backend.jobs().insert(job).await;

    // Asking for more than the cap gets the cap, not more.
    let event = harness
        .run(serde_json::json!({
            "type": "job.log",
            "jobId": job_id,
            "stream": "stdout",
            "tailBytes": 10_000_000,
        }))
        .await;
    let result = result_of(&event);
    assert_eq!(result["truncated"], true, "{event}");
    assert_eq!(result["text"].as_str().expect("text").len(), 256 * 1024);
    no_path_leaked(&event, &[&root]);

    // A stream with no file yet is an empty answer rather than a failure — a queued job has
    // printed nothing, and that is not an error to report.
    let stderr = harness
        .run(serde_json::json!({
            "type": "job.log",
            "jobId": job_id,
            "stream": "stderr",
        }))
        .await;
    assert_eq!(result_of(&stderr)["text"], "");
    assert_eq!(result_of(&stderr)["truncated"], false);
}
