use crate::db::Database;
use anyhow::{anyhow, Result};
use jarvis_core::BusEvent;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};

/// In-process event bus backed by SQLite WAL durable event outbox.
/// Enforces `max_hops` to prevent infinite agent-to-agent feedback loops.
pub struct EventBus {
    tx: broadcast::Sender<BusEvent>,
    db: Arc<Database>,
    max_hops: u8,
}

impl EventBus {
    pub fn new(db: Arc<Database>, max_hops: u8) -> Self {
        let (tx, _) = broadcast::channel(2048);
        Self { tx, db, max_hops }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }

    /// Broadcasts a high-frequency transient event (such as streaming token deltas)
    /// directly to WebSocket subscribers without writing to SQLite.
    pub fn publish_ephemeral(&self, event: BusEvent) {
        let _ = self.tx.send(event);
    }

    pub fn publish(&self, event: BusEvent) -> Result<()> {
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

        self.db.insert_event(&event)?;
        info!(
            event_id = %event.id,
            topic = %event.topic,
            correlation_id = %event.correlation.correlation_id,
            hop = event.correlation.hop_count,
            "Published bus event"
        );
        let _ = self.tx.send(event);
        Ok(())
    }
}
