//! The three conversation reads (RLY-2-7).
//!
//! | route | body |
//! |---|---|
//! | `GET /v1/conversations` | `{ conversations: [ … ] }` — this server's, masked to §4.2's field names |
//! | `GET /v1/conversations/:id` | `{ snapshot: <conversation.snapshot>, cursor }` — §4.3's pair, read together |
//! | `GET /v1/conversations/:id/events?after=<seq>[&feature=<label>]` | `{ events: [ <inner event> … ], cursor, generation }` |
//! | `GET /v1/conversations/:id/history?generation=<g>&seq=<s>` | `{ turns: [ … ], before }` — older turns (IST-26) |
//!
//! ## The snapshot and the cursor come out of one read
//!
//! Design §8: "스냅샷과 커서를 함께 읽어 초기 로딩과 구독 사이의 유실을 방지한다." `EventLog::snapshot`
//! takes both under one storage guard, so an event recorded while the snapshot is being built is
//! either inside it or after the cursor — never both, never neither. This route therefore hands
//! back exactly what that call returned and invents no second number.
//!
//! ## The long poll
//!
//! `?after=` answers immediately when there is anything after the cursor, and otherwise holds the
//! request for up to [`LONG_POLL`] waiting for one. The wait is an ordinary `EventSink`
//! subscription for that conversation — the same fan-out `EventLog::record` publishes on — taken
//! **before** the first read, because a subscription taken afterwards would miss an event recorded
//! in between and then wait the full timeout for one that had already happened.
//!
//! `&wait=<seconds>` (RLY-5-125) shortens the hold, down to `0` for "answer now". A browser reaches
//! this app over plain-HTTP loopback, where it opens at most six connections to one host; one held
//! poll per conversation used every one of them, and a command or a list request then waited in the
//! browser for a poll to come back. So the browser holds only the conversations that can be
//! producing events and asks about the rest without waiting. Absent or unreadable means the full
//! [`LONG_POLL`], which is what every browser before this sent; larger values are capped at it.
//!
//! A timeout answers `{ events: [] }` with the cursor unchanged, rather than 204 or a hanging
//! connection: the browser's loop is "read, apply, ask again from the cursor I now hold", and an
//! empty list is the answer that keeps that loop honest without a special case.
//!
//! ## An app feature's events go only to a reader that asked for them
//!
//! README §4.5. A page built before a feature existed refuses an event type it cannot name, and
//! one refusal stops its whole feed. So the page carries the base's events only, unless the
//! request names the app feature's label (`&feature=<label>`, the core's own label; any other value
//! is no opt-in). The cursor still moves past every event read, a feature's included, so a reader
//! that did not ask is not handed the same omitted events again.

use std::time::Duration;

use super::super::guard::Allowed;
use super::super::local::{sealed_response, LocalTransport};
use super::{context, not_found, visible, Handled};
use crate::runtime::conversations as store;
use crate::runtime::events::EventFilter;
use crate::runtime::outbox::{is_base_kind, StoredEvent, CURSOR_START};
use crate::runtime::protocol::HistoryCursor;

/// How long an empty `?after=` waits before answering with nothing.
///
/// 25 seconds: under the 30 s that proxies and browsers commonly cut an idle response at, and long
/// enough that an idle conversation costs one request every half minute rather than one a second.
pub const LONG_POLL: Duration = Duration::from_secs(25);

/// How many events one `?after=` page carries. A cap rather than a window: the browser asks again
/// from the cursor it got back, so a long backlog is paged rather than truncated.
pub const MAX_EVENTS_PER_PAGE: usize = 500;

/// `GET /v1/conversations`
pub async fn list(transport: &LocalTransport, allowed: &Allowed) -> Handled {
    let (session, core) = context(transport, allowed)?;

    let mut records = store::list(core.ctx().as_ref(), &session.deployment_id)
        .map_err(|e| store_error(allowed, e))?;
    // Only the conversations of the account this session's key acts as — the rule
    // `ScopeCheck::visible_to` applies per conversation, read off the start records already loaded.
    let principal = core.scope().principal(&session.deployment_id, &session.browser_key_id);
    records.retain(|r| {
        principal
            .as_deref()
            .is_some_and(|p| store::seen_by(r.start.principal.as_deref(), p))
    });
    // The live half. A conversation whose child is running says so from the session store; one
    // whose child is gone keeps what the transcript implies.
    for record in &mut records {
        if let Some(state) = core
            .backend()
            .conversation_state(&session.deployment_id, &record.conversation_id)
            .await
        {
            record.state = Some(state);
        }
    }

    let body = serde_json::json!({
        "conversations": records.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
    });
    sealed_response(
        transport,
        session,
        super::super::envelope::CONTROL_CONVERSATION_ID,
        &allowed.origin,
        &body,
    )
}

