//! The five `attachment.*` commands, over a real socket (RLY-3-5).
//!
//! `transport_routes.rs` covers the conversation surface with a backend that runs nothing. This
//! file is the opposite: the backend is the real [`RuntimeBackend`], because what is under test is
//! what the attachment store *does* — how many bytes it writes, which ones it refuses, and what it
//! deletes when a digest does not match.
//!
//! Every assertion is against the **sealed** body, opened with the keys the browser derived. On
//! this transport the envelope is the only thing protecting the answer, so checking the plaintext
//! the handler built would not be checking what the browser receives — and one of the properties
//! here is precisely that no absolute path is in that plaintext (design §5).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::{open_sealed, send, FrameSpec, Reply, TestBrowser};
use sha2::{Digest, Sha256};

use ari_base_lib::transport::session::SESSION_HEADER;
use ari_base_lib::crypto::frame::Frame;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::attachments::{self, MAX_FILES};
use ari_base_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::turns::{self, ConversationRow};
use ari_base_lib::runtime::workspaces;
use ari_base_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
    ATTACHMENT_MAX_BODY_BYTES, DEFAULT_MAX_BODY_BYTES,
};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION_ID: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
    command_counter: std::cell::Cell<u32>,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        vec![
            ("Origin", DEPLOYMENT_A),
            (SESSION_HEADER, self.session_id.as_str()),
            ("Content-Type", "application/json"),
        ]
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A distinct `cmd_` per call. The dedupe table is keyed on it, so two commands sharing one id
    /// would answer from the record rather than running.
    fn next_command_id(&self) -> String {
        let n = self.command_counter.get() + 1;
        self.command_counter.set(n);
        format!("cmd_{:0>22}", n)
    }

    fn frame(&self, command_id: &str, inner: &serde_json::Value) -> Frame {
        let seq = self.next_seq();
        let conversation_id = inner["conversationId"].as_str().unwrap().to_string();
        let spec = FrameSpec {
            generation: inner["generation"].as_u64().unwrap_or(0) as u32,
            ..FrameSpec::new(
                DEPLOYMENT_A,
                BROWSER_KEY_ID,
                DEVICE_ID,
                &conversation_id,
                command_id,
                CLIENT_REQUEST_ID,
                seq,
                self.handle.transport().host.now_ms(),
            )
        };
        common::seal(&spec, &self.keys, &self.browser.identity, inner)
    }

    /// Sends one command and returns the opened `command.*` event.
    async fn command(
        &self,
        conversation_id: &str,
        type_name: &str,
        fields: serde_json::Value,
    ) -> serde_json::Value {
        let command_id = self.next_command_id();
        let mut inner = serde_json::json!({
            "type": type_name,
            "commandId": command_id,
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": conversation_id,
            "generation": if conversation_id == "-" { 0 } else { 1 },
            "issuedAtMs": self.handle.transport().host.now_ms(),
            "expectedRevision": serde_json::Value::Null,
        });
        for (key, value) in fields.as_object().expect("fields object") {
            inner[key] = value.clone();
        }
        let frame = self.frame(&command_id, &inner);
        // The upload has its own route — the only one whose body may pass 64 KiB, and the only one
        // that accepts an `attachment.put`. Everything else is an ordinary command.
        let path = if type_name == "attachment.put" {
            format!("/v1/conversations/{conversation_id}/attachments")
        } else {
            format!("/v1/conversations/{conversation_id}/commands")
        };
        let reply = send(
            self.port(),
            "POST",
            &path,
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        open_sealed(&self.keys, &reply)
    }

    /// Uploads `body` in `chunks` pieces and returns the last answer plus the id it used.
    async fn upload(
        &self,
        conversation_id: &str,
        name: &str,
        mime: &str,
        body: &[u8],
        chunks: usize,
    ) -> (String, serde_json::Value) {
        let id = attachments::new_id();
        let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(body));
        let per = body.len().div_ceil(chunks.max(1));
        let mut last = serde_json::Value::Null;
        for index in 0..chunks {
            let start = (index * per).min(body.len());
            let end = ((index + 1) * per).min(body.len());
            last = self
                .command(
                    conversation_id,
                    "attachment.put",
                    serde_json::json!({
                        "attachmentId": id,
                        "filename": name,
                        "mimeType": mime,
                        "byteLength": body.len(),
                        "sha256": digest,
                        "chunkIndex": index,
                        "chunkCount": chunks,
                        "data": URL_SAFE_NO_PAD.encode(&body[start..end]),
                    }),
                )
                .await;
        }
        (id, last)
    }

    fn conversation(&self, deployment: &str, conversation_id: &str) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: conversation_id.into(),
                run_path: "resident".into(),
                revision: 0,
                generation: 1,
            },
        )
        .expect("create conversation");
    }
}

