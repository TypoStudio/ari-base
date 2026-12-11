//! Several accounts on one origin: a conversation is its own account's.
//!
//! Each window approval names the account its page acts as (`ApprovedBrowser::principal`), and a
//! conversation records the account of the window that started it (`StartMeta::principal`). A page
//! of one account must not list, read, follow, drive or answer a prompt of another account's
//! conversation on the same origin, nor read its command's outcome by id or by resending it — and
//! every refusal is the one a conversation that does not exist gets.
//!
//! The approvals are installed directly here (what a window's attach installs); nothing in this
//! test depends on how a product's server learns its accounts.

mod common;

use std::sync::{Arc, Mutex};

use common::{open_sealed, FrameSpec, Reply, TestBrowser};

use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::conversations::{self, StartMeta};
use ari_base_lib::runtime::origins::{self, LOCAL_ACCOUNT};
use ari_base_lib::runtime::protocol::InnerCommand;
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::transport::local::relay_from_window;
use ari_base_lib::transport::session::SESSION_HEADER;
use ari_base_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

const ORIGIN: &str = "https://two-accounts.example.com";
const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION: &str = "conv_accountAaccountAaccou";
const MISSING: &str = "conv_nonenonenonenonenone";
const START: &str = "cmd_accountAstartaccountA";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";

/// A backend that runs nothing, remembers the account each command came as, and records a start the
/// way the runtime's start arm does: under the account the request names.
struct RecordingBackend {
    ctx: Arc<InMemoryRuntimeContext>,
    ran: Mutex<Vec<(String, Option<String>)>>,
    /// Fail every start before it records anything — as a spawn that fails does.
    fail_start: std::sync::atomic::AtomicBool,
}

impl CommandBackend for RecordingBackend {
    fn run<'a>(&'a self, request: BackendRequest) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            if let InnerCommand::ConversationStart(start) = &request.command {
                if self.fail_start.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("the runner did not start".to_string());
                }
                let mut meta = StartMeta::of(start);
                meta.principal = request.principal.clone();
                conversations::save_start(self.ctx.as_ref(), &request.deployment_id, start.conversation_id.as_str(), &meta)
                    .map_err(|e| e.to_string())?;
            }
            self.ran.lock().unwrap().push((request.command.type_name().to_string(), request.principal.clone()));
            Ok(serde_json::json!({ "ran": request.command.type_name() }))
        })
    }
}

struct Page {
    browser: TestBrowser,
    key: &'static str,
    session: String,
    keys: SessionKeys,
    seq: std::cell::Cell<u64>,
}

struct App {
    ctx: Arc<InMemoryRuntimeContext>,
    core: Arc<CommandCore>,
    handle: LocalTransportHandle,
    backend: Arc<RecordingBackend>,
}

impl App {
    async fn send(&self, page: &Page, method: &str, path: String, body: Option<String>) -> Reply {
        let reply = relay_from_window(
            Arc::clone(self.handle.transport()),
            ORIGIN,
            method,
            &path,
            &[
                (SESSION_HEADER.to_string(), page.session.clone()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body,
        )
        .await
        .expect("relayed");
        Reply { status: reply.status, headers: Vec::new(), body: reply.body }
    }

    fn frame(&self, page: &Page, conversation: &str, command_id: &str, inner: &serde_json::Value) -> String {
        page.seq.set(page.seq.get() + 1);
        let spec = FrameSpec::new(
            ORIGIN,
            page.key,
            DEVICE,
            conversation,
            command_id,
            CLIENT_REQUEST_ID,
            page.seq.get(),
            self.handle.transport().host.now_ms(),
        );
        serde_json::to_string(&common::seal(&spec, &page.keys, &page.browser.identity, inner)).unwrap()
    }

    fn ran(&self) -> Vec<(String, Option<String>)> {
        self.backend.ran.lock().unwrap().clone()
    }
}

fn command(kind: &str, conversation: &str, command_id: &str, revision: Option<u32>, extra: serde_json::Value) -> serde_json::Value {
    let mut inner = serde_json::json!({
        "type": kind,
        "commandId": command_id,
        "clientRequestId": CLIENT_REQUEST_ID,
        "conversationId": conversation,
        "generation": 1,
        "issuedAtMs": 1,
        "expectedRevision": revision,
    });
    inner.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    inner
}

/// The app with two windows on one origin, each approved for a different account, and a session
/// open in each.
async fn two_accounts() -> (App, Page, Page) {
    two_accounts_on(InMemoryHost::new()).await
}

async fn two_accounts_on(host: InMemoryHost) -> (App, Page, Page) {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    let browsers = Arc::new(ApprovedBrowsers::new());
    let backend = Arc::new(RecordingBackend { ctx: Arc::clone(&ctx), ran: Mutex::default(), fail_start: Default::default() });
    let scope = Arc::new(RegistryScope::new(ctx.clone() as Arc<dyn RuntimeContext>, Arc::clone(&browsers)));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend.clone() as Arc<dyn CommandBackend>,
    ));
    let handle = ari_base_lib::transport::start(
        LocalTransportConfig { port: 0, bind_v6: false, long_poll_ms: 300, ..LocalTransportConfig::default() },
        Arc::new(host) as Arc<dyn TransportHost>,
        Arc::clone(&browsers),
    )
    .expect("start the loopback transport");
    common::install_device_identity(&handle);
    assert!(handle.attach_core(Arc::clone(&core)));
    origins::ensure_origin(ctx.as_ref(), ORIGIN, origins::TrustKind::Server, "").expect("the origin's row");

