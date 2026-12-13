import { icon } from "../icons.ts";
import {
  L,
  getLang,
  translateAppCategory,
  translateAppSource,
  type Lang,
} from "../i18n.ts";
import {
  defaultRecoveryFileFilters,
  filteredRecoveryFiles,
  recoveryFileTable,
  recoveryPager,
  recoveryPageWindow,
  type RecoveryTab,
} from "../recovery-files.ts";
import {
  canStart,
  escape as e,
  filterDeletedApps,
  inferAppRecoveryStatus,
  isRecoverableRow,
  type AppFilter,
} from "../ui.ts";
import type { AppState, Disk, Job } from "../types";
import {
  active,
  button,
  date,
  deepRecoveryEstimateFor,
  disabledReasonFor,
  empty,
  fmt,
  fmtBytes,
  fmtVolume,
  jobProgress,
  options,
  pill,
  volumeSelectFor,
} from "./helpers.ts";

export interface RecoveryScanConfig {
  mode: "quick" | "deep" | "dev";
  size_mib: number | "auto";
}

export interface RecoveryAppsPanelProps {
  job: Job;
  state: AppState | null;
  pending: boolean;
  appSearch: string;
  appFilter: AppFilter;
  recoveryPages: { files: number; apps: number };
}

export interface RecoveryFilesPanelProps {
  job: Job;
  state: AppState | null;
  pending: boolean;
  recoveryFilters: typeof defaultRecoveryFileFilters;
  recoveryPages: { files: number; apps: number };
  selectedRecoveryIds: Set<string>;
}

export interface RecoveryScanControlsProps {
  d: Disk;
  state: AppState | null;
  letter: string;
  recConfig: RecoveryScanConfig;
  job: Job | null;
  pending: boolean;
}

export interface RecoveryViewProps {
  d: Disk;
  state: AppState | null;
  letter: string;
  job: Job | null;
  pending: boolean;
  recConfig: RecoveryScanConfig;
  recoveryFilters: typeof defaultRecoveryFileFilters;
  recoveryTab: RecoveryTab;
  recoveryTabManual: boolean;
  lastRecoveryJobId: string;
  recoveryPages: { files: number; apps: number };
  selectedRecoveryIds: Set<string>;
  appSearch: string;
  appFilter: AppFilter;
  onNewJob: (jobId: string) => void;
}

export function activeRecoveryTab(
  job: Job | null,
  tabManual: boolean,
  tab: RecoveryTab,
): RecoveryTab {
  if (tabManual) return tab;
  return job?.options?.mode !== "dev" && !job?.recovery_items?.length && job?.deleted_apps?.length
    ? "apps"
    : "files";
}

