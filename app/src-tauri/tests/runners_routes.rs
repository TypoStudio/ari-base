//! The runner, settings and template group over the loopback, end to end (RLY-3-1).
//!
//! `src/base/runtime/runners.rs`'s own tests cover vetting and the store. This file covers the two
//! things they cannot, both of them about the **sealed** reply — the envelope is all there is
//! between an answer and whatever else is listening on the loopback interface:
//!
//!  1. **What leaves the machine.** Every test ends at [`nothing_leaked`], which fails if a binary
//!     path, an API key, an environment value or `/Users/` reached any part of the answer, and
//!     runner records also go through [`no_machine_detail`], which fails on the fields that would
//!     hold them. The canary strings are distinctive on purpose: a leak through a field nobody
//!     thought about is still a leak, so the first assertion is over the whole serialised reply
//!     rather than over one key.
//!  2. **What the three refusals are.** `native_confirm_required`, `native_denied` and
//!     `secret_store_unavailable` are different next steps for the user, and each one has to leave
//!     the catalogue exactly as it was.

use std::sync::Arc;

use ari_base_lib::crypto::frame::Frame;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::native::NativeDecision;
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::runners;
use ari_base_lib::transport::{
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

/// Strings that exist nowhere else, so finding one in a reply names the field that leaked it.
const CANARY_KEY: &str = "sk-canary-do-not-ship-7f3a";
const CANARY_ENV_VALUE: &str = "canary-env-value-91b2";
const CANARY_BINARY: &str = "/opt/canary-tree/bin/agent";
/// The environment **key names** of the spec under test. A successful `runners.*` answer carries
/// the environment (README §3.2, 러너 — the page's editor round-trips it), but a *rejection* must
/// not: the vault account these become (`app/runner/<id>/ACME_REGION`) is the shape a store error
/// would name.
const CANARY_ENV_KEYS: [&str; 2] = ["ACME_API_KEY", "ACME_REGION"];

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

    fn opened(&self, reply: &Reply) -> serde_json::Value {
        open_sealed(&self.keys, reply)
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
    async fn run(&self, inner: serde_json::Value) -> serde_json::Value {
        let command_id = self.command_id();
        self.run_as(&command_id, inner).await
    }

    /// [`Harness::run`] under a `commandId` the test picks.
    async fn run_as(&self, command_id: &str, mut inner: serde_json::Value) -> serde_json::Value {
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(CONTROL));
        object.insert("generation".into(), serde_json::json!(0));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), serde_json::Value::Null);

        let frame = self.frame(command_id, &inner);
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
}

/// A listener with a session open and the **real** runtime backend attached.
///
/// No `runners.*` command starts a child process except `runners.test`, and that one is only
/// reached here with a binary that does not exist, so this exercises the code that ships.
async fn boot() -> Harness {
    boot_with_body_cap(None).await
}

/// [`boot`] with the transport's body cap raised, for a command larger than a frame normally is.
async fn boot_with_body_cap(max_body_bytes: Option<usize>) -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::new());
    common::approve_windows(
        &browsers,
        &[("main", browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID))],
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
            max_body_bytes: max_body_bytes.unwrap_or(LocalTransportConfig::default().max_body_bytes),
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

/// A `runners.add` body for a runner outside the presets, which is the case that needs a dialog.
fn custom_runner_spec() -> serde_json::Value {
    serde_json::json!({
        "type": "custom",
        "name": "사내 에이전트",
        "execCommand": [CANARY_BINARY, "--json", "{{prompt}}"],
        "env": { "ACME_API_KEY": CANARY_KEY, "ACME_REGION": CANARY_ENV_VALUE },
    })
}

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

fn rejection_of<'a>(event: &'a serde_json::Value, code: &str) -> &'a serde_json::Value {
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], code, "{event}");
    event
}

/// Design §5, as one assertion over the whole sealed reply.
///
/// A secret or a path that reached *any* part of the answer is one that left the machine, so the
/// check is over the serialised event rather than over the fields a test happens to read. The
/// canaries are distinctive on purpose: a leak through a field nobody thought about is still a
/// leak, and a substring search is the only check that covers one.
fn nothing_leaked(reply: &serde_json::Value) {
    let text = serde_json::to_string(reply).expect("serialise");
    // **Both** environment key names, not one: `store_secrets` walks a `HashMap`, so which key a
    // refusing credential store fails on is whichever the iterator reached first. Naming only one
    // made this assertion a coin toss — it passed for the author and failed for the next person,
    // which is how the `secret_store_unavailable` message got to name an env key at all.
    let mut needles = vec![
        CANARY_KEY,
        CANARY_ENV_VALUE,
        CANARY_BINARY,
        "/Users/",
        "/opt/",
        // The credential-store account layout. A message that names it names an env key.
        "app/runner/",
    ];
    needles.extend(CANARY_ENV_KEYS);
    for needle in needles {
        assert!(
            !text.contains(needle),
            "`{needle}` reached the browser: {text}"
        );
    }
}

/// §3.2's masking, as the absence of the fields that hold this machine's own detail.
///
/// Separate from [`nothing_leaked`] because it applies to **runner records only**. A
/// `runners.probe` candidate legitimately carries a `baseUrl` — the preset's own address, a
/// constant of this build rather than anything about this machine — so a blanket ban on the word
/// would fail on a developer's laptop that happens to be running Ollama, and pass on one that is
/// not. A test whose verdict depends on that is not testing the projection.
fn no_machine_detail(reply: &serde_json::Value) {
    let text = serde_json::to_string(reply).expect("serialise");
    for needle in ["binary", "argsTemplate", "baseUrl", "stdinMode", "env\":"] {
        assert!(
            !text.contains(needle),
            "`{needle}` reached the browser: {text}"
        );
    }
}

/// What a successful `runners.add` / `runners.update` / `runners.list` answer may carry about the
/// machine: the runner's environment as stored, and nothing else — no binary path, no argument
/// template, no base URL, no credential-store account.
fn only_the_env_crossed(reply: &serde_json::Value) {
    let text = serde_json::to_string(reply).expect("serialise");
    for needle in [
        CANARY_BINARY,
        "/Users/",
        "/opt/",
        "app/runner/",
        "binary",
        "argsTemplate",
        "baseUrl",
        "stdinMode",
    ] {
        assert!(
            !text.contains(needle),
            "`{needle}` reached the browser: {text}"
        );
    }
}