/// A listener with a session open, a real store, and the real runtime backend behind it.
async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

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
    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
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
            long_poll_ms: 200,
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

    let harness = Harness {
        handle,
        ctx,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        command_counter: std::cell::Cell::new(0),
    };
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID);
    harness
}

fn completed(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(
        event["type"], "command.completed",
        "expected a completion, got {event}"
    );
    &event["result"]
}

fn rejected_code(event: &serde_json::Value) -> &str {
    assert_eq!(
        event["type"], "command.rejected",
        "expected a refusal, got {event}"
    );
    event["code"].as_str().expect("code")
}

// ---------------------------------------------------------------------------
// Upload
// ---------------------------------------------------------------------------

#[tokio::test]
async fn three_chunks_complete_with_a_matching_digest() {
    let harness = boot().await;
    let body: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();

    let id = attachments::new_id();
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&body));
    for index in 0..3usize {
        let start = index * 1000;
        let answer = harness
            .command(
                CONVERSATION_ID,
                "attachment.put",
                serde_json::json!({
                    "attachmentId": id,
                    "filename": "screenshot.png",
                    "mimeType": "image/png",
                    "byteLength": body.len(),
                    "sha256": digest,
                    "chunkIndex": index,
                    "chunkCount": 3,
                    "data": URL_SAFE_NO_PAD.encode(&body[start..start + 1000]),
                }),
            )
            .await;
        let result = completed(&answer);
        assert_eq!(result["attachmentId"], id);
        if index < 2 {
            // A chunk that is not the last one says how far the upload got, and nothing else.
            assert_eq!(result["complete"], false, "chunk {index}");
            assert_eq!(result["receivedChunks"], index as u64 + 1);
        } else {
            assert_eq!(result["complete"], true);
            assert!(result.get("receivedChunks").is_none());
        }
    }

    // And the file on disk is the file that was sent, byte for byte.
    let row = attachments::get(harness.ctx.as_ref(), DEPLOYMENT_A, &id).expect("row");
    assert!(row.complete());
    // Sealed at rest (S-18): only opened, never read as it lies.
    assert_ne!(std::fs::read(row.path()).unwrap(), body);
    assert_eq!(attachments::read_whole(harness.ctx.as_ref(), DEPLOYMENT_A, &row).unwrap(), body);
}