export function recoveryAppsPanel({
  job,
  state,
  pending,
  appSearch,
  appFilter,
  recoveryPages,
}: RecoveryAppsPanelProps): string {
  const lang = getLang();
  const apps = job.deleted_apps ?? [];
  const isGameCat = (cat?: string | null) => {
    const low = (cat ?? "").toLocaleLowerCase("tr");
    return low === "oyun" || low === "game";
  };

  const appCounts = {
    all: apps.length,
    full_restore: apps.filter(
      (a) => inferAppRecoveryStatus(a) === "full_restore",
    ).length,
    installer_found: apps.filter(
      (a) => inferAppRecoveryStatus(a) === "installer_found",
    ).length,
    games: apps.filter((a) => isGameCat(a.category)).length,
    reinstall_only: apps.filter(
      (a) => inferAppRecoveryStatus(a) === "reinstall_only",
    ).length,
  };
  const filteredApps = filterDeletedApps(apps, appSearch, appFilter);
  const appFilterTabs: [AppFilter, string, number][] = [
    ["all", L("Tümü", "All", lang), appCounts.all],
    ["full_restore", L("Tam Kurtarılabilir", "Full Restore", lang), appCounts.full_restore],
    ["installer_found", L("Kurulum Bulundu", "Installer Found", lang), appCounts.installer_found],
    ["games", L("Oyunlar", "Games", lang), appCounts.games],
    ["reinstall_only", L("Kalıntı / Yeniden Kur", "Traces / Reinstall", lang), appCounts.reinstall_only],
  ];
  const result = recoveryPageWindow(filteredApps, recoveryPages.apps, "apps");
  recoveryPages.apps = result.page;
  return `<div class="rec-tab-panel" id="rec-panel-apps" role="tabpanel" aria-labelledby="rec-tab-apps">
    <div class="recovery-browser-tools">
      <label class="search-field">${icon("search")}<input type="search" id="recovery-app-search" value="${e(appSearch)}" placeholder="${L("Uygulama, oyun, yayıncı veya yol ara…", "Search app, game, publisher, or path…", lang)}" aria-label="${L("Silinmiş uygulama ara", "Search deleted apps", lang)}"></label>
      <div class="cat-pills app-filter-pills" role="group" aria-label="${L("Uygulama kurtarma filtresi", "App recovery filter", lang)}">
        ${appFilterTabs.map(([k, label, count]) => `<button type="button" id="rec-app-filter-${k}" class="button compact ${appFilter === k ? "selected" : "quiet"}" aria-pressed="${appFilter === k}" data-app-filter="${k}">${label} (${fmt(count)})</button>`).join("")}
      </div>
      ${recoveryPager(result, lang, L("uygulama", result.total === 1 ? "app" : "apps", lang))}
    </div>
    ${
      result.rows.length
        ? `<div class="app-bundle-grid">${result.rows
            .map((app) => {
              const st = inferAppRecoveryStatus(app);
              const isGame = isGameCat(app.category);
              const catLabel = isGame
                ? L("Oyun", "Game", lang)
                : !app.category || app.category.toLocaleLowerCase("tr") === "uygulama" || app.category.toLowerCase() === "app"
                  ? L("Uygulama", "App", lang)
                  : translateAppCategory(app.category, lang);
              const catCls = isGame ? "info" : "";
              const statusLabel =
                st === "full_restore"
                  ? L("%100 Geri Getirilebilir", "100% Recoverable", lang)
                  : st === "installer_found"
                    ? L("Kurulum Bulundu", "Installer Found", lang)
                    : app.appdata_paths.length
                      ? L("Ayarlar Korunmuş · Yeniden Kur", "Settings Intact · Reinstall", lang)
                      : L("Kalıntı · Yeniden Kur", "Traces · Reinstall", lang);
              const statusCls =
                st === "full_restore"
                  ? "ok"
                  : st === "installer_found"
                    ? "info"
                    : "warning";
              const appDataMeta =
                app.leftover_bytes && app.leftover_bytes > 0
                  ? L(`Korunan AppData: ${fmtBytes(app.leftover_bytes)}${app.appdata_paths.length ? ` (${app.appdata_paths.length} klasör)` : ""}`, `Preserved AppData: ${fmtBytes(app.leftover_bytes)}${app.appdata_paths.length ? ` (${app.appdata_paths.length} folders)` : ""}`, lang)
                  : app.appdata_paths.length
                    ? L(`${app.appdata_paths.length} AppData ayar klasörü korundu`, `${app.appdata_paths.length} AppData config folder(s) preserved`, lang)
                    : L("AppData kalıntısı yok", "No leftover AppData folders", lang);
              const primaryAction =
                st === "full_restore" && app.recoverable_item_id && job
                  ? `<button type="button" class="button compact primary app-primary-btn" data-restore-job="${e(job.id)}" data-restore-id="${e(app.recoverable_item_id)}" ${state?.source !== "live" || pending ? "disabled" : ""}>${icon("recover")}<span>${L("VSS / Geri Dönüşüm'den Kurtar", "Restore from VSS / Recycle Bin", lang)}</span></button>`
                  : app.recoverable_item_id && job
                    ? `<button type="button" class="button compact primary app-primary-btn" data-restore-job="${e(job.id)}" data-restore-id="${e(app.recoverable_item_id)}" ${state?.source !== "live" || pending ? "disabled" : ""}>${icon("recover")}<span>${L("Kurulumu Kurtar", "Recover Installer", lang)}</span></button>`
                    : `<button type="button" class="button compact accent-outline app-primary-btn" data-copy-winget="${e(app.winget_hint)}">${icon("copy")}<span>${L("Winget Komutunu Kopyala", "Copy Winget Command", lang)}</span></button>`;
              const evKey = `app-ev:${app.name}:${app.exe_path}`;
              return `<article class="app-bundle-card app-status-${e(st)}">
                <div class="app-card-head">
                  <div class="app-card-title">
                    <strong>${e(app.name)}</strong>
                    ${app.publisher ? `<small>${e(app.publisher)}</small>` : ""}
                  </div>
                  <div class="inline-actions">
                    ${pill(catLabel, catCls)}
                    ${app.drive_letter ? pill(fmtVolume(app.drive_letter)) : ""}
                  </div>
                </div>
                <div class="app-status-row">
                  <span class="pill app-status-badge ${statusCls}">${e(statusLabel)}</span>
                  <span class="app-conf-meta">${L(`%${fmt(app.confidence)} güven`, `${fmt(app.confidence)}% confidence`, lang)}</span>
                </div>
                <div class="app-card-meta">
                  ${
                    app.run_count || app.last_run_at
                      ? `<span>${icon("clock")}${app.run_count ? L(`${fmt(app.run_count)} kez çalıştırıldı`, `Launched ${fmt(app.run_count)}x`, lang) : ""}${app.run_count && app.last_run_at ? " · " : ""}${app.last_run_at ? `${L("Son", "Last", lang)}: ${date(app.last_run_at)}` : ""}</span>`
                      : ""
                  }
                  <span>${icon("folder")}${e(appDataMeta)}</span>
                </div>
                <div class="app-card-action">${primaryAction}</div>
                <details class="app-evidence-details" data-details-key="${e(evKey)}">
                  <summary><span>${L(`Adli kanıtlar (${app.sources?.length ?? 0}) &amp; dosya yolu`, `Forensic artifacts (${app.sources?.length ?? 0}) &amp; paths`, lang)}</span>${icon("chevron")}</summary>
                  <div class="app-evidence-body">
                    ${
                      app.sources?.length
                        ? `<div class="inline-actions">${app.sources.map((s) => pill(translateAppSource(s, lang), /VSS|Geri Dönüşüm|Recycle/i.test(s) ? "ok" : "")).join("")}</div>`
                        : ""
                    }
                    <div class="app-ev-line"><span>${L("Çalıştırılabilir yol", "Executable path", lang)}</span><code class="mono">${e(app.exe_path)}</code></div>
                    ${app.install_dir ? `<div class="app-ev-line"><span>${L("Kurulum klasörü", "Install folder", lang)}</span><code class="mono">${e(app.install_dir)}</code></div>` : ""}
                    ${
                      app.appdata_paths.length
                        ? `<div class="app-ev-line"><span>${L("Korunan ayarlar", "Preserved settings", lang)}</span><code class="mono">${e(app.appdata_paths.join(" · "))}</code></div>`
                        : ""
                    }
                    <div class="app-ev-winget">
                      <code class="mono">${e(app.winget_hint)}</code>
                      <button type="button" class="button compact quiet" data-copy-winget="${e(app.winget_hint)}">${icon("copy")}<span>${L("Kopyala", "Copy", lang)}</span></button>
                    </div>
                  </div>
                </details>
              </article>`;
            })
            .join("")}</div>`
        : empty(
            apps.length
              ? L("Filtreyle eşleşen uygulama yok", "No matching apps found", lang)
              : L("Henüz silinmiş uygulama listelenmedi", "No deleted apps listed yet", lang),
            apps.length
              ? L("Arama metnini temizleyin veya üstten başka bir filtre seçin.", "Clear search text or select another filter tab above.", lang)
              : L("Tarama sonucu uygulama veya oyun kaydı içermiyor.", "This scan has no records of apps or games.", lang),
            "recover",
          )
    }
  </div>`;
}

