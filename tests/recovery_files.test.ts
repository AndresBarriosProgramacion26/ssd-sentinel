import { test } from "node:test";
import assert from "node:assert/strict";
import {
  defaultRecoveryFileFilters,
  filteredRecoveryFiles,
  recoveryFileDetails,
  recoveryFileName,
  recoveryFileTable,
  recoveryPageWindow,
  recoveryPager,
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

test("recoveryFileName localizes carved filenames and handles unnamed fallbacks", () => {
  const carvedPhoto = makeItem({
    source: "carved",
    name: "Kurtarilan_Foto_0042.jpg",
  });
  assert.equal(recoveryFileName(carvedPhoto, "en"), "Photo 0042.jpg");
  assert.equal(recoveryFileName(carvedPhoto, "tr"), "Fotoğraf 0042.jpg");

  const carvedDb = makeItem({
    source: "carved",
    name: "Kurtarilan_Veritabani_0007.sqlite",
  });
  assert.equal(recoveryFileName(carvedDb, "en"), "Database 0007.sqlite");
  assert.equal(recoveryFileName(carvedDb, "tr"), "Veritabanı 0007.sqlite");

  const unnamedWithProd = makeItem({ name: "   ", product_name: "SentinelSetup" });
  assert.equal(recoveryFileName(unnamedWithProd, "en"), "SentinelSetup");

  const fullyUnnamed = makeItem({ name: "", product_name: null });
  assert.equal(recoveryFileName(fullyUnnamed, "en"), "Unnamed file");
  assert.equal(recoveryFileName(fullyUnnamed, "tr"), "Adsız dosya");
});

test("filteredRecoveryFiles filters by category, name origin, condition, and sorts cleanly", () => {
  const screenshot = makeItem({
    id: "shot",
    name: "Screenshot 10.png",
    category: "photo",
    file_kind: "screenshot",
    size_bytes: 500,
    deleted_at: "2026-12-03T10:00:00Z",
    source: "vss_shadow",
  });
  const proj = makeItem({
    id: "proj",
    name: "Cargo.toml",
    category: "document",
    file_kind: "project",
    size_bytes: 1200,
    deleted_at: "2026-12-05T10:00:00Z",
    source: "mft_resident",
  });
  const trace = makeItem({
    id: "trace",
    name: "notes.txt",
    category: "document",
    file_kind: "document",
    size_bytes: 300,
    deleted_at: null,
    source: "usn_journal",
  });
  const trimmed = makeItem({
    id: "trimmed",
    name: "Kurtarilan_Arsiv_0001.zip",
    category: "archive",
    file_kind: "archive",
    size_bytes: 9000,
    deleted_at: "2026-12-02T10:00:00Z",
    source: "carved",
    trim_zeroed: true,
  });
  const all = [trimmed, trace, proj, screenshot];

  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, category: "screenshot" }, "en").map((x) => x.id),
    ["shot"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, category: "project" }, "en").map((x) => x.id),
    ["proj"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "recoverable" }, "en").map((x) => x.id),
    ["shot", "proj"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "trace" }, "en").map((x) => x.id),
    ["trace"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "damaged" }, "en").map((x) => x.id),
    ["trimmed"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "all", name: "carved" }, "en").map((x) => x.id),
    ["trimmed"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "all", name: "recorded", sort: "recent" }, "en").map((x) => x.id),
    ["proj", "shot", "trace"],
  );
  assert.deepEqual(
    filteredRecoveryFiles(all, { ...defaultRecoveryFileFilters, condition: "all", sort: "name" }, "en").map((x) => x.id),
    ["trimmed", "proj", "trace", "shot"],
  );
});

test("recoveryFileTable tracks page checkbox state and escapes malicious metadata", () => {
  const rowA = makeItem({
    id: 'id"<script>',
    name: "hello<img onerror=1>.pdf",
    original_path: "C:\\dir\"<script>\\hello.pdf",
    extension: "PDF<1>",
    product_name: "Prod<svg>",
    file_kind: "screenshot",
  });
  const rowB = makeItem({ id: "row-b", name: "clean.pdf" });
  const traceRow = makeItem({ id: "trace", name: "trace.txt", source: "usn_journal" });

  // Partial selection: 1 of 2 recoverable selected (trace row is non-recoverable).
  const partialHtml = recoveryFileTable(
    [rowA, rowB, traceRow],
    "job-1",
    new Set(['id"<script>']),
    true,
    false,
    "en",
  );
  assert.ok(partialHtml.includes("data-partial"));
  assert.ok(!partialHtml.includes('id="rec-select-page" title="Select recoverable files on this page" aria-label="Select recoverable files on this page" checked'));
  assert.ok(!partialHtml.includes("<img onerror=1>"));
  assert.ok(partialHtml.includes("hello&lt;img onerror=1&gt;.pdf"));
  assert.ok(partialHtml.includes("Prod&lt;svg&gt;"));
  assert.ok(partialHtml.includes("Screenshot"));
  assert.ok(partialHtml.includes("Trace only"));

  // All selectable rows selected -> header checkbox is checked.
  const fullHtml = recoveryFileTable(
    [rowA, rowB],
    "job-1",
    new Set(['id"<script>', "row-b"]),
    true,
    false,
    "en",
  );
  assert.ok(fullHtml.includes("checked"));
  assert.ok(!fullHtml.includes("data-partial"));

  // No selectable rows -> header checkbox disabled.
  const noSelHtml = recoveryFileTable([traceRow], "job-1", new Set(), false, false, "en");
  assert.ok(noSelHtml.includes('id="rec-select-page"'));
  assert.ok(noSelHtml.includes("disabled"));
});

test("recoveryPager and recoveryFileDetails handle boundary pages and escape content", () => {
  const single = recoveryPageWindow([1, 2, 3], 1, "files");
  const singleHtml = recoveryPager(single, "en", "files");
  assert.ok(!singleHtml.includes("<nav class=\"recovery-pager\""));
  assert.ok(singleHtml.includes("<strong>3</strong> files"));

  const items = Array.from({ length: 30 }, (_, i) => i);
  const firstPage = recoveryPager(recoveryPageWindow(items, 1, "files"), "en", "files");
  assert.ok(firstPage.includes("1–12 / 30"));
  assert.match(firstPage, /id="recovery-prev"[^>]*disabled/);
  assert.doesNotMatch(firstPage, /id="recovery-next"[^>]*disabled/);

  const lastPage = recoveryPager(recoveryPageWindow(items, 3, "files"), "en", "files");
  assert.ok(lastPage.includes("25–30 / 30"));
  assert.doesNotMatch(lastPage, /id="recovery-prev"[^>]*disabled/);
  assert.match(lastPage, /id="recovery-next"[^>]*disabled/);

  const carved = makeItem({
    source: "carved",
    name: "Kurtarilan_Belge_0003.pdf",
    confidence: Number.NaN,
    ai_summary: "Custom <script>summary</script>",
    repair_note: "Note <b>xss</b>",
  });
  const detailsHtml = recoveryFileDetails(carved, "Deep scan", true, "en");
  assert.ok(detailsHtml.includes('<details class="recovery-file-details" open>'));
  assert.ok(detailsHtml.includes("Name assigned by scan"));
  assert.ok(detailsHtml.includes("Original name and location unavailable"));
  assert.ok(!detailsHtml.includes("Estimated integrity"));
  assert.ok(detailsHtml.includes("&lt;script&gt;summary&lt;/script&gt;"));
  assert.ok(detailsHtml.includes("Note &lt;b&gt;xss&lt;/b&gt;"));
});
