import { test } from "node:test";
import assert from "node:assert/strict";
import { setLang } from "../src/i18n.ts";
import {
  active,
  button,
  chart,
  clampPercent,
  date,
  deepRecoveryEstimateFor,
  disabledReasonFor,
  durationText,
  fmt,
  fmtBytes,
  fmtVolume,
  fullScanEstimate,
  jobHistory,
  jobProgress,
  optBtn,
  optRecordFor,
  options,
  pill,
  writeDisabledReasonFor,
} from "../src/views/helpers.ts";
import { historyView } from "../src/views/history.ts";
import { buildDevCleanDryRun, buildOptimizeDryRun } from "../src/views/dry_run.ts";
import { describeOptimization, optimizeApiFor, renderDryRunBox, safeImageDataUrl } from "../src/views/modals.ts";
import { autopilotHero, optimizeView } from "../src/views/optimize.ts";
import { forecastCard, hasSurfaceSigns, overviewView, startGuide } from "../src/views/overview.ts";
import { performanceView } from "../src/views/performance.ts";
import {
  activeRecoveryTab,
  recoveryAppsPanel,
  recoveryFilesPanel,
  recoveryScanControls,
  recoveryScanDetails,
  recoveryView,
} from "../src/views/recovery.ts";
import { defaultRecoveryFileFilters } from "../src/recovery-files.ts";
import { header, navigation } from "../src/views/shell.ts";
import { smartView } from "../src/views/smart.ts";
import { isPinpointEngine, surfaceView } from "../src/views/surface.ts";
import { devWorkspaceCard, mergedTierMoves, smartTierCard, smartTierResultBanner } from "../src/views/tiering.ts";
import { quickOpenCard, toolsView } from "../src/views/tools.ts";
import type { AppState, DevWorkspaceAnalysis, Disk, Event, HealthForecast, History, Job, TierAnalysis, TierMoveRecord } from "../src/types.ts";

function sampleDisk(): Disk {
  return {
    id: "nvme-1",
    stable_identity: true,
    device: "/dev/nvme0n1",
    device_type: "nvme",
    model: "Test <script>alert(1)</script> NVMe",
    serial: "SN123456",
    firmware: "1.0",
    type: "NVMe SSD",
    protocol: "NVMe",
    metrics: {
      capacity_bytes: 1_000_000_000_000,
      temperature_c: 39,
      power_on_hours: 120,
      power_cycles: 14,
      written_bytes: "500000000000",
      read_bytes: "250000000000",
      percentage_used: 4,
      available_spare: 100,
      unsafe_shutdowns: 1,
      media_errors: 0,
    },
    health: {
      percent: 96,
      status: "ok",
      method: "nvme_percentage_used",
      explanation: "Sağlık normal",
    },
    smart: [
      {
        id: "5",
        name: "Yeniden eşlenen sektör",
        original: "Reallocated_Sector_Ct",
        raw: "0",
        value: 100,
        worst: 100,
        threshold: 10,
        description: "Sektor durumu",
        level: "ok",
      },
    ],
    alerts: [],
    capabilities: { self_test: true, trim: true, logs: true },
    interface: "1.4",
    volumes: [
      {
        letter: "C",
        label: "Windows",
        filesystem: "NTFS",
        size_bytes: 500_000_000_000,
        free_bytes: 200_000_000_000,
      },
    ],
    os_disk_number: 0,
    os_serial: "SN123456",
    os_model: "Test NVMe",
    bus_link: { current: "PCIe 4.0 x4", max: "PCIe 4.0 x4", bottleneck: false },
    optimization: { aligned_4k: true, over_provisioning_percent: 7.0 },
  };
}

function sampleState(overrides: Partial<AppState> = {}): AppState {
  const disk = sampleDisk();
  return {
    version: "1.12.1",
    source: "live",
    admin: true,
    busy: false,
    stale: false,
    updating: false,
    updated_at: "2026-12-10T10:00:00Z",
    disks: [disk],
    job: null,
    history_points: 2,
    platform: "windows",
    read_only_guard: false,
    optimizations: [
      {
        key: "ntfs_trim:system",
        target: "system",
        title: "Windows TRIM",
        previous_value: "0",
        applied_value: "1",
        updated_at: "2026-12-10T10:00:00Z",
      },
    ],
    ...overrides,
  };
}

test("view helpers format volumes, badges, option buttons, and write guards", () => {
  setLang("en");
  assert.equal(fmt(1234), "1,234");
  assert.equal(fmtBytes(1000), "1 KB");
  assert.equal(date("not-a-date"), "Not read yet");
  assert.equal(date(null), "Not read yet");
  assert.notEqual(date("2026-12-10T10:00:00Z"), "Not read yet");
  assert.equal(durationText(Number.NaN), "Unknown");
  assert.equal(durationText(-5), "Unknown");
  assert.equal(durationText(Number.POSITIVE_INFINITY), "Unknown");
  assert.equal(durationText(0.5), "Under 1 min");
  assert.equal(durationText(15), "~15 min");
  assert.equal(durationText(90), "~1.5 hrs");
  assert.equal(fmtVolume("C"), "C:");
  assert.equal(fmtVolume("/mnt/data"), "/mnt/data");
  assert.equal(active(null), false);
  assert.equal(active({ status: "running" } as Job), true);
  assert.equal(active({ status: "completed" } as Job), false);

  assert.equal(pill("<XSS>", "ok"), '<span class="pill ok">&lt;XSS&gt;</span>');
  const sel = options('id"x', "<b>lbl</b>", [["a", "A"]], "a");
  assert.ok(sel.includes("<span>&lt;b&gt;lbl&lt;/b&gt;</span>"));
  assert.ok(sel.includes('<select id="id&quot;x"'));
  const btn = optBtn("ntfs_trim", "system", "enable", 'Enable "TRIM"', false, "primary");
  assert.ok(btn.includes('data-opt-action="ntfs_trim"'));
  assert.ok(btn.includes("Enable &quot;TRIM&quot;"));

  const st = sampleState();
  assert.equal(optRecordFor(st, "ntfs_trim:system")?.applied_value, "1");
  assert.equal(optRecordFor(st, "missing"), undefined);

  const d = sampleDisk();
  assert.equal(disabledReasonFor(d, st), "");
  assert.equal(writeDisabledReasonFor(d, { ...st, read_only_guard: true }).length > 0, true);

  assert.equal(jobProgress(null), "");
  const overPct = jobProgress({ status: 'running"><script>x</script>', progress: 145, phase: "ok" } as unknown as Job);
  assert.ok(overPct.includes("<b>100%</b>"));
  assert.ok(overPct.includes('value="100"'));
  assert.ok(!overPct.includes("<script>x</script>"));
  assert.ok(jobProgress({ status: "running", progress: -5, phase: "ok" } as Job).includes("<b>0%</b>"));
  assert.ok(jobProgress({ status: "running", progress: Number.NaN, phase: "ok" } as Job).includes("<b>0%</b>"));
  setLang("tr");
});

