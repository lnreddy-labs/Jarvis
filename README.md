# Jarvis

Jarvis is a local-first personal AI Chief of Staff & multi-session control plane built on a **6-layer Rust daemon (`jarvisd`)**, a **pluggable `AgentHarness` layer** (`@microsoft/copilot-sdk` with Native GitHub Copilot and BYOK support), and a **Tauri v2 + React desktop/web app (`apps/jarvis-ui`)**.

Jarvis pairs interactive multi-session Chat with durable **Missions** (`single` and `swarm`), a **Hard Safety Envelope** (idempotency keys, concurrency caps with permit parking, two-stage hard budget watchdogs, and boot restart recovery), a unified **Autonomy Engine** (`Observe` / `Recommend` / `Execute`) with **Standing Rules**, **Interactive Remote Approval Relays** (including zero-tunnel **Two-Way Telegram Bot Control**), a guided **Workforce** builder with Layer 3 playbooks, and full **Voice** (STT, Neural/Browser TTS, spoken Mission briefings, and **Live Realtime Voice Mission-Bridge**).

---

## Core Capabilities

- **6-Surface Desktop Control Plane (`apps/jarvis-ui`)**:
  - **Home** — Daily Today Briefing, Home Voice Dock, Active Missions, and Recent Deliverables.
  - **Chat** — Independent persistent session threads with per-thread working directory, permission mode, MCP server toggles, live streaming deltas, Workspace Explorer/Git Diff, Embedded CDP Browser, inline Approval & Clarification cards, and one-click **Promote to Mission**.
  - **Missions** — First-class `single` and multi-worker `swarm` Missions with live Budget Meters, approval/budget recovery banners, step/event timelines, swarm worktree diffs/merges, and a **Deliverables** gallery with one-click **Save to Wiki**.
  - **Workforce** — Specialist roster (`AGENT.md`), starter archetypes (`engineer`, `researcher`, `sentinel`, `analyst`, `custom`), guided **Draft → Dry-Run → Activate** drawer with anti-sprawl checks, Layer 3 specialist playbooks (`wiki/playbooks/`), and scheduled/event-driven Automations.
  - **Activity** — Pending Approvals & Clarifications, Policy Decision audit timeline, Traces, Subagents, and Usage & Quota telemetry.
  - **Settings** — Live hot-reloading configuration for Models/Providers, Encrypted Secrets Vault (Windows Credential Manager / DPAPI + AES-256-GCM), MCP Servers (`data/mcp.json`), Autonomy & Standing Rules, Guardrails & Mission Budget Presets, Voice, and Remote Approval Relays.
  - **Desktop Ergonomics** — Global `Alt+Space` Quick Command hotkey (fallback `Ctrl+Shift+Space`), minimize-to-system-tray on close, Windows startup toggle, and automatic daemon launch in release builds.

- **Missions & Hard Safety Envelope**:
  - Durable `MissionStatus` lifecycle (`queued`, `running`, `waiting_approval`, `waiting_input`, `paused_budget`, `interrupted`, `completed`, `failed`, `canceled`).
  - SHA-256 **idempotency keys** (`Idempotency-Key` header/field, 24h TTL) preventing duplicate Mission launches.
  - **Concurrency caps with permit parking** (`max_concurrent_runs = 6`, `max_concurrent_workers_per_mission = 3`): permits park while waiting on approvals/clarifications so paused runs never starve active work.
  - **Two-stage hard budget watchdog**: Stage 1 pre-flight check + Stage 2 live `MissionBudgetWatchdog` enforcing `max_tokens`, `max_tool_calls`, **active-only** `max_wall_clock_secs` (excludes waiting/paused time), `max_workers`, and optional Copilot credit/request caps, with one-shot 80% warnings and automatic `paused_budget` pause & live budget raise + resume.
  - Live-configurable named presets: **`quick`** (150k tokens / 20 tools / 5 min / 1 worker), **`standard`** (500k / 60 / 15 min / 3 workers), **`deep`** (1.5M / 180 / 60 min / 4 workers).
  - **Boot restart recovery**: automatically reconciles orphaned runs/missions to `interrupted` and expires/dismisses zombie approval/clarification gates on daemon startup.

