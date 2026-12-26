use crate::state::AgentRuntime;
use chrono::{DateTime, Datelike, Local, Timelike, Utc, Weekday};
use jarvis_core::{BusEvent, CorrelationContext, EventKind, NotificationsConfig};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

/// Returns `true` if task reminders should be deferred according to `NotificationsConfig`
/// quiet hours / `weekdays_only` schedule so they fire once quiet hours end.
pub(crate) fn is_reminder_deferred_by_quiet_hours(
    now_local: DateTime<Local>,
    cfg: &NotificationsConfig,
) -> bool {
    if cfg.weekdays_only && matches!(now_local.weekday(), Weekday::Sat | Weekday::Sun) {
        return true;
    }

    if let (Some(start), Some(end)) = (cfg.quiet_hours_start, cfg.quiet_hours_end) {
        let start = start % 24;
        let end = end % 24;
        let hour = (now_local.hour() as u8) % 24;
        if start == end {
            return false;
        }
        if start < end {
            return hour >= start && hour < end;
        }
        // Overnight wrap (e.g., 22..7)
        return hour >= start || hour < end;
    }

    false
}

/// Checks due task reminders and dispatches them to the durable `EventBus`.
/// Reminders due during notification quiet hours are deferred (left unmarked so they fire
/// once quiet hours end). Tasks are only marked `reminded_at` after `bus.publish` succeeds.
pub(crate) fn process_due_task_reminders(
    runtime: &AgentRuntime,
    now_utc: DateTime<Utc>,
    now_local: DateTime<Local>,
) -> usize {
    let notif_cfg = runtime.notifications_config();
    if is_reminder_deferred_by_quiet_hours(now_local, &notif_cfg) {
        return 0;
    }

    let due_tasks = match runtime.db.list_due_task_reminders(now_utc) {
        Ok(tasks) => tasks,
        Err(err) => {
            warn!(%err, "Failed to query due task reminders");
            return 0;
        }
    };

    let mut dispatched = 0usize;
    for task in due_tasks {
        let mut payload_task = task.clone();
        payload_task.reminded_at = Some(now_utc);
        payload_task.updated_at = now_utc;

        let message = format!("Reminder: {}", task.title);
        // Durable EventBus publish FIRST; only mark reminded on success so failed publishes retry.
        if let Err(err) = runtime.bus.publish(BusEvent::new(
            format!("task.{}.reminder", task.id),
            EventKind::TaskReminderDue,
            None,
            task.source_thread_id.clone(),
            None,
            CorrelationContext::root(),
            json!({
                "task": payload_task,
                "message": message,
            }),
        )) {
            warn!(
                task_id = %task.id,
                %err,
                "Failed to publish task reminder to EventBus; will retry on next tick"
            );
            continue;
        }

        if let Err(err) = runtime.db.mark_task_reminded(&task.id, now_utc) {
            warn!(
                task_id = %task.id,
                %err,
                "Published task reminder but failed to mark task reminded"
            );
            continue;
        }
        dispatched += 1;
    }

    dispatched
}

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
                    process_due_task_reminders(&runtime, Utc::now(), Local::now());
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
