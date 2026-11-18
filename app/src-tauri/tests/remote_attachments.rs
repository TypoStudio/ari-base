//! Encrypted attachments over the relay (RLY-4-6).
//!
//! The store itself is RLY-3-5's and is tested in `attachment_routes.rs`. What is new here is the
//! *road* a file takes when the browser is on another computer, and every assertion below is about
//! one of the four ways that road could leak or be lied to:
//!
//!  1. **The server never sees a name.** Sealing is what makes that true, so the first test seals a
//!     real file and greps every byte that would leave this machine — the presign request, the
//!     object, the recorded event — for the file's name. A canary rather than an inspection,
//!     because the interesting failure is a field somebody adds later.
//!  2. **Nothing a remote browser says is believed.** A bad ciphertext digest, a manifest that
//!     disagrees with its own bytes, a size over the ceiling and a media type that is not what the
//!     bytes are: each is refused *after* decrypting, which is the only place design §7.1 allows the
//!     check to happen.
//!  3. **A refusal costs the owner nothing.** The object is deleted, so a rejected upload does not
//!     go on occupying a 100 MiB quota the owner cannot see into.
//!  4. **A revoked browser cannot upload.** A chunk sealed under generation N does not open under
//!     N+1 — the same property that stops it reading, falling out of the same associated data.
//!
//! The presign route and the bucket are in-memory (`FakeServer`), because none of the four is about
//! HTTP. The crypto is real, the store is real, and the checks are the production ones.
//!
//! The cross-language fixtures under `desktop/protocol/fixtures/records/attachment-*.json` are built
//! here and read by `web/src/agent/relay/remoteAttachments.test.ts`, so the two implementations are
//! pinned to each other rather than to two readings of the ticket. Regenerate deliberately with
//! `RELAY_REGEN_FIXTURES=1 cargo test --test remote_attachments`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use simple_issue_tracker_relay_lib::crypto::records::RecordKey;
use simple_issue_tracker_relay_lib::runtime::attachments::{self, MAX_FILE_BYTES};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, Outbox};
use simple_issue_tracker_relay_lib::runtime::protocol::{reject, AttachmentPutRemote};
use simple_issue_tracker_relay_lib::runtime::remote_attachments::{
    self as remote, Direction, Manifest, ObjectStore, Presign, PresignApi, PresignRequest,
    RemoteAttachmentError, MAX_CHUNKS, MAX_OBJECT_BYTES,
};
use simple_issue_tracker_relay_lib::runtime::share;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::storage::records as record_store;

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const CONVERSATION_ID: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const ATTACHMENT_ID: &str = "att_oLu9IDck7nxUjxSfg4LWRQ";
const NOW: &str = "2026-09-12T00:00:00.000Z";

// ---------------------------------------------------------------------------
// The fake server: a presign route and a bucket
// ---------------------------------------------------------------------------

/// One recorded presign, exactly as the app asked for it.
///
/// Kept whole rather than summarised, because the canary test greps it: whatever the app puts in a
/// presign request is what the server could log, and the request is the last thing on this side of
/// the wire.
#[derive(Debug, Clone)]
struct Asked {
    request: PresignRequest,
}

/// An in-memory presign route and object store, sharing one map of objects.
///
/// The two are one struct because the real ones are one policy: a presigned URL *is* the authority
/// over an object, so a store that accepted a URL the route never minted would be testing nothing.
/// Here the URL is `memory://<key>` and [`FakeServer::put`] refuses one it did not issue.
#[derive(Default)]
struct FakeServer {
    objects: Mutex<HashMap<String, Vec<u8>>>,
    /// Ciphertext byte counts the server has accepted, per attachment — its whole metadata row.
    sizes: Mutex<HashMap<String, u64>>,
    issued: Mutex<Vec<String>>,
    asked: Mutex<Vec<Asked>>,
    /// Set to refuse the next presign, for the unreachable-server path.
    refuse: Mutex<bool>,
}

impl FakeServer {
    fn key(&self, request: &PresignRequest) -> String {
        // The real key, so a test can assert the shape the server builds and share-off deletes by.
        format!(
            "upload/relay/org_a/{}/{}",
            request.conversation_id, request.attachment_id
        )
    }

    fn object(&self, conversation_id: &str, attachment_id: &str) -> Option<Vec<u8>> {
        self.objects
            .lock()
            .unwrap()
            .get(&format!("upload/relay/org_a/{conversation_id}/{attachment_id}"))
            .cloned()
    }

