//! The usage ledger (plan P4 §5.6): one row per turn or ask, numbers and ids only, so the table is
//! not sealed. Kept 400 days ([`prune`] when the store opens). [`record`] is its one writer —
//! lane L calls it at the end of a turn, lane K after an ask — and [`sums`] the settings window's
//! read side (`accounts_usage`): sums per account, model and day.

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

/// How long a row is kept (plan P4 §5.6).
pub const KEEP_MS: u64 = 400 * DAY_MS;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Deletes the rows older than [`KEEP_MS`]; run when the store opens. Answers how many went.
pub fn prune(storage: &crate::storage::Storage, now_ms: u64) -> Result<usize, crate::storage::StorageError> {
    let cutoff = i64::try_from(now_ms.saturating_sub(KEEP_MS)).unwrap_or(i64::MAX);
    storage
        .conn()
        .execute("DELETE FROM usage WHERE at_ms < ?1", rusqlite::params![cutoff])
        .map_err(|e| crate::storage::StorageError::Sqlite { context: "prune usage".into(), source: e })
}

/// `accounts_usage`'s range: `[from, to)` in milliseconds since the epoch.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageRange {
    pub from: u64,
    pub to: u64,
}

/// One account, model and day (UTC) of the ledger, as the settings window shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSum {
    pub account_id: String,
    pub model: String,
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    /// Turns and asks recorded.
    pub records: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// US dollars, only when every record of the group has a known cost: the runner's own figure,
    /// else the user's price for that account and model (no built-in prices, plan §5.6 Q4). A
    /// record with cached tokens and no reported figure has no known cost — the price shape has
    /// no cache rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// Sums per account, model and day over `range` (plan §5.6). A subscription account is not
