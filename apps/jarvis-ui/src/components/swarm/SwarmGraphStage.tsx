import React, { useEffect, useMemo, useState } from "react";
import type { SwarmMessageRecord, SwarmRecord } from "../../types/jarvis";
import { MarkdownBody } from "../MarkdownBody";
import { RefreshIcon } from "./SwarmPrimitives";
import {
  extractMentions,
  formatClockTime,
  formatKindLabel,
  normalizeSwarmStatus,
  normalizeWorkerStatus,
  type StageView,
} from "./types";

export interface SwarmGraphStageProps {
  activeSwarm: SwarmRecord;
  messages: SwarmMessageRecord[];
  isEmbedded: boolean;
  loadingDetail: boolean;
  onSelectStageView: (view: StageView) => void;
  onMentionClick: (mention: string) => void;
  onRefreshSwarm: (swarmId: string) => void;
}

interface GraphNode {
  id: string;
  label: string;
  kind: "coordinator" | "worker" | "user" | "other";
  status: string;
  workerId: string | null;
  x: number;
  y: number;
  sent: number;
  received: number;
}

interface GraphEdge {
  key: string;
  from: string;
  to: string;
  weight: number;
  isActiveInSelected: boolean;
  hasReverse: boolean;
}

const SVG_WIDTH = 720;
const SVG_HEIGHT = 380;
const CENTER_X = SVG_WIDTH / 2;
const CENTER_Y = SVG_HEIGHT / 2;
const RADIUS_X = 248;
const RADIUS_Y = 136;

function cleanHandle(raw: string): string {
  return raw.trim().replace(/^@+/, "").toLowerCase();
}

function getNodeStatusColor(node: GraphNode): string {
  if (node.kind === "coordinator") return "var(--accent)";
  if (node.kind === "user") return "var(--ok)";
  switch (node.status) {
    case "working":
    case "active":
      return "var(--accent)";
    case "blocked":
    case "paused":
      return "var(--warn)";
    case "done":
    case "completed":
      return "var(--ok)";
    case "error":
    case "failed":
      return "var(--err)";
    default:
      return "var(--text-2)";
  }
}

