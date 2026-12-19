use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use jarvis_core::config::McpServerConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::{info, warn};

/// Discovered MCP tool metadata returned by a live `tools/list` probe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Cached live probe result for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpProbeResult {
    pub status: String, // "connected" | "error" | "disabled"
    pub health_detail: String,
    pub checked_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default)]
    pub tools: Vec<McpToolInfo>,
}

/// Standard `mcp.json` entry format compatible with Claude Desktop, Cursor, VS Code, and Copilot CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct McpJsonEntry {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    transport_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct McpJsonFile {
    #[serde(rename = "mcpServers", default)]
    mcp_servers: BTreeMap<String, McpJsonEntry>,
    /// Also accept VS Code's `"servers"` root key on read/import.
    #[serde(default, skip_serializing)]
    servers: BTreeMap<String, McpJsonEntry>,
}

pub struct McpStore {
    config_path: PathBuf,
    servers: RwLock<Vec<McpServerConfig>>,
    probes: RwLock<HashMap<String, McpProbeResult>>,
}

impl McpStore {
    /// Load MCP servers from `./data/mcp.json`.
    /// If the JSON file does not exist yet, automatically migrate any legacy `[[mcp_servers]]`
    /// entries from `jarvis.toml` and write the canonical `mcp.json` file.
    pub fn load_or_migrate(config_path: PathBuf, legacy_toml_servers: &[McpServerConfig]) -> Result<Self> {
        let servers = if config_path.exists() {
            let raw = fs::read_to_string(&config_path).with_context(|| {
                format!("failed to read MCP config {}", config_path.display())
            })?;
            parse_mcp_json(&raw).with_context(|| {
                format!("invalid JSON in MCP config {}", config_path.display())
            })?
        } else {
            let seeded = legacy_toml_servers.to_vec();
            if let Some(parent) = config_path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = fs::create_dir_all(parent);
                }
            }
            let json_text = serialize_mcp_json(&seeded)?;
            fs::write(&config_path, &json_text).with_context(|| {
                format!("failed to create MCP config {}", config_path.display())
            })?;
            info!(
                path = %config_path.display(),
                count = seeded.len(),
                "Initialized standard mcp.json configuration"
            );
            seeded
        };

        Ok(Self {
            config_path,
            servers: RwLock::new(servers),
            probes: RwLock::new(HashMap::new()),
        })
    }

    #[allow(dead_code)]
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn config_path_display(&self) -> String {
        let p = fs::canonicalize(&self.config_path).unwrap_or_else(|_| self.config_path.clone());
        let s = p.to_string_lossy().to_string();
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    }

    pub fn list(&self) -> Vec<McpServerConfig> {
        self.servers
            .read()
            .expect("mcp_store servers rwlock poisoned")
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<McpServerConfig> {
        self.servers
            .read()
            .expect("mcp_store servers rwlock poisoned")
            .iter()
            .find(|s| s.name == id)
            .cloned()
    }

    pub fn default_enabled_names(&self) -> Vec<String> {
        self.servers
            .read()
            .expect("mcp_store servers rwlock poisoned")
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.name.clone())
            .collect()
    }

    pub fn get_probe(&self, id: &str) -> Option<McpProbeResult> {
        self.probes
            .read()
            .expect("mcp_store probes rwlock poisoned")
            .get(id)
            .cloned()
    }

    pub fn record_probe(&self, id: &str, result: McpProbeResult) {
        self.probes
            .write()
            .expect("mcp_store probes rwlock poisoned")
            .insert(id.to_string(), result);
    }

    pub fn clear_probe(&self, id: &str) {
        self.probes
            .write()
            .expect("mcp_store probes rwlock poisoned")
            .remove(id);
    }

    pub fn raw_json(&self) -> Result<String> {
        let list = self.list();
        serialize_mcp_json(&list)
    }

    pub fn replace_from_raw_json(&self, raw: &str) -> Result<Vec<McpServerConfig>> {
        let parsed = parse_mcp_json(raw)?;
        for srv in &parsed {
            validate_server(srv)?;
        }
        self.persist(&parsed)?;
        {
            let mut guard = self
                .servers
                .write()
                .expect("mcp_store servers rwlock poisoned");
            *guard = parsed.clone();
        }
        {
            let mut probes = self
                .probes
                .write()
                .expect("mcp_store probes rwlock poisoned");
            probes.clear();
        }
        Ok(parsed)
    }

    pub fn add_server(&self, mut server: McpServerConfig) -> Result<McpServerConfig> {
        normalize_server(&mut server);
        validate_server(&server)?;
        let mut guard = self
            .servers
            .write()
            .expect("mcp_store servers rwlock poisoned");
        if guard.iter().any(|s| s.name.eq_ignore_ascii_case(&server.name)) {
            return Err(anyhow!("MCP server `{}` already exists", server.name));
        }
        let mut next = guard.clone();
        next.push(server.clone());
        self.persist(&next)?;
        *guard = next;
        Ok(server)
    }

    pub fn update_server(&self, id: &str, mut server: McpServerConfig) -> Result<McpServerConfig> {
        normalize_server(&mut server);
        validate_server(&server)?;
        let mut guard = self
            .servers
            .write()
            .expect("mcp_store servers rwlock poisoned");
        let idx = guard
            .iter()
            .position(|s| s.name == id)
            .ok_or_else(|| anyhow!("MCP server `{id}` not found"))?;
        if server.name != id
            && guard
                .iter()
                .enumerate()
                .any(|(i, s)| i != idx && s.name.eq_ignore_ascii_case(&server.name))
        {
            return Err(anyhow!("MCP server `{}` already exists", server.name));
        }
        let mut next = guard.clone();
        next[idx] = server.clone();
        self.persist(&next)?;
        *guard = next;
        drop(guard);
        self.clear_probe(id);
        self.clear_probe(&server.name);
        Ok(server)
    }

    pub fn toggle_server(&self, id: &str, enabled: bool) -> Result<Option<McpServerConfig>> {
        let mut guard = self
            .servers
            .write()
            .expect("mcp_store servers rwlock poisoned");
        let Some(idx) = guard.iter().position(|s| s.name == id) else {
            return Ok(None);
        };
        let mut next = guard.clone();
        next[idx].enabled = enabled;
        let updated = next[idx].clone();
        self.persist(&next)?;
        *guard = next;
        drop(guard);
        if !enabled {
            self.clear_probe(id);
        }
        Ok(Some(updated))
    }

    pub fn delete_server(&self, id: &str) -> Result<bool> {
        let mut guard = self
            .servers
            .write()
            .expect("mcp_store servers rwlock poisoned");
        let Some(idx) = guard.iter().position(|s| s.name == id) else {
            return Ok(false);
        };
        let mut next = guard.clone();
        next.remove(idx);
        self.persist(&next)?;
        *guard = next;
        drop(guard);
        self.clear_probe(id);
        Ok(true)
    }

    fn persist(&self, servers: &[McpServerConfig]) -> Result<()> {
        if let Some(parent) = self.config_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json_text = serialize_mcp_json(servers)?;
        let tmp_path = self.config_path.with_extension("json.tmp");
        fs::write(&tmp_path, &json_text).with_context(|| {
            format!("failed to write temporary MCP config {}", tmp_path.display())
        })?;
        fs::rename(&tmp_path, &self.config_path).or_else(|_| {
            // Windows fallback if target exists and rename fails
            fs::write(&self.config_path, &json_text)
        })?;
        let _ = fs::remove_file(&tmp_path);
        Ok(())
    }

    pub fn server_to_api_json(&self, srv: &McpServerConfig) -> Value {
        let probe = self.get_probe(&srv.name);
        let transport = srv.effective_transport();
        let category = srv
            .category
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| infer_category(srv));

        let description = srv
            .description
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| {
                if transport == "http" || transport == "sse" {
                    format!(
                        "Remote {} MCP server ({})",
                        transport.to_uppercase(),
                        srv.url.as_deref().unwrap_or("")
                    )
                } else {
                    format!(
                        "Local stdio MCP server ({} {})",
                        srv.command,
                        srv.args.join(" ")
                    )
                    .trim()
                    .to_string()
                }
            });

        let (status, health_detail, last_checked_at, latency_ms, discovered_tools, server_info) =
            if !srv.enabled {
                (
                    "disabled".to_string(),
                    "Disabled in mcp.json".to_string(),
                    probe.as_ref().map(|p| p.checked_at.clone()),
                    None,
                    Vec::new(),
                    None,
                )
            } else if let Some(p) = probe {
                let info = match (&p.server_name, &p.server_version) {
                    (Some(n), Some(v)) if !v.is_empty() => Some(format!("{n} v{v}")),
                    (Some(n), _) => Some(n.clone()),
                    _ => None,
                };
                (
                    p.status,
                    p.health_detail,
                    Some(p.checked_at),
                    p.latency_ms,
                    p.tools,
                    info,
                )
            } else {
                let missing_envs = find_missing_env_refs(srv);
                if !missing_envs.is_empty() {
                    (
                        "needs_config".to_string(),
                        format!(
                            "Missing environment variable(s): {}",
                            missing_envs.join(", ")
                        ),
                        None,
                        None,
                        Vec::new(),
                        None,
                    )
                } else {
                    (
                        "ready".to_string(),
                        "Configured in mcp.json — click Test Connection to verify & discover tools"
                            .to_string(),
                        None,
                        None,
                        Vec::new(),
                        None,
                    )
                }
            };

        let mut env_vars: Vec<String> = srv.env.keys().cloned().collect();
        env_vars.sort();
        let mut header_keys: Vec<String> = srv.headers.keys().cloned().collect();
        header_keys.sort();

        json!({
            "id": srv.name,
            "name": srv.name,
            "transport_type": transport,
            "category": category,
            "description": description,
            "command": srv.command,
            "args": srv.args,
            "url": srv.url,
            "env": srv.env,
            "headers": srv.headers,
            "cwd": srv.cwd,
            "allowed_tools": srv.tools,
            "timeout_ms": srv.timeout_ms,
            "enabled": srv.enabled,
            "status": status,
            "last_checked_at": last_checked_at,
            "latency_ms": latency_ms,
            "health_detail": health_detail,
            "server_info": server_info,
            "tools": discovered_tools,
            "env_vars": env_vars,
            "header_keys": header_keys,
        })
    }
}

