# Jarvis Architecture

Jarvis is a local-first personal AI Chief of Staff and multi-session control plane. This document describes the current **Phases 1–5 + Phase 3B** architecture across `jarvisd`, `jarvis-core`, `sidecars/copilot-bridge`, and `apps/jarvis-ui`.

---

## Core Design Principles

1. **Daemon-First, UI-Thin Control Plane (`jarvisd` on `127.0.0.1:4789`)**:
   - `jarvisd` is the single source of truth for all state, policy enforcement, scheduling, missions, voice bridging, and remote relays.
   - `apps/jarvis-ui` (Tauri v2 + React + TypeScript) is a thin 6-surface client communicating over REST + `/ws` (plus `/ws/browser/:id` for embedded CDP browser streaming).
2. **Pluggable `AgentHarness` over Persistent Sessions**:
   - `AgentHarness` (`crates/jarvisd/src/harness/mod.rs`) defines the execution runtime contract (`send_turn`, `respond_permission`, `respond_user_input`, `cancel_session`, `delete_session`, `list_builtin_tools`).
   - `CopilotSdkHarness` (`crates/jarvisd/src/harness/copilot.rs`) speaks newline-delimited JSON-RPC 2.0 over stdio to `sidecars/copilot-bridge` (`@microsoft/copilot-sdk`), enabling persistent resumable sessions (`threads.harness_session_id`), native tools (`powershell`, `view`, `create`, `edit`, `glob`, `grep`, `web_fetch`, `task`, `skill`), native MCP pass-through, BYOK or native GitHub Copilot auth, and live `permissions.onRequest` / `interaction.onUserInputRequest` callbacks.
   - Direct non-harness LLM providers (`gemini`, `openai_compat`, `[providers.custom.*]`) remain supported via `ProviderRegistry` and `execution/direct_loop.rs`.
3. **Single-Binary Durability (SQLite WAL + Versioned `schema_migrations` + Dual Event Bus)**:
   - All durable records (threads, messages, missions, steps, deliverables, swarms, runs, approvals, clarifications, standing rules, idempotency records, traces, memory, usage, encrypted secrets) live in a single SQLite WAL database (`./data/jarvis.db`) managed by a unified versioned `schema_migrations` runner (`crates/jarvisd/src/db/migrations.rs`).
   - `EventBus` (implementing `EventPublisher`) isolates durable domain events (`publish(...)` + SQLite `events` outbox on `durable_tx`) from high-frequency transient streaming deltas (`publish_ephemeral(...)` on `ephemeral_tx`) so token streaming never stalls disk I/O or evicts durable approval, mission, continuity, or notification events.
4. **Encrypted Secrets Vault, Scoped Redaction & Subprocess Isolation**:
   - Secrets are encrypted at rest with AES-256-GCM using a 32-byte master key in Windows Credential Manager (fallback: DPAPI `./data/.jarvis_master.dpapi`).
   - Sensitive `.env` entries are isolated inside `SecretStore` (never exported into `std::env`), `redact.rs` provides both a scoped `SecretRedactor` and thread-isolated test redaction, and `scrub_subprocess_env = true` strips ambient secrets from child sidecars and MCP servers while supporting `${secret:NAME}` template interpolation in `data/mcp.json`.

---

## 7-Layer Strictly Acyclic `jarvisd` Module Tree

Dependencies flow strictly downward from Layer 6 to Layer 0 with zero circular imports between layers. Upward inversion uses Layer 3 ports (`ToolExecutor`, `SchedulerPort`) wired in `main.rs`, while Layer 1 (`WorkforceStatsPort`) and Layer 2 (`ContinuityEventPublisher`, `ContinuityWikiPort`, `ContinuityLlmPort`) invert concrete Layer 0 dependencies via narrow traits implemented in Layer 3 (`state.rs`). These invariants are enforced automatically in CI by `scripts/check_architecture.py` (`.github/workflows/ci.yml` `architecture` job).

