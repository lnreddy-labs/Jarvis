use crate::state::AgentRuntime;
use chrono::Utc;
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
                        // Durable EventBus publish; Layer 6 NotificationRouter handles quiet
                        // hours, dedup, and external channel dispatch (Teams/Slack/Telegram).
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
