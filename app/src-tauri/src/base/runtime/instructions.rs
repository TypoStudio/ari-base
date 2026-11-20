//! A conversation's instructions, as one text (plan P4 §4.4): the workspace's `extraPrompt`, then
//! the conversation's own `instructions` (`conversation.start`, sealed in `context_blob`).
//!
//! Each path applies them its own way, and only where the text reaches the model without passing
//! through an argument list another local user can read (S-36):
//!
//! | Path | How |
//! |---|---|
//! | claude, resident | `--append-system-prompt-file <session dir>/instructions.md` (0600), every launch |
//! | codex, resident | `developerInstructions` in `thread/start` and `thread/resume` |
//! | gemini, resident (ACP) | [`frame`] before the first prompt of a new session; a loaded one holds it |
//! | HTTP runners | the system text (`providers::system_text`), every request |
//! | one-shot CLI, prompt by stdin or file | [`frame`] before the first prompt, and in every replay |
//! | one-shot CLI, prompt only as an argument | refused at `conversation.start`: `instructions_unsupported` |
//!
//! The text reaches no argv, no log line and no plain column.

use super::conversations::StartMeta;
use super::{RuntimeContext, RuntimeError};

/// The two parts, in the order they are applied: the workspace's `extraPrompt`, the conversation's
/// `instructions`. Either may be absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    pub extra_prompt: Option<String>,
    pub instructions: Option<String>,
}

impl Parts {
    /// One text, or `None` when there is nothing to apply.
    pub fn text(&self) -> Option<String> {
        let parts: Vec<&str> = [self.extra_prompt.as_deref(), self.instructions.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// The parts for a conversation as its start record holds them.
pub fn parts_of(ctx: &dyn RuntimeContext, deployment_id: &str, start: &StartMeta) -> Parts {
    let extra_prompt = start
        .workspace()
        .and_then(|workspace| super::workspaces::resolve(ctx, deployment_id, &workspace).ok())
        .and_then(|w| w.extra_prompt)
        .filter(|s| !s.trim().is_empty());
    Parts {
        extra_prompt,
        instructions: start.instructions.as_ref().map(|i| i.as_str().to_string()).filter(|s| !s.trim().is_empty()),
    }
}

/// The parts for a stored conversation, for a path about to apply them: what cannot be read is an
/// error, never "no instructions" — the caller refuses rather than carry on without them. A work
/// folder that no longer exists has no `extraPrompt`; one that cannot be read is an error.
pub fn parts_for(ctx: &dyn RuntimeContext, deployment_id: &str, conversation_id: &str) -> Result<Parts, RuntimeError> {
    let start = super::conversations::load_start_strict(ctx, deployment_id, conversation_id)?;
    let extra_prompt = match start.workspace() {
        Some(workspace) => match super::workspaces::resolve(ctx, deployment_id, &workspace) {
            Ok(w) => w.extra_prompt.filter(|s| !s.trim().is_empty()),
            Err(super::workspaces::WorkspaceError::Storage(e)) => return Err(e),
            Err(_) => None,
        },
        None => None,
    };
    Ok(Parts {
        extra_prompt,
        instructions: start.instructions.as_ref().map(|i| i.as_str().to_string()).filter(|s| !s.trim().is_empty()),
    })
}

/// The text to apply to this conversation, or `None` when there is nothing to apply.
pub fn text_for(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, RuntimeError> {
    Ok(parts_for(ctx, deployment_id, conversation_id)?.text())
}

const FRAME_OPEN: &str = "The application that started this conversation gives these instructions for it:";
const FRAME_CLOSE: &str = "End of the instructions. The user's message follows.";

/// The app's frame around `instructions`, ahead of `prompt`. A page chooses the text, not the
/// frame; the user's prompt follows it unchanged.
pub fn frame(instructions: &str, prompt: &str) -> String {
    format!("{FRAME_OPEN}\n\n{instructions}\n\n{FRAME_CLOSE}\n\n{prompt}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_are_the_workspace_then_the_conversation_and_blank_is_nothing() {
        let parts = Parts { extra_prompt: Some("Use Korean.".into()), instructions: Some("Be brief.".into()) };
        assert_eq!(parts.text().as_deref(), Some("Use Korean.\n\nBe brief."));
        assert_eq!(Parts { extra_prompt: Some("  ".into()), instructions: None }.text(), None);
        let framed = frame("Be brief.", "질문");
        assert!(framed.starts_with(FRAME_OPEN));
        assert!(framed.ends_with("\n\n질문"));
    }
}