    let mut pages = Vec::new();
    for (label, key, pairing, account) in [
        ("server-801", "brw_accountA000000000000", "pair_accountAaccountAaccou", "account-a"),
        ("server-802", "brw_accountB000000000000", "pair_accountBaccountBaccou", "account-b"),
    ] {
        let browser = TestBrowser::new();
        let mut approval = browser.approval(ORIGIN, key, pairing, DEVICE);
        approval.principal = account.to_string();
        common::approve_windows(&browsers, &[(label, approval)]);
        let (session, keys) = common::open_session_over_relay(&handle, &browser, ORIGIN, key, pairing).await;
        pages.push(Page { browser, key, session, keys, seq: std::cell::Cell::new(0) });
    }
    let b = pages.pop().unwrap();
    let a = pages.pop().unwrap();
    (App { ctx, core, handle, backend }, a, b)
}

/// Account B's window cannot list, read, follow, prompt, interrupt or answer a prompt of account
/// A's conversation, cannot read A's command's outcome by its id or by resending it — and each
/// refusal is the one a conversation that does not exist gets. Account A can do all of it.
#[tokio::test(flavor = "multi_thread")]
async fn one_origins_accounts_do_not_see_each_others_conversations() {
    let (app, a, b) = two_accounts().await;
    let start = command("conversation.start", CONVERSATION, START, None, serde_json::json!({
        "workspaceId": "wks_1", "runnerId": "rnr_claude", "model": "sonnet", "mode": "default",
    }));

    // A starts a conversation; it is recorded as A's.
    let reply = app.send(&a, "POST", format!("/v1/conversations/{CONVERSATION}/commands"), Some(app.frame(&a, CONVERSATION, START, &start))).await;
    assert_eq!(open_sealed(&a.keys, &reply)["type"], "command.completed");
    assert_eq!(app.ran(), vec![("conversation.start".to_string(), Some("account-a".to_string()))]);

    // The list: A's has it, B's does not.
    let mut listed = Vec::new();
    for page in [&a, &b] {
        let reply = app.send(page, "GET", "/v1/conversations".into(), None).await;
        let ids: Vec<String> = open_sealed(&page.keys, &reply)["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["conversationId"].as_str().unwrap().to_string())
            .collect();
        listed.push(ids);
    }
    assert_eq!(listed, vec![vec![CONVERSATION.to_string()], Vec::new()]);
    let revision = {
        let reply = app.send(&a, "GET", "/v1/conversations".into(), None).await;
        open_sealed(&a.keys, &reply)["conversations"][0]["revision"].as_u64().unwrap() as u32
    };

    // The reads: A gets them, B gets exactly what a missing conversation gets.
    for path in ["", "/events?after=-1&wait=0", "/history"] {
        let mine = app.send(&a, "GET", format!("/v1/conversations/{CONVERSATION}{path}"), None).await;
        assert_eq!(mine.status, 200, "A {path}: {}", mine.body);
        let theirs = app.send(&b, "GET", format!("/v1/conversations/{CONVERSATION}{path}"), None).await;
        let missing = app.send(&b, "GET", format!("/v1/conversations/{MISSING}{path}"), None).await;
        assert_eq!(theirs.status, 404, "B {path}: {}", theirs.body);
        assert_eq!((theirs.status, theirs.body), (missing.status, missing.body), "B {path}");
    }

    // A permission answer: 404 before anything opens, as for a missing conversation.
    let respond = |conversation: &str, command_id: &str| {
        let inner = command("permission.respond", conversation, command_id, None, serde_json::json!({
            "permissionId": "perm_Rb_W3ph7AOl5nbYwDWh1XA", "turnId": "turn_mdsi2P_sA4ZrpT79sGWunw",
            "requestHash": "bc3S22jn4Nypm8VqsFezXORdq1bfTR2ZR3o2lNazSRI", "decision": "allow", "optionId": "allow-once",
        }));
        (
            format!("/v1/conversations/{conversation}/permissions/perm_Rb_W3ph7AOl5nbYwDWh1XA/respond"),
            app.frame(&b, conversation, command_id, &inner),
        )
    };
    let (path, body) = respond(CONVERSATION, "cmd_accountBrespondaccoun");
    let theirs = app.send(&b, "POST", path, Some(body)).await;
    let (path, body) = respond(MISSING, "cmd_accountBrespondmissin");
    let missing = app.send(&b, "POST", path, Some(body)).await;
    assert_eq!(theirs.status, 404, "{}", theirs.body);
    assert_eq!((theirs.status, theirs.body), (missing.status, missing.body));

    // Commands: B's prompt and interrupt on A's conversation are refused with `scope`, like a prompt
    // on a missing one — and so is B resending A's own command id. Nothing reaches the backend.
    let prompt = |conversation: &str, command_id: &str| {
        command("conversation.prompt", conversation, command_id, Some(revision), serde_json::json!({ "text": "hi" }))
    };
    let interrupt = command("conversation.interrupt", CONVERSATION, "cmd_accountBinterruptacco", Some(revision), serde_json::json!({
        "turnId": "turn_mdsi2P_sA4ZrpT79sGWunw", "reason": "user_requested",
    }));
    for (conversation, command_id, inner) in [
        (CONVERSATION, "cmd_accountBpromptaccount", prompt(CONVERSATION, "cmd_accountBpromptaccount")),
        (CONVERSATION, "cmd_accountBinterruptacco", interrupt),
        (MISSING, "cmd_accountBpromptmissing", prompt(MISSING, "cmd_accountBpromptmissing")),
        (CONVERSATION, START, start.clone()),
    ] {
        let reply = app
            .send(&b, "POST", format!("/v1/conversations/{conversation}/commands"), Some(app.frame(&b, conversation, command_id, &inner)))
            .await;
        let event = open_sealed(&b.keys, &reply);
        assert_eq!(event["type"], "command.rejected", "{command_id}: {event}");
        assert_eq!(event["code"], "scope", "{command_id}: {event}");
    }
    assert_eq!(app.ran().len(), 1, "only A's start ran");

    // A command's outcome by its id: A's reads `done` to A and `unknown` to B.
    let mut states = Vec::new();
    for page in [&a, &b] {
        let reply = app.send(page, "GET", format!("/v1/commands/{START}"), None).await;
        states.push(open_sealed(&page.keys, &reply)["state"].as_str().unwrap().to_string());
    }
    assert_eq!(states, ["done", "unknown"]);

    // A drives its own conversation, as its own account.
    let reply = app
        .send(&a, "POST", format!("/v1/conversations/{CONVERSATION}/commands"), Some(app.frame(&a, CONVERSATION, "cmd_accountApromptaccount", &prompt(CONVERSATION, "cmd_accountApromptaccount"))))
        .await;
    assert_eq!(open_sealed(&a.keys, &reply)["type"], "command.completed");
    assert_eq!(app.ran()[1], ("conversation.prompt".to_string(), Some("account-a".to_string())));
}

/// A conversation that recorded no account — one started before accounts were recorded — is the app's
/// own account's: no server account inherits it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_without_an_account_is_the_apps_own_accounts_only() {
    let (app, a, _b) = two_accounts().await;
    let ctx = Arc::clone(&app.ctx);
    ari_base_lib::runtime::turns::create(
        ctx.as_ref(),
        &ari_base_lib::runtime::turns::ConversationRow {
            deployment_id: ORIGIN.into(),
            conversation_id: CONVERSATION.into(),
            run_path: ari_base_lib::runtime::oneshot::RUN_PATH_RESIDENT.into(),
            revision: 1,
            generation: 1,
        },
    )
    .expect("row");
    conversations::save_start(ctx.as_ref(), ORIGIN, CONVERSATION, &StartMeta { runner_id: "rnr_claude".into(), ..Default::default() })
        .expect("start");
    let reply = app.send(&a, "GET", format!("/v1/conversations/{CONVERSATION}"), None).await;
    assert_eq!(reply.status, 404, "{}", reply.body);
    assert!(conversations::visible_to(ctx.as_ref(), ORIGIN, CONVERSATION, LOCAL_ACCOUNT).unwrap());
    assert!(!conversations::visible_to(ctx.as_ref(), ORIGIN, CONVERSATION, "account-a").unwrap());
}

