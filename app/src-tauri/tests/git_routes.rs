//! The `workspace.git-*` reads over the loopback, against a real repository (RLY-3-3).
//!
//! `runtime::gitroutes`' own unit tests cover the masking and the traversal check as functions.
//! This file covers the two things they cannot: that a real `git` invocation produces the shapes
//! the browser is told to expect, and **what leaves the machine while it does**. Every assertion
//! is made against the *sealed* plaintext, opened with the keys the browser derived, because on
//! this transport the envelope is the only thing between the answer and whoever is listening.
//!
//! The repository is built by running `git` for real — `init`, a baseline, a `feature/<code>`
//! branch, a commit on it, an uncommitted edit. A fake would prove that the masking was called
//! with what the test already believed; only a real checkout can show that the fields git actually
//! fills (`worktree`, `repo.path`, the numstat paths) are the ones that get masked.
//!
//! The property under test throughout is design §5 — "브라우저에 절대 경로를 보내지 않는다" — and
//! design §3's row for this ticket: "기기·프로젝트 기준으로 조회하며 서버로 경로를 직접 전달해
//! 실행하지 않는다". [`no_path_leaked`] is that rule as an assertion, and it runs over every reply.

use std::path::Path;
use std::sync::Arc;

use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::workspaces;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
/// The control conversation (§2.3) — every `workspace.*` command rides it.
const CONTROL: &str = "-";
/// The issue the fixture repository has a branch for.
const CODE: &str = "DEV-1";
/// Content of a file kept *outside* the workspace. If it ever appears in a reply, a path check
/// failed — the point of naming it is that the failure says which one.
const SECRET: &str = "OUTSIDE-THE-WORKSPACE-CANARY";

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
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

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A fresh `cmd_` each call — §3.4 makes a repeated one a de-duplicated resend.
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
        let reply: Reply = send(
            self.port(),
            "POST",
            "/v1/conversations/-/commands",
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        open_sealed(&self.keys, &reply)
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
}

/// A listener with a session open and the **real** runtime backend attached — no git command is
/// stubbed, so this exercises the code that ships.
async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
        browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    ]));
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend as Arc<dyn CommandBackend>,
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
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        next_command: std::cell::Cell::new(0),
    }
}