export function recoveryFilesPanel({
  job,
  state,
  pending,
  recoveryFilters,
  recoveryPages,
  selectedRecoveryIds,
}: RecoveryFilesPanelProps): string {
  const lang = getLang();
  const rawItems = job.recovery_items ?? [];
  const sorted = filteredRecoveryFiles(rawItems, recoveryFilters, lang);
  const result = recoveryPageWindow(sorted, recoveryPages.files, "files");
  recoveryPages.files = result.page;

  const eligibleCount = sorted.filter(isRecoverableRow).length;
  const selectedInFilter = sorted.filter((item) => selectedRecoveryIds.has(item.id) && isRecoverableRow(item)).length;
  const selectedCount = rawItems.filter((item) => selectedRecoveryIds.has(item.id) && isRecoverableRow(item)).length;
  const hiddenSelected = selectedCount - selectedInFilter;
  const count = fmt(selectedCount);
  const filtersActive = Object.entries(defaultRecoveryFileFilters).some(([key, value]) =>
    recoveryFilters[key as keyof typeof recoveryFilters] !== value,
  );

  return `<div class="rec-tab-panel" id="rec-panel-files" role="tabpanel" aria-labelledby="rec-tab-files">
    <div class="recovery-browser-tools">
      <div class="recovery-filters">
        <div class="form-field">
          <label for="recovery-search">${L("Dosya ara", "Search files", lang)}</label>
          <div class="search-field">${icon("search")}<input type="search" id="recovery-search" value="${e(recoveryFilters.query)}" placeholder="${L("Ad, klasör veya .jpg", "Name, folder or .jpg", lang)}"></div>
        </div>
        ${options("recovery-category", L("Dosya türü", "File type", lang), [
          ["all", L("Kişisel dosyalar", "User files", lang)],
          ["screenshot", L("Ekran görüntüsü", "Screenshots", lang)],
          ["photo", L("Fotoğraflar", "Photos", lang)],
          ["project", L("Proje dosyaları", "Project files", lang)],
          ["video_audio", L("Video ve ses", "Video and audio", lang)],
          ["document", L("Belgeler", "Documents", lang)],
          ["archive", L("Arşivler", "Archives", lang)],
          ["exe_setup", L("Kurulum dosyaları", "Installers", lang)],
          ["game_portable", L("Oyun ve taşınabilir", "Games and portable", lang)],
          ["database_code", L("Kod / veritabanı", "Code / database", lang)],
          ["infrastructure", L("Altyapı dosyaları", "Support files", lang)],
          ["system_lib", L("Sistem / DLL", "System / DLL", lang)],
          ["other", L("Diğer dosyalar", "Other files", lang)],
        ], recoveryFilters.category)}
        ${options("recovery-condition", L("Durum", "Status", lang), [
          ["available", L("Dosya ve izler", "Files and traces", lang)],
          ["recoverable", L("Kurtarılabilir", "Recoverable", lang)],
          ["trace", L("Yalnızca izler", "Traces only", lang)],
          ["damaged", L("Hasarlı", "Damaged", lang)],
          ["all", L("Tüm durumlar", "All statuses", lang)],
        ], recoveryFilters.condition)}
        ${options("recovery-name", L("Özgün dosya adı", "Original filename", lang), [
          ["all", L("Tümü", "Any", lang)],
          ["recorded", L("Bulundu", "Found", lang)],
          ["carved", L("Bilinmiyor", "Unknown", lang)],
        ], recoveryFilters.name)}
        ${options("recovery-sort", L("Sırala", "Sort by", lang), [
          ["best", L("Akıllı öncelik", "Smart priority", lang)],
          ["recent", L("En yeni tarih", "Newest date", lang)],
          ["size", L("En büyük boyut", "Largest size", lang)],
          ["name", L("Ad (A–Z)", "Name (A–Z)", lang)],
        ], recoveryFilters.sort)}
      </div>
      ${recoveryPager(result, lang, L("dosya", result.total === 1 ? "file" : "files", lang), filtersActive
        ? `<button type="button" class="recovery-text-button" data-action="rec-reset-filters">${L("Filtreleri sıfırla", "Reset filters", lang)}</button>`
        : "")}
      ${selectedCount ? `<div class="batch-recovery-bar" role="region" aria-label="${L("Toplu kurtarma", "Batch recovery", lang)}">
        <div class="batch-bar-info" role="status">
          <strong>${L(`${count} dosya seçildi`, `${count} selected`, lang)}</strong>
          ${hiddenSelected > 0 ? `<small>${L(`${fmt(hiddenSelected)} seçim bu filtrelerin dışında`, `${fmt(hiddenSelected)} selected outside these filters`, lang)}</small>` : ""}
        </div>
        <div class="batch-bar-actions">
          ${eligibleCount > selectedInFilter ? button("rec-select-all", L(`${fmt(eligibleCount)} eşleşen dosyayı seç`, `Select ${fmt(eligibleCount)} matching files`, lang), "check", "compact quiet", pending) : ""}
          ${button("rec-clear-selection", L("Seçimi temizle", "Clear selection", lang), "close", "compact quiet", pending)}
          ${button("rec-restore-batch", L("Seçilenleri kurtar", "Recover selected", lang), "folder", "compact primary", state?.source !== "live" || pending)}
        </div>
      </div>` : ""}
    </div>
    ${result.rows.length
      ? recoveryFileTable(result.rows, job.id, selectedRecoveryIds, state?.source === "live", pending, lang)
      : empty(
          rawItems.length ? L("Eşleşen dosya yok", "No matching files", lang) : L("Dosya bulunamadı", "No files found", lang),
          rawItems.length
            ? L("Başka bir ad veya uzantı arayın ya da filtreleri değiştirin.", "Search for another name or extension, or change the filters.", lang)
            : L("Bu tarama herhangi bir dosya sonucu içermiyor.", "This scan has no file results.", lang),
          "search",
        )}
  </div>`;
}

