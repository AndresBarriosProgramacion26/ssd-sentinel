import { invoke } from "@tauri-apps/api/core";
import brandLogo from "../assets/sentinel.svg";
import { icon } from "./icons";
import {
  defaultRecoveryFileFilters,
  filteredRecoveryFiles,
  recoveryFileDetails,
  recoveryFileName,
  recoveryPageWindow,
  type RecoveryTab,
} from "./recovery-files";
import {
  L,
  detectInitialLang,
  getLang,
  setLang,
  translateBackendError,
  translateJobPhase,
  translateRecoveryText,
  translateTierAnalysis,
  translateUpdateMessage,
  type Lang,
} from "./i18n";
import {
  canStart,
  canMaintain,
  canOptimizeSystem,
  canWrite,
  checkpointProgress,
  computePollSignature,
  escape as e,
  isRecoverableRow,
  isWriteLocked,
  mappingDisabledReason,
  type AppFilter,
} from "./ui";
import type {
  AppState,
  BatchRestoreResult,
  DevWorkspaceAnalysis,
  Disk,
  Event,
  HealthForecast,
  History,
  Job,
  RecoveredItem,
  RecoveryPreview,
  RepairSummary,
  SurfaceCheckpoint,
  TierAnalysis,
  TierMoveRecord,
} from "./types";
import {
  active,
  autoSurfaceMibFor,
  blockStatus,
  button,
  clampPercent,
  date,
  durationText,
  empty,
  fmt,
  fmtBytes,
  fmtVolume,
  fullScanEstimate,
  heading as viewHeading,
  jobHistory,
  pill,
  recoverySourceLabel,
  selectedVolumeFor,
  statusText,
  writeDisabledReasonFor,
} from "./views/helpers";
import { overviewView } from "./views/overview";
import { historyView } from "./views/history";
import {
  describeOptimization,
  optimizeApiFor,
  renderDryRunBox,
  safeImageDataUrl,
  type DryRunSpec,
} from "./views/modals";
import {
  toolsView,
  type AutoPrep,
  type PrepareResult,
  type UpdateStatus,
} from "./views/tools";
import { optimizeView, type OpBounds } from "./views/optimize";
import { performanceView } from "./views/performance";
import { header, navigation, type Page } from "./views/shell";
import {
  activeRecoveryTab as activeRecoveryTabFor,
  recoveryView,
  type RecoveryScanConfig,
} from "./views/recovery";
import { surfaceView } from "./views/surface";
import { smartView } from "./views/smart";
import { mergedTierMoves as mergedTierMovesFor } from "./views/tiering";
import "./style.css";
import "./recovery.css";

const hadStoredLang = (() => {
  try {
    return !!localStorage.getItem("sentinel-lang");
  } catch {
    return false;
  }
})();
setLang(detectInitialLang());
let lastSyncedBackendLang = "";
let state: AppState | null = null;
let selected = "",
  page: Page = "overview",
  search = "",
  filter = "all",
  advanced = false,
  sort = "default",
  field = "",
  blockIndex = 0;
let history: History[] = [],
  events: Event[] = [],
  benchmarkHistory: Job[] = [],
  surfaceHistory: Job[] = [],
  defragHistory: Job[] = [],
  smartTierHistory: Job[] = [],
  autopilotHistory: Job[] = [],
  recoveryHistory: Job[] = [],
  healthForecast: HealthForecast | null = null,
  surfaceCheckpoint: SurfaceCheckpoint | null = null,
  tierAnalysis: TierAnalysis | null = null,
  tierMoves: TierMoveRecord[] = [],
  tierAnalyzing = false,
  tierTransferring = false,
  devAnalysis: DevWorkspaceAnalysis | null = null,
  devScanning = false,
  devCleaning = false,
  devCustomRoot = "",
  devFilter: "all" | "stale" = "all",
  viewedJob: Job | null = null;
let recoveryFilters = { ...defaultRecoveryFileFilters };
let recoveryTab: RecoveryTab = "files",
  recoveryTabManual = false,
  lastRecoveryJobId = "",
  appSearch = "",
  appFilter: AppFilter = "all";
const recoveryPages = { files: 1, apps: 1 };
const selectedRecoveryIds = new Set<string>();
// Budgets are always "auto": the Rust core picks the most thorough safe value.
const recConfig: RecoveryScanConfig = {
  mode: "quick",
  size_mib: "auto",
};
let opBounds: OpBounds | null = null;
let updateStatus: UpdateStatus | null = null;
let autoUpdateChecked = false;
let updateBannerDismissed = false;
let pending = false,
  polling = false,
  detailKey = "",
  loadSequence = 0,
  lastPollSignature = "",
  connectionError = "";
let benchPreset: "quick" | "full" | "custom" = "quick";
const bench = {
  profile: "standard",
  mode: "read",
  size_mib: 256,
  repeats: 1,
  seconds: 5,
  interval: 0,
  data: "random",
  row: "all",
};
const scan: { mode: string; size_mib: number | "auto" } = {
  mode: "",
  size_mib: "auto",
};
let letter = "";
let unit: "mb_s" | "iops" | "latency_us" = "mb_s";
const livePoints = new Map<string, { read: number; write: number }[]>();
const root = document.querySelector<HTMLDivElement>("#app")!;
const dialog = document.querySelector<HTMLDialogElement>("#confirmation")!;
function showDialogModal() {
  if (dialog.open) dialog.close();
  dialog.showModal();
}
const theme =
  localStorage.getItem("sentinel-theme") === "light" ? "light" : "dark";
document.documentElement.dataset.theme = theme;
const syncSkipLink = () => {
  const skip = document.querySelector<HTMLAnchorElement>(".skip-link");
  if (skip) skip.textContent = L("İçeriğe geç", "Skip to content");
};
syncSkipLink();
const disk = () => state?.disks.find((d) => d.id === selected);
const isPortableEdition = () =>
  !!(
    state?.portable ||
    updateStatus?.portable ||
    updateStatus?.asset_kind === "portable_zip"
  );
const currentJob = (kind: string) =>
  viewedJob?.kind === kind && viewedJob.disk_id === selected
    ? viewedJob
    : state?.job?.kind === kind && state.job.disk_id === selected
      ? state.job
      : null;
const recoveryJob = () => currentJob("recovery") ?? recoveryHistory.find((job) => job.disk_id === selected) ?? null;

function toast(rawText: string, error = false) {
  const text = translateBackendError(rawText, getLang());
  const node = document.querySelector<HTMLDivElement>("#toast")!;
  node.textContent = text;
  node.className = `visible ${error ? "error" : ""}`;
  window.setTimeout(() => {
    if (node.textContent === text) node.className = "";
  }, 6500);
}

const heading = (
  d: Disk,
  kicker: string,
  title: string,
  subtitle: string,
  extra = "",
) => viewHeading(d, kicker, title, subtitle, extra, state?.updated_at);

const selectedVolume = (d: Disk) => selectedVolumeFor(d, letter);
const autoSurfaceMib = (mode: string, d: Disk) => autoSurfaceMibFor(mode, d, letter);
const writeDisabledReason = (d: Disk) => writeDisabledReasonFor(d, state);

const mergedTierMoves = (analysis: TierAnalysis | null = null): TierMoveRecord[] =>
  mergedTierMovesFor(tierMoves, state, analysis);

const activeRecoveryTab = (job: Job | null): RecoveryTab =>
  activeRecoveryTabFor(job, recoveryTabManual, recoveryTab);







let quickOpenPending = false;
let lastPrepared: PrepareResult | null = null;
let autoPrep: AutoPrep | null = null;
let autoPrepPending = false;
async function autoPrepAction(enabled: boolean | null, add = false, autoSelect: boolean | null = null) {
  if (autoPrepPending) return;
  autoPrepPending = true;
  try {
    autoPrep = await invoke<AutoPrep>("app_cache_config", {enabled,add,autoSelect});
  } catch (err) { toast(String(err),true); }
  finally { autoPrepPending = false; render(); }
}

async function runQuickOpen(folder: boolean) {
  if (quickOpenPending) return;
  quickOpenPending = true;
  render();
  try {
    if (folder) await invoke("hdd_quick_open", { folder });
    else {
      const result = await invoke<PrepareResult | null>("hdd_quick_open", { folder });
      if (result) lastPrepared = result;
    }
  } catch (error) {
    toast(String(error), true);
  } finally {
    quickOpenPending = false;
    render();
  }
}

function currentPollSignature(): string {
  const detailCounts = `${history.length}:${events.length}:${benchmarkHistory.length}:${surfaceHistory.length}:${defragHistory.length}:${smartTierHistory.length}:${autopilotHistory.length}:${recoveryHistory.length}`;
  return computePollSignature(state, {
    page,
    selected,
    letter,
    connectionError,
    lang: getLang(),
    detailCounts,
    forecast: healthForecast,
    checkpoint: surfaceCheckpoint,
    tierAnalysis,
    tierMoves,
    tierBusy: tierAnalyzing || tierTransferring,
    devAnalysis,
    devBusy: devScanning || devCleaning,
    devFilter,
    devCustomRoot,
  });
}

