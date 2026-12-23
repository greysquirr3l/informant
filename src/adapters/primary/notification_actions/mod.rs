//! Driving side of notifications: `ActionInvoked` and `NotificationClosed`
//! signals from the notification server, forwarded to the application.
//!
//! Two owned tasks: a reader turns signals into typed events and pushes them
//! through a bounded queue (cap [`QUEUE_CAPACITY`]; a full queue drops the new
//! event and counts it), a consumer hands them to the [`ActionSink`]. Both
//! are aborted by [`ActionListener::shutdown`] or on drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::{Stream, StreamExt};
use zbus::Connection;

use crate::application::prompt_flow::ActionSink;
use crate::application::prompt_notify::{self, ActionKey, NotificationId};

/// Capacity of the signal queue.
pub const QUEUE_CAPACITY: usize = 32;

/// Signal side of the notification server.
#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait NotificationSignals {
    /// A button was clicked.
    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    /// A notification was closed.
    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;

    /// The server issued an `xdg-activation` token for a click (spec 1.3).
    #[zbus(signal, name = "ActivationToken")]
    fn token_issued(&self, id: u32, activation_token: String) -> zbus::Result<()>;
}

/// A signal as it arrives on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawSignal {
    /// `ActionInvoked(id, action_key)`.
    Action(u32, String),
    /// `NotificationClosed(id, reason)`.
    Closed(u32, u32),
    /// `ActivationToken(id, token)`.
    Token(u32, String),
}

/// A signal parsed into domain types.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Action(NotificationId, ActionKey),
    Closed(NotificationId),
    Token(NotificationId, prompt_notify::ActivationToken),
}

/// Parse at the boundary; unknown action keys are dropped.
fn parse(raw: RawSignal) -> Option<Event> {
    match raw {
        RawSignal::Action(id, key) => key
            .parse::<ActionKey>()
            .ok()
            .map(|k| Event::Action(NotificationId(id), k)),
        RawSignal::Closed(id, _reason) => Some(Event::Closed(NotificationId(id))),
        RawSignal::Token(id, token) => prompt_notify::ActivationToken::try_from(token)
            .ok()
            .map(|token| Event::Token(NotificationId(id), token)),
    }
}

/// Owns the two forwarding tasks.
#[derive(Debug)]
pub struct ActionListener {
    reader: JoinHandle<()>,
    consumer: JoinHandle<()>,
    dropped: Arc<AtomicU64>,
}

impl ActionListener {
    /// Subscribe to the server's signals on `connection`.
    ///
    /// # Errors
    /// When the signal match rules cannot be installed.
    pub async fn connect<S: ActionSink + 'static>(
        connection: &Connection,
        sink: Arc<S>,
    ) -> zbus::Result<Self> {
        let proxy = NotificationSignalsProxy::new(connection).await?;
        let actions = proxy
            .receive_action_invoked()
            .await?
            .filter_map(|s| s.args().ok().map(|a| RawSignal::Action(a.id, a.action_key)));
        let closed = proxy
            .receive_notification_closed()
            .await?
            .filter_map(|s| s.args().ok().map(|a| RawSignal::Closed(a.id, a.reason)));
        let tokens = proxy.receive_token_issued().await?.filter_map(|s| {
            s.args()
                .ok()
                .map(|a| RawSignal::Token(a.id, a.activation_token))
        });
        Ok(Self::spawn(actions.merge(closed).merge(tokens), sink))
    }

    /// Forward `signals` to `sink`. Split from [`Self::connect`] so tests can
    /// feed a plain stream.
    pub fn spawn<St, S>(signals: St, sink: Arc<S>) -> Self
    where
        St: Stream<Item = RawSignal> + Send + 'static,
        S: ActionSink + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<Event>(QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let drops = Arc::clone(&dropped);
        let reader = tokio::spawn(async move {
            let mut signals = std::pin::pin!(signals);
            while let Some(raw) = signals.next().await {
                if let Some(event) = parse(raw)
                    && tx.try_send(event).is_err()
                {
                    drops.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        let consumer = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    Event::Action(id, key) => sink.action(id, key).await,
                    Event::Closed(id) => sink.closed(id),
                    Event::Token(id, token) => sink.activation_token(id, token),
                }
            }
        });
        Self {
            reader,
            consumer,
            dropped,
        }
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stop both tasks.
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for ActionListener {
    fn drop(&mut self) {
        self.reader.abort();
        self.consumer.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl Recorder {
        fn log(&self) -> Vec<String> {
            self.0.lock().map_or_default(|v| v.clone())
        }
    }

    impl ActionSink for Recorder {
        fn action(&self, id: NotificationId, key: ActionKey) -> impl Future<Output = ()> + Send {
            if let Ok(mut v) = self.0.lock() {
                v.push(format!("action {} {}", id.0, key.as_str()));
            }
            std::future::ready(())
        }
        fn closed(&self, id: NotificationId) {
            if let Ok(mut v) = self.0.lock() {
                v.push(format!("closed {}", id.0));
            }
        }
        fn activation_token(&self, id: NotificationId, token: prompt_notify::ActivationToken) {
            if let Ok(mut v) = self.0.lock() {
                v.push(format!("token {} {}", id.0, token.as_str()));
            }
        }
    }

    #[test]
    fn unknown_action_keys_are_ignored() {
        assert_eq!(parse(RawSignal::Action(1, "default".into())), None);
        assert_eq!(
            parse(RawSignal::Action(1, "deny".into())),
            Some(Event::Action(NotificationId(1), ActionKey::Deny))
        );
        assert_eq!(
            parse(RawSignal::Closed(4, 2)),
            Some(Event::Closed(NotificationId(4)))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn notification_signals_reach_the_sink_in_order() {
        let sink = Arc::new(Recorder::default());
        let signals = tokio_stream::iter([
            RawSignal::Action(7, "allow-once".into()),
            RawSignal::Action(7, "bogus".into()),
            RawSignal::Closed(7, 3),
        ]);
        let listener = ActionListener::spawn(signals, Arc::clone(&sink));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(sink.log(), vec!["action 7 allow-once", "closed 7"]);
        assert_eq!(listener.dropped(), 0);
        listener.shutdown();
    }
}