    fn exists(&self, conversation_id: &str, attachment_id: &str) -> bool {
        self.object(conversation_id, attachment_id).is_some()
    }

    /// Puts an object there without a presign — a remote browser's upload, from this app's point of
    /// view, which is bytes that appeared with no involvement of its own.
    fn seed(&self, conversation_id: &str, attachment_id: &str, body: Vec<u8>) {
        let key = format!("upload/relay/org_a/{conversation_id}/{attachment_id}");
        self.sizes
            .lock()
            .unwrap()
            .insert(key.clone(), body.len() as u64);
        self.objects.lock().unwrap().insert(key, body);
    }

    fn requests(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    fn directions(&self) -> Vec<Direction> {
        self.requests().iter().map(|a| a.request.direction).collect()
    }
}

impl PresignApi for FakeServer {
    fn presign<'a>(
        &'a self,
        request: PresignRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Presign, RemoteAttachmentError>> + Send + 'a>,
    > {
        let key = self.key(&request);
        self.asked.lock().unwrap().push(Asked {
            request: request.clone(),
        });
        Box::pin(async move {
            if *self.refuse.lock().unwrap() {
                return Err(RemoteAttachmentError::Unreachable("refused".into()));
            }
            match request.direction {
                Direction::Put => {
                    // The server's own per-file ceiling, so an over-size object is refused before a
                    // URL exists — the same order `relayAttachmentService` uses.
                    if request.size_bytes > MAX_OBJECT_BYTES {
                        return Err(RemoteAttachmentError::Limit("too large".into()));
                    }
                    self.sizes.lock().unwrap().insert(key.clone(), request.size_bytes);
                    self.issued.lock().unwrap().push(key.clone());
                    Ok(Presign {
                        url: format!("memory://{key}"),
                        size_bytes: request.size_bytes,
                    })
                }
                Direction::Get => {
                    let size = *self
                        .sizes
                        .lock()
                        .unwrap()
                        .get(&key)
                        .ok_or(RemoteAttachmentError::NotFound)?;
                    Ok(Presign {
                        url: format!("memory://{key}"),
                        size_bytes: size,
                    })
                }
                Direction::Delete => {
                    self.sizes.lock().unwrap().remove(&key);
                    self.objects.lock().unwrap().remove(&key);
                    Ok(Presign {
                        url: String::new(),
                        size_bytes: 0,
                    })
                }
            }
        })
    }
}

impl ObjectStore for FakeServer {
    fn put<'a>(
        &'a self,
        url: &'a str,
        body: Vec<u8>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), RemoteAttachmentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let key = url.trim_start_matches("memory://").to_string();
            if !self.issued.lock().unwrap().contains(&key) {
                // A URL nobody minted. The real bucket would answer 403; the point of asserting it
                // here is that the app never invents one.
                return Err(RemoteAttachmentError::Unreachable("no such presign".into()));
            }
            self.objects.lock().unwrap().insert(key, body);
            Ok(())
        })
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<u8>, RemoteAttachmentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let key = url.trim_start_matches("memory://").to_string();
            self.objects
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .ok_or(RemoteAttachmentError::NotFound)
        })
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Fixture {
    ctx: Arc<InMemoryRuntimeContext>,
    events: EventLog,
    server: Arc<FakeServer>,
}

