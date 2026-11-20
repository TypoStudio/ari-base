//! Where an emitted event goes (RLY-1-3).
//!
//! `desktop/` answers this with `servers::emit_to_server` → `windows_on(origin)` → one
//! `app.emit_to(webview_window(label), …)` per matching window. A window label was only ever a
//! stand-in for "a subscriber attached to this origin", and this app has no windows to label, so
//! the fan-out is written against the scope itself.
//!
//! Two halves, and they are not the same thing:
//!
//! 1. **The record.** `Conversation`-scoped events go into the `events` table with a sequence
//!    number, encrypted (design §8: "이벤트는 앱에서 순번과 함께 저장하고 서버 수신 확인까지 전송
//!    대기 기록을 유지한다"). That is what a reconnecting browser replays from. `App` and
//!    `Deployment` events are *not* stored: they describe the app or a connection rather than a
//!    conversation's transcript, and the protocol has no cursor to hand them back from.
//! 2. **The live copy**, which is this file. In-process subscribers — the loopback transport, the
//!    remote transport, the tray — are handed a clone as it happens.
//!
//! D8 is enforced at the fan-out rather than at the subscriber: a subscriber registered for server
//! A is never *sent* server B's event, so there is no filtering left for it to forget. The two
//! `jobguard` events that broadcast to every window today (`agent-job-aborted`,
//! `agent-job-session-removed`) become `Deployment`-scoped here, which is the leak the inventory
//! flagged.

use std::sync::Mutex;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use super::context::EventScope;

/// One emitted event, as a subscriber sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeEvent {
    pub scope: EventScope,
    /// The event name, unchanged from the desktop app's strings (`agent://session/event`, …), so
    /// the browser contract does not move.
    pub name: String,
    pub payload: serde_json::Value,
    /// The `events.seq` this was recorded under. `None` for `App`/`Deployment` scope, which are
    /// never recorded, and for a conversation event the store could not take.
    pub seq: Option<i64>,
}

/// What a subscriber wants to hear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventFilter {
    /// Everything, app-wide events included. The tray and the settings screen.
    All,
    /// One deployment server: its `Deployment` and `Conversation` events, and nothing else.
    ///
    /// App-scoped events are excluded on purpose. A remote transport subscribes with this filter,
    /// and forwarding app-wide facts to a server would put the machine's own business — which
    /// other servers are configured, what the tray is doing — on someone else's wire.
    Deployment(String),
    /// Exactly one conversation. Strict: `Deployment`-scoped events of the same server do not
    /// match, because a subscriber that wants both asks for [`EventFilter::Deployment`].
    Conversation {
        deployment_id: String,
        conversation_id: String,
    },
}

impl EventFilter {
    pub fn accepts(&self, scope: &EventScope) -> bool {
        match self {
            EventFilter::All => true,
            EventFilter::Deployment(want) => scope.deployment_id() == Some(want.as_str()),
            EventFilter::Conversation {
                deployment_id,
                conversation_id,
            } => matches!(
                scope,
                EventScope::Conversation { deployment_id: d, conversation_id: c }
                    if d == deployment_id && c == conversation_id
            ),
        }
    }
}

struct Subscriber {
    filter: EventFilter,
    tx: UnboundedSender<RuntimeEvent>,
}

/// The in-process fan-out. Held by the `RuntimeContext`; `RuntimeContext::emit` is the only thing
/// that should call [`publish`](EventSink::publish).
#[derive(Default)]
pub struct EventSink {
    subscribers: Mutex<Vec<Subscriber>>,
}

impl EventSink {
    pub fn new() -> Self {
        EventSink::default()
    }

    /// Registers a subscriber and hands back its receiver.
    ///
    /// Unbounded: the durable copy is the `events` table, but dropping a live event would still
    /// leave an attached browser waiting on something it can only discover is missing at the next
    /// reconnect. A subscriber that stops reading is a bug in that subscriber, and dropping its
    /// receiver unregisters it on the next publish.
    pub fn subscribe(&self, filter: EventFilter) -> UnboundedReceiver<RuntimeEvent> {
        let (tx, rx) = unbounded_channel();
        self.subscribers
            .lock()
            .expect("event sink lock")
            .push(Subscriber { filter, tx });
        rx
    }

