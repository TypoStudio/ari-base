//! The workspace registry over the loopback, end to end (RLY-3-2).
//!
//! `src/base/runtime/workspaces.rs`'s own tests cover the registry as a store — minting, D8, the
//! merge, the picker. This file covers the one thing they cannot: **what leaves the machine.**
//! Every assertion is made against the *sealed* plaintext, opened with the keys the browser
//! derived, because on this transport the envelope is the only thing between the answer and
//! whoever is listening on the loopback interface.
//!
//! The property under test throughout is design §5 — "브라우저에 절대 경로를 보내지 않는다". Each
//! test ends by running the whole reply through [`no_path_leaked`], which is the assertion that
//! would fail if a `root` ever found its way into a record, a result or an error message.

use std::sync::Arc;

use ari_base_lib::crypto::frame::Frame;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::workspaces;
use ari_base_lib::transport::{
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

    async fn get(&self, path: &str) -> Reply {
        send(self.port(), "GET", path, &self.headers(), None).await
    }

    /// The sealed body of a 200, as the browser opens it.
    fn opened(&self, reply: &Reply) -> serde_json::Value {
        open_sealed(&self.keys, reply)
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A fresh `cmd_` each call — §3.4 makes a repeated one a de-duplicated resend rather than a
    /// second execution, which is not what any of these tests are about.
    fn command_id(&self) -> String {
        let n = self.next_command.get() + 1;
        self.next_command.set(n);
        format!("cmd_{n:0>22}")
    }

    /// Sends one control command and returns the terminal event the browser reads.
    async fn run(&self, inner: serde_json::Value) -> serde_json::Value {
        let reply = self.run_reply(inner).await;
        self.opened(&reply)
    }

    /// [`Self::run`] without opening the answer, for the refusals that are an HTTP status.
    async fn run_reply(&self, mut inner: serde_json::Value) -> Reply {
        let command_id = self.command_id();
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(CONTROL));
        object.insert("generation".into(), serde_json::json!(0));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), serde_json::Value::Null);

        let frame = self.frame(&command_id, &inner);
        send(
            self.port(),
            "POST",
            "/v1/conversations/-/commands",
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await
    }

    /// A signed, sealed control frame. `generation: 0` is §3.0's value for a command that belongs
    /// to no conversation, which is every command in this file.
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

