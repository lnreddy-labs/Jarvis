#!/usr/bin/env python3
"""Jarvis 7-Layer Architecture Compliance Gate.

Zero-dependency Python 3 static architecture verifier for CI and local checks.
Enforces Jarvis's 7-layer DAG, dependency inversion port boundaries, policy
transport purity, panic hygiene, state isolation, and AGENT.md frontmatter SSOT.
"""

from __future__ import annotations

import argparse
from bisect import bisect_right
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
import re
import sys
from typing import Iterable


# Canonical 7-layer module map for crates/jarvisd/src/
LAYER_MAP: dict[str, int] = {
    # Layer 0 — Infrastructure & Leaf Primitives
    "db": 0,
    "attachment_store": 0,
    "bus": 0,
    "secrets": 0,
    "redact": 0,
    "mcp_store": 0,
    "wiki": 0,
    "harness": 0,
    "providers": 0,
    "browser": 0,
    "teams_webhook": 0,
    # Layer 1 — Domain Workforce Specs & Registry
    "workforce": 1,
    # Layer 2 — Pure Policy & Continuity Engines
    "policy": 2,
    "continuity": 2,
    # Layer 3 — Composition State & Port Adapters
    "state": 3,
    # Layer 4 — Execution Loops & Mission/Swarm Orchestration
    "execution": 4,
    "missions": 4,
    # Layer 5 — App Control-Plane Tools & Background Schedulers
    "app_tools": 5,
    "scheduler": 5,
    # Layer 6 — External Transports, API, Voice, Notifications & OS Host
    "api": 6,
    "voice": 6,
    "notifications": 6,
    "relay_transport": 6,
    "windows_service": 6,
}

CONTINUITY_FORBIDDEN_CONCRETE_IMPORTS: frozenset[str] = frozenset(
    {"bus", "wiki", "providers"}
)

IDENT_AT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
IDENT_RE = re.compile(r"\b[A-Za-z_][A-Za-z0-9_]*\b")

INNER_CFG_TEST_RE = re.compile(
    r"#\s*!\s*\[\s*cfg\s*\(\s*(?:test|all\s*\(\s*test\b[^)]*\))\s*\)\s*\]"
)
OUTER_CFG_TEST_RE = re.compile(
    r"#\s*\[\s*cfg\s*\(\s*(?:test|all\s*\(\s*test\b[^)]*\))\s*\)\s*\]"
)
MOD_DECL_RE = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"
)
CRATE_GROUP_RE = re.compile(r"\bcrate\s*::\s*\{")
CRATE_MOD_RE = re.compile(r"\bcrate\s*::\s*([A-Za-z_][A-Za-z0-9_]*)")
UNWRAP_CALL_RE = re.compile(r"\.\s*unwrap\s*\(")

# Match `static [mut] NAME :` while never matching lifetime `'static`
STATIC_DECL_RE = re.compile(
    r"(?<!')\b(?:pub(?:\s*\([^)]*\))?\s+)?static\s+(mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:"
)
ONCELOCK_RE = re.compile(r"\bOnceLock\b")
MUTABLE_CONTAINER_RE = re.compile(
    r"\b(?:Mutex|RwLock|RefCell|Cell|UnsafeCell|DashMap|Atomic[A-Za-z0-9_]*)\b"
)

POLICY_FORBIDDEN_CODE_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (re.compile(r"\breqwest\b"), "forbidden `reqwest` usage in policy/"),
    (re.compile(r"\b(?:hyper|ureq|surf|isahc)\s*::"), "forbidden HTTP client usage in policy/"),
    (
        re.compile(r"\b(?:post|send|fetch|call|deliver)_(?:slack|telegram)[A-Za-z0-9_]*\b"),
        "forbidden Slack/Telegram HTTP helper in policy/",
    ),
    (
        re.compile(r"\b(?:slack|telegram)_(?:post|send|client|http|api_url|api_base)[A-Za-z0-9_]*\b"),
        "forbidden Slack/Telegram HTTP transport identifier in policy/",
    ),
    (
        re.compile(r"\b(?:SLACK|TELEGRAM)_(?:API_BASE|API_URL|WEBHOOK_URL)\b"),
        "forbidden Slack/Telegram HTTP endpoint constant in policy/",
    ),
    (
        re.compile(r"\bcrate\s*::\s*(?:relay_transport|teams_webhook|notifications|api)\b"),
        "forbidden transport module import in policy/",
    ),
)