impl Fixture {
    fn new() -> Fixture {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(DEPLOYMENT_A);
        ctx.register_deployment(DEPLOYMENT_B);
        let events = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);
        let fixture = Fixture {
            ctx,
            events,
            server: Arc::new(FakeServer::default()),
        };
        fixture.conversation(DEPLOYMENT_A, CONVERSATION_ID);
        fixture
    }

    fn ctx(&self) -> &dyn RuntimeContext {
        self.ctx.as_ref()
    }

    fn conversation(&self, deployment: &str, conversation_id: &str) {
        turns::create(
            self.ctx(),
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: conversation_id.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision: 0,
                generation: 1,
            },
        )
        .expect("create conversation");
    }

    /// Turns sharing on, which is the precondition for every attachment here: an unshared
    /// conversation has nothing on the server for an attachment to sit beside.
    fn share(&self, conversation_id: &str) {
        let outbox = Outbox::new(self.ctx.clone() as Arc<dyn RuntimeContext>);
        share::enable(
            &(self.ctx.clone() as Arc<dyn RuntimeContext>),
            &self.events,
            &outbox,
            DEPLOYMENT_A,
            conversation_id,
        )
        .expect("share");
    }

    /// The conversation's live record key, making one if there is none.
    fn record_key(&self, conversation_id: &str) -> (RecordKey, u32) {
        let storage = self.ctx().storage().expect("storage");
        let key = record_store::current_key(&storage, DEPLOYMENT_A, conversation_id, NOW)
            .expect("record key");
        (key.key, key.key_generation)
    }

    /// Retires the current generation and mints the next, as a browser revocation does.
    fn rotate(&self, conversation_id: &str) -> (RecordKey, u32) {
        let (_, generation) = self.record_key(conversation_id);
        let storage = self.ctx().storage().expect("storage");
        let next = record_store::create_generation(
            &storage,
            DEPLOYMENT_A,
            conversation_id,
            generation + 1,
            NOW,
        )
        .expect("rotate");
        (next.key, next.key_generation)
    }

    /// Stores a file the way a native pick would: complete, digested, in this conversation.
    async fn store(&self, conversation_id: &str, name: &str, mime: &str, body: &[u8]) -> String {
        let id = attachments::new_id();
        let digest = remote::digest(body);
        attachments::put(
            self.ctx(),
            DEPLOYMENT_A,
            conversation_id,
            attachments::PutChunk {
                attachment_id: &id,
                filename: name,
                mime_type: mime,
                byte_length: body.len() as u64,
                sha256: &digest,
                chunk_index: 0,
                chunk_count: 1,
                data: &URL_SAFE_NO_PAD.encode(body),
            },
        )
        .await
        .expect("store");
        id
    }

    /// Every event this conversation has recorded, as JSON.
    fn recorded(&self, conversation_id: &str) -> Vec<serde_json::Value> {
        self.events
            .events_after(DEPLOYMENT_A, conversation_id, 1, -1)
            .expect("events")
            .into_iter()
            .map(|e| e.payload)
            .collect()
    }
}

/// A `attachment.put-remote` as a remote browser would send it.
fn put_remote(attachment_id: &str, object: &[u8], chunk_count: u32) -> AttachmentPutRemote {
    AttachmentPutRemote {
        command_id: "cmd_9yJqR2cLm4TdXbWzAeNvKg".into(),
        client_request_id: "req_BfPCXsu-IGWQM-40l7y6XA".into(),
        conversation_id: CONVERSATION_ID.into(),
        generation: 1,
        issued_at_ms: 1_789_000_005_000,
        expected_revision: None,
        attachment_id: attachment_id.into(),
        chunk_count,
        size_bytes: object.len() as u64,
        sha256_of_ciphertext: remote::digest(object),
    }
}

/// Seals a file as a browser would, with the manifest it declares.
fn seal(
    key: &RecordKey,
    generation: u32,
    conversation_id: &str,
    attachment_id: &str,
    name: &str,
    mime: &str,
    body: &[u8],
) -> Vec<u8> {
    remote::seal_object(
        key,
        DEPLOYMENT_A,
        conversation_id,
        generation,
        attachment_id,
        &Manifest {
            name: name.into(),
            mime: mime.into(),
            size: 0,
            sha256: String::new(),
            chunk_count: 0,
        },
        body,
    )
    .expect("seal")
}

// ---------------------------------------------------------------------------
// 1. App → browser
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_app_seals_a_stored_attachment_uploads_it_and_records_the_event() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let body = b"screenshot bytes, pretending to be a png".repeat(40);
    let id = f
        .store(CONVERSATION_ID, "login-error.png", "image/png", &body)
        .await;

    let shared = remote::share_attachment(
        f.ctx(),
        &f.events,
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &id,
    )
    .await
    .expect("share");

    assert_eq!(shared.attachment_id, id);
    assert_eq!(shared.chunk_count, 2, "the manifest, then one data chunk");
    assert!(f.server.exists(CONVERSATION_ID, &id), "the object is in the bucket");

    // The object is in the bucket *before* the event says so. A browser that read the event and
    // then got a 404 would have no way to tell a slow upload from a lost one.
    let event = f
        .recorded(CONVERSATION_ID)
        .into_iter()
        .find(|e| e["type"] == "attachment.shared")
        .expect("attachment.shared recorded");
    assert_eq!(event["attachmentId"], id.as_str());
    assert_eq!(event["chunkCount"], 2);
    assert_eq!(
        event["sizeBytes"].as_u64().unwrap(),
        f.server.object(CONVERSATION_ID, &id).unwrap().len() as u64
    );

    // And it opens, with the manifest the app never sent in the clear.
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let object = f.server.object(CONVERSATION_ID, &id).unwrap();
    let (manifest, plaintext) = remote::open_object(
        &key, DEPLOYMENT_A, CONVERSATION_ID, generation, &id, 2, &object,
    )
    .expect("open");
    assert_eq!(manifest.name, "login-error.png");
    assert_eq!(manifest.mime, "image/png");
    assert_eq!(plaintext, body);
}

