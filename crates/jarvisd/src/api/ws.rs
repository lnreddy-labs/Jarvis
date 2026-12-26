use crate::state::AgentRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, MissedTickBehavior};

const WS_REPLAY_BATCH_SIZE: usize = 256;
const WS_MAX_REPLAY_EVENTS: usize = 2000;
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Default, Deserialize)]
pub(super) struct WsQuery {
    #[serde(default)]
    pub after_seq: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
struct WsLoopConfig {
    max_replay_events: usize,
    ping_interval: Duration,
    send_timeout: Duration,
}

impl Default for WsLoopConfig {
    fn default() -> Self {
        Self {
            max_replay_events: WS_MAX_REPLAY_EVENTS,
            ping_interval: WS_PING_INTERVAL,
            send_timeout: WS_SEND_TIMEOUT,
        }
    }
}

enum ReplayOutcome {
    CaughtUp,
    CapExceeded,
    Disconnected,
}

pub(super) async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(query): Query<WsQuery>,
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| {
        handle_ws_with_config(socket, rt, query.after_seq, WsLoopConfig::default())
    })
}

async fn send_ws_message(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: Message,
    timeout: Duration,
) -> bool {
    matches!(tokio::time::timeout(timeout, sender.send(msg)).await, Ok(Ok(())))
}

async fn replay_durable_since(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    rt: &Arc<AgentRuntime>,
    last_durable_seq: &mut i64,
    max_replay_events: usize,
    send_timeout: Duration,
) -> ReplayOutcome {
    let mut replayed: usize = 0;

    while replayed < max_replay_events {
        let batch_limit = WS_REPLAY_BATCH_SIZE.min(max_replay_events - replayed);
        let cursor = *last_durable_seq;
        let batch = match rt
            .db
            .read_blocking(move |db| db.list_events_after_seq(cursor, batch_limit))
            .await
        {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(%err, cursor, "Failed querying durable events for WebSocket replay");
                return ReplayOutcome::CaughtUp;
            }
        };

        if batch.is_empty() {
            return ReplayOutcome::CaughtUp;
        }

        let batch_len = batch.len();
        for ev in batch {
            if let Some(seq) = ev.seq {
                if seq <= *last_durable_seq {
                    continue;
                }
                *last_durable_seq = seq;
            }
            if let Ok(text) = serde_json::to_string(&ev) {
                if !send_ws_message(sender, Message::Text(text), send_timeout).await {
                    return ReplayOutcome::Disconnected;
                }
            }
            replayed += 1;
        }

        if batch_len < batch_limit {
            return ReplayOutcome::CaughtUp;
        }
    }

    // Check whether additional durable events remain beyond the bounded replay cap.
    let cursor = *last_durable_seq;
    let has_more = rt
        .db
        .read_blocking(move |db| db.list_events_after_seq(cursor, 1))
        .await
        .map(|v| !v.is_empty())
        .unwrap_or(false);

    if has_more {
        ReplayOutcome::CapExceeded
    } else {
        ReplayOutcome::CaughtUp
    }
}