/// S-01, owner decision 2026-12-01: a server origin's yes is held for the runner of the account that
/// got it — another conversation of that account is not asked again, the other account's window on
/// the same origin is (same runner, folder and mode), and the grant ends with the account's
/// connection while the other account's stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_one_account_got_is_asked_again_for_the_other_account() {
    use ari_base_lib::runtime::native::NativeDecision;
    use ari_base_lib::runtime::permissions::{Elevation, GrantKey};
    let (app, a, b) = two_accounts().await;
    let start = |page: &Page, conversation: &str, command_id: &str| {
        let inner = command("conversation.start", conversation, command_id, None, serde_json::json!({
            "runnerId": "rnr_claude", "model": "sonnet", "mode": "bypassPermissions",
        }));
        (format!("/v1/conversations/{conversation}/commands"), app.frame(page, conversation, command_id, &inner))
    };
    let asked = || app.ctx.ui_script().requests();

    app.ctx.ui_script().push_decision(NativeDecision::Approved);
    let (path, body) = start(&a, "conv_grantAfirstgrantAfirst", "cmd_grantAfirstgrantAfirs");
    assert_eq!(open_sealed(&a.keys, &app.send(&a, "POST", path, Some(body)).await)["type"], "command.completed");
    assert_eq!(asked().len(), 1);
    assert!(asked()[0].detail.contains("계정\taccount-a"), "the question names the account: {}", asked()[0].detail);

    let (path, body) = start(&a, "conv_grantAsecondgrantAsec", "cmd_grantAsecondgrantAsec");
    assert_eq!(open_sealed(&a.keys, &app.send(&a, "POST", path, Some(body)).await)["type"], "command.completed");
    assert_eq!(asked().len(), 1, "A's second conversation of the same runner is not asked again");

    // B: the same runner, folder and mode on the same origin — asked, nobody answers, refused.
    let (path, body) = start(&b, "conv_grantBfirstgrantBfirst", "cmd_grantBfirstgrantBfirs");
    let event = open_sealed(&b.keys, &app.send(&b, "POST", path, Some(body)).await);
    assert_eq!(event["code"], "native_confirm_required", "{event}");
    assert_eq!(asked().len(), 2, "B is asked for itself");
    assert!(asked()[1].detail.contains("계정\taccount-b"), "{}", asked()[1].detail);

    // B gets its own yes; then A's connection ends, and only A's grant with it.
    app.ctx.ui_script().push_decision(NativeDecision::Approved);
    let (path, body) = start(&b, "conv_grantBsecondgrantBsec", "cmd_grantBsecondgrantBsec");
    assert_eq!(open_sealed(&b.keys, &app.send(&b, "POST", path, Some(body)).await)["type"], "command.completed");
    let held = |account: &str| {
        app.core.elevations().level(&GrantKey::new(ORIGIN, Some(account), "rnr_claude", "기본 작업 폴더", "bypassPermissions"))
    };
    assert_eq!((held("account-a"), held("account-b")), (Elevation::Bypass, Elevation::Bypass));
    ari_base_lib::shell::agent_window::end_principal_on(app.handle.transport(), ORIGIN, "account-a");
    assert_eq!((held("account-a"), held("account-b")), (Elevation::None, Elevation::Bypass));
}

