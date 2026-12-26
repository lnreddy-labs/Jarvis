import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, it } from "node:test";
import {
  extensionForMime,
  materializeAttachments,
  sanitizeAttachmentFileName,
} from "../dist/attachments.js";

describe("copilot-bridge attachment helpers", () => {
  it("maps MIME types to canonical file extensions", () => {
    assert.equal(extensionForMime("image/jpeg"), "jpg");
    assert.equal(extensionForMime("image/png"), "png");
    assert.equal(extensionForMime("image/webp"), "webp");
    assert.equal(extensionForMime("image/gif"), "gif");
    assert.equal(extensionForMime("application/pdf"), "pdf");
    assert.equal(extensionForMime("application/json"), "json");
    assert.equal(extensionForMime("text/csv"), "csv");
    assert.equal(extensionForMime("text/markdown"), "md");
    assert.equal(extensionForMime("text/plain"), "txt");
    assert.equal(extensionForMime("application/octet-stream"), "bin");
  });

  it("sanitizes attachment filenames and strips traversal segments", () => {
    assert.equal(
      sanitizeAttachmentFileName("  dir/sub/my file (1).png  ", "fallback.png"),
      "my_file__1_.png"
    );
    assert.equal(sanitizeAttachmentFileName("..", "fallback.bin"), "fallback.bin");
    assert.equal(sanitizeAttachmentFileName(".", "fallback.bin"), "fallback.bin");
    assert.equal(sanitizeAttachmentFileName("", "fallback.bin"), "fallback.bin");
  });

  it("materializes base64 data URLs to temp files and cleans them up", () => {
    const empty = materializeAttachments([]);
    assert.equal(empty.dir, null);
    assert.deepEqual(empty.files, []);
    empty.cleanup();

    const staged = materializeAttachments([
      {
        data_url: "data:text/plain;base64,aGVsbG8=",
        display_name: "note.txt",
      },
    ]);
    try {
      assert.ok(staged.dir);
      assert.equal(staged.files.length, 1);
      assert.equal(staged.files[0].type, "file");
      assert.equal(staged.files[0].displayName, "note.txt");
      assert.equal(fs.readFileSync(staged.files[0].path, "utf8"), "hello");
    } finally {
      staged.cleanup();
    }
    assert.equal(fs.existsSync(staged.dir), false);
  });

  it("references durable disk files and directories without deleting them on cleanup", () => {
    const fixtureDir = fs.mkdtempSync(path.join(os.tmpdir(), "jarvis-attach-fixture-"));
    const fixtureFile = path.join(fixtureDir, "sample.txt");
    fs.writeFileSync(fixtureFile, "durable");
    try {
      const result = materializeAttachments([
        fixtureFile,
        { path: fixtureDir, display_name: "Workspace Folder" },
      ]);
      assert.equal(result.dir, null);
      assert.deepEqual(result.files, [
        { type: "file", path: fixtureFile, displayName: "sample.txt" },
        { type: "directory", path: fixtureDir, displayName: "Workspace Folder" },
      ]);
      result.cleanup();
      assert.equal(fs.existsSync(fixtureFile), true);
      assert.equal(fs.existsSync(fixtureDir), true);
    } finally {
      fs.rmSync(fixtureDir, { recursive: true, force: true });
    }
  });

  it("caps materialized attachments to the most recent 20 inputs", () => {
    const inputs = Array.from({ length: 25 }, (_, i) => ({
      data_url: "data:text/plain;base64,aGk=",
      display_name: `item-${i}.txt`,
    }));
    const result = materializeAttachments(inputs);
    try {
      assert.equal(result.files.length, 20);
      assert.equal(result.files[0].displayName, "item-5.txt");
      assert.equal(result.files[19].displayName, "item-24.txt");
    } finally {
      result.cleanup();
    }
  });
});
