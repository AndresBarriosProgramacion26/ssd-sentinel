import { icon } from "../icons.ts";
import {
  L,
  getLang,
  localeTag,
  translateBackendError,
  translateDiskType,
  translateJobPhase,
  type Lang,
} from "../i18n.ts";
import {
  bytes,
  canStart,
  escape as e,
  format as f,
  isWriteLocked,
  mappingDisabledReason,
} from "../ui.ts";
import type { AppState, Block, Disk, Job, OptimizationRecord, Volume } from "../types";

export const fmt = (v: unknown, digits = 0) => f(v, digits, getLang());
export const fmtBytes = (v: unknown) => bytes(v, getLang());

const dateOptions: Intl.DateTimeFormatOptions = {
  day: "2-digit",
  month: "short",
  hour: "2-digit",
  minute: "2-digit",
};
export const createDateFormatter = (lang: Lang) =>
  new Intl.DateTimeFormat(localeTag(lang), dateOptions);

export const date = (
  v: string | null | undefined,
  formatter?: Intl.DateTimeFormat,
) => {
  if (!v) return L("Henüz okunmadı", "Not read yet");
  const parsed = new Date(v);
  if (Number.isNaN(parsed.getTime())) return L("Henüz okunmadı", "Not read yet");
  return formatter
    ? formatter.format(parsed)
    : parsed.toLocaleString(localeTag(getLang()), dateOptions);
};

export const recoverySourceLabel = (src: string, lang: Lang): string =>
  (
    {
      vss_shadow: L("Gölge kopya (VSS)", "VSS shadow copy", lang),
      installer_cache: L("Kurulum önbelleği", "Installer cache", lang),
      recycle_bin: L("Geri Dönüşüm Kutusu", "Recycle Bin", lang),
      mft_resident: L("Dosya tablosu ($MFT)", "File table ($MFT)", lang),
      mft_nonresident: L("Dosya kümeleri ($MFT)", "File clusters ($MFT)", lang),
      usn_journal: L("Silinme günlüğü ($UsnJrnl)", "Deletion journal ($UsnJrnl)", lang),
      indx_slack: L("Klasör kaydı ($I30)", "Directory record ($I30)", lang),
      carved: L("Derin tarama", "Deep scan", lang),
    } as Record<string, string>
  )[src] ?? src;

export const active = (job: Job | null | undefined) =>
  !!job && ["preparing", "running", "cancelling"].includes(job.status);

export const pill = (label: string, type = "") =>
  `<span class="pill ${e(type)}">${e(label)}</span>`;

export const statusText = (s: string) =>
  ({
    ok: L("Normal", "Normal"),
    warning: L("İnceleme önerilir", "Attention advised"),
    critical: L("Kritik", "Critical"),
    unknown: L("Bilinmiyor", "Unknown"),
    completed: L("Tamamlandı", "Completed"),
    cancelled: L("İptal edildi", "Cancelled"),
    failed: L("Tamamlanamadı", "Failed"),
    running: L("Çalışıyor", "Running"),
    preparing: L("Hazırlanıyor", "Preparing"),
    cancelling: L("Durduruluyor", "Stopping"),
  })[s] ?? s;

export const button = (
  action: string,
  title: string,
  ico: string,
  cls = "",
  disabled = false,
) =>
  `<button type="button" data-action="${e(action)}" class="button ${e(cls)}" ${disabled ? "disabled" : ""}>${icon(ico)}<span>${title}</span></button>`;

export function optRecordFor(state: AppState | null, key: string): OptimizationRecord | undefined {
  return state?.optimizations?.find((o) => o.key === key);
}

export function optBtn(
  action: string,
  target: string,
  value: string,
  label: string,
  disabled: boolean,
  cls = "quiet",
): string {
  return `<button type="button" class="button compact ${e(cls)}" data-opt-action="${e(action)}" data-opt-target="${e(target)}" data-opt-value="${e(value)}" ${disabled ? "disabled" : ""}>${e(label)}</button>`;
}

