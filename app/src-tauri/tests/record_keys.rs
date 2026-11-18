//! Record keys, key envelopes and revocation end to end (RLY-4-4, conditions C3 and C4).
//!
//! Five properties carry the ticket, and each one is a way a revoked browser could otherwise keep
//! reading:
//!
//!  1. **Revocation writes `revoked_at`** — the column RLY-4-1's review recorded as having no
//!     production writer at all (C4). Everything else in this file is downstream of that write.
//!  2. **Revocation rotates the generation** of every shared conversation, and the new generation's
//!     envelope is produced for the browsers that remain and for no one else. Design §7.2: "남은
//!     수신자를 대상으로 기록 키 세대를 교체하여 이후 내용은 회수된 키로 읽을 수 없게 한다."
//!  3. **A newly approved browser gets the scope the user approved** — the current generation by
//!     default, every generation only on an explicit 과거 기록 포함.
//!  4. **An envelope is signed and a tampered one fails**, so a relay cannot invent one even though
//!     it is the party delivering them ("앱은 키 전달·브라우저 승인 범위를 서명 등으로 인증하고
//!     수신자가 검증한다").
//!  5. **A record opens with the unwrapped record key and not with a session key**, which is the
//!     separation the paragraph opens with ("통신용 세션 키와 보관 기록용 키는 분리한다").
//!
//! The last two tests are the contract with the browser: the fixtures in
//! `desktop/protocol/fixtures/records/` and `desktop/protocol/fixtures/sas/` are built here and read by
//! `web/src/agent/relay/crypto/records.test.ts`, so the two implementations are pinned to each other
//! rather than to two readings of the ticket. Regenerate deliberately with
//! `RELAY_REGEN_FIXTURES=1 cargo test --test record_keys`.
//!
//! This file builds its own `RuntimeContext` for the same reason `lease.rs` does: the crate's
//! `InMemoryRuntimeContext` is `#[cfg(test)]` and invisible to an integration test.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use p256::ecdsa::SigningKey;
use p256::SecretKey;
use rand_core::OsRng;
use simple_issue_tracker_relay_lib::auth::browser_approval::{
    self, AgreementKeyClaim, ApprovalError, KeyEnvelopeApi, RecordScope,
};
use simple_issue_tracker_relay_lib::auth::enrollment::{self, Enrollment};
use simple_issue_tracker_relay_lib::crypto::device_identity::{
    self, key_fingerprint, DeviceIdentity,
};
use simple_issue_tracker_relay_lib::crypto::envelope::{self, EnvelopeHeader};
use simple_issue_tracker_relay_lib::crypto::keys::{
    b64, public_to_jwk, secret_to_jwk, PrivateJwk, PublicJwk,
};
use simple_issue_tracker_relay_lib::crypto::records::{
    self, AppAgreementKey, KeyEnvelope, RecordHeader, RecordKey, RecordKind,
};
use simple_issue_tracker_relay_lib::crypto::session::Direction;
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::context::{
    app_file_path, deployment_file_path, lock_storage, AppFile, DeploymentFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use simple_issue_tracker_relay_lib::runtime::events::EventSink;
use simple_issue_tracker_relay_lib::runtime::native::{NativeConfirm, NativeDecision, NativeUi};
use simple_issue_tracker_relay_lib::storage::records as record_store;
use simple_issue_tracker_relay_lib::storage::secrets::{InMemorySecretStore, SecretStore};
use simple_issue_tracker_relay_lib::storage::Storage;
use simple_issue_tracker_relay_lib::transport::{ApprovedBrowsers, SessionRegistry};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const NOW: &str = "2026-09-12T00:00:00.000Z";
const NOW_MS: u64 = 1_789_000_000_000;

// ---------------------------------------------------------------------------
// A runtime context, and a browser
// ---------------------------------------------------------------------------

struct Ctx {
    dir: tempfile::TempDir,
    secrets: InMemorySecretStore,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: RefusingUi,
}

impl Ctx {
    fn new() -> Ctx {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();
        let storage = Storage::open_in(dir.path(), &secrets).expect("open the store");
        Ctx {
            dir,
            secrets,
            storage: Arc::new(Mutex::new(Some(storage))),
            events: EventSink::new(),
            ui: RefusingUi,
        }
    }
}

impl RuntimeContext for Ctx {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(self.dir.path(), &f)
    }

    fn deployment_file(&self, deployment_id: &str, f: DeploymentFile) -> PathBuf {
        deployment_file_path(self.dir.path(), deployment_id, &f)
    }

    fn secrets(&self) -> &dyn SecretStore {
        &self.secrets
    }

    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError> {
        lock_storage(&self.storage)
    }

    fn ui(&self) -> &dyn NativeUi {
        &self.ui
    }

    fn now_ms(&self) -> u64 {
        NOW_MS
    }
}

