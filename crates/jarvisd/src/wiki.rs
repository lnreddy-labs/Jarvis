use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

const DEFAULT_SCHEMA_MD: &str = r#"# Jarvis Personal Knowledge Base Schema (LLM Wiki)

This folder is the user's persistent, interlinked Markdown **Personal Knowledge Base** inspired by the LLM Wiki pattern. Unlike ephemeral chat history or chunked RAG, knowledge here is **compiled and compounded** into clean, cross-linked Markdown pages.

## Three-Layer Layout

1. **`raw/` (Immutable Raw Sources)**
   - Clipped articles, notes, meeting transcripts, specs, and logs dropped in by the user.
   - **Strictly read-only for agents**: never edit or delete files in `raw/`. Treat them as ground truth.
2. **`wiki/` (Living LLM-Maintained Wiki)**
   - Structured, interlinked Markdown pages organized by category folders:
     - `wiki/concepts/` — mental models, architectures, reusable knowledge
     - `wiki/entities/` — people, teams, tools, repos, services
     - `wiki/projects/` — active projects, goals, decisions, architecture notes
     - `wiki/preferences/` — user preferences, workflows, standing conventions
     - `wiki/syntheses/` — deep answers and cross-source analyses worth keeping
   - Cross-link related pages using Obsidian-style `[[wikilinks]]` (e.g., `[[projects/jarvis]]` or `[[jarvis]]`).
   - Keep frontmatter concise:
     ```yaml
     ---
     title: Page Title
     summary: One-line summary for index.md
     tags: [tag1, tag2]
     updated: 2026-01-01
     ---
     ```
3. **`index.md` & `log.md`**
   - **`index.md`**: Master catalog listing every wiki page with a link and one-line summary. Read this first when answering questions.
   - **`log.md`**: Append-only chronological ledger of ingests, updates, queries filed back, and lints (`## [YYYY-MM-DD HH:MM UTC] <op> | <title>`).

## Core Operations

- **Ingest**: Read a new source in `raw/`, create or update relevant `wiki/` pages, add `[[wikilinks]]`, note any contradictions against existing pages, refresh `index.md`, and append an entry to `log.md`.
- **Query**: Read `index.md` first, inspect relevant `wiki/` pages, synthesize a cited answer, and offer to file valuable syntheses into `wiki/syntheses/`.
- **Lint**: Check for broken `[[wikilinks]]`, orphan pages, stale or contradictory claims, and uncompiled `raw/` sources; fix issues and log the lint pass in `log.md`.
"#;

const DEFAULT_OVERVIEW_MD: &str = r#"---
title: Personal Knowledge Base Overview
summary: Entry point to your Jarvis LLM Wiki — explains how raw sources compile into interlinked wiki pages.
tags: [meta, overview]
---

# Personal Knowledge Base Overview

Welcome to your **Jarvis Personal Knowledge Base**. Instead of embedding text chunks into a black-box vector store, Jarvis compiles your notes, preferences, projects, and raw sources into a living, human-readable Markdown wiki.

## How It Works

1. **Drop raw sources into `raw/`**: Use **+ Ingest Source** for articles, meeting notes, specs, or links. Raw sources stay immutable.
2. **Compile with Jarvis**: Jarvis reads the raw source, creates or updates concept/project/entity pages in `wiki/`, links them with `[[wikilinks]]`, updates `index.md`, and logs the change in `log.md`.
3. **Compound over time**: Every conversation with Jarvis can read `index.md` and `wiki/` pages directly—and you can browse, edit, search, or **Lint** the wiki right here (or open `./data/knowledge` in Obsidian).

## Suggested Starting Pages