function render() {
  const lang = getLang();
  const focus = document.activeElement as HTMLInputElement | null;
  const id = focus?.id,
    start = focus?.selectionStart,
    end = focus?.selectionEnd;
  const scroll = document.querySelector("#main")?.scrollTop ?? 0;
  const openKeys = new Set<string>();
  const openUnkeyed: boolean[] = [];
  document.querySelectorAll<HTMLDetailsElement>("details").forEach((el) => {
    const k = el.dataset.detailsKey;
    if (k) {
      if (el.open) openKeys.add(k);
    } else {
      openUnkeyed.push(el.open);
    }
  });
  const d = disk();
  const partialWarnings = state?.partial_warnings ?? [];
  let content = d
    ? {
        overview: (d: Disk) => overviewView({ disk: d, state, history, healthForecast }),
        smart: (d: Disk) => smartView({ disk: d, state, search, filter, sort, field, advanced }),
        performance: (d: Disk) =>
          performanceView({
            disk: d,
            state,
            letter,
            livePoints: livePoints.get(d.id) ?? [],
            job: currentJob("benchmark"),
            benchmarkHistory,
            bench,
            benchPreset,
            unit,
            pending,
          }),
        optimize: (d: Disk) =>
          optimizeView({
            d,
            state,
            letter,
            pending,
            lastAuto: currentJob("autopilot") ?? autopilotHistory[0] ?? null,
            activeDefrag: currentJob("defrag") ?? defragHistory[0] ?? null,
            opBounds,
            tierAnalysis,
            tierAnalyzing,
            tierTransferring,
            tierMoves,
            activeTierJob: currentJob("smart_tier") ?? smartTierHistory[0] ?? null,
            devAnalysis,
            devScanning,
            devCleaning,
            devCustomRoot,
            devFilter,
          }),
        surface: (d: Disk) =>
          surfaceView({
            disk: d,
            state,
            letter,
            job: currentJob("surface") ?? surfaceHistory[0] ?? null,
            surfaceHistory,
            surfaceCheckpoint,
            blockIndex,
            scan,
            pending,
          }),
        recovery: (d: Disk) =>
          recoveryView({
            d,
            state,
            letter,
            job: recoveryJob(),
            pending,
            recConfig,
            recoveryFilters,
            recoveryTab,
            recoveryTabManual,
            lastRecoveryJobId,
            recoveryPages,
            selectedRecoveryIds,
            appSearch,
            appFilter,
            onNewJob: (jobId: string) => {
              lastRecoveryJobId = jobId;
              selectedRecoveryIds.clear();
              recoveryPages.files = recoveryPages.apps = 1;
              recoveryTabManual = false;
            },
          }),
        history: (d: Disk) => historyView({ disk: d, state, history, events }),
        tools: (d: Disk) =>
          toolsView({
            disk: d,
            state,
            pending,
            quickOpenPending,
            lastPrepared,
            autoPrep,
            autoPrepPending,
            updateStatus,
            portableEdition: isPortableEdition(),
          }),
      }[page](d)
    : empty(
        state?.updating ? L("Diskler okunuyor…", "Scanning drives…", lang) : L("Disk bilgisi bulunamadı", "No drives detected", lang),
        translateBackendError(state?.error, lang) ||
          L("smartctl bağlantısını ve yönetici erişimini kontrol edin.", "Verify smartctl bundle path and administrator permissions.", lang),
        "disk",
      );
  const partialBanner = partialWarnings.length
    ? `<div class="warning-banner" role="status"><div class="warning-banner-main">${icon("alert")}<div class="warning-banner-text"><strong>${L("Kısmi SMART okuma uyarısı", "Partial SMART read warning", lang)}</strong><ul>${partialWarnings.map((w) => `<li>${e(translateBackendError(w, lang))}</li>`).join("")}</ul></div></div>${!state?.admin && state?.source === "live" ? button("elevate", L("Yönetici olarak aç", "Run as Admin", lang), "lock", "compact primary warning-elevate", pending) : ""}</div>`
    : "";
  const updateBanner =
    updateStatus?.status === "update_available" &&
    !updateBannerDismissed &&
    page !== "tools"
      ? `<div class="update-banner" role="status"><div class="update-banner-main">${icon("info")}<div><strong>${L(`Yeni sürüm hazır: ${e(updateStatus.latest ?? "")}`, `New release available: ${e(updateStatus.latest ?? "")}`, lang)}</strong><p>${(isPortableEdition() ? L("Resmi taşınabilir .zip, SHA-256 ile doğrulanarak .\\data\\updates klasörüne indirilir.", "The official portable .zip is downloaded to .\\data\\updates and verified with SHA-256.", lang) : L("Resmi GitHub sürümü SHA-256 doğrulaması ile tek tıkla kurulabilir.", "Official GitHub release verified with SHA-256 — one click to install.", lang))}</p></div></div><div class="inline-actions">${updateStatus.download_url && updateStatus.asset_name ? button("install-update", (isPortableEdition() ? L("Taşınabilir .zip İndir (SHA-256)", "Download Portable .zip (SHA-256)", lang) : L("İndir ve Güncelle (SHA-256)", "Download &amp; Update (SHA-256)", lang)), "export", "compact primary", pending) : ""}${updateStatus.url ? button("open-release", L("Sürüm Notları", "Release Notes", lang), "arrow", "compact quiet", pending) : ""}${button("dismiss-update-banner", L("Daha sonra", "Later", lang), "stop", "compact quiet", false)}</div></div>`
      : "";
  const activePct = state?.job && active(state.job) ? clampPercent(state.job.progress) : 0;
  root.innerHTML = `${navigation({ state, page, selected, events, brandLogoUrl: brandLogo, isDark: document.documentElement.dataset.theme === "dark" })}<div class="workspace">${header({ state, disk: d, page, pending })}<main id="main" tabindex="-1">${connectionError ? `<div class="error-banner">${icon("alert")}${e(translateBackendError(connectionError, lang))}</div>` : ""}${state?.error ? `<div class="error-banner">${icon("alert")}${e(translateBackendError(state.error, lang))}</div>` : ""}${partialBanner}${updateBanner}${state?.source === "replay" ? `<div class="replay-banner">${icon("history")}${L("Kaydedilmiş SMART ölçümleri görüntüleniyor. Canlı disk işlemleri devre dışı.", "Snapshot replay active. Live disk operations are disabled.", lang)}</div>` : ""}${content}<footer class="page-footer"><span>${icon("shield")}SSD Sentinel <b>v${e(state?.version ?? "1.12.1")}</b></span><span>${L("Yerel ölçüm. Açık veri. Bilinçli karar.", "Local telemetry. Transparent data. Informed action.", lang)}</span><span class="rust-badge">Rust <i>+</i> Tauri</span></footer></main>${state?.job && active(state.job) ? `<div class="active-job-bar"><span class="live-dot"></span><div><strong>${e(state.job.model)} · ${e(fmtVolume(state.job.letter))}</strong><small>${e(translateJobPhase(state.job.phase, lang))}</small></div><progress max="100" value="${activePct}"></progress><b>${activePct}%</b>${button("cancel-job", L("Durdur", "Stop", lang), "stop", "compact danger", state.job.status === "cancelling")}</div>` : ""}</div>`;
  const recoveryPageCheckbox = root.querySelector<HTMLInputElement>("#rec-select-page[data-partial]");
  if (recoveryPageCheckbox) recoveryPageCheckbox.indeterminate = true;
  document.querySelector("#main")!.scrollTop = scroll;
  if (id) {
    const input = document.getElementById(id) as HTMLInputElement | null;
    input?.focus({ preventScroll: true });
    if (input?.tagName === "INPUT" && start !== null && start !== undefined) {
      try {
        input.setSelectionRange(start, end ?? start);
      } catch {}
    }
  }
  let unkeyedIdx = 0;
  document.querySelectorAll<HTMLDetailsElement>("details").forEach((el) => {
    const k = el.dataset.detailsKey;
    if (k) {
      if (openKeys.has(k)) el.open = true;
    } else {
      if (openUnkeyed[unkeyedIdx]) el.open = true;
      unkeyedIdx++;
    }
  });
  lastPollSignature = currentPollSignature();
}

function renderRecoveryResults() {
  render();
  const panel = root.querySelector(".rec-tab-panel");
  const main = root.querySelector("#main");
  if (panel && main && panel.getBoundingClientRect().top < main.getBoundingClientRect().top) {
    panel.scrollIntoView({ block: "start", inline: "nearest" });
  }
}

function setRecoveryTab(tab: RecoveryTab) {
  recoveryTab = tab;
  recoveryTabManual = true;
  renderRecoveryResults();
  document.getElementById(`rec-tab-${tab}`)?.focus({ preventScroll: true });
}

function setRecoveryPage(value: string) {
  const next = Number(value);
  if (!Number.isInteger(next) || next < 1) return;
  const focus = document.activeElement?.id;
  recoveryPages[activeRecoveryTab(recoveryJob())] = next;
  renderRecoveryResults();
  if ((focus === "recovery-prev" || focus === "recovery-next") && document.getElementById(focus)?.matches(":disabled")) {
    document.getElementById("recovery-page")?.focus({ preventScroll: true });
  }
}

function updateRecoveryFilter<K extends keyof typeof recoveryFilters>(key: K, value: (typeof recoveryFilters)[K]) {
  recoveryFilters[key] = value;
  recoveryPages.files = 1;
  renderRecoveryResults();
}

function applyLanguage(next: Lang) {
  setLang(next);
  syncSkipLink();
  lastSyncedBackendLang = next;
  const activeToast = document.querySelector<HTMLDivElement>("#toast");
  if (activeToast) {
    activeToast.className = "";
    activeToast.textContent = "";
  }
  if (state) {
    state.language = next;
    void invoke("set_preferences", {
      minimiseToTray: state.minimise_to_tray,
      theme: document.documentElement.dataset.theme,
      healthMode: state.health_mode,
      language: next,
      readOnlyGuard: state.read_only_guard ?? true,
    }).catch(() => {});
  }
  render();
}

async function loadDetails(force = false) {
  const d = disk();
  if (!d || !state) return;
  const key = `${d.id}:${state.updated_at}:${state.job?.status ?? ""}:${state.job?.finished_at ?? ""}`;
  if (!force && detailKey === key) return;
  detailKey = key;
  const seq = ++loadSequence;
  try {
    const [h, ev, b, s, df, st, ap, rec, fc, cp, tm] = await Promise.all([
      invoke<History[]>("get_history", { diskId: d.id }),
      invoke<Event[]>("get_events", { diskId: d.id }),
      invoke<Job[]>("get_jobs", { kind: "benchmark", diskId: d.id }),
      invoke<Job[]>("get_jobs", { kind: "surface", diskId: d.id }),
      invoke<Job[]>("get_jobs", { kind: "defrag", diskId: d.id }).catch(() => []),
      invoke<Job[]>("get_jobs", { kind: "smart_tier", diskId: d.id }).catch(() => []),
      invoke<Job[]>("get_jobs", { kind: "autopilot", diskId: d.id }).catch(() => []),
      invoke<Job[]>("get_jobs", { kind: "recovery", diskId: d.id }).catch(() => []),
      invoke<HealthForecast | null>("get_health_forecast", { diskId: d.id }).catch(() => null),
      invoke<SurfaceCheckpoint | null>("get_surface_checkpoint", { diskId: d.id }).catch(() => null),
      invoke<TierMoveRecord[]>("list_tier_moves").catch(() => state?.tier_moves ?? []),
    ]);
    if (seq !== loadSequence || selected !== d.id) return;
    history = h;
    events = ev;
    benchmarkHistory = b;
    surfaceHistory = s;
    defragHistory = df;
    smartTierHistory = st;
    autopilotHistory = ap;
    recoveryHistory = rec;
    healthForecast = fc;
    surfaceCheckpoint = cp;
    tierMoves = Array.isArray(tm) ? tm : [];
    render();
  } catch (error) {
    detailKey = "";
    toast(L(`Geçmiş okunamadı: ${String(error)}`, `Failed to load history: ${String(error)}`), true);
  }
}

async function poll() {
  if (polling) return;
  polling = true;
  try {
    state = await invoke<AppState>("get_state");
    connectionError = "";
    const backendLang =
      state.language === "en" ? "en" : state.language === "tr" ? "tr" : "";
    if (backendLang) {
      if (!lastSyncedBackendLang) {
        if (!hadStoredLang && backendLang !== getLang()) {
          setLang(backendLang);
          syncSkipLink();
        } else if (hadStoredLang && backendLang !== getLang()) {
          void invoke("set_preferences", {
            minimiseToTray: state.minimise_to_tray,
            theme: document.documentElement.dataset.theme,
            healthMode: state.health_mode,
            language: getLang(),
            readOnlyGuard: state.read_only_guard ?? true,
          }).catch(() => {});
        }
      } else if (backendLang !== lastSyncedBackendLang && backendLang !== getLang()) {
        setLang(backendLang);
        syncSkipLink();
      }
      lastSyncedBackendLang = backendLang;
    }
    if (!state.disks.some((d) => d.id === selected)) {
      selected = state.disks[0]?.id ?? "";
      detailKey = "";
      history = [];
      events = [];
      smartTierHistory = [];
      healthForecast = null;
      surfaceCheckpoint = null;
      tierAnalysis = null;
      viewedJob = null;
    }
    const d = disk();
    if (d && !d.volumes.some((v) => v.letter === letter))
      letter = d.volumes[0]?.letter ?? "";
    const p = state.performance.disks.find(
      (p) => p.number === d?.os_disk_number,
    );
    if (d && p) {
      const points = livePoints.get(d.id) ?? [];
      points.push({ read: p.read_bps, write: p.write_bps });
      livePoints.set(d.id, points.slice(-40));
    }
    const sig = currentPollSignature();
    // Preserve an open native select and modal while fresh data remains in memory,
    // and skip redundant full-DOM redraws when visible state has not changed.
    if (
      sig !== lastPollSignature &&
      document.activeElement?.tagName !== "SELECT" &&
      !dialog.open
    ) {
      render();
    }
    void maybeAutoCheckUpdates();
    await loadDetails();
  } catch (error) {
    connectionError = L(
      `Rust çekirdeğine erişilemedi: ${String(error)}`,
      `Failed to reach Rust core: ${String(error)}`,
    );
    if (state) {
      state.stale = true;
      state.performance = { disks: [], error: connectionError };
    }
    render();
  } finally {
    polling = false;
  }
}

async function maybeAutoCheckUpdates() {
  if (autoUpdateChecked || !state || state.source !== "live") return;
  if (state.auto_check_updates === false) return;
  autoUpdateChecked = true;
  try {
    const res = await invoke<typeof updateStatus>("check_updates");
    if (res?.status === "update_available") {
      updateStatus = res;
      updateBannerDismissed = false;
      render();
    }
  } catch {
    // Stay silent on offline/startup network failure.
  }
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {}
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    ta.remove();
    return ok;
  } catch {
    return false;
  }
}

