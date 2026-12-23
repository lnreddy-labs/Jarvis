use crate::runtime::AgentRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;

pub(super) async fn ws_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, rt))
}

async fn handle_ws(socket: WebSocket, rt: Arc<AgentRuntime>) {
    let (mut sender, mut receiver) = socket.split();
    let mut bus_rx = rt.bus.subscribe();

    let forward_task = tokio::spawn(async move {
        while let Ok(event) = bus_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&event) {
                if sender.send(Message::Text(text)).await.is_err() {
                    break;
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