#[tokio::test]
async fn no_file_name_is_in_any_request_path_or_body_the_api_would_see() {
    // The canary. The name is in the sealed manifest and nowhere else, and "nowhere else" means the
    // presign request, the object's bytes and the recorded event — the three things that leave this
    // machine (design §7.1: 중계 요청·이벤트의 HTTP 본문과 URL·분석·오류 로그에 평문 업무 데이터).
    const CANARY: &str = "quarterly-salaries-FINAL.xlsx";
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let body = b"a spreadsheet nobody should see the name of".to_vec();
    let id = f
        .store(CONVERSATION_ID, CANARY, "application/vnd.ms-excel", &body)
        .await;

    remote::share_attachment(
        f.ctx(),
        &f.events,
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &id,
    )
    .await
    .expect("share");

    let asked = f.server.requests();
    assert_eq!(asked.len(), 1, "one presign, for the put");
    let request = format!("{:?}", asked[0].request);
    assert!(!request.contains(CANARY), "the presign request carries the name: {request}");
    assert!(
        !request.contains("vnd.ms-excel"),
        "the presign request carries the media type: {request}"
    );
    // The S3 key is the id, not a name — a key with a name in it would put the name in every access
    // log the bucket and the CDN keep.
    assert!(!asked[0].request.attachment_id.contains(CANARY));

    let object = f.server.object(CONVERSATION_ID, &id).unwrap();
    assert!(
        !contains(&object, CANARY.as_bytes()),
        "the name is in the object in the clear"
    );
    assert!(
        !contains(&object, &body),
        "the file's own bytes are in the object in the clear"
    );

    let events = serde_json::to_string(&f.recorded(CONVERSATION_ID)).unwrap();
    assert!(!events.contains(CANARY), "the event log carries the name");
    assert!(!events.contains("vnd.ms-excel"), "the event log carries the media type");
}

#[tokio::test]
async fn an_unshared_conversation_has_nothing_to_attach_to() {
    let f = Fixture::new();
    // Deliberately not shared.
    let id = f.store(CONVERSATION_ID, "note.txt", "text/plain", b"hello").await;

    let error = remote::share_attachment(
        f.ctx(),
        &f.events,
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &id,
    )
    .await
    .expect_err("an unshared conversation is refused");
    assert_eq!(error.code(), reject::ATTACHMENT_NOT_FOUND);
    assert!(f.server.requests().is_empty(), "nothing was presigned");
}

#[tokio::test]
async fn another_conversations_attachment_id_is_not_found() {
    let f = Fixture::new();
    f.conversation(DEPLOYMENT_A, "conv_other");
    f.share(CONVERSATION_ID);
    f.share("conv_other");
    let elsewhere = f.store("conv_other", "note.txt", "text/plain", b"hello").await;

    let error = remote::share_attachment(
        f.ctx(),
        &f.events,
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &elsewhere,
    )
    .await
    .expect_err("another conversation's id");
    assert_eq!(error.code(), reject::ATTACHMENT_NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 2. Browser → app
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_remote_upload_is_downloaded_opened_rechecked_and_stored() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let body = b"\x89PNG\r\n\x1a\na real enough png".to_vec();
    let object = seal(
        &key,
        generation,
        CONVERSATION_ID,
        ATTACHMENT_ID,
        "dropped.png",
        "image/png",
        &body,
    );
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let stored = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &object, 2),
    )
    .await
    .expect("accept");

    assert_eq!(stored.attachment_id, ATTACHMENT_ID);
    assert_eq!(stored.name, "dropped.png");
    assert_eq!(stored.mime, "image/png");
    assert_eq!(stored.size, body.len() as u64);
    assert!(stored.complete());
    // The bytes on this disk are the bytes the browser read, which is what the digest chain is for.
    assert_eq!(tokio::fs::read(stored.path()).await.unwrap(), body);
    assert_eq!(f.server.directions(), vec![Direction::Get], "one presign, a get");
}

