import { test } from "node:test";
import assert from "node:assert/strict";
import {
  currentJobFor,
  isPortableEditionFor,
  pruneCleanedDevArtifact,
  recoveryJobFor,
} from "../src/state/selectors.ts";
import type { AppState, DevWorkspaceAnalysis, Job } from "../src/types";
import type { UpdateStatus } from "../src/views/tools.ts";

function makeJob(id: string, kind: string, disk_id: string): Job {
  return {
    id,
    kind,
    disk_id,
    model: "Model",
    letter: "C",
    options: {},
    status: "completed",
    phase: "Tamamlandı",
    progress: 100,
    completed: 1,
    total: 1,
    started_at: "2026-12-10T10:00:00Z",
    finished_at: "2026-12-10T10:01:00Z",
    error: null,
    cleanup_error: null,
    read_bytes: 0,
    write_bytes: 0,
    prepared_bytes: 0,
    results: [],
    blocks: [],
    summary: {},
    damaged_files: [],
  };
}

test("isPortableEditionFor detects portable flags across state and update metadata", () => {
  const baseState = { portable: false } as unknown as AppState;
  const baseUpd = { status: "up_to_date", current: "1.0", latest: "1.0", message: "ok" } as UpdateStatus;

  assert.equal(isPortableEditionFor(null, null), false);
  assert.equal(isPortableEditionFor(baseState, baseUpd), false);
  assert.equal(isPortableEditionFor({ ...baseState, portable: true }, baseUpd), true);
  assert.equal(isPortableEditionFor(baseState, { ...baseUpd, portable: true }), true);
  assert.equal(
    isPortableEditionFor(baseState, { ...baseUpd, asset_kind: "portable_zip" }),
    true,
  );
});

test("currentJobFor and recoveryJobFor resolve viewedJob, live state.job, and recovery history precedence", () => {
  const viewed = makeJob("viewed-1", "surface", "disk-a");
  const liveSurface = makeJob("live-1", "surface", "disk-a");
  const liveRecovery = makeJob("live-rec", "recovery", "disk-a");
  const histRecoveryB = makeJob("hist-b", "recovery", "disk-b");

  const st = { job: liveSurface } as unknown as AppState;
  assert.equal(currentJobFor("surface", "disk-a", viewed, st)?.id, "viewed-1");
  assert.equal(currentJobFor("surface", "disk-b", viewed, st), null);
  assert.equal(currentJobFor("surface", "disk-a", null, st)?.id, "live-1");

  const recState = { job: liveRecovery } as unknown as AppState;
  assert.equal(recoveryJobFor("disk-a", null, recState, [histRecoveryB])?.id, "live-rec");
  assert.equal(recoveryJobFor("disk-b", null, recState, [histRecoveryB])?.id, "hist-b");
  assert.equal(recoveryJobFor("disk-c", null, recState, [histRecoveryB]), null);
});

test("pruneCleanedDevArtifact removes target case-insensitively and recomputes totals excluding junctions", () => {
  const analysis: DevWorkspaceAnalysis = {
    disk_id: "nvme-1",
    letter: "C",
    scanned_roots: ["C:\\dev"],
    scan_ms: 50,
    truncated: false,
    total_artifact_bytes: 1600,
    stale_artifact_bytes: 1100,
    total_cache_bytes: 400,
    total_vhdx_bytes: 0,
    total_reclaimable_bytes: 1500,
    offload_target: null,
    projects: [
      {
        id: "p-stale",
        name: "stale-proj",
        path: "C:\\dev\\stale",
        stack: "Node / JS",
        days_untouched: 20,
        stale: true,
        has_git: true,
        has_env: false,
        recent_git_edit: false,
        artifact_bytes: 1100,
        artifacts: [
          { id: "a1", name: "node_modules", path: "C:\\dev\\stale\\node_modules", size_bytes: 1000, file_count: 10, clean_token: "t1" },
          { id: "a2", name: "dist", path: "C:\\dev\\stale\\dist", size_bytes: 100, file_count: 2, clean_token: "t2" },
        ],
      },
      {
        id: "p-fresh",
        name: "fresh-proj",
        path: "C:\\dev\\fresh",
        stack: "Rust",
        days_untouched: 1,
        stale: false,
        has_git: true,
        has_env: false,
        recent_git_edit: false,
        artifact_bytes: 500,
        artifacts: [
          { id: "a3", name: "target", path: "C:\\dev\\fresh\\target", size_bytes: 500, file_count: 5, clean_token: "t3" },
        ],
      },
    ],
    global_caches: [
      { id: "c1", name: "npm", name_en: "npm", kind: "pkg_cache", path: "C:\\cache\\npm", size_bytes: 400, file_count: 4, days_untouched: 5, is_junction: false, can_offload: false, can_clean: true, note_tr: "", note_en: "" },
      { id: "c2", name: "pip", name_en: "pip", kind: "pkg_cache", path: "C:\\cache\\pip", size_bytes: 999, file_count: 2, days_untouched: 5, is_junction: true, can_offload: false, can_clean: true, note_tr: "", note_en: "" },
    ],
    vhdx_files: [],
    summary_tr: "",
    summary_en: "",
  };

  // Prune stale artifact case-insensitively.
  const afterArt = pruneCleanedDevArtifact(analysis, "c:\\dev\\stale\\NODE_MODULES");
  assert.equal(afterArt.projects[0].artifact_bytes, 100);
  assert.equal(afterArt.stale_artifact_bytes, 100);
  assert.equal(afterArt.total_artifact_bytes, 600);
  // 100 stale artifact + 400 (c1) + 999 (c2 can_clean) = 1499.
  assert.equal(afterArt.total_reclaimable_bytes, 1499);
  // Junction c2 excluded from total_cache_bytes.
  assert.equal(afterArt.total_cache_bytes, 400);

  // Prune non-junction global cache.
  const afterCache = pruneCleanedDevArtifact(afterArt, "C:\\CACHE\\NPM");
  assert.equal(afterCache.total_cache_bytes, 0);
  assert.equal(afterCache.total_reclaimable_bytes, 1099);
});