/// Second security review L1: a server account's grant is held to its connection by the base
/// itself — once the connection no longer stands the grant is not used, and it does not come back
/// with a later connection, though nobody called `end_principal_on`. Taking the server off the
/// picker's list (`end_origin_on`) ends every grant of the origin.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_ends_with_its_accounts_connection_and_with_the_servers_removal() {
    use ari_base_lib::runtime::native::NativeDecision;
    use ari_base_lib::runtime::permissions::{Elevation, GrantKey};
    let (app, a, b) = two_accounts().await;
    let start = |page: &Page, conversation: &str, command_id: &str| {
        let inner = command("conversation.start", conversation, command_id, None, serde_json::json!({
            "runnerId": "rnr_claude", "model": "sonnet", "mode": "bypassPermissions",
        }));
        (format!("/v1/conversations/{conversation}/commands"), app.frame(page, conversation, command_id, &inner))
    };
    let held = |account: &str| {
        app.core.elevations().level(&GrantKey::new(ORIGIN, Some(account), "rnr_claude", "기본 작업 폴더", "bypassPermissions"))
    };

    app.ctx.ui_script().push_decision(NativeDecision::Approved);
    let (path, body) = start(&a, "conv_liveAfirstliveAfirstli", "cmd_liveAfirstliveAfirstl");
    assert_eq!(open_sealed(&a.keys, &app.send(&a, "POST", path, Some(body)).await)["type"], "command.completed");
    assert_eq!(held("account-a"), Elevation::Bypass);

    // A's connection ends and comes back; the feature never said so.
    app.ctx.set_account_live(ORIGIN, "account-a", false);
    app.ctx.set_account_live(ORIGIN, "account-a", true);
    assert_eq!(held("account-a"), Elevation::Bypass, "nothing has looked yet");
    app.ctx.set_account_live(ORIGIN, "account-a", false);
    let (path, body) = start(&a, "conv_liveAsecondliveAsecon", "cmd_liveAsecondliveAsecon");
    let event = open_sealed(&a.keys, &app.send(&a, "POST", path, Some(body)).await);
    assert_eq!(event["code"], "native_confirm_required", "not used once the connection is gone: {event}");
    assert_eq!(app.ctx.ui_script().requests().len(), 2);
    app.ctx.set_account_live(ORIGIN, "account-a", true);
    assert_eq!(held("account-a"), Elevation::None, "and ended, not just hidden");

    app.ctx.ui_script().push_decision(NativeDecision::Approved);
    let (path, body) = start(&b, "conv_liveBfirstliveBfirstli", "cmd_liveBfirstliveBfirstl");
    assert_eq!(open_sealed(&b.keys, &app.send(&b, "POST", path, Some(body)).await)["type"], "command.completed");
    assert_eq!(held("account-b"), Elevation::Bypass);
    ari_base_lib::shell::agent_window::end_origin_on(app.handle.transport(), ORIGIN);
    assert_eq!(held("account-b"), Elevation::None, "the server was taken off the list");
}

