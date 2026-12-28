use crate::db::Database;
use anyhow::{anyhow, Result};
use jarvis_core::BusEvent;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{error, info, warn};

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
    max_hops: AtomicU8,
    redact_secrets: AtomicBool,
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
            max_hops: AtomicU8::new(max_hops),
            redact_secrets: AtomicBool::new(redact_secrets),
        }
    }

    #[allow(dead_code)]
    pub fn max_hops(&self) -> u8 {
        self.max_hops.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn redact_secrets(&self) -> bool {
        self.redact_secrets.load(Ordering::Relaxed)
    }

    pub fn set_max_hops(&self, max_hops: u8) {
        self.max_hops.store(max_hops, Ordering::Relaxed);
    }

    pub fn set_redact_secrets(&self, redact_secrets: bool) {
        self.redact_secrets.store(redact_secrets, Ordering::Relaxed);
    }

    pub fn update_guardrails(&self, max_hops: u8, redact_secrets: bool) {
        self.set_max_hops(max_hops);
        self.set_redact_secrets(redact_secrets);
    }

    /// Subscribes to durable domain events only (never evicted by ephemeral streaming deltas).
    pub fn subscribe_durable(&self) -> broadcast::Receiver<BusEvent> {
        self.durable_tx.subscribe()
    }

    /// Subscribes to high-frequency transient/ephemeral events only.
    #[cfg(test)]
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
        if self.redact_secrets.load(Ordering::Relaxed) {
            event.payload = crate::redact::redact_json(&event.payload);
        }
        let _ = self.ephemeral_tx.send(event);
    }

    fn publish(&self, mut event: BusEvent) -> Result<()> {
        let max_hops = self.max_hops.load(Ordering::Relaxed);
        if event.correlation.hop_count > max_hops {
            warn!(
                correlation_id = %event.correlation.correlation_id,
                hop = event.correlation.hop_count,
                max_hops,
                topic = %event.topic,
                "Dropped event: exceeded max_event_hops loop guardrail"
            );
            return Err(anyhow!(
                "event dropped: hop_count {} exceeds max_event_hops {}",
                event.correlation.hop_count,
                max_hops
            ));
        }

        if self.redact_secrets.load(Ordering::Relaxed) {
            event.payload = crate::redact::redact_json(&event.payload);
        }

        let seq = match self.db.insert_event_with_hook(&mut event, |committed| {
            let _ = self.durable_tx.send(committed.clone());
        }) {
            Ok(seq) => seq,
            Err(err) => {
                error!(
                    event_id = %event.id,
                    topic = %event.topic,
                    correlation_id = %event.correlation.correlation_id,
                    error = %err,
                    "Failed to persist durable bus event to SQLite"
                );
                return Err(err);
            }
        };
        info!(
            event_id = %event.id,
            seq,
            topic = %event.topic,
            correlation_id = %event.correlation.correlation_id,
            hop = event.correlation.hop_count,
            "Published bus event"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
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
        assert_eq!(evt.seq, Some(1));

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

        let durable_ev = durable_rx.try_recv().unwrap();
        assert_eq!(durable_ev.topic, "mission.updated");
        assert_eq!(durable_ev.seq, Some(1));
        assert_eq!(ephemeral_rx.try_recv().unwrap().topic, "message.delta");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_publish_broadcast_order_matches_sqlite_seq_strictly() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-concurrent-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 4));

        let mut rx = bus.subscribe_durable();

        let mut handles = Vec::new();
        for task_id in 0..8usize {
            let b = Arc::clone(&bus);
            handles.push(tokio::spawn(async move {
                for i in 0..100usize {
                    b.publish(BusEvent::new(
                        format!("concurrent.t{task_id}.e{i}"),
                        EventKind::CustomTopic,
                        None,
                        None,
                        None,
                        CorrelationContext::root(),
                        json!({ "task": task_id, "idx": i }),
                    ))
                    .unwrap();
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        let mut received = Vec::with_capacity(800);
        for expected_seq in 1..=800i64 {
            let ev = rx.try_recv().expect("must receive all 800 durable events without lag");
            assert_eq!(
                ev.seq,
                Some(expected_seq),
                "broadcast delivery order must match strictly increasing SQLite seq"
            );
            received.push((expected_seq, ev.id));
        }

        let persisted = db.list_events_after_seq(0, 1000).unwrap();
        assert_eq!(persisted.len(), 800);
        assert_eq!(db.latest_event_seq().unwrap(), 800);
        for (idx, ev) in persisted.iter().enumerate() {
            let expected_seq = (idx as i64) + 1;
            assert_eq!(ev.seq, Some(expected_seq));
            assert_eq!(ev.id, received[idx].1);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn durable_overflow_forward_cursor_catches_up_all_2100_events_with_zero_drops_or_dups() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-overflow-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = EventBus::new(Arc::clone(&db), 4);

        // Subscribe BEFORE reading initial cursor so no gap can occur.
        let mut rx = bus.subscribe_durable();
        let mut last_seq = db.latest_event_seq().unwrap();
        assert_eq!(last_seq, 0);

        const TOTAL: i64 = 2100; // Exceeds DURABLE_CHANNEL_CAPACITY (2048)
        for i in 1..=TOTAL {
            bus.publish(BusEvent::new(
                format!("overflow.ev.{i}"),
                EventKind::CustomTopic,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "n": i }),
            ))
            .unwrap();
        }

        // Broadcast receiver must report Lagged because 2100 > 2048.
        let mut seen_seqs = Vec::with_capacity(TOTAL as usize);
        match rx.try_recv() {
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                assert!(skipped > 0);
                loop {
                    let batch = db.list_events_after_seq(last_seq, 256).unwrap();
                    let count = batch.len();
                    if count == 0 {
                        break;
                    }
                    for ev in batch {
                        let seq = ev.seq.expect("persisted durable event must have seq");
                        assert!(seq > last_seq, "duplicate or out-of-order seq {seq} <= {last_seq}");
                        seen_seqs.push(seq);
                        last_seq = seq;
                    }
                    if count < 256 {
                        break;
                    }
                }
            }
            other => panic!("expected Lagged after 2100 durable events, got {other:?}"),
        }

        // Drain any remaining buffered items from rx: all must deduplicate cleanly via seq <= last_seq.
        while let Ok(ev) = rx.try_recv() {
            if let Some(seq) = ev.seq {
                if seq > last_seq {
                    seen_seqs.push(seq);
                    last_seq = seq;
                }
            }
        }

        let expected: Vec<i64> = (1..=TOTAL).collect();
        assert_eq!(seen_seqs, expected);
        assert_eq!(last_seq, TOTAL);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_and_backdated_timestamps_order_strictly_by_seq() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-clockskew-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = EventBus::new(Arc::clone(&db), 4);

        let t0 = Utc::now();
        let timestamps = [
            t0,
            t0,                                  // identical timestamp
            t0 - ChronoDuration::seconds(300),   // backdated (NTP jump backward)
            t0 + ChronoDuration::seconds(60),    // forward
            t0 - ChronoDuration::seconds(600),   // even further backdated
        ];

        for (idx, ts) in timestamps.iter().enumerate() {
            let mut ev = BusEvent::new(
                format!("clock.ev.{idx}"),
                EventKind::CustomTopic,
                None,
                None,
                Some("run-clock".to_string()),
                CorrelationContext::root(),
                json!({ "order": idx }),
            );
            ev.created_at = *ts;
            bus.publish(ev).unwrap();
        }

        let after_seq = db.list_events_after_seq(0, 10).unwrap();
        let after_order: Vec<(Option<i64>, String)> = after_seq
            .iter()
            .map(|e| (e.seq, e.topic.clone()))
            .collect();
        assert_eq!(
            after_order,
            vec![
                (Some(1), "clock.ev.0".to_string()),
                (Some(2), "clock.ev.1".to_string()),
                (Some(3), "clock.ev.2".to_string()),
                (Some(4), "clock.ev.3".to_string()),
                (Some(5), "clock.ev.4".to_string()),
            ]
        );

        let for_run = db.list_events_for_run("run-clock", 10).unwrap();
        let run_topics: Vec<&str> = for_run.iter().map(|e| e.topic.as_str()).collect();
        assert_eq!(
            run_topics,
            vec!["clock.ev.0", "clock.ev.1", "clock.ev.2", "clock.ev.3", "clock.ev.4"]
        );

        // list_events returns newest seq first (5..=1) despite backdated timestamps
        let desc = db.list_events(10).unwrap();
        let desc_seqs: Vec<Option<i64>> = desc.iter().map(|e| e.seq).collect();
        assert_eq!(desc_seqs, vec![Some(5), Some(4), Some(3), Some(2), Some(1)]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_toggle_redact_secrets_and_max_hops_takes_effect_immediately() {
        let dir = std::env::temp_dir().join(format!("jarvis-bus-live-cfg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = EventBus::with_redaction(Arc::clone(&db), 2, true);

        let mut durable_rx = bus.subscribe_durable();
        let mut ephemeral_rx = bus.subscribe_ephemeral();

        // 1. Initially max_hops = 2 -> hop 3 is rejected
        let mut hop3 = CorrelationContext::root();
        hop3.hop_count = 3;
        assert!(bus
            .publish(BusEvent::new(
                "hop.test.rejected",
                EventKind::CustomTopic,
                None,
                None,
                None,
                hop3.clone(),
                json!({ "ok": true }),
            ))
            .is_err());

        // Live increase max_hops -> 4 takes effect immediately
        bus.update_guardrails(4, true);
        assert_eq!(bus.max_hops(), 4);
        assert!(bus.redact_secrets());

        bus.publish(BusEvent::new(
            "hop.test.allowed",
            EventKind::CustomTopic,
            None,
            None,
            None,
            hop3,
            json!({ "token": "ghp_1234567890abcdefghijklmnopqrstuvwxyz" }),
        ))
        .expect("hop 3 should pass after live max_hops increase");

        let ev_redacted = durable_rx.try_recv().unwrap();
        assert_ne!(
            ev_redacted.payload["token"].as_str(),
            Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz"),
            "secret must be redacted while redact_secrets is true"
        );

        // Live toggle redact_secrets -> false takes effect immediately for both durable & ephemeral
        bus.set_redact_secrets(false);
        assert!(!bus.redact_secrets());

        bus.publish(BusEvent::new(
            "redact.off.durable",
            EventKind::CustomTopic,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "token": "ghp_1234567890abcdefghijklmnopqrstuvwxyz" }),
        ))
        .unwrap();
        let ev_raw = durable_rx.try_recv().unwrap();
        assert_eq!(
            ev_raw.payload["token"].as_str(),
            Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz")
        );

        bus.publish_ephemeral(BusEvent::new(
            "redact.off.ephemeral",
            EventKind::MessageDelta,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "token": "ghp_1234567890abcdefghijklmnopqrstuvwxyz" }),
        ));
        let eph_raw = ephemeral_rx.try_recv().unwrap();
        assert_eq!(
            eph_raw.payload["token"].as_str(),
            Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz")
        );

        // Live lower max_hops -> 1 immediately rejects hop 2
        bus.set_max_hops(1);
        let mut hop2 = CorrelationContext::root();
        hop2.hop_count = 2;
        assert!(bus
            .publish(BusEvent::new(
                "hop.test.lowered",
                EventKind::CustomTopic,
                None,
                None,
                None,
                hop2,
                json!({}),
            ))
            .is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
