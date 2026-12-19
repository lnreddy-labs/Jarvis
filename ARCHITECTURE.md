# Jarvis Architecture

## Design Principles

1. **Thin Multi-Session Control Plane (`jarvisd`) over a Pluggable `AgentHarness`**:
   - Instead of maintaining a bespoke manual tool-calling loop, `jarvisd` acts as a durable multi-session control plane that maps each conversation thread to a persistent harness session (`threads.harness_session_id`), working directory (`working_directory`), permission mode (`ask` | `autopilot`), per-thread MCP server selection (`enabled_mcp_servers`), and model override.
   - `AgentHarness` (`crates/jarvisd/src/harness/mod.rs`) defines the pluggable runtime contract (`send_turn`, `respond_permission`, `respond_user_input`, `cancel_session`, `delete_session`, `list_builtin_tools`).
   - `CopilotSdkHarness` (`crates/jarvisd/src/harness/copilot.rs`) is the first implementation, communicating with `sidecars/copilot-bridge` (`@github/copilot-sdk`) over persistent newline-delimited JSON-RPC 2.0 on stdio. This gives every session native built-in tools (`powershell`, `view`, `create`, `edit`, `glob`, `grep`, `web_fetch`, `task`, `skill`), infinite resumable sessions, BYOK model routing (e.g. Gemini OpenAI-compat), and native MCP server pass-through (e.g. Playwright).
   - Non-harness direct LLM providers (`gemini`, `openai_compat`, `[providers.custom.*]`) remain supported via `ProviderRegistry` for live switching.
2. **Daemon-First, UI-Thin**: `jarvisd` is the single source of truth. `jarvis-ui` (Tauri v2 + React) is a thin client over `http://127.0.0.1:4789` (REST + WebSocket). Turns execute asynchronously in background tasks so the UI stays responsive for live streaming deltas, approvals, clarifications, and cancellation.
3. **Single-Binary Durability (SQLite WAL + In-Process Bus)**: `jarvisd` pairs a `tokio::sync::broadcast` event bus with a durable SQLite WAL `events` table for auditability, plus `publish_ephemeral(...)` for high-frequency streaming events (`message_delta`, `reasoning_delta`) without hammering SQLite. All state (threads, messages, runs, approvals, clarifications, traces, memory) lives in one portable `.db` file.
4. **Interactive Human-in-the-Loop Gates**:
   - **Real Permission Approvals**: In `ask` mode, Copilot SDK `onPermissionRequest` pauses the live turn, persists an `ApprovalRecord` in SQLite, notifies `/ws` (`approval_requested`), and resumes seamlessly when `POST /api/approvals/:id/decide` relays `permission.respond`.
   - **Real Clarifications**: Copilot SDK `onUserInputRequest` pauses the turn, persists a `ClarificationRecord` (`WaitingInput`), notifies `/ws` (`clarification_requested`), and resumes via `POST /api/clarifications/:id/answer` -> `user_input.respond` (with optional persistent memory save).

## Workspace Layout

- `crates/jarvis-core`: Shared domain models, `AGENT.md` parser, `jarvis.toml` config, event types (`EventKind`, `BusEvent`), API DTOs (`ThreadRecord`, `ClarificationRecord`, `HarnessStatusResponse`, `UpdateThreadRequest`), and trust policy evaluator.
- `crates/jarvisd`: Headless daemon binary (CLI mode + Windows Service SCM integration), SQLite storage + additive migrations, `AgentHarness` + `CopilotSdkHarness`, event bus (durable + ephemeral streaming), cron/interval/event scheduler, fallback direct model providers, and Axum REST/WebSocket API.
- `sidecars/copilot-bridge`: Persistent Node/TypeScript JSON-RPC 2.0 stdio worker wrapping `@github/copilot-sdk` with resumable sessions, BYOK providers, native MCP pass-through, streaming events, and interactive permission/user-input RPC callbacks.
- `apps/jarvis-ui`: Tauri v2 + React + TypeScript thread-first multi-session desktop/web control plane with per-session workspace controls, live streaming output, inline approval/clarification cards, Agent Studio, Memory, Integrations, and Traces.
- `agents/`: Declarative per-agent directories containing `AGENT.md` runbooks.
- `docker/`: Pre-built isolated execution environments (`python-sandbox`) and Playwright MCP persistent profile notes.
- `scripts/`: Windows PowerShell scripts for development and Windows Service installation.

## API Surface (`jarvisd` on `127.0.0.1:4789`)

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/api/health` | Daemon health, active provider, and uptime |
| `GET` | `/api/harness/status` | Active harness name, capabilities, built-in tools, and default working directory |
| `GET` | `/api/providers` | List configured providers & models (`?refresh=true` for live discovery) |
| `POST` | `/api/providers/select` | Switch active provider/model live without restarting |
| `GET` | `/api/agents` | List loaded `AGENT.md` definitions & status |
| `POST` | `/api/agents/:id/trigger` | Manually trigger an agent run (returns `RunRecord` immediately) |
| `GET` | `/api/threads` | List session threads (with working dir, permission mode, MCPs, harness session ID) |
| `POST` | `/api/threads` | Create a new session thread with optional workspace config |
| `PATCH` | `/api/threads/:id` | Update thread title, working directory, permission mode, enabled MCPs, or model |
| `DELETE` | `/api/threads/:id` | Cancel active runs, delete thread, and clean up harness session |
| `GET` | `/api/threads/:id/messages` | Fetch threaded transcript (user, assistant, and tool steps) |
| `POST` | `/api/threads/:id/messages` | Append user message (with optional `dry_run` / `attachments`) and spawn async run |
| `POST` | `/api/threads/:id/cancel` | Abort active runs and cancel the live harness session |
| `GET` | `/api/approvals` | List pending (`?pending_only=true`) or historical permission approvals |
| `POST` | `/api/approvals/:id/decide` | Approve or reject a paused permission gate (resumes live harness session) |
| `GET` | `/api/clarifications` | List pending (`?pending_only=true`) or historical clarifications |
| `POST` | `/api/clarifications/:id/answer` | Answer or dismiss a paused clarification (optionally saving to memory) |
| `GET` | `/api/mcp` | List configured MCP servers (e.g. Playwright) |
| `PATCH` | `/api/mcp/:id` | Toggle an MCP server globally |
| `GET` | `/api/events` | Fetch recent durable event log entries |
| `GET` | `/api/runs` | Fetch recent execution runs & statuses |
| `POST` | `/api/runs/:id/cancel` | Cancel a specific run and its harness session |
| `WS` | `/ws` | Real-time stream of deltas (`message_delta`, `reasoning_delta`), tool activity, approvals, clarifications, and run lifecycle events |