/// One account's refusal quiets that account only: the other account of the same origin is still
/// asked, and its question is not held up by the first one's (security review L7).
#[tokio::test(flavor = "multi_thread")]
async fn one_accounts_refusal_does_not_quiet_the_other_account() {
    use ari_base_lib::runtime::native::NativeDecision;
    let (app, a, b) = two_accounts().await;
    let start = |page: &Page, conversation: &str, command_id: &str| {
        let inner = command("conversation.start", conversation, command_id, None, serde_json::json!({
            "runnerId": "rnr_claude", "model": "sonnet", "mode": "bypassPermissions",
        }));
        (format!("/v1/conversations/{conversation}/commands"), app.frame(page, conversation, command_id, &inner))
    };
    app.ctx.ui_script().push_decision(NativeDecision::Denied);
    let (path, body) = start(&b, "conv_quietBfirstquietBfirst", "cmd_quietBfirstquietBfirs");
    assert_eq!(open_sealed(&b.keys, &app.send(&b, "POST", path, Some(body)).await)["code"], "native_denied");
    let (path, body) = start(&b, "conv_quietBagainquietBagai", "cmd_quietBagainquietBagai");
    assert_eq!(open_sealed(&b.keys, &app.send(&b, "POST", path, Some(body)).await)["code"], "native_denied");
    assert_eq!(app.ctx.ui_script().requests().len(), 1, "B's refusal quiets B");

    app.ctx.ui_script().push_decision(NativeDecision::Approved);
    let (path, body) = start(&a, "conv_quietAfirstquietAfirst", "cmd_quietAfirstquietAfirs");
    assert_eq!(open_sealed(&a.keys, &app.send(&a, "POST", path, Some(body)).await)["type"], "command.completed");
    assert_eq!(app.ctx.ui_script().requests().len(), 2, "A is asked: B's no is not A's");
}

