import React, { useEffect, useMemo, useState } from "react";
import { emitToast } from "../../lib/toast";
import { useWorkforceStore, workforceActions } from "../../state/workforceStore";
import type {
  AutonomyTier,
  DryRunReport,
  SpecialistArchetype,
  SpecialistTemplateRecord,
} from "../../types/jarvis";

interface GuidedSpecialistDrawerProps {
  open: boolean;
  initialTemplate?: SpecialistTemplateRecord | null;
  onClose: () => void;
  onActivated?: (agentId: string) => void;
}

function defaultTierForArchetype(archetype: SpecialistArchetype): AutonomyTier {
  if (archetype === "researcher" || archetype === "sentinel") return "observe";
  return "recommend";
}

export const GuidedSpecialistDrawer: React.FC<GuidedSpecialistDrawerProps> = ({
  open,
  initialTemplate,
  onClose,
  onActivated,
}) => {
  const { templates, integrations } = useWorkforceStore();

  const initialArch = (initialTemplate?.id as SpecialistArchetype) || "engineer";
  const [step, setStep] = useState<1 | 2 | 3>(1);
  const [archetype, setArchetype] = useState<SpecialistArchetype>(initialArch);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [instructions, setInstructions] = useState("");
  const [autonomyTier, setAutonomyTier] = useState<AutonomyTier>(
    initialTemplate?.default_autonomy_tier ?? defaultTierForArchetype(initialArch)
  );
  const [selectedMcps, setSelectedMcps] = useState<string[]>(
    initialTemplate?.recommended_mcp_servers ?? []
  );
  const [wikiRead, setWikiRead] = useState(true);
  const [playbookEnabled, setPlaybookEnabled] = useState(true);

  const [draftId, setDraftId] = useState<string | null>(null);
  const [warningNote, setWarningNote] = useState<string | null>(null);
  const [dryRunPrompt, setDryRunPrompt] = useState("");
  const [dryRunReport, setDryRunReport] = useState<DryRunReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    const arch = (initialTemplate?.id as SpecialistArchetype) || "engineer";
    setStep(1);
    setArchetype(arch);
    setName("");
    setDescription("");
    setInstructions("");
    setAutonomyTier(
      initialTemplate?.default_autonomy_tier ?? defaultTierForArchetype(arch)
    );
    setSelectedMcps(initialTemplate?.recommended_mcp_servers ?? []);
    setWikiRead(true);
    setPlaybookEnabled(true);
    setDraftId(null);
    setWarningNote(null);
    setDryRunPrompt("");
    setDryRunReport(null);
    setError(null);
  }, [open, initialTemplate]);

  const selectedTemplate = useMemo(
    () => templates.find((t) => t.id === archetype) ?? templates[0],
    [templates, archetype]
  );

  if (!open) return null;

  const handleSelectArchetype = (next: SpecialistArchetype) => {
    setArchetype(next);
    const tpl = templates.find((t) => t.id === next);
    setAutonomyTier(tpl?.default_autonomy_tier ?? defaultTierForArchetype(next));
  };

  const toggleMcp = (id: string) => {
    setSelectedMcps((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]
    );
  };

  const handleCreateDraft = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim() || !description.trim() || busy) return;
    setBusy(true);
    setError(null);
    setWarningNote(null);
    try {
      const effectiveInstructions =
        instructions.trim() ||
        selectedTemplate?.template_markdown?.trim() ||
        `# ${name.trim()} Runbook\n\n${description.trim()}`;
      const res = await workforceActions.draftSpecialist({
        name: name.trim(),
        description: description.trim(),
        archetype,
        autonomy_tier: autonomyTier,
        instructions: effectiveInstructions,
        mcp_servers: selectedMcps,
        default_budget: selectedTemplate?.default_budget ?? undefined,
        memory_scope: {
          read_scopes: [],
          wiki_read: wikiRead,
          wiki_write_prefixes: [],
          playbook_enabled: playbookEnabled,
        },
      });
      if (res.status === "duplicate_detected" && res.existing_id) {
        setWarningNote(
          `Existing specialist "${res.existing_id}" already matches this job${
            res.archived ? " (archived)" : ""
          }. Consider updating it instead of duplicating.`
        );
        setDraftId(res.existing_id);
        setStep(2);
      } else if (res.sprawl_warning) {
        setWarningNote(
          `Sprawl check: ${res.sprawl_warning}. One-time reminders belong in Tasks; one-off work belongs in Missions.`
        );
        if (res.id) {
          setDraftId(res.id);
          setStep(2);
        }
      } else {
        const createdId = res.id ?? res.agent?.id ?? name.trim().toLowerCase().replace(/\W+/g, "-");
        setDraftId(createdId);
        setStep(2);
        emitToast({ kind: "ok", title: "Draft specialist created", detail: createdId });
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to draft specialist.");
    } finally {
      setBusy(false);
    }
  };

  const handleRunDryRun = async () => {
    if (!draftId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const report = await workforceActions.dryRunSpecialist(draftId, {
        prompt: dryRunPrompt.trim() || undefined,
      });
      setDryRunReport(report);
      setStep(3);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Dry-run failed.");
    } finally {
      setBusy(false);
    }
  };

  const handleActivate = async () => {
    if (!draftId || busy) return;
    setBusy(true);
    setError(null);
    try {
      await workforceActions.activateSpecialist(draftId, { enable_triggers: true });
      emitToast({ kind: "ok", title: "Specialist activated", detail: draftId });
      onActivated?.(draftId);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Activation failed.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="sf-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Guided Specialist Creation"
      onClick={(e) => e.target === e.currentTarget && onClose()}
    >
      <div className="sf-drawer-card">
        <div className="sf-modal-head">
          <div>
            <h3>Create &amp; Dry-Run Specialist</h3>
            <p className="sf-modal-subtitle">
              Draft a contract, verify boundaries in Observe mode, then activate.
            </p>
          </div>
          <button
            type="button"
            className="sf-modal-close"
            aria-label="Close"
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <ol className="sf-stepper" aria-label="Specialist creation progress">
          {(
            [
              [1, "Draft Contract"],
              [2, "Dry-Run Check"],
              [3, "Activate"],
            ] as Array<[1 | 2 | 3, string]>
          ).map(([idx, label]) => {
            const stateClass = step === idx ? "is-active" : step > idx ? "is-done" : "";
            return (
              <li
                key={idx}
                className={`sf-step-pill ${stateClass}`}
                aria-current={step === idx ? "step" : undefined}
              >
                <span className="sf-step-num">{step > idx ? "✓" : idx}</span>
                <span className="truncate">{label}</span>
              </li>
            );
          })}
        </ol>

        {error && (
          <div className="sf-alert-banner sf-alert-err" role="alert">
            <span>{error}</span>
          </div>
        )}
        {warningNote && (
          <div className="sf-alert-banner sf-alert-warn" role="status">
            <span>{warningNote}</span>
          </div>
        )}

        {step === 1 && (
          <form className="sf-drawer-body" onSubmit={(e) => void handleCreateDraft(e)}>
            <div className="sf-field">
              <span>Starter Archetype</span>
              <div className="sf-pill-row">
                {(["engineer", "researcher", "sentinel", "analyst", "custom"] as SpecialistArchetype[]).map(
                  (a) => (
                    <button
                      key={a}
                      type="button"
                      className={`sf-chip-btn ${archetype === a ? "active" : ""}`}
                      onClick={() => handleSelectArchetype(a)}
                    >
                      {a.charAt(0).toUpperCase() + a.slice(1)}
                    </button>
                  )
                )}
              </div>
              {selectedTemplate && (
                <div className="sf-template-hint">
                  {selectedTemplate.description} · Default tier:{" "}
                  <strong>{selectedTemplate.default_autonomy_tier}</strong>
                </div>
              )}
            </div>

            <div className="sf-field-grid">
              <label className="sf-field">
                <span>Specialist Name</span>
                <input
                  type="text"
                  className="sf-input"
                  required
                  placeholder="e.g. PR Security Reviewer"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                />
              </label>

              <label className="sf-field">
                <span>Default Autonomy Tier</span>
                <select
                  className="sf-select"
                  value={autonomyTier}
                  onChange={(e) => setAutonomyTier(e.target.value as AutonomyTier)}
                >
                  <option value="observe">Observe (read-only; mutations denied)</option>
                  <option value="recommend">Recommend (pause for approval on mutations)</option>
                  <option value="execute">Execute (autonomous within scoped tools)</option>
                </select>
              </label>
            </div>

            <label className="sf-field">
              <span>Job Description</span>
              <input
                type="text"
                className="sf-input"
                required
                placeholder="Concrete recurring job this specialist owns…"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
              />
            </label>

            <label className="sf-field">
              <span>Runbook Instructions (optional — Jarvis fills defaults)</span>
              <textarea
                className="sf-textarea"
                rows={4}
                placeholder="1. Inspect target repo or alert…&#10;2. Produce a structured summary…"
                value={instructions}
                onChange={(e) => setInstructions(e.target.value)}
              />
            </label>

            {integrations.length > 0 && (
              <div className="sf-field">
                <span>Allowed MCP Servers</span>
                <div className="sf-pill-row">
                  {integrations.map((mcp) => (
                    <button
                      key={mcp.id}
                      type="button"
                      className={`sf-chip-btn ${selectedMcps.includes(mcp.id) ? "active" : ""}`}
                      onClick={() => toggleMcp(mcp.id)}
                    >
                      {mcp.name}
                      {!mcp.enabled ? " (disabled)" : ""}
                    </button>
                  ))}
                </div>
              </div>
            )}

            <div className="sf-checkbox-row">
              <label>
                <input
                  type="checkbox"
                  checked={wikiRead}
                  onChange={(e) => setWikiRead(e.target.checked)}
                />{" "}
                Allow reading Personal Wiki KB
              </label>
              <label>
                <input
                  type="checkbox"
                  checked={playbookEnabled}
                  onChange={(e) => setPlaybookEnabled(e.target.checked)}
                />{" "}
                Maintain Specialist Playbook (<code>wiki/playbooks/</code>)
              </label>
            </div>

            <div className="sf-modal-foot">
              <button type="button" className="btn-ghost" onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                className="btn-primary"
                disabled={busy || !name.trim() || !description.trim()}
              >
                {busy ? "Drafting…" : "Save Draft & Continue →"}
              </button>
            </div>
          </form>
        )}

        {step === 2 && (
          <div className="sf-drawer-body">
            <p className="sf-info-callout">
              Draft <code>@{draftId}</code> is saved in safe draft mode (never scheduled). Run a
              simulated <strong>Observe-tier Dry-Run</strong> to verify tools, MCP access, and
              approval boundaries before activation.
            </p>
            <label className="sf-field">
              <span>Sample Dry-Run Prompt (optional)</span>
              <textarea
                className="sf-textarea"
                rows={3}
                placeholder="Leave blank to run default verification prompt…"
                value={dryRunPrompt}
                onChange={(e) => setDryRunPrompt(e.target.value)}
              />
            </label>
            <div className="sf-modal-foot sf-modal-foot-split">
              <button type="button" className="btn-ghost" onClick={() => setStep(1)}>
                ← Back
              </button>
              <div className="sf-btn-group">
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={busy}
                  onClick={() => setStep(3)}
                >
                  Skip to Activate
                </button>
                <button
                  type="button"
                  className="btn-primary"
                  disabled={busy}
                  onClick={() => void handleRunDryRun()}
                >
                  {busy ? "Running Dry-Run…" : "Run Safe Dry-Run"}
                </button>
              </div>
            </div>
          </div>
        )}

        {step === 3 && (
          <div className="sf-drawer-body">
            {dryRunReport ? (
              <div className="sf-dryrun-report">
                <div className="sf-title-row">
                  <span
                    className={`sf-status-pill ${
                      dryRunReport.passed ? "sf-tone-ok" : "sf-tone-warn"
                    }`}
                  >
                    {dryRunReport.passed ? "Dry-Run Passed" : "Review Warnings"}
                  </span>
                  <span className="sf-dryrun-metrics">
                    {dryRunReport.tokens_used.toLocaleString()} tokens ·{" "}
                    {(dryRunReport.duration_ms / 1000).toFixed(1)}s
                  </span>
                </div>
                <p className="sf-dryrun-summary">{dryRunReport.summary}</p>
                {dryRunReport.observed_tools.length > 0 && (
                  <div className="sf-dryrun-section">
                    <span className="section-label">OBSERVED TOOLS</span>
                    <div className="sf-pill-row">
                      {dryRunReport.observed_tools.map((t) => (
                        <span key={t} className="sf-mini-tag">
                          {t}
                        </span>
                      ))}
                    </div>
                  </div>
                )}
                {dryRunReport.would_require_approval.length > 0 && (
                  <div className="sf-dryrun-section">
                    <span className="section-label">WOULD REQUIRE APPROVAL IN LIVE MODE</span>
                    <div className="sf-pill-row">
                      {dryRunReport.would_require_approval.map((t) => (
                        <span key={t} className="sf-mini-tag sf-tag-warn">
                          {t}
                        </span>
                      ))}
                    </div>
                  </div>
                )}
                {dryRunReport.would_be_denied.length > 0 && (
                  <div className="sf-dryrun-section">
                    <span className="section-label">BLOCKED BY POLICY</span>
                    <div className="sf-pill-row">
                      {dryRunReport.would_be_denied.map((t) => (
                        <span key={t} className="sf-mini-tag sf-tag-err">
                          {t}
                        </span>
                      ))}
                    </div>
                  </div>
                )}
                {dryRunReport.warnings.length > 0 && (
                  <ul className="sf-warning-list">
                    {dryRunReport.warnings.map((w, i) => (
                      <li key={i}>{w}</li>
                    ))}
                  </ul>
                )}
              </div>
            ) : (
              <p className="sf-info-callout">
                Ready to activate <code>@{draftId}</code>. Activating enables triggers and adds the
                specialist to Jarvis&rsquo;s active workforce.
              </p>
            )}

            <div className="sf-modal-foot sf-modal-foot-split">
              <button type="button" className="btn-ghost" onClick={() => setStep(2)}>
                ← Re-run Dry-Run
              </button>
              <button
                type="button"
                className="btn-primary"
                disabled={busy}
                onClick={() => void handleActivate()}
              >
                {busy ? "Activating…" : "Activate Specialist"}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
