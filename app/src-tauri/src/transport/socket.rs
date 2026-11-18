//! The event socket: `GET /v1/ws`, upgraded to a WebSocket (local transport only).
//!
//! ## Why a socket
//!
//! The browser followed each conversation with its own `GET …/events?after=` loop. Over the
//! loopback a browser opens at most six connections to one host, so only a few of those loops could
//! hold their request (RLY-5-125); the rest asked with `wait=0` on a backoff, and a tab that had
//! opened a handful of conversations sent a steady stream of requests for conversations nothing was
//! happening in. One socket per tab carries every conversation's feed and holds no HTTP connection.
//!
//! ## The contract is the long poll's, moved onto one connection
//!
//! Nothing about *what* is delivered changes. The browser sends
//! `{"type":"pull","conversationId":…,"after":<seq>}` and gets back exactly one
//! `{"type":"events","conversationId":…,"envelope":<sealed>}` — the envelope is the same sealed
//! `{ events, cursor, generation }` body `GET …/events?after=` answers, under the same session keys,
//! read by the same query. It is sent as soon as there is anything after the cursor, or after
//! the long-poll hold with `events: []` so the browser still learns the conversation's generation (§4.3 —
//! an empty page is how a generation change with nothing newer than the cursor gets noticed). Then
//! the browser pulls again from the cursor it now holds. A second pull for the same conversation
//! replaces the first. So the browser's cursor, gap and generation handling are untouched — only
//! where the page comes from moved.
//!
//! ## Authentication is the guard's, not a second one
//!
//! A browser cannot put a header on a WebSocket, so the session id rides in
//! `Sec-WebSocket-Protocol` as `relay-session.<id>` next to [`PROTOCOL`]. [`upgrade`] copies it into
//! `X-Relay-Session` and runs the ordinary [`Guard::check`](super::guard::Guard::check) — Host,
//! Origin, the D8 session binding, revocation, rate, pause — before anything is upgraded. The
//! subprotocol keeps the id out of the URL, where it would sit in logs and history.
//!
//! A socket outlives the request that opened it, so what the guard decided is not trusted for the
//! life of the connection: every long-poll period the session, the browser's approval and the pause
//! flag are read again — as often as a polling browser had them read by asking again — and a socket
//! whose session has ended is closed. Closing is the signal —
//! the browser reconnects with whatever session it now holds, or falls back to polling.
//!
//! ## What is not here
//!
//! Commands. They stay `POST`s: they carry a sealed request frame, a receipt and the ack-loss
//! recovery around it, none of which a push channel improves. And the remote (server-relayed)
//! transport, which has no socket.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::envelope;
use super::guard::{host_allowed, log_rejection, Decision, Rejection};
use super::local::{reject_response, LocalTransport};
use super::routes::conversations::MAX_EVENTS_PER_PAGE;
use super::session::{Session, SESSION_HEADER};
use crate::runtime::events::EventFilter;
use crate::runtime::outbox::CURSOR_START;

/// The socket's path.
pub const PATH: &str = "/v1/ws";

/// The subprotocol a browser must offer, and the one the app answers with.
pub const PROTOCOL: &str = "relay.v1";

/// The subprotocol that carries the session id: `relay-session.ses_…`. A session id is `ses_` and
/// base64url, every character of which is a valid token character (RFC 9110 §5.6.2).
pub const SESSION_PROTOCOL_PREFIX: &str = "relay-session.";

/// Pulls one socket may have outstanding. One per conversation the tab follows; far above that is
/// a page asking the app to hold work for it rather than one following conversations.
pub const MAX_PULLS: usize = 256;

/// Largest message the browser may send. A pull is well under a hundred bytes.
const MAX_INBOUND_BYTES: usize = 8 * 1024;

/// Close codes, in the 4000–4999 range RFC 6455 §7.4.2 leaves to applications. Chosen to read like
/// the HTTP status the same refusal gets on the other routes.
pub mod close {
    pub const SESSION_ENDED: u16 = 4401;
    pub const REVOKED: u16 = 4403;
    pub const PAUSED: u16 = 4503;
}

