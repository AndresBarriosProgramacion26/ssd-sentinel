import { icon } from "../icons.ts";
import {
  L,
  getLang,
  translateBackendError,
  translateBlockText,
  translateDiagnosis,
  translatePinpointLabel,
  translateScopeOrAdvice,
} from "../i18n.ts";
import type {
  AppState,
  Disk,
  Job,
  OptimizationRecord,
  PinpointRepairRow,
  RepairSummary,
  SurfaceCheckpoint,
  SurfaceDiagnosis,
  SurfaceTarget,
} from "../types";
import {
  canMaintain,
  canStart,
  checkpointProgress,
  computeSurfaceStepper,
  escape as e,
  isWriteLocked,
} from "../ui.ts";
import {
  active,
  autoSurfaceMibFor,
  blockStatus,
  button,
  chart,
  date,
  disabledReasonFor,
  fmt,
  fmtBytes,
  fullScanEstimate,
  heading,
  jobHistory,
  jobProgress,
  optBtn,
  optRecordFor,
  pill,
  volumeSelectFor,
  writeDisabledReasonFor,
} from "./helpers.ts";

export interface SurfaceViewProps {
  disk: Disk;
  state: AppState | null;
  letter: string;
  job: Job | null;
  surfaceHistory: Job[];
  surfaceCheckpoint: SurfaceCheckpoint | null;
  blockIndex: number;
  scan: { mode: string; size_mib: number | "auto" };
  pending: boolean;
}

export const isPinpointEngine = (engine: unknown): boolean =>
  typeof engine === "string" && engine.startsWith("pinpoint");

export function diagnosisCard(
  diag: SurfaceDiagnosis,
  d: Disk,
  rs: RepairSummary | undefined,
  fullScanJob: Job | null,
  state: AppState | null,
  pending: boolean,
): string {
  const lang = getLang();
  const isHdd = d.type.includes("HDD");
  const tDiag = translateDiagnosis(diag, isHdd, lang);
  const v = diag.verdict;
  const pillCls = v === "healthy" ? "ok" : v === "failing" ? "critical" : "warning";
  const pillText =
    (
      {
        healthy: L("Temiz", "Healthy", lang),
        attention: L("Dikkat", "Attention", lang),
        repairable: L("Onarılabilir", "Repairable", lang),
        failing: L("Kritik", "Critical", lang),
      } as Record<string, string>
    )[v] ?? L("Durum", "Status", lang);
  const cardCls = `verdict-${["healthy", "attention", "repairable", "failing"].includes(v) ? v : "attention"}`;
  const medianMs = rs?.median_chunk_ms ?? fullScanJob?.repair_summary?.median_chunk_ms ?? null;
  const slowThr = rs?.slow_threshold_ms ?? fullScanJob?.repair_summary?.slow_threshold_ms ?? null;
  const recMode = diag.recommended_mode;
  const ctaLabel =
    recMode === "bad_zone_isolate"
      ? L("Önerilen: Ölü Bölgeleri Kapat", "Recommended: Isolate Dead Zones", lang)
      : isHdd
        ? L("Önerilen: Nokta Atışı Onar & Hızlandır", "Recommended: Pinpoint Repair & Refresh", lang)
        : L("Önerilen: Yavaş Bölgeleri Tazele", "Recommended: Refresh Slow Regions", lang);

  return `<div class="ai-diagnosis-card ${cardCls}">
    <div class="ai-diag-head">
      <div class="inline-actions"><span class="eyebrow">${L("YÜZEY TEŞHİS MOTORU", "SMART SURFACE DIAGNOSIS", lang)}</span>${pill(pillText, pillCls)}</div>
      <span class="diag-score">${fmt(diag.score)}<span>/100</span></span>
    </div>
    <h3>${e(tDiag.title)}</h3>
    <p>${e(tDiag.advice)}</p>
    <div class="diag-counts">
      <div><span>${L("Okunamayan", "Unreadable", lang)}</span><strong>${fmt(diag.unreadable)}</strong></div>
      <div><span>${L("Zayıf sektör", "Weak sectors", lang)}</span><strong>${fmt(diag.weak)}</strong></div>
      <div><span>${L("Yavaş bölge", "Slow regions", lang)}</span><strong>${fmt(diag.slow)}</strong></div>
      <div><span>${L("Ölü bölge", "Dead zones", lang)}</span><strong>${fmt(diag.dead_zones)}</strong></div>
    </div>
    ${
      medianMs != null || tDiag.engine
        ? `<p class="diag-engine">${icon("cpu")}${medianMs != null ? L(`Uyarlanabilir eşik: medyan ${fmt(medianMs, 2)} ms${slowThr != null ? ` · yavaş sınırı ${fmt(slowThr, 1)} ms` : ""}`, `Adaptive threshold: median ${fmt(medianMs, 2)} ms${slowThr != null ? ` · slow threshold ${fmt(slowThr, 1)} ms` : ""}`, lang) : ""}${medianMs != null && tDiag.engine ? " · " : ""}${tDiag.engine ? e(tDiag.engine) : ""}</p>`
        : ""
    }
    ${
      recMode
        ? `<div class="ai-diag-cta"><button type="button" class="button primary" data-recommended-surface="${e(recMode)}" ${!canStart(state, d) || pending || !state?.admin || isWriteLocked(state) ? "disabled" : ""}>${icon("bolt")}<span>${e(ctaLabel)}</span></button></div>`
        : ""
    }
  </div>`;
}

