import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  applyReasoningDelta,
  applyReasoningFinal,
  normalizeReasoningKey,
  renderPendingReasoning,
  renderReasoningBlocks,
} from "../dist/reasoning.js";

describe("copilot-bridge reasoningId block assembly", () => {
  it("normalizes line endings and repeated whitespace for keys", () => {
    assert.equal(
      normalizeReasoningKey("  Step 1\r\n\r\n   Inspect   files  "),
      "Step 1 Inspect files"
    );
  });

  it("accumulates incremental deltas and ignores replayed suffixes", () => {
    const blocks = new Map();
    assert.equal(applyReasoningDelta(blocks, "r1", "Checking repository "), true);
    assert.equal(applyReasoningDelta(blocks, "r1", "structure carefully."), true);
    assert.equal(
      blocks.get("r1").streamed,
      "Checking repository structure carefully."
    );

    // Replaying an identical >=16 char suffix is ignored
    assert.equal(applyReasoningDelta(blocks, "r1", "structure carefully."), false);
    assert.equal(
      blocks.get("r1").streamed,
      "Checking repository structure carefully."
    );

    // Cumulative snapshot delta replaces rather than concatenating
    assert.equal(
      applyReasoningDelta(
        blocks,
        "r1",
        "Checking repository structure carefully. Now running checks."
      ),
      true
    );
    assert.equal(
      blocks.get("r1").streamed,
      "Checking repository structure carefully. Now running checks."
    );
  });

  it("finalizes reasoning blocks and ignores late deltas after finalization", () => {
    const blocks = new Map();
    applyReasoningDelta(blocks, "r1", "draft thought");
    assert.equal(applyReasoningFinal(blocks, "r1", "Final thought\r\nwith lines "), true);
    assert.equal(applyReasoningFinal(blocks, "r1", "Final thought\nwith lines"), false);
    assert.equal(applyReasoningFinal(blocks, "r1", "   "), false);

    // Late delta after finalization is ignored
    assert.equal(applyReasoningDelta(blocks, "r1", "late chunk"), false);
    assert.equal(renderReasoningBlocks(blocks), "Final thought\nwith lines");
  });

  it("renders distinct reasoningId blocks in order and combines pending steps", () => {
    const blocks = new Map();
    applyReasoningFinal(blocks, "r1", "First thought");
    applyReasoningFinal(blocks, "r2", "First   thought");
    applyReasoningFinal(blocks, "r3", "Second thought");

    assert.equal(renderReasoningBlocks(blocks), "First thought\n\nSecond thought");

    assert.equal(
      renderPendingReasoning(["Step A"], "Step B", "Ignored fallback"),
      "Step A\n\nStep B"
    );
    assert.equal(
      renderPendingReasoning(["Step A"], "", "Fallback thought"),
      "Step A\n\nFallback thought"
    );
    assert.equal(
      renderPendingReasoning(["Step A", "Step   A"], "Step A"),
      "Step A"
    );
  });
});
