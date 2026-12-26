use crate::state::AgentRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

pub(super) async fn ws_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, rt))
}

async fn handle_ws(socket: WebSocket, rt: Arc<AgentRuntime>) {
    let (mut sender, mut receiver) = socket.split();
    let (mut durable_rx, mut ephemeral_rx) = rt.bus.subscribe_all();

    let forward_task = tokio::spawn(async move {
        let mut durable_closed = false;
        let mut ephemeral_closed = false;

        loop {
            if durable_closed && ephemeral_closed {
                break;
            }
            let event = tokio::select! {
                biased;
                res = durable_rx.recv(), if !durable_closed => match res {
                    Ok(ev) => Some(ev),
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "WebSocket durable EventBus receiver lagged");
                        continue;
                    }
                    Err(RecvError::Closed) => {
                        durable_closed = true;
                        continue;
                    }
                },
                res = ephemeral_rx.recv(), if !ephemeral_closed => match res {
                    Ok(ev) => Some(ev),
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "WebSocket ephemeral EventBus receiver lagged");
                        continue;
                    }
                    Err(RecvError::Closed) => {
                        ephemeral_closed = true;
                        continue;
                    }
                },
            };

            if let Some(event) = event {
                if let Ok(text) = serde_json::to_string(&event) {
                    if sender.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }

    forward_task.abort();
}