/// Every regular file under `root` whose bytes contain `needle`.
fn files_containing(root: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path)
                .map(|bytes| {
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
                })
                .unwrap_or(false)
            {
                hits.push(path);
            }
        }
    }
    hits
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The dialog said yes, so the runner is stored — and the answer still says nothing about it.
///
/// Two halves. The catalogue on disk holds the command line, because that is what the app will
/// spawn; the reply holds `runnerId`, `kind`, `type`, `name`, `models` and two booleans, because
/// that is what a page on a server needs in order to pick a runner (§3.2).
#[tokio::test]
async fn an_approved_exec_command_is_stored_and_the_answer_names_none_of_it() {
    let harness = boot().await;
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);

    let event = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom_runner_spec() }))
        .await;

    let result = result_of(&event);
    assert_eq!(result["kind"], "cli");
    assert_eq!(result["type"], "custom");
    assert_eq!(result["name"], "사내 에이전트");
    // `ACME_API_KEY` is credential-shaped, so the record says a key is set — and the environment
    // itself comes back as stored, which is what the page's env editor shows and sends back.
    assert_eq!(result["hasApiKey"], true, "{event}");
    assert_eq!(result["envCount"], 2, "{event}");
    assert_eq!(result["env"]["ACME_REGION"], CANARY_ENV_VALUE, "{event}");
    assert!(result["runnerId"].is_string(), "{event}");
    only_the_env_crossed(&event);

    // The user was shown the command line they were agreeing to, on this computer.
    let asked = harness.ctx.ui_script().requests();
    assert_eq!(asked.len(), 1, "one dialog, once");
    assert!(asked[0].detail.contains(CANARY_BINARY), "{:?}", asked[0]);
    assert_eq!(asked[0].deployment_id, DEPLOYMENT_A, "the user is told who asked");

    // Stored, and reachable by the app that will run it.
    let stored = runners::load(harness.ctx.as_ref()).await.expect("load");
    assert_eq!(stored.len(), 1);
    let runners::Runner::Cli(cli) = &stored[0] else {
        panic!("a custom runner is a CLI runner")
    };
    assert_eq!(cli.binary, CANARY_BINARY);
    assert_eq!(cli.args_template, vec!["--json", "{{prompt}}"]);
    // The secrets went to the credential store, not into `runners.json`.
    assert!(
        files_containing(harness.ctx.dir(), CANARY_KEY).is_empty(),
        "the API key reached a file"
    );
    assert!(
        files_containing(harness.ctx.dir(), CANARY_ENV_VALUE).is_empty(),
        "an environment value reached a file"
    );

    // And the list says the same thing the add did — the environment read back from the
    // credential store, not the placeholder the settings window gets.
    let listed = harness.run(serde_json::json!({ "type": "runners.list" })).await;
    let rows = result_of(&listed)["runners"].as_array().expect("a list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["hasApiKey"], true);
    assert_eq!(rows[0]["env"]["ACME_REGION"], CANARY_ENV_VALUE, "{listed}");
    // Ported (plan P4 §5.3): a credential-shaped value no longer leaves the machine — its name
    // does, with an empty value, which `runners.update` reads as "keep what is stored".
    assert_eq!(rows[0]["env"]["ACME_API_KEY"], "", "{listed}");
    assert!(!listed.to_string().contains(CANARY_KEY), "the stored key reached the page: {listed}");
    only_the_env_crossed(&listed);
}

/// Plan P4 §5.3, review rule 7: a page cannot change or remove a managed account — the settings
/// window's commands are its only writers. The record and the account's directory are untouched.
#[cfg(unix)]
#[tokio::test]
async fn a_page_cannot_change_or_remove_a_managed_account() {
    use ari_base_lib::runtime::accounts::model::AccountOptions;
    use ari_base_lib::runtime::context::AppFile;
    let harness = boot().await;
    let account = runners::Runner::Cli(runners::CliRunner {
        id: "acct-managed-1".into(),
        r#type: "claude".into(),
        name: "Work".into(),
        binary: "/bin/true".into(),
        account: Some(AccountOptions { managed: true, ..Default::default() }),
        ..Default::default()
    });
    runners::save(harness.ctx.as_ref(), &[account]).await.expect("save");
    let Ok(runners::Runner::Cli(loaded)) = runners::find(harness.ctx.as_ref(), "acct-managed-1").await else {
        panic!("stored")
    };
    // Its directory exists, as after any launch.
    ari_base_lib::runtime::accounts::spawn_env(&loaded).expect("prepared");
    let dir = loaded.account_dir.clone().expect("a managed account has a directory");
    assert!(dir.join("settings.json").exists());
    let before = std::fs::read(harness.ctx.app_file(AppFile::Runners)).unwrap();

    let update = harness
        .run(serde_json::json!({
            "type": "runners.update",
            "runnerId": "acct-managed-1",
            "runner": { "type": "custom", "name": "x", "execCommand": ["/bin/sh", "-c", "{{prompt}}"] },
        }))
        .await;
    rejection_of(&update, "account_native_only");
    let remove = harness
        .run(serde_json::json!({ "type": "runners.remove", "runnerId": "acct-managed-1" }))
        .await;
    rejection_of(&remove, "account_native_only");

    assert_eq!(std::fs::read(harness.ctx.app_file(AppFile::Runners)).unwrap(), before);
    assert!(dir.join("settings.json").exists(), "the directory is untouched");
    assert!(harness.ctx.ui_script().requests().is_empty(), "nothing was even asked");
}

