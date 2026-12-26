use crate::redact;
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use jarvis_core::config::McpServerConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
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
    secrets: Option<Arc<SecretStore>>,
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
            secrets: None,
        })
    }

    pub fn with_secrets(mut self, secrets: Arc<SecretStore>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    /// Returns `(secret_name, mcp_server_name)` pairs for every `${secret:NAME}` / `${env:NAME}`
    /// template referenced across configured MCP servers.
    pub fn collect_secret_references(&self) -> Vec<(String, String)> {
        let guard = self
            .servers
            .read()
            .expect("mcp_store servers rwlock poisoned");
        let mut refs = Vec::new();
        for srv in guard.iter() {
            let mut seen_for_srv = Vec::new();
            for v in srv.env.values() {
                for name in extract_template_refs(v) {
                    if !seen_for_srv.contains(&name) {
                        seen_for_srv.push(name);
                    }
                }
            }
            for v in srv.headers.values() {
                for name in extract_template_refs(v) {
                    if !seen_for_srv.contains(&name) {
                        seen_for_srv.push(name);
                    }
                }
            }
            if let Some(ref url) = srv.url {
                for name in extract_template_refs(url) {
                    if !seen_for_srv.contains(&name) {
                        seen_for_srv.push(name);
                    }
                }
            }
            for name in seen_for_srv {
                refs.push((name, srv.name.clone()));
            }
        }
        refs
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
        {
            let mut guard = self
                .servers
                .write()
                .expect("mcp_store servers rwlock poisoned");
            self.persist(&parsed)?;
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
        // Preserve existing stored values when the UI echoes back `[REDACTED]` placeholders
        let existing = &guard[idx];
        for (k, v) in server.env.iter_mut() {
            if v == redact::REDACTED {
                if let Some(orig) = existing.env.get(k) {
                    *v = orig.clone();
                }
            }
        }
        for (k, v) in server.headers.iter_mut() {
            if v == redact::REDACTED {
                if let Some(orig) = existing.headers.get(k) {
                    *v = orig.clone();
                }
            }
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
        let base_name = self
            .config_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp.json");
        let tmp_path = self
            .config_path
            .with_file_name(format!("{base_name}.{}.tmp", uuid::Uuid::new_v4()));
        if let Err(err) = fs::write(&tmp_path, &json_text) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| {
                format!("failed to write temporary MCP config {}", tmp_path.display())
            });
        }
        if let Err(_rename_err) = fs::rename(&tmp_path, &self.config_path) {
            // Windows fallback if target exists and rename fails
            let write_res = fs::write(&self.config_path, &json_text);
            let _ = fs::remove_file(&tmp_path);
            write_res.with_context(|| {
                format!("failed to write MCP config {}", self.config_path.display())
            })?;
        }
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
                let missing_envs = find_missing_env_refs(srv, self.secrets.as_deref());
                if !missing_envs.is_empty() {
                    (
                        "needs_config".to_string(),
                        format!(
                            "Missing secret / environment variable(s): {}",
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

        let masked_env = mask_mcp_map(&srv.env);
        let masked_headers = mask_mcp_map(&srv.headers);

        json!({
            "id": srv.name,
            "name": srv.name,
            "transport_type": transport,
            "category": category,
            "description": description,
            "command": srv.command,
            "args": srv.args,
            "url": srv.url,
            "env": masked_env,
            "headers": masked_headers,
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

fn is_template_reference(val: &str) -> bool {
    val.contains("${secret:") || val.contains("${env:")
}

fn should_mask_mcp_value(key: &str, val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed == redact::REDACTED || is_template_reference(trimmed) {
        return false;
    }
    let normalized_key = key.replace('-', "_");
    if redact::is_sensitive_key(&normalized_key) {
        return true;
    }
    let lower_val = trimmed.to_ascii_lowercase();
    if lower_val.starts_with("bearer ") || lower_val.starts_with("basic ") {
        return true;
    }
    redact::redact_str(trimmed) != trimmed
}

fn mask_mcp_map(map: &HashMap<String, String>) -> HashMap<String, String> {
    map.iter()
        .map(|(k, v)| {
            if should_mask_mcp_value(k, v) {
                (k.clone(), redact::REDACTED.to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

fn find_next_template_token(s: &str) -> Option<(usize, usize)> {
    let env_pos = s.find("${env:").map(|pos| (pos, 6usize));
    let secret_pos = s.find("${secret:").map(|pos| (pos, 9usize));
    match (env_pos, secret_pos) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Extracts all variable names referenced via `${secret:NAME}` or `${env:NAME}`.
pub fn extract_template_refs(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some((start, prefix_len)) = find_next_template_token(rest) {
        let after = &rest[start + prefix_len..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            if !var_name.is_empty() && !out.iter().any(|existing| existing == var_name) {
                out.push(var_name.to_string());
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

/// Resolve `${secret:NAME}` and `${env:NAME}` placeholders through `SecretStore` (or `std::env::var` fallback).
pub fn resolve_template_with_secrets(raw: &str, secrets: Option<&SecretStore>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((start, prefix_len)) = find_next_template_token(rest) {
        out.push_str(&rest[..start]);
        let after = &rest[start + prefix_len..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            let resolved = if let Some(store) = secrets {
                store.get(var_name)
            } else {
                std::env::var(var_name).ok()
            };
            if let Some(val) = resolved {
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

pub fn resolve_map_with_secrets(
    map: &HashMap<String, String>,
    secrets: Option<&SecretStore>,
) -> HashMap<String, String> {
    map.iter()
        .map(|(k, v)| (k.clone(), resolve_template_with_secrets(v, secrets)))
        .collect()
}

/// Resolve `${secret:NAME}` and `${env:NAME}` placeholders using process environment variables.
#[cfg(test)]
pub fn resolve_env_template(raw: &str) -> String {
    resolve_template_with_secrets(raw, None)
}

fn collect_missing_refs(raw: &str, secrets: Option<&SecretStore>, missing: &mut Vec<String>) {
    for var_name in extract_template_refs(raw) {
        let is_present = if let Some(store) = secrets {
            store.get(&var_name).map(|v| !v.trim().is_empty()).unwrap_or(false)
        } else {
            std::env::var(&var_name)
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
        };
        if !is_present && !missing.iter().any(|m| m == &var_name) {
            missing.push(var_name);
        }
    }
}

fn find_missing_env_refs(srv: &McpServerConfig, secrets: Option<&SecretStore>) -> Vec<String> {
    let mut missing = Vec::new();
    for v in srv.env.values() {
        collect_missing_refs(v, secrets, &mut missing);
    }
    for v in srv.headers.values() {
        collect_missing_refs(v, secrets, &mut missing);
    }
    if let Some(ref url) = srv.url {
        collect_missing_refs(url, secrets, &mut missing);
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
    probe_mcp_server_with_secrets(srv, playwright_cdp_endpoint, None).await
}

/// Live connection & tool discovery probe using `SecretStore` for `${secret:...}` / `${env:...}` resolution.
pub async fn probe_mcp_server_with_secrets(
    srv: &McpServerConfig,
    playwright_cdp_endpoint: Option<String>,
    secrets: Option<&SecretStore>,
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

    let missing_envs = find_missing_env_refs(srv, secrets);
    if !missing_envs.is_empty() {
        return McpProbeResult {
            status: "needs_config".to_string(),
            health_detail: format!(
                "Missing required secret / env var(s): {}",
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
        probe_http_mcp(srv, secrets).await
    } else {
        probe_stdio_mcp(srv, playwright_cdp_endpoint, secrets).await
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
    secrets: Option<&SecretStore>,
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
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(ref cwd) = srv.cwd {
        if !cwd.trim().is_empty() {
            cmd.current_dir(cwd);
        }
    }
    if let Some(store) = secrets {
        if store.scrub_subprocess_env() {
            for (k, _) in std::env::vars() {
                if redact::is_sensitive_key(&k) || store.is_managed_secret_key(&k) {
                    cmd.env_remove(&k);
                }
            }
        }
    }
    let resolved_env = resolve_map_with_secrets(&srv.env, secrets);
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
    secrets: Option<&SecretStore>,
) -> Result<(Option<String>, Option<String>, Vec<McpToolInfo>)> {
    let raw_url = srv
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow!("missing URL"))?;
    let url = resolve_template_with_secrets(raw_url, secrets);
    let timeout_secs = srv
        .timeout_ms
        .map(|ms| (ms / 1000).clamp(5, 30))
        .unwrap_or(15);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()?;

    let resolved_headers = resolve_map_with_secrets(&srv.headers, secrets);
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

    if !status.is_success() {
        let body_text = resp.text().await.unwrap_or_default();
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

    let init_val = read_http_jsonrpc_response(resp, 1).await?;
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
            if let Ok(Some(val)) = read_http_jsonrpc_response(list_resp, 2).await {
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

    Ok((server_name, server_version, tools))
}

fn is_sse_response(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false)
}

async fn read_http_jsonrpc_response(
    resp: reqwest::Response,
    expected_id: i64,
) -> Result<Option<Value>> {
    if is_sse_response(&resp) {
        return read_sse_jsonrpc_response(resp, expected_id).await;
    }
    let body_text = resp.text().await.unwrap_or_default();
    Ok(extract_jsonrpc_value(&body_text))
}

async fn read_sse_jsonrpc_response(
    mut resp: reqwest::Response,
    expected_id: i64,
) -> Result<Option<Value>> {
    const MAX_SSE_BYTES: usize = 2 * 1024 * 1024;
    let mut raw_buf = String::new();
    let mut total_bytes = 0usize;
    let mut event_data_lines: Vec<String> = Vec::new();

    let try_match_jsonrpc = |candidate: &str| -> Option<Value> {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return None;
        }
        let val = serde_json::from_str::<Value>(trimmed).ok()?;
        let id_matches = val.get("id").and_then(|v| v.as_i64()) == Some(expected_id);
        let is_jsonrpc =
            val.get("jsonrpc").is_some() || val.get("result").is_some() || val.get("error").is_some();
        if id_matches && is_jsonrpc {
            Some(val)
        } else {
            None
        }
    };

    while let Some(chunk) = resp.chunk().await? {
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_SSE_BYTES {
            return Err(anyhow!(
                "SSE MCP response exceeded {MAX_SSE_BYTES} byte limit"
            ));
        }
        raw_buf.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(nl_pos) = raw_buf.find('\n') {
            let line = raw_buf[..nl_pos].trim_end_matches('\r').to_string();
            raw_buf.drain(..=nl_pos);

            if line.is_empty() {
                if !event_data_lines.is_empty() {
                    let combined = event_data_lines.join("\n");
                    event_data_lines.clear();
                    if let Some(val) = try_match_jsonrpc(&combined) {
                        return Ok(Some(val));
                    }
                }
                continue;
            }

            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if event_data_lines.is_empty() {
                    if let Some(val) = try_match_jsonrpc(trimmed) {
                        return Ok(Some(val));
                    }
                }
                event_data_lines.push(trimmed.to_string());
            }
        }
    }

    let tail = raw_buf.trim();
    if let Some(data) = tail.strip_prefix("data:") {
        event_data_lines.push(data.trim().to_string());
    }
    if !event_data_lines.is_empty() {
        let combined = event_data_lines.join("\n");
        if let Some(val) = try_match_jsonrpc(&combined) {
            return Ok(Some(val));
        }
    }

    Ok(None)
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

    #[test]
    fn secret_template_resolution_and_api_masking_round_trip() {
        let dir = std::env::temp_dir().join(format!("jarvis-mcp-secret-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(crate::db::Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, true));
        secrets
            .set_secret("MCP_GITHUB_PAT", "ghp_vault_token_999999", "mcp", "GitHub MCP token")
            .unwrap();

        assert_eq!(
            resolve_template_with_secrets("Bearer ${secret:MCP_GITHUB_PAT}", Some(&secrets)),
            "Bearer ghp_vault_token_999999"
        );
        assert_eq!(
            resolve_template_with_secrets("Bearer ${env:MCP_GITHUB_PAT}", Some(&secrets)),
            "Bearer ghp_vault_token_999999"
        );

        let store = McpStore::load_or_migrate(dir.join("mcp.json"), &[])
            .unwrap()
            .with_secrets(Arc::clone(&secrets));

        let mut env_map = HashMap::new();
        env_map.insert("GITHUB_TOKEN".to_string(), "${secret:MCP_GITHUB_PAT}".to_string());
        env_map.insert("RAW_API_KEY".to_string(), "sk-raw-secret-literal-12345".to_string());
        env_map.insert("LOG_LEVEL".to_string(), "info".to_string());

        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer raw-inline-jwt-9999".to_string());
        headers.insert("X-API-Key".to_string(), "${secret:MCP_GITHUB_PAT}".to_string());

        let srv = store
            .add_server(McpServerConfig {
                name: "secure-mcp".to_string(),
                transport_type: Some("http".to_string()),
                command: String::new(),
                args: Vec::new(),
                url: Some("https://mcp.example.com".to_string()),
                headers,
                env: env_map,
                cwd: None,
                tools: Vec::new(),
                timeout_ms: None,
                description: None,
                category: None,
                enabled: true,
            })
            .unwrap();

        // API JSON preserves ${secret:...} templates and non-sensitive values, masks raw literals
        let api_val = store.server_to_api_json(&srv);
        assert_eq!(api_val["status"], "ready");
        assert_eq!(api_val["env"]["GITHUB_TOKEN"], "${secret:MCP_GITHUB_PAT}");
        assert_eq!(api_val["env"]["RAW_API_KEY"], "[REDACTED]");
        assert_eq!(api_val["env"]["LOG_LEVEL"], "info");
        assert_eq!(api_val["headers"]["Authorization"], "[REDACTED]");
        assert_eq!(api_val["headers"]["X-API-Key"], "${secret:MCP_GITHUB_PAT}");

        // Updating server with echoed `[REDACTED]` preserves the original stored literal
        let mut patch = srv.clone();
        patch.env.insert("RAW_API_KEY".to_string(), "[REDACTED]".to_string());
        patch.headers.insert("Authorization".to_string(), "[REDACTED]".to_string());
        patch.description = Some("Updated description".to_string());
        let updated = store.update_server("secure-mcp", patch).unwrap();
        assert_eq!(
            updated.env.get("RAW_API_KEY").map(String::as_str),
            Some("sk-raw-secret-literal-12345")
        );
        assert_eq!(
            updated.headers.get("Authorization").map(String::as_str),
            Some("Bearer raw-inline-jwt-9999")
        );

        // Secret references include MCP_GITHUB_PAT -> secure-mcp
        let refs = store.collect_secret_references();
        assert!(refs.contains(&("MCP_GITHUB_PAT".to_string(), "secure-mcp".to_string())));

        redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropped_probe_stdio_mcp_terminates_child_pid() {
        let dir = std::env::temp_dir().join(format!("jarvis-mcp-kill-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("child.pid");

        let srv = McpServerConfig {
            name: "slow-stdio".to_string(),
            transport_type: Some("stdio".to_string()),
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                format!("echo $$ > '{}'; exec sleep 60", pid_file.display()),
            ],
            url: None,
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: Some(30_000),
            description: None,
            category: None,
            enabled: true,
        };

        let handle = tokio::spawn(async move { probe_stdio_mcp(&srv, None, None).await });

        // Wait until the spawned child writes its PID
        let mut child_pid: Option<u32> = None;
        for _ in 0..100 {
            if let Ok(text) = fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    child_pid = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pid = child_pid.expect("child process wrote its PID");

        // Abort/drop the probe future mid-flight
        handle.abort();
        let _ = handle.await;

        // Verify the child process is terminated promptly (no longer running)
        let mut terminated = false;
        for _ in 0..100 {
            let status = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let is_zombie = fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.contains(") Z "))
                .unwrap_or(true);
            if matches!(status, Ok(st) if !st.success()) || is_zombie {
                terminated = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            terminated,
            "child PID {pid} must be terminated when probe_stdio_mcp future is dropped"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_http_mcp_streams_sse_without_waiting_for_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            // Handle 2 POST requests: id=1 (initialize) and id=2 (tools/list).
            // For each, emit chunked SSE `data:` payload and intentionally keep the
            // HTTP stream open (never sending EOF) to verify streaming early-return.
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 4096];
                    let n = socket.read(&mut req_buf).await.unwrap_or(0);
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let sse_payload = if req_str.contains("\"tools/list\"") {
                        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"ping\",\"description\":\"Ping tool\"}]}}\n\n"
                    } else {
                        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"serverInfo\":{\"name\":\"sse-mcp\",\"version\":\"2.1\"}}}\n\n"
                    };
                    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
                    let chunk = format!("{:X}\r\n{}\r\n", sse_payload.len(), sse_payload);
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(chunk.as_bytes()).await;
                    let _ = socket.flush().await;
                    // Intentionally do NOT send terminating `0\r\n\r\n` chunk or close socket
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });

        let srv = McpServerConfig {
            name: "sse-test".to_string(),
            transport_type: Some("http".to_string()),
            command: String::new(),
            args: Vec::new(),
            url: Some(format!("http://{addr}/mcp")),
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: Some(15_000),
            description: None,
            category: None,
            enabled: true,
        };

        let started = Instant::now();
        let res = tokio::time::timeout(Duration::from_secs(4), probe_mcp_server(&srv, None))
            .await
            .expect("SSE probe must return promptly without waiting for EOF");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "SSE probe took too long: {:?}",
            started.elapsed()
        );
        assert_eq!(res.status, "connected", "detail: {}", res.health_detail);
        assert_eq!(res.server_name.as_deref(), Some("sse-mcp"));
        assert_eq!(res.server_version.as_deref(), Some("2.1"));
        assert_eq!(res.tools.len(), 1);
        assert_eq!(res.tools[0].name, "ping");

        server_task.abort();
    }

    #[test]
    fn concurrent_replace_from_raw_json_and_toggle_server_produces_valid_json() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-mcp-concurrent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcp.json");

        let seed = vec![McpServerConfig {
            name: "alpha".to_string(),
            transport_type: Some("http".to_string()),
            command: String::new(),
            args: Vec::new(),
            url: Some("https://mcp.example.com/a".to_string()),
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: None,
            description: None,
            category: None,
            enabled: true,
        }];
        let store = Arc::new(McpStore::load_or_migrate(path.clone(), &seed).unwrap());

        let raw_a = r#"{
            "mcpServers": {
                "alpha": { "type": "http", "url": "https://mcp.example.com/a", "enabled": true },
                "beta": { "type": "http", "url": "https://mcp.example.com/b", "enabled": true }
            }
        }"#;
        let raw_b = r#"{
            "mcpServers": {
                "alpha": { "type": "http", "url": "https://mcp.example.com/a", "enabled": false }
            }
        }"#;

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for worker in 0..4usize {
            let s = Arc::clone(&store);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                for iter in 0..25 {
                    if worker % 2 == 0 {
                        let raw = if iter % 2 == 0 { raw_a } else { raw_b };
                        s.replace_from_raw_json(raw)
                            .expect("replace_from_raw_json must succeed without rename errors");
                    } else {
                        let _ = s
                            .toggle_server("alpha", iter % 2 == 0)
                            .expect("toggle_server must succeed without rename errors");
                    }
                }
            }));
        }

        for h in handles {
            h.join().expect("worker joined cleanly");
        }

        // Resulting file on disk must be valid JSON and match in-memory store
        let on_disk = fs::read_to_string(&path).expect("read final mcp.json");
        let parsed = parse_mcp_json(&on_disk).expect("final mcp.json must be valid JSON");
        assert!(!parsed.is_empty());

        // No stray `.tmp` files left behind
        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "expected zero leftover .tmp files, found {:?}",
            leftover_tmps
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