#[tokio::test]
async fn a_digest_that_does_not_match_deletes_the_partial() {
    let harness = boot().await;
    let id = attachments::new_id();
    let body = b"what actually arrived".to_vec();

    // Chunk 0 of 2 lands, so there is a file and a row to lose.
    let first = harness
        .command(
            CONVERSATION_ID,
            "attachment.put",
            serde_json::json!({
                "attachmentId": id,
                "filename": "todo.txt",
                "mimeType": "text/plain",
                "byteLength": body.len(),
                "sha256": URL_SAFE_NO_PAD.encode(Sha256::digest(b"what was promised")),
                "chunkIndex": 0,
                "chunkCount": 2,
                "data": URL_SAFE_NO_PAD.encode(&body[..10]),
            }),
        )
        .await;
    assert_eq!(completed(&first)["complete"], false);
    let path = attachments::get(harness.ctx.as_ref(), DEPLOYMENT_A, &id)
        .expect("row")
        .path()
        .to_path_buf();
    assert!(path.exists());

    let last = harness
        .command(
            CONVERSATION_ID,
            "attachment.put",
            serde_json::json!({
                "attachmentId": id,
                "filename": "todo.txt",
                "mimeType": "text/plain",
                "byteLength": body.len(),
                "sha256": URL_SAFE_NO_PAD.encode(Sha256::digest(b"what was promised")),
                "chunkIndex": 1,
                "chunkCount": 2,
                "data": URL_SAFE_NO_PAD.encode(&body[10..]),
            }),
        )
        .await;

    assert_eq!(rejected_code(&last), "attachment_checksum_mismatch");
    assert!(!path.exists(), "the partial file is gone");
    let listed = harness
        .command(CONVERSATION_ID, "attachment.list", serde_json::json!({}))
        .await;
    assert_eq!(completed(&listed)["attachments"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn the_per_conversation_ceiling_refuses_before_writing_anything() {
    let harness = boot().await;
    for i in 0..MAX_FILES {
        let (_, answer) = harness
            .upload(CONVERSATION_ID, &format!("{i}.txt"), "text/plain", b"x", 1)
            .await;
        assert_eq!(completed(&answer)["complete"], true, "file {i}");
    }

    let (_, refused) = harness
        .upload(CONVERSATION_ID, "one-too-many.txt", "text/plain", b"x", 1)
        .await;
    assert_eq!(rejected_code(&refused), "attachment_limit");

    // The refusal wrote nothing: the directory still holds exactly the files that were accepted.
    let listed = completed(
        &harness
            .command(CONVERSATION_ID, "attachment.list", serde_json::json!({}))
            .await,
    )
    .clone();
    let stored = listed["attachments"].as_array().unwrap();
    assert_eq!(stored.len(), MAX_FILES);
    let dir = attachments::get(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        stored[0]["attachmentId"].as_str().unwrap(),
    )
    .expect("row")
    .path()
    .parent()
    .expect("conversation dir")
    .to_path_buf();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), MAX_FILES);
}

// ---------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------

#[tokio::test]
async fn previews_answer_text_an_image_and_neither() {
    let harness = boot().await;

    let (text_id, _) = harness
        .upload(CONVERSATION_ID, "a.txt", "text/plain", b"hello relay", 1)
        .await;
    let answer = harness
        .command(
            "-",
            "attachment.preview",
            serde_json::json!({ "attachmentId": text_id }),
        )
        .await;
    let result = completed(&answer);
    assert_eq!(result["mime"], "text/plain");
    assert_eq!(result["text"], "hello relay");
    assert_eq!(result["truncated"], false);

    let png = b"\x89PNG\r\n\x1a\nnot a real encoder's output".to_vec();
    let (image_id, _) = harness
        .upload(CONVERSATION_ID, "shot.png", "image/png", &png, 1)
        .await;
    let result = completed(
        &harness
            .command(
                "-",
                "attachment.preview",
                serde_json::json!({ "attachmentId": image_id }),
            )
            .await,
    )
    .clone();
    assert_eq!(result["mime"], "image/png");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(result["thumbnailPng"].as_str().expect("thumbnail"))
            .expect("base64"),
        png
    );

    let (other_id, _) = harness
        .upload(
            CONVERSATION_ID,
            "archive.zip",
            "application/zip",
            b"PK\x03\x04",
            1,
        )
        .await;
    let result = completed(
        &harness
            .command(
                "-",
                "attachment.preview",
                serde_json::json!({ "attachmentId": other_id }),
            )
            .await,
    )
    .clone();
    assert_eq!(result["previewable"], false);
    assert!(result.get("text").is_none());
    assert!(result.get("thumbnailPng").is_none());
}

// ---------------------------------------------------------------------------
// Files already on this computer
// ---------------------------------------------------------------------------

/// Registers a workspace whose root is `root`, through the path the app actually uses: the folder
/// dialog on this machine answers, `picked` remembers it, and the registry stores what came back.
async fn register_root(ctx: &InMemoryRuntimeContext, root: &Path) -> String {
    let workspace = workspaces::ensure(ctx, DEPLOYMENT_A, "DEV")
        .await
        .expect("ensure workspace");
    ctx.ui_script().push_folder(Some(root.to_path_buf()));
    workspaces::register_root(ctx, DEPLOYMENT_A, &workspace.workspace_id)
        .await
        .expect("register root");
    workspace.workspace_id
}

