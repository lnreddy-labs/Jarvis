import type { ApprovalRecord, ClarificationRecord } from "./activity";
import type { MissionDeliverable, MissionRecord, SwarmRecord } from "./missions";

export interface TodayAutomationRunItem {
  run_id: string;
  agent_id: string;
  agent_name: string;
  thread_id: string;
  status: string;
  summary: string;
  started_at: string;
  finished_at?: string | null;
}

export interface TodayUpcomingItem {
  agent_id: string;
  agent_name: string;
  description: string;
  next_run_at?: string | null;
  schedule_label: string;
}

export interface TodayWikiPulseItem {
  path: string;
  title: string;
  category: string;
  summary: string;
  updated_at: string;
}

export interface TodayBriefingDigest {
  available: boolean;
  thread_id?: string | null;
  run_id?: string | null;
  generated_at?: string | null;
  content?: string | null;
}

export type TaskStatus = "todo" | "in_progress" | "waiting" | "done" | "canceled";
export type TaskPriority = "urgent" | "high" | "medium" | "low";

export interface TaskRecord {
  id: string;
  mission_id?: string | null;
  title: string;
  notes: string;
  status: TaskStatus;
  priority: TaskPriority;
  due_at?: string | null;
  remind_at?: string | null;
  reminded_at?: string | null;
  project?: string | null;
  tags: string[];
  notify_teams: boolean;
  source_thread_id?: string | null;
  created_at: string;
  updated_at: string;
  completed_at?: string | null;
}

export interface TaskListSummary {
  open: number;
  overdue: number;
  due_today: number;
  no_due_date: number;
  completed: number;
}

export interface UpdateTaskRequest {
  title?: string;
  notes?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  due_at?: string;
  remind_at?: string;
  snooze_minutes?: number;
  project?: string;
  tags?: string[];
  notify_teams?: boolean;
  mission_id?: string;
}

export interface TodayBriefingResponse {
  generated_at: string;
  pending_approvals: ApprovalRecord[];
  pending_clarifications: ClarificationRecord[];
  recent_runs: TodayAutomationRunItem[];
  upcoming_automations: TodayUpcomingItem[];
  active_swarms: SwarmRecord[];
  active_missions?: MissionRecord[];
  recent_deliverables?: MissionDeliverable[];
  recent_wiki_pages: TodayWikiPulseItem[];
  uncompiled_raw_count: number;
  latest_briefing: TodayBriefingDigest;
  pending_tasks?: TaskRecord[];
  task_summary?: TaskListSummary;
}