pub fn normalize_server(srv: &mut McpServerConfig) {
    srv.name = srv.name.trim().to_string();
    srv.command = srv.command.trim().to_string();
    srv.args = srv
        .args
        .iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    srv.url = srv
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    srv.cwd = srv
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    srv.description = srv
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    srv.category = srv
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    srv.transport_type = srv
        .transport_type
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
}

pub fn validate_server(srv: &McpServerConfig) -> Result<()> {
    let name = srv.name.trim();
    if name.is_empty() {
        return Err(anyhow!("MCP server name is required"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(anyhow!(
            "MCP server name `{name}` may only contain letters, digits, '-', '_', and '.'"
        ));
    }
    let transport = srv.effective_transport();
    if transport == "http" || transport == "sse" {
        let url = srv.url.as_deref().map(str::trim).unwrap_or("");
        if url.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(anyhow!(
                "Remote {transport} MCP server `{name}` requires a valid http:// or https:// URL"
            ));
        }
    } else if srv.command.trim().is_empty() {
        return Err(anyhow!(
            "Stdio MCP server `{name}` requires a command (e.g. `npx`, `uvx`, `node`, `python`)"
        ));
    }
    Ok(())
}

fn infer_category(srv: &McpServerConfig) -> String {
    let lower = format!(
        "{} {} {}",
        srv.name,
        srv.command,
        srv.args.join(" ")
    )
    .to_ascii_lowercase();
    if lower.contains("playwright") || lower.contains("puppeteer") || lower.contains("browser") {
        "browser".to_string()
    } else if lower.contains("github") || lower.contains("git") || lower.contains("jira") || lower.contains("linear") {
        "dev".to_string()
    } else if lower.contains("postgres") || lower.contains("sqlite") || lower.contains("filesystem") || lower.contains("memory") {
        "data".to_string()
    } else if srv.effective_transport() == "http" || srv.effective_transport() == "sse" {
        "remote".to_string()
    } else {
        "mcp".to_string()
    }
}

/// Resolve `${env:VAR_NAME}` placeholders in a string using process environment variables.
pub fn resolve_env_template(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${env:") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 6..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            if let Ok(val) = std::env::var(var_name) {
                out.push_str(&val);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub fn resolve_env_map(map: &HashMap<String, String>) -> HashMap<String, String> {
    map.iter()
        .map(|(k, v)| (k.clone(), resolve_env_template(v)))
        .collect()
}

fn collect_missing_refs(raw: &str, missing: &mut Vec<String>) {
    let mut rest = raw;
    while let Some(start) = rest.find("${env:") {
        let after = &rest[start + 6..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            if !var_name.is_empty()
                && std::env::var(var_name)
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(true)
                && !missing.iter().any(|m| m == var_name)
            {
                missing.push(var_name.to_string());
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
}

fn find_missing_env_refs(srv: &McpServerConfig) -> Vec<String> {
    let mut missing = Vec::new();
    for v in srv.env.values() {
        collect_missing_refs(v, &mut missing);
    }
    for v in srv.headers.values() {
        collect_missing_refs(v, &mut missing);
    }
    if let Some(ref url) = srv.url {
        collect_missing_refs(url, &mut missing);
    }
    missing
}

pub fn parse_mcp_json(raw: &str) -> Result<Vec<McpServerConfig>> {
    let file: McpJsonFile = serde_json::from_str(raw).context("failed to parse mcp.json")?;
    let merged: BTreeMap<String, McpJsonEntry> = if !file.mcp_servers.is_empty() {
        file.mcp_servers
    } else {
        file.servers
    };

    let mut out = Vec::with_capacity(merged.len());
    for (name, entry) in merged {
        let enabled = match (entry.enabled, entry.disabled) {
            (Some(e), _) => e,
            (None, Some(d)) => !d,
            (None, None) => true,
        };
        let mut srv = McpServerConfig {
            name,
            transport_type: entry.transport_type,
            command: entry.command.unwrap_or_default(),
            args: entry.args,
            url: entry.url,
            headers: entry.headers,
            env: entry.env,
            cwd: entry.cwd,
            tools: entry.tools,
            timeout_ms: entry.timeout,
            description: entry.description,
            category: entry.category,
            enabled,
        };
        normalize_server(&mut srv);
        out.push(srv);
    }
    Ok(out)
}

pub fn serialize_mcp_json(servers: &[McpServerConfig]) -> Result<String> {
    let mut map = BTreeMap::new();
    for srv in servers {
        let transport = srv.effective_transport();
        let is_remote = transport == "http" || transport == "sse";
        let entry = McpJsonEntry {
            transport_type: if is_remote {
                Some(transport.to_string())
            } else {
                srv.transport_type
                    .clone()
                    .filter(|t| t != "stdio" && t != "local")
            },
            command: if is_remote || srv.command.trim().is_empty() {
                None
            } else {
                Some(srv.command.clone())
            },
            args: if is_remote {
                Vec::new()
            } else {
                srv.args.clone()
            },
            url: if is_remote { srv.url.clone() } else { None },
            headers: if is_remote {
                srv.headers.clone()
            } else {
                HashMap::new()
            },
            env: srv.env.clone(),
            cwd: srv.cwd.clone(),
            tools: srv.tools.clone(),
            timeout: srv.timeout_ms,
            description: srv.description.clone(),
            category: srv.category.clone(),
            enabled: Some(srv.enabled),
            disabled: None,
        };
        map.insert(srv.name.clone(), entry);
    }

    let wrapper = McpJsonFile {
        mcp_servers: map,
        servers: BTreeMap::new(),
    };
    let mut text = serde_json::to_string_pretty(&wrapper)?;
    text.push('\n');
    Ok(text)
}

/// Live connection & tool discovery probe for a configured MCP server.
pub async fn probe_mcp_server(
    srv: &McpServerConfig,
    playwright_cdp_endpoint: Option<String>,
) -> McpProbeResult {
    let checked_at = Utc::now().to_rfc3339();
    if !srv.enabled {
        return McpProbeResult {
            status: "disabled".to_string(),
            health_detail: "Server is disabled".to_string(),
            checked_at,
            latency_ms: None,
            server_name: None,
            server_version: None,
            tools: Vec::new(),
        };
    }

    let missing_envs = find_missing_env_refs(srv);
    if !missing_envs.is_empty() {
        return McpProbeResult {
            status: "needs_config".to_string(),
            health_detail: format!(
                "Missing required env var(s): {}",
                missing_envs.join(", ")
            ),
            checked_at,
            latency_ms: None,
            server_name: None,
            server_version: None,
            tools: Vec::new(),
        };
    }

    let started = Instant::now();
    let transport = srv.effective_transport();
    let res = if transport == "http" || transport == "sse" {
        probe_http_mcp(srv).await
    } else {
        probe_stdio_mcp(srv, playwright_cdp_endpoint).await
    };
    let latency_ms = started.elapsed().as_millis() as u64;

    match res {
        Ok((server_name, server_version, tools)) => {
            let count = tools.len();
            let detail = match (&server_name, &server_version) {
                (Some(n), Some(v)) if !v.is_empty() => {
                    format!("Connected to {n} v{v} · {count} tool{} discovered ({latency_ms}ms)", if count == 1 { "" } else { "s" })
                }
                (Some(n), _) => {
                    format!("Connected to {n} · {count} tool{} discovered ({latency_ms}ms)", if count == 1 { "" } else { "s" })
                }
                _ => {
                    format!("Connected · {count} tool{} discovered ({latency_ms}ms)", if count == 1 { "" } else { "s" })
                }
            };
            McpProbeResult {
                status: "connected".to_string(),
                health_detail: detail,
                checked_at,
                latency_ms: Some(latency_ms),
                server_name,
                server_version,
                tools,
            }
        }
        Err(err) => {
            warn!(server = %srv.name, %err, "MCP connection probe failed");
            McpProbeResult {
                status: "error".to_string(),
                health_detail: format!("Connection failed: {err}"),
                checked_at,
                latency_ms: Some(latency_ms),
                server_name: None,
                server_version: None,
                tools: Vec::new(),
            }
        }
    }
}

async fn probe_stdio_mcp(
    srv: &McpServerConfig,
    playwright_cdp_endpoint: Option<String>,
) -> Result<(Option<String>, Option<String>, Vec<McpToolInfo>)> {
    let mut args = srv.args.clone();
    let is_playwright = srv.name.eq_ignore_ascii_case("playwright")
        || args.iter().any(|a| a.contains("@playwright/mcp"));
    if is_playwright && !args.iter().any(|a| a == "--cdp-endpoint") {
        if let Some(cdp) = playwright_cdp_endpoint {
            let mut cleaned = Vec::with_capacity(args.len() + 2);
            let mut i = 0;
            while i < args.len() {
                if args[i] == "--user-data-dir" {
                    i += 2;
                    continue;
                }
                if args[i].starts_with("--user-data-dir=") {
                    i += 1;
                    continue;
                }
                cleaned.push(args[i].clone());
                i += 1;
            }
            cleaned.push("--cdp-endpoint".to_string());
            cleaned.push(cdp);
            args = cleaned;
        }
    }

    let mut cmd = build_stdio_command(&srv.command, &args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(ref cwd) = srv.cwd {
        if !cwd.trim().is_empty() {
            cmd.current_dir(cwd);
        }
    }
    let resolved_env = resolve_env_map(&srv.env);
    for (k, v) in resolved_env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "could not spawn `{}` (verify command is installed and on PATH)",
            srv.command
        )
    })?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("failed to open MCP stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("failed to open MCP stdout"))?;
    let stderr = child.stderr.take();

    let timeout_secs = srv
        .timeout_ms
        .map(|ms| (ms / 1000).clamp(5, 45))
        .unwrap_or(20);

    let probe_fut = async {
        let mut lines = BufReader::new(stdout).lines();

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "jarvisd", "version": "0.2.0" }
            }
        });
        let mut init_line = serde_json::to_string(&init_req)?;
        init_line.push('\n');
        stdin.write_all(init_line.as_bytes()).await?;
        stdin.flush().await?;

        let mut server_name: Option<String> = None;
        let mut server_version: Option<String> = None;
        let mut init_ok = false;

        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if val.get("id").and_then(|v| v.as_i64()) == Some(1) {
                    if let Some(err) = val.get("error") {
                        return Err(anyhow!("MCP initialize error: {err}"));
                    }
                    server_name = val
                        .pointer("/result/serverInfo/name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    server_version = val
                        .pointer("/result/serverInfo/version")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    init_ok = true;
                    break;
                }
            }
        }

        if !init_ok {
            return Err(anyhow!("server exited before responding to MCP initialize"));
        }

        let init_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let mut notif_line = serde_json::to_string(&init_notif)?;
        notif_line.push('\n');
        stdin.write_all(notif_line.as_bytes()).await?;
        stdin.flush().await?;

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        let mut list_line = serde_json::to_string(&list_req)?;
        list_line.push('\n');
        stdin.write_all(list_line.as_bytes()).await?;
        stdin.flush().await?;

        let mut tools = Vec::new();
        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if val.get("id").and_then(|v| v.as_i64()) == Some(2) {
                    if let Some(arr) = val.pointer("/result/tools").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                                let desc = item
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                tools.push(McpToolInfo {
                                    name: name.to_string(),
                                    description: desc,
                                });
                            }
                        }
                    }
                    break;
                }
            }
        }

        Ok((server_name, server_version, tools))
    };

    let result = tokio::time::timeout(Duration::from_secs(timeout_secs), probe_fut).await;
    drop(stdin);
    let _ = child.kill().await;

    match result {
        Ok(Ok(ok)) => Ok(ok),
        Ok(Err(err)) => {
            if let Some(mut se) = stderr {
                let mut buf = String::new();
                let _ = tokio::time::timeout(
                    Duration::from_millis(300),
                    tokio::io::AsyncReadExt::read_to_string(&mut se, &mut buf),
                )
                .await;
                let trimmed = buf.trim();
                if !trimmed.is_empty() {
                    let excerpt: String = trimmed.chars().take(320).collect();
                    return Err(anyhow!("{err} — stderr: {excerpt}"));
                }
            }
            Err(err)
        }
        Err(_) => Err(anyhow!("timed out after {timeout_secs}s waiting for MCP handshake")),
    }
}

