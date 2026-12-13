import { L } from "../i18n.ts";
import { escape as e } from "../ui.ts";
import { fmtVolume, pill } from "./helpers.ts";

const SAFE_IMAGE_DATA_URL_RE =
  /^data:image\/(?:png|jpeg|jpg|webp|gif|bmp);base64,[A-Za-z0-9+/=\s]+$/i;

export function safeImageDataUrl(url: string | null | undefined): string | null {
  const trimmed = (url ?? "").trim();
  if (!trimmed || !SAFE_IMAGE_DATA_URL_RE.test(trimmed)) return null;
  return trimmed;
}

export interface DryRunSpec {
  mode: "read_only" | "mutating" | "system";
  target: string;
  apis: string;
  writeBudget?: string;
  rollback: string;
  confirmationToken?: string;
  steps?: string[];
}

export function renderDryRunBox(dryRun?: DryRunSpec): string {
  if (!dryRun) return "";
  const isReadOnly = dryRun.mode === "read_only";
  const badge = isReadOnly
    ? pill(L("Salt-Okunur · 0 Yazma", "Read-Only · 0 Writes"), "ok")
    : pill(L("Etki Önizlemesi (Dry-Run)", "Dry-Run Impact Preview"), "warning");
  return `<div class="dry-run-box" role="region" aria-label="${L("İşlem etki önizlemesi", "Operation dry-run preview")}">
    <div class="dry-run-head">
      <span class="eyebrow">${L("YÜRÜTME PLANI", "EXECUTION MANIFEST")}</span>
      ${badge}
    </div>
    <dl class="dry-run-kv">
      <dt>${L("Hedef", "Target")}</dt><dd class="mono">${e(dryRun.target)}</dd>
      <dt>${L("API / Çağrı", "API / Path")}</dt><dd class="mono">${e(dryRun.apis)}</dd>
      ${dryRun.writeBudget ? `<dt>${L("Yazma Bütçesi", "Write Scope")}</dt><dd>${e(dryRun.writeBudget)}</dd>` : ""}
      <dt>${L("Geri Alma", "Rollback")}</dt><dd>${e(dryRun.rollback)}</dd>
      ${dryRun.confirmationToken ? `<dt>${L("IPC Token", "IPC Token")}</dt><dd><code class="mono">${e(dryRun.confirmationToken)}</code></dd>` : ""}
    </dl>
    ${
      dryRun.steps?.length
        ? `<ul class="dry-run-steps">${dryRun.steps.map((s) => `<li>${e(s)}</li>`).join("")}</ul>`
        : ""
    }
  </div>`;
}

