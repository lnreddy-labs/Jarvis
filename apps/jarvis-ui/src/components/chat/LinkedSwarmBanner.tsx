import React, { useState } from "react";
import type { LinkedSwarmMeta } from "./types";

export interface LinkedSwarmBannerProps {
  linkedSwarmMeta: LinkedSwarmMeta | null;
  onOpenSwarmBoard?: (swarmId?: string) => void;
  onStopSwarm?: (swarmId: string) => Promise<void>;
}

export const LinkedSwarmBanner: React.FC<LinkedSwarmBannerProps> = ({
  linkedSwarmMeta,
  onOpenSwarmBoard,
  onStopSwarm,
}) => {
  const [stoppingLinkedSwarm, setStoppingLinkedSwarm] = useState(false);

  if (!linkedSwarmMeta) return null;

  return (
    <div
      className={`mc-swarm-banner status-${linkedSwarmMeta.status}`}
      role="region"
      aria-label="Linked Swarm status"
    >
      <div className="mc-swarm-banner-left">
        <span
          className={`mc-swarm-banner-dot status-${linkedSwarmMeta.status}`}
          aria-hidden="true"
        />
        <span
          className="mc-swarm-banner-title truncate"
          title={linkedSwarmMeta.swarm.goal || linkedSwarmMeta.swarm.title}
        >
          {linkedSwarmMeta.roleLabel}
        </span>
        <span className="mc-swarm-banner-stats">
          {linkedSwarmMeta.statsLabel}
          {linkedSwarmMeta.blockedCount > 0 && (
            <>
              {" · "}
              <span className="mc-swarm-banner-stat-warn">
                {linkedSwarmMeta.blockedCount} waiting approval
              </span>
            </>
          )}
          {linkedSwarmMeta.errorCount > 0 && (
            <>
              {" · "}
              <span className="mc-swarm-banner-stat-err">
                {linkedSwarmMeta.errorCount} failed
              </span>
            </>
          )}
        </span>
      </div>
      <div className="mc-swarm-banner-actions">
        {linkedSwarmMeta.hasActiveWorkers && onStopSwarm && (
          <button
            type="button"
            className="mc-swarm-banner-stop"
            disabled={stoppingLinkedSwarm}
            onClick={async () => {
              if (stoppingLinkedSwarm) return;
              setStoppingLinkedSwarm(true);
              try {
                await onStopSwarm(linkedSwarmMeta.swarm.id);
              } finally {
                setStoppingLinkedSwarm(false);
              }
            }}
            title="Cancel all active workers in this swarm"
          >
            {stoppingLinkedSwarm ? "Stopping…" : "Stop Swarm"}
          </button>
        )}
        {onOpenSwarmBoard && (
          <button
            type="button"
            className="mc-swarm-banner-cta"
            onClick={() => onOpenSwarmBoard(linkedSwarmMeta.swarm.id)}
          >
            Open Swarm Board →
          </button>
        )}
      </div>
    </div>
  );
};
