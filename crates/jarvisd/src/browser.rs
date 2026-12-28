use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

const PREFERRED_CDP_PORT_START: u16 = 9333;
const PREFERRED_CDP_PORT_END: u16 = 9433;
const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 840;
pub const MAX_OPEN_TABS: usize = 20;

/// Validates a browser navigation/tab URL, permitting only `http://`, `https://`,
/// or `about:blank` (rejecting `file://`, `chrome://`, `javascript:`, `data:`, etc.).
pub fn validate_browser_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_string());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(anyhow!("browser URL contains forbidden control characters"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let after_scheme = if lower.starts_with("https://") {
            &trimmed[8..]
        } else {
            &trimmed[7..]
        };
        if after_scheme.trim().is_empty() || after_scheme.starts_with('/') {
            return Err(anyhow!("browser URL `{trimmed}` is missing a host"));
        }
        return Ok(trimmed.to_string());
    }
    Err(anyhow!(
        "disallowed browser URL `{trimmed}`: only http://, https://, and about:blank are permitted"
    ))
}

fn build_chromium_launch_args(
    headed: bool,
    port: u16,
    profile_str: &str,
    initial_urls: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(16 + initial_urls.len());
    if !headed {
        args.push("--headless=new".to_string());
    }
    args.push(format!("--remote-debugging-port={port}"));
    args.push(format!("--user-data-dir={profile_str}"));
    args.push(format!(
        "--window-size={},{}",
        DEFAULT_VIEWPORT_WIDTH, DEFAULT_VIEWPORT_HEIGHT
    ));
    args.push("--no-first-run".to_string());
    args.push("--no-default-browser-check".to_string());
    args.push("--disable-blink-features=AutomationControlled".to_string());
    args.push("--disable-background-timer-throttling".to_string());
    args.push("--disable-backgrounding-occluded-windows".to_string());
    args.push("--disable-renderer-backgrounding".to_string());

    let valid_urls: Vec<String> = initial_urls
        .iter()
        .filter_map(|u| validate_browser_url(u).ok())
        .filter(|u| !u.eq_ignore_ascii_case("about:blank"))
        .collect();
    if valid_urls.is_empty() {
        args.push("about:blank".to_string());
    } else {
        args.extend(valid_urls);
    }
    args
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserActionSnapshot {
    pub tool: String,
    pub label: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub timestamp_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserTabOwner {
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default = "default_true")]
    pub is_agent_tab: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlWaitOutcome {
    HandedBack(Option<String>),
    TimedOut,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserHandoffState {
    pub scope_key: String,
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct BrowserControlSnapshot {
    #[cfg(test)]
    pub control_owner: String,
    #[cfg(test)]
    pub headed: bool,
    #[cfg(test)]
    pub handoff_reason: Option<String>,
    #[cfg(test)]
    pub handoff_url: Option<String>,
    #[cfg(test)]
    pub handoff_agent_id: Option<String>,
    pub handoff_thread_id: Option<String>,
    pub handoff_tab_id: Option<String>,
    pub handoff_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub ws_debugger_url: Option<String>,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub owner_thread_id: Option<String>,
    #[serde(default)]
    pub is_agent_tab: bool,
    #[serde(default)]
    pub control_owner: Option<String>,
    #[serde(default)]
    pub handoff_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserStatus {
    pub running: bool,
    pub managed: bool,
    pub cdp_endpoint: String,
    pub browser_binary: Option<String>,
    pub profile_dir: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub tabs: Vec<BrowserTabInfo>,
    pub active_target_id: Option<String>,
    pub control_owner: String,
    pub handoff_reason: Option<String>,
    pub handoff_url: Option<String>,
    pub handoff_agent_id: Option<String>,
    pub handoff_thread_id: Option<String>,
    pub handoff_tab_id: Option<String>,
    pub handoffs: Vec<BrowserHandoffState>,
    pub tab_control_owners: HashMap<String, String>,
    pub last_action: Option<BrowserActionSnapshot>,
    pub headed: bool,
}

#[derive(Debug, Deserialize)]
struct CdpListEntry {
    id: String,
    #[serde(rename = "type")]
    target_type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: Option<String>,
}

struct BrowserInner {
    cdp_port: u16,
    child: Option<Child>,
    binary: Option<String>,
    active_target_id: Option<String>,
    handoffs: HashMap<String, BrowserHandoffState>,
    control_rev: u64,
    handoff_note: Option<String>,
    last_notes_by_tab: HashMap<String, Option<String>>,
    last_notes_by_thread: HashMap<String, Option<String>>,
    last_action: Option<BrowserActionSnapshot>,
    headed: bool,
    tab_owners: HashMap<String, BrowserTabOwner>,
}

fn clean_opt(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_str_opt(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

impl BrowserInner {
    fn resolve_tab_thread(&self, tab_id: &str) -> Option<&str> {
        self.tab_owners
            .get(tab_id)
            .and_then(|o| o.thread_id.as_deref())
    }

    fn handoff_matches_query(
        &self,
        h: &BrowserHandoffState,
        thread_id: Option<&str>,
        tab_id: Option<&str>,
    ) -> bool {
        let q_thread = clean_str_opt(thread_id);
        let q_tab = clean_str_opt(tab_id);

        // 1. Global handoff pauses every thread and tab.
        if h.tab_id.is_none() && h.thread_id.is_none() {
            return true;
        }
        // 2. Unscoped legacy query matches any active handoff.
        if q_thread.is_none() && q_tab.is_none() {
            return true;
        }
        // 3. When both handoff and query name a tab, require exact tab match.
        if let (Some(ht), Some(qt)) = (h.tab_id.as_deref(), q_tab) {
            return ht == qt;
        }
        // 4. Handoff is tab-scoped and query only specifies thread_id.
        if let Some(ht) = h.tab_id.as_deref() {
            let h_thread = h
                .thread_id
                .as_deref()
                .or_else(|| self.resolve_tab_thread(ht));
            return q_thread.is_some() && h_thread == q_thread;
        }
        // 5. Handoff is thread-scoped (no specific tab_id).
        if let Some(hth) = h.thread_id.as_deref() {
            if q_thread == Some(hth) {
                return true;
            }
            if let Some(qt) = q_tab {
                if self.resolve_tab_thread(qt) == Some(hth) {
                    return true;
                }
            }
        }
        false
    }

    fn is_human_in_control_for(&self, thread_id: Option<&str>, tab_id: Option<&str>) -> bool {
        self.handoffs
            .values()
            .any(|h| self.handoff_matches_query(h, thread_id, tab_id))
    }

    fn handoff_for_tab(&self, tab_id: &str) -> Option<&BrowserHandoffState> {
        let qt = tab_id.trim();
        if qt.is_empty() {
            return None;
        }
        if let Some(exact) = self
            .handoffs
            .values()
            .find(|h| h.tab_id.as_deref() == Some(qt))
        {
            return Some(exact);
        }
        if let Some(owner_tid) = self.resolve_tab_thread(qt) {
            if let Some(thread_h) = self
                .handoffs
                .values()
                .find(|h| h.tab_id.is_none() && h.thread_id.as_deref() == Some(owner_tid))
            {
                return Some(thread_h);
            }
        }
        self.handoffs
            .values()
            .find(|h| h.tab_id.is_none() && h.thread_id.is_none())
    }

    fn primary_handoff(&self) -> Option<&BrowserHandoffState> {
        if self.handoffs.is_empty() {
            return None;
        }
        if let Some(active_id) = self.active_target_id.as_deref() {
            if let Some(active_h) = self.handoff_for_tab(active_id) {
                return Some(active_h);
            }
        }
        self.handoffs
            .values()
            .max_by(|a, b| {
                a.started_at_ms
                    .cmp(&b.started_at_ms)
                    .then_with(|| b.scope_key.cmp(&a.scope_key))
            })
    }

    fn sorted_handoffs(&self) -> Vec<BrowserHandoffState> {
        let mut list: Vec<BrowserHandoffState> = self.handoffs.values().cloned().collect();
        list.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then_with(|| a.scope_key.cmp(&b.scope_key))
        });
        list
    }

    fn tab_control_owners_map(&self, tabs: &[BrowserTabInfo]) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for tab in tabs {
            if self.handoff_for_tab(&tab.id).is_some() {
                map.insert(tab.id.clone(), "human".to_string());
            }
        }
        for h in self.handoffs.values() {
            if let Some(ref tid) = h.tab_id {
                map.insert(tid.clone(), "human".to_string());
            }
        }
        map
    }

    fn last_handoff_note_for(&self, thread_id: Option<&str>, tab_id: Option<&str>) -> Option<String> {
        if let Some(qt) = clean_str_opt(tab_id) {
            if let Some(note) = self.last_notes_by_tab.get(qt) {
                return note.clone();
            }
        }
        if let Some(qth) = clean_str_opt(thread_id) {
            if let Some(note) = self.last_notes_by_thread.get(qth) {
                return note.clone();
            }
        }
        if clean_str_opt(thread_id).is_none() && clean_str_opt(tab_id).is_none() {
            return self.handoff_note.clone();
        }
        None
    }

    fn summary_control_fields(
        &self,
    ) -> (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        if let Some(h) = self.primary_handoff() {
            (
                "human".to_string(),
                h.reason.clone(),
                h.url.clone(),
                h.agent_id.clone(),
                h.thread_id.clone(),
                h.tab_id.clone(),
            )
        } else {
            ("agent".to_string(), None, None, None, None, None)
        }
    }
}

/// Manages a shared Chromium instance exposing a Chrome DevTools Protocol (CDP)
/// endpoint (`http://127.0.0.1:<port>`) with a persistent profile (`./data/chromium-profile`).
/// Both Playwright MCP (used by running agents) and the Jarvis UI Browser Stage
/// connect to this exact same CDP instance so human & agent see and control the same tabs.
pub struct BrowserManager {
    profile_dir: PathBuf,
    http: reqwest::Client,
    start_lock: tokio::sync::Mutex<()>,
    control_tx: watch::Sender<u64>,
    inner: Mutex<BrowserInner>,
}

impl BrowserManager {
    pub fn new(profile_dir: PathBuf) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let initial_port = std::env::var("JARVIS_CDP_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|&p| p >= 1024)
            .unwrap_or(PREFERRED_CDP_PORT_START);
        let (control_tx, _control_rx) = watch::channel(0u64);
        Self {
            profile_dir,
            http,
            start_lock: tokio::sync::Mutex::new(()),
            control_tx,
            inner: Mutex::new(BrowserInner {
                cdp_port: initial_port,
                child: None,
                binary: detect_chromium_binary().map(|p| p.to_string_lossy().to_string()),
                active_target_id: None,
                handoffs: HashMap::new(),
                control_rev: 0,
                handoff_note: None,
                last_notes_by_tab: HashMap::new(),
                last_notes_by_thread: HashMap::new(),
                last_action: None,
                headed: false,
                tab_owners: HashMap::new(),
            }),
        }
    }

    pub fn cdp_port(&self) -> u16 {
        self.inner.lock().expect("browser mutex poisoned").cdp_port
    }

    pub fn cdp_endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.cdp_port())
    }

    pub fn viewport_size(&self) -> (u32, u32) {
        (DEFAULT_VIEWPORT_WIDTH, DEFAULT_VIEWPORT_HEIGHT)
    }

    /// Returns `true` when any human handoff lock is currently active (backward-compatible summary).
    #[allow(dead_code)]
    pub fn is_human_in_control(&self) -> bool {
        !self
            .inner
            .lock()
            .expect("browser mutex poisoned")
            .handoffs
            .is_empty()
    }

    /// Returns `true` only when human control applies to the specified `thread_id` / `tab_id`
    /// (or when a legacy unscoped global handoff is active).
    pub fn is_human_in_control_for(&self, thread_id: Option<&str>, tab_id: Option<&str>) -> bool {
        self.inner
            .lock()
            .expect("browser mutex poisoned")
            .is_human_in_control_for(thread_id, tab_id)
    }

    #[allow(dead_code)]
    pub fn is_human_in_control_for_thread(&self, thread_id: &str) -> bool {
        self.is_human_in_control_for(Some(thread_id), None)
    }

    #[allow(dead_code)]
    pub fn is_human_in_control_for_tab(&self, tab_id: &str) -> bool {
        self.is_human_in_control_for(None, Some(tab_id))
    }

    pub fn control_snapshot(&self) -> BrowserControlSnapshot {
        let guard = self.inner.lock().expect("browser mutex poisoned");
        let (
            _control_owner,
            _handoff_reason,
            _handoff_url,
            _handoff_agent_id,
            handoff_thread_id,
            handoff_tab_id,
        ) = guard.summary_control_fields();
        BrowserControlSnapshot {
            #[cfg(test)]
            control_owner: _control_owner,
            #[cfg(test)]
            headed: guard.headed,
            #[cfg(test)]
            handoff_reason: _handoff_reason,
            #[cfg(test)]
            handoff_url: _handoff_url,
            #[cfg(test)]
            handoff_agent_id: _handoff_agent_id,
            handoff_thread_id,
            handoff_tab_id,
            handoff_note: guard.handoff_note.clone(),
        }
    }

    #[allow(dead_code)]
    pub fn take_over(
        &self,
        reason: Option<String>,
        url: Option<String>,
        thread_id: Option<String>,
        agent_id: Option<String>,
    ) {
        let _ = self.take_over_for(reason, url, thread_id, agent_id, None);
    }

    /// Acquires human control scoped to a specific tab (preferred) or thread (fallback),
    /// or globally when neither `tab_id` nor `thread_id` is supplied.
    pub fn take_over_for(
        &self,
        reason: Option<String>,
        url: Option<String>,
        thread_id: Option<String>,
        agent_id: Option<String>,
        tab_id: Option<String>,
    ) -> BrowserHandoffState {
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        let clean_tab = clean_opt(tab_id);
        let mut clean_thread = clean_opt(thread_id);
        let mut clean_agent = clean_opt(agent_id);

        if let Some(ref tab) = clean_tab {
            if let Some(owner) = guard.tab_owners.get(tab) {
                if clean_thread.is_none() {
                    clean_thread = owner.thread_id.clone();
                }
                if clean_agent.is_none() && !owner.agent_id.is_empty() {
                    clean_agent = Some(owner.agent_id.clone());
                }
            }
        }

        let scope_key = if let Some(ref tab) = clean_tab {
            format!("tab:{tab}")
        } else if let Some(ref tid) = clean_thread {
            format!("thread:{tid}")
        } else {
            "global".to_string()
        };

        let state = BrowserHandoffState {
            scope_key: scope_key.clone(),
            tab_id: clean_tab.clone(),
            thread_id: clean_thread.clone(),
            agent_id: clean_agent,
            reason: clean_opt(reason),
            url: clean_opt(url),
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        };

        guard.handoffs.insert(scope_key, state.clone());
        if let Some(ref tab) = clean_tab {
            guard.last_notes_by_tab.remove(tab);
        }
        if let Some(ref tid) = clean_thread {
            guard.last_notes_by_thread.remove(tid);
        }
        if clean_tab.is_none() && clean_thread.is_none() {
            guard.handoff_note = None;
        }
        guard.control_rev = guard.control_rev.wrapping_add(1);
        let _ = self.control_tx.send(guard.control_rev);
        state
    }

    #[allow(dead_code)]
    pub fn hand_back(&self, note: Option<String>) {
        let _ = self.hand_back_for(note, None, None);
    }

    /// Releases human control for the targeted `thread_id` / `tab_id` (or all active locks
    /// when both are omitted), returning the handoff entries that were released.
    pub fn hand_back_for(
        &self,
        note: Option<String>,
        thread_id: Option<&str>,
        tab_id: Option<&str>,
    ) -> Vec<BrowserHandoffState> {
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        let clean_note = clean_opt(note);
        let q_thread = clean_str_opt(thread_id);
        let q_tab = clean_str_opt(tab_id);

        let keys_to_remove: Vec<String> = if q_thread.is_none() && q_tab.is_none() {
            guard.handoffs.keys().cloned().collect()
        } else {
            let mut matched: Vec<String> = guard
                .handoffs
                .iter()
                .filter_map(|(key, h)| {
                    if let Some(qt) = q_tab {
                        let tab_matches = h.tab_id.as_deref() == Some(qt);
                        let thread_wide_matches = h.tab_id.is_none()
                            && h.thread_id.is_some()
                            && (q_thread.is_some() && h.thread_id.as_deref() == q_thread
                                || guard.resolve_tab_thread(qt) == h.thread_id.as_deref());
                        if tab_matches || thread_wide_matches {
                            return Some(key.clone());
                        }
                        None
                    } else if let Some(qth) = q_thread {
                        let thread_matches = h.thread_id.as_deref() == Some(qth);
                        let owned_tab_matches = h
                            .tab_id
                            .as_deref()
                            .and_then(|ht| guard.resolve_tab_thread(ht))
                            == Some(qth);
                        if thread_matches || owned_tab_matches {
                            return Some(key.clone());
                        }
                        None
                    } else {
                        None
                    }
                })
                .collect();

            // If no scoped lock matched, release a fallback global lock if one exists so callers
            // are never trapped behind an unattributed takeover.
            if matched.is_empty() && guard.handoffs.contains_key("global") {
                matched.push("global".to_string());
            }
            matched
        };

        let mut removed = Vec::with_capacity(keys_to_remove.len());
        for key in keys_to_remove {
            if let Some(entry) = guard.handoffs.remove(&key) {
                removed.push(entry);
            }
        }

        guard.handoff_note = clean_note.clone();
        for entry in &removed {
            if let Some(ref tab) = entry.tab_id {
                guard
                    .last_notes_by_tab
                    .insert(tab.clone(), clean_note.clone());
            }
            if let Some(ref tid) = entry.thread_id {
                guard
                    .last_notes_by_thread
                    .insert(tid.clone(), clean_note.clone());
            }
        }
        if let Some(qt) = q_tab {
            guard
                .last_notes_by_tab
                .insert(qt.to_string(), clean_note.clone());
        }
        if let Some(qth) = q_thread {
            guard
                .last_notes_by_thread
                .insert(qth.to_string(), clean_note.clone());
        }

        guard.control_rev = guard.control_rev.wrapping_add(1);
        let _ = self.control_tx.send(guard.control_rev);
        removed
    }

    /// Suspends cleanly while any human handoff lock is active and wakes immediately when
    /// `hand_back(...)` releases it (legacy unscoped helper).
    #[allow(dead_code)]
    pub async fn wait_for_agent_control(&self, timeout: Duration) -> ControlWaitOutcome {
        self.wait_for_agent_control_for(None, None, timeout).await
    }

    /// Suspends cleanly ONLY while the specified `thread_id` / `tab_id` is under human control,
    /// allowing unrelated threads/tabs to proceed concurrently without blocking.
    pub async fn wait_for_agent_control_for(
        &self,
        thread_id: Option<&str>,
        tab_id: Option<&str>,
        timeout: Duration,
    ) -> ControlWaitOutcome {
        let mut rx = {
            let guard = self.inner.lock().expect("browser mutex poisoned");
            if !guard.is_human_in_control_for(thread_id, tab_id) {
                return ControlWaitOutcome::HandedBack(
                    guard.last_handoff_note_for(thread_id, tab_id),
                );
            }
            self.control_tx.subscribe()
        };

        let wait_fut = async {
            loop {
                if rx.changed().await.is_err() {
                    break;
                }
                let _ = *rx.borrow_and_update();
                let guard = self.inner.lock().expect("browser mutex poisoned");
                if !guard.is_human_in_control_for(thread_id, tab_id) {
                    break;
                }
            }
        };

        match tokio::time::timeout(timeout, wait_fut).await {
            Ok(()) => {
                let note = self
                    .inner
                    .lock()
                    .expect("browser mutex poisoned")
                    .last_handoff_note_for(thread_id, tab_id);
                ControlWaitOutcome::HandedBack(note)
            }
            Err(_) => ControlWaitOutcome::TimedOut,
        }
    }

    #[allow(dead_code)]
    pub async fn wait_for_agent_control_for_thread(
        &self,
        thread_id: &str,
        timeout: Duration,
    ) -> ControlWaitOutcome {
        self.wait_for_agent_control_for(Some(thread_id), None, timeout)
            .await
    }

    #[allow(dead_code)]
    pub async fn wait_for_agent_control_for_tab(
        &self,
        tab_id: &str,
        timeout: Duration,
    ) -> ControlWaitOutcome {
        self.wait_for_agent_control_for(None, Some(tab_id), timeout)
            .await
    }

    pub fn record_agent_action(
        &self,
        agent_id: Option<String>,
        tool: impl Into<String>,
        label: impl Into<String>,
        url: Option<String>,
    ) -> BrowserActionSnapshot {
        self.record_agent_action_for_thread(agent_id, None, tool, label, url)
    }

    pub fn record_agent_action_for_thread(
        &self,
        agent_id: Option<String>,
        thread_id: Option<String>,
        tool: impl Into<String>,
        label: impl Into<String>,
        url: Option<String>,
    ) -> BrowserActionSnapshot {
        let snapshot = BrowserActionSnapshot {
            tool: tool.into(),
            label: label.into(),
            url: clean_opt(url),
            agent_id: clean_opt(agent_id),
            thread_id: clean_opt(thread_id),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        };
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        guard.last_action = Some(snapshot.clone());
        snapshot
    }

    pub fn claim_tab_for_agent(
        &self,
        tab_id: &str,
        agent_id: impl Into<String>,
        label: impl Into<String>,
        mission_id: Option<String>,
    ) {
        let clean_tab_id = tab_id.trim();
        let clean_agent_id = agent_id.into().trim().to_string();
        if clean_tab_id.is_empty() || clean_agent_id.is_empty() {
            return;
        }
        let raw_label = label.into();
        let clean_label = if raw_label.trim().is_empty() {
            clean_agent_id.clone()
        } else {
            raw_label.trim().to_string()
        };
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        let existing_thread_id = guard
            .tab_owners
            .get(clean_tab_id)
            .and_then(|o| o.thread_id.clone());
        guard.tab_owners.insert(
            clean_tab_id.to_string(),
            BrowserTabOwner {
                agent_id: clean_agent_id,
                label: clean_label,
                mission_id: clean_opt(mission_id),
                thread_id: existing_thread_id,
                is_agent_tab: true,
            },
        );
    }

    pub fn claim_tab_for_thread(
        &self,
        tab_id: &str,
        thread_id: impl Into<String>,
        agent_id: Option<String>,
        label: Option<String>,
        mission_id: Option<String>,
        is_agent_tab: bool,
    ) {
        let clean_tab_id = tab_id.trim();
        let clean_thread_id = thread_id.into().trim().to_string();
        if clean_tab_id.is_empty() || clean_thread_id.is_empty() {
            return;
        }
        let clean_agent = clean_opt(agent_id).unwrap_or_default();
        let clean_label = clean_opt(label).unwrap_or_else(|| clean_agent.clone());
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        guard.tab_owners.insert(
            clean_tab_id.to_string(),
            BrowserTabOwner {
                agent_id: clean_agent,
                label: clean_label,
                mission_id: clean_opt(mission_id),
                thread_id: Some(clean_thread_id),
                is_agent_tab,
            },
        );
    }

    pub fn associate_active_tab_with_thread_if_unowned(
        &self,
        thread_id: &str,
        agent_id: Option<String>,
        label: Option<String>,
        mission_id: Option<String>,
        is_agent_tab: bool,
    ) {
        let clean_thread_id = thread_id.trim();
        if clean_thread_id.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        let Some(active_id) = guard.active_target_id.clone() else {
            return;
        };
        let needs_thread = match guard.tab_owners.get(&active_id) {
            None => true,
            Some(owner) => owner.thread_id.is_none(),
        };
        if !needs_thread {
            return;
        }
        let clean_agent = clean_opt(agent_id).unwrap_or_default();
        let clean_label = clean_opt(label).unwrap_or_else(|| clean_agent.clone());
        let entry = guard.tab_owners.entry(active_id).or_insert_with(|| BrowserTabOwner {
            agent_id: clean_agent.clone(),
            label: clean_label.clone(),
            mission_id: clean_opt(mission_id.clone()),
            thread_id: Some(clean_thread_id.to_string()),
            is_agent_tab,
        });
        entry.thread_id = Some(clean_thread_id.to_string());
        if entry.agent_id.is_empty() && !clean_agent.is_empty() {
            entry.agent_id = clean_agent;
        }
        if entry.label.is_empty() && !clean_label.is_empty() {
            entry.label = clean_label;
        }
        if entry.mission_id.is_none() {
            entry.mission_id = clean_opt(mission_id);
        }
        if is_agent_tab {
            entry.is_agent_tab = true;
        }
    }

    pub fn clear_tab_owner(&self, tab_id: &str) {
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        guard.tab_owners.remove(tab_id.trim());
    }

    #[cfg(test)]
    pub fn get_tab_owner(&self, tab_id: &str) -> Option<BrowserTabOwner> {
        let guard = self.inner.lock().expect("browser mutex poisoned");
        guard.tab_owners.get(tab_id.trim()).cloned()
    }

    pub async fn is_cdp_reachable(&self) -> bool {
        self.is_cdp_reachable_on(self.cdp_port()).await
    }

    async fn is_cdp_reachable_on(&self, port: u16) -> bool {
        let url = format!("http://127.0.0.1:{port}/json/version");
        match self.http.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
                Ok(val) => {
                    val.get("webSocketDebuggerUrl").is_some() || val.get("Browser").is_some()
                }
                Err(_) => false,
            },
            _ => false,
        }
    }

    pub async fn list_tabs(&self) -> Vec<BrowserTabInfo> {
        let url = format!("{}/json/list", self.cdp_endpoint());
        let Ok(resp) = self.http.get(&url).send().await else {
            return Vec::new();
        };
        let Ok(entries) = resp.json::<Vec<CdpListEntry>>().await else {
            return Vec::new();
        };
        let page_entries: Vec<CdpListEntry> = entries
            .into_iter()
            .filter(|e| e.target_type == "page")
            .filter(|e| !e.url.starts_with("devtools://"))
            .collect();

        let live_ids: HashSet<&str> = page_entries.iter().map(|e| e.id.as_str()).collect();
        let (owners_snapshot, tab_handoff_meta) = {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            guard.tab_owners.retain(|id, _| live_ids.contains(id.as_str()));
            let prev_handoff_len = guard.handoffs.len();
            guard.handoffs.retain(|_, h| match h.tab_id.as_deref() {
                Some(tid) => live_ids.contains(tid),
                None => true,
            });
            if guard.handoffs.len() != prev_handoff_len {
                guard.control_rev = guard.control_rev.wrapping_add(1);
                let _ = self.control_tx.send(guard.control_rev);
            }
            let meta: HashMap<String, (String, Option<String>)> = page_entries
                .iter()
                .map(|e| {
                    if let Some(h) = guard.handoff_for_tab(&e.id) {
                        (e.id.clone(), ("human".to_string(), h.reason.clone()))
                    } else {
                        (e.id.clone(), ("agent".to_string(), None))
                    }
                })
                .collect();
            (guard.tab_owners.clone(), meta)
        };

        page_entries
            .into_iter()
            .map(|e| {
                let owner = owners_snapshot.get(&e.id);
                let (tab_control_owner, tab_handoff_reason) = tab_handoff_meta
                    .get(&e.id)
                    .cloned()
                    .unwrap_or_else(|| ("agent".to_string(), None));
                BrowserTabInfo {
                    id: e.id,
                    title: if e.title.trim().is_empty() {
                        if e.url.is_empty() {
                            "New Tab".to_string()
                        } else {
                            e.url.clone()
                        }
                    } else {
                        e.title
                    },
                    url: e.url,
                    ws_debugger_url: e.ws_url,
                    owner_agent_id: owner
                        .map(|o| o.agent_id.clone())
                        .filter(|s| !s.is_empty()),
                    owner_label: owner
                        .map(|o| o.label.clone())
                        .filter(|s| !s.is_empty()),
                    owner_thread_id: owner.and_then(|o| o.thread_id.clone()),
                    is_agent_tab: owner.map(|o| o.is_agent_tab).unwrap_or(false),
                    control_owner: Some(tab_control_owner),
                    handoff_reason: tab_handoff_reason,
                }
            })
            .collect()
    }

    pub async fn status(&self) -> BrowserStatus {
        let running = self.is_cdp_reachable().await;
        let tabs = if running {
            self.list_tabs().await
        } else {
            Vec::new()
        };

        let (
            managed,
            binary,
            active_target_id,
            control_owner,
            handoff_reason,
            handoff_url,
            handoff_agent_id,
            handoff_thread_id,
            handoff_tab_id,
            handoffs,
            tab_control_owners,
            last_action,
            headed,
        ) = {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            // Clean up exited child handle if needed
            if let Some(child) = guard.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    guard.child = None;
                }
            }
            if running {
                let still_exists = guard
                    .active_target_id
                    .as_ref()
                    .map(|id| tabs.iter().any(|t| &t.id == id))
                    .unwrap_or(false);
                if !still_exists {
                    guard.active_target_id = tabs.first().map(|t| t.id.clone());
                }
            } else {
                guard.active_target_id = None;
            }
            let (
                control_owner,
                handoff_reason,
                handoff_url,
                handoff_agent_id,
                handoff_thread_id,
                handoff_tab_id,
            ) = guard.summary_control_fields();
            let handoffs = guard.sorted_handoffs();
            let tab_control_owners = guard.tab_control_owners_map(&tabs);
            (
                guard.child.is_some(),
                guard.binary.clone(),
                guard.active_target_id.clone(),
                control_owner,
                handoff_reason,
                handoff_url,
                handoff_agent_id,
                handoff_thread_id,
                handoff_tab_id,
                handoffs,
                tab_control_owners,
                guard.last_action.clone(),
                guard.headed,
            )
        };

        BrowserStatus {
            running,
            managed,
            cdp_endpoint: self.cdp_endpoint(),
            browser_binary: binary,
            profile_dir: self.profile_dir.to_string_lossy().to_string(),
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            tabs,
            active_target_id,
            control_owner,
            handoff_reason,
            handoff_url,
            handoff_agent_id,
            handoff_thread_id,
            handoff_tab_id,
            handoffs,
            tab_control_owners,
            last_action,
            headed,
        }
    }

    /// Ensure the shared Chromium CDP instance is running, spawning it if necessary.
    pub async fn ensure_running(&self) -> Result<BrowserStatus> {
        let _guard = self.start_lock.lock().await;

        if self.is_cdp_reachable().await {
            let tabs = self.list_tabs().await;
            if tabs.is_empty() {
                let _ = self.new_tab(Some("about:blank")).await;
            }
            return Ok(self.status().await);
        }

        let desired_headed = self.inner.lock().expect("browser mutex poisoned").headed;
        self.spawn_managed_chromium_locked(desired_headed, None, &[])
            .await?;
        Ok(self.status().await)
    }

    /// Switch managed Chromium between visible native headed mode (`headed = true`) and
    /// background `--headless=new` mode (`headed = false`), preserving `--user-data-dir`,
    /// `--remote-debugging-port`, and open non-blank tabs.
    pub async fn set_headed_mode(&self, headed: bool) -> Result<BrowserStatus> {
        let _guard = self.start_lock.lock().await;

        let was_running = self.is_cdp_reachable().await;
        let (current_headed, current_port, has_managed_child) = {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            if let Some(child) = guard.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    guard.child = None;
                }
            }
            (guard.headed, guard.cdp_port, guard.child.is_some())
        };

        if was_running && current_headed == headed {
            return Ok(self.status().await);
        }

        let mut preserved_urls: Vec<String> = Vec::new();
        let mut preserved_owners_by_url: HashMap<String, BrowserTabOwner> = HashMap::new();
        let mut preserved_handoffs_by_url: HashMap<String, BrowserHandoffState> = HashMap::new();
        let mut active_url: Option<String> = None;

        if was_running {
            if !has_managed_child {
                return Err(anyhow!(
                    "Cannot toggle headed mode on an externally managed Chromium CDP instance"
                ));
            }
            let tabs = self.list_tabs().await;
            let (active_id, owners_snapshot, handoffs_snapshot) = {
                let guard = self.inner.lock().expect("browser mutex poisoned");
                (
                    guard.active_target_id.clone(),
                    guard.tab_owners.clone(),
                    guard.handoffs.clone(),
                )
            };

            for tab in &tabs {
                let u = tab.url.trim();
                let is_blank = u.is_empty()
                    || u.eq_ignore_ascii_case("about:blank")
                    || u.starts_with("chrome://newtab")
                    || u.starts_with("edge://newtab");
                if !is_blank {
                    preserved_urls.push(u.to_string());
                    if let Some(owner) = owners_snapshot.get(&tab.id) {
                        preserved_owners_by_url.insert(u.to_string(), owner.clone());
                    }
                    if let Some(h) = handoffs_snapshot
                        .values()
                        .find(|h| h.tab_id.as_deref() == Some(tab.id.as_str()))
                    {
                        preserved_handoffs_by_url.insert(u.to_string(), h.clone());
                    }
                    if active_id.as_deref() == Some(tab.id.as_str()) {
                        active_url = Some(u.to_string());
                    }
                }
            }

            self.kill_managed_child_async().await;

            // Wait briefly for Chromium to release the CDP port and profile lock cleanly
            for _ in 0..30 {
                if is_port_free(current_port) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        let preferred_port = if was_running {
            Some(current_port)
        } else {
            None
        };

        self.spawn_managed_chromium_locked(headed, preferred_port, &preserved_urls)
            .await?;

        // Re-associate preserved tab owners, tab-scoped handoffs & active tab by URL best-effort
        if !preserved_owners_by_url.is_empty()
            || !preserved_handoffs_by_url.is_empty()
            || active_url.is_some()
        {
            let new_tabs = self.list_tabs().await;
            let mut matched_active_id: Option<String> = None;
            for tab in &new_tabs {
                if let Some(owner) = preserved_owners_by_url.get(tab.url.trim()) {
                    if let Some(ref tid) = owner.thread_id {
                        self.claim_tab_for_thread(
                            &tab.id,
                            tid.clone(),
                            if owner.agent_id.is_empty() {
                                None
                            } else {
                                Some(owner.agent_id.clone())
                            },
                            if owner.label.is_empty() {
                                None
                            } else {
                                Some(owner.label.clone())
                            },
                            owner.mission_id.clone(),
                            owner.is_agent_tab,
                        );
                    } else if !owner.agent_id.is_empty() {
                        self.claim_tab_for_agent(
                            &tab.id,
                            owner.agent_id.clone(),
                            owner.label.clone(),
                            owner.mission_id.clone(),
                        );
                    }
                }
                if let Some(prev_h) = preserved_handoffs_by_url.get(tab.url.trim()) {
                    self.take_over_for(
                        prev_h.reason.clone(),
                        prev_h.url.clone(),
                        prev_h.thread_id.clone(),
                        prev_h.agent_id.clone(),
                        Some(tab.id.clone()),
                    );
                }
                if matched_active_id.is_none()
                    && active_url
                        .as_deref()
                        .map(|u| tab.url.trim() == u)
                        .unwrap_or(false)
                {
                    matched_active_id = Some(tab.id.clone());
                }
            }
            if let Some(tid) = matched_active_id {
                let _ = self.activate_tab(&tid).await;
            }
        }

        Ok(self.status().await)
    }

    async fn spawn_managed_chromium_locked(
        &self,
        headed: bool,
        preferred_port: Option<u16>,
        initial_urls: &[String],
    ) -> Result<()> {
        // Clean up any stale previously managed child before spawning a new one
        self.kill_managed_child_async().await;

        let bin = detect_chromium_binary().ok_or_else(|| {
            anyhow!(
                "No Chromium browser (Chrome, Edge, or Playwright Chromium) found on this system."
            )
        })?;

        std::fs::create_dir_all(&self.profile_dir).with_context(|| {
            format!(
                "failed to create persistent browser profile dir {}",
                self.profile_dir.display()
            )
        })?;

        let abs_profile = std::fs::canonicalize(&self.profile_dir)
            .unwrap_or_else(|_| self.profile_dir.clone());
        let profile_str = {
            let s = abs_profile.to_string_lossy().to_string();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        };

        // Pick a free local port so we never collide with VS Code / DevTools on 9222.
        // Prefer the previously used port (for seamless popout/headed restart) or JARVIS_CDP_PORT.
        let env_port = std::env::var("JARVIS_CDP_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|&p| p >= 1024);
        let port = match preferred_port {
            Some(p) if is_port_free(p) => p,
            _ => match env_port {
                Some(p) if is_port_free(p) => p,
                _ => find_free_port(PREFERRED_CDP_PORT_START, PREFERRED_CDP_PORT_END)
                    .ok_or_else(|| {
                        anyhow!("No free local TCP port found for shared Chromium CDP")
                    })?,
            },
        };

        let args = build_chromium_launch_args(headed, port, &profile_str, initial_urls);

        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(windows)]
        if !headed {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn Chromium at {}", bin.display()))?;

        {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            guard.cdp_port = port;
            guard.child = Some(child);
            guard.binary = Some(bin.to_string_lossy().to_string());
            guard.headed = headed;
        }

        info!(
            binary = %bin.display(),
            cdp = %self.cdp_endpoint(),
            profile = %profile_str,
            headed = headed,
            "Launched shared CDP Chromium browser"
        );

        // Poll until CDP responds (up to 12 seconds)
        for _ in 0..48 {
            if self.is_cdp_reachable_on(port).await {
                let tabs = self.list_tabs().await;
                if !tabs.is_empty() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        if self.is_cdp_reachable_on(port).await {
            let _ = self.new_tab(Some("about:blank")).await;
            return Ok(());
        }

        // Prevent zombie Chrome from holding a lock on data/chromium-profile
        self.kill_managed_child_async().await;

        Err(anyhow!(
            "Shared Chromium started but CDP port {} did not become ready in time",
            port
        ))
    }

    fn take_managed_child(&self) -> Option<Child> {
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        guard.active_target_id = None;
        guard.child.take()
    }

    fn kill_child_blocking(mut child: Child) {
        let _pid = child.id();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &_pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn kill_managed_child(&self) {
        if let Some(child) = self.take_managed_child() {
            Self::kill_child_blocking(child);
        }
    }

    async fn kill_managed_child_async(&self) {
        if let Some(child) = self.take_managed_child() {
            let _ = tokio::task::spawn_blocking(move || Self::kill_child_blocking(child)).await;
        }
    }

    pub async fn stop(&self) -> Result<()> {
        let _guard = self.start_lock.lock().await;
        self.kill_managed_child_async().await;
        {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            guard.headed = false;
            guard.tab_owners.clear();
            if !guard.handoffs.is_empty() {
                guard.handoffs.clear();
                guard.control_rev = guard.control_rev.wrapping_add(1);
                let _ = self.control_tx.send(guard.control_rev);
            }
        }
        info!("Stopped managed shared Chromium browser");
        Ok(())
    }

    pub async fn new_tab(&self, url: Option<&str>) -> Result<BrowserTabInfo> {
        let target_url = validate_browser_url(url.unwrap_or("about:blank"))?;

        let existing_tabs = self.list_tabs().await;
        if existing_tabs.len() >= MAX_OPEN_TABS {
            return Err(anyhow!(
                "maximum open browser tabs ({MAX_OPEN_TABS}) reached; close an existing tab before opening a new one"
            ));
        }

        let encoded: String = url_encode_query(&target_url);
        let endpoint = format!("{}/json/new?{}", self.cdp_endpoint(), encoded);

        // Newer Chrome requires PUT for /json/new; fall back to GET if needed
        let resp = match self.http.put(&endpoint).send().await {
            Ok(r) if r.status().is_success() => r,
            _ => self
                .http
                .get(&endpoint)
                .send()
                .await
                .context("failed to open new browser tab via CDP")?,
        };

        let entry = resp
            .json::<CdpListEntry>()
            .await
            .context("failed to parse new CDP tab response")?;
        let info = BrowserTabInfo {
            id: entry.id.clone(),
            title: if entry.title.trim().is_empty() {
                target_url.clone()
            } else {
                entry.title
            },
            url: if entry.url.is_empty() {
                target_url
            } else {
                entry.url
            },
            ws_debugger_url: entry.ws_url,
            owner_agent_id: None,
            owner_label: None,
            owner_thread_id: None,
            is_agent_tab: false,
            control_owner: Some("agent".to_string()),
            handoff_reason: None,
        };
        {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            guard.active_target_id = Some(info.id.clone());
        }
        Ok(info)
    }

    pub async fn activate_tab(&self, target_id: &str) -> Result<()> {
        let endpoint = format!("{}/json/activate/{}", self.cdp_endpoint(), target_id);
        let _ = self.http.get(&endpoint).send().await;
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        guard.active_target_id = Some(target_id.to_string());
        Ok(())
    }

    pub async fn close_tab(&self, target_id: &str) -> Result<()> {
        let endpoint = format!("{}/json/close/{}", self.cdp_endpoint(), target_id);
        let _ = self.http.get(&endpoint).send().await;
        let mut guard = self.inner.lock().expect("browser mutex poisoned");
        if guard.active_target_id.as_deref() == Some(target_id) {
            guard.active_target_id = None;
        }
        guard.tab_owners.remove(target_id);
        let prev_len = guard.handoffs.len();
        guard
            .handoffs
            .retain(|_, h| h.tab_id.as_deref() != Some(target_id));
        if guard.handoffs.len() != prev_len {
            guard.control_rev = guard.control_rev.wrapping_add(1);
            let _ = self.control_tx.send(guard.control_rev);
        }
        Ok(())
    }

    pub async fn get_tab_ws_url(&self, target_id: &str) -> Result<String> {
        let tabs = self.list_tabs().await;
        let tab = tabs
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| anyhow!("browser tab `{target_id}` not found"))?;
        Ok(tab
            .ws_debugger_url
            .unwrap_or_else(|| format!("ws://127.0.0.1:{}/devtools/page/{}", self.cdp_port(), tab.id)))
    }

    /// Captures a PNG screenshot directly from the shared Chromium CDP tab via
    /// `Page.captureScreenshot` (no external tools or PowerShell required).
    pub async fn capture_screenshot(
        &self,
        tab_id: Option<&str>,
        full_page: bool,
    ) -> Result<(Vec<u8>, BrowserTabInfo)> {
        use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
        use base64::Engine;
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let status = self.ensure_running().await?;
        let active_id = status.active_target_id.as_deref();
        let tab = if let Some(requested) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
            status
                .tabs
                .iter()
                .find(|t| t.id == requested)
                .cloned()
                .ok_or_else(|| anyhow!("browser tab `{requested}` not found"))?
        } else {
            active_id
                .and_then(|aid| status.tabs.iter().find(|t| t.id == aid))
                .or_else(|| {
                    status
                        .tabs
                        .iter()
                        .find(|t| !t.url.trim().is_empty() && t.url != "about:blank")
                })
                .or_else(|| status.tabs.first())
                .cloned()
                .ok_or_else(|| anyhow!("no open browser tab available to screenshot"))?
        };

        let ws_url = tab
            .ws_debugger_url
            .clone()
            .unwrap_or_else(|| format!("ws://127.0.0.1:{}/devtools/page/{}", self.cdp_port(), tab.id));

        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(6),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| anyhow!("timed out connecting to browser CDP WebSocket"))?
        .context("failed to connect to browser tab CDP WebSocket")?;

        // Enable Page domain and request PNG capture (surface capture works for WebGL / Canvas / CSS)
        let enable_cmd = serde_json::json!({
            "id": 1,
            "method": "Page.enable",
            "params": {}
        })
        .to_string();
        let _ = ws.send(WsMessage::Text(enable_cmd.into())).await;

        let capture_cmd = serde_json::json!({
            "id": 2,
            "method": "Page.captureScreenshot",
            "params": {
                "format": "png",
                "fromSurface": true,
                "captureBeyondViewport": full_page
            }
        })
        .to_string();
        ws.send(WsMessage::Text(capture_cmd.into()))
            .await
            .context("failed to send Page.captureScreenshot over CDP")?;

        let png_b64 = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(frame) = ws.next().await {
                let msg = frame.context("CDP WebSocket read error")?;
                let WsMessage::Text(txt) = msg else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
                    continue;
                };
                if val.get("id").and_then(|v| v.as_u64()) == Some(2) {
                    if let Some(err) = val.get("error") {
                        return Err(anyhow!("CDP screenshot failed: {err}"));
                    }
                    let data = val
                        .pointer("/result/data")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("CDP screenshot returned empty image data"))?;
                    return Ok(data.to_string());
                }
            }
            Err(anyhow!("CDP WebSocket closed before returning screenshot"))
        })
        .await
        .map_err(|_| anyhow!("timed out waiting for browser screenshot from CDP"))??;

        let _ = ws.close(None).await;

        let png_bytes = BASE64_STANDARD
            .decode(png_b64.as_bytes())
            .context("failed to decode base64 PNG from CDP")?;

        self.record_agent_action(
            None,
            "jarvis_browser_screenshot",
            format!(
                "Captured screenshot of {}",
                if tab.title.trim().is_empty() {
                    tab.url.as_str()
                } else {
                    tab.title.as_str()
                }
            ),
            Some(tab.url.clone()),
        );

        Ok((png_bytes, tab))
    }
}

