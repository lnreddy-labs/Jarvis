use crate::browser::BrowserStatus;
use crate::runtime::AgentRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use jarvis_core::{BusEvent, CorrelationContext, EventKind};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Shared CDP Browser REST + Live Screencast & Human Input WebSocket Bridge
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct BrowserNewTabRequest {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct BrowserTakeoverRequest {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct BrowserHandbackRequest {
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BrowserPopoutRequest {
    headed: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct BrowserTabOwnerRequest {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    mission_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrowserClientMsg {
    Navigate {
        url: String,
    },
    Reload,
    Back,
    Forward,
    Screenshot,
    Snapshot,
    Resize {
        width: u32,
        height: u32,
        #[serde(default)]
        mobile: bool,
        #[serde(default = "default_device_scale")]
        device_scale_factor: f64,
    },
    ResetViewport,
    InspectPoint {
        x: f64,
        y: f64,
        #[serde(default = "default_inspect_mode")]
        mode: String, // "hover" | "pick"
    },
    Mouse {
        action: String, // "mousePressed" | "mouseReleased" | "mouseMoved"
        x: f64,
        y: f64,
        #[serde(default = "default_mouse_button")]
        button: String,
        #[serde(default = "default_click_count")]
        click_count: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Key {
        action: String, // "keyDown" | "keyUp" | "rawKeyDown"
        key: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key_code: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Text {
        text: String,
    },
}

fn default_mouse_button() -> String {
    "left".to_string()
}

fn default_click_count() -> u32 {
    1
}

fn default_device_scale() -> f64 {
    1.0
}

fn default_inspect_mode() -> String {
    "hover".to_string()
}

pub(super) async fn browser_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.browser.status().await)
}

pub(super) async fn browser_start(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.browser.ensure_running().await {
        Ok(status) => (StatusCode::OK, Json(json!(status))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn browser_stop(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let _ = rt.browser.stop().await;
    Json(rt.browser.status().await)
}

pub(super) async fn browser_tabs(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.browser.list_tabs().await)
}

pub(super) async fn browser_new_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<BrowserNewTabRequest>,
) -> impl IntoResponse {
    if let Err(err) = rt.browser.ensure_running().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }
    match rt.browser.new_tab(req.url.as_deref()).await {
        Ok(tab) => (StatusCode::CREATED, Json(json!(tab))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn browser_activate_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let _ = rt.browser.activate_tab(&id).await;
    Json(rt.browser.status().await)
}

pub(super) async fn browser_close_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let _ = rt.browser.close_tab(&id).await;
    Json(rt.browser.status().await)
}

fn publish_browser_control_changed(
    rt: &AgentRuntime,
    status: &BrowserStatus,
    thread_id: Option<String>,
    agent_id: Option<String>,
) {
    let snap = rt.browser.control_snapshot();
    let _ = rt.bus.publish(BusEvent::new(
        "browser.control_changed",
        EventKind::CustomTopic,
        agent_id.or_else(|| status.handoff_agent_id.clone()),
        thread_id.or_else(|| snap.handoff_thread_id.clone()),
        None,
        CorrelationContext::root(),
        json!({
            "control_owner": status.control_owner,
            "headed": status.headed,
            "handoff_reason": status.handoff_reason,
            "handoff_url": status.handoff_url,
            "handoff_agent_id": status.handoff_agent_id,
            "handoff_thread_id": snap.handoff_thread_id,
            "handoff_note": snap.handoff_note,
            "status": status,
        }),
    ));
}

pub(super) async fn browser_takeover(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<BrowserTakeoverRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let thread_id = req.thread_id.clone();
    let agent_id = req.agent_id.clone();
    rt.browser
        .take_over(req.reason, req.url, req.thread_id, req.agent_id);
    let status = rt.browser.status().await;
    publish_browser_control_changed(&rt, &status, thread_id, agent_id);
    Json(status)
}

pub(super) async fn browser_handback(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<BrowserHandbackRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let prev = rt.browser.control_snapshot();
    rt.browser.hand_back(req.note);
    let status = rt.browser.status().await;
    publish_browser_control_changed(&rt, &status, prev.handoff_thread_id, prev.handoff_agent_id);
    Json(status)
}

pub(super) async fn browser_popout(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<BrowserPopoutRequest>,
) -> impl IntoResponse {
    match rt.browser.set_headed_mode(req.headed).await {
        Ok(status) => {
            publish_browser_control_changed(&rt, &status, None, None);
            (StatusCode::OK, Json(json!(status))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn browser_set_tab_owner(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<BrowserTabOwnerRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    if let Some(agent_id) = req
        .agent_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let label = req
            .label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| agent_id.clone());
        rt.browser
            .claim_tab_for_agent(&id, agent_id, label, req.mission_id);
    } else {
        rt.browser.clear_tab_owner(&id);
    }
    Json(rt.browser.status().await)
}

pub(super) async fn ws_browser_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
    Path(target_id): Path<String>,
) -> impl IntoResponse {
    let ws_url = match rt.browser.get_tab_ws_url(&target_id).await {
        Ok(u) => u,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let (vw, vh) = rt.browser.viewport_size();
    ws.on_upgrade(move |socket| handle_browser_cdp_socket(socket, ws_url, vw, vh))
}

fn format_cdp_remote_arg(arg: &serde_json::Value) -> String {
    if let Some(v) = arg.get("value") {
        if let Some(s) = v.as_str() {
            return s.to_string();
        }
        if !v.is_null() {
            return v.to_string();
        }
    }
    if let Some(desc) = arg.get("description").and_then(|d| d.as_str()) {
        return desc.to_string();
    }
    arg.get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("undefined")
        .to_string()
}

fn truncate_browser_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn build_inspect_point_js(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  const el = document.elementFromPoint({x}, {y});
  if (!el) return null;
  const r = el.getBoundingClientRect();
  const cs = window.getComputedStyle(el);
  const tag = (el.tagName || '').toLowerCase();
  const id = el.id ? String(el.id) : '';
  const cls = typeof el.className === 'string'
    ? el.className.trim().split(/\s+/).filter(Boolean).slice(0, 6)
    : [];
  const makeSelector = (node) => {{
    if (!node || node.nodeType !== 1) return '';
    if (node.id) return '#' + CSS.escape(node.id);
    const parts = [];
    let cur = node;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 4) {{
      let part = cur.tagName.toLowerCase();
      if (cur.id) {{
        parts.unshift('#' + CSS.escape(cur.id));
        break;
      }}
      const cList = typeof cur.className === 'string'
        ? cur.className.trim().split(/\s+/).filter(Boolean).slice(0, 2)
        : [];
      if (cList.length) part += '.' + cList.map((c) => CSS.escape(c)).join('.');
      const parent = cur.parentElement;
      if (parent) {{
        const same = Array.from(parent.children).filter((ch) => ch.tagName === cur.tagName);
        if (same.length > 1) part += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
      }}
      parts.unshift(part);
      cur = parent;
      depth++;
    }}
    return parts.join(' > ');
  }};
  const rawText = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
  const outer = (el.outerHTML || '').replace(/\s+/g, ' ').trim();
  return {{
    tag,
    id,
    classes: cls,
    selector: makeSelector(el),
    role: el.getAttribute('role') || '',
    name: el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('alt') || el.getAttribute('title') || '',
    href: el.getAttribute('href') || '',
    text: rawText.slice(0, 180),
    outerHtml: outer.slice(0, 320),
    rect: {{
      x: Math.round(r.left),
      y: Math.round(r.top),
      width: Math.round(r.width),
      height: Math.round(r.height),
    }},
    styles: {{
      color: cs.color || '',
      background: cs.backgroundColor || '',
      fontSize: cs.fontSize || '',
      display: cs.display || '',
      padding: cs.padding || '',
    }},
  }};
}})()"#
    )
}

async fn handle_browser_cdp_socket(
    client_socket: WebSocket,
    cdp_ws_url: String,
    vw: u32,
    vh: u32,
) {
    use tokio_tungstenite::tungstenite::Message as TgMsg;

    let Ok((cdp_ws, _)) = tokio_tungstenite::connect_async(&cdp_ws_url).await else {
        let mut s = client_socket;
        let _ = s
            .send(Message::Text(
                json!({ "type": "error", "message": "Failed to attach to Chromium CDP target" })
                    .to_string(),
            ))
            .await;
        return;
    };

    let (mut cdp_sink, mut cdp_stream) = cdp_ws.split();
    let (mut ui_sink, mut ui_stream) = client_socket.split();

    let (cdp_tx, mut cdp_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let cur_vw = Arc::new(std::sync::atomic::AtomicU32::new(vw));
    let cur_vh = Arc::new(std::sync::atomic::AtomicU32::new(vh));

    let send_cdp = |tx: &tokio::sync::mpsc::UnboundedSender<String>,
                    id_gen: &Arc<std::sync::atomic::AtomicU64>,
                    method: &str,
                    params: serde_json::Value|
     -> u64 {
        let id = id_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let msg = json!({ "id": id, "method": method, "params": params }).to_string();
        let _ = tx.send(msg);
        id
    };

    // Enable Page, Runtime (console/exceptions), Log, and Network domains
    send_cdp(&cdp_tx, &next_id, "Page.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Runtime.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Log.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Network.enable", json!({}));
    send_cdp(
        &cdp_tx,
        &next_id,
        "Page.startScreencast",
        json!({
            "format": "jpeg",
            "quality": 90,
            "maxWidth": vw,
            "maxHeight": vh,
            "everyNthFrame": 1
        }),
    );
    let initial_shot_id = send_cdp(
        &cdp_tx,
        &next_id,
        "Page.captureScreenshot",
        json!({ "format": "jpeg", "quality": 90 }),
    );
    let history_req_ids = Arc::new(std::sync::Mutex::new(HashMap::<u64, &'static str>::new()));
    let inspect_req_ids = Arc::new(std::sync::Mutex::new(HashMap::<u64, String>::new()));
    let snapshot_req_ids = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<u64>::new()));

    let cdp_writer = tokio::spawn(async move {
        while let Some(msg) = cdp_rx.recv().await {
            if cdp_sink.send(TgMsg::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    let ui_writer = tokio::spawn(async move {
        while let Some(msg) = ui_rx.recv().await {
            if ui_sink.send(Message::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    // Forward CDP events (screencast frames, navigation, console, network, inspect, snapshots) to UI
    let cdp_tx_ack = cdp_tx.clone();
    let ui_tx_ev = ui_tx.clone();
    let id_gen_ack = Arc::clone(&next_id);
    let hist_map_reader = Arc::clone(&history_req_ids);
    let inspect_map_reader = Arc::clone(&inspect_req_ids);
    let snapshot_set_reader = Arc::clone(&snapshot_req_ids);
    let cur_vw_reader = Arc::clone(&cur_vw);
    let cur_vh_reader = Arc::clone(&cur_vh);

    let cdp_reader = tokio::spawn(async move {
        while let Some(Ok(frame)) = cdp_stream.next().await {
            let TgMsg::Text(text) = frame else { continue };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };

            if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
                match method {
                    "Page.screencastFrame" => {
                        let params = val.get("params");
                        if let Some(sid) = params
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|s| s.as_u64())
                        {
                            let ack_id =
                                id_gen_ack.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let _ = cdp_tx_ack.send(
                                json!({
                                    "id": ack_id,
                                    "method": "Page.screencastFrameAck",
                                    "params": { "sessionId": sid }
                                })
                                .to_string(),
                            );
                        }
                        if let Some(data) = params
                            .and_then(|p| p.get("data"))
                            .and_then(|d| d.as_str())
                        {
                            let meta = params.and_then(|p| p.get("metadata"));
                            let active_w = cur_vw_reader.load(std::sync::atomic::Ordering::Relaxed);
                            let active_h = cur_vh_reader.load(std::sync::atomic::Ordering::Relaxed);
                            let width = meta
                                .and_then(|m| m.get("deviceWidth"))
                                .and_then(|v| v.as_f64())
                                .unwrap_or(active_w as f64);
                            let height = meta
                                .and_then(|m| m.get("deviceHeight"))
                                .and_then(|v| v.as_f64())
                                .unwrap_or(active_h as f64);
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "frame",
                                    "data": data,
                                    "width": width,
                                    "height": height,
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Page.frameNavigated" => {
                        let frame_obj = val.get("params").and_then(|p| p.get("frame"));
                        let is_top = frame_obj.and_then(|f| f.get("parentId")).is_none();
                        if is_top {
                            if let Some(url) = frame_obj
                                .and_then(|f| f.get("url"))
                                .and_then(|u| u.as_str())
                            {
                                let _ = ui_tx_ev.send(
                                    json!({ "type": "navigated", "url": url }).to_string(),
                                );
                            }
                        }
                    }
                    "Page.navigatedWithinDocument" => {
                        if let Some(url) = val
                            .get("params")
                            .and_then(|p| p.get("url"))
                            .and_then(|u| u.as_str())
                        {
                            let _ = ui_tx_ev
                                .send(json!({ "type": "navigated", "url": url }).to_string());
                        }
                    }
                    "Runtime.consoleAPICalled" => {
                        if let Some(params) = val.get("params") {
                            let raw_type = params
                                .get("type")
                                .and_then(|t| t.as_str())
                                .unwrap_or("log");
                            let level = match raw_type {
                                "warning" => "warn",
                                "error" | "assert" => "error",
                                "info" => "info",
                                "debug" | "trace" => "debug",
                                _ => "log",
                            };
                            let text_parts: Vec<String> = params
                                .get("args")
                                .and_then(|a| a.as_array())
                                .map(|arr| arr.iter().map(format_cdp_remote_arg).collect())
                                .unwrap_or_default();
                            let msg_text = truncate_browser_str(&text_parts.join(" "), 600);
                            let url = params
                                .get("stackTrace")
                                .and_then(|st| st.get("callFrames"))
                                .and_then(|cf| cf.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|f| f.get("url"))
                                .and_then(|u| u.as_str())
                                .unwrap_or("");
                            let line = params
                                .get("stackTrace")
                                .and_then(|st| st.get("callFrames"))
                                .and_then(|cf| cf.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|f| f.get("lineNumber"))
                                .and_then(|n| n.as_u64());
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": level,
                                    "text": msg_text,
                                    "url": url,
                                    "line": line,
                                    "source": "console",
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Runtime.exceptionThrown" => {
                        if let Some(details) = val
                            .get("params")
                            .and_then(|p| p.get("exceptionDetails"))
                        {
                            let desc = details
                                .get("exception")
                                .and_then(|e| e.get("description"))
                                .and_then(|d| d.as_str())
                                .or_else(|| details.get("text").and_then(|t| t.as_str()))
                                .unwrap_or("Uncaught exception");
                            let url = details.get("url").and_then(|u| u.as_str()).unwrap_or("");
                            let line = details.get("lineNumber").and_then(|n| n.as_u64());
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": "error",
                                    "text": truncate_browser_str(desc, 600),
                                    "url": url,
                                    "line": line,
                                    "source": "exception",
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Log.entryAdded" => {
                        if let Some(entry) = val.get("params").and_then(|p| p.get("entry")) {
                            let raw_level = entry
                                .get("level")
                                .and_then(|l| l.as_str())
                                .unwrap_or("info");
                            let level = match raw_level {
                                "warning" => "warn",
                                "error" => "error",
                                "verbose" => "debug",
                                _ => "info",
                            };
                            let text = entry.get("text").and_then(|t| t.as_str()).unwrap_or("");
                            let url = entry.get("url").and_then(|u| u.as_str()).unwrap_or("");
                            let source = entry
                                .get("source")
                                .and_then(|s| s.as_str())
                                .unwrap_or("browser");
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": level,
                                    "text": truncate_browser_str(text, 600),
                                    "url": url,
                                    "source": source,
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Network.requestWillBeSent" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let req = params.get("request");
                            let method = req
                                .and_then(|r| r.get("method"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("GET");
                            let url = req
                                .and_then(|r| r.get("url"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !req_id.is_empty() && !url.starts_with("data:") {
                                let res_type = params
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Other");
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "start",
                                        "request_id": req_id,
                                        "method": method,
                                        "url": truncate_browser_str(url, 300),
                                        "resource_type": res_type,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    "Network.responseReceived" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let resp = params.get("response");
                            let status = resp
                                .and_then(|r| r.get("status"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let status_text = resp
                                .and_then(|r| r.get("statusText"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let mime = resp
                                .and_then(|r| r.get("mimeType"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let url = resp
                                .and_then(|r| r.get("url"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let res_type = params
                                .get("type")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Other");
                            if !req_id.is_empty() && !url.starts_with("data:") {
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "response",
                                        "request_id": req_id,
                                        "status": status,
                                        "status_text": status_text,
                                        "mime_type": mime,
                                        "url": truncate_browser_str(url, 300),
                                        "resource_type": res_type,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    "Network.loadingFailed" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let err_text = params
                                .get("errorText")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Failed");
                            let canceled = params
                                .get("canceled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if !req_id.is_empty() {
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "failed",
                                        "request_id": req_id,
                                        "error_text": err_text,
                                        "canceled": canceled,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            } else if let Some(resp_id) = val.get("id").and_then(|i| i.as_u64()) {
                // Handle element inspection responses
                let inspect_mode = inspect_map_reader
                    .lock()
                    .ok()
                    .and_then(|mut m| m.remove(&resp_id));
                if let Some(mode) = inspect_mode {
                    let elem = val
                        .get("result")
                        .and_then(|r| r.get("result"))
                        .and_then(|r| r.get("value"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let _ = ui_tx_ev.send(
                        json!({
                            "type": "inspect_result",
                            "mode": mode,
                            "element": elem,
                        })
                        .to_string(),
                    );
                    continue;
                }

                // Handle high-res PNG snapshot vs normal JPEG screencast frame
                let is_snapshot = snapshot_set_reader
                    .lock()
                    .ok()
                    .map(|mut s| s.remove(&resp_id))
                    .unwrap_or(false);

                if let Some(data) = val
                    .get("result")
                    .and_then(|r| r.get("data"))
                    .and_then(|d| d.as_str())
                {
                    let active_w = cur_vw_reader.load(std::sync::atomic::Ordering::Relaxed);
                    let active_h = cur_vh_reader.load(std::sync::atomic::Ordering::Relaxed);
                    if is_snapshot {
                        let _ = ui_tx_ev.send(
                            json!({
                                "type": "snapshot",
                                "data": data,
                                "width": active_w,
                                "height": active_h,
                            })
                            .to_string(),
                        );
                    } else if resp_id == initial_shot_id || !data.is_empty() {
                        let _ = ui_tx_ev.send(
                            json!({
                                "type": "frame",
                                "data": data,
                                "width": active_w,
                                "height": active_h,
                            })
                            .to_string(),
                        );
                    }
                }

                // Handle Back / Forward history lookup response
                let dir_opt = hist_map_reader
                    .lock()
                    .ok()
                    .and_then(|mut m| m.remove(&resp_id));
                if let Some(dir) = dir_opt {
                    if let Some(res) = val.get("result") {
                        let cur_idx = res
                            .get("currentIndex")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        if let Some(entries) = res.get("entries").and_then(|v| v.as_array()) {
                            let target_idx = if dir == "back" {
                                cur_idx - 1
                            } else {
                                cur_idx + 1
                            };
                            if target_idx >= 0 && (target_idx as usize) < entries.len() {
                                if let Some(entry_id) = entries[target_idx as usize]
                                    .get("id")
                                    .and_then(|v| v.as_i64())
                                {
                                    let nav_id = id_gen_ack
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    let _ = cdp_tx_ack.send(
                                        json!({
                                            "id": nav_id,
                                            "method": "Page.navigateToHistoryEntry",
                                            "params": { "entryId": entry_id }
                                        })
                                        .to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    // Forward human input, viewport resize, element inspection & navigation commands into CDP
    while let Some(Ok(msg)) = ui_stream.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(cmd) = serde_json::from_str::<BrowserClientMsg>(&text) else {
                    continue;
                };
                match cmd {
                    BrowserClientMsg::Navigate { url } => {
                        send_cdp(&cdp_tx, &next_id, "Page.navigate", json!({ "url": url }));
                    }
                    BrowserClientMsg::Reload => {
                        send_cdp(&cdp_tx, &next_id, "Page.reload", json!({}));
                    }
                    BrowserClientMsg::Back => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.getNavigationHistory",
                            json!({}),
                        );
                        if let Ok(mut m) = history_req_ids.lock() {
                            m.insert(req_id, "back");
                        }
                    }
                    BrowserClientMsg::Forward => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.getNavigationHistory",
                            json!({}),
                        );
                        if let Ok(mut m) = history_req_ids.lock() {
                            m.insert(req_id, "forward");
                        }
                    }
                    BrowserClientMsg::Screenshot => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                    }
                    BrowserClientMsg::Snapshot => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "png" }),
                        );
                        if let Ok(mut s) = snapshot_req_ids.lock() {
                            s.insert(req_id);
                        }
                    }
                    BrowserClientMsg::Resize {
                        width,
                        height,
                        mobile,
                        device_scale_factor,
                    } => {
                        let w = width.clamp(280, 2560);
                        let h = height.clamp(280, 2000);
                        let dpr = if device_scale_factor.is_finite() && device_scale_factor > 0.0 {
                            device_scale_factor.clamp(1.0, 2.0)
                        } else {
                            1.0
                        };
                        let max_w = ((w as f64 * dpr).round() as u32).clamp(320, 2560);
                        let max_h = ((h as f64 * dpr).round() as u32).clamp(240, 1600);
                        cur_vw.store(w, std::sync::atomic::Ordering::Relaxed);
                        cur_vh.store(h, std::sync::atomic::Ordering::Relaxed);
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setDeviceMetricsOverride",
                            json!({
                                "width": w,
                                "height": h,
                                "deviceScaleFactor": dpr,
                                "mobile": mobile,
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setTouchEmulationEnabled",
                            json!({
                                "enabled": mobile,
                                "maxTouchPoints": if mobile { 5 } else { 1 },
                            }),
                        );
                        send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.startScreencast",
                            json!({
                                "format": "jpeg",
                                "quality": 90,
                                "maxWidth": max_w,
                                "maxHeight": max_h,
                                "everyNthFrame": 1
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                        let _ = ui_tx.send(
                            json!({
                                "type": "resized",
                                "width": w,
                                "height": h,
                                "mobile": mobile,
                            })
                            .to_string(),
                        );
                    }
                    BrowserClientMsg::ResetViewport => {
                        cur_vw.store(vw, std::sync::atomic::Ordering::Relaxed);
                        cur_vh.store(vh, std::sync::atomic::Ordering::Relaxed);
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.clearDeviceMetricsOverride",
                            json!({}),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setTouchEmulationEnabled",
                            json!({ "enabled": false }),
                        );
                        send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.startScreencast",
                            json!({
                                "format": "jpeg",
                                "quality": 90,
                                "maxWidth": vw,
                                "maxHeight": vh,
                                "everyNthFrame": 1
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                        let _ = ui_tx.send(
                            json!({
                                "type": "resized",
                                "width": vw,
                                "height": vh,
                                "mobile": false,
                            })
                            .to_string(),
                        );
                    }
                    BrowserClientMsg::InspectPoint { x, y, mode } => {
                        let expr = build_inspect_point_js(x, y);
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Runtime.evaluate",
                            json!({
                                "expression": expr,
                                "returnByValue": true,
                                "silent": true,
                            }),
                        );
                        if let Ok(mut m) = inspect_req_ids.lock() {
                            m.insert(req_id, mode);
                        }
                    }
                    BrowserClientMsg::Mouse {
                        action,
                        x,
                        y,
                        button,
                        click_count,
                        modifiers,
                    } => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": action,
                                "x": x,
                                "y": y,
                                "button": button,
                                "clickCount": click_count,
                                "modifiers": modifiers
                            }),
                        );
                    }
                    BrowserClientMsg::Wheel {
                        x,
                        y,
                        delta_x,
                        delta_y,
                    } => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseWheel",
                                "x": x,
                                "y": y,
                                "deltaX": delta_x,
                                "deltaY": delta_y
                            }),
                        );
                    }
                    BrowserClientMsg::Key {
                        action,
                        key,
                        code,
                        text,
                        key_code,
                        modifiers,
                    } => {
                        let mut params = json!({
                            "type": action,
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": key_code,
                            "nativeVirtualKeyCode": key_code,
                            "modifiers": modifiers
                        });
                        if let Some(t) = text {
                            params["text"] = json!(t);
                        }
                        send_cdp(&cdp_tx, &next_id, "Input.dispatchKeyEvent", params);
                    }
                    BrowserClientMsg::Text { text } => {
                        send_cdp(&cdp_tx, &next_id, "Input.insertText", json!({ "text": text }));
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    // Stop screencast cleanly when the UI tab disconnects (browser stays alive for agent!)
    send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
    cdp_reader.abort();
    cdp_writer.abort();
    ui_writer.abort();
}