async fn handle_ws_with_config(
    socket: WebSocket,
    rt: Arc<AgentRuntime>,
    after_seq: Option<i64>,
    cfg: WsLoopConfig,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut shutdown_rx = rt.subscribe_shutdown();

    if *shutdown_rx.borrow() {
        let _ = send_ws_message(&mut sender, Message::Close(None), cfg.send_timeout).await;
        return;
    }

    // Snapshot latest persisted seq BEFORE subscribing when no explicit `after_seq` was requested
    // so a subsequent lag catch-up starts from connection time without replaying stale history.
    let pre_subscribe_latest_seq = if after_seq.is_none() {
        rt.db.latest_event_seq().unwrap_or(0)
    } else {
        0
    };

    // Subscribe to live channels BEFORE querying SQLite so events committed during replay are
    // buffered in `durable_rx` and deduplicated by `last_durable_seq` (zero-gap handoff).
    let (mut durable_rx, mut ephemeral_rx) = rt.bus.subscribe_all();
    let mut last_durable_seq = after_seq.map(|s| s.max(0)).unwrap_or(pre_subscribe_latest_seq);

    if after_seq.is_some() {
        match replay_durable_since(
            &mut sender,
            &rt,
            &mut last_durable_seq,
            cfg.max_replay_events,
            cfg.send_timeout,
        )
        .await
        {
            ReplayOutcome::CaughtUp => {}
            ReplayOutcome::CapExceeded => {
                let latest_seq = rt.db.latest_event_seq().unwrap_or(last_durable_seq);
                let skipped = latest_seq.saturating_sub(last_durable_seq).max(1) as u64;
                last_durable_seq = latest_seq;
                let frame = json!({
                    "kind": "stream_lagged",
                    "skipped": skipped,
                    "seq": latest_seq,
                })
                .to_string();
                if !send_ws_message(&mut sender, Message::Text(frame), cfg.send_timeout).await {
                    return;
                }
            }
            ReplayOutcome::Disconnected => return,
        }
    }

    let mut durable_closed = false;
    let mut ephemeral_closed = false;
    let mut ping_ticker = tokio::time::interval_at(
        Instant::now() + cfg.ping_interval,
        cfg.ping_interval,
    );
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow() {
            let _ = send_ws_message(&mut sender, Message::Close(None), cfg.send_timeout).await;
            break;
        }
        if durable_closed && ephemeral_closed {
            let _ = send_ws_message(&mut sender, Message::Close(None), cfg.send_timeout).await;
            break;
        }

        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                let _ = send_ws_message(&mut sender, Message::Close(None), cfg.send_timeout).await;
                break;
            }
            res = durable_rx.recv(), if !durable_closed => match res {
                Ok(ev) => {
                    if let Some(seq) = ev.seq {
                        if seq <= last_durable_seq {
                            continue;
                        }
                        last_durable_seq = seq;
                    }
                    if let Ok(text) = serde_json::to_string(&ev) {
                        if !send_ws_message(&mut sender, Message::Text(text), cfg.send_timeout).await {
                            break;
                        }
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        skipped,
                        last_durable_seq,
                        "WebSocket durable EventBus receiver lagged; attempting forward catch-up"
                    );
                    match replay_durable_since(
                        &mut sender,
                        &rt,
                        &mut last_durable_seq,
                        cfg.max_replay_events,
                        cfg.send_timeout,
                    )
                    .await
                    {
                        ReplayOutcome::CaughtUp => {}
                        ReplayOutcome::CapExceeded => {
                            let latest_seq = rt.db.latest_event_seq().unwrap_or(last_durable_seq);
                            last_durable_seq = latest_seq;
                            let frame = json!({
                                "kind": "stream_lagged",
                                "skipped": skipped,
                                "seq": latest_seq,
                            })
                            .to_string();
                            if !send_ws_message(&mut sender, Message::Text(frame), cfg.send_timeout).await {
                                break;
                            }
                        }
                        ReplayOutcome::Disconnected => break,
                    }
                }
                Err(RecvError::Closed) => {
                    durable_closed = true;
                }
            },
            res = ephemeral_rx.recv(), if !ephemeral_closed => match res {
                Ok(ev) => {
                    if let Ok(text) = serde_json::to_string(&ev) {
                        if !send_ws_message(&mut sender, Message::Text(text), cfg.send_timeout).await {
                            break;
                        }
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "WebSocket ephemeral EventBus receiver lagged");
                }
                Err(RecvError::Closed) => {
                    ephemeral_closed = true;
                }
            },
            msg_opt = receiver.next() => {
                match msg_opt {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if !send_ws_message(&mut sender, Message::Pong(payload), cfg.send_timeout).await {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
            _ = ping_ticker.tick() => {
                if !send_ws_message(&mut sender, Message::Ping(Vec::new()), cfg.send_timeout).await {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use anyhow::Result;
    use async_trait::async_trait;
    use axum::routing::get;
    use axum::Router;
    use jarvis_core::{
        BusEvent, CorrelationContext, EventKind, HarnessCapabilities, HarnessToolSummary,
        JarvisConfig,
    };
    use std::path::Path;
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, watch};
    use tokio_tungstenite::tungstenite::Message as TgMsg;
    use uuid::Uuid;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "noop"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    fn build_test_runtime(
        shutdown_rx: watch::Receiver<bool>,
    ) -> (Arc<AgentRuntime>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-ws-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(Path::new(":memory:")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 8));
        let mcp = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let rt = Arc::new(
            AgentRuntime::new(
                JarvisConfig::default(),
                db,
                bus,
                Arc::new(NoopHarness),
                mcp,
                kb,
                Vec::new(),
            )
            .with_shutdown_rx(shutdown_rx),
        );
        (rt, dir)
    }

    fn publish_durable(rt: &AgentRuntime, n: i64) {
        rt.bus
            .publish(BusEvent::new(
                format!("ws.test.{n}"),
                EventKind::CustomTopic,
                Some("jarvis".to_string()),
                None,
                None,
                CorrelationContext::root(),
                json!({ "idx": n }),
            ))
            .expect("publish durable event");
    }

    async fn spawn_ws_server(
        rt: Arc<AgentRuntime>,
        cfg: WsLoopConfig,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/ws",
                get(
                    move |ws: WebSocketUpgrade,
                          Query(query): Query<WsQuery>,
                          State(state): State<Arc<AgentRuntime>>| async move {
                        ws.on_upgrade(move |socket| {
                            handle_ws_with_config(socket, state, query.after_seq, cfg)
                        })
                    },
                ),
            )
            .with_state(rt);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("ws://{addr}/ws"), handle)
    }

    #[tokio::test]
    async fn ws_after_seq_replays_missed_durable_events_and_streams_live_without_duplicates() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let (rt, dir) = build_test_runtime(shutdown_rx);

        // Publish 5 events before connecting (seq 1..=5)
        for i in 1..=5 {
            publish_durable(&rt, i);
        }

        let (ws_base, server) = spawn_ws_server(Arc::clone(&rt), WsLoopConfig::default()).await;
        let (mut client, _) =
            tokio_tungstenite::connect_async(format!("{ws_base}?after_seq=2"))
                .await
                .expect("connect /ws?after_seq=2");

        // Publish 2 live events (seq 6..=7) right after connect
        publish_durable(&rt, 6);
        publish_durable(&rt, 7);

        let mut received_seqs = Vec::new();
        for _ in 0..5 {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.next())
                .await
                .expect("receive event in time")
                .expect("stream open")
                .expect("ws ok");
            let TgMsg::Text(txt) = msg else {
                panic!("expected text frame, got {msg:?}");
            };
            let ev: BusEvent = serde_json::from_str(&txt).expect("valid BusEvent JSON");
            received_seqs.push(ev.seq.expect("durable event has seq"));
        }

        assert_eq!(received_seqs, vec![3, 4, 5, 6, 7]);

        // Ensure no duplicate extra event arrives
        let extra = tokio::time::timeout(Duration::from_millis(120), client.next()).await;
        assert!(extra.is_err(), "no duplicate events should be delivered");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_durable_lag_emits_stream_lagged_frame_when_gap_exceeds_replay_cap() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let (rt, dir) = build_test_runtime(shutdown_rx);

        // Configure small replay cap (10) so overflowing the 2048-slot durable channel triggers stream_lagged.
        let cfg = WsLoopConfig {
            max_replay_events: 10,
            ping_interval: Duration::from_secs(60),
            send_timeout: Duration::from_secs(5),
        };
        let (ws_base, server) = spawn_ws_server(Arc::clone(&rt), cfg).await;
        let (mut client, _) = tokio_tungstenite::connect_async(&ws_base)
            .await
            .expect("connect /ws");

        // Publish one initial event and wait for client to receive it so handler is inside select loop.
        publish_durable(&rt, 1);
        let first = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("first event")
            .expect("some")
            .expect("ok");
        assert!(matches!(first, TgMsg::Text(_)));

        // Synchronously burst >2048 durable events without yielding so durable_rx lags deterministically.
        for i in 2..=2105 {
            publish_durable(&rt, i);
        }

        let mut saw_stream_lagged = false;
        let deadline = tokio::time::sleep(Duration::from_secs(5));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                maybe_msg = client.next() => {
                    let Some(Ok(TgMsg::Text(txt))) = maybe_msg else {
                        break;
                    };
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                        if val.get("kind").and_then(|k| k.as_str()) == Some("stream_lagged") {
                            assert!(
                                val.get("skipped").and_then(|s| s.as_u64()).unwrap_or(0) > 0,
                                "stream_lagged must report positive skipped count"
                            );
                            saw_stream_lagged = true;
                            break;
                        }
                    }
                }
            }
        }

        assert!(
            saw_stream_lagged,
            "expected synthetic stream_lagged frame when durable lag exceeds replay cap"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_closes_cleanly_on_daemon_shutdown_signal() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (rt, dir) = build_test_runtime(shutdown_rx);

        let (ws_base, server) = spawn_ws_server(Arc::clone(&rt), WsLoopConfig::default()).await;
        let (mut client, _) = tokio_tungstenite::connect_async(&ws_base)
            .await
            .expect("connect /ws");

        // Trigger daemon shutdown
        let _ = shutdown_tx.send(true);

        let closed_cleanly = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(msg_res) = client.next().await {
                match msg_res {
                    Ok(TgMsg::Close(_)) => return true,
                    Ok(_) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
        .await
        .expect("WS must close promptly on shutdown");

        assert!(closed_cleanly, "/ws must send Close frame on daemon shutdown");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_durable_lag_catches_up_within_replay_cap_without_drops_or_duplicates() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let (rt, dir) = build_test_runtime(shutdown_rx);

        // Allow replaying up to 2500 events so a 2070-event burst catches up completely from SQLite.
        let cfg = WsLoopConfig {
            max_replay_events: 2500,
            ping_interval: Duration::from_secs(60),
            send_timeout: Duration::from_secs(5),
        };
        let (ws_base, server) = spawn_ws_server(Arc::clone(&rt), cfg).await;
        let (mut client, _) = tokio_tungstenite::connect_async(&ws_base)
            .await
            .expect("connect /ws");

        publish_durable(&rt, 1);
        let first = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("first event")
            .expect("some")
            .expect("ok");
        let TgMsg::Text(first_txt) = first else {
            panic!("expected text");
        };
        let first_ev: BusEvent = serde_json::from_str(&first_txt).expect("valid BusEvent");
        assert_eq!(first_ev.seq, Some(1));

        // Burst 2070 events synchronously (> 2048 channel cap) to force RecvError::Lagged
        const TOTAL: i64 = 2071;
        for i in 2..=TOTAL {
            publish_durable(&rt, i);
        }

        let mut expected_seq = 2i64;
        while expected_seq <= TOTAL {
            let msg = tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .expect("event in time")
                .expect("stream open")
                .expect("ws ok");
            let TgMsg::Text(txt) = msg else {
                continue;
            };
            let ev: BusEvent = serde_json::from_str(&txt).expect("valid BusEvent JSON");
            assert_eq!(
                ev.seq,
                Some(expected_seq),
                "expected contiguous seq without gaps or duplicates"
            );
            expected_seq += 1;
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
