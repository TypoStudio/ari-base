//! The tool loop of the HTTP runners (plan P4 §2.3–2.8) and the history it keeps.
//!
//! [`history`] is the conversation as the model saw it — every [`Message`] as it was sent or
//! received, full arguments and results — sealed in `model_messages`. The `events` table cannot
//! serve: what it holds of a call and a result is trimmed for display.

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

/// A conversation's model history, sealed (plan §2.6).
///
/// One row per [`Message`], numbered from 0 in the order the model saw them, each sealed under its
/// own `(origin, conversation_id, idx)`. Read at the start of a turn, appended as the turn
/// proceeds, trimmed after it, deleted with the conversation (`conversations::remove`).
pub(crate) mod history {
    use rusqlite::OptionalExtension;
    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};

    use crate::runtime::providers::{Message, RawArguments, ToolCall, ToolResult};
    use crate::runtime::toolhost::limits;
    use crate::runtime::{RuntimeContext, RuntimeError};

    const TABLE: &str = "model_messages";
    const COLUMN: &str = "body_blob";

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase")]
    enum Stored {
        User { text: String },
        Assistant { text: String, calls: Vec<StoredCall> },
        ToolResults { results: Vec<StoredResult> },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StoredCall {
        id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        object: Option<Map<String, Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StoredResult {
        call_id: String,
        name: String,
        text: String,
        is_error: bool,
    }

    fn to_stored(m: &Message) -> Stored {
        match m {
            Message::User(text) => Stored::User { text: text.clone() },
            Message::Assistant { text, calls } => Stored::Assistant {
                text: text.clone(),
                calls: calls
                    .iter()
                    .map(|c| {
                        let (object, text) = match &c.arguments {
                            RawArguments::Object(o) => (Some(o.clone()), None),
                            RawArguments::Text(t) => (None, Some(t.clone())),
                        };
                        StoredCall { id: c.id.clone(), name: c.name.clone(), object, text }
                    })
                    .collect(),
            },
            Message::ToolResults(results) => Stored::ToolResults {
                results: results
                    .iter()
                    .map(|r| StoredResult { call_id: r.call_id.clone(), name: r.name.clone(), text: r.text.clone(), is_error: r.is_error })
                    .collect(),
            },
        }
    }

    fn from_stored(s: Stored) -> Message {
        match s {
            Stored::User { text } => Message::User(text),
            Stored::Assistant { text, calls } => Message::Assistant {
                text,
                calls: calls
                    .into_iter()
                    .map(|c| ToolCall {
                        id: c.id,
                        name: c.name,
                        arguments: match c.object {
                            Some(o) => RawArguments::Object(o),
                            None => RawArguments::Text(c.text.unwrap_or_default()),
                        },
                    })
                    .collect(),
            },
            Stored::ToolResults { results } => Message::ToolResults(
                results
                    .into_iter()
                    .map(|r| ToolResult { call_id: r.call_id, name: r.name, text: r.text, is_error: r.is_error })
                    .collect(),
            ),
        }
    }

    fn sql(context: &str, e: rusqlite::Error) -> RuntimeError {
        RuntimeError::Storage(crate::storage::StorageError::Sqlite { context: context.into(), source: e })
    }

    /// Every stored message with its index and sealed size, oldest first. A row that does not open
    /// makes the whole history unreadable: skipping it could part a call from its result.
    fn rows(ctx: &dyn RuntimeContext, origin: &str, conversation_id: &str) -> Result<Vec<(i64, usize, Message)>, RuntimeError> {
        let storage = ctx.storage()?;
        let mut statement = storage
            .conn()
            .prepare("SELECT idx, body_blob FROM model_messages WHERE origin = ?1 AND conversation_id = ?2 ORDER BY idx")
            .map_err(|e| sql("read model history", e))?;
        let sealed: Vec<(i64, Vec<u8>)> = statement
            .query_map(rusqlite::params![origin, conversation_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| sql("read model history", e))?
            .collect::<Result<_, _>>()
            .map_err(|e| sql("read model history", e))?;
        let mut out = Vec::with_capacity(sealed.len());
        for (idx, blob) in sealed {
            let key = idx.to_string();
            let bytes = storage.decrypt_blob(TABLE, COLUMN, &[origin, conversation_id, &key], &blob)?;
            let stored: Stored = serde_json::from_slice(&bytes)
                .map_err(|_| RuntimeError::Storage(crate::storage::StorageError::Crypto))?;
            out.push((idx, bytes.len(), from_stored(stored)));
        }
        Ok(out)
    }

    /// The history a turn starts from. Unreadable is empty, with a log line: the model then starts
    /// the conversation afresh rather than not at all.
    pub(crate) fn load(ctx: &dyn RuntimeContext, origin: &str, conversation_id: &str) -> Vec<Message> {
        match rows(ctx, origin, conversation_id) {
            Ok(rows) => rows.into_iter().map(|(_, _, m)| m).collect(),
            Err(e) => {
                eprintln!("[relay] model history not readable, starting afresh: {e}");
                Vec::new()
            }
        }
    }

    /// Appends `messages` after the last stored one.
    pub(crate) fn append(ctx: &dyn RuntimeContext, origin: &str, conversation_id: &str, messages: &[Message]) -> Result<(), RuntimeError> {
        if messages.is_empty() {
            return Ok(());
        }
        let storage = ctx.storage()?;
        let conn = storage.conn();
        let last: Option<i64> = conn
            .query_row(
                "SELECT MAX(idx) FROM model_messages WHERE origin = ?1 AND conversation_id = ?2",
                rusqlite::params![origin, conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| sql("read model history", e))?
            .flatten();
        let mut idx = last.map_or(0, |n| n + 1);
        for m in messages {
            let bytes = serde_json::to_vec(&to_stored(m)).unwrap_or_default();
            let key = idx.to_string();
            let blob = storage.encrypt_blob(TABLE, COLUMN, &[origin, conversation_id, &key], &bytes)?;
            conn.execute(
                "INSERT INTO model_messages (origin, conversation_id, idx, body_blob) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![origin, conversation_id, idx, blob],
            )
            .map_err(|e| sql("append model history", e))?;
            idx += 1;
        }
        Ok(())
    }

    /// Keeps the history within 400 messages and 2 MiB (plan §2.5) by dropping the oldest whole
    /// turns: what is kept always begins at a user prompt, so a call is never kept without the
    /// results that follow it, nor a result without its call.
    pub(crate) fn trim(ctx: &dyn RuntimeContext, origin: &str, conversation_id: &str) -> Result<(), RuntimeError> {
        let rows = rows(ctx, origin, conversation_id)?;
        let Some(keep_from) = keep_from(&rows.iter().map(|(idx, size, m)| (*idx, *size, m)).collect::<Vec<_>>()) else {
            return Ok(());
        };
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "DELETE FROM model_messages WHERE origin = ?1 AND conversation_id = ?2 AND idx < ?3",
                rusqlite::params![origin, conversation_id, keep_from],
            )
            .map_err(|e| sql("trim model history", e))?;
        Ok(())
    }

    /// The first index to keep, or `None` when everything fits. The newest suffix that begins at a
    /// user prompt and fits both limits; when not even the last turn fits, the last turn alone.
    fn keep_from(rows: &[(i64, usize, &Message)]) -> Option<i64> {
        let total: usize = rows.iter().map(|(_, size, _)| size).sum();
        if rows.len() <= limits::HISTORY_MESSAGES && total <= limits::HISTORY_BYTES {
            return None;
        }
        let mut count = 0usize;
        let mut bytes = 0usize;
        let mut best: Option<i64> = None;
        for (idx, size, m) in rows.iter().rev() {
            count += 1;
            bytes += size;
            let starts_turn = matches!(m, Message::User(_));
            if count > limits::HISTORY_MESSAGES || bytes > limits::HISTORY_BYTES {
                if best.is_none() && starts_turn {
                    best = Some(*idx);
                }
                break;
            }
            if starts_turn {
                best = Some(*idx);
            }
        }
        // `best` is the oldest turn start inside the limits; when the newest turn alone is over
        // them, the loop above stops at its own start.
        best.or_else(|| rows.iter().rev().find(|(_, _, m)| matches!(m, Message::User(_))).map(|(idx, _, _)| *idx))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        use serde_json::json;

        const ORIGIN: &str = "app://bundled";
        const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

        fn ctx() -> InMemoryRuntimeContext {
            let ctx = InMemoryRuntimeContext::new();
            ctx.register_deployment(ORIGIN);
            crate::runtime::turns::create(
                &ctx,
                &crate::runtime::turns::ConversationRow {
                    deployment_id: ORIGIN.into(),
                    conversation_id: CONV.into(),
                    run_path: "oneshot".into(),
                    revision: 1,
                    generation: 1,
                },
            )
            .expect("row");
            ctx
        }

        fn step(n: usize) -> Vec<Message> {
            vec![
                Message::User(format!("q{n}")),
                Message::Assistant {
                    text: String::new(),
                    calls: vec![ToolCall {
                        id: format!("c{n}"),
                        name: "add_note".into(),
                        arguments: RawArguments::Object(json!({ "title": n }).as_object().unwrap().clone()),
                    }],
                },
                Message::ToolResults(vec![ToolResult { call_id: format!("c{n}"), name: "add_note".into(), text: "ok".into(), is_error: false }]),
                Message::Assistant { text: format!("a{n}"), calls: vec![] },
            ]
        }

        /// What was sent comes back as it was, across a fresh read of the store — a restart.
        #[test]
        fn history_survives_a_restart() {
            let ctx = ctx();
            let mut sent = step(1);
            sent.push(Message::Assistant {
                text: String::new(),
                calls: vec![ToolCall { id: "c9".into(), name: "x".into(), arguments: RawArguments::Text("{bad".into()) }],
            });
            append(&ctx, ORIGIN, CONV, &sent[..2]).unwrap();
            append(&ctx, ORIGIN, CONV, &sent[2..]).unwrap();
            assert_eq!(load(&ctx, ORIGIN, CONV), sent);
            assert!(load(&ctx, ORIGIN, "conv_other").is_empty());
            // Sealed: no row holds its text in the clear.
            let storage = ctx.storage().unwrap();
            let plain: i64 = storage
                .conn()
                .query_row("SELECT COUNT(*) FROM model_messages WHERE instr(body_blob, CAST('add_note' AS BLOB)) > 0", [], |r| r.get(0))
                .unwrap();
            assert_eq!(plain, 0);
        }

        /// A row sealed for another index does not open: rows cannot be moved around.
        #[test]
        fn a_row_moved_to_another_index_does_not_open() {
            let ctx = ctx();
            append(&ctx, ORIGIN, CONV, &step(1)).unwrap();
            {
                let storage = ctx.storage().unwrap();
                storage.conn().execute("UPDATE model_messages SET idx = idx + 10 WHERE idx = 0", []).unwrap();
            }
            assert!(rows(&ctx, ORIGIN, CONV).is_err());
            assert!(load(&ctx, ORIGIN, CONV).is_empty(), "unreadable is a fresh start, never a partial one");
        }

        /// Trimming drops whole turns from the front: what is left starts at a prompt, and every
        /// call it keeps still has its result after it.
        #[test]
        fn trimming_never_separates_a_call_from_its_result() {
            let ctx = ctx();
            for n in 0..(limits::HISTORY_MESSAGES / 4 + 3) {
                append(&ctx, ORIGIN, CONV, &step(n)).unwrap();
            }
            trim(&ctx, ORIGIN, CONV).unwrap();
            let kept = load(&ctx, ORIGIN, CONV);
            assert!(kept.len() <= limits::HISTORY_MESSAGES, "{}", kept.len());
            assert!(matches!(kept.first(), Some(Message::User(_))));
            assert_eq!(kept.len() % 4, 0, "whole turns only");
            for pair in kept.windows(2) {
                if let Message::Assistant { calls, .. } = &pair[0] {
                    if !calls.is_empty() {
                        assert!(matches!(&pair[1], Message::ToolResults(r) if r.len() == calls.len()));
                    }
                }
            }
            assert_eq!(kept.last(), step(limits::HISTORY_MESSAGES / 4 + 2).last());
            // Appending after a trim continues the numbering.
            append(&ctx, ORIGIN, CONV, &[Message::User("next".into())]).unwrap();
            assert_eq!(load(&ctx, ORIGIN, CONV).last(), Some(&Message::User("next".into())));
        }

        #[test]
        fn a_turn_too_big_for_the_limit_is_kept_alone() {
            let big = "x".repeat(limits::HISTORY_BYTES / 2 + 1);
            let ctx = ctx();
            append(&ctx, ORIGIN, CONV, &[Message::User("old".into()), Message::Assistant { text: "a".into(), calls: vec![] }]).unwrap();
            append(&ctx, ORIGIN, CONV, &[Message::User(big.clone()), Message::Assistant { text: big.clone(), calls: vec![] }]).unwrap();
            trim(&ctx, ORIGIN, CONV).unwrap();
            assert_eq!(load(&ctx, ORIGIN, CONV), vec![Message::User(big.clone()), Message::Assistant { text: big, calls: vec![] }]);
        }
    }
}