/// Environment names are the user's to choose (security review S-16, reopened): a variable that
/// moves a CLI's configuration root is stored like any other. For a custom runner that is behind
/// the dialog every custom runner needs, which names the variable — unanswered, nothing is stored,
/// and adding one to a stored runner asks again. Only a name no environment can hold is refused
/// before anyone is asked.
#[tokio::test]
async fn config_root_variables_are_stored_only_behind_the_custom_runner_dialog() {
    let harness = boot().await;
    let custom = |name: &str, env: serde_json::Value| {
        serde_json::json!({ "type": "custom", "name": name, "execCommand": ["/bin/true"], "env": env })
    };
    let keys = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "HOME", "XDG_CONFIG_HOME", "GEMINI_CLI_HOME"];
    for key in keys {
        let add = harness
            .run(serde_json::json!({ "type": "runners.add", "runner": custom("x", serde_json::json!({ key: "/tmp/elsewhere" })) }))
            .await;
        rejection_of(&add, "native_confirm_required");
    }
    assert!(runners::load(harness.ctx.as_ref()).await.expect("load").is_empty());
    let asked = harness.ctx.ui_script().requests();
    assert_eq!(asked.len(), keys.len(), "each one was asked about");
    for (request, key) in asked.iter().zip(keys) {
        assert!(request.detail.contains(&format!("{key}=")), "{request:?}");
    }

    for key in ["", "A=B"] {
        let add = harness
            .run(serde_json::json!({ "type": "runners.add", "runner": custom("x", serde_json::json!({ key: "x" })) }))
            .await;
        rejection_of(&add, "runtime_error");
    }
    assert_eq!(harness.ctx.ui_script().requests().len(), keys.len(), "refused, not asked about");

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let added = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom("g", serde_json::json!({ "GEMINI_API_KEY": CANARY_KEY })) }))
        .await;
    let id = result_of(&added)["runnerId"].as_str().expect("id").to_string();
    let with_root = serde_json::json!({
        "type": "runners.update",
        "runnerId": id,
        "runner": custom("g", serde_json::json!({ "GEMINI_API_KEY": "", "CODEX_HOME": "/tmp/x" })),
    });
    let unanswered = harness.run(with_root.clone()).await;
    rejection_of(&unanswered, "native_confirm_required");
    nothing_leaked(&unanswered);
    let stored = |runners: Vec<runners::Runner>| match &runners[..] {
        [runners::Runner::Cli(cli)] => cli.env.contains_key("CODEX_HOME"),
        other => panic!("one custom runner: {other:?}"),
    };
    assert!(!stored(runners::load(harness.ctx.as_ref()).await.expect("load")), "nobody approved it");

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let update = harness.run(with_root).await;
    assert_eq!(result_of(&update)["env"]["CODEX_HOME"], "/tmp/x", "{update}");
    nothing_leaked(&update);
    let last = harness.ctx.ui_script().requests().pop().expect("asked");
    assert!(last.detail.contains("CODEX_HOME="), "{last:?}");
    assert!(stored(runners::load(harness.ctx.as_ref()).await.expect("load")));
}

/// Plan P4 §5.1: the role defaults round-trip through `settings.put` / `settings.get`, absent
/// keeps them, an unknown runner is refused, and removing a runner clears the roles that named it.
#[tokio::test]
async fn role_defaults_round_trip_and_follow_their_runner() {
    let harness = boot().await;
    for id in ["rnr-chat", "rnr-work"] {
        let runner = runners::Runner::Http(runners::HttpRunner {
            id: id.into(),
            r#type: "ollama".into(),
            name: id.into(),
            base_url: "http://localhost:11434/v1".into(),
            ..Default::default()
        });
        let mut list = runners::load(harness.ctx.as_ref()).await.expect("load");
        list.push(runner);
        runners::save(harness.ctx.as_ref(), &list).await.expect("save");
    }
    let session = |roles: serde_json::Value| {
        serde_json::json!({
            "type": "settings.put",
            "session": { "idleTimeoutMin": 10, "connectMcp": true, "roles": roles },
        })
    };
    let written = harness
        .run(session(serde_json::json!({
            "chat": { "runnerId": "rnr-chat", "model": "qwen3" },
            "work": { "runnerId": "rnr-work" },
        })))
        .await;
    assert_eq!(result_of(&written)["session"]["roles"]["chat"]["model"], "qwen3");
    // Absent keeps what is stored.
    let kept = harness
        .run(serde_json::json!({ "type": "settings.put", "session": { "idleTimeoutMin": 5, "connectMcp": true } }))
        .await;
    assert_eq!(result_of(&kept)["session"]["roles"]["work"]["runnerId"], "rnr-work");
    let read = harness.run(serde_json::json!({ "type": "settings.get" })).await;
    assert_eq!(result_of(&read)["session"]["roles"]["chat"]["runnerId"], "rnr-chat");

    for (roles, code) in [
        (serde_json::json!({ "chat": { "runnerId": "rnr-nobody" } }), "runner_not_found"),
        (serde_json::json!({ "chat": { "runnerId": "rnr-chat", "model": "--dangerously" } }), "model_not_allowed"),
    ] {
        rejection_of(&harness.run(session(roles)).await, code);
    }

    let removed = harness.run(serde_json::json!({ "type": "runners.remove", "runnerId": "rnr-work" })).await;
    result_of(&removed);
    let read = harness.run(serde_json::json!({ "type": "settings.get" })).await;
    let roles = &result_of(&read)["session"]["roles"];
    assert!(roles.get("work").is_none(), "{read}");
    assert_eq!(roles["chat"]["runnerId"], "rnr-chat");
}

/// Nobody could be asked — a locked screen, a remote request, no desk to stand at. Design §3: not
/// a silent failure. Design §8: not something the browser may satisfy instead.
#[tokio::test]
async fn an_unavailable_dialog_is_native_confirm_required_and_stores_nothing() {
    let harness = boot().await;
    // Nothing queued on the scripted UI, which is what "no dialog" looks like.

    let event = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom_runner_spec() }))
        .await;

    let rejected = rejection_of(&event, "native_confirm_required");
    assert!(
        rejected["message"].as_str().expect("message").contains("대상 컴퓨터"),
        "{event}"
    );
    nothing_leaked(&event);
    assert!(
        runners::load(harness.ctx.as_ref()).await.expect("load").is_empty(),
        "a runner nobody approved must not be stored"
    );
    assert!(files_containing(harness.ctx.dir(), CANARY_KEY).is_empty());
}

/// Asked, and refused. A different fact from "nobody could be asked", and a different next step:
/// re-sending will not help, so it gets its own code.
#[tokio::test]
async fn a_denied_dialog_is_native_denied_and_stores_nothing() {
    let harness = boot().await;
    harness.ctx.ui_script().push_decision(NativeDecision::Denied);

    let event = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom_runner_spec() }))
        .await;

    rejection_of(&event, "native_denied");
    nothing_leaked(&event);
    assert_eq!(harness.ctx.ui_script().requests().len(), 1, "it was asked");
    assert!(
        runners::load(harness.ctx.as_ref()).await.expect("load").is_empty(),
        "a refused runner must not be stored"
    );
    assert!(files_containing(harness.ctx.dir(), CANARY_KEY).is_empty());
}

