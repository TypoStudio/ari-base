// Ported from desktop/src-tauri/src/templates.rs @ 1b877a8
//
// Prompt templates — stored on disk (`<data>/deployments/<id>/templates/{kind}.md`) + variable
// substitution.
//
// Default templates are embedded in the binary at compile time (`include_str!`).
// A user-edited version on disk takes precedence.
// Variables use simple `{{name}}` substitution (a small mustache-compatible subset).
//
// One change: the path. `config::templates_dir` was app-wide; inventory §2(b) files templates
// under 서버별, so every entry point takes a `deployment_id` and goes through
// `DeploymentFile::Templates`. The kind is percent-encoded into a single path component by
// `context::encode_path_segment`, which is also what stops a kind like `../../runners` from
// escaping — the desktop joined it raw and relied on `default_for` having rejected it first.
// Everything else, `render` and `truncate_to_tokens` included, is unchanged.
//
// TODO(RLY-2-7): `read`/`write` are not routed to a caller yet — the settings screen (RLY-1-6)
// and `sessions` (RLY-1-4) are what will call them.

use super::context::{DeploymentFile, RuntimeContext};

/// The only kind. There used to be a `design` one that asked for a sub-issue breakdown as JSON;
/// the app applied it. That is now something to ask for in the conversation, and the agent files
/// the sub-issues itself through the tracker's own tools.
pub const KIND_EXECUTE: &str = "execute";

const DEFAULT_EXECUTE: &str = include_str!("templates/execute.md");

/// The built-in text for a kind, ignoring whatever the user has saved. What the settings screen
/// offers as "load the default": once a template is edited there is otherwise no way back to it.
pub fn default_text(kind: &str) -> Result<&'static str, String> {
    default_for(kind)
}

fn default_for(kind: &str) -> Result<&'static str, String> {
    match kind {
        KIND_EXECUTE => Ok(DEFAULT_EXECUTE),
        _ => Err(format!("unknown template kind: {kind}")),
    }
}

/// Every kind this build ships, and whether this server has saved its own copy (RLY-3-1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateEntry {
    pub kind: &'static str,
    /// `true` once `write` has put a file there — which is what makes "revert to the shipped text"
    /// an offer worth drawing.
    pub has_custom: bool,
}

/// The index behind `templates.list`. Synchronous: it is one `exists` per shipped kind, and there
/// is one kind.
pub fn list<'a>(
    ctx: &'a dyn RuntimeContext,
    deployment_id: &'a str,
) -> impl Iterator<Item = TemplateEntry> + 'a {
    [KIND_EXECUTE].into_iter().map(move |kind| TemplateEntry {
        kind,
        has_custom: ctx
            .deployment_file(deployment_id, DeploymentFile::Templates(kind.to_string()))
            .exists(),
    })
}

pub async fn read(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    kind: &str,
) -> Result<String, String> {
    // Before the path is built, not after: an unknown kind must not reach the filesystem at all.
    let default = default_for(kind)?;
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Templates(kind.to_string()));
    if path.exists() {
        tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| format!("read {path:?}: {e}"))
    } else {
        Ok(default.to_string())
    }
}

pub async fn write(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    kind: &str,
    content: &str,
) -> Result<(), String> {
    let _ = default_for(kind)?; // validate kind
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Templates(kind.to_string()));
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create {parent:?}: {e}"))?;
    }
    let tmp = path.with_extension("md.tmp");
    tokio::fs::write(&tmp, content)
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;
    Ok(())
}