async function openRecoveryPreview(
  jobId: string,
  item: RecoveredItem,
) {
  const lang = getLang();
  const itemName = recoveryFileName(item, lang);
  const heading = `<div><h2 id="confirm-title" dir="auto">${e(itemName)}</h2>${item.source === "carved" ? `<p class="preview-meta">${L("Özgün ad ve konum bulunamadı.", "The original name and location were unavailable.", lang)}</p>` : ""}</div>`;
  const close = `<button type="button" class="button quiet" id="close-result">${L("Kapat", "Close", lang)}</button>`;
  dialog.innerHTML = `<div class="preview-modal"><div class="preview-head">${heading}</div><p class="muted" role="status">${L("Önizleme hazırlanıyor…", "Loading preview…", lang)}</p><div class="dialog-actions">${close}</div></div>`;
  const loading = dialog.firstElementChild;
  dialog.querySelector("#close-result")?.addEventListener("click", () => dialog.close());
  showDialogModal();
  try {
    const res = await invoke<RecoveryPreview>("preview_recovered_item", {
      jobId,
      itemId: item.id,
    });
    if (!dialog.open || dialog.firstElementChild !== loading) return;
    const repairBanner =
      res.repaired || res.repair_note
        ? `<div class="preview-repair-banner">${icon("check")}<div><strong>${res.repaired ? L("Otomatik Onarıldı", "Auto-Repaired", lang) : L("Medya Durumu", "Media Status", lang)}</strong>${res.repair_note ? `<p>${e(translateRecoveryText(res.repair_note, lang))}</p>` : ""}</div></div>`
        : "";
    let body = repairBanner;
    let detailsItem = item;
    if (res.kind === "image") {
      const safeUrl = safeImageDataUrl(res.data_url);
      if (safeUrl) {
        const dims =
          res.width && res.height ? ` · ${res.width}×${res.height}` : "";
        body = `${repairBanner}<div class="preview-image-wrap"><img class="preview-image" src="${e(safeUrl)}" alt="${e(itemName)}"></div><p class="preview-meta">${e(res.mime)}${dims} · ${fmtBytes(res.size_bytes)}</p>`;
      } else {
        body = `${repairBanner}<div class="preview-unavailable">${icon("info")}<div><strong>${L("Önizleme kullanılamıyor", "Preview unavailable", lang)}</strong><p>${L("Görsel veri biçimi güvenli değil.", "Image preview data format is unsafe.", lang)}</p></div></div>`;
      }
    } else if (res.kind === "text") {
      const maskedCount = Number(res.secrets_masked ?? 0);
      const hasSecretMask = maskedCount > 0 && typeof res.raw_text === "string";
      const secretBanner = hasSecretMask
        ? `<div class="preview-secret-banner">${icon("lock")}<div><strong>${L(`${maskedCount} hassas satır (.env / API anahtarı) maskelendi`, `${maskedCount} sensitive line(s) (.env / API keys) masked`, lang)}</strong><p>${L("Kurtar dediğinizde orijinal içerik olduğu gibi kaydedilir.", "Restoring saves the original unmasked file bytes.", lang)}</p></div><button type="button" class="button compact quiet" id="toggle-secret-mask">${L("Gizli Değerleri Göster", "Reveal Secrets", lang)}</button></div>`
        : "";
      body = `${repairBanner}${secretBanner}<pre class="preview-text" id="preview-text-pre">${e(res.text)}</pre><p class="preview-meta">${fmtBytes(res.size_bytes)}${res.truncated ? ` · ${L("İlk 16 KiB gösteriliyor", "Showing first 16 KiB", lang)}` : ""}</p>`;
    } else if (res.kind === "binary") {
      const m = res.metadata;
      detailsItem = {
        ...item,
        product_name: m?.product_name || item.product_name,
        publisher: m?.publisher || item.publisher,
        sub_type: m?.sub_type || item.sub_type,
        size_bytes: m?.size_bytes ?? item.size_bytes,
        status_label: m?.status_label || item.status_label,
      };
    } else {
      body = `${repairBanner}<div class="preview-unavailable">${icon("info")}<div><strong>${L("Önizleme kullanılamıyor", "Preview unavailable", lang)}</strong><p>${e(translateRecoveryText(res.reason, lang))}</p></div></div>`;
    }
    const kindBadge =
      res.kind === "image"
        ? L("Görsel", "Image", lang)
        : res.kind === "text"
          ? L("Metin", "Text", lang)
          : res.kind === "binary"
            ? L("PE / İkili", "PE / Binary", lang)
            : L("Bilgi", "Info", lang);
    const canRestore = state?.source === "live" && isRecoverableRow(item) && !pending;
    dialog.innerHTML = `<div class="preview-modal">
      <div class="preview-head">${heading}${pill(kindBadge, res.kind === "unavailable" ? "warning" : "ok")}</div>
      ${body}
      ${recoveryFileDetails(detailsItem, recoverySourceLabel(item.source, lang), res.kind === "binary" || res.kind === "unavailable", lang)}
      <div class="dialog-actions">
        ${canRestore ? `<button type="button" class="button primary" id="preview-restore">${icon("recover")}<span>${L("Dosyayı Kurtar", "Restore File", lang)}</span></button>` : ""}
        ${close}
      </div>
    </div>`;
    const closeButton = dialog.querySelector<HTMLButtonElement>("#close-result")!;
    closeButton.addEventListener("click", () => dialog.close());
    closeButton.focus({ preventScroll: true });
    if (res.kind === "text" && res.secrets_masked && typeof res.raw_text === "string") {
      let revealed = false;
      const preEl = dialog.querySelector<HTMLPreElement>("#preview-text-pre");
      const toggleBtn = dialog.querySelector<HTMLButtonElement>("#toggle-secret-mask");
      toggleBtn?.addEventListener("click", () => {
        revealed = !revealed;
        if (preEl) preEl.textContent = revealed ? res.raw_text! : res.text;
        toggleBtn.textContent = revealed
          ? L("Gizli Değerleri Maskele", "Mask Secrets", lang)
          : L("Gizli Değerleri Göster", "Reveal Secrets", lang);
      });
    }
    dialog.querySelector("#preview-restore")?.addEventListener("click", () => {
      dialog.close();
      restoreRecoveryItem(jobId, item.id);
    });
  } catch (err) {
    if (!dialog.open || dialog.firstElementChild !== loading) return;
    dialog.innerHTML = `<div class="preview-modal">
      <div class="preview-head">${heading}${pill(L("Hata", "Error", lang), "critical")}</div>
      <p class="error-text">${e(translateBackendError(String(err), lang))}</p>
      ${recoveryFileDetails(item, recoverySourceLabel(item.source, lang), true, lang)}
      <div class="dialog-actions">${close}</div>
    </div>`;
    const closeButton = dialog.querySelector<HTMLButtonElement>("#close-result")!;
    closeButton.addEventListener("click", () => dialog.close());
    closeButton.focus({ preventScroll: true });
  }
}

function restoreRecoveryItem(jobId: string, itemId: string) {
  void run(async () => {
    const res = await invoke<{ saved: boolean; path?: string; repaired?: boolean }>("restore_recovered_item", { jobId, itemId });
    if (res.saved) {
      toast(L(
        `Dosya kurtarıldı${res.repaired ? " (otomatik onarıldı)" : ""}: ${res.path ?? ""}`,
        `File restored${res.repaired ? " (auto-repaired)" : ""}: ${res.path ?? ""}`,
      ));
    }
  });
}

function confirm(
  title: string,
  body: string,
  action: () => Promise<void>,
  dryRun?: DryRunSpec,
) {
  dialog.innerHTML = `<div class="dialog-icon">${icon(dryRun?.mode === "read_only" ? "shield" : "alert")}</div><h2 id="confirm-title">${e(title)}</h2><p>${e(body)}</p>${renderDryRunBox(dryRun)}<div class="dialog-actions"><button class="button quiet" id="confirm-cancel">${L("Vazgeç", "Cancel")}</button><button class="button primary" id="confirm-run">${L("Onayla ve başlat", "Confirm &amp; run")} ${icon("arrow")}</button></div>`;
  showDialogModal();
  document
    .querySelector("#confirm-cancel")!
    .addEventListener("click", () => dialog.close());
  document.querySelector("#confirm-run")!.addEventListener("click", () => {
    dialog.close();
    void run(action);
  });
}

function toggleWriteGuard(unlock: boolean) {
  if (!state) return;
  const persistGuard = async (readOnlyGuard: boolean) => {
    await invoke("set_preferences", {
      minimiseToTray: state!.minimise_to_tray,
      theme: document.documentElement.dataset.theme,
      healthMode: state!.health_mode,
      language: getLang(),
      readOnlyGuard,
    });
    state!.read_only_guard = readOnlyGuard;
    toast(
      readOnlyGuard
        ? L(
            "Salt-okunur koruma kilidi yeniden etkinleştirildi.",
            "Read-Only Guard re-enabled.",
          )
        : L(
            "Yazma modu açıldı. İşleminiz bittiğinde kilidi kapatabilirsiniz.",
            "Write mode unlocked. Re-lock Read-Only Guard when finished.",
          ),
    );
  };
  if (!unlock) {
    void run(() => persistGuard(true));
    return;
  }
  confirm(
    L("Yazma modu kilidi açılsın mı?", "Unlock Write Mode?"),
    L(
      "SSD Sentinel varsayılan olarak diske yazan işlemleri (hız testi, yüzey onarımı, sistem ayarları ve NTFS katmanlama) Rust çekirdeğinde engeller. Kilidi açtığınızda bile her işlem ayrı etki önizlemesi ve onay isteyecektir.",
      "SSD Sentinel defaults to Read-Only Guard, blocking all mutating operations inside the Rust core. Even when unlocked, every mutating action still requires a dry-run preview and explicit confirmation.",
    ),
    () => persistGuard(false),
    {
      mode: "system",
      target: L("Tüm canlı diskler ve politika kontrolleri", "All live drives & tuning controls"),
      apis: "Core::read_only_guard + preferences.json",
      writeBudget: L(
        "Yalnız tercih bayrağı güncellenir; diske henüz veri yazılmaz",
        "Updates guard flag only; zero disk writes occur now",
      ),
      rollback: L(
        "Üst çubuktaki veya Ayarlar'daki anahtarla tek tıkla Salt-Okunur moda dönülebilir",
        "Re-lock Read-Only Guard in one click from the top bar or Settings",
      ),
    },
  );
}

async function run(fn: () => Promise<void>) {
  if (pending) return;
  pending = true;
  render();
  try {
    await fn();
    await poll();
  } catch (error) {
    toast(String(error), true);
  } finally {
    pending = false;
    render();
  }
}

function applyBenchPreset(preset: "quick" | "full") {
  const d = disk();
  const isNvme = /nvme/i.test(`${d?.type ?? ""} ${d?.interface ?? ""}`);
  benchPreset = preset;
  if (preset === "quick") {
    Object.assign(bench, {
      profile: "standard",
      size_mib: 256,
      repeats: 1,
      mode: "read",
      seconds: 5,
      interval: 0,
      data: "random",
      row: "all",
    });
  } else {
    Object.assign(bench, {
      profile: isNvme ? "nvme" : "standard",
      size_mib: 1024,
      repeats: 3,
      mode: "both",
      seconds: 10,
      interval: 0,
      data: "random",
      row: "all",
    });
  }
  render();
}

