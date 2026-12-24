import React, { useCallback, useEffect, useMemo, useState } from "react";
import { AutomationsView } from "../../components/AutomationsView";
import { jarvisClient } from "../../lib/client";
import { emitToast } from "../../lib/toast";
import { chatActions } from "../../state/chatStore";
import { useConnectionStore } from "../../state/connectionStore";
import { homeActions, useHomeStore } from "../../state/homeStore";
import { missionsActions, useMissionsStore } from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type { ScheduleSubTab, TaskPriority, TaskRecord } from "../../types/jarvis";
import "./CalmSchedule.css";

type TaskFilter = "open" | "done" | "all";

function formatDueLabel(raw?: string | null): { text: string; overdue: boolean } | null {
  if (!raw) return null;
  const ts = Date.parse(raw);
  if (!Number.isFinite(ts)) return { text: raw, overdue: false };
  const date = new Date(ts);
  const now = new Date();
  const overdue = ts < now.getTime();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  const timeStr = date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  if (sameDay) {
    return { text: `Today, ${timeStr}`, overdue };
  }
  const dateStr = date.toLocaleDateString([], { month: "short", day: "numeric" });
  return { text: `${dateStr} · ${timeStr}`, overdue };
}

function toIsoWithLocalOffset(localDateTimeValue: string): string | undefined {
  const trimmed = localDateTimeValue.trim();
  if (!trimmed) return undefined;
  const d = new Date(trimmed);
  if (Number.isNaN(d.getTime())) return undefined;
  return d.toISOString();
}

