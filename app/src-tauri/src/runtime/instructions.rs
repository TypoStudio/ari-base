//! A conversation's instructions, as one text (plan P4 §4.4): the workspace's `extraPrompt`, then
//! the conversation's own `instructions` (`conversation.start`, sealed in `context_blob`).
//!
//! **A seam (P4 lane S).** Lane L fills [`text_for`] and applies its answer on every path — claude
//! by `--append-system-prompt-file`, codex by `developerInstructions`, ACP and the one-shot CLIs as
//! a fixed frame before the first prompt, HTTP runners as system text — and refuses
//! `instructions_unsupported` where the only way in would be an argument. Until then nothing is
//! applied, and the capability row's `direct` is ahead of the code.
//!
//! The text reaches no argv, no log line and no plain column.

use super::{RuntimeContext, RuntimeError};

/// The text to apply to this conversation, or `None` when there is nothing to apply.
pub fn text_for(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, RuntimeError> {
    let _ = (ctx, deployment_id, conversation_id);
    Ok(None)
}