POLICY_FORBIDDEN_STRING_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(r"https?://(?:api\.telegram\.org|hooks\.slack\.com|slack\.com/api)", re.IGNORECASE),
        "forbidden Slack/Telegram HTTP endpoint URL in policy/",
    ),
)

PERMISSION_MODE_LINE_RE = re.compile(r"^\s*permission_mode\s*:")


@dataclass(frozen=True)
class Diagnostic:
    file: str
    line: int
    message: str

    def format(self) -> str:
        return f"{self.file}:{self.line}: {self.message}"


@dataclass(frozen=True)
class ModuleEdge:
    src: str
    dst: str
    file: str
    line: int


@dataclass
class CheckResult:
    label: str
    diagnostics: list[Diagnostic]

    @property
    def passed(self) -> bool:
        return len(self.diagnostics) == 0


def build_line_starts(text: str) -> list[int]:
    starts = [0]
    idx = text.find("\n")
    while idx != -1:
        starts.append(idx + 1)
        idx = text.find("\n", idx + 1)
    return starts


def offset_to_line(line_starts: list[int], offset: int) -> int:
    return bisect_right(line_starts, offset)


def is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def strip_rust_lexical(src: str) -> tuple[str, str]:
    """Strip Rust comments and literals while preserving exact string length and newlines.

    Returns `(code_only, code_with_strings)`:
      - `code_only` blanks `//` line comments, nested `/* */` block comments,
        normal/byte/c/raw string literals, and char/byte literals (keeping lifetimes).
      - `code_with_strings` blanks only `//` and nested `/* */` comments.
    """
    n = len(src)
    code = list(src)
    with_str = list(src)
    i = 0

    while i < n:
        ch = src[i]

        # Line comment: // ... \n
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                code[i] = " "
                with_str[i] = " "
                i += 1
            continue

        # Nested block comment: /* ... */
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            code[i] = " "
            with_str[i] = " "
            code[i + 1] = " "
            with_str[i + 1] = " "
            i += 2
            depth = 1
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    code[i] = " "
                    with_str[i] = " "
                    code[i + 1] = " "
                    with_str[i + 1] = " "
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    code[i] = " "
                    with_str[i] = " "
                    code[i + 1] = " "
                    with_str[i + 1] = " "
                    depth -= 1
                    i += 2
                else:
                    if src[i] != "\n":
                        code[i] = " "
                        with_str[i] = " "
                    i += 1
            continue

        # Prefixed literals: raw strings (r#"..."#, br#"..."#, cr#"..."#),
        # byte/c strings (b"...", c"..."), and byte char literals (b'...')
        if ch in ("r", "b", "c") and (i == 0 or not is_ident_char(src[i - 1])):
            raw_prefix_len = 0
            if ch == "r":
                raw_prefix_len = 1
            elif i + 1 < n and src[i + 1] == "r":
                raw_prefix_len = 2

            if raw_prefix_len > 0:
                j = i + raw_prefix_len
                while j < n and src[j] == "#":
                    j += 1
                if j < n and src[j] == '"':
                    hashes = j - (i + raw_prefix_len)
                    for k in range(i, j + 1):
                        code[k] = " "
                    i = j + 1
                    while i < n:
                        if src[i] == '"':
                            end_h = i + 1
                            while (
                                end_h < n
                                and (end_h - (i + 1)) < hashes
                                and src[end_h] == "#"
                            ):
                                end_h += 1
                            if (end_h - (i + 1)) == hashes:
                                for k in range(i, end_h):
                                    code[k] = " "
                                i = end_h
                                break
                        if src[i] != "\n":
                            code[i] = " "
                        i += 1
                    continue

            if ch in ("b", "c") and i + 1 < n and src[i + 1] == '"':
                code[i] = " "
                code[i + 1] = " "
                i += 2
                while i < n:
                    if src[i] == "\\" and i + 1 < n:
                        code[i] = " "
                        if src[i + 1] != "\n":
                            code[i + 1] = " "
                        i += 2
                        continue
                    if src[i] == '"':
                        code[i] = " "
                        i += 1
                        break
                    if src[i] != "\n":
                        code[i] = " "
                    i += 1
                continue

            if ch == "b" and i + 1 < n and src[i + 1] == "'":
                code[i] = " "
                code[i + 1] = " "
                i += 2
                while i < n and src[i] != "\n":
                    if src[i] == "\\" and i + 1 < n:
                        code[i] = " "
                        if src[i + 1] != "\n":
                            code[i + 1] = " "
                        i += 2
                        continue
                    if src[i] == "'":
                        code[i] = " "
                        i += 1
                        break
                    code[i] = " "
                    i += 1
                continue

        # Standard string literal: "..."
        if ch == '"':
            code[i] = " "
            i += 1
            while i < n:
                if src[i] == "\\" and i + 1 < n:
                    code[i] = " "
                    if src[i + 1] != "\n":
                        code[i + 1] = " "
                    i += 2
                    continue
                if src[i] == '"':
                    code[i] = " "
                    i += 1
                    break
                if src[i] != "\n":
                    code[i] = " "
                i += 1
            continue

        # Char literal vs Rust lifetime ('a, 'static, '_)
        if ch == "'":
            if i + 1 < n and src[i + 1] == "\\":
                code[i] = " "
                code[i + 1] = " "
                i += 2
                if i < n and src[i] != "\n":
                    code[i] = " "
                    i += 1
                while i < n and src[i] != "\n":
                    if src[i] == "'":
                        code[i] = " "
                        i += 1
                        break
                    code[i] = " "
                    i += 1
                continue
            if i + 2 < n and src[i + 1] not in ("\n", "'") and src[i + 2] == "'":
                code[i] = " "
                code[i + 1] = " "
                code[i + 2] = " "
                i += 3
                continue

        i += 1

    return "".join(code), "".join(with_str)