test("tiering and recovery view helpers merge moves and pick active tabs", () => {
  setLang("en");
  const localMove: TierMoveRecord = {
    id: "m1",
    source_path: "C:\\cold",
    target_path: "D:\\archive\\cold",
    source_letter: "C",
    target_letter: "D",
    is_dir: true,
    junction_created: true,
    size_bytes: 1024,
    file_count: 5,
    direction: "to_hdd",
    moved_at: "2026-12-10T10:00:00Z",
  };
  const merged = mergedTierMoves(
    [localMove],
    sampleState({ tier_moves: [localMove, { ...localMove, id: "m2" }] }),
    null,
  );
  assert.deepEqual(
    merged.map((m) => m.id),
    ["m1", "m2"],
  );

  const tierJob = {
    id: "tj1",
    disk_id: "nvme-1",
    kind: "smart_tier",
    letter: "C",
    model: "Test",
    status: "completed",
    progress: 100,
    phase: "done",
    started_at: "2026-12-10T10:00:00Z",
    read_bytes: 0,
    repair_summary: {
      mode: "ssd_extent_optimize",
      extents_before: 120,
      extents_after: 8,
      files_consolidated: 4,
      bytes_written: 10_000_000,
      retrim_ok: true,
      scope: "C:\\ clean",
    },
  } as Job;
  const banner = smartTierResultBanner(tierJob);
  assert.ok(banner.includes("120"));
  assert.ok(banner.includes("ReTrim ✓"));

  const appsOnlyJob = {
    id: "rj1",
    status: "completed",
    read_bytes: 2048,
    options: { mode: "quick" },
    recovery_items: [],
    deleted_apps: [{ name: "Demo", exe_path: "C:\\Demo.exe" }],
    repair_summary: { mft_scanned: 42, vss_found: 2, high_confidence: 1 },
  } as unknown as Job;
  assert.equal(activeRecoveryTab(appsOnlyJob, false, "files"), "apps");
  assert.equal(activeRecoveryTab(appsOnlyJob, true, "files"), "files");
  const details = recoveryScanDetails(appsOnlyJob, "en");
  assert.ok(details.includes("Scan information"));
  assert.ok(details.includes("42"));

  const devHtml = devWorkspaceCard({
    d: sampleDisk(),
    selectedLetter: "C",
    sysLive: true,
    diskVolOk: true,
    state: sampleState(),
    devAnalysis: {
      disk_id: "nvme-1",
      letter: "C",
      replay: false,
      summary_tr: "",
      summary_en: "",
      total_artifact_bytes: 0,
      stale_artifact_bytes: 0,
      total_cache_bytes: 1024,
      total_vhdx_bytes: 0,
      projects: [],
      global_caches: [
        {
          id: "cache-1",
          name: "Cargo Cache",
          kind: "pkg_cache",
          path: "C:\\Users\\a\\.cargo",
          size_bytes: 1024,
          file_count: 3,
          is_junction: false,
          can_offload: true,
          can_clean: false,
        },
      ],
      vhdx_files: [],
      offload_target: {
        disk_id: "hdd-1",
        model: "Archive",
        letter: "/mnt/<evil>",
        free_bytes: 100_000_000_000,
      },
    } as unknown as DevWorkspaceAnalysis,
    devScanning: false,
    devCleaning: false,
    tierTransferring: false,
    devCustomRoot: "",
    devFilter: "all",
    pending: false,
  });
  assert.ok(devHtml.includes("Offload Junction (/mnt/&lt;evil&gt;)"));
  assert.ok(!devHtml.includes("Offload Junction (/mnt/<evil>)"));
  setLang("tr");
});

test("overviewView and smartView render localized HTML with XSS escaping", () => {
  const d = sampleDisk();
  const st = sampleState();

  setLang("en");
  const ovEn = overviewView({ disk: d, state: st, history: [], healthForecast: null });
  assert.ok(!ovEn.includes("<script>alert(1)</script>"));
  assert.ok(ovEn.includes("&lt;script&gt;alert(1)&lt;/script&gt;"));
  assert.ok(ovEn.includes("96<small>%</small>"));
  assert.ok(ovEn.includes("Collecting samples"));

  const smEn = smartView({
    disk: d,
    state: st,
    search: "",
    filter: "all",
    sort: "id",
    field: "5",
    advanced: false,
  });
  assert.ok(smEn.includes("Reallocated_Sector_Ct"));
  assert.ok(!smEn.includes("<script>alert(1)</script>"));

  setLang("tr");
  const ovTr = overviewView({ disk: d, state: st, history: [], healthForecast: null });
  assert.ok(ovTr.includes("KALAN DAYANIM"));
  assert.ok(ovTr.includes("96<small>%</small>"));
});

test("SMART raw sorting exposes direction and keeps a stable keyboard control in both languages", () => {
  const props = { disk: sampleDisk(), state: null, search: "", filter: "all", sort: "id", field: "5", advanced: false };
  try {
    for (const [lang, label] of [["en", "Raw value"], ["tr", "Ham değer"]] as const) {
      setLang(lang);
      for (const [sort, direction, arrow] of [
        ["id", "", "↕"], ["raw-asc", "ascending", "↑"], ["raw-desc", "descending", "↓"],
      ] as const) {
        const html = smartView({ ...props, sort });
        const headers = html.match(/<thead>[\s\S]*?<\/thead>/)?.[0] ?? "";
        const expected = direction ? ' aria-sort="' + direction + '"' : "";
        assert.ok(headers.includes('<th scope="col"' + expected + '><button type="button" id="smart-raw-sort" data-action="sort-raw">' +
          label + ' <span aria-hidden="true">' + arrow + '</span></button></th>'));
        assert.equal((headers.match(/aria-sort=/g) ?? []).length, direction ? 1 : 0);
      }
    }
  } finally {
    setLang("tr");
  }
});

test("SMART filters keep the inspector and highlighted row in sync", () => {
  const disk = sampleDisk();
  disk.smart.push({ ...disk.smart[0], id: "197", original: "Current_Pending_Sector", level: "warning" });
  const props = { disk, state: null, search: "", filter: "all", sort: "id", field: "5", advanced: false };
  setLang("en");
  try {
    for (const change of [{ search: "Current_Pending_Sector" }, { filter: "warnings" }]) {
      const html = smartView({ ...props, ...change });
      assert.match(html, /<tr class="highlighted">/);
      assert.ok(html.includes('<dt>Attribute ID</dt><dd class="mono">197</dd>'));
    }

    const noMatch = smartView({ ...props, search: "no-such-attribute" });
    assert.ok(!noMatch.includes("<dt>Attribute ID</dt>"));
    assert.ok(!noMatch.includes("The device reported no SMART rows"));
    assert.ok(noMatch.includes('<aside class="smart-inspector card"><div class="empty-state">'));
    assert.ok(smartView(props).includes('<dt>Attribute ID</dt><dd class="mono">5</dd>'));
    assert.ok(smartView({ ...props, disk: { ...disk, smart: [] } }).includes("The device reported no SMART rows"));
  } finally {
    setLang("tr");
  }
});

test("historyView renders samples, charts, and events with escaping", () => {
  const d = sampleDisk();
  const st = sampleState();
  const history: History[] = [
    {
      time: "2026-12-10T09:00:00Z",
      health_percent: 97,
      temperature_c: 38,
      power_on_hours: 120,
      host_writes_bytes: 1000,
    },
    {
      time: "2026-12-10T10:00:00Z",
      health_percent: 96,
      temperature_c: 41,
      power_on_hours: 121,
      host_writes_bytes: 2000,
    },
  ];
  const events: Event[] = [
    {
      id: 1,
      time: "2026-12-10T10:00:00Z",
      level: "warning",
      code: "TEMP_<script>xss</script>",
      message: "Sıcaklık yüksek: 41 °C",
    },
  ];

  setLang("en");
  const htmlEn = historyView({ disk: d, state: st, history, events });
  assert.ok(htmlEn.includes("Drive history &amp; events"));
  assert.ok(htmlEn.includes("2 samples"));
  assert.ok(htmlEn.includes('class="line-chart"'));
  assert.ok(htmlEn.includes("TEMP_&lt;script&gt;xss&lt;/script&gt;"));
  assert.ok(!htmlEn.includes("<script>xss</script>"));

  const emptyEn = historyView({ disk: d, state: st, history: [], events: [] });
  assert.ok(emptyEn.includes("No events recorded yet"));
  assert.ok(emptyEn.includes("No measurements yet"));

  setLang("tr");
  const htmlTr = historyView({ disk: d, state: st, history, events });
  assert.ok(htmlTr.includes("2 ölçüm"));
  assert.ok(htmlTr.includes("Olay günlüğü"));
});

