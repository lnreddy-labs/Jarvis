import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ProviderInfo, ProvidersStatusResponse } from "../types/jarvis";

export interface ProviderSwitcherProps {
  connected: boolean;
  fallbackProviderName: string;
  providersStatus: ProvidersStatusResponse | null;
  switching?: boolean;
  refreshing?: boolean;
  placement?: "up" | "down";
  onSelectProvider: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders?: () => Promise<void>;
}

function formatErrorMessage(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  const match = raw.match(/^HTTP \d+:\s*(.*)$/s);
  if (match) {
    const body = match[1].trim();
    try {
      const parsed = JSON.parse(body) as { error?: string; message?: string };
      if (parsed.error) return parsed.error;
      if (parsed.message) return parsed.message;
    } catch {
      if (body) return body;
    }
  }
  return raw || "Failed to switch provider.";
}

export const ProviderSwitcher: React.FC<ProviderSwitcherProps> = ({
  connected,
  fallbackProviderName,
  providersStatus,
  switching = false,
  refreshing = false,
  placement = "up",
  onSelectProvider,
  onRefreshProviders,
}) => {
  const [open, setOpen] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [localRefreshing, setLocalRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [viewedProviderId, setViewedProviderId] = useState<string>("");
  const [modelFilter, setModelFilter] = useState("");
  const [customModel, setCustomModel] = useState("");
  const containerRef = useRef<HTMLDivElement | null>(null);

  const providers = providersStatus?.providers ?? [];
  const activeProviderId = providersStatus?.active_provider ?? "";
  const activeModel = providersStatus?.active_model ?? "";
  const activeLabel = providersStatus?.active_label || activeProviderId || fallbackProviderName;

  const activeProviderObj = useMemo(
    () => providers.find((p) => p.active || p.id === activeProviderId) ?? null,
    [providers, activeProviderId]
  );

  // Sync viewed provider tab when popover opens or active provider changes
  useEffect(() => {
    if (open) {
      setViewedProviderId(activeProviderId || providers[0]?.id || "");
      setModelFilter("");
      setError(null);
    }
  }, [open, activeProviderId, providers]);

  useEffect(() => {
    if (!open) return;

    const handlePointerDown = (event: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
      }
    };

    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  const viewedProvider: ProviderInfo | null = useMemo(() => {
    if (providers.length === 0) return null;
    return (
      providers.find((p) => p.id === viewedProviderId) ??
      activeProviderObj ??
      providers[0] ??
      null
    );
  }, [providers, viewedProviderId, activeProviderObj]);

  const effectiveModels = useMemo(() => {
    if (!viewedProvider) return [];
    const base = [...(viewedProvider.available_models ?? [])];
    if (viewedProvider.default_model && !base.includes(viewedProvider.default_model)) {
      base.unshift(viewedProvider.default_model);
    }
    const isViewingActive = viewedProvider.id === activeProviderId;
    if (isViewingActive && activeModel && !base.includes(activeModel)) {
      base.unshift(activeModel);
    }
    return base;
  }, [viewedProvider, activeProviderId, activeModel]);

  const filteredModels = useMemo(() => {
    const q = modelFilter.trim().toLowerCase();
    if (!q) return effectiveModels;
    return effectiveModels.filter((m) => m.toLowerCase().includes(q));
  }, [effectiveModels, modelFilter]);

  const isBusy = switching || busyKey !== null;
  const isRefreshing = refreshing || localRefreshing;

  const displayProviderName = activeProviderObj?.label || activeProviderId || activeLabel;
  const triggerText = !connected
    ? "Daemon offline"
    : providersStatus
      ? activeModel || displayProviderName
      : fallbackProviderName;

  const triggerTitle = !connected
    ? "Daemon offline"
    : providersStatus
      ? `${activeLabel}${activeModel ? ` (${activeModel})` : ""} — click to switch provider & model`
      : fallbackProviderName;

  const dotStatusClass = !connected
    ? "offline"
    : activeProviderObj && !activeProviderObj.configured
      ? "warn"
      : "online";

  const handleSelect = async (providerId: string, model?: string) => {
    setError(null);
    setBusyKey(model ? `${providerId}:${model}` : providerId);
    try {
      await onSelectProvider(providerId, model);
      setCustomModel("");
      setOpen(false);
    } catch (err) {
      setError(formatErrorMessage(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRefresh = async () => {
    if (!onRefreshProviders || isRefreshing) return;
    setError(null);
    setLocalRefreshing(true);
    try {
      await onRefreshProviders();
    } catch (err) {
      setError(formatErrorMessage(err));
    } finally {
      setLocalRefreshing(false);
    }
  };

  const handleCustomModelSubmit = (e: React.FormEvent, provider: ProviderInfo) => {
    e.preventDefault();
    const trimmed = customModel.trim();
    if (!trimmed || isBusy) return;
    void handleSelect(provider.id, trimmed);
  };

  return (
    <div className={`provider-switcher placement-${placement}`} ref={containerRef}>
      <button
        type="button"
        className={`provider-pill ${open ? "open" : ""}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        title={triggerTitle}
        onClick={() => {
          setError(null);
          setOpen((prev) => !prev);
        }}
      >
        <span className={`dot ${dotStatusClass}`} />
        <span className="provider-pill-label truncate">{triggerText}</span>
        <svg
          className={`provider-chevron ${open ? "open" : ""}`}
          width="12"
          height="12"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <polyline points="6 9 12 15 18 9" />
        </svg>
      </button>

      {open && (
        <div
          className={`provider-popover popover-${placement}`}
          role="dialog"
          aria-label="Select LLM provider and model"
        >
          <div className="provider-popover-header">
            <div className="provider-popover-title-group">
              <span className="provider-popover-kicker">
                {providers.length <= 1 ? "COPILOT SDK MODELS" : "MODEL & PROVIDER"}
              </span>
              {viewedProvider?.models_live && (
                <span className="provider-live-badge" title="Live model catalog fetched from provider API">
                  Live
                </span>
              )}
              {isBusy && <span className="provider-switching-label">Switching…</span>}
            </div>
            {onRefreshProviders && connected && (
              <button
                type="button"
                className={`provider-refresh-btn ${isRefreshing ? "spinning" : ""}`}
                title="Refresh live model catalog from providers"
                aria-label="Refresh models"
                disabled={isRefreshing}
                onClick={() => void handleRefresh()}
              >
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <polyline points="23 4 23 10 17 10" />
                  <polyline points="1 20 1 14 7 14" />
                  <path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15" />
                </svg>
              </button>
            )}
          </div>

          {error && (
            <div className="provider-switcher-error" role="alert">
              <span className="provider-switcher-error-text">{error}</span>
              <button
                type="button"
                className="provider-error-dismiss"
                aria-label="Dismiss error"
                onClick={() => setError(null)}
              >
                ×
              </button>
            </div>
          )}

          {!connected ? (
            <div className="provider-empty-note">
              Daemon is offline. Start <code>jarvisd</code> to switch providers.
            </div>
          ) : providers.length === 0 ? (
            <div className="provider-empty-note">No providers reported by daemon.</div>
          ) : (
            <>
              {providers.length > 1 && (
                <div className="provider-tabs" role="tablist" aria-label="Providers">
                  {providers.map((provider) => {
                    const isActive = provider.active || provider.id === activeProviderId;
                    const isViewed = viewedProvider?.id === provider.id;
                    return (
                      <button
                        key={provider.id}
                        type="button"
                        role="tab"
                        aria-selected={isViewed}
                        className={`provider-tab ${isViewed ? "viewed" : ""} ${isActive ? "is-active-provider" : ""}`}
                        onClick={() => {
                          setViewedProviderId(provider.id);
                          setModelFilter("");
                          setError(null);
                        }}
                      >
                        <span
                          className={`provider-tab-dot ${provider.configured ? "ready" : "needs-key"}`}
                          title={provider.configured ? "Ready" : "Needs key"}
                        />
                        <span className="provider-tab-name truncate">{provider.label}</span>
                        {isActive && <span className="provider-tab-active-mark" aria-label="Active">●</span>}
                      </button>
                    );
                  })}
                </div>
              )}

              {viewedProvider && (
                <div className="provider-detail-panel">
                  <div className="provider-detail-meta">
                    <span
                      className={`provider-status-pill ${
                        viewedProvider.configured ? "ready" : "needs-key"
                      }`}
                    >
                      <span className={`dot ${viewedProvider.configured ? "online" : "warn"}`} />
                      {viewedProvider.configured ? "Ready" : "Needs auth"}
                    </span>
                    <span className="provider-kind-tag">
                      {viewedProvider.kind === "copilot_byok"
                        ? "BYOK"
                        : viewedProvider.kind === "copilot"
                          ? "GitHub Copilot"
                          : viewedProvider.kind}
                    </span>
                    {viewedProvider.status_note && (
                      <span className="provider-status-note truncate" title={viewedProvider.status_note}>
                        {viewedProvider.status_note}
                      </span>
                    )}
                  </div>

                  {effectiveModels.length > 5 && (
                    <div className="provider-model-search">
                      <input
                        type="text"
                        value={modelFilter}
                        onChange={(e) => setModelFilter(e.target.value)}
                        placeholder={`Filter ${effectiveModels.length} models...`}
                        aria-label="Filter models"
                      />
                    </div>
                  )}

                  <div className="provider-model-list" role="listbox" aria-label={`Models for ${viewedProvider.label}`}>
                    {filteredModels.length === 0 ? (
                      <div className="provider-empty-note">No models match “{modelFilter}”.</div>
                    ) : (
                      filteredModels.map((model) => {
                        const isCurrent =
                          viewedProvider.id === activeProviderId && model === activeModel;
                        const isDefault = model === viewedProvider.default_model;
                        const isSelectingThis = busyKey === `${viewedProvider.id}:${model}`;
                        return (
                          <button
                            key={model}
                            type="button"
                            role="option"
                            aria-selected={isCurrent}
                            disabled={isBusy}
                            className={`provider-model-row ${isCurrent ? "active" : ""}`}
                            onClick={() => void handleSelect(viewedProvider.id, model)}
                          >
                            <span className="provider-model-id truncate">{model}</span>
                            <span className="provider-model-right">
                              {isDefault && !isCurrent && (
                                <span className="provider-model-default-tag">default</span>
                              )}
                              {isSelectingThis ? (
                                <span className="provider-model-spinner">…</span>
                              ) : isCurrent ? (
                                <span className="provider-model-check" aria-label="Selected">
                                  ✓
                                </span>
                              ) : null}
                            </span>
                          </button>
                        );
                      })
                    )}
                  </div>

                  <form
                    className="provider-custom-form"
                    onSubmit={(e) => handleCustomModelSubmit(e, viewedProvider)}
                  >
                    <input
                      type="text"
                      value={customModel}
                      disabled={isBusy}
                      onChange={(e) => setCustomModel(e.target.value)}
                      placeholder="Custom model ID..."
                      aria-label={`Custom model for ${viewedProvider.label}`}
                    />
                    <button
                      type="submit"
                      className="btn-secondary-sm"
                      disabled={isBusy || !customModel.trim()}
                    >
                      Use
                    </button>
                  </form>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
};