#[tokio::test]
async fn a_picked_file_inside_a_registered_root_is_stored_and_one_outside_is_not_copied() {
    let harness = boot().await;
    let project = tempfile::tempdir().expect("project dir");
    let root = project.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    register_root(harness.ctx.as_ref(), &root).await;

    let inside = root.join("design.md");
    std::fs::write(&inside, b"# inside an allowed root").unwrap();
    harness.ctx.ui_script().push_files(vec![inside.clone()]);

    let answer = harness
        .command(CONVERSATION_ID, "attachment.pick", serde_json::json!({}))
        .await;
    let picked = completed(&answer)["attachments"].as_array().unwrap().clone();
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0]["name"], "design.md");
    assert_eq!(picked[0]["complete"], true);
    // Copied, not referenced: the store's file is its own, so a later rewrite of the source does
    // not change what the runner will read.
    let row = attachments::get(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        picked[0]["attachmentId"].as_str().unwrap(),
    )
    .expect("row");
    assert_ne!(row.path(), inside.as_path());
    // Sealed at rest (S-18): only opened, never read as it lies.
    assert_ne!(std::fs::read(row.path()).unwrap(), b"# inside an allowed root");
    assert_eq!(
        attachments::read_whole(harness.ctx.as_ref(), DEPLOYMENT_A, &row).unwrap(),
        b"# inside an allowed root"
    );

    // The same dialog, a file nobody registered. Refused, and nothing copied.
    let elsewhere = tempfile::tempdir().expect("other dir");
    let outside = elsewhere.path().join("id_rsa");
    std::fs::write(&outside, b"-----BEGIN PRIVATE KEY-----").unwrap();
    harness.ctx.ui_script().push_files(vec![outside]);

    let refused = harness
        .command(CONVERSATION_ID, "attachment.pick", serde_json::json!({}))
        .await;
    assert_eq!(rejected_code(&refused), "runtime_error");
    let listed = completed(
        &harness
            .command(CONVERSATION_ID, "attachment.list", serde_json::json!({}))
            .await,
    )
    .clone();
    assert_eq!(
        listed["attachments"].as_array().unwrap().len(),
        1,
        "only the file inside the root was stored"
    );
}

#[tokio::test]
async fn a_dialog_that_cannot_be_put_up_says_so_rather_than_failing_quietly() {
    let harness = boot().await;
    // Nothing queued: `ScriptedNativeUi` answers with no files, which is what a cancelled or
    // impossible dialog looks like. Design §8 — never a silent success, never a silent denial.
    let answer = harness
        .command(CONVERSATION_ID, "attachment.pick", serde_json::json!({}))
        .await;
    assert_eq!(rejected_code(&answer), "native_confirm_required");
}

// ---------------------------------------------------------------------------
// Scope, secrecy, size
// ---------------------------------------------------------------------------

#[tokio::test]
async fn another_deployments_attachment_id_is_not_found() {
    let harness = boot().await;
    // Uploaded under server B by the runtime directly — the point is that server A's *session*
    // cannot reach it, not that the upload is impossible.
    let id = attachments::new_id();
    let body = b"server B's file".to_vec();
    attachments::put(
        harness.ctx.as_ref(),
        DEPLOYMENT_B,
        CONVERSATION_ID,
        attachments::PutChunk {
            attachment_id: &id,
            filename: "b.txt",
            mime_type: "text/plain",
            byte_length: body.len() as u64,
            sha256: &URL_SAFE_NO_PAD.encode(Sha256::digest(&body)),
            chunk_index: 0,
            chunk_count: 1,
            data: &URL_SAFE_NO_PAD.encode(&body),
        },
    )
    .await
    .expect("upload under B");

    for command in ["attachment.preview", "attachment.remove"] {
        let answer = harness
            .command("-", command, serde_json::json!({ "attachmentId": id }))
            .await;
        assert_eq!(rejected_code(&answer), "attachment_not_found", "{command}");
    }
    // And it is still there: a refused read must not be a delete.
    assert!(attachments::get(harness.ctx.as_ref(), DEPLOYMENT_B, &id).is_ok());
}