test("history event times keep the active locale and invalid-date fallback across renders", () => {
  const disk = sampleDisk();
  const times = ["2026-05-08T00:00:00Z", "not-a-date", "2026-12-10T22:53:00Z"];
  const events = times.map((time, id) => ({
    time, id, disk_id: disk.id, level: "info", code: "TEST", message: "Sample",
  }));
  for (const lang of ["en", "tr", "en"] as const) {
    setLang(lang);
    const html = historyView({ disk, state: null, history: [], events });
    const rendered = Array.from(html.matchAll(/<time>(.*?)<\/time>/g), (m) => m[1]);
    const expected = times.map((time) => {
      const value = new Date(time);
      if (Number.isNaN(value.getTime())) return lang === "en" ? "Not read yet" : "Henüz okunmadı";
      return value.toLocaleString(lang === "en" ? "en-US" : "tr-TR", {
        day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit",
      });
    });
    assert.deepEqual(rendered, expected);
  }
});

test("toolsView and quickOpenCard reflect platform, update status, and write guard", () => {
  const d = sampleDisk();
  const winState = sampleState({ platform: "windows", read_only_guard: true });
  const linuxState = sampleState({ platform: "linux", read_only_guard: false });

  setLang("en");
  assert.equal(
    quickOpenCard({
      state: linuxState,
      quickOpenPending: false,
      lastPrepared: null,
      autoPrep: null,
      autoPrepPending: false,
    }),
    "",
  );

  const toolsWin = toolsView({
    disk: d,
    state: winState,
    pending: false,
    quickOpenPending: false,
    lastPrepared: { files: 3, bytes: 4096, skipped: 1, unavailable: 0 },
    autoPrep: {
      enabled: true,
      autoSelect: true,
      status: { reason: "prepared", app: "Code.exe", bytes: 2048 },
    },
    autoPrepPending: false,
    portableEdition: true,
    updateStatus: {
      status: "update_available",
      current: "1.12.1",
      latest: "1.13.0",
      download_url: "https://example.invalid/app.zip",
      asset_name: "ssd-sentinel.zip",
      asset_size: 1024 * 1024,
      url: "https://example.invalid/release",
      notes: "Bugfix <script>alert(2)</script> notes",
      message: "Yeni sürüm",
    },
  });
  assert.ok(toolsWin.includes('id="hdd-quick-open"'));
  assert.ok(toolsWin.includes("Files prepared: 3"));
  assert.ok(toolsWin.includes("Download Portable .zip (SHA-256)"));
  assert.ok(toolsWin.includes('id="write-guard-setting" checked'));
  assert.ok(!toolsWin.includes("<script>alert(2)</script>"));
  assert.ok(toolsWin.includes("Bugfix &lt;script&gt;alert(2)&lt;/script&gt; notes"));

  const toolsLinux = toolsView({
    disk: d,
    state: linuxState,
    pending: false,
    quickOpenPending: false,
    lastPrepared: null,
    autoPrep: null,
    autoPrepPending: false,
    portableEdition: false,
    updateStatus: null,
  });
  assert.ok(!toolsLinux.includes('id="hdd-quick-open"'));
  assert.ok(!toolsLinux.includes("update-panel"));
  setLang("tr");
});

test("navigation and header render props cleanly without DOM globals", () => {
  const d = sampleDisk();
  const events: Event[] = [
    { id: 1, time: "2026-12-10T10:00:00Z", level: "info", code: "SCAN", message: "ok" },
    { id: 2, time: "2026-12-10T10:01:00Z", level: "warning", code: "TEMP", message: "warm" },
  ];

  setLang("en");
  const lockedState = sampleState({ read_only_guard: true });
  const navDark = navigation({
    state: lockedState,
    page: "history",
    selected: d.id,
    events,
    brandLogoUrl: "data:image/svg+xml;utf8,<svg></svg>",
    isDark: true,
  });
  assert.ok(navDark.includes('<span class="nav-count">1</span>'));
  assert.ok(navDark.includes("Light theme"));
  assert.ok(navDark.includes('data-disk="nvme-1"'));

  const navLight = navigation({
    state: lockedState,
    page: "overview",
    selected: d.id,
    events: [],
    brandLogoUrl: "/sentinel.svg",
    isDark: false,
  });
  assert.ok(navLight.includes("Dark theme"));
  assert.ok(!navLight.includes("nav-count"));

  const xssDisk = sampleDisk();
  xssDisk.id = 'd"><script>x</script>';
  xssDisk.health.status = 'ok"><script>y</script>';
  const navXss = navigation({
    state: sampleState({ disks: [xssDisk] }),
    page: "overview",
    selected: xssDisk.id,
    events: [],
    brandLogoUrl: "/sentinel.svg",
    isDark: false,
  });
  assert.ok(navXss.includes('data-disk="d&quot;&gt;&lt;script&gt;x&lt;/script&gt;"'));
  assert.ok(navXss.includes('class="dot ok&quot;&gt;&lt;script&gt;y&lt;/script&gt;"'));
  assert.ok(!navXss.includes("<script>x</script>"));

  const hdrLocked = header({
    state: lockedState,
    disk: d,
    page: "tools",
    pending: false,
  });
  assert.ok(hdrLocked.includes("Tools &amp; Settings"));
  assert.ok(hdrLocked.includes("Read-Only"));
  assert.ok(hdrLocked.includes("Live monitoring"));

  const hdrUnlocked = header({
    state: sampleState({ read_only_guard: false, admin: false }),
    disk: d,
    page: "recovery",
    pending: false,
  });
  assert.ok(hdrUnlocked.includes("Write Unlocked"));
  assert.ok(hdrUnlocked.includes("Run as Admin"));
  assert.ok(hdrUnlocked.includes("toolbar-recovery-btn toggled"));
  setLang("tr");
});

test("modals renderDryRunBox, describeOptimization, and optimizeApiFor", () => {
  setLang("en");
  assert.equal(renderDryRunBox(undefined), "");

  const ro = renderDryRunBox({
    mode: "read_only",
    target: "C:<img onerror=alert(1)>",
    apis: "DeviceIoControl",
    rollback: "No writes",
    steps: ["Step <1>"],
  });
  assert.ok(ro.includes("Read-Only · 0 Writes"));
  assert.ok(ro.includes("&lt;img onerror=alert(1)&gt;"));
  assert.ok(ro.includes("&lt;1&gt;"));

  const mut = renderDryRunBox({
    mode: "mutating",
    target: "C:",
    apis: optimizeApiFor("compact_wsl_vhdx"),
    writeBudget: "0 B net write",
    rollback: "SQLite",
    confirmationToken: "optimize:compact_wsl_vhdx:C",
  });
  assert.ok(mut.includes("Dry-Run Impact Preview"));
  assert.ok(mut.includes("diskpart compact vdisk") || mut.includes("compact vdisk"));
  assert.ok(mut.includes("optimize:compact_wsl_vhdx:C"));

  const [wcTitle, wcBody] = describeOptimization("write_cache", "0:C", "rollback");
  assert.equal(wcTitle, "Revert hardware write cache?");
  assert.ok(wcBody.includes("Win32 IOCTL"));

  const [opTitle, opBody] = describeOptimization("apply_op", "0:D", "10");
  assert.equal(opTitle, "Reserve 10% SSD Over-Provisioning?");
  assert.ok(opBody.includes("volume D:"));

  assert.equal(optimizeApiFor("write_cache"), "IOCTL_DISK_GET/SET_CACHE_INFORMATION");
  assert.equal(optimizeApiFor("long_paths"), "RegSetKeyValueW (HKLM\\...\\FileSystem\\LongPathsEnabled)");
  assert.equal(optimizeApiFor("custom_unknown"), "custom_unknown");

  setLang("tr");
  const [trTitle] = describeOptimization("write_cache", "0:C", "enable");
  assert.equal(trTitle, "Donanım yazma önbelleğini etkinleştir?");

  assert.equal(safeImageDataUrl("data:image/png;base64,iVBORw0KGgo="), "data:image/png;base64,iVBORw0KGgo=");
  assert.equal(safeImageDataUrl(" data:image/jpeg;base64,/9j/4AAQ== "), "data:image/jpeg;base64,/9j/4AAQ==");
  assert.equal(safeImageDataUrl("data:image/webp;base64,UklGRh4="), "data:image/webp;base64,UklGRh4=");
  assert.equal(safeImageDataUrl("javascript:alert(1)"), null);
  assert.equal(safeImageDataUrl("data:image/svg+xml;base64,PHN2Zy8+"), null);
  assert.equal(safeImageDataUrl("http://example.com/a.png"), null);
  assert.equal(safeImageDataUrl(""), null);
  assert.equal(safeImageDataUrl(null), null);
});

