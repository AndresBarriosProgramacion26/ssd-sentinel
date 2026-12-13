import { icon } from "../icons.ts";
import {
  L,
  getLang,
  translateAutopilotStep,
  translateOptimizationTitle,
} from "../i18n.ts";
import {
  alignmentDescription,
  canMaintain,
  canOptimizeSystem,
  canStart,
  escape as e,
  formatInterface,
  isWriteLocked,
  ntfs8dot3Label,
} from "../ui.ts";
import type {
  AppState,
  DevWorkspaceAnalysis,
  Disk,
  Job,
  TierAnalysis,
  TierMoveRecord,
} from "../types";
import {
  active,
  button,
  date,
  empty,
  fmt,
  fmtBytes,
  fmtVolume,
  heading,
  jobProgress,
  optBtn,
  optRecordFor,
  pill,
  volumeSelectFor,
} from "./helpers.ts";
import { devWorkspaceCard, smartTierCard } from "./tiering.ts";

export interface OpBounds {
  disk_id: string;
  letter: string;
  size_min: number;
  size_max: number;
  current_size: number;
  free_bytes: number;
}

export interface AutopilotHeroProps {
  d: Disk;
  state: AppState | null;
  letter: string;
  lastAuto: Job | null;
  pending: boolean;
}

export interface OptimizeViewProps {
  d: Disk;
  state: AppState | null;
  letter: string;
  pending: boolean;
  lastAuto: Job | null;
  activeDefrag: Job | null;
  opBounds: OpBounds | null;
  tierAnalysis: TierAnalysis | null;
  tierAnalyzing: boolean;
  tierTransferring: boolean;
  tierMoves: TierMoveRecord[];
  activeTierJob: Job | null;
  devAnalysis: DevWorkspaceAnalysis | null;
  devScanning: boolean;
  devCleaning: boolean;
  devCustomRoot: string;
  devFilter: "all" | "stale";
}

export function autopilotHero({
  d,
  state,
  letter,
  lastAuto,
  pending,
}: AutopilotHeroProps): string {
  const isHdd = d.type === "HDD";
  const ready = canMaintain(state, d) && canStart(state, d) && !pending;
  const steps = lastAuto?.repair_summary?.steps as string[] | undefined;
  const runningAuto = active(lastAuto);
  const volPicker =
    d.volumes.length > 1
      ? `<div class="autopilot-volume">${volumeSelectFor(d, letter, "autopilot-volume", L("Hedef bölüm", "Target volume"), 'data-volume-select="autopilot"')}</div>`
      : d.volumes.length === 1
        ? `<div class="autopilot-vol-badge">${pill(L(`Hedef bölüm: ${fmtVolume(d.volumes[0].letter)} (${fmtBytes(d.volumes[0].free_bytes)} boş)`, `Target volume: ${fmtVolume(d.volumes[0].letter)} (${fmtBytes(d.volumes[0].free_bytes)} free)`), "ok")}</div>`
        : "";
  return `<section class="autopilot-hero" aria-label="${L("Otomatik Politika Profili", "Automated Policy Profile")}">
    <div class="autopilot-hero-main">
      <div class="eyebrow">${icon("shield")} ${L("OTOMATİK POLİTİKA PROFİLİ", "AUTOMATED POLICY PROFILE")}</div>
      <h2>${isHdd ? L("HDD Depolama Politikasını Uygula", "Apply HDD Policy Profile") : L("SSD Dayanım & Performans Politikasını Uygula", "Apply SSD Endurance & Policy Profile")}</h2>
      <p>${
        isHdd
          ? L("Önbellek, kafa park ayarı, dosya sistemi kontrolü ve birleştirmeyi doğru sırayla uygular.", "Applies write caching, APM tuning, NTFS checks, and defrag in safe sequence.")
          : L("TRIM, PCIe güç modu, yazma önbelleği ve ReTrim'i güvenli sırayla uygular.", "Applies Windows TRIM, low-latency PCIe ASPM, write caching, and ReTrim safely.")
      }${!ready && state?.source === "live" ? (!state?.admin ? ` <b>${L("Önce sağ üstten “Yönetici olarak aç”a basın.", "Click “Run as Admin” in the top bar first.")}</b>` : isWriteLocked(state) ? ` <b>${L("Salt-okunur koruma etkin — üst çubuktan kilidi açın.", "Read-Only Guard active — unlock write mode in the top bar first.")}</b>` : "") : ""}</p>
      ${volPicker}
      ${runningAuto ? jobProgress(lastAuto) : ""}
      ${
        !runningAuto && steps?.length
          ? `<ul class="autopilot-steps">${steps
              .map((rawStep) => {
                const s = translateAutopilotStep(rawStep, getLang());
                const warn = /atlandı|uyarı|kritik|⚠|öneri|tasarruf|skipped|warning|critical|safety|advis/i.test(`${rawStep} ${s}`);
                return `<li class="${warn ? "step-advisory" : ""}">${warn ? "!" : "✓"} ${e(s)}</li>`;
              })
              .join("")}</ul>`
          : ""
      }
    </div>
    ${button("start-autopilot", runningAuto ? L("Çalışıyor…", "Running…") : L("Güvenli Profili Uygula", "Apply Safe Profile"), "bolt", "primary", !ready)}
  </section>`;
}