def _skip_stacked_outer_attrs(code: str, idx: int) -> int:
    n = len(code)
    cur = idx
    while cur < n:
        while cur < n and code[cur].isspace():
            cur += 1
        if cur + 1 < n and code[cur] == "#" and code[cur + 1] == "[":
            cur += 2
            depth = 1
            while cur < n and depth > 0:
                if code[cur] == "[":
                    depth += 1
                elif code[cur] == "]":
                    depth -= 1
                cur += 1
            continue
        break
    return cur


def _is_semicolon_only_item(code: str, idx: int) -> bool:
    """Return True if the Rust item starting at `idx` is semicolon-terminated
    (`use`, `type`, `static`, or value `const`, even when containing `{...}`)."""
    n = len(code)
    i = idx
    while i < n:
        while i < n and code[i].isspace():
            i += 1
        m = IDENT_AT_RE.match(code, i)
        if not m:
            return False
        tok = m.group(0)
        i = m.end()
        if tok == "pub":
            j = i
            while j < n and code[j].isspace():
                j += 1
            if j < n and code[j] == "(":
                depth = 1
                j += 1
                while j < n and depth > 0:
                    if code[j] == "(":
                        depth += 1
                    elif code[j] == ")":
                        depth -= 1
                    j += 1
                i = j
            continue
        if tok in ("default", "unsafe", "async"):
            continue
        if tok in ("use", "type", "static"):
            return True
        if tok == "const":
            j = i
            while j < n and code[j].isspace():
                j += 1
            m2 = IDENT_AT_RE.match(code, j)
            if m2 and m2.group(0) in ("fn", "unsafe", "extern"):
                return False
            return True
        return False
    return False


