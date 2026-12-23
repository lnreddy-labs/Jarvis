export interface MemoryRecord {
  id: string;
  scope: string;
  key: string;
  value: string;
  embedding_model: string | null;
  embedding_dims?: number;
  created_at: string;
  updated_at: string;
}

export interface MemorySearchMatch {
  entry: MemoryRecord;
  score: number;
  mode: "vector" | "lexical";
}

export interface WikiLinkRef {
  raw_target: string;
  display: string;
  resolved_path: string | null;
  exists: boolean;
}

export interface WikiBacklink {
  path: string;
  title: string;
}

export interface WikiPageSummary {
  path: string;
  layer: "wiki" | "raw" | "meta" | string;
  slug: string;
  title: string;
  category: string;
  summary: string;
  tags: string[];
  source: string | null;
  outbound_links: WikiLinkRef[];
  backlink_count: number;
  word_count: number;
  updated_at: string;
}

export interface WikiPageDetail {
  path: string;
  layer: "wiki" | "raw" | "meta" | string;
  slug: string;
  title: string;
  category: string;
  summary: string;
  tags: string[];
  source: string | null;
  content: string;
  readonly: boolean;
  outbound_links: WikiLinkRef[];
  backlinks: WikiBacklink[];
  word_count: number;
  updated_at: string;
}

export interface WikiStats {
  wiki_count: number;
  raw_count: number;
  total_words: number;
  link_count: number;
  orphan_count: number;
  broken_link_count: number;
}

export interface WikiOverview {
  root_dir: string;
  stats: WikiStats;
  wiki_pages: WikiPageSummary[];
  raw_sources: WikiPageSummary[];
  index_md: string;
  log_md: string;
  schema_md: string;
}

export interface WikiSearchHit {
  path: string;
  layer: string;
  title: string;
  category: string;
  summary: string;
  score: number;
  excerpt: string;
  matched_terms: string[];
}

export interface WikiBrokenLink {
  source_path: string;
  source_title: string;
  target: string;
}

export interface WikiLintReport {
  checked_at: string;
  total_wiki_pages: number;
  total_raw_sources: number;
  broken_links: WikiBrokenLink[];
  orphan_pages: WikiBacklink[];
  stub_pages: WikiBacklink[];
  uncompiled_raw_sources: WikiBacklink[];
  healthy: boolean;
}

export interface WikiLibrarianRunResponse {
  triggered: boolean;
  uncompiled_count: number;
  thread_id?: string | null;
  run_id?: string | null;
  message: string;
}

export interface CaptureToWikiRequest {
  title: string;
  content: string;
  source?: string | null;
  category?: string | null;
  thread_id?: string | null;
  compile?: boolean;
}

export interface CaptureToWikiResponse {
  saved_path: string;
  compiled: boolean;
  compile_thread_id?: string | null;
  compile_run_id?: string | null;
}
