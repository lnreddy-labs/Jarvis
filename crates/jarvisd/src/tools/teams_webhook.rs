use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

const ADAPTIVE_CARD_SCHEMA: &str = "http://adaptivecards.io/schemas/adaptive-card.json";
const ADAPTIVE_CARD_CONTENT_TYPE: &str = "application/vnd.microsoft.card.adaptive";
const ADAPTIVE_CARD_VERSION: &str = "1.4";

/// Returns `true` only when the caller explicitly opts into legacy Office 365
/// Incoming Webhook MessageCards AND the webhook URL is a legacy
/// `webhook.office.com/webhookb2` endpoint (not Power Platform / Workflows).
pub fn should_use_legacy_card(webhook_url: &str, legacy_card_flag: bool) -> bool {
    if !legacy_card_flag {
        return false;
    }
    let lower = webhook_url.to_ascii_lowercase();
    if lower.contains("powerplatform.com")
        || lower.contains("logic.azure.com")
        || lower.contains("workflows")
    {
        return false;
    }
    lower.contains("webhook.office.com/webhookb2")
}

/// Maps a Jarvis severity level (`error`, `warning`, `success`, `info`) to an
/// Adaptive Card `TextBlock` color token.
fn adaptive_color_for_severity(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "error" | "critical" | "danger" | "failed" => "attention",
        "warning" | "warn" => "warning",
        "success" | "ok" | "good" => "good",
        _ => "accent",
    }
}

/// Maps a Jarvis severity level to a legacy MessageCard hex `themeColor`.
fn legacy_theme_color_for_severity(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "error" | "critical" | "danger" | "failed" => "D13438",
        "warning" | "warn" => "D83B01",
        "success" | "ok" | "good" => "107C10",
        _ => "0078D4",
    }
}

/// Builds a Microsoft Teams webhook payload.
///
/// Defaults to modern Microsoft Teams Workflows Adaptive Card v1.4 format.
/// Falls back to legacy `MessageCard` format only when `use_legacy_card` is `true`.
pub fn build_teams_payload(
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    use_legacy_card: bool,
) -> Value {
    let cleaned_action_url = action_url.map(str::trim).filter(|u| !u.is_empty());

    if use_legacy_card {
        let mut section = json!({
            "activityTitle": title,
            "text": summary,
            "markdown": true
        });
        if !facts.is_empty() {
            let legacy_facts: Vec<Value> = facts
                .iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            if let Some(obj) = section.as_object_mut() {
                obj.insert("facts".to_string(), Value::Array(legacy_facts));
            }
        }

        let mut card = json!({
            "@type": "MessageCard",
            "@context": "http://schema.org/extensions",
            "themeColor": legacy_theme_color_for_severity(severity),
            "summary": title,
            "sections": [section]
        });

        if let Some(url) = cleaned_action_url {
            if let Some(obj) = card.as_object_mut() {
                obj.insert(
                    "potentialAction".to_string(),
                    json!([{
                        "@type": "OpenUri",
                        "name": "Open in Jarvis",
                        "targets": [{
                            "os": "default",
                            "uri": url
                        }]
                    }]),
                );
            }
        }
        return card;
    }

    let mut body: Vec<Value> = vec![
        json!({
            "type": "TextBlock",
            "text": title,
            "weight": "Bolder",
            "size": "Medium",
            "wrap": true,
            "color": adaptive_color_for_severity(severity)
        }),
        json!({
            "type": "TextBlock",
            "text": summary,
            "wrap": true,
            "spacing": "Small"
        }),
    ];

    if !facts.is_empty() {
        let adaptive_facts: Vec<Value> = facts
            .iter()
            .map(|(k, v)| json!({ "title": k, "value": v }))
            .collect();
        body.push(json!({
            "type": "FactSet",
            "spacing": "Medium",
            "facts": adaptive_facts
        }));
    }

    let actions: Vec<Value> = match cleaned_action_url {
        Some(url) => vec![json!({
            "type": "Action.OpenUrl",
            "title": "Open in Jarvis",
            "url": url
        })],
        None => Vec::new(),
    };

    json!({
        "type": "message",
        "attachments": [{
            "contentType": ADAPTIVE_CARD_CONTENT_TYPE,
            "contentUrl": Value::Null,
            "content": {
                "$schema": ADAPTIVE_CARD_SCHEMA,
                "type": "AdaptiveCard",
                "version": ADAPTIVE_CARD_VERSION,
                "body": body,
                "actions": actions
            }
        }]
    })
}