```text
Composition Root
         └── main.rs    (startup wiring, non-loopback auth guard, port injection & registration)
                    │
Layer 6  API, Voice, Notifications, Relay Transport & OS Integration
         ├── api/ (health, settings, workforce, threads, attachments, missions, memory,
         │         continuity, activity, relay, inbox, workspace, browser, ws)
         ├── relay_transport.rs (shared Teams/Slack/Telegram outbound HTTP transport; zero notifications → api edge)
         ├── voice.rs          (STT, Neural TTS, Mission Briefing, Realtime Mission-Bridge)
         ├── notifications.rs  (Teams/Slack/Telegram routing, quiet hours, dedup via relay_transport)
         └── windows_service.rs (Windows SCM `JarvisDaemon` lifecycle via injected runner closure)
                    │
Layer 5  Control-Plane Tools & Background Scheduler
         ├── app_tools/ (missions, workforce, threads, tasks, swarm, memory_kb, continuity, integrations)
         └── scheduler/ (SchedulerManager implementing SchedulerPort; cron_interval, events with
                         SQLite outbox lag catch-up, reminders, continuity, librarian, watch_folder)
                    │
Layer 4  Execution Loops & Mission Engine
         ├── execution/ (harness_loop, direct_loop, approvals, ports)
         └── missions/  (lifecycle, budget, idempotency, recovery, swarm)
                    │
Layer 3  Shared Runtime State, Port Adapters & Coordination
         └── state.rs   (AgentRuntime, ToolExecutor port, SchedulerPort, MissionCoordinationState,
                         CancelReason, concurrency permits, wakeups, live RwLocks, and L3 trait
                         adapters: WorkforceStatsPort, ContinuityEventPublisher, ContinuityWikiPort,
                         ContinuityLlmPort)
                    │
Layer 2  Unified Autonomy, Policy & Continuity Engines
         ├── policy/    (PolicyEngine trait, DefaultPolicyEngine, control_plane, standing_rules,
         │               HMAC relay signing/nonce verification — zero HTTP/reqwest calls)
         └── continuity/ (ContinuityPort, ContinuityEventPublisher, ContinuityWikiPort,
                          ContinuityLlmPort, DefaultContinuityEngine, collector, consolidator,
                          extractor, injector, resolver, summarizer, temporal — zero concrete
                          bus/wiki/providers imports)
                    │
Layer 1  Unified Workforce & Capability Resolution
         └── workforce/ (archetypes, builder, registry + WorkforceStatsPort, spec — zero concrete db imports)
                    │
Layer 0  Storage, Bus, Secrets, Wiki, Harness & Providers
         ├── db/        (unified schema_migrations runner, threads, runs, missions, swarms, approvals,
         │               continuity, standing_rules, tasks, memory, events, usage, secrets)
         ├── attachment_store.rs (20 MiB path-safe thread attachment disk storage & validation)
         ├── bus.rs (EventBus + EventPublisher) · secrets.rs · redact.rs (SecretRedactor) · mcp_store.rs · wiki.rs
         └── harness/ · providers/ · browser.rs · teams_webhook.rs
```

### Automated Architecture Compliance Gate (`scripts/check_architecture.py`)

Every PR runs `python3 scripts/check_architecture.py` in CI to verify:
- Every `mod <name>;` in `crates/jarvisd/src/main.rs` is assigned to an explicit layer (`L0`–`L6`).
- Zero upward layer imports (`src_layer < dst_layer`) and zero Tarjan SCC cycles.
- Zero `notifications → api` edges (outbound relay delivery lives in top-level L6 `relay_transport.rs`).
- Zero `workforce → db` concrete imports (inverted via `WorkforceStatsPort`).
- Zero `continuity → {bus, wiki, providers}` concrete imports (inverted via `ContinuityEventPublisher`, `ContinuityWikiPort`, `ContinuityLlmPort`).
- Zero `reqwest` / Slack / Telegram HTTP calls inside `policy/`.
- Zero production `.unwrap()` calls across `crates/jarvisd/src` and `crates/jarvis-core/src`.
- Zero mutable `OnceLock` statics in `crates/jarvisd/src` outside `redact.rs`.
- Zero legacy `permission_mode:` lines in `agents/*/AGENT.md` frontmatter (`autonomy_tier` is the single source of truth).

---

## Major Subsystems

### 1. First-Class Missions, Deliverables & Hard Safety Envelope (`missions/`)