test("performanceView escapes backend performance error HTML", () => {
  setLang("en");
  const d = sampleDisk();
  const st = sampleState({
    performance: {
      disks: [],
      error: '<img src=x onerror=alert(1)>',
    },
    profiles: { nvme: [] },
    engine: { name: "Mock", available: true },
  });
  const html = performanceView({
    disk: d,
    state: st,
    letter: "C",
    livePoints: [],
    job: null,
    benchmarkHistory: [],
    bench: {
      profile: "nvme",
      mode: "read",
      size_mib: 256,
      repeats: 1,
      seconds: 5,
      interval: 0,
      data: "random",
      row: "all",
    },
    benchPreset: "quick",
    unit: "mb_s",
    pending: false,
  });
  assert.ok(html.includes("&lt;img src=x onerror=alert(1)&gt;"));
  assert.ok(!html.includes("<img src=x onerror=alert(1)>"));
  setLang("tr");
});

test("isPinpointEngine and surfaceView recognize Linux pinpoint repair engines", () => {
  assert.equal(isPinpointEngine("pinpoint"), true);
  assert.equal(isPinpointEngine("pinpoint-linux-mounted"), true);
  assert.equal(isPinpointEngine("pinpoint-linux-raw"), true);
  assert.equal(isPinpointEngine("legacy"), false);
  assert.equal(isPinpointEngine(undefined), false);
  assert.equal(isPinpointEngine(null), false);

  setLang("en");
  const d = sampleDisk();
  const job: Job = {
    id: "surf-linux-pinpoint",
    kind: "surface",
    disk_id: d.id,
    model: d.model,
    letter: "/mnt/data",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    options: { mode: "magnetic_refresh", size_mib: 256 },
    repair_summary: {
      engine: "pinpoint-linux-mounted",
      scope: "Pinpoint Linux mounted repair",
      healed: 2,
      relocated_files: 1,
      relocated_bytes: 4096,
    },
  };
  const html = surfaceView({
    disk: d,
    state: sampleState({ platform: "linux" }),
    letter: "/mnt/data",
    job,
    surfaceHistory: [job],
    surfaceCheckpoint: null,
    blockIndex: 0,
    scan: { mode: "magnetic_refresh", size_mib: "auto" },
    pending: false,
  });
  assert.ok(html.includes("pinpoint-summary"));
  assert.ok(html.includes("Pinpoint repair summary"));
  setLang("tr");
});

test("optimizeView heading escapes ampersand once without double-escaping", () => {
  setLang("en");
  const d = sampleDisk();
  const html = optimizeView({
    d,
    state: sampleState(),
    letter: "C",
    pending: false,
    lastAuto: null,
    activeDefrag: null,
    opBounds: null,
    tierAnalysis: null,
    tierAnalyzing: false,
    tierTransferring: false,
    tierMoves: [],
    activeTierJob: null,
    devAnalysis: null,
    devScanning: false,
    devCleaning: false,
    devCustomRoot: "",
    devFilter: "all",
  });
  assert.ok(html.includes("<h1>Storage policies &amp; tiering</h1>"));
  assert.ok(!html.includes("&amp;amp;"));
  setLang("tr");
});

test("view helpers escape CSS classes, data attributes, and SVG colors", () => {
  setLang("en");
  const payload = 'x"><script>alert(1)</script>';
  const escaped = "x&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;";

  const p = pill("Warn", payload);
  assert.ok(p.includes(`class="pill ${escaped}"`));
  assert.ok(!p.includes("<script>"));

  const b = button(payload, "Save", "check", payload);
  assert.ok(b.includes(`data-action="${escaped}"`));
  assert.ok(b.includes(`class="button ${escaped}"`));
  assert.ok(!b.includes("<script>"));

  const ob = optBtn("trim", "sys", "on", "Go", false, payload);
  assert.ok(ob.includes(`class="button compact ${escaped}"`));
  assert.ok(!ob.includes("<script>"));

  const cSingle = chart([42], payload, "Single");
  assert.ok(cSingle.includes(`stroke="${escaped}"`));
  assert.ok(cSingle.includes(`fill="${escaped}"`));
  assert.ok(!cSingle.includes("<script>"));

  const job: Job = {
    id: "j1",
    kind: "surface",
    disk_id: "nvme-1",
    model: "Test",
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
  };
  const h = jobHistory([job], payload);
  assert.ok(h.includes(`data-kind="${escaped}"`));
  assert.ok(h.includes(`data-action="export-${escaped}"`));
  assert.ok(!h.includes("<script>"));
  setLang("tr");
});

test("clampPercent bounds progress values safely", () => {
  assert.equal(clampPercent(-5), 0);
  assert.equal(clampPercent(0), 0);
  assert.equal(clampPercent(42.6), 43);
  assert.equal(clampPercent(140), 100);
  assert.equal(clampPercent(Number.NaN), 0);
  assert.equal(clampPercent(Number.POSITIVE_INFINITY), 0);
  assert.equal(clampPercent(undefined), 0);
  assert.equal(clampPercent(null), 0);
});

test("surfaceView escapes block status class and formats diagnosis score and bad LBA numbers", () => {
  setLang("en");
  const d = sampleDisk();
  const maliciousStatus = 'ok"><script>alert(1)</script>';
  const job: Job = {
    id: "surf-xss",
    kind: "surface",
    disk_id: d.id,
    model: d.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [
      {
        index: 0,
        file: "test.bin",
        offset_bytes: 0,
        bytes: 4096,
        latency_ms: 12.345,
        mb_s: 120.5,
        status: maliciousStatus as "ok",
      },
    ],
    damaged_files: [],
    options: { mode: "physical_scan", size_mib: 256 },
    repair_summary: {
      full_surface: true,
      diagnosis: {
        verdict: "attention",
        score: Number.NaN,
        title: "Test",
        advice: "Check",
        unreadable: 0,
        weak: 0,
        slow: 1,
        dead_zones: 0,
        recommended_mode: "magnetic_refresh",
      },
      bad_lbas: [{ lba: 123456, latency_ms: 210 }],
    },
  };
  const html = surfaceView({
    disk: d,
    state: sampleState(),
    letter: "C",
    job,
    surfaceHistory: [job],
    surfaceCheckpoint: null,
    blockIndex: 0,
    scan: { mode: "physical_scan", size_mib: "auto" },
    pending: false,
  });
  assert.ok(html.includes("class=\"block ok&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt; selected\""));
  assert.ok(!html.includes("<script>alert(1)</script>"));
  assert.ok(html.includes('<span class="diag-score">—<span>/100</span></span>'));
  assert.ok(html.includes("LBA 123,456 (210ms)"));
  setLang("tr");
});

