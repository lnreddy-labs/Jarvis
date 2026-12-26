use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

const ADAPTIVE_CARD_SCHEMA: &str = "http://adaptivecards.io/schemas/adaptive-card.json";
const ADAPTIVE_CARD_CONTENT_TYPE: &str = "application/vnd.microsoft.card.adaptive";
const ADAPTIVE_CARD_VERSION: &str = "1.4";

/// Returns `true` only when the caller explicitly opts into legacy Office 365
/// Incoming Webhook MessageCards AND the webhook URL is a legacy
/// `webhook.office.com/webhookb2` endpoint (not Power Platform / Workflows).
#[cfg(test)]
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
#[cfg(test)]
pub fn build_teams_payload(
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    use_legacy_card: bool,
) -> Value {
    build_teams_payload_with_relay_actions(
        title,
        summary,
        severity,
        action_url,
        facts,
        None,
        use_legacy_card,
    )
}

/// Builds a Microsoft Teams webhook payload with optional interactive remote approval
/// `Action.OpenUrl` buttons (e.g. Approve / Reject signed relay URLs) prepended before
/// the `Open in Jarvis` button.
pub fn build_teams_payload_with_relay_actions(
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    relay_actions: Option<&[(&str, String)]>,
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

        let mut legacy_actions: Vec<Value> = Vec::new();
        if let Some(relays) = relay_actions {
            for (label, url) in relays {
                let trimmed = url.trim();
                if trimmed.is_empty() {
                    continue;
                }
                legacy_actions.push(json!({
                    "@type": "OpenUri",
                    "name": label,
                    "targets": [{
                        "os": "default",
                        "uri": trimmed
                    }]
                }));
            }
        }
        if let Some(url) = cleaned_action_url {
            legacy_actions.push(json!({
                "@type": "OpenUri",
                "name": "Open in Jarvis",
                "targets": [{
                    "os": "default",
                    "uri": url
                }]
            }));
        }
        if !legacy_actions.is_empty() {
            if let Some(obj) = card.as_object_mut() {
                obj.insert("potentialAction".to_string(), Value::Array(legacy_actions));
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

    let mut actions: Vec<Value> = Vec::new();
    if let Some(relays) = relay_actions {
        for (label, url) in relays {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = label.to_ascii_lowercase();
            let style = if lower.contains("approve") {
                Some("positive")
            } else if lower.contains("reject") || lower.contains("deny") {
                Some("destructive")
            } else {
                None
            };
            let mut action = json!({
                "type": "Action.OpenUrl",
                "title": label,
                "url": trimmed
            });
            if let Some(s) = style {
                if let Some(obj) = action.as_object_mut() {
                    obj.insert("style".to_string(), json!(s));
                }
            }
            actions.push(action);
        }
    }
    if let Some(url) = cleaned_action_url {
        actions.push(json!({
            "type": "Action.OpenUrl",
            "title": "Open in Jarvis",
            "url": url
        }));
    }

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
        .map_err(|err| {
            let sanitized = err.without_url();
            let mut chain = vec![sanitized.to_string()];
            let mut source = std::error::Error::source(&sanitized);
            while let Some(s) = source {
                chain.push(s.to_string());
                source = s.source();
            }
            let safe_chain = crate::redact::redact_str(&chain.join(": "));
            anyhow!("failed to send Teams webhook request: {safe_chain}")
        })?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let safe_body = crate::redact::redact_str(&body);
        return Err(anyhow!("Teams webhook returned {status}: {safe_body}"));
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
    post_teams_notification_with_relay_actions(
        webhook_url,
        title,
        summary,
        severity,
        action_url,
        facts,
        None,
    )
    .await
}

/// Posts an Adaptive Card v1.4 notification with optional interactive Approve / Reject
/// `Action.OpenUrl` relay buttons.
pub async fn post_teams_notification_with_relay_actions(
    webhook_url: &str,
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    relay_actions: Option<&[(&str, String)]>,
) -> Result<Value> {
    let trimmed_url = webhook_url.trim();
    if trimmed_url.is_empty() {
        return Err(anyhow!("Teams webhook URL is empty"));
    }
    let payload = build_teams_payload_with_relay_actions(
        title,
        summary,
        severity,
        action_url,
        facts,
        relay_actions,
        false,
    );
    post_payload(trimmed_url, &payload, false).await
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

    #[test]
    fn adaptive_card_includes_interactive_relay_approve_reject_buttons() {
        let relay_actions = vec![
            (
                "Approve",
                "https://jarvis.example.ts.net/api/relay/approvals/tok-approve".to_string(),
            ),
            (
                "Reject",
                "https://jarvis.example.ts.net/api/relay/approvals/tok-reject".to_string(),
            ),
        ];
        let payload = build_teams_payload_with_relay_actions(
            "Approval required · deploy-bot",
            "Tool `shell` requires approval",
            "warning",
            Some("http://127.0.0.1:5173/?thread=t-1&tab=approvals"),
            &[("Agent", "deploy-bot".to_string())],
            Some(&relay_actions),
            false,
        );

        let actions = payload["attachments"][0]["content"]["actions"]
            .as_array()
            .expect("actions array");
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0]["type"], "Action.OpenUrl");
        assert_eq!(actions[0]["title"], "Approve");
        assert_eq!(actions[0]["style"], "positive");
        assert_eq!(
            actions[0]["url"],
            "https://jarvis.example.ts.net/api/relay/approvals/tok-approve"
        );
        assert_eq!(actions[1]["type"], "Action.OpenUrl");
        assert_eq!(actions[1]["title"], "Reject");
        assert_eq!(actions[1]["style"], "destructive");
        assert_eq!(actions[2]["title"], "Open in Jarvis");
    }
}