/// A listener with a session open and the **real** runtime backend attached.
///
/// `RuntimeBackend` rather than a fake: no `workspace.*` command starts a child process, so this
/// exercises the code that ships rather than a stand-in for it.
async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::new());
    common::approve_windows(
        &browsers,
        &[
            ("main", browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
            ("server-1", browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
        ],
    );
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

    let handle = ari_base_lib::transport::start(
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
// Helpers
// ---------------------------------------------------------------------------

/// A checkout the picker can plausibly have returned. The guard has to stay alive for the test.
fn repo(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join(name);
    std::fs::create_dir_all(repo.join("src")).expect("repo");
    (dir, repo)
}

/// Design §5, as an assertion over the whole sealed reply.
///
/// The absolute path of a temporary directory is not the only thing worth checking — a leak could
/// just as easily be the parent, or a path this machine holds for another reason — so the fixed
/// prefixes go in as well. `serde_json`'s output is checked rather than one field: a path that
/// reached *any* part of the answer is a path that left the machine.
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
    for prefix in ["/Users/", "/tmp", "/private/var", "/var/folders", "\"root\""] {
        assert!(
            !text.contains(prefix),
            "`{prefix}` reached the browser: {text}"
        );
    }
}

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `workspace.list` states what a browser needs to choose a project and nothing more: the id, the
/// project it belongs to, its defaults, and **whether** a folder is registered — never where.
#[tokio::test]
async fn the_list_is_masked_and_carries_no_path() {
    let harness = boot().await;
    let (_guard, path) = repo("relay-canary-tree");
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");
    workspaces::set_defaults(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        &workspace.workspace_id,
        &workspaces::Defaults {
            default_runner_id: Some("rnr_claude".into()),
            default_model: Some("sonnet".into()),
            extra_prompt: Some("커밋 메시지는 한국어로".into()),
            default_effort: None,
            owner: None,
        },
    )
    .await
    .expect("defaults");

    let event = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    let list = result_of(&event)["workspaces"].as_array().expect("a list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["workspaceId"], workspace.workspace_id);
    assert_eq!(list[0]["key"], "DEV");
    assert!(list[0].get("orgId").is_none() && list[0].get("projectPrefix").is_none(), "{event}");
    assert_eq!(list[0]["defaultRunnerId"], "rnr_claude");
    assert_eq!(list[0]["defaultModel"], "sonnet");
    assert_eq!(list[0]["hasRoot"], false, "no folder chosen yet");
    assert!(list[0]["registeredAt"].is_string());
    // The stored prompt body goes to this computer's screen, like `root`, so the settings window can
    // show and clear it (README §3.2).
    assert_eq!(list[0]["extraPrompt"], "커밋 메시지는 한국어로", "{event}");
    no_path_leaked(&event, &[&path]);

    // The read route answers the same list without what is for this computer only (README §8).
    let body = harness.opened(&harness.get("/v1/workspaces").await);
    let mut local_only = result_of(&event)["workspaces"].clone();
    local_only[0].as_object_mut().unwrap().remove("extraPrompt");
    assert_eq!(body["workspaces"], local_only);
    no_path_leaked(&body, &[&path]);
}

/// The folder comes from the dialog on this computer and from nowhere else: the command carries no
/// path, because there is no field for one.
///
/// The *answer* does, on this road only (RLY-5-55). Design §5 withholds a **원격** absolute path, and
/// a page on the machine that owns the folder is not remote — it is the screen the dialog just
/// opened on. Telling it "등록됨" and nothing else was the app knowing the answer and refusing to
/// say it. The relayed road still gets nothing: `a_relayed_list_is_told_no_path` below.
#[tokio::test]
async fn register_root_takes_the_folder_from_the_picker_and_the_list_then_says_so() {
    let harness = boot().await;
    let (_guard, path) = repo("relay-canary-tree");
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(path.clone()));

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.register-root",
            "key": "DEV",
        }))
        .await;
    assert_eq!(result_of(&event)["hasRoot"], true, "{event}");
    // Straight back, so the screen can show what was chosen without a second round trip.
    let canonical = std::fs::canonicalize(&path).expect("canonical").display().to_string();
    assert_eq!(result_of(&event)["root"], canonical, "{event}");

    // The app knows the directory…
    assert_eq!(
        workspaces::resolve(harness.ctx.as_ref(), DEPLOYMENT_A, &workspace.workspace_id)
            .expect("resolve")
            .root(),
        Some(std::fs::canonicalize(&path).expect("canonical").as_path())
    );
    // …and the list says the same thing to the same browser.
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert_eq!(result_of(&listed)["workspaces"][0]["hasRoot"], true);
    assert_eq!(result_of(&listed)["workspaces"][0]["root"], canonical, "{listed}");
}

/// The other road, which is the one design §5 is about: a browser somewhere else is told whether a
/// checkout exists and never where it is.
#[tokio::test]
async fn a_relayed_list_is_told_no_path() {
    let harness = boot().await;
    let (_guard, path) = repo("relay-canary-remote");
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(path.clone()));
    harness
        .run(serde_json::json!({
            "type": "workspace.register-root",
            "key": "DEV",
        }))
        .await;

    // `to_json` is what every road that is not the loopback renders, and the loopback is the only
    // caller that passes `local: true` (`transport/local.rs`).
    let row = workspaces::resolve(harness.ctx.as_ref(), DEPLOYMENT_A, &workspace.workspace_id)
        .expect("resolve")
        .to_json();
    assert_eq!(row["hasRoot"], true);
    assert!(row.get("root").is_none(), "{row}");
    no_path_leaked(&row, &[&path]);
}