export function recoveryScanControls({
  d,
  state,
  letter,
  recConfig,
  job,
  pending,
}: RecoveryScanControlsProps): string {
  const lang = getLang();
  const modes: [RecoveryScanConfig["mode"], string][] = [
    ["quick", L("Hızlı tarama", "Quick scan", lang)],
    ["deep", L("Derin tarama", "Deep scan", lang)],
    ["dev", L("Kod ve proje taraması", "Code and project scan", lang)],
  ];
  const needsAdmin = recConfig.mode === "deep" && !state?.admin;
  const descriptions = {
    quick: L("Yakın zamanda silinen dosya ve uygulamaları arar.", "Looks for recently deleted files and apps.", lang),
    deep: deepRecoveryEstimateFor(d, letter),
    dev: L(".env, kaynak kod ve veritabanı dosyalarını arar.", "Looks for .env files, source code, and databases.", lang),
  };
  const startLabel = {
    quick: L("Hızlı taramayı başlat", "Start quick scan", lang),
    deep: L("Derin taramayı başlat", "Start deep scan", lang),
    dev: L("Proje taramasını başlat", "Start project scan", lang),
  };
  const hint = disabledReasonFor(d, state) || (needsAdmin
    ? L("Derin tarama için uygulamayı yönetici olarak açın.", "Run the app as administrator to use deep scan.", lang)
    : descriptions[recConfig.mode]);
  return `<section class="card recovery-scan-card" aria-label="${L("Kurtarma taraması", "Recovery scan", lang)}">
    <div class="recovery-scan-controls">
      ${volumeSelectFor(d, letter, "target-volume", L("Taranacak bölüm", "Volume to scan", lang))}
      ${options("recovery-mode", L("Tarama türü", "Scan type", lang), modes, recConfig.mode)}
      ${button("start-recovery", startLabel[recConfig.mode], "search", "primary", !canStart(state, d) || pending || needsAdmin)}
    </div>
    <div class="recovery-scan-notes">
      <span>${e(hint)}</span>
      <span>${icon("shield")}${L("Kurtarılan dosyaları farklı bir diske kaydedin.", "Save recovered files to a different drive.", lang)}</span>
    </div>
    ${job && job.status !== "completed" ? jobProgress(job) : ""}
  </section>`;
}