#[tokio::test]
async fn a_remote_upload_with_a_bad_checksum_is_refused_and_the_object_deleted() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let object = seal(
        &key,
        generation,
        CONVERSATION_ID,
        ATTACHMENT_ID,
        "dropped.txt",
        "text/plain",
        b"the bytes that were uploaded",
    );
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let mut command = put_remote(ATTACHMENT_ID, &object, 2);
    // The digest of some *other* ciphertext — a relay that swapped the object, or a browser that
    // lied about what it uploaded. Indistinguishable from here, and the same answer to both.
    command.sha256_of_ciphertext = remote::digest(b"a different object entirely");

    let error = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &command,
    )
    .await
    .expect_err("a bad ciphertext digest");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);

    assert!(
        !f.server.exists(CONVERSATION_ID, ATTACHMENT_ID),
        "a refused upload must not go on costing the owner's quota"
    );
    assert!(
        f.server.directions().contains(&Direction::Delete),
        "the refusal path asks the server to delete"
    );
    assert!(
        attachments::get(f.ctx(), DEPLOYMENT_A, ATTACHMENT_ID).is_err(),
        "nothing was stored"
    );
}

#[tokio::test]
async fn a_tampered_chunk_does_not_open_and_the_object_is_deleted() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let mut object = seal(
        &key,
        generation,
        CONVERSATION_ID,
        ATTACHMENT_ID,
        "dropped.txt",
        "text/plain",
        b"the bytes that were uploaded",
    );
    // One bit of the data chunk, flipped. The declared digest is recomputed over the tampered
    // object, so this is the case the digest cannot catch and the AEAD must.
    let last = object.len() - 1;
    object[last] ^= 0x01;
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let error = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &object, 2),
    )
    .await
    .expect_err("a tampered chunk");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
    assert!(!f.server.exists(CONVERSATION_ID, ATTACHMENT_ID));
}

#[tokio::test]
async fn a_chunk_sealed_under_one_generation_does_not_open_under_the_next() {
    // Design §7.2's 세대 교체, as the property that makes a revocation mean something: the rotation
    // that stops a revoked browser *reading* also stops it *uploading*, because the generation is in
    // the associated data of every chunk.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (old_key, old_generation) = f.record_key(CONVERSATION_ID);
    let object = seal(
        &old_key,
        old_generation,
        CONVERSATION_ID,
        ATTACHMENT_ID,
        "dropped.txt",
        "text/plain",
        b"sealed before the revocation",
    );

    let (new_key, new_generation) = f.rotate(CONVERSATION_ID);
    assert_eq!(new_generation, old_generation + 1);
    assert_ne!(new_key.as_bytes(), old_key.as_bytes(), "a rotation is a new secret");

    // Directly, so the failure is attributable to the generation rather than to the key bytes: the
    // *old* key with the *new* generation number in the associated data.
    let error = remote::open_object(
        &old_key,
        DEPLOYMENT_A,
        CONVERSATION_ID,
        new_generation,
        ATTACHMENT_ID,
        2,
        &object,
    )
    .expect_err("the generation is in the AAD");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);

    // And through the whole path, which is what a revoked browser would actually hit: the app opens
    // with the live generation, and the live generation is the new one.
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());
    let refused = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &object, 2),
    )
    .await
    .expect_err("a revoked browser's upload");
    assert_eq!(refused.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
    assert!(!f.server.exists(CONVERSATION_ID, ATTACHMENT_ID));
}

#[tokio::test]
async fn another_deployments_seal_does_not_open_here() {
    // D8, as it applies to an object: the same relay serves several deployments, and a key that
    // leaked on one must not open a file presented as the other's.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let object = remote::seal_object(
        &key,
        DEPLOYMENT_B,
        CONVERSATION_ID,
        generation,
        ATTACHMENT_ID,
        &Manifest {
            name: "elsewhere.txt".into(),
            mime: "text/plain".into(),
            size: 0,
            sha256: String::new(),
            chunk_count: 0,
        },
        b"sealed for the other server",
    )
    .expect("seal");

    let error = remote::open_object(
        &key,
        DEPLOYMENT_A,
        CONVERSATION_ID,
        generation,
        ATTACHMENT_ID,
        2,
        &object,
    )
    .expect_err("another deployment's associated data");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
}

#[tokio::test]
async fn one_attachments_chunk_cannot_be_spliced_into_another() {
    // Two files of one conversation are two streams of chunk indices under one record key. Without
    // `attachmentId` in the associated data, chunk 1 of A and chunk 1 of B are interchangeable.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let a = seal(&key, generation, CONVERSATION_ID, "att_aaaaaaaaaaaaaaaaaaaa", "a.txt", "text/plain", b"the first file");

    let error = remote::open_object(
        &key,
        DEPLOYMENT_A,
        CONVERSATION_ID,
        generation,
        // The same bytes, presented under the other file's id.
        "att_bbbbbbbbbbbbbbbbbbbb",
        2,
        &a,
    )
    .expect_err("the id is in the AAD");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
}