def strip_cfg_test_items(code: str, with_str: str) -> tuple[str, str, list[str]]:
    """Blank all `#[cfg(test)]` items (brace-accurate, preserving line numbers).

    Also returns any external `#[cfg(test)] mod <name>;` submodule names declared
    in this file so their corresponding `.rs` files can be skipped as test-only.
    """
    n = len(code)
    external_test_mods: list[str] = []

    # File-level `#![cfg(test)]` at brace depth 0 makes the entire file test-only.
    for m_inner in INNER_CFG_TEST_RE.finditer(code):
        prefix = code[: m_inner.start()]
        if prefix.count("{") == prefix.count("}"):
            blank = "".join("\n" if ch == "\n" else " " for ch in code)
            return blank, blank, external_test_mods

    code_chars = list(code)
    str_chars = list(with_str)
    pos = 0

    while pos < n:
        m = OUTER_CFG_TEST_RE.search(code, pos)
        if not m:
            break

        start = m.start()
        cur = _skip_stacked_outer_attrs(code, m.end())

        # Detect external test-only submodule declarations like `#[cfg(test)] mod tests;`
        m_mod = MOD_DECL_RE.match(code, cur)
        if m_mod:
            external_test_mods.append(m_mod.group(1))

        if _is_semicolon_only_item(code, cur):
            brace_depth = 0
            paren_depth = 0
            bracket_depth = 0
            while cur < n:
                ch = code[cur]
                if ch == "{":
                    brace_depth += 1
                elif ch == "}":
                    brace_depth = max(0, brace_depth - 1)
                elif ch == "(":
                    paren_depth += 1
                elif ch == ")":
                    paren_depth = max(0, paren_depth - 1)
                elif ch == "[":
                    bracket_depth += 1
                elif ch == "]":
                    bracket_depth = max(0, bracket_depth - 1)
                elif (
                    ch == ";"
                    and brace_depth == 0
                    and paren_depth == 0
                    and bracket_depth == 0
                ):
                    cur += 1
                    break
                cur += 1
        else:
            paren_depth = 0
            bracket_depth = 0
            while cur < n:
                ch = code[cur]
                if ch == "(":
                    paren_depth += 1
                elif ch == ")":
                    paren_depth = max(0, paren_depth - 1)
                elif ch == "[":
                    bracket_depth += 1
                elif ch == "]":
                    bracket_depth = max(0, bracket_depth - 1)
                elif paren_depth == 0 and bracket_depth == 0:
                    if ch == ";":
                        cur += 1
                        break
                    if ch == "{":
                        brace_depth = 1
                        cur += 1
                        while cur < n and brace_depth > 0:
                            if code[cur] == "{":
                                brace_depth += 1
                            elif code[cur] == "}":
                                brace_depth -= 1
                            cur += 1
                        break
                cur += 1

        for k in range(start, cur):
            if code_chars[k] != "\n":
                code_chars[k] = " "
            if str_chars[k] != "\n":
                str_chars[k] = " "

        pos = cur

    return "".join(code_chars), "".join(str_chars), external_test_mods


def collect_crate_files(
    src_root: Path,
) -> tuple[list[Path], dict[Path, tuple[str, str, list[int]]]]:
    """Collect production `.rs` files under `src_root`, excluding `tests.rs`, `tests/`,
    and any external submodules declared under `#[cfg(test)] mod <name>;`."""
    all_rs = sorted(src_root.rglob("*.rs"))
    excluded_files: set[Path] = set()
    excluded_dirs: set[Path] = set()
    preprocessed: dict[Path, tuple[str, str, list[int]]] = {}

    for path in all_rs:
        rel = path.relative_to(src_root)
        if path.name == "tests.rs" or "tests" in rel.parts:
            excluded_files.add(path)
            continue

        raw = path.read_text(encoding="utf-8")
        code_lex, str_lex = strip_rust_lexical(raw)
        code_prod, str_prod, ext_test_mods = strip_cfg_test_items(code_lex, str_lex)
        preprocessed[path] = (code_prod, str_prod, build_line_starts(code_prod))

        if ext_test_mods:
            if path.name in ("mod.rs", "main.rs", "lib.rs"):
                base_dir = path.parent
            else:
                base_dir = path.parent / path.stem
            for mod_name in ext_test_mods:
                excluded_files.add(base_dir / f"{mod_name}.rs")
                excluded_dirs.add(base_dir / mod_name)

    prod_files: list[Path] = []
    for path in all_rs:
        if path in excluded_files:
            continue
        if any(
            path == d or d in path.parents
            for d in excluded_dirs
        ):
            continue
        if path in preprocessed:
            prod_files.append(path)

    return prod_files, preprocessed


def parse_main_modules(
    main_rs: Path, code_prod: str, line_starts: list[int], repo_root: Path
) -> tuple[dict[str, int], list[Diagnostic]]:
    """Parse top-level `mod <name>;` declarations in `crates/jarvisd/src/main.rs`
    and verify 100% alignment with `LAYER_MAP`."""
    rel_main = main_rs.relative_to(repo_root).as_posix()
    declared: dict[str, int] = {}

    for m in MOD_DECL_RE.finditer(code_prod):
        prefix = code_prod[: m.start()]
        if prefix.count("{") != prefix.count("}"):
            continue
        mod_name = m.group(1)
        declared[mod_name] = offset_to_line(line_starts, m.start(1))

    diagnostics: list[Diagnostic] = []
    for mod_name in sorted(declared):
        if mod_name not in LAYER_MAP:
            diagnostics.append(
                Diagnostic(
                    rel_main,
                    declared[mod_name],
                    f"unlisted top-level module `{mod_name}` is missing from LAYER_MAP",
                )
            )
    for mod_name in sorted(LAYER_MAP):
        if mod_name not in declared:
            diagnostics.append(
                Diagnostic(
                    rel_main,
                    1,
                    f"LAYER_MAP entry `{mod_name}` (L{LAYER_MAP[mod_name]}) has no `mod {mod_name};` declaration in main.rs",
                )
            )

    return declared, diagnostics


