//! Supervised lifecycle and health probing for the bundled `jarvisd` daemon.
//!
//! Pure-`std` module so it can be compiled and unit-tested independently of the
//! platform WebView / GTK toolchain.

use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::Duration;

/// Default local host used by `jarvisd` when `daemon.bind_addr` is not configured.
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_BIND_HOST: [u8; 4] = [127, 0, 0, 1];

/// Default local port used by `jarvisd` when `daemon.bind_addr` is not configured.
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_BIND_PORT: u16 = 4789;

/// Default connect/read/write timeout for the local `/api/health` probe.
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum bytes read from a `/api/health` HTTP response to guard against non-Jarvis servers.
const MAX_HEALTH_RESPONSE_BYTES: usize = 8192;

#[cfg(all(not(debug_assertions), target_os = "windows"))]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns the default `jarvisd` bind address (`127.0.0.1:4789`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn default_daemon_bind_addr() -> SocketAddr {
    SocketAddr::from((DEFAULT_BIND_HOST, DEFAULT_BIND_PORT))
}

/// Result of attempting to ensure a healthy `jarvisd` daemon is running.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureOutcome {
    /// A healthy `jarvisd` instance was already responding on `/api/health`;
    /// no child process was spawned and external services remain untouched.
    AlreadyRunning,
    /// No healthy daemon was detected, so a bundled daemon child was spawned
    /// and registered in [`OwnedDaemonState`].
    Spawned,
    /// No healthy daemon was detected and spawning the bundled daemon failed.
    SpawnFailed,
}

/// Managed Tauri state tracking the `jarvisd` child process ONLY when spawned by
/// this desktop shell instance.
///
/// When an external daemon (e.g., a Windows Service or manually started CLI
/// daemon) is already healthy at startup, this state remains `None` so quitting
/// the desktop shell never terminates an externally managed service.
#[derive(Default)]
pub struct OwnedDaemonState(Mutex<Option<Child>>);

impl OwnedDaemonState {
    /// Creates an empty state with no owned daemon child.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Stores the self-spawned daemon `Child`. If an earlier owned child was
    /// somehow still tracked, terminates and reaps it before replacing.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn track_child(&self, child: Child) {
        let mut guard = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(prev) = guard.replace(child) {
            terminate_and_reap(prev);
        }
    }

    /// Returns `true` if this desktop shell currently owns a spawned daemon child.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has_owned_child(&self) -> bool {
        let guard = self.0.lock().unwrap_or_else(|err| err.into_inner());
        guard.is_some()
    }

    /// Stops and reaps the self-spawned daemon child if one is tracked.
    ///
    /// Returns `true` if an owned child handle was present (and stopped/reaped),
    /// or `false` if no child was owned (leaving external services untouched).
    pub fn stop_owned_daemon(&self) -> bool {
        let owned = {
            let mut guard = self.0.lock().unwrap_or_else(|err| err.into_inner());
            guard.take()
        };
        if let Some(child) = owned {
            terminate_and_reap(child);
            true
        } else {
            false
        }
    }
}

impl Drop for OwnedDaemonState {
    fn drop(&mut self) {
        let _ = self.stop_owned_daemon();
    }
}

fn terminate_and_reap(mut child: Child) {
    match child.try_wait() {
        Ok(Some(_)) => {
            // Child already exited and has been reaped by try_wait.
        }
        Ok(None) | Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TomlSection {
    Root,
    Daemon,
    Other,
}

/// Parses `[daemon].bind_addr` from a `jarvis.toml` document without external crates.
///
/// - Recognizes `[daemon]` section `bind_addr = "..."` (double or single quotes)
///   and root-level dotted `daemon.bind_addr = "..."`.
/// - Ignores `bind_addr` keys in other TOML sections and ignores `#` comments.
/// - Normalizes wildcard bind addresses (`0.0.0.0`, `::`) to local loopback
///   (`127.0.0.1`, `::1`) and accepts `localhost:<port>` for local probing.
/// - Returns `None` when missing, malformed, or using port `0`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_bind_addr_from_toml(toml_str: &str) -> Option<SocketAddr> {
    let input = toml_str.strip_prefix('\u{feff}').unwrap_or(toml_str);
    let mut section = TomlSection::Root;

    for raw_line in input.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') {
            if let Some(parsed_section) = parse_section_header(line) {
                section = parsed_section;
            }
            continue;
        }

        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };

        let key = raw_key.trim();
        let is_target_key = match section {
            TomlSection::Daemon => key == "bind_addr",
            TomlSection::Root => key == "daemon.bind_addr",
            TomlSection::Other => false,
        };
        if !is_target_key {
            continue;
        }

        let addr_str = parse_toml_string_value(raw_value.trim())?;
        return parse_and_normalize_bind_addr(&addr_str);
    }

    None
}

