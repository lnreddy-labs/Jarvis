use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use tracing::{info, warn};

const PREFERRED_CDP_PORT_START: u16 = 9333;
const PREFERRED_CDP_PORT_END: u16 = 9433;
const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 840;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub ws_debugger_url: Option<String>,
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
}

/// Manages a shared Chromium instance exposing a Chrome DevTools Protocol (CDP)
/// endpoint (`http://127.0.0.1:<port>`) with a persistent profile (`./data/chromium-profile`).
/// Both Playwright MCP (used by running agents) and the Jarvis UI Right Panel Browser
/// connect to this exact same CDP instance so human & agent see and control the same tabs.
pub struct BrowserManager {
    profile_dir: PathBuf,
    http: reqwest::Client,
    start_lock: tokio::sync::Mutex<()>,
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
        Self {
            profile_dir,
            http,
            start_lock: tokio::sync::Mutex::new(()),
            inner: Mutex::new(BrowserInner {
                cdp_port: initial_port,
                child: None,
                binary: detect_chromium_binary().map(|p| p.to_string_lossy().to_string()),
                active_target_id: None,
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
        entries
            .into_iter()
            .filter(|e| e.target_type == "page")
            .filter(|e| !e.url.starts_with("devtools://"))
            .map(|e| BrowserTabInfo {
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

        let (managed, binary, active_target_id) = {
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
            (
                guard.child.is_some(),
                guard.binary.clone(),
                guard.active_target_id.clone(),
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

        // Clean up any stale previously managed child before spawning a new one
        self.kill_managed_child();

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

        // Pick a free local port so we never collide with VS Code / DevTools on 9222
        let desired_port = std::env::var("JARVIS_CDP_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|&p| p >= 1024);
        let port = match desired_port {
            Some(p) if is_port_free(p) => p,
            _ => find_free_port(PREFERRED_CDP_PORT_START, PREFERRED_CDP_PORT_END)
                .ok_or_else(|| anyhow!("No free local TCP port found for shared Chromium CDP"))?,
        };

        let mut cmd = Command::new(&bin);
        cmd.args([
            "--headless=new",
            &format!("--remote-debugging-port={port}"),
            "--remote-allow-origins=*",
            &format!("--user-data-dir={profile_str}"),
            &format!(
                "--window-size={},{}",
                DEFAULT_VIEWPORT_WIDTH, DEFAULT_VIEWPORT_HEIGHT
            ),
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-blink-features=AutomationControlled",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "about:blank",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        {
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
        }

        info!(
            binary = %bin.display(),
            cdp = %self.cdp_endpoint(),
            profile = %profile_str,
            "Launched shared CDP Chromium browser"
        );

        // Poll until CDP responds (up to 12 seconds)
        for _ in 0..48 {
            if self.is_cdp_reachable_on(port).await {
                let tabs = self.list_tabs().await;
                if !tabs.is_empty() {
                    return Ok(self.status().await);
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        if self.is_cdp_reachable_on(port).await {
            let _ = self.new_tab(Some("about:blank")).await;
            return Ok(self.status().await);
        }

        // Prevent zombie Chrome from holding a lock on data/chromium-profile
        self.kill_managed_child();

        Err(anyhow!(
            "Shared Chromium started but CDP port {} did not become ready in time",
            port
        ))
    }

    fn kill_managed_child(&self) {
        let mut child_opt = {
            let mut guard = self.inner.lock().expect("browser mutex poisoned");
            guard.active_target_id = None;
            guard.child.take()
        };
        if let Some(ref mut child) = child_opt {
            let pid = child.id();
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                let _ = Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub async fn stop(&self) -> Result<()> {
        let _guard = self.start_lock.lock().await;
        self.kill_managed_child();
        info!("Stopped managed shared Chromium browser");
        Ok(())
    }

    pub async fn new_tab(&self, url: Option<&str>) -> Result<BrowserTabInfo> {
        let target_url = url.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("about:blank");
        let encoded: String = url_encode_query(target_url);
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
                target_url.to_string()
            } else {
                entry.title
            },
            url: if entry.url.is_empty() {
                target_url.to_string()
            } else {
                entry.url
            },
            ws_debugger_url: entry.ws_url,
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
        Ok(())
    }

    pub async fn get_tab_ws_url(&self, target_id: &str) -> Result<String> {
        let tabs = self.list_tabs().await;
        let tab = tabs
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| anyhow!("browser tab `{target_id}` not found"))?;
        tab.ws_debugger_url
            .ok_or_else(|| anyhow!("tab `{target_id}` has no CDP WebSocket URL (already attached?)"))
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
