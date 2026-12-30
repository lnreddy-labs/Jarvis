import React from "react";
import { gitStatusTone, type QuickSearchItem } from "./helpers";

export interface FileQuickSearchModalProps {
  inputRef: React.RefObject<HTMLInputElement>;
  query: string;
  selectedIdx: number;
  results: QuickSearchItem[];
  onQueryChange: (query: string) => void;
  onSelectedIdxChange: React.Dispatch<React.SetStateAction<number>>;
  onSelectItem: (item: QuickSearchItem) => void;
  onClose: () => void;
}

export const FileQuickSearchModal: React.FC<FileQuickSearchModalProps> = ({
  inputRef,
  query,
  selectedIdx,
  results,
  onQueryChange,
  onSelectedIdxChange,
  onSelectItem,
  onClose,
}) => {
  return (
    <div className="rp-quick-search" role="region" aria-label="Quick Open file">
      <div className="rp-quick-search-input-row">
        <input
          ref={inputRef}
          type="text"
          className="rp-filter-input rp-quick-search-input"
          value={query}
          onChange={(e) => {
            onQueryChange(e.target.value);
            onSelectedIdxChange(0);
          }}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              onClose();
              return;
            }
            if (e.key === "ArrowDown") {
              e.preventDefault();
              if (results.length > 0) {
                onSelectedIdxChange((i) => (i + 1) % results.length);
              }
              return;
            }
            if (e.key === "ArrowUp") {
              e.preventDefault();
              if (results.length > 0) {
                onSelectedIdxChange((i) => (i - 1 + results.length) % results.length);
              }
              return;
            }
            if (e.key === "Enter") {
              e.preventDefault();
              const chosen = results[selectedIdx] ?? results[0];
              if (chosen) {
                onSelectItem(chosen);
              }
            }
          }}
          placeholder="Jump to file or path:line… (Enter to open, Esc to close)"
        />
        <button
          type="button"
          className="rp-quick-search-close"
          aria-label="Close quick open"
          onClick={onClose}
        >
          ✕
        </button>
      </div>
      <div className="rp-quick-search-list" role="listbox">
        {results.length === 0 ? (
          <div className="rp-quick-search-empty">
            No matching loaded files. Type a relative path (e.g. <code>src/app.ts:42</code>) to jump
            directly.
          </div>
        ) : (
          results.map((item, idx) => (
            <button
              key={`${item.directOpen ? "direct:" : ""}${item.rel_path}`}
              type="button"
              role="option"
              aria-selected={idx === selectedIdx}
              className={`rp-quick-search-item ${idx === selectedIdx ? "is-selected" : ""}`}
              onMouseEnter={() => onSelectedIdxChange(idx)}
              onClick={() => onSelectItem(item)}
            >
              <span className="rp-quick-search-name truncate">
                {item.directOpen ? `Open ${item.rel_path}` : item.name}
                {item.line ? `:${item.line}` : ""}
              </span>
              <span className="rp-quick-search-meta">
                {!item.directOpen && item.rel_path !== item.name && (
                  <span className="rp-quick-search-path truncate">{item.rel_path}</span>
                )}
                {item.git_status && (
                  <span className={`rp-git-badge ${gitStatusTone(item.git_status)}`}>
                    {item.git_status}
                  </span>
                )}
              </span>
            </button>
          ))
        )}
      </div>
    </div>
  );
};
