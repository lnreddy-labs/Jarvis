#!/usr/bin/env python3
"""Playwright E2E UI Smoke Verification for Jarvis.

Serves the built production bundle (`apps/jarvis-ui/dist`) via `vite preview`,
intercepts `/api/*` with a stateful in-memory mock daemon supporting per-tab
browser handoff locks and workspace files/diffs, and verifies:
  1. Clean load with zero console errors / uncaught page errors / failed chunks.
  2. Dark & Light theme switching and distinct computed styling.
  3. Clickable workspace file path in Chat -> opens Right Workbench Files tab,
     highlights target line, and renders Diff stats bar.
  4. Files Quick-Search (`Ctrl+P`) -> filters and opens selected file.
  5. Thread switching & per-thread Right Workbench isolation + lazy loading of `LiveBrowserPanel`.
  6. Per-tab / per-thread Browser concurrency isolation (`Take Control` / `Hand Back`).
  7. Per-thread Isolated Browser Session toggle (`Shared` <-> `Isolated`, `POST /api/browser/isolation`, isolated new-tab creation & shield indicator).
  8. Split-view pane binding (`Pane 1` <-> `Pane 2` context chip & focus switching).
  9. Lazy-loaded surface navigation (`Home`, `Missions`, `Workforce`, `Activity`, `Settings`).
 10. Responsive breakpoints (Desktop 1440x900, Compact 1024x768, Mobile 390x844).
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import time
from urllib.parse import parse_qs, urlparse

from playwright.sync_api import sync_playwright

UI_DIR = Path(__file__).resolve().parent.parent
REPO_ROOT = UI_DIR.parent.parent


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_for_port(port: int, timeout_s: float = 15.0) -> None:
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.3):
                return
        except OSError:
            time.sleep(0.15)
    raise RuntimeError(f"Timed out waiting for preview server on 127.0.0.1:{port}")


def resolve_chromium_executable() -> str | None:
    for candidate in ("/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"):
        if os.path.exists(candidate):
            return candidate
    for name in ("google-chrome", "chromium", "chromium-browser"):
        found = shutil.which(name)
        if found:
            return found
    return None


def make_mock_state() -> dict:
    now = "2026-12-28T16:00:00Z"
    workspace_dir = str(REPO_ROOT)
    threads = [
        {
            "id": "thread-main",
            "agent_id": "jarvis",
            "title": "Jarvis",
            "status": "active",
            "is_main": True,
            "working_directory": workspace_dir,
            "created_at": now,
            "updated_at": now,
        },
        {
            "id": "thread-alpha",
            "agent_id": "jarvis",
            "title": "Alpha API Refactor",
            "status": "active",
            "working_directory": workspace_dir,
            "created_at": now,
            "updated_at": now,
        },
        {
            "id": "thread-beta",
            "agent_id": "jarvis",
            "title": "Beta Browser QA",
            "status": "active",
            "working_directory": workspace_dir,
            "created_at": now,
            "updated_at": now,
        },
    ]

    messages_by_thread = {
        "thread-main": [
            {
                "id": "msg-main-1",
                "thread_id": "thread-main",
                "role": "assistant",
                "content": (
                    "Welcome back! Review `crates/jarvisd/src/browser.rs:42` "
                    "or inspect `apps/jarvis-ui/src/app/AppShell.tsx`."
                ),
                "created_at": now,
            }
        ],
        "thread-alpha": [
            {
                "id": "msg-alpha-1",
                "thread_id": "thread-alpha",
                "role": "user",
                "content": "Where are the per-tab browser locks implemented?",
                "created_at": now,
            },
            {
                "id": "msg-alpha-2",
                "thread_id": "thread-alpha",
                "role": "assistant",
                "content": (
                    "Check `crates/jarvisd/src/browser.rs:42` for the scoped handoff lock "
                    "and `apps/jarvis-ui/src/app/AppShell.tsx` for the shell workbench binding."
                ),
                "created_at": now,
            },
        ],
        "thread-beta": [
            {
                "id": "msg-beta-1",
                "thread_id": "thread-beta",
                "role": "assistant",
                "content": "Running live browser verification in `apps/jarvis-ui/src/app/AppShell.tsx:10`.",
                "created_at": now,
            }
        ],
    }

    sample_browser_rs = "\n".join(
        [f"// line {i}: browser concurrency lock implementation" for i in range(1, 70)]
    )
    sample_appshell_tsx = "\n".join(
        [f"// line {i}: AppShell lazy workbench binding" for i in range(1, 45)]
    )

    sample_diff = (
        "diff --git a/crates/jarvisd/src/browser.rs b/crates/jarvisd/src/browser.rs\n"
        "--- a/crates/jarvisd/src/browser.rs\n"
        "+++ b/crates/jarvisd/src/browser.rs\n"
        "@@ -40,3 +40,5 @@\n"
        " // context\n"
        "-let global_lock = true;\n"
        "+let scoped_handoffs = HashMap::new();\n"
        "+let tab_control_owners = HashMap::new();\n"
        "+let per_thread_isolated = true;\n"
    )

    tabs = [
        {
            "id": "tab-alpha",
            "title": "Alpha Docs",
            "url": "https://example.com/alpha",
            "active": True,
            "owner_agent_id": "jarvis",
            "owner_label": "Alpha",
            "owner_thread_id": "thread-alpha",
            "is_agent_tab": True,
        },
        {
            "id": "tab-beta",
            "title": "Beta Portal SSO",
            "url": "https://example.com/beta-sso",
            "active": False,
            "owner_agent_id": "jarvis",
            "owner_label": "Beta",
            "owner_thread_id": "thread-beta",
            "is_agent_tab": True,
        },
    ]

    return {
        "now": now,
        "workspace_dir": workspace_dir,
        "threads": threads,
        "messages_by_thread": messages_by_thread,
        "files": {
            "crates/jarvisd/src/browser.rs": sample_browser_rs,
            "apps/jarvis-ui/src/app/AppShell.tsx": sample_appshell_tsx,
        },
        "diffs": {
            "crates/jarvisd/src/browser.rs": sample_diff,
            "apps/jarvis-ui/src/app/AppShell.tsx": sample_diff,
        },
        "tabs": tabs,
        "active_target_id": "tab-alpha",
        "handoffs": [],
        "takeover_calls": [],
        "handback_calls": [],
        "isolated_threads": [],
        "isolation_calls": [],
        "new_tab_calls": [],
        "tab_seq": 1,
    }


def build_browser_status(state: dict) -> dict:
    handoffs = state["handoffs"]
    tab_control_owners: dict[str, str] = {}
    enriched_tabs = []
    for tab in state["tabs"]:
        matched = next(
            (
                h
                for h in handoffs
                if h.get("tab_id") == tab["id"]
                or (not h.get("tab_id") and h.get("thread_id") == tab.get("owner_thread_id"))
            ),
            None,
        )
        t_copy = dict(tab)
        t_copy["active"] = tab["id"] == state["active_target_id"]
        t_copy["control_owner"] = "human" if matched else "agent"
        t_copy["handoff_reason"] = matched.get("reason") if matched else None
        if matched:
            tab_control_owners[tab["id"]] = "human"
        enriched_tabs.append(t_copy)

    primary = handoffs[0] if handoffs else None
    return {
        "running": True,
        "managed": True,
        "cdp_endpoint": "http://127.0.0.1:9222",
        "browser_binary": "/usr/bin/google-chrome",
        "profile_dir": "./data/chromium-profile",
        "viewport_width": 1280,
        "viewport_height": 800,
        "tabs": enriched_tabs,
        "active_target_id": state["active_target_id"],
        "control_owner": "human" if primary else "agent",
        "handoff_reason": primary.get("reason") if primary else None,
        "handoff_url": primary.get("url") if primary else None,
        "handoff_agent_id": primary.get("agent_id") if primary else None,
        "handoff_thread_id": primary.get("thread_id") if primary else None,
        "handoff_tab_id": primary.get("tab_id") if primary else None,
        "handoffs": handoffs,
        "tab_control_owners": tab_control_owners,
        "last_action": None,
        "headed": False,
        "isolated_threads": sorted(state["isolated_threads"]),
    }


def run_smoke() -> None:
    dist_index = UI_DIR / "dist" / "index.html"
    if not dist_index.exists():
        raise RuntimeError(f"Built bundle missing: {dist_index}. Run `npm run build` first.")

    port = find_free_port()
    preview_proc = subprocess.Popen(
        [
            "npx",
            "vite",
            "preview",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--strictPort",
        ],
        cwd=str(UI_DIR),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )

    try:
        wait_for_port(port)
        base_url = f"http://127.0.0.1:{port}"
        state = make_mock_state()

        console_errors: list[str] = []
        page_errors: list[str] = []
        failed_assets: list[str] = []
        loaded_js_chunks: list[str] = []

        exec_path = resolve_chromium_executable()
        launch_kwargs: dict = {"headless": True, "args": ["--no-sandbox"]}
        if exec_path:
            launch_kwargs["executable_path"] = exec_path

        with sync_playwright() as p:
            browser = p.chromium.launch(**launch_kwargs)
            context = browser.new_context(viewport={"width": 1440, "height": 900})
            # Stub WebSocket so preview mode doesn't spam connection-refused errors to :4789
            context.add_init_script(
                """
                (() => {
                  const NativeWS = window.WebSocket;
                  class MockWS extends EventTarget {
                    constructor(url) {
                      super();
                      this.url = String(url);
                      this.readyState = 1;
                      this.CONNECTING = 0;
                      this.OPEN = 1;
                      this.CLOSING = 2;
                      this.CLOSED = 3;
                      setTimeout(() => {
                        const ev = new Event("open");
                        if (typeof this.onopen === "function") this.onopen(ev);
                        this.dispatchEvent(ev);
                      }, 10);
                    }
                    send() {}
                    close() {
                      this.readyState = 3;
                    }
                  }
                  MockWS.CONNECTING = 0;
                  MockWS.OPEN = 1;
                  MockWS.CLOSING = 2;
                  MockWS.CLOSED = 3;
                  window.WebSocket = MockWS;
                  window.__NativeWS = NativeWS;
                })();
                """
            )
            page = context.new_page()

            page.on(
                "console",
                lambda msg: console_errors.append(msg.text)
                if msg.type == "error"
                else None,
            )
            page.on("pageerror", lambda err: page_errors.append(str(err)))
            page.on(
                "requestfailed",
                lambda req: failed_assets.append(f"{req.method} {req.url}: {req.failure}")
                if req.url.startswith(base_url) and "/api/" not in req.url and "/ws" not in req.url
                else None,
            )
            page.on(
                "response",
                lambda res: loaded_js_chunks.append(urlparse(res.url).path)
                if res.url.startswith(base_url)
                and "/assets/" in res.url
                and res.url.endswith(".js")
                and res.status == 200
                else None,
            )

            def handle_api(route):
                url = urlparse(route.request.url)
                path = url.path
                method = route.request.method.upper()
                qs = parse_qs(url.query)

                def ok(payload):
                    route.fulfill(
                        status=200,
                        content_type="application/json",
                        body=json.dumps(payload),
                    )

                if path == "/api/health":
                    return ok({"status": "ok", "version": "0.1.0", "db_ok": True})
                if path == "/api/settings":
                    return ok(
                        {
                            "default_provider": "copilot",
                            "default_model": "gpt-5",
                            "log_level": "info",
                            "bind_addr": "127.0.0.1:4789",
                            "providers": {"copilot": {"enabled": True, "model": "gpt-5"}},
                            "guardrails": {"max_event_hops": 6},
                            "voice": {"enabled": False},
                            "notifications": {"enabled": False},
                            "memory": {"enabled": True},
                        }
                    )
                if path == "/api/harness/status":
                    return ok(
                        {
                            "active_provider": "copilot",
                            "default_working_directory": state["workspace_dir"],
                            "copilot_connected": True,
                            "models": ["gpt-5", "claude-sonnet-4.5"],
                        }
                    )
                if path == "/api/providers":
                    return ok(
                        {
                            "default_provider": "copilot",
                            "providers": [
                                {
                                    "id": "copilot",
                                    "name": "GitHub Copilot",
                                    "configured": True,
                                    "models": ["gpt-5"],
                                }
                            ],
                        }
                    )
                if path == "/api/threads/main":
                    return ok(state["threads"][0])
                if path == "/api/threads" and method == "GET":
                    return ok(state["threads"])
                if path.startswith("/api/threads/") and path.endswith("/messages"):
                    tid = path.split("/")[3]
                    return ok(state["messages_by_thread"].get(tid, []))
                if path == "/api/agents":
                    return ok(
                        [
                            {
                                "id": "jarvis",
                                "name": "Jarvis",
                                "description": "Primary orchestrator",
                                "enabled": True,
                                "triggers": [],
                            }
                        ]
                    )
                if path == "/api/browser/status":
                    return ok(build_browser_status(state))
                if path == "/api/browser/isolation" and method == "POST":
                    body = json.loads(route.request.post_data or "{}")
                    state["isolation_calls"].append(body)
                    tid = str(body.get("thread_id") or "").strip()
                    isolated = bool(body.get("isolated"))
                    if isolated and tid and tid not in state["isolated_threads"]:
                        state["isolated_threads"].append(tid)
                    elif not isolated and tid:
                        state["isolated_threads"] = [
                            t for t in state["isolated_threads"] if t != tid
                        ]
                        # Simulate disposing isolated tabs for that thread
                        state["tabs"] = [
                            tab
                            for tab in state["tabs"]
                            if not (tab.get("owner_thread_id") == tid and tab.get("isolated"))
                        ]
                        if state["tabs"] and not any(
                            tab["id"] == state["active_target_id"] for tab in state["tabs"]
                        ):
                            state["active_target_id"] = state["tabs"][0]["id"]
                    return ok(
                        {
                            "ok": True,
                            "thread_id": tid,
                            "isolated": isolated,
                            "status": build_browser_status(state),
                        }
                    )
                if path == "/api/browser/tabs" and method == "POST":
                    body = json.loads(route.request.post_data or "{}")
                    state["new_tab_calls"].append(body)
                    tid = body.get("thread_id")
                    isolated = bool(body.get("isolated"))
                    seq = state["tab_seq"]
                    state["tab_seq"] += 1
                    new_tab = {
                        "id": f"tab-new-{seq}",
                        "title": "Isolated Tab" if isolated else "New Tab",
                        "url": body.get("url") or "about:blank",
                        "active": True,
                        "owner_agent_id": None,
                        "owner_label": body.get("label"),
                        "owner_thread_id": tid,
                        "is_agent_tab": False,
                        "isolated": isolated,
                        "browser_context_id": f"ctx-{tid}" if isolated and tid else None,
                    }
                    state["tabs"].append(new_tab)
                    state["active_target_id"] = new_tab["id"]
                    return route.fulfill(
                        status=201,
                        content_type="application/json",
                        body=json.dumps(new_tab),
                    )
                if path == "/api/browser/takeover" and method == "POST":
                    body = json.loads(route.request.post_data or "{}")
                    state["takeover_calls"].append(body)
                    tab_id = body.get("tab_id")
                    tid = body.get("thread_id")
                    scope_key = (
                        f"tab:{tab_id}"
                        if tab_id
                        else (f"thread:{tid}" if tid else "global")
                    )
                    state["handoffs"] = [
                        h for h in state["handoffs"] if h["scope_key"] != scope_key
                    ]
                    state["handoffs"].insert(
                        0,
                        {
                            "scope_key": scope_key,
                            "tab_id": tab_id,
                            "thread_id": tid,
                            "agent_id": body.get("agent_id") or "jarvis",
                            "reason": body.get("reason") or "Manual control requested",
                            "url": body.get("url") or "https://example.com/beta-sso",
                            "started_at_ms": int(time.time() * 1000),
                        },
                    )
                    return ok(build_browser_status(state))
                if path == "/api/browser/handback" and method == "POST":
                    body = json.loads(route.request.post_data or "{}")
                    state["handback_calls"].append(body)
                    tab_id = body.get("tab_id")
                    tid = body.get("thread_id")
                    if not tab_id and not tid:
                        state["handoffs"] = []
                    else:
                        state["handoffs"] = [
                            h
                            for h in state["handoffs"]
                            if not (
                                (tab_id and h.get("tab_id") == tab_id)
                                or (not tab_id and tid and h.get("thread_id") == tid)
                            )
                        ]
                    return ok(build_browser_status(state))
                if path.startswith("/api/browser/tabs/") and path.endswith("/activate"):
                    tab_id = path.split("/")[4]
                    state["active_target_id"] = tab_id
                    return ok(build_browser_status(state))
                if path == "/api/workspace/tree":
                    return ok(
                        {
                            "root": state["workspace_dir"],
                            "rel_dir": qs.get("path", [""])[0],
                            "is_git_repo": True,
                            "git_branch": "main",
                            "entries": [
                                {
                                    "name": "browser.rs",
                                    "rel_path": "crates/jarvisd/src/browser.rs",
                                    "is_dir": False,
                                    "size": 4200,
                                    "git_status": "M",
                                },
                                {
                                    "name": "AppShell.tsx",
                                    "rel_path": "apps/jarvis-ui/src/app/AppShell.tsx",
                                    "is_dir": False,
                                    "size": 3100,
                                    "git_status": "M",
                                },
                            ],
                            "changed_files": [
                                {"path": "crates/jarvisd/src/browser.rs", "status": "M"},
                                {"path": "apps/jarvis-ui/src/app/AppShell.tsx", "status": "M"},
                            ],
                        }
                    )
                if path == "/api/workspace/file":
                    rel = qs.get("path", [""])[0]
                    content = state["files"].get(rel, f"// mock content for {rel}\n")
                    return ok(
                        {
                            "root": state["workspace_dir"],
                            "path": rel,
                            "content": content,
                            "truncated": False,
                            "is_binary": False,
                            "size": len(content),
                        }
                    )
                if path == "/api/workspace/diff":
                    rel = qs.get("path", [""])[0]
                    diff = state["diffs"].get(rel, "")
                    return ok(
                        {
                            "root": state["workspace_dir"],
                            "path": rel,
                            "diff": diff,
                            "has_changes": bool(diff),
                        }
                    )
                if path == "/api/today":
                    return ok(
                        {
                            "briefing": None,
                            "tasks": [],
                            "active_missions": [],
                            "recent_runs": [],
                            "active_swarms": [],
                            "wiki_stats": {"pages": 0, "raw_sources": 0},
                        }
                    )
                if path == "/api/metrics":
                    return ok({"runs_total": 0, "approvals_pending": 0, "events_total": 0})
                if path == "/api/usage/today":
                    return ok({"total_tokens": 0, "estimated_cost_usd": 0.0, "runs": 0})
                if path == "/api/usage/quota":
                    return ok({"available": False})
                if path == "/api/kb/overview":
                    return ok({"pages": [], "raw_sources": [], "trash": []})
                if path == "/api/mcp":
                    return ok([])
                if path == "/api/mcp/config":
                    return ok({"path": "mcp.json", "servers": {}})
                if path == "/api/events/recipes":
                    return ok({"recipes": []})
                if path == "/api/secrets":
                    return ok([])
                if path == "/api/workforce/templates":
                    return ok([])
                # Safe default for list/object endpoints
                return ok([])

            page.route("**/api/**", handle_api)

            try:
                # 1. Clean Boot
                page.goto(base_url, wait_until="networkidle")
                page.wait_for_selector("aside.sidebar", timeout=10000)
                page.wait_for_selector("text=Alpha API Refactor", timeout=10000)
                print("[PASS] 1. Clean boot & sidebar/thread hydration")
            except Exception:
                print("DEBUG URL:", page.url, file=sys.stderr)
                print("DEBUG CONSOLE ERRORS:", console_errors, file=sys.stderr)
                print("DEBUG PAGE ERRORS:", page_errors, file=sys.stderr)
                print("DEBUG FAILED ASSETS:", failed_assets, file=sys.stderr)
                print("DEBUG BODY HTML:", page.evaluate("document.body.innerHTML.slice(0, 1200)"), file=sys.stderr)
                raise

            # 2. Dark & Light Theme Rendering
            initial_theme = page.evaluate("document.documentElement.dataset.theme || 'dark'")
            initial_bg = page.evaluate("getComputedStyle(document.body).backgroundColor")
            page.keyboard.press("Control+k")
            page.wait_for_selector(".palette-input-row input", timeout=5000)
            page.locator(".palette-input-row input").fill("Light Theme")
            page.locator(".palette-list button", has_text="Switch to Light Theme").first.click()
            page.wait_for_function("() => document.documentElement.dataset.theme === 'light'", timeout=5000)
            toggled_theme = page.evaluate("document.documentElement.dataset.theme")
            toggled_bg = page.evaluate("getComputedStyle(document.body).backgroundColor")
            assert toggled_theme == "light", f"Theme did not switch to light: {toggled_theme}"
            assert toggled_bg != initial_bg, f"Body background did not change between themes: {initial_bg} vs {toggled_bg}"
            # Toggle back to dark for remaining checks
            page.keyboard.press("Control+k")
            page.wait_for_selector(".palette-input-row input", timeout=5000)
            page.locator(".palette-input-row input").fill("Dark Theme")
            page.locator(".palette-list button", has_text="Switch to Dark Theme").first.click()
            page.wait_for_function("() => document.documentElement.dataset.theme === 'dark'", timeout=5000)
            assert page.evaluate("document.documentElement.dataset.theme") == "dark"
            print(f"[PASS] 2. Dark/Light themes render distinctly ({initial_bg} vs {toggled_bg})")

            # 3. Clickable file path in Chat -> Files tab + line highlight + Diff stats
            page.locator(".sidebar", has_text="Alpha API Refactor").get_by_text("Alpha API Refactor").click()
            file_btn = page.locator("button.md-file-ref", has_text="crates/jarvisd/src/browser.rs:42").first
            file_btn.wait_for(state="visible", timeout=5000)
            file_btn.click()
            page.wait_for_selector("aside.right-panel", timeout=5000)
            page.wait_for_selector('[data-line="42"].is-highlighted', timeout=5000)
            assert page.locator(".rp-line-pill", has_text="L42").is_visible()
            # Switch to Diff view and verify diff stats bar (+3 / -1)
            page.locator("aside.right-panel button", has_text="Diff").first.click()
            page.wait_for_selector(".rp-diff-summary", timeout=5000)
            diff_text = page.locator(".rp-diff-summary").inner_text()
            assert "+3" in diff_text and "-1" in diff_text, f"Unexpected diff summary: {diff_text}"
            print(f"[PASS] 3. Clickable file link opened Files tab, highlighted L42, diff stats: {diff_text.strip()}")

            # 4. Files Quick-Search (Ctrl+P)
            page.keyboard.press("Control+p")
            qs_input = page.locator(".rp-quick-search-input")
            qs_input.wait_for(state="visible", timeout=5000)
            qs_input.fill("AppShell")
            page.wait_for_selector(".rp-quick-search-item", timeout=5000)
            qs_input.press("Enter")
            page.wait_for_selector("aside.right-panel >> text=AppShell.tsx", timeout=5000)
            print("[PASS] 4. Files Ctrl+P Quick-Search filtered & opened AppShell.tsx")

            # 5. Thread switching & per-thread Right Workbench isolation + lazy LiveBrowserPanel chunk
            assert not any("LiveBrowserPanel" in c for c in loaded_js_chunks), (
                f"LiveBrowserPanel chunk loaded eagerly before opening Browser tab: {loaded_js_chunks}"
            )
            page.locator("aside.sidebar").get_by_text("Beta Browser QA").click()
            # Thread Beta hasn't opened its workbench yet, so RightPanel should not show Alpha's open Files panel
            page.wait_for_timeout(200)
            assert page.locator("aside.right-panel").count() == 0, "Alpha's open RightPanel leaked into Beta!"
            # Open Beta's Workspace Panel -> Browser tab (triggers lazy LiveBrowserPanel chunk)
            page.locator('button[aria-label="Open Workspace Panel"]').first.click()
            page.wait_for_selector("aside.right-panel", timeout=5000)
            page.locator('aside.right-panel [role="tab"]', has_text="Browser").click()
            page.wait_for_selector(".lb-panel", timeout=5000)
            live_browser_chunks = [c for c in loaded_js_chunks if "LiveBrowserPanel" in c]
            assert live_browser_chunks, (
                f"Expected lazy LiveBrowserPanel chunk to load on Browser tab open; loaded: {loaded_js_chunks}"
            )
            # Switch back to Alpha -> must still have Files tab open with AppShell.tsx!
            page.locator("aside.sidebar").get_by_text("Alpha API Refactor").click()
            page.wait_for_selector("aside.right-panel >> text=AppShell.tsx", timeout=5000)
            print(
                f"[PASS] 5. Thread switching preserves per-thread Right Workbench state & lazy-loaded {live_browser_chunks[0]}"
            )

            # 6. Per-tab / per-thread Browser Concurrency Isolation
            page.locator("aside.sidebar").get_by_text("Beta Browser QA").click()
            page.wait_for_selector(".lb-panel", timeout=5000)
            page.locator(".lb-take-btn", has_text="Take Control").click()
            page.wait_for_selector(".lb-state-pill.is-human", timeout=5000)
            assert len(state["takeover_calls"]) == 1
            assert state["takeover_calls"][0].get("thread_id") == "thread-beta"
            assert state["takeover_calls"][0].get("tab_id") == "tab-beta"
            # Switch to Alpha -> Browser tab -> Alpha's tab must NOT show human control lock!
            page.locator("aside.sidebar").get_by_text("Alpha API Refactor").click()
            page.locator('aside.right-panel [role="tab"]', has_text="Browser").click()
            page.wait_for_selector(".lb-panel", timeout=5000)
            assert page.locator(".lb-take-btn", has_text="Take Control").is_visible(), (
                "Thread Beta's human lock leaked into Thread Alpha's browser view!"
            )
            assert page.locator(".lb-state-pill.is-human").count() == 0
            # Switch back to Beta and Hand Back
            page.locator("aside.sidebar").get_by_text("Beta Browser QA").click()
            page.wait_for_selector(".lb-state-pill.is-human", timeout=5000)
            page.locator("button", has_text="Hand Back").first.click()
            page.wait_for_selector(".lb-take-btn", timeout=5000)
            assert len(state["handback_calls"]) == 1
            assert state["handback_calls"][0].get("thread_id") == "thread-beta"
            assert state["handback_calls"][0].get("tab_id") == "tab-beta"
            print("[PASS] 6. Per-tab/per-thread browser handoff isolated cleanly (Beta locked, Alpha free, targeted handback)")

            # 7. Per-Thread Isolated Browser Session Toggle & Isolated Tab Creation
            iso_btn = page.locator(".lb-isolation-toggle").first
            iso_btn.wait_for(state="visible", timeout=5000)
            assert iso_btn.get_attribute("data-isolated") == "false", (
                f"Expected Beta isolation toggle to start Shared: {iso_btn.get_attribute('data-isolated')}"
            )
            iso_btn.click()
            page.wait_for_selector('.lb-isolation-toggle.is-isolated[data-isolated="true"]', timeout=5000)
            assert len(state["isolation_calls"]) == 1
            assert state["isolation_calls"][0] == {"thread_id": "thread-beta", "isolated": True}
            # Open a new tab while isolated -> must send isolated: true and show shield badge
            page.locator(".lb-tab-new").first.click()
            page.wait_for_selector(".lb-tab.is-isolated-tab .lb-tab-isolated-icon", timeout=5000)
            assert len(state["new_tab_calls"]) >= 1
            assert state["new_tab_calls"][-1].get("thread_id") == "thread-beta"
            assert state["new_tab_calls"][-1].get("isolated") is True
            # Switch to Alpha -> must remain Shared (no cross-thread isolation leakage)
            page.locator("aside.sidebar").get_by_text("Alpha API Refactor").click()
            page.wait_for_selector(".lb-isolation-toggle", timeout=5000)
            assert page.locator(".lb-isolation-toggle").first.get_attribute("data-isolated") == "false", (
                "Thread Beta's isolated session state leaked into Thread Alpha!"
            )
            # Switch back to Beta -> still Isolated, then toggle back to Shared
            page.locator("aside.sidebar").get_by_text("Beta Browser QA").click()
            page.wait_for_selector('.lb-isolation-toggle.is-isolated[data-isolated="true"]', timeout=5000)
            page.locator(".lb-isolation-toggle").first.click()
            page.wait_for_selector('.lb-isolation-toggle[data-isolated="false"]', timeout=5000)
            assert len(state["isolation_calls"]) == 2
            assert state["isolation_calls"][1] == {"thread_id": "thread-beta", "isolated": False}
            print("[PASS] 7. Per-thread Isolated Browser Session toggle, isolated new-tab shield badge, and sibling non-leakage verified")

            # 8. Split-View Pane Binding
            # Open Thread options overflow menu -> Split view
            page.locator('button[aria-label="Thread options"]').first.click()
            page.locator('[role="menu"] button', has_text="Split").first.click()
            page.wait_for_selector(".threads-stage.split-active", timeout=5000)
            page.wait_for_selector(".rp-context-bar", timeout=5000)
            assert "Pane 1" in page.locator(".rp-context-bar").inner_text()
            # Click secondary pane -> RightPanel context bar must switch to Pane 2
            page.locator(".chat-pane-inner.secondary-pane").first.click()
            page.wait_for_function(
                "() => document.querySelector('.rp-context-bar')?.textContent?.includes('Pane 2')",
                timeout=5000,
            )
            # Click swap button in context bar -> switches back to Pane 1
            page.locator(".rp-context-switch-btn").click()
            page.wait_for_function(
                "() => document.querySelector('.rp-context-bar')?.textContent?.includes('Pane 1')",
                timeout=5000,
            )
            # Close split view
            page.locator('button[aria-label="Close secondary pane"]').first.click()
            page.wait_for_timeout(150)
            assert page.locator(".threads-stage.split-active").count() == 0
            print("[PASS] 8. Split-view pane binding switches Right Workbench between Pane 1 & Pane 2 cleanly")

            # 9. Lazy-loaded surface navigation
            for surface_label in ("Home", "Missions", "Workforce", "Activity"):
                page.locator("aside.sidebar button", has_text=surface_label).first.click()
                page.wait_for_timeout(250)
            page.locator("aside.sidebar button", has_text="Settings").first.click()
            page.wait_for_selector(".calm-settings-back-btn", timeout=5000)
            page.locator(".calm-settings-back-btn").click()
            page.wait_for_selector("aside.sidebar", timeout=5000)
            page.locator("aside.sidebar").get_by_text("Alpha API Refactor").click()
            page.wait_for_selector(".chat-pane-inner", timeout=5000)
            print("[PASS] 9. All lazy-loaded surfaces mounted cleanly with zero chunk errors")

            # 10. Responsive breakpoints (Compact 1024x768 & Mobile 390x844)
            page.set_viewport_size({"width": 1024, "height": 768})
            page.wait_for_selector(".shell.is-compact", timeout=5000)
            page.set_viewport_size({"width": 390, "height": 844})
            page.wait_for_selector(".shell.is-mobile", timeout=5000)
            page.wait_for_selector(".mobile-topbar", timeout=5000)
            overflow = page.evaluate(
                "document.documentElement.scrollWidth - window.innerWidth"
            )
            assert overflow <= 2, f"Mobile horizontal overflow detected: {overflow}px"
            print(f"[PASS] 10. Responsive breakpoints verified (desktop/compact/mobile, overflow={overflow}px)")

            browser.close()

        assert not console_errors, f"Console errors detected: {console_errors}"
        assert not page_errors, f"Uncaught page errors detected: {page_errors}"
        assert not failed_assets, f"Failed static assets/chunks: {failed_assets}"
        print("\nALL 10 PLAYWRIGHT E2E SMOKE CHECKS PASSED (0 console errors, 0 page errors, 0 failed chunks)")

    finally:
        try:
            os.killpg(os.getpgid(preview_proc.pid), signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            preview_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(os.getpgid(preview_proc.pid), signal.SIGKILL)
            except ProcessLookupError:
                pass


if __name__ == "__main__":
    import traceback

    try:
        run_smoke()
    except Exception as exc:
        traceback.print_exc()
        print(f"[FAIL] {exc}", file=sys.stderr)
        sys.exit(1)