/// Nothing here asks a native question — the two windows are `auth::pairing`'s, tested there.
struct RefusingUi;

impl NativeUi for RefusingUi {
    fn confirm(&self, _req: NativeConfirm) -> NativeDecision {
        NativeDecision::Unavailable
    }
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }
    fn pick_files(&self, _title: &str) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// A browser as the app sees it: a long-term identity key it approved, and a long-term record
/// agreement key the browser signs for.
struct Browser {
    browser_key_id: String,
    identity: SigningKey,
    agreement: SecretKey,
}

impl Browser {
    fn new(browser_key_id: &str) -> Browser {
        Browser {
            browser_key_id: browser_key_id.to_string(),
            identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
            agreement: SecretKey::random(&mut OsRng),
        }
    }

    /// Deterministic from a seed, for the fixtures.
    fn seeded(browser_key_id: &str, identity: u8, agreement: u8) -> Browser {
        Browser {
            browser_key_id: browser_key_id.to_string(),
            identity: SigningKey::from(
                &SecretKey::from_slice(&[identity; 32]).expect("valid scalar"),
            ),
            agreement: SecretKey::from_slice(&[agreement; 32]).expect("valid scalar"),
        }
    }

    fn identity_jwk(&self) -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(self.identity.verifying_key()))
    }

    fn claim(&self, deployment_id: &str) -> AgreementKeyClaim {
        let public = self.agreement.public_key();
        let payload =
            records::agreement_claim_payload(deployment_id, &self.browser_key_id, &public)
                .expect("payload");
        let signature: p256::ecdsa::Signature =
            ecdsa::signature::Signer::sign(&self.identity, &payload);
        let signature: [u8; 64] = signature.to_bytes().into();
        AgreementKeyClaim {
            browser_key_id: self.browser_key_id.clone(),
            agreement_public_key: public_to_jwk(&public),
            signature: b64(&signature),
        }
    }
}

#[derive(Default)]
struct FakeApi {
    posted: Mutex<Vec<KeyEnvelope>>,
}

impl FakeApi {
    fn envelopes(&self) -> Vec<KeyEnvelope> {
        self.posted.lock().expect("lock").clone()
    }

    /// The envelopes for one conversation. Every grant also carries the control conversation's key
    /// (§2.3) — `plan_for_browser` ensures it because a relayed `capabilities.get` travels under it —
    /// so a count that did not filter would be counting two things.
    fn envelopes_for(&self, conversation_id: &str) -> Vec<KeyEnvelope> {
        self.envelopes()
            .into_iter()
            .filter(|e| e.conversation_id == conversation_id)
            .collect()
    }
}

impl KeyEnvelopeApi for FakeApi {
    fn put_envelopes(
        &self,
        _deployment_id: &str,
        _device_id: &str,
        envelopes: &[KeyEnvelope],
    ) -> Result<(), ApprovalError> {
        self.posted
            .lock()
            .expect("lock")
            .extend(envelopes.iter().cloned());
        Ok(())
    }
}

/// Enrols the device on `deployment_id` and approves one browser, with its record agreement key.
fn approve(ctx: &Ctx, deployment_id: &str, browser: &Browser, with_agreement: bool) {
    let storage = ctx.storage().expect("storage");
    enrollment::ensure_deployment(storage.conn(), deployment_id, NOW).expect("register");
    enrollment::record(
        storage.conn(),
        &Enrollment {
            deployment_id: deployment_id.to_string(),
            device_id: DEVICE_ID.to_string(),
            account_user_id: "u_alice".to_string(),
            org_ids: vec!["org_a".to_string()],
            browser_key_id: browser.browser_key_id.clone(),
            browser_public_jwk: browser.identity_jwk(),
            pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".to_string(),
            at: NOW.to_string(),
        },
    )
    .expect("record");
    if with_agreement {
        browser_approval::register_agreement_key(
            storage.conn(),
            deployment_id,
            &browser.claim(deployment_id),
            NOW,
        )
        .expect("register the agreement key");
    }
}

fn registry(ctx: &Ctx) -> ApprovedBrowsers {
    let storage = ctx.storage().expect("storage");
    ApprovedBrowsers::with_entries(
        enrollment::load_approved_browsers(storage.conn()).expect("load"),
    )
}

fn header(generation: u32, seq: u64) -> RecordHeader {
    RecordHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: DEPLOYMENT_A.into(),
        conversation_id: "conv_1".into(),
        key_generation: generation,
        seq,
        kind: RecordKind::Event,
    }
}

// ---------------------------------------------------------------------------
// 1 · 2 — revocation writes the column and rotates the generation
// ---------------------------------------------------------------------------

