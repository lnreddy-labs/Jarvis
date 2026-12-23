import type {
  CaptureToWikiRequest,
  CaptureToWikiResponse,
  MemoryRecord,
  RunRecord,
  WikiLibrarianRunResponse,
  WikiLintReport,
  WikiOverview,
  WikiPageDetail,
  WikiSearchHit,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createKbApi(http: ApiTransport) {
  return {
    captureToWiki(payload: CaptureToWikiRequest): Promise<CaptureToWikiResponse> {
      return http.request("/api/kb/capture", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    getKbOverview(): Promise<WikiOverview> {
      return http.request("/api/kb/overview");
    },

    getKbPage(path: string): Promise<WikiPageDetail> {
      return http.request(`/api/kb/page?path=${encodeURIComponent(path)}`);
    },

    saveKbPage(path: string, content: string, logNote?: string): Promise<WikiPageDetail> {
      return http.request("/api/kb/page", {
        method: "PUT",
        body: JSON.stringify({ path, content, log_note: logNote }),
      });
    },

    deleteKbPage(path: string): Promise<{ deleted: boolean; path: string }> {
      return http.request(`/api/kb/page?path=${encodeURIComponent(path)}`, {
        method: "DELETE",
      });
    },

    ingestKbRaw(payload: {
      title: string;
      source?: string;
      content: string;
      compile_with_jarvis?: boolean;
    }): Promise<{ page: WikiPageDetail; run: RunRecord | null }> {
      return http.request("/api/kb/raw", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    searchKb(query: string, limit = 20): Promise<{ query: string; results: WikiSearchHit[] }> {
      return http.request("/api/kb/search", {
        method: "POST",
        body: JSON.stringify({ query, limit }),
      });
    },

    lintKb(fixWithJarvis = false): Promise<{ report: WikiLintReport; run: RunRecord | null }> {
      return http.request("/api/kb/lint", {
        method: "POST",
        body: JSON.stringify({ fix_with_jarvis: fixWithJarvis }),
      });
    },

    queryKb(question: string, fileBack = false): Promise<{ run: RunRecord }> {
      return http.request("/api/kb/query", {
        method: "POST",
        body: JSON.stringify({ question, file_back: fileBack }),
      });
    },

    rebuildKbIndex(): Promise<{ index_md: string }> {
      return http.request("/api/kb/rebuild-index", { method: "POST" });
    },

    runWikiLibrarian(): Promise<WikiLibrarianRunResponse> {
      return http.request("/api/kb/librarian/run", { method: "POST" });
    },

    listMemory(): Promise<MemoryRecord[]> {
      return http.request("/api/memory");
    },

    saveMemory(scope: string, key: string, value: string): Promise<MemoryRecord> {
      return http.request("/api/memory", {
        method: "POST",
        body: JSON.stringify({ scope, key, value }),
      });
    },

    deleteMemory(id: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/memory/${encodeURIComponent(id)}`, {
        method: "DELETE",
      });
    },
  };
}