impl Drop for BrowserManager {
    fn drop(&mut self) {
        self.kill_managed_child();
        warn!("Stopped managed Chromium child on jarvisd shutdown");
    }
}

fn is_port_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn find_free_port(start: u16, end: u16) -> Option<u16> {
    (start..=end).find(|&p| is_port_free(p))
}

fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b':'
            | b'/'
            | b'?'
            | b'&'
            | b'='
            | b'#'
            | b'+'
            | b','
            | b';'
            | b'@'
            | b'%' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub fn detect_chromium_binary() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("JARVIS_CHROME_PATH") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }

    #[cfg(windows)]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Ok(base) = std::env::var(env_key) {
                let root = Path::new(&base);
                candidates.push(root.join(r"Google\Chrome\Application\chrome.exe"));
                candidates.push(root.join(r"Microsoft\Edge\Application\msedge.exe"));
                candidates.push(root.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
            }
        }
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
        // Fallback: Playwright cached Chromium
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let pw_dir = Path::new(&local).join("ms-playwright");
            if let Ok(rd) = std::fs::read_dir(&pw_dir) {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("chromium-") {
                        let candidate = entry.path().join(r"chrome-win\chrome.exe");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                        let candidate64 = entry.path().join(r"chrome-win64\chrome.exe");
                        if candidate64.is_file() {
                            return Some(candidate64);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ];
        for c in candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for c in [
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
        ] {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener as TokioTcpListener;

    #[test]
    fn validate_browser_url_allows_safe_schemes_and_rejects_dangerous_schemes() {
        assert_eq!(validate_browser_url("").unwrap(), "about:blank");
        assert_eq!(validate_browser_url("about:blank").unwrap(), "about:blank");
        assert_eq!(
            validate_browser_url("ABOUT:BLANK").unwrap(),
            "about:blank"
        );
        assert_eq!(
            validate_browser_url("https://example.com/path?q=1").unwrap(),
            "https://example.com/path?q=1"
        );
        assert_eq!(
            validate_browser_url("http://127.0.0.1:3000").unwrap(),
            "http://127.0.0.1:3000"
        );

        for bad in [
            "file:///etc/passwd",
            "file:///C:/Windows/win.ini",
            "chrome://settings",
            "chrome://extensions",
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "data:text/html,<script>alert(1)</script>",
            "devtools://devtools/bundled/inspector.html",
            "https://",
            "http:///no-host",
            "https://example.com/\r\nX-Injected: 1",
        ] {
            assert!(
                validate_browser_url(bad).is_err(),
                "expected URL `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn chromium_launch_args_omit_remote_allow_origins_wildcard() {
        let args_headless = build_chromium_launch_args(
            false,
            9333,
            "/tmp/profile",
            &[
                "https://example.com".to_string(),
                "file:///etc/passwd".to_string(),
                "javascript:alert(1)".to_string(),
            ],
        );
        assert!(
            !args_headless
                .iter()
                .any(|a| a.contains("--remote-allow-origins")),
            "Chromium launch args must NOT include --remote-allow-origins=*, got: {:?}",
            args_headless
        );
        assert!(args_headless.contains(&"--headless=new".to_string()));
        assert!(args_headless.contains(&"--remote-debugging-port=9333".to_string()));
        assert!(args_headless.contains(&"https://example.com".to_string()));
        assert!(
            !args_headless.iter().any(|a| a.starts_with("file://")),
            "file:// URLs must be stripped from Chromium launch args"
        );
        assert!(
            !args_headless.iter().any(|a| a.starts_with("javascript:")),
            "javascript: URLs must be stripped from Chromium launch args"
        );

        let args_headed = build_chromium_launch_args(true, 9334, "/tmp/profile", &[]);
        assert!(
            !args_headed
                .iter()
                .any(|a| a.contains("--remote-allow-origins")),
            "headed launch args must NOT include --remote-allow-origins=*"
        );
        assert!(!args_headed.contains(&"--headless=new".to_string()));
        assert!(args_headed.contains(&"about:blank".to_string()));
    }

    #[tokio::test]
    async fn new_tab_enforces_open_tab_cap_and_rejects_disallowed_urls() {
        let listener = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let mock_tabs: Vec<serde_json::Value> = (0..MAX_OPEN_TABS)
            .map(|i| {
                serde_json::json!({
                    "id": format!("tab-{i}"),
                    "type": "page",
                    "title": format!("Tab {i}"),
                    "url": format!("https://example.com/{i}"),
                    "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/tab-{i}")
                })
            })
            .collect();
        let list_body = serde_json::to_string(&mock_tabs).unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = list_body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("jarvis-browser-cap-{}", uuid::Uuid::new_v4()));
        let mgr = BrowserManager::new(dir.clone());
        {
            let mut guard = mgr.inner.lock().unwrap();
            guard.cdp_port = port;
        }

        // Disallowed URLs are rejected immediately
        assert!(mgr.new_tab(Some("file:///etc/passwd")).await.is_err());
        assert!(mgr.new_tab(Some("javascript:alert(1)")).await.is_err());
        assert!(mgr.new_tab(Some("chrome://settings")).await.is_err());

        // Valid URL rejected once MAX_OPEN_TABS (20) tabs are already open
        let cap_err = mgr
            .new_tab(Some("https://example.com/overflow"))
            .await
            .expect_err("21st tab must be rejected by MAX_OPEN_TABS cap");
        assert!(
            cap_err.to_string().contains(&MAX_OPEN_TABS.to_string()),
            "unexpected cap error: {cap_err}"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn thread_tab_ownership_and_handoff_attribution_are_isolated() {
        let dir = std::env::temp_dir().join(format!("jarvis-browser-thread-{}", uuid::Uuid::new_v4()));
        let mgr = BrowserManager::new(dir.clone());

        // Human-opened tab in thread-a preserves is_agent_tab = false
        mgr.claim_tab_for_thread("tab-human", "thread-a", None, Some("User".to_string()), None, false);
        let human_owner = mgr.get_tab_owner("tab-human").expect("human owner should be stored");
        assert_eq!(human_owner.thread_id.as_deref(), Some("thread-a"));
        assert!(!human_owner.is_agent_tab);

        // Agent-opened tab in thread-b preserves is_agent_tab = true
        mgr.claim_tab_for_thread(
            "tab-agent",
            "thread-b",
            Some("researcher".to_string()),
            Some("Researcher".to_string()),
            Some("mission-1".to_string()),
            true,
        );
        let agent_owner = mgr.get_tab_owner("tab-agent").expect("agent owner should be stored");
        assert_eq!(agent_owner.thread_id.as_deref(), Some("thread-b"));
        assert_eq!(agent_owner.agent_id, "researcher");
        assert!(agent_owner.is_agent_tab);

        // associate_active_tab_with_thread_if_unowned claims unowned tab...
        {
            let mut guard = mgr.inner.lock().unwrap();
            guard.active_target_id = Some("tab-unowned".to_string());
        }
        mgr.associate_active_tab_with_thread_if_unowned(
            "thread-c",
            Some("jarvis".to_string()),
            Some("Jarvis".to_string()),
            None,
            true,
        );
        let unowned_claimed = mgr.get_tab_owner("tab-unowned").expect("unowned tab should be claimed");
        assert_eq!(unowned_claimed.thread_id.as_deref(), Some("thread-c"));
        assert!(unowned_claimed.is_agent_tab);

        // ...but does NOT hijack a tab already owned by another thread
        mgr.associate_active_tab_with_thread_if_unowned(
            "thread-d",
            Some("other".to_string()),
            Some("Other".to_string()),
            None,
            true,
        );
        let still_thread_c = mgr.get_tab_owner("tab-unowned").expect("owner should remain");
        assert_eq!(still_thread_c.thread_id.as_deref(), Some("thread-c"));

        // Action recording and handoff lifecycle preserve thread_id
        let snap = mgr.record_agent_action_for_thread(
            Some("jarvis".to_string()),
            Some("thread-b".to_string()),
            "browser_click",
            "Sign in",
            Some("https://example.com".to_string()),
        );
        assert_eq!(snap.thread_id.as_deref(), Some("thread-b"));

        mgr.take_over(
            Some("Sign in required".to_string()),
            Some("https://example.com/login".to_string()),
            Some("thread-b".to_string()),
            Some("jarvis".to_string()),
        );
        let status_handoff = mgr.status().await;
        assert_eq!(status_handoff.control_owner, "human");
        assert_eq!(status_handoff.handoff_thread_id.as_deref(), Some("thread-b"));
        assert_eq!(
            status_handoff.last_action.as_ref().and_then(|a| a.thread_id.as_deref()),
            Some("thread-b")
        );

        mgr.hand_back(None);
        let status_resumed = mgr.status().await;
        assert_eq!(status_resumed.control_owner, "agent");
        assert_eq!(status_resumed.handoff_thread_id, None);
        assert!(status_resumed.handoffs.is_empty());
        assert!(status_resumed.tab_control_owners.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn per_thread_and_per_tab_handoff_locks_do_not_block_sibling_threads() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis-browser-concurrency-{}",
            uuid::Uuid::new_v4()
        ));
        let mgr = std::sync::Arc::new(BrowserManager::new(dir.clone()));

        mgr.claim_tab_for_thread(
            "tab-a1",
            "thread-a",
            Some("jarvis".to_string()),
            Some("Billing".to_string()),
            None,
            true,
        );
        mgr.claim_tab_for_thread(
            "tab-a2",
            "thread-a",
            Some("jarvis".to_string()),
            Some("Billing Docs".to_string()),
            None,
            true,
        );
        mgr.claim_tab_for_thread(
            "tab-b1",
            "thread-b",
            Some("researcher".to_string()),
            Some("Research".to_string()),
            None,
            true,
        );

        // Thread A pauses for human SSO on tab-a1
        let handoff_a = mgr.take_over_for(
            Some("Complete Okta SSO".to_string()),
            Some("https://sso.example.com/login".to_string()),
            Some("thread-a".to_string()),
            Some("jarvis".to_string()),
            Some("tab-a1".to_string()),
        );
        assert_eq!(handoff_a.scope_key, "tab:tab-a1");
        assert_eq!(handoff_a.tab_id.as_deref(), Some("tab-a1"));
        assert_eq!(handoff_a.thread_id.as_deref(), Some("thread-a"));

        // Thread A (and tab-a1) is locked under human control, while Thread B (and sibling tab-a2) is NOT blocked
        assert!(mgr.is_human_in_control());
        assert!(mgr.is_human_in_control_for(Some("thread-a"), Some("tab-a1")));
        assert!(mgr.is_human_in_control_for_thread("thread-a"));
        assert!(mgr.is_human_in_control_for_tab("tab-a1"));
        assert!(!mgr.is_human_in_control_for(Some("thread-a"), Some("tab-a2")));
        assert!(!mgr.is_human_in_control_for(Some("thread-b"), Some("tab-b1")));
        assert!(!mgr.is_human_in_control_for_thread("thread-b"));
        assert!(!mgr.is_human_in_control_for_tab("tab-b1"));

        // Thread B proceeds immediately without blocking
        assert_eq!(
            mgr.wait_for_agent_control_for(
                Some("thread-b"),
                Some("tab-b1"),
                Duration::from_millis(50)
            )
            .await,
            ControlWaitOutcome::HandedBack(None)
        );
        assert_eq!(
            mgr.wait_for_agent_control_for_thread("thread-b", Duration::from_millis(50))
                .await,
            ControlWaitOutcome::HandedBack(None)
        );
        assert_eq!(
            mgr.wait_for_agent_control_for_tab("tab-b1", Duration::from_millis(50))
                .await,
            ControlWaitOutcome::HandedBack(None)
        );
        // Sibling tab-a2 also proceeds without blocking
        assert_eq!(
            mgr.wait_for_agent_control_for(
                Some("thread-a"),
                Some("tab-a2"),
                Duration::from_millis(50)
            )
            .await,
            ControlWaitOutcome::HandedBack(None)
        );

        // Thread A suspends while tab-a1 is under human control
        assert_eq!(
            mgr.wait_for_agent_control_for(
                Some("thread-a"),
                Some("tab-a1"),
                Duration::from_millis(35)
            )
            .await,
            ControlWaitOutcome::TimedOut
        );
        assert_eq!(
            mgr.wait_for_agent_control_for_tab("tab-a1", Duration::from_millis(35))
                .await,
            ControlWaitOutcome::TimedOut
        );

        // Now Thread B ALSO pauses on tab-b1 concurrently
        mgr.take_over_for(
            Some("Approve GitHub MFA".to_string()),
            Some("https://github.com/sessions/two-factor".to_string()),
            Some("thread-b".to_string()),
            Some("researcher".to_string()),
            Some("tab-b1".to_string()),
        );
        let status_both = mgr.status().await;
        assert_eq!(status_both.control_owner, "human");
        assert_eq!(status_both.handoffs.len(), 2);
        assert_eq!(
            status_both.tab_control_owners.get("tab-a1").map(String::as_str),
            Some("human")
        );
        assert_eq!(
            status_both.tab_control_owners.get("tab-b1").map(String::as_str),
            Some("human")
        );

        // Spawn concurrent waiters for Thread A and Thread B
        let mgr_a = std::sync::Arc::clone(&mgr);
        let waiter_a = tokio::spawn(async move {
            mgr_a
                .wait_for_agent_control_for(
                    Some("thread-a"),
                    Some("tab-a1"),
                    Duration::from_secs(5),
                )
                .await
        });
        let mgr_b = std::sync::Arc::clone(&mgr);
        let waiter_b = tokio::spawn(async move {
            mgr_b
                .wait_for_agent_control_for(
                    Some("thread-b"),
                    Some("tab-b1"),
                    Duration::from_secs(5),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;

        // Hand back ONLY Thread A (tab-a1)
        let released_a = mgr.hand_back_for(
            Some("Okta SSO completed".to_string()),
            Some("thread-a"),
            Some("tab-a1"),
        );
        assert_eq!(released_a.len(), 1);
        assert_eq!(released_a[0].thread_id.as_deref(), Some("thread-a"));

        // Thread A wakes immediately with its own note
        let outcome_a = waiter_a.await.expect("waiter_a join");
        assert_eq!(
            outcome_a,
            ControlWaitOutcome::HandedBack(Some("Okta SSO completed".to_string()))
        );
        assert!(!mgr.is_human_in_control_for_thread("thread-a"));
        assert!(!mgr.is_human_in_control_for_tab("tab-a1"));

        // Thread B is STILL suspended under human control!
        assert!(mgr.is_human_in_control());
        assert!(mgr.is_human_in_control_for_thread("thread-b"));
        assert!(mgr.is_human_in_control_for_tab("tab-b1"));
        assert!(!waiter_b.is_finished());

        let status_b_only = mgr.status().await;
        assert_eq!(status_b_only.control_owner, "human");
        assert_eq!(status_b_only.handoffs.len(), 1);
        assert_eq!(status_b_only.handoff_thread_id.as_deref(), Some("thread-b"));
        assert_eq!(status_b_only.handoff_tab_id.as_deref(), Some("tab-b1"));

        // Now hand back Thread B by thread_id only (no tab_id specified)
        let released_b = mgr.hand_back_for(
            Some("GitHub MFA approved".to_string()),
            Some("thread-b"),
            None,
        );
        assert_eq!(released_b.len(), 1);
        assert_eq!(released_b[0].tab_id.as_deref(), Some("tab-b1"));

        let outcome_b = waiter_b.await.expect("waiter_b join");
        assert_eq!(
            outcome_b,
            ControlWaitOutcome::HandedBack(Some("GitHub MFA approved".to_string()))
        );
        assert!(!mgr.is_human_in_control());
        let status_clear = mgr.status().await;
        assert_eq!(status_clear.control_owner, "agent");
        assert!(status_clear.handoffs.is_empty());
        assert!(status_clear.tab_control_owners.is_empty());

        // Legacy global takeover blocks all threads until hand_back clears it
        mgr.take_over(Some("Global maintenance".to_string()), None, None, None);
        assert!(mgr.is_human_in_control_for_thread("thread-a"));
        assert!(mgr.is_human_in_control_for_thread("thread-b"));
        mgr.hand_back(None);
        assert!(!mgr.is_human_in_control());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn closing_tab_releases_tab_scoped_handoff_and_wakes_waiter() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis-browser-close-wakeup-{}",
            uuid::Uuid::new_v4()
        ));
        let mgr = std::sync::Arc::new(BrowserManager::new(dir.clone()));

        mgr.take_over_for(
            Some("Sign in".to_string()),
            Some("https://example.com/login".to_string()),
            Some("thread-a".to_string()),
            Some("jarvis".to_string()),
            Some("tab-close-1".to_string()),
        );
        assert!(mgr.is_human_in_control_for_tab("tab-close-1"));

        let mgr_wait = std::sync::Arc::clone(&mgr);
        let waiter = tokio::spawn(async move {
            mgr_wait
                .wait_for_agent_control_for(
                    Some("thread-a"),
                    Some("tab-close-1"),
                    Duration::from_secs(5),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        let _ = mgr.close_tab("tab-close-1").await;
        let outcome = waiter.await.expect("waiter join");
        assert_eq!(outcome, ControlWaitOutcome::HandedBack(None));
        assert!(!mgr.is_human_in_control_for_tab("tab-close-1"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}