async fn probe_http_mcp(
    srv: &McpServerConfig,
) -> Result<(Option<String>, Option<String>, Vec<McpToolInfo>)> {
    let raw_url = srv
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow!("missing URL"))?;
    let url = resolve_env_template(raw_url);
    let timeout_secs = srv
        .timeout_ms
        .map(|ms| (ms / 1000).clamp(5, 30))
        .unwrap_or(15);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()?;

    let resolved_headers = resolve_env_map(&srv.headers);
    let apply_headers = |mut req: reqwest::RequestBuilder| -> reqwest::RequestBuilder {
        req = req
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2024-11-05");
        for (k, v) in &resolved_headers {
            req = req.header(k, v);
        }
        req
    };

    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "jarvisd", "version": "0.2.0" }
        }
    });

    let resp = apply_headers(client.post(&url)).json(&init_body).send().await?;
    let status = resp.status();
    let session_id = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body_text = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        // Legacy SSE servers may only respond to GET on the SSE endpoint
        if srv.effective_transport() == "sse" && (status.as_u16() == 404 || status.as_u16() == 405) {
            let mut get_req = client.get(&url).header("Accept", "text/event-stream");
            for (k, v) in &resolved_headers {
                get_req = get_req.header(k, v);
            }
            let get_resp = get_req.send().await?;
            if get_resp.status().is_success() {
                return Ok((Some(srv.name.clone()), None, Vec::new()));
            }
        }
        let excerpt: String = body_text.trim().chars().take(240).collect();
        return Err(anyhow!("HTTP {status}: {excerpt}"));
    }

    let init_val = extract_jsonrpc_value(&body_text);
    let server_name = init_val
        .as_ref()
        .and_then(|v| v.pointer("/result/serverInfo/name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let server_version = init_val
        .as_ref()
        .and_then(|v| v.pointer("/result/serverInfo/version"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // Follow up with tools/list
    let mut list_req = apply_headers(client.post(&url));
    if let Some(ref sid) = session_id {
        list_req = list_req.header("Mcp-Session-Id", sid);
    }
    let list_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });

    let mut tools = Vec::new();
    if let Ok(list_resp) = list_req.json(&list_body).send().await {
        if list_resp.status().is_success() {
            if let Ok(text) = list_resp.text().await {
                if let Some(val) = extract_jsonrpc_value(&text) {
                    if let Some(arr) = val.pointer("/result/tools").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                                let desc = item
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                tools.push(McpToolInfo {
                                    name: name.to_string(),
                                    description: desc,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    Ok((server_name, server_version, tools))
}

fn extract_jsonrpc_value(body: &str) -> Option<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    // Parse SSE `data: {...}` lines
    for line in trimmed.lines() {
        let l = line.trim();
        if let Some(data) = l.strip_prefix("data:") {
            let candidate = data.trim();
            if let Ok(val) = serde_json::from_str::<Value>(candidate) {
                if val.get("jsonrpc").is_some() || val.get("result").is_some() {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn build_stdio_command(program: &str, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        let lower = program.trim().to_ascii_lowercase();
        let needs_cmd = matches!(
            lower.as_str(),
            "npx" | "npm" | "pnpm" | "yarn" | "bunx"
        ) || lower.ends_with(".cmd")
            || lower.ends_with(".bat");
        if needs_cmd {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg(program).args(args);
            return cmd;
        }
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_json_round_trip_and_vscode_servers_import() {
        let dir = std::env::temp_dir().join(format!("jarvis-mcp-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcp.json");

        let legacy = vec![McpServerConfig {
            name: "playwright".to_string(),
            transport_type: None,
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "@playwright/mcp@latest".to_string()],
            url: None,
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: None,
            description: Some("Browser MCP".to_string()),
            category: Some("browser".to_string()),
            enabled: true,
        }];

        let store = McpStore::load_or_migrate(path.clone(), &legacy).unwrap();
        assert!(path.exists());
        assert_eq!(store.list().len(), 1);

        // Add remote HTTP server
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer ${env:TEST_TOKEN}".to_string());
        store
            .add_server(McpServerConfig {
                name: "remote-api".to_string(),
                transport_type: Some("http".to_string()),
                command: String::new(),
                args: Vec::new(),
                url: Some("https://mcp.example.com/mcp".to_string()),
                headers,
                env: HashMap::new(),
                cwd: None,
                tools: Vec::new(),
                timeout_ms: None,
                description: None,
                category: None,
                enabled: true,
            })
            .unwrap();

        // Reload from disk and verify persistence
        let reloaded = McpStore::load_or_migrate(path.clone(), &[]).unwrap();
        assert_eq!(reloaded.list().len(), 2);

        // Toggle persists
        reloaded.toggle_server("playwright", false).unwrap();
        let reloaded2 = McpStore::load_or_migrate(path.clone(), &[]).unwrap();
        assert!(!reloaded2.get("playwright").unwrap().enabled);

        // VS Code `"servers"` root key import
        let vscode_json = r#"{ "servers": { "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] } } }"#;
        let parsed = parse_mcp_json(vscode_json).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "fs");

        // Delete persists
        assert!(reloaded2.delete_server("remote-api").unwrap());
        let reloaded3 = McpStore::load_or_migrate(path.clone(), &[]).unwrap();
        assert_eq!(reloaded3.list().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_template_interpolation_works() {
        std::env::set_var("JARVIS_TEST_MCP_KEY", "secret-val");
        assert_eq!(
            resolve_env_template("Bearer ${env:JARVIS_TEST_MCP_KEY}!"),
            "Bearer secret-val!"
        );
        std::env::remove_var("JARVIS_TEST_MCP_KEY");
    }
}
