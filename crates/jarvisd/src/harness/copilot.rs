use crate::harness::{
    is_local_byok, resolve_byok_credentials, AgentHarness, HarnessAdvisoryJudge,
    HarnessAuthStatus, HarnessContextUsageEvent, HarnessEvent, HarnessToolExecution,
    HarnessTurnRequest, HarnessTurnResult, HarnessUsageEvent,
};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use jarvis_core::config::CopilotSidecarConfig;
use jarvis_core::{
    AccountQuotaResponse, AccountQuotaSnapshotRecord, HarnessCapabilities, HarnessToolSummary,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use uuid::Uuid;

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;
type RequestStreamMap = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<HarnessEvent>>>>;
type SessionStreamMap =
    Arc<Mutex<HashMap<String, (String, mpsc::UnboundedSender<HarnessEvent>)>>>;
type TurnWatchdogMap = Arc<Mutex<HashMap<String, TurnWatchdogState>>>;

#[derive(Clone)]
pub(crate) struct TurnWatchdogState {
    pub(crate) last_activity_ms: Arc<AtomicU64>,
    pub(crate) open_human_gates: Arc<AtomicUsize>,
}

impl TurnWatchdogState {
    pub(crate) fn new() -> Self {
        Self {
            last_activity_ms: Arc::new(AtomicU64::new(now_epoch_ms())),
            open_human_gates: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn touch(&self) {
        self.last_activity_ms
            .store(now_epoch_ms(), Ordering::Release);
    }

    pub(crate) fn open_gate(&self) {
        self.touch();
        self.open_human_gates.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn close_gate(&self) {
        self.touch();
        let mut cur = self.open_human_gates.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(1);
            match self.open_human_gates.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn remove_session_stream_if_rpc(
    session_streams: &SessionStreamMap,
    session_id: &str,
    rpc_id: &str,
) {
    let mut guard = session_streams.lock().await;
    if guard
        .get(session_id)
        .is_some_and(|(owner_rpc_id, _)| owner_rpc_id == rpc_id)
    {
        guard.remove(session_id);
    }
}

async fn cleanup_turn_watchdog_state(
    turn_watchdogs: &TurnWatchdogMap,
    open_gate_requests: &TurnWatchdogMap,
    rpc_id: &str,
) {
    let removed = turn_watchdogs.lock().await.remove(rpc_id);
    if let Some(wd) = removed {
        let mut gates = open_gate_requests.lock().await;
        gates.retain(|_, v| !Arc::ptr_eq(&v.open_human_gates, &wd.open_human_gates));
    }
}

pub(crate) enum IdleWatchdogOutcome<T> {
    Completed(T),
    ChannelClosed,
    TimedOut,
}

/// Races a turn RPC response channel against an approval/clarification-aware idle watchdog.
/// While `watchdog.open_human_gates > 0`, `last_activity_ms` is refreshed so human waits never
/// trigger an idle timeout.
pub(crate) async fn wait_for_rpc_with_idle_watchdog<T>(
    mut rx: oneshot::Receiver<T>,
    watchdog: &TurnWatchdogState,
    idle_timeout: Duration,
    check_interval: Duration,
) -> IdleWatchdogOutcome<T> {
    let idle_ms = idle_timeout.as_millis().max(1) as u64;
    let tick_dur = check_interval.max(Duration::from_millis(10));
    let mut ticker = tokio::time::interval(tick_dur);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            res = &mut rx => {
                return match res {
                    Ok(val) => IdleWatchdogOutcome::Completed(val),
                    Err(_) => IdleWatchdogOutcome::ChannelClosed,
                };
            }
            _ = ticker.tick() => {
                let now = now_epoch_ms();
                if watchdog.open_human_gates.load(Ordering::Acquire) > 0 {
                    watchdog.last_activity_ms.store(now, Ordering::Release);
                    continue;
                }
                let last = watchdog.last_activity_ms.load(Ordering::Acquire);
                if now.saturating_sub(last) >= idle_ms {
                    return IdleWatchdogOutcome::TimedOut;
                }
            }
        }
    }
}

const DEFAULT_HEALTH_PING_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(2);
const DEFAULT_RUST_IDLE_CUSHION_MS: u64 = 30_000;

struct HarnessWorker {
    child: Mutex<Option<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: PendingMap,
    request_streams: RequestStreamMap,
    session_streams: SessionStreamMap,
    turn_watchdogs: TurnWatchdogMap,
    open_gate_requests: TurnWatchdogMap,
    alive: Arc<AtomicBool>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
}

impl HarnessWorker {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn stderr_summary(&self) -> String {
        let raw = self
            .stderr_tail
            .lock()
            .ok()
            .map(|buf| buf.iter().cloned().collect::<Vec<_>>().join(" | "))
            .unwrap_or_default();
        if raw.is_empty() {
            raw
        } else {
            crate::redact::redact_str(&raw)
        }
    }
}

/// Drop guard that cancels an in-flight Copilot SDK session turn if the caller future is dropped.
struct CancelSessionTurnGuard {
    rpc_id: String,
    session_id: String,
    armed: bool,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: PendingMap,
    request_streams: RequestStreamMap,
    session_streams: SessionStreamMap,
    turn_watchdogs: TurnWatchdogMap,
    open_gate_requests: TurnWatchdogMap,
    alive: Arc<AtomicBool>,
}

impl CancelSessionTurnGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelSessionTurnGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let rpc_id = self.rpc_id.clone();
        let session_id = self.session_id.clone();
        let stdin = Arc::clone(&self.stdin);
        let pending = Arc::clone(&self.pending);
        let request_streams = Arc::clone(&self.request_streams);
        let session_streams = Arc::clone(&self.session_streams);
        let turn_watchdogs = Arc::clone(&self.turn_watchdogs);
        let open_gate_requests = Arc::clone(&self.open_gate_requests);
        let alive = Arc::clone(&self.alive);

        handle.spawn(async move {
            pending.lock().await.remove(&rpc_id);
            request_streams.lock().await.remove(&rpc_id);
            remove_session_stream_if_rpc(&session_streams, &session_id, &rpc_id).await;
            cleanup_turn_watchdog_state(&turn_watchdogs, &open_gate_requests, &rpc_id).await;

            if !alive.load(Ordering::Acquire) {
                return;
            }

            let cancel_req = json!({
                "jsonrpc": "2.0",
                "method": "session.cancel",
                "params": {
                    "request_id": rpc_id,
                    "session_id": session_id,
                }
            });
            if let Ok(mut line) = serde_json::to_string(&cancel_req) {
                line.push('\n');
                let mut guard = stdin.lock().await;
                if let Some(ref mut writer) = *guard {
                    let _ = writer.write_all(line.as_bytes()).await;
                    let _ = writer.flush().await;
                }
            }
        });
    }
}

/// Session-native `@microsoft/copilot-sdk` harness communicating with `sidecars/copilot-bridge`
/// over persistent newline-delimited JSON-RPC 2.0 on stdio.
pub struct CopilotSdkHarness {
    cfg: Arc<StdRwLock<CopilotSidecarConfig>>,
    secrets: Arc<SecretStore>,
    worker: Mutex<Option<Arc<HarnessWorker>>>,
    cached_tools: RwLock<Option<Vec<HarnessToolSummary>>>,
    health_ping_timeout: Duration,
    shutdown_grace: Duration,
    rust_idle_cushion_ms: u64,
}

impl CopilotSdkHarness {
    pub fn new(cfg: Arc<StdRwLock<CopilotSidecarConfig>>, secrets: Arc<SecretStore>) -> Self {
        Self {
            cfg,
            secrets,
            worker: Mutex::new(None),
            cached_tools: RwLock::new(None),
            health_ping_timeout: DEFAULT_HEALTH_PING_TIMEOUT,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE_PERIOD,
            rust_idle_cushion_ms: DEFAULT_RUST_IDLE_CUSHION_MS,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeouts_for_test(
        mut self,
        health_ping_timeout: Duration,
        shutdown_grace: Duration,
        rust_idle_cushion_ms: u64,
    ) -> Self {
        self.health_ping_timeout = health_ping_timeout;
        self.shutdown_grace = shutdown_grace;
        self.rust_idle_cushion_ms = rust_idle_cushion_ms;
        self
    }

    fn current_cfg(&self) -> CopilotSidecarConfig {
        self.cfg
            .read()
            .expect("copilot config rwlock poisoned")
            .clone()
    }

    fn build_byok_payload(&self) -> Result<Option<Value>> {
        let cfg = self.current_cfg();
        if cfg.mock_mode {
            return Ok(None);
        }
        let Some(byok) = cfg.active_byok() else {
            return Ok(None);
        };
        let base_url = byok.base_url.trim();
        if base_url.is_empty() {
            return Ok(None);
        }

        let (api_key, bearer_token) = resolve_byok_credentials(&self.secrets, byok);
        if api_key.is_none() && bearer_token.is_none() && !is_local_byok(byok) {
            let env_hint = byok
                .bearer_token_env
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(if byok.api_key_env.trim().is_empty() {
                    "GEMINI_API_KEY"
                } else {
                    byok.api_key_env.trim()
                });
            return Err(anyhow!(
                "missing BYOK credentials `{env_hint}` for Copilot SDK harness — configure it in Settings → Secrets"
            ));
        }

        let provider_type = if byok.provider_type.trim().is_empty() {
            "openai"
        } else {
            byok.provider_type.trim()
        };
        let wire_api = if byok.wire_api.trim().is_empty() {
            "completions"
        } else {
            byok.wire_api.trim()
        };

        let mut obj = json!({
            "type": provider_type,
            "baseUrl": base_url,
            "vision": byok.vision,
        });
        if provider_type.eq_ignore_ascii_case("openai")
            || provider_type.eq_ignore_ascii_case("azure")
        {
            obj["wireApi"] = json!(wire_api);
        }
        if let Some(token) = bearer_token {
            obj["bearerToken"] = json!(token);
        } else if let Some(key) = api_key {
            obj["apiKey"] = json!(key);
        }
        if provider_type.eq_ignore_ascii_case("azure") {
            if let Some(ver) = byok
                .azure_api_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj["azure"] = json!({ "apiVersion": ver });
            }
        }

        Ok(Some(obj))
    }

    async fn get_existing_worker(&self) -> Option<Arc<HarnessWorker>> {
        let guard = self.worker.lock().await;
        guard.as_ref().filter(|w| w.is_alive()).cloned()
    }

    async fn get_or_spawn_worker(&self) -> Result<Arc<HarnessWorker>> {
        let mut guard = self.worker.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
        }

        let cfg = self.current_cfg();
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if cfg.mock_mode {
            cmd.env("JARVIS_COPILOT_MOCK", "1");
        }
        // Scrub sensitive ambient environment variables from the child sidecar process
        // while preserving OS runtime vars and native GitHub Copilot auth when not in BYOK mode.
        let is_byok = cfg.is_byok_mode();
        if self.secrets.scrub_subprocess_env() {
            let keys_to_remove = collect_scrubbed_env_keys(
                std::env::vars().map(|(k, _)| k),
                is_byok,
                &self.secrets,
            );
            for k in keys_to_remove {
                cmd.env_remove(&k);
            }
        }
        if !is_byok {
            if let Some(token) = self.secrets.get_non_placeholder("GITHUB_TOKEN") {
                cmd.env("GITHUB_TOKEN", token);
            }
        }
        // Clear ambient BYOK env vars on the sidecar process so `jarvisd` is the single
        // source of truth for live Native <-> BYOK switching via explicit `provider` RPC params.
        cmd.env_remove("JARVIS_COPILOT_BYOK_BASE_URL")
            .env_remove("JARVIS_COPILOT_BYOK_TYPE")
            .env_remove("JARVIS_COPILOT_BYOK_WIRE_API")
            .env_remove("JARVIS_COPILOT_BYOK_API_KEY_ENV")
            .env_remove("JARVIS_COPILOT_BYOK_API_KEY")
            .env_remove("JARVIS_COPILOT_BYOK_BEARER_TOKEN")
            .env_remove("JARVIS_COPILOT_BYOK_AZURE_API_VERSION")
            .env_remove("JARVIS_COPILOT_BYOK_VISION");

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn Copilot SDK harness sidecar (`{} {:?}`). Run `npm run sidecar:build` first.",
                cfg.command, cfg.args
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to open Copilot harness stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to open Copilot harness stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("failed to open Copilot harness stderr"))?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let request_streams: RequestStreamMap = Arc::new(Mutex::new(HashMap::new()));
        let session_streams: SessionStreamMap = Arc::new(Mutex::new(HashMap::new()));
        let turn_watchdogs: TurnWatchdogMap = Arc::new(Mutex::new(HashMap::new()));
        let open_gate_requests: TurnWatchdogMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_tail: Arc<StdMutex<VecDeque<String>>> =
            Arc::new(StdMutex::new(VecDeque::with_capacity(32)));

        // Capture sidecar stderr for diagnostics (redacted before logging or buffering)
        {
            let stderr_tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let redacted = crate::redact::redact_str(trimmed);
                    tracing::debug!(
                        target: "copilot_harness",
                        stderr = %redacted,
                        "Copilot harness stderr"
                    );
                    if let Ok(mut buf) = stderr_tail.lock() {
                        if buf.len() >= 30 {
                            buf.pop_front();
                        }
                        buf.push_back(redacted);
                    }
                }
            });
        }

        // Route JSON-RPC responses and streaming notifications from stdout
        {
            let pending = Arc::clone(&pending);
            let request_streams = Arc::clone(&request_streams);
            let session_streams = Arc::clone(&session_streams);
            let turn_watchdogs = Arc::clone(&turn_watchdogs);
            let open_gate_requests = Arc::clone(&open_gate_requests);
            let alive = Arc::clone(&alive);
            let stderr_tail = Arc::clone(&stderr_tail);

            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(raw_line)) = reader.next_line().await {
                    let trimmed = raw_line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let frame: Value = match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(err) => {
                            let redacted = crate::redact::redact_str(trimmed);
                            tracing::warn!(
                                error = %err,
                                line = %redacted,
                                "Ignoring non-JSON line from Copilot harness stdout"
                            );
                            continue;
                        }
                    };

                    if let Some(id) = frame.get("id").and_then(|v| v.as_str()) {
                        let tx = pending.lock().await.remove(id);
                        if let Some(tx) = tx {
                            let _ = tx.send(Ok(frame));
                        }
                        continue;
                    }

                    if let Some(method) = frame.get("method").and_then(|v| v.as_str()) {
                        let params = frame.get("params").cloned().unwrap_or(Value::Null);
                        if let Some(event) = parse_notification_event(method, &params) {
                            let req_id = params.get("request_id").and_then(|v| v.as_str());
                            let sess_id = params.get("session_id").and_then(|v| v.as_str());

                            let mut resolved: Option<(String, mpsc::UnboundedSender<HarnessEvent>)> =
                                if let Some(rid) = req_id {
                                    request_streams
                                        .lock()
                                        .await
                                        .get(rid)
                                        .cloned()
                                        .map(|tx| (rid.to_string(), tx))
                                } else {
                                    None
                                };
                            if resolved.is_none() {
                                if let Some(sid) = sess_id {
                                    resolved = session_streams.lock().await.get(sid).cloned();
                                }
                            }

                            if let Some((owner_rpc_id, tx)) = resolved {
                                if let Some(wd) =
                                    turn_watchdogs.lock().await.get(&owner_rpc_id).cloned()
                                {
                                    wd.touch();
                                    let gate_id: Option<&str> = match &event {
                                        HarnessEvent::PermissionRequest { approval_id, .. } => {
                                            Some(approval_id.as_str())
                                        }
                                        HarnessEvent::UserInputRequest {
                                            clarification_id, ..
                                        } => Some(clarification_id.as_str()),
                                        _ => None,
                                    };
                                    if let Some(gid) = gate_id {
                                        let mut gates = open_gate_requests.lock().await;
                                        if !gates.contains_key(gid) {
                                            wd.open_gate();
                                            gates.insert(gid.to_string(), wd);
                                        }
                                    }
                                }
                                let _ = tx.send(event);
                            }
                        }
                    }
                }

                alive.store(false, Ordering::Release);
                tokio::time::sleep(Duration::from_millis(25)).await;
                let stderr_msg = stderr_tail
                    .lock()
                    .ok()
                    .map(|buf| buf.iter().cloned().collect::<Vec<_>>().join(" | "))
                    .map(|raw| {
                        if raw.is_empty() {
                            raw
                        } else {
                            crate::redact::redact_str(&raw)
                        }
                    })
                    .unwrap_or_default();

                request_streams.lock().await.clear();
                session_streams.lock().await.clear();
                turn_watchdogs.lock().await.clear();
                open_gate_requests.lock().await.clear();

                let mut pending_guard = pending.lock().await;
                for (_, tx) in pending_guard.drain() {
                    let err = if stderr_msg.is_empty() {
                        anyhow!("Copilot harness sidecar closed stdout unexpectedly")
                    } else {
                        anyhow!("Copilot harness sidecar exited unexpectedly: {stderr_msg}")
                    };
                    let _ = tx.send(Err(err));
                }
            });
        }

        let worker = Arc::new(HarnessWorker {
            child: Mutex::new(Some(child)),
            stdin: Arc::new(Mutex::new(Some(stdin))),
            pending,
            request_streams,
            session_streams,
            turn_watchdogs,
            open_gate_requests,
            alive,
            stderr_tail,
        });
        *guard = Some(Arc::clone(&worker));
        Ok(worker)
    }

    async fn recycle_worker(&self, worker: &Arc<HarnessWorker>, graceful_wait: Option<Duration>) {
        worker.alive.store(false, Ordering::Release);
        {
            let mut slot = self.worker.lock().await;
            if slot.as_ref().is_some_and(|w| Arc::ptr_eq(w, worker)) {
                *slot = None;
            }
        }
        // Close stdin first so healthy/draining sidecars observe EOF cleanly.
        {
            let _ = worker.stdin.lock().await.take();
        }
        // Fail any remaining pending RPCs immediately instead of letting callers stall.
        {
            let mut pending = worker.pending.lock().await;
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(anyhow!(
                    "Copilot harness sidecar worker was recycled or shut down"
                )));
            }
        }
        let maybe_child = worker.child.lock().await.take();
        if let Some(mut child) = maybe_child {
            if let Some(grace) = graceful_wait {
                match tokio::time::timeout(grace, child.wait()).await {
                    Ok(Ok(_)) => return,
                    Ok(Err(err)) => {
                        tracing::warn!(%err, "Error waiting for Copilot sidecar graceful exit");
                    }
                    Err(_) => {
                        tracing::warn!(
                            grace_ms = grace.as_millis() as u64,
                            "Copilot sidecar did not exit within grace window after stdin EOF; killing process"
                        );
                    }
                }
            }
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        }
    }

    /// Probes the sidecar with a short `copilot.health` RPC after a timeout.
    /// Returns `true` if the sidecar is responsive; otherwise marks the worker dead,
    /// clears/kills it so the next call spawns a fresh sidecar, and returns `false`.
    async fn probe_or_recycle_worker(&self, worker: &Arc<HarnessWorker>) -> bool {
        if !worker.is_alive() {
            self.recycle_worker(worker, None).await;
            return false;
        }
        match self
            .call_rpc_raw(worker, "copilot.health", json!({}), self.health_ping_timeout)
            .await
        {
            RawRpcOutcome::Ok(res) if res.get("ok").and_then(|v| v.as_bool()).unwrap_or(true) => {
                true
            }
            RawRpcOutcome::Ok(other) => {
                tracing::warn!(
                    response = %other,
                    "Copilot sidecar reported unhealthy status on copilot.health probe; recycling worker"
                );
                self.recycle_worker(worker, None).await;
                false
            }
            RawRpcOutcome::TimedOut => {
                tracing::warn!(
                    timeout_ms = self.health_ping_timeout.as_millis() as u64,
                    "Copilot sidecar timed out on copilot.health probe; recycling hung worker"
                );
                self.recycle_worker(worker, None).await;
                false
            }
            RawRpcOutcome::Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Copilot sidecar failed copilot.health probe after RPC timeout; recycling hung worker"
                );
                self.recycle_worker(worker, None).await;
                false
            }
        }
    }

    async fn call_rpc(
        &self,
        worker: &Arc<HarnessWorker>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        match self.call_rpc_raw(worker, method, params, timeout).await {
            RawRpcOutcome::Ok(val) => Ok(val),
            RawRpcOutcome::Err(err) => Err(err),
            RawRpcOutcome::TimedOut => {
                if method != "copilot.health" && !self.probe_or_recycle_worker(worker).await {
                    return Err(anyhow!(
                        "Copilot harness timed out after {}s on `{method}` and failed health check; worker recycled",
                        timeout.as_secs()
                    ));
                }
                Err(anyhow!(
                    "Copilot harness timed out after {}s on `{method}`",
                    timeout.as_secs()
                ))
            }
        }
    }

    async fn call_rpc_raw(
        &self,
        worker: &Arc<HarnessWorker>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> RawRpcOutcome {
        let rpc_id = Uuid::new_v4().to_string();
        let request = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": method,
            "params": params,
        });

        let mut line = match serde_json::to_string(&request) {
            Ok(s) => s,
            Err(err) => return RawRpcOutcome::Err(err.into()),
        };
        line.push('\n');

        let (tx, rx) = oneshot::channel();
        worker.pending.lock().await.insert(rpc_id.clone(), tx);

        {
            let mut stdin_guard = worker.stdin.lock().await;
            let Some(ref mut writer) = *stdin_guard else {
                worker.pending.lock().await.remove(&rpc_id);
                worker.alive.store(false, Ordering::Release);
                return RawRpcOutcome::Err(anyhow!(
                    "Copilot harness stdin is closed; cannot send `{method}`"
                ));
            };
            if let Err(err) = writer.write_all(line.as_bytes()).await {
                worker.pending.lock().await.remove(&rpc_id);
                worker.alive.store(false, Ordering::Release);
                return RawRpcOutcome::Err(anyhow!(
                    "failed writing `{method}` to Copilot harness: {err}"
                ));
            }
            if let Err(err) = writer.flush().await {
                worker.pending.lock().await.remove(&rpc_id);
                worker.alive.store(false, Ordering::Release);
                return RawRpcOutcome::Err(anyhow!(
                    "failed flushing Copilot harness stdin: {err}"
                ));
            }
        }

        let frame = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(frame))) => frame,
            Ok(Ok(Err(err))) => return RawRpcOutcome::Err(err),
            Ok(Err(_)) => {
                let tail = worker.stderr_summary();
                return RawRpcOutcome::Err(anyhow!(
                    "Copilot harness closed before replying to `{method}`{}",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!(": {tail}")
                    }
                ));
            }
            Err(_) => {
                worker.pending.lock().await.remove(&rpc_id);
                return RawRpcOutcome::TimedOut;
            }
        };

        if let Some(err) = frame.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| err.to_string());
            let redacted = crate::redact::redact_str(&msg);
            return RawRpcOutcome::Err(anyhow!("Copilot harness `{method}` error: {redacted}"));
        }

        match frame.get("result").cloned() {
            Some(result) => RawRpcOutcome::Ok(result),
            None => RawRpcOutcome::Err(anyhow!(
                "missing `result` in Copilot harness `{method}` response"
            )),
        }
    }
}