export function describeOptimization(
  action: string,
  target: string,
  value: string,
): [string, string] {
  if (action === "write_cache")
    return [
      value === "rollback"
        ? L("Donanım yazma önbelleğini geri al?", "Revert hardware write cache?")
        : value === "enable"
          ? L("Donanım yazma önbelleğini etkinleştir?", "Enable hardware write cache?")
          : L("Donanım yazma önbelleğini kapat?", "Disable hardware write cache?"),
      L(
        "Disk denetleyicisi yazma önbelleği IOCTL komutu ile güncellenecek. Etkin durum hızı artırır ancak ani elektrik kesintisinde önbellekteki veri kaybolabilir; önceki ayar SQLite kaydından geri alınabilir.",
        "Updates the storage controller write cache policy via Win32 IOCTL. Previous state is archived in SQLite for rollback.",
      ),
    ];
  if (action === "ntfs_trim")
    return [
      value === "rollback" ? L("TRIM ayarını geri al?", "Revert TRIM setting?") : L("Windows TRIM etkinleştirilsin mi?", "Enable Windows TRIM?"),
      L(
        "NTFS DisableDeleteNotify kayıt defteri/fsutil ayarı güncellenecek ve önceki değer geri alma kaydına eklenecek.",
        "Updates Windows NTFS DisableDeleteNotify via fsutil and logs the prior state for rollback.",
      ),
    ];
  if (action === "pcie_aspm")
    return [
      value === "rollback"
        ? L("PCIe ASPM güç ayarını geri al?", "Revert PCIe ASPM power setting?")
        : L("PCIe bağlantı güç tasarrufu (ASPM) güncellensin mi?", "Update PCIe Link Power Management (ASPM)?"),
      L(
        "Etkin Windows güç planında PCI Express ASPM politikası powercfg ile güncellenecek. Tam performans düşük gecikme sağlar ancak dizüstü pil süresini azaltabilir.",
        "Updates active power plan PCIe ASPM setting via powercfg. Maximum Performance improves NVMe wake latency at modest battery cost.",
      ),
    ];
  if (action === "hibernation")
    return [
      value === "rollback"
        ? L("Hazırda bekletme ayarını geri al?", "Revert hibernation setting?")
        : value === "off"
          ? L("Hazırda bekletme (hiberfil.sys) kapatılsın mı?", "Disable hibernation (hiberfil.sys)?")
          : L("Hazırda bekletme etkinleştirilsin mi?", "Enable hibernation?"),
      L(
        "Windows hiberfil.sys dosyası kapatılırsa disk alanı kazanılır ve uyku yazma aşınması azalır; ancak Windows 'Hazırda Beklet' seçeneği devre dışı kalır.",
        "Disabling hiberfil.sys frees drive capacity and reduces SSD hibernation writes, while turning off Windows Hibernate.",
      ),
    ];
  if (action === "hdd_apm")
    return [
      value === "rollback"
        ? L("HDD APM seviyesini geri al?", "Revert HDD APM level?")
        : L("HDD Gelişmiş Güç Yönetimi (APM) ayarlansın mı?", "Set HDD Advanced Power Management (APM)?"),
      L(
        `Seçilen HDD (${target}) için smartctl üzerinden APM seviyesi '${value}' gönderilecek. 254 kafa park etmeyi ve tıklama sesini azaltır.`,
        `Applies APM level '${value}' to HDD ${target} via smartctl. Level 254 reduces frequent head parking.`,
      ),
    ];
  function targetVolumeLabel(rawTarget: string): string {
    const idx = rawTarget.indexOf(":");
    const raw = idx >= 0 ? rawTarget.slice(idx + 1) : rawTarget;
    return fmtVolume(raw);
  }
  const vol = targetVolumeLabel(target);
  if (action === "apply_op")
    return [
      L(`SSD Over-Provisioning (%${value}) ayrılsın mı?`, `Reserve ${value}% SSD Over-Provisioning?`),
      L(
        `${vol} bölümü güvenli miktarda küçültülerek disk sonunda ayrılmamış yedek alan bırakılacak ve TRIM uygulanacak. Küçültme sonrası en az 10 GiB boş alan korunur. Önce güncel yedeğinizi doğrulayın.`,
        `Safely shrinks volume ${vol} to leave unallocated spare space and trims it (preserving >=10 GiB free). Verify backups first.`,
      ),
    ];
  if (action === "reclaim_op")
    return [
      L("Ayrılmamış OP alanını bölüme geri kat?", "Reclaim Over-Provisioning space?"),
      L(
        `${vol} bölümü arkasındaki bitişik ayrılmamış alan kadar genişletilecek.`,
        `Extends volume ${vol} back into contiguous unallocated space.`,
      ),
    ];
  if (action === "guard_tail")
    return [
      L(`Ölü kuyruk bölgesi (%${value}) bölüm dışına çıkarılsın mı?`, `Trim degraded tail zone (${value}%) out of partition?`),
      L(
        `${vol} bölümü sondan %${value} küçültülerek bozuk veya yavaş LBA izleri ayrılmamış koruma alanına bırakılacak. İşlem sonrası en az 10 GiB boş alan korunur ve geri alınabilir.`,
        `Shrinks volume ${vol} by ${value}% at the tail so degraded LBAs stay unallocated (preserves >=10 GiB free, reversible).`,
      ),
    ];
  if (action === "expand_tail")
    return [
      L("Kırpılan kuyruk alanını bölüme geri kat?", "Reclaim guarded tail space?"),
      L(
        `${vol} bölümü arkasındaki koruma alanı kadar yeniden genişletilecek.`,
        `Extends volume ${vol} back into guarded trailing space.`,
      ),
    ];
  if (action === "release_quarantine")
    return [
      L("HDD karantina kalkanı kaldırılsın mı?", "Remove HDD quarantine shield?"),
      L(
        `${vol} üzerindeki .ssd-sentinel-quarantine koruma dosyaları silinecek ve bu bozuk sektör bölgesi yeniden NTFS boş alanına açılacak.`,
        `Removes .ssd-sentinel-quarantine marker files on ${vol} so those clusters become allocatable again.`,
      ),
    ];
  if (action === "long_paths")
    return [
      value === "rollback"
        ? L("Windows uzun yol ayarı geri alınsın mı?", "Revert Windows Long Paths setting?")
        : value === "enable"
          ? L("Windows Uzun Yol Desteği (>260 karakter) açılsın mı?", "Enable Windows Long Paths (>260 chars)?")
          : L("Windows Uzun Yol Desteği kapatılsın mı?", "Disable Windows Long Paths?"),
      L(
        "HKLM\\SYSTEM\\CurrentControlSet\\Control\\FileSystem\\LongPathsEnabled kayıt değeri güncellenecek. Derin node_modules ve Cargo/Rust yollarındaki 260 karakter hatalarını önler; önceki değer SQLite kaydından geri alınabilir.",
        "Updates HKLM\\...\\FileSystem\\LongPathsEnabled to prevent 260-character path failures in deep node_modules and Cargo trees; archived in SQLite for rollback.",
      ),
    ];
  if (action === "ntfs_8dot3")
    return [
      value === "rollback"
        ? L("NTFS 8.3 kısa dosya adı ayarı geri alınsın mı?", "Revert NTFS 8.3 short-name setting?")
        : value === "disable"
          ? L("NTFS 8.3 kısa dosya adı üretimi kapatılsın mı?", "Disable NTFS 8.3 short-name creation?")
          : L("NTFS 8.3 ayarı birim bazlı varsayılana alınsın mı?", "Restore NTFS 8.3 default (per-volume)?"),
      L(
        "fsutil behavior set disable8dot3 komutu uygulanacak. Küçük dosya yoğun npm/pip/Cargo kurulumlarında metadata I/O yükünü azaltır; önceki ayar geri alınabilir.",
        "Runs fsutil behavior set disable8dot3 to cut metadata I/O overhead during npm/pip/Cargo installs; reversible via SQLite rollback.",
      ),
    ];
  if (action === "compact_wsl_vhdx")
    return [
      L("WSL2 / Docker VHDX sıkıştırılsın mı?", "Compact WSL2 / Docker VHDX?"),
      L(
        `Önce çalışan WSL/Docker oturumları kapatılacak (wsl --shutdown), ardından ${target} üzerinde salt-okunur bağlama + diskpart compact vdisk çalıştırılarak kullanılmayan boş alan geri kazanılacak. Çalışan konteyner veya açık WSL terminallerinizi kaydedin.`,
        `Stops active WSL/Docker instances (wsl --shutdown), then attaches ${target} read-only and runs diskpart compact vdisk to reclaim sparse blocks. Save open WSL work first.`,
      ),
    ];
  return [
    L("Optimizasyon onaylansın mı?", "Confirm optimization?"),
    L(
      `Hedef ${target} üzerinde ${action}=${value} işlemi uygulanacak.`,
      `Applies ${action}=${value} on target ${target}.`,
    ),
  ];
}

export function optimizeApiFor(action: string): string {
  switch (action) {
    case "write_cache":
      return "IOCTL_DISK_GET/SET_CACHE_INFORMATION";
    case "ntfs_trim":
      return "fsutil.exe behavior set DisableDeleteNotify";
    case "pcie_aspm":
      return "powercfg.exe /setacvalueindex (PCIe ASPM)";
    case "hibernation":
      return "powercfg.exe /hibernate";
    case "hdd_apm":
      return "smartctl.exe -s apm";
    case "apply_op":
    case "guard_tail":
      return "Resize-Partition (shrink >=10 GiB reserve) + defrag /L";
    case "reclaim_op":
    case "expand_tail":
      return "Resize-Partition (extend)";
    case "release_quarantine":
      return "Remove .ssd-sentinel-quarantine markers";
    case "long_paths":
      return "RegSetKeyValueW (HKLM\\...\\FileSystem\\LongPathsEnabled)";
    case "ntfs_8dot3":
      return "fsutil.exe behavior set disable8dot3";
    case "compact_wsl_vhdx":
      return "wsl.exe --shutdown + diskpart.exe /s (attach vdisk readonly + compact vdisk)";
    default:
      return action;
  }
}