// ---------------------------------------------------------------------------
// A real repository
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        // Identity and hooks are set per invocation rather than globally: the test must not depend
        // on, or touch, whatever `git config --global` says on the machine running it.
        .args(["-c", "user.name=Relay Test", "-c", "user.email=relay@test.invalid"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A checkout with a baseline, a `feature/DEV-1` branch that has a commit on it, and an
/// uncommitted edit sitting in the worktree — the three states the viewer distinguishes.
///
/// The baseline is `develop` on purpose: it is the first of `gitdiff::BASELINES` and the one
/// `gitstatus`' stage scan reads history from, so a repository without it exercises neither.
/// Returns the guard (which must outlive the test), the checkout, and the commit on the branch.
fn fixture_repo() -> (tempfile::TempDir, std::path::PathBuf, String) {
    let guard = tempfile::tempdir().expect("temp dir");
    // A file the workspace must never be able to reach. Outside the root, beside it.
    std::fs::write(guard.path().join("secret.txt"), SECRET).expect("secret");

    let root = guard.path().join("relay-canary-tree");
    std::fs::create_dir_all(&root).expect("root");
    git(&root, &["init", "-q", "-b", "develop"]);
    std::fs::write(root.join("app.js"), "console.log(1)\n").expect("app");
    // A file big enough that its rewrite cannot fit in one answer — the truncation case.
    std::fs::write(
        root.join("big.txt"),
        (0..20_000).map(|i| format!("line {i} aaaaaaaaaaaaaaaaaaaa\n")).collect::<String>(),
    )
    .expect("big");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "chore: 초기 커밋"]);

    git(&root, &["checkout", "-q", "-b", "feature/DEV-1"]);
    std::fs::write(root.join("app.js"), "console.log(2)\n").expect("app edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "DEV-1 로그를 고친다"]);
    let sha = String::from_utf8(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse")
            .stdout,
    )
    .expect("utf8")
    .trim()
    .to_string();

    // Left uncommitted, which is the state an agent is in while it is still working.
    std::fs::write(root.join("app.js"), "console.log(3)\n").expect("app dirty");
    std::fs::write(
        root.join("big.txt"),
        (0..20_000).map(|i| format!("line {i} bbbbbbbbbbbbbbbbbbbb\n")).collect::<String>(),
    )
    .expect("big dirty");

    (guard, root, sha)
}

/// A registered workspace whose root is the fixture checkout, as the picker would have left it.
async fn workspace_with_root(harness: &Harness, root: &Path) -> String {
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), "DEV")
        .await
        .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(root.to_path_buf()));
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.register-root",
            "workspaceId": workspace.workspace_id,
        }))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    workspace.workspace_id
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Design §5, as an assertion over a whole sealed reply.
///
/// Checks the workspace's own path, its parent, the fixed prefixes a machine's paths start with,
/// the `root` field the masked answers must not have at all, and the canary file's contents.
/// `serde_json`'s output is checked rather than one field: a path that reached *any* part of the
/// answer is a path that left the machine.
fn no_path_leaked(reply: &serde_json::Value, roots: &[&Path]) {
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
    for prefix in ["/Users/", "/tmp", "/private/var", "/var/folders", "\"root\"", SECRET] {
        assert!(!text.contains(prefix), "`{prefix}` reached the browser: {text}");
    }
}

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The three scans, against a real checkout. Branch names, ahead/behind and relative file paths
/// come through; the directory they came from does not.
#[tokio::test]
async fn the_scans_answer_branches_and_relative_paths_and_never_a_directory() {
    let harness = boot().await;
    let (_guard, root, _sha) = fixture_repo();
    let workspace_id = workspace_with_root(&harness, &root).await;

    let status = harness
        .run(serde_json::json!({
            "type": "workspace.git-status",
            "workspaceId": workspace_id,
            "issueCode": CODE,
        }))
        .await;
    let repos = result_of(&status)["repos"].as_array().expect("repos");
    assert_eq!(repos.len(), 1, "{status}");
    assert_eq!(repos[0]["name"], "relay-canary-tree", "the directory *name* is not a path");
    let branch = &repos[0]["branches"][0];
    assert_eq!(branch["branch"], "feature/DEV-1");
    assert_eq!(branch["local"], true);
    assert_eq!(branch["ahead"], 1, "one commit past develop");
    assert_eq!(branch["pushAhead"], 0);
    assert_eq!(branch["pushBehind"], 0);
    assert_eq!(branch["untouched"], false);
    assert_eq!(branch["mergedDevelop"], false);
    // The checkout has the branch out, so the scan finds a worktree — reported as a handle.
    assert_eq!(branch["worktree"]["path"], "relay-canary-tree", "{status}");
    assert_eq!(branch["worktree"]["dirty"], true);
    no_path_leaked(&status, &[&root]);

    let stages = harness
        .run(serde_json::json!({
            "type": "workspace.git-stages",
            "workspaceId": workspace_id,
            // A code from another project rides along, as it does from a mixed list screen.
            "issueCodes": [CODE, "OPS-9"],
        }))
        .await;
    let listed = result_of(&stages)["stages"].as_array().expect("stages");
    assert_eq!(listed.len(), 1, "a foreign prefix is dropped, not guessed at: {stages}");
    assert_eq!(listed[0]["code"], CODE);
    assert_eq!(listed[0]["stage"], "working");
    assert_eq!(listed[0]["repos"][0]["name"], "relay-canary-tree");
    no_path_leaked(&stages, &[&root]);

    let changes = harness
        .run(serde_json::json!({
            "type": "workspace.git-changes",
            "workspaceId": workspace_id,
            "issueCode": CODE,
        }))
        .await;
    let repo = &result_of(&changes)["repos"][0];
    assert_eq!(repo["name"], "relay-canary-tree");
    // The handle the browser sends back as `repo`, and the same one standing in for the worktree.
    assert_eq!(repo["path"], "relay-canary-tree");
    let branch = &repo["branches"][0];
    assert_eq!(branch["branch"], "feature/DEV-1");
    assert_eq!(branch["base"], "develop");
    assert_eq!(branch["worktree"], "relay-canary-tree");
    let paths: Vec<&str> = branch["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|f| f["path"].as_str().expect("path"))
        .collect();
    assert!(paths.contains(&"app.js"), "{changes}");
    assert!(
        paths.iter().all(|p| !p.starts_with('/')),
        "changed files are repository-relative: {paths:?}"
    );
    assert_eq!(branch["commits"][0]["subject"], "DEV-1 로그를 고친다");
    no_path_leaked(&changes, &[&root]);
}

/// IST-115-4. `releaseBranches` reaches the scan: naming the issue's own branch family as the
/// release turns the same checkout's `working` into `released`.
#[tokio::test]
async fn release_branches_ride_the_stages_command() {
    let harness = boot().await;
    let (_guard, root, _sha) = fixture_repo();
    let workspace_id = workspace_with_root(&harness, &root).await;

    let stages = harness
        .run(serde_json::json!({
            "type": "workspace.git-stages",
            "workspaceId": workspace_id,
            "issueCodes": [CODE],
            "releaseBranches": [" feature/* ", ""],
        }))
        .await;
    let listed = result_of(&stages)["stages"].as_array().expect("stages");
    assert_eq!(listed.len(), 1, "{stages}");
    assert_eq!(listed[0]["stage"], "released", "{stages}");
    no_path_leaked(&stages, &[&root]);
}

/// The two per-file reads. Which side is asked for is the command's `side`, and the answer is the
/// diff of that side — not of whichever one the app felt like.
#[tokio::test]
async fn the_file_reads_answer_the_side_that_was_asked_for() {
    let harness = boot().await;
    let (_guard, root, sha) = fixture_repo();
    let workspace_id = workspace_with_root(&harness, &root).await;

    let uncommitted = harness
        .run(serde_json::json!({
            "type": "workspace.git-file-diff",
            "workspaceId": workspace_id,
            "issueCode": CODE,
            "repo": "relay-canary-tree",
            "branch": "feature/DEV-1",
            "path": "app.js",
            "side": "worktree",
        }))
        .await;
    let diff = result_of(&uncommitted)["diff"].as_str().expect("diff");
    assert!(diff.contains("-console.log(2)"), "{diff}");
    assert!(diff.contains("+console.log(3)"), "the worktree edit: {diff}");
    assert_eq!(result_of(&uncommitted)["truncated"], false);
    no_path_leaked(&uncommitted, &[&root]);

    let committed = harness
        .run(serde_json::json!({
            "type": "workspace.git-file-diff",
            "workspaceId": workspace_id,
            "issueCode": CODE,
            "branch": "feature/DEV-1",
            "path": "app.js",
            "side": "committed",
        }))
        .await;
    let diff = result_of(&committed)["diff"].as_str().expect("diff");
    assert!(diff.contains("-console.log(1)"), "measured against develop: {diff}");
    assert!(diff.contains("+console.log(2)"), "{diff}");

    let one_commit = harness
        .run(serde_json::json!({
            "type": "workspace.git-file-diff",
            "workspaceId": workspace_id,
            "issueCode": CODE,
            "branch": "feature/DEV-1",
            "path": "app.js",
            "side": "commit",
            "commit": sha,
        }))
        .await;
    assert!(result_of(&one_commit)["diff"]
        .as_str()
        .expect("diff")
        .contains("+console.log(2)"));

    // An unknown side is refused rather than falling back to one of the three.
    let bogus = harness
        .run(serde_json::json!({
            "type": "workspace.git-file-diff",
            "workspaceId": workspace_id,
            "issueCode": CODE,
            "branch": "feature/DEV-1",
            "path": "app.js",
            "side": "staged",
        }))
        .await;
    assert_eq!(bogus["type"], "command.rejected", "{bogus}");

    let files = harness
        .run(serde_json::json!({
            "type": "workspace.git-commit-files",
            "workspaceId": workspace_id,
            "sha": sha,
        }))
        .await;
    let listed = result_of(&files)["files"].as_array().expect("files");
    assert_eq!(listed.len(), 1, "{files}");
    assert_eq!(listed[0]["path"], "app.js");
    assert_eq!(listed[0]["status"], "M");
    assert_eq!(listed[0]["additions"], 1);
    assert_eq!(listed[0]["deletions"], 1);
    no_path_leaked(&files, &[&root]);
}

/// IST-33. The commit graph: every commit with its parents and refs, children first, and the
/// worktrees — including one kept beside the checkout, whose directory must not leak.
#[tokio::test]
async fn the_log_answers_the_graph_and_the_worktrees_without_a_path() {
    let harness = boot().await;
    let (guard, root, sha) = fixture_repo();
    // A merge on the baseline, so one commit has two parents, and a tag on it.
    git(&root, &["stash", "-q"]);
    git(&root, &["checkout", "-q", "develop"]);
    git(&root, &["merge", "-q", "--no-ff", "-m", "Merge DEV-1", "feature/DEV-1"]);
    git(&root, &["tag", "-a", "-m", "release", "v1.0.0"]);
    let beside = guard.path().join("relay-canary-beside");
    git(&root, &["worktree", "add", "-q", "--detach", beside.to_str().expect("utf8"), &sha]);
    let workspace_id = workspace_with_root(&harness, &root).await;

    let log = harness
        .run(serde_json::json!({ "type": "workspace.git-log", "workspaceId": workspace_id }))
        .await;
    let result = result_of(&log);
    let commits = result["commits"].as_array().expect("commits");
    // The stash is not history: merge, the feature commit, the baseline.
    assert_eq!(commits.len(), 3, "{log}");
    assert_eq!(commits[0]["subject"], "Merge DEV-1");
    assert_eq!(commits[0]["parents"].as_array().expect("parents").len(), 2);
    assert_eq!(commits[0]["parents"][1], sha.as_str());
    let refs = |commit: &serde_json::Value| -> Vec<String> {
        commit["refs"]
            .as_array()
            .expect("refs")
            .iter()
            .map(|r| format!("{}:{}", r["kind"].as_str().unwrap(), r["name"].as_str().unwrap()))
            .collect()
    };
    assert_eq!(refs(&commits[0]), ["branch:develop", "tag:v1.0.0"]);
    assert_eq!(commits[1]["sha"], sha.as_str());
    assert_eq!(refs(&commits[1]), ["branch:feature/DEV-1"]);
    assert!(commits[2]["parents"].as_array().expect("parents").is_empty());
    assert_eq!(result["hasMore"], false);
    let repos = result["repos"].as_array().expect("repos");
    assert_eq!(repos.len(), 1, "{log}");
    assert_eq!(repos[0]["name"], "relay-canary-tree");
    assert_eq!(&repos[0]["worktrees"], &result["worktrees"]);

    let worktrees = result["worktrees"].as_array().expect("worktrees");
    assert_eq!(worktrees.len(), 2, "{log}");
    assert_eq!(worktrees[0]["branch"], "develop");
    assert_eq!(worktrees[0]["current"], true);
    assert_eq!(worktrees[1]["path"], "relay-canary-beside");
    assert!(worktrees[1]["branch"].is_null());
    assert_eq!(worktrees[1]["head"], sha.as_str());
    no_path_leaked(&log, &[&root, guard.path()]);

    // A page: one commit, and the answer says there is more behind it.
    let page = harness
        .run(serde_json::json!({
            "type": "workspace.git-log", "workspaceId": workspace_id, "limit": 1, "skip": 1,
        }))
        .await;
    let result = result_of(&page);
    assert_eq!(result["commits"].as_array().expect("commits").len(), 1);
    assert_eq!(result["commits"][0]["sha"], sha.as_str());
    assert_eq!(result["hasMore"], true);
    // The repository tree comes with the first page only.
    assert_eq!(result["repos"], serde_json::json!([]));
}

/// A submodule is one more handle on the same workspace: the answer lists it beside the root with
/// its own worktrees, and asking for it by that handle reads its own history.
#[tokio::test]
async fn a_submodule_is_listed_and_its_graph_is_read_by_handle() {
    let harness = boot().await;
    let (guard, root, _) = fixture_repo();
    let sub = root.join("web");
    std::fs::create_dir_all(&sub).expect("sub");
    git(&sub, &["init", "-q", "-b", "main"]);
    std::fs::write(sub.join("index.html"), "<p>1</p>\n").expect("index");
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "-q", "-m", "web: 첫 화면"]);
    std::fs::write(
        root.join(".gitmodules"),
        "[submodule \"web\"]\n\tpath = web\n\turl = ./web\n",
    )
    .expect("gitmodules");
    let workspace_id = workspace_with_root(&harness, &root).await;

    let top = harness
        .run(serde_json::json!({ "type": "workspace.git-log", "workspaceId": workspace_id }))
        .await;
    let names = |answer: &serde_json::Value| -> Vec<String> {
        answer["repos"]
            .as_array()
            .expect("repos")
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect()
    };
    let top_result = result_of(&top);
    assert_eq!(names(&top_result), ["relay-canary-tree", "web"], "{top}");
    // Both trees at once — the root's checkout and the submodule's, each under its own repository.
    assert_eq!(top_result["repos"][0]["worktrees"][0]["branch"], "feature/DEV-1");
    assert_eq!(top_result["repos"][1]["worktrees"][0]["path"], "web");
    assert_eq!(top_result["repos"][1]["worktrees"][0]["branch"], "main");
    no_path_leaked(&top, &[&root, guard.path()]);

    let log = harness
        .run(serde_json::json!({
            "type": "workspace.git-log", "workspaceId": workspace_id, "repo": "web",
        }))
        .await;
    let result = result_of(&log);
    assert_eq!(result["name"], "web");
    // Still the root's list, so the tree does not shrink once a submodule is open.
    assert_eq!(names(&result), ["relay-canary-tree", "web"]);
    let commits = result["commits"].as_array().expect("commits");
    assert_eq!(commits.len(), 1, "{log}");
    assert_eq!(commits[0]["subject"], "web: 첫 화면");
    let worktrees = result["worktrees"].as_array().expect("worktrees");
    assert_eq!(worktrees.len(), 1, "{log}");
    assert_eq!(worktrees[0]["path"], "web");
    assert_eq!(worktrees[0]["branch"], "main");
    assert_eq!(worktrees[0]["current"], true);
    no_path_leaked(&log, &[&root, guard.path()]);
}

