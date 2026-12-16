import { icon } from "../icons.ts";
import { L, getLang, translateUpdateMessage } from "../i18n.ts";
import type { AppState, Disk } from "../types";
import { canMaintain, canStart, escape as e, isWriteLocked } from "../ui.ts";
import { button, fmtBytes, heading, pill, writeDisabledReasonFor } from "./helpers.ts";

export interface PrepareResult {
  files: number;
  bytes: number;
  skipped: number;
  unavailable: number;
}

export interface AutoPrep {
  enabled: boolean;
  autoSelect: boolean;
  status: { reason: string; app?: string; bytes?: number };
}

export interface UpdateStatus {
  repo?: string | null;
  status: string;
  current: string;
  latest?: string | null;
  url?: string;
  download_url?: string | null;
  asset_name?: string | null;
  asset_size?: number | null;
  sha256_url?: string | null;
  notes?: string | null;
  message: string;
  message_en?: string;
  portable?: boolean;
  asset_kind?: string;
}

export interface QuickOpenProps {
  state: AppState | null;
  quickOpenPending: boolean;
  lastPrepared: PrepareResult | null;
  autoPrep: AutoPrep | null;
  autoPrepPending: boolean;
}

export interface ToolsViewProps {
  disk: Disk;
  state: AppState | null;
  pending: boolean;
  quickOpenPending: boolean;
  lastPrepared: PrepareResult | null;
  autoPrep: AutoPrep | null;
  autoPrepPending: boolean;
  updateStatus: UpdateStatus | null;
  portableEdition: boolean;
}