- **Unified Autonomy Engine & Remote Approval Relays (Phase 3B)**:
  - Three explicit tiers — **`Observe`**, **`Recommend`** *(default)*, and **`Execute`** — enforced uniformly across harness permission RPCs and control-plane app tools, paired with scoped **Standing Rules** (glob-matched tool/resource grants with optional expiration).
  - **Teams & Slack Relays** — HMAC-SHA256 signed, single-use confirmation links (`GET/POST /api/relay/approvals/:token`) for Teams Adaptive Cards and Slack webhooks over a configured HTTPS `public_callback_base_url`.
  - **Zero-Tunnel Telegram Outbound Long-Polling & Two-Way Bot Control** — `jarvisd` polls Telegram `getUpdates` outbound (no public URL or tunnel required!):
    - Tap inline **Approve / Reject** buttons directly on phone approval cards.
    - Send slash commands (`/start`, `/help`, `/brief`, `/status`, `/missions`, `/approvals`, `/mission <goal>`, `/swarm <goal>`, `/cancel <id_prefix>`, `/resume <id_prefix>`) or plain text (routed to a persistent `"Telegram · Jarvis"` thread), strictly locked to your configured `telegram_chat_id`.

- **Voice & Live Realtime Voice Mission-Bridge (Phase 5)**:
  - **Multi-provider STT** (`auto` cascade: `azure_openai` → `local_whisper` → `openai` → `gemini` → `custom_openai` → `browser`).
  - **Dual-mode chunked TTS**: Cloud Neural TTS (`POST /api/voice/speak`) with seamless Browser Web Speech fallback, plus spoken Mission briefings (`GET /api/voice/mission-briefing`).
  - **Live Full-Duplex Realtime Voice**: `POST /api/voice/realtime/session` (OpenAI Realtime WebRTC + Gemini Live WebSocket) backed by `POST /api/voice/realtime/tool-call`, strictly allowlisted to 7 Mission & Gate tools (`mission_briefing`, `create_mission`, `list_missions`, `resume_mission`, `cancel_mission`, `list_pending_approvals`, `decide_approval` — never shell or arbitrary filesystem tools).

- **Personal Knowledge Base (LLM Wiki)**:
  - Local Markdown knowledge base (`./data/knowledge/`) with `raw/` source ingestion, compiled `wiki/` pages, Layer 3 specialist playbooks (`wiki/playbooks/<agent-id>.md`), proactive turn recall, and a nightly Wiki Librarian sweep.

---

## Workspace Layout

- **`crates/jarvisd`** — 6-layer strictly acyclic Rust Axum HTTP + WebSocket daemon (`127.0.0.1:4789`), SQLite WAL persistence, `workforce/`, `policy/`, `state.rs`, `execution/`, `missions/`, `app_tools/`, `scheduler/`, `api/`, `voice.rs`, `attachments.rs`, `notifications.rs`, and Windows Service SCM integration.
- **`crates/jarvis-core`** — Shared Rust domain models, `AGENT.md` frontmatter parser, `jarvis.toml` config loader, Mission/Workforce/Policy/Event DTOs.
- **`sidecars/copilot-bridge`** — Persistent Node.js/TypeScript JSON-RPC 2.0 stdio harness worker wrapping `@microsoft/copilot-sdk`.
- **`apps/jarvis-ui`** — Tauri v2 + React + TypeScript 6-surface desktop/web control plane.
- **`agents/`** — Built-in declarative `AGENT.md` runbooks (`jarvis`, `daily-briefing`, `friday-timesheet`, `github-reviewer`, `jira-autoprep`, `prod-file-monitor`, `security-triage`, `vuln-triage`).
- **`scripts/`** — Windows PowerShell workflows (`dev.ps1`, `build-installer.ps1`, `install-windows-service.ps1`, `uninstall-windows-service.ps1`).
- **`.cargo/config.toml`** — Fast Windows MSVC linking via `rust-lld` and tuned dev debuginfo settings.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the complete 6-layer module diagram, safety envelope internals, and full REST/WebSocket API reference.