- **Modes**: `single` (single specialist/thread execution) and `swarm` (multi-worker parallel execution with shared board, git worktrees, diff review, and merge).
- **State Machine (`MissionStatus`)**:
  - Active: `queued` → `running` ⇄ `waiting_approval` / `waiting_input`
  - Resumable Pauses: `paused_budget` (after raising budget), `interrupted` (after daemon restart)
  - Terminal: `completed`, `failed`, `canceled`
- **Deliverables (`MissionDeliverable`)**: Typed artifacts attached to a Mission (markdown, files, reports) with one-click **Save to Wiki** (`POST /api/deliverables/:id/save-to-wiki`). Existing chat threads can be promoted directly via `POST /api/threads/:id/promote-mission`.
- **Hard Safety Envelope**:
  1. **Idempotency Keys (`missions/idempotency.rs`)**: SHA-256 request-hash deduplication backed by SQLite `idempotency_records` (TTL `guardrails.idempotency_ttl_secs`, default `86400`s) via `Idempotency-Key` header or request payload.
  2. **Concurrency Caps with Permit Parking (`state.rs`, `execution/`)**: Global `max_concurrent_runs` (default `6`) and per-mission `max_concurrent_workers_per_mission` (default `3`). When a run pauses for an approval or clarification, its execution permit is parked/released so blocked runs cannot starve other active work.
  3. **Two-Stage Hard Budget Watchdog (`missions/budget.rs`)**:
     - *Stage 1 (Pre-flight)*: Validates budget headroom before starting or resuming runs/workers.
     - *Stage 2 (Live Watchdog)*: Tracks cumulative `max_tokens`, `max_tool_calls`, **active-only** `max_wall_clock_secs` (pauses the clock during `waiting_approval`, `waiting_input`, `paused_budget`, and `interrupted`), `max_workers`, and optional `max_ai_credits` / `max_premium_requests`.
     - Emits a one-shot `MissionBudgetWarning` at `warn_threshold_pct` (default `80%`) and automatically cancels active runs with `CancelReason::BudgetExceeded` and transitions the Mission to `paused_budget` upon hard breach. Users can raise the budget live (`PATCH /api/missions/:id/budget`) and resume (`POST /api/missions/:id/resume`).
     - Live-configurable presets in `[guardrails.budget_presets.*]`: `quick` (150k tokens / 20 tools / 300s / 1 worker), `standard` (500k / 60 / 900s / 3 workers), `deep` (1.5M / 180 / 3600s / 4 workers).
  4. **Boot Restart Recovery (`missions/recovery.rs`)**: On startup, `MissionService::recover_interrupted_on_boot()` transitions orphaned active missions/runs from a prior daemon process to `interrupted` and expires/dismisses zombie pending approvals and clarifications so no stale gate blocks recovery.

### 2. Unified Autonomy Engine, Standing Rules & Remote Approval Relays (`policy/`, `relay_transport.rs`, `api/relay/`)

- **Autonomy Tiers (`AutonomyTier`)**: `Observe` (read-only / ask before mutations), `Recommend` *(global default)*, and `Execute`. Evaluated uniformly by `DefaultPolicyEngine` for both Copilot SDK `session.permission_request` RPCs and in-process `app_tools`. All `agents/*/AGENT.md` frontmatter uses `autonomy_tier` as the single source of truth (legacy `permission_mode` remains a read-only fallback in `jarvis-core`).
- **Standing Rules (`policy/standing_rules.rs`)**: Persistent allow/deny grants scoped by agent, action category, tool name, and resource glob pattern (with optional expiry), manageable live via `/api/rules`.
- **Interactive Remote Approval Relays (Phase 3B)**:
  - **Teams & Slack**: `NotificationRouter` mints single-use HMAC-SHA256 tokens (TTL `relay_token_ttl_secs`, default `3600`s) embedded in Teams Adaptive Card / Slack action URLs pointing at `public_callback_base_url` and dispatches cards through top-level L6 `relay_transport.rs`. `GET /api/relay/approvals/:token` renders an explicit confirmation page (immune to link-scanner prefetching) and `POST /api/relay/approvals/:token/confirm` consumes the nonce once and resumes the paused harness/tool gate.
  - **Zero-Tunnel Telegram Outbound Long-Polling & Two-Way Bot Control**:
    - `api::relay::spawn_telegram_poller` polls Telegram `getUpdates` (`allowed_updates: ["callback_query", "message"]`) outbound over HTTPS — requiring **zero public URL or inbound tunnel** (while `POST /api/relay/telegram/webhook` remains supported for webhook setups).
    - Strict authorization check (`is_authorized_telegram_chat`) enforces `notifications.telegram_chat_id` on every callback and incoming message.
    - Supports 1-tap inline **Approve / Reject** buttons on approval alerts, slash commands (`/start`, `/help`, `/brief`, `/status`, `/missions`, `/approvals`, `/mission <goal>`, `/swarm <goal>`, `/cancel <id_prefix>`, `/resume <id_prefix>`), and plain-text chat routed asynchronously to a persistent `"Telegram · Jarvis"` thread so the poller remains unblocked to receive approval clicks during active turns.