/// RLY-5-53, protocol v2. A workspace the page has never registered is named by its own key, and
/// the registry row is created on the way to the same dialog. The path is still the picker's alone;
/// naming a key grants nothing.
#[tokio::test]
async fn register_root_by_key_creates_the_workspace_and_still_takes_the_folder_from_the_picker() {
    let harness = boot().await;
    let (_guard, path) = repo("relay-canary-first");
    harness.ctx.ui_script().push_folder(Some(path.clone()));

    let sent = serde_json::json!({ "type": "workspace.register-root", "key": "org_9f3c21/OPS" });
    let event = harness.run(sent.clone()).await;

    assert_eq!(result_of(&event)["hasRoot"], true, "{event}");
    assert_eq!(result_of(&event)["key"], "org_9f3c21/OPS", "{event}");
    // The folder still came from the dialog and from nowhere else — what the *command* carried is
    // the property this test is about, and it named a key, not a path.
    no_path_leaked(&sent, &[&path]);
    // The answer does name it, because the asker is this computer's own page (RLY-5-55).
    let canonical = std::fs::canonicalize(&path).expect("canonical").display().to_string();
    assert_eq!(result_of(&event)["root"], canonical, "{event}");

    // The row exists now, and the list is how the page learns its id.
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    let rows = listed["result"]["workspaces"].as_array().expect("rows").clone();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["key"], "org_9f3c21/OPS");
    assert_eq!(rows[0]["hasRoot"], true);
    assert_eq!(rows[0]["workspaceId"], result_of(&event)["workspaceId"]);
}

/// A key that is not the documented pattern is refused at decode, before any dialog or row.
#[tokio::test]
async fn a_malformed_key_is_refused_before_any_dialog() {
    let harness = boot().await;
    for key in ["../etc", "/abs", "", "a b"] {
        let reply = harness
            .run_reply(serde_json::json!({ "type": "workspace.register-root", "key": key }))
            .await;
        assert_eq!(reply.status, 403, "{key:?}");
    }
    assert!(harness.ctx.ui_script().requests().is_empty(), "no dialog was put up");
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert!(result_of(&listed)["workspaces"].as_array().expect("a list").is_empty());
}

/// RLY-5-56. Three states per field: absent keeps, a value replaces, empty clears.
///
/// Only the first two existed, and the browser's 기본 runner… option produces the third — so a runner
/// once chosen could be swapped but never taken off. The merge kept answering with the old id and
/// the screen looked like it had refused to save.
#[tokio::test]
async fn a_default_can_be_cleared_and_an_absent_field_still_keeps_what_is_stored() {
    let harness = boot().await;
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");

    let set = harness
        .run(serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": workspace.workspace_id,
            "defaultRunnerId": "rnr_claude",
            "defaultModel": "claude-sonnet-5",
        }))
        .await;
    assert_eq!(result_of(&set)["defaultRunnerId"], "rnr_claude", "{set}");

    // Absent: the model is not mentioned, so it survives.
    let kept = harness
        .run(serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": workspace.workspace_id,
            "defaultRunnerId": "rnr_codex",
        }))
        .await;
    assert_eq!(result_of(&kept)["defaultRunnerId"], "rnr_codex", "{kept}");
    assert_eq!(result_of(&kept)["defaultModel"], "claude-sonnet-5", "{kept}");

    // Empty: 기본 runner… — taken off, not left alone.
    let cleared = harness
        .run(serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": workspace.workspace_id,
            "defaultRunnerId": "",
        }))
        .await;
    assert!(result_of(&cleared)["defaultRunnerId"].is_null(), "{cleared}");
    // …and only that field: the model it did not mention is still there.
    assert_eq!(result_of(&cleared)["defaultModel"], "claude-sonnet-5", "{cleared}");

    // It survives a re-read, so the clear was stored rather than only answered.
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert!(result_of(&listed)["workspaces"][0]["defaultRunnerId"].is_null(), "{listed}");
}

/// No dialog could be put up — a locked screen, nobody at the desk, a remote request. Design §3:
/// not a silent failure, and design §8: not something the browser may satisfy instead.
#[tokio::test]
async fn an_unavailable_picker_is_native_confirm_required_and_stores_nothing() {
    let harness = boot().await;
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");

    // Nothing queued on the scripted UI, which is what "no dialog" looks like.
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.register-root",
            "key": "DEV",
        }))
        .await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "native_confirm_required");
    assert!(
        event["message"].as_str().expect("message").contains("대상 컴퓨터"),
        "{event}"
    );

    assert!(
        !workspaces::resolve(harness.ctx.as_ref(), DEPLOYMENT_A, &workspace.workspace_id)
            .expect("still registered")
            .has_root(),
        "a refused pick must not leave a root behind"
    );
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert_eq!(result_of(&listed)["workspaces"][0]["hasRoot"], false);
    no_path_leaked(&event, &[]);
}

