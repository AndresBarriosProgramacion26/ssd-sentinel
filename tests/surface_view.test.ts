import { test } from "node:test";
import assert from "node:assert/strict";
import { setLang } from "../src/i18n.ts";
import {
  diagnosisCard,
  pinpointAffectedText,
  pinpointSummaryCard,
  surfaceView,
} from "../src/views/surface.ts";
import type {
  AppState,
  Disk,
  Job,
  PinpointRepairRow,
  RepairSummary,
  SurfaceDiagnosis,
} from "../src/types";

function makeDisk(type = "HDD"): Disk {
  return {
    id: "disk-hdd-1",
    stable_identity: true,
    device: "\\\\.\\PhysicalDrive1",
    device_type: "sat",
    model: "WD Blue <script>hdd</script>",
    serial: "WD123456",
    firmware: "1.0",
    type,
    protocol: "SATA",
    metrics: {
      capacity_bytes: 2_000_000_000_000,
      temperature_c: 36,
      power_on_hours: 1000,
      power_cycles: 50,
      written_bytes: "10000000000",
      read_bytes: "20000000000",
      percentage_used: null,
      available_spare: null,
      unsafe_shutdowns: null,
      media_errors: 0,
    },
    health: {
      percent: 82,
      status: "warning",
      method: "smart_attr",
      explanation: "Bekleyen sektörler",
    },
    smart: [],
    alerts: [],
    capabilities: { self_test: true, trim: false, logs: true },
    interface: "SATA/600",
    volumes: [
      {
        letter: "D",
        label: "Data",
        filesystem: "NTFS",
        size_bytes: 1_000_000_000_000,
        free_bytes: 400_000_000_000,
      },
    ],
    os_disk_number: 1,
    os_serial: "WD123456",
    os_model: "WD Blue",
  };
}

function makeState(overrides: Partial<AppState> = {}): AppState {
  return {
    version: "1.12.1",
    source: "live",
    admin: true,
    busy: false,
    stale: false,
    updating: false,
    updated_at: "2026-12-10T10:00:00Z",
    disks: [makeDisk()],
    job: null,
    history_points: 0,
    platform: "windows",
    read_only_guard: false,
    optimizations: [],
    ...overrides,
  };
}

test("diagnosisCard renders all four verdicts and recommended CTAs for HDD and SSD", () => {
  setLang("en");
  const hdd = makeDisk("HDD");
  const ssd = makeDisk("NVMe SSD");
  const st = makeState();
  const base: SurfaceDiagnosis = {
    score: 98,
    verdict: "healthy",
    title: "Clean",
    advice: "None",
    recommended_mode: null,
    unreadable: 0,
    weak: 0,
    slow: 0,
    dead_zones: 0,
  };

  const healthyHtml = diagnosisCard(
    base,
    hdd,
    { median_chunk_ms: 4.5, slow_threshold_ms: 25.0 },
    null,
    st,
    false,
  );
  assert.ok(healthyHtml.includes("verdict-healthy"));
  assert.ok(healthyHtml.includes("Healthy"));
  assert.ok(healthyHtml.includes("Adaptive threshold: median 4.5 ms · slow threshold 25 ms"));
  assert.ok(!healthyHtml.includes("data-recommended-surface"));

  const isolateHtml = diagnosisCard(
    {
      ...base,
      score: 40,
      verdict: "failing",
      unreadable: 3,
      dead_zones: 1,
      recommended_mode: "bad_zone_isolate",
    },
    hdd,
    undefined,
    null,
    st,
    false,
  );
  assert.ok(isolateHtml.includes("verdict-failing"));
  assert.ok(isolateHtml.includes("Critical"));
  assert.ok(isolateHtml.includes("Recommended: Isolate Dead Zones"));

  const hddRepairHtml = diagnosisCard(
    {
      ...base,
      score: 72,
      verdict: "repairable",
      weak: 4,
      recommended_mode: "magnetic_refresh",
    },
    hdd,
    undefined,
    null,
    st,
    false,
  );
  assert.ok(hddRepairHtml.includes("verdict-repairable"));
  assert.ok(hddRepairHtml.includes("Recommended: Pinpoint Repair &amp; Refresh") || hddRepairHtml.includes("Recommended: Pinpoint Repair & Refresh"));

  const ssdAttnHtml = diagnosisCard(
    {
      ...base,
      score: 85,
      verdict: "attention",
      slow: 6,
      recommended_mode: "magnetic_refresh",
    },
    ssd,
    undefined,
    null,
    makeState({ read_only_guard: true }),
    false,
  );
  assert.ok(ssdAttnHtml.includes("verdict-attention"));
  assert.ok(ssdAttnHtml.includes("Recommended: Refresh Slow Regions"));
  assert.ok(ssdAttnHtml.includes("disabled"));
  setLang("tr");
});