/// The traversal check. A `path` or a `repo` that leaves the workspace is refused with a code, and
/// the canary's contents prove nothing outside was read on the way to saying so.
#[tokio::test]
async fn a_path_out_of_the_workspace_is_refused_and_nothing_outside_is_read() {
    let harness = boot().await;
    let (guard, root, sha) = fixture_repo();
    let outside = guard.path().join("secret.txt");
    assert!(outside.is_file(), "the canary has to exist for this to mean anything");
    let workspace_id = workspace_with_root(&harness, &root).await;

    for path in ["../secret.txt", "/etc/passwd", "app/../../secret.txt"] {
        let event = harness
            .run(serde_json::json!({
                "type": "workspace.git-file-diff",
                "workspaceId": workspace_id,
                "issueCode": CODE,
                "branch": "feature/DEV-1",
                "path": path,
                "side": "worktree",
            }))
            .await;
        assert_eq!(event["type"], "command.rejected", "{path}: {event}");
        assert!(event["code"].is_string(), "{path}: a refusal carries a code: {event}");
        no_path_leaked(&event, &[&root, guard.path()]);
    }

    // The same check guards the repository handle — `..` there would reach a sibling checkout.
    for repo in ["..", "../", "/etc", "sub/../../elsewhere"] {
        let event = harness
            .run(serde_json::json!({
                "type": "workspace.git-commit-files",
                "workspaceId": workspace_id,
                "sha": sha,
                "repo": repo,
            }))
            .await;
        assert_eq!(event["type"], "command.rejected", "{repo}: {event}");
        no_path_leaked(&event, &[&root, guard.path()]);
    }

    // And on `workspace.git-diff`, whose `path` is optional and therefore easy to forget.
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.git-diff",
            "workspaceId": workspace_id,
            "path": "../secret.txt",
        }))
        .await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    no_path_leaked(&event, &[&root, guard.path()]);
}