#[tokio::test]
async fn no_sealed_answer_carries_an_absolute_path() {
    let harness = boot().await;
    let project = tempfile::tempdir().expect("project dir");
    let root = project.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    register_root(harness.ctx.as_ref(), &root).await;
    let inside = root.join("design.md");
    std::fs::write(&inside, b"hello").unwrap();
    harness.ctx.ui_script().push_files(vec![inside]);

    let mut answers = Vec::new();
    let (uploaded, put) = harness
        .upload(CONVERSATION_ID, "a.txt", "text/plain", b"hello", 1)
        .await;
    answers.push(put);
    answers.push(
        harness
            .command(CONVERSATION_ID, "attachment.pick", serde_json::json!({}))
            .await,
    );
    answers.push(
        harness
            .command(CONVERSATION_ID, "attachment.list", serde_json::json!({}))
            .await,
    );
    answers.push(
        harness
            .command(
                "-",
                "attachment.preview",
                serde_json::json!({ "attachmentId": uploaded }),
            )
            .await,
    );
    answers.push(
        harness
            .command(
                "-",
                "attachment.remove",
                serde_json::json!({ "attachmentId": uploaded }),
            )
            .await,
    );

    // The two directories every answer would have to name if a path had leaked: the store itself,
    // and the checkout the pick came from.
    let store = harness.ctx.dir().to_string_lossy().into_owned();
    let checkout = root.to_string_lossy().into_owned();
    for answer in &answers {
        let text = answer.to_string();
        assert!(!text.contains(&store), "store path in {text}");
        assert!(!text.contains(&checkout), "checkout path in {text}");
        // And nothing that is shaped like one either. The file *name* is legitimate — a chip shows
        // it — so the check is on the shape: a value that begins at a filesystem root.
        assert_eq!(absolute_paths_in(answer), Vec::<String>::new(), "{text}");
    }
}

/// Every string in a JSON answer that reads as an absolute path. Recursive because the answers
/// nest (`attachments[].name`), and shape-based because the directory a test knows about is not the
/// only one a leak could name.
fn absolute_paths_in(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(s) => {
            let windows = s.len() > 2 && s.as_bytes()[1] == b':' && s.as_bytes()[2] == b'\\';
            if s.starts_with('/') || s.starts_with("\\\\") || windows {
                vec![s.clone()]
            } else {
                Vec::new()
            }
        }
        serde_json::Value::Array(items) => items.iter().flat_map(absolute_paths_in).collect(),
        serde_json::Value::Object(map) => map.values().flat_map(absolute_paths_in).collect(),
        _ => Vec::new(),
    }
}

#[tokio::test]
async fn only_the_upload_route_takes_a_body_past_the_default_cap() {
    let harness = boot().await;
    let attachments = format!("/v1/conversations/{CONVERSATION_ID}/attachments");
    let commands = format!("/v1/conversations/{CONVERSATION_ID}/commands");
    let over_default = vec![b'x'; DEFAULT_MAX_BODY_BYTES + 1];

    // Just over the upload route's own ceiling. Refused before anything is parsed, so the body can
    // be filler.
    let reply: Reply = send(
        harness.port(),
        "POST",
        &attachments,
        &harness.headers(),
        Some(&vec![b'x'; ATTACHMENT_MAX_BODY_BYTES + 1]),
    )
    .await;
    assert_eq!(reply.status, 413, "{}", reply.body);

    // Over the default but under that ceiling: the upload route has to let this reach the parser,
    // because a 256 KiB chunk lands here.
    let reply = send(
        harness.port(),
        "POST",
        &attachments,
        &harness.headers(),
        Some(&vec![b'x'; 200 * 1024]),
    )
    .await;
    assert_eq!(reply.status, 400, "the raise did not reach the upload route");

    // The command surface is untouched — the exception is one route wide, not one surface wide.
    let reply = send(
        harness.port(),
        "POST",
        &commands,
        &harness.headers(),
        Some(&over_default),
    )
    .await;
    assert_eq!(reply.status, 413, "{}", reply.body);

    // And so is the handshake.
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &[("Origin", DEPLOYMENT_A), ("Content-Type", "application/json")],
        Some(&over_default),
    )
    .await;
    assert_eq!(reply.status, 413, "{}", reply.body);
}