function start(kind: "benchmark" | "surface", row = "all", resume = false) {
  const d = disk();
  if (!d || !canStart(state, d)) return;
  if (kind === "surface" && resume) {
    scan.mode = "physical_scan";
  }
  const activeMode = resume ? "physical_scan" : scan.mode;
  const isReadOnlySurface =
    kind === "surface" && ["read_scan", "physical_scan"].includes(activeMode);
  if ((kind === "benchmark" || (kind === "surface" && !isReadOnlySurface)) && isWriteLocked(state)) {
    toast(writeDisabledReason(d), true);
    return;
  }
  const opts =
    kind === "benchmark"
      ? { ...bench, row }
      : resume
        ? { ...scan, mode: "physical_scan", resume: true }
        : { ...scan };
  const selectedLetter = letter;
  const cpInfo = resume && surfaceCheckpoint ? checkpointProgress(surfaceCheckpoint) : null;
  const warning =
    kind === "benchmark"
      ? L(
          `${d.model} · ${selectedLetter}: üzerinde ${bench.size_mib} MiB geçici dosya hazırlanacak. Salt okuma seçimi bile dosya hazırlığında yazma yapar. Süre tabanlı testte toplam yazma, dosya boyutundan çok daha fazla olabilir. Kullanıcı dosyaları değiştirilmez.`,
          `A temporary ${bench.size_mib} MiB benchmark file will be allocated on ${d.model} (${selectedLetter}:). Duration-based write runs may write more than the file size. Existing user files are untouched.`,
        )
      : resume
        ? L(
            `${d.model} · ${selectedLetter}: için kaydedilen tam yüzey taraması kaldığı yerden (%${cpInfo?.percent ?? 0}) devam ettirilecek. Diskin kalan bölgeleri ham LBA olarak salt okunur taranır; istediğiniz an durdurabilirsiniz.`,
            `Resumes the saved full surface scan on ${d.model} (${selectedLetter}:) from ${cpInfo?.percent ?? 0}%. Remaining LBAs are scanned read-only; stop anytime.`,
          )
        : scan.mode === "data_refresh"
          ? L(
              `${d.model} · ${selectedLetter}: bölümünde ${autoSurfaceMib(scan.mode, d)} MiB geçici alana yazılıp geri okunacak ve karşılaştırılacak. Bu işlem eski kullanıcı verilerini yenilemez ve fiziksel sektör onarımı yapmaz.`,
              `Writes and verifies ${autoSurfaceMib(scan.mode, d)} MiB temporary data on ${d.model} (${selectedLetter}:). Does not modify user files or perform physical sector repair.`,
            )
          : scan.mode === "targeted_repair"
            ? L(
                `${d.model} · ${selectedLetter}: için NTFS çevrimiçi chkdsk /scan ve sınırlı dosya örneklemesi yapılacak. Windows taraması dosya sistemi etkinliğine ve yük artışına yol açabilir. Güncel yedeğinizi doğrulayın.`,
                `Runs online NTFS chkdsk /scan and sampled file verification on ${d.model} (${selectedLetter}:). Ensure backups are up to date.`,
              )
            : scan.mode === "physical_scan"
              ? L(
                  `${d.model} · ${selectedLetter}: sürücüsünün tamamı ham LBA olarak baştan sona okunacak; yavaş veya bozuk parçalar 4K sektör sektör incelenip dosyalarla eşlenecek. ${fullScanEstimate(d)}`,
                  `Reads ${d.model} (${selectedLetter}:) sequentially from start to end via raw LBA; maps slow or unreadable chunks to 4K sectors and files. ${fullScanEstimate(d)}`,
                )
              : scan.mode === "magnetic_refresh"
                ? d.type.includes("HDD")
                  ? L(
                      `${d.model} · ${selectedLetter}: HDD'sinde son tam taramanın bulduğu bozuk ve zayıf sektörlerdeki kullanıcı dosyaları önce güvenli boş alana taşınacak (yerine yazma yapılmaz), ardından sektörler yerinde tazelenip yeniden ölçülecek ve düzelmeyen ölü alanlar kapatılacak. Güncel yedeğinizi doğrulayın.`,
                      `Moves user files off weak/bad sectors identified in the latest full scan on ${d.model} (${selectedLetter}:), safely refreshes magnetic tracks, verifies latency, and isolates severe defects. Verify backups first.`,
                    )
                  : L(
                      `${d.model} · ${selectedLetter}: SSD'sinde son tam taramanın bulduğu yavaş okunan eski veri bölgelerindeki dosyalar FSCTL_MOVE_FILE ile taze NAND hücrelerine taşınacak; okuma hızı önce/sonra doğrulanacak.`,
                      `Relocates files in slow-reading stale regions on ${d.model} (${selectedLetter}:) to fresh NAND cells via FSCTL_MOVE_FILE and verifies read latency before vs after.`,
                    )
                : scan.mode === "bad_zone_isolate"
                  ? L(
                      `${d.model} · ${selectedLetter}: NTFS bölümünde chkdsk /scan sonrası tam taramanın bulduğu hasarlı bölgelerdeki dosyalar güvenli dış izlere taşınacak ve ölü alanlar .ssd-sentinel-quarantine kasasına kalıcı olarak kilitlenecek.`,
                      `Moves files off damaged regions detected by the full scan on ${d.model} (${selectedLetter}:) and permanently locks bad clusters under .ssd-sentinel-quarantine.`,
                    )
                  : L(
                      `${d.model} · ${selectedLetter}: içindeki erişilebilir dosyalardan en fazla ${autoSurfaceMib(scan.mode, d)} MiB örnek okunacak. Tam fiziksel sektör taraması değildir. Önbellek ölçümü etkileyebilir.`,
                      `Reads up to ${autoSurfaceMib(scan.mode, d)} MiB of accessible files on ${d.model} (${selectedLetter}:). Not a full raw sector scan.`,
                    );
  const confirmationToken =
    kind === "benchmark"
      ? `benchmark:${d.id}:${selectedLetter}`
      : `surface:${d.id}:${selectedLetter}:${activeMode}`;
  const dryRun: DryRunSpec =
    kind === "benchmark"
      ? {
          mode: "mutating",
          target: `${d.model} (${selectedLetter}:)`,
          apis: "Win32 IOCP Direct-I/O (FILE_FLAG_NO_BUFFERING | OVERLAPPED)",
          writeBudget: `${bench.size_mib} MiB · ${bench.mode} · ${bench.repeats}×${bench.seconds}s`,
          rollback: L(
            "Geçici dosya iş bitiminde veya Durdur basıldığında otomatik silinir",
            "Temporary payload deleted automatically on completion or stop",
          ),
          confirmationToken,
        }
      : {
          mode: isReadOnlySurface ? "read_only" : "mutating",
          target:
            activeMode === "physical_scan"
              ? `\\\\.\\PhysicalDrive${d.os_disk_number ?? "?"} (${selectedLetter}:)`
              : `${d.model} (${selectedLetter}:)`,
          apis:
            activeMode === "physical_scan"
              ? "CreateFileW(GENERIC_READ | FILE_FLAG_NO_BUFFERING) + 4K Probe + Checkpoint"
              : activeMode === "read_scan"
                ? L("ReadFile (salt-okunur dosya örnekleme)", "ReadFile (read-only file sampling)")
                : activeMode === "magnetic_refresh"
                  ? "FSCTL_GET_RETRIEVAL_POINTERS + FSCTL_MOVE_FILE + Raw Sector Verify"
                  : activeMode === "bad_zone_isolate"
                    ? "chkdsk.exe /scan + FSCTL_MOVE_FILE + .ssd-sentinel-quarantine"
                    : activeMode === "targeted_repair"
                      ? "chkdsk.exe /scan + ReadFile"
                      : "WriteFile / ReadFile + SHA-256",
          writeBudget: isReadOnlySurface
            ? L("0 B · diske yazma yapılmaz", "0 B · strictly read-only")
            : L(
                `En fazla ${autoSurfaceMib(activeMode, d)} MiB (termal/SMART koruma etkin)`,
                `Up to ${autoSurfaceMib(activeMode, d)} MiB (thermal & SMART guard active)`,
              ),
          rollback: isReadOnlySurface
            ? L(
                "Gerekmez (salt-okunur); tarama noktası SQLite'da saklanır",
                "Not needed (read-only); resume checkpoint stored in SQLite",
              )
            : activeMode === "bad_zone_isolate"
              ? L(
                  "Karantina dosyaları Bakım/Optimizasyon bölümünden kaldırılabilir",
                  "Quarantine markers can be released from the Optimize view",
                )
              : L(
                  "Kullanıcı dosyaları yazmadan önce boş alana taşınır",
                  "User files are evacuated via FSCTL_MOVE_FILE before sector refresh",
                ),
          confirmationToken,
        };
  confirm(
    kind === "benchmark"
      ? L("Hız testini başlat?", "Start benchmark?")
      : resume
        ? L("Taramaya kaldığın yerden devam et?", "Resume surface scan?")
        : L("Disk doğrulamasını başlat?", "Start surface verification?"),
    warning,
    async () => {
      viewedJob = null;
      await invoke("start_job", {
        request: {
          kind,
          disk_id: d.id,
          letter: selectedLetter,
          confirmation: confirmationToken,
          options: opts,
        },
      });
      toast(
        resume
          ? L("Yüzey taraması kaldığı yerden devam ediyor.", "Surface scan resumed.")
          : L("İş başlatıldı. İlerlemeyi alttaki durum çubuğundan izleyebilirsiniz.", "Job started. Monitor progress in the bottom bar."),
      );
    },
    dryRun,
  );
}

function startDefrag(mode: "analyze" | "defrag" | "consolidate") {
  const d = disk();
  if (!d || !canStart(state, d)) return;
  if (mode !== "analyze" && !canMaintain(state, d)) return;
  const selectedLetter = letter;
  const label =
    mode === "analyze"
      ? L("Parçalanma analizi (/A)", "Fragmentation analysis (/A)")
      : mode === "consolidate"
        ? L("Boş alan birleştirme (/X)", "Free space consolidation (/X)")
        : L("Akıllı HDD birleştirme (/O)", "Smart HDD optimization (/O)");
  const confirmationToken = `defrag:${d.id}:${selectedLetter}:${mode}`;
  confirm(
    L(`${label} başlatılsın mı?`, `Start ${label}?`),
    L(
      `${d.model} · ${selectedLetter}: HDD bölümü üzerinde Windows defrag.exe (${label}) çalıştırılacak. Yalnız mekanik HDD'lerde desteklenir.`,
      `Runs Windows defrag.exe (${label}) on HDD volume ${d.model} (${selectedLetter}:). Mechanical HDDs only.`,
    ),
    async () => {
      viewedJob = null;
      await invoke("start_job", {
        request: {
          kind: "defrag",
          disk_id: d.id,
          letter: selectedLetter,
          confirmation: confirmationToken,
          options: { mode },
        },
      });
      toast(L("HDD birleştirme/analiz işi başlatıldı.", "HDD optimization job started."));
    },
    {
      mode: mode === "analyze" ? "read_only" : "mutating",
      target: `${d.model} (${selectedLetter}:)`,
      apis: `defrag.exe ${selectedLetter}: ${mode === "analyze" ? "/A" : mode === "consolidate" ? "/X" : "/O"}`,
      writeBudget:
        mode === "analyze"
          ? L("0 B · yalnızca okuma ve analiz", "0 B · read-only fragmentation analysis")
          : L("Windows defrag.exe blok taşıma (SSD'de kilitli)", "Windows defrag.exe cluster move (blocked on SSDs)"),
      rollback: L("İptal edilebilir; NTFS dosya bütünlüğü korunur", "Cancellable; NTFS consistency preserved"),
      confirmationToken,
    },
  );
}

async function analyzeStorageTiering() {
  const d = disk();
  if (!d || tierAnalyzing || tierTransferring || pending) return;
  const selectedLetter = letter || d.volumes[0]?.letter || "";
  if (state?.source === "live" && !selectedLetter) {
    toast(
      L("Analiz için seçili diskte NTFS bölüm eşlemesi gerekli.", "An NTFS volume mapping is required for tiering analysis."),
      true,
    );
    return;
  }
  const diskId = d.id;
  tierAnalyzing = true;
  render();
  try {
    const res = await invoke<TierAnalysis>("analyze_storage_tiering", {
      diskId,
      letter: selectedLetter,
    });
    if (selected === diskId) {
      tierAnalysis = res;
      if (Array.isArray(res.active_moves) && res.active_moves.length) {
        const merged = new Map<string, TierMoveRecord>();
        for (const m of [...res.active_moves, ...tierMoves]) {
          merged.set(m.id, m);
        }
        tierMoves = Array.from(merged.values());
      }
    }
    const translated = translateTierAnalysis(res, fmtBytes, getLang());
    toast(
      translated.summary ||
        L("Depolama katmanlama analizi tamamlandı.", "Storage tiering analysis completed."),
    );
  } catch (error) {
    toast(String(error), true);
  } finally {
    tierAnalyzing = false;
    render();
  }
}