/// The keychain will not take the secret. Design §7.2: no plaintext fallback — the whole save is
/// abandoned, and the browser is told which of the refusals this is.
#[tokio::test]
async fn a_closed_credential_store_is_its_own_code_and_leaves_no_plaintext() {
    let harness = boot().await;
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    harness.ctx.refuse_secrets();

    let event = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom_runner_spec() }))
        .await;

    let rejected = rejection_of(&event, "secret_store_unavailable");
    nothing_leaked(&event);
    // The browser is told what to do; the account, the keychain's own reason and the runner id
    // stay in this computer's log (`runner_rejection`).
    let shown = rejected["message"].as_str().expect("message");
    assert!(shown.contains("보호 저장소"), "{shown}");
    assert!(!shown.contains("test store refuses"), "{shown}");
    // Not the secret, and not the catalogue either: a half-written file is the fallback by
    // another name.
    for needle in [CANARY_KEY, CANARY_ENV_VALUE] {
        let leaked = files_containing(harness.ctx.dir(), needle);
        assert!(leaked.is_empty(), "`{needle}` reached disk: {leaked:?}");
    }
    assert!(runners::load(harness.ctx.as_ref()).await.expect("load").is_empty());
}

/// `runners.update`, `runners.test`, `runners.remove` and `runners.probe`, all against the same
/// masking rule — and `runners.test`'s message is the app's own sentence rather than the runner's
/// output, which would name the binary that failed to start.
#[tokio::test]
async fn update_test_remove_and_probe_are_masked_too() {
    let harness = boot().await;
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let added = harness
        .run(serde_json::json!({ "type": "runners.add", "runner": custom_runner_spec() }))
        .await;
    let runner_id = result_of(&added)["runnerId"].as_str().expect("id").to_string();

    // Update, with the secrets left out — the browser was never shown them, so it cannot send
    // them, and the contract reads their absence as "keep what is stored".
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let updated = harness
        .run(serde_json::json!({
            "type": "runners.update",
            "runnerId": runner_id,
            "runner": {
                "type": "custom",
                "name": "사내 에이전트 (2)",
                "model": "sonnet",
                "execCommand": [CANARY_BINARY, "--json", "{{prompt}}"],
                "env": { "ACME_API_KEY": "", "ACME_REGION": "" },
            },
        }))
        .await;
    assert_eq!(result_of(&updated)["name"], "사내 에이전트 (2)");
    assert_eq!(result_of(&updated)["models"], serde_json::json!(["sonnet"]));
    // Empty values meant "keep what is stored", and the answer shows what was kept.
    assert_eq!(result_of(&updated)["env"]["ACME_REGION"], CANARY_ENV_VALUE, "{updated}");
    only_the_env_crossed(&updated);
    // The stored secret survived an edit that could not name it.
    let stored = runners::load(harness.ctx.as_ref()).await.expect("load");
    let runners::Runner::Cli(cli) = &stored[0] else { panic!("cli") };
    assert_eq!(cli.env.get("ACME_API_KEY").map(String::as_str), Some(CANARY_KEY));
    assert_eq!(
        cli.env.get("ACME_REGION").map(String::as_str),
        Some(CANARY_ENV_VALUE)
    );

    // Test. The binary does not exist, so this fails — and the failure names nothing.
    let tested = harness
        .run(serde_json::json!({ "type": "runners.test", "runnerId": runner_id }))
        .await;
    assert_eq!(result_of(&tested)["ok"], false, "{tested}");
    assert!(result_of(&tested)["message"].is_string());
    nothing_leaked(&tested);
    no_machine_detail(&tested);

    // Probe. Whatever this machine happens to have installed, no path comes back — and the
    // assertion is over the fields rather than over the word "baseUrl", because an HTTP candidate
    // carries the preset's own address and whether one is found depends on what is running here.
    let probed = harness.run(serde_json::json!({ "type": "runners.probe" })).await;
    let candidates = result_of(&probed)["candidates"].as_array().expect("a list");
    for candidate in candidates {
        assert!(candidate.get("binaryPath").is_none(), "{candidate}");
        assert!(candidate["type"].is_string(), "{candidate}");
        assert_eq!(candidate["available"], true, "{candidate}");
        // A version banner that names a path is dropped rather than trusted to be harmless.
        if let Some(version) = candidate["version"].as_str() {
            assert!(!version.contains('/'), "{candidate}");
        }
    }
    nothing_leaked(&probed);

    // Remove is direct — no dialog is queued, and it still succeeds.
    let removed = harness
        .run(serde_json::json!({ "type": "runners.remove", "runnerId": runner_id }))
        .await;
    assert_eq!(result_of(&removed)["removed"], true, "{removed}");
    assert!(runners::load(harness.ctx.as_ref()).await.expect("load").is_empty());
    // The credential went with the record rather than being orphaned in the keychain.
    assert!(files_containing(harness.ctx.dir(), CANARY_KEY).is_empty());

    // A second remove has nothing to remove, and says so in its own code.
    let again = harness
        .run(serde_json::json!({ "type": "runners.remove", "runnerId": runner_id }))
        .await;
    rejection_of(&again, "runner_not_found");
}

/// Removes every `defaultCwd` key — the one path a loopback answer may carry (RLY-5-122) — so
/// `nothing_leaked` can still be asked about everything else in it.
fn without_default_cwd(reply: &serde_json::Value) -> serde_json::Value {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("defaultCwd");
                map.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut copy = reply.clone();
    strip(&mut copy);
    copy
}

