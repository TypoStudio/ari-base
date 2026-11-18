//! The `RuntimeContext` seam end to end, through the in-memory implementation (RLY-1-3).
//!
//! The path, filter and encoding rules are checked in `context.rs` and `events.rs` beside the code
//! they belong to. What is here is the behaviour that only shows up once the pieces are wired
//! together: that emitting really does write an encrypted, sequenced row *and* reach a subscriber,
//! that one server's subscriber never sees another's, and that the trait's shared method bodies
//! read what the app writes.

use std::path::PathBuf;

use super::context::{AppFile, OriginFile, EventScope, RuntimeContext, RuntimeError};
use super::events::EventFilter;
use super::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
use super::test_ctx::InMemoryRuntimeContext;
use crate::storage::secrets::{SecretScope, SecretStore, NAME_LOGIN_TOKEN};
use crate::storage::EVENTS_TABLE;

const A: &str = "https://issue.example-a.test";
const B: &str = "http://localhost:5173";

fn conv(deployment: &str, conversation: &str) -> EventScope {
    EventScope::Conversation {
        deployment_id: deployment.into(),
        conversation_id: conversation.into(),
    }
}

/// Every `(seq, kind, payload_blob)` recorded for one conversation, oldest first.
fn recorded(ctx: &InMemoryRuntimeContext, deployment: &str, conversation: &str) -> Vec<(i64, String, Vec<u8>)> {
    let storage = ctx.storage().expect("storage");
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT seq, kind, payload_blob FROM events
             WHERE origin = ?1 AND conversation_id = ?2
             ORDER BY seq",
        )
        .expect("prepare");
    let rows = stmt
        .query_map(rusqlite::params![deployment, conversation], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    rows
}

#[test]
fn a_conversation_event_is_stored_encrypted_in_sequence_and_delivered_live() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.register_deployment(A);
    let mut watcher = ctx.events().subscribe(EventFilter::Conversation {
        deployment_id: A.into(),
        conversation_id: "c1".into(),
    });

    for n in 1..=3 {
        ctx.emit(
            conv(A, "c1"),
            "agent://session/event",
            serde_json::json!({ "n": n }),
        );
    }

    // 1. Stored, numbered from 1, in order.
    let rows = recorded(&ctx, A, "c1");
    assert_eq!(
        rows.iter().map(|(seq, _, _)| *seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    // 2. Stored encrypted: the plaintext is nowhere in the column, and it only opens with this
    //    row's own AAD.
    let storage = ctx.storage().expect("storage");
    for (seq, kind, blob) in &rows {
        assert_eq!(kind, "agent://session/event");
        assert!(
            !blob.windows(3).any(|w| w == b"\"n\""),
            "the payload must not be readable in the column"
        );
        let plain = storage
            .decrypt_blob(
                EVENTS_TABLE, "payload_blob",
                &[A, "c1", "0", &seq.to_string()],
                blob,
            )
            .expect("opens with its own row key");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&plain).unwrap(),
            serde_json::json!({ "n": seq })
        );
        // A blob moved to the neighbouring sequence number does not open.
        assert!(storage
            .decrypt_blob(EVENTS_TABLE, "payload_blob", &[A, "c1", "0", &(seq + 1).to_string()], blob)
            .is_err());
    }
    drop(storage);

    // 3. Delivered live, carrying the sequence number it was recorded under.
    for n in 1..=3 {
        let event = watcher.try_recv().expect("subscriber gets the event");
        assert_eq!(event.seq, Some(n));
        assert_eq!(event.payload, serde_json::json!({ "n": n }));
    }
    assert!(watcher.try_recv().is_err());

    // The context's own recorder saw the same three.
    assert_eq!(ctx.drain_emitted().len(), 3);
}

#[test]
fn each_conversation_gets_its_own_sequence() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.register_deployment(A);

    ctx.emit(conv(A, "c1"), "e", serde_json::json!(1));
    ctx.emit(conv(A, "c2"), "e", serde_json::json!(2));
    ctx.emit(conv(A, "c1"), "e", serde_json::json!(3));

    assert_eq!(
        recorded(&ctx, A, "c1")
            .iter()
            .map(|(seq, _, _)| *seq)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        recorded(&ctx, A, "c2")
            .iter()
            .map(|(seq, _, _)| *seq)
            .collect::<Vec<_>>(),
        vec![1],
        "a second conversation starts at 1, it does not continue the first"
    );
}