/// Simple `{{name}}` substitution. Missing variables are replaced with an empty string.
/// No nesting or if/each support — intentionally kept minimal.
pub fn render(template: &str, vars: &serde_json::Value) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            // find closing }}
            if let Some(close) = find_close(bytes, i + 2) {
                let name = std::str::from_utf8(&bytes[i + 2..close]).unwrap_or("").trim();
                out.push_str(&resolve(vars, name));
                i = close + 2;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn find_close(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < bytes.len() {
        if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn resolve(vars: &serde_json::Value, dotted: &str) -> String {
    let mut cur = vars;
    for seg in dotted.split('.') {
        cur = match cur.get(seg) {
            Some(v) => v,
            None => return String::new(),
        };
    }
    match cur {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Token estimation (roughly char/4) + trimming when needed.
/// Only the `body` portion is trimmed; head/tail are preserved.
pub fn truncate_to_tokens(head: &str, body: &str, tail: &str, max_tokens: usize) -> (String, bool) {
    let max_chars = max_tokens.saturating_mul(4);
    let fixed = head.len() + tail.len();
    if fixed >= max_chars {
        // head + tail already exceeds the limit — clear body only
        return (format!("{head}{tail}"), true);
    }
    let allowed_body = max_chars - fixed;
    if body.len() <= allowed_body {
        return (format!("{head}{body}{tail}"), false);
    }
    let truncated: String = body.chars().take(allowed_body).collect();
    let warning = "\n\n…(컨텍스트가 토큰 한도를 초과하여 잘렸습니다)…\n".to_string();
    (format!("{head}{truncated}{warning}{tail}"), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use serde_json::json;

    /// RLY-5-118. The change viewer finds an issue's work by its branch name
    /// (`feature/<code>` or `feature/<code>-*`, `gitstatus::scan_repo`), and an IST-4 run that was
    /// never told so edited `main` directly — its changes existed and the viewer showed none. The
    /// shipped instruction names that branch by the issue's own code. (The browser fills the
    /// placeholders — `agentPrompt.renderTemplate` — so this reads the text as shipped.)
    #[test]
    fn the_work_instruction_puts_the_issue_on_its_own_branch() {
        let instruction = &DEFAULT_EXECUTE[DEFAULT_EXECUTE.find("## 작업 지시").expect("instruction")..];
        assert!(instruction.contains("git switch -c feature/{{issue.code}}-<슬러그> <메인 브랜치>"), "{instruction}");
        // IST-114. Branch off the main branch, not whatever is checked out (develop would drag its
        // unreleased work along), and look the main branch up instead of assuming `main`.
        assert!(!instruction.contains("현재 브랜치에서 새로 만들어"), "{instruction}");
        assert!(instruction.contains("refs/remotes/origin/HEAD"), "{instruction}");
        // Before any change is made, not after.
        let branch = instruction.find("feature/{{issue.code}}").unwrap();
        let apply = instruction.find("필요한 변경을 적용한다").expect("the apply step");
        assert!(branch < apply);
        // And it stops rather than carrying someone else's uncommitted work onto the branch.
        assert!(instruction.contains("무관한 커밋되지 않은 변경"));
    }

    #[test]
    fn render_substitutes_simple_var() {
        let out = render("hello {{name}}!", &json!({ "name": "world" }));
        assert_eq!(out, "hello world!");
    }

    #[test]
    fn render_substitutes_dotted_path() {
        let out = render(
            "p={{project.prefix}}",
            &json!({ "project": { "prefix": "ISS" } }),
        );
        assert_eq!(out, "p=ISS");
    }

    #[test]
    fn render_missing_var_becomes_empty() {
        let out = render("a={{missing}}b", &json!({}));
        assert_eq!(out, "a=b");
    }

    #[test]
    fn render_leaves_unbalanced_braces() {
        let out = render("{{open only", &json!({}));
        assert_eq!(out, "{{open only");
    }

    #[test]
    fn truncate_respects_limit() {
        let (out, truncated) = truncate_to_tokens("H:", "x".repeat(100).as_str(), ":T", 10);
        assert!(truncated);
        assert!(out.contains("H:"));
        assert!(out.contains(":T"));
        assert!(out.contains("토큰 한도"));
    }

    #[test]
    fn truncate_passthrough_when_small() {
        let (out, truncated) = truncate_to_tokens("H:", "body", ":T", 100);
        assert!(!truncated);
        assert_eq!(out, "H:body:T");
    }

    #[test]
    fn an_unknown_kind_is_refused_before_any_path_is_built() {
        assert!(default_text("execute").is_ok());
        assert!(default_text("design").is_err());
        assert!(default_text("../../runners").is_err());
    }

    /// Templates are 서버별 (inventory §2(b)): editing one server's does not change another's,
    /// and a server that has not edited it still gets the built-in text.
    #[tokio::test]
    async fn each_server_keeps_its_own_edit() {
        let ctx = InMemoryRuntimeContext::new();
        let (a, b) = ("https://a.test", "https://b.test");

        assert_eq!(
            read(&ctx, a, KIND_EXECUTE).await.expect("read"),
            DEFAULT_EXECUTE
        );

        write(&ctx, a, KIND_EXECUTE, "A의 템플릿")
            .await
            .expect("write");
        assert_eq!(read(&ctx, a, KIND_EXECUTE).await.expect("read"), "A의 템플릿");
        assert_eq!(
            read(&ctx, b, KIND_EXECUTE).await.expect("read"),
            DEFAULT_EXECUTE,
            "B must not see A's edit"
        );
    }
}