def owner_module_for_file(jarvisd_src: Path, file_path: Path) -> str | None:
    rel = file_path.relative_to(jarvisd_src)
    if rel == Path("main.rs"):
        return None
    if len(rel.parts) == 1:
        return rel.stem
    return rel.parts[0]


def extract_crate_edges(
    src_mod: str,
    rel_file: str,
    code_prod: str,
    line_starts: list[int],
    known_modules: set[str],
) -> list[ModuleEdge]:
    """Extract all single-line and multi-line `crate::<mod>` and `crate::{...}` references."""
    edges: list[ModuleEdge] = []
    seen_on_line: set[tuple[str, int]] = set()

    def record(dst_mod: str, offset: int) -> None:
        if dst_mod == src_mod or dst_mod not in known_modules:
            return
        line_no = offset_to_line(line_starts, offset)
        key = (dst_mod, line_no)
        if key not in seen_on_line:
            seen_on_line.add(key)
            edges.append(ModuleEdge(src=src_mod, dst=dst_mod, file=rel_file, line=line_no))

    # 1. Grouped `crate::{ a::X, b::{Y, Z}, c }` (single-line or multi-line)
    n = len(code_prod)
    for m in CRATE_GROUP_RE.finditer(code_prod):
        i = m.end()  # index right after '{'
        depth = 1
        seg_start = i
        while i < n and depth > 0:
            ch = code_prod[i]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    segment = code_prod[seg_start:i]
                    m_id = IDENT_RE.search(segment)
                    if m_id and m_id.group(0) != "self":
                        record(m_id.group(0), seg_start + m_id.start())
                    break
            elif ch == "," and depth == 1:
                segment = code_prod[seg_start:i]
                m_id = IDENT_RE.search(segment)
                if m_id and m_id.group(0) != "self":
                    record(m_id.group(0), seg_start + m_id.start())
                seg_start = i + 1
            i += 1

    # 2. Direct `crate::<mod>...` imports & qualified paths (single-line or multi-line)
    for m in CRATE_MOD_RE.finditer(code_prod):
        record(m.group(1), m.start(1))

    return edges


def tarjan_scc_cycles(nodes: Iterable[str], adj: dict[str, set[str]]) -> list[list[str]]:
    """Return all strongly connected components with size > 1 (cycles)."""
    index_counter = 0
    indices: dict[str, int] = {}
    lowlink: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    cycles: list[list[str]] = []

    def strongconnect(v: str) -> None:
        nonlocal index_counter
        indices[v] = index_counter
        lowlink[v] = index_counter
        index_counter += 1
        stack.append(v)
        on_stack.add(v)

        for w in sorted(adj.get(v, ())):
            if w not in indices:
                strongconnect(w)
                if lowlink[w] < lowlink[v]:
                    lowlink[v] = lowlink[w]
            elif w in on_stack:
                if indices[w] < lowlink[v]:
                    lowlink[v] = indices[w]

        if lowlink[v] == indices[v]:
            component: list[str] = []
            while True:
                w = stack.pop()
                on_stack.remove(w)
                component.append(w)
                if w == v:
                    break
            if len(component) > 1:
                cycles.append(sorted(component))

    for node in sorted(nodes):
        if node not in indices:
            strongconnect(node)

    return sorted(cycles)


def check_policy_purity(
    jarvisd_src: Path,
    prod_files: list[Path],
    preprocessed: dict[Path, tuple[str, str, list[int]]],
    repo_root: Path,
) -> list[Diagnostic]:
    """Rule 6: 0 reqwest / Slack / Telegram HTTP calls in policy/ (enforces F-06)."""
    diagnostics: list[Diagnostic] = []
    policy_dir = jarvisd_src / "policy"

    for path in prod_files:
        if path != jarvisd_src / "policy.rs" and policy_dir not in path.parents:
            continue
        code_prod, str_prod, line_starts = preprocessed[path]
        rel_file = path.relative_to(repo_root).as_posix()
        seen: set[tuple[int, str]] = set()

        for pattern, reason in POLICY_FORBIDDEN_CODE_PATTERNS:
            for m in pattern.finditer(code_prod):
                line_no = offset_to_line(line_starts, m.start())
                key = (line_no, reason)
                if key not in seen:
                    seen.add(key)
                    diagnostics.append(
                        Diagnostic(rel_file, line_no, f"{reason} (`{m.group(0)}`)")
                    )

        for pattern, reason in POLICY_FORBIDDEN_STRING_PATTERNS:
            for m in pattern.finditer(str_prod):
                line_no = offset_to_line(line_starts, m.start())
                key = (line_no, reason)
                if key not in seen:
                    seen.add(key)
                    diagnostics.append(
                        Diagnostic(rel_file, line_no, f"{reason} (`{m.group(0)}`)")
                    )

    diagnostics.sort(key=lambda d: (d.file, d.line, d.message))
    return diagnostics