export const ScheduleSurface: React.FC = () => {
  const subTab = useNavigationStore((s) => s.scheduleSubTab);
  const { automations } = useMissionsStore();
  const { integrations } = useWorkforceStore();
  const { harnessStatus, providersStatus } = useConnectionStore();
  const todayRevision = useHomeStore((s) => s.todayRevision);

  // Tasks & Reminders state
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [loadingTasks, setLoadingTasks] = useState(false);
  const [taskFilter, setTaskFilter] = useState<TaskFilter>("open");
  const [newTitle, setNewTitle] = useState("");
  const [newDue, setNewDue] = useState("");
  const [newPriority, setNewPriority] = useState<TaskPriority>("medium");
  const [creatingTask, setCreatingTask] = useState(false);
  const [busyTaskId, setBusyTaskId] = useState<string | null>(null);

  const loadTasks = useCallback(async () => {
    setLoadingTasks(true);
    try {
      const res = await jarvisClient.listTasks({ status: "all", limit: 100 });
      setTasks(res.tasks ?? []);
    } catch {
      // keep previous tasks on transient error
    } finally {
      setLoadingTasks(false);
    }
  }, []);

  useEffect(() => {
    void loadTasks();
  }, [loadTasks, todayRevision]);

  const activeAutomationsCount = useMemo(
    () => automations.filter((a) => a.enabled).length,
    [automations]
  );

  const openTasksCount = useMemo(
    () => tasks.filter((t) => t.status !== "done" && t.status !== "canceled").length,
    [tasks]
  );

  const visibleTasks = useMemo(() => {
    return tasks.filter((t) => {
      const isClosed = t.status === "done" || t.status === "canceled";
      if (taskFilter === "open") return !isClosed;
      if (taskFilter === "done") return isClosed;
      return true;
    });
  }, [tasks, taskFilter]);

  const handleSetSubTab = (next: ScheduleSubTab) => {
    navigationActions.setScheduleSubTab(next);
  };

  const handleCreateTask = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = newTitle.trim();
    if (!title || creatingTask) return;
    setCreatingTask(true);
    try {
      const iso = toIsoWithLocalOffset(newDue);
      await jarvisClient.createTask({
        title,
        priority: newPriority,
        due_at: iso,
        remind_at: iso,
      });
      setNewTitle("");
      setNewDue("");
      setNewPriority("medium");
      homeActions.bumpTodayRevision();
      await loadTasks();
      emitToast({
        kind: "ok",
        title: iso ? "Reminder scheduled" : "Task added",
        detail: title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not create task",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setCreatingTask(false);
    }
  };

  const handleToggleDone = async (task: TaskRecord) => {
    if (busyTaskId) return;
    const isDone = task.status === "done";
    setBusyTaskId(task.id);
    try {
      await jarvisClient.updateTask(task.id, {
        status: isDone ? "todo" : "done",
      });
      homeActions.bumpTodayRevision();
      await loadTasks();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to update task",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyTaskId(null);
    }
  };

  const handleSnooze = async (task: TaskRecord, hours: number) => {
    if (busyTaskId) return;
    setBusyTaskId(task.id);
    try {
      const nextDate = new Date(Date.now() + hours * 3_600_000).toISOString();
      await jarvisClient.updateTask(task.id, {
        due_at: nextDate,
        remind_at: nextDate,
        status: "todo",
      });
      homeActions.bumpTodayRevision();
      await loadTasks();
      emitToast({
        kind: "ok",
        title: hours >= 24 ? "Snoozed until tomorrow" : `Snoozed +${hours}h`,
        detail: task.title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to snooze task",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyTaskId(null);
    }
  };

  const handleDeleteTask = async (task: TaskRecord) => {
    if (busyTaskId) return;
    setBusyTaskId(task.id);
    try {
      await jarvisClient.deleteTask(task.id);
      homeActions.bumpTodayRevision();
      await loadTasks();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to delete task",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyTaskId(null);
    }
  };

  return (
    <div className="sf-surface sch-surface">
      <div className="sf-subbar">
        <div className="sch-top-tabs" role="tablist" aria-label="Schedule views">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "automations"}
            className={`sch-top-tab ${subTab === "automations" ? "active" : ""}`}
            onClick={() => handleSetSubTab("automations")}
          >
            <span>Automated Schedules</span>
            {automations.length > 0 && (
              <span
                className={`sch-tab-count ${activeAutomationsCount > 0 ? "is-live" : ""}`}
                title={`${activeAutomationsCount} active of ${automations.length}`}
              >
                {automations.length}
              </span>
            )}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={subTab === "tasks"}
            className={`sch-top-tab ${subTab === "tasks" ? "active" : ""}`}
            onClick={() => handleSetSubTab("tasks")}
          >
            <span>Tasks & Reminders</span>
            {openTasksCount > 0 && (
              <span className="sch-tab-count">{openTasksCount}</span>
            )}
          </button>
        </div>
      </div>

      <div className="sf-body">
        {subTab === "automations" && (
          <AutomationsView
            automations={automations}
            integrations={integrations}
            harnessStatus={harnessStatus}
            providersStatus={providersStatus}
            onRefresh={async () => {
              await Promise.all([
                missionsActions.refreshAutomations(),
                missionsActions.refreshMissions(),
              ]);
            }}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onOpenInStudio={(agentId) =>
              navigationActions.openSurface("workforce", {
                subTab: "specialists",
                agentId,
              })
            }
          />
        )}

        {subTab === "tasks" && (
          <div className="sch-tasks-wrap">
            <form className="sch-task-composer" onSubmit={(e) => void handleCreateTask(e)}>
              <input
                type="text"
                className="sch-task-input"
                placeholder="Add a personal task or one-time reminder…"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                aria-label="New task or reminder title"
              />
              <input
                type="datetime-local"
                className="sch-task-datetime"
                value={newDue}
                onChange={(e) => setNewDue(e.target.value)}
                title="Optional reminder date & time"
                aria-label="Reminder date and time"
              />
              <select
                className="sch-task-priority"
                value={newPriority}
                onChange={(e) => setNewPriority(e.target.value as TaskPriority)}
                aria-label="Priority"
              >
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
                <option value="urgent">Urgent</option>
              </select>
              <button
                type="submit"
                className="btn-primary btn-xs sch-task-add-btn"
                disabled={!newTitle.trim() || creatingTask}
              >
                {creatingTask ? "Adding…" : "+ Add"}
              </button>
            </form>

            <div className="sch-tasks-bar">
              <div className="sch-filter-segmented" role="tablist" aria-label="Task filter">
                {(["open", "done", "all"] as TaskFilter[]).map((mode) => (
                  <button
                    key={mode}
                    type="button"
                    role="tab"
                    aria-selected={taskFilter === mode}
                    className={`sch-filter-seg ${taskFilter === mode ? "active" : ""}`}
                    onClick={() => setTaskFilter(mode)}
                  >
                    {mode === "open"
                      ? `Open (${openTasksCount})`
                      : mode === "done"
                        ? "Done"
                        : `All (${tasks.length})`}
                  </button>
                ))}
              </div>
              <span className="sch-tasks-hint">
                Or tell Jarvis in Chat / Telegram: “Remind me tomorrow at 10 AM…”
              </span>
            </div>

            {loadingTasks && tasks.length === 0 ? (
              <div className="sch-empty-line">Loading tasks…</div>
            ) : visibleTasks.length === 0 ? (
              <div className="sch-empty-line">
                {taskFilter === "open"
                  ? "All clear — no open tasks or pending reminders."
                  : "No tasks in this view."}
              </div>
            ) : (
              <div className="sch-task-list">
                {visibleTasks.map((task) => {
                  const isDone = task.status === "done" || task.status === "canceled";
                  const due = formatDueLabel(task.remind_at ?? task.due_at);
                  const isBusy = busyTaskId === task.id;
                  return (
                    <div
                      key={task.id}
                      className={`sch-task-row ${isDone ? "is-done" : ""}`}
                    >
                      <button
                        type="button"
                        className={`sch-task-check ${isDone ? "checked" : ""}`}
                        aria-label={isDone ? `Reopen ${task.title}` : `Complete ${task.title}`}
                        disabled={isBusy}
                        onClick={() => void handleToggleDone(task)}
                      >
                        {isDone && (
                          <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round">
                            <polyline points="20 6 9 17 4 12" />
                          </svg>
                        )}
                      </button>

                      <div className="sch-task-main">
                        <span className="sch-task-title">{task.title}</span>
                        <div className="sch-task-meta">
                          {task.priority && task.priority !== "medium" && (
                            <span className={`sch-priority-tag is-${task.priority}`}>
                              {task.priority}
                            </span>
                          )}
                          {due && (
                            <span className={`sch-due-tag ${due.overdue && !isDone ? "is-overdue" : ""}`}>
                              {due.text}
                            </span>
                          )}
                          {task.project && (
                            <span className="sch-project-tag">{task.project}</span>
                          )}
                        </div>
                      </div>

                      <div className="sch-task-actions">
                        {!isDone && (
                          <>
                            <button
                              type="button"
                              className="sch-row-btn"
                              title="Snooze 1 hour"
                              disabled={isBusy}
                              onClick={() => void handleSnooze(task, 1)}
                            >
                              +1h
                            </button>
                            <button
                              type="button"
                              className="sch-row-btn"
                              title="Snooze 24 hours"
                              disabled={isBusy}
                              onClick={() => void handleSnooze(task, 24)}
                            >
                              Tomorrow
                            </button>
                          </>
                        )}
                        <button
                          type="button"
                          className="sch-row-btn is-danger"
                          title="Delete task"
                          aria-label={`Delete ${task.title}`}
                          disabled={isBusy}
                          onClick={() => void handleDeleteTask(task)}
                        >
                          ×
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};
