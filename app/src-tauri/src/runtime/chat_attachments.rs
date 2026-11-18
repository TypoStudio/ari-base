//! A conversation's files onto the issue a runner created through MCP (IST-53).
//!
//! A runner in a work session calls the tracker's MCP tools itself — `create_issue`,
//! `create_ticket`, `attach_file` — straight at the server. The files the user dropped into the
//! conversation are on *this* disk (`attachments`), so the server can only take their `att_` ids:
//! it checks their shape, creates the issue, and answers a marker line naming the issue they belong
//! to. This module is the other half — it reads that line off the tool result and uploads the bytes
//! through the ordinary presign route, which enforces the per-issue count and the project's size cap.
//!
//! ## What is trusted
//!
//! Only a result of one of those three tools on **this app's** MCP server, and only ids the call
//! itself named. A marker line in any other output — an issue description read back by
//! `get_issue`, a file the agent printed — is ignored, so text an outsider wrote cannot point this
//! conversation's files at their issue. Each id must then be **this conversation's** and complete,
//! the same rule `attachments::paths_for` applies to a prompt; another conversation's id is skipped
//! and never read.

use std::time::Duration;

use super::attachments::{self, Attachment};
use super::context::RuntimeContext;
use super::quickchat::QuickFuture;

/// What the server's `withChatAttachments` (`api/src/mcp/tools.js`) puts at the start of the line.
pub const MARKER: &str = "[chat-attachments]";

/// The tools whose answer may carry the marker.
const TOOLS: &[&str] = &["create_issue", "create_ticket", "attach_file"];

/// Name of the synthetic tool row that reports the upload in the conversation.
pub const REPORT_TOOL: &str = "attach_chat_files";

/// How long one file's presign + upload may take.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Whether `name` is one of [`TOOLS`] on the server [`super::mcp`] injects — as Claude Code names it
/// (`mcp__issue-tracker__create_issue`) or as codex does (`issue-tracker/create_issue`).
pub fn is_upload_tool(name: &str) -> bool {
    let server = super::mcp::SERVER_NAME;
    let tool = name
        .strip_prefix(&format!("mcp__{server}__"))
        .or_else(|| name.strip_prefix(&format!("{server}/")));
    tool.is_some_and(|t| TOOLS.contains(&t))
}

/// The files a tool result asks this app to upload, and where.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub issue_id: String,
    pub project_id: String,
    #[serde(default)]
    pub code: String,
    pub attachments: Vec<String>,
}

/// `att_x` from `att_x` or from the path the runner was shown, which ends in the id.
fn id_of(raw: &str) -> &str {
    raw.trim().rsplit(['/', '\\']).next().unwrap_or("")
}

/// A server id that goes into a URL path as it is.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Codex reports an MCP result as the call's JSON (`{"content":[{"type":"text","text":…}]}`);
/// Claude Code's is already the text.
fn text_of(result: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(result) {
        Ok(value) => match value.get("content").and_then(|c| c.as_array()) {
            Some(blocks) => blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
            None => result.to_string(),
        },
        Err(_) => result.to_string(),
    }
}

/// The upload one tool call's result asks for, limited to the ids the call itself named.
pub fn pending_of(input: &serde_json::Value, result: &str) -> Option<Pending> {
    let asked: Vec<&str> = input
        .get("attachments")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str())
        .map(id_of)
        .collect();
    let text = text_of(result);
    let line = text.lines().find_map(|l| l.trim_start().strip_prefix(MARKER))?;
    let mut pending: Pending = serde_json::from_str(line.trim()).ok()?;
    if !plain_id(&pending.issue_id) || !plain_id(&pending.project_id) {
        return None;
    }
    let mut kept: Vec<String> = Vec::new();
    for id in pending.attachments.drain(..) {
        if asked.contains(&id.as_str()) && !kept.contains(&id) {
            kept.push(id);
        }
    }
    pending.attachments = kept;
    (!pending.attachments.is_empty()).then_some(pending)
}

/// Where one file goes.
pub struct Target {
    pub deployment_id: String,
    pub token: String,
    pub org_id: String,
    pub project_id: String,
    pub issue_id: String,
}

/// Puts one file on an issue. A trait so the tests can stand in for the server.
pub trait IssueUploader: Send + Sync {
    fn upload<'a>(&'a self, target: &'a Target, file: &'a Attachment) -> QuickFuture<'a, Result<(), String>>;
}

/// A file that was not uploaded, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// File names, in the order the call named them.
    pub uploaded: Vec<String>,
    pub skipped: Vec<Skipped>,
}