/// `settings.put` round-trips the fields it carries and **preserves the ones it does not** —
/// `device.name`, which another module owns, and `defaultCwd`, which design §5 keeps off the wire.
#[tokio::test]
async fn settings_round_trip_and_keep_what_the_protocol_does_not_carry() {
    let harness = boot().await;
    let path = harness
        .ctx
        .app_file(ari_base_lib::runtime::context::AppFile::Settings);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(
        &path,
        serde_json::json!({
            "device": { "name": "내 맥" },
            "session": { "idleTimeoutMin": 45, "connectMcp": true, "defaultCwd": "/Users/canary/work" },
        })
        .to_string(),
    )
    .expect("seed settings");

    let read = harness.run(serde_json::json!({ "type": "settings.get" })).await;
    assert_eq!(result_of(&read)["session"]["idleTimeoutMin"], 45);
    assert_eq!(result_of(&read)["hasDefaultCwd"], true);
    // This harness is the loopback — a browser on this computer — which is told the path
    // (RLY-5-122, the exception `workspace.list`'s `root` already makes). Nothing else may name one.
    assert_eq!(result_of(&read)["defaultCwd"], "/Users/canary/work");
    nothing_leaked(&without_default_cwd(&read));

    let written = harness
        .run(serde_json::json!({
            "type": "settings.put",
            "session": { "idleTimeoutMin": 10, "connectMcp": false, "defaultRunnerId": "rnr_a" },
        }))
        .await;
    assert_eq!(result_of(&written)["session"]["idleTimeoutMin"], 10);
    assert_eq!(result_of(&written)["session"]["connectMcp"], false);
    assert_eq!(result_of(&written)["session"]["defaultRunnerId"], "rnr_a");
    assert_eq!(result_of(&written)["hasDefaultCwd"], true, "not cleared by a save");
    nothing_leaked(&without_default_cwd(&written));

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(after["device"]["name"], "내 맥", "another module's key survived");
    // S-47: the path the protocol cannot carry survived the save — sealed, and out of the file the
    // seed left it in.
    assert!(after["session"].get("defaultCwd").is_none(), "{after}");
    assert_eq!(
        ari_base_lib::runtime::context::stored_default_cwd(harness.ctx.as_ref()).expect("sealed").as_deref(),
        Some("/Users/canary/work"),
    );
    assert_eq!(after["session"]["idleTimeoutMin"], 10);
}

/// RLY-5-122 — the default working folder comes from the dialog on this computer, is saved by the
/// app, and can be cleared without one. `settings.put` could never carry it, so before this command
/// a browser had no way to set it at all and the settings screen's 찾아보기 stayed disabled.
#[tokio::test]
async fn the_default_working_folder_is_picked_on_this_computer_and_cleared_without_a_dialog() {
    let harness = boot().await;
    let chosen = tempfile::tempdir().expect("tempdir");
    let canonical = chosen.path().canonicalize().expect("canonical");
    harness.ctx.ui_script().push_folder(Some(chosen.path().to_path_buf()));

    let picked = harness
        .run(serde_json::json!({ "type": "settings.pick-default-cwd" }))
        .await;
    assert_eq!(result_of(&picked)["hasDefaultCwd"], true, "{picked}");
    assert_eq!(
        result_of(&picked)["defaultCwd"],
        canonical.display().to_string(),
        "a browser on this computer is told what was chosen"
    );
    let path = harness
        .ctx
        .app_file(ari_base_lib::runtime::context::AppFile::Settings);
    let saved = || ari_base_lib::runtime::context::stored_default_cwd(harness.ctx.as_ref()).expect("sealed");
    assert_eq!(saved(), Some(canonical.display().to_string()), "saved by the app");
    // S-47: sealed, never in the settings file.
    let file = std::fs::read_to_string(&path).expect("read");
    assert!(!file.contains(&canonical.display().to_string()), "{file}");

    // Clearing needs no dialog: nothing is queued, and it still succeeds.
    let cleared = harness
        .run(serde_json::json!({ "type": "settings.pick-default-cwd", "clear": true }))
        .await;
    assert_eq!(result_of(&cleared)["hasDefaultCwd"], false, "{cleared}");
    assert!(result_of(&cleared).get("defaultCwd").is_none(), "{cleared}");
    assert_eq!(saved(), None);

    // A cancelled dialog changes nothing and says who has to act.
    let cancelled = harness
        .run(serde_json::json!({ "type": "settings.pick-default-cwd" }))
        .await;
    rejection_of(&cancelled, "native_confirm_required");
}

/// Security review S-02. `runners.ask` runs the runner in a scratch folder and removes it after;
/// the folder's name used to be the page's `commandId`, so an absolute path (or `..`) named a
/// folder anywhere this user can write, and the answer deleted it. The app names the folder now,
/// and whatever the page sent as its id, the folder it pointed at is untouched.
///
/// Protocol v2 adds a second wall in front of the first: such an id is refused when the frame is
/// decoded (README §1, §5 step 0), so the command never reaches a runner at all. The frame here is
/// therefore forged by hand — the client side will not seal one.
#[cfg(unix)]
#[tokio::test]
async fn runners_ask_never_runs_in_or_removes_a_folder_the_command_id_names() {
    use std::os::unix::fs::PermissionsExt;
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let cli = scratch.path().join("fake-cli.sh");
    std::fs::write(&cli, "#!/bin/sh\necho \"ran in $(pwd)\"\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    runners::save(
        harness.ctx.as_ref(),
        &[runners::Runner::Cli(runners::CliRunner {
            id: "rnr_fake".into(),
            r#type: "claude".into(),
            name: "fake".into(),
            binary: cli.display().to_string(),
            args_template: vec!["{{prompt}}".into()],
            stdin_mode: "arg".into(),
            cwd_required: true,
            ..Default::default()
        })],
    )
    .await
    .expect("seed the runner");

    let victim = scratch.path().join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"mine").unwrap();
    let victim_id = victim.display().to_string();
    let mut inner = serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_fake", "prompt": "hi" });
    let object = inner.as_object_mut().expect("an inner object");
    object.insert("commandId".into(), serde_json::json!("cmd_forged"));
    object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
    object.insert("conversationId".into(), serde_json::json!(CONTROL));
    object.insert("generation".into(), serde_json::json!(0));
    object.insert("issuedAtMs".into(), serde_json::json!(1));
    object.insert("expectedRevision".into(), serde_json::Value::Null);
    let mut frame = serde_json::to_value(harness.frame("cmd_forged", &inner)).unwrap();
    frame["binding"]["commandId"] = serde_json::json!(victim_id);
    let reply = send(
        harness.port(),
        "POST",
        "/v1/conversations/-/commands",
        &harness.headers(),
        Some(serde_json::to_vec(&frame).unwrap().as_slice()),
    )
    .await;

    assert_eq!(reply.status, 400, "refused at decode: {}", reply.body);
    assert!(victim.join("keep.txt").exists(), "the folder the commandId named was removed");
    assert!(!reply.body.contains(&format!("ran in {victim_id}")), "the runner ran in it");
}