/// Whether this request asks to be upgraded to a WebSocket.
pub fn is_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(hyper::header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

/// The session id the browser offered, if it offered [`PROTOCOL`] as well.
fn offered_session(headers: &HeaderMap) -> Option<String> {
    let offered: Vec<String> = headers
        .get_all(hyper::header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|p| p.trim().to_string())
        .collect();
    if !offered.iter().any(|p| p == PROTOCOL) {
        return None;
    }
    offered
        .iter()
        .find_map(|p| p.strip_prefix(SESSION_PROTOCOL_PREFIX))
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Answers the upgrade request: `101` and a spawned connection, or the refusal the guard chose.
pub fn upgrade(mut request: Request<Incoming>, transport: Arc<LocalTransport>) -> Response<Full<Bytes>> {
    let method = request.method().clone();
    let path = request.uri().path().to_string();

    // The same absolute-form check `handle` makes: the target's own authority names the server.
    if let Some(authority) = request.uri().authority() {
        if !host_allowed(Some(authority.as_str()), transport.guard.config().port) {
            let rejection = Rejection {
                status: 403,
                reason: "host-mismatch",
                origin: None,
            };
            log_rejection(&method, &path, request.headers(), &rejection);
            return reject_response(&rejection);
        }
    }

    let key = request
        .headers()
        .get(hyper::header::SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let version_ok = request
        .headers()
        .get(hyper::header::SEC_WEBSOCKET_VERSION)
        .and_then(|v| v.to_str().ok())
        == Some("13");
    let (Some(key), true) = (key, version_ok) else {
        let rejection = Rejection {
            status: 400,
            reason: "bad-websocket-handshake",
            origin: None,
        };
        log_rejection(&method, &path, request.headers(), &rejection);
        return reject_response(&rejection);
    };

    // Everything the other routes check, by the same code: the session goes where the guard reads
    // it. No session offered is the guard's own `401 session-required` (or `403` for an origin it
    // does not know), not a special case here.
    let mut headers = request.headers().clone();
    headers.remove(SESSION_HEADER);
    if let Some(session_id) = offered_session(request.headers()) {
        if let Ok(value) = HeaderValue::from_str(&session_id) {
            headers.insert(SESSION_HEADER, value);
        }
    }
    let decision = transport.guard.check(
        &Method::GET,
        PATH,
        &headers,
        &transport.sessions,
        &transport.browsers,
        transport.host.as_ref(),
    );
    let allowed = match decision {
        Decision::Allow(allowed) => *allowed,
        Decision::Reject(rejection) => {
            log_rejection(&method, &path, request.headers(), &rejection);
            return reject_response(&rejection);
        }
        // An `OPTIONS` never reaches here: `is_upgrade` needs a `GET` with `Upgrade`.
        Decision::Preflight(_) => {
            let rejection = Rejection {
                status: 400,
                reason: "bad-websocket-handshake",
                origin: None,
            };
            return reject_response(&rejection);
        }
    };
    let Some(session) = allowed.session else {
        let rejection = Rejection {
            status: 401,
            reason: "session-required",
            origin: Some(allowed.origin),
        };
        return reject_response(&rejection);
    };

    let on_upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => serve(TokioIo::new(upgraded), transport, session).await,
            Err(e) => eprintln!("[relay] socket upgrade failed: {e}"),
        }
    });

    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(hyper::header::UPGRADE, "websocket")
        .header(hyper::header::CONNECTION, "Upgrade")
        .header(hyper::header::SEC_WEBSOCKET_ACCEPT, derive_accept_key(key.as_bytes()))
        .header(hyper::header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL)
        .body(Full::new(Bytes::new()))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

/// One open socket, until the browser closes it, the connection drops or the session ends.
pub async fn serve<S>(io: S, transport: Arc<LocalTransport>, session: Session)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_INBOUND_BYTES))
        .max_frame_size(Some(MAX_INBOUND_BYTES));
    let socket = WebSocketStream::from_raw_socket(io, Role::Server, Some(config)).await;
    let (mut sink, mut stream) = socket.split();
    let (tx, mut outbound) = unbounded_channel::<Message>();
    let mut pulls: HashMap<String, JoinHandle<()>> = HashMap::new();
    // The long-poll period (25 s in the app): under the 30 s idle cut that proxies and some browsers
    // apply, and how often a polling browser had its session re-read by asking again.
    let mut heartbeat = tokio::time::interval(transport.long_poll);
    heartbeat.tick().await; // the first tick is immediate; the guard has just checked everything

    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => match parse(&text) {
                    Some(Inbound::Pull { conversation_id, after }) => {
                        if let Some(previous) = pulls.remove(&conversation_id) {
                            previous.abort();
                        }
                        pulls.retain(|_, handle| !handle.is_finished());
                        if pulls.len() >= MAX_PULLS {
                            let _ = tx.send(error_message(&conversation_id, 429, "too-many-pulls"));
                            continue;
                        }
                        let handle = tokio::spawn(pull(
                            Arc::clone(&transport),
                            session.clone(),
                            conversation_id.clone(),
                            after,
                            tx.clone(),
                        ));
                        pulls.insert(conversation_id, handle);
                    }
                    Some(Inbound::Cancel { conversation_id }) => {
                        if let Some(previous) = pulls.remove(&conversation_id) {
                            previous.abort();
                        }
                    }
                    None => {
                        let _ = tx.send(error_message("", 400, "bad-message"));
                    }
                },
                // Pings are answered by the protocol layer; binary is not part of this contract.
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            Some(message) = outbound.recv() => {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            _ = heartbeat.tick() => {
                if let Err((code, reason)) = still_valid(&transport, &session) {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: reason.into(),
                        })))
                        .await;
                    break;
                }
                if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    for (_, handle) in pulls {
        handle.abort();
    }
}