impl Outcome {
    /// The tool row's result text.
    pub fn summary(&self, code: &str) -> String {
        let mut lines = vec![format!("{code}: 첨부 {}개 등록", self.uploaded.len())];
        lines.extend(self.uploaded.iter().map(|n| format!("- {n}")));
        if !self.skipped.is_empty() {
            lines.push(format!("건너뜀 {}개", self.skipped.len()));
            lines.extend(self.skipped.iter().map(|s| format!("- {}: {}", s.name, s.reason)));
        }
        lines.join("\n")
    }
}

/// Uploads each named file of `conversation_id`, one at a time, so a refusal (the 10-file limit,
/// the size cap) skips that file and not the rest.
pub async fn upload(
    ctx: &dyn RuntimeContext,
    uploader: &dyn IssueUploader,
    target: &Target,
    conversation_id: &str,
    ids: &[String],
) -> Outcome {
    let mut out = Outcome::default();
    for id in ids {
        let row = match attachments::get(ctx, &target.deployment_id, id) {
            Ok(row) if row.conversation_id == conversation_id && row.complete() && row.path().exists() => row,
            // The same answer for "no such id" and "another conversation's": which one it was is
            // not this conversation's business.
            _ => {
                out.skipped.push(Skipped {
                    name: id.clone(),
                    reason: "이 대화의 첨부가 아닙니다".to_string(),
                });
                continue;
            }
        };
        match uploader.upload(target, &row).await {
            Ok(()) => out.uploaded.push(row.name.clone()),
            Err(reason) => out.skipped.push(Skipped { name: row.name.clone(), reason }),
        }
    }
    out
}

/// The real one: `POST …/attachments/upload-urls` for one file, then `PUT` the bytes to the URL it
/// answers — the browser's route (`issueStore.uploadAttachments`), so the server's limits and its
/// `attachment.added` trigger apply the same way.
pub struct HttpIssueUploader;

impl HttpIssueUploader {
    async fn run(target: &Target, file: &Attachment) -> Result<(), String> {
        let base = crate::auth::pairing::HttpPairingApi::base(&target.deployment_id).map_err(|e| e.to_string())?;
        let client = crate::http::builder()
            .timeout(UPLOAD_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        let url = format!(
            "{base}/api/manage/issues/{}/{}/attachments/upload-urls",
            target.project_id, target.issue_id
        );
        let mut request = client.post(url).bearer_auth(&target.token).json(&serde_json::json!({
            "files": [{ "fileName": file.name, "fileSize": file.size, "contentType": file.mime }],
        }));
        if !target.org_id.is_empty() {
            request = request.header("X-Org-Id", &target.org_id);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let body: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
        if !status.is_success() {
            return Err(body
                .get("message")
                .or_else(|| body.get("error").and_then(|e| e.get("message")))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16())));
        }
        let upload_url = body
            .get("data")
            .and_then(|d| d.get(0))
            .and_then(|d| d.get("uploadUrl"))
            .and_then(|v| v.as_str())
            .ok_or("업로드 주소를 받지 못했습니다")?;
        // The same rule as every other call this app makes: https, or http to loopback only.
        crate::auth::pairing::HttpPairingApi::base(upload_url).map_err(|e| e.to_string())?;
        let bytes = tokio::fs::read(file.path()).await.map_err(|e| e.to_string())?;
        let put = client
            .put(upload_url)
            .header(reqwest::header::CONTENT_TYPE, &file.mime)
            .body(bytes)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !put.status().is_success() {
            return Err(format!("저장소 업로드 실패: HTTP {}", put.status().as_u16()));
        }
        Ok(())
    }
}