export const empty = (title: string, detail: string, ico = "info") =>
  `<div class="empty-state">${icon(ico)}<h3>${e(title)}</h3><p>${e(detail)}</p></div>`;

export function chart(
  points: (number | null)[],
  colour = "var(--accent)",
  label = L("Ölçüm geçmişi", "Measurement history"),
): string {
  const known = points.flatMap((v, i) =>
    v === null || !Number.isFinite(v) ? [] : [{ v, i }],
  );
  if (!known.length)
    return `<div class="chart-empty">${L("Henüz ölçüm yok", "No measurements yet")}</div>`;
  const min = Math.min(...known.map((p) => p.v)),
    max = Math.max(...known.map((p) => p.v));
  const y = (v: number) => 90 - ((v - min) / Math.max(1, max - min)) * 65;
  const x = (i: number) => 12 + (i / Math.max(1, points.length - 1)) * 576;
  const commands: string[] = [];
  const markers: string[] = [];
  known.forEach(({ v, i }, k) => {
    const connected = known[k - 1]?.i === i - 1;
    const cx = x(i), cy = y(v);
    commands.push(`${connected ? "L" : "M"}${cx.toFixed(1)},${cy.toFixed(1)}`);
    if (!connected && known[k + 1]?.i !== i + 1)
      markers.push(`<circle cx="${cx}" cy="${cy}" r="3" fill="${e(colour)}"/>`);
  });
  return `<svg class="line-chart" viewBox="0 0 600 110" preserveAspectRatio="none" role="img" aria-label="${e(label)}"><path d="M0 25h600M0 55h600M0 90h600" class="chart-grid"/><path d="${commands.join(" ")}" stroke="${e(colour)}" stroke-width="2.5" fill="none" vector-effect="non-scaling-stroke"/>${markers.join("")}</svg>`;
}

export function heading(
  d: Disk,
  kicker: string,
  title: string,
  subtitle: string,
  extra = "",
  updatedAt?: string | null,
): string {
  const typeLabel = translateDiskType(d.type, getLang());
  return `<div class="page-heading"><div><div class="eyebrow">${e(kicker)}</div><h1>${e(title)}</h1><p>${e(subtitle)}</p></div><div class="heading-meta">${extra || `${pill(typeLabel)}<span>${icon("clock")}${date(updatedAt)}</span>`}</div></div>`;
}

export function selectedVolumeFor(d: Disk, currentLetter: string): Volume | null {
  const l = currentLetter || d.volumes[0]?.letter || "";
  return d.volumes.find((v) => v.letter === l) ?? null;
}

/** Mirrors `jobs::auto_budget_mib` so the UI can explain what the core will pick. */
export function autoSurfaceMibFor(mode: string, d: Disk, currentLetter: string): number {
  const free = selectedVolumeFor(d, currentLetter)?.free_bytes ?? null;
  const isHdd = d.type.includes("HDD");
  const wanted = ["physical_scan", "magnetic_refresh", "bad_zone_isolate"].includes(mode)
    ? 256
    : mode === "data_refresh" && !isHdd
      ? 256
      : 1024;
  const writes = ["data_refresh", "magnetic_refresh", "bad_zone_isolate"].includes(mode);
  return writes && free != null
    ? Math.max(64, Math.min(wanted, Math.floor(free / 10 / 1048576)))
    : wanted;
}

export function durationText(minutes: number): string {
  const lang = getLang();
  if (!Number.isFinite(minutes) || minutes < 0) {
    return L("Bilinmiyor", "Unknown", lang);
  }
  if (minutes < 1) return L("1 dakikadan az", "Under 1 min", lang);
  if (minutes < 60) return `~${Math.round(minutes)} ${L("dk", "min", lang)}`;
  const hrs = (minutes / 60).toFixed(1);
  return lang === "en" ? `~${hrs} hrs` : `~${hrs.replace(".", ",")} saat`;
}