export function pinpointAffectedText(r: PinpointRepairRow): string {
  const lang = getLang();
  const parts: string[] = [];
  if (r.moved_files?.length) {
    const extra =
      (r.moved_count ?? r.moved_files.length) > r.moved_files.length
        ? ` (+${(r.moved_count ?? 0) - r.moved_files.length})`
        : "";
    parts.push(`${L("Taşındı", "Moved", lang)}: ${r.moved_files.join(", ")}${extra}`);
  }
  if (r.lost_files?.length) parts.push(`${L("Kayıp", "Lost", lang)}: ${r.lost_files.join(", ")}`);
  if (r.system_files?.length) parts.push(`${L("Sistem", "System", lang)}: ${r.system_files.join(", ")}`);
  if (r.blocked?.length) parts.push(`${L("Kilitli", "Locked", lang)}: ${r.blocked.join(", ")}`);
  if (r.dead_errors?.length) parts.push(translateBackendError(r.dead_errors[0], lang));
  return parts.length ? parts.join(" · ") : L("Boş alan", "Unallocated space", lang);
}

export function pinpointSummaryCard(
  rs: RepairSummary,
  d: Disk,
  isHdd: boolean,
  selectedVol: string,
  volReady: boolean,
  qRec: OptimizationRecord | undefined,
): string {
  const lang = getLang();
  const zbr = rs.zbr_profile;
  const spd = rs.speed;
  const hasSpeed =
    !!spd && spd.measured > 0 && spd.before_avg_ms != null && spd.after_avg_ms != null;
  const gain =
    hasSpeed && spd!.before_avg_ms! > 0 && spd!.after_avg_ms! < spd!.before_avg_ms!
      ? Math.round(((spd!.before_avg_ms! - spd!.after_avg_ms!) / spd!.before_avg_ms!) * 100)
      : 0;
  const repairs = rs.repairs ?? [];
  const rows = repairs.slice(0, 50);
  const badge = rs.recovered_pending
    ? pill(L(`${rs.recovered_pending} bekleyen sektör onarıldı`, `${rs.recovered_pending} pending sectors healed`, lang), "ok")
    : rs.isolated_clusters
      ? pill(L(`${rs.isolated_clusters} küme kapatıldı`, `${rs.isolated_clusters} clusters isolated`, lang), "warning")
      : rs.healed
        ? pill(L(`${rs.healed} bölge onarıldı`, `${rs.healed} zones repaired`, lang), "ok")
        : rs.relocated_files
          ? pill(L(`${rs.relocated_files} dosya taşındı`, `${rs.relocated_files} files moved`, lang), "ok")
          : "";

  return `<div class="heal-summary pinpoint-summary">
    <div class="section-title"><div><h3>${L("Nokta atışı onarım sonucu", "Pinpoint repair summary", lang)}</h3><p>${e(rs.scope ? translateScopeOrAdvice(rs.scope, lang) : L("Tarama haritası üzerinden nokta atışı onarım özeti", "Pinpoint repair summary from scan target map", lang))}</p></div>${badge}</div>
    ${
      hasSpeed
        ? `<div class="pinpoint-speed">
             <div><span>${L(`Ortalama okuma gecikmesi (${spd!.measured} bölge)`, `Avg read latency (${spd!.measured} zones)`, lang)}</span><strong>${L("Önce", "Before", lang)}: ${fmt(spd!.before_avg_ms, 1)} ms → ${L("Sonra", "After", lang)}: ${fmt(spd!.after_avg_ms, 1)} ms</strong></div>
             ${gain > 0 ? pill(L(`%${gain} daha hızlı`, `${gain}% faster`, lang), "ok") : pill(L("Ölçüm doğrulandı", "Verified", lang))}
           </div>`
        : ""
    }
    <div class="heal-stat-grid">
      <div><span>${L("Onarılan bölge", "Zones repaired", lang)}</span><strong>${fmt(rs.healed ?? 0)}</strong></div>
      <div><span>${L("Taşınan dosya", "Files relocated", lang)}</span><strong>${fmt(rs.relocated_files ?? 0)} · ${fmtBytes(rs.relocated_bytes ?? 0)}</strong></div>
      <div><span>${L("Kapatılan alan", "Isolated space", lang)}</span><strong>${rs.isolated_bytes ? fmtBytes(rs.isolated_bytes) : "0 B"}</strong></div>
      ${
        rs.smart_before && rs.smart_after
          ? `<div><span>${L("Bekleyen (#197)", "Pending (#197)", lang)}</span><strong>${rs.smart_before.pending_197} → ${rs.smart_after.pending_197}</strong></div>
             <div><span>${L("Yeniden eşlenen (#05)", "Reallocated (#05)", lang)}</span><strong>${rs.smart_before.reallocated_5} → ${rs.smart_after.reallocated_5}</strong></div>`
          : ""
      }
      <div><span>${L("Termal fren", "Thermal pauses", lang)}</span><strong>${fmt(rs.thermal_pauses ?? 0)}</strong></div>
    </div>
    ${
      rs.advice?.length
        ? `<ul class="pinpoint-advice">${rs.advice.map((a) => `<li>${e(translateScopeOrAdvice(a, lang))}</li>`).join("")}</ul>`
        : ""
    }
    ${
      rows.length
        ? `<div class="table-wrap"><table class="pinpoint-table"><thead><tr><th>${L("LBA / Boyut", "LBA / Size", lang)}</th><th>${L("Tür", "Type", lang)}</th><th>${L("Sonuç", "Result", lang)}</th><th>${L("Hız (Önce → Sonra)", "Speed (Before → After)", lang)}</th><th>${L("Etkilenen Dosya", "Affected Files", lang)}</th></tr></thead><tbody>${rows
            .map(
              (r) => `<tr>
                <td class="mono">LBA ${fmt(r.lba)}<small>${fmtBytes(r.bytes)}</small></td>
                <td>${e(translatePinpointLabel(r.kind_label, lang))}${r.dead_zone ? ` ${pill(L("Ölü Bölge", "Dead Zone", lang), "warning")}` : ""}</td>
                <td>${pill(translatePinpointLabel(r.result, lang), r.status === "ok" ? "ok" : r.status === "bad" ? "critical" : "warning")}</td>
                <td class="mono">${r.before_ms != null ? `${fmt(r.before_ms, 1)} ms` : L("Okunamadı", "Unreadable", lang)} → ${r.after_ms != null ? `${fmt(r.after_ms, 1)} ms` : "—"}</td>
                <td>${e(pinpointAffectedText(r))}</td>
              </tr>`,
            )
            .join("")}</tbody></table></div>${repairs.length > 50 ? `<p class="form-hint">${L(`İlk 50 / ${repairs.length} hedef gösteriliyor.`, `Showing first 50 of ${repairs.length} targets.`, lang)}</p>` : ""}`
        : ""
    }
    ${
      isHdd && selectedVol
        ? `<div class="opt-actions">
             ${optBtn("guard_tail", `${d.id}:${selectedVol}`, String(zbr?.suggested_tail_guard_pct ?? 5), L(`Ölü Kuyruğu Bölüm Dışına Kırp (%${zbr?.suggested_tail_guard_pct ?? 5})`, `Trim Degraded Tail (${zbr?.suggested_tail_guard_pct ?? 5}%)`, lang), !volReady, zbr?.tail_degraded ? "primary" : "quiet")}
             ${optBtn("guard_tail", `${d.id}:${selectedVol}`, "10", L("Kuyruğu %10 Kırp (Unallocated Guard)", "Guard Tail 10% (Unallocated)", lang), !volReady)}
             ${qRec || (rs.isolated_clusters ?? 0) > 0 ? optBtn("release_quarantine", `${d.id}:${selectedVol}`, "release", L("Karantina Kalkanını Kaldır", "Release Quarantine", lang), !volReady) : ""}
           </div>`
        : ""
    }
  </div>`;
}