    /// Hands the event to every subscriber whose filter accepts it, and forgets the ones whose
    /// receiver is gone.
    pub fn publish(&self, event: RuntimeEvent) {
        let mut subscribers = self.subscribers.lock().expect("event sink lock");
        subscribers.retain(|s| {
            if !s.filter.accepts(&event.scope) {
                // Still alive, just not interested — `is_closed` is what decides whether it stays.
                return !s.tx.is_closed();
            }
            s.tx.send(event.clone()).is_ok()
        });
    }

    /// Live subscribers, counted after the last publish. For tests and the settings screen.
    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .lock()
            .expect("event sink lock")
            .iter()
            .filter(|s| !s.tx.is_closed())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(deployment: &str, conversation: &str) -> EventScope {
        EventScope::Conversation {
            deployment_id: deployment.into(),
            conversation_id: conversation.into(),
        }
    }

    fn event(scope: EventScope, name: &str) -> RuntimeEvent {
        RuntimeEvent {
            scope,
            name: name.into(),
            payload: serde_json::json!({}),
            seq: None,
        }
    }

    #[test]
    fn a_subscriber_for_one_server_never_hears_another() {
        let sink = EventSink::new();
        let mut a = sink.subscribe(EventFilter::Deployment("https://a.test".into()));
        let mut b = sink.subscribe(EventFilter::Deployment("https://b.test".into()));

        sink.publish(event(
            EventScope::Deployment("https://a.test".into()),
            "agent-job-aborted",
        ));
        sink.publish(event(conv("https://b.test", "c1"), "agent://session/event"));
        // The scope D8 says must not reach any server's transport at all.
        sink.publish(event(EventScope::App, "tray://paused"));

        let got = a.try_recv().expect("A hears its own deployment event");
        assert_eq!(got.name, "agent-job-aborted");
        assert!(
            a.try_recv().is_err(),
            "A must not hear B's conversation, nor the app-wide event"
        );

        let got = b.try_recv().expect("B hears its own conversation event");
        assert_eq!(got.scope, conv("https://b.test", "c1"));
        assert!(b.try_recv().is_err());
    }

    #[test]
    fn the_all_filter_hears_app_events_and_a_conversation_filter_is_exact() {
        let sink = EventSink::new();
        let mut all = sink.subscribe(EventFilter::All);
        let mut one = sink.subscribe(EventFilter::Conversation {
            deployment_id: "https://a.test".into(),
            conversation_id: "c1".into(),
        });

        sink.publish(event(EventScope::App, "tray://paused"));
        sink.publish(event(
            EventScope::Deployment("https://a.test".into()),
            "agent://job/update",
        ));
        sink.publish(event(conv("https://a.test", "c2"), "agent://session/event"));
        sink.publish(event(conv("https://a.test", "c1"), "agent://session/event"));

        assert_eq!(all.try_recv().unwrap().name, "tray://paused");
        assert_eq!(all.try_recv().unwrap().name, "agent://job/update");
        assert_eq!(all.try_recv().unwrap().scope, conv("https://a.test", "c2"));
        assert_eq!(all.try_recv().unwrap().scope, conv("https://a.test", "c1"));
        assert!(all.try_recv().is_err());

        assert_eq!(one.try_recv().unwrap().scope, conv("https://a.test", "c1"));
        assert!(
            one.try_recv().is_err(),
            "a conversation filter takes that conversation only"
        );
    }

    #[test]
    fn a_dropped_receiver_stops_being_a_subscriber() {
        let sink = EventSink::new();
        let gone = sink.subscribe(EventFilter::All);
        let _kept = sink.subscribe(EventFilter::All);
        assert_eq!(sink.subscriber_count(), 2);

        drop(gone);
        sink.publish(event(EventScope::App, "tray://paused"));
        assert_eq!(sink.subscriber_count(), 1);
    }
}