export function quickOpenCard(props: QuickOpenProps): string {
  const { state, quickOpenPending, lastPrepared, autoPrep, autoPrepPending } = props;
  if (state?.platform !== "windows" || state.source !== "live") return "";
  const blocked = quickOpenPending || !!state.busy;
  const r = lastPrepared;
  return `<article class="card settings-card" id="hdd-quick-open">
    <div class="section-title"><h2>${L("HDD’de Hızlı Aç", "HDD Quick Open")}</h2></div>
    <label class="setting-row"><span>${icon("bolt")}<span><strong>${L("Otomatik uygulama hazırlığı", "Automatic app preparation")}</strong><small>${L("Codex, Claude, Antigravity, VS Code ve Cursor için normal kısayolunu kullan. Açınca Sentinel oturum başında tepsiye gelir; yalnız HDD’deki kurulum dosyalarını boşta önceden okur.", "Keep using your usual Codex, Claude, Antigravity, VS Code or Cursor shortcut. Enabling starts Sentinel in the tray at sign-in and pre-reads installation files on idle HDDs.")}</small></span></span><input type="checkbox" role="switch" id="app-cache-setting" ${autoPrep?.enabled ? "checked" : ""} ${!autoPrep || autoPrepPending ? "disabled" : ""}></label>
    <label class="setting-row"><span>${icon("bolt")}<span><strong>${L("En sık kullandığım uygulamayı otomatik seç", "Automatically select my most-used app")}</strong><small>${L("Hazırlık açıkken Sentinel, HDD’deki desteklenen uygulamalara kaç kez geçtiğini bu bilgisayarda sayar. Otomatik seçimi kapatırsan sayaçlar silinir ve uygulamalar sırayla hazırlanır.", "While preparation is on, Sentinel counts how often you switch to supported HDD apps on this PC. Turning automatic selection off clears the counts and prepares apps in turn.")}</small></span></span><input type="checkbox" role="switch" id="app-cache-auto-select" ${autoPrep?.autoSelect ? "checked" : ""} ${!autoPrep || autoPrepPending ? "disabled" : ""}></label>
    ${autoPrep?.enabled ? `<div class="setting-row"><span>${icon("folder")}<span><strong>${L("Diğer uygulamalar", "Other applications")}</strong><small>${L("Standart dışı kurulumlar için uygulamayı bir kez seç. Projeler ve sohbetler okunmaz.", "Select an application once for non-standard installations. Projects and chats are not read.")}</small></span></span>${button("auto-prep-add", L("Uygulama ekle", "Add application"), "folder", "compact quiet", autoPrepPending)}</div>
    <p class="muted" role="status">${e(autoPrep.status.app ?? "")} ${autoPrep.status.reason === "prepared" ? `${L("Okunan", "Read")}: ${fmtBytes(autoPrep.status.bytes ?? 0)}` : autoPrep.status.reason === "not_hdd" ? L("HDD doğrulanmadı; atlandı.", "Not a confirmed HDD; skipped.") : autoPrep.status.reason === "busy" ? L("Disk veya RAM uygun değil.", "Drive or memory unavailable.") : autoPrep.status.reason === "none" ? L("Desteklenen kurulum bulunamadı.", "No supported installation found.") : autoPrep.status.reason === "no_hdd_app" ? L("HDD’de uygun uygulama bulunamadı.", "No eligible app found on an HDD.") : autoPrep.status.reason === "learning" ? L("Seçim için desteklenen bir uygulamayı kullanman bekleniyor.", "Waiting for you to use a supported app.") : autoPrep.status.reason === "in_use" ? L("Seçildi. Kullandığın sırada hazırlık yapılmaz.", "Selected. Preparation waits while you use it.") : autoPrep.status.reason === "cooldown" ? L("Seçildi. Sonraki hazırlık bekleniyor.", "Selected. Waiting for the next preparation.") : L("Hazırlık bekleniyor.", "Waiting to prepare.")}</p>` : ""}
    <div class="setting-row"><span>${icon("folder")}<span><strong>${L("Hafif klasör penceresi", "Lightweight folder window")}</strong><small>${state.admin ? L("Klasör açmak için Sentinel’i standart kullanıcı olarak başlat.", "Start Sentinel as a standard user to open a folder.") : L("Seçtiğin yerel klasörü ayrı bir pencerede gösterir.", "Browse a local folder in a separate window.")}</small></span></span>${button("quick-folder", L("Klasörü hızlı aç", "Open folder"), "folder", "compact quiet", blocked || state.admin)}</div>
    <div class="setting-row"><span>${icon("bolt")}<span><strong>${L("Yerel dosyaları hazırla", "Prepare local files")}</strong><small>${L("Disk boşken seçtiğin dosyaları önceden okur. Toplam sınır 16 MiB; kalan sınıra sığmayan dosyalar atlanır.", "Pre-read selected files when the drive is idle. Files that do not fit the remaining 16 MiB budget are skipped.")}</small></span></span>${button("quick-files", L("Dosyaları seç", "Select files"), "folder", "compact quiet", blocked)}</div>
    <p class="muted" role="status">${quickOpenPending ? L("Seçim bekleniyor veya işleniyor…", "Waiting for selection or processing…") : r ? `${L("Hazırlanan dosya", "Files prepared")}: ${r.files} · ${fmtBytes(r.bytes)} · ${L("Atlanan", "Skipped")}: ${r.skipped}${r.unavailable ? ` · ${L("Disk veya RAM uygun değil", "Drive or memory unavailable")}: ${r.unavailable}` : ""}` : L("Dosyalar değiştirilmez. Arka planda tarama yapılmaz.", "Files are not modified. No background scan runs.")}</p>
  </article>`;
}

export function toolCard(
  ico: string,
  title: string,
  detail: string,
  action: string,
  label: string,
  disabled: boolean,
): string {
  return `<article class="card tool-card"><div class="tool-icon">${icon(ico)}</div><h2>${title}</h2><p>${detail}</p>${button(action, label, "arrow", "quiet", disabled)}</article>`;
}