/// counted: it carries a limit flag instead. A runner removed since is still listed, unpriced.
/// An `Err` is a sentence the window may show.
pub async fn sums(ctx: &dyn RuntimeContext, range: UsageRange) -> Result<Vec<UsageSum>, String> {
    use super::accounts::model::BillingKind;
    use super::accounts::usage::{cost_micros, Tokens};
    if range.from > range.to || range.to - range.from > KEEP_MS + DAY_MS {
        return Err("기간이 올바르지 않습니다.".to_string());
    }
    let unreadable = |e: RuntimeError| {
        eprintln!("[relay] 사용량을 읽지 못했습니다: {e}");
        "사용량을 읽지 못했습니다.".to_string()
    };
    let runners = super::runners::load(ctx).await.map_err(|e| {
        eprintln!("[relay] 사용량에 쓸 에이전트 목록을 읽지 못했습니다: {e}");
        "사용량을 읽지 못했습니다.".to_string()
    })?;
    struct Row {
        runner_id: String,
        model: String,
        tokens: Tokens,
        reported: Option<u64>,
        at_ms: u64,
    }
    let rows: Vec<Row> = {
        let storage = ctx.storage().map_err(unreadable)?;
        let mut statement = storage
            .conn()
            .prepare(
                "SELECT runner_id, model, input, output, cache_read, cache_write, cost_reported_micros, at_ms
                 FROM usage WHERE at_ms >= ?1 AND at_ms < ?2 ORDER BY at_ms",
            )
            .map_err(|e| unreadable(sqlite("read usage", e)))?;
        let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let unsigned = |n: i64| u64::try_from(n).unwrap_or(0);
        let collected = statement
            .query_map(rusqlite::params![clamp(range.from), clamp(range.to)], |r| {
                Ok(Row {
                    runner_id: r.get(0)?,
                    model: r.get(1)?,
                    tokens: Tokens {
                        input: unsigned(r.get(2)?),
                        output: unsigned(r.get(3)?),
                        cache_read: unsigned(r.get(4)?),
                        cache_write: unsigned(r.get(5)?),
                    },
                    reported: r.get::<_, Option<i64>>(6)?.map(unsigned),
                    at_ms: unsigned(r.get(7)?),
                })
            })
            .map_err(|e| unreadable(sqlite("read usage", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| unreadable(sqlite("read usage", e)));
        collected?
    };

    let mut groups: std::collections::BTreeMap<(String, String, String), (UsageSum, Option<u64>)> =
        Default::default();
    for row in rows {
        let runner = runners.iter().find(|r| r.id() == row.runner_id);
        if runner.and_then(super::runners::billing) == Some(BillingKind::Subscription) {
            continue;
        }
        let price = runner.and_then(|r| r.account()).and_then(|a| a.prices.get(&row.model)).copied();
        let cost = cost_micros(row.tokens, row.reported, price).unwrap_or(None);
        let day = day_of(row.at_ms);
        let (sum, known) = groups
            .entry((row.runner_id.clone(), row.model.clone(), day.clone()))
            .or_insert_with(|| {
                (
                    UsageSum {
                        account_id: row.runner_id.clone(),
                        model: row.model.clone(),
                        day,
                        records: 0,
                        input: 0,
                        output: 0,
                        cache_read: 0,
                        cache_write: 0,
                        cost_usd: None,
                    },
                    Some(0),
                )
            });
        sum.records += 1;
        sum.input = sum.input.saturating_add(row.tokens.input);
        sum.output = sum.output.saturating_add(row.tokens.output);
        sum.cache_read = sum.cache_read.saturating_add(row.tokens.cache_read);
        sum.cache_write = sum.cache_write.saturating_add(row.tokens.cache_write);
        *known = match (*known, cost) {
            (Some(total), Some(cost)) => total.checked_add(cost),
            _ => None,
        };
    }
    Ok(groups
        .into_values()
        .map(|(mut sum, known)| {
            sum.cost_usd = known.map(|micros| micros as f64 / 1_000_000.0);
            sum
        })
        .collect())
}

fn sqlite(context: &str, source: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite { context: context.into(), source })
}

/// The UTC date of a millisecond timestamp, `YYYY-MM-DD` (civil-from-days, proleptic Gregorian).
fn day_of(at_ms: u64) -> String {
    let days = (at_ms / DAY_MS) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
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

    fn row<'a>(runner_id: &'a str, model: &'a str, input: u64, output: u64, at_ms: u64) -> UsageRow<'a> {
        UsageRow {
            origin: "app://bundled",
            conversation_id: Some("conv_a"),
            turn_id: Some("turn_a"),
            runner_id,
            model,
            kind: UsageKind::Turn,
            input,
            output,
            cache_read: 0,
            cache_write: 0,
            cost_reported_micros: None,
            at_ms,
        }
    }

    fn http(id: &str, key: Option<&str>, prices: &[(&str, f64, f64)]) -> crate::runtime::runners::Runner {
        use crate::runtime::accounts::model::{AccountOptions, Price};
        crate::runtime::runners::Runner::Http(crate::runtime::runners::HttpRunner {
            id: id.into(),
            r#type: "openai-compat".into(),
            name: id.into(),
            base_url: "https://models.example".into(),
            api_key: key.map(Into::into),
            models: vec![],
            account: (!prices.is_empty()).then(|| AccountOptions {
                prices: prices
                    .iter()
                    .map(|(m, i, o)| (m.to_string(), Price { in_per_m_tok: *i, out_per_m_tok: *o }))
                    .collect(),
                ..Default::default()
            }),
            socket: None,
            served_model: None,
            served_body: None,
        })
    }

    const DAY: u64 = 24 * 60 * 60 * 1000;
    /// 2026-11-18T00:00:00Z.
    const T0: u64 = 1_794_960_000_000;

    /// Plan P4 §8.2 (Usage): two accounts alternating are two sums, each under its own runner, with
    /// the user's price applied and the runner's own figure winning over it.
    #[tokio::test]
    async fn a_turn_is_one_row_under_its_runner() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        crate::runtime::runners::save(
            &ctx,
            &[http("acct-a", Some("ka"), &[("m", 3.0, 15.0)]), http("acct-b", Some("kb"), &[])],
        )
        .await
        .unwrap();
        for i in 0..4u64 {
            let id = if i % 2 == 0 { "acct-a" } else { "acct-b" };
            record(&ctx, &row(id, "m", 1_000_000, 100_000, T0 + i)).unwrap();
        }
        record(&ctx, &UsageRow { cost_reported_micros: Some(7), ..row("acct-b", "m", 5, 5, T0 + 9) }).unwrap();

        let sums = sums(&ctx, UsageRange { from: T0, to: T0 + DAY }).await.unwrap();
        assert_eq!(sums.len(), 2, "{sums:?}");
        let a = sums.iter().find(|s| s.account_id == "acct-a").unwrap();
        let b = sums.iter().find(|s| s.account_id == "acct-b").unwrap();
        assert_eq!((a.records, a.input, a.output, a.day.as_str()), (2, 2_000_000, 200_000, "2026-11-18"));
        // 2 × (1M × $3/M + 0.1M × $15/M) = $9.
        assert_eq!(a.cost_usd, Some(9.0));
        assert_eq!((b.records, b.input), (3, 2_000_005));
        assert_eq!(b.cost_usd, None, "two of b's rows have no price and no reported figure");
    }

    #[tokio::test]
    async fn the_ledger_groups_by_day_skips_subscriptions_and_does_not_invent_cache_prices() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        let subscription = crate::runtime::runners::Runner::Cli(crate::runtime::runners::CliRunner {
            id: "acct-sub".into(),
            r#type: "claude".into(),
            name: "s".into(),
            binary: "/bin/true".into(),
            ..Default::default()
        });
        crate::runtime::runners::save(&ctx, &[subscription, http("acct-a", Some("k"), &[("m", 1.0, 1.0)])])
            .await
            .unwrap();
        record(&ctx, &row("acct-sub", "opus", 10, 10, T0)).unwrap();
        record(&ctx, &row("acct-a", "m", 10, 10, T0)).unwrap();
        record(&ctx, &row("acct-a", "m", 10, 10, T0 + DAY)).unwrap();
        record(&ctx, &UsageRow { cache_read: 5, ..row("acct-a", "m", 10, 10, T0 + 2 * DAY) }).unwrap();
        // A runner removed since is still listed, unpriced.
        record(&ctx, &row("gone", "m", 1, 1, T0)).unwrap();

        let sums = sums(&ctx, UsageRange { from: T0, to: T0 + 3 * DAY }).await.unwrap();
        assert!(sums.iter().all(|s| s.account_id != "acct-sub"), "subscriptions are not counted");
        let days: Vec<_> = sums.iter().filter(|s| s.account_id == "acct-a").map(|s| (s.day.as_str(), s.cost_usd)).collect();
        assert_eq!(days, [("2026-11-18", Some(0.00002)), ("2026-11-19", Some(0.00002)), ("2026-11-20", None)]);
        assert!(sums.iter().any(|s| s.account_id == "gone" && s.cost_usd.is_none()));
        // The range is half-open and bounded.
        assert_eq!(super::sums(&ctx, UsageRange { from: T0 + DAY, to: T0 + DAY }).await.unwrap(), vec![]);
        assert!(super::sums(&ctx, UsageRange { from: T0 + 1, to: T0 }).await.is_err());
        assert!(super::sums(&ctx, UsageRange { from: 0, to: T0 }).await.is_err());
    }

    #[test]
    fn rows_older_than_400_days_are_pruned() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        record(&ctx, &row("r", "m", 1, 1, T0 - KEEP_MS - 1)).unwrap();
        record(&ctx, &row("r", "m", 1, 1, T0 - KEEP_MS)).unwrap();
        record(&ctx, &row("r", "m", 1, 1, T0)).unwrap();
        let storage = ctx.storage().unwrap();
        assert_eq!(prune(&storage, T0).unwrap(), 1);
        let left: i64 = storage.conn().query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 2);
    }

    #[test]
    fn days_are_utc_calendar_dates() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(T0), "2026-11-18");
        assert_eq!(day_of(T0 - 1), "2026-11-17");
        assert_eq!(day_of(951_782_400_000), "2000-02-29");
    }
}