#[test]
fn a_deployment_subscriber_is_isolated_from_the_other_server() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.register_deployment(A);
    ctx.register_deployment(B);

    let mut for_a = ctx.events().subscribe(EventFilter::Deployment(A.into()));
    let mut for_b = ctx.events().subscribe(EventFilter::Deployment(B.into()));

    // The two events that broadcast to every window in `desktop/` today. Narrowed to `Deployment`
    // here, which is the D8 leak the port inventory flagged.
    ctx.emit(
        EventScope::Deployment(A.into()),
        "agent-job-aborted",
        serde_json::json!({ "jobId": "j1" }),
    );
    ctx.emit(conv(B, "c9"), "agent://session/event", serde_json::json!({}));
    ctx.emit(EventScope::App, "tray://paused", serde_json::json!(true));

    assert_eq!(for_a.try_recv().unwrap().name, "agent-job-aborted");
    assert!(
        for_a.try_recv().is_err(),
        "server A must not hear B's conversation nor the app-wide event"
    );

    assert_eq!(for_b.try_recv().unwrap().scope, conv(B, "c9"));
    assert!(for_b.try_recv().is_err());
}

#[test]
fn app_and_deployment_events_are_broadcast_but_never_recorded() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.register_deployment(A);

    ctx.emit(EventScope::App, "tray://paused", serde_json::json!(true));
    ctx.emit(
        EventScope::Deployment(A.into()),
        "agent://job/update",
        serde_json::json!({}),
    );

    let emitted = ctx.drain_emitted();
    assert_eq!(emitted.len(), 2);
    assert!(
        emitted.iter().all(|e| e.seq.is_none()),
        "only conversation events get a sequence number"
    );

    let storage = ctx.storage().expect("storage");
    let count: i64 = storage
        .conn()
        .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 0, "nothing outside a conversation is recorded");
}

#[test]
fn an_event_the_store_cannot_take_is_still_delivered() {
    // No `deployments` row, so the events table's foreign key refuses the insert.
    let ctx = InMemoryRuntimeContext::new();
    ctx.emit(conv(A, "c1"), "agent://session/event", serde_json::json!({}));

    let emitted = ctx.drain_emitted();
    assert_eq!(emitted.len(), 1);
    assert_eq!(
        emitted[0].seq, None,
        "no sequence number, because it was not recorded"
    );
}

#[test]
fn without_an_open_store_the_context_still_works_and_storage_refuses() {
    let ctx = InMemoryRuntimeContext::without_storage();

    assert!(matches!(
        ctx.storage(),
        Err(RuntimeError::StorageUnavailable)
    ));
    // Paths, secrets and the fan-out do not depend on the database.
    assert!(ctx.app_file(AppFile::Runners).ends_with("runners.json"));
    ctx.emit(EventScope::App, "tray://paused", serde_json::json!(true));
    assert_eq!(ctx.drain_emitted().len(), 1);
}

#[test]
fn origin_files_land_under_their_own_origin_and_app_files_do_not() {
    let ctx = InMemoryRuntimeContext::new();
    let root = ctx.dir();

    assert_eq!(ctx.app_file(AppFile::Runners), root.join("runners.json"));
    assert_eq!(ctx.app_file(AppFile::Settings), root.join("settings.json"));
    assert_eq!(ctx.app_file(AppFile::Log), root.join("relay.log"));

    let a_scratch = ctx.origin_file(A, OriginFile::Scratch);
    let b_scratch = ctx.origin_file(B, OriginFile::Scratch);
    assert_ne!(a_scratch, b_scratch);
    assert!(a_scratch.starts_with(root.join("origins")));
    assert!(!ctx.app_file(AppFile::Runners).starts_with(root.join("origins")));
    // `scratch/` sits directly in the origin's directory: what `config::origin_dir` relies on.
    assert_eq!(
        ctx.origin_file(A, OriginFile::SessionsIndex).parent().and_then(|p| p.parent()).unwrap(),
        a_scratch.parent().unwrap()
    );
}