#[test]
fn revoking_a_browser_writes_revoked_at_closes_its_sessions_and_rotates_every_shared_conversation() {
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    let bob = Browser::new("brw_bob______________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    approve(&ctx, DEPLOYMENT_A, &bob, true);

    // Two shared conversations, each on generation 0.
    let before: Vec<u32> = {
        let storage = ctx.storage().expect("storage");
        ["conv_1", "conv_2"]
            .iter()
            .map(|c| {
                record_store::current_key(&storage, DEPLOYMENT_A, c, NOW)
                    .expect("key")
                    .key_generation
            })
            .collect()
    };
    assert_eq!(before, vec![0, 0]);

    let browsers = registry(&ctx);
    let sessions = SessionRegistry::new();
    let api = FakeApi::default();

    let revoked = browser_approval::revoke(
        &ctx,
        &browsers,
        &sessions,
        &api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
    )
    .expect("revoke");

    // 1. The column.
    assert!(!revoked.revoked_at.is_empty());
    {
        let storage = ctx.storage().expect("storage");
        let rows = browser_approval::list(storage.conn(), DEPLOYMENT_A).expect("list");
        let row = rows
            .iter()
            .find(|r| r.browser_key_id == alice.browser_key_id)
            .expect("alice is still listed");
        assert_eq!(row.revoked_at.as_deref(), Some(revoked.revoked_at.as_str()));
        // Kept rather than deleted: "이 키는 끝났다" is a fact the user can be shown.
        assert_eq!(rows.len(), 2);
    }
    // And the in-memory registry the guard re-reads no longer answers for her.
    assert!(browsers.find(DEPLOYMENT_A, &alice.browser_key_id).is_none());
    assert!(
        browsers.find(DEPLOYMENT_A, &bob.browser_key_id).is_some(),
        "revoking one browser must not revoke the user's other browsers"
    );

    // 2. Every shared conversation moved on, and only Bob got the new envelopes.
    assert_eq!(
        revoked.rotated_conversations,
        vec!["conv_1".to_string(), "conv_2".to_string()]
    );
    let envelopes = api.envelopes();
    assert_eq!(envelopes.len(), 2, "one per conversation, for the one browser left");
    assert!(envelopes.iter().all(|e| e.browser_key_id == bob.browser_key_id));
    assert!(envelopes.iter().all(|e| e.key_generation == 1));
    assert!(
        !envelopes
            .iter()
            .any(|e| e.browser_key_id == alice.browser_key_id),
        "a revoked browser must not be produced an envelope for the new generation"
    );
    assert_eq!(revoked.envelopes_published, 2);
    {
        let storage = ctx.storage().expect("storage");
        for conversation in ["conv_1", "conv_2"] {
            assert_eq!(
                record_store::live_key(&storage, DEPLOYMENT_A, conversation)
                    .expect("read")
                    .expect("live")
                    .key_generation,
                1
            );
        }
    }
}

#[test]
fn a_revoked_browser_cannot_open_the_generation_that_followed_its_revocation() {
    // The property C5(iii) will assert from the outside, proved here at the crypto boundary: the
    // revoked browser holds generation 0's key and nothing wrapped for generation 1 exists for it.
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    let bob = Browser::new("brw_bob______________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    approve(&ctx, DEPLOYMENT_A, &bob, true);

    let identity = DeviceIdentity::load_or_create(ctx.secrets()).expect("identity");
    let agreement = AppAgreementKey::load_or_create(ctx.secrets()).expect("agreement");

    // Generation 0, shared with both, and one record written under it.
    let (gen0_key, sealed_before) = {
        let storage = ctx.storage().expect("storage");
        let key = record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW)
            .expect("key")
            .key;
        let sealed = records::seal_record(&key, &header(0, 1), b"before the revocation").expect("seal");
        (key, sealed)
    };

    let api = FakeApi::default();
    browser_approval::grant_records(
        &ctx,
        &api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
        RecordScope::CurrentGeneration,
    )
    .expect("grant");
    let alice_gen0 = records::unwrap_record_key(
        &alice.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_A,
        &alice.browser_key_id,
        &api.envelopes_for("conv_1")[0],
    )
    .expect("alice can open her own envelope");
    assert_eq!(alice_gen0.as_bytes(), gen0_key.as_bytes());
    assert_eq!(
        records::open_record(&alice_gen0, &header(0, 1), &sealed_before).expect("open"),
        b"before the revocation"
    );

    // Revoke her.
    let rotation_api = FakeApi::default();
    browser_approval::revoke(
        &ctx,
        &registry(&ctx),
        &SessionRegistry::new(),
        &rotation_api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
    )
    .expect("revoke");

    // A record written after the revocation is under generation 1.
    let sealed_after = {
        let storage = ctx.storage().expect("storage");
        let live = record_store::live_key(&storage, DEPLOYMENT_A, "conv_1")
            .expect("read")
            .expect("live");
        assert_eq!(live.key_generation, 1);
        records::seal_record(&live.key, &header(1, 1), b"after the revocation").expect("seal")
    };

    // Her key does not open it, and the header will not open it under generation 0 either.
    assert!(records::open_record(&alice_gen0, &header(1, 1), &sealed_after).is_err());
    assert!(records::open_record(&alice_gen0, &header(0, 1), &sealed_after).is_err());

    // Bob's new envelope does open it — the rotation did not break the browsers that remain.
    let bob_gen1 = records::unwrap_record_key(
        &bob.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_A,
        &bob.browser_key_id,
        rotation_api
            .envelopes_for("conv_1")
            .iter()
            .find(|e| e.key_generation == 1)
            .expect("bob's generation 1 of conv_1"),
    )
    .expect("unwrap");
    assert_eq!(
        records::open_record(&bob_gen1, &header(1, 1), &sealed_after).expect("open"),
        b"after the revocation"
    );

    // And nothing in the rotation was addressed to Alice.
    assert!(rotation_api
        .envelopes()
        .iter()
        .all(|e| e.browser_key_id != alice.browser_key_id));
    let _ = agreement;
}

#[test]
fn revoking_a_browser_nobody_approved_is_refused_and_rotates_nothing() {
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
    }

    let api = FakeApi::default();
    assert!(matches!(
        browser_approval::revoke(
            &ctx,
            &registry(&ctx),
            &SessionRegistry::new(),
            &api,
            DEPLOYMENT_A,
            "brw_stranger_________a",
        ),
        Err(ApprovalError::UnknownBrowser)
    ));
    // A rotation is expensive and irreversible for the revoked reader; a typo must not cause one.
    let storage = ctx.storage().expect("storage");
    assert_eq!(
        record_store::live_key(&storage, DEPLOYMENT_A, "conv_1")
            .expect("read")
            .expect("live")
            .key_generation,
        0
    );
    assert!(api.envelopes().is_empty());

    // The same browser key revoked twice (RLY-5-85). The second call **succeeds and does nothing**:
    // the caller asked for a state the app is already in. It used to answer `UnknownBrowser`, whose
    // sentence — 승인 목록에 없는 브라우저입니다 — is nonsense about a row the screen had just listed.
    drop(storage);
    let first = browser_approval::revoke(
        &ctx,
        &registry(&ctx),
        &SessionRegistry::new(),
        &api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
    )
    .expect("first");
    let envelopes_after_first = api.envelopes().len();

    let again = browser_approval::revoke(
        &ctx,
        &registry(&ctx),
        &SessionRegistry::new(),
        &api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
    )
    .expect("revoking what is already revoked is not a failure");

    // The revocation it reports is the one that happened, not a new one.
    assert_eq!(again.revoked_at, first.revoked_at);
    // And the expensive half does not run twice: no rotation, no envelopes, nothing closed.
    assert!(again.rotated_conversations.is_empty());
    assert_eq!(again.envelopes_published, 0);
    assert_eq!(again.sessions_closed, 0);
    assert_eq!(api.envelopes().len(), envelopes_after_first);
}