async function analyzeDevWorkspace() {
  const d = disk();
  if (!d || devScanning || devCleaning || tierTransferring || pending) return;
  const selectedLetter = letter || d.volumes[0]?.letter || "";
  if (state?.source === "live" && !selectedLetter) {
    toast(
      L(
        "Geliştirici taraması için seçili diskte NTFS bölüm eşlemesi gerekli.",
        "An NTFS volume mapping is required for developer workspace analysis.",
      ),
      true,
    );
    return;
  }
  const diskId = d.id;
  devScanning = true;
  render();
  try {
    const res = await invoke<DevWorkspaceAnalysis>("analyze_dev_workspace", {
      diskId,
      letter: selectedLetter,
      customRoot: devCustomRoot || null,
    });
    if (selected === diskId) {
      devAnalysis = res;
    }
    const lang = getLang();
    toast(
      (lang === "en" ? res.summary_en : res.summary_tr) ||
        L("Geliştirici alan analizi tamamlandı.", "Developer workspace scan completed."),
    );
  } catch (error) {
    toast(String(error), true);
  } finally {
    devScanning = false;
    render();
  }
}

async function pickDevFolder() {
  if (devScanning || devCleaning || pending) return;
  try {
    const picked = await invoke<string | null>("pick_dev_folder");
    if (picked) {
      devCustomRoot = picked;
      render();
      await analyzeDevWorkspace();
    }
  } catch (error) {
    toast(String(error), true);
  }
}

function cleanDevArtifact(
  artifactPath: string,
  confirmationToken: string,
  label: string,
  sizeBytes: number,
) {
  const d = disk();
  if (!d || !canWrite(state) || !canStart(state, d) || devCleaning || tierTransferring) {
    return;
  }
  const diskId = d.id;
  confirm(
    L(`"${label}" güvenle temizlensin mi?`, `Safely clean "${label}"?`),
    L(
      `${artifactPath} (${fmtBytes(sizeBytes)}) yalnızca yeniden üretilebilir derleme / önbellek dosyalarını içerir. Kaynak kod, .git ve .env dosyalarına dokunulmaz.`,
      `${artifactPath} (${fmtBytes(sizeBytes)}) contains only rebuildable artifacts/caches. Source code, .git, and .env files remain untouched.`,
    ),
    async () => {
      devCleaning = true;
      render();
      try {
        const res = await invoke<{
          freed_bytes?: number;
          message_tr?: string;
          message?: string;
        }>("clean_dev_artifact", {
          diskId,
          artifactPath,
          confirmation: confirmationToken,
        });
        if (devAnalysis && devAnalysis.disk_id === diskId) {
          const normTarget = artifactPath.toLowerCase();
          const projects = devAnalysis.projects.map((p) => {
            const artifacts = p.artifacts.filter(
              (a) => a.path.toLowerCase() !== normTarget,
            );
            return {
              ...p,
              artifacts,
              artifact_bytes: artifacts.reduce((s, a) => s + a.size_bytes, 0),
            };
          });
          const global_caches = devAnalysis.global_caches.filter(
            (c) => c.path.toLowerCase() !== normTarget,
          );
          const total_artifact_bytes = projects.reduce(
            (s, p) => s + p.artifact_bytes,
            0,
          );
          const stale_artifact_bytes = projects
            .filter((p) => p.stale)
            .reduce((s, p) => s + p.artifact_bytes, 0);
          const total_cache_bytes = global_caches
            .filter((c) => !c.is_junction)
            .reduce((s, c) => s + c.size_bytes, 0);
          const reclaimable_cache = global_caches
            .filter((c) => c.can_clean)
            .reduce((s, c) => s + c.size_bytes, 0);
          devAnalysis = {
            ...devAnalysis,
            projects,
            global_caches,
            total_artifact_bytes,
            stale_artifact_bytes,
            total_cache_bytes,
            total_reclaimable_bytes: stale_artifact_bytes + reclaimable_cache,
          };
        }
        const msg =
          getLang() === "en"
            ? res?.message ?? `${label} cleaned.`
            : res?.message_tr ?? res?.message ?? `${label} temizlendi.`;
        toast(msg);
      } finally {
        devCleaning = false;
      }
    },
    {
      mode: "mutating",
      target: artifactPath,
      apis: "Dev Allowlist Guard + Recursive Unlink (No Junction Traversal)",
      writeBudget: `${fmtBytes(sizeBytes)} · ${L("Kaynak kod ve .env korunur", "Source code & .env protected")}`,
      rollback: L(
        "Silinen derleme önbelleği npm / cargo / pip / uv ile yeniden üretilebilir",
        "Deleted cache/artifacts can be regenerated by npm / cargo / pip / uv",
      ),
      confirmationToken,
    },
  );
}

function offloadDevCache(cacheId: string) {
  const d = disk();
  if (!d || !devAnalysis || devAnalysis.disk_id !== d.id || tierTransferring || devCleaning) {
    return;
  }
  const target = devAnalysis.offload_target;
  const cache = devAnalysis.global_caches.find((c) => c.id === cacheId);
  if (!cache || !target || !canMaintain(state, d) || !canStart(state, d)) return;
  const diskId = d.id;
  const targetLetter = target.letter;
  const direction = target.direction || "to_archive";
  const label = getLang() === "en" ? cache.name_en : cache.name;
  const confirmationToken = `tier_relocate:${diskId}:${targetLetter}`;
  confirm(
    L(
      `"${label}" ${targetLetter}: sürücüsüne Junction ile taşınsın mı?`,
      `Offload "${label}" to ${targetLetter}: via NTFS Junction?`,
    ),
    L(
      `${cache.path} (${fmtBytes(cache.size_bytes)}) → ${targetLetter}: sürücüsüne SHA-256 doğrulaması ile kopyalanacak ve orijinal yolda şeffaf NTFS Junction bırakılacak. Ollama / Cargo / Hugging Face yolları bozulmaz ve tek tıkla geri alınabilir.`,
      `${cache.path} (${fmtBytes(cache.size_bytes)}) will be SHA-256 verified and moved to ${targetLetter}: with a transparent NTFS Junction at the original path. Ollama / Cargo / Hugging Face continue working seamlessly.`,
    ),
    async () => {
      tierTransferring = true;
      render();
      try {
        const rec = await invoke<TierMoveRecord>("relocate_tier_item", {
          diskId,
          sourcePath: cache.path,
          targetLetter,
          direction,
          confirmation: confirmationToken,
        });
        tierMoves = [rec, ...tierMoves.filter((m) => m.id !== rec.id)];
        if (devAnalysis && devAnalysis.disk_id === diskId) {
          const global_caches = devAnalysis.global_caches.map((c) =>
            c.id === cache.id
              ? { ...c, is_junction: true, can_offload: false, can_clean: false }
              : c,
          );
          devAnalysis = {
            ...devAnalysis,
            global_caches,
            total_cache_bytes: global_caches
              .filter((c) => !c.is_junction)
              .reduce((s, c) => s + c.size_bytes, 0),
          };
        }
        detailKey = "";
        toast(
          L(
            `"${label}" ${targetLetter}: sürücüsüne taşındı (NTFS Junction aktif).`,
            `"${label}" offloaded to ${targetLetter}: (NTFS Junction active).`,
          ),
        );
      } finally {
        tierTransferring = false;
      }
    },
    {
      mode: "mutating",
      target: `${cache.path} → ${targetLetter}:\\SSD-Sentinel-Arsiv`,
      apis: "SHA-256 Chunked Copy + Rename + FSCTL_SET_REPARSE_POINT (NTFS Junction)",
      writeBudget: `${fmtBytes(cache.size_bytes)} · ≥10 GiB ${L("hedef boş alan rezervi", "target free reserve")}`,
      rollback: L(
        "Aktif Taşınmış Öğeler listesinden tek tıkla SHA-256 ile geri alınır",
        "One-click SHA-256 verified rollback from Active Relocated Items",
      ),
      confirmationToken,
    },
  );
}

function startSmartTier(mode: "ssd_extent_optimize" | "hdd_outer_optimize") {
  const d = disk();
  if (!d || !canMaintain(state, d) || !canStart(state, d) || tierTransferring) return;
  const selectedLetter = letter || d.volumes[0]?.letter || "";
  if (!selectedLetter) return;
  const isSsdOpt = mode === "ssd_extent_optimize";
  const confirmationToken = `smart_tier:${d.id}:${selectedLetter}:${mode}`;
  confirm(
    isSsdOpt
      ? L("SSD Akıllı Parça Temizliği + ReTrim başlatılsın mı?", "Start SSD Smart Extent Consolidation + ReTrim?")
      : L("HDD Dış-İz Hızlı Yerleşim başlatılsın mı?", "Start HDD Outer-Track Placement?"),
    isSsdOpt
      ? L(
          `${d.model} · ${selectedLetter}: SSD bölümünde klasik defrag yapılmaz; yalnızca aşırı parçalanmış (>50 parça) kullanıcı dosyaları en fazla 2 GiB yazma bütçesiyle toparlanır ve ardından Windows ReTrim (/L) uygulanır.`,
          `Avoids traditional defrag on ${d.model} (${selectedLetter}:); consolidates only heavily fragmented (>50 extents) files within a 2 GiB write cap, then runs ReTrim (/L).`,
        )
      : L(
          `${d.model} · ${selectedLetter}: HDD bölümünde önce SMART sektör güvenliği doğrulanır; ardından sık kullanılan parçalanmış dosyalar en hızlı dış ZBR izlerine (en fazla 4 GiB bütçe) yerleştirilir.`,
          `Checks SMART safety first on ${d.model} (${selectedLetter}:), then places hot fragmented files onto faster outer ZBR tracks within a 4 GiB cap.`,
        ),
    async () => {
      viewedJob = null;
      await invoke("start_job", {
        request: {
          kind: "smart_tier",
          disk_id: d.id,
          letter: selectedLetter,
          confirmation: confirmationToken,
          options: { mode },
        },
      });
      toast(
        isSsdOpt
          ? L("SSD Akıllı Parça Temizliği + ReTrim başlatıldı.", "SSD Extent Consolidation + ReTrim started.")
          : L("HDD Dış-İz Hızlı Yerleşim başlatıldı.", "HDD Outer-Track Placement started."),
      );
    },
    {
      mode: "mutating",
      target: `${d.model} (${selectedLetter}:)`,
      apis: isSsdOpt
        ? "FSCTL_GET_RETRIEVAL_POINTERS + FSCTL_MOVE_FILE + defrag.exe /L"
        : "SMART Guard + FSCTL_GET_VOLUME_BITMAP + FSCTL_MOVE_FILE",
      writeBudget: isSsdOpt
        ? L("Maks. 2 GiB (>50 parça dosyalar); klasik defrag yok", "Max 2 GiB (>50 extent files); no full defrag")
        : L("Maks. 4 GiB (sıcak parçalı dosyalar)", "Max 4 GiB (hot fragmented files)"),
      rollback: L(
        "İptal edilebilir; yalnızca NTFS küme yerleşimi iyileştirilir",
        "Cancellable anytime; only optimizes NTFS extent layout",
      ),
      confirmationToken,
    },
  );
}