/// `GET /v1/conversations/:id`
///
/// With the live state, as `list` has it (RLY-5-119). The transcript alone says how the last turn
/// ended, and a session whose child has exited still ended its last turn `idle` — so the dialog
/// opened on `대기`, drew 세션 종료 for a process that no longer existed, and the button did nothing.
pub async fn snapshot(
    transport: &LocalTransport,
    allowed: &Allowed,
    conversation_id: &str,
) -> Handled {
    let (session, core) = context(transport, allowed)?;
    if !visible(core, session, conversation_id) {
        return Err(not_found(allowed));
    }
    let (mut event, cursor) = store::snapshot(core.ctx(), &session.deployment_id, conversation_id)
        .map_err(|e| store_error(allowed, e))?
        .ok_or_else(|| not_found(allowed))?;
    if let Some(live) = core
        .backend()
        .conversation_state(&session.deployment_id, conversation_id)
        .await
    {
        if let crate::runtime::protocol::InnerEvent::ConversationSnapshot(snapshot) = &mut event {
            snapshot.state = live;
        }
    }

    let body = serde_json::json!({
        "snapshot": event,
        // §4.3 — the number `?after=` continues from. `-1` is "nothing recorded yet", which is a
        // different statement from `0` ("the first event, already seen").
        "cursor": cursor,
    });
    sealed_response(
        transport,
        session,
        conversation_id,
        &allowed.origin,
        &body,
    )
}

/// `GET /v1/conversations/:id/events?after=<seq>`
pub async fn events(
    transport: &LocalTransport,
    allowed: &Allowed,
    conversation_id: &str,
    query: Option<&str>,
) -> Handled {
    let (session, core) = context(transport, allowed)?;
    let deployment_id = session.deployment_id.clone();
    // Ownership first, so a conversation of another server, or of another account on this one, is
    // 404 before anything is read and before a subscription is taken out on it.
    if !visible(core, session, conversation_id) {
        return Err(not_found(allowed));
    }
    let row = crate::runtime::turns::read(core.ctx().as_ref(), &deployment_id, conversation_id)
        .map_err(|e| store_error(allowed, e))?
        .ok_or_else(|| not_found(allowed))?;

    let after = parse_after(query);
    let hold = parse_wait(query, transport.long_poll);
    let feature = opted_in_feature(query, core.feature_label());

    // Subscribed before the first read — see the module documentation on the lost wake-up.
    let mut updates = core.ctx().events().subscribe(EventFilter::Conversation {
        deployment_id: deployment_id.clone(),
        conversation_id: conversation_id.to_string(),
    });

    let read = |after: i64| {
        core.events()
            .events_after(&deployment_id, conversation_id, row.generation, after)
    };

    let mut found = read(after).map_err(|_| store_unavailable(allowed))?;
    if found.is_empty() {
        // Nothing yet. Wait for the sink to say something happened, then read the store rather
        // than forwarding what the sink handed over: the store is where the `seq` ordering is, and
        // two events arriving at once must not be answered out of order.
        if !hold.is_zero()
            && tokio::time::timeout(hold, updates.recv())
            .await
            .is_ok()
        {
            found = read(after).map_err(|_| store_unavailable(allowed))?;
        }
    }
    found.truncate(MAX_EVENTS_PER_PAGE);

    let (events, cursor) = page_of(&found, after, feature);
    let body = serde_json::json!({
        "events": events,
        "cursor": cursor,
        // §4.3 — "커서는 `(generation, seq)` 쌍으로 비교해야 하며 `seq` 만 비교하면 세대 교체 때
        // 과거 이벤트를 미래로 착각한다". The browser compares this with the generation its cursor
        // came from and re-reads the snapshot when it moved.
        "generation": row.generation,
    });
    sealed_response(
        transport,
        session,
        conversation_id,
        &allowed.origin,
        &body,
    )
}