export function optimizeView({
  d,
  state,
  letter,
  pending,
  lastAuto,
  activeDefrag,
  opBounds,
  tierAnalysis,
  tierAnalyzing,
  tierTransferring,
  tierMoves,
  activeTierJob,
  devAnalysis,
  devScanning,
  devCleaning,
  devCustomRoot,
  devFilter,
}: OptimizeViewProps): string {
  const lang = getLang();
  const sysLive = canOptimizeSystem(state) && !pending;
  const diskMaint = canMaintain(state, d) && !pending;
  const diskVolOk = diskMaint && canStart(state, d);
  const tuning = state?.windows?.system_tuning;
  const trimEnabled = tuning?.trim_enabled ?? state?.windows?.trim_enabled;
  const wc = d.optimization?.write_cache;
  const opPct = d.optimization?.over_provisioning_percent;
  const link = d.bus_link;
  const isHdd = d.type.includes("HDD");
  const selectedLetter = letter || d.volumes[0]?.letter || "";

  const wcRec = optRecordFor(state, `write_cache:${d.id}`);
  const trimRec = optRecordFor(state, "ntfs_trim:system");
  const aspmRec = optRecordFor(state, "pcie_aspm:system");
  const hibRec = optRecordFor(state, "hibernation:system");
  const longPathsRec = optRecordFor(state, "long_paths:system");
  const ntfs8dot3Rec = optRecordFor(state, "ntfs_8dot3:system");
  const apmRec = optRecordFor(state, `hdd_apm:${d.id}`);
  const opRec = optRecordFor(state, `op:${d.id}:${selectedLetter}`);

  const aspmText =
    tuning?.pcie_aspm === 0
      ? L("Kapalı (Tam performans)", "Off (Max Performance)", lang)
      : tuning?.pcie_aspm === 1
        ? L("Orta güç tasarrufu", "Moderate Power Savings", lang)
        : tuning?.pcie_aspm === 2
          ? L("En fazla güç tasarrufu", "Maximum Power Savings", lang)
          : L("Bilinmiyor", "Unknown", lang);
  const linkDisplay = link?.current ?? formatInterface(d.interface, d.type);
  const volumePicker = (
    id = "target-volume",
    label = L("Hedef bölüm", "Target volume"),
  ) => volumeSelectFor(d, letter, id, label);

  return `${heading(d, L("1 · OPTİMİZASYON & POLİTİKA", "1 · STORAGE POLICIES", lang), L("Depolama politikaları ve katmanlama", "Storage policies & tiering", lang), L("Güvenli donanım/NTFS politikaları disk türüne göre otomatik seçilir; her değişiklik SQLite kaydından geri alınabilir.", "Safe hardware and NTFS policies are selected per drive class; every change is logged in SQLite for rollback.", lang), "", state?.updated_at)}
    ${autopilotHero({ d, state, letter, lastAuto, pending })}
    <div class="section-label">${L("Mevcut durum", "Current diagnostics", lang)}</div>
    <section class="opt-diag-grid" aria-label="${L("Darboğaz ve hat analizi", "Bus & alignment diagnostics", lang)}">
      <article class="card diag-card">
        <div class="card-title">${icon("cpu")}<h2>${L("Bağlantı hattı", "Bus link", lang)}</h2>${pill(link?.bottleneck ? L("Darboğaz", "Bottleneck", lang) : link?.current ? L("Normal", "Normal", lang) : L("Ölçülmedi", "Unknown", lang), link?.bottleneck ? "warning" : link?.current ? "ok" : "")}</div>
        <strong>${e(linkDisplay)}</strong>
        <p>${link?.max ? `${L("Tepe", "Max", lang)}: ${e(link.max)}${link.ceiling_mb_s ? ` · ~${fmt(link.ceiling_mb_s)} ${L("MB/sn tavan", "MB/s cap", lang)}` : ""}` : L("Aktif hat hızı okunamadı.", "Active link rate unavailable.", lang)}</p>
      </article>
      <article class="card diag-card">
        <div class="card-title">${icon("surface")}<h2>${L("4K bölüm hizalaması", "4K partition alignment", lang)}</h2>${pill(d.optimization?.aligned_4k === true ? L("Hizalı", "Aligned", lang) : d.optimization?.aligned_4k === false ? L("Hizasız", "Misaligned", lang) : "—", d.optimization?.aligned_4k === true ? "ok" : d.optimization?.aligned_4k === false ? "warning" : "")}</div>
        <strong>${d.optimization?.aligned_4k === true ? L("4096 B Uyumlu", "4096 B Aligned", lang) : d.optimization?.aligned_4k === false ? L(`${fmt(d.optimization.misaligned_partitions)} bölüm hizasız`, `${fmt(d.optimization.misaligned_partitions)} misaligned`, lang) : L("Eşleme yok", "No mapping", lang)}</strong>
        <p>${e(alignmentDescription(d.optimization?.aligned_4k, lang))}</p>
      </article>
      <article class="card diag-card">
        <div class="card-title">${icon("bolt")}<h2>${L("Yazma önbelleği", "Write cache", lang)}</h2>${pill(wc?.enabled === true ? L("Etkin", "Enabled", lang) : wc?.enabled === false ? L("Kapalı", "Disabled", lang) : L("Bilinmiyor", "Unknown", lang), wc?.enabled === true ? "ok" : wc?.enabled === false ? "warning" : "")}</div>
        <strong>${wc?.enabled === true ? L("Write-Back Açık", "Write-Back Enabled", lang) : wc?.enabled === false ? L("Önbellek Kapalı", "Cache Disabled", lang) : L("Okunamadı", "Unavailable", lang)}</strong>
        <p>${wc?.changeable ? L("Donanım önbellek değişikliğine izin veriyor.", "Hardware supports toggling write cache.", lang) : wc ? L("Denetleyici bu ayarı sabit yönetiyor.", "Controller enforces fixed caching policy.", lang) : L("Windows önbellek sorgusu mevcut değil.", "Windows cache query unavailable.", lang)}</p>
      </article>
      <article class="card diag-card">
        <div class="card-title">${icon("disk")}<h2>Over-Provisioning</h2>${pill(opPct != null && opPct >= 5 ? L("Ayrılmış", "Reserved", lang) : L("Standart", "Standard", lang), opPct != null && opPct >= 5 ? "ok" : "")}</div>
        <strong>${opPct != null ? (lang === "en" ? `${fmt(opPct, 1)}%` : `%${fmt(opPct, 1)}`) : "—"}</strong>
        <p>${d.optimization?.unallocated_bytes != null ? `${fmtBytes(d.optimization.unallocated_bytes)} ${L("ayrılmamış yedek alan", "unallocated reserve", lang)}` : L("Ayrılmamış alan bilgisi yok.", "Unallocated space info unavailable.", lang)}</p>
      </article>
    </section>

    ${smartTierCard({
      d,
      selectedLetter,
      sysLive,
      diskVolOk,
      state,
      tierAnalysis,
      tierAnalyzing,
      tierTransferring,
      tierMoves,
      activeTierJob,
      pending,
    })}

    ${devWorkspaceCard({
      d,
      selectedLetter,
      sysLive,
      diskVolOk,
      state,
      devAnalysis,
      devScanning,
      devCleaning,
      tierTransferring,
      devCustomRoot,
      devFilter,
      pending,
    })}

    <details class="manual-controls" data-details-key="manual-controls">
    <summary>${icon("settings")}<span><strong>${L("Elle ayarla (ileri düzey)", "Manual tuning (advanced)", lang)}</strong><small>${L("Yukarıdaki profil bunları sırayla uygular; tekil politika kontrolü için açın.", "The policy profile applies these in sequence; expand for individual controls.", lang)}</small></span>${icon("chevron")}</summary>
    <section class="opt-grid" aria-label="${L("Hızlandırma işlemleri", "Optimization controls", lang)}">
      <article class="card opt-card">
        <div class="card-title">${icon("bolt")}<h2>${L("Donanım Yazma Önbelleği", "Hardware Write Cache", lang)}</h2>${pill(wc?.enabled === true ? L("Açık", "On", lang) : wc?.enabled === false ? L("Kapalı", "Off", lang) : "—", wc?.enabled === true ? "ok" : "")}</div>
        <p>${L("IOCTL üzerinden disk yazma önbelleğini açar veya kapatır. Kesintisiz güç kaynağı (UPS) olmayan sistemlerde dikkatli kullanın.", "Controls disk write caching via Win32 IOCTL. Avoid without battery/UPS on critical workstations.", lang)}</p>
        <div class="opt-actions">
          ${optBtn("write_cache", d.id, "enable", L("Etkinleştir", "Enable", lang), !diskMaint || wc?.enabled === true, "primary")}
          ${optBtn("write_cache", d.id, "disable", L("Kapat", "Disable", lang), !diskMaint || wc?.enabled === false)}
          ${wcRec ? optBtn("write_cache", d.id, "rollback", L("Önceki Değere Dön", "Revert", lang), !diskMaint) : ""}
        </div>
      </article>

      <article class="card opt-card">
        <div class="card-title">${icon("refresh")}<h2>Windows TRIM (DisableDeleteNotify)</h2>${pill(trimEnabled === true ? L("Etkin", "Enabled", lang) : trimEnabled === false ? L("Kapalı", "Disabled", lang) : L("Bilinmiyor", "Unknown", lang), trimEnabled === true ? "ok" : trimEnabled === false ? "warning" : "")}</div>
        <p>${L("Silinen blokların SSD denetleyicisine anında bildirilmesini sağlar. Kapalıysa rastgele yazma hızı zamanla düşer.", "Notifies SSD controllers immediately when files are deleted to keep write throughput steady.", lang)}</p>
        <div class="opt-actions">
          ${optBtn("ntfs_trim", "system", "enable", L("TRIM Etkinleştir", "Enable TRIM", lang), !sysLive || trimEnabled === true, "primary")}
          ${trimRec ? optBtn("ntfs_trim", "system", "rollback", L("Geri Al", "Revert", lang), !sysLive) : ""}
        </div>
      </article>

      <article class="card opt-card">
        <div class="card-title">${icon("cpu")}<h2>${L("PCIe ASPM Düşük Gecikme", "PCIe ASPM Low Latency", lang)}</h2>${pill(aspmText, tuning?.pcie_aspm === 0 ? "ok" : "")}</div>
        <p>${L("NVMe SSD'lerde uyku/uyanma gecikmesini azaltmak için aktif güç planında PCIe bağlantı güç tasarrufunu devre dışı bırakır.", "Disables PCIe Active State Power Management in the active power plan to lower NVMe wake latency.", lang)}</p>
        <div class="opt-actions">
          ${optBtn("pcie_aspm", "system", "off", L("Tam Performans (Kapalı)", "Max Performance (Off)", lang), !sysLive || tuning?.pcie_aspm === 0, "primary")}
          ${optBtn("pcie_aspm", "system", "moderate", L("Dengeli (Orta)", "Moderate Savings", lang), !sysLive || tuning?.pcie_aspm === 1)}
          ${aspmRec ? optBtn("pcie_aspm", "system", "rollback", L("Geri Al", "Revert", lang), !sysLive) : ""}
        </div>
      </article>

      <article class="card opt-card">
        <div class="card-title">${icon("shield")}<h2>${L("Hazırda Bekletme (hiberfil.sys)", "Hibernation (hiberfil.sys)", lang)}</h2>${pill(tuning?.hibernate_enabled ? L("Etkin", "Enabled", lang) : tuning?.hibernate_enabled === false ? L("Kapalı", "Disabled", lang) : "—", tuning?.hibernate_enabled === false ? "ok" : "")}</div>
        <p>${L(`Her uyku/kapanışta GB'larca RAM içeriğini diske yazar. Kapatmak SSD ömrünü ve boş alanı korur (${tuning?.hiberfil_bytes ? fmtBytes(tuning.hiberfil_bytes) : "dosya yok"}).`, `Writes gigabytes of RAM to disk on sleep/shutdown. Disabling saves SSD TBW and space (${tuning?.hiberfil_bytes ? fmtBytes(tuning.hiberfil_bytes) : "no file"}).`, lang)}</p>
        <div class="opt-actions">
          ${optBtn("hibernation", "system", "off", L("Kapat (SSD Tasarrufu)", "Disable (Save TBW)", lang), !sysLive || tuning?.hibernate_enabled === false, "primary")}
          ${optBtn("hibernation", "system", "on", L("Etkinleştir", "Enable", lang), !sysLive || tuning?.hibernate_enabled === true)}
          ${hibRec ? optBtn("hibernation", "system", "rollback", L("Geri Al", "Revert", lang), !sysLive) : ""}
        </div>
      </article>

      <article class="card opt-card">
        <div class="card-title">${icon("code")}<h2>${L("Windows Uzun Yol Desteği (>260 Karakter)", "Windows Long Paths (>260 chars)", lang)}</h2>${pill(tuning?.long_paths_enabled === true ? L("Etkin", "Enabled", lang) : tuning?.long_paths_enabled === false ? L("Kapalı (260 sınır)", "Disabled (260 cap)", lang) : L("Bilinmiyor", "Unknown", lang), tuning?.long_paths_enabled === true ? "ok" : tuning?.long_paths_enabled === false ? "warning" : "")}</div>
        <p>${L("Derin node_modules, Rust/Cargo ve monorepo derleme hatalarını önlemek için Win32 LongPathsEnabled anahtarını etkinleştirir.", "Enables Win32 LongPathsEnabled in the registry to avoid deep node_modules, Rust/Cargo, and monorepo path errors.", lang)}</p>
        <div class="opt-actions">
          ${optBtn("long_paths", "system", "enable", L("Uzun Yolları Aç", "Enable Long Paths", lang), !sysLive || tuning?.long_paths_enabled === true, "primary")}
          ${optBtn("long_paths", "system", "disable", L("Kapat", "Disable", lang), !sysLive || tuning?.long_paths_enabled === false)}
          ${longPathsRec ? optBtn("long_paths", "system", "rollback", L("Geri Al", "Revert", lang), !sysLive) : ""}
        </div>
      </article>

      <article class="card opt-card">
        <div class="card-title">${icon("bolt")}<h2>${L("NTFS 8.3 Kısa Ad Oluşturma", "NTFS 8.3 Short Names", lang)}</h2>${pill(ntfs8dot3Label(tuning?.ntfs_8dot3_creation, lang), tuning?.ntfs_8dot3_creation === 1 ? "ok" : "")}</div>
        <p>${L("Binlerce küçük dosya oluşturulan npm/pip/Cargo kurulumlarında gereksiz 8.3 kısa dosya adı yazımlarını kapatarak metadata I/O hızını artırır.", "Disables legacy 8.3 short-name generation to reduce metadata overhead during heavy npm/pip/Cargo installs.", lang)}</p>
        <div class="opt-actions">
          ${optBtn("ntfs_8dot3", "system", "disable", L("8.3 Üretimini Kapat", "Disable 8.3 Creation", lang), !sysLive || tuning?.ntfs_8dot3_creation === 1, "primary")}
          ${optBtn("ntfs_8dot3", "system", "default", L("Varsayılan (Birim Bazlı)", "Default (Per-Volume)", lang), !sysLive || tuning?.ntfs_8dot3_creation === 2)}
          ${ntfs8dot3Rec ? optBtn("ntfs_8dot3", "system", "rollback", L("Geri Al", "Revert", lang), !sysLive) : ""}
        </div>
      </article>

      <article class="card opt-card wide-opt">
        <div class="card-title">${icon("disk")}<h2>${L("SSD Over-Provisioning (Ek Yedek Alan)", "SSD Over-Provisioning (Spare Pool)", lang)}</h2>${pill(isHdd ? L("HDD'de Kapalı", "N/A on HDD", lang) : L(`%${fmt(opPct ?? 0, 1)} Ayrılmış`, `${fmt(opPct ?? 0, 1)}% Reserved`, lang), isHdd ? "warning" : "ok")}</div>
        ${
          isHdd
            ? `<p class="muted">${L("Over-Provisioning yalnız NAND flash bellekli SSD'lerde aşınma dengeleme ve sürdürülebilir yazma kararlılığı için sunulur.", "Over-Provisioning is only offered on NAND SSDs to widen controller spare blocks for wear leveling.", lang)}</p>`
            : `<p>${L("Bölüm sonundan güvenli miktarda alanı küçültüp TRIM ile temizleyerek SSD denetleyicisinin arka plan yedek havuzunu genişletir. Daraltma sonrası en az 10 GiB boş alan korunur.", "Safely shrinks the tail of the NTFS partition and trims unallocated blocks to expand the SSD spare pool (keeps >=10 GiB free).", lang)}</p>
               <div class="opt-inline">${volumePicker()}</div>
               ${
                 opBounds && opBounds.disk_id === d.id && opBounds.letter === selectedLetter
                   ? `<div class="op-bounds"><span>${L("Mevcut", "Current")}: <b>${fmtBytes(opBounds.current_size)}</b></span><span>${L("En küçük sınır", "Min size")}: <b>${fmtBytes(opBounds.size_min)}</b></span><span>${L("En büyük sınır", "Max size")}: <b>${fmtBytes(opBounds.size_max)}</b></span></div>`
                   : ""
               }
               <div class="opt-actions">
                 ${optBtn("query_op_bounds", `${d.id}:${selectedLetter}`, "query", L("Sınırları Sorgula", "Query Bounds", lang), !diskVolOk)}
                 ${optBtn("apply_op", `${d.id}:${selectedLetter}`, "7", L("%7 OP Ayır", "Reserve 7% OP", lang), !diskVolOk, "primary")}
                 ${optBtn("apply_op", `${d.id}:${selectedLetter}`, "10", L("%10 OP Ayır", "Reserve 10% OP", lang), !diskVolOk)}
                 ${optBtn("reclaim_op", `${d.id}:${selectedLetter}`, "reclaim", L("Alanı Bölüme Geri Kat", "Reclaim Unallocated", lang), !diskVolOk)}
                 ${opRec ? `<span class="muted small-note">${L(`Önceki boyut kayıtlı (${fmtBytes(Number(opRec.previous_value))})`, `Previous size stored (${fmtBytes(Number(opRec.previous_value))})`, lang)}</span>` : ""}
               </div>`
        }
      </article>

      ${
        isHdd
          ? `<article class="card opt-card wide-opt">
               <div class="card-title">${icon("tools")}<h2>${L("Klasik HDD Birleştirme &amp; APM Kafa Park", "Classic HDD Defrag &amp; APM Head Parking", lang)}</h2>${pill(L("HDD Hazır", "HDD Ready", lang), "ok")}</div>
               <p>${L("Mekanik HDD'lerde parçalanma analizi, akıllı dosya birleştirme (defrag /O), boş alan birleştirme (defrag /X) ve gürültülü kafa park etmeyi önleyen APM güç profili sunar.", "Provides NTFS fragmentation analysis, optimization (/O), free-space consolidation (/X), and ATA APM head-parking tuning.", lang)}</p>
               <div class="opt-inline">${volumePicker()}</div>
               <div class="opt-actions">
                 <button type="button" class="button compact" data-defrag-mode="analyze" ${!diskVolOk ? "disabled" : ""}>${L("Parçalanma Analizi (/A)", "Analyze (/A)", lang)}</button>
                 <button type="button" class="button compact primary" data-defrag-mode="defrag" ${!diskVolOk ? "disabled" : ""}>${L("Akıllı Birleştirme (/O)", "Optimize (/O)", lang)}</button>
                 <button type="button" class="button compact" data-defrag-mode="consolidate" ${!diskVolOk ? "disabled" : ""}>${L("Boş Alan Birleştirme (/X)", "Consolidate Free (/X)", lang)}</button>
               </div>
               <div class="opt-actions">
                 ${optBtn("hdd_apm", d.id, "254", L("APM 254 (Tam Hız)", "APM 254 (Max Perf)", lang), !diskMaint)}
                 ${optBtn("hdd_apm", d.id, "128", L("APM 128 (Dengeli)", "APM 128 (Balanced)", lang), !diskMaint)}
                 ${optBtn("hdd_apm", d.id, "off", L("APM Kapalı", "Disable APM", lang), !diskMaint)}
                 ${apmRec ? optBtn("hdd_apm", d.id, "rollback", L("APM Geri Al", "Revert APM", lang), !diskMaint) : ""}
               </div>
               ${
                 activeDefrag?.repair_summary?.output
                   ? `<pre class="defrag-output">${e(String(activeDefrag.repair_summary.output))}</pre>`
                   : ""
               }
             </article>`
          : ""
      }
    </section>

    <article class="card opt-history">
      <div class="section-title"><div><h2>${L("Uygulanan optimizasyonlar ve geri alma (Rollback)", "Applied optimizations &amp; rollback", lang)}</h2><p>${L("Değiştirilen ayarların önceki değerleri yerel SQLite veritabanında saklanır", "Previous setting values are archived locally in SQLite for safe rollback", lang)}</p></div><span class="small-count">${state?.optimizations?.length ?? 0}</span></div>
      ${
        state?.optimizations?.length
          ? state.optimizations
              .map(
                (rec) => `<div class="opt-history-row">
                  <div><strong>${e(translateOptimizationTitle(rec, lang))}</strong><small class="mono">${e(rec.previous_value)} → ${e(rec.applied_value)} · ${date(rec.updated_at)}</small></div>
                  <button type="button" class="button compact quiet" data-rollback-key="${e(rec.key)}" data-rollback-target="${e(rec.target)}" ${!sysLive ? "disabled" : ""}>${L("Önceki Değere Dön", "Revert", lang)}</button>
                </div>`,
              )
              .join("")
          : empty(L("Henüz değiştirilen ayar yok", "No modified settings yet", lang), L("Bu cihazda SSD Sentinel ile uygulanan bir sistem/disk değişikliği bulunmuyor.", "No system or drive tuning changes have been recorded yet.", lang), "bolt")
      }
    </article>
    </details>`;
}