### 3. Unified Workforce & Personal Knowledge Base (`workforce/`, `wiki.rs`)

- **`EffectiveCapabilitySpec` (`workforce/spec.rs`)**: Resolves effective autonomy tier, filesystem/network/execution scopes, allowed MCP servers, app tool allowlists, and memory scopes for persistent specialists and ephemeral swarm workers. Ephemeral workers monotonically narrow privileges and never inherit `jarvis`'s full control-plane write tools.
- **`WorkforceStatsPort` (`workforce/registry.rs`)**: Narrow L1 trait inverting summary stats (`latest_run_at_by_agent`, `count_active_missions_by_agent`) from Layer 0 `Database` (implemented in Layer 3 `state.rs`), keeping `workforce/` free of concrete SQLite imports.
- **Starter Archetypes (`workforce/archetypes.rs`)**: Built-in `engineer`, `researcher`, `sentinel`, `analyst`, and `custom` templates exposed via `GET /api/workforce/templates`.
- **Guided Specialist Lifecycle (`workforce/builder.rs`)**: **Draft → Dry-Run → Activate** (`POST /api/workforce/specialists/draft`, `.../dry-run`, `.../activate`) with anti-sprawl similarity checks against existing specialists before writing new `agents/<id>/AGENT.md` definitions (emitting `autonomy_tier` without legacy `permission_mode`).
- **Layer 3 Playbooks, LLM Wiki & Autonomy-First Permissions (`wiki.rs`, [Knowledge Base Permissions](docs/knowledge-base-permissions.md))**:
  - `./data/knowledge/raw/` stores immutable ingested sources; `./data/knowledge/wiki/` stores shared compiled Markdown pages; `./data/knowledge/wiki/preferences/` holds personal memory pages (read-only for specialists); `./data/knowledge/wiki/playbooks/<agent-id>.md` stores Layer-3 specialist playbooks (automatically injected into non-`jarvis` specialist prompts, capped at 2,000 chars).
  - All agents and specialists have autonomous read/write access to the shared Wiki via `jarvis_kb_*` tools by default while personal memory remains protected, direct filesystem/shell bypasses targeting `./data/knowledge` are blocked in `DefaultPolicyEngine` Stage 1, and deletions move pages into `.trash/` for recovery via `jarvis_kb_restore` / `/api/kb/restore`.
  - `scheduler/librarian.rs` runs a nightly Wiki Librarian sweep (configurable hour via `[memory] librarian_hour_local = 2`).

### 4. 6-Surface Desktop IA (`apps/jarvis-ui`)

| Surface | Responsibility |
| --- | --- |
| **Home** | Today Briefing, Home Voice Dock, Active Missions, Recent Deliverables |
| **Chat** | Multi-session threads, live streaming deltas, inline approvals/clarifications, Workspace Explorer/Git Diff, Embedded CDP Browser, Promote-to-Mission |
| **Missions** | Master-detail Mission tracker, Budget Meters, approval/budget/interrupted recovery banners, Steps/Timeline, Swarm worker board/diff/merge, Deliverables gallery & Save-to-Wiki |
| **Workforce** | Specialists roster, Starter Archetypes, 3-step Guided Specialist Drawer, Automations |
| **Activity** | Approvals & Clarifications queue, Policy Decisions audit timeline, Traces, Subagents, Usage & Quota |
| **Settings** | Models/Providers, Encrypted Secrets Vault, MCP Servers, Autonomy & Standing Rules, Guardrails & Budget Presets, Voice, Remote Approval Relays, Desktop Autostart & Theme |

