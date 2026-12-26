use crate::db::Database;
use anyhow::{anyhow, Result};
use jarvis_core::BusEvent;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};

const DURABLE_CHANNEL_CAPACITY: usize = 2048;
const EPHEMERAL_CHANNEL_CAPACITY: usize = 2048;

/// Narrow publishing abstraction over `EventBus` so downstream services can depend on
/// a trait boundary rather than the concrete in-process bus implementation.
pub trait EventPublisher: Send + Sync {
    fn publish(&self, event: BusEvent) -> Result<()>;
    fn publish_ephemeral(&self, event: BusEvent);
}

/// In-process event bus backed by SQLite WAL durable event outbox.
///
/// Uses separate broadcast channels for durable domain events (`publish`) and
/// high-frequency transient streaming events (`publish_ephemeral`) so streaming
/// bursts can never evict durable approval, mission, continuity, or notification events.
/// Enforces `max_hops` to prevent infinite agent-to-agent feedback loops.
pub struct EventBus {
    durable_tx: broadcast::Sender<BusEvent>,
    ephemeral_tx: broadcast::Sender<BusEvent>,
    db: Arc<Database>,
    max_hops: u8,
    redact_secrets: bool,
}

impl EventBus {
    #[cfg(test)]
    pub fn new(db: Arc<Database>, max_hops: u8) -> Self {
        Self::with_redaction(db, max_hops, true)
    }

    pub fn with_redaction(db: Arc<Database>, max_hops: u8, redact_secrets: bool) -> Self {
        let (durable_tx, _) = broadcast::channel(DURABLE_CHANNEL_CAPACITY);
        let (ephemeral_tx, _) = broadcast::channel(EPHEMERAL_CHANNEL_CAPACITY);
        Self {
            durable_tx,
            ephemeral_tx,
            db,
            max_hops,
            redact_secrets,
        }
    }

    /// Subscribes to durable domain events only (never evicted by ephemeral streaming deltas).
    pub fn subscribe_durable(&self) -> broadcast::Receiver<BusEvent> {
        self.durable_tx.subscribe()
    }

    /// Subscribes to high-frequency transient/ephemeral events only.
    pub fn subscribe_ephemeral(&self) -> broadcast::Receiver<BusEvent> {
        self.ephemeral_tx.subscribe()
    }

    /// Subscribes to both channels (`(durable_rx, ephemeral_rx)`), intended for UI WebSocket
    /// forwarders that need live deltas alongside durable state transitions.
    pub fn subscribe_all(
        &self,
    ) -> (
        broadcast::Receiver<BusEvent>,
        broadcast::Receiver<BusEvent>,
    ) {
        (self.durable_tx.subscribe(), self.ephemeral_tx.subscribe())
    }

    /// Default subscription returns the durable channel so background domain consumers
    /// are isolated from high-frequency streaming deltas by default.
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.subscribe_durable()
    }

    pub fn db(&self) -> Arc<Database> {
        Arc::clone(&self.db)
    }

    /// Broadcasts a high-frequency transient event (such as streaming token deltas)
    /// to ephemeral subscribers without writing to SQLite or contending with durable subscribers.
    pub fn publish_ephemeral(&self, event: BusEvent) {
        <Self as EventPublisher>::publish_ephemeral(self, event)
    }

    pub fn publish(&self, event: BusEvent) -> Result<()> {
        <Self as EventPublisher>::publish(self, event)
    }
}

impl EventPublisher for EventBus {
    fn publish_ephemeral(&self, mut event: BusEvent) {
        if self.redact_secrets {
            event.payload = crate::redact::redact_json(&event.payload);
        }
        let _ = self.ephemeral_tx.send(event);
    }

    fn publish(&self, mut event: BusEvent) -> Result<()> {
        if event.correlation.hop_count > self.max_hops {
            warn!(
                correlation_id = %event.correlation.correlation_id,
                hop = event.correlation.hop_count,
                max_hops = self.max_hops,
                topic = %event.topic,
                "Dropped event: exceeded max_event_hops loop guardrail"
            );
            return Err(anyhow!(
                "event dropped: hop_count {} exceeds max_event_hops {}",
                event.correlation.hop_count,
                self.max_hops
            ));
        }

        if self.redact_secrets {
            event.payload = crate::redact::redact_json(&event.payload);
        }

        self.db.insert_event(&event)?;
        info!(
            event_id = %event.id,
            topic = %event.topic,
            correlation_id = %event.correlation.correlation_id,
            hop = event.correlation.hop_count,
            "Published bus event"
        );
        let _ = self.durable_tx.send(event);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_core::{CorrelationContext, EventKind};
    use serde_json::json;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn ephemeral_burst_never_evicts_durable_subscribers() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = EventBus::with_redaction(db, 4, true);

        let mut durable_rx = bus.subscribe_durable();
        let mut ephemeral_rx = bus.subscribe_ephemeral();

        // Publish one durable event before a massive ephemeral burst
        bus.publish(BusEvent::new(
            "approval.requested",
            EventKind::ApprovalRequested,
            Some("jarvis".into()),
            Some("t-1".into()),
            None,
            CorrelationContext::root(),
            json!({ "id": "ap-1" }),
        ))
        .unwrap();

        // Overflow the ephemeral channel beyond its 2048-event ring buffer
        for i in 0..(EPHEMERAL_CHANNEL_CAPACITY + 256) {
            bus.publish_ephemeral(BusEvent::new(
                "message.delta",
                EventKind::MessageDelta,
                Some("jarvis".into()),
                Some("t-1".into()),
                None,
                CorrelationContext::root(),
                json!({ "chunk": i }),
            ));
        }

        // Durable subscriber must still receive the durable event with zero lag
        let evt = durable_rx.try_recv().expect("durable event must not be evicted");
        assert_eq!(evt.kind, EventKind::ApprovalRequested);
        assert_eq!(evt.topic, "approval.requested");

        // Ephemeral subscriber reports lag cleanly as expected for a ring overflow
        assert!(matches!(
            ephemeral_rx.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_publisher_trait_dispatches_durable_and_ephemeral() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-trait-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = EventBus::new(db, 4);

        let mut durable_rx = bus.subscribe_durable();
        let mut ephemeral_rx = bus.subscribe_ephemeral();
        let publisher: &dyn EventPublisher = &bus;

        publisher
            .publish(BusEvent::new(
                "mission.updated",
                EventKind::MissionUpdated,
                Some("jarvis".into()),
                None,
                None,
                CorrelationContext::root(),
                json!({ "ok": true }),
            ))
            .unwrap();
        publisher.publish_ephemeral(BusEvent::new(
            "message.delta",
            EventKind::MessageDelta,
            Some("jarvis".into()),
            None,
            None,
            CorrelationContext::root(),
            json!({ "chunk": "hi" }),
        ));

        assert_eq!(durable_rx.try_recv().unwrap().topic, "mission.updated");
        assert_eq!(ephemeral_rx.try_recv().unwrap().topic, "message.delta");

        let _ = fs::remove_dir_all(&dir);
    }
}