export function toolsView(props: ToolsViewProps): string {
  const {
    disk: d,
    state,
    pending,
    quickOpenPending,
    lastPrepared,
    autoPrep,
    autoPrepPending,
    updateStatus,
    portableEdition,
  } = props;
  const lang = getLang();
  const live = canMaintain(state, d) && !pending;
  const autostart = !!state?.windows?.system_tuning?.autostart_enabled;
  const healthMode = state?.health_mode === "strict" ? "strict" : "default";
  const autoUpdateOn = state?.auto_check_updates !== false;
  const writeReason = writeDisabledReasonFor(d, state);
  const updateMsg = updateStatus
    ? translateUpdateMessage(updateStatus, lang)
    : autoUpdateOn
      ? L(
          `Yüklü sürüm v${state?.version ?? "1.13.0"} · canlı modda açılışta yeni sürümler kontrol edilir.`,
          `Installed v${state?.version ?? "1.13.0"} · checks for new releases once on launch in live mode.`,
          lang,
        )
      : L(
          `Yüklü sürüm v${state?.version ?? "1.13.0"} · otomatik denetim kapalı (yalnız elle kontrol).`,
          `Installed v${state?.version ?? "1.13.0"} · automatic checks off (manual check only).`,
          lang,
        );
  return `${heading(d, L("BAKIM & AYARLAR", "TOOLS & SETTINGS", lang), L("Bakım araçları ve uygulama ayarları", "Maintenance tools & preferences", lang), L("Her işlem başlamadan önce onay ister.", "Every write or firmware command prompts for confirmation before running.", lang), "", state?.updated_at)}
    <div class="scope-note">${icon("shield")}<div><strong>${L("Yedeğiniz her zaman ilk adım.", "Keep backups first.", lang)}</strong> ${L("SMART testleri ve dosya sistemi kontrolleri fiziksel hasarı iyileştirme garantisi vermez.", "Hardware self-tests and filesystem scans help diagnose drives but cannot fix failing flash or platters.", lang)}</div></div>
    ${quickOpenCard({ state, quickOpenPending, lastPrepared, autoPrep, autoPrepPending })}
    <div class="tool-grid">${toolCard("smart", L("SMART günlükleri", "SMART device logs", lang), L("Aygıtın kaydettiği hata ve dahili test sonuçlarını okuyun. Test başlatmaz.", "Inspect hardware error & self-test logs read-only without starting a new test.", lang), "logs", L("Günlükleri oku", "Read logs", lang), pending)}${toolCard("activity", L("Kısa dahili test", "Short self-test", lang), L("Disk firmware’inin desteklediği kısa öz testi başlatır. İlerleme ve sonuç günlükte izlenir.", "Triggers the firmware short self-test (typically 1–2 min). Results appear in logs.", lang), "short_test", L("Kısa testi başlat", "Run short test", lang), !live || !state?.admin || !d.capabilities.self_test)}${toolCard("clock", L("Uzun dahili test", "Extended self-test", lang), L("Kapsamlı firmware öz testi. İş yükünü etkileyebilir ve uzun sürebilir.", "Runs a full surface firmware self-test. May affect I/O throughput while active.", lang), "long_test", L("Uzun testi başlat", "Run extended test", lang), !live || !state?.admin || !d.capabilities.self_test)}${toolCard("refresh", "SSD ReTrim", L("Windows’a boş blokları yeniden bildirmesini söyler. Seçilen NTFS / ReFS bölümü doğrulanır.", "Asks Windows to re-trim free blocks on the selected NTFS / ReFS volume.", lang), "retrim", L("ReTrim iste", "Run ReTrim", lang), !live || !state?.admin || d.type === "HDD" || !canStart(state, d))}</div>
    <article class="card settings-card"><div class="section-title"><div><h2>${L("Uygulama tercihleri", "Application preferences", lang)}</h2><p>${L("Windows masaüstü entegrasyonu ve hesaplama ayarları", "Desktop integration, language, and health calculation settings", lang)}</p></div>${pill("RUST + TAURI 2", "ok")}</div>
      <div class="setting-row"><span>${icon("folder")}<span><strong>${L("Depolama modu", "Storage mode", lang)}</strong><small>${state?.portable ? L("Tüm veriler uygulamanın yanındaki .\\data klasöründe tutulur; %LOCALAPPDATA% kullanılmaz.", "All data stays in the .\\data folder next to the app; nothing is written to %LOCALAPPDATA%.", lang) : L("Veriler %LOCALAPPDATA% altında tutulur (standart kurulum).", "Data is stored under %LOCALAPPDATA% (standard install).", lang)}</small></span></span><div class="inline-actions">${pill(state?.portable ? L("Taşınabilir (Portable)", "Portable", lang) : L("Standart kurulum", "Standard install", lang), state?.portable ? "ok" : "")}${state?.portable && state?.data_dir ? `<code class="mono">${e(state.data_dir)}</code>` : ""}</div></div>
      <div class="setting-row"><span>${icon("settings")}<span><strong>${L("Uygulama dili", "Application language", lang)}</strong><small>${L("Arayüz ve sistem tepsisi bildirim dili (TR / EN).", "UI and system tray notification language (TR / EN).", lang)}</small></span></span><select id="language-setting" aria-label="${L("Uygulama dili", "Application language", lang)}"><option value="tr" ${lang === "tr" ? "selected" : ""}>Türkçe (TR)</option><option value="en" ${lang === "en" ? "selected" : ""}>English (EN)</option></select></div>
      <label class="setting-row"><span>${icon("disk")}<span><strong>${L("Kapatınca sistem tepsisine küçült", "Minimize to tray on close", lang)}</strong><small>${L("İzleme arka planda devam eder. Tam çıkış için tepsi menüsünü kullanın.", "Background SMART & temperature monitoring stays active; use tray menu to quit.", lang)}</small></span></span><input type="checkbox" role="switch" id="minimise-setting" ${state?.minimise_to_tray ? "checked" : ""}></label>
      <label class="setting-row"><span>${icon("bolt")}<span><strong>${L("Windows açılışında tepside başlat", "Launch minimized on Windows startup", lang)}</strong><small>${state?.portable ? L("Oturum açılışında bu taşınabilir kopyayı sistem tepsisinde başlatır (HKCU\\Run); klasörü taşırsanız anahtarı yeniden açıp kapatın.", "Starts this portable copy in the system tray at login via HKCU\\Run; toggle it again if you move the folder.", lang) : L("Oturum açılışında sessizce sistem tepsisinde başlar (HKCU\\Run).", "Starts silently in the system tray at login via HKCU\\Run.", lang)}</small></span></span><input type="checkbox" role="switch" id="autostart-setting" ${autostart ? "checked" : ""} ${state?.source !== "live" || state?.stale || pending ? "disabled" : ""}></label>
      <div class="setting-row"><span>${icon("shield")}<span><strong>${L("Sağlık hesaplama modu", "Health calculation mode", lang)}</strong><small>${L("Sıkı modda HDD/SATA hata sayaçları daha yüksek ağırlık ve kuyruk cezası alır.", "Strict mode applies heavier penalties to ATA/SATA sector reallocate & pending error counters.", lang)}</small></span></span><select id="health-mode-setting" aria-label="${L("Sağlık hesaplama modu", "Health calculation mode", lang)}"><option value="default" ${healthMode === "default" ? "selected" : ""}>${L("Varsayılan (Standart)", "Default (Standard)", lang)}</option><option value="strict" ${healthMode === "strict" ? "selected" : ""}>${L("Sıkı Mod (Erken Uyarı)", "Strict Mode (Early Warning)", lang)}</option></select></div>
      <label class="setting-row"><span>${icon("lock")}<span><strong>${L("Salt-okunur koruma kilidi (Write Guard)", "Read-Only Guard (Write Protection)", lang)}</strong><small>${L("Etkin olduğunda disklere yazan hız testi, onarım, optimize ve taşıma işlemleri Rust çekirdeğinde engellenir.", "When enabled, mutating operations (benchmarks, repairs, tuning, tiering) are blocked at the Rust core boundary.", lang)}</small></span></span><input type="checkbox" role="switch" id="write-guard-setting" ${isWriteLocked(state) ? "checked" : ""} ${state?.source !== "live" || pending ? "disabled" : ""}></label>
      <div class="setting-row"><span>${icon("temperature")}<span><strong>${L("Yüksek sıcaklık uyarısı", "Thermal alert threshold", lang)}</strong><small>${L("55 °C’de tek bildirim; 50 °C’ye düşünce yeniden etkinleşir.", "Single notification at 55 °C with hysteresis reset below 50 °C.", lang)}</small></span></span>${pill(state?.source === "replay" ? L("Kayıt modunda kapalı", "Off in replay", lang) : L("Etkin", "Active", lang), state?.source === "replay" ? "" : "ok")}</div>
      <div class="setting-row"><span>${icon("lock")}<span><strong>${L("Çalışma yetkisi", "Privilege level", lang)}</strong><small>${L("Bakım ve optimizasyon işlemleri için yönetici olarak açmak gerekir.", "Raw SMART I/O, benchmarks, and tuning require administrator elevation.", lang)}</small></span></span><div class="inline-actions">${pill(state?.admin ? L("Yönetici", "Administrator", lang) : L("Standart kullanıcı", "Standard user", lang))}${!state?.admin && state?.source === "live" ? button("elevate", L("Yönetici olarak aç", "Run as Admin"), "lock", "compact quiet", pending) : ""}</div></div>
      <label class="setting-row"><span>${icon("refresh")}<span><strong>${L("Açılışta otomatik güncelleme denetimi", "Check for updates automatically on startup", lang)}</strong><small>${L("Canlı modda açılışta GitHub Releases bir kez kontrol edilir; indirme ve kurulum her zaman SHA-256 ve onayınızla başlar.", "Checks GitHub Releases once on launch in live mode; download and install always require SHA-256 verification and your confirmation.", lang)}</small></span></span><input type="checkbox" role="switch" id="auto-update-setting" ${autoUpdateOn ? "checked" : ""} ${pending ? "disabled" : ""}></label>
      <div class="setting-row"><span>${icon("info")}<span><strong>${L("Sürüm ve güncelleme", "Version &amp; updates", lang)}</strong><small>${e(updateMsg)}</small></span></span><div class="inline-actions">${updateStatus?.status === "up_to_date" && updateStatus.url ? button("open-release", L("GitHub Sürümleri", "GitHub Releases", lang), "arrow", "compact quiet", pending) : ""}${button("check-updates", L("Güncellemeleri kontrol et", "Check for updates", lang), "refresh", "compact quiet", pending)}</div></div>
      ${
        updateStatus?.status === "update_available"
          ? `<div class="update-panel" role="region" aria-label="${L("Yeni sürüm bilgisi", "Update details", lang)}">
               <div class="update-panel-head">
                 <div class="inline-actions">${icon("info")}<strong>${L(`Yeni sürüm hazır: ${e(updateStatus.latest ?? "")}`, `New release available: ${e(updateStatus.latest ?? "")}`, lang)}</strong>${updateStatus.asset_size ? pill(fmtBytes(updateStatus.asset_size), "ok") : ""}</div>
                 <div class="inline-actions">
                   ${updateStatus.download_url && updateStatus.asset_name ? button("install-update", portableEdition ? L("Taşınabilir .zip İndir (SHA-256)", "Download Portable .zip (SHA-256)", lang) : L("İndir ve Güncelle (SHA-256)", "Download &amp; Update (SHA-256)", lang), "export", "compact primary", pending) : ""}
                   ${updateStatus.url ? button("open-release", L("GitHub Sürüm Notları", "Release Notes", lang), "arrow", "compact quiet", pending) : ""}
                 </div>
               </div>
               ${updateStatus.notes ? `<p class="update-notes">${e(updateStatus.notes)}</p>` : ""}
             </div>`
          : ""
      }
    </article><div class="maintenance-footer">${button("abort_test", L("Dahili testi durdur", "Abort self-test", lang), "stop", "quiet", !live || !state?.admin || !d.capabilities.self_test)}<p>${e(writeReason || L("Dahili testler uygulama dışında disk firmware’inde sürer; sonuç için günlükleri kontrol edin.", "Firmware self-tests continue inside the drive even if you close this screen; check SMART logs for completion.", lang))}</p></div>`;
}