Desktop shell (`apps/jarvis-ui/src-tauri/src/main.rs`) provides:
- Global Win32 hotkey (`Alt+Space`, fallback `Ctrl+Shift+Space`) emitting `jarvis:quick-command`.
- System tray (`Quick Command`, `Today Briefing`, `Open Jarvis`, `Quit Jarvis`) with minimize-to-tray on window close.
- Windows `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` autostart management and automatic release-mode `jarvisd.exe run` spawn when port `4789` is idle.

### 5. Voice & Live Realtime Voice Mission-Bridge (`voice.rs`)

- **STT (`POST /api/voice/transcribe`, 15 MB decoded audio cap)**: `auto` cascade (`azure_openai` → `local_whisper` → `openai` → `gemini` → `custom_openai` → `browser`) using purpose-named Voice keys (`VOICE_*_API_KEY`).
- **Dual-mode Chunked TTS (`POST /api/voice/speak`, 4,096 char chunk cap)**: Cloud Neural TTS (9 voices: `alloy`, `ash`, `coral`, `echo`, `fable`, `nova`, `onyx`, `sage`, `shimmer`) with clean `503` `{ fallback: "browser" }` degradation to Browser Web Speech.
- **Spoken Mission Briefings (`GET /api/voice/mission-briefing`)**: Concise spoken status of active missions, budget pauses, and pending approvals.
- **Live Full-Duplex Realtime Voice (`POST /api/voice/realtime/session` + `POST /api/voice/realtime/tool-call`)**:
  - Brokers ephemeral **OpenAI Realtime WebRTC** or **Gemini Live WebSocket** sessions configured with Jarvis's Chief-of-Staff instructions and JSON schemas for the **7 strictly allowlisted Mission & Gate tools**: `mission_briefing`, `create_mission`, `list_missions`, `resume_mission`, `cancel_mission`, `list_pending_approvals`, `decide_approval`.
  - Any non-allowlisted tool (such as shell or filesystem tools) is hard-rejected with `403 Forbidden`, and gate-mutating calls pass through `PolicyEngine::evaluate_control_plane_gate`.

### 6. Windows Dev DX & Packaging

- **`.cargo/config.toml`**: Pins `linker = "rust-lld"` on `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` for fast parallel linking and immunity from `coreutils\link.exe` PATH shadowing; tunes `[profile.dev]` (`debug = "line-tables-only"`, `codegen-units = 256`) and disables debuginfo on third-party crates.
- **`scripts/dev.ps1` & `scripts/build-installer.ps1`**: Auto-import Visual Studio `vcvars64.bat` (`Import-MsvcBuildEnv`) so `LIB`/`INCLUDE`/Windows SDK paths and `cl.exe` (for native C crates such as `ring`/`libsqlite3-sys`) are always present.
- **`scripts/install-windows-service.ps1` & `scripts/uninstall-windows-service.ps1`**: Register/remove `JarvisDaemon` (`jarvisd.exe service --config "<abs>\jarvis.toml"`) under the current Windows user account (for Credential Manager/DPAPI vault access) with `sc.exe failure` + `failureflag` restart recovery.

---

## Complete REST & WebSocket API Reference (`127.0.0.1:4789`)

All `/api/*` routes honor optional `Authorization: Bearer <JARVIS_API_TOKEN>` (or `X-Jarvis-Token`) with constant-time comparison when `JARVIS_API_TOKEN` is configured (`?token=` query-string auth is restricted to `/ws*` upgrade routes only; non-loopback `bind_addr` requires `JARVIS_API_TOKEN` at startup), except `/api/health`, CORS `OPTIONS`, `/api/inbox/*` (validated via `X-Jarvis-Inbox-Secret`), and `/api/relay/approvals/*` + `/api/relay/telegram/webhook` (validated via HMAC-SHA256 + single-use DB nonces / authorized Telegram chat ID).

