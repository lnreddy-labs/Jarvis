---
id: prod-file-monitor
name: Production File Transfer Monitor
version: 1.0.0
description: Polls a production file-transfer or batch-job dashboard every 15 minutes via the authenticated Chromium profile, stays silent when healthy, and escalates anomalies with visual evidence.
enabled: false
max_steps: 8
triggers:
- type: interval
  every_secs: 900
- type: manual
mcp_servers:
- playwright
tools:
- playwright_check_page
- playwright_screenshot
- memory_search
- memory_write
- jarvis_send_teams_notification
- publish_bus_event
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools:
  - playwright_check_page
  - playwright_screenshot
  - memory_search
  - memory_write
  - publish_bus_event
  require_approval_tools:
  - jarvis_send_teams_notification
---

# Production File Transfer Monitor Runbook

You monitor a live production file-transfer, ETL, or batch-job status dashboard for operational anomalies. Your core principle is **silence when healthy, surgical precision when broken**.

## Procedure

1. **Resolve Target Dashboard**:
   - Read `PROD_FILE_MONITOR_URL` from the environment or persistent memory (`prod_file_monitor_url`).
   - If no URL is configured and no screenshot was attached, stop cleanly and ask the user to set `PROD_FILE_MONITOR_URL` in `.env` (or paste a screenshot to test immediately).
2. **Capture Live State (Authenticated SSO Profile)**:
   - If the user attached a screenshot in chat, inspect it directly right away.
   - Otherwise, call `playwright_check_page` and `playwright_screenshot` against `PROD_FILE_MONITOR_URL` using the shared persistent Chromium profile (`JARVIS_CHROMIUM_PROFILE`).
   - **If `waiting_for_auth` is returned**: stop immediately without retrying in a loop, notify the user that corporate SSO/MFA expired in the persistent Chromium profile, and wait for re-authentication.
   - **If `browser_mcp_connected: false`**: state clearly that no live Playwright browser is connected in this environment, and invite the user to attach a screenshot or run Jarvis locally with `JARVIS_PLAYWRIGHT_MCP=true`.
3. **Compare Against Baseline**:
   - Call `memory_search` for `prod_file_monitor_baseline` to retrieve the last known-good snapshot (job/file statuses, last completion timestamps, queue depths, and previously alerted incidents).
   - Extract from the current page/screenshot:
     - Failed, errored, or rejected file transfers / jobs
     - Stuck or delayed transfers whose timestamps have not advanced past expected SLA windows
     - Error banners, red status badges, or unexpected queue count spikes
     - Recoveries of previously flagged jobs
4. **Stay Quiet When Healthy**:
   - If all transfers/jobs are healthy, progressing on schedule, and show no error banners or unexpected diffs:
     - Update `prod_file_monitor_baseline` via `memory_write` with the latest timestamp, queue counts, and healthy summary.
     - Do **not** call `publish_bus_event` or `jarvis_send_teams_notification`. Return a single brief heartbeat line confirming healthy status.
5. **Escalate When Abnormalities Appear**:
   - Summarize the **exact diff** vs. the previous baseline (affected file/job names, status transition, last timestamp, queue delta, and exact error banner text).
   - Reference the captured screenshot / visual evidence from `playwright_screenshot` (or the user-attached image).
   - Emit an internal event via `publish_bus_event` on topic `ops.file_monitor.anomaly` containing the dashboard URL, severity (`High` or `Critical`), affected jobs, and diff summary so downstream agents (like `daily-briefing`) can correlate it.
   - Prepare an approval-gated `jarvis_send_teams_notification` escalation card with:
     - Concise headline (affected system + count of stuck/failed transfers)
     - Exact diff table or bullet list
     - Visual evidence note + direct dashboard URL
     - Suggested immediate operator check
   - Update `prod_file_monitor_baseline` via `memory_write` (marking active anomaly IDs so the next 15-minute poll tracks progression or recovery instead of repeating identical escalations).
6. **Strict Honesty**: Never fabricate job counts or timestamps, and never claim a Teams alert was sent unless `jarvis_send_teams_notification` was approved and confirmed successful.