/// D8. Another origin's workspace id is "no such workspace" — not "that is origin B's", which
/// would confirm the id names something. And the same key under this origin is this origin's own
/// workspace, never B's (plan P3 §3.2).
#[tokio::test]
async fn another_servers_workspace_is_not_found_rather_than_refused() {
    let harness = boot().await;
    let theirs = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_B, "DEV")
        .await
        .expect("ensure on B");

    for command in [
        serde_json::json!({ "type": "workspace.remove", "workspaceId": theirs.workspace_id }),
        serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": theirs.workspace_id,
            "defaultModel": "opus",
        }),
        serde_json::json!({ "type": "workspace.cli-sessions", "workspaceId": theirs.workspace_id }),
    ] {
        let event = harness.run(command.clone()).await;
        assert_eq!(event["type"], "command.rejected", "{command}: {event}");
        assert_eq!(event["code"], "workspace_not_found", "{command}: {event}");
    }

    // And the session's own origin still sees an empty list rather than B's row.
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert!(result_of(&listed)["workspaces"]
        .as_array()
        .expect("a list")
        .is_empty());

    // B's key, registered from A, is A's own workspace.
    let (_guard, path) = repo("relay-canary-same-key");
    harness.ctx.ui_script().push_folder(Some(path.clone()));
    let mine = harness
        .run(serde_json::json!({ "type": "workspace.register-root", "key": "DEV" }))
        .await;
    assert_eq!(result_of(&mine)["hasRoot"], true, "{mine}");
    assert_ne!(result_of(&mine)["workspaceId"], theirs.workspace_id.as_str());

    // B's workspace is untouched by all of that.
    let still = workspaces::resolve(harness.ctx.as_ref(), DEPLOYMENT_B, &theirs.workspace_id).expect("B's");
    assert!(!still.has_root(), "A's pick did not give B's workspace a folder");
}

/// The defaults survive the round trip and the store, and a command that names one field leaves
/// the others alone.
#[tokio::test]
async fn set_defaults_persists_and_leaves_unnamed_fields_alone() {
    let harness = boot().await;
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");

    harness
        .run(serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": workspace.workspace_id,
            "defaultRunnerId": "rnr_claude",
            "defaultModel": "sonnet",
        }))
        .await;
    let event = harness
        .run(serde_json::json!({
            "type": "workspace.set-defaults",
            "workspaceId": workspace.workspace_id,
            "defaultModel": "opus",
        }))
        .await;
    assert_eq!(result_of(&event)["defaultModel"], "opus");
    assert_eq!(
        result_of(&event)["defaultRunnerId"],
        "rnr_claude",
        "a field the command did not name must not be cleared"
    );

    harness.ctx.reopen_storage();
    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert_eq!(result_of(&listed)["workspaces"][0]["defaultModel"], "opus");
    assert_eq!(
        result_of(&listed)["workspaces"][0]["defaultRunnerId"],
        "rnr_claude"
    );
}

/// Removing a workspace takes it out of the list, and out of the registry RLY-3-3/3-4 resolve
/// through.
#[tokio::test]
async fn remove_takes_the_workspace_out_of_the_list() {
    let harness = boot().await;
    let (_guard, path) = repo("relay-canary-tree");
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(path.clone()));
    harness
        .run(serde_json::json!({
            "type": "workspace.register-root",
            "key": "DEV",
        }))
        .await;

    let event = harness
        .run(serde_json::json!({
            "type": "workspace.remove",
            "workspaceId": workspace.workspace_id,
        }))
        .await;
    assert_eq!(result_of(&event)["removed"], true);

    let listed = harness.run(serde_json::json!({ "type": "workspace.list" })).await;
    assert!(result_of(&listed)["workspaces"]
        .as_array()
        .expect("a list")
        .is_empty());
    no_path_leaked(&listed, &[&path]);
}

/// A workspace with no folder is told to go to the computer rather than being refused: the picker
/// is what the request is actually waiting on. What belongs here is that a read keyed by the
/// workspace answers the same way as the registry commands above. (`workspace.cli-sessions` since
/// P1 removed the git reads this used to ask.)
#[tokio::test]
async fn a_read_on_a_rootless_workspace_asks_for_the_target_computer() {
    let harness = boot().await;
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure");

    let rootless = harness
        .run(serde_json::json!({
            "type": "workspace.cli-sessions",
            "workspaceId": workspace.workspace_id,
        }))
        .await;
    assert_eq!(rootless["code"], "native_confirm_required", "{rootless}");
    no_path_leaked(&rootless, &[]);
}