// ---------------------------------------------------------------------------
// 3. The caps, re-run after decrypting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_declared_chunk_count_or_size_past_the_ceiling_is_refused_before_the_network() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let object = seal(&key, generation, CONVERSATION_ID, ATTACHMENT_ID, "a.txt", "text/plain", b"x");
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let cases: [(&str, fn(&mut AttachmentPutRemote)); 4] = [
        ("too many chunks", |c| c.chunk_count = MAX_CHUNKS + 1),
        // A manifest with no file behind it. Chunk 0 alone is a description of nothing.
        ("one chunk", |c| c.chunk_count = 1),
        ("no bytes at all", |c| c.size_bytes = 0),
        ("more ciphertext than the ceiling", |c| c.size_bytes = MAX_OBJECT_BYTES + 1),
    ];
    for (label, mutate) in cases {
        let mut command = put_remote(ATTACHMENT_ID, &object, 2);
        mutate(&mut command);
        let error = remote::accept_remote_upload(
            f.ctx(),
            f.server.as_ref(),
            f.server.as_ref(),
            DEPLOYMENT_A,
            CONVERSATION_ID,
            &command,
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("{label} was accepted"));
        assert_eq!(error.code(), reject::ATTACHMENT_LIMIT, "{label}");
    }

    // And none of the four reached the network: the object is still there, untouched, because a
    // refusal before the download has nothing to delete and nothing to presign.
    assert!(f.server.requests().is_empty(), "a refused shape must not be presigned");
    assert!(f.server.exists(CONVERSATION_ID, ATTACHMENT_ID));
}

#[tokio::test]
async fn a_manifest_that_disagrees_with_its_own_file_is_refused_after_decrypting() {
    // The case the AEAD alone does not catch: every chunk is authentic, and the *set* is not the one
    // that was sealed. A manifest is only worth having if it is checked against what it describes.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);

    // Built by hand, so the manifest can lie: `seal_object` recomputes size and digest from the
    // plaintext precisely so that a caller cannot.
    let body = b"the real bytes".to_vec();
    let honest = seal(&key, generation, CONVERSATION_ID, ATTACHMENT_ID, "a.txt", "text/plain", &body);
    let lying = remote::seal_object(
        &key,
        DEPLOYMENT_A,
        CONVERSATION_ID,
        generation,
        ATTACHMENT_ID,
        &Manifest {
            name: "a.txt".into(),
            mime: "text/plain".into(),
            size: 0,
            sha256: String::new(),
            chunk_count: 0,
        },
        b"different bytes, same id",
    )
    .expect("seal");

    // The honest manifest (chunk 0 of `honest`) in front of the other file's data chunk. Both
    // chunks open; the pair is not one that was ever sealed together.
    let mut spliced = Vec::new();
    let manifest_len = u32::from_be_bytes([honest[0], honest[1], honest[2], honest[3]]) as usize;
    spliced.extend_from_slice(&honest[..4 + manifest_len]);
    spliced.extend_from_slice(&lying[4 + u32::from_be_bytes([lying[0], lying[1], lying[2], lying[3]]) as usize..]);
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, spliced.clone());

    let error = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &spliced, 2),
    )
    .await
    .expect_err("a spliced object");
    assert_eq!(error.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
    assert!(!f.server.exists(CONVERSATION_ID, ATTACHMENT_ID));
}

#[tokio::test]
async fn the_per_file_ceiling_is_re_checked_against_the_plaintext() {
    // The server bounds the *ciphertext* it stores; only this side can bound the plaintext, and it
    // does so from the manifest before a byte is assembled — otherwise a 2 GiB claim would be
    // allocated before it was refused.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);

    let mut manifest = Manifest {
        name: "huge.bin".into(),
        mime: "application/octet-stream".into(),
        size: MAX_FILE_BYTES + 1,
        sha256: remote::digest(b"small"),
        chunk_count: 2,
    };
    // Sealed by hand at the chunk level, so the manifest can claim a size the object does not have.
    let object = seal_with_manifest(&key, generation, CONVERSATION_ID, ATTACHMENT_ID, &manifest, b"small");
    manifest.size = MAX_FILE_BYTES + 1;

    let error = remote::open_object(
        &key,
        DEPLOYMENT_A,
        CONVERSATION_ID,
        generation,
        ATTACHMENT_ID,
        2,
        &object,
    )
    .expect_err("a manifest over the per-file ceiling");
    assert_eq!(error.code(), reject::ATTACHMENT_LIMIT);
}