test("overviewView clamps health and volume percentages and escapes alert level classes", () => {
  setLang("en");
  const d = sampleDisk();
  d.health.percent = 150;
  d.volumes = [
    {
      letter: "D",
      label: "Over",
      filesystem: "NTFS",
      size_bytes: 100,
      free_bytes: 250,
    },
  ];
  d.alerts = [
    {
      code: "bad",
      level: 'warning"><script>alert(3)</script>',
      title: "Warn",
      detail: "Detail",
    },
  ];
  const html = overviewView({
    disk: d,
    state: sampleState({ disks: [d] }),
    history: [],
    healthForecast: null,
  });
  assert.ok(html.includes("<strong>100<small>%</small></strong>"));
  assert.ok(html.includes('stroke-dashoffset="0"'));
  assert.ok(html.includes("<b>0%</b>"));
  assert.ok(html.includes('class="notice-row warning&quot;&gt;&lt;script&gt;alert(3)&lt;/script&gt;"'));
  assert.ok(!html.includes("<script>alert(3)</script>"));
  setLang("tr");
});

test("recoveryAppsPanel formats NaN confidence safely and escapes status class", () => {
  setLang("en");
  const d = sampleDisk();
  const job: Job = {
    id: "rec-nan",
    kind: "recovery",
    disk_id: d.id,
    model: d.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    deleted_apps: [
      {
        name: "App<script>alert(4)</script>",
        publisher: "Pub",
        exe_path: "C:\\Program Files\\App\\app.exe",
        install_dir: "C:\\Program Files\\App",
        drive_letter: "C",
        category: "Uygulama",
        icon_source: "",
        sources: ["Prefetch"],
        run_count: 1200,
        last_run_at: null,
        confidence: Number.NaN,
        recovery_status: 'full_restore"><script>x</script>' as "full_restore",
        winget_hint: "",
        appdata_paths: [],
      },
    ],
  };
  const html = recoveryAppsPanel({
    job,
    state: sampleState(),
    pending: false,
    appSearch: "",
    appFilter: "all",
    recoveryPages: { files: 1, apps: 1 },
  });
  assert.ok(html.includes("—% confidence"));
  assert.ok(!html.includes("NaN% confidence"));
  assert.ok(html.includes("Launched 1,200x"));
  assert.ok(html.includes('app-status-reinstall_only'));
  assert.ok(html.includes("App&lt;script&gt;alert(4)&lt;/script&gt;"));
  assert.ok(!html.includes("<script>alert(4)</script>"));
  setLang("tr");
});

test("describeOptimization formats Windows drive letters and POSIX mount targets without trailing colons", () => {
  setLang("en");
  for (const act of ["apply_op", "reclaim_op", "guard_tail", "expand_tail", "release_quarantine"]) {
    const [, winBody] = describeOptimization(act, "0:D", "10");
    assert.ok(winBody.includes("D:"), `${act} missing D: in ${winBody}`);
    const [, posixBody] = describeOptimization(act, "nvme-1:/mnt/data", "10");
    assert.ok(posixBody.includes("/mnt/data"), `${act} missing /mnt/data in ${posixBody}`);
    assert.ok(!posixBody.includes("/mnt/data:"), `${act} leaked trailing colon in ${posixBody}`);
  }
  setLang("tr");
});

test("autopilotHero and optimizeView render SSD/HDD controls, warnings, bounds, and write-lock guards", () => {
  setLang("en");
  const ssd = sampleDisk();
  ssd.bus_link = { current: "PCIe 3.0 x2", max: "PCIe 4.0 x4", ceiling_mb_s: 1750, bottleneck: true };
  ssd.optimization = {
    aligned_4k: false,
    misaligned_partitions: 2,
    over_provisioning_percent: 2.5,
    unallocated_bytes: 0,
    write_cache: { enabled: false, changeable: true },
  };

  const autoJob: Job = {
    id: "auto-1",
    kind: "autopilot",
    disk_id: ssd.id,
    model: ssd.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    repair_summary: {
      steps: [
        "Windows TRIM etkinleştirildi.",
        "Güvenlik uyarısı: HDD birleştirme (defrag /O) atlandı (SMART #197 bekleyen sektör).",
      ],
    },
  };

  const heroLocked = autopilotHero({
    d: ssd,
    state: sampleState({ read_only_guard: true }),
    letter: "C",
    lastAuto: autoJob,
    pending: false,
  });
  assert.ok(heroLocked.includes("Apply SSD Endurance &amp; Policy Profile") || heroLocked.includes("Apply SSD Endurance & Policy Profile"));
  assert.ok(heroLocked.includes("Read-Only Guard active"));
  assert.ok(heroLocked.includes('class="step-advisory"'));

  const ssdHtml = optimizeView({
    d: ssd,
    state: sampleState({
      optimizations: [
        {
          key: "ntfs_trim:system",
          target: "system",
          title: "Windows TRIM",
          previous_value: "0",
          applied_value: "1",
          updated_at: "2026-12-10T10:00:00Z",
        },
        {
          key: `op:${ssd.id}:C`,
          target: `${ssd.id}:C`,
          title: "Over-Provisioning",
          previous_value: "500000000000",
          applied_value: "465000000000",
          updated_at: "2026-12-10T10:05:00Z",
        },
      ],
      windows: {
        system_tuning: {
          ntfs_trim_enabled: true,
          defrag_service: "manual",
          pcie_aspm: 0,
          hibernate_enabled: false,
          long_paths_enabled: false,
          ntfs_8dot3_creation: 1,
        },
      },
    }),
    letter: "C",
    pending: false,
    lastAuto: autoJob,
    activeDefrag: null,
    opBounds: {
      disk_id: ssd.id,
      letter: "C",
      size_min: 100_000_000_000,
      size_max: 500_000_000_000,
      current_size: 480_000_000_000,
      free_bytes: 200_000_000_000,
    },
    tierAnalysis: null,
    tierAnalyzing: false,
    tierTransferring: false,
    tierMoves: [],
    activeTierJob: null,
    devAnalysis: null,
    devScanning: false,
    devCleaning: false,
    devCustomRoot: "",
    devFilter: "all",
  });
  assert.ok(ssdHtml.includes("Bottleneck"));
  assert.ok(ssdHtml.includes("2 misaligned"));
  assert.ok(ssdHtml.includes("Disabled (260 cap)"));
  assert.ok(ssdHtml.includes("op-bounds"));
  assert.ok(ssdHtml.includes("Previous size stored"));
  assert.ok(!ssdHtml.includes("Classic HDD Defrag"));

  const hdd = { ...sampleDisk(), id: "hdd-1", type: "HDD" };
  const hddDefrag: Job = {
    id: "defrag-1",
    kind: "defrag",
    disk_id: hdd.id,
    model: hdd.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    repair_summary: { output: "Total fragmented <space>" },
  };
  const hddHtml = optimizeView({
    d: hdd,
    state: sampleState({ disks: [hdd], read_only_guard: true }),
    letter: "C",
    pending: false,
    lastAuto: null,
    activeDefrag: hddDefrag,
    opBounds: null,
    tierAnalysis: null,
    tierAnalyzing: false,
    tierTransferring: false,
    tierMoves: [],
    activeTierJob: null,
    devAnalysis: null,
    devScanning: false,
    devCleaning: false,
    devCustomRoot: "",
    devFilter: "all",
  });
  assert.ok(hddHtml.includes("Apply HDD Policy Profile"));
  assert.ok(hddHtml.includes("N/A on HDD"));
  assert.ok(hddHtml.includes("Classic HDD Defrag"));
  assert.ok(hddHtml.includes("APM 254 (Max Perf)"));
  assert.ok(hddHtml.includes("Total fragmented &lt;space&gt;"));
  setLang("tr");
});