function relocateTierCandidate(candidateId: string) {
  const d = disk();
  if (!d || !tierAnalysis || tierAnalysis.disk_id !== d.id || tierTransferring) return;
  const companion = tierAnalysis.companion;
  const cand = tierAnalysis.candidates.find((c) => c.id === candidateId);
  if (!cand || !companion || !canMaintain(state, d) || !canStart(state, d)) {
    return;
  }
  const diskId = d.id;
  const targetLetter = companion.letter;
  const direction =
    cand.recommended_direction || (d.type.includes("HDD") ? "to_ssd" : "to_hdd");
  const isPromote = direction === "to_ssd";
  const confirmationToken = `tier_relocate:${diskId}:${targetLetter}`;
  confirm(
    isPromote
      ? L(`"${cand.name}" SSD'ye (${targetLetter}:) terfi ettirilsin mi?`, `Promote "${cand.name}" to SSD (${targetLetter}:)?`)
      : L(`"${cand.name}" HDD'ye (${targetLetter}:) taşınsın mı?`, `Offload "${cand.name}" to HDD (${targetLetter}:)?`),
    L(
      `${cand.path} (${fmtBytes(cand.size_bytes)}) → ${targetLetter}: sürücüsüne SHA-256 doğrulaması ile kopyalanacak.${cand.is_dir ? " Orijinal konumda şeffaf NTFS Directory Junction oluşturulacağı için kısayol, oyun ve program yolları bozulmaz." : " Doğrulama tamamlanmadan kaynak dosya silinmez."} İstediğiniz zaman tek tıkla geri alabilirsiniz.`,
      `${cand.path} (${fmtBytes(cand.size_bytes)}) will be SHA-256 verified and moved to ${targetLetter}:.${cand.is_dir ? " An NTFS Directory Junction keeps original paths and shortcuts working." : " Source is removed only after SHA-256 verification."} You can revert anytime in one click.`,
    ),
    async () => {
      tierTransferring = true;
      render();
      try {
        const rec = await invoke<TierMoveRecord>("relocate_tier_item", {
          diskId,
          sourcePath: cand.path,
          targetLetter,
          direction,
          confirmation: confirmationToken,
        });
        tierMoves = [rec, ...tierMoves.filter((m) => m.id !== rec.id)];
        if (tierAnalysis && tierAnalysis.disk_id === diskId) {
          tierAnalysis = {
            ...tierAnalysis,
            candidates: tierAnalysis.candidates.filter((c) => c.id !== cand.id),
            total_reclaimable_bytes: Math.max(
              0,
              (tierAnalysis.total_reclaimable_bytes ?? 0) - cand.size_bytes,
            ),
            active_moves: [
              rec,
              ...(tierAnalysis.active_moves ?? []).filter((m) => m.id !== rec.id),
            ],
          };
        }
        detailKey = "";
        const msg = rec.junction_created
          ? L(
              `"${cand.name}" ${targetLetter}: sürücüsüne taşındı (NTFS Junction aktif · kısayollar korundu).`,
              `"${cand.name}" moved to ${targetLetter}: (NTFS Junction active · paths preserved).`,
            )
          : L(
              `"${cand.name}" SHA-256 doğrulamasıyla ${targetLetter}: sürücüsüne taşındı.`,
              `"${cand.name}" moved to ${targetLetter}: with SHA-256 verification.`,
            );
        toast(rec.cleanup_warning ? `${msg} (${rec.cleanup_warning})` : msg);
      } finally {
        tierTransferring = false;
      }
    },
    {
      mode: "mutating",
      target: `${cand.path} → ${targetLetter}:\\SSD-Sentinel-Arsiv`,
      apis: cand.is_dir
        ? "SHA-256 Chunked Copy + Rename + FSCTL_SET_REPARSE_POINT (NTFS Junction)"
        : "SHA-256 Chunked Copy + Verified Atomic Swap",
      writeBudget: `${fmtBytes(cand.size_bytes)} · ≥10 GiB ${L("hedef boş alan rezervi", "target free reserve")}`,
      rollback: L(
        "Aktif Taşınmış Öğeler listesinden tek tıkla SHA-256 ile geri alınır",
        "One-click SHA-256 verified rollback from Active Relocated Items",
      ),
      confirmationToken,
    },
  );
}

function rollbackTierMove(moveId: string) {
  const rec = mergedTierMoves(tierAnalysis).find((m) => m.id === moveId);
  if (!rec || !canOptimizeSystem(state) || tierTransferring) return;
  const isFromSsd = rec.direction === "to_ssd";
  const confirmationToken = `tier_rollback:${rec.id}`;
  confirm(
    isFromSsd
      ? L("Öğe HDD'ye geri alınsın mı?", "Restore item back to HDD?")
      : L("Öğe SSD'ye geri alınsın mı?", "Restore item back to SSD?"),
    L(
      `${rec.target_path} (${fmtBytes(rec.size_bytes)}) SHA-256 doğrulaması ile orijinal konumuna (${rec.source_path}) geri taşınacak${rec.junction_created ? " ve geçici NTFS Junction güvenli biçimde kaldırılacak" : ""}.`,
      `${rec.target_path} (${fmtBytes(rec.size_bytes)}) will be SHA-256 verified and restored to ${rec.source_path}${rec.junction_created ? " with the NTFS Junction removed cleanly" : ""}.`,
    ),
    async () => {
      tierTransferring = true;
      render();
      try {
        const res = await invoke<{
          message_tr?: string;
          message?: string;
          cleanup_warning?: string | null;
        }>("rollback_tier_move", {
          moveId: rec.id,
          confirmation: confirmationToken,
        });
        tierMoves = tierMoves.filter((m) => m.id !== rec.id);
        if (state?.tier_moves) {
          state.tier_moves = state.tier_moves.filter((m) => m.id !== rec.id);
        }
        if (tierAnalysis) {
          tierAnalysis = {
            ...tierAnalysis,
            active_moves: (tierAnalysis.active_moves ?? []).filter(
              (m) => m.id !== rec.id,
            ),
          };
        }
        detailKey = "";
        const baseMsg = L(
          res?.message_tr ?? "Taşınan öğe orijinal konumuna geri alındı.",
          res?.message ?? "Relocated item restored to its original path.",
        );
        toast(res?.cleanup_warning ? `${baseMsg} (${res.cleanup_warning})` : baseMsg);
      } finally {
        tierTransferring = false;
      }
    },
    {
      mode: "mutating",
      target: `${rec.target_path} → ${rec.source_path}`,
      apis: rec.junction_created
        ? "SHA-256 Chunked Restore + Junction Unlink + Directory Swap"
        : "SHA-256 Chunked Restore",
      writeBudget: `${fmtBytes(rec.size_bytes)}`,
      rollback: L(
        "Hedef kopya ancak kaynak bütünlüğü SHA-256 ile doğrulandıktan sonra temizlenir",
        "Archived target is removed only after SHA-256 verification succeeds",
      ),
      confirmationToken,
    },
  );
}

function startAutopilot() {
  const d = disk();
  if (!d || !canMaintain(state, d) || !canStart(state, d)) return;
  const selectedLetter = letter;
  const isHdd = d.type === "HDD";
  const confirmationToken = `autopilot:${d.id}:${selectedLetter}`;
  confirm(
    isHdd
      ? L("HDD Politika Profili Uygulansın mı?", "Apply HDD Policy Profile?")
      : L("SSD Dayanım & Performans Profili Uygulansın mı?", "Apply SSD Endurance & Policy Profile?"),
    isHdd
      ? L(
          `${d.model} · ${selectedLetter}: üzerinde donanım yazma önbelleği + APM 254 + NTFS chkdsk /scan + akıllı defrag /O sırasıyla uygulanacak. Sistem ayarları SQLite geri alma listesine kaydedilir.`,
          `Applies hardware write caching + APM 254 + NTFS chkdsk /scan + smart defrag /O in order on ${d.model} (${selectedLetter}:). Settings are archived in SQLite for rollback.`,
        )
      : L(
          `${d.model} · ${selectedLetter}: üzerinde Windows TRIM + düşük gecikmeli PCIe ASPM + donanım önbelleği + ReTrim (/L) uygulanacak. Tüm değişiklikler geri alınabilir.`,
          `Applies Windows TRIM + low-latency PCIe ASPM + write cache + ReTrim (/L) on ${d.model} (${selectedLetter}:). All setting changes can be rolled back.`,
        ),
    async () => {
      viewedJob = null;
      await invoke("start_job", {
        request: {
          kind: "autopilot",
          disk_id: d.id,
          letter: selectedLetter,
          confirmation: confirmationToken,
          options: { profile: "auto" },
        },
      });
      toast(L("Depolama politikası profili başlatıldı.", "Storage policy profile started."));
    },
    {
      mode: "mutating",
      target: `${d.model} (${selectedLetter}:)`,
      apis: isHdd
        ? "IOCTL_DISK_SET_CACHE_INFORMATION + smartctl APM + chkdsk /scan + defrag /O"
        : "fsutil DisableDeleteNotify + powercfg ASPM + IOCTL Cache + defrag /L",
      rollback: L(
        "Önceki ayarlar SQLite optimizations tablosundan geri alınabilir",
        "Previous settings archived in SQLite optimizations table for rollback",
      ),
      confirmationToken,
      steps: isHdd
        ? [
            L("1. Donanım yazma önbelleğini etkinleştir", "1. Enable hardware write cache"),
            L("2. smartctl üzerinden APM 254 kafa park korumasını ayarla", "2. Set ATA APM 254 via smartctl"),
            L("3. chkdsk /scan ile çevrimiçi NTFS bütünlük kontrolü", "3. Online NTFS chkdsk /scan check"),
            L("4. SMART sağlıklıysa defrag /O uygula", "4. Run defrag /O if SMART is healthy"),
          ]
        : [
            L("1. Windows NTFS TRIM (DisableDeleteNotify=0) doğrula", "1. Enable Windows NTFS TRIM"),
            L("2. PCIe ASPM düşük gecikme profilini ayarla", "2. Configure low-latency PCIe ASPM"),
            L("3. Donanım yazma önbelleğini etkinleştir", "3. Enable controller write cache"),
            L("4. defrag /L ile SSD ReTrim uygula", "4. Run SSD ReTrim via defrag /L"),
          ],
    },
  );
}

function startRecovery() {
  const d = disk();
  if (!d || !canStart(state, d)) return;
  const selectedLetter = letter;
  const confirmationToken = `recovery:${d.id}:${selectedLetter}:${recConfig.mode}`;
  confirm(
    L("Kurtarma taraması başlatılsın mı?", "Start recovery scan?"),
    L(
      `${d.model} · ${selectedLetter}: üzerinde ${
        recConfig.mode === "deep"
          ? "derin (tüm boş alan)"
          : recConfig.mode === "dev"
            ? "geliştirici (.env, kod ve veritabanı odaklı)"
            : "hızlı"
      } silinmiş dosya ve program taraması çalıştırılacak. Diske HİÇ yazma yapılmaz (salt okunur). Kurtarılan dosyaları her zaman farklı bir sürücüye kaydetmeniz gerekir.`,
      `Runs a strictly read-only ${
        recConfig.mode === "deep"
          ? "deep signature carve"
          : recConfig.mode === "dev"
            ? "developer (.env, source code & DB) recovery"
            : "quick recovery"
      } scan on ${d.model} (${selectedLetter}:). Save any recovered output to a different physical drive.`,
    ),
    async () => {
      viewedJob = null;
      await invoke("start_job", {
        request: {
          kind: "recovery",
          disk_id: d.id,
          letter: selectedLetter,
          confirmation: confirmationToken,
          options: { ...recConfig },
        },
      });
      toast(L("Veri ve uygulama kurtarma taraması başlatıldı.", "File and app recovery scan started."));
    },
    {
      mode: "read_only",
      target: `${d.model} (${selectedLetter}:)`,
      apis:
        recConfig.mode === "deep"
          ? `CreateFileW(\\\\.\\${selectedLetter}:, GENERIC_READ) + $MFT/$UsnJrnl/$I30 + VSS + Carving`
          : "Recycle Bin + VSS Shadow Copies + $MFT + App Traces (GENERIC_READ)",
      writeBudget: L(
        "0 B kaynak sürücü yazması (salt okunur)",
        "0 B written to source volume (strictly read-only)",
      ),
      rollback: L(
        "Gerekmez; kurtarılan dosyalar kullanıcı seçimiyle başka bir sürücüye kaydedilir",
        "Not needed; recovered files save only to user-picked external location",
      ),
      confirmationToken,
    },
  );
}

function runOptimize(action: string, target: string, value: string) {
  if (action === "query_op_bounds") {
    void run(async () => {
      const res = await invoke<{
        size_min: number;
        size_max: number;
        current_size: number;
        free_bytes: number;
        message?: string;
      }>("optimize_action", {
        request: {
          action,
          target,
          value,
          confirmation: `optimize:${action}:${target}`,
        },
      });
      const [disk_id, l] = target.split(":");
      opBounds = {
        disk_id,
        letter: l ?? "",
        size_min: res.size_min,
        size_max: res.size_max,
        current_size: res.current_size,
        free_bytes: res.free_bytes,
      };
      toast(res.message ?? L("Bölüm küçültme sınırları okundu.", "Volume shrink bounds retrieved."));
    });
    return;
  }
  const [title, body] = describeOptimization(action, target, value);
  const confirmationToken = `optimize:${action}:${target}`;
  confirm(
    title,
    body,
    async () => {
      const res = await invoke<{ message?: string }>("optimize_action", {
        request: {
          action,
          target,
          value,
          confirmation: confirmationToken,
        },
      });
      opBounds = null;
      toast(res.message ?? L("Optimizasyon uygulandı.", "Optimization applied."));
    },
    {
      mode: "mutating",
      target,
      apis: optimizeApiFor(action),
      rollback: L(
        "Önceki durum SQLite optimizations tablosunda saklanır",
        "Prior value archived in SQLite optimizations table",
      ),
      confirmationToken,
    },
  );
}