fn parse_section_header(line: &str) -> Option<TomlSection> {
    if let Some(after_double) = line.strip_prefix("[[") {
        let end = after_double.find("]]")?;
        let trailing = after_double[end + 2..].trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return None;
        }
        return Some(TomlSection::Other);
    }

    let after_open = line.strip_prefix('[')?;
    let end = after_open.find(']')?;
    let trailing = after_open[end + 1..].trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return None;
    }

    let name = after_open[..end].trim();
    if name == "daemon" {
        Some(TomlSection::Daemon)
    } else {
        Some(TomlSection::Other)
    }
}

fn parse_toml_string_value(raw: &str) -> Option<String> {
    if raw.starts_with("\"\"\"") || raw.starts_with("'''") {
        return None;
    }

    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices();
        let mut escaped = false;

        while let Some((idx, ch)) = chars.next() {
            if escaped {
                match ch {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                let trailing = rest[idx + ch.len_utf8()..].trim();
                if trailing.is_empty() || trailing.starts_with('#') {
                    return Some(out);
                }
                return None;
            }
            out.push(ch);
        }
        return None;
    }

    if let Some(rest) = raw.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let trailing = rest[end + 1..].trim();
        if trailing.is_empty() || trailing.starts_with('#') {
            return Some(rest[..end].to_string());
        }
        return None;
    }

    None
}

fn parse_and_normalize_bind_addr(raw: &str) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        if sock.port() == 0 {
            return None;
        }
        let ip = match sock.ip() {
            IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            other => other,
        };
        return Some(SocketAddr::new(ip, sock.port()));
    }

    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        if host.eq_ignore_ascii_case("localhost") {
            let port: u16 = port_str.parse().ok()?;
            if port == 0 {
                return None;
            }
            return Some(SocketAddr::from((DEFAULT_BIND_HOST, port)));
        }
    }

    None
}

/// Builds the ordered list of candidate `jarvis.toml` paths matching `jarvisd`'s
/// configuration discovery hierarchy:
/// 1. `JARVIS_CONFIG` env var
/// 2. `JARVIS_HOME/jarvis.toml`
/// 3. `~/.jarvis/jarvis.toml` (`USERPROFILE` or `HOME`)
/// 4. `<exe_dir>/jarvis.toml`
/// 5. `<exe_dir>/resources/jarvis.toml`
#[cfg_attr(not(test), allow(dead_code))]
pub fn default_config_search_paths(exe_dir: Option<&Path>) -> Vec<PathBuf> {
    default_config_search_paths_with_env(
        std::env::var_os("JARVIS_CONFIG"),
        std::env::var_os("JARVIS_HOME"),
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")),
        exe_dir,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn default_config_search_paths_with_env(
    jarvis_config: Option<OsString>,
    jarvis_home: Option<OsString>,
    user_home: Option<OsString>,
    exe_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(cfg) = jarvis_config.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(cfg));
    }
    if let Some(home) = jarvis_home.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(home).join("jarvis.toml"));
    }
    if let Some(home) = user_home.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(home).join(".jarvis").join("jarvis.toml"));
    }
    if let Some(dir) = exe_dir {
        paths.push(dir.join("jarvis.toml"));
        paths.push(dir.join("resources").join("jarvis.toml"));
    }
    paths
}

/// Returns the first existing regular `jarvis.toml` file in `search_paths`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn resolve_daemon_config_path(search_paths: &[PathBuf]) -> Option<PathBuf> {
    search_paths.iter().find(|path| path.is_file()).cloned()
}

