//! The tool loop of the HTTP runners (plan P4 §2.3–2.8).

use super::runners::HttpRunner;
use super::toolhost::limits;

/// The most output tokens one reply may have: the account's figure, else 8192 (plan §2.5).
pub(crate) fn max_output_tokens(runner: &HttpRunner) -> u32 {
    runner
        .account
        .as_ref()
        .and_then(|a| a.max_output_tokens)
        .filter(|n| *n > 0)
        .unwrap_or(limits::DEFAULT_MAX_OUTPUT_TOKENS)
}