/// The checks the guard made at the upgrade, made again. `resolve` also restarts the session's
/// idle timer: a tab holding a socket is a tab in use, exactly as a tab polling was.
fn still_valid(transport: &LocalTransport, session: &Session) -> Result<(), (u16, &'static str)> {
    let now = transport.host.now_ms();
    let current = transport
        .sessions
        .resolve(&session.id, now)
        .map_err(|_| (close::SESSION_ENDED, "session-ended"))?;
    if transport
        .browsers
        .find(&current.deployment_id, &current.browser_key_id)
        .is_none()
    {
        return Err((close::REVOKED, "browser-key-revoked"));
    }
    if transport.host.is_paused(&current.deployment_id) {
        return Err((close::PAUSED, "connection-paused"));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Inbound {
    Pull { conversation_id: String, after: i64 },
    Cancel { conversation_id: String },
}

/// A message from the browser. Anything else — another type, a missing or path-like id — is `None`.
fn parse(text: &str) -> Option<Inbound> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let conversation_id = value
        .get("conversationId")?
        .as_str()
        .filter(|id| !id.is_empty() && !id.contains('/'))?
        .to_string();
    match value.get("type")?.as_str()? {
        "pull" => Some(Inbound::Pull {
            conversation_id,
            after: value
                .get("after")
                .and_then(|v| v.as_i64())
                .unwrap_or(CURSOR_START)
                .max(CURSOR_START),
        }),
        "cancel" => Some(Inbound::Cancel { conversation_id }),
        _ => None,
    }
}

fn error_message(conversation_id: &str, status: u16, reason: &str) -> Message {
    Message::text(
        serde_json::json!({
            "type": "error",
            "conversationId": conversation_id,
            "status": status,
            "reason": reason,
        })
        .to_string(),
    )
}

/// One page of one conversation's feed: what `GET …/events?after=` answers, by the same reads.
///
/// The conversation row is read again on every pass rather than once, because the generation can
/// move while this waits (a relaunched child restarts the counter at 0, §4.3), and a page must be
/// read — and labelled — with the generation that is current when it is sent.
async fn pull(
    transport: Arc<LocalTransport>,
    session: Session,
    conversation_id: String,
    after: i64,
    tx: UnboundedSender<Message>,
) {
    let Some(core) = transport.core().cloned() else {
        let _ = tx.send(error_message(&conversation_id, 503, "core-unavailable"));
        return;
    };
    let deployment_id = session.deployment_id.clone();

    // Subscribed before the first read, for the same reason the HTTP route is: a subscription taken
    // afterwards misses a record made in between and waits for one that already happened.
    let mut updates = core.ctx().events().subscribe(EventFilter::Conversation {
        deployment_id: deployment_id.clone(),
        conversation_id: conversation_id.clone(),
    });
    let mut waited = Duration::ZERO;

    loop {
        // Ownership on every pass: a conversation removed while this waited is 404, as a fresh
        // request for it would be — and a conversation of another server never was this session's.
        let row = match crate::runtime::turns::read(core.ctx().as_ref(), &deployment_id, &conversation_id) {
            Ok(Some(row)) => row,
            Ok(None) => {
                let _ = tx.send(error_message(&conversation_id, 404, "unknown-conversation"));
                return;
            }
            Err(e) => {
                eprintln!("[relay] socket read failed: {e}");
                let _ = tx.send(error_message(&conversation_id, 503, "storage-unavailable"));
                return;
            }
        };
        let mut found = match core
            .events()
            .events_after(&deployment_id, &conversation_id, row.generation, after)
        {
            Ok(found) => found,
            Err(_) => {
                let _ = tx.send(error_message(&conversation_id, 503, "storage-unavailable"));
                return;
            }
        };

        if !found.is_empty() || waited >= transport.long_poll {
            found.truncate(MAX_EVENTS_PER_PAGE);
            let cursor = found.last().map(|e| e.seq as i64).unwrap_or(after);
            let body = serde_json::json!({
                "events": found.iter().map(|e| e.payload.clone()).collect::<Vec<_>>(),
                "cursor": cursor,
                "generation": row.generation,
            });
            let message = match seal(&transport, &session, &conversation_id, &body) {
                Ok(envelope) => Message::text(
                    serde_json::json!({
                        "type": "events",
                        "conversationId": conversation_id,
                        "envelope": envelope,
                    })
                    .to_string(),
                ),
                Err(reason) => error_message(&conversation_id, 500, reason),
            };
            let _ = tx.send(message);
            return;
        }

        // Wait for a record in this conversation, but no longer than what is left of the long
        // poll: an empty page after it is how the browser hears about a generation that moved.
        let remaining = transport.long_poll.saturating_sub(waited);
        let started = std::time::Instant::now();
        match tokio::time::timeout(remaining, updates.recv()).await {
            Ok(Some(_)) => {}
            // The sink is gone (the app is shutting down). Wait out the poll rather than spin.
            Ok(None) => tokio::time::sleep(remaining).await,
            Err(_) => {}
        }
        waited += started.elapsed();
    }
}

/// Sealed exactly as [`sealed_response`](super::local::sealed_response) seals an HTTP body.
fn seal(
    transport: &LocalTransport,
    session: &Session,
    conversation_id: &str,
    body: &serde_json::Value,
) -> Result<crate::crypto::frame::OuterEnvelope, &'static str> {
    let seq = transport
        .sessions
        .next_outbound_seq(&session.id)
        .ok_or("outbound-seq-unavailable")?;
    envelope::seal_json(session, seq, conversation_id, transport.host.now_ms(), body)
        .map_err(|e| e.reason())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.append(
                hyper::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        map
    }

    #[test]
    fn the_session_is_read_from_the_subprotocol_only_beside_ours() {
        let both = headers(&[("sec-websocket-protocol", "relay.v1, relay-session.ses_abc-_1")]);
        assert_eq!(offered_session(&both).as_deref(), Some("ses_abc-_1"));
        // Split across two header lines is the same offer.
        let split = headers(&[
            ("sec-websocket-protocol", "relay-session.ses_x"),
            ("sec-websocket-protocol", "relay.v1"),
        ]);
        assert_eq!(offered_session(&split).as_deref(), Some("ses_x"));
        // Without our protocol, a session offer is not an offer to this API.
        let alone = headers(&[("sec-websocket-protocol", "relay-session.ses_x")]);
        assert_eq!(offered_session(&alone), None);
        let empty = headers(&[("sec-websocket-protocol", "relay.v1, relay-session.")]);
        assert_eq!(offered_session(&empty), None);
    }

    #[test]
    fn only_pull_and_cancel_are_understood() {
        assert_eq!(
            parse(r#"{"type":"pull","conversationId":"conv_1","after":41}"#),
            Some(Inbound::Pull { conversation_id: "conv_1".into(), after: 41 })
        );
        // No cursor, or a nonsense one, is "from the beginning" — the HTTP route's reading.
        assert_eq!(
            parse(r#"{"type":"pull","conversationId":"conv_1"}"#),
            Some(Inbound::Pull { conversation_id: "conv_1".into(), after: CURSOR_START })
        );
        assert_eq!(
            parse(r#"{"type":"pull","conversationId":"conv_1","after":-9}"#),
            Some(Inbound::Pull { conversation_id: "conv_1".into(), after: CURSOR_START })
        );
        assert_eq!(
            parse(r#"{"type":"cancel","conversationId":"conv_1"}"#),
            Some(Inbound::Cancel { conversation_id: "conv_1".into() })
        );
        // A path-like id is refused rather than used as a key, as the HTTP route refuses it.
        assert_eq!(parse(r#"{"type":"pull","conversationId":"conv/../x"}"#), None);
        assert_eq!(parse(r#"{"type":"pull","conversationId":""}"#), None);
        assert_eq!(parse(r#"{"type":"command","conversationId":"conv_1"}"#), None);
        assert_eq!(parse("not json"), None);
    }

    #[test]
    fn upgrade_is_recognised_whatever_the_case() {
        assert!(is_upgrade(&headers(&[("upgrade", "WebSocket")])));
        assert!(!is_upgrade(&headers(&[("upgrade", "h2c")])));
        assert!(!is_upgrade(&HeaderMap::new()));
    }
}