#[tokio::test]
async fn the_conversation_ceiling_is_re_run_by_the_store_itself() {
    // RLY-3-5's 10-files-per-conversation cap, reached through the remote road. Asserted by reusing
    // `attachments::put` rather than re-implementing its rules: a ceiling that moves there moves
    // here, and that is the whole reason this path goes through it.
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    for n in 0..attachments::MAX_FILES {
        f.store(CONVERSATION_ID, &format!("f{n}.txt"), "text/plain", b"x")
            .await;
    }

    let object = seal(&key, generation, CONVERSATION_ID, ATTACHMENT_ID, "one-too-many.txt", "text/plain", b"x");
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let error = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &object, 2),
    )
    .await
    .expect_err("the eleventh file");
    assert_eq!(error.code(), reject::ATTACHMENT_LIMIT);
    assert!(!f.server.exists(CONVERSATION_ID, ATTACHMENT_ID));
}

#[tokio::test]
async fn a_media_type_is_taken_from_the_bytes_and_not_from_its_label() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    // Claims `image/png`; is not one. `attachments::preview` inlines an `image/*` into a field a
    // browser renders, so a wrong label there is a browser rendering bytes it was told were an image.
    let object = seal(
        &key,
        generation,
        CONVERSATION_ID,
        ATTACHMENT_ID,
        "not-really.png",
        "image/png",
        b"<svg onload=alert(1)>",
    );
    f.server.seed(CONVERSATION_ID, ATTACHMENT_ID, object.clone());

    let stored = remote::accept_remote_upload(
        f.ctx(),
        f.server.as_ref(),
        f.server.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION_ID,
        &put_remote(ATTACHMENT_ID, &object, 2),
    )
    .await
    .expect("stored, but demoted");
    assert_eq!(
        stored.mime, "application/octet-stream",
        "a claim of image/* that the bytes do not bear out is demoted"
    );

    // A real PNG keeps its type.
    assert_eq!(remote::sniff_mime("image/png", b"\x89PNG\r\n\x1a\nrest"), "image/png");
    assert_eq!(remote::sniff_mime("image/jpeg", b"\xff\xd8\xffrest"), "image/jpeg");
    // And a non-image claim is left alone: nothing acts on it.
    assert_eq!(remote::sniff_mime("text/plain", b"hello"), "text/plain");
}

#[tokio::test]
async fn an_object_with_trailing_bytes_or_a_lying_length_is_refused() {
    let f = Fixture::new();
    f.share(CONVERSATION_ID);
    let (key, generation) = f.record_key(CONVERSATION_ID);
    let object = seal(&key, generation, CONVERSATION_ID, ATTACHMENT_ID, "a.txt", "text/plain", b"hello");

    let mut trailing = object.clone();
    trailing.extend_from_slice(&[0u8; 8]);
    assert_eq!(
        remote::open_object(&key, DEPLOYMENT_A, CONVERSATION_ID, generation, ATTACHMENT_ID, 2, &trailing)
            .expect_err("trailing bytes")
            .code(),
        reject::ATTACHMENT_CHECKSUM_MISMATCH,
    );

    let mut lying = object.clone();
    lying[..4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        remote::open_object(&key, DEPLOYMENT_A, CONVERSATION_ID, generation, ATTACHMENT_ID, 2, &lying)
            .expect_err("a length past the end")
            .code(),
        reject::ATTACHMENT_CHECKSUM_MISMATCH,
    );
}

// ---------------------------------------------------------------------------
// 4. The cross-language fixtures
// ---------------------------------------------------------------------------

/// Seals with a manifest exactly as given, bypassing `seal_object`'s recomputation.
///
/// Only a test needs this: production must never let a manifest disagree with its file, which is why
/// `seal_object` overwrites `size`, `sha256` and `chunkCount` rather than taking them.
fn seal_with_manifest(
    key: &RecordKey,
    generation: u32,
    conversation_id: &str,
    attachment_id: &str,
    manifest: &Manifest,
    body: &[u8],
) -> Vec<u8> {
    use simple_issue_tracker_relay_lib::crypto::records::{
        seal_attachment_chunk, AttachmentChunkHeader,
    };
    use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;

    let mut out = Vec::new();
    let mut append = |index: u32, plain: &[u8]| {
        let header = AttachmentChunkHeader::new(
            PROTOCOL_VERSION,
            DEPLOYMENT_A,
            conversation_id,
            generation,
            attachment_id,
            index,
        );
        let sealed = seal_attachment_chunk(key, &header, plain).expect("seal");
        out.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
        out.extend_from_slice(&sealed);
    };
    append(0, &serde_json::to_vec(manifest).expect("manifest"));
    append(1, body);
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/records")
}

