pub mod docker_sandbox;
pub mod mcp_client;
pub mod teams_webhook;

use crate::bus::EventBus;
use crate::db::Database;
use crate::providers::ToolSpec;
use anyhow::{anyhow, Result};
use jarvis_core::{
    AgentDefinition, BusEvent, CorrelationContext, EventKind, JarvisConfig, TrustTier,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Built-in + MCP tool execution registry with risk declarations for policy gating.
pub struct ToolRegistry {
    cfg: JarvisConfig,
    db: Arc<Database>,
    bus: Arc<EventBus>,
}

impl ToolRegistry {
    pub fn new(cfg: JarvisConfig, db: Arc<Database>, bus: Arc<EventBus>) -> Self {
        Self { cfg, db, bus }
    }

    /// Return the default risk tier for a tool before per-agent AGENT.md overrides.
    pub fn declared_risk(&self, tool_name: &str) -> TrustTier {
        if crate::app_tools::is_app_tool(tool_name) {
            return if crate::app_tools::is_destructive_app_tool(tool_name) {
                TrustTier::RequireApproval
            } else {
                TrustTier::AutoRun
            };
        }
        match tool_name {
            // Read-only tools auto-run safely
            "github_list_recent_prs"
            | "memory_read"
            | "playwright_check_page"
            | "playwright_screenshot"
            | "mcp_call_readonly" => TrustTier::AutoRun,
            // Isolated Docker compute runs with notification
            "docker_run_python" | "memory_write" | "publish_bus_event" => TrustTier::Notify,
            // State-changing external or browser mutation tools require human approval
            "teams_post_message"
            | "github_create_fix_pr"
            | "playwright_submit_form"
            | "mcp_call_mutating" => TrustTier::RequireApproval,
            _ => TrustTier::RequireApproval,
        }
    }

    /// Return JSON-schema tool definitions exposed to an agent based on its `AGENT.md` allowlist.
    pub fn specs_for_agent(&self, agent: &AgentDefinition) -> Vec<ToolSpec> {
        let all = vec![
            ToolSpec {
                name: "playwright_check_page".to_string(),
                description: "Read-only browser inspection via Playwright MCP using the persistent Chromium profile. Returns page status or `waiting_for_auth` if corporate SSO login is detected.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["url"],
                    "properties": {
                        "url": { "type": "string", "description": "Target URL to inspect" },
                        "selector": { "type": "string", "description": "Optional CSS selector to read text from" }
                    }
                }),
            },
            ToolSpec {
                name: "playwright_screenshot".to_string(),
                description: "Navigate to a URL via Playwright MCP and capture a full-page screenshot plus accessibility snapshot for multimodal visual inspection.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["url"],
                    "properties": {
                        "url": { "type": "string", "description": "Target URL to navigate and screenshot" },
                        "full_page": { "type": "boolean", "default": true }
                    }
                }),
            },
            ToolSpec {
                name: "playwright_submit_form".to_string(),
                description: "Mutating browser action via Playwright MCP to fill and submit a web form (e.g., timesheet). Gated by human approval.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["url", "actions"],
                    "properties": {
                        "url": { "type": "string" },
                        "actions": { "type": "array", "items": { "type": "object" } }
                    }
                }),
            },
            ToolSpec {
                name: "github_list_recent_prs".to_string(),
                description: "Poll GitHub REST API for recent open pull requests and commits on a repository (firewall/VPN safe).".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["repo"],
                    "properties": {
                        "repo": { "type": "string", "description": "owner/repo format" },
                        "limit": { "type": "integer", "default": 5 }
                    }
                }),
            },
            ToolSpec {
                name: "teams_post_message".to_string(),
                description: "Post a formatted card/message to Microsoft Teams via Incoming Webhook. Gated by approval unless auto-approved.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["title", "summary"],
                    "properties": {
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "webhook_url": { "type": "string", "description": "Optional override; defaults to TEAMS_WEBHOOK_URL env var" }
                    }
                }),
            },
            ToolSpec {
                name: "docker_run_python".to_string(),
                description: "Execute a Python script inside an ephemeral, network-disabled, read-only Docker container.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["code"],
                    "properties": {
                        "code": { "type": "string", "description": "Python 3 source code to run" }
                    }
                }),
            },
            ToolSpec {
                name: "memory_write".to_string(),
                description: "Store a persistent key/value fact in local SQLite agent memory.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["key", "value"],
                    "properties": {
                        "key": { "type": "string" },
                        "value": { "type": "string" }
                    }
                }),
            },
            ToolSpec {
                name: "publish_bus_event".to_string(),
                description: "Publish an event to the internal Jarvis event bus so another subscribed agent can react.".to_string(),
                parameters: json!({
                    "type": "object",
                    "required": ["topic", "payload"],
                    "properties": {
                        "topic": { "type": "string" },
                        "payload": { "type": "object" }
                    }
                }),
            },
        ];

        if agent.meta.tools.is_empty() {
            return all;
        }
        all.into_iter()
            .filter(|spec| agent.meta.tools.iter().any(|t| t == &spec.name || t == "*"))
            .collect()
    }

    pub async fn execute(
        &self,
        agent: &AgentDefinition,
        thread_id: &str,
        run_id: &str,
        correlation: &CorrelationContext,
        tool_name: &str,
        args: &Value,
    ) -> Result<Value> {
        match tool_name {
            "playwright_check_page" => {
                let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                mcp_client::invoke_mcp_tool(
                    &self.cfg,
                    "playwright",
                    "browser_navigate",
                    json!({ "url": url }),
                )
                .await
            }
            "playwright_screenshot" => {
                let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let full_page = args
                    .get("full_page")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let steps = mcp_client::invoke_mcp_sequence(
                    &self.cfg,
                    "playwright",
                    &[
                        ("browser_navigate", json!({ "url": url })),
                        ("browser_snapshot", json!({})),
                        ("browser_take_screenshot", json!({ "fullPage": full_page })),
                    ],
                )
                .await?;

                let mut screenshot_data_url: Option<String> = None;
                let mut text_blocks: Vec<String> = Vec::new();
                for step in &steps {
                    if step.get("waiting_for_auth").and_then(|v| v.as_bool()) == Some(true) {
                        return Ok(step.clone());
                    }
                    if let Some(arr) = step.get("content").and_then(|v| v.as_array()) {
                        for block in arr {
                            match block.get("type").and_then(|v| v.as_str()) {
                                Some("image") => {
                                    if let Some(b64) = block.get("data").and_then(|v| v.as_str()) {
                                        let mime = block
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/png");
                                        screenshot_data_url =
                                            Some(format!("data:{mime};base64,{b64}"));
                                    }
                                }
                                Some("text") => {
                                    if let Some(txt) = block.get("text").and_then(|v| v.as_str()) {
                                        text_blocks.push(txt.to_string());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }

                Ok(json!({
                    "captured": screenshot_data_url.is_some(),
                    "browser_mcp_connected": true,
                    "url": url,
                    "snapshot_excerpt": text_blocks.join("\n").chars().take(3500).collect::<String>(),
                    "screenshot_data_url": screenshot_data_url,
                }))
            }
            "playwright_submit_form" => {
                mcp_client::invoke_mcp_tool(
                    &self.cfg,
                    "playwright",
                    "browser_evaluate",
                    args.clone(),
                )
                .await
            }
            "github_list_recent_prs" => poll_github_prs(args).await,
            "teams_post_message" => teams_webhook::send_teams_card(args).await,
            "docker_run_python" => {
                let code = args
                    .get("code")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("missing `code` parameter"))?;
                docker_sandbox::run_python(&self.cfg.docker, code).await
            }
            "memory_write" => {
                let key = args
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("missing `key` parameter"))?;
                let val = args
                    .get("value")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("missing `value` parameter"))?;
                self.db.upsert_memory(&agent.meta.id, key, val)?;
                Ok(json!({ "saved": true, "scope": agent.meta.id, "key": key }))
            }
            "publish_bus_event" => {
                let topic = args
                    .get("topic")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("missing `topic` parameter"))?;
                let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));
                let evt = BusEvent::new(
                    topic,
                    EventKind::CustomTopic,
                    Some(agent.meta.id.clone()),
                    Some(thread_id.to_string()),
                    Some(run_id.to_string()),
                    correlation.clone(),
                    payload,
                );
                self.bus.publish(evt)?;
                Ok(json!({ "published": true, "topic": topic }))
            }
            other => Err(anyhow!("unknown tool `{other}`")),
        }
    }
}

async fn poll_github_prs(args: &Value) -> Result<Value> {
    let repo = args
        .get("repo")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| std::env::var("GITHUB_REVIEW_REPO").ok())
        .ok_or_else(|| anyhow!("missing `repo` argument and GITHUB_REVIEW_REPO env var"))?;
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5);

    let url = format!("https://api.github.com/repos/{repo}/pulls?state=open&per_page={limit}");
    let client = reqwest::Client::new();
    let mut req = client
        .get(&url)
        .header("User-Agent", "jarvisd/0.1")
        .header("Accept", "application/vnd.github+json");

    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        if !token.trim().is_empty() {
            req = req.bearer_auth(token);
        }
    }

    let resp = req.send().await?;
    let status = resp.status();
    let body: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!("GitHub API error ({status}): {body}"));
    }

    let summaries: Vec<Value> = body
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|pr| {
            json!({
                "number": pr.get("number"),
                "title": pr.get("title"),
                "author": pr.pointer("/user/login"),
                "html_url": pr.get("html_url"),
                "updated_at": pr.get("updated_at"),
                "draft": pr.get("draft"),
            })
        })
        .collect();

    Ok(json!({ "repo": repo, "open_prs": summaries }))
}