---

## Quick Start (Windows & Local Dev)

### 1. Configure Credentials & Settings

Copy `.env.example` to `.env` and `jarvis.toml.example` to `jarvis.toml`:

```powershell
Copy-Item .env.example .env
Copy-Item jarvis.toml.example jarvis.toml
```

> **Tip:** You can keep `.env` minimal and store API keys, webhooks, and bot tokens inside Jarvis's **Encrypted Secrets Vault** (**Settings → Secrets**, backed by Windows Credential Manager / DPAPI + AES-256-GCM), or migrate existing `.env` keys with one click (**Import from .env**).

Jarvis defaults to the **Copilot SDK Harness (Gemini BYOK)** (`providers.default = "copilot"`):

```env
GEMINI_API_KEY=your_gemini_api_key
```

### 2. Recommended: One-Command Windows Dev Launch (`scripts/dev.ps1`)

```powershell
.\scripts\dev.ps1
```

`scripts/dev.ps1` automatically:
- Seeds `.env` and `jarvis.toml` if missing.
- Syncs `npm` workspace dependencies and rebuilds `sidecars/copilot-bridge` when needed.
- Auto-imports Visual Studio MSVC build variables (`Import-MsvcBuildEnv` via `vswhere.exe` / `vcvars64.bat`) while `.cargo/config.toml` uses bundled **`rust-lld`** for fast parallel Windows linking (preventing `coreutils\link.exe` PATH shadowing).
- Launches `jarvisd` on `http://127.0.0.1:4789` and opens the native Tauri v2 desktop app.

### 3. Manual Launch (Alternative)

```powershell
# 1. Install dependencies & build the Copilot SDK sidecar
npm install
npm run sidecar:build

# 2. Run the Rust daemon (listens on http://127.0.0.1:4789)
cargo run -p jarvisd -- run --config jarvis.toml

# 3. In another terminal: browser dev mode OR native Tauri desktop app
npm run ui:dev
# or:
npm --prefix apps/jarvis-ui run tauri -- dev
```

---

## Packaging & 24/7 Windows Service

### Build Windows Installers (MSI + NSIS)

```powershell
.\scripts\build-installer.ps1
```

`build-installer.ps1` imports MSVC build tools (`Import-MsvcBuildEnv`), compiles `sidecars/copilot-bridge`, builds `jarvisd.exe` in release mode (with `rust-lld`), stages `jarvisd.exe`, `sidecars/copilot-bridge/dist/index.js`, `agents/`, and `jarvis.toml.example` next to the Tauri release executable, and runs `tauri build` to generate `.msi` and NSIS `.exe` installers.

### Install `jarvisd` as a 24/7 Windows Service

Run from an **elevated (Administrator)** PowerShell prompt after building `target\release\jarvisd.exe`:

```powershell
.\scripts\install-windows-service.ps1
```

- Installs `JarvisDaemon` under your Windows user account by default (granting `SeServiceLogonRight`) so the service can unlock your user-scoped Windows Credential Manager / DPAPI Encrypted Secrets Vault (pass `-UseLocalSystem` only if you do not need user-scoped vault access).
- Configures `jarvisd.exe service --config "<abs-path>\jarvis.toml"`, resolves relative paths in newly created configs (since Windows SCM starts services in `C:\Windows\System32`), and configures automatic restart recovery (`sc.exe failure` + `failureflag`).
- To stop and remove the service cleanly while preserving `data/`, `jarvis.toml`, `.env`, and vault secrets:

```powershell
.\scripts\uninstall-windows-service.ps1
```

### Always-On Remote Daemon (Clamshell Mode)