#[test]
fn an_account_token_round_trips_through_the_credential_store() {
    let ctx = InMemoryRuntimeContext::new();
    assert_eq!(ctx.account_token(A, "u1"), None, "nothing stored yet");

    for (scope, account, token) in [(A, "u1", "jwt-a-u1"), (A, "u2", "jwt-a-u2"), (B, "u1", "jwt-b-u1")] {
        ctx.secret_store()
            .put(SecretScope::Deployment(scope), &format!("{NAME_LOGIN_TOKEN}/{account}"), token)
            .expect("put");
    }

    assert_eq!(ctx.account_token(A, "u1").as_deref(), Some("jwt-a-u1"));
    assert_eq!(
        ctx.account_token(A, "u2").as_deref(),
        Some("jwt-a-u2"),
        "two accounts on one server keep their own (IST-75)"
    );
    assert_eq!(
        ctx.account_token(B, "u1").as_deref(),
        Some("jwt-b-u1"),
        "one server's token is never the other's"
    );
    assert_eq!(ctx.account_token("https://never.registered", "u1"), None);
}

#[test]
fn default_cwd_is_absent_until_the_settings_file_says_otherwise() {
    let ctx = InMemoryRuntimeContext::new();
    assert_eq!(ctx.default_cwd(A), None, "no settings file yet");

    ctx.write_default_cwd("/work/trees");
    assert_eq!(ctx.default_cwd(A), Some(PathBuf::from("/work/trees")));
    assert_eq!(
        ctx.default_cwd(B),
        Some(PathBuf::from("/work/trees")),
        "the settings file is app-wide today, so every server reads the same value"
    );
}

#[test]
fn a_native_confirmation_is_recorded_and_answered_by_the_script() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.ui_script().push_decision(NativeDecision::Approved);
    ctx.ui_script().push_decision(NativeDecision::Denied);

    let request = |summary: &str| NativeConfirm {
        kind: NativeConfirmKind::RunnerExecCommand,
        deployment_id: A.into(),
        summary: summary.into(),
        detail: "claude --dangerously-skip-permissions".into(),
    };

    assert_eq!(
        ctx.ui().confirm(request("first")),
        NativeDecision::Approved
    );
    assert_eq!(ctx.ui().confirm(request("second")), NativeDecision::Denied);
    // Nothing left in the script: nobody could be asked, which is not an approval.
    assert_eq!(
        ctx.ui().confirm(request("third")),
        NativeDecision::Unavailable
    );

    let asked = ctx.ui_script().requests();
    assert_eq!(asked.len(), 3);
    assert_eq!(
        asked.iter().map(|r| r.summary.as_str()).collect::<Vec<_>>(),
        vec!["first", "second", "third"]
    );
    assert_eq!(asked[0].kind, NativeConfirmKind::RunnerExecCommand);
    assert_eq!(asked[0].deployment_id, A);
}

#[test]
fn the_pickers_answer_from_the_script_and_cancel_when_it_is_empty() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.ui_script().push_folder(Some(PathBuf::from("/work/a")));
    ctx.ui_script()
        .push_files(vec![PathBuf::from("/work/a/one.txt")]);

    assert_eq!(
        ctx.ui().pick_folder("폴더 선택"),
        Some(PathBuf::from("/work/a"))
    );
    assert_eq!(
        ctx.ui().pick_files("파일 선택"),
        vec![PathBuf::from("/work/a/one.txt")]
    );
    assert_eq!(ctx.ui().pick_folder("폴더 선택"), None);
    assert!(ctx.ui().pick_files("파일 선택").is_empty());
}

#[test]
fn the_two_clocks_are_the_two_clocks() {
    let ctx = InMemoryRuntimeContext::new();
    // Wall clock: a plausible epoch millisecond value, not a monotonic tick count.
    assert!(
        ctx.now_ms() > 1_700_000_000_000,
        "now_ms must be Unix epoch milliseconds"
    );
    let first = ctx.monotonic();
    assert!(ctx.monotonic() >= first, "the monotonic clock never goes back");
}
