//! The usage ledger (plan P4 §5.6): one row per turn or ask, numbers and ids only, so the table is
//! not sealed. Kept 400 days. [`record`] is its one writer; lane L calls it at the end of a turn,
//! lane K after an ask, and lane A adds the read side (sums per account, model and day) and the
//! pruning.

use super::{RuntimeContext, RuntimeError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageKind {
    Turn,
    Ask,
}

impl UsageKind {
    fn as_str(self) -> &'static str {
        match self {
            UsageKind::Turn => "turn",
            UsageKind::Ask => "ask",
        }
    }
}

/// One row. `conversation_id` and `turn_id` are `None` for an ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageRow<'a> {
    pub origin: &'a str,
    pub conversation_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub runner_id: &'a str,
    pub model: &'a str,
    pub kind: UsageKind,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// The runner's own figure, in millionths of a US dollar. `None` when it reported none — a
    /// price the user entered is applied when the ledger is read, not stored here.
    pub cost_reported_micros: Option<u64>,
    pub at_ms: u64,
}

/// Writes one row.
pub fn record(ctx: &dyn RuntimeContext, row: &UsageRow<'_>) -> Result<(), RuntimeError> {
    let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "INSERT INTO usage (origin, conversation_id, turn_id, runner_id, model, kind, input, output,
                                cache_read, cache_write, cost_reported_micros, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![
                row.origin,
                row.conversation_id,
                row.turn_id,
                row.runner_id,
                row.model,
                row.kind.as_str(),
                clamp(row.input),
                clamp(row.output),
                clamp(row.cache_read),
                clamp(row.cache_write),
                row.cost_reported_micros.map(clamp),
                clamp(row.at_ms),
            ],
        )
        .map_err(|e| RuntimeError::Storage(crate::storage::StorageError::Sqlite { context: "record usage".into(), source: e }))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    #[test]
    fn a_turn_and_an_ask_are_one_row_each() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        let turn = UsageRow {
            origin: "app://bundled",
            conversation_id: Some("conv_a"),
            turn_id: Some("turn_a"),
            runner_id: "rnr_a",
            model: "m",
            kind: UsageKind::Turn,
            input: 10,
            output: 2,
            cache_read: 0,
            cache_write: 0,
            cost_reported_micros: Some(1_500),
            at_ms: 1,
        };
        record(&ctx, &turn).expect("turn");
        record(&ctx, &UsageRow { conversation_id: None, turn_id: None, kind: UsageKind::Ask, cost_reported_micros: None, ..turn.clone() })
            .expect("ask");
        let storage = ctx.storage().expect("storage");
        let rows: Vec<(String, Option<String>, i64, Option<i64>)> = storage
            .conn()
            .prepare("SELECT kind, conversation_id, input, cost_reported_micros FROM usage ORDER BY kind DESC")
            .expect("prepare")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(
            rows,
            [("turn".into(), Some("conv_a".into()), 10, Some(1_500)), ("ask".into(), None, 10, None)]
        );
    }
}