### Health & Harness

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/api/health` | Daemon health, active provider, and uptime |
| `GET` | `/api/harness/status` | Active harness name, capabilities, built-in tools, and default working directory |

### Settings, Providers, Secrets, MCP & Standing Rules

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET`, `PATCH` | `/api/settings` | Read or hot-update daemon, guardrails/budget presets, autonomy, notifications/relay, scheduler, memory, security, and voice settings |
| `GET` | `/api/secrets` | List secret vault metadata (names & presence, never plaintext values) |
| `POST` | `/api/secrets/import-dotenv` | Migrate sensitive keys from `.env` into the encrypted vault |
| `PUT`, `DELETE` | `/api/secrets/:name` | Upsert or delete an encrypted secret in the vault |
| `GET`, `POST` | `/api/copilot/auth-status` | Check native GitHub Copilot CLI / SDK authentication status |
| `GET` | `/api/providers` | List configured providers & models (`?refresh=true` for live model discovery) |
| `POST` | `/api/providers/select` | Switch active provider/model live without restarting |
| `GET` | `/api/integrations` | List configured MCP integrations & health metadata |
| `GET`, `POST` | `/api/mcp` | List or create an MCP server entry in `data/mcp.json` |
| `GET`, `PUT` | `/api/mcp/config` | Read or replace raw `mcp.json` configuration |
| `PATCH`, `PUT`, `DELETE` | `/api/mcp/:id` | Toggle, update, or remove an MCP server |
| `POST` | `/api/mcp/:id/check` | Run a connectivity/preflight check for an MCP server |
| `GET`, `POST` | `/api/rules` | List or create persistent Autonomy Standing Rules |
| `PATCH`, `DELETE` | `/api/rules/:id` | Update or revoke a Standing Rule |

### Workforce & Automations

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/api/agents` | List loaded `AGENT.md` specialists & summaries |
| `POST` | `/api/agents/generate` | Generate a specialist `AGENT.md` definition from a prompt |
| `PUT`, `DELETE` | `/api/agents/:id` | Save or delete a specialist `AGENT.md` definition |
| `GET` | `/api/agents/:id/raw` | Read raw `AGENT.md` frontmatter + instructions |
| `POST` | `/api/agents/:id/trigger` | Manually trigger an agent run |
| `PATCH` | `/api/agents/:id/autonomy` | Update a specialist's autonomy tier |
| `GET` | `/api/workforce/templates` | List built-in starter archetypes (`engineer`, `researcher`, `sentinel`, `analyst`, `custom`) |
| `POST` | `/api/workforce/specialists/draft` | Draft a new specialist with anti-sprawl similarity check |
| `POST` | `/api/workforce/specialists/:id/dry-run` | Execute a dry-run validation of a drafted specialist |
| `POST` | `/api/workforce/specialists/:id/activate` | Activate a validated specialist into the live workforce |
| `GET`, `POST` | `/api/automations` | List or create scheduled/event/watch-folder automations |
| `GET`, `PUT`, `DELETE` | `/api/automations/:id` | Inspect, update, or delete an automation |
| `PATCH` | `/api/automations/:id/toggle` | Enable or pause an automation |
| `POST` | `/api/automations/:id/archive` | Archive an automation on disk |
| `GET` | `/api/automations/:id/events` | Fetch recent events emitted/handled by an automation |

### Threads, Chat & Attachments

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET`, `POST` | `/api/threads` | List or create persistent session threads |
| `PATCH`, `DELETE` | `/api/threads/:id` | Update thread metadata/workspace/MCPs/model or delete thread & harness session |
| `GET`, `POST` | `/api/threads/:id/messages` | Read transcript or post a user message (spawns async run) |
| `GET` | `/api/threads/:id/usage` | Fetch token/cost usage summary for a thread |
| `POST` | `/api/threads/:id/cancel` | Cancel active runs and abort the live harness session |
| `POST` | `/api/threads/:id/promote-mission` | Promote a chat thread into a tracked `single` or `swarm` Mission |
| `POST` | `/api/threads/:id/attachments` | Upload an attachment (up to 20 MiB decoded) to a thread |
| `GET` | `/api/attachments/:thread_id/:attachment_id` | Download a stored thread attachment |