/// One `?after=` page: the base's events, and the feature's when the reader named its label; the
/// cursor is the last event read, shown or not (see the module documentation).
fn page_of(found: &[StoredEvent], after: i64, feature: Option<&str>) -> (Vec<serde_json::Value>, i64) {
    let shown = |kind: &str| {
        is_base_kind(kind)
            || feature.is_some_and(|label| kind.strip_prefix(label).is_some_and(|rest| rest.starts_with('.')))
    };
    let events = found.iter().filter(|e| shown(&e.kind)).map(|e| e.payload.clone()).collect();
    let cursor = found.last().map(|e| e.seq as i64).unwrap_or(after);
    (events, cursor)
}

/// `&feature=<label>`, when it names the core's own feature label (README §4.5). Any other value,
/// or a core without a feature, is no opt-in: the reader gets the base's events.
fn opted_in_feature<'a>(query: Option<&str>, label: Option<&'a str>) -> Option<&'a str> {
    let label = label?;
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(key, value)| key == "feature" && value == label)
        .then_some(label)
}

/// `GET /v1/conversations/:id/history?generation=<g>&seq=<s>` (IST-26)
///
/// The turns recorded before `(generation, seq)` — the snapshot's `historyBefore`, then each
/// answer's `before` — as `{ turns, before }`, with `before: null` once the start is reached. The
/// pair is §4.3's cursor; `seq` alone would mix generations. Without the pair it reads the newest
/// page, which is the window the snapshot's `turns` were built from.
pub fn history(
    transport: &LocalTransport,
    allowed: &Allowed,
    conversation_id: &str,
    query: Option<&str>,
) -> Handled {
    let (session, core) = context(transport, allowed)?;
    if !visible(core, session, conversation_id) {
        return Err(not_found(allowed));
    }
    let (turns, before) = store::history(
        core.ctx(),
        &session.deployment_id,
        conversation_id,
        parse_history_cursor(query),
    )
    .map_err(|e| store_error(allowed, e))?
    .ok_or_else(|| not_found(allowed))?;

    let body = serde_json::json!({ "turns": turns, "before": before });
    sealed_response(
        transport,
        session,
        conversation_id,
        &allowed.origin,
        &body,
    )
}

/// `?generation=<g>&seq=<s>`, both or neither.
fn parse_history_cursor(query: Option<&str>) -> Option<HistoryCursor> {
    let value = |name: &str| {
        query?
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.parse::<u64>().ok())
    };
    Some(HistoryCursor {
        generation: u32::try_from(value("generation")?).ok()?,
        seq: value("seq")?,
    })
}

/// `?after=<seq>`, with [`CURSOR_START`] for "from the beginning".
///
/// The README writes the parameter as a `u64`, and a browser that holds a real cursor sends one.
/// `-1` and an absent parameter both mean "nothing seen yet", which is what a snapshot of a
/// conversation with no events hands back, so both are accepted rather than making the first poll
/// a special case.
fn parse_after(query: Option<&str>) -> i64 {
    let Some(query) = query else {
        return CURSOR_START;
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "after")
        .and_then(|(_, value)| value.parse::<i64>().ok())
        .unwrap_or(CURSOR_START)
        .max(CURSOR_START)
}

/// `&wait=<seconds>` as a hold no longer than `ceiling` (RLY-5-125). Absent or unreadable is the
/// ceiling itself — the behaviour every earlier browser relied on.
fn parse_wait(query: Option<&str>, ceiling: Duration) -> Duration {
    query
        .and_then(|query| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| *key == "wait")
                .and_then(|(_, value)| value.parse::<u64>().ok())
        })
        .map(|seconds| Duration::from_secs(seconds).min(ceiling))
        .unwrap_or(ceiling)
}

fn store_error(allowed: &Allowed, e: crate::runtime::RuntimeError) -> super::super::guard::Rejection {
    eprintln!("[relay] conversation read failed: {e}");
    store_unavailable(allowed)
}

