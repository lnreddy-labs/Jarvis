import React, { useMemo, useState } from "react";
import { DeliverableActions } from "../../components/DeliverableActions";
import { MarkdownBody } from "../../components/MarkdownBody";
import { emitToast } from "../../lib/toast";
import { missionsActions } from "../../state/missionsStore";
import { navigationActions } from "../../state/navigationStore";
import type { MissionDeliverable } from "../../types/jarvis";

interface DeliverablesGalleryProps {
  deliverables: MissionDeliverable[];
  loading?: boolean;
  emptyMessage?: string;
  onOpenMission?: (missionId: string) => void;
  onRefresh?: () => void;
}

function formatKindLabel(kind: string): string {
  return kind.replace(/_/g, " ");
}

export const DeliverablesGallery: React.FC<DeliverablesGalleryProps> = ({
  deliverables,
  loading = false,
  emptyMessage = "No deliverables yet. Completed missions publish structured reports, diffs, CSVs, and files here.",
  onOpenMission,
  onRefresh,
}) => {
  const [search, setSearch] = useState("");
  const [kindFilter, setKindFilter] = useState<string>("all");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [savingWikiId, setSavingWikiId] = useState<string | null>(null);

  const kinds = useMemo(() => {
    const set = new Set<string>();
    for (const d of deliverables) set.add(d.kind);
    return Array.from(set).sort();
  }, [deliverables]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return deliverables.filter((d) => {
      if (kindFilter !== "all" && d.kind !== kindFilter) return false;
      if (!q) return true;
      return (
        d.title.toLowerCase().includes(q) ||
        (d.summary ?? "").toLowerCase().includes(q) ||
        (d.file_path ?? "").toLowerCase().includes(q) ||
        d.kind.toLowerCase().includes(q)
      );
    });
  }, [deliverables, search, kindFilter]);

  const selected =
    filtered.find((d) => d.id === selectedId) ?? filtered[0] ?? null;

  const handleSaveToWiki = async (deliv: MissionDeliverable) => {
    setSavingWikiId(deliv.id);
    try {
      await missionsActions.saveDeliverableToWiki(deliv.id);
      emitToast({
        kind: "ok",
        title: "Saved deliverable to Knowledge Base",
        detail: deliv.title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not save deliverable to Wiki",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setSavingWikiId(null);
    }
  };

  if (loading && deliverables.length === 0) {
    return <div className="sf-empty-state">Loading deliverables…</div>;
  }

  if (deliverables.length === 0) {
    return <div className="sf-empty-state">{emptyMessage}</div>;
  }

  return (
    <div className="sf-deliv-layout">
      <div className="sf-deliv-list-col">
        <div className="sf-filter-row">
          <input
            type="text"
            className="sf-input"
            placeholder="Filter deliverables…"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          {onRefresh && (
            <button type="button" className="btn-ghost btn-xs" onClick={onRefresh}>
              Refresh
            </button>
          )}
        </div>

        {kinds.length > 1 && (
          <div className="sf-pill-row">
            <button
              type="button"
              className={`sf-chip-btn ${kindFilter === "all" ? "active" : ""}`}
              onClick={() => setKindFilter("all")}
            >
              All ({deliverables.length})
            </button>
            {kinds.map((k) => (
              <button
                key={k}
                type="button"
                className={`sf-chip-btn ${kindFilter === k ? "active" : ""}`}
                onClick={() => setKindFilter(k)}
              >
                {formatKindLabel(k)}
              </button>
            ))}
          </div>
        )}

        <div className="sf-list-scroll">
          {filtered.map((d) => {
            const active = selected?.id === d.id;
            return (
              <button
                key={d.id}
                type="button"
                className={`sf-list-card ${active ? "active" : ""}`}
                onClick={() => setSelectedId(d.id)}
              >
                <div className="sf-list-card-top">
                  <span className="sf-list-card-title truncate" title={d.title}>
                    {d.title}
                  </span>
                  <span className="sf-mini-tag">{formatKindLabel(d.kind)}</span>
                </div>
                {d.summary && (
                  <div className="sf-list-card-sub truncate" title={d.summary}>
                    {d.summary}
                  </div>
                )}
                <div className="sf-list-card-meta">
                  <span>{d.agent_id || "jarvis"}</span>
                  <span>·</span>
                  <span>{new Date(d.created_at).toLocaleDateString()}</span>
                  {d.file_path && (
                    <>
                      <span>·</span>
                      <span className="mono-id truncate" title={d.file_path}>
                        {d.file_path}
                      </span>
                    </>
                  )}
                </div>
              </button>
            );
          })}
        </div>
      </div>

      <div className="sf-deliv-preview-col">
        {selected ? (
          <div className="sf-deliv-preview-inner">
            <header className="sf-detail-head">
              <div className="sf-detail-head-main">
                <h3>{selected.title}</h3>
                <div className="sf-list-card-meta sf-detail-head-meta">
                  <span className="sf-mini-tag">{formatKindLabel(selected.kind)}</span>
                  <span className="sf-mini-tag">{selected.status}</span>
                  {selected.file_path && (
                    <span className="mono-id truncate" title={selected.file_path}>
                      {selected.file_path}
                    </span>
                  )}
                </div>
              </div>
              <div className="sf-btn-group">
                {selected.content && (
                  <DeliverableActions
                    content={selected.content}
                    title={selected.title}
                    onSaveToWiki={() => handleSaveToWiki(selected)}
                  />
                )}
                {!selected.content && (
                  <button
                    type="button"
                    className="btn-secondary btn-xs"
                    disabled={savingWikiId === selected.id}
                    onClick={() => void handleSaveToWiki(selected)}
                  >
                    {savingWikiId === selected.id ? "Saving…" : "Save to Wiki"}
                  </button>
                )}
                {selected.uri && selected.uri.startsWith("wiki/") && (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => navigationActions.openMemoryPage(selected.uri ?? undefined)}
                  >
                    Open Wiki ↗
                  </button>
                )}
                {onOpenMission && (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => onOpenMission(selected.mission_id)}
                  >
                    Mission ↗
                  </button>
                )}
              </div>
            </header>

            {selected.summary && !selected.content && (
              <p className="sf-deliv-summary">{selected.summary}</p>
            )}

            <div className="sf-deliv-body">
              {selected.content ? (
                selected.kind === "git_diff" ||
                selected.kind === "json_data" ||
                selected.kind === "table_csv" ? (
                  <pre className="sf-code-preview">{selected.content}</pre>
                ) : (
                  <MarkdownBody
                    content={selected.content}
                    onOpenWikiLink={(target) => navigationActions.openMemoryPage(target)}
                  />
                )
              ) : selected.uri ? (
                <div className="sf-empty-state">
                  External reference: <code>{selected.uri}</code>
                </div>
              ) : (
                <div className="sf-empty-state">
                  File artifact stored at <code>{selected.file_path ?? "workspace"}</code>.
                </div>
              )}
            </div>
          </div>
        ) : (
          <div className="sf-empty-state">Select a deliverable to preview.</div>
        )}
      </div>
    </div>
  );
};
