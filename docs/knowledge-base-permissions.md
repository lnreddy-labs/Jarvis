# Knowledge Base Permissions & Data Integrity

> Back to [Jarvis Architecture](../ARCHITECTURE.md)

Jarvis uses an **autonomy-first Knowledge Base permission model**: agents and specialists are trusted to autonomously build, organize, connect, and maintain the shared Wiki, while data integrity and personal memory boundaries are enforced at the system level rather than through restrictive per-agent write prefix lists.

---

## Core Philosophy

1. **Autonomy by default on the shared Wiki** — All agents, persistent specialists (including `Observe`-tier researchers/sentinels), and ephemeral swarm workers have read/write access to the shared Wiki (`wiki/`) without requiring `memory_scope.wiki_write_prefixes` configuration.
2. **Protect personal memory at the boundary** — Main `jarvis` retains full personal Knowledge Base access; specialists and workers can **read** personal memory for context, but cannot modify or delete it.
3. **Tool-only Knowledge Base mutations** — Every read/write/ingest/delete/restore of the Knowledge Base goes through `jarvis_kb_*` tools so `index.md`, `log.md`, `[[wikilinks]]`, backlinks, validation, and `.trash/` recovery stay consistent. Direct filesystem and shell bypasses targeting the Knowledge Base directory are hard-blocked.
4. **Recoverable deletion** — Deleting a page moves it into `.trash/` with metadata rather than permanently removing it, making autonomous Wiki cleanup and reorganization safe.

---

## Three-Layer Memory Architecture & Access Matrix

| Layer | Storage | Main `jarvis` | Persistent Specialists | Ephemeral Workers |
| --- | --- | --- | --- | --- |
| **Layer 1: Immutable Sources & Durable Memory** | `raw/` (immutable Markdown sources) | Read + Ingest (`jarvis_kb_ingest`); Soft-delete gated by approval | Read + Ingest (`jarvis_kb_ingest`); Modify/Delete **Denied** | Read + Ingest (`jarvis_kb_ingest`); Modify/Delete **Denied** |
| **Layer 1/2: Personal Memory** | SQLite KV (`global`, `workspace`, `jarvis`, `user`), Continuity personal scopes, `wiki/preferences/*` | Full Read / Write / Delete (approval-gated for `wiki/preferences/*` deletion) | **Read-only** (Modify/Delete **Denied** with `MemoryScopeViolation`) | **Read-only** (Modify/Delete **Denied** with `MemoryScopeViolation`) |
| **Layer 2: Shared Living Wiki** | `wiki/concepts/`, `wiki/entities/`, `wiki/projects/`, `wiki/syntheses/`, top-level `wiki/*.md` | Full Read / Write / Soft-Delete / Restore | **Autonomous** Read / Write / Soft-Delete / Restore | **Autonomous** Read / Write / Soft-Delete / Restore |
| **Layer 3: Operational State & Playbooks** | `agent:<id>` / `mission:<id>` KV + `wiki/playbooks/<agent_id>.md` | Full access | Read/Write own `agent:<id>` KV and own `wiki/playbooks/<id>.md`; other playbooks **Denied** | Read/Write `mission:<id>` KV; playbooks **Read-only** |
| **System Metadata** | `SCHEMA.md`, `index.md`, `log.md`, `.trash/` | `SCHEMA.md` writable; `index.md` / `log.md` / `.trash/` managed by KB engine; core files non-deletable | Read-only (Modify/Delete **Denied**) | Read-only (Modify/Delete **Denied**) |

> **Dry-run guarantee:** When `dry_run = true`, `DefaultPolicyEngine` Stage 1 blocks **all** mutating actions (including `WikiWrite`, `PlaybookWrite`, and `MemoryWrite`) with `DryRunMutationBlocked`.

---

## Enforcement Layers

### 1. Capability & Path Resolution (`workforce/spec.rs`, `workforce/archetypes.rs`)

- `normalize_wiki_path` canonicalizes slashes, rejects `..` traversal, and normalizes bare page paths (e.g. `preferences/remembered-facts.md` → `wiki/preferences/remembered-facts.md`) so path shorthand or case differences cannot bypass personal memory protection.
- `ResolvedMemoryScope::can_write_wiki_path` and `can_delete_wiki_path` enforce:
  - Main `jarvis` (`wiki_write_prefixes: ["*"]`): full access (except system-managed `index.md`, `log.md`, `.trash/`, and `raw/` edits).
  - Non-`jarvis` agents: shared `wiki/` writable by default (`wiki_write_prefixes: ["wiki/"]`); `wiki/preferences/*`, `SCHEMA.md`, `raw/*`, and other specialists' `wiki/playbooks/*` always denied.
- `resolve_memory_scope_for_agent` ignores any personal KV scopes (`*`, `global`, `workspace`, `jarvis`, `user`) in specialist `write_scope` config so specialists remain confined to `agent:<id>`.
- `READ_AND_MEMORY_APP_TOOLS` and `ephemeral_worker_allowed_app_tools` expose `jarvis_kb_overview`, `jarvis_kb_read`, `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_lint`, `jarvis_kb_delete`, and `jarvis_kb_restore`.