def check_production_unwraps(
    prod_files: list[Path],
    preprocessed: dict[Path, tuple[str, str, list[int]]],
    repo_root: Path,
) -> list[Diagnostic]:
    """Rule 7: 0 production `.unwrap()` calls in crates/jarvisd/src and crates/jarvis-core/src."""
    diagnostics: list[Diagnostic] = []
    for path in prod_files:
        code_prod, _, line_starts = preprocessed[path]
        rel_file = path.relative_to(repo_root).as_posix()
        for m in UNWRAP_CALL_RE.finditer(code_prod):
            line_no = offset_to_line(line_starts, m.start())
            diagnostics.append(
                Diagnostic(rel_file, line_no, "forbidden production `.unwrap()` call")
            )
    return diagnostics


def check_mutable_oncelock_statics(
    jarvisd_src: Path,
    prod_files: list[Path],
    preprocessed: dict[Path, tuple[str, str, list[int]]],
    repo_root: Path,
) -> list[Diagnostic]:
    """Rule 8: 0 mutable `OnceLock` statics in crates/jarvisd/src outside redact.rs."""
    diagnostics: list[Diagnostic] = []

    for path in prod_files:
        if path.relative_to(jarvisd_src) == Path("redact.rs"):
            continue
        code_prod, _, line_starts = preprocessed[path]
        rel_file = path.relative_to(repo_root).as_posix()
        n = len(code_prod)

        for m in STATIC_DECL_RE.finditer(code_prod):
            is_mut = bool(m.group(1))
            static_name = m.group(2)
            # Extract type annotation between `:` and top-level `=` or `;`
            cur = m.end()
            angle_depth = 0
            paren_depth = 0
            bracket_depth = 0
            brace_depth = 0
            while cur < n:
                ch = code_prod[cur]
                if ch == "<":
                    angle_depth += 1
                elif ch == ">":
                    # Avoid decrementing on `->` arrow (not valid in angle balance)
                    if cur == 0 or code_prod[cur - 1] != "-":
                        angle_depth = max(0, angle_depth - 1)
                elif ch == "(":
                    paren_depth += 1
                elif ch == ")":
                    paren_depth = max(0, paren_depth - 1)
                elif ch == "[":
                    bracket_depth += 1
                elif ch == "]":
                    bracket_depth = max(0, bracket_depth - 1)
                elif ch == "{":
                    brace_depth += 1
                elif ch == "}":
                    brace_depth = max(0, brace_depth - 1)
                elif (
                    ch in ("=", ";")
                    and angle_depth == 0
                    and paren_depth == 0
                    and bracket_depth == 0
                    and brace_depth == 0
                ):
                    break
                cur += 1

            type_slice = code_prod[m.end() : cur]
            if ONCELOCK_RE.search(type_slice) and (
                is_mut or MUTABLE_CONTAINER_RE.search(type_slice)
            ):
                line_no = offset_to_line(line_starts, m.start())
                diagnostics.append(
                    Diagnostic(
                        rel_file,
                        line_no,
                        f"forbidden mutable `OnceLock` static `{static_name}` outside redact.rs",
                    )
                )

    return diagnostics


def check_agent_frontmatter(repo_root: Path) -> tuple[int, list[Diagnostic]]:
    """Rule 9: 0 `permission_mode:` lines in `agents/*/AGENT.md` frontmatter (R-04b)."""
    agents_dir = repo_root / "agents"
    agent_files = sorted(agents_dir.glob("*/AGENT.md")) if agents_dir.is_dir() else []
    diagnostics: list[Diagnostic] = []

    for path in agent_files:
        rel_file = path.relative_to(repo_root).as_posix()
        raw = path.read_text(encoding="utf-8")
        if raw.startswith("\ufeff"):
            raw = raw[1:]
        lines = raw.splitlines()

        idx = 0
        while idx < len(lines) and not lines[idx].strip():
            idx += 1
        if idx >= len(lines) or lines[idx].strip() != "---":
            continue

        idx += 1
        while idx < len(lines):
            line = lines[idx]
            stripped = line.strip()
            if stripped in ("---", "..."):
                break
            if not stripped.startswith("#") and PERMISSION_MODE_LINE_RE.match(line):
                diagnostics.append(
                    Diagnostic(
                        rel_file,
                        idx + 1,
                        "forbidden `permission_mode:` in AGENT.md frontmatter (use `autonomy_tier` instead)",
                    )
                )
            idx += 1

    return len(agent_files), diagnostics