/// D8. Another server's workspace id is "no such workspace" for every git command too — not "that
/// is server B's", which would confirm the id names something.
#[tokio::test]
async fn another_servers_workspace_is_not_found_for_every_git_command() {
    let harness = boot().await;
    let theirs = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_B, Some("org_9f3c21"), "DEV")
        .await
        .expect("ensure on B");
    let id = theirs.workspace_id;

    for command in [
        serde_json::json!({ "type": "workspace.git-status", "workspaceId": id, "issueCode": CODE }),
        serde_json::json!({ "type": "workspace.git-stages", "workspaceId": id, "issueCodes": [CODE] }),
        serde_json::json!({ "type": "workspace.git-changes", "workspaceId": id, "issueCode": CODE }),
        serde_json::json!({
            "type": "workspace.git-file-diff",
            "workspaceId": id, "issueCode": CODE, "path": "app.js", "side": "worktree",
        }),
        serde_json::json!({ "type": "workspace.git-commit-files", "workspaceId": id, "sha": "abc123" }),
        serde_json::json!({ "type": "workspace.git-log", "workspaceId": id }),
        serde_json::json!({ "type": "workspace.git-diff", "workspaceId": id }),
    ] {
        let event = harness.run(command.clone()).await;
        assert_eq!(event["type"], "command.rejected", "{command}: {event}");
        assert_eq!(event["code"], "workspace_not_found", "{command}: {event}");
    }
}