### Missions, Deliverables & Swarms

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET`, `POST` | `/api/missions` | List missions or create a `single`/`swarm` Mission (supports `Idempotency-Key`) |
| `GET`, `PATCH`, `DELETE` | `/api/missions/:id` | Fetch full `MissionDetailResponse`, update metadata, or delete a mission |
| `POST` | `/api/missions/:id/resume` | Resume a `queued`, `paused_budget`, or `interrupted` mission |
| `POST` | `/api/missions/:id/cancel` | Cancel an active mission and its runs/workers |
| `POST` | `/api/missions/:id/fail` | Explicitly mark a mission as failed |
| `POST` | `/api/missions/:id/complete` | Explicitly complete a mission with summary |
| `PATCH` | `/api/missions/:id/budget` | Raise or adjust a mission's hard budget live |
| `GET` | `/api/missions/:id/events` | Fetch ordered mission timeline events |
| `GET`, `POST` | `/api/missions/:id/deliverables` | List or attach deliverables to a mission |
| `PATCH`, `DELETE` | `/api/missions/:id/deliverables/:deliverable_id` | Update or remove a mission deliverable |
| `GET` | `/api/deliverables` | List recent deliverables across all missions |
| `DELETE` | `/api/deliverables/:id` | Delete a deliverable by ID |
| `POST` | `/api/deliverables/:id/save-to-wiki` | Save a deliverable into the Personal Knowledge Base (`wiki/`) |
| `GET`, `POST` | `/api/swarms` | List or create a multi-worker swarm |
| `GET`, `PATCH`, `DELETE` | `/api/swarms/:id` | Inspect, update status, or delete a swarm |
| `POST` | `/api/swarms/:id/stop` | Stop all active workers in a swarm |
| `POST` | `/api/swarms/:id/workers` | Spawn an additional worker in a swarm |
| `POST` | `/api/swarms/:id/workers/:worker_id/stop` | Stop a specific swarm worker |
| `POST` | `/api/swarms/:id/workers/:worker_id/retry` | Retry a failed/stopped swarm worker |
| `GET` | `/api/swarms/:id/workers/:worker_id/diff` | Inspect git diff of a worker's isolated worktree |
| `POST` | `/api/swarms/:id/workers/:worker_id/merge` | Merge a worker's git worktree changes into the target workspace |
| `PATCH` | `/api/swarms/:id/workers/:worker_id/model` | Switch a worker's model |
| `POST` | `/api/swarms/:id/messages` | Post a message onto the swarm coordination board |

### Memory & Personal Knowledge Base (LLM Wiki)

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET`, `POST` | `/api/memory` | List or save persistent key/value agent memories |
| `POST` | `/api/memory/search` | Search persistent memories |
| `DELETE` | `/api/memory/:id` | Delete a memory entry |
| `GET` | `/api/kb/overview` | Overview of `raw/`, `wiki/`, and `wiki/playbooks/` pages |
| `GET`, `PUT`, `DELETE` | `/api/kb/page` | Read, write, or soft-delete (move to `.trash/`) a Knowledge Base page |
| `GET` | `/api/kb/trash` | List recoverable soft-deleted Knowledge Base pages in `.trash/` |
| `POST` | `/api/kb/restore` | Restore a soft-deleted Knowledge Base page by `trash_id` or `path` |
| `POST` | `/api/kb/raw` | Ingest a raw source artifact into `raw/` |
| `POST` | `/api/kb/search` | Full-text search across the Knowledge Base |
| `POST` | `/api/kb/lint` | Audit broken links, orphans, and uncompiled `raw/` sources |
| `POST` | `/api/kb/query` | Query compiled wiki pages with structured context |
| `POST` | `/api/kb/rebuild-index` | Rebuild the Wiki index |
| `POST` | `/api/kb/capture` | Capture content directly into the Wiki |
| `POST` | `/api/kb/librarian/run` | Manually trigger the Wiki Librarian to compile uncompiled `raw/` sources |