export const SwarmGraphStage: React.FC<SwarmGraphStageProps> = ({
  activeSwarm,
  messages,
  isEmbedded,
  loadingDetail,
  onSelectStageView,
  onMentionClick,
  onRefreshSwarm,
}) => {
  const totalPosts = messages.length;
  const [followLive, setFollowLive] = useState(true);
  const [replayIndex, setReplayIndex] = useState(totalPosts);
  const [isPlaying, setIsPlaying] = useState(false);
  const [focusedNodeId, setFocusedNodeId] = useState<string | null>(null);

  // Reset state when switching swarms
  useEffect(() => {
    setFollowLive(true);
    setReplayIndex(messages.length);
    setIsPlaying(false);
    setFocusedNodeId(null);
  }, [activeSwarm.id, messages.length === 0]);

  // Keep replay pinned to latest when following live
  useEffect(() => {
    if (followLive) {
      setReplayIndex(totalPosts);
    } else if (replayIndex > totalPosts) {
      setReplayIndex(totalPosts);
    }
  }, [followLive, totalPosts, replayIndex]);

  // Auto-advance timer when playing timeline replay
  useEffect(() => {
    if (!isPlaying || totalPosts === 0) return;
    const id = window.setInterval(() => {
      setReplayIndex((prev) => {
        if (prev >= totalPosts) {
          setIsPlaying(false);
          setFollowLive(true);
          return totalPosts;
        }
        return prev + 1;
      });
    }, 950);
    return () => window.clearInterval(id);
  }, [isPlaying, totalPosts]);

  const effectiveIndex = totalPosts === 0 ? 0 : Math.min(Math.max(replayIndex, 1), totalPosts);
  const visibleMessages = useMemo(
    () => (effectiveIndex > 0 ? messages.slice(0, effectiveIndex) : []),
    [messages, effectiveIndex]
  );
  const selectedPost: SwarmMessageRecord | null =
    effectiveIndex > 0 ? messages[effectiveIndex - 1] ?? null : null;

  const { nodes, edges, nodeMap } = useMemo(() => {
    const workerByHandle = new Map(
      activeSwarm.workers.map((w) => [cleanHandle(w.roster_name), w])
    );

    // Collect all handles: coordinator + current workers + any historical senders/mentions
    const extraHandles = new Set<string>();
    for (const msg of messages) {
      const s = cleanHandle(msg.sender);
      if (s && s !== "coordinator" && !workerByHandle.has(s)) {
        extraHandles.add(s);
      }
      for (const m of extractMentions(msg)) {
        const mh = cleanHandle(m);
        if (mh && mh !== "all" && mh !== "coordinator" && !workerByHandle.has(mh)) {
          extraHandles.add(mh);
        }
      }
    }

    const ringHandles: string[] = [
      ...activeSwarm.workers.map((w) => cleanHandle(w.roster_name)),
      ...Array.from(extraHandles).sort(),
    ];
    const dedupRing = Array.from(new Set(ringHandles.filter((h) => h && h !== "coordinator")));

    const sentCounts = new Map<string, number>();
    const recvCounts = new Map<string, number>();
    const edgeWeights = new Map<string, number>();
    const activeEdgeKeys = new Set<string>();

    const allTargetIds = ["coordinator", ...dedupRing];

    const recordMessage = (msg: SwarmMessageRecord, isSelected: boolean) => {
      const from = cleanHandle(msg.sender);
      if (!from) return;
      sentCounts.set(from, (sentCounts.get(from) ?? 0) + 1);
      const mentions = extractMentions(msg);
      const resolvedTargets = new Set<string>();
      for (const m of mentions) {
        const mh = cleanHandle(m);
        if (!mh) continue;
        if (mh === "all") {
          for (const target of allTargetIds) {
            if (target !== from) resolvedTargets.add(target);
          }
        } else if (mh !== from) {
          resolvedTargets.add(mh);
        }
      }
      for (const to of resolvedTargets) {
        recvCounts.set(to, (recvCounts.get(to) ?? 0) + 1);
        const key = `${from}->${to}`;
        edgeWeights.set(key, (edgeWeights.get(key) ?? 0) + 1);
        if (isSelected) {
          activeEdgeKeys.add(key);
        }
      }
    };

    visibleMessages.forEach((msg, idx) => {
      recordMessage(msg, idx === visibleMessages.length - 1);
    });

    const builtNodes: GraphNode[] = [
      {
        id: "coordinator",
        label: "@coordinator",
        kind: "coordinator",
        status: normalizeSwarmStatus(activeSwarm.status),
        workerId: null,
        x: CENTER_X,
        y: CENTER_Y,
        sent: sentCounts.get("coordinator") ?? 0,
        received: recvCounts.get("coordinator") ?? 0,
      },
    ];

    const count = Math.max(dedupRing.length, 1);
    dedupRing.forEach((handle, idx) => {
      const angle = (2 * Math.PI * idx) / count - Math.PI / 2;
      const worker = workerByHandle.get(handle) ?? null;
      const isUser = handle === "user";
      builtNodes.push({
        id: handle,
        label: isUser ? "user" : `@${worker?.roster_name ?? handle}`,
        kind: worker ? "worker" : isUser ? "user" : "other",
        status: worker ? normalizeWorkerStatus(worker.status) : isUser ? "active" : "stopped",
        workerId: worker?.id ?? null,
        x: CENTER_X + Math.cos(angle) * RADIUS_X,
        y: CENTER_Y + Math.sin(angle) * RADIUS_Y,
        sent: sentCounts.get(handle) ?? 0,
        received: recvCounts.get(handle) ?? 0,
      });
    });

    const map = new Map<string, GraphNode>(builtNodes.map((n) => [n.id, n]));

    const builtEdges: GraphEdge[] = [];
    for (const [key, weight] of edgeWeights.entries()) {
      const [from, to] = key.split("->");
      if (!map.has(from) || !map.has(to)) continue;
      builtEdges.push({
        key,
        from,
        to,
        weight,
        isActiveInSelected: activeEdgeKeys.has(key),
        hasReverse: edgeWeights.has(`${to}->${from}`),
      });
    }

    // Draw inactive edges first, active edges on top
    builtEdges.sort((a, b) => Number(a.isActiveInSelected) - Number(b.isActiveInSelected));

    return { nodes: builtNodes, edges: builtEdges, nodeMap: map };
  }, [activeSwarm, messages, visibleMessages]);

  const focusedNode = focusedNodeId ? nodeMap.get(focusedNodeId) ?? null : null;
  const maxWeight = edges.reduce((m, e) => Math.max(m, e.weight), 1);

  const handleOpenNodeThread = (node: GraphNode) => {
    if (node.kind === "coordinator") {
      onSelectStageView({ kind: "coordinator" });
    } else if (node.workerId) {
      onSelectStageView({ kind: "worker", workerId: node.workerId });
    }
  };

  const selectedSenderClean = selectedPost ? cleanHandle(selectedPost.sender) : null;
  const selectedMentions = selectedPost ? extractMentions(selectedPost) : [];

  return (
    <div className="swarm-graph-stage">
      {!isEmbedded && (
        <div className="swarm-stage-head">
          <div className="swarm-stage-head-left">
            <span className="swarm-stage-hash" aria-hidden="true">
              ◎
            </span>
            <h2 className="swarm-stage-title">Mentions Graph &amp; Timeline Replay</h2>
            <span className="swarm-pane-count">
              {nodes.length} nodes · {edges.length} edges
            </span>
          </div>
          <div className="swarm-stage-head-right">
            <button
              type="button"
              className="swarm-back-btn"
              onClick={() => onSelectStageView({ kind: "board" })}
            >
              # Board
            </button>
            <button
              type="button"
              className="swarm-icon-btn"
              disabled={loadingDetail}
              onClick={() => onRefreshSwarm(activeSwarm.id)}
              title="Refresh swarm graph"
              aria-label="Refresh swarm graph"
            >
              <RefreshIcon spinning={loadingDetail} />
            </button>
          </div>
        </div>
      )}

      <div className="swarm-graph-body">
        {/* Interactive SVG Mentions Graph */}
        <div className="swarm-graph-canvas-wrap">
          <svg
            className="swarm-graph-svg"
            viewBox={`0 0 ${SVG_WIDTH} ${SVG_HEIGHT}`}
            role="img"
            aria-label="Swarm mentions directed graph"
            onClick={() => setFocusedNodeId(null)}
          >
            <defs>
              <marker
                id="swarm-arrow-default"
                viewBox="0 0 10 10"
                refX="8.5"
                refY="5"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path d="M 0 1.5 L 10 5 L 0 8.5 z" fill="var(--text-2)" opacity="0.7" />
              </marker>
              <marker
                id="swarm-arrow-active"
                viewBox="0 0 10 10"
                refX="8.5"
                refY="5"
                markerWidth="6.5"
                markerHeight="6.5"
                orient="auto-start-reverse"
              >
                <path d="M 0 1.5 L 10 5 L 0 8.5 z" fill="var(--accent)" />
              </marker>
            </defs>

            {/* Directed weighted edges */}
            {edges.map((edge) => {
              const src = nodeMap.get(edge.from);
              const dst = nodeMap.get(edge.to);
              if (!src || !dst) return null;

              const dx = dst.x - src.x;
              const dy = dst.y - src.y;
              const dist = Math.hypot(dx, dy) || 1;
              const ux = dx / dist;
              const uy = dy / dist;

              const srcRadius = src.kind === "coordinator" ? 31 : 24;
              const dstRadius = dst.kind === "coordinator" ? 35 : 28;
              const x1 = src.x + ux * srcRadius;
              const y1 = src.y + uy * srcRadius;
              const x2 = dst.x - ux * dstRadius;
              const y2 = dst.y - uy * dstRadius;

              // Offset curve perpendicular to edge when bidirectional
              const curveOffset = edge.hasReverse ? 26 : 10;
              const mx = (x1 + x2) / 2 - uy * curveOffset;
              const my = (y1 + y2) / 2 + ux * curveOffset;

              // Midpoint of quadratic bezier at t=0.5
              const lx = 0.25 * x1 + 0.5 * mx + 0.25 * x2;
              const ly = 0.25 * y1 + 0.5 * my + 0.25 * y2;

              const dimmed =
                focusedNodeId !== null &&
                edge.from !== focusedNodeId &&
                edge.to !== focusedNodeId;

              const strokeWidth =
                1.3 + (edge.weight / maxWeight) * 2.4 + (edge.isActiveInSelected ? 0.9 : 0);

              return (
                <g
                  key={edge.key}
                  className={`swarm-graph-edge ${edge.isActiveInSelected ? "is-active" : ""} ${
                    dimmed ? "is-dimmed" : ""
                  }`}
                >
                  <path
                    d={`M ${x1.toFixed(1)} ${y1.toFixed(1)} Q ${mx.toFixed(1)} ${my.toFixed(
                      1
                    )} ${x2.toFixed(1)} ${y2.toFixed(1)}`}
                    fill="none"
                    stroke={edge.isActiveInSelected ? "var(--accent)" : "var(--text-2)"}
                    strokeOpacity={dimmed ? 0.14 : edge.isActiveInSelected ? 0.95 : 0.42}
                    strokeWidth={strokeWidth}
                    markerEnd={
                      edge.isActiveInSelected
                        ? "url(#swarm-arrow-active)"
                        : "url(#swarm-arrow-default)"
                    }
                  />
                  {!dimmed && (
                    <g transform={`translate(${lx.toFixed(1)}, ${ly.toFixed(1)})`}>
                      <rect
                        x="-10"
                        y="-8"
                        width="20"
                        height="16"
                        rx="8"
                        className={`swarm-graph-weight-bg ${
                          edge.isActiveInSelected ? "is-active" : ""
                        }`}
                      />
                      <text
                        textAnchor="middle"
                        dominantBaseline="central"
                        className={`swarm-graph-weight-text ${
                          edge.isActiveInSelected ? "is-active" : ""
                        }`}
                      >
                        {edge.weight}
                      </text>
                    </g>
                  )}
                </g>
              );
            })}

            {/* Nodes */}
            {nodes.map((node) => {
              const r = node.kind === "coordinator" ? 28 : 22;
              const isSelectedSender = selectedSenderClean === node.id;
              const isFocused = focusedNodeId === node.id;
              const color = getNodeStatusColor(node);

              return (
                <g
                  key={node.id}
                  transform={`translate(${node.x.toFixed(1)}, ${node.y.toFixed(1)})`}
                  className={`swarm-graph-node ${isFocused ? "is-focused" : ""} ${
                    isSelectedSender ? "is-sender" : ""
                  }`}
                  onClick={(e) => {
                    e.stopPropagation();
                    setFocusedNodeId((prev) => (prev === node.id ? null : node.id));
                  }}
                  style={{ cursor: "pointer" }}
                >
                  {(isSelectedSender || isFocused) && (
                    <circle
                      r={r + 6}
                      fill="none"
                      stroke="var(--accent)"
                      strokeWidth={isFocused ? 2 : 1.5}
                      strokeDasharray={isFocused ? undefined : "4 3"}
                      opacity={0.85}
                    />
                  )}
                  <circle
                    r={r}
                    className="swarm-graph-node-circle"
                    stroke={color}
                    strokeWidth={node.kind === "coordinator" ? 2.5 : 2}
                  />
                  <circle cx={r * 0.68} cy={-r * 0.68} r={4.5} fill={color} />
                  <text
                    y={-2}
                    textAnchor="middle"
                    dominantBaseline="central"
                    className="swarm-graph-node-count"
                  >
                    {node.sent}↑ {node.received}↓
                  </text>
                  <text
                    y={r + 14}
                    textAnchor="middle"
                    className={`swarm-graph-node-label ${
                      node.kind === "coordinator" ? "is-coordinator" : ""
                    }`}
                  >
                    {node.label.length > 18 ? `${node.label.slice(0, 17)}…` : node.label}
                  </text>
                </g>
              );
            })}
          </svg>

          {focusedNode && (
            <div className="swarm-graph-node-bar">
              <span className="swarm-graph-node-bar-name">{focusedNode.label}</span>
              <span className="swarm-graph-node-bar-stat">
                {focusedNode.sent} sent · {focusedNode.received} mentions received
              </span>
              {(focusedNode.kind === "coordinator" || focusedNode.workerId) && (
                <button
                  type="button"
                  className="swarm-mini-btn"
                  onClick={() => handleOpenNodeThread(focusedNode)}
                >
                  Inspect thread →
                </button>
              )}
              <button
                type="button"
                className="swarm-filter-reset"
                onClick={() => setFocusedNodeId(null)}
              >
                Clear
              </button>
            </div>
          )}
        </div>

        {/* Replay Scrubber Controls */}
        <div className="swarm-replay-bar">
          <div className="swarm-replay-controls">
            <button
              type="button"
              className="swarm-mini-btn"
              disabled={totalPosts === 0 || effectiveIndex <= 1}
              onClick={() => {
                setIsPlaying(false);
                setFollowLive(false);
                setReplayIndex(1);
              }}
              title="First post"
              aria-label="First post"
            >
              ⏮
            </button>
            <button
              type="button"
              className="swarm-mini-btn"
              disabled={totalPosts === 0 || effectiveIndex <= 1}
              onClick={() => {
                setIsPlaying(false);
                setFollowLive(false);
                setReplayIndex((prev) => Math.max(1, prev - 1));
              }}
              title="Previous post"
              aria-label="Previous post"
            >
              ◀
            </button>
            <button
              type="button"
              className="swarm-mini-btn"
              disabled={totalPosts <= 1}
              onClick={() => {
                if (isPlaying) {
                  setIsPlaying(false);
                } else {
                  setFollowLive(false);
                  if (effectiveIndex >= totalPosts) {
                    setReplayIndex(1);
                  }
                  setIsPlaying(true);
                }
              }}
            >
              {isPlaying ? "⏸ Pause" : "▶ Replay"}
            </button>
            <button
              type="button"
              className="swarm-mini-btn"
              disabled={totalPosts === 0 || effectiveIndex >= totalPosts}
              onClick={() => {
                setIsPlaying(false);
                const next = Math.min(totalPosts, effectiveIndex + 1);
                setReplayIndex(next);
                if (next >= totalPosts) setFollowLive(true);
              }}
              title="Next post"
              aria-label="Next post"
            >
              ▶
            </button>
          </div>

          <input
            type="range"
            className="swarm-replay-slider"
            min={totalPosts > 0 ? 1 : 0}
            max={totalPosts}
            value={effectiveIndex}
            disabled={totalPosts === 0}
            aria-label="Timeline replay scrubber"
            onChange={(e) => {
              const next = Number(e.target.value);
              setIsPlaying(false);
              setReplayIndex(next);
              setFollowLive(next >= totalPosts);
            }}
          />

          <div className="swarm-replay-meta">
            <span className="swarm-pane-count">
              {selectedPost ? `#${selectedPost.seq}` : "#0"} ({effectiveIndex}/{totalPosts})
            </span>
            {!followLive && totalPosts > 0 && (
              <button
                type="button"
                className="swarm-filter-pill is-active"
                onClick={() => {
                  setIsPlaying(false);
                  setFollowLive(true);
                  setReplayIndex(totalPosts);
                }}
              >
                Live
              </button>
            )}
          </div>
        </div>

        {/* Selected Post Preview */}
        <div className="swarm-replay-post-wrap">
          {selectedPost ? (
            <article className="swarm-msg-card swarm-replay-post-card">
              <div className="swarm-msg-header">
                <div className="swarm-msg-meta-left">
                  <span className="swarm-seq-pill">#{selectedPost.seq}</span>
                  <button
                    type="button"
                    className={`swarm-sender-pill is-clickable ${
                      selectedSenderClean === "coordinator"
                        ? "is-coordinator"
                        : selectedSenderClean === "user"
                        ? "is-user"
                        : ""
                    }`}
                    onClick={() => onMentionClick(selectedPost.sender)}
                  >
                    {selectedSenderClean === "user"
                      ? "user"
                      : `@${selectedPost.sender.replace(/^@/, "")}`}
                  </button>
                  <span className={`swarm-kind-pill kind-${selectedPost.kind.toLowerCase()}`}>
                    {formatKindLabel(selectedPost.kind)}
                  </span>
                  {selectedMentions.length > 0 && (
                    <span className="swarm-replay-arrows">
                      →{" "}
                      {selectedMentions.map((m) => (
                        <button
                          key={m}
                          type="button"
                          className="swarm-mention-pill"
                          onClick={() => onMentionClick(m)}
                        >
                          @{m}
                        </button>
                      ))}
                    </span>
                  )}
                </div>
                <span className="swarm-msg-time" title={selectedPost.created_at}>
                  {formatClockTime(selectedPost.created_at)}
                </span>
              </div>
              <div className="swarm-msg-body swarm-replay-post-body">
                <MarkdownBody content={selectedPost.content} />
              </div>
            </article>
          ) : (
            <div className="swarm-stage-empty">
              No board messages yet. Once agents post with <code>@mentions</code>, directed
              communication edges and timeline replay will appear here.
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