- `[[preferences/work-style]]` — Your communication style, tech stack, and recurring preferences
- `[[projects/active-projects]]` — Current repos, milestones, and key decisions
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiLinkRef {
    pub raw_target: String,
    pub display: String,
    pub resolved_path: Option<String>,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiBacklink {
    pub path: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPageSummary {
    pub path: String,       // e.g. "wiki/concepts/mcp.md" or "raw/2026-12-19-notes.md"
    pub layer: String,      // "wiki" | "raw" | "meta"
    pub slug: String,       // e.g. "concepts/mcp"
    pub title: String,
    pub category: String,   // e.g. "concepts", "entities", "projects", "preferences", "raw", "meta"
    pub summary: String,
    pub tags: Vec<String>,
    pub source: Option<String>,
    pub outbound_links: Vec<WikiLinkRef>,
    pub backlink_count: usize,
    pub word_count: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPageDetail {
    pub path: String,
    pub layer: String,
    pub slug: String,
    pub title: String,
    pub category: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub source: Option<String>,
    pub content: String,
    pub readonly: bool,
    pub outbound_links: Vec<WikiLinkRef>,
    pub backlinks: Vec<WikiBacklink>,
    pub word_count: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiStats {
    pub wiki_count: usize,
    pub raw_count: usize,
    pub total_words: usize,
    pub link_count: usize,
    pub orphan_count: usize,
    pub broken_link_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiOverview {
    pub root_dir: String,
    pub stats: WikiStats,
    pub wiki_pages: Vec<WikiPageSummary>,
    pub raw_sources: Vec<WikiPageSummary>,
    pub index_md: String,
    pub log_md: String,
    pub schema_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchHit {
    pub path: String,
    pub layer: String,
    pub title: String,
    pub category: String,
    pub summary: String,
    pub score: f32,
    pub excerpt: String,
    pub matched_terms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiBrokenLink {
    pub source_path: String,
    pub source_title: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiLintReport {
    pub checked_at: String,
    pub total_wiki_pages: usize,
    pub total_raw_sources: usize,
    pub broken_links: Vec<WikiBrokenLink>,
    pub orphan_pages: Vec<WikiBacklink>,
    pub stub_pages: Vec<WikiBacklink>,
    pub uncompiled_raw_sources: Vec<WikiBacklink>,
    pub healthy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WikiTrashEntry {
    pub trash_id: String,
    pub original_path: String,
    pub title: String,
    pub deleted_at: String,
    pub trash_path: String,
}

pub struct KnowledgeBase {
    root_dir: PathBuf,
}

impl KnowledgeBase {
    pub fn open(root_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(root_dir.join("raw")).with_context(|| {
            format!("failed to create knowledge raw dir at {}", root_dir.display())
        })?;
        fs::create_dir_all(root_dir.join("wiki")).with_context(|| {
            format!("failed to create knowledge wiki dir at {}", root_dir.display())
        })?;
        fs::create_dir_all(root_dir.join("wiki").join("playbooks")).with_context(|| {
            format!(
                "failed to create knowledge playbooks dir at {}",
                root_dir.display()
            )
        })?;

        let kb = Self { root_dir };

        let schema_path = kb.root_dir.join("SCHEMA.md");
        if !schema_path.exists() {
            fs::write(&schema_path, DEFAULT_SCHEMA_MD)?;
        }

        let log_path = kb.root_dir.join("log.md");
        if !log_path.exists() {
            let now = Utc::now().format("%Y-%m-%d %H:%M UTC");
            let initial_log = format!(
                "# Knowledge Base Activity Log\n\nChronological append-only record of ingests, wiki edits, queries, and lint checks.\n\n## [{now}] init | Knowledge base initialized\n- Created `SCHEMA.md`, `index.md`, `log.md`, `raw/`, and `wiki/`.\n"
            );
            fs::write(&log_path, initial_log)?;
        }

        // Seed starter overview page only if wiki/ has no markdown files yet
        let existing_wiki = collect_md_files(&kb.root_dir.join("wiki"));
        if existing_wiki.is_empty() {
            fs::write(kb.root_dir.join("wiki").join("overview.md"), DEFAULT_OVERVIEW_MD)?;
        }

        let index_path = kb.root_dir.join("index.md");
        if !index_path.exists() {
            let _ = kb.rebuild_index();
        }

        Ok(kb)
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn root_dir_display(&self) -> String {
        let canon = fs::canonicalize(&self.root_dir).unwrap_or_else(|_| self.root_dir.clone());
        let s = canon.to_string_lossy().to_string();
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    }

    pub fn overview(&self) -> Result<WikiOverview> {
        let (wiki_pages, raw_sources, broken_links, orphans) = self.scan_all()?;
        let total_words: usize = wiki_pages
            .iter()
            .chain(raw_sources.iter())
            .map(|p| p.word_count)
            .sum();
        let link_count: usize = wiki_pages.iter().map(|p| p.outbound_links.len()).sum();

        let index_md = fs::read_to_string(self.root_dir.join("index.md")).unwrap_or_default();
        let log_md = fs::read_to_string(self.root_dir.join("log.md")).unwrap_or_default();
        let schema_md = fs::read_to_string(self.root_dir.join("SCHEMA.md")).unwrap_or_default();

        Ok(WikiOverview {
            root_dir: self.root_dir_display(),
            stats: WikiStats {
                wiki_count: wiki_pages.len(),
                raw_count: raw_sources.len(),
                total_words,
                link_count,
                orphan_count: orphans.len(),
                broken_link_count: broken_links.len(),
            },
            wiki_pages,
            raw_sources,
            index_md,
            log_md,
            schema_md,
        })
    }

    pub fn read_page(&self, rel_path: &str) -> Result<WikiPageDetail> {
        let clean = normalize_rel_path(rel_path)?;
        let abs = self.resolve_safe(&clean)?;
        if !abs.is_file() {
            return Err(anyhow!("knowledge page `{clean}` not found"));
        }

        let content = fs::read_to_string(&abs)
            .with_context(|| format!("failed to read knowledge page `{clean}`"))?;
        let updated_at = file_updated_iso(&abs);
        let parsed = parse_markdown_meta(&clean, &content);
        let layer = layer_for_path(&clean);
        let readonly = layer == "raw" || clean == "log.md";

        let (wiki_pages, _, _, _) = self.scan_all()?;
        let lookup = build_slug_lookup(&wiki_pages);
        let raw_links = extract_wikilinks(&content);
        let outbound_links: Vec<WikiLinkRef> = raw_links
            .into_iter()
            .map(|(target, display)| {
                let resolved = resolve_wikilink(&target, &lookup);
                WikiLinkRef {
                    raw_target: target,
                    display,
                    exists: resolved.is_some(),
                    resolved_path: resolved,
                }
            })
            .collect();

        let mut backlinks = Vec::new();
        for page in &wiki_pages {
            if page.path == clean {
                continue;
            }
            if page
                .outbound_links
                .iter()
                .any(|l| l.resolved_path.as_deref() == Some(clean.as_str()))
            {
                backlinks.push(WikiBacklink {
                    path: page.path.clone(),
                    title: page.title.clone(),
                });
            }
        }

        Ok(WikiPageDetail {
            path: clean.clone(),
            layer: layer.to_string(),
            slug: slug_for_path(&clean),
            title: parsed.title,
            category: category_for_path(&clean, parsed.category.as_deref()),
            summary: parsed.summary,
            tags: parsed.tags,
            source: parsed.source,
            word_count: count_words(&content),
            content,
            readonly,
            outbound_links,
            backlinks,
            updated_at,
        })
    }

    pub fn write_wiki_page(
        &self,
        rel_path: &str,
        content: &str,
        log_note: Option<&str>,
    ) -> Result<WikiPageDetail> {
        let mut clean = normalize_rel_path(rel_path)?;
        if clean.starts_with("raw/") {
            return Err(anyhow!(
                "files in `raw/` are immutable ground-truth sources; use Ingest Source to add new raw files"
            ));
        }
        if clean == "log.md" || clean == "index.md" {
            return Err(anyhow!(
                "`{clean}` is maintained automatically; edit pages under `wiki/` or `SCHEMA.md`"
            ));
        }
        if clean != "SCHEMA.md" {
            if !clean.starts_with("wiki/") {
                clean = format!("wiki/{clean}");
            }
            if !clean.ends_with(".md") {
                clean.push_str(".md");
            }
        }

        let abs = self.resolve_safe(&clean)?;
        let existed = abs.exists();
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&abs, content)?;

        if clean.starts_with("wiki/") {
            let _ = self.rebuild_index();
            let parsed = parse_markdown_meta(&clean, content);
            let op = if existed { "update" } else { "create" };
            let note = log_note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(" — {s}"))
                .unwrap_or_default();
            let _ = self.append_log(
                op,
                &parsed.title,
                &format!("Saved `{clean}`{note}."),
            );
        } else {
            let _ = self.append_log("schema", "SCHEMA.md", "Updated wiki schema conventions.");
        }

        self.read_page(&clean)
    }

    pub fn ingest_raw_source(
        &self,
        title: &str,
        source: Option<&str>,
        content: &str,
    ) -> Result<WikiPageDetail> {
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(anyhow!("raw source title is required"));
        }
        if content.trim().is_empty() {
            return Err(anyhow!("raw source content is required"));
        }

        let date_prefix = Utc::now().format("%Y-%m-%d").to_string();
        let base_slug = slugify(clean_title);
        let mut candidate = format!("raw/{date_prefix}-{base_slug}.md");
        let mut counter = 2usize;
        while self.root_dir.join(&candidate).exists() {
            candidate = format!("raw/{date_prefix}-{base_slug}-{counter}.md");
            counter += 1;
        }

        let now_iso = Utc::now().to_rfc3339();
        let src_line = source
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("source: \"{}\"\n", s.replace('"', "'")))
            .unwrap_or_default();

        let full_md = format!(
            "---\ntitle: \"{}\"\n{}ingested_at: \"{}\"\n---\n\n# {}\n\n{}\n",
            clean_title.replace('"', "'"),
            src_line,
            now_iso,
            clean_title,
            content.trim()
        );

        let abs = self.resolve_safe(&candidate)?;
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&abs, &full_md)?;

        let _ = self.rebuild_index();
        let src_detail = source
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" (source: {s})"))
            .unwrap_or_default();
        let _ = self.append_log(
            "ingest",
            clean_title,
            &format!("Added immutable raw source `{candidate}`{src_detail}."),
        );

        self.read_page(&candidate)
    }

    /// Idempotently archive an automation/swarm digest into `raw/YYYY-MM-DD-<slug>.md` so Jarvis
    /// compounds daily briefings and completed swarm outcomes into long-term memory.
    ///
    /// The slug is derived from `slug_prefix`; if a file with the identical dated slug already
    /// exists, nothing is written and the existing relative path is returned.
    pub fn archive_digest_to_raw(
        &self,
        slug_prefix: &str,
        title: &str,
        source_label: &str,
        content: &str,
    ) -> Result<String> {
        let body = content.trim();
        if body.is_empty() {
            return Err(anyhow!("archive digest content is required"));
        }
        let clean_title = {
            let t = title.trim();
            if t.is_empty() {
                slug_prefix.trim()
            } else {
                t
            }
        };
        let date_prefix = Utc::now().format("%Y-%m-%d").to_string();
        let slug = slugify(slug_prefix);
        let rel = format!("raw/{date_prefix}-{slug}.md");
        let abs = self.resolve_safe(&rel)?;
        if abs.exists() {
            return Ok(rel);
        }
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)?;
        }

        let now_iso = Utc::now().to_rfc3339();
        let source_clean = source_label.trim().replace('"', "'");
        let src_line = if source_clean.is_empty() {
            String::new()
        } else {
            format!("source: \"{source_clean}\"\n")
        };
        let full_md = format!(
            "---\ntitle: \"{}\"\n{}tags: [archive, {}]\narchived_at: \"{}\"\n---\n\n# {}\n\n{}\n",
            clean_title.replace('"', "'"),
            src_line,
            slug,
            now_iso,
            clean_title,
            body
        );
        fs::write(&abs, &full_md)?;

        let _ = self.rebuild_index();
        let src_detail = if source_clean.is_empty() {
            String::new()
        } else {
            format!(" (source: {source_clean})")
        };
        let _ = self.append_log(
            "archive",
            clean_title,
            &format!("Archived digest into immutable raw source `{rel}`{src_detail}."),
        );
        Ok(rel)
    }

    /// Soft-delete a Knowledge Base page by moving it into `.trash/<trash_id>/page.md`
    /// with a `meta.json` record so deletions are always recoverable via `restore_page`.
    pub fn delete_page(&self, rel_path: &str) -> Result<Option<WikiTrashEntry>> {
        let mut clean = normalize_rel_path(rel_path)?;
        let lower = clean.to_ascii_lowercase();
        if matches!(lower.as_str(), "schema.md" | "index.md" | "log.md")
            || lower == ".trash"
            || lower.starts_with(".trash/")
        {
            return Err(anyhow!("cannot delete core knowledge base file `{clean}`"));
        }

        let mut abs = self.resolve_safe(&clean)?;
        if !abs.is_file() && !lower.starts_with("wiki/") && !lower.starts_with("raw/") {
            let mut wiki_candidate = format!("wiki/{clean}");
            if !wiki_candidate.ends_with(".md") {
                wiki_candidate.push_str(".md");
            }
            if let Ok(candidate_abs) = self.resolve_safe(&wiki_candidate) {
                if candidate_abs.is_file() {
                    clean = wiki_candidate;
                    abs = candidate_abs;
                }
            }
        }
        if !abs.is_file() {
            return Ok(None);
        }

        let raw_content = fs::read_to_string(&abs).unwrap_or_default();
        let meta = parse_markdown_meta(&clean, &raw_content);
        let now = Utc::now();
        let id_suffix: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        let trash_id = format!("{}-{id_suffix}", now.format("%Y%m%d-%H%M%S"));
        let entry_dir = self.root_dir.join(".trash").join(&trash_id);
        fs::create_dir_all(&entry_dir)?;

        let dst_page = entry_dir.join("page.md");
        if fs::rename(&abs, &dst_page).is_err() {
            fs::copy(&abs, &dst_page)?;
            fs::remove_file(&abs)?;
        }

        let entry = WikiTrashEntry {
            trash_id: trash_id.clone(),
            original_path: clean.clone(),
            title: meta.title,
            deleted_at: now.to_rfc3339(),
            trash_path: format!(".trash/{trash_id}/page.md"),
        };
        let meta_json = serde_json::to_string_pretty(&entry)?;
        fs::write(entry_dir.join("meta.json"), meta_json)?;

        let _ = self.rebuild_index();
        let _ = self.append_log(
            "delete",
            &clean,
            &format!("Moved `{clean}` to trash (`{trash_id}`). Recoverable via restore."),
        );
        Ok(Some(entry))
    }

    /// List all recoverable deleted Knowledge Base pages in `.trash/`, newest first.
    pub fn list_deleted_pages(&self) -> Result<Vec<WikiTrashEntry>> {
        let trash_dir = self.root_dir.join(".trash");
        if !trash_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for dir_entry in fs::read_dir(&trash_dir)?.flatten() {
            let path = dir_entry.path();
            if !path.is_dir() {
                continue;
            }
            let meta_path = path.join("meta.json");
            let page_path = path.join("page.md");
            if !meta_path.is_file() || !page_path.is_file() {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&meta_path) {
                if let Ok(entry) = serde_json::from_str::<WikiTrashEntry>(&raw) {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
        Ok(entries)
    }

    /// Look up a trash entry by exact `trash_id` or most recent matching `original_path`.
    pub fn find_deleted_page(&self, trash_id_or_path: &str) -> Result<Option<WikiTrashEntry>> {
        let needle = trash_id_or_path.trim();
        if needle.is_empty() || needle.contains("..") || needle.contains('\0') {
            return Err(anyhow!("invalid trash identifier or path `{trash_id_or_path}`"));
        }
        let entries = self.list_deleted_pages()?;
        if let Some(found) = entries.iter().find(|e| e.trash_id == needle) {
            return Ok(Some(found.clone()));
        }
        let norm_needle = needle
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        let wiki_needle = if norm_needle.starts_with("wiki/") || norm_needle.starts_with("raw/") {
            norm_needle.clone()
        } else if norm_needle.ends_with(".md") {
            format!("wiki/{norm_needle}")
        } else {
            format!("wiki/{norm_needle}.md")
        };
        Ok(entries
            .into_iter()
            .find(|e| {
                let orig = e.original_path.to_ascii_lowercase();
                orig == norm_needle || orig == wiki_needle
            }))
    }

    /// Restore a soft-deleted Knowledge Base page from `.trash/` back to its original path.
    pub fn restore_page(&self, trash_id_or_path: &str, overwrite: bool) -> Result<WikiPageDetail> {
        let entry = self
            .find_deleted_page(trash_id_or_path)?
            .ok_or_else(|| anyhow!("no deleted knowledge base page found matching `{trash_id_or_path}`"))?;
        let clean = normalize_rel_path(&entry.original_path)?;
        let dst = self.resolve_safe(&clean)?;
        if dst.exists() && !overwrite {
            return Err(anyhow!(
                "knowledge base page `{clean}` already exists; set `overwrite: true` to replace it"
            ));
        }
        let entry_dir = self.root_dir.join(".trash").join(&entry.trash_id);
        let src_page = entry_dir.join("page.md");
        if !src_page.is_file() {
            return Err(anyhow!("trash payload missing for `{}`", entry.trash_id));
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::rename(&src_page, &dst).is_err() {
            fs::copy(&src_page, &dst)?;
            fs::remove_file(&src_page)?;
        }
        let _ = fs::remove_dir_all(&entry_dir);

        let _ = self.rebuild_index();
        let _ = self.append_log(
            "restore",
            &clean,
            &format!("Restored `{clean}` from trash (`{}`).", entry.trash_id),
        );
        self.read_page(&clean)
    }

    pub fn rebuild_index(&self) -> Result<String> {
        let (wiki_pages, raw_sources, _, _) = self.scan_all()?;
        let mut by_cat: BTreeMap<String, Vec<&WikiPageSummary>> = BTreeMap::new();
        for p in &wiki_pages {
            by_cat.entry(p.category.clone()).or_default().push(p);
        }

        let now = Utc::now().format("%Y-%m-%d %H:%M UTC");
        let mut out = String::new();
        out.push_str("# Knowledge Base Index\n\n");
        out.push_str(&format!(
            "_Updated {now} · {} wiki pages · {} raw sources_\n\n",
            wiki_pages.len(),
            raw_sources.len()
        ));

        for (cat, mut pages) in by_cat {
            pages.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
            let heading = capitalize(&cat);
            out.push_str(&format!("## {heading}\n\n"));
            for p in pages {
                let summary_part = if p.summary.trim().is_empty() {
                    String::new()
                } else {
                    format!(" — {}", p.summary.trim())
                };
                out.push_str(&format!("- [[{}|{}]]{}\n", p.slug, p.title, summary_part));
            }
            out.push('\n');
        }

        if !raw_sources.is_empty() {
            out.push_str("## Raw Sources (`raw/`)\n\n");
            for r in &raw_sources {
                let src = r
                    .source
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                out.push_str(&format!("- `{}` — {}{}\n", r.path, r.title, src));
            }
            out.push('\n');
        }

        fs::write(self.root_dir.join("index.md"), &out)?;
        Ok(out)
    }

    pub fn append_log(&self, op: &str, title: &str, detail: &str) -> Result<()> {
        let log_path = self.root_dir.join("log.md");
        let mut existing = fs::read_to_string(&log_path).unwrap_or_else(|_| {
            "# Knowledge Base Activity Log\n".to_string()
        });
        let now = Utc::now().format("%Y-%m-%d %H:%M UTC");
        if !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push_str(&format!("\n## [{now}] {op} | {title}\n- {detail}\n"));
        fs::write(&log_path, existing)?;
        Ok(())
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<WikiSearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let q_lower = q.to_ascii_lowercase();
        let terms: Vec<String> = q_lower
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
            .filter(|t| t.len() >= 2)
            .map(|t| t.to_string())
            .collect();
        let effective_terms = if terms.is_empty() {
            vec![q_lower.clone()]
        } else {
            terms
        };

        let (wiki_pages, raw_sources, _, _) = self.scan_all()?;
        let mut hits = Vec::new();

        for page in wiki_pages.into_iter().chain(raw_sources.into_iter()) {
            let abs = self.root_dir.join(&page.path);
            let content = fs::read_to_string(&abs).unwrap_or_default();
            let title_lower = page.title.to_ascii_lowercase();
            let summary_lower = page.summary.to_ascii_lowercase();
            let body_lower = content.to_ascii_lowercase();
            let tags_lower: Vec<String> = page
                .tags
                .iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();

            let mut score = 0.0f32;
            let mut matched = Vec::new();

            if title_lower.contains(&q_lower) {
                score += 6.0;
            }
            if body_lower.contains(&q_lower) {
                score += 3.0;
            }

            for term in &effective_terms {
                let mut hit_term = false;
                if title_lower.contains(term) {
                    score += 3.0;
                    hit_term = true;
                }
                if tags_lower.iter().any(|t| t.contains(term)) {
                    score += 2.5;
                    hit_term = true;
                }
                if summary_lower.contains(term) {
                    score += 1.5;
                    hit_term = true;
                }
                let occurrences = body_lower.matches(term).count();
                if occurrences > 0 {
                    score += (occurrences.min(8) as f32) * 0.5;
                    hit_term = true;
                }
                if hit_term {
                    matched.push(term.clone());
                }
            }

            if score <= 0.0 {
                continue;
            }
            // Prefer curated wiki pages slightly over raw dumps
            if page.layer == "wiki" {
                score *= 1.15;
            }

            let excerpt = extract_best_excerpt(&content, &effective_terms);
            hits.push(WikiSearchHit {
                path: page.path,
                layer: page.layer,
                title: page.title,
                category: page.category,
                summary: page.summary,
                score,
                excerpt,
                matched_terms: matched,
            });
        }

        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit.clamp(1, 50));
        Ok(hits)
    }

    pub fn lint(&self) -> Result<WikiLintReport> {
        let (wiki_pages, raw_sources, broken_links, orphan_pages) = self.scan_all()?;

        let stub_pages: Vec<WikiBacklink> = wiki_pages
            .iter()
            .filter(|p| p.word_count < 25)
            .map(|p| WikiBacklink {
                path: p.path.clone(),
                title: p.title.clone(),
            })
            .collect();

        // Check which raw sources aren't referenced by filename/slug in any wiki page
        let mut all_wiki_text = String::new();
        for p in &wiki_pages {
            if let Ok(txt) = fs::read_to_string(self.root_dir.join(&p.path)) {
                all_wiki_text.push_str(&txt.to_ascii_lowercase());
                all_wiki_text.push('\n');
            }
        }
        let uncompiled_raw_sources: Vec<WikiBacklink> = raw_sources
            .iter()
            .filter(|r| {
                let fname = Path::new(&r.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let slug = r.slug.to_ascii_lowercase();
                let title = r.title.to_ascii_lowercase();
                !(all_wiki_text.contains(&fname)
                    || all_wiki_text.contains(&slug)
                    || (!title.is_empty() && all_wiki_text.contains(&title)))
            })
            .map(|r| WikiBacklink {
                path: r.path.clone(),
                title: r.title.clone(),
            })
            .collect();

        let healthy = broken_links.is_empty()
            && orphan_pages.is_empty()
            && uncompiled_raw_sources.is_empty();

        Ok(WikiLintReport {
            checked_at: Utc::now().to_rfc3339(),
            total_wiki_pages: wiki_pages.len(),
            total_raw_sources: raw_sources.len(),
            broken_links,
            orphan_pages,
            stub_pages,
            uncompiled_raw_sources,
            healthy,
        })
    }

    /// Mirror a key/value preference or remembered answer into `wiki/preferences/remembered-facts.md`
    /// so clarification answers and legacy memory writes show up cleanly in the Personal Knowledge Base.
    pub fn upsert_remembered_fact(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        let rel = "wiki/preferences/remembered-facts.md";
        let abs = self.root_dir.join(rel);
        let existing = fs::read_to_string(&abs).unwrap_or_else(|_| {
            "---\ntitle: Remembered Facts & Preferences\nsummary: Saved user preferences, clarification answers, and persistent facts.\ntags: [preferences, remembered]\n---\n\n# Remembered Facts & Preferences\n\n".to_string()
        });

        let marker = format!("- **{key}** (`{scope}`):");
        let replacement = format!("{marker} {value}");
        let mut lines: Vec<String> = existing.lines().map(|l| l.to_string()).collect();
        let mut replaced = false;
        for line in &mut lines {
            if line.trim_start().starts_with(&marker) {
                *line = replacement.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            lines.push(replacement);
        }
        let updated = format!("{}\n", lines.join("\n").trim_end());
        let _ = self.write_wiki_page(rel, &updated, Some(&format!("remembered `{key}`")));
        Ok(())
    }

    /// Concise system-prompt block giving Jarvis & specialist agents awareness of the Knowledge Base.
    pub fn prompt_context(&self) -> String {
        let index_md = fs::read_to_string(self.root_dir.join("index.md")).unwrap_or_default();
        let index_excerpt: String = index_md.trim().chars().take(3000).collect();

        format!(
            "\n\n## Knowledge Base (Shared Wiki & Memory)\n\
             - Always use KB tools (`jarvis_kb_overview`, `jarvis_kb_read`, `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, `jarvis_kb_restore`, `jarvis_kb_lint`) for all Wiki reads/edits — never modify Knowledge Base files directly on disk or via shell.\n\
             - All agents and specialists can autonomously create, update, connect (`[[wikilinks]]`), organize, and soft-delete (recoverable via `.trash/` / `jarvis_kb_restore`) shared `wiki/` pages (YAML frontmatter; `raw/` is immutable; never store secrets).\n\
             - Personal memory (`global`/`workspace` KV via `jarvis_memory_*` and `wiki/preferences/`) is readable by all agents, and writable only by Jarvis.\n\n\
             ### Knowledge Index\n\
             {index_excerpt}"
        )
    }

    /// Zero-latency per-turn proactive recall of relevant compiled `wiki/` pages.
    /// Returns an empty string when the query is too short or no compiled wiki pages match cleanly.
    pub fn proactive_recall_block(&self, query: &str, max_pages: usize, max_chars: usize) -> String {
        if query.trim().len() < 4 || max_pages == 0 || max_chars == 0 {
            return String::new();
        }
        let hits = match self.search(query, max_pages.saturating_mul(3).max(6)) {
            Ok(h) => h,
            Err(_) => return String::new(),
        };

        let mut selected: Vec<(String, String, String)> = Vec::new(); // (path, slug, title)
        let mut seen_paths: HashSet<String> = HashSet::new();
        for hit in hits {
            if selected.len() >= max_pages {
                break;
            }
            // Exclude Layer-3 specialist playbooks (`wiki/playbooks/*`) from general Layer-2
            // proactive wiki recall so specialist heuristics do not leak across agents.
            if hit.layer == "wiki"
                && !hit.path.starts_with("wiki/playbooks/")
                && hit.score >= 1.5
                && seen_paths.insert(hit.path.clone())
            {
                selected.push((hit.path.clone(), slug_for_path(&hit.path), hit.title));
            }
        }

        if selected.is_empty() {
            return String::new();
        }

        // Also include up to 1 concise `wiki/preferences/` page if not already matched.
        let mut pref_candidate: Option<(String, String, String)> = None;
        if !selected.iter().any(|(p, _, _)| p.starts_with("wiki/preferences/")) {
            let pref_files = collect_md_files(&self.root_dir.join("wiki").join("preferences"));
            if let Some(first_pref) = pref_files.into_iter().next() {
                let rel = normalize_slash(first_pref.strip_prefix(&self.root_dir).unwrap_or(&first_pref));
                if seen_paths.insert(rel.clone()) {
                    let content = fs::read_to_string(&first_pref).unwrap_or_default();
                    let parsed = parse_markdown_meta(&rel, &content);
                    pref_candidate = Some((rel.clone(), slug_for_path(&rel), parsed.title));
                }
            }
        }

        let header = "\n\n## Proactive Knowledge Recall (Auto-Matched from Your Wiki)\n";
        let header_len = header.chars().count();
        if max_chars <= header_len + 16 {
            return String::new();
        }

        let mut out = String::from(header);
        let mut remaining = max_chars - header_len;
        let total_entries = selected.len() + usize::from(pref_candidate.is_some());
        let per_page_budget = (remaining / total_entries.max(1)).max(200);

        for (idx, (path, slug, title)) in selected.into_iter().enumerate() {
            if remaining < 40 {
                break;
            }
            let raw_content = fs::read_to_string(self.root_dir.join(&path)).unwrap_or_default();
            let body = strip_frontmatter(&raw_content).trim();
            if body.is_empty() {
                continue;
            }
            let prefix = if idx == 0 {
                format!("- **[[{slug}]] — {title}**\n")
            } else {
                format!("\n- **[[{slug}]] — {title}**\n")
            };
            let prefix_len = prefix.chars().count();
            if prefix_len + 16 >= remaining {
                break;
            }
            let avail_for_body = (remaining - prefix_len).min(per_page_budget.saturating_sub(prefix_len).max(160));
            let excerpt = truncate_chars_clean(body, avail_for_body);
            out.push_str(&prefix);
            out.push_str(&excerpt);
            out.push('\n');
            remaining = max_chars.saturating_sub(out.chars().count());
        }

        if let Some((path, slug, title)) = pref_candidate {
            if remaining >= 80 {
                let raw_content = fs::read_to_string(self.root_dir.join(&path)).unwrap_or_default();
                let body = strip_frontmatter(&raw_content).trim();
                if !body.is_empty() {
                    let prefix = format!("\n- **[[{slug}]] — {title}**\n");
                    let prefix_len = prefix.chars().count();
                    if prefix_len + 20 < remaining {
                        let budget = (remaining - prefix_len).min(800);
                        let excerpt = truncate_chars_clean(body, budget);
                        out.push_str(&prefix);
                        out.push_str(&excerpt);
                        out.push('\n');
                    }
                }
            }
        }

        if out.chars().count() > max_chars {
            out = truncate_chars_clean(&out, max_chars);
        }
        out
    }

    /// Read a specialist's Layer-3 playbook at `wiki/playbooks/<agent_id>.md` if it exists.
    pub fn read_playbook(&self, agent_id: &str) -> Result<Option<WikiPageDetail>> {
        let slug = slugify(agent_id);
        if slug.is_empty() {
            return Ok(None);
        }
        let rel = format!("wiki/playbooks/{slug}.md");
        let abs = self.resolve_safe(&rel)?;
        if !abs.is_file() {
            return Ok(None);
        }
        self.read_page(&rel).map(Some)
    }

    /// Create or update a specialist's Layer-3 playbook at `wiki/playbooks/<agent_id>.md`.
    #[cfg(test)]
    pub fn upsert_playbook(
        &self,
        agent_id: &str,
        content: &str,
        note: Option<&str>,
    ) -> Result<WikiPageDetail> {
        let slug = slugify(agent_id);
        if slug.is_empty() {
            return Err(anyhow!("invalid specialist agent id for playbook"));
        }
        let rel = format!("wiki/playbooks/{slug}.md");
        let trimmed = content.trim();
        let final_content = if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
            trimmed.to_string()
        } else {
            format!(
                "---\ntitle: {} Playbook\nsummary: Learned heuristics, conventions, and operating notes for specialist `{}`.\ncategory: playbooks\ntags: [playbook, {}]\n---\n\n{}\n",
                capitalize(&slug),
                slug,
                slug,
                trimmed
            )
        };
        self.write_wiki_page(&rel, &final_content, note)
    }

    /// List all Layer-3 specialist playbooks under `wiki/playbooks/`.
    #[cfg(test)]
    pub fn list_playbooks(&self) -> Result<Vec<WikiPageSummary>> {
        let overview = self.overview()?;
        Ok(overview
            .wiki_pages
            .into_iter()
            .filter(|p| p.category == "playbooks" || p.path.starts_with("wiki/playbooks/"))
            .collect())
    }

    /// Build a focused runbook prompt for the Automatic Wiki Librarian to compile uncompiled `raw/` sources.
    pub fn build_librarian_prompt(&self, uncompiled_paths: &[String]) -> String {
        let root_str = self.root_dir_display();
        let list = if uncompiled_paths.is_empty() {
            "- (none)".to_string()
        } else {
            uncompiled_paths
                .iter()
                .map(|p| format!("- `{p}`"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        format!(
            "You are the **Jarvis Wiki Librarian** maintaining the Personal Knowledge Base at `{root_str}`.\n\n\
             ## Uncompiled Raw Sources (`raw/`)\n\
             {list}\n\n\
             ## Librarian Runbook\n\
             1. Read each uncompiled `raw/` file listed above with `jarvis_kb_read` (never edit or delete files in `raw/`).\n\
             2. Compile durable facts, concepts, decisions, entities, and project notes into clean, interlinked `wiki/` pages using `jarvis_kb_write` with concise YAML frontmatter (`title`, `summary`, `tags`, `updated`) and `[[wikilinks]]`.\n\
             3. Reference each compiled `raw/` filename in the corresponding `wiki/` page(s) so `jarvis_kb_lint` marks it compiled.\n\
             4. Run `jarvis_kb_lint` to verify broken `[[wikilinks]]` and orphan pages, fix any broken links you find, and refresh `index.md`.\n\
             5. Log a concise `librarian` summary of what was compiled and fixed, then report a brief bulleted summary to the user."
        )
    }

    fn scan_all(
        &self,
    ) -> Result<(
        Vec<WikiPageSummary>,
        Vec<WikiPageSummary>,
        Vec<WikiBrokenLink>,
        Vec<WikiBacklink>,
    )> {
        let wiki_files = collect_md_files(&self.root_dir.join("wiki"));
        let raw_files = collect_md_files(&self.root_dir.join("raw"));

        let mut raw_wiki_entries: Vec<(WikiPageSummary, Vec<(String, String)>)> = Vec::new();
        for abs in wiki_files {
            let rel = normalize_slash(abs.strip_prefix(&self.root_dir).unwrap_or(&abs));
            let content = fs::read_to_string(&abs).unwrap_or_default();
            let parsed = parse_markdown_meta(&rel, &content);
            let links = extract_wikilinks(&content);
            let summary = WikiPageSummary {
                path: rel.clone(),
                layer: "wiki".to_string(),
                slug: slug_for_path(&rel),
                title: parsed.title,
                category: category_for_path(&rel, parsed.category.as_deref()),
                summary: parsed.summary,
                tags: parsed.tags,
                source: parsed.source,
                outbound_links: Vec::new(),
                backlink_count: 0,
                word_count: count_words(&content),
                updated_at: file_updated_iso(&abs),
            };
            raw_wiki_entries.push((summary, links));
        }

        let preliminary: Vec<WikiPageSummary> =
            raw_wiki_entries.iter().map(|(s, _)| s.clone()).collect();
        let lookup = build_slug_lookup(&preliminary);

        let mut backlink_counts: HashMap<String, usize> = HashMap::new();
        let mut broken_links: Vec<WikiBrokenLink> = Vec::new();
        let mut wiki_pages: Vec<WikiPageSummary> = Vec::with_capacity(raw_wiki_entries.len());

        for (mut summary, raw_links) in raw_wiki_entries {
            let mut seen_targets = HashSet::new();
            for (target, display) in raw_links {
                let resolved = resolve_wikilink(&target, &lookup);
                let exists = resolved.is_some();
                if let Some(ref dest) = resolved {
                    if dest != &summary.path && seen_targets.insert(dest.clone()) {
                        *backlink_counts.entry(dest.clone()).or_insert(0) += 1;
                    }
                } else {
                    broken_links.push(WikiBrokenLink {
                        source_path: summary.path.clone(),
                        source_title: summary.title.clone(),
                        target: target.clone(),
                    });
                }
                summary.outbound_links.push(WikiLinkRef {
                    raw_target: target,
                    display,
                    resolved_path: resolved,
                    exists,
                });
            }
            wiki_pages.push(summary);
        }

        let mut orphans = Vec::new();
        for p in &mut wiki_pages {
            p.backlink_count = backlink_counts.get(&p.path).copied().unwrap_or(0);
            if p.backlink_count == 0 && p.path != "wiki/overview.md" {
                orphans.push(WikiBacklink {
                    path: p.path.clone(),
                    title: p.title.clone(),
                });
            }
        }
        wiki_pages.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

        let mut raw_sources = Vec::new();
        for abs in raw_files {
            let rel = normalize_slash(abs.strip_prefix(&self.root_dir).unwrap_or(&abs));
            let content = fs::read_to_string(&abs).unwrap_or_default();
            let parsed = parse_markdown_meta(&rel, &content);
            raw_sources.push(WikiPageSummary {
                path: rel.clone(),
                layer: "raw".to_string(),
                slug: slug_for_path(&rel),
                title: parsed.title,
                category: "raw".to_string(),
                summary: parsed.summary,
                tags: parsed.tags,
                source: parsed.source,
                outbound_links: Vec::new(),
                backlink_count: 0,
                word_count: count_words(&content),
                updated_at: file_updated_iso(&abs),
            });
        }
        raw_sources.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

        Ok((wiki_pages, raw_sources, broken_links, orphans))
    }

    fn resolve_safe(&self, clean_rel: &str) -> Result<PathBuf> {
        let joined = self.root_dir.join(clean_rel);
        let rel = Path::new(clean_rel);
        for comp in rel.components() {
            match comp {
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(anyhow!("invalid knowledge path `{clean_rel}`"));
                }
                _ => {}
            }
        }
        Ok(joined)
    }
}

struct ParsedMeta {
    title: String,
    summary: String,
    tags: Vec<String>,
    category: Option<String>,
    source: Option<String>,
}

fn parse_markdown_meta(rel_path: &str, content: &str) -> ParsedMeta {
    let normalized = content.replace("\r\n", "\n");
    let mut title: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut category: Option<String> = None;
    let mut source: Option<String> = None;

    let body = if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---\n") {
            let yaml_block = &rest[..end];
            let mut in_tags_list = false;
            for line in yaml_block.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if in_tags_list {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let tag = item.trim().trim_matches('"').trim_matches('\'').trim();
                        if !tag.is_empty() {
                            tags.push(tag.to_string());
                        }
                        continue;
                    } else if !line.starts_with(' ') && !line.starts_with('\t') {
                        in_tags_list = false;
                    }
                }
                if let Some((k, raw_v)) = trimmed.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = raw_v.trim().trim_matches('"').trim_matches('\'').trim();
                    match key.as_str() {
                        "title" if !val.is_empty() => title = Some(val.to_string()),
                        "summary" if !val.is_empty() => summary = Some(val.to_string()),
                        "category" if !val.is_empty() => category = Some(val.to_string()),
                        "source" if !val.is_empty() => source = Some(val.to_string()),
                        "tags" => {
                            let inner = raw_v.trim();
                            if inner.starts_with('[') && inner.ends_with(']') {
                                for part in inner[1..inner.len() - 1].split(',') {
                                    let t = part.trim().trim_matches('"').trim_matches('\'').trim();
                                    if !t.is_empty() {
                                        tags.push(t.to_string());
                                    }
                                }
                            } else if inner.is_empty() {
                                in_tags_list = true;
                            } else if !val.is_empty() {
                                for part in val.split(',') {
                                    let t = part.trim();
                                    if !t.is_empty() {
                                        tags.push(t.to_string());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            &rest[end + 5..]
        } else {
            normalized.as_str()
        }
    } else {
        normalized.as_str()
    };

    if title.is_none() {
        for line in body.lines() {
            let trimmed = line.trim();
            if let Some(h) = trimmed.strip_prefix("# ") {
                let h = h.trim();
                if !h.is_empty() {
                    title = Some(h.to_string());
                    break;
                }
            }
        }
    }

    let final_title = title.unwrap_or_else(|| {
        Path::new(rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(rel_path)
            .replace(['-', '_'], " ")
    });

    if summary.is_none() {
        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || trimmed.starts_with("```")
                || trimmed.starts_with("---")
            {
                continue;
            }
            let clean = trimmed.trim_start_matches(['-', '*', '>', ' ']).trim();
            if !clean.is_empty() {
                let excerpt: String = clean.chars().take(160).collect();
                summary = Some(excerpt);
                break;
            }
        }
    }

    ParsedMeta {
        title: final_title,
        summary: summary.unwrap_or_default(),
        tags,
        category,
        source,
    }
}

fn extract_wikilinks(content: &str) -> Vec<(String, String)> {
    // Strip fenced code blocks and inline code spans so documentation examples like `[[wikilinks]]`
    // are not treated as real links or false-positive broken links.
    let mut cleaned = String::with_capacity(content.len());
    let mut in_fence = false;
    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            cleaned.push('\n');
            continue;
        }
        if in_fence {
            cleaned.push('\n');
            continue;
        }
        let mut in_inline_code = false;
        for ch in line.chars() {
            if ch == '`' {
                in_inline_code = !in_inline_code;
                continue;
            }
            if !in_inline_code {
                cleaned.push(ch);
            }
        }
        cleaned.push('\n');
    }

    let mut out = Vec::new();
    let mut rest = cleaned.as_str();
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            break;
        };
        let inside = after[..end].trim();
        if !inside.is_empty() && !inside.contains('\n') {
            let (target, display) = match inside.split_once('|') {
                Some((t, d)) => (t.trim(), d.trim()),
                None => (inside, inside),
            };
            let target_no_anchor = target.split('#').next().unwrap_or(target).trim();
            if !target_no_anchor.is_empty() {
                out.push((target_no_anchor.to_string(), display.to_string()));
            }
        }
        rest = &after[end + 2..];
    }
    out
}

fn build_slug_lookup(pages: &[WikiPageSummary]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for p in pages {
        // Exact slug (e.g. "concepts/mcp")
        map.insert(p.slug.to_ascii_lowercase(), p.path.clone());
        // Full path without .md (e.g. "wiki/concepts/mcp")
        let no_ext = p.path.trim_end_matches(".md").to_ascii_lowercase();
        map.insert(no_ext, p.path.clone());
        map.insert(p.path.to_ascii_lowercase(), p.path.clone());
        // Basename stem (e.g. "mcp")
        if let Some(stem) = Path::new(&p.path).file_stem().and_then(|s| s.to_str()) {
            map.entry(stem.to_ascii_lowercase())
                .or_insert_with(|| p.path.clone());
        }
        // Title match
        map.entry(p.title.to_ascii_lowercase())
            .or_insert_with(|| p.path.clone());
    }
    map
}

fn resolve_wikilink(target: &str, lookup: &HashMap<String, String>) -> Option<String> {
    let norm = target
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches(".md")
        .to_ascii_lowercase();
    lookup
        .get(&norm)
        .or_else(|| lookup.get(&format!("wiki/{norm}")))
        .cloned()
}

fn normalize_rel_path(raw: &str) -> Result<String> {
    let cleaned = raw
        .trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    if cleaned.is_empty() || cleaned.contains("..") {
        return Err(anyhow!("invalid knowledge page path `{raw}`"));
    }
    Ok(cleaned)
}

fn layer_for_path(rel: &str) -> &'static str {
    if rel.starts_with("wiki/") {
        "wiki"
    } else if rel.starts_with("raw/") {
        "raw"
    } else {
        "meta"
    }
}

fn slug_for_path(rel: &str) -> String {
    rel.strip_prefix("wiki/")
        .or_else(|| rel.strip_prefix("raw/"))
        .unwrap_or(rel)
        .trim_end_matches(".md")
        .to_string()
}

fn category_for_path(rel: &str, frontmatter_cat: Option<&str>) -> String {
    if let Some(c) = frontmatter_cat {
        return c.to_ascii_lowercase();
    }
    if let Some(rest) = rel.strip_prefix("wiki/") {
        if let Some((folder, _)) = rest.split_once('/') {
            return folder.to_ascii_lowercase();
        }
        return "general".to_string();
    }
    if rel.starts_with("raw/") {
        return "raw".to_string();
    }
    "meta".to_string()
}

fn collect_md_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_md_files_rec(dir, &mut out);
    out.sort();
    out
}

fn collect_md_files_rec(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_md_files_rec(&p, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("md"))
            .unwrap_or(false)
        {
            out.push(p);
        }
    }
}

fn normalize_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn file_updated_iso(p: &Path) -> String {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .map(|st| DateTime::<Utc>::from(st).to_rfc3339())
        .unwrap_or_else(|_| Utc::now().to_rfc3339())
}

fn count_words(s: &str) -> usize {
    s.split_whitespace().count()
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "note".to_string()
    } else {
        trimmed
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
    }
}

fn strip_frontmatter(content: &str) -> &str {
    let trimmed = content.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    {
        if let Some(end) = rest.find("\n---\r\n") {
            return &rest[end + 6..];
        }
        if let Some(end) = rest.find("\n---\n") {
            return &rest[end + 5..];
        }
        if let Some(end) = rest.find("\r\n---\r\n") {
            return &rest[end + 7..];
        }
    }
    trimmed
}

fn truncate_chars_clean(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn extract_best_excerpt(content: &str, terms: &[String]) -> String {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if terms.iter().any(|t| lower.contains(t)) {
            let excerpt: String = trimmed.chars().take(200).collect();
            return excerpt;
        }
    }
    content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("---"))
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_wiki_lifecycle_links_immutability_and_lint() {
        let dir = std::env::temp_dir().join(format!("jarvis-kb-test-{}", uuid::Uuid::new_v4()));
        let kb = KnowledgeBase::open(dir.clone()).unwrap();

        assert!(dir.join("SCHEMA.md").exists());
        assert!(dir.join("index.md").exists());
        assert!(dir.join("log.md").exists());

        // Ingest immutable raw source
        let raw = kb
            .ingest_raw_source(
                "MCP Design Notes",
                Some("https://example.com/mcp"),
                "Standard mcp.json uses mcpServers.",
            )
            .unwrap();
        assert!(raw.readonly);
        assert!(raw.path.starts_with("raw/"));

        // Editing raw/ via write_wiki_page must fail
        assert!(kb.write_wiki_page(&raw.path, "tampered", None).is_err());

        // Create two interlinked wiki pages + one broken link
        kb.write_wiki_page(
            "wiki/concepts/mcp-config.md",
            "---\ntitle: MCP Configuration\nsummary: Standard mcp.json format.\ntags: [mcp, json]\n---\n\n# MCP Configuration\n\nSee [[projects/jarvis]] and [[missing-page]]. Based on MCP Design Notes.\n",
            None,
        )
        .unwrap();

        kb.write_wiki_page(
            "wiki/projects/jarvis.md",
            "---\ntitle: Jarvis Control Plane\nsummary: Personal AI workbench.\ntags: [jarvis]\n---\n\n# Jarvis\n\nUses [[concepts/mcp-config]].\n",
            None,
        )
        .unwrap();

        let jarvis_page = kb.read_page("wiki/projects/jarvis.md").unwrap();
        assert_eq!(jarvis_page.backlinks.len(), 1);
        assert_eq!(jarvis_page.backlinks[0].path, "wiki/concepts/mcp-config.md");

        let lint = kb.lint().unwrap();
        assert_eq!(lint.broken_links.len(), 1);
        assert_eq!(lint.broken_links[0].target, "missing-page");
        assert_eq!(lint.uncompiled_raw_sources.len(), 0);

        let hits = kb.search("mcp json", 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].path, "wiki/concepts/mcp-config.md");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_digest_to_raw_is_idempotent_and_logged() {
        let dir = std::env::temp_dir().join(format!("jarvis-kb-archive-{}", uuid::Uuid::new_v4()));
        let kb = KnowledgeBase::open(dir.clone()).unwrap();

        let rel = kb
            .archive_digest_to_raw(
                "daily-briefing",
                "Daily Briefing \"Mon\"",
                "automation:daily-briefing",
                "## Focus\n- Ship Today view\n",
            )
            .unwrap();
        let today = Utc::now().format("%Y-%m-%d").to_string();
        assert_eq!(rel, format!("raw/{today}-daily-briefing.md"));

        let written = fs::read_to_string(dir.join(&rel)).unwrap();
        assert!(written.starts_with("---\ntitle: \"Daily Briefing 'Mon'\"\n"));
        assert!(written.contains("source: \"automation:daily-briefing\""));
        assert!(written.contains("tags: [archive, daily-briefing]"));
        assert!(written.contains("- Ship Today view"));

        // Identical slug on the same day is ignored (no overwrite, no duplicate file)
        let again = kb
            .archive_digest_to_raw("daily-briefing", "Other", "x", "different body")
            .unwrap();
        assert_eq!(again, rel);
        assert_eq!(fs::read_to_string(dir.join(&rel)).unwrap(), written);
        let ov = kb.overview().unwrap();
        assert_eq!(ov.raw_sources.len(), 1);
        assert_eq!(ov.raw_sources[0].path, rel);
        assert!(ov.raw_sources[0].tags.contains(&"archive".to_string()));

        let log = fs::read_to_string(dir.join("log.md")).unwrap();
        assert_eq!(log.matches("] archive | ").count(), 1);
        assert!(ov.index_md.contains(&rel));

        // Empty content is rejected; archived page is readonly raw
        assert!(kb.archive_digest_to_raw("empty", "Empty", "", "   ").is_err());
        assert!(kb.read_page(&rel).unwrap().readonly);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn proactive_recall_block_matches_wiki_excludes_raw_and_respects_budget() {
        let dir = std::env::temp_dir().join(format!("jarvis-kb-recall-{}", uuid::Uuid::new_v4()));
        let kb = KnowledgeBase::open(dir.clone()).unwrap();

        // Raw source with unique keyword — must NOT be surfaced by proactive_recall_block
        kb.ingest_raw_source(
            "Raw Quantum Notes",
            Some("notes"),
            "Secret raw quantumflux benchmark details.",
        )
        .unwrap();

        // Compiled wiki page
        kb.write_wiki_page(
            "wiki/projects/apollo.md",
            "---\ntitle: Project Apollo Architecture\nsummary: Distributed scheduler and telemetry.\ntags: [apollo, scheduler, rust]\n---\n\n# Project Apollo\n\nApollo uses a lock-free ring buffer and exponential backoff for telemetry ingestion.\n",
            None,
        )
        .unwrap();

        // Preferences page
        kb.write_wiki_page(
            "wiki/preferences/work-style.md",
            "---\ntitle: Work Style\nsummary: Concise bullets.\ntags: [preferences]\n---\n\nAlways reply with crisp bullet points.\n",
            None,
        )
        .unwrap();

        // 1. Matching query returns wiki excerpt + preferences, excludes raw
        let block = kb.proactive_recall_block("apollo telemetry scheduler", 3, 4500);
        assert!(block.contains("## Proactive Knowledge Recall (Auto-Matched from Your Wiki)"));
        assert!(block.contains("[[projects/apollo]]"));
        assert!(block.contains("lock-free ring buffer"));
        assert!(block.contains("[[preferences/work-style]]"));
        assert!(!block.contains("quantumflux"));

        // 2. Query matching ONLY raw/ returns empty
        assert!(kb.proactive_recall_block("quantumflux", 3, 4500).is_empty());

        // 3. Unrelated query returns empty
        assert!(kb.proactive_recall_block("zzz_nonexistent_topic_xyz", 3, 4500).is_empty());

        // 4. Short query (< 4 chars) returns empty
        assert!(kb.proactive_recall_block("abc", 3, 4500).is_empty());

        // 5. Respects max_chars strictly
        let tight = kb.proactive_recall_block("apollo telemetry scheduler", 3, 180);
        assert!(!tight.is_empty());
        assert!(tight.chars().count() <= 180);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn specialist_playbooks_crud_and_proactive_recall_isolation() {
        let dir = std::env::temp_dir().join(format!("jarvis-kb-playbooks-{}", uuid::Uuid::new_v4()));
        let kb = KnowledgeBase::open(dir.clone()).unwrap();

        assert!(dir.join("wiki").join("playbooks").exists());
        assert!(kb.read_playbook("github-reviewer").unwrap().is_none());

        let saved = kb
            .upsert_playbook(
                "github-reviewer",
                "---\ntitle: GitHub Reviewer Playbook\nsummary: PR review checklist.\ntags: [playbook, github]\n---\n\n# Checklist\n\nAlways check xylophone-security-token invariants.\n",
                Some("seeded reviewer checklist"),
            )
            .expect("upsert playbook");
        assert_eq!(saved.path, "wiki/playbooks/github-reviewer.md");
        assert_eq!(saved.category, "playbooks");

        let read_back = kb
            .read_playbook("github-reviewer")
            .unwrap()
            .expect("playbook exists");
        assert!(read_back.content.contains("xylophone-security-token"));

        let listed = kb.list_playbooks().expect("list playbooks");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "wiki/playbooks/github-reviewer.md");

        // Layer 3 playbooks MUST be excluded from Layer 2 general proactive_recall_block
        let recall = kb.proactive_recall_block("xylophone-security-token checklist", 3, 4500);
        assert!(
            recall.is_empty(),
            "playbooks must not leak into general proactive wiki recall; got: {recall}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn soft_delete_moves_page_to_trash_updates_index_and_restores_cleanly() {
        let dir = std::env::temp_dir().join(format!("jarvis-kb-trash-{}", uuid::Uuid::new_v4()));
        let kb = KnowledgeBase::open(dir.clone()).unwrap();

        let original_md = "---\ntitle: Tech Radar\nsummary: Emerging techradar-unique-signal tooling radar.\ntags: [techradar, ai]\n---\n\n# Tech Radar\n\nTracking [[overview]] and new model releases.\n";
        kb.write_wiki_page("wiki/concepts/techradar.md", original_md, Some("seed radar"))
            .unwrap();

        // Core KB files cannot be deleted
        assert!(kb.delete_page("SCHEMA.md").is_err());
        assert!(kb.delete_page("index.md").is_err());
        assert!(kb.delete_page("log.md").is_err());

        // Soft-delete moves file into .trash/<id>/page.md and removes it from live wiki & index
        let entry = kb
            .delete_page("wiki/concepts/techradar.md")
            .unwrap()
            .expect("page should be moved to trash");
        assert_eq!(entry.original_path, "wiki/concepts/techradar.md");
        assert_eq!(entry.title, "Tech Radar");
        assert!(!dir.join("wiki/concepts/techradar.md").exists());
        assert!(dir.join(&entry.trash_path).is_file());

        let ov_after_del = kb.overview().unwrap();
        assert!(
            !ov_after_del
                .wiki_pages
                .iter()
                .any(|p| p.path == "wiki/concepts/techradar.md"),
            "trashed page must not appear in live overview"
        );
        assert!(!ov_after_del.index_md.contains("concepts/techradar"));
        assert!(kb.search("techradar-unique-signal", 10).unwrap().is_empty());

        let trash_list = kb.list_deleted_pages().unwrap();
        assert_eq!(trash_list.len(), 1);
        assert_eq!(trash_list[0].trash_id, entry.trash_id);

        // Restore by trash_id brings page back with full content, updates index.md and log.md
        let restored = kb.restore_page(&entry.trash_id, false).unwrap();
        assert_eq!(restored.path, "wiki/concepts/techradar.md");
        assert_eq!(restored.content, original_md);
        assert!(kb.list_deleted_pages().unwrap().is_empty());
        assert!(kb.overview().unwrap().index_md.contains("concepts/techradar"));
        assert!(!kb.search("techradar-unique-signal", 10).unwrap().is_empty());

        // Soft-delete again, write a replacement page, verify overwrite=false fails and overwrite=true succeeds
        let entry2 = kb
            .delete_page("concepts/techradar.md")
            .unwrap()
            .expect("bare relative delete resolves wiki/");
        assert_eq!(entry2.original_path, "wiki/concepts/techradar.md");
        kb.write_wiki_page(
            "wiki/concepts/techradar.md",
            "---\ntitle: Replacement\n---\n\nNew content.\n",
            None,
        )
        .unwrap();
        assert!(kb.restore_page("wiki/concepts/techradar.md", false).is_err());
        let restored2 = kb.restore_page("wiki/concepts/techradar.md", true).unwrap();
        assert_eq!(restored2.content, original_md);

        let log_md = fs::read_to_string(dir.join("log.md")).unwrap();
        assert!(log_md.contains("] delete | wiki/concepts/techradar.md"));
        assert!(log_md.contains("] restore | wiki/concepts/techradar.md"));

        let _ = fs::remove_dir_all(&dir);
    }
}