/// The account is recorded with the conversation's row, before anything runs (security review M3):
/// a start whose run fails leaves a conversation of the account that started it — never one the
/// app's own account would read as its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_its_accounts_from_the_moment_its_row_exists() {
    let (app, a, _b) = two_accounts().await;
    app.backend.fail_start.store(true, std::sync::atomic::Ordering::SeqCst);
    let start = command("conversation.start", CONVERSATION, START, None, serde_json::json!({
        "runnerId": "rnr_claude", "model": "sonnet", "mode": "default",
    }));
    let reply = app.send(&a, "POST", format!("/v1/conversations/{CONVERSATION}/commands"), Some(app.frame(&a, CONVERSATION, START, &start))).await;
    assert_eq!(open_sealed(&a.keys, &reply)["type"], "command.rejected");
    assert_eq!(
        conversations::load_start(app.ctx.as_ref(), ORIGIN, CONVERSATION).unwrap().principal.as_deref(),
        Some("account-a")
    );
    assert!(conversations::visible_to(app.ctx.as_ref(), ORIGIN, CONVERSATION, "account-a").unwrap());
    assert!(!conversations::visible_to(app.ctx.as_ref(), ORIGIN, CONVERSATION, LOCAL_ACCOUNT).unwrap());
}

/// Security review L1: a resend is judged by the conversation its command was recorded on, not by
/// the resend's envelope — B naming a conversation of its own (or none that exists) with A's
/// command id gets the step-9 refusal, never A's record.
#[tokio::test(flavor = "multi_thread")]
async fn a_resend_under_another_conversation_does_not_read_the_record() {
    let (app, a, b) = two_accounts().await;
    let start = command("conversation.start", CONVERSATION, START, None, serde_json::json!({
        "runnerId": "rnr_claude", "model": "sonnet", "mode": "default",
    }));
    let reply = app.send(&a, "POST", format!("/v1/conversations/{CONVERSATION}/commands"), Some(app.frame(&a, CONVERSATION, START, &start))).await;
    assert_eq!(open_sealed(&a.keys, &reply)["type"], "command.completed");

    let elsewhere = command("conversation.start", MISSING, START, None, serde_json::json!({
        "runnerId": "rnr_claude", "model": "sonnet", "mode": "default",
    }));
    let reply = app.send(&b, "POST", format!("/v1/conversations/{MISSING}/commands"), Some(app.frame(&b, MISSING, START, &elsewhere))).await;
    let event = open_sealed(&b.keys, &reply);
    assert_eq!((event["type"].as_str(), event["code"].as_str()), (Some("command.rejected"), Some("scope")), "{event}");
    assert_eq!(app.ran().len(), 1, "nothing ran again");
}

/// Security review L2: a window approval's session is served only while its account's connection
/// stands — asked by the guard on every request, so it holds on the loopback socket as well as
/// through the window relay. The other account's sessions keep working.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_with_its_accounts_connection() {
    let held = Arc::new(Mutex::new(std::collections::HashSet::from(["account-a".to_string(), "account-b".to_string()])));
    let holds = Arc::clone(&held);
    let host = InMemoryHost::new().with_account_liveness(Arc::new(move |origin: &str, principal: &str| {
        origin == ORIGIN && holds.lock().unwrap().contains(principal)
    }));
    let (app, a, b) = two_accounts_on(host).await;
    for page in [&a, &b] {
        assert_eq!(app.send(page, "GET", "/v1/conversations".into(), None).await.status, 200);
    }
    held.lock().unwrap().remove("account-b");
    assert_eq!(app.send(&a, "GET", "/v1/conversations".into(), None).await.status, 200, "A's connection stands");
    let theirs = app.send(&b, "GET", "/v1/conversations".into(), None).await;
    assert_eq!(theirs.status, 403, "{}", theirs.body);
}