test("pinpointAffectedText and pinpointSummaryCard summarize repairs, truncation, and HDD tail actions", () => {
  setLang("en");
  const emptyRow: PinpointRepairRow = {
    lba: 100,
    offset_bytes: 51200,
    bytes: 4096,
    kind: "weak",
    kind_label: "Zayıf sektör",
    action: "refresh",
    result: "Onarıldı",
    status: "ok",
  };
  assert.equal(pinpointAffectedText(emptyRow), "Unallocated space");

  const richRow: PinpointRepairRow = {
    ...emptyRow,
    moved_files: ["a.dat", "b.dat"],
    moved_count: 5,
    lost_files: ["c.tmp"],
    system_files: ["$MFT"],
    blocked: ["pagefile.sys"],
  };
  const affected = pinpointAffectedText(richRow);
  assert.ok(affected.includes("Moved: a.dat, b.dat (+3)"));
  assert.ok(affected.includes("Lost: c.tmp"));
  assert.ok(affected.includes("System: $MFT"));
  assert.ok(affected.includes("Locked: pagefile.sys"));

  const repairs: PinpointRepairRow[] = Array.from({ length: 55 }, (_, i) => ({
    ...emptyRow,
    lba: 2000 + i,
    dead_zone: i === 0,
    before_ms: 85.0,
    after_ms: 4.0,
  }));
  const rs: RepairSummary = {
    engine: "pinpoint",
    healed: 5,
    recovered_pending: 2,
    relocated_files: 3,
    relocated_bytes: 8192,
    isolated_bytes: 1_048_576,
    isolated_clusters: 256,
    thermal_pauses: 1,
    speed: { measured: 10, before_avg_ms: 80.0, after_avg_ms: 20.0 },
    zbr_profile: { tail_degraded: true, suggested_tail_guard_pct: 8 },
    smart_before: { pending_197: 4, reallocated_5: 0, uncorrectable_198: 0 },
    smart_after: { pending_197: 2, reallocated_5: 2, uncorrectable_198: 0 },
    advice: ["Son tam tarama sorun bulmadı; onarılacak bir şey yok."],
    repairs,
  };
  const html = pinpointSummaryCard(rs, makeDisk("HDD"), true, "D", true, undefined);
  assert.ok(html.includes("75% faster"));
  assert.ok(html.includes("2 pending sectors healed"));
  assert.ok(html.includes("Showing first 50 of 55 targets."));
  assert.ok(html.includes("Trim Degraded Tail (8%)"));
  assert.ok(html.includes("Release Quarantine"));
  setLang("tr");
});

test("surfaceView renders checkpoint resume banner, damaged files, ZBR curve, and HDD vs SSD modes", () => {
  setLang("en");
  const hdd = makeDisk("HDD");
  const fullJob: Job = {
    id: "surf-full",
    kind: "surface",
    disk_id: hdd.id,
    model: hdd.model,
    letter: "D",
    started_at: "2026-12-10T09:00:00Z",
    finished_at: "2026-12-10T09:15:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [
      {
        index: 0,
        file: "D:\\outer.bin",
        offset_bytes: 0,
        bytes: 1048576,
        latency_ms: 6.1,
        mb_s: 165.4,
        status: "fast",
      },
      {
        index: 199,
        file: "D:\\inner.bin",
        offset_bytes: 900_000_000_000,
        bytes: 1048576,
        latency_ms: 35.2,
        mb_s: 72.1,
        status: "slow",
      },
    ],
    damaged_files: [
      { path: "D:\\broken<script>.mkv", error: "Okuma hatası" },
    ],
    options: { mode: "physical_scan", size_mib: 256 },
    repair_summary: {
      full_surface: true,
      targets: [{ offset: 4096, len: 4096, kind: "weak_sector" }],
      zbr_profile: {
        outer_mb_s: 165.4,
        inner_mb_s: 72.1,
        drop_percent: 56.4,
        tail_degraded: true,
        suggested_tail_guard_pct: 6,
      },
      smart_before: { pending_197: 1, reallocated_5: 0, uncorrectable_198: 0 },
      smart_after: { pending_197: 1, reallocated_5: 0, uncorrectable_198: 0 },
    },
  };

  const hddHtml = surfaceView({
    disk: hdd,
    state: makeState(),
    letter: "D",
    job: fullJob,
    surfaceHistory: [fullJob],
    surfaceCheckpoint: {
      disk_id: hdd.id,
      next_zone: 40,
      total_zones: 200,
      targets_count: 3,
      done_bytes: 200_000_000_000,
      disk_bytes: 1_000_000_000_000,
      updated_at: "2026-12-10T09:10:00Z",
    },
    blockIndex: 199,
    scan: { mode: "physical_scan", size_mib: "auto" },
    pending: false,
  });
  assert.ok(hddHtml.includes("Isolate dead zones"));
  assert.ok(hddHtml.includes("Resume Scan"));
  assert.ok(hddHtml.includes("Surface Speed Profile (Outer → Inner Track)"));
  assert.ok(hddHtml.includes("Files Overlapping Unreadable / Damaged LBAs"));
  assert.ok(hddHtml.includes("D:\\broken&lt;script&gt;.mkv"));
  assert.ok(!hddHtml.includes("<script>.mkv"));

  const ssd = makeDisk("NVMe SSD");
  const ssdHtml = surfaceView({
    disk: ssd,
    state: makeState({ disks: [ssd] }),
    letter: "D",
    job: null,
    surfaceHistory: [],
    surfaceCheckpoint: null,
    blockIndex: 0,
    scan: { mode: "magnetic_refresh", size_mib: "auto" },
    pending: false,
  });
  assert.ok(ssdHtml.includes("Refresh slow regions"));
  assert.ok(!ssdHtml.includes('value="bad_zone_isolate"'));
  setLang("tr");
});