/// The narrowness of the raise, stated as the property that makes it safe: the route that may
/// carry a megabyte will carry **only** a file chunk.
#[tokio::test]
async fn the_upload_route_refuses_a_command_that_is_not_an_attachment_chunk() {
    let harness = boot().await;
    let command_id = harness.next_command_id();
    let inner = serde_json::json!({
        "type": "conversation.stop",
        "commandId": command_id,
        "clientRequestId": CLIENT_REQUEST_ID,
        "conversationId": CONVERSATION_ID,
        "generation": 1,
        "issuedAtMs": harness.handle.transport().host.now_ms(),
        "expectedRevision": serde_json::Value::Null,
        "reason": "user",
    });
    let frame = harness.frame(&command_id, &inner);
    let reply = send(
        harness.port(),
        "POST",
        &format!("/v1/conversations/{CONVERSATION_ID}/attachments"),
        &harness.headers(),
        Some(serde_json::to_vec(&frame).unwrap().as_slice()),
    )
    .await;
    // A properly signed, properly sealed frame, refused for being the wrong *kind* of command on
    // this path — the same class of refusal the permission route makes for a mismatched id.
    assert_eq!(reply.status, 403, "{}", reply.body);

    // The same command on the command route runs, which is what makes the refusal above about the
    // path rather than about the frame.
    let answer = harness
        .command(CONVERSATION_ID, "conversation.stop", serde_json::json!({ "reason": "user" }))
        .await;
    assert!(
        answer["type"] == "command.completed" || answer["type"] == "command.rejected",
        "the frame itself is fine: {answer}"
    );
}

#[tokio::test]
async fn a_chunk_larger_than_the_plaintext_ceiling_is_refused_after_the_seal() {
    let harness = boot().await;
    // Inside the 1 MiB body cap once sealed, and over the 256 KiB per-chunk plaintext cap. The
    // frame opens; the refusal comes from the store, which is the point — a cap on ciphertext is
    // not a cap on what it decodes to.
    let body = vec![b'x'; 300 * 1024];
    let id = attachments::new_id();
    let answer = harness
        .command(
            CONVERSATION_ID,
            "attachment.put",
            serde_json::json!({
                "attachmentId": id,
                "filename": "big.bin",
                "mimeType": "application/octet-stream",
                "byteLength": body.len(),
                "sha256": URL_SAFE_NO_PAD.encode(Sha256::digest(&body)),
                "chunkIndex": 0,
                "chunkCount": 1,
                "data": URL_SAFE_NO_PAD.encode(&body),
            }),
        )
        .await;
    assert_eq!(rejected_code(&answer), "attachment_limit");
    assert!(attachments::get(harness.ctx.as_ref(), DEPLOYMENT_A, &id).is_err());
}

#[tokio::test]
async fn removing_an_attachment_takes_the_row_and_the_bytes() {
    let harness = boot().await;
    let (id, _) = harness
        .upload(CONVERSATION_ID, "a.txt", "text/plain", b"x", 1)
        .await;
    let path: PathBuf = attachments::get(harness.ctx.as_ref(), DEPLOYMENT_A, &id)
        .expect("row")
        .path()
        .to_path_buf();

    let answer = harness
        .command(
            "-",
            "attachment.remove",
            serde_json::json!({ "attachmentId": id }),
        )
        .await;
    assert_eq!(completed(&answer)["removed"], true);
    assert!(!path.exists());

    // A second removal is a refusal, not a silent success.
    let again = harness
        .command(
            "-",
            "attachment.remove",
            serde_json::json!({ "attachmentId": id }),
        )
        .await;
    assert_eq!(rejected_code(&again), "attachment_not_found");
}
