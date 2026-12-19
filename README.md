# Jarvis

Jarvis is a local-first personal AI multi-session control plane built on a **Rust daemon (`jarvisd`)**, a **pluggable `AgentHarness` layer** (powered by `@github/copilot-sdk` with BYOK support), and a **Tauri + React desktop/web app (`apps/jarvis-ui`)**.

Each thread is an independent persistent session workspace with its own working directory, permission mode (`ask` vs `autopilot`), per-session MCP server toggles (such as Playwright), real-time token streaming, live tool execution visibility, interactive permission approvals, and interactive clarification prompts.

---

## Architecture

- **`crates/jarvisd`** — Rust Axum HTTP + WebSocket daemon (`127.0.0.1:4789`), SQLite WAL persistence, pluggable `AgentHarness` (`CopilotSdkHarness`), durable + ephemeral streaming event bus, cron/interval/event scheduler, and provider registry.
- **`crates/jarvis-core`** — Shared Rust domain models, `AGENT.md` frontmatter parser, configuration loader, protocol DTOs, and policy evaluator.
- **`sidecars/copilot-bridge`** — Persistent Node.js/TypeScript JSON-RPC 2.0 stdio harness worker wrapping `@github/copilot-sdk` (native shell/filesystem/web/subagent tools, resumable infinite sessions, BYOK providers, native MCP pass-through, `onPermissionRequest`, and `onUserInputRequest`).
- **`apps/jarvis-ui`** — Tauri v2 + React + TypeScript desktop/web UI with thread-first multi-session workspace controls, streaming chat, inline Approval & Clarification cards, Agent Studio, Memory, Integrations, Traces, and live Provider/Model switcher.
- **`agents/`** — Declarative `AGENT.md` runbooks (`jarvis`, `github-reviewer`, `friday-timesheet`, `daily-briefing`, `security-triage`).

---

## Quick Start

### 1. Configure Credentials

Copy `.env.example` to `.env` (and optionally customize `jarvis.toml` from `jarvis.toml.example`):

```bash
cp .env.example .env
```

Jarvis defaults to the **Copilot SDK Harness (Gemini BYOK)** (`providers.default = "copilot"`):

```env
GEMINI_API_KEY=your_gemini_api_key
```

### 2. Build the Copilot SDK Sidecar

```bash
npm install
npm run sidecar:build
```

### 3. Run the Rust Daemon (`jarvisd`)

```bash
cargo run -p jarvisd
```

`jarvisd` listens on `http://127.0.0.1:4789` (REST API + `/ws` event stream).

### 4. Run the Desktop App or Web UI

```bash
# Browser dev mode (proxies to jarvisd on 127.0.0.1:4789)
npm run ui:dev

# Or launch the native Tauri desktop app
cd apps/jarvis-ui && npm run tauri:dev
```

---

## Harness & Multi-Provider Support

Switch harnesses/providers and models at any time from the Jarvis UI header (`GET /api/providers`, `POST /api/providers/select`) without restarting `jarvisd`.

| Mode / Provider | Configuration | Capabilities |
| --- | --- | --- |
| **Copilot SDK Harness (BYOK)** *(default)* | `[providers.copilot]` + `[providers.copilot.byok]` | Full `AgentHarness`: persistent resumable sessions, native PowerShell/filesystem/glob/grep/web/subagent tools, native MCP pass-through (e.g. Playwright), real-time streaming deltas, interactive approvals (`ask` / `autopilot`), and live clarifications. Supports Gemini BYOK (`GEMINI_API_KEY`) or GitHub Copilot auth, plus `mock_mode = true` for offline testing. |
| **Gemini (Direct)** | `[providers.gemini]` + `GEMINI_API_KEY` | Direct Gemini REST API with Jarvis built-in tools & multimodal Vision |
| **OpenAI-Compatible** | `[providers.openai_compat]` + `JARVIS_OPENAI_API_KEY` | Works with OpenAI, Azure OpenAI, Groq, etc. |
| **Custom Profiles** | `[providers.custom.<id>]` in `jarvis.toml` | Add unlimited OpenAI-compatible endpoints (e.g. **Ollama**, **OpenRouter**, **vLLM**) |

---

## Optional Integrations & MCP Servers

Configure MCP servers in `jarvis.toml` under `[[mcp_servers]]` — enabled servers are passed natively into Copilot SDK harness sessions and can be toggled per thread in the UI Workspace Bar:

```toml
[[mcp_servers]]
name = "playwright"
command = "npx"
args = ["-y", "@playwright/mcp@latest", "--user-data-dir", "./data/chromium-profile"]
enabled = true
```

Optional environment variables in `.env`:

| Variable | Purpose |
| --- | --- |
| `GEMINI_API_KEY` | API key for Copilot SDK Gemini BYOK and direct Gemini provider |
| `GITHUB_TOKEN` | GitHub API access and optional native GitHub Copilot SDK auth |
| `GITHUB_REVIEW_REPO` | Default `owner/repo` for the GitHub Code Reviewer agent |
| `TIMESHEET_URL` | Corporate timesheet portal URL for the Friday Timesheet agent |
| `TEAMS_WEBHOOK_URL` | Microsoft Teams Incoming Webhook URL |