fn pin(name: &str, built: serde_json::Value) {
    let dir = fixtures_dir();
    let path = dir.join(format!("{name}.json"));
    let text = format!("{}\n", serde_json::to_string_pretty(&built).expect("json"));
    if std::env::var("RELAY_REGEN_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).expect("fixture dir");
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_attachment_fixtures_match_what_this_build_produces() {
    // Read by `web/src/agent/relay/remoteAttachments.test.ts`. A deterministic record key, because a
    // fixture has to be byte-identical between runs — and an attachment chunk's nonce is derived
    // rather than random, so there is nothing else to pin.
    let key = RecordKey::from_bytes(&[0x66; 32]).expect("32 bytes");
    let generation = 3u32;
    let body = b"the quick brown fox jumps over the lazy dog, twice over\n".repeat(3);

    let object = remote::seal_object(
        &key,
        DEPLOYMENT_A,
        "conv_1",
        generation,
        ATTACHMENT_ID,
        &Manifest {
            name: "login-error.png".into(),
            mime: "image/png".into(),
            size: 0,
            sha256: String::new(),
            chunk_count: 0,
        },
        &body,
    )
    .expect("seal");

    // Re-opened here as well as in the browser: if the two disagree, one of the two tests fails with
    // a name that says which side moved.
    let (manifest, plaintext) = remote::open_object(
        &key, DEPLOYMENT_A, "conv_1", generation, ATTACHMENT_ID, 2, &object,
    )
    .expect("open");
    assert_eq!(plaintext, body);

    let manifest_len = u32::from_be_bytes([object[0], object[1], object[2], object[3]]) as usize;
    let manifest_ct = &object[4..4 + manifest_len];
    let data_at = 4 + manifest_len;
    let data_len = u32::from_be_bytes([
        object[data_at],
        object[data_at + 1],
        object[data_at + 2],
        object[data_at + 3],
    ]) as usize;
    let data_ct = &object[data_at + 4..data_at + 4 + data_len];

    use simple_issue_tracker_relay_lib::crypto::records::AttachmentChunkHeader;
    use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
    let header_at = |index: u32| {
        AttachmentChunkHeader::new(
            PROTOCOL_VERSION,
            DEPLOYMENT_A,
            "conv_1",
            generation,
            ATTACHMENT_ID,
            index,
        )
    };

    pin(
        "attachment-chunks",
        serde_json::json!({
            "label": "a manifest and one data chunk, sealed under one record key",
            "deploymentId": DEPLOYMENT_A,
            "conversationId": "conv_1",
            "keyGeneration": generation,
            "attachmentId": ATTACHMENT_ID,
            "recordKey": URL_SAFE_NO_PAD.encode(key.as_bytes()),
            "chunkCount": 2,
            // The whole object, so the browser can assert the framing as well as the crypto.
            "object": URL_SAFE_NO_PAD.encode(&object),
            "sha256OfCiphertext": remote::digest(&object),
            "plaintext": String::from_utf8_lossy(&body),
            "manifest": manifest,
            "chunks": [
                {
                    "chunkIndex": 0,
                    "plaintext": String::from_utf8_lossy(&serde_json::to_vec(&manifest).expect("manifest")),
                    "aadHex": hex(&header_at(0).aad().expect("aad")),
                    "nonceHex": hex(&header_at(0).nonce()),
                    "ciphertext": URL_SAFE_NO_PAD.encode(manifest_ct),
                },
                {
                    "chunkIndex": 1,
                    "plaintext": String::from_utf8_lossy(&body),
                    "aadHex": hex(&header_at(1).aad().expect("aad")),
                    "nonceHex": hex(&header_at(1).nonce()),
                    "ciphertext": URL_SAFE_NO_PAD.encode(data_ct),
                },
            ],
        }),
    );

    // The two chunks are two nonces, and the tag is 5 in both.
    assert_ne!(header_at(0).nonce(), header_at(1).nonce());
    assert_eq!(&header_at(0).nonce()[..4], &5u32.to_be_bytes());
}