test("recoveryScanControls, recoveryFilesPanel, recoveryAppsPanel, and recoveryView render full workspace states", () => {
  setLang("en");
  const d = sampleDisk();
  const nonAdminHtml = recoveryScanControls({
    d,
    state: sampleState({ admin: false }),
    letter: "C",
    recConfig: { mode: "deep", size_mib: "auto" },
    job: null,
    pending: false,
  });
  assert.ok(nonAdminHtml.includes("Run the app as administrator to use deep scan."));
  assert.match(nonAdminHtml, /data-action="start-recovery"[^>]*disabled/);

  const noScanHtml = recoveryView({
    d,
    state: sampleState(),
    letter: "C",
    job: null,
    pending: false,
    recConfig: { mode: "quick", size_mib: "auto" },
    recoveryFilters: { ...defaultRecoveryFileFilters },
    recoveryTab: "files",
    recoveryTabManual: false,
    lastRecoveryJobId: "",
    recoveryPages: { files: 1, apps: 1 },
    selectedRecoveryIds: new Set(),
    appSearch: "",
    appFilter: "all",
    onNewJob: () => {},
  });
  assert.ok(noScanHtml.includes("No scan yet"));

  const fileJob: Job = {
    id: "rec-files-1",
    kind: "recovery",
    disk_id: d.id,
    model: d.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    finished_at: "2026-12-10T10:02:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    recovery_items: [
      {
        id: "f1",
        name: "photo.png",
        original_path: "C:\\Users\\a\\photo.png",
        extension: "png",
        category: "photo",
        file_kind: "photo",
        size_bytes: 4096,
        deleted_at: "2026-12-09T10:00:00Z",
        source: "vss_shadow",
        confidence: 95,
        status_label: "Kurtarılabilir",
        entropy: 6.2,
        trim_zeroed: false,
        ai_summary: "Tam PNG",
        source_letter: "C",
      },
      {
        id: "f2",
        name: "archive.zip",
        original_path: "C:\\Users\\a\\archive.zip",
        extension: "zip",
        category: "archive",
        file_kind: "archive",
        size_bytes: 8192,
        deleted_at: "2026-12-09T11:00:00Z",
        source: "vss_shadow",
        confidence: 90,
        status_label: "Kurtarılabilir",
        entropy: 7.5,
        trim_zeroed: false,
        ai_summary: "ZIP",
        source_letter: "C",
      },
    ],
    deleted_apps: [
      {
        name: "Doom",
        publisher: "id",
        exe_path: "C:\\Games\\Doom\\doom.exe",
        category: "Oyun",
        recovery_status: "full_restore",
        recoverable_item_id: "f2",
        vss_recoverable: true,
        installer_found: true,
        winget_hint: "winget install Doom",
        confidence: 95,
        appdata_paths: ["C:\\Users\\a\\AppData\\Roaming\\Doom"],
        leftover_bytes: 4096,
      },
    ],
  };

  let notifiedId = "";
  const pages = { files: 1, apps: 1 };
  const filesTabHtml = recoveryView({
    d,
    state: sampleState(),
    letter: "C",
    job: fileJob,
    pending: false,
    recConfig: { mode: "quick", size_mib: "auto" },
    recoveryFilters: { ...defaultRecoveryFileFilters, category: "photo" },
    recoveryTab: "files",
    recoveryTabManual: false,
    lastRecoveryJobId: "",
    recoveryPages: pages,
    selectedRecoveryIds: new Set(["f1", "f2"]),
    appSearch: "",
    appFilter: "all",
    onNewJob: (id) => {
      notifiedId = id;
    },
  });
  assert.equal(notifiedId, "rec-files-1");
  assert.ok(filesTabHtml.includes("2 selected"));
  assert.ok(filesTabHtml.includes("1 selected outside these filters"));
  assert.ok(filesTabHtml.includes("Reset filters"));
  assert.ok(filesTabHtml.includes("Recover selected"));

  const appsHtml = recoveryAppsPanel({
    job: fileJob,
    state: sampleState(),
    pending: false,
    appSearch: "nonexistent",
    appFilter: "all",
    recoveryPages: pages,
  });
  assert.ok(appsHtml.includes("No matching apps found"));

  const filesPanelEmpty = recoveryFilesPanel({
    job: { ...fileJob, recovery_items: [] },
    state: sampleState(),
    pending: false,
    recoveryFilters: { ...defaultRecoveryFileFilters },
    recoveryPages: { files: 1, apps: 1 },
    selectedRecoveryIds: new Set(),
  });
  assert.ok(filesPanelEmpty.includes("No files found"));
  setLang("tr");
});

test("forecastCard, hasSurfaceSigns, and startGuide handle SSD/HDD and risk projections", () => {
  setLang("en");
  const ssd = sampleDisk();
  assert.equal(hasSurfaceSigns(ssd), false);

  const ssdSigned = {
    ...ssd,
    smart: [{ ...ssd.smart[0], id: "197", raw: "3 sectors" }],
  };
  assert.equal(hasSurfaceSigns(ssdSigned), true);

  const hdd = { ...ssd, type: "HDD" };
  const pendingHtml = forecastCard(ssd, { ready: false, risk_level: "ok" });
  assert.ok(pendingHtml.includes("Collecting samples"));

  const okFc: HealthForecast = {
    ready: true,
    sample_count: 18,
    span_hours: 12.5,
    daily_written_gb: 24.3,
    estimated_remaining_years: 25,
    pending_delta_7d: 0,
    reallocated_delta_7d: 0,
    uncorrectable_delta_7d: 0,
    temp_avg_7d: 38.2,
    risk_level: "ok",
  };
  const okHtml = forecastCard(ssd, okFc);
  assert.ok(okHtml.includes("forecast-ok"));
  assert.ok(okHtml.includes("Stable Trend"));
  assert.ok(okHtml.includes("20+ yr"));
  assert.ok(okHtml.includes("7d error growth: 0"));

  const critHddFc: HealthForecast = {
    ready: true,
    sample_count: 40,
    span_hours: 48,
    daily_written_gb: null,
    estimated_remaining_years: null,
    pending_delta_7d: 4,
    reallocated_delta_7d: 2,
    uncorrectable_delta_7d: 1,
    temp_avg_7d: 46.5,
    risk_level: "critical",
  };
  const critHtml = forecastCard(hdd, critHddFc);
  assert.ok(critHtml.includes("forecast-critical"));
  assert.ok(critHtml.includes("High Risk"));
  assert.ok(critHtml.includes("Counter-based"));
  assert.ok(critHtml.includes("+4 pending"));
  assert.ok(critHtml.includes("+1 uncorrectable"));

  const okGuide = startGuide(ssd, "ok");
  assert.match(okGuide, /optimize-spot recommended/);
  assert.doesNotMatch(okGuide, /surface-spot recommended/);

  const warnedGuide = startGuide(ssdSigned, "ok");
  assert.match(warnedGuide, /surface-spot recommended/);
  assert.ok(warnedGuide.includes("Start here"));

  const hddWarnGuide = startGuide(hdd, "warning");
  assert.match(hddWarnGuide, /surface-spot recommended/);
  assert.ok(hddWarnGuide.includes("Runs read-only LBA scan"));
  setLang("tr");
});