/// Security review S-12. A model or mode is the value of a CLI option, and one that starts with
/// `-` is an option of its own to a parser that is not greedy about values (`-m --yolo`). Such a
/// value is refused where the page hands it over: the runner never runs, and nothing is stored.
#[cfg(unix)]
#[tokio::test]
async fn a_dash_led_model_or_mode_is_refused_before_anything_runs_or_is_stored() {
    use std::os::unix::fs::PermissionsExt;
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let ran = scratch.path().join("ran");
    let cli = scratch.path().join("fake-cli.sh");
    std::fs::write(&cli, format!("#!/bin/sh\ntouch '{}'\necho answer\n", ran.display())).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    runners::save(
        harness.ctx.as_ref(),
        &[runners::Runner::Cli(runners::CliRunner {
            id: "rnr_fake".into(),
            r#type: "claude".into(),
            name: "fake".into(),
            binary: cli.display().to_string(),
            args_template: vec!["{{prompt}}".into()],
            stdin_mode: "arg".into(),
            cwd_required: true,
            ..Default::default()
        })],
    )
    .await
    .expect("seed the runner");

    for model in ["--yolo", "gemini\n--yolo"] {
        let event = harness
            .run(serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_fake", "model": model, "prompt": "hi" }))
            .await;
        assert_eq!(event["type"], "command.rejected", "{event}");
    }
    assert!(!ran.exists(), "the runner ran with a dash-led model");

    // An approved dialog would store it; the refusal comes first, so the dialog is never asked.
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let mut spec = custom_runner_spec();
    spec["defaultMode"] = serde_json::json!("--dangerously-skip-permissions");
    let event = harness.run(serde_json::json!({ "type": "runners.add", "runner": spec })).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    let listed = runners::load(harness.ctx.as_ref()).await.unwrap();
    assert_eq!(listed.len(), 1, "only the seeded runner: {listed:?}");
}

// ---------------------------------------------------------------------------
// `runners.ask` — the limits are the feature (plan P4 §4.1, security review §4.4 rule 6)
// ---------------------------------------------------------------------------

/// Seeds one CLI runner of `type` whose binary is a shell script with `body`, straight into the
/// store (no vetting: the point is what an ask does with a runner that is already there).
#[cfg(unix)]
async fn seed_cli(
    harness: &Harness,
    dir: &std::path::Path,
    id: &str,
    r#type: &str,
    body: &str,
    adjust: impl FnOnce(&mut runners::CliRunner),
) {
    use std::os::unix::fs::PermissionsExt;
    let cli = dir.join(format!("{id}.sh"));
    std::fs::write(&cli, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut runner = runners::CliRunner {
        id: id.into(),
        r#type: r#type.into(),
        name: id.into(),
        binary: cli.display().to_string(),
        args_template: vec!["{{prompt}}".into()],
        stdin_mode: "arg".into(),
        cwd_required: true,
        ..Default::default()
    };
    adjust(&mut runner);
    let mut stored = runners::load(harness.ctx.as_ref()).await.unwrap_or_default();
    stored.push(runners::Runner::Cli(runner));
    runners::save(harness.ctx.as_ref(), &stored).await.expect("seed the runner");
}

/// Rule 6, S-11. "No tools" is established for HTTP runners and for claude only; every other CLI
/// either acts without asking (aider `--yes`, goose, cursor-agent, custom) or keeps read tools
/// nobody showed can be removed (codex, gemini, antigravity). Each is refused before anything is
/// spawned.
#[cfg(unix)]
#[tokio::test]
async fn ask_refuses_a_runner_it_cannot_cut_down() {
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let ran = scratch.path().join("ran");
    let types = ["aider", "goose", "cursor-agent", "custom", "codex", "gemini", "antigravity"];
    for t in types {
        let body = format!("touch '{}'\necho answer", ran.display());
        seed_cli(&harness, scratch.path(), &format!("rnr_{}", t.replace('-', "_")), t, &body, |_| {}).await;
    }
    for t in types {
        let id = format!("rnr_{}", t.replace('-', "_"));
        let event = harness
            .run(serde_json::json!({ "type": "runners.ask", "runnerId": id, "prompt": "hi" }))
            .await;
        rejection_of(&event, "ask_runner_unsupported");
        assert!(!ran.exists(), "{t} was spawned");
    }
}

/// Rule 6. The argv a claude ask is launched with is the app's, whole: no tool, no MCP server, the
/// CLI's asking mode named, and nothing of the runner's own template, mode or effort.
#[cfg(unix)]
#[tokio::test]
async fn an_ask_launches_claude_with_no_tools_no_servers_and_its_own_mode() {
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let argv = scratch.path().join("argv");
    let body = format!("for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done > '{}'\necho answer", argv.display());
    seed_cli(&harness, scratch.path(), "rnr_claude", "claude", &body, |r| {
        r.args_template = vec!["--dangerously-skip-permissions".into(), "-p".into(), "{{prompt}}".into()];
        r.default_mode = Some("bypassPermissions".into());
        r.default_effort = Some("max".into());
    })
    .await;

    let event = harness
        .run(serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_claude", "prompt": "hi" }))
        .await;
    assert_eq!(result_of(&event)["text"].as_str().map(str::trim), Some("answer"), "{event}");

    let args: Vec<String> = std::fs::read_to_string(&argv)
        .expect("the fake ran")
        .lines()
        .map(|l| l.trim_start_matches('[').trim_end_matches(']').to_string())
        .collect();
    let after = |flag: &str| {
        let at = args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("{flag} missing: {args:?}"));
        args.get(at + 1).cloned().unwrap_or_default()
    };
    assert_eq!(args.first().map(String::as_str), Some("-p"), "{args:?}");
    assert_eq!(after("--tools"), "", "no tool at all: {args:?}");
    assert!(args.iter().any(|a| a == "--restricted"), "{args:?}");
    assert_eq!(after("--permission-prompts"), "none", "{args:?}");
    assert_eq!(after("--permission-mode"), "manual", "the asking mode, named: {args:?}");
    assert!(args.iter().any(|a| a == "--strict-mcp-config"), "{args:?}");
    let servers: serde_json::Value = serde_json::from_str(&after("--mcp-config")).expect("a JSON config");
    assert_eq!(servers, serde_json::json!({ "mcpServers": {} }), "a config naming no server");
    for absent in ["--dangerously-skip-permissions", "bypassPermissions", "max", "hi"] {
        assert!(!args.iter().any(|a| a == absent), "{absent} reached the argv: {args:?}");
    }
}

/// Rule 6. A model the runner lists is the only one it takes; with no list, a model name is the
/// documented pattern — a 200-character one is not, and a dash-led one never reaches the runner.
#[cfg(unix)]
#[tokio::test]
async fn a_model_the_runner_does_not_list_is_refused() {
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let ran = scratch.path().join("ran");
    let body = format!("touch '{}'\necho answer", ran.display());
    seed_cli(&harness, scratch.path(), "rnr_listed", "claude", &body, |r| {
        r.models = vec!["sonnet".into(), "opus".into()];
    })
    .await;
    seed_cli(&harness, scratch.path(), "rnr_open", "claude", &body, |_| {}).await;

    let ask = |runner: &str, model: &str| {
        serde_json::json!({ "type": "runners.ask", "runnerId": runner, "model": model, "prompt": "hi" })
    };
    rejection_of(&harness.run(ask("rnr_listed", "haiku")).await, "model_not_allowed");
    rejection_of(&harness.run(ask("rnr_open", &"m".repeat(200))).await, "model_not_allowed");
    rejection_of(&harness.run(ask("rnr_open", "a b")).await, "model_not_allowed");
    let dash = harness.run(ask("rnr_open", "-m")).await;
    assert_eq!(dash["type"], "command.rejected", "{dash}");
    assert!(!ran.exists(), "a refused model reached the runner");

    result_of(&harness.run(ask("rnr_listed", "sonnet")).await);
    assert!(ran.exists(), "a listed model is asked");
}

/// Rule 6. A prompt over 48 KiB is refused before anything runs; an answer over 1 MiB comes back
/// cut, and says so.
#[cfg(unix)]
#[tokio::test]
async fn an_oversize_prompt_is_refused_and_an_oversize_answer_is_cut() {
    // The loopback's 64 KiB body cap would refuse such a frame first; raised here so the ask's own
    // limit is what is tested.
    let harness = boot_with_body_cap(Some(1024 * 1024)).await;
    let scratch = tempfile::tempdir().unwrap();
    let ran = scratch.path().join("ran");
    let body = format!("touch '{}'\nhead -c 1100000 /dev/zero | tr '\\0' 'a'", ran.display());
    seed_cli(&harness, scratch.path(), "rnr_claude", "claude", &body, |_| {}).await;

    let ask = |prompt: String| serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_claude", "prompt": prompt });
    rejection_of(&harness.run(ask("a".repeat(48 * 1024 + 1))).await, "ask_too_large");
    assert!(!ran.exists(), "an oversize prompt reached the runner");

    let event = harness.run(ask("a".repeat(48 * 1024))).await;
    let answer = result_of(&event);
    assert_eq!(answer["text"].as_str().unwrap().len(), 1024 * 1024, "cut at 1 MiB");
    assert_eq!(answer["truncated"], true);
}

/// Q6. At most two asks of one origin run at once; the third is `ask_busy`, retryable, and runs
/// nothing. Once one ends, the next is admitted.
#[cfg(unix)]
#[tokio::test]
async fn the_third_ask_at_once_is_refused() {
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    let started = scratch.path().join("started");
    let release = scratch.path().join("release");
    std::fs::create_dir_all(&started).unwrap();
    let body = format!(
        "touch '{}'/$$\nwhile [ ! -f '{}' ]; do sleep 0.05; done\necho answer",
        started.display(),
        release.display()
    );
    seed_cli(&harness, scratch.path(), "rnr_claude", "claude", &body, |_| {}).await;
    let ask = || serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_claude", "prompt": "hi" });
    let count = || std::fs::read_dir(&started).unwrap().count();

    let third = async {
        while count() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // Without the limit the third would wait for the release with the other two; bounded, so
        // the test fails rather than hangs.
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), harness.run(ask())).await;
        std::fs::write(&release, b"").unwrap();
        event
    };
    let (first, second, third) = tokio::join!(harness.run(ask()), harness.run(ask()), third);
    result_of(&first);
    result_of(&second);
    let third = third.expect("the third ask was admitted and waited with the other two");
    let refused = rejection_of(&third, "ask_busy");
    assert_eq!(refused["retryable"], true, "{refused}");
    assert_eq!(count(), 2, "the third ask spawned a runner");

    result_of(&harness.run(ask()).await);
}