#[test]
fn one_servers_revocation_leaves_another_servers_conversations_alone() {
    // D8. The same browser key id on two servers is two browsers, and each server has its own
    // generations.
    let ctx = Ctx::new();
    let alice_a = Browser::new("brw_alice____________a");
    let alice_b = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice_a, true);
    approve(&ctx, DEPLOYMENT_B, &alice_b, true);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("a");
        record_store::current_key(&storage, DEPLOYMENT_B, "conv_1", NOW).expect("b");
    }

    browser_approval::revoke(
        &ctx,
        &registry(&ctx),
        &SessionRegistry::new(),
        &FakeApi::default(),
        DEPLOYMENT_A,
        &alice_a.browser_key_id,
    )
    .expect("revoke on A");

    let storage = ctx.storage().expect("storage");
    assert_eq!(
        record_store::live_key(&storage, DEPLOYMENT_B, "conv_1")
            .expect("read")
            .expect("live")
            .key_generation,
        0,
        "B's conversation must not rotate because A revoked"
    );
    assert!(browser_approval::list(storage.conn(), DEPLOYMENT_B)
        .expect("list")
        .iter()
        .all(|r| r.revoked_at.is_none()));
}

// ---------------------------------------------------------------------------
// 3 — the scope a newly approved browser is granted
// ---------------------------------------------------------------------------