Run `jarvisd` 24/7 on a home desktop, mini-PC, or private VPS and connect your laptop's Jarvis desktop app to it over Tailscale or LAN — closing your laptop lid will never interrupt running Missions, scheduled Automations, or two-way Telegram bot control.

1. **Expose `jarvisd` on your always-on host**: set `bind_addr = "0.0.0.0:4789"` (or your Tailscale/LAN IP) in `jarvis.toml` and restart `jarvisd`.
2. **Protect the API with a Bearer token**: add `JARVIS_API_TOKEN` in **Settings → Secrets Vault** (or `.env`) on that host so all `/api/*` and `/ws` routes require authentication.
3. **Connect from your laptop**: open **Settings → General → Daemon Connection**, switch to **Remote Always-On Daemon**, enter your host URL (e.g. `https://home-pc.ts.net:4789` or `http://192.168.1.50:4789`) and `JARVIS_API_TOKEN`, click **Test Connection** to verify reachability & auth, then click **Save & Reconnect** (no app restart required; use **Reset to Local** anytime to return to `127.0.0.1:4789`).

---

## Harness & Multi-Provider Support

Switch harnesses/providers and models live from the Jarvis UI header (`GET /api/providers`, `POST /api/providers/select`) or **Settings → Models** without restarting `jarvisd`.

| Mode / Provider | Configuration | Capabilities |
| --- | --- | --- |
| **Copilot SDK Harness (BYOK / Native GitHub)** *(default)* | `[providers.copilot]` + `[providers.copilot.byok]` | Full `AgentHarness`: persistent resumable sessions, native shell/filesystem/glob/grep/web/subagent tools, native MCP pass-through, live streaming deltas, real approvals & clarifications, live toggle between `"github"` and `"byok"` modes, plus `mock_mode = true` for offline testing. |
| **Gemini (Direct)** | `[providers.gemini]` + `GEMINI_API_KEY` | Direct Gemini REST API with Jarvis built-in tools & multimodal Vision. |
| **OpenAI-Compatible** | `[providers.openai_compat]` + `JARVIS_OPENAI_API_KEY` | Works with OpenAI, Azure OpenAI, Groq, etc. |
| **Custom Profiles** | `[providers.custom.<id>]` in `jarvis.toml` | Unlimited OpenAI-compatible endpoints (e.g. **Ollama**, **OpenRouter**, **vLLM**). |

---

## Integrations, MCP Servers & Key Environment Variables

MCP servers live in standard `mcp.json` (`./data/mcp.json`, migrated automatically from `[[mcp_servers]]` in `jarvis.toml`) and support `${secret:NAME}` vault interpolation.

| Secret / Env Variable | Purpose |
| --- | --- |
| `GEMINI_API_KEY` | Copilot SDK Gemini BYOK, direct Gemini provider, and fallback Gemini Voice STT/Live |
| `JARVIS_OPENAI_API_KEY` | Direct OpenAI-compatible provider and fallback OpenAI Voice STT/TTS/Realtime |
| `VOICE_OPENAI_API_KEY` / `VOICE_GEMINI_API_KEY` / `VOICE_AZURE_OPENAI_API_KEY` / `VOICE_CUSTOM_API_KEY` | Dedicated Voice keys for STT, Neural TTS, and Full-Duplex Realtime Voice |
| `GITHUB_TOKEN` | GitHub API access and optional native GitHub Copilot SDK auth |
| `TEAMS_WEBHOOK_URL` / `SLACK_WEBHOOK_URL` | Outbound notifications and interactive approval relay cards |
| `TELEGRAM_BOT_TOKEN` | Zero-tunnel Telegram outbound long-polling (1-tap Approve/Reject + two-way bot commands/chat) |
| `JARVIS_RELAY_SECRET` | HMAC-SHA256 signing key for Teams/Slack single-use remote approval tokens |
| `JARVIS_API_TOKEN` | Optional Bearer token protecting `/api/*` and `/ws` |
| `JARVIS_INBOX_SECRET` | Optional shared secret validating `X-Jarvis-Inbox-Secret` on `POST /api/inbox/:source` |
