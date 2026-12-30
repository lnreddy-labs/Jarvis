use crate::browser::BrowserStatus;
use crate::state::AgentRuntime;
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
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    pub isolated: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BrowserIsolationRequest {
    thread_id: String,
    isolated: bool,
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
    #[serde(default)]
    tab_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct BrowserHandbackRequest {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    tab_id: Option<String>,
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
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    is_agent_tab: Option<bool>,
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
    let validated_url = match crate::browser::validate_browser_url(
        req.url.as_deref().unwrap_or("about:blank"),
    ) {
        Ok(u) => u,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    if let Err(err) = rt.browser.ensure_running().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }
    let clean_thread = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    match rt
        .browser
        .new_tab_with_options(
            Some(&validated_url),
            crate::browser::NewTabOptions {
                thread_id: clean_thread,
                agent_id: None,
                label: clean_label,
                mission_id: None,
                is_agent_tab: false,
                isolated: req.isolated,
            },
        )
        .await
    {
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
    tab_id: Option<String>,
    target_control_owner: &str,
) {
    let snap = rt.browser.control_snapshot();
    let resolved_thread = thread_id.or_else(|| snap.handoff_thread_id.clone());
    let resolved_agent = agent_id.or_else(|| status.handoff_agent_id.clone());
    let resolved_tab = tab_id.or_else(|| snap.handoff_tab_id.clone());
    let _ = rt.bus.publish(BusEvent::new(
        "browser.control_changed",
        EventKind::CustomTopic,
        resolved_agent,
        resolved_thread.clone(),
        None,
        CorrelationContext::root(),
        json!({
            "control_owner": status.control_owner,
            "target_control_owner": target_control_owner,
            "headed": status.headed,
            "handoff_reason": status.handoff_reason,
            "handoff_url": status.handoff_url,
            "handoff_agent_id": status.handoff_agent_id,
            "handoff_thread_id": resolved_thread,
            "handoff_tab_id": resolved_tab,
            "tab_id": resolved_tab,
            "handoff_note": snap.handoff_note,
            "handoffs": status.handoffs,
            "tab_control_owners": status.tab_control_owners,
            "status": status,
        }),
    ));
}

pub(super) async fn browser_takeover(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<BrowserTakeoverRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let handoff = rt.browser.take_over_for(
        req.reason,
        req.url,
        req.thread_id,
        req.agent_id,
        req.tab_id,
    );
    let status = rt.browser.status().await;
    publish_browser_control_changed(
        &rt,
        &status,
        handoff.thread_id,
        handoff.agent_id,
        handoff.tab_id,
        "human",
    );
    Json(status)
}

pub(super) async fn browser_handback(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<BrowserHandbackRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let req_thread = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let req_tab = req
        .tab_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let removed = rt
        .browser
        .hand_back_for(req.note, req_thread.as_deref(), req_tab.as_deref());
    let primary_removed = removed.first();
    let event_thread = req_thread.or_else(|| primary_removed.and_then(|h| h.thread_id.clone()));
    let event_agent = primary_removed.and_then(|h| h.agent_id.clone());
    let event_tab = req_tab.or_else(|| primary_removed.and_then(|h| h.tab_id.clone()));
    let status = rt.browser.status().await;
    publish_browser_control_changed(
        &rt,
        &status,
        event_thread,
        event_agent,
        event_tab,
        "agent",
    );
    Json(status)
}

pub(super) async fn browser_popout(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<BrowserPopoutRequest>,
) -> impl IntoResponse {
    match rt.browser.set_headed_mode(req.headed).await {
        Ok(status) => {
            let owner = status.control_owner.clone();
            publish_browser_control_changed(&rt, &status, None, None, None, &owner);
            (StatusCode::OK, Json(json!(status))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn browser_set_isolation(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<BrowserIsolationRequest>,
) -> impl IntoResponse {
    let thread_id = req.thread_id.trim().to_string();
    if thread_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "thread_id is required" })),
        )
            .into_response();
    }
    match rt.browser.set_thread_isolation(&thread_id, req.isolated).await {
        Ok(status) => {
            let owner = status.control_owner.clone();
            publish_browser_control_changed(
                &rt,
                &status,
                Some(thread_id.clone()),
                None,
                None,
                &owner,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "thread_id": thread_id,
                    "isolated": req.isolated,
                    "status": status,
                })),
            )
                .into_response()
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
    let clean_thread = req
        .thread_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_agent = req
        .agent_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_label = req
        .label
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(thread_id) = clean_thread {
        let is_agent = req.is_agent_tab.unwrap_or(clean_agent.is_some());
        rt.browser.claim_tab_for_thread(
            &id,
            thread_id,
            clean_agent,
            clean_label,
            req.mission_id,
            is_agent,
        );
    } else if let Some(agent_id) = clean_agent {
        let label = clean_label.unwrap_or_else(|| agent_id.clone());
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
    let shutdown_rx = rt.subscribe_shutdown();
    ws.on_upgrade(move |socket| handle_browser_cdp_socket(socket, ws_url, vw, vh, shutdown_rx))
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

const CDP_CHANNEL_CAPACITY: usize = 32;
const MAX_PENDING_CDP_REQS: usize = 128;

struct UiOutbound {
    payload: String,
    ack_session_id: Option<u64>,
}

impl UiOutbound {
    fn text(payload: String) -> Self {
        Self {
            payload,
            ack_session_id: None,
        }
    }

    fn with_ack(payload: String, ack_session_id: Option<u64>) -> Self {
        Self {
            payload,
            ack_session_id,
        }
    }
}

fn insert_bounded_map<V>(map: &mut HashMap<u64, V>, key: u64, val: V, max_entries: usize) {
    if max_entries == 0 {
        return;
    }
    while map.len() >= max_entries && !map.contains_key(&key) {
        if let Some(&oldest) = map.keys().min() {
            map.remove(&oldest);
        } else {
            break;
        }
    }
    map.insert(key, val);
}

fn insert_bounded_set(set: &mut std::collections::HashSet<u64>, key: u64, max_entries: usize) {
    if max_entries == 0 {
        return;
    }
    while set.len() >= max_entries && !set.contains(&key) {
        if let Some(&oldest) = set.iter().min() {
            set.remove(&oldest);
        } else {
            break;
        }
    }
    set.insert(key);
}

async fn send_cdp(
    tx: &tokio::sync::mpsc::Sender<String>,
    id_gen: &Arc<std::sync::atomic::AtomicU64>,
    method: &str,
    params: serde_json::Value,
) -> Option<u64> {
    let id = id_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let msg = json!({ "id": id, "method": method, "params": params }).to_string();
    tx.send(msg).await.ok().map(|()| id)
}

async fn handle_browser_cdp_socket(
    client_socket: WebSocket,
    cdp_ws_url: String,
    vw: u32,
    vh: u32,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) {
    use tokio_tungstenite::tungstenite::Message as TgMsg;

    if *shutdown_rx.borrow() {
        let mut s = client_socket;
        let _ = s.send(Message::Close(None)).await;
        return;
    }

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

    let (cdp_tx, mut cdp_rx) = tokio::sync::mpsc::channel::<String>(CDP_CHANNEL_CAPACITY);
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<UiOutbound>(CDP_CHANNEL_CAPACITY);

    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let cur_vw = Arc::new(std::sync::atomic::AtomicU32::new(vw));
    let cur_vh = Arc::new(std::sync::atomic::AtomicU32::new(vh));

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

    let cdp_tx_ui = cdp_tx.clone();
    let id_gen_ui = Arc::clone(&next_id);
    let ui_writer = tokio::spawn(async move {
        while let Some(outbound) = ui_rx.recv().await {
            if ui_sink.send(Message::Text(outbound.payload)).await.is_err() {
                break;
            }
            // Send Page.screencastFrameAck ONLY AFTER ui_sink.send completes,
            // providing true end-to-end CDP backpressure for slow/backgrounded UI tabs.
            if let Some(sid) = outbound.ack_session_id {
                let ack_id = id_gen_ui.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let ack_msg = json!({
                    "id": ack_id,
                    "method": "Page.screencastFrameAck",
                    "params": { "sessionId": sid }
                })
                .to_string();
                if cdp_tx_ui.send(ack_msg).await.is_err() {
                    break;
                }
            }
        }
        let _ = ui_sink.send(Message::Close(None)).await;
        let _ = ui_sink.close().await;
    });

    // Enable Page, Runtime (console/exceptions), Log, and Network domains
    let _ = send_cdp(&cdp_tx, &next_id, "Page.enable", json!({})).await;
    let _ = send_cdp(&cdp_tx, &next_id, "Runtime.enable", json!({})).await;
    let _ = send_cdp(&cdp_tx, &next_id, "Log.enable", json!({})).await;
    let _ = send_cdp(&cdp_tx, &next_id, "Network.enable", json!({})).await;
    let _ = send_cdp(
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
    )
    .await;
    let initial_shot_id = send_cdp(
        &cdp_tx,
        &next_id,
        "Page.captureScreenshot",
        json!({ "format": "jpeg", "quality": 90 }),
    )
    .await
    .unwrap_or(0);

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
        while let Some(frame_res) = cdp_stream.next().await {
            let Ok(frame) = frame_res else {
                break;
            };
            let text = match frame {
                TgMsg::Text(t) => t,
                TgMsg::Close(_) => break,
                _ => continue,
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };

            if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
                match method {
                    "Page.screencastFrame" => {
                        let params = val.get("params");
                        let sid = params
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|s| s.as_u64());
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
                            let payload = json!({
                                "type": "frame",
                                "data": data,
                                "width": width,
                                "height": height,
                            })
                            .to_string();
                            if ui_tx_ev
                                .send(UiOutbound::with_ack(payload, sid))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        } else if let Some(sid) = sid {
                            let ack_id =
                                id_gen_ack.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if cdp_tx_ack
                                .send(
                                    json!({
                                        "id": ack_id,
                                        "method": "Page.screencastFrameAck",
                                        "params": { "sessionId": sid }
                                    })
                                    .to_string(),
                                )
                                .await
                                .is_err()
                            {
                                break;
                            }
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
                                if ui_tx_ev
                                    .send(UiOutbound::text(
                                        json!({ "type": "navigated", "url": url }).to_string(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    "Page.navigatedWithinDocument" => {
                        if let Some(url) = val
                            .get("params")
                            .and_then(|p| p.get("url"))
                            .and_then(|u| u.as_str())
                        {
                            if ui_tx_ev
                                .send(UiOutbound::text(
                                    json!({ "type": "navigated", "url": url }).to_string(),
                                ))
                                .await
                                .is_err()
                            {
                                break;
                            }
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
                            if ui_tx_ev
                                .send(UiOutbound::text(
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
                                ))
                                .await
                                .is_err()
                            {
                                break;
                            }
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
                            if ui_tx_ev
                                .send(UiOutbound::text(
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
                                ))
                                .await
                                .is_err()
                            {
                                break;
                            }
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
                            if ui_tx_ev
                                .send(UiOutbound::text(
                                    json!({
                                        "type": "console",
                                        "level": level,
                                        "text": truncate_browser_str(text, 600),
                                        "url": url,
                                        "source": source,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                ))
                                .await
                                .is_err()
                            {
                                break;
                            }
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
                                if ui_tx_ev
                                    .send(UiOutbound::text(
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
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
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
                                if ui_tx_ev
                                    .send(UiOutbound::text(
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
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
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
                                if ui_tx_ev
                                    .send(UiOutbound::text(
                                        json!({
                                            "type": "network",
                                            "phase": "failed",
                                            "request_id": req_id,
                                            "error_text": err_text,
                                            "canceled": canceled,
                                            "timestamp": chrono::Utc::now().timestamp_millis(),
                                        })
                                        .to_string(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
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
                    if ui_tx_ev
                        .send(UiOutbound::text(
                            json!({
                                "type": "inspect_result",
                                "mode": mode,
                                "element": elem,
                            })
                            .to_string(),
                        ))
                        .await
                        .is_err()
                    {
                        break;
                    }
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
                        if ui_tx_ev
                            .send(UiOutbound::text(
                                json!({
                                    "type": "snapshot",
                                    "data": data,
                                    "width": active_w,
                                    "height": active_h,
                                })
                                .to_string(),
                            ))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    } else if resp_id == initial_shot_id || !data.is_empty() {
                        if ui_tx_ev
                            .send(UiOutbound::text(
                                json!({
                                    "type": "frame",
                                    "data": data,
                                    "width": active_w,
                                    "height": active_h,
                                })
                                .to_string(),
                            ))
                            .await
                            .is_err()
                        {
                            break;
                        }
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
                                    if cdp_tx_ack
                                        .send(
                                            json!({
                                                "id": nav_id,
                                                "method": "Page.navigateToHistoryEntry",
                                                "params": { "entryId": entry_id }
                                            })
                                            .to_string(),
                                        )
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    enum SocketExit {
        UiDisconnected,
        CdpReaderEnded,
        UiWriterEnded,
        CdpWriterEnded,
        DaemonShutdown,
    }

    tokio::pin!(cdp_reader);
    tokio::pin!(ui_writer);
    tokio::pin!(cdp_writer);

    // Forward human input, viewport resize, element inspection & navigation commands into CDP
    // while racing against CDP/UI writer health so CDP crash immediately closes client WS.
    let exit_reason = loop {
        tokio::select! {
            msg_opt = ui_stream.next() => {
                let Some(Ok(msg)) = msg_opt else {
                    break SocketExit::UiDisconnected;
                };
                match msg {
                    Message::Text(text) => {
                        let Ok(cmd) = serde_json::from_str::<BrowserClientMsg>(&text) else {
                            continue;
                        };
                        match cmd {
                            BrowserClientMsg::Navigate { url } => {
                                match crate::browser::validate_browser_url(&url) {
                                    Ok(safe_url) => {
                                        let _ = send_cdp(
                                            &cdp_tx,
                                            &next_id,
                                            "Page.navigate",
                                            json!({ "url": safe_url }),
                                        )
                                        .await;
                                    }
                                    Err(err) => {
                                        let _ = ui_tx
                                            .send(UiOutbound::text(
                                                json!({
                                                    "type": "error",
                                                    "message": err.to_string(),
                                                })
                                                .to_string(),
                                            ))
                                            .await;
                                    }
                                }
                            }
                            BrowserClientMsg::Reload => {
                                let _ = send_cdp(&cdp_tx, &next_id, "Page.reload", json!({})).await;
                            }
                            BrowserClientMsg::Back => {
                                if let Some(req_id) = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.getNavigationHistory",
                                    json!({}),
                                )
                                .await
                                {
                                    if let Ok(mut m) = history_req_ids.lock() {
                                        insert_bounded_map(&mut m, req_id, "back", MAX_PENDING_CDP_REQS);
                                    }
                                }
                            }
                            BrowserClientMsg::Forward => {
                                if let Some(req_id) = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.getNavigationHistory",
                                    json!({}),
                                )
                                .await
                                {
                                    if let Ok(mut m) = history_req_ids.lock() {
                                        insert_bounded_map(&mut m, req_id, "forward", MAX_PENDING_CDP_REQS);
                                    }
                                }
                            }
                            BrowserClientMsg::Screenshot => {
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.captureScreenshot",
                                    json!({ "format": "jpeg", "quality": 90 }),
                                )
                                .await;
                            }
                            BrowserClientMsg::Snapshot => {
                                if let Some(req_id) = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.captureScreenshot",
                                    json!({ "format": "png" }),
                                )
                                .await
                                {
                                    if let Ok(mut s) = snapshot_req_ids.lock() {
                                        insert_bounded_set(&mut s, req_id, MAX_PENDING_CDP_REQS);
                                    }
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
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Emulation.setDeviceMetricsOverride",
                                    json!({
                                        "width": w,
                                        "height": h,
                                        "deviceScaleFactor": dpr,
                                        "mobile": mobile,
                                    }),
                                )
                                .await;
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Emulation.setTouchEmulationEnabled",
                                    json!({
                                        "enabled": mobile,
                                        "maxTouchPoints": if mobile { 5 } else { 1 },
                                    }),
                                )
                                .await;
                                let _ = send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({})).await;
                                let _ = send_cdp(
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
                                )
                                .await;
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.captureScreenshot",
                                    json!({ "format": "jpeg", "quality": 90 }),
                                )
                                .await;
                                let _ = ui_tx
                                    .send(UiOutbound::text(
                                        json!({
                                            "type": "resized",
                                            "width": w,
                                            "height": h,
                                            "mobile": mobile,
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                            BrowserClientMsg::ResetViewport => {
                                cur_vw.store(vw, std::sync::atomic::Ordering::Relaxed);
                                cur_vh.store(vh, std::sync::atomic::Ordering::Relaxed);
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Emulation.clearDeviceMetricsOverride",
                                    json!({}),
                                )
                                .await;
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Emulation.setTouchEmulationEnabled",
                                    json!({ "enabled": false }),
                                )
                                .await;
                                let _ = send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({})).await;
                                let _ = send_cdp(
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
                                )
                                .await;
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Page.captureScreenshot",
                                    json!({ "format": "jpeg", "quality": 90 }),
                                )
                                .await;
                                let _ = ui_tx
                                    .send(UiOutbound::text(
                                        json!({
                                            "type": "resized",
                                            "width": vw,
                                            "height": vh,
                                            "mobile": false,
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                            BrowserClientMsg::InspectPoint { x, y, mode } => {
                                let expr = build_inspect_point_js(x, y);
                                if let Some(req_id) = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Runtime.evaluate",
                                    json!({
                                        "expression": expr,
                                        "returnByValue": true,
                                        "silent": true,
                                    }),
                                )
                                .await
                                {
                                    if let Ok(mut m) = inspect_req_ids.lock() {
                                        insert_bounded_map(&mut m, req_id, mode, MAX_PENDING_CDP_REQS);
                                    }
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
                                let _ = send_cdp(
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
                                )
                                .await;
                            }
                            BrowserClientMsg::Wheel {
                                x,
                                y,
                                delta_x,
                                delta_y,
                            } => {
                                let _ = send_cdp(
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
                                )
                                .await;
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
                                let _ = send_cdp(&cdp_tx, &next_id, "Input.dispatchKeyEvent", params).await;
                            }
                            BrowserClientMsg::Text { text } => {
                                let _ = send_cdp(
                                    &cdp_tx,
                                    &next_id,
                                    "Input.insertText",
                                    json!({ "text": text }),
                                )
                                .await;
                            }
                        }
                    }
                    Message::Close(_) => break SocketExit::UiDisconnected,
                    _ => {}
                }
            }
            _ = &mut cdp_reader => {
                break SocketExit::CdpReaderEnded;
            }
            _ = &mut ui_writer => {
                break SocketExit::UiWriterEnded;
            }
            _ = &mut cdp_writer => {
                break SocketExit::CdpWriterEnded;
            }
            _ = shutdown_rx.changed() => {
                break SocketExit::DaemonShutdown;
            }
        }
    };

    match exit_reason {
        SocketExit::UiDisconnected => {
            cdp_reader.abort();
            ui_writer.abort();
            let _ = cdp_reader.await;
            let _ = ui_writer.await;
            drop(ui_tx);
            // Stop screencast cleanly and flush within 500ms when the UI disconnects (browser stays alive for agent!)
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({})),
            )
            .await;
            drop(cdp_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(500), &mut cdp_writer)
                .await
                .is_err()
            {
                cdp_writer.abort();
            }
        }
        SocketExit::UiWriterEnded => {
            cdp_reader.abort();
            let _ = cdp_reader.await;
            drop(ui_tx);
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({})),
            )
            .await;
            drop(cdp_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(500), &mut cdp_writer)
                .await
                .is_err()
            {
                cdp_writer.abort();
            }
        }
        SocketExit::CdpReaderEnded => {
            // CDP target crashed/closed: close UI WebSocket immediately
            drop(ui_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(150), &mut ui_writer)
                .await
                .is_err()
            {
                ui_writer.abort();
            }
            drop(cdp_tx);
            cdp_writer.abort();
        }
        SocketExit::CdpWriterEnded => {
            cdp_reader.abort();
            let _ = cdp_reader.await;
            drop(ui_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(150), &mut ui_writer)
                .await
                .is_err()
            {
                ui_writer.abort();
            }
            drop(cdp_tx);
        }
        SocketExit::DaemonShutdown => {
            cdp_reader.abort();
            let _ = cdp_reader.await;
            drop(ui_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(250), &mut ui_writer)
                .await
                .is_err()
            {
                ui_writer.abort();
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({})),
            )
            .await;
            drop(cdp_tx);
            if tokio::time::timeout(std::time::Duration::from_millis(250), &mut cdp_writer)
                .await
                .is_err()
            {
                cdp_writer.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message as TgMsg;

    async fn spawn_bridge_server(cdp_ws_url: String) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let app = Router::new().route(
            "/ws",
            get(move |ws: WebSocketUpgrade| {
                let target = cdp_ws_url.clone();
                let rx = shutdown_rx.clone();
                async move {
                    ws.on_upgrade(move |socket| {
                        handle_browser_cdp_socket(socket, target, 1280, 840, rx)
                    })
                }
            }),
        );
        let handle = tokio::spawn(async move {
            let _keep_tx = _shutdown_tx;
            let _ = axum::serve(listener, app).await;
        });
        (format!("ws://{addr}/ws"), handle)
    }

    #[test]
    fn bounded_pending_request_tables_cap_at_128_entries() {
        let mut map = HashMap::<u64, &'static str>::new();
        let mut set = std::collections::HashSet::<u64>::new();
        for id in 1..=200u64 {
            insert_bounded_map(&mut map, id, "back", MAX_PENDING_CDP_REQS);
            insert_bounded_set(&mut set, id, MAX_PENDING_CDP_REQS);
        }
        assert_eq!(map.len(), MAX_PENDING_CDP_REQS);
        assert_eq!(set.len(), MAX_PENDING_CDP_REQS);
        assert!(!map.contains_key(&1));
        assert!(map.contains_key(&200));
        assert!(!set.contains(&1));
        assert!(set.contains(&200));
    }

    #[tokio::test]
    async fn cdp_socket_backpressures_screencast_ack_validates_navigate_and_flushes_stop_screencast()
    {
        let cdp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdp_addr = cdp_listener.local_addr().unwrap();
        let cdp_url = format!("ws://{cdp_addr}/devtools/page/test");

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<u64>();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<bool>();
        let (nav_urls_tx, nav_urls_rx) = tokio::sync::oneshot::channel::<Vec<String>>();

        let mock_cdp = tokio::spawn(async move {
            let (tcp, _) = cdp_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();

            // Consume initial setup messages until Page.startScreencast is received
            while let Some(Ok(msg)) = ws.next().await {
                if let TgMsg::Text(txt) = msg {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                        if val.get("method").and_then(|m| m.as_str())
                            == Some("Page.startScreencast")
                        {
                            break;
                        }
                    }
                }
            }

            // Emit one screencast frame with sessionId=77
            let frame_ev = json!({
                "method": "Page.screencastFrame",
                "params": {
                    "data": "ZmFrZS1qcGVn",
                    "sessionId": 77,
                    "metadata": { "deviceWidth": 1280, "deviceHeight": 840 }
                }
            })
            .to_string();
            ws.send(TgMsg::Text(frame_ev)).await.unwrap();

            let mut ack_tx = Some(ack_tx);
            let mut stop_tx = Some(stop_tx);
            let mut nav_urls = Vec::new();

            while let Some(Ok(msg)) = ws.next().await {
                let TgMsg::Text(txt) = msg else {
                    if matches!(msg, TgMsg::Close(_)) {
                        break;
                    }
                    continue;
                };
                let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
                    continue;
                };
                match val.get("method").and_then(|m| m.as_str()) {
                    Some("Page.screencastFrameAck") => {
                        if let Some(sid) = val
                            .pointer("/params/sessionId")
                            .and_then(|s| s.as_u64())
                        {
                            if let Some(tx) = ack_tx.take() {
                                let _ = tx.send(sid);
                            }
                        }
                    }
                    Some("Page.navigate") => {
                        if let Some(u) = val.pointer("/params/url").and_then(|u| u.as_str()) {
                            nav_urls.push(u.to_string());
                        }
                    }
                    Some("Page.stopScreencast") => {
                        if let Some(tx) = stop_tx.take() {
                            let _ = tx.send(true);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            let _ = nav_urls_tx.send(nav_urls);
        });

        let (bridge_url, bridge_task) = spawn_bridge_server(cdp_url).await;
        let (mut ui_ws, _) = tokio_tungstenite::connect_async(&bridge_url).await.unwrap();

        // 1. UI receives the screencast frame
        let ui_msg = tokio::time::timeout(Duration::from_secs(3), ui_ws.next())
            .await
            .expect("UI receives frame promptly")
            .unwrap()
            .unwrap();
        let ui_val: serde_json::Value = match ui_msg {
            TgMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected text frame, got {other:?}"),
        };
        assert_eq!(ui_val["type"], "frame");
        assert_eq!(ui_val["data"], "ZmFrZS1qcGVn");

        // 2. Mock CDP receives Page.screencastFrameAck(77) after ui_sink.send completed
        let ack_sid = tokio::time::timeout(Duration::from_secs(2), ack_rx)
            .await
            .expect("screencastFrameAck delivered")
            .unwrap();
        assert_eq!(ack_sid, 77);

        // 3. Disallowed Navigate URLs are rejected locally with UI error (not sent to CDP)
        ui_ws
            .send(TgMsg::Text(
                json!({ "type": "navigate", "url": "file:///etc/passwd" }).to_string(),
            ))
            .await
            .unwrap();
        let err_msg = tokio::time::timeout(Duration::from_secs(2), ui_ws.next())
            .await
            .expect("UI receives error for file:// navigate")
            .unwrap()
            .unwrap();
        let err_val: serde_json::Value = match err_msg {
            TgMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected error text, got {other:?}"),
        };
        assert_eq!(err_val["type"], "error");

        // Safe Navigate URL is forwarded to CDP
        ui_ws
            .send(TgMsg::Text(
                json!({ "type": "navigate", "url": "https://example.com" }).to_string(),
            ))
            .await
            .unwrap();

        // 4. Closing UI WS flushes Page.stopScreencast to CDP within 500ms
        let _ = ui_ws.close(None).await;
        drop(ui_ws);

        let stopped = tokio::time::timeout(Duration::from_secs(2), stop_rx)
            .await
            .expect("Page.stopScreencast must be flushed on UI disconnect")
            .unwrap();
        assert!(stopped);

        let nav_urls = tokio::time::timeout(Duration::from_secs(2), nav_urls_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(nav_urls, vec!["https://example.com".to_string()]);

        let _ = mock_cdp.await;
        bridge_task.abort();
    }

    #[tokio::test]
    async fn cdp_socket_closes_ui_ws_immediately_when_mock_cdp_exits() {
        let cdp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdp_addr = cdp_listener.local_addr().unwrap();
        let cdp_url = format!("ws://{cdp_addr}/devtools/page/crash");

        let mock_cdp = tokio::spawn(async move {
            let (tcp, _) = cdp_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            // Wait for initial Page.enable then immediately close/crash the CDP socket
            let _ = ws.next().await;
            let _ = ws.close(None).await;
            drop(ws);
        });

        let (bridge_url, bridge_task) = spawn_bridge_server(cdp_url).await;
        let (mut ui_ws, _) = tokio_tungstenite::connect_async(&bridge_url).await.unwrap();

        // Client WS must observe Close or EOF immediately without hanging
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(msg_res) = ui_ws.next().await {
                match msg_res {
                    Ok(TgMsg::Close(_)) | Err(_) => return true,
                    Ok(_) => continue,
                }
            }
            true
        })
        .await
        .expect("UI WebSocket must close promptly when CDP target exits");
        assert!(closed);

        let _ = mock_cdp.await;
        bridge_task.abort();
    }
}