/// Reads the first existing `jarvis.toml` across `search_paths` and extracts
/// `[daemon].bind_addr`, falling back to `127.0.0.1:4789` when missing or invalid.
#[cfg_attr(not(test), allow(dead_code))]
pub fn resolve_daemon_bind_addr(search_paths: &[PathBuf]) -> SocketAddr {
    let Some(path) = resolve_daemon_config_path(search_paths) else {
        return default_daemon_bind_addr();
    };
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return default_daemon_bind_addr();
    };
    parse_bind_addr_from_toml(&contents).unwrap_or_else(default_daemon_bind_addr)
}

/// Probes `GET /api/health` on `addr` within `timeout`.
///
/// Returns `true` ONLY if the server replies with HTTP `200` (`HTTP/1.1 200` or
/// `HTTP/1.0 200`) and a JSON body indicating `"status": "ok"`, rejecting closed
/// ports, non-HTTP listeners, non-Jarvis HTTP servers, and degraded (`503`) daemons.
#[cfg_attr(not(test), allow(dead_code))]
pub fn probe_daemon_health(addr: SocketAddr, timeout: Duration) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    if stream.set_read_timeout(Some(timeout)).is_err()
        || stream.set_write_timeout(Some(timeout)).is_err()
    {
        return false;
    }

    const REQUEST: &[u8] =
        b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    if stream.write_all(REQUEST).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut response = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    while response.len() < MAX_HEALTH_RESPONSE_BYTES {
        let remaining = MAX_HEALTH_RESPONSE_BYTES - response.len();
        let read_len = remaining.min(chunk.len());
        match stream.read(&mut chunk[..read_len]) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    is_healthy_http_response(&response)
}

fn is_healthy_http_response(response: &[u8]) -> bool {
    if response.is_empty() {
        return false;
    }

    let text = String::from_utf8_lossy(response);
    let (headers, body) = if let Some(split) = text.split_once("\r\n\r\n") {
        split
    } else if let Some(split) = text.split_once("\n\n") {
        split
    } else {
        return false;
    };

    let Some(status_line) = headers.lines().next() else {
        return false;
    };
    let mut parts = status_line.split_ascii_whitespace();
    let Some(version) = parts.next() else {
        return false;
    };
    let Some(status_code) = parts.next() else {
        return false;
    };

    if (version != "HTTP/1.1" && version != "HTTP/1.0") || status_code != "200" {
        return false;
    }

    body_has_ok_status(body)
}

/// Checks whether a JSON response body contains `"status": "ok"` (tolerating
/// arbitrary ASCII whitespace around `:`), without matching unrelated fields
/// like `"db_ok": false`.
fn body_has_ok_status(body: &str) -> bool {
    const KEY: &str = "\"status\"";
    let mut rest = body;
    while let Some(pos) = rest.find(KEY) {
        let after_key = &rest[pos + KEY.len()..];
        let trimmed = after_key.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let value = after_colon.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if value.starts_with("\"ok\"") {
                return true;
            }
        }
        rest = after_key;
    }
    false
}

/// Pure testable orchestration for daemon startup supervision.
///
/// Probes `GET /api/health` on `addr`. If already healthy, returns
/// [`EnsureOutcome::AlreadyRunning`] without invoking `spawn_fn` or modifying
/// `owned`. Otherwise invokes `spawn_fn`, stores the resulting `Child` in `owned`,
/// and returns [`EnsureOutcome::Spawned`].
#[cfg_attr(not(test), allow(dead_code))]
pub fn ensure_daemon_running_with<F>(
    addr: SocketAddr,
    timeout: Duration,
    owned: &OwnedDaemonState,
    spawn_fn: F,
) -> EnsureOutcome
where
    F: FnOnce() -> std::io::Result<Child>,
{
    if probe_daemon_health(addr, timeout) {
        return EnsureOutcome::AlreadyRunning;
    }
    match spawn_fn() {
        Ok(child) => {
            owned.track_child(child);
            EnsureOutcome::Spawned
        }
        Err(_) => EnsureOutcome::SpawnFailed,
    }
}