export function surfaceView(props: SurfaceViewProps): string {
  const {
    disk: d,
    state,
    letter,
    job,
    surfaceHistory,
    surfaceCheckpoint,
    blockIndex,
    scan,
    pending,
  } = props;
  const lang = getLang();
  const blocks = job?.blocks ?? [];
  const block = blocks.find((b) => b.index === blockIndex) ?? blocks[0];
  const isHdd = d.type.includes("HDD");
  const isCompletedFull = (j: Job | null | undefined) =>
    j?.options?.mode === "physical_scan" &&
    j.status === "completed" &&
    !!j.repair_summary?.full_surface;
  const fullScanJob =
    (isCompletedFull(job) ? job : null) ??
    (isCompletedFull(state?.job) && state?.job?.disk_id === d.id ? state!.job : null) ??
    surfaceHistory.find((j) => isCompletedFull(j)) ??
    null;
  const scanTargets: SurfaceTarget[] = fullScanJob?.repair_summary?.targets ?? [];
  const activeDiagnosis: SurfaceDiagnosis | null =
    job?.repair_summary?.diagnosis ?? fullScanJob?.repair_summary?.diagnosis ?? null;
  const runningSurfaceMode =
    active(state?.job) && state?.job?.kind === "surface" && state.job.disk_id === d.id
      ? String(state.job.options?.mode ?? "")
      : null;
  const hasPinpoint =
    isPinpointEngine(job?.repair_summary?.engine) ||
    surfaceHistory.some((j) => j.status === "completed" && isPinpointEngine(j.repair_summary?.engine));
  const stepper = computeSurfaceStepper({
    hasFullScan: !!fullScanJob,
    hasDiagnosis: !!activeDiagnosis,
    hasPinpoint,
    runningMode: runningSurfaceMode,
    hasTargets: fullScanJob ? scanTargets.length > 0 : undefined,
  });

  if (!scan.mode || (!isHdd && scan.mode === "bad_zone_isolate")) {
    scan.mode = state?.admin ? "physical_scan" : "read_scan";
  }
  const selectedVol = letter || d.volumes[0]?.letter || "";
  const needsAdmin = [
    "physical_scan",
    "magnetic_refresh",
    "bad_zone_isolate",
    "targeted_repair",
  ].includes(scan.mode);
  const needsScanMap = ["magnetic_refresh", "bad_zone_isolate"].includes(scan.mode);
  const mutatingSurface = [
    "data_refresh",
    "targeted_repair",
    "magnetic_refresh",
    "bad_zone_isolate",
  ].includes(scan.mode);
  const hasTargets = !!fullScanJob && scanTargets.length > 0;
  const startDisabled =
    !canStart(state, d) ||
    pending ||
    (needsAdmin && !state?.admin) ||
    (needsScanMap && !hasTargets) ||
    (mutatingSurface && isWriteLocked(state));
  const rs = job?.repair_summary;
  const zbr = rs?.zbr_profile;
  const hasThroughput = blocks.some((b) => b.mb_s != null);
  const qRec = selectedVol ? optRecordFor(state, `quarantine:${d.id}:${selectedVol}`) : undefined;
  const volReady = canMaintain(state, d) && canStart(state, d) && !pending && !!selectedVol;
  const autoMib = autoSurfaceMibFor(scan.mode, d, letter);
  const mibText = autoMib >= 1024 ? `${autoMib / 1024} GiB` : `${autoMib} MiB`;
  const targetBudgetText = !fullScanJob
    ? L("Önce yukarıdan “Tam yüzey taraması” yapın — nokta atışı hedef haritası o taramadan çıkar.", "Run a “Full surface scan” first to build the target map.", lang)
    : scanTargets.length === 0
      ? L(`Son tam tarama (${date(fullScanJob.finished_at)}) yüzeyde sorun bulmadı; onarım gerekmez.`, `Last full scan (${date(fullScanJob.finished_at)}) found zero surface defects; no repair needed.`, lang)
      : scan.mode === "bad_zone_isolate"
        ? L(`${scanTargets.length} hedef bölge hazır (${date(fullScanJob.finished_at)}). Windows chkdsk /scan sonrası hasarlı alandaki dosyalar dış izlere taşınır ve bozuk kümeler kalıcı kilitlenir.`, `${scanTargets.length} target zones ready (${date(fullScanJob.finished_at)}). Relocates affected files to outer tracks and permanently isolates damaged clusters.`, lang)
        : isHdd
          ? L(`${scanTargets.length} hedef bölge hazır (${date(fullScanJob.finished_at)}). Önce dosyalar güvenli boş alana taşınır, sonra zayıf/bozuk sektörler yerinde yeniden yazılıp doğrulanır; düzelmeyen yoğun hasarlar otomatik kapatılır.`, `${scanTargets.length} target zones ready (${date(fullScanJob.finished_at)}). Relocates user files safely, refreshes weak sectors, and isolates hopeless zones.`, lang)
          : L(`${scanTargets.length} yavaş bölge hazır (${date(fullScanJob.finished_at)}). Etkilenen dosyalar taze NAND hücrelerine taşınır; eski hücrelerin yerine yazma yapılmaz.`, `${scanTargets.length} slow regions ready (${date(fullScanJob.finished_at)}). Moves affected files to fresh NAND cells via FSCTL_MOVE_FILE.`, lang);
  const autoText =
    (
      {
        physical_scan: fullScanEstimate(d),
        read_scan: L(`Dosyalarınızdan ${mibText} örnek okunur. Yaklaşık 1-2 dakika sürer.`, `Samples ${mibText} from existing files (~1-2 min).`, lang),
        magnetic_refresh: targetBudgetText,
        bad_zone_isolate: targetBudgetText,
        targeted_repair: L(`Windows dosya sistemi kontrolü + ${mibText} dosya örneği okunur.`, `Windows chkdsk /scan + ${mibText} file sample read.`, lang),
        data_refresh: L(`${mibText} geçici dosya yazılıp geri okunur ve karşılaştırılır.`, `Writes and verifies ${mibText} temporary test data.`, lang),
      } as Record<string, string>
    )[scan.mode] ?? "";
  const startLabel =
    (
      {
        physical_scan: L("Taramayı başlat", "Start full scan", lang),
        read_scan: L("Hızlı kontrolü başlat", "Start quick check", lang),
        magnetic_refresh: isHdd ? L("Nokta atışı onarımı başlat", "Start pinpoint repair", lang) : L("Yavaş bölgeleri tazele", "Refresh slow regions", lang),
        bad_zone_isolate: L("Ölü bölgeleri kapat", "Isolate dead zones", lang),
        targeted_repair: L("Kontrolü başlat", "Start check", lang),
        data_refresh: L("Doğrulamayı başlat", "Start verification", lang),
      } as Record<string, string>
    )[scan.mode] ?? L("Başlat", "Start", lang);
  const scanMapHint = !needsScanMap
    ? ""
    : !fullScanJob
      ? L("Önce “Tam yüzey taraması” yapın; nokta atışı onarım o haritayı kullanır.", "Run a “Full surface scan” first; pinpoint repair targets that scan map.", lang)
      : scanTargets.length === 0
        ? L("Son tam tarama temiz; onarılacak hedef yok.", "Last full scan is clean; no defect targets found.", lang)
        : "";
  const modeCard = (
    value: string,
    ico: string,
    title: string,
    text: string,
    admin = false,
    tag = "",
  ) =>
    `<label class="mode-card ${scan.mode === value ? "selected" : ""}"><input type="radio" name="scan-mode" value="${value}" ${scan.mode === value ? "checked" : ""}><span>${icon(ico)}<strong>${title}${tag ? ` <em class="mode-tag">${tag}</em>` : ""}</strong><small>${text}${admin && !state?.admin ? L(" · Yönetici gerekir", " · Admin required", lang) : ""}</small></span></label>`;

  const cp =
    surfaceCheckpoint && (!surfaceCheckpoint.disk_id || surfaceCheckpoint.disk_id === d.id) && !runningSurfaceMode
      ? surfaceCheckpoint
      : null;
  const cpInfo = cp ? checkpointProgress(cp) : null;
  const resumeDisabled = !canStart(state, d) || !state?.admin || pending;
  const resumeBanner =
    cp && cpInfo
      ? `<div class="resume-banner" role="region" aria-label="${L("Yarım kalan yüzey taraması", "Paused surface scan", lang)}">
          <div class="resume-banner-main">
            ${icon("history")}
            <div>
              <strong>${L(`Yarım kalan tam yüzey taraması kaydedildi (%${cpInfo.percent})`, `Paused full surface scan checkpoint (${cpInfo.percent}%)`, lang)}</strong>
              <p>${cpInfo.completed} / ${cpInfo.total} ${L("bölge tamamlandı", "zones scanned", lang)}${cp.done_bytes != null && cp.disk_bytes ? ` · ${fmtBytes(cp.done_bytes)} / ${fmtBytes(cp.disk_bytes)}` : ""}${cp.targets_count ? ` · ${cp.targets_count} ${L("hedef bulundu", "targets found", lang)}` : ""}${cp.updated_at ? ` · ${date(cp.updated_at)}` : ""}</p>
            </div>
          </div>
          <div class="resume-banner-actions">
            ${button("resume-surface", L("Kaldığın Yerden Devam Et", "Resume Scan", lang), "play", "compact primary", resumeDisabled)}
            ${button("clear-surface-checkpoint", L("Sıfırla", "Reset", lang), "reset", "compact quiet", pending)}
          </div>
        </div>`
      : "";

  const stepItems: [string, string, string, "done" | "active" | "pending"][] = [
    ["1", L("Tam Tarama", "Full Scan", lang), L("Diski baştan sona oku", "Read entire surface", lang), stepper.states[0]],
    ["2", L("Akıllı Teşhis", "Smart Diagnosis", lang), L("Skor ve hedef haritası", "Health score & target map", lang), stepper.states[1]],
    [
      "3",
      isHdd ? L("Nokta Atışı Onar", "Pinpoint Repair", lang) : L("Yavaş Bölgeleri Tazele", "Refresh Slow Regions", lang),
      isHdd ? L("Zayıf/ölü bölgeleri çöz", "Repair weak & isolate dead zones", lang) : L("Eski veriyi taze hücreye taşı", "Move cold files to fresh NAND", lang),
      stepper.states[2],
    ],
  ];

  return `${heading(d, L("2 · YÜZEY TARAMA & ONARIM", "2 · SURFACE SCAN & REPAIR", lang), L("Diskte bozuk bölge var mı?", "Any bad sectors or slow blocks?", lang), isHdd ? L("Önce tam tarama yapın. Tarama haritasına göre nokta atışı onarın veya ölü bölgeleri kapatın.", "Run a full read-only scan first, then repair weak sectors or isolate dead zones from the map.", lang) : L("Önce tam tarama yapın. Yavaşlayan eski veri bölgeleri çıkarsa tek tıkla taze hücrelere taşıyın.", "Run a full scan first; if slow stale blocks appear, refresh them onto fresh NAND cells.", lang), "", state?.updated_at)}
  <ol class="surface-stepper" aria-label="${L("Yüzey onarım adımları", "Surface repair workflow", lang)}">
    ${stepItems
      .map(
        ([num, title, desc, st]) =>
          `<li class="surface-step step-${st}"${st === "active" ? ' aria-current="step"' : ""}><span class="step-badge">${st === "done" ? icon("check") : num}</span><div><strong>${num}. ${e(title)}</strong><small>${e(desc)}</small></div></li>`,
      )
      .join("")}
  </ol>
  ${resumeBanner}
  <div class="surface-layout"><article class="card scan-settings"><div class="section-title"><div><h2>${L("Ne yapmak istiyorsunuz?", "Select surface operation", lang)}</h2><p>${L("Birini seçin, gerisini uygulama ayarlar", "Pick a mode — safe budgets are automatic", lang)}</p></div></div>${volumeSelectFor(d, letter)}
    ${modeCard("physical_scan", "cpu", L("Tam yüzey taraması", "Full surface scan", lang), L("Diskin tamamını okur, bozuk ve yavaş sektörleri bulur. Uzun sürer.", "Reads every LBA sequentially to detect bad or slow blocks. Read-only.", lang), true, !fullScanJob ? L("Önerilen", "Recommended", lang) : "")}
    ${modeCard("read_scan", "search", L("Hızlı kontrol", "Quick read check", lang), L("Kısa sürede genel durumu gösterir.", "Samples existing files quickly.", lang))}
    <div class="mode-group-title">${isHdd ? L("NOKTA ATIŞI ONARIM (TARAMA HARİTASINDAN)", "PINPOINT REPAIR (FROM SCAN MAP)", lang) : L("NOKTA ATIŞI HIZLANDIRMA (TARAMA HARİTASINDAN)", "PINPOINT BOOST (FROM SCAN MAP)", lang)}</div>
    ${
      isHdd
        ? `${modeCard("magnetic_refresh", "bolt", L("Nokta atışı onar & hızlandır", "Pinpoint repair & refresh", lang), L("Tam taramanın bulduğu bozuk/zayıf sektörleri kurtarıp yeniden yazar; yoğun hasarlı alanları otomatik kapatır.", "Evacuates files from weak/bad sectors, refreshes magnetic tracks safely, and isolates severe defects.", lang), true, activeDiagnosis?.recommended_mode === "magnetic_refresh" ? L("Önerilen", "Recommended", lang) : "")}
    ${modeCard("bad_zone_isolate", "shield", L("Ölü bölgeleri kapat", "Isolate dead zones", lang), L("Hasarlı bölgedeki dosyaları sağlam dış izlere taşır, bozuk alanı kalıcı kilitler.", "Moves files out of damaged zones to healthy tracks and locks bad clusters.", lang), true, activeDiagnosis?.recommended_mode === "bad_zone_isolate" ? L("Önerilen", "Recommended", lang) : "")}`
        : `${modeCard("magnetic_refresh", "bolt", L("Yavaş bölgeleri tazele", "Refresh slow regions", lang), L("Uzun süre yazılmadığı için yavaş okunan verileri taze NAND hücrelerine taşır; SSD okuma hızını geri getirir.", "Moves slow-reading cold files to fresh NAND cells via FSCTL_MOVE_FILE to restore read speed.", lang), true, activeDiagnosis?.recommended_mode === "magnetic_refresh" ? L("Önerilen", "Recommended", lang) : "")}
    <p class="mode-note">${icon("info")}<span>${L("SSD bozuk hücreleri kendisi değiştirir; ölü bölge kapatma gerekmez, yalnızca yavaş okunan veriler tazelenir.", "SSD controllers handle spare block retirement internally; only slow-reading stale files need refreshing.", lang)}</span></p>`
    }
    <details class="mode-more" data-details-key="surface-mode-more" ${["targeted_repair", "data_refresh"].includes(scan.mode) ? "open" : ""}><summary>${L("Diğer kontroller", "More checks", lang)} ${icon("chevron")}</summary>
    ${modeCard("targeted_repair", "tools", L("Dosya sistemi kontrolü", "Filesystem check", lang), L("Windows chkdsk ile NTFS hatalarını arar.", "Checks NTFS consistency via Windows chkdsk.", lang), true)}
    ${modeCard("data_refresh", "refresh", L("Yazma doğrulaması", "Write verify check", lang), L("Geçici dosya yazıp geri okur.", "Writes and verifies a temporary test payload.", lang))}
    </details>
    <div class="auto-budget">${icon("settings")}<div><strong>${L("Otomatik ayarlandı", "Auto-configured budget", lang)}</strong><small>${e(autoText)}</small></div></div>
    ${button("start-surface", startLabel, "play", "primary full", startDisabled)}<p class="form-hint">${e((mutatingSurface ? writeDisabledReasonFor(d, state) : disabledReasonFor(d, state)) || (needsAdmin && !state?.admin ? L("Bu seçenek için sağ üstten “Yönetici olarak aç”a basın.", "Click “Run as Admin” in the top bar for raw device access.", lang) : scanMapHint || L("Disk ısınırsa veya yeni hata çıkarsa işlem kendini otomatik yavaşlatır ya da durdurur.", "Built-in thermal & SMART guard pauses or halts automatically if temperature or errors spike.", lang)))}</p></article>
  <div class="surface-right-col">${
    activeDiagnosis && !isPinpointEngine(rs?.engine)
      ? diagnosisCard(activeDiagnosis, d, rs, fullScanJob, state, pending)
      : ""
  }<article class="card block-map-card"><div class="section-title"><div><h2>${L("200 Bölgeli Yüzey &amp; LBA Haritası", "200-Zone Surface &amp; LBA Map", lang)}</h2><p>${blocks.length ? `${blocks.length} ${L("bölge ölçüldü", "zones measured", lang)}` : L("200 bölge · sonuç bekleniyor", "200 zones · awaiting scan", lang)}</p></div>${job ? button("export-surface", L("Rapor", "Export", lang), "export", "compact") : pill(L("NOKTA ATIŞI", "PINPOINT ENGINE", lang), "ok")}</div><div class="block-grid" role="group" aria-label="${L("Bölge ve dosya gecikme haritası", "Surface latency zone map", lang)}">${Array.from(
    { length: 200 },
    (_, i) => {
      const b = blocks.find((blk) => blk.index === i);
      return `<button type="button" data-block="${i}" aria-label="${L("Örnek", "Zone", lang)} ${i + 1}: ${e(b ? blockStatus(b) : L("Ölçülmedi", "Not scanned", lang))}" class="block ${e(b?.status ?? "pending")} ${block?.index === i ? "selected" : ""}" title="${b ? e(blockStatus(b)) : L("Ölçülmedi", "Not scanned", lang)}" ${!b ? "disabled" : ""}>${b?.status === "bad" ? "×" : ""}</button>`;
    },
  ).join("")}</div><div class="block-legend">${[
    ["fast", "<5 ms"],
    ["normal", "5–25 ms"],
    ["slow", "25–100 ms"],
    ["warning", ">100 ms"],
    ["bad", L("Okuma hatası", "Read error", lang)],
    ["pending", L("Ölçülmedi", "Pending", lang)],
  ]
    .map(([cls, label]) => `<span><i class="${cls}"></i>${label}</span>`)
    .join(
      "",
    )}</div>${jobProgress(job)}<div class="block-inspector">${block ? `<div><span class="eyebrow">${L("BÖLGE", "ZONE", lang)} #${block.index + 1}</span><h3>${e(blockStatus(block))}</h3><p class="mono">${e(translateBlockText(block.file, lang))}</p></div><dl><dt>${L("Gecikme", "Latency", lang)}</dt><dd>${fmt(block.latency_ms, 3)} ms</dd><dt>${L("Aktarım", "Speed", lang)}</dt><dd>${fmt(block.mb_s, 2)} ${L("MB/sn", "MB/s", lang)}</dd><dt>${L("Ofset", "Offset", lang)}</dt><dd>${fmtBytes(block.offset_bytes)}</dd><dt>${L("Boyut", "Size", lang)}</dt><dd>${fmtBytes(block.bytes)}</dd></dl>${block.error ? `<p class="error-text">${e(translateBlockText(block.error, lang))}</p>` : ""}` : `${icon("surface")}<div><h3>${L("Her bölgeyi ayrı inceleyin", "Inspect any zone", lang)}</h3><p>${L("Bir bölge veya LBA ölçüldüğünde hedefini, fiziksel ofsetini ve gecikmesini burada görebilirsiniz.", "Click any measured square to inspect its file target, byte offset, and latency.", lang)}</p></div>`}</div>${
    hasThroughput
      ? `<div class="zbr-card"><div class="section-title"><div><h3>${L("ZBR Platter Hız Eğrisi (Dış İz → İç İz)", "Surface Speed Profile (Outer → Inner Track)", lang)}</h3><p>${L("Okuma kararlılığı ve iç iz düşüş analizi", "Sequential read consistency & inner-track dropoff", lang)}</p></div>${zbr?.outer_mb_s != null ? `<div class="inline-actions">${pill(`${L("Dış", "Outer", lang)}: ${fmt(zbr.outer_mb_s, 1)} ${L("MB/sn", "MB/s", lang)}`, "ok")}${pill(`${L("İç", "Inner", lang)}: ${fmt(zbr.inner_mb_s, 1)} ${L("MB/sn", "MB/s", lang)}`)}${zbr.drop_percent != null ? pill(L(`Düşüş: %${fmt(zbr.drop_percent, 1)}`, `Drop: ${fmt(zbr.drop_percent, 1)}%`, lang), zbr.tail_degraded ? "warning" : "") : ""}</div>` : ""}</div>${chart(
          Array.from({ length: 200 }, (_, i) => blocks.find((b) => b.index === i)?.mb_s ?? null),
          "var(--accent)",
          L("Yüzey aktarım hız eğrisi", "Surface transfer speed profile", lang),
        )}</div>`
      : ""
  }${
    isPinpointEngine(rs?.engine)
      ? pinpointSummaryCard(rs!, d, isHdd, selectedVol, volReady, qRec)
      : rs &&
          (rs.smart_before ||
            rs.zbr_profile ||
            rs.isolated_clusters != null ||
            rs.evacuated_clusters != null ||
            rs.bad_lbas?.length ||
            (isHdd && qRec))
        ? `<div class="heal-summary">
             <div class="section-title"><div><h3>${L("Tarama ve onarım sonucu", "Scan &amp; repair result", lang)}</h3><p>${e(rs.scope ? translateScopeOrAdvice(rs.scope, lang) : L("Fiziksel tarama ve onarım özeti", "Physical scan and repair summary", lang))}</p></div>${rs.recovered_pending ? pill(L(`${rs.recovered_pending} bekleyen sektör onarıldı`, `${rs.recovered_pending} pending sectors healed`, lang), "ok") : rs.isolated_clusters ? pill(L(`${rs.isolated_clusters} küme kilitlendi`, `${rs.isolated_clusters} clusters locked`, lang), "warning") : ""}</div>
             ${
               rs.smart_before && rs.smart_after
                 ? `<div class="heal-stat-grid">
                      <div><span>${L("Bekleyen (#197)", "Pending (#197)", lang)}</span><strong>${rs.smart_before.pending_197} → ${rs.smart_after.pending_197}</strong></div>
                      <div><span>${L("Yeniden Eşlenen (#05)", "Reallocated (#05)", lang)}</span><strong>${rs.smart_before.reallocated_5} → ${rs.smart_after.reallocated_5}</strong></div>
                      <div><span>${L("Düzeltilemeyen (#198)", "Uncorrectable (#198)", lang)}</span><strong>${rs.smart_before.uncorrectable_198} → ${rs.smart_after.uncorrectable_198}</strong></div>
                      <div><span>${L("Tazelenen / Tahliye", "Refreshed / Evacuated", lang)}</span><strong>${fmt(rs.refreshed_blocks ?? rs.evacuated_clusters ?? rs.micro_probed_sectors ?? 0)}</strong></div>
                      ${rs.isolated_bytes ? `<div><span>${L("Karantina Kalkanı", "Quarantine Shield", lang)}</span><strong>${fmtBytes(rs.isolated_bytes)}</strong></div>` : ""}
                      <div><span>${L("Termal Fren", "Thermal pauses", lang)}</span><strong>${fmt(rs.thermal_pauses ?? 0)}</strong></div>
                    </div>`
                 : ""
             }
             ${
               rs.bad_lbas?.length
                 ? `<div class="bad-lba-list"><strong>${L("Kararsız / Yavaş Fiziksel LBA'lar:", "Unstable / Slow Physical LBAs:", lang)}</strong><p class="mono">${rs.bad_lbas.slice(0, 12).map((x) => `LBA ${fmt(x.lba)}${x.latency_ms != null ? ` (${fmt(x.latency_ms, 0)}ms)` : " (ERR)"}`).join(" · ")}</p></div>`
                 : ""
             }
             ${
               isHdd && selectedVol
                 ? `<div class="opt-actions">
                      ${optBtn("guard_tail", `${d.id}:${selectedVol}`, String(zbr?.suggested_tail_guard_pct ?? 5), L(`Ölü Kuyruğu Bölüm Dışına Kırp (%${zbr?.suggested_tail_guard_pct ?? 5})`, `Trim Degraded Tail (${zbr?.suggested_tail_guard_pct ?? 5}%)`, lang), !volReady, zbr?.tail_degraded ? "primary" : "quiet")}
                      ${optBtn("guard_tail", `${d.id}:${selectedVol}`, "10", L("Kuyruğu %10 Kırp (Unallocated Guard)", "Guard Tail 10% (Unallocated)", lang), !volReady)}
                      ${qRec || (rs.isolated_clusters ?? 0) > 0 ? optBtn("release_quarantine", `${d.id}:${selectedVol}`, "release", L("Karantina Kalkanını Kaldır", "Release Quarantine", lang), !volReady) : ""}
                    </div>`
                 : ""
             }
           </div>`
        : ""
  }${job?.damaged_files.length ? `<div class="damaged-files"><h3>${L("Okunamayan / Hasarlı LBA ile Çakışan Dosyalar", "Files Overlapping Unreadable / Damaged LBAs", lang)}</h3>${job.damaged_files.map((v) => `<p><code>${e(v.path)}</code><span>${e(translateBackendError(v.error, lang))}</span></p>`).join("")}</div>` : ""}</article></div></div>${jobHistory(surfaceHistory, "surface")}`;
}