/** Sequential full-surface read speed assumptions (1 MiB unbuffered, QD1). */
export function fullScanEstimate(d: Disk): string {
  const cap = Number(d.metrics.capacity_bytes) || 0;
  if (!cap) return L("Diskin tamamı baştan sona okunur.", "Reads the entire drive sequentially.");
  const isHdd = d.type.includes("HDD");
  const nvme = /nvme/i.test(`${d.type} ${d.interface ?? ""}`);
  const mbps = isHdd ? 140 : nvme ? 1500 : 480;
  return L(
    `Diskin tamamı (${fmtBytes(cap)}) baştan sona sektör sektör okunur · tahmini ${durationText(cap / 1e6 / mbps / 60)}. Yazma yapmaz, istediğiniz an durdurabilirsiniz.`,
    `Reads the entire drive (${fmtBytes(cap)}) sector by sector · est. ${durationText(cap / 1e6 / mbps / 60)}. Read-only; stop anytime.`,
  );
}

export function deepRecoveryEstimateFor(d: Disk, currentLetter: string): string {
  const free = selectedVolumeFor(d, currentLetter)?.free_bytes;
  if (!free) return L("Boş alan dosya imzalarına göre taranır.", "Scans unallocated space for file signatures.");
  const scanBytes = Math.min(free, 512 * 1024 ** 3);
  const isHdd = d.type.includes("HDD");
  const nvme = /nvme/i.test(`${d.type} ${d.interface ?? ""}`);
  const mbps = isHdd ? 120 : nvme ? 900 : 400;
  return L(
    `En fazla ${fmtBytes(scanBytes)} boş alan taranır · tahmini ${durationText(scanBytes / 1e6 / mbps / 60)}`,
    `Scans up to ${fmtBytes(scanBytes)} of unallocated space · est. ${durationText(scanBytes / 1e6 / mbps / 60)}`,
  );
}

export function fmtVolume(v?: string | null): string {
  const s = (v ?? "").trim();
  if (!s) return "";
  return s.startsWith("/") ? s : `${s.replace(/:$/, "")}:`;
}

export function metricCard(
  label: string,
  value: string,
  detail: string,
  ico: string,
): string {
  return `<article class="card metric-card"><div class="metric-label">${icon(ico)}${label}</div><strong class="metric-value">${value}</strong><p>${detail}</p></article>`;
}

export function options(
  id: string,
  label: string,
  entries: [string | number, string][],
  value: string | number,
  extraAttrs = "",
): string {
  return `<label class="form-field"><span>${e(label)}</span><select id="${e(id)}" ${extraAttrs}>${entries.map(([k, v]) => `<option value="${e(k)}" ${String(k) === String(value) ? "selected" : ""}>${e(v)}</option>`).join("")}</select></label>`;
}

export function volumeSelectFor(
  d: Disk,
  currentLetter: string,
  id = "target-volume",
  label = L("Hedef bölüm", "Target volume"),
  extraAttrs = "",
): string {
  return options(
    id,
    label,
    d.volumes.length
      ? d.volumes.map((v) => [
          v.letter,
          `${fmtVolume(v.letter)} ${v.label || L("Yerel Disk", "Local Disk")} · ${fmtBytes(v.free_bytes)} ${L("boş", "free")}`,
        ])
      : [["", L("Eşleşen bölüm yok", "No mapped volume")]],
    currentLetter,
    extraAttrs,
  );
}

export function clampPercent(v: unknown): number {
  const n = Number(v);
  return Number.isFinite(n) ? Math.max(0, Math.min(100, Math.round(n))) : 0;
}