#[cfg(all(not(debug_assertions), target_os = "windows"))]
fn find_bundled_daemon(exe_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        exe_dir.join("jarvisd.exe"),
        exe_dir.join("resources").join("jarvisd.exe"),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

/// Release builds on Windows: ensures a healthy `jarvisd` daemon is running on
/// the configured `daemon.bind_addr` (falling back to `127.0.0.1:4789`),
/// spawning and tracking the bundled `jarvisd.exe` only when no healthy daemon
/// is already reachable.
#[cfg(all(not(debug_assertions), target_os = "windows"))]
pub fn ensure_daemon_running(owned: &OwnedDaemonState) -> EnsureOutcome {
    use std::os::windows::process::CommandExt;

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let search_paths = default_config_search_paths(exe_dir.as_deref());
    let config_path = resolve_daemon_config_path(&search_paths);
    let addr = resolve_daemon_bind_addr(&search_paths);

    ensure_daemon_running_with(addr, DEFAULT_HEALTH_TIMEOUT, owned, || {
        let dir = exe_dir.as_deref().ok_or_else(|| {
            std::io::Error::new(
                ErrorKind::NotFound,
                "unable to resolve Tauri executable directory",
            )
        })?;
        let daemon = find_bundled_daemon(dir).ok_or_else(|| {
            std::io::Error::new(
                ErrorKind::NotFound,
                "bundled jarvisd.exe not found next to executable or in resources/",
            )
        })?;
        let mut cmd = std::process::Command::new(daemon);
        cmd.arg("run");
        if let Some(ref cfg) = config_path {
            cmd.arg("--config").arg(cfg);
        }
        cmd.current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "jarvis_tauri_daemon_test_{}_{}_{}",
            label,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn spawn_mock_http_server(
        response: &'static [u8],
    ) -> (SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
        let addr = listener.local_addr().expect("local addr");
        let saw_health_request = Arc::new(AtomicBool::new(false));
        let saw_clone = Arc::clone(&saw_health_request);

        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 512];
                if let Ok(n) = stream.read(&mut req_buf) {
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    if req.starts_with("GET /api/health HTTP/1.1") {
                        saw_clone.store(true, Ordering::SeqCst);
                    }
                }
                let _ = stream.write_all(response);
                let _ = stream.flush();
            }
        });

        (addr, saw_health_request, handle)
    }

    fn spawn_short_lived_sleep() -> std::io::Result<Child> {
        #[cfg(unix)]
        {
            Command::new("sleep").arg("30").spawn()
        }
        #[cfg(windows)]
        {
            Command::new("cmd").args(["/C", "timeout /T 30 /NOBREAK"]).spawn()
        }
    }

    #[test]
    fn parse_bind_addr_handles_custom_port_and_comments() {
        let toml = r#"
# Top comment
[daemon] # section comment
# bind_addr = "127.0.0.1:9999"
bind_addr = "127.0.0.1:5123" # inline comment with = "ignored"
log_level = "info"
"#;
        assert_eq!(
            parse_bind_addr_from_toml(toml),
            Some("127.0.0.1:5123".parse().unwrap())
        );

        let single_quoted = "[ daemon ]\nbind_addr = '127.0.0.1:5124' # literal\n";
        assert_eq!(
            parse_bind_addr_from_toml(single_quoted),
            Some("127.0.0.1:5124".parse().unwrap())
        );
    }

    #[test]
    fn parse_bind_addr_ignores_other_sections_and_supports_bom_and_dotted() {
        let toml = r#"
[server]
bind_addr = "127.0.0.1:9000"

[[agents]]
bind_addr = "127.0.0.1:9001"

[daemon.nested]
bind_addr = "127.0.0.1:9002"

[daemon]
bind_addr = "127.0.0.1:4888"
"#;
        assert_eq!(
            parse_bind_addr_from_toml(toml),
            Some("127.0.0.1:4888".parse().unwrap())
        );

        let only_other_section = "[relay]\nbind_addr = \"127.0.0.1:9999\"\n";
        assert_eq!(parse_bind_addr_from_toml(only_other_section), None);

        let bom_and_dotted = "\u{feff}daemon.bind_addr = \"127.0.0.1:4891\"\n";
        assert_eq!(
            parse_bind_addr_from_toml(bom_and_dotted),
            Some("127.0.0.1:4891".parse().unwrap())
        );
    }

    #[test]
    fn parse_bind_addr_normalizes_wildcards_and_localhost() {
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"0.0.0.0:5555\"\n"),
            Some("127.0.0.1:5555".parse().unwrap())
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"[::]:5556\"\n"),
            Some("[::1]:5556".parse().unwrap())
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"[::1]:5557\"\n"),
            Some("[::1]:5557".parse().unwrap())
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"localhost:5558\"\n"),
            Some("127.0.0.1:5558".parse().unwrap())
        );
    }

    #[test]
    fn parse_bind_addr_rejects_missing_or_invalid_values() {
        assert_eq!(parse_bind_addr_from_toml(""), None);
        assert_eq!(parse_bind_addr_from_toml("[daemon]\nlog_level = \"debug\"\n"), None);
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"not-an-address\"\n"),
            None
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"127.0.0.1:0\"\n"),
            None
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = 4789\n"),
            None
        );
        assert_eq!(
            parse_bind_addr_from_toml("[daemon]\nbind_addr = \"127.0.0.1:4789\" trailing\n"),
            None
        );
    }

    #[test]
    fn default_config_search_paths_preserves_lookup_order() {
        let exe_dir = Path::new("/opt/jarvis");
        let paths = default_config_search_paths_with_env(
            Some(OsString::from("/etc/jarvis/custom.toml")),
            Some(OsString::from("/var/lib/jarvis")),
            Some(OsString::from("/home/alice")),
            Some(exe_dir),
        );
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/etc/jarvis/custom.toml"),
                PathBuf::from("/var/lib/jarvis/jarvis.toml"),
                PathBuf::from("/home/alice/.jarvis/jarvis.toml"),
                PathBuf::from("/opt/jarvis/jarvis.toml"),
                PathBuf::from("/opt/jarvis/resources/jarvis.toml"),
            ]
        );

        let fallback_paths = default_config_search_paths(Some(exe_dir));
        assert!(fallback_paths.contains(&exe_dir.join("jarvis.toml")));
    }

    #[test]
    fn resolve_daemon_bind_addr_reads_first_existing_config_or_defaults() {
        let dir = unique_temp_dir("resolve");
        let missing = dir.join("missing.toml");
        let first = dir.join("first.toml");
        let second = dir.join("second.toml");

        std::fs::write(&first, "[daemon]\nbind_addr = \"0.0.0.0:6123\"\n").unwrap();
        std::fs::write(&second, "[daemon]\nbind_addr = \"127.0.0.1:6999\"\n").unwrap();

        let resolved = resolve_daemon_bind_addr(&[missing.clone(), first.clone(), second.clone()]);
        assert_eq!(resolved, "127.0.0.1:6123".parse().unwrap());

        // When no candidate config exists, fall back to 127.0.0.1:4789.
        assert_eq!(
            resolve_daemon_bind_addr(&[missing.clone()]),
            default_daemon_bind_addr()
        );

        // When the first existing config omits bind_addr, fall back to default
        // instead of reading a lower-priority file.
        std::fs::write(&first, "[daemon]\nlog_level = \"debug\"\n").unwrap();
        assert_eq!(
            resolve_daemon_bind_addr(&[first, second]),
            default_daemon_bind_addr()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_daemon_health_accepts_http_200_ok_and_rejects_unhealthy_or_non_http() {
        // HTTP/1.1 200 {"status":"ok"} -> true
        let (ok_addr, saw_req, handle) = spawn_mock_http_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"ok\",\"db_ok\":true}",
        );
        assert!(probe_daemon_health(ok_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();
        assert!(saw_req.load(Ordering::SeqCst));

        // HTTP/1.0 200 {"status": "ok"} -> true
        let (ok10_addr, _, handle) = spawn_mock_http_server(
            b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\": \"ok\"}",
        );
        assert!(probe_daemon_health(ok10_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();

        // HTTP/1.1 503 {"status":"degraded"} -> false
        let (degraded_addr, _, handle) = spawn_mock_http_server(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n\r\n{\"status\":\"degraded\",\"db_ok\":false}",
        );
        assert!(!probe_daemon_health(degraded_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();

        // HTTP/1.1 200 with degraded status (must not match "db_ok" substring!) -> false
        let (bad_body_addr, _, handle) = spawn_mock_http_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"degraded\",\"db_ok\":false}",
        );
        assert!(!probe_daemon_health(bad_body_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();

        // HTTP/1.1 200 non-Jarvis HTML server -> false
        let (html_addr, _, handle) = spawn_mock_http_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><body>hello</body></html>",
        );
        assert!(!probe_daemon_health(html_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();

        // Non-HTTP TCP banner -> false
        let (ssh_addr, _, handle) = spawn_mock_http_server(b"SSH-2.0-OpenSSH_9.0\r\n");
        assert!(!probe_daemon_health(ssh_addr, DEFAULT_HEALTH_TIMEOUT));
        handle.join().unwrap();

        // Closed port -> false
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        assert!(!probe_daemon_health(closed_addr, Duration::from_millis(200)));
    }

    #[test]
    fn ensure_daemon_running_does_not_spawn_when_already_healthy() {
        let (ok_addr, _, handle) = spawn_mock_http_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"ok\"}",
        );
        let owned = OwnedDaemonState::new();
        let spawn_called = AtomicBool::new(false);

        let outcome = ensure_daemon_running_with(ok_addr, DEFAULT_HEALTH_TIMEOUT, &owned, || {
            spawn_called.store(true, Ordering::SeqCst);
            spawn_short_lived_sleep()
        });
        handle.join().unwrap();

        assert_eq!(outcome, EnsureOutcome::AlreadyRunning);
        assert!(!spawn_called.load(Ordering::SeqCst));
        assert!(!owned.has_owned_child());
        assert!(!owned.stop_owned_daemon());
    }

    #[test]
    fn ensure_daemon_running_spawns_tracks_and_stops_owned_child() {
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let owned = OwnedDaemonState::default();
        let mut spawned_pid: Option<u32> = None;

        let outcome =
            ensure_daemon_running_with(closed_addr, Duration::from_millis(200), &owned, || {
                let child = spawn_short_lived_sleep()?;
                spawned_pid = Some(child.id());
                Ok(child)
            });

        assert_eq!(outcome, EnsureOutcome::Spawned);
        assert!(owned.has_owned_child());
        let pid = spawned_pid.expect("child pid recorded");

        // Confirm the child process is actually alive before stopping.
        #[cfg(unix)]
        {
            let proc_path = PathBuf::from(format!("/proc/{pid}"));
            if Path::new("/proc").is_dir() {
                assert!(proc_path.exists(), "expected spawned child pid {pid} to be running");
            }
        }

        // stop_owned_daemon terminates and reaps the child cleanly.
        assert!(owned.stop_owned_daemon());
        assert!(!owned.has_owned_child());
        // Calling stop_owned_daemon again is a no-op.
        assert!(!owned.stop_owned_daemon());

        #[cfg(unix)]
        {
            let proc_path = PathBuf::from(format!("/proc/{pid}"));
            if Path::new("/proc").is_dir() {
                assert!(
                    !proc_path.exists(),
                    "expected spawned child pid {pid} to be terminated and reaped"
                );
            }
        }
    }

    #[test]
    fn ensure_daemon_running_handles_spawn_failure_and_drop_cleanup() {
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let owned = OwnedDaemonState::new();
        let outcome =
            ensure_daemon_running_with(closed_addr, Duration::from_millis(200), &owned, || {
                Err(std::io::Error::new(ErrorKind::NotFound, "missing binary"))
            });
        assert_eq!(outcome, EnsureOutcome::SpawnFailed);
        assert!(!owned.has_owned_child());

        // Verify Drop cleans up an owned child if stop_owned_daemon wasn't called explicitly.
        let pid = {
            let scoped = OwnedDaemonState::new();
            let child = spawn_short_lived_sleep().expect("spawn sleep");
            let pid = child.id();
            scoped.track_child(child);
            assert!(scoped.has_owned_child());
            pid
        };

        #[cfg(unix)]
        {
            let proc_path = PathBuf::from(format!("/proc/{pid}"));
            if Path::new("/proc").is_dir() {
                assert!(
                    !proc_path.exists(),
                    "expected Drop to terminate and reap child pid {pid}"
                );
            }
        }
    }
}