/// A workspace nobody has chosen a folder for. Design §3: not a silent empty answer — the browser
/// is told the request is waiting on the target computer, which is the only place that can settle
/// it (design §8).
#[tokio::test]
async fn a_workspace_without_a_root_asks_for_the_target_computer() {
    let harness = boot().await;
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), "DEV")
        .await
        .expect("ensure");

    for command in [
        serde_json::json!({
            "type": "workspace.git-status",
            "workspaceId": workspace.workspace_id, "issueCode": CODE,
        }),
        serde_json::json!({
            "type": "workspace.git-changes",
            "workspaceId": workspace.workspace_id, "issueCode": CODE,
        }),
    ] {
        let event = harness.run(command.clone()).await;
        assert_eq!(event["type"], "command.rejected", "{command}: {event}");
        assert_eq!(event["code"], "native_confirm_required", "{command}: {event}");
        assert!(
            event["message"].as_str().expect("message").contains("대상 컴퓨터"),
            "{event}"
        );
    }
}

/// A diff too big to seal is cut and says so, rather than being sent whole or silently ending
/// mid-hunk. `workspace.git-diff` with no path is the whole worktree, which the fixture makes
/// comfortably larger than the cap.
#[tokio::test]
async fn an_oversize_diff_is_cut_and_says_so() {
    let harness = boot().await;
    let (_guard, root, _sha) = fixture_repo();
    let workspace_id = workspace_with_root(&harness, &root).await;

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.git-diff",
            "workspaceId": workspace_id,
        }))
        .await;
    let result = result_of(&event);
    assert_eq!(result["truncated"], true, "{}", &result["diff"].as_str().unwrap_or("")[..80]);
    let diff = result["diff"].as_str().expect("diff");
    assert!(diff.len() <= 512 * 1024, "cut to the cap, not past it: {}", diff.len());
    assert!(diff.contains("big.txt"), "it is still a diff of the file that overflowed");
    no_path_leaked(&event, &[&root]);

    // A caller may ask for less than the cap. It may not ask for more.
    let smaller = harness
        .run(serde_json::json!({
            "type": "workspace.git-diff",
            "workspaceId": workspace_id,
            "maxBytes": 4096,
        }))
        .await;
    assert_eq!(result_of(&smaller)["truncated"], true);
    assert!(result_of(&smaller)["diff"].as_str().expect("diff").len() <= 4096);

    let greedy = harness
        .run(serde_json::json!({
            "type": "workspace.git-diff",
            "workspaceId": workspace_id,
            "maxBytes": 64 * 1024 * 1024u64,
        }))
        .await;
    assert!(
        result_of(&greedy)["diff"].as_str().expect("diff").len() <= 512 * 1024,
        "a request cannot raise the app's own limit"
    );

    // Narrowed to one small file, nothing is cut — the cap is a ceiling, not a habit.
    let narrow = harness
        .run(serde_json::json!({
            "type": "workspace.git-diff",
            "workspaceId": workspace_id,
            "path": "app.js",
        }))
        .await;
    assert_eq!(result_of(&narrow)["truncated"], false, "{narrow}");
    assert!(result_of(&narrow)["diff"]
        .as_str()
        .expect("diff")
        .contains("+console.log(3)"));
    no_path_leaked(&narrow, &[&root]);
}