#[test]
fn a_new_browser_gets_the_current_generation_by_default_and_the_history_only_when_approved() {
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    let identity = DeviceIdentity::load_or_create(ctx.secrets()).expect("identity");

    // Three generations, with one record under each.
    let mut sealed = Vec::new();
    {
        let storage = ctx.storage().expect("storage");
        let gen0 = record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen0");
        sealed.push((0u32, records::seal_record(&gen0.key, &header(0, 1), b"g0").expect("seal")));
        let gen1 = record_store::rotate(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen1");
        sealed.push((1, records::seal_record(&gen1.key, &header(1, 1), b"g1").expect("seal")));
        let gen2 = record_store::rotate(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen2");
        sealed.push((2, records::seal_record(&gen2.key, &header(2, 1), b"g2").expect("seal")));
    }

    // Default: the live generation and nothing older.
    let current = FakeApi::default();
    browser_approval::grant_records(
        &ctx,
        &current,
        DEPLOYMENT_A,
        &alice.browser_key_id,
        RecordScope::CurrentGeneration,
    )
    .expect("grant");
    let only = current.envelopes_for("conv_1");
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].key_generation, 2);
    let gen2 = records::unwrap_record_key(
        &alice.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_A,
        &alice.browser_key_id,
        &only[0],
    )
    .expect("unwrap");
    assert_eq!(
        records::open_record(&gen2, &header(2, 1), &sealed[2].1).expect("open"),
        b"g2"
    );
    // The generations it was not granted stay shut, which is the point of the narrow default.
    assert!(records::open_record(&gen2, &header(0, 1), &sealed[0].1).is_err());
    assert!(records::open_record(&gen2, &header(1, 1), &sealed[1].1).is_err());

    // 과거 기록 포함: every generation the app still holds, and each one opens its own records.
    let all = FakeApi::default();
    browser_approval::grant_records(
        &ctx,
        &all,
        DEPLOYMENT_A,
        &alice.browser_key_id,
        RecordScope::AllGenerations,
    )
    .expect("grant");
    assert_eq!(all.envelopes_for("conv_1").len(), 3);
    for (generation, ciphertext) in &sealed {
        let envelope = all
            .envelopes_for("conv_1")
            .into_iter()
            .find(|e| e.key_generation == *generation)
            .unwrap_or_else(|| panic!("no envelope for generation {generation}"));
        let key = records::unwrap_record_key(
            &alice.agreement,
            &identity.verifying_key(),
            DEPLOYMENT_A,
            &alice.browser_key_id,
            &envelope,
        )
        .expect("unwrap");
        assert!(records::open_record(
            &key,
            &header(*generation, 1),
            ciphertext
        )
        .is_ok());
    }
}

#[test]
fn a_browser_with_no_verified_agreement_key_is_granted_nothing() {
    // Design §7.2: a key the deployment server offered is not a key to trust. The app would rather
    // publish no envelope than wrap a record key to a public key nobody signed for.
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, false);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
    }

    let api = FakeApi::default();
    assert_eq!(
        browser_approval::grant_records(
            &ctx,
            &api,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::AllGenerations,
        )
        .expect("grant"),
        0
    );
    assert!(
        api.envelopes().is_empty(),
        "not even the control conversation's key goes to a browser whose agreement key is unverified"
    );

    // Once it signs for one, the same call produces the envelope.
    {
        let storage = ctx.storage().expect("storage");
        browser_approval::register_agreement_key(
            storage.conn(),
            DEPLOYMENT_A,
            &alice.claim(DEPLOYMENT_A),
            NOW,
        )
        .expect("register");
    }
    assert_eq!(
        browser_approval::grant_records(
            &ctx,
            &api,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::CurrentGeneration,
        )
        .expect("grant"),
        // `conv_1` and the control conversation.
        2
    );
}

#[test]
fn registering_the_agreement_key_is_what_turns_an_empty_publication_into_envelopes() {
    // The seam RLY-4-4b closes. `browser.register-agreement` (README §3.2) carries the claim over
    // the loopback; this is what happens on either side of it, so a regression in the route shows up
    // as "approved browser, no envelopes" rather than as a silent decryption failure much later.
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, false);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
    }

    let before = FakeApi::default();
    assert_eq!(
        browser_approval::grant_records(
            &ctx,
            &before,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::CurrentGeneration,
        )
        .expect("grant"),
        0,
        "no verified agreement key, no envelope — never a wrap to a key the server nominated"
    );

    // What the command's handler does, with the subject taken from the signing key rather than from
    // the payload.
    {
        let storage = ctx.storage().expect("storage");
        browser_approval::register_agreement_key(
            storage.conn(),
            DEPLOYMENT_A,
            &alice.claim(DEPLOYMENT_A),
            NOW,
        )
        .expect("the approved browser signed for this key");
    }

    let after = FakeApi::default();
    browser_approval::grant_records(
        &ctx,
        &after,
        DEPLOYMENT_A,
        &alice.browser_key_id,
        RecordScope::CurrentGeneration,
    )
    .expect("grant");
    assert_eq!(after.envelopes_for("conv_1").len(), 1);
    // And it is openable by the browser that signed the claim, which is the whole point of the hop.
    let identity = DeviceIdentity::load_or_create(ctx.secrets()).expect("identity");
    assert!(records::unwrap_record_key(
        &alice.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_A,
        &alice.browser_key_id,
        &after.envelopes_for("conv_1")[0],
    )
    .is_ok());
}