export function jobProgress(job: Job | null): string {
  if (!job) return "";
  const pct = clampPercent(job.progress);
  return `<div class="job-progress ${e(job.status)}"><div><span>${active(job) ? '<i class="live-dot"></i>' : icon(job.status === "completed" ? "check" : "info")}<strong>${e(statusText(job.status))}</strong></span><b>${pct}%</b></div><progress max="100" value="${pct}" aria-label="${L("İş ilerlemesi", "Job progress")}"></progress><p>${e(translateJobPhase(job.phase, getLang()))}</p>${job.error ? `<p class="error-text">${e(translateBackendError(job.error, getLang()))}</p>` : ""}${job.cleanup_error ? `<p class="error-text">${e(translateBackendError(job.cleanup_error, getLang()))}</p>` : ""}</div>`;
}

export function disabledReasonFor(d: Disk, state: AppState | null): string {
  if (state?.source === "replay")
    return L("Kayıt modundasınız. Canlı disk işlemleri kapalı.", "Snapshot replay active. Live disk actions are disabled.");
  if (state?.stale)
    return L("Disk bilgisi güncel değil. Önce SMART verilerini yenileyin.", "Telemetry is stale. Refresh SMART data first.");
  if (state?.busy)
    return L("Başka bir okuma / disk işlemi sürüyor.", "Another read or disk operation is in progress.");
  if (d.read_incomplete)
    return L("Bu disk için SMART okuma tamamlanamadı (yönetici izni veya denetleyici erişimi gerekli).", "SMART read for this disk was incomplete (administrator rights or controller access required).");
  if (!canStart(state, d))
    return mappingDisabledReason(state, d, getLang());
  return "";
}

export function writeDisabledReasonFor(d: Disk, state: AppState | null): string {
  const base = disabledReasonFor(d, state);
  if (base) return base;
  if (isWriteLocked(state)) {
    return L(
      "Salt-okunur koruma etkin. Yazma işlemi için üst çubuktan kilidi açın.",
      "Read-Only Guard is active. Unlock write mode in the top bar first.",
    );
  }
  return "";
}

export const blockStatus = (b: Block) =>
  ({
    fast: L("Hızlı", "Fast"),
    normal: L("Normal", "Normal"),
    slow: L("Yavaş", "Slow"),
    warning: L("Gecikmeli", "Delayed"),
    bad: L("Okuma hatası", "Read error"),
  })[b.status] ?? L("Ölçülmedi", "Pending");

export function jobHistory(jobs: Job[], kind: string): string {
  const lang = getLang();
  return `<article class="card saved-jobs"><div class="section-title"><div><h2>${kind === "benchmark" ? L("Önceki hız testleri", "Previous benchmarks", lang) : L("Önceki doğrulamalar", "Previous surface scans", lang)}</h2><p>${L("Son 20 yerel sonuç", "Latest 20 local runs", lang)}</p></div>${button(`export-${kind}`, L("Dışa aktar", "Export", lang), "export", "compact", !jobs.length)}</div>${jobs.length ? `<div class="table-wrap"><table><thead><tr><th>${L("Tarih", "Date", lang)}</th><th>${L("Hedef", "Target", lang)}</th><th>${L("Durum", "Status", lang)}</th><th>${L("Mod", "Mode", lang)}</th><th></th></tr></thead><tbody>${jobs.map((j) => `<tr><td>${date(j.started_at)}</td><td>${e(fmtVolume(j.letter))} · ${e(j.model)}</td><td>${pill(statusText(j.status), j.status === "completed" ? "ok" : j.status === "failed" ? "warning" : "")}</td><td>${j.options?.profile === "slc" ? `SLC · ${e(j.options.write_budget_gib)} GiB` : e(j.options?.mode)}</td><td><button class="text-button" data-view-job="${e(j.id)}" data-kind="${e(kind)}">${L("İncele", "Inspect", lang)} ${icon("arrow")}</button></td></tr>`).join("")}</tbody></table></div>` : `<div class="inline-empty">${icon("history")}${L("Henüz kaydedilmiş bir test yok.", "No recorded runs yet.", lang)}</div>`}</article>`;
}