test("describeOptimization and optimizeApiFor cover all optimization branches in TR and EN", () => {
  const cases: [string, string, string, string, string][] = [
    ["write_cache", "0:C", "disable", "Disable hardware write cache?", "Donanım yazma önbelleğini kapat?"],
    ["ntfs_trim", "system", "enable", "Enable Windows TRIM?", "Windows TRIM etkinleştirilsin mi?"],
    ["ntfs_trim", "system", "rollback", "Revert TRIM setting?", "TRIM ayarını geri al?"],
    ["pcie_aspm", "system", "off", "Update PCIe Link Power Management (ASPM)?", "PCIe bağlantı güç tasarrufu (ASPM) güncellensin mi?"],
    ["pcie_aspm", "system", "rollback", "Revert PCIe ASPM power setting?", "PCIe ASPM güç ayarını geri al?"],
    ["hibernation", "system", "off", "Disable hibernation (hiberfil.sys)?", "Hazırda bekletme (hiberfil.sys) kapatılsın mı?"],
    ["hibernation", "system", "on", "Enable hibernation?", "Hazırda bekletme etkinleştirilsin mi?"],
    ["hibernation", "system", "rollback", "Revert hibernation setting?", "Hazırda bekletme ayarını geri al?"],
    ["hdd_apm", "hdd-1", "254", "Set HDD Advanced Power Management (APM)?", "HDD Gelişmiş Güç Yönetimi (APM) ayarlansın mı?"],
    ["hdd_apm", "hdd-1", "rollback", "Revert HDD APM level?", "HDD APM seviyesini geri al?"],
    ["long_paths", "system", "enable", "Enable Windows Long Paths (>260 chars)?", "Windows Uzun Yol Desteği (>260 karakter) açılsın mı?"],
    ["long_paths", "system", "disable", "Disable Windows Long Paths?", "Windows Uzun Yol Desteği kapatılsın mı?"],
    ["long_paths", "system", "rollback", "Revert Windows Long Paths setting?", "Windows uzun yol ayarı geri alınsın mı?"],
    ["ntfs_8dot3", "system", "disable", "Disable NTFS 8.3 short-name creation?", "NTFS 8.3 kısa dosya adı üretimi kapatılsın mı?"],
    ["ntfs_8dot3", "system", "default", "Restore NTFS 8.3 default (per-volume)?", "NTFS 8.3 ayarı birim bazlı varsayılana alınsın mı?"],
    ["ntfs_8dot3", "system", "rollback", "Revert NTFS 8.3 short-name setting?", "NTFS 8.3 kısa dosya adı ayarı geri alınsın mı?"],
    ["compact_wsl_vhdx", "D:\\ext4.vhdx", "compact", "Compact WSL2 / Docker VHDX?", "WSL2 / Docker VHDX sıkıştırılsın mı?"],
    ["unknown_action", "disk-9", "v1", "Confirm optimization?", "Optimizasyon onaylansın mı?"],
  ];

  for (const [action, target, val, expectedEn, expectedTr] of cases) {
    setLang("en");
    const [enTitle, enBody] = describeOptimization(action, target, val);
    assert.equal(enTitle, expectedEn);
    assert.ok(enBody.length > 10);

    setLang("tr");
    const [trTitle, trBody] = describeOptimization(action, target, val);
    assert.equal(trTitle, expectedTr);
    assert.ok(trBody.length > 10);
  }

  assert.equal(optimizeApiFor("ntfs_trim"), "fsutil.exe behavior set DisableDeleteNotify");
  assert.equal(optimizeApiFor("pcie_aspm"), "powercfg.exe /setacvalueindex (PCIe ASPM)");
  assert.equal(optimizeApiFor("hibernation"), "powercfg.exe /hibernate");
  assert.equal(optimizeApiFor("hdd_apm"), "smartctl.exe -s apm");
  assert.equal(optimizeApiFor("apply_op"), "Resize-Partition (shrink >=10 GiB reserve) + defrag /L");
  assert.equal(optimizeApiFor("guard_tail"), "Resize-Partition (shrink >=10 GiB reserve) + defrag /L");
  assert.equal(optimizeApiFor("reclaim_op"), "Resize-Partition (extend)");
  assert.equal(optimizeApiFor("expand_tail"), "Resize-Partition (extend)");
  assert.equal(optimizeApiFor("release_quarantine"), "Remove .ssd-sentinel-quarantine markers");
  assert.equal(optimizeApiFor("ntfs_8dot3"), "fsutil.exe behavior set disable8dot3");
  assert.equal(optimizeApiFor("compact_wsl_vhdx"), "wsl.exe --shutdown + diskpart.exe /s (attach vdisk readonly + compact vdisk)");
  setLang("tr");
});

test("smartTierCard and devWorkspaceCard render companion pairing, candidates, moves, and dev projects", () => {
  setLang("en");
  const ssd = sampleDisk();
  const tierAnalysis: TierAnalysis = {
    disk_id: ssd.id,
    letter: "C",
    disk_type: "NVMe SSD",
    is_ssd: true,
    fill_percent: 82.4,
    free_bytes: 80_000_000_000,
    size_bytes: 500_000_000_000,
    slc_pressure: "high",
    slc_note_tr: "SSD dolu",
    extreme_fragmented_count: 5,
    worst_extents: 120,
    companion: {
      disk_id: "hdd-1",
      model: "WD Archive",
      letter: "D",
      type: "HDD",
      free_bytes: 900_000_000_000,
      role: "hdd_archive",
    },
    total_reclaimable_bytes: 40_000_000_000,
    candidates: [
      {
        id: "cand-1",
        name: "Videos",
        path: "C:\\Users\\a\\Videos",
        is_dir: true,
        size_bytes: 40_000_000_000,
        file_count: 42,
        days_untouched: 90,
        category: "video",
        score: 88,
        reason_tr: "Eski video klasörü",
        recommended_direction: "to_hdd",
      },
    ],
    active_moves: [
      {
        id: "mv-1",
        source_path: "C:\\Users\\a\\ISO",
        target_path: "D:\\SSD-Sentinel-Arsiv\\C\\ISO",
        source_letter: "C",
        target_letter: "D",
        is_dir: true,
        junction_created: true,
        size_bytes: 10_000_000_000,
        file_count: 2,
        direction: "to_hdd",
        moved_at: "2026-12-01T10:00:00Z",
      },
    ],
    summary_tr: "1 soğuk aday",
  };

  const tierHtml = smartTierCard({
    d: ssd,
    selectedLetter: "C",
    sysLive: true,
    diskVolOk: true,
    state: sampleState(),
    tierAnalysis,
    tierAnalyzing: false,
    tierTransferring: false,
    tierMoves: [],
    activeTierJob: null,
    pending: false,
  });
  assert.ok(tierHtml.includes("SSD → HDD Tiering Ready"));
  assert.ok(tierHtml.includes("82.4% full"));
  assert.ok(tierHtml.includes("Offload to HDD (D:)"));
  assert.ok(tierHtml.includes("Restore to SSD"));
  assert.ok(tierHtml.includes("WD Archive"));

  const tierNoCompanionHtml = smartTierCard({
    d: ssd,
    selectedLetter: "C",
    sysLive: true,
    diskVolOk: true,
    state: sampleState(),
    tierAnalysis: { ...tierAnalysis, companion: null, candidates: [] },
    tierAnalyzing: false,
    tierTransferring: false,
    tierMoves: [],
    activeTierJob: null,
    pending: false,
  });
  assert.ok(tierNoCompanionHtml.includes("No companion NTFS HDD detected"));

  const devAnalysis: DevWorkspaceAnalysis = {
    disk_id: ssd.id,
    letter: "C",
    scanned_roots: ["C:\\dev"],
    scan_ms: 120,
    truncated: false,
    total_artifact_bytes: 2_000_000_000,
    stale_artifact_bytes: 1_500_000_000,
    total_cache_bytes: 3_000_000_000,
    total_vhdx_bytes: 10_000_000_000,
    total_reclaimable_bytes: 4_500_000_000,
    offload_target: {
      disk_id: "hdd-1",
      model: "WD Archive",
      letter: "D",
      type: "HDD",
      free_bytes: 900_000_000_000,
      direction: "to_hdd",
    },
    projects: [
      {
        id: "p1",
        name: "active-app",
        path: "C:\\dev\\active-app",
        stack: "node",
        days_untouched: 2,
        stale: false,
        has_git: true,
        has_env: true,
        recent_git_edit: true,
        artifact_bytes: 500_000_000,
        artifacts: [
          {
            id: "a1",
            name: "node_modules",
            path: "C:\\dev\\active-app\\node_modules",
            size_bytes: 500_000_000,
            file_count: 1000,
            clean_token: "tok-1",
          },
        ],
      },
      {
        id: "p2",
        name: "old-rust",
        path: "C:\\dev\\old-rust",
        stack: "rust",
        days_untouched: 30,
        stale: true,
        has_git: false,
        has_env: false,
        recent_git_edit: false,
        artifact_bytes: 1_500_000_000,
        artifacts: [],
      },
    ],
    global_caches: [
      {
        id: "gc-1",
        name: "Ollama",
        name_en: "Ollama Models",
        kind: "ai_model",
        path: "C:\\Users\\a\\.ollama",
        size_bytes: 3_000_000_000,
        file_count: 8,
        days_untouched: 12,
        is_junction: true,
        can_offload: false,
        can_clean: true,
        clean_token: "tok-cache",
        note_tr: "Not",
        note_en: "AI weights cache",
      },
    ],
    vhdx_files: [
      {
        id: "vhdx-1",
        name: "docker_data.vhdx",
        kind: "docker_vhdx",
        path: "C:\\Users\\a\\AppData\\Local\\Docker\\ext4.vhdx",
        drive_letter: "C",
        size_bytes: 10_000_000_000,
      },
    ],
    summary_tr: "",
    summary_en: "",
  };

  const devStaleHtml = devWorkspaceCard({
    d: ssd,
    selectedLetter: "C",
    sysLive: true,
    diskVolOk: true,
    state: sampleState({
      windows: { system_tuning: { dev_drive_supported: true } },
    }),
    devAnalysis,
    devScanning: false,
    devCleaning: false,
    tierTransferring: false,
    devCustomRoot: "C:\\custom",
    devFilter: "stale",
    pending: false,
  });
  assert.ok(devStaleHtml.includes("old-rust"));
  assert.ok(!devStaleHtml.includes("active-app"));
  assert.ok(devStaleHtml.includes("Clean Cache"));
  assert.ok(devStaleHtml.includes("Compact VHDX"));
  assert.ok(devStaleHtml.includes("Dev Drive Ready (ReFS)"));
  assert.ok(devStaleHtml.includes("C:\\custom"));
  setLang("tr");
});