enum RawRpcOutcome {
    Ok(Value),
    TimedOut,
    Err(anyhow::Error),
}

fn opt_nonempty_str(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn parse_notification_event(method: &str, params: &Value) -> Option<HarnessEvent> {
    match method {
        "session.delta" => {
            let delta = params.get("delta").and_then(|v| v.as_str())?.to_string();
            if delta.is_empty() {
                None
            } else {
                Some(HarnessEvent::Delta {
                    delta,
                    subagent_id: opt_nonempty_str(params, "subagent_id"),
                })
            }
        }
        "session.reasoning_delta" => {
            if let Some(text) = params.get("text").and_then(|v| v.as_str()) {
                if text.is_empty() {
                    None
                } else {
                    Some(HarnessEvent::ReasoningDelta {
                        delta: text.to_string(),
                        is_snapshot: true,
                        subagent_id: opt_nonempty_str(params, "subagent_id"),
                    })
                }
            } else {
                let delta = params.get("delta").and_then(|v| v.as_str())?.to_string();
                if delta.is_empty() {
                    None
                } else {
                    Some(HarnessEvent::ReasoningDelta {
                        delta,
                        is_snapshot: false,
                        subagent_id: opt_nonempty_str(params, "subagent_id"),
                    })
                }
            }
        }
        "session.assistant_message" => {
            let content = params
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let reasoning_text = opt_nonempty_str(params, "reasoning_text");
            if content.trim().is_empty() && reasoning_text.is_none() {
                None
            } else {
                Some(HarnessEvent::AssistantMessage {
                    content,
                    reasoning_text,
                })
            }
        }
        "session.tool_start" => Some(HarnessEvent::ToolStart {
            tool_call_id: params
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            tool_name: params
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string(),
            arguments: params.get("arguments").cloned().unwrap_or(Value::Null),
            subagent_id: opt_nonempty_str(params, "subagent_id"),
            parent_tool_call_id: opt_nonempty_str(params, "parent_tool_call_id"),
        }),
        "session.tool_complete" => Some(HarnessEvent::ToolComplete {
            tool_call_id: params
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            tool_name: params
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string(),
            success: params
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            result_preview: params
                .get("result_preview")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            error: params
                .get("error")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string()),
            subagent_id: opt_nonempty_str(params, "subagent_id"),
            parent_tool_call_id: opt_nonempty_str(params, "parent_tool_call_id"),
            spawned_subagent_id: opt_nonempty_str(params, "spawned_subagent_id"),
        }),
        "session.subagent" => Some(HarnessEvent::Subagent {
            event_type: params
                .get("event_type")
                .and_then(|v| v.as_str())
                .unwrap_or("subagent")
                .to_string(),
            agent_id: params
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            agent_name: params
                .get("agent_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            summary: params
                .get("summary")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            raw: params.clone(),
        }),
        "session.skills_loaded" => Some(HarnessEvent::SkillsLoaded {
            subagent_id: opt_nonempty_str(params, "subagent_id"),
            skills: params.get("skills").cloned().unwrap_or_else(|| json!([])),
            warnings: params
                .get("warnings")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            errors: params
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        }),
        "session.skill_invoked" => Some(HarnessEvent::SkillInvoked {
            subagent_id: opt_nonempty_str(params, "subagent_id"),
            name: params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            path: params
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            description: opt_nonempty_str(params, "description"),
            source: opt_nonempty_str(params, "source"),
            trigger: opt_nonempty_str(params, "trigger"),
            allowed_tools: params
                .get("allowed_tools")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            arguments: opt_nonempty_str(params, "arguments"),
        }),
        "session.permission_request" => {
            let approval_id = params
                .get("approval_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let kind = params
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let tool_name = params
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or(&kind)
                .to_string();
            let tool_args = params.get("tool_args").cloned().unwrap_or(Value::Null);
            let reason = params
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("Permission requested by Copilot SDK session")
                .to_string();
            let outside_workspace = params
                .get("outside_workspace")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| reason.contains("outside working folder"));
            let advisory_judge = params
                .get("advisory_judge")
                .filter(|v| v.is_object())
                .map(|obj| HarnessAdvisoryJudge {
                    status: opt_nonempty_str(obj, "status"),
                    recommendation: opt_nonempty_str(obj, "recommendation"),
                    rationale: opt_nonempty_str(obj, "rationale"),
                })
                .or_else(|| {
                    let recommendation = opt_nonempty_str(params, "advisory_recommendation");
                    let rationale = opt_nonempty_str(params, "advisory_rationale");
                    if recommendation.is_some() || rationale.is_some() {
                        Some(HarnessAdvisoryJudge {
                            status: Some("completed".to_string()),
                            recommendation,
                            rationale,
                        })
                    } else {
                        None
                    }
                });
            Some(HarnessEvent::PermissionRequest {
                approval_id,
                kind,
                tool_name,
                tool_args,
                reason,
                outside_workspace,
                advisory_judge,
            })
        }
        "session.user_input_request" => {
            let clarification_id = params
                .get("clarification_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let question = params
                .get("question")
                .and_then(|v| v.as_str())
                .unwrap_or("Please provide input to continue.")
                .to_string();
            let choices = params
                .get("choices")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let allow_freeform = params
                .get("allow_freeform")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            Some(HarnessEvent::UserInputRequest {
                clarification_id,
                question,
                choices,
                allow_freeform,
            })
        }
        "session.tool_invoke" => {
            let invocation_id = params
                .get("invocation_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())?
                .to_string();
            let tool_name = params
                .get("tool_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())?
                .to_string();
            let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
            Some(HarnessEvent::ToolInvoke {
                invocation_id,
                tool_name,
                arguments,
            })
        }
        "session.usage" => {
            let model = opt_nonempty_str(params, "model").unwrap_or_else(|| "unknown".to_string());
            let opt_f64 = |k: &str| -> Option<f64> {
                params
                    .get(k)
                    .and_then(|v| v.as_f64())
                    .filter(|n| n.is_finite() && *n >= 0.0)
            };
            let get_u64 = |k: &str| -> u64 { params.get(k).and_then(|v| v.as_u64()).unwrap_or(0) };
            Some(HarnessEvent::Usage(HarnessUsageEvent {
                subagent_id: opt_nonempty_str(params, "subagent_id"),
                model,
                is_byok: params
                    .get("is_byok")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                interaction_type: opt_nonempty_str(params, "interaction_type"),
                initiator: opt_nonempty_str(params, "initiator"),
                input_tokens: get_u64("input_tokens"),
                output_tokens: get_u64("output_tokens"),
                cache_read_tokens: get_u64("cache_read_tokens"),
                cache_write_tokens: get_u64("cache_write_tokens"),
                reasoning_tokens: get_u64("reasoning_tokens"),
                cost: opt_f64("cost"),
                nano_aiu: opt_f64("nano_aiu"),
                ai_credits_status: opt_nonempty_str(params, "ai_credits_status"),
                duration_ms: params.get("duration_ms").and_then(|v| v.as_u64()),
                api_call_id: opt_nonempty_str(params, "api_call_id"),
            }))
        }
        "session.usage_info" => {
            let current_tokens = params
                .get("current_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let token_limit = params
                .get("token_limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if current_tokens == 0 && token_limit == 0 {
                return None;
            }
            Some(HarnessEvent::ContextUsage(HarnessContextUsageEvent {
                subagent_id: opt_nonempty_str(params, "subagent_id"),
                current_tokens,
                token_limit,
                messages_length: params
                    .get("messages_length")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                system_tokens: params.get("system_tokens").and_then(|v| v.as_u64()),
                conversation_tokens: params.get("conversation_tokens").and_then(|v| v.as_u64()),
                tool_definitions_tokens: params
                    .get("tool_definitions_tokens")
                    .and_then(|v| v.as_u64()),
            }))
        }
        _ => None,
    }
}

fn default_copilot_builtin_tools() -> Vec<HarnessToolSummary> {
    vec![
        ("powershell", "Execute PowerShell commands in the session working directory"),
        ("view", "Read files and directory listings"),
        ("create", "Create new files"),
        ("edit", "Apply targeted edits to existing files"),
        ("glob", "Find files matching glob patterns"),
        ("grep", "Search file contents with regex"),
        ("web_fetch", "Fetch web content from URLs"),
        ("task", "Delegate tasks to specialized subagents"),
        ("skill", "Invoke installed Copilot skills"),
    ]
    .into_iter()
    .map(|(name, desc)| HarnessToolSummary {
        name: name.to_string(),
        description: desc.to_string(),
    })
    .collect()
}

#[async_trait]
impl AgentHarness for CopilotSdkHarness {
    fn name(&self) -> &str {
        "copilot"
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            filesystem: true,
            shell: true,
            mcp: true,
            subagents: true,
            streaming: true,
            approvals: true,
            clarifications: true,
            infinite_sessions: true,
        }
    }

    async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
        if let Some(cached) = self.cached_tools.read().await.clone() {
            if !cached.is_empty() {
                return Ok(cached);
            }
        }

        let byok = match self.build_byok_payload() {
            Ok(v) => v,
            Err(err) => {
                tracing::debug!(error = %err, "Skipping live harness.tools query; returning defaults");
                return Ok(default_copilot_builtin_tools());
            }
        };

        let worker = match self.get_or_spawn_worker().await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err, "Failed to spawn Copilot harness for tools listing; returning defaults");
                return Ok(default_copilot_builtin_tools());
            }
        };

        let mut params = json!({});
        match byok {
            Some(provider_cfg) => {
                params["provider"] = provider_cfg;
            }
            None => {
                params["provider"] = Value::Null;
            }
        }

        match self
            .call_rpc(&worker, "harness.tools", params, Duration::from_secs(20))
            .await
        {
            Ok(result) => {
                let tools: Vec<HarnessToolSummary> = result
                    .get("tools")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let name = item.get("name").and_then(|v| v.as_str())?;
                                let description = item
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default();
                                Some(HarnessToolSummary {
                                    name: name.to_string(),
                                    description: description.to_string(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !tools.is_empty() {
                    *self.cached_tools.write().await = Some(tools.clone());
                    Ok(tools)
                } else {
                    Ok(default_copilot_builtin_tools())
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "harness.tools RPC failed; returning default tool list");
                Ok(default_copilot_builtin_tools())
            }
        }
    }

    async fn send_turn(
        &self,
        req: HarnessTurnRequest,
        event_tx: mpsc::UnboundedSender<HarnessEvent>,
    ) -> Result<HarnessTurnResult> {
        self.send_turn_with_correlation(req, event_tx, None).await
    }

    async fn send_turn_with_correlation(
        &self,
        req: HarnessTurnRequest,
        event_tx: mpsc::UnboundedSender<HarnessEvent>,
        correlation_id: Option<&str>,
    ) -> Result<HarnessTurnResult> {
        let default_model = self.current_cfg().model;
        let model = req
            .model
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&default_model)
            .to_string();

        let byok_payload = self.build_byok_payload()?;
        let worker = self.get_or_spawn_worker().await?;
        let rpc_id = Uuid::new_v4().to_string();
        let timeout_ms = req.timeout_ms.unwrap_or(300_000);
        let idle_timeout_ms = req.idle_timeout_ms.unwrap_or(timeout_ms);

        let mut params = json!({
            "session_id": req.session_id,
            "thread_id": req.thread_id,
            "run_id": req.run_id,
            "model": model,
            "prompt": req.prompt,
            "permission_mode": req.permission_mode,
            "agent_mode": req.agent_mode,
            "timeout_ms": timeout_ms,
        });
        if let Some(cid) = correlation_id.map(str::trim).filter(|s| !s.is_empty()) {
            params["correlation_id"] = json!(cid);
        }
        if let Some(idle_ms) = req.idle_timeout_ms {
            params["idle_timeout_ms"] = json!(idle_ms);
        }

        if !req.attachments.is_empty() {
            params["attachments"] = serde_json::to_value(&req.attachments)?;
        }
        if let Some(sys) = req
            .system_instruction
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            params["system_instruction"] = json!(sys);
        }
        if let Some(tc) = req
            .turn_context
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            params["turn_context"] = json!(tc);
        }
        if let Some(wd) = req
            .working_directory
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            params["working_directory"] = json!(wd);
        }
        if !req.additional_directories.is_empty() {
            params["additional_directories"] = json!(req.additional_directories);
        }
        if !req.skill_directories.is_empty() {
            params["skill_directories"] = json!(req.skill_directories);
        }
        if !req.disabled_skills.is_empty() {
            params["disabled_skills"] = json!(req.disabled_skills);
        }
        if !req.mcp_servers.is_empty() {
            params["mcp_servers"] = serde_json::to_value(&req.mcp_servers)?;
        }
        if !req.custom_tools.is_empty() {
            params["custom_tools"] = serde_json::to_value(&req.custom_tools)?;
        }
        if !req.custom_agents.is_empty() {
            params["custom_agents"] = serde_json::to_value(&req.custom_agents)?;
        }
        if let Some(sel) = req
            .selected_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params["selected_agent"] = json!(sel);
        }
        match byok_payload {
            Some(provider_cfg) => {
                params["provider"] = provider_cfg;
            }
            None => {
                params["provider"] = Value::Null;
            }
        }

        let request = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "session.send",
            "params": params,
        });

        let mut line = serde_json::to_string(&request)?;
        line.push('\n');

        let watchdog = TurnWatchdogState::new();
        let (tx, rx) = oneshot::channel();
        worker.pending.lock().await.insert(rpc_id.clone(), tx);
        worker
            .request_streams
            .lock()
            .await
            .insert(rpc_id.clone(), event_tx.clone());
        worker
            .session_streams
            .lock()
            .await
            .insert(req.session_id.clone(), (rpc_id.clone(), event_tx));
        worker
            .turn_watchdogs
            .lock()
            .await
            .insert(rpc_id.clone(), watchdog.clone());

        let mut cancel_guard = CancelSessionTurnGuard {
            rpc_id: rpc_id.clone(),
            session_id: req.session_id.clone(),
            armed: true,
            stdin: Arc::clone(&worker.stdin),
            pending: Arc::clone(&worker.pending),
            request_streams: Arc::clone(&worker.request_streams),
            session_streams: Arc::clone(&worker.session_streams),
            turn_watchdogs: Arc::clone(&worker.turn_watchdogs),
            open_gate_requests: Arc::clone(&worker.open_gate_requests),
            alive: Arc::clone(&worker.alive),
        };

        {
            let mut stdin_guard = worker.stdin.lock().await;
            let Some(ref mut writer) = *stdin_guard else {
                cancel_guard.disarm();
                worker.pending.lock().await.remove(&rpc_id);
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                worker.alive.store(false, Ordering::Release);
                return Err(anyhow!(
                    "Copilot harness stdin is closed; cannot send session.send"
                ));
            };
            if let Err(err) = writer.write_all(line.as_bytes()).await {
                cancel_guard.disarm();
                worker.pending.lock().await.remove(&rpc_id);
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                worker.alive.store(false, Ordering::Release);
                let tail = worker.stderr_summary();
                return Err(anyhow!(
                    "failed writing session.send to Copilot harness: {err}{}",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!(" ({tail})")
                    }
                ));
            }
            if let Err(err) = writer.flush().await {
                cancel_guard.disarm();
                worker.pending.lock().await.remove(&rpc_id);
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                worker.alive.store(false, Ordering::Release);
                return Err(anyhow!("failed flushing Copilot harness stdin: {err}"));
            }
        }

        // Rust-side approval-aware idle timeout gives the sidecar first shot (+30s cushion)
        // to abort cleanly while pausing completely whenever a human approval/clarification is open.
        let rust_idle_timeout =
            Duration::from_millis(idle_timeout_ms.saturating_add(self.rust_idle_cushion_ms));
        let check_interval =
            Duration::from_millis((rust_idle_timeout.as_millis() as u64 / 4).clamp(10, 1_000));
        let parsed = match wait_for_rpc_with_idle_watchdog(
            rx,
            &watchdog,
            rust_idle_timeout,
            check_interval,
        )
        .await
        {
            IdleWatchdogOutcome::Completed(Ok(frame)) => {
                cancel_guard.disarm();
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                frame
            }
            IdleWatchdogOutcome::Completed(Err(err)) => {
                cancel_guard.disarm();
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                return Err(err);
            }
            IdleWatchdogOutcome::ChannelClosed => {
                cancel_guard.disarm();
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                let tail = worker.stderr_summary();
                return Err(anyhow!(
                    "Copilot harness closed before completing session turn{}",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!(": {tail}")
                    }
                ));
            }
            IdleWatchdogOutcome::TimedOut => {
                worker.pending.lock().await.remove(&rpc_id);
                worker.request_streams.lock().await.remove(&rpc_id);
                remove_session_stream_if_rpc(&worker.session_streams, &req.session_id, &rpc_id)
                    .await;
                cleanup_turn_watchdog_state(
                    &worker.turn_watchdogs,
                    &worker.open_gate_requests,
                    &rpc_id,
                )
                .await;
                if !self.probe_or_recycle_worker(&worker).await {
                    cancel_guard.disarm();
                    return Err(anyhow!(
                        "Copilot harness session timed out after {}s waiting for `{model}` and failed health check; worker recycled",
                        rust_idle_timeout.as_secs()
                    ));
                }
                // Sidecar responded to health probe: leave cancel_guard armed so Drop sends session.cancel
                return Err(anyhow!(
                    "Copilot harness session timed out after {}s of inactivity waiting for `{model}`",
                    rust_idle_timeout.as_secs()
                ));
            }
        };

        if let Some(err) = parsed.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| err.to_string());
            let redacted = crate::redact::redact_str(&msg);
            return Err(anyhow!("Copilot harness error: {redacted}"));
        }

        let result = parsed
            .get("result")
            .ok_or_else(|| anyhow!("missing `result` in Copilot harness session.send response"))?;

        let session_id = result
            .get("session_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&req.session_id)
            .to_string();

        let content = result
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let reasoning_text = opt_nonempty_str(result, "reasoning_text");
        let already_committed = result
            .get("already_committed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let tool_executions: Vec<HarnessToolExecution> = result
            .get("tool_executions")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        Ok(HarnessTurnResult {
            session_id,
            content,
            reasoning_text,
            already_committed,
            tool_executions,
        })
    }

    async fn respond_permission(
        &self,
        approval_id: &str,
        approved: bool,
        scope: &str,
        note: Option<String>,
    ) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Err(anyhow!(
                "Copilot harness worker is not running; cannot respond to permission `{approval_id}`"
            ));
        };
        let mut params = json!({
            "approval_id": approval_id,
            "approved": approved,
            "scope": scope,
        });
        if let Some(n) = note.filter(|s| !s.trim().is_empty()) {
            params["note"] = json!(n);
        }
        let rpc_res = self
            .call_rpc(
                &worker,
                "permission.respond",
                params,
                Duration::from_secs(15),
            )
            .await;
        if let Some(wd) = worker.open_gate_requests.lock().await.remove(approval_id) {
            wd.close_gate();
        }
        rpc_res?;
        Ok(())
    }

    async fn configure_session(
        &self,
        session_id: &str,
        permission_mode: Option<&str>,
        agent_mode: Option<&str>,
    ) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(());
        };
        let mut params = json!({
            "session_id": session_id,
        });
        if let Some(pm) = permission_mode.filter(|s| !s.trim().is_empty()) {
            params["permission_mode"] = json!(pm);
        }
        if let Some(am) = agent_mode.filter(|s| !s.trim().is_empty()) {
            params["agent_mode"] = json!(am);
        }
        let _ = self
            .call_rpc(
                &worker,
                "session.configure",
                params,
                Duration::from_secs(10),
            )
            .await?;
        Ok(())
    }

    async fn respond_user_input(
        &self,
        clarification_id: &str,
        answer: String,
        was_freeform: bool,
        dismissed: bool,
    ) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Err(anyhow!(
                "Copilot harness worker is not running; cannot respond to clarification `{clarification_id}`"
            ));
        };
        let params = json!({
            "clarification_id": clarification_id,
            "answer": answer,
            "was_freeform": was_freeform,
            "dismissed": dismissed,
        });
        let rpc_res = self
            .call_rpc(
                &worker,
                "user_input.respond",
                params,
                Duration::from_secs(15),
            )
            .await;
        if let Some(wd) = worker
            .open_gate_requests
            .lock()
            .await
            .remove(clarification_id)
        {
            wd.close_gate();
        }
        rpc_res?;
        Ok(())
    }

    async fn respond_tool_invocation(
        &self,
        invocation_id: &str,
        ok: bool,
        result_text: String,
        error: Option<String>,
    ) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Err(anyhow!(
                "Copilot harness worker is not running; cannot respond to tool invocation `{invocation_id}`"
            ));
        };
        let mut params = json!({
            "invocation_id": invocation_id,
            "ok": ok,
            "result_text": result_text,
        });
        if let Some(err) = error.filter(|s| !s.trim().is_empty()) {
            params["error"] = json!(err);
        }
        let _ = self
            .call_rpc(&worker, "tool.respond", params, Duration::from_secs(15))
            .await?;
        Ok(())
    }

    async fn cancel_session(&self, session_id: &str, request_id: Option<&str>) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(());
        };
        let mut params = json!({
            "session_id": session_id,
        });
        if let Some(rid) = request_id {
            params["request_id"] = json!(rid);
        }
        let _ = self
            .call_rpc(&worker, "session.cancel", params, Duration::from_secs(10))
            .await?;
        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> Result<()> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(());
        };
        let _ = self
            .call_rpc(
                &worker,
                "session.delete",
                json!({ "session_id": session_id }),
                Duration::from_secs(10),
            )
            .await?;
        Ok(())
    }

    async fn list_session_skills(&self, session_id: Option<&str>) -> Result<Value> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(json!({ "session_id": session_id, "skills": [] }));
        };
        let params = match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => json!({ "session_id": sid }),
            None => json!({}),
        };
        self.call_rpc(&worker, "skills.list", params, Duration::from_secs(15))
            .await
    }

    async fn reload_skills(&self, session_id: Option<&str>) -> Result<Value> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(json!({
                "reloaded_sessions": [],
                "warnings": [],
                "errors": []
            }));
        };
        let params = match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => json!({ "session_id": sid }),
            None => json!({}),
        };
        self.call_rpc(&worker, "skills.reload", params, Duration::from_secs(20))
            .await
    }

    async fn toggle_skill(
        &self,
        name: &str,
        enabled: bool,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let Some(worker) = self.get_existing_worker().await else {
            return Ok(json!({
                "name": name,
                "enabled": enabled,
                "updated_sessions": [],
                "errors": []
            }));
        };
        let mut params = json!({
            "name": name,
            "enabled": enabled,
        });
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            params["session_id"] = json!(sid);
        }
        self.call_rpc(&worker, "skills.toggle", params, Duration::from_secs(15))
            .await
    }

    async fn shutdown(&self) {
        let maybe_worker = self.worker.lock().await.take();
        if let Some(worker) = maybe_worker {
            self.recycle_worker(&worker, Some(self.shutdown_grace)).await;
        }
    }

    async fn copilot_auth_status(&self) -> Result<HarnessAuthStatus> {
        let worker = self.get_or_spawn_worker().await?;
        let res = self
            .call_rpc(&worker, "copilot.auth_status", json!({}), Duration::from_secs(20))
            .await?;
        let is_authenticated = res
            .get("is_authenticated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let auth_type = res
            .get("auth_type")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let host = res
            .get("host")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let login = res
            .get("login")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let status_message = res
            .get("status_message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        Ok(HarnessAuthStatus {
            is_authenticated,
            auth_type,
            host,
            login,
            status_message,
        })
    }

    async fn list_native_models(&self) -> Result<Vec<String>> {
        let worker = self.get_or_spawn_worker().await?;
        let res = self
            .call_rpc(&worker, "copilot.models", json!({}), Duration::from_secs(25))
            .await?;
        let items = res
            .get("models")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("missing `models` array in copilot.models response"))?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for item in items {
            let Some(id) = item.get("id").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            if seen.insert(id.to_ascii_lowercase()) {
                out.push(id.to_string());
            }
        }
        Ok(out)
    }

    async fn copilot_quota(&self) -> Result<AccountQuotaResponse> {
        let cfg = self.current_cfg();
        if !cfg.mock_mode && cfg.active_byok().is_some() {
            return Ok(AccountQuotaResponse {
                available: false,
                mode: "byok".to_string(),
                note: Some(
                    "BYOK mode active — token usage is tracked locally in SQLite. Switch to Native GitHub Copilot in Settings → Models for live account quota."
                        .to_string(),
                ),
                snapshots: Vec::new(),
                fetched_at: chrono::Utc::now(),
            });
        }

        let worker = self.get_or_spawn_worker().await?;
        let res = self
            .call_rpc(&worker, "copilot.quota", json!({}), Duration::from_secs(20))
            .await?;

        let available = res
            .get("available")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mode = res
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("github")
            .to_string();
        let note = res
            .get("note")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());

        let snapshots: Vec<AccountQuotaSnapshotRecord> = res
            .get("snapshots")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let key = item.get("key").and_then(|v| v.as_str())?.to_string();
                        let label = item
                            .get("label")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&key)
                            .to_string();
                        Some(AccountQuotaSnapshotRecord {
                            key,
                            label,
                            is_unlimited: item
                                .get("is_unlimited")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            entitlement_requests: item
                                .get("entitlement_requests")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0),
                            used_requests: item
                                .get("used_requests")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0),
                            remaining_percentage: item
                                .get("remaining_percentage")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0),
                            overage: item
                                .get("overage")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0),
                            overage_allowed: item
                                .get("overage_allowed")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            usage_allowed_when_exhausted: item
                                .get("usage_allowed_when_exhausted")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            reset_date: item
                                .get("reset_date")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(|s| s.to_string()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(AccountQuotaResponse {
            available,
            mode,
            note,
            snapshots,
            fetched_at: chrono::Utc::now(),
        })
    }
}