#[test]
fn one_browsers_claim_cannot_register_a_key_for_another() {
    // Why `browser.register-agreement` has no `browserKeyId` field: the subject is the approved key
    // the transport saw sign the frame. Asserted at the store, which is the layer that would have to
    // be fooled if the field existed.
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    let bob = Browser::new("brw_bob______________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    approve(&ctx, DEPLOYMENT_A, &bob, false);

    // Alice signs a claim naming Bob's key id. Her identity key is not the one the row holds for
    // Bob, so it does not verify — the substitution has nowhere to land.
    let mut forged = alice.claim(DEPLOYMENT_A);
    forged.browser_key_id = bob.browser_key_id.clone();
    let storage = ctx.storage().expect("storage");
    assert!(browser_approval::register_agreement_key(
        storage.conn(),
        DEPLOYMENT_A,
        &forged,
        NOW
    )
    .is_err());
    assert!(
        !browser_approval::list(storage.conn(), DEPLOYMENT_A)
            .expect("list")
            .iter()
            .find(|r| r.browser_key_id == bob.browser_key_id)
            .expect("bob is listed")
            .can_read_records
    );
}

// ---------------------------------------------------------------------------
// 4 · 5 — the envelope's signature, and the two key kinds staying apart
// ---------------------------------------------------------------------------

#[test]
fn an_envelope_this_app_did_not_sign_is_refused_and_a_tampered_one_fails() {
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
    }
    let identity = DeviceIdentity::load_or_create(ctx.secrets()).expect("identity");

    let api = FakeApi::default();
    browser_approval::grant_records(
        &ctx,
        &api,
        DEPLOYMENT_A,
        &alice.browser_key_id,
        RecordScope::CurrentGeneration,
    )
    .expect("grant");
    let good = api.envelopes().remove(0);

    let open = |envelope: &KeyEnvelope| {
        records::unwrap_record_key(
            &alice.agreement,
            &identity.verifying_key(),
            DEPLOYMENT_A,
            &alice.browser_key_id,
            envelope,
        )
    };
    assert!(open(&good).is_ok());

    // A relay that invents an envelope holds no identity key this browser trusts.
    let stranger = SigningKey::from(&SecretKey::random(&mut OsRng));
    let forged = records::wrap_record_key(
        &AppAgreementKey::load_or_create(&InMemorySecretStore::new()).expect("agreement"),
        &stranger,
        DEPLOYMENT_A,
        "conv_1",
        0,
        &alice.browser_key_id,
        &alice.agreement.public_key(),
        &RecordKey::generate(),
    )
    .expect("wrap");
    assert!(
        open(&forged).is_err(),
        "an envelope signed by anything but this app must be refused"
    );

    // One byte of the ciphertext.
    let mut tampered = good.clone();
    let mut raw = simple_issue_tracker_relay_lib::crypto::keys::unb64(&tampered.ciphertext)
        .expect("base64url");
    raw[0] ^= 1;
    tampered.ciphertext = b64(&raw);
    assert!(open(&tampered).is_err());

    // And the same envelope re-presented on another server's path (D8).
    assert!(records::unwrap_record_key(
        &alice.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_B,
        &alice.browser_key_id,
        &good
    )
    .is_err());
}

#[test]
fn a_record_sealed_with_a_record_key_does_not_open_with_a_session_key() {
    // "통신용 세션 키와 보관 기록용 키는 분리한다" — as an assertion rather than a claim.
    let ctx = Ctx::new();
    let alice = Browser::new("brw_alice____________a");
    approve(&ctx, DEPLOYMENT_A, &alice, true);

    let record_key = {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW)
            .expect("key")
            .key
    };
    let sealed = records::seal_record(&record_key, &header(0, 1), b"turn output").expect("seal");

    // A session envelope with the same routing fields, opened with the record key's bytes as if they
    // were a session key: the layouts differ, so it fails.
    let session = EnvelopeHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: DEPLOYMENT_A.into(),
        key_generation: 0,
        sender_id: DEVICE_ID.into(),
        target_id: alice.browser_key_id.clone(),
        conversation_id: "conv_1".into(),
        seq: 1,
        expires_at_ms: 0,
        direction: Direction::DeviceToBrowser,
    };
    assert!(envelope::open(record_key.as_bytes(), &session, &sealed).is_err());

    // And the derived command keys — the relayed path's (RLY-4-5) — are not the record key either.
    let command =
        records::derive_command_keys(&record_key, DEPLOYMENT_A, "conv_1", 0).expect("derive");
    assert!(records::open_record(
        &RecordKey::from_bytes(&command.browser_to_device).expect("32 bytes"),
        &header(0, 1),
        &sealed
    )
    .is_err());
}