fn store_unavailable(allowed: &Allowed) -> super::super::guard::Rejection {
    super::super::local::rejection(503, "storage-unavailable", &allowed.origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_cursor_needs_both_halves() {
        assert_eq!(parse_history_cursor(None), None);
        assert_eq!(parse_history_cursor(Some("seq=4")), None);
        assert_eq!(parse_history_cursor(Some("generation=2&seq=x")), None);
        assert_eq!(
            parse_history_cursor(Some("seq=4&generation=2")),
            Some(HistoryCursor { generation: 2, seq: 4 })
        );
    }

    #[test]
    fn the_after_parameter_is_read_or_defaulted() {
        assert_eq!(parse_after(None), CURSOR_START);
        assert_eq!(parse_after(Some("")), CURSOR_START);
        assert_eq!(parse_after(Some("after=0")), 0);
        assert_eq!(parse_after(Some("after=41")), 41);
        assert_eq!(parse_after(Some("x=1&after=7&y=2")), 7);
        // A browser that holds "nothing yet" sends the cursor it was given.
        assert_eq!(parse_after(Some("after=-1")), CURSOR_START);
        // Nonsense is the beginning rather than an error: the worst case is replaying a
        // transcript the browser already has, and the events carry their own `seq`.
        assert_eq!(parse_after(Some("after=abc")), CURSOR_START);
        assert_eq!(parse_after(Some("after=-9")), CURSOR_START);
    }

    #[test]
    fn only_the_cores_own_label_opts_in() {
        assert_eq!(opted_in_feature(Some("after=3&feature=board"), Some("board")), Some("board"));
        assert_eq!(opted_in_feature(Some("feature=board&after=3"), Some("board")), Some("board"));
        assert_eq!(opted_in_feature(Some("after=3&feature=cards"), Some("board")), None);
        assert_eq!(opted_in_feature(Some("after=3"), Some("board")), None);
        assert_eq!(opted_in_feature(None, Some("board")), None);
        assert_eq!(opted_in_feature(Some("feature=board"), None), None, "no feature, nothing to opt into");
    }

    /// README §4.5, from the fixture the browser's test serves too
    /// (`protocol/fixtures/feature/pages/events-after.json`): a reader that did not name the feature
    /// gets the base's events and a cursor past the feature's; one that did gets both.
    #[test]
    fn a_feature_event_reaches_only_a_reader_that_named_the_feature() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../protocol/fixtures/feature/pages/events-after.json");
        let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let after = doc["after"].as_i64().unwrap();
        let generation = doc["generation"].as_u64().unwrap() as u32;
        let log: Vec<StoredEvent> = doc["log"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| StoredEvent {
                seq: event["seq"].as_u64().unwrap(),
                generation,
                kind: event["type"].as_str().unwrap().to_string(),
                payload: event.clone(),
            })
            .collect();
        let body = |(events, cursor): (Vec<serde_json::Value>, i64)| {
            serde_json::json!({ "events": events, "cursor": cursor, "generation": generation })
        };
        let label = doc["label"].as_str().unwrap();
        assert_eq!(body(page_of(&log, after, None)), doc["plain"]);
        assert_eq!(body(page_of(&log, after, Some(label))), doc["optedIn"]);
        // A page of nothing but the feature's events still moves the cursor on.
        let tail = &log[log.len() - 1..];
        assert!(!is_base_kind(&tail[0].kind));
        assert_eq!(page_of(tail, after, None), (Vec::new(), tail[0].seq as i64));
        // Another label is not this feature's.
        assert_eq!(body(page_of(&log, after, Some("cards"))), doc["plain"]);
    }

    #[test]
    fn the_wait_parameter_shortens_the_hold_and_never_lengthens_it() {
        let ceiling = Duration::from_secs(25);
        // Absent or unreadable: the full hold, which is what every earlier browser relied on.
        assert_eq!(parse_wait(None, ceiling), ceiling);
        assert_eq!(parse_wait(Some("after=3"), ceiling), ceiling);
        assert_eq!(parse_wait(Some("after=3&wait=abc"), ceiling), ceiling);
        assert_eq!(parse_wait(Some("after=3&wait=-1"), ceiling), ceiling);
        // Asked for: honoured, down to "answer now".
        assert_eq!(parse_wait(Some("after=3&wait=0"), ceiling), Duration::ZERO);
        assert_eq!(parse_wait(Some("wait=5&after=3"), ceiling), Duration::from_secs(5));
        // Never past the ceiling: a browser cannot make the app hold a connection longer.
        assert_eq!(parse_wait(Some("after=3&wait=600"), ceiling), ceiling);
    }
}