const SAFE_SUBPROCESS_ENV_KEYS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOME",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "LANG",
    "LC_ALL",
    "TERM",
    "NODE_ENV",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
];

fn is_safe_system_env_key(key: &str) -> bool {
    SAFE_SUBPROCESS_ENV_KEYS
        .iter()
        .any(|safe| safe.eq_ignore_ascii_case(key))
}

/// Computes which environment variable names must be stripped when spawning a Copilot sidecar
/// subprocess with `scrub_subprocess_env` enabled.
pub fn collect_scrubbed_env_keys<I>(
    env_keys: I,
    is_byok_mode: bool,
    secrets: &SecretStore,
) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut to_remove = Vec::new();
    for k in env_keys {
        if is_safe_system_env_key(&k) {
            continue;
        }
        let is_github_auth =
            k.eq_ignore_ascii_case("GITHUB_TOKEN") || k.eq_ignore_ascii_case("GH_TOKEN");
        if is_github_auth && !is_byok_mode {
            continue;
        }
        let normalized = k.replace('-', "_");
        if crate::redact::is_sensitive_key(&normalized) || secrets.is_managed_secret_key(&k) {
            to_remove.push(k);
        }
    }
    to_remove
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn subprocess_env_scrubbing_strips_secrets_and_preserves_os_vars() {
        let dir = std::env::temp_dir().join(format!("jarvis-scrub-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = SecretStore::new_in_memory(db, true);
        secrets
            .set_secret("CUSTOM_CORP_KEY", "super-secret-corp-value", "custom", "test")
            .unwrap();

        let sample_env = vec![
            "PATH".to_string(),
            "SYSTEMROOT".to_string(),
            "USERPROFILE".to_string(),
            "APPDATA".to_string(),
            "LOCALAPPDATA".to_string(),
            "TEMP".to_string(),
            "HOME".to_string(),
            "GEMINI_API_KEY".to_string(),
            "TEAMS_WEBHOOK_URL".to_string(),
            "JARVIS_API_TOKEN".to_string(),
            "GITHUB_TOKEN".to_string(),
            "CUSTOM_CORP_KEY".to_string(),
            "MY_DB_PASSWORD".to_string(),
        ];

        // In BYOK mode: strip all secrets including GITHUB_TOKEN, keep OS vars
        let byok_removed = collect_scrubbed_env_keys(sample_env.clone(), true, &secrets);
        assert!(byok_removed.contains(&"GEMINI_API_KEY".to_string()));
        assert!(byok_removed.contains(&"TEAMS_WEBHOOK_URL".to_string()));
        assert!(byok_removed.contains(&"JARVIS_API_TOKEN".to_string()));
        assert!(byok_removed.contains(&"GITHUB_TOKEN".to_string()));
        assert!(byok_removed.contains(&"CUSTOM_CORP_KEY".to_string()));
        assert!(byok_removed.contains(&"MY_DB_PASSWORD".to_string()));
        for safe in ["PATH", "SYSTEMROOT", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "HOME"] {
            assert!(!byok_removed.contains(&safe.to_string()), "{safe} must not be scrubbed");
        }

        // In native GitHub Copilot mode: preserve GITHUB_TOKEN, still strip all other secrets
        let native_removed = collect_scrubbed_env_keys(sample_env, false, &secrets);
        assert!(!native_removed.contains(&"GITHUB_TOKEN".to_string()));
        assert!(native_removed.contains(&"GEMINI_API_KEY".to_string()));
        assert!(native_removed.contains(&"TEAMS_WEBHOOK_URL".to_string()));
        assert!(native_removed.contains(&"CUSTOM_CORP_KEY".to_string()));

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_permission_request_with_advisory_judge_and_outside_workspace() {
        let params = json!({
            "approval_id": "appr-1",
            "kind": "write",
            "tool_name": "write_file",
            "tool_args": { "path": "src/main.rs" },
            "reason": "Write file src/main.rs",
            "outside_workspace": false,
            "advisory_judge": {
                "status": "completed",
                "recommendation": "approve",
                "rationale": "Routine in-workspace edit"
            }
        });
        let ev = parse_notification_event("session.permission_request", &params)
            .expect("permission event");
        match ev {
            HarnessEvent::PermissionRequest {
                approval_id,
                kind,
                tool_name,
                outside_workspace,
                advisory_judge,
                ..
            } => {
                assert_eq!(approval_id, "appr-1");
                assert_eq!(kind, "write");
                assert_eq!(tool_name, "write_file");
                assert!(!outside_workspace);
                let judge = advisory_judge.expect("advisory judge present");
                assert!(judge.is_approved());
                assert_eq!(judge.rationale.as_deref(), Some("Routine in-workspace edit"));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Fallback outside_workspace inference when omitted by older sidecar payloads
        let legacy_params = json!({
            "approval_id": "appr-2",
            "kind": "write",
            "tool_name": "write_file",
            "reason": "Write file /etc/hosts (outside working folder)"
        });
        let legacy_ev = parse_notification_event("session.permission_request", &legacy_params)
            .expect("legacy permission event");
        match legacy_ev {
            HarnessEvent::PermissionRequest {
                outside_workspace,
                advisory_judge,
                ..
            } => {
                assert!(outside_workspace);
                assert!(advisory_judge.is_none());
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_streams_cleanup_and_cancel_guard_never_evict_newer_rpc_id() {
        let session_streams: SessionStreamMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx1, _rx1) = mpsc::unbounded_channel();
        let (tx2, mut rx2) = mpsc::unbounded_channel();

        // Older RPC registers, then newer RPC replaces session_streams entry
        session_streams
            .lock()
            .await
            .insert("sess-1".to_string(), ("rpc-old".to_string(), tx1));
        session_streams
            .lock()
            .await
            .insert("sess-1".to_string(), ("rpc-new".to_string(), tx2));

        // Cleanup for rpc-old MUST NOT evict rpc-new
        remove_session_stream_if_rpc(&session_streams, "sess-1", "rpc-old").await;
        {
            let guard = session_streams.lock().await;
            let (owner, tx) = guard.get("sess-1").expect("rpc-new stream must remain");
            assert_eq!(owner, "rpc-new");
            let _ = tx.send(HarnessEvent::Delta {
                delta: "still-routed".to_string(),
                subagent_id: None,
            });
        }
        let ev = rx2.recv().await.expect("delta delivered to rpc-new");
        assert!(matches!(ev, HarnessEvent::Delta { delta, .. } if delta == "still-routed"));

        // Armed CancelSessionTurnGuard drop for rpc-old MUST NOT evict rpc-new either
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn dummy child");
        let stdin = Arc::new(Mutex::new(Some(child.stdin.take().expect("stdin"))));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let request_streams: RequestStreamMap = Arc::new(Mutex::new(HashMap::new()));
        let turn_watchdogs: TurnWatchdogMap = Arc::new(Mutex::new(HashMap::new()));
        let open_gate_requests: TurnWatchdogMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(false));

        {
            let _guard = CancelSessionTurnGuard {
                rpc_id: "rpc-old".to_string(),
                session_id: "sess-1".to_string(),
                armed: true,
                stdin: Arc::clone(&stdin),
                pending: Arc::clone(&pending),
                request_streams: Arc::clone(&request_streams),
                session_streams: Arc::clone(&session_streams),
                turn_watchdogs: Arc::clone(&turn_watchdogs),
                open_gate_requests: Arc::clone(&open_gate_requests),
                alive: Arc::clone(&alive),
            };
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            session_streams
                .lock()
                .await
                .get("sess-1")
                .map(|(id, _)| id.as_str()),
            Some("rpc-new"),
            "armed CancelSessionTurnGuard for rpc-old must not remove rpc-new"
        );

        // Disarmed guard returns immediately even outside a Tokio runtime (no panic!)
        let disarmed_res = std::thread::spawn(move || {
            let mut g = CancelSessionTurnGuard {
                rpc_id: "rpc-new".to_string(),
                session_id: "sess-1".to_string(),
                armed: true,
                stdin,
                pending,
                request_streams,
                session_streams: Arc::clone(&session_streams),
                turn_watchdogs,
                open_gate_requests,
                alive,
            };
            g.disarm();
            drop(g);
        })
        .join();
        assert!(disarmed_res.is_ok(), "dropping CancelSessionTurnGuard outside Tokio runtime must not panic");
        let _ = child.kill().await;
    }

    #[tokio::test]
    async fn idle_watchdog_pauses_during_open_human_gates_and_times_out_on_stall() {
        // 1. Open human gate survives past idle_timeout and completes cleanly once resolved
        let wd = TurnWatchdogState::new();
        wd.open_gate();
        let (tx, rx) = oneshot::channel::<&'static str>();
        let wd_clone = wd.clone();
        let waiter = tokio::spawn(async move {
            wait_for_rpc_with_idle_watchdog(
                rx,
                &wd_clone,
                Duration::from_millis(120),
                Duration::from_millis(20),
            )
            .await
        });

        // Hold gate open for 260ms (> 2x idle timeout)
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert!(
            !waiter.is_finished(),
            "watchdog MUST NOT time out while a human gate is open"
        );
        wd.close_gate();
        let _ = tx.send("approved-and-done");
        let outcome = waiter.await.expect("join");
        assert!(matches!(outcome, IdleWatchdogOutcome::Completed("approved-and-done")));

        // 2. Non-approval stall times out cleanly
        let stalled_wd = TurnWatchdogState::new();
        let (_tx2, rx2) = oneshot::channel::<&'static str>();
        let stalled = wait_for_rpc_with_idle_watchdog(
            rx2,
            &stalled_wd,
            Duration::from_millis(100),
            Duration::from_millis(20),
        )
        .await;
        assert!(
            matches!(stalled, IdleWatchdogOutcome::TimedOut),
            "idle stall with 0 open human gates must time out"
        );
    }

    #[test]
    fn sidecar_stderr_tail_and_errors_are_scrubbed_by_redact_str() {
        crate::redact::set_runtime_secrets(vec!["super-secret-runtime-val-9999".to_string()]);
        let raw_line = "sidecar crashed auth=Bearer sk-proj-abcdef1234567890abcdef token=ghp_1234567890abcdefghijklmnopqrstuv1234 custom=super-secret-runtime-val-9999";
        let scrubbed = crate::redact::redact_str(raw_line);
        assert!(!scrubbed.contains("sk-proj-abcdef1234567890abcdef"));
        assert!(!scrubbed.contains("ghp_1234567890abcdefghijklmnopqrstuv1234"));
        assert!(!scrubbed.contains("super-secret-runtime-val-9999"));
        assert!(scrubbed.contains("sidecar crashed"));
        crate::redact::set_runtime_secrets(Vec::new());
    }

    fn dummy_turn_request(timeout_ms: u64) -> HarnessTurnRequest {
        HarnessTurnRequest {
            session_id: "sess-test".to_string(),
            thread_id: "thread-test".to_string(),
            run_id: "run-test".to_string(),
            model: Some("test-model".to_string()),
            prompt: "hello".to_string(),
            attachments: Vec::new(),
            system_instruction: None,
            turn_context: None,
            working_directory: None,
            additional_directories: Vec::new(),
            skill_directories: Vec::new(),
            disabled_skills: Vec::new(),
            permission_mode: "allow-all".to_string(),
            agent_mode: "interactive".to_string(),
            mcp_servers: HashMap::new(),
            custom_tools: Vec::new(),
            custom_agents: Vec::new(),
            selected_agent: None,
            timeout_ms: Some(timeout_ms),
            idle_timeout_ms: Some(timeout_ms),
        }
    }

    #[tokio::test]
    async fn hung_sidecar_fails_health_ping_and_recycles_for_next_request_with_correlation_id() {
        let dir = std::env::temp_dir().join(format!("jarvis-copilot-recycle-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, false));

        // 1. Start with a hung sidecar: reads stdin forever, keeps stdout open, never responds to anything (including copilot.health).
        let cfg = CopilotSidecarConfig {
            mock_mode: true,
            command: "node".to_string(),
            args: vec![
                "-e".to_string(),
                "process.stdin.resume(); setInterval(() => {}, 10000);".to_string(),
            ],
            ..Default::default()
        };
        let live_cfg = Arc::new(StdRwLock::new(cfg));
        let harness = CopilotSdkHarness::new(Arc::clone(&live_cfg), secrets).with_timeouts_for_test(
            Duration::from_millis(150),
            Duration::from_millis(200),
            0,
        );

        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let err = harness
            .send_turn(dummy_turn_request(120), ev_tx)
            .await
            .expect_err("hung sidecar turn must time out");
        assert!(
            err.to_string().contains("recycled"),
            "expected recycled error message, got: {err}"
        );
        assert!(
            harness.get_existing_worker().await.is_none(),
            "hung worker must be cleared and marked dead after failed copilot.health probe"
        );

        // 2. Point config to a responsive echo sidecar that returns the received correlation_id.
        {
            let mut guard = live_cfg.write().unwrap();
            guard.args = vec![
                "-e".to_string(),
                r#"
const rl = require('readline').createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const req = JSON.parse(line);
  if (req.method === 'session.send') {
    const cid = (req.params && req.params.correlation_id) || 'missing';
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: req.id,
      result: { session_id: req.params.session_id, content: 'corr=' + cid, already_committed: false, tool_executions: [] }
    }) + '\n');
  }
});
"#
                .to_string(),
            ];
        }

        let (ev_tx2, _ev_rx2) = mpsc::unbounded_channel();
        let res = harness
            .send_turn_with_correlation(dummy_turn_request(2_000), ev_tx2, Some("corr-trace-42"))
            .await
            .expect("next request must transparently respawn healthy sidecar");
        assert_eq!(res.content, "corr=corr-trace-42");

        // 3. Graceful shutdown closes stdin so sidecar exits cleanly and clears worker slot.
        harness.shutdown().await;
        assert!(
            harness.get_existing_worker().await.is_none(),
            "worker slot must be empty after shutdown"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shutdown_closes_stdin_gracefully_and_kills_stubborn_sidecar() {
        let dir = std::env::temp_dir().join(format!("jarvis-copilot-shutdown-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, false));

        // Stubborn sidecar that ignores stdin EOF; shutdown must kill it cleanly after grace window.
        let cfg = CopilotSidecarConfig {
            mock_mode: true,
            command: "node".to_string(),
            args: vec![
                "-e".to_string(),
                r#"
const rl = require('readline').createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const req = JSON.parse(line);
  if (req.method === 'copilot.health') {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: req.id, result: { ok: true } }) + '\n');
  }
});
setInterval(() => {}, 10000);
"#
                .to_string(),
            ],
            ..Default::default()
        };
        let live_cfg = Arc::new(StdRwLock::new(cfg));
        let harness = CopilotSdkHarness::new(live_cfg, secrets).with_timeouts_for_test(
            Duration::from_millis(500),
            Duration::from_millis(120),
            0,
        );

        let worker = harness.get_or_spawn_worker().await.expect("spawn worker");
        assert!(worker.is_alive());
        let health = harness
            .call_rpc(&worker, "copilot.health", json!({}), Duration::from_secs(2))
            .await
            .expect("health ping succeeds");
        assert_eq!(health.get("ok").and_then(|v| v.as_bool()), Some(true));

        tokio::time::timeout(Duration::from_secs(2), harness.shutdown())
            .await
            .expect("shutdown completes promptly even for stubborn sidecar");
        assert!(!worker.is_alive(), "worker must be marked dead after shutdown");
        assert!(harness.get_existing_worker().await.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