def run_audit(repo_root: Path) -> int:
    jarvisd_src = repo_root / "crates" / "jarvisd" / "src"
    jarvis_core_src = repo_root / "crates" / "jarvis-core" / "src"
    main_rs = jarvisd_src / "main.rs"

    if not main_rs.is_file():
        print(f"ERROR: expected {main_rs} to exist", file=sys.stderr)
        return 1

    jarvisd_prod_files, jarvisd_pre = collect_crate_files(jarvisd_src)
    core_prod_files, core_pre = (
        collect_crate_files(jarvis_core_src)
        if jarvis_core_src.is_dir()
        else ([], {})
    )

    main_code, _, main_line_starts = jarvisd_pre[main_rs]
    declared_mods, layer_map_diags = parse_main_modules(
        main_rs, main_code, main_line_starts, repo_root
    )
    known_modules = set(LAYER_MAP.keys()) | set(declared_mods.keys())

    # Collect all production crate::<mod> inter-module edges
    all_edges: list[ModuleEdge] = []
    adj: dict[str, set[str]] = defaultdict(set)
    edge_locations: dict[tuple[str, str], list[ModuleEdge]] = defaultdict(list)

    for path in jarvisd_prod_files:
        src_mod = owner_module_for_file(jarvisd_src, path)
        if src_mod is None:
            continue
        code_prod, _, line_starts = jarvisd_pre[path]
        rel_file = path.relative_to(repo_root).as_posix()
        file_edges = extract_crate_edges(
            src_mod, rel_file, code_prod, line_starts, known_modules
        )
        all_edges.extend(file_edges)
        for edge in file_edges:
            if edge.src in LAYER_MAP and edge.dst in LAYER_MAP:
                adj[edge.src].add(edge.dst)
                edge_locations[(edge.src, edge.dst)].append(edge)

    unique_edge_count = sum(len(targets) for targets in adj.values())

    # Rule 1: 0 upward layer edges (src_layer < dst_layer)
    upward_diags: list[Diagnostic] = []
    for edge in all_edges:
        if edge.src in LAYER_MAP and edge.dst in LAYER_MAP:
            src_layer = LAYER_MAP[edge.src]
            dst_layer = LAYER_MAP[edge.dst]
            if src_layer < dst_layer:
                upward_diags.append(
                    Diagnostic(
                        edge.file,
                        edge.line,
                        f"upward layer edge `{edge.src}` (L{src_layer}) -> `{edge.dst}` (L{dst_layer})",
                    )
                )

    # Rule 2: 0 Tarjan SCC cycles (SCC size > 1)
    cycle_diags: list[Diagnostic] = []
    cycles = tarjan_scc_cycles(LAYER_MAP.keys(), adj)
    for scc in cycles:
        scc_set = set(scc)
        cycle_str = " <-> ".join(scc)
        reported_for_scc = False
        for src in scc:
            for dst in sorted(adj.get(src, ())):
                if dst in scc_set:
                    sample = edge_locations[(src, dst)][0]
                    cycle_diags.append(
                        Diagnostic(
                            sample.file,
                            sample.line,
                            f"SCC cycle [{cycle_str}] includes edge `{src}` -> `{dst}`",
                        )
                    )
                    reported_for_scc = True
        if not reported_for_scc:
            cycle_diags.append(
                Diagnostic("crates/jarvisd/src/main.rs", 1, f"SCC cycle [{cycle_str}]")
            )

    # Rule 3: 0 notifications -> api edges (R-02 L6 cohesion)
    notif_api_diags = [
        Diagnostic(
            e.file,
            e.line,
            "forbidden L6 edge `notifications` -> `api` (use `crate::relay_transport` instead)",
        )
        for e in all_edges
        if e.src == "notifications" and e.dst == "api"
    ]

    # Rule 4: 0 workforce -> db concrete imports (R-05 L1 WorkforceStatsPort)
    workforce_db_diags = [
        Diagnostic(
            e.file,
            e.line,
            "forbidden concrete import `workforce` -> `db` (use `WorkforceStatsPort` instead)",
        )
        for e in all_edges
        if e.src == "workforce" and e.dst == "db"
    ]

    # Rule 5: 0 continuity -> {bus, wiki, providers} concrete imports (R-05 L2 ports)
    continuity_port_diags = [
        Diagnostic(
            e.file,
            e.line,
            f"forbidden concrete import `continuity` -> `{e.dst}` (use `continuity::ports` trait instead)",
        )
        for e in all_edges
        if e.src == "continuity" and e.dst in CONTINUITY_FORBIDDEN_CONCRETE_IMPORTS
    ]

    # Rule 6: 0 reqwest / Slack / Telegram HTTP calls in policy/ (F-06)
    policy_http_diags = check_policy_purity(
        jarvisd_src, jarvisd_prod_files, jarvisd_pre, repo_root
    )

    # Rule 7: 0 production .unwrap() calls in jarvisd and jarvis-core
    unwrap_diags = check_production_unwraps(
        jarvisd_prod_files, jarvisd_pre, repo_root
    ) + check_production_unwraps(core_prod_files, core_pre, repo_root)

    # Rule 8: 0 mutable OnceLock statics in crates/jarvisd/src outside redact.rs
    oncelock_diags = check_mutable_oncelock_statics(
        jarvisd_src, jarvisd_prod_files, jarvisd_pre, repo_root
    )

    # Rule 9: 0 permission_mode: lines in agents/*/AGENT.md frontmatter (R-04b)
    agent_count, agent_frontmatter_diags = check_agent_frontmatter(repo_root)

    checks: list[CheckResult] = [
        CheckResult("0. Module LAYER_MAP coverage (main.rs)", layer_map_diags),
        CheckResult("1. Upward layer edges (src_layer < dst_layer)", upward_diags),
        CheckResult("2. Tarjan SCC cycles (SCC size > 1)", cycle_diags),
        CheckResult("3. L6 cohesion: no notifications -> api edges", notif_api_diags),
        CheckResult("4. L1 port boundary: no workforce -> db imports", workforce_db_diags),
        CheckResult(
            "5. L2 port boundary: no continuity -> {bus,wiki,providers}",
            continuity_port_diags,
        ),
        CheckResult(
            "6. L2 purity: no reqwest/Slack/Telegram HTTP in policy/",
            policy_http_diags,
        ),
        CheckResult(
            "7. Panic hygiene: no production .unwrap() calls",
            unwrap_diags,
        ),
        CheckResult(
            "8. State isolation: no mutable OnceLock statics (!redact)",
            oncelock_diags,
        ),
        CheckResult(
            "9. Agent SSOT: no permission_mode: in AGENT.md frontmatter",
            agent_frontmatter_diags,
        ),
    ]

    total_violations = sum(len(c.diagnostics) for c in checks)
    total_prod_files = len(jarvisd_prod_files) + len(core_prod_files)

    print("Jarvis 7-Layer Architecture Compliance Gate")
    print("=" * 78)
    print(
        f"Modules: {len(declared_mods)}/{len(LAYER_MAP)} mapped | "
        f"Prod files: {total_prod_files} (jarvisd: {len(jarvisd_prod_files)}, "
        f"jarvis-core: {len(core_prod_files)}) | "
        f"Directed edges: {unique_edge_count} | Agents: {agent_count}"
    )
    print()
    print(f"{'Check':<60} {'Violations':>10}  {'Status':>6}")
    print("-" * 78)
    for check in checks:
        status = "PASS" if check.passed else "FAIL"
        print(f"{check.label:<60} {len(check.diagnostics):>10}  {status:>6}")
    print("-" * 78)

    if total_violations == 0:
        print(f"Result: PASS (0 violations across {len(checks)} checks)")
        return 0

    failed_count = sum(1 for c in checks if not c.passed)
    print(
        f"Result: FAIL ({total_violations} violation(s) across {failed_count}/{len(checks)} checks)"
    )
    print()
    print("Diagnostics:")
    for check in checks:
        if check.passed:
            continue
        print(f"\n[{check.label}] ({len(check.diagnostics)} violation(s))")
        for diag in check.diagnostics:
            print(f"  - {diag.format()}")

    return 1


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Enforce Jarvis's 7-layer architecture compliance rules."
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Path to the Jarvis repository root (default: auto-detected).",
    )
    args = parser.parse_args()
    return run_audit(args.repo_root.resolve())


if __name__ == "__main__":
    sys.exit(main())