impl IssueUploader for HttpIssueUploader {
    fn upload<'a>(&'a self, target: &'a Target, file: &'a Attachment) -> QuickFuture<'a, Result<(), String>> {
        Box::pin(HttpIssueUploader::run(target, file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::attachments::PutChunk;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;

    const A: &str = "https://issue.example-a.test";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
    const OTHER: &str = "conv_otherConversation00000";

    async fn stage(ctx: &InMemoryRuntimeContext, conversation: &str, name: &str, body: &[u8]) -> String {
        let id = attachments::new_id();
        attachments::put(
            ctx,
            A,
            conversation,
            PutChunk {
                attachment_id: &id,
                filename: name,
                mime_type: "image/png",
                byte_length: body.len() as u64,
                sha256: &URL_SAFE_NO_PAD.encode(Sha256::digest(body)),
                chunk_index: 0,
                chunk_count: 1,
                data: &URL_SAFE_NO_PAD.encode(body),
            },
        )
        .await
        .expect("stage");
        id
    }

    /// Records what it was asked to upload; refuses names starting with `big`.
    #[derive(Default)]
    struct Fake(Mutex<Vec<(String, String)>>);

    impl IssueUploader for Fake {
        fn upload<'a>(&'a self, target: &'a Target, file: &'a Attachment) -> QuickFuture<'a, Result<(), String>> {
            Box::pin(async move {
                if file.name.starts_with("big") {
                    return Err("파일 크기 초과".to_string());
                }
                self.0.lock().unwrap().push((target.issue_id.clone(), file.name.clone()));
                Ok(())
            })
        }
    }

    fn target() -> Target {
        Target {
            deployment_id: A.into(),
            token: "itk_x".into(),
            org_id: "org_1".into(),
            project_id: "p_dev".into(),
            issue_id: "i_1".into(),
        }
    }

    #[test]
    fn only_the_three_tools_on_this_apps_server_count() {
        assert!(is_upload_tool("mcp__issue-tracker__create_issue"));
        assert!(is_upload_tool("mcp__issue-tracker__attach_file"));
        assert!(is_upload_tool("issue-tracker/create_ticket"));
        assert!(!is_upload_tool("mcp__issue-tracker__get_issue"));
        assert!(!is_upload_tool("mcp__other__create_issue"));
        assert!(!is_upload_tool("create_issue"));
    }

    #[test]
    fn the_marker_names_the_issue_and_only_ids_the_call_asked_for() {
        let input = serde_json::json!({ "attachments": ["/tmp/s/att_a", "att_b"] });
        let result = format!(
            "{MARKER} {{\"issueId\":\"i_1\",\"projectId\":\"p_dev\",\"code\":\"DEV-1\",\"attachments\":[\"att_a\",\"att_b\",\"att_stranger\"]}}\n이슈 생성 완료"
        );
        let pending = pending_of(&input, &result).expect("pending");
        assert_eq!(pending.code, "DEV-1");
        assert_eq!(pending.attachments, vec!["att_a", "att_b"]);
    }

    #[test]
    fn a_codex_result_is_read_through_its_content_blocks() {
        let input = serde_json::json!({ "attachments": ["att_a"] });
        let inner = format!("{MARKER} {{\"issueId\":\"i_1\",\"projectId\":\"p_dev\",\"attachments\":[\"att_a\"]}}");
        let result = serde_json::json!({ "content": [{ "type": "text", "text": inner }] }).to_string();
        assert_eq!(pending_of(&input, &result).expect("pending").attachments, vec!["att_a"]);
    }

    #[test]
    fn no_marker_no_ids_or_a_bad_issue_id_is_nothing() {
        let input = serde_json::json!({ "attachments": ["att_a"] });
        assert!(pending_of(&input, "이슈 생성 완료 (code=DEV-1)").is_none());
        let line = format!("{MARKER} {{\"issueId\":\"i_1\",\"projectId\":\"p_dev\",\"attachments\":[\"att_a\"]}}");
        assert!(pending_of(&serde_json::json!({}), &line).is_none());
        let traversal = format!("{MARKER} {{\"issueId\":\"../x\",\"projectId\":\"p_dev\",\"attachments\":[\"att_a\"]}}");
        assert!(pending_of(&input, &traversal).is_none());
    }

    #[tokio::test]
    async fn another_conversations_file_is_skipped_and_never_uploaded() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let mine = stage(&ctx, CONV, "shot.png", b"png-bytes").await;
        let theirs = stage(&ctx, OTHER, "secret.png", b"other").await;
        let fake = Fake::default();

        let out = upload(&ctx, &fake, &target(), CONV, &[mine, theirs.clone(), "att_missing".into()]).await;

        assert_eq!(out.uploaded, vec!["shot.png"]);
        assert_eq!(*fake.0.lock().unwrap(), vec![("i_1".to_string(), "shot.png".to_string())]);
        assert_eq!(out.skipped.len(), 2);
        assert_eq!(out.skipped[0].name, theirs);
        assert!(!out.summary("DEV-1").contains("secret.png"));
    }

    #[tokio::test]
    async fn a_refused_file_is_skipped_and_the_rest_still_go() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let big = stage(&ctx, CONV, "big.mov", b"huge").await;
        let small = stage(&ctx, CONV, "note.txt", b"hi").await;
        let fake = Fake::default();

        let out = upload(&ctx, &fake, &target(), CONV, &[big, small]).await;

        assert_eq!(out.uploaded, vec!["note.txt"]);
        assert_eq!(out.skipped, vec![Skipped { name: "big.mov".into(), reason: "파일 크기 초과".into() }]);
        assert!(out.summary("DEV-1").starts_with("DEV-1: 첨부 1개 등록"));
    }
}