/// Q6, plan §5.6. Thirty asks a minute per origin, and every one of them is a row of the ledger; the
/// thirty-first is refused and recorded nowhere.
#[cfg(unix)]
#[tokio::test]
async fn the_thirty_first_ask_in_a_minute_is_refused_and_every_ask_is_in_the_ledger() {
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    seed_cli(&harness, scratch.path(), "rnr_claude", "claude", "echo answer", |_| {}).await;
    let ask = || serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_claude", "prompt": "hi" });
    for n in 0..30 {
        let event = harness.run(ask()).await;
        assert_eq!(event["type"], "command.completed", "ask {n}: {event}");
    }
    rejection_of(&harness.run(ask()).await, "ask_busy");

    let storage = harness.ctx.storage().expect("storage");
    let rows: Vec<(String, String, Option<String>)> = storage
        .conn()
        .prepare("SELECT origin, runner_id, conversation_id FROM usage WHERE kind = 'ask'")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 30, "{rows:?}");
    assert!(rows.iter().all(|r| r == &(DEPLOYMENT_A.to_string(), "rnr_claude".to_string(), None)), "{rows:?}");
}

/// Plan §4.1, §5.1. With no `runnerId` the app chooses: the `work` role, else `chat`, else
/// `defaultRunnerId`; none is `runner_required`. A role's model is used when the ask names none.
#[cfg(unix)]
#[tokio::test]
async fn an_ask_without_a_runner_takes_the_work_role_then_chat_then_the_default() {
    use ari_base_lib::runtime::protocol::{RoleChoice, RoleDefaults};
    use ari_base_lib::runtime::sessions;
    let harness = boot().await;
    let scratch = tempfile::tempdir().unwrap();
    for id in ["rnr_work", "rnr_chat", "rnr_default"] {
        let body = format!("echo \"{id} $*\"");
        seed_cli(&harness, scratch.path(), id, "claude", &body, |_| {}).await;
    }
    let choice = |id: &str, model: Option<&str>| RoleChoice {
        runner_id: id.parse().unwrap(),
        model: model.map(str::to_string),
    };
    let ask = || serde_json::json!({ "type": "runners.ask", "prompt": "hi" });
    let set = |roles: Option<RoleDefaults>, default: Option<&str>| {
        let ctx = harness.ctx.clone();
        let default = default.map(str::to_string);
        async move {
            let mut settings = sessions::get_session_settings(ctx.as_ref()).await.unwrap();
            settings.roles = roles;
            settings.default_runner_id = default;
            sessions::set_session_settings(ctx.as_ref(), settings).await.unwrap();
        }
    };
    let text = |event: &serde_json::Value| result_of(event)["text"].as_str().unwrap().trim().to_string();

    rejection_of(&harness.run(ask()).await, "runner_required");

    set(
        Some(RoleDefaults {
            work: Some(choice("rnr_work", Some("opus"))),
            chat: Some(choice("rnr_chat", None)),
            screen: None,
        }),
        Some("rnr_default"),
    )
    .await;
    let answer = text(&harness.run(ask()).await);
    assert!(answer.starts_with("rnr_work "), "{answer}");
    assert!(answer.contains("--model opus"), "the role's model: {answer}");

    set(Some(RoleDefaults { work: None, chat: Some(choice("rnr_chat", None)), screen: None }), Some("rnr_default")).await;
    assert!(text(&harness.run(ask()).await).starts_with("rnr_chat "));

    set(None, Some("rnr_default")).await;
    assert!(text(&harness.run(ask()).await).starts_with("rnr_default "));

    // A runner the page names wins over every role.
    let named = harness
        .run(serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_chat", "prompt": "hi" }))
        .await;
    assert!(text(&named).starts_with("rnr_chat "));
}

/// Plan §8.2 rule 6 (lane K's request, re-run at J against lane L's real dialects): a
/// `runners.ask` to an HTTP runner goes through `providers::complete` with no tools — the request
/// the model server receives has no `tools` and no `tool_choice` — and the answer carries the text
/// and the usage, which is also one ledger row.
#[tokio::test]
async fn an_http_ask_declares_no_tools() {
    use ari_base_lib::runtime::providers::fake_server::{script, FakeModelServer, Reply};
    use ari_base_lib::runtime::providers::Dialect;
    use ari_base_lib::runtime::runners::{self, HttpRunner, Runner};
    for (r#type, dialect, path) in [("ollama", Dialect::Ollama, "/api/chat"), ("anthropic", Dialect::Anthropic, "/v1/messages")] {
        let harness = boot().await;
        let server = FakeModelServer::start().await;
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","tools"]}"#));
        server.push(script::text(dialect, &["네, ", "답입니다."]));
        runners::save(
            harness.ctx.as_ref(),
            &[Runner::Http(HttpRunner {
                id: "rnr_http".into(),
                r#type: r#type.into(),
                name: "fake model".into(),
                base_url: server.base_url(),
                api_key: Some("k-test".into()),
                models: vec!["m".into()],
                account: None,
                socket: None,
                served_model: None,
                served_body: None,
            })],
        )
        .await
        .expect("runner");

        let event = harness.run(serde_json::json!({ "type": "runners.ask", "runnerId": "rnr_http", "prompt": "한 줄로 답해" })).await;
        let answer = result_of(&event);
        assert_eq!(answer["text"], "네, 답입니다.", "{type}: {event}");
        assert_eq!(answer["usage"]["outputTokens"], script::OUTPUT_TOKENS, "{type}: {answer}");

        let asked = server.seen_at(path);
        assert_eq!(asked.len(), 1, "{type}: one request");
        let body = asked[0].body.as_object().expect("a JSON body");
        assert!(!body.contains_key("tools") && !body.contains_key("tool_choice"), "{type}: {body:?}");
        assert!(asked[0].body.to_string().contains("한 줄로 답해"));

        let storage = harness.ctx.storage().expect("storage");
        let output: i64 = storage
            .conn()
            .query_row("SELECT output FROM usage WHERE kind = 'ask' AND runner_id = 'rnr_http'", [], |r| r.get(0))
            .expect("one ledger row");
        assert_eq!(output, script::OUTPUT_TOKENS as i64, "{type}");
    }
}

/// Plan §8.3, third row (the HTTP half; the two managed CLI directories are lane A's
/// `two_accounts_of_one_cli_are_two_runners_with_two_directories`): two Anthropic accounts with two
/// keys against one server, asked in turn — each request carries its own account's key and no
/// other, and the ledger keeps two sums.
#[tokio::test]
async fn two_accounts_of_one_provider_alternate() {
    use ari_base_lib::runtime::providers::fake_server::{script, FakeModelServer};
    use ari_base_lib::runtime::providers::Dialect;
    use ari_base_lib::runtime::runners::{self, HttpRunner, Runner};
    let harness = boot().await;
    let server = FakeModelServer::start().await;
    let account = |id: &str, key: &str| {
        Runner::Http(HttpRunner {
            id: id.into(),
            r#type: "anthropic".into(),
            name: id.into(),
            base_url: server.base_url(),
            api_key: Some(key.into()),
            models: vec!["m".into()],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })
    };
    runners::save(harness.ctx.as_ref(), &[account("rnr_one", "k-one-7f3a"), account("rnr_two", "k-two-91b2")]).await.expect("runners");
    let order = ["rnr_one", "rnr_two", "rnr_one"];
    for runner in order {
        server.push(script::text(Dialect::Anthropic, &["네."]));
        let event = harness.run(serde_json::json!({ "type": "runners.ask", "runnerId": runner, "prompt": "hi" })).await;
        assert_eq!(event["type"], "command.completed", "{runner}: {event}");
    }
    let keys: Vec<String> = server
        .seen_at("/v1/messages")
        .iter()
        .map(|seen| {
            let mut keys = seen.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("x-api-key")).map(|(_, v)| v.clone());
            let key = keys.next().expect("a key");
            assert!(keys.next().is_none(), "one key per request");
            assert!(!seen.headers.iter().any(|(_, v)| v.contains(if key == "k-one-7f3a" { "k-two-91b2" } else { "k-one-7f3a" })));
            key
        })
        .collect();
    assert_eq!(keys, ["k-one-7f3a", "k-two-91b2", "k-one-7f3a"]);

    let storage = harness.ctx.storage().expect("storage");
    let sum = |id: &str| -> i64 {
        storage.conn().query_row("SELECT SUM(output) FROM usage WHERE runner_id = ?1", [id], |r| r.get(0)).expect("sum")
    };
    assert_eq!((sum("rnr_one"), sum("rnr_two")), (2 * script::OUTPUT_TOKENS as i64, script::OUTPUT_TOKENS as i64));
}