root.addEventListener("keydown", (event) => {
  const tab = (event.target as HTMLElement).dataset.recTab;
  if (tab && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) {
    event.preventDefault();
    setRecoveryTab(event.key === "Home" || (event.key !== "End" && tab === "apps") ? "files" : "apps");
    return;
  }
});

root.addEventListener("click", (event) => {
  const target = (event.target as HTMLElement).closest<HTMLElement>("button");
  if (!target || target.hasAttribute("disabled")) return;
  if (target.dataset.lang === "tr" || target.dataset.lang === "en") {
    applyLanguage(target.dataset.lang);
    return;
  }
  if (target.dataset.page || target.dataset.goto) {
    page = (target.dataset.page ?? target.dataset.goto) as Page;
    if (page==="tools" && state?.platform==="windows" && state.source==="live") void autoPrepAction(null);
    render();
    document.querySelector("#main")!.scrollTop = 0;
    return;
  }
  if (target.dataset.disk) {
    selected = target.dataset.disk;
    field = "";
    viewedJob = null;
    opBounds = null;
    detailKey = "";
    history = [];
    events = [];
    benchmarkHistory = [];
    surfaceHistory = [];
    defragHistory = [];
    smartTierHistory = [];
    autopilotHistory = [];
    recoveryHistory = [];
    healthForecast = null;
    surfaceCheckpoint = null;
    tierAnalysis = null;
    devAnalysis = null;
    devCustomRoot = "";
    devFilter = "all";
    selectedRecoveryIds.clear();
    recoveryFilters = { ...defaultRecoveryFileFilters };
    recoveryPages.files = recoveryPages.apps = 1;
    appSearch = "";
    appFilter = "all";
    recoveryTabManual = false;
    lastRecoveryJobId = "";
    letter = disk()?.volumes[0]?.letter ?? "";
    render();
    void loadDetails(true);
    return;
  }
  if (target.dataset.field) {
    field = target.dataset.field;
    render();
    return;
  }
  if (target.dataset.block) {
    blockIndex = Number(target.dataset.block);
    render();
    return;
  }
  if (target.dataset.unit) {
    unit = target.dataset.unit as typeof unit;
    render();
    return;
  }
  if (target.dataset.benchPreset) {
    applyBenchPreset(target.dataset.benchPreset as "quick" | "full");
    return;
  }
  if (target.dataset.recTab) {
    setRecoveryTab(target.dataset.recTab as RecoveryTab);
    return;
  }
  if (target.dataset.recPage) {
    setRecoveryPage(target.dataset.recPage);
    return;
  }
  if (target.dataset.appFilter) {
    appFilter = target.dataset.appFilter as AppFilter;
    recoveryPages.apps = 1;
    renderRecoveryResults();
    return;
  }
  if (target.dataset.copyWinget) {
    const cmd = target.dataset.copyWinget;
    void copyText(cmd).then(() => {
      toast(L(`Komut panoya kopyalandı: ${cmd}`, `Command copied to clipboard: ${cmd}`));
    });
    return;
  }
  if (target.dataset.copyText) {
    const txt = target.dataset.copyText;
    void copyText(txt).then(() => {
      toast(L("Komutlar panoya kopyalandı.", "Commands copied to clipboard."));
    });
    return;
  }
  if (target.dataset.devFilter === "all" || target.dataset.devFilter === "stale") {
    devFilter = target.dataset.devFilter;
    render();
    return;
  }
  if (target.dataset.devCleanPath && target.dataset.devCleanToken) {
    cleanDevArtifact(
      target.dataset.devCleanPath,
      target.dataset.devCleanToken,
      target.dataset.devCleanName ?? target.dataset.devCleanPath,
      Number(target.dataset.devCleanBytes ?? 0),
    );
    return;
  }
  if (target.dataset.devOffloadId) {
    offloadDevCache(target.dataset.devOffloadId);
    return;
  }
  if (target.dataset.previewId) {
    const job = recoveryJob();
    const item = job?.recovery_items?.find((item) => item.id === target.dataset.previewId);
    if (job && job.id === target.dataset.previewJob && item) void openRecoveryPreview(job.id, item);
    return;
  }
  if (target.dataset.restoreId) {
    if (target.dataset.restoreJob) restoreRecoveryItem(target.dataset.restoreJob, target.dataset.restoreId);
    return;
  }
  if (target.dataset.benchRow) {
    start("benchmark", target.dataset.benchRow);
    return;
  }
  if (target.dataset.defragMode) {
    startDefrag(
      target.dataset.defragMode as "analyze" | "defrag" | "consolidate",
    );
    return;
  }
  if (target.dataset.tierJob) {
    startSmartTier(
      target.dataset.tierJob as "ssd_extent_optimize" | "hdd_outer_optimize",
    );
    return;
  }
  if (target.dataset.tierRelocate) {
    relocateTierCandidate(target.dataset.tierRelocate);
    return;
  }
  if (target.dataset.tierRollback) {
    rollbackTierMove(target.dataset.tierRollback);
    return;
  }
  if (target.dataset.recommendedSurface) {
    scan.mode = target.dataset.recommendedSurface;
    render();
    start("surface");
    return;
  }
  if (target.dataset.optAction) {
    runOptimize(
      target.dataset.optAction,
      target.dataset.optTarget ?? "system",
      target.dataset.optValue ?? "",
    );
    return;
  }
  if (target.dataset.rollbackKey) {
    const rKey = target.dataset.rollbackKey;
    const rTarget = target.dataset.rollbackTarget ?? "system";
    if (rKey.startsWith("op:")) {
      runOptimize("reclaim_op", rTarget, "reclaim");
    } else if (rKey.startsWith("tail:")) {
      runOptimize("expand_tail", rTarget, "reclaim");
    } else if (rKey.startsWith("quarantine:")) {
      runOptimize("release_quarantine", rTarget, "release");
    } else {
      runOptimize(rKey.split(":")[0], rTarget, "rollback");
    }
    return;
  }
  if (target.dataset.viewJob) {
    viewedJob =
      [
        ...benchmarkHistory,
        ...surfaceHistory,
        ...defragHistory,
        ...smartTierHistory,
      ].find((j) => j.id === target.dataset.viewJob) ?? null;
    const profile = viewedJob?.options.profile;
    if (
      viewedJob?.kind === "benchmark" &&
      typeof profile === "string" &&
      state?.profiles[profile]
    )
      bench.profile = profile;
    blockIndex = 0;
    render();
    document.querySelector("#main")!.scrollTop = 0;
    return;
  }
  const action = target.dataset.action;
  const d = disk();
  if(action==="auto-prep-add"){void autoPrepAction(null,true);return;}
  if (action === "quick-folder" || action === "quick-files") {
    void runQuickOpen(action === "quick-folder");
    return;
  }

  if (action === "theme") {
    document.documentElement.dataset.theme =
      document.documentElement.dataset.theme === "dark" ? "light" : "dark";
    localStorage.setItem(
      "sentinel-theme",
      document.documentElement.dataset.theme!,
    );
    if (state)
      void invoke("set_preferences", {
        minimiseToTray: state.minimise_to_tray,
        theme: document.documentElement.dataset.theme,
        healthMode: state.health_mode,
        language: getLang(),
        readOnlyGuard: state.read_only_guard ?? true,
      }).catch((error) => toast(String(error), true));
    render();
  } else if (action === "toggle-write-guard") {
    toggleWriteGuard(isWriteLocked(state));
  } else if (action === "refresh")
    void run(async () => {
      await invoke("refresh");
      toast(L("Disk bilgileri yeniden okunuyor.", "Refreshing drive telemetry."));
    });
  else if (action === "elevate")
    void run(async () => {
      const res = await invoke<{
        relaunching: boolean;
        already_admin?: boolean;
      }>("restart_as_admin");
      if (res.already_admin)
        toast(L("Uygulama zaten yönetici olarak çalışıyor.", "Already running as Administrator."));
      else if (res.relaunching)
        toast(
          L(
            "Yönetici onayı verildi; uygulama yükseltilmiş yetkiyle yeniden başlatılıyor…",
            "Elevation granted; restarting with Administrator privileges…",
          ),
        );
      else toast(L("Yönetici yükseltme isteği iptal edildi.", "Elevation prompt was cancelled."), true);
    });
  else if (action === "check-updates") {
    updateBannerDismissed = false;
    void run(async () => {
      updateStatus = await invoke<typeof updateStatus>("check_updates");
      toast(
        updateStatus
          ? translateUpdateMessage(updateStatus, getLang())
          : L("Sürüm durumu kontrol edildi.", "Version check finished."),
      );
    });
  } else if (action === "dismiss-update-banner") {
    updateBannerDismissed = true;
    render();
  } else if (action === "open-release" && updateStatus?.url)
    void invoke("open_release_url", { url: updateStatus.url }).catch((error) =>
      toast(String(error), true),
    );
  else if (
    action === "install-update" &&
    updateStatus?.download_url &&
    updateStatus?.asset_name
  ) {
    const dlUrl = updateStatus.download_url;
    const aName = updateStatus.asset_name;
    const shaUrl = updateStatus.sha256_url ?? null;
    const latest = updateStatus.latest ?? "";
    const sizeText = updateStatus.asset_size
      ? ` (${fmtBytes(updateStatus.asset_size)})`
      : "";
    confirm(
      L(
        isPortableEdition()
          ? `Taşınabilir .zip indirilsin mi? (${latest})`
          : `Güncelleme indirilsin ve kurulsun mu? (${latest})`,
        isPortableEdition()
          ? `Download the portable .zip (${latest})?`
          : `Download & install update (${latest})?`,
      ),
      L(
        isPortableEdition()
          ? `${aName}${sizeText} resmi GitHub deposundan HTTPS ile indirilecek, SHA-256 ile doğrulanacak, .\\data\\updates klasörüne kaydedilecek ve Gezgin'de gösterilecek. Zip'i mevcut klasörün üzerine çıkarın; .\\data korunur.`
          : `${aName}${sizeText} resmi GitHub deposundan HTTPS ile indirilecek, SHA-256 doğrulaması yapılacak ve kurulum başlatılacaktır.`,
        isPortableEdition()
          ? `${aName}${sizeText} will be downloaded over HTTPS from GitHub, verified against SHA-256, saved to .\\data\\updates, and revealed in Explorer. Extract it over the current folder; .\\data is kept.`
          : `${aName}${sizeText} will be downloaded over HTTPS from GitHub, verified against SHA-256, and launched.`,
      ),
      async () => {
        const res = await invoke<{
          launched: boolean;
          path?: string;
          sha256?: string;
          verified?: boolean;
          portable?: boolean;
        }>("download_and_launch_update", {
          downloadUrl: dlUrl,
          assetName: aName,
          sha256Url: shaUrl,
        });
        const portablePkg = res.portable ?? isPortableEdition();
        toast(
          portablePkg
            ? res.verified
              ? L(
                  `Taşınabilir paket SHA-256 ile doğrulandı ve Gezgin'de gösterildi: ${aName}`,
                  `Portable package verified (SHA-256) and shown in Explorer: ${aName}`,
                )
              : L(
                  `Taşınabilir paket indirildi: ${aName}`,
                  `Portable package downloaded: ${aName}`,
                )
            : res.verified
              ? L(
                  `Kurulum SHA-256 doğrulaması ile başlatıldı: ${aName}`,
                  `Verified installer (SHA-256) launched: ${aName}`,
                )
              : L(
                  `Kurulum başlatıldı: ${aName}`,
                  `Installer launched: ${aName}`,
                ),
        );
      },
      {
        mode: "system",
        target: aName,
        apis: "WinHTTP HTTPS Allowlist + SHA256SUMS.txt + ShellExecuteW",
        rollback: L(
          "SHA-256 eşleşmezse indirilen dosya çalıştırılmadan silinir",
          "Aborted and deleted before launch on any SHA-256 mismatch",
        ),
      },
    );
  }
  else if (action === "advanced") {
    advanced = !advanced;
    render();
  } else if (action === "sort-raw") {
    sort = sort === "raw-desc" ? "raw-asc" : "raw-desc";
    render();
  } else if (action === "start-benchmark") start("benchmark");
  else if (action === "start-surface") start("surface");
  else if (action === "resume-surface") start("surface", "all", true);
  else if (action === "clear-surface-checkpoint" && d)
    void run(async () => {
      await invoke("clear_surface_checkpoint", { diskId: d.id });
      surfaceCheckpoint = null;
      toast(L("Kayıtlı tarama noktası sıfırlandı.", "Saved scan checkpoint cleared."));
    });
  else if (action === "start-autopilot") startAutopilot();
  else if (action === "analyze-tiering") void analyzeStorageTiering();
  else if (action === "analyze-dev") void analyzeDevWorkspace();
  else if (action === "pick-dev-folder") void pickDevFolder();
  else if (action === "clear-dev-root") {
    devCustomRoot = "";
    render();
    void analyzeDevWorkspace();
  }
  else if (action === "start-recovery") startRecovery();
  else if (action === "rec-reset-filters") {
    recoveryFilters = { ...defaultRecoveryFileFilters };
    recoveryPages.files = 1;
    renderRecoveryResults();
    document.getElementById("recovery-search")?.focus({ preventScroll: true });
  }
  else if (action === "rec-select-all") {
    const rawItems = recoveryJob()?.recovery_items ?? [];
    for (const item of filteredRecoveryFiles(rawItems, recoveryFilters, getLang()).filter(isRecoverableRow)) selectedRecoveryIds.add(item.id);
    render();
    root.querySelector<HTMLElement>('[data-action="rec-clear-selection"]')?.focus({ preventScroll: true });
  } else if (action === "rec-clear-selection") {
    selectedRecoveryIds.clear();
    render();
    document.getElementById("rec-select-page")?.focus({ preventScroll: true });
  } else if (action === "rec-restore-batch") {
    const job = recoveryJob();
    const itemIds = (job?.recovery_items ?? [])
      .filter((item) => selectedRecoveryIds.has(item.id) && isRecoverableRow(item))
      .map((item) => item.id);
    if (job && itemIds.length) {
      void run(async () => {
        const res = await invoke<BatchRestoreResult>("restore_recovered_batch", {
          jobId: job.id,
          itemIds,
        });
        if (res.cancelled) return;
        if (res.restored > 0) {
          selectedRecoveryIds.clear();
          const repairedN = Number(res.repaired_count ?? 0);
          const extra = [
            repairedN > 0
              ? L(`${repairedN} onarıldı`, `${repairedN} repaired`)
              : res.repaired
                ? L("otomatik onarıldı", "auto-repaired")
                : "",
            res.failed ? L(`${res.failed} başarısız`, `${res.failed} failed`) : "",
            res.skipped ? L(`${res.skipped} atlandı`, `${res.skipped} skipped`) : "",
          ]
            .filter(Boolean)
            .join(", ");
          toast(
            L(
              `${res.restored} dosya kurtarıldı → ${res.dest_dir}${extra ? ` (${extra})` : ""}`,
              `${res.restored} file(s) restored → ${res.dest_dir}${extra ? ` (${extra})` : ""}`,
            ),
          );
        } else if (res.errors?.length) {
          toast(
            L(`Toplu kurtarma tamamlanamadı: ${res.errors[0]}`, `Batch restore failed: ${res.errors[0]}`),
            true,
          );
        } else {
          toast(L("Seçilen dosyalar kurtarılamadı.", "Selected files could not be restored."), true);
        }
      });
    }
  } else if (action === "cancel-job" && state?.job) {
    const jobId = state.job.id;
    void (async () => {
      try {
        await invoke("cancel_job", { id: jobId });
        toast(L("İş durduruluyor…", "Stopping active job…"));
        await poll();
      } catch (error) {
        toast(String(error), true);
      }
    })();
  } else if (action?.startsWith("export"))
    void run(async () => {
      const isHtml = action === "export-html";
      const result = await invoke<{ saved: boolean }>("save_report", {
        kind:
          action === "export" || isHtml
            ? "snapshot"
            : action.replace("export-", ""),
        diskId: d?.id ?? null,
        format: isHtml ? "html" : "json",
        redact: true,
      });
      if (result.saved) toast(L("Rapor kaydedildi.", "Report saved."));
    });
  else if (
    d &&
    action &&
    ["logs", "short_test", "long_test", "abort_test", "retrim"].includes(action)
  ) {
    const selectedLetter = letter || d.volumes[0]?.letter || null;
    const execute = async () => {
      const result = await invoke<unknown>("disk_action", {
        diskId: d.id,
        action,
        confirmation: `${action}:${d.id}`,
        letter: selectedLetter,
      });
      dialog.innerHTML = `<h2 id="confirm-title">${action === "logs" ? L("SMART günlükleri", "SMART device logs") : L("İşlem sonucu", "Action result")}</h2><pre>${e(JSON.stringify(result, null, 2))}</pre><button class="button primary" id="close-result">${L("Kapat", "Close")}</button>`;
      showDialogModal();
      document
        .querySelector("#close-result")!
        .addEventListener("click", () => dialog.close());
    };
    if (action === "logs") void run(execute);
    else {
      const actText =
        action === "retrim"
          ? "Windows ReTrim"
          : action === "short_test"
            ? L("kısa SMART testi", "short SMART self-test")
            : action === "long_test"
              ? L("uzun SMART testi", "extended SMART self-test")
              : L("SMART testi durdurma", "abort SMART self-test");
      const volLabel = fmtVolume(selectedLetter);
      confirm(
        L("Disk bakım işlemini onaylayın", "Confirm drive maintenance action"),
        L(
          `${d.model}${action === "retrim" && volLabel ? ` · ${volLabel}` : ""} üzerinde ${actText} isteği gönderilecek. Disk yükü ve performansı etkilenebilir. Güncel yedeğinizi doğrulayın.`,
          `Sends ${actText} to ${d.model}${action === "retrim" && volLabel ? ` (${volLabel})` : ""}. Drive I/O may be affected while running. Verify backups first.`,
        ),
        execute,
        {
          mode: "mutating",
          target: `${d.model}${action === "retrim" && volLabel ? ` (${volLabel})` : ""}`,
          apis:
            action === "retrim"
              ? "Optimize-Volume -ReTrim"
              : `smartctl.exe ${action === "abort_test" ? "-X" : "-t"}`,
          rollback: L(
            "Firmware testleri smartctl -X ile durdurulabilir",
            "Firmware self-tests can be aborted via smartctl -X",
          ),
          confirmationToken: `${action}:${d.id}`,
        },
      );
    }
  }
});
root.addEventListener("input", (event) => {
  const t = event.target as HTMLInputElement;
  if (t.id === "smart-search") {
    search = t.value;
    render();
  } else if (t.id === "recovery-search") {
    updateRecoveryFilter("query", t.value);
  } else if (t.id === "recovery-app-search") {
    appSearch = t.value;
    recoveryPages.apps = 1;
    renderRecoveryResults();
  }
});
root.addEventListener("change", (event) => {
  const t = event.target as HTMLInputElement;
  if (t.id === "smart-filter") {
    filter = t.value;
    render();
  } else if (t.id === "target-volume" || t.dataset.volumeSelect) {
    letter = t.value;
    opBounds = null;
    if (tierAnalysis && tierAnalysis.letter !== letter) {
      tierAnalysis = null;
    }
    if (devAnalysis && devAnalysis.letter !== letter) {
      devAnalysis = null;
    }
    render();
  } else if (t.id === "rec-select-page") {
    const rawItems = recoveryJob()?.recovery_items ?? [];
    const filtered = filteredRecoveryFiles(rawItems, recoveryFilters, getLang());
    const { rows } = recoveryPageWindow(filtered, recoveryPages.files, "files");
    for (const item of rows.filter(isRecoverableRow)) {
      if (t.checked) selectedRecoveryIds.add(item.id);
      else selectedRecoveryIds.delete(item.id);
    }
    render();
  } else if (t.dataset.recSelect) {
    const id = t.dataset.recSelect;
    if (t.checked) selectedRecoveryIds.add(id);
    else selectedRecoveryIds.delete(id);
    render();
  } else if (t.id.startsWith("bench-")) {
    const key = t.id.slice(6) as keyof typeof bench;
    Object.assign(bench, {
      [key]: ["size_mib", "repeats", "seconds", "interval"].includes(key)
        ? Number(t.value)
        : t.value,
    });
    bench.row = "all";
    benchPreset = "custom";
    render();
  } else if (t.name === "scan-mode") {
    scan.mode = t.value;
    render();
  } else if (t.id === "recovery-mode" && (t.value === "quick" || t.value === "deep" || t.value === "dev")) {
    recConfig.mode = t.value;
    render();
  } else if (t.id === "recovery-page") {
    setRecoveryPage(t.value);
  } else if (t.id === "recovery-category") {
    updateRecoveryFilter("category", t.value);
  } else if (t.id === "recovery-condition") {
    updateRecoveryFilter("condition", t.value as typeof recoveryFilters.condition);
  } else if (t.id === "recovery-name") {
    updateRecoveryFilter("name", t.value as typeof recoveryFilters.name);
  } else if (t.id === "recovery-sort") {
    updateRecoveryFilter("sort", t.value as typeof recoveryFilters.sort);
  } else if (t.id === "language-setting") {
    applyLanguage(t.value === "en" ? "en" : "tr");
  } else if (t.id === "minimise-setting" && state)
    void run(async () => {
      await invoke("set_preferences", {
        minimiseToTray: t.checked,
        theme: document.documentElement.dataset.theme,
        healthMode: state!.health_mode,
        language: getLang(),
        readOnlyGuard: state!.read_only_guard ?? true,
      });
      state!.minimise_to_tray = t.checked;
    });
  else if (t.id === "health-mode-setting" && state)
    void run(async () => {
      await invoke("set_preferences", {
        minimiseToTray: state!.minimise_to_tray,
        theme: document.documentElement.dataset.theme,
        healthMode: t.value,
        language: getLang(),
        readOnlyGuard: state!.read_only_guard ?? true,
      });
      toast(
        t.value === "strict"
          ? L("Sıkı sağlık hesaplama modu etkinleştirildi.", "Strict health calculation mode enabled.")
          : L("Varsayılan (Standart) sağlık moduna geçildi.", "Switched to Default (Standard) health calculation mode."),
      );
    });
  else if (t.id === "write-guard-setting" && state) {
    if (!t.checked) {
      t.checked = true;
      toggleWriteGuard(true);
    } else {
      toggleWriteGuard(false);
    }
  } else if (t.id === "auto-update-setting" && state)
    void run(async () => {
      await invoke("set_preferences", {
        minimiseToTray: state!.minimise_to_tray,
        theme: document.documentElement.dataset.theme,
        healthMode: state!.health_mode,
        language: getLang(),
        readOnlyGuard: state!.read_only_guard ?? true,
        autoCheckUpdates: t.checked,
      });
      state!.auto_check_updates = t.checked;
      if (t.checked && state!.source === "live") {
        autoUpdateChecked = false;
        void maybeAutoCheckUpdates();
      }
      toast(
        t.checked
          ? L(
              "Açılışta otomatik güncelleme denetimi etkinleştirildi.",
              "Automatic startup update check enabled.",
            )
          : L(
              "Açılışta otomatik güncelleme denetimi kapatıldı.",
              "Automatic startup update check disabled.",
            ),
      );
    });
  else if (t.id === "app-cache-setting") void autoPrepAction(t.checked);
  else if (t.id === "app-cache-auto-select") void autoPrepAction(null,false,t.checked);
  else if (t.id === "autostart-setting" && state)
    void run(async () => {
      const res = await invoke<{ message?: string }>("optimize_action", {
        request: {
          action: "autostart",
          target: "system",
          value: t.checked ? "enable" : "disable",
          confirmation: "optimize:autostart:system",
        },
      });
      await invoke("refresh");
      toast(res.message ?? L("Windows başlangıç tercihi güncellendi.", "Windows startup preference updated."));
    });
});
void poll();
window.setInterval(()=>{if(!document.hidden && page==="tools" && state?.source==="live" && state.platform==="windows" && !autoPrepPending) void autoPrepAction(null);},10000);
window.setInterval(() => {
  if (!document.hidden || active(state?.job)) void poll();
}, 2000);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) void poll();
});