export function recoveryScanDetails(job: Job, lang: Lang): string {
  const stats = job.repair_summary as Record<string, unknown> | undefined;
  if (!stats) return "";
  return `<details class="recovery-scan-details" data-details-key="recovery-scan-${e(job.id)}">
    <summary>${icon("info")}${L("Tarama bilgileri", "Scan information", lang)}</summary>
    <dl class="rec-telemetry">
      <div><dt>${L("Okunan veri", "Data read", lang)}</dt><dd>${fmtBytes(job.read_bytes)}</dd></div>
      <div><dt>${L("İncelenen NTFS kaydı", "NTFS records checked", lang)}</dt><dd>${fmt(stats.mft_scanned ?? 0)}</dd></div>
      <div><dt>${L("Gölge kopyadan bulunan", "Found in shadow copies", lang)}</dt><dd>${fmt(stats.vss_found ?? 0)}</dd></div>
      <div><dt>${L("Yüksek bütünlük tahmini", "High estimated integrity", lang)}</dt><dd>${fmt(stats.high_confidence ?? 0)}</dd></div>
    </dl>
  </details>`;
}

export function recoveryView({
  d,
  state,
  letter,
  job,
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
  onNewJob,
}: RecoveryViewProps): string {
  const lang = getLang();
  const jobId = job?.id ?? "";
  const isNewJob = jobId !== lastRecoveryJobId;
  if (isNewJob) {
    onNewJob(jobId);
  }
  const activeTab = activeRecoveryTab(job, isNewJob ? false : recoveryTabManual, recoveryTab);
  const tabs: [RecoveryTab, string, string, number][] = [
    ["files", L("Dosyalar", "Files", lang), "smart", job?.recovery_items?.length ?? 0],
    ["apps", L("Uygulamalar ve oyunlar", "Apps and games", lang), "cpu", job?.deleted_apps?.length ?? 0],
  ];
  const hasResults = tabs.some(([, , , count]) => count > 0);
  return `<section class="recovery-workspace">
    <div class="recovery-heading">
      <h1>${L("Dosya kurtarma", "File recovery", lang)}</h1>
      <span>${e(d.model)}</span>
    </div>
    ${recoveryScanControls({ d, state, letter, recConfig, job, pending })}
    <article class="card recovery-results-card">
      ${job ? `<div class="recovery-result-header">
        <div class="recovery-tabs" role="tablist" aria-label="${L("Kurtarma sonuçları", "Recovery results", lang)}">
          ${tabs.map(([key, label, ico, count]) => `<button type="button" role="tab" id="rec-tab-${key}" aria-selected="${activeTab === key}" tabindex="${activeTab === key ? 0 : -1}" ${hasResults && activeTab === key ? `aria-controls="rec-panel-${key}"` : ""} class="rec-tab ${activeTab === key ? "selected" : ""}" data-rec-tab="${key}" ${hasResults ? "" : "disabled"}>${icon(ico)}<span>${label}</span><span class="rec-tab-count">${fmt(count)}</span></button>`).join("")}
        </div>
        <div class="recovery-scan-meta">
          <span>${job.letter ? `${e(fmtVolume(job.letter))} · ` : ""}${date(job.finished_at ?? job.started_at)}</span>
          ${recoveryScanDetails(job, lang)}
        </div>
      </div>` : ""}
      ${job && hasResults
        ? activeTab === "apps"
          ? recoveryAppsPanel({ job, state, pending, appSearch, appFilter, recoveryPages })
          : recoveryFilesPanel({ job, state, pending, recoveryFilters, recoveryPages, selectedRecoveryIds })
        : active(job)
          ? empty(L("Dosyalar aranıyor", "Looking for files", lang), L("Sonuçlar tarama tamamlanınca burada görünür.", "Results will appear here when the scan finishes.", lang), "search")
          : job
            ? empty(L("Gösterilecek sonuç yok", "No results to show", lang), L("Başka bir tarama türü veya bölüm seçebilirsiniz.", "You can choose another scan type or volume.", lang), "search")
            : empty(L("Henüz tarama yapılmadı", "No scan yet", lang), L("Aradığınız dosyanın bulunduğu bölümü seçip hızlı taramayı başlatın.", "Choose the volume that held your file and start a quick scan.", lang), "search")}
    </article>
  </section>`;
}