test("chart draws markers only for isolated readings and never connects across gaps", () => {
  function strokes(points: (number | null)[]) {
    const svg = chart(points);
    const path = svg.match(/<path d="([^"]+)" stroke=/)?.[1] ?? "";
    const markers = Array.from(svg.matchAll(/<circle cx="([^"]+)" cy="([^"]+)"/g),
      ([, x, y]) => [Number(x), Number(y)]);
    return { commands: path.match(/[ML]/g) ?? [], markers };
  }

  assert.deepEqual(strokes([40, null, 45]), {
    commands: ["M", "M"], markers: [[12, 90], [588, 25]],
  });
  assert.deepEqual(strokes([40, 41, null, 45]), {
    commands: ["M", "L", "M"], markers: [[588, 25]],
  });
  assert.deepEqual(strokes([null, 42, Number.NaN]), {
    commands: ["M"], markers: [[300, 90]],
  });
  assert.deepEqual(strokes([null, null]), { commands: [], markers: [] });
});

test("fullScanEstimate, deepRecoveryEstimateFor, chart, and jobHistory handle edge cases", () => {
  setLang("en");
  const nvme = sampleDisk();
  assert.ok(fullScanEstimate(nvme).includes("Read-only; stop anytime."));

  const unknownCap = {
    ...nvme,
    metrics: { ...nvme.metrics, capacity_bytes: 0 },
  };
  assert.equal(fullScanEstimate(unknownCap), "Reads the entire drive sequentially.");

  const hdd = {
    ...nvme,
    type: "HDD",
    interface: "SATA/600",
    metrics: { ...nvme.metrics, capacity_bytes: 2_000_000_000_000 },
    volumes: [{ letter: "D", label: "Data", filesystem: "NTFS", size_bytes: 2_000_000_000_000, free_bytes: 1_500_000_000_000 }],
  };
  assert.ok(fullScanEstimate(hdd).includes("2 TB"));
  assert.ok(deepRecoveryEstimateFor(hdd, "D").includes("Scans up to"));
  assert.equal(
    deepRecoveryEstimateFor({ ...hdd, volumes: [] }, "D"),
    "Scans unallocated space for file signatures.",
  );

  assert.ok(chart([]).includes("No measurements yet"));
  assert.ok(chart([null, Number.NaN]).includes("No measurements yet"));
  assert.ok(chart([50]).includes("<circle"));
  const gapped = chart([10, 20, null, 30, 40], "var(--ok)", "Temp gap");
  const dataPath = gapped.match(/<path d="([^"]+)" stroke=/)?.[1] ?? "";
  assert.equal((dataPath.match(/M\d/g) ?? []).length, 2);

  const emptyHist = jobHistory([], "benchmark");
  assert.ok(emptyHist.includes("Previous benchmarks"));
  assert.ok(emptyHist.includes("No recorded runs yet."));
  assert.match(emptyHist, /data-action="export-benchmark"[^>]*disabled/);

  const slcJob: Job = {
    id: "b1",
    kind: "benchmark",
    disk_id: nvme.id,
    model: nvme.model,
    letter: "C",
    started_at: "2026-12-10T10:00:00Z",
    status: "completed",
    progress: 100,
    phase: "Tamamlandı",
    blocks: [],
    damaged_files: [],
    options: { profile: "slc", write_budget_gib: 16, mode: "write" },
  };
  const benchHist = jobHistory([slcJob], "benchmark");
  assert.ok(benchHist.includes("SLC · 16 GiB"));
  assert.ok(benchHist.includes('data-view-job="b1"'));
  setLang("tr");
});

test("buildOptimizeDryRun and buildDevCleanDryRun produce localized manifests", () => {
  setLang("en");
  const optEn = buildOptimizeDryRun("write_cache", "0:C", "optimize:write_cache:0:C");
  assert.equal(optEn.mode, "mutating");
  assert.equal(optEn.target, "0:C");
  assert.equal(optEn.apis, "IOCTL_DISK_GET/SET_CACHE_INFORMATION");
  assert.ok(optEn.rollback.includes("SQLite optimizations table"));
  assert.equal(optEn.confirmationToken, "optimize:write_cache:0:C");

  const devEn = buildDevCleanDryRun("C:\\proj\\node_modules", 500_000, "tok-dev");
  assert.equal(devEn.mode, "mutating");
  assert.equal(devEn.target, "C:\\proj\\node_modules");
  assert.ok(devEn.writeBudget?.includes("500 KB"));
  assert.ok(devEn.writeBudget?.includes("Source code & .env protected"));
  assert.ok(devEn.rollback.includes("npm / cargo / pip / uv"));

  setLang("tr");
  const optTr = buildOptimizeDryRun("ntfs_trim", "system", "optimize:ntfs_trim:system");
  assert.ok(optTr.rollback.includes("SQLite optimizations tablosunda"));
  const devTr = buildDevCleanDryRun("/tmp/target", 1_500_000, "tok-tr");
  assert.ok(devTr.writeBudget?.includes("Kaynak kod ve .env korunur"));
});