// ---------------------------------------------------------------------------
// The cross-language fixtures
// ---------------------------------------------------------------------------

fn fixtures_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../protocol/fixtures")
        .join(name)
}

fn regen() -> bool {
    std::env::var("RELAY_REGEN_FIXTURES").as_deref() == Ok("1")
}

/// Compares one built fixture with the file on disk, or writes it when regenerating.
fn pin(dir: &Path, name: &str, built: serde_json::Value) {
    let path = dir.join(format!("{name}.json"));
    let text = format!("{}\n", serde_json::to_string_pretty(&built).expect("json"));
    if regen() {
        std::fs::create_dir_all(dir).expect("fixture dir");
        std::fs::write(&path, &text).expect("write fixture");
        return;
    }
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path:?}: {e} — run with RELAY_REGEN_FIXTURES=1"));
    let on_disk: serde_json::Value = serde_json::from_str(&on_disk).expect("fixture is json");
    assert_eq!(
        on_disk, built,
        "{name} drifted from this build — the browser reads these bytes"
    );
}

/// A test-only device identity from a fixed scalar, so the fixtures are reproducible.
fn seeded_identity(fill: u8) -> (DeviceIdentity, PrivateJwk) {
    let secret = SecretKey::from_slice(&[fill; 32]).expect("valid scalar");
    let store = InMemorySecretStore::new();
    store
        .put(
            simple_issue_tracker_relay_lib::storage::secrets::SecretScope::App,
            simple_issue_tracker_relay_lib::storage::secrets::NAME_DEVICE_IDENTITY,
            &b64(&secret.to_bytes()),
        )
        .expect("seed");
    (
        DeviceIdentity::load_or_create(&store).expect("identity"),
        secret_to_jwk(&secret),
    )
}

fn seeded_agreement(fill: u8) -> (AppAgreementKey, PrivateJwk) {
    let secret = SecretKey::from_slice(&[fill; 32]).expect("valid scalar");
    let store = InMemorySecretStore::new();
    store
        .put(
            simple_issue_tracker_relay_lib::storage::secrets::SecretScope::App,
            simple_issue_tracker_relay_lib::storage::secrets::NAME_RECORD_AGREEMENT,
            &b64(&secret.to_bytes()),
        )
        .expect("seed");
    (
        AppAgreementKey::load_or_create(&store).expect("agreement"),
        secret_to_jwk(&secret),
    )
}

/// `desktop/protocol/fixtures/sas/` — the confirmation code, computed by Rust and recomputed by the
/// browser (`records.test.ts`).
///
/// Three cases: one baseline, one with the browser key swapped (the substitution design §7.2 names),
/// and one on another deployment. The second is the one that matters — it is the case where a user
/// would see two different numbers and refuse.
#[test]
fn the_sas_fixtures_match_what_this_build_produces() {
    let dir = fixtures_dir("sas");
    let (identity, device_private) = seeded_identity(0x11);
    let device_public = identity.public_key();

    let cases: [(&str, &str, &str, u8); 3] = [
        ("sas-baseline", DEPLOYMENT_A, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x22),
        // Same pairing, same device, a different browser key: the code has to differ.
        ("sas-substituted-browser-key", DEPLOYMENT_A, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x33),
        ("sas-other-deployment", DEPLOYMENT_B, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x22),
    ];

    let mut codes = Vec::new();
    for (name, deployment, pairing, browser_fill) in cases {
        let browser_secret = SecretKey::from_slice(&[browser_fill; 32]).expect("valid scalar");
        let browser_public = browser_secret.public_key();
        let code = device_identity::sas_code(deployment, pairing, &browser_public, &device_public)
            .expect("code");
        codes.push(code.clone());

        pin(
            &dir,
            name,
            serde_json::json!({
                "label": format!("SAS for {deployment} / {pairing}"),
                "deploymentId": deployment,
                "pairingId": pairing,
                // Private halves on purpose, as in fixtures/devauth: a vector nobody can re-sign is
                // a vector nobody can extend. These keys protect nothing.
                "browserPrivateJwk": secret_to_jwk(&browser_secret),
                "browserPublicJwk": public_to_jwk(&browser_public),
                "devicePrivateJwk": device_private,
                "devicePublicJwk": identity.public_jwk(),
                "confirmCode": code,
                "browserFingerprint": key_fingerprint(&browser_public),
                "deviceFingerprint": key_fingerprint(&device_public),
            }),
        );
    }

    assert_ne!(
        codes[0], codes[1],
        "a substituted browser key must not produce the same code"
    );
    assert_ne!(codes[0], codes[2], "another deployment must not share a code (D8)");
}