### 2. Policy Engine Hard Invariants (`policy/engine.rs`, `policy/control_plane.rs`)

Stage 1 of `DefaultPolicyEngine::evaluate` enforces invariants before standing rules or autonomy-tier defaults:

- **Direct Filesystem & Shell Bypass Guard (`detect_direct_kb_bypass`):**
  - `kb.root_dir()` is wired into `DefaultPolicyEngine` via `.with_kb_root_dir(...)` in `main.rs` and `state.rs`.
  - Any `WorkspaceWrite` or `HostWrite` targeting a path inside `kb_root_dir` (absolute, relative to the thread's `working_directory`, symlink-resolved, or in `possiblePaths`) is hard-denied with `MemoryScopeViolation`.
  - Any `ShellExec` referencing `kb_root_dir` (canonical path, raw path, relative path from `working_directory`, or `possiblePaths`) is hard-denied with `MemoryScopeViolation`.
- **Personal Memory Scope Enforcement:**
  - `jarvis_memory_save` checks target KV scope against `can_write_kv_scope`.
  - `jarvis_memory_delete` resolves the stored record's scope by `id` (closing delete-by-UUID bypasses) as well as explicit `scope` when deleting by `key`.
  - `jarvis_continuity_remember` and `jarvis_continuity_close_loop` verify both target scope and existing/superseded record scope in SQLite before permitting writes or resolutions.
  - `jarvis_kb_write`, `jarvis_kb_delete`, `jarvis_kb_restore`, and `jarvis_kb_ingest` validate target paths against `ResolvedMemoryScope`.
- **Stage 5 Autonomy Matrix:**
  - Scoped `WikiWrite`, `PlaybookWrite`, and `MemoryWrite` calls that pass Stage 1 are allowed across `Observe`, `Recommend`, and `Execute` tiers so research/monitoring specialists can maintain the shared Wiki autonomously without needing elevated filesystem or shell privileges.

### 3. Harness & Prompt Isolation (`execution/harness_loop.rs`, `wiki.rs`)

- `execution/harness_loop.rs` no longer mounts `kb.root_dir_display()` into Copilot SDK `additional_directories`, removing direct filesystem grants to `./data/knowledge`.
- `KnowledgeBase::prompt_context` omits the raw filesystem path and instructs agents to perform all Knowledge Base operations through `jarvis_kb_*` tools.

### 4. Defense-in-Depth Tool Enforcement (`app_tools/memory_kb.rs`)

`tool_memory_save`, `tool_memory_delete`, `tool_kb_write`, `tool_kb_delete`, and `tool_kb_restore` also validate specialist memory scopes directly via `resolve_specialist_memory_scope`, ensuring protection holds even if tools are invoked outside the harness RPC loop.

---

## Recoverable Deletion (`.trash/` & Restore)

Instead of permanently unlinking Markdown files, `KnowledgeBase::delete_page` (`crates/jarvisd/src/wiki.rs`) performs a recoverable soft-delete:

1. Moves the deleted file into `<kb_root>/.trash/<YYYYMMDD-HHMMSS>-<id>/page.md` (with a copy+remove fallback across mount points) and writes `meta.json` (`WikiTrashEntry { trash_id, original_path, title, deleted_at, trash_path }`).
2. Because `.trash/` lives outside `wiki/` and `raw/`, trashed pages are automatically excluded from `overview()`, `search()`, `lint()`, and `index.md`.
3. Rebuilds `index.md` and appends a `delete` entry with the recovery `trash_id` to `log.md`.
4. `KnowledgeBase::list_deleted_pages()` lists recoverable entries newest-first, and `KnowledgeBase::restore_page(trash_id_or_path, overwrite)` restores a page by either `trash_id` or `original_path`, rebuilds `index.md`, and logs a `restore` entry in `log.md`.

### Approval Gating for Deletion

- **Shared `wiki/` pages:** Classified as `ActionCategory::WikiWrite` (recoverable soft-delete); autonomous without modal approval.
- **Protected `wiki/preferences/*` & `raw/*` pages:** Denied for specialists (`MemoryScopeViolation`); classified as `ActionCategory::ControlPlaneDestructive` and approval-gated for main `jarvis` (still recoverable via `.trash/` once approved).
- **Core files (`SCHEMA.md`, `index.md`, `log.md`):** Non-deletable at the storage layer.

### Tool & REST API Surface

| Surface | Interface | Purpose |
| --- | --- | --- |
| App Tool | `jarvis_kb_delete` | Soft-delete a KB page to `.trash/`, returning `trash_id` and `recoverable: true` |
| App Tool | `jarvis_kb_restore` | List `.trash/` entries (no args) or restore a page by `trash_id` or `path` (`overwrite` optional) |
| REST API | `DELETE /api/kb/page?path=...` | Soft-delete a KB page and return `{ deleted, recoverable, path, trash_id, entry }` |
| REST API | `GET /api/kb/trash` | List recoverable soft-deleted pages in `.trash/` |
| REST API | `POST /api/kb/restore` | Restore a page by `{ trash_id?, path?, overwrite? }` |
