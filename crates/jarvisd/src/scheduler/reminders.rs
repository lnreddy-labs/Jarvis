use crate::runtime::AgentRuntime;
use chrono::{Local, Utc};
use jarvis_core::{BusEvent, CorrelationContext, EventKind};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

pub(crate) fn spawn_task_reminder_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!("Native task reminder ticker active (30s interval)");
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    let now = Utc::now();
                    let due_tasks = match runtime.db.list_due_task_reminders(now) {
                        Ok(tasks) => tasks,
                        Err(err) => {
                            warn!(%err, "Failed to query due task reminders");
                            continue;
                        }
                    };
                    for mut task in due_tasks {
                        if let Err(err) = runtime.db.mark_task_reminded(&task.id, now) {
                            warn!(task_id = %task.id, %err, "Failed to mark task reminded; skipping dispatch");
                            continue;
                        }
                        task.reminded_at = Some(now);
                        task.updated_at = now;

                        let message = format!("Reminder: {}", task.title);
                        let _ = runtime.bus.publish(BusEvent::new(
                            format!("task.{}.reminder", task.id),
                            EventKind::TaskReminderDue,
                            None,
                            task.source_thread_id.clone(),
                            None,
                            CorrelationContext::root(),
                            json!({
                                "task": task,
                                "message": message,
                            }),
                        ));

                        let notif_cfg = runtime.notifications_config();
                        if task.notify_teams && notif_cfg.enabled {
                            let webhook_env = if notif_cfg.teams_webhook_url_env.trim().is_empty() {
                                "TEAMS_WEBHOOK_URL"
                            } else {
                                notif_cfg.teams_webhook_url_env.trim()
                            };
                            if let Some(webhook_url) =
                                runtime.secrets.get_non_placeholder(webhook_env)
                            {
                                let title = format!("Task Reminder: {}", task.title);
                                let summary = if task.notes.trim().is_empty() {
                                    format!("Your task \"{}\" is due.", task.title)
                                } else {
                                    task.notes.clone()
                                };
                                let severity = match task.priority.as_str() {
                                    "urgent" | "high" => "warning",
                                    _ => "info",
                                };
                                let action_url = if !notif_cfg.ui_base_url.trim().is_empty() {
                                    Some(crate::notifications::build_action_url(
                                        &notif_cfg.ui_base_url,
                                        task.source_thread_id.as_deref(),
                                        Some("today"),
                                    ))
                                } else {
                                    None
                                };
                                let mut facts: Vec<(&'static str, String)> =
                                    vec![("Priority", task.priority.to_uppercase())];
                                if let Some(due) = task.due_at {
                                    facts.push((
                                        "Due",
                                        due.with_timezone(&Local)
                                            .format("%Y-%m-%d %H:%M %Z")
                                            .to_string(),
                                    ));
                                }
                                if let Some(project) = task.project.as_deref() {
                                    facts.push(("Project", project.to_string()));
                                }
                                let task_id = task.id.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = crate::teams_webhook::post_teams_notification(
                                        &webhook_url,
                                        &title,
                                        &summary,
                                        severity,
                                        action_url.as_deref(),
                                        &facts,
                                    )
                                    .await
                                    {
                                        warn!(
                                            task_id = %task_id,
                                            %err,
                                            "Best-effort Microsoft Teams task reminder failed"
                                        );
                                    }
                                });
                            }
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}