/// `desktop/protocol/fixtures/records/` — one key envelope and the record it opens, produced by Rust
/// and opened by the browser (`records.test.ts`).
///
/// Two files, because the browser has two jobs and they fail differently: unwrapping an envelope, and
/// opening a record with what came out of it. The second file also carries the derived command keys,
/// which is the RLY-4-5 seam.
#[test]
fn the_record_fixtures_match_what_this_build_produces() {
    let dir = fixtures_dir("records");
    let (identity, device_private) = seeded_identity(0x11);
    let (agreement, agreement_private) = seeded_agreement(0x44);
    let browser = Browser::seeded("brw_19CAqY3_VUp3r-nz-R9mxA", 0x22, 0x55);

    // Deterministic record key: a fixture has to be byte-identical between runs, and the only random
    // input to an envelope is its nonce — which is why the nonce is pinned too.
    let record_key = RecordKey::from_bytes(&[0x66; 32]).expect("32 bytes");
    let generation = 3u32;

    // The nonce is the one random input to an envelope, so the fixture pins it. See
    // `wrap_record_key_with_nonce` for why a fixed nonce is safe under a wrap key that seals once.
    let envelope = records::wrap_record_key_with_nonce(
        &agreement,
        identity.signing_key(),
        DEPLOYMENT_A,
        "conv_1",
        generation,
        &browser.browser_key_id,
        &browser.agreement.public_key(),
        &record_key,
        [0x77; 12],
    )
    .expect("wrap");

    // Re-opening it here as well as in the browser: if the two disagree, one of the two tests fails
    // with a name that says which side moved.
    let reopened = records::unwrap_record_key(
        &browser.agreement,
        &identity.verifying_key(),
        DEPLOYMENT_A,
        &browser.browser_key_id,
        &envelope,
    )
    .expect("unwrap");
    assert_eq!(reopened.as_bytes(), record_key.as_bytes());

    pin(
        &dir,
        "key-envelope",
        serde_json::json!({
            "label": "one record key wrapped for one approved browser and signed by the app",
            "deploymentId": DEPLOYMENT_A,
            "browserKeyId": browser.browser_key_id,
            "recordKey": b64(record_key.as_bytes()),
            "appIdentityPrivateJwk": device_private,
            "appIdentityPublicJwk": identity.public_jwk(),
            "appAgreementPrivateJwk": agreement_private,
            // The browser's own halves, so `records.test.ts` can import the agreement key and unwrap
            // for real rather than comparing pre-computed bytes.
            "browserIdentityPublicJwk": browser.identity_jwk(),
            "browserAgreementPrivateJwk": secret_to_jwk(&browser.agreement),
            "browserAgreementPublicJwk": public_to_jwk(&browser.agreement.public_key()),
            "envelope": envelope,
        }),
    );

    // The records the unwrapped key opens: an event and a snapshot at the same seq, which is the pair
    // that would share a nonce if the kind did not pick the tag.
    let event_header = RecordHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: DEPLOYMENT_A.into(),
        conversation_id: "conv_1".into(),
        key_generation: generation,
        seq: 7,
        kind: RecordKind::Event,
    };
    let snapshot_header = RecordHeader {
        kind: RecordKind::Snapshot,
        ..event_header.clone()
    };
    let event_plain = br#"{"kind":"turn.ended","turnId":"turn_1"}"#;
    let snapshot_plain = br#"{"kind":"conversation.snapshot","revision":4}"#;
    let command_keys =
        records::derive_command_keys(&record_key, DEPLOYMENT_A, "conv_1", generation).expect("derive");

    pin(
        &dir,
        "sealed-records",
        serde_json::json!({
            "label": "an event and a snapshot at one seq, sealed under one record key",
            "deploymentId": DEPLOYMENT_A,
            "recordKey": b64(record_key.as_bytes()),
            "event": {
                "header": event_header,
                "plaintext": String::from_utf8_lossy(event_plain),
                "aadHex": hex(&event_header.aad().expect("aad")),
                "nonceHex": hex(&event_header.nonce()),
                "ciphertext": b64(&records::seal_record(&record_key, &event_header, event_plain).expect("seal")),
            },
            "snapshot": {
                "header": snapshot_header,
                "plaintext": String::from_utf8_lossy(snapshot_plain),
                "aadHex": hex(&snapshot_header.aad().expect("aad")),
                "nonceHex": hex(&snapshot_header.nonce()),
                "ciphertext": b64(&records::seal_record(&record_key, &snapshot_header, snapshot_plain).expect("seal")),
            },
            // The RLY-4-5 seam: the keys a relayed command travels under, derived from the record key
            // so that the two layers cannot share a nonce.
            "commandKeys": {
                "deviceToBrowser": b64(&command_keys.device_to_browser),
                "browserToDevice": b64(&command_keys.browser_to_device),
            },
        }),
    );

    // An event and a snapshot at one seq are two nonces, not one.
    assert_ne!(event_header.nonce(), snapshot_header.nonce());
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
