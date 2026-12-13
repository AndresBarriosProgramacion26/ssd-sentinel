import { test } from "node:test";
import assert from "node:assert/strict";
import {
  defaultRecoveryFileFilters,
  filteredRecoveryFiles,
  recoveryFileTable,
  recoveryPageWindow,
} from "../src/recovery-files.ts";
import type { RecoveredItem } from "../src/types";

function makeItem(overrides: Partial<RecoveredItem> = {}): RecoveredItem {
  return {
    id: "item-1",
    name: "report.pdf",
    original_path: "C:\\Users\\demo\\Documents\\report.pdf",
    extension: "pdf",
    category: "document",
    file_kind: "document",
    sub_type: "PDF Belgesi",
    size_bytes: 2048,
    deleted_at: "2026-12-01T10:00:00Z",
    source: "vss_shadow",
    confidence: 95,
    status_label: "Kurtarılabilir",
    entropy: 4.5,
    trim_zeroed: false,
    ai_summary: "Tam PDF",
    source_letter: "C",
    ...overrides,
  };
}

test("recoveryPageWindow clamps non-finite, negative, zero, and overflowing page requests", () => {
  const items = Array.from({ length: 30 }, (_, i) => i + 1);
  assert.equal(recoveryPageWindow(items, Number.NaN, "files").page, 1);
  assert.equal(recoveryPageWindow(items, Number.POSITIVE_INFINITY, "files").page, 1);
  assert.equal(recoveryPageWindow(items, Number.NEGATIVE_INFINITY, "files").page, 1);
  assert.equal(recoveryPageWindow(items, 0, "files").page, 1);
  assert.equal(recoveryPageWindow(items, -10, "files").page, 1);
  assert.equal(recoveryPageWindow(items, 999, "files").page, 3);
  const mid = recoveryPageWindow(items, 2.9, "files");
  assert.equal(mid.page, 2);
  assert.equal(mid.offset, 12);
  assert.equal(mid.rows.length, 12);
  assert.equal(recoveryPageWindow([], 5, "apps").totalPages, 1);
});

test("filteredRecoveryFiles size sort guards non-finite sizes and recoveryFileTable renders status classes", () => {
  const items = [
    makeItem({ id: "small", name: "small.bin", size_bytes: 100 }),
    makeItem({ id: "bad", name: "bad.bin", size_bytes: Number.NaN }),
    makeItem({ id: "big", name: "big.bin", size_bytes: 5000 }),
  ];
  const sorted = filteredRecoveryFiles(
    items,
    { ...defaultRecoveryFileFilters, condition: "all", sort: "size" },
    "en",
  );
  assert.deepEqual(
    sorted.map((x) => x.id),
    ["big", "small", "bad"],
  );

  const unopenable = makeItem({
    id: "unopenable",
    category: "photo",
    file_kind: "photo",
    openable: false,
    media_status: "unrecoverable",
  });
  const html = recoveryFileTable([unopenable], "job-1", new Set(), true, false, "en");
  assert.ok(html.includes('class="recovery-file-status critical"'));
  assert.ok(html.includes("Unopenable"));
});