test("surfaceView marks only the rendered active workflow step as current", () => {
  const disk = makeDisk();
  const runningScan: Job = {
    id: "mock-scan",
    kind: "surface",
    disk_id: disk.id,
    model: disk.model,
    letter: "D",
    options: { mode: "physical_scan" },
    status: "running",
    phase: "Scanning",
    progress: 25,
    completed: 1,
    total: 4,
    started_at: "2026-01-01T00:00:00Z",
    finished_at: null,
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
  const cleanScan: Job = {
    ...runningScan,
    status: "completed",
    progress: 100,
    completed: 4,
    finished_at: "2026-01-01T00:01:00Z",
    repair_summary: {
      full_surface: true,
      targets: [],
      diagnosis: {
        score: 100,
        verdict: "healthy",
        title: "Clean",
        advice: "None",
        recommended_mode: null,
        unreadable: 0,
        weak: 0,
        slow: 0,
        dead_zones: 0,
      },
    },
  };
  const scanWithTargets: Job = {
    ...cleanScan,
    repair_summary: {
      full_surface: true,
      targets: [{ offset: 4096, len: 4096, kind: "weak_sector" }],
    },
  };
  const runningPinpoint: Job = {
    ...runningScan,
    options: { mode: "magnetic_refresh" },
  };
  const completedPinpoint: Job = {
    ...cleanScan,
    options: runningPinpoint.options,
    repair_summary: { engine: "pinpoint" },
  };

  const cases = [
    { name: "running scan", job: runningScan, current: [1] },
    { name: "diagnosis with targets", job: scanWithTargets, current: [2] },
    { name: "running pinpoint", job: runningPinpoint, current: [3] },
    { name: "completed pinpoint", job: completedPinpoint, current: [] },
    { name: "diagnosis with no targets", job: cleanScan, current: [] },
  ];
  for (const lang of ["en", "tr"] as const) {
    setLang(lang);
    for (const { name, job, current } of cases) {
      const html = surfaceView({
        disk,
        state: makeState({ disks: [disk], job }),
        letter: "D",
        job,
        surfaceHistory: [],
        surfaceCheckpoint: null,
        blockIndex: 0,
        scan: { mode: "physical_scan", size_mib: "auto" },
        pending: false,
      });
      const steps = [...html.matchAll(/<li class="surface-step [^"]+"[^>]*>/g)];
      const scenario = `${lang}: ${name}`;
      assert.equal(steps.length, 3, scenario);
      assert.deepEqual(
        steps.flatMap(([tag], i) => tag.includes("step-active") ? [i + 1] : []),
        current,
        scenario,
      );
      assert.deepEqual(
        steps.flatMap(([tag], i) => tag.includes(' aria-current="step"') ? [i + 1] : []),
        current,
        scenario,
      );
      assert.equal(
        steps.filter(([tag]) => tag.includes(" aria-current=")).length,
        current.length,
        scenario,
      );
    }
  }
});