async fn post_payload(webhook_url: &str, payload: &Value, use_legacy_card: bool) -> Result<Value> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("failed to initialize HTTP client for Teams webhook")?;

    let resp = client
        .post(webhook_url)
        .json(payload)
        .send()
        .await
        .context("failed to send Teams webhook request")?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("Teams webhook returned {status}: {body}"));
    }

    Ok(json!({
        "sent": true,
        "status": status.as_u16(),
        "format": if use_legacy_card { "message_card" } else { "adaptive_card" }
    }))
}

/// Reusable helper to post a formatted Adaptive Card v1.4 notification to a
/// Microsoft Teams Workflows or webhook URL.
pub async fn post_teams_notification(
    webhook_url: &str,
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
) -> Result<Value> {
    let trimmed_url = webhook_url.trim();
    if trimmed_url.is_empty() {
        return Err(anyhow!("Teams webhook URL is empty"));
    }
    let payload = build_teams_payload(title, summary, severity, action_url, facts, false);
    post_payload(trimmed_url, &payload, false).await
}

/// Posts an Adaptive Card v1.4 (or opt-in legacy MessageCard) summary to a
/// Microsoft Teams Workflows / Incoming Webhook endpoint.
pub async fn send_teams_card(args: &Value) -> Result<Value> {
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Jarvis Notification");
    let summary = args
        .get("summary")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("missing `summary` parameter"))?;
    let severity = args
        .get("severity")
        .and_then(|v| v.as_str())
        .unwrap_or("info");
    let action_url = args
        .get("action_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());
    let legacy_card_flag = args
        .get("legacy_card")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let webhook_url = args
        .get("webhook_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            std::env::var("TEAMS_WEBHOOK_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| anyhow!("missing `webhook_url` argument and TEAMS_WEBHOOK_URL env var"))?;

    let mut owned_facts: Vec<(String, String)> = Vec::new();
    if let Some(facts_val) = args.get("facts") {
        if let Some(arr) = facts_val.as_array() {
            for item in arr {
                let key = item
                    .get("title")
                    .or_else(|| item.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let val = item.get("value").and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                });
                if let (Some(k), Some(v)) = (key, val) {
                    owned_facts.push((k.to_string(), v));
                }
            }
        } else if let Some(map) = facts_val.as_object() {
            for (k, v) in map {
                let val = match v {
                    Value::String(s) => s.clone(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                owned_facts.push((k.clone(), val));
            }
        }
    }
    let fact_refs: Vec<(&str, String)> = owned_facts
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();

    let use_legacy = should_use_legacy_card(&webhook_url, legacy_card_flag);
    let payload = build_teams_payload(
        title,
        summary,
        severity,
        action_url,
        &fact_refs,
        use_legacy,
    );
    post_payload(&webhook_url, &payload, use_legacy).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_card_v14_structure_default() {
        let payload = build_teams_payload(
            "Approval Required",
            "Agent wants to run a deployment script.",
            "warning",
            None,
            &[],
            false,
        );

        assert_eq!(payload["type"], "message");
        let attachments = payload["attachments"]
            .as_array()
            .expect("attachments should be an array");
        assert_eq!(attachments.len(), 1);
        assert_eq!(
            attachments[0]["contentType"],
            "application/vnd.microsoft.card.adaptive"
        );
        assert!(attachments[0]["contentUrl"].is_null());

        let content = &attachments[0]["content"];
        assert_eq!(
            content["$schema"],
            "http://adaptivecards.io/schemas/adaptive-card.json"
        );
        assert_eq!(content["type"], "AdaptiveCard");
        assert_eq!(content["version"], "1.4");

        let body = content["body"].as_array().expect("body should be an array");
        assert_eq!(body.len(), 2);
        assert_eq!(body[0]["type"], "TextBlock");
        assert_eq!(body[0]["text"], "Approval Required");
        assert_eq!(body[0]["color"], "warning");
        assert_eq!(body[1]["type"], "TextBlock");
        assert_eq!(body[1]["text"], "Agent wants to run a deployment script.");

        let actions = content["actions"]
            .as_array()
            .expect("actions should be an array");
        assert!(actions.is_empty());
    }

    #[test]
    fn adaptive_card_includes_action_open_url_and_facts() {
        let facts = vec![
            ("Agent", "deploy-bot".to_string()),
            ("Run", "run-123".to_string()),
        ];
        let payload = build_teams_payload(
            "Run Failed",
            "Build step exited with status 1",
            "error",
            Some("http://127.0.0.1:5173/?thread=t-1&tab=chat"),
            &facts,
            false,
        );

        let content = &payload["attachments"][0]["content"];
        let body = content["body"].as_array().expect("body array");
        assert_eq!(body[0]["color"], "attention");
        assert_eq!(body.len(), 3);
        assert_eq!(body[2]["type"], "FactSet");
        let fact_items = body[2]["facts"].as_array().expect("facts array");
        assert_eq!(fact_items.len(), 2);
        assert_eq!(fact_items[0]["title"], "Agent");
        assert_eq!(fact_items[0]["value"], "deploy-bot");
        assert_eq!(fact_items[1]["title"], "Run");
        assert_eq!(fact_items[1]["value"], "run-123");

        let actions = content["actions"].as_array().expect("actions array");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["type"], "Action.OpenUrl");
        assert_eq!(actions[0]["title"], "Open in Jarvis");
        assert_eq!(
            actions[0]["url"],
            "http://127.0.0.1:5173/?thread=t-1&tab=chat"
        );
    }

    #[test]
    fn legacy_message_card_fallback_and_url_detection() {
        let workflows_url = "https://prod-01.westus.logic.azure.com:443/workflows/abc/triggers/manual/paths/invoke";
        let powerplatform_url = "https://default123.environment.api.powerplatform.com:443/powerautomate/automations/direct/workflows/xyz";
        let legacy_url = "https://contoso.webhook.office.com/webhookb2/111@222/IncomingWebhook/333/444";

        // Default is always Adaptive Card v1.4
        assert!(!should_use_legacy_card(workflows_url, false));
        assert!(!should_use_legacy_card(workflows_url, true));
        assert!(!should_use_legacy_card(powerplatform_url, true));
        assert!(!should_use_legacy_card(legacy_url, false));
        // Only legacy webhookb2 URL with explicit legacy_card=true falls back
        assert!(should_use_legacy_card(legacy_url, true));

        let facts = vec![("Agent", "ops-agent".to_string())];
        let payload = build_teams_payload(
            "Legacy Alert",
            "Something needs attention",
            "error",
            Some("http://127.0.0.1:5173/?thread=t-9&tab=approvals"),
            &facts,
            true,
        );

        assert_eq!(payload["@type"], "MessageCard");
        assert_eq!(payload["@context"], "http://schema.org/extensions");
        assert_eq!(payload["themeColor"], "D13438");
        assert_eq!(payload["sections"][0]["activityTitle"], "Legacy Alert");
        assert_eq!(payload["sections"][0]["text"], "Something needs attention");
        assert_eq!(payload["sections"][0]["facts"][0]["name"], "Agent");
        assert_eq!(payload["sections"][0]["facts"][0]["value"], "ops-agent");
        assert_eq!(payload["potentialAction"][0]["@type"], "OpenUri");
        assert_eq!(
            payload["potentialAction"][0]["targets"][0]["uri"],
            "http://127.0.0.1:5173/?thread=t-9&tab=approvals"
        );
    }
}
