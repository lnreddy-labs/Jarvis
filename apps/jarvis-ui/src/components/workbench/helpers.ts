import { parseWorkspaceFileRef } from "../../state/navigation/threadPanel";

export interface DiffStats {
  additions: number;
  deletions: number;
  hunks: number;
}

export function computeDiffStats(diffText?: string | null): DiffStats {
  if (!diffText) return { additions: 0, deletions: 0, hunks: 0 };
  let additions = 0;
  let deletions = 0;
  let hunks = 0;
  for (const line of diffText.split("\n")) {
    if (line.startsWith("@@")) {
      hunks += 1;
    } else if (line.startsWith("+") && !line.startsWith("+++")) {
      additions += 1;
    } else if (line.startsWith("-") && !line.startsWith("---")) {
      deletions += 1;
    }
  }
  return { additions, deletions, hunks };
}

export function getBasename(p?: string | null): string {
  if (!p) return "Workspace";
  const cleaned = p.trim().replace(/[\\/]+$/, "");
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : cleaned || "Workspace";
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function gitStatusTone(status?: string | null): string {
  switch (status) {
    case "M":
      return "git-m";
    case "A":
    case "U":
      return "git-a";
    case "D":
      return "git-d";
    case "R":
      return "git-r";
    default:
      return "";
  }
}

export function getFileExtension(filePath?: string | null): string {
  if (!filePath) return "";
  const base = getBasename(filePath);
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return "";
  return base.slice(dot + 1).toLowerCase();
}

const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif"]);

export function isImageFilePath(filePath?: string | null): boolean {
  return IMAGE_EXTENSIONS.has(getFileExtension(filePath));
}

const LANGUAGE_BY_EXT: Record<string, string> = {
  ts: "TypeScript",
  tsx: "TSX",
  js: "JavaScript",
  jsx: "JSX",
  mjs: "JavaScript",
  cjs: "JavaScript",
  rs: "Rust",
  py: "Python",
  go: "Go",
  rb: "Ruby",
  java: "Java",
  kt: "Kotlin",
  swift: "Swift",
  c: "C",
  cpp: "C++",
  h: "C/C++",
  hpp: "C++",
  css: "CSS",
  scss: "SCSS",
  html: "HTML",
  json: "JSON",
  toml: "TOML",
  yaml: "YAML",
  yml: "YAML",
  md: "Markdown",
  mdx: "MDX",
  sql: "SQL",
  sh: "Shell",
  bash: "Shell",
  zsh: "Shell",
  svg: "SVG",
  xml: "XML",
};

export function getLanguageLabel(filePath?: string | null): string | null {
  const ext = getFileExtension(filePath);
  return ext ? LANGUAGE_BY_EXT[ext] ?? null : null;
}

export interface BreadcrumbSegment {
  label: string;
  path: string;
}

export function buildBreadcrumbs(relDir: string): BreadcrumbSegment[] {
  if (!relDir) return [];
  const parts = relDir.split("/").filter(Boolean);
  return parts.map((part, idx) => ({
    label: part,
    path: parts.slice(0, idx + 1).join("/"),
  }));
}

export function getParentRelDir(relPath: string): string {
  const lastSlash = relPath.lastIndexOf("/");
  return lastSlash > 0 ? relPath.slice(0, lastSlash) : "";
}

export interface QuickSearchItem {
  rel_path: string;
  name: string;
  is_dir: boolean;
  git_status?: string | null;
  size?: number;
  line?: number | null;
  directOpen?: boolean;
}

export function filterQuickSearchItems(
  quickSearchQuery: string,
  knownEntriesByPath: Record<string, QuickSearchItem>
): QuickSearchItem[] {
  const raw = quickSearchQuery.trim();
  const parsedDirect = raw ? parseWorkspaceFileRef(raw) : null;
  const lineMatch = raw.match(/^(.*?):(\d+)$/);
  const queryPathPart = (parsedDirect?.path ?? (lineMatch ? lineMatch[1] : raw))
    .trim()
    .toLowerCase();
  const queryLine =
    parsedDirect?.line ??
    (lineMatch && Number(lineMatch[2]) > 0 ? Number(lineMatch[2]) : null);

  const allItems = Object.values(knownEntriesByPath);
  const matched = queryPathPart
    ? allItems.filter(
        (item) =>
          item.rel_path.toLowerCase().includes(queryPathPart) ||
          item.name.toLowerCase().includes(queryPathPart)
      )
    : allItems;

  matched.sort((a, b) => {
    if (queryPathPart) {
      const aExact = a.name.toLowerCase() === queryPathPart ? 0 : 1;
      const bExact = b.name.toLowerCase() === queryPathPart ? 0 : 1;
      if (aExact !== bExact) return aExact - bExact;
      const aStarts = a.name.toLowerCase().startsWith(queryPathPart) ? 0 : 1;
      const bStarts = b.name.toLowerCase().startsWith(queryPathPart) ? 0 : 1;
      if (aStarts !== bStarts) return aStarts - bStarts;
    }
    const aChanged = a.git_status ? 0 : 1;
    const bChanged = b.git_status ? 0 : 1;
    if (aChanged !== bChanged) return aChanged - bChanged;
    if (a.is_dir !== b.is_dir) return a.is_dir ? 1 : -1;
    if (a.rel_path.length !== b.rel_path.length) return a.rel_path.length - b.rel_path.length;
    return a.rel_path.localeCompare(b.rel_path);
  });

  const top = matched.slice(0, 24).map((item) => ({
    ...item,
    line: item.is_dir ? null : queryLine,
  }));

  if (
    parsedDirect &&
    !top.some((item) => item.rel_path.toLowerCase() === parsedDirect.path.toLowerCase())
  ) {
    top.push({
      rel_path: parsedDirect.path,
      name: getBasename(parsedDirect.path),
      is_dir: false,
      line: parsedDirect.line,
      directOpen: true,
    });
  }

  return top;
}