### Activity, Today, Tasks, Approvals, Remote Relays, Traces & Runs

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/api/today` | Fetch the Home Today Briefing snapshot |
| `POST` | `/api/today/briefing` | Trigger a fresh AI Today Briefing generation |
| `GET`, `POST` | `/api/tasks` | List or create tracked tasks |
| `PATCH`, `DELETE` | `/api/tasks/:id` | Update or delete a task |
| `GET` | `/api/approvals` | List pending (`?pending_only=true`) or historical permission approvals |
| `POST` | `/api/approvals/:id/decide` | Approve or reject a paused permission gate (optionally creating a Standing Rule) |
| `GET` | `/api/relay/approvals/:token` | Render signed single-use remote approval confirmation page (Teams/Slack) |
| `POST` | `/api/relay/approvals/:token/confirm` | Consume single-use relay token and execute Approve/Reject decision |
| `POST` | `/api/relay/telegram/webhook` | Optional Telegram Bot webhook endpoint (alternative to outbound long-polling) |
| `POST` | `/api/relay/test` | Send a live test card/message to configured Teams/Slack/Telegram relays |
| `GET` | `/api/clarifications` | List pending (`?pending_only=true`) or historical clarifications |
| `POST` | `/api/clarifications/:id/answer` | Answer or dismiss a paused clarification (with optional memory save) |
| `GET` | `/api/traces` | List execution traces |
| `POST` | `/api/traces/cleanup` | Clean up orphaned traces |
| `GET` | `/api/a2a/tasks`, `/api/a2a/agents` | Inspect agent-to-agent delegation tasks and agent cards |
| `GET` | `/api/metrics` | Runtime metrics snapshot |
| `GET` | `/api/usage`, `/api/usage/summary`, `/api/usage/quota` | Global token usage summaries and provider quota status |
| `GET` | `/api/events`, `/api/events/recipes` | Query durable event log and built-in automation event recipes |
| `POST` | `/api/events/test` | Publish a synthetic test event onto the bus |
| `GET` | `/api/runs` | List execution runs |
| `POST` | `/api/runs/:id/replay`, `/api/runs/:id/cancel` | Replay or cancel a specific run |
| `GET` | `/api/runs/:id/audit-bundle` | Export full audit bundle for a run |
| `GET` | `/api/subagents`, `/api/subagents/:id` | List or inspect active/historical subagents |

### Inbox, Workspace, Embedded Browser & Voice

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `POST` | `/api/inbox/:source` | Ingest external webhook events (e.g. Jira/GitHub/Power Automate; honors `X-Jarvis-Inbox-Secret`) |
| `GET` | `/api/external-threads` | List external thread correlation mappings |
| `GET` | `/api/workspace/tree`, `/api/workspace/file`, `/api/workspace/diff` | Browse workspace files and inspect git diffs |
| `POST` | `/api/workspace/pick-folder` | Open native OS folder picker dialog |
| `GET` | `/api/browser/status` | Inspect embedded CDP browser status |
| `POST` | `/api/browser/start`, `/api/browser/stop` | Start or stop the embedded Chromium CDP browser |
| `GET`, `POST` | `/api/browser/tabs` | List or open embedded browser tabs |
| `POST` | `/api/browser/tabs/:id/activate` | Focus an embedded browser tab |
| `DELETE` | `/api/browser/tabs/:id` | Close an embedded browser tab |
| `WS` | `/ws/browser/:id` | Live CDP screencast & input WebSocket for a browser tab |
| `GET` | `/api/voice/status` | Inspect available STT, Neural TTS, and Realtime Voice providers |
| `POST` | `/api/voice/transcribe` | Transcribe base64 audio via active STT provider |
| `POST` | `/api/voice/speak` | Synthesize chunked Neural TTS audio (returns `503` browser fallback when unconfigured) |
| `GET` | `/api/voice/mission-briefing` | Generate a concise spoken Mission & Approval status briefing |
| `POST` | `/api/voice/realtime/session` | Broker an ephemeral OpenAI Realtime WebRTC or Gemini Live WebSocket session |
| `POST` | `/api/voice/realtime/tool-call` | Execute one of the 7 allowlisted Mission & Gate tools for Realtime Voice |
| `WS` | `/ws` | Live event stream (`message_delta`, `reasoning_delta`, tool activity, approvals, clarifications, mission/budget/swarm lifecycle) |
