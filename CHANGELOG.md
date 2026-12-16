# Changelog

All notable changes to **SSD Sentinel** are documented in this file.

## [Unreleased]

## [v1.13.0] — 2026-12-16

### Highlights
- Windows users can opt into high-write tray alerts for the current session. The notification separates per-drive SMART totals from system-wide process I/O.
- Thanks to @m3lonxd for preserving hidden file names on restore and Linux file modification times on refresh, filtering eMMC hardware partitions and correcting Linux package permissions and install checks (#26–#30).

### Added
- **Space Map Size/Category Filters & Native Linux GUI Tab (`src-tauri/src/space_map/`, `cli/`, `native_gui/views/space.rs`):**
  - Added `--min-size <SIZE>` (supporting plain bytes and `B`/`KB`/`KiB`/`MB`/`MiB`/`GB`/`GiB`/`TB`/`TiB`) and `--category <CAT>` (`source_code`, `archives_images`, `media`, `documents`, `databases_models`, `binaries_packages`, `other`) filtering to `space_map::SpaceScanOptions`, `Core::analyze_space_with_options`, and `--cli space` (`docs/CLI.md`).
  - Added a dedicated `Space Map` (`Alan Haritası`) tab to the Linux pure-Rust GUI (`src-tauri/src/native_gui/views/space.rs`) with XDG folder picker, size/category filter controls, category breakdown bars, and top directories/files views.
- **Prometheus Build Metadata Gauge (`src-tauri/src/exporter/metrics.rs`):**
  - Exposed `ssd_sentinel_build_info{version="..."} 1` on `/metrics`.
- **Expanded Cross-Platform Test Suite (`src-tauri/src/`, `src-tauri/tests/space_map_cli.rs`, `tests/views.test.ts`):**
  - Added unit tests across refactored Rust submodules (`media_repair`, `forensics`, `recovery`, `tiering`, `surface_heal`, `dev_workspace`, `nvme_ioctl`, `monitor`, `space_map`, `cli`, `model`, `jobs`, `platform`) and core modules (`optimize`, `paths`, `report`, `surface_triage`, `store`, `linux_udisks`, `platform_linux`, `cow_fs`, `usb_bridge`, `native_gui/views/space.rs`), plus `tests/views.test.ts` (`overview`, `smart`, `history`, `tools`, `shell`, `modals`, `tiering`, `recovery`, `helpers`) and `src-tauri/tests/space_map_cli.rs`.

### Changed
- **Backend & Frontend Modularization (`docs/ARCHITECTURE.md`):**
  - Decomposed large Rust modules into focused submodule directories (`core/`, `media_repair/`, `forensics/`, `recovery/`, `tiering/`, `surface_heal/`, `dev_workspace/`, `nvme_ioctl/`, `monitor/`, `space_map/`, `exporter/`, `cli/`, `model/`, `jobs/`, `platform/`, `optimize/`), with `core/` split across `mod.rs`, `discovery.rs`, `preferences.rs`, `recovery_ops.rs`, `tiering_ops.rs`, and `workspace_ops.rs`; split `src/style.css` into ordered `src/styles/*.css` sheets, and extracted frontend renderers and modal helpers from `src/main.ts` into `src/views/*.ts`.
  - Updated `tools/gen_backend_i18n.mjs` test-block detection and `tools/check_i18n.mjs` recursive `src/**/*.ts` scanning.
- **Read-Only Parallel Space Breakdown (`src-tauri/src/space_map/`, `--cli space`):**
  - Added strictly read-only multi-threaded directory/file space analyzer & bounded-depth treemap (`--cli space [--path <DIR>] [--depth <N>] [--top <N>] [--same-fs] [--json]` and `Core::analyze_space_breakdown`) reusing `cow_fs::HardlinkTracker` `(dev, ino)` deduplication, mount/Btrfs subvolume boundary checks (`--same-fs`), symlink loop immunity (`symlink_metadata`), top directories/files ranking, and extension/category summaries.
- **Native Linux NVMe & ATA `ioctl` SMART (`src-tauri/src/nvme_ioctl.rs`):**
  - Added strictly read-only Linux `NVME_IOCTL_ADMIN_CMD` (NVMe SMART/Health Log Page `0x02`, Error Info `0x01`, Self-Test `0x06`, Identify Controller/Namespace) and `SG_IO` (`0x2285`) ATA PASS-THROUGH(16) (`SMART READ DATA` `0xD0`, `SMART READ THRESHOLDS` `0xD1`, `SMART RETURN STATUS` `0xDA`, `IDENTIFY DEVICE` `0xEC`) telemetry with 512-byte ATA checksum validation, strict `/dev/nvme*n*` / `/dev/sd*` + `S_IFBLK` checks in `linux_priv.rs`, and automatic fallback to `smartctl` / `usb_bridge` for USB bridges, RAID controllers, `ENOTTY`/`EINVAL`, and unprivileged sessions (`EACCES`/`EPERM`).
- **CoW, Hardlink & Btrfs Subvolume Awareness (`src-tauri/src/cow_fs.rs`):**
  - Added `HardlinkTracker` (`(dev, ino)` deduplication via Unix `MetadataExt` and Win32 `GetFileInformationByHandle`), Linux `BTRFS_SUPER_MAGIC` / subvolume root (`ino == 256`) / `st_dev` boundary detection, and `FICLONE` reflink probing integrated into `tiering.rs` and `dev_workspace.rs` so multi-hardlink trees are never double-counted, external hardlinks do not overstate reclaimable bytes, and cross-subvolume moves/deletes are blocked.
- **USB Bridge `smartctl` Auto-Probing & SQLite Cache (`src-tauri/src/usb_bridge.rs`):**
  - Added ordered `smartctl -d` bridge probing (`sat`, `sat,12`, `sntjmicron`, `sntrealtek`, `sntasmedia`, `usbjmicron`, `usbcypress`, `usbsunplus`) integrated into `core.rs` and `platform_linux.rs` sysfs USB `idVendor:idProduct` discovery, persisted in SQLite `usb_bridge_cache` (`store.rs`) with TTL expiry and automatic invalidation fallback.
- **Headless Watcher (`--cli watch`), Multi-Target Webhooks & Prometheus Exporter (`--cli exporter`):**
  - Added `src-tauri/src/monitor.rs` implementing `--cli watch` (`--interval`, `--warn-temp`, `--crit-temp`, `--min-health`, `--webhook`, `--webhook-format generic|discord|slack|ntfy|gotify|telegram`, `--telegram-chat-id`, `--cooldown`, `--notify-recovery`, `--once`, `--json`) with per-drive state-transition + cooldown alert deduplication, immediate escalation, strict `http://`/`https://` URL validation, and graceful `SIGINT`/`SIGTERM`/Ctrl-C shutdown.
  - Added `src-tauri/src/exporter.rs` implementing `--cli exporter` (`--bind`, `--interval`, `--warn-temp`, `--crit-temp`, `--min-health`, `--once`) using `std::net::TcpListener` with zero external HTTP server crates, background cached telemetry refresh, `/metrics` + `/healthz` endpoints, and Prometheus label value escaping (`\`, `"`, `\n`).
  - Added [`packaging/monitoring/grafana-dashboard.json`](packaging/monitoring/grafana-dashboard.json) alongside reference systemd user units [`packaging/linux/ssd-sentinel-watch.service`](packaging/linux/ssd-sentinel-watch.service) and [`packaging/linux/ssd-sentinel-exporter.service`](packaging/linux/ssd-sentinel-exporter.service).
- **Dedicated Console CLI Binary (`ssd-sentinel-cli`):** Shipped a companion console-subsystem binary (`src-tauri/src/bin/ssd_sentinel_cli.rs`) with clean PowerShell/CMD stdout, pipe redirection, and exit codes alongside `--cli check [--warn-temp] [--crit-temp] [--min-health] [--json]` (`0=OK`, `1=WARNING`, `2=CRITICAL`, `3=ERROR`) and `systemd --user` timer templates (`packaging/linux/ssd-sentinel-check.{service,timer}`).
- **Cross-Platform Storefront, Docs & Packaging Manifests:** Added [`ROADMAP.md`](ROADMAP.md), [`docs/CLI.md`](docs/CLI.md), [`docs/HEALTH_SCORING.md`](docs/HEALTH_SCORING.md), updated [`README.md`](README.md), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), [`docs/SAFETY_SPEC.md`](docs/SAFETY_SPEC.md), [`docs/VERIFICATION.md`](docs/VERIFICATION.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), [`SECURITY.md`](SECURITY.md), GitHub Pages `site/linux/` & `site/cli/`, `v1.12.0` WinGet & Scoop manifests (`packaging/winget/yuefdev.SSDSentinel/1.12.0/`, `packaging/scoop/ssd-sentinel.json`), AUR `PKGBUILD` & `PKGBUILD-bin`, and CI release automation hooks.

### Fixed
- **False read errors in the file-sampling surface scan (`src-tauri/src/jobs/area.rs`, `jobs/mod.rs`):**
  - Without admin rights the scan sampled root-only files (`/etc/shadow`, `/etc/sudoers`, a `0600` `swapfile`) and reported `Permission denied (os error 13)` as bad zones and damaged files on a healthy drive. Sampling now only picks files the current account can open and skips `swapfile` / `swap.img`; permission, vanished/truncated-file, identity-change and (Windows) sharing-violation errors are recorded in `skipped_files` instead of painting zones red. Real I/O faults (e.g. `EIO`) are still reported as read errors.
- **Rust Security, Parser, Overflow & Concurrency Fixes (`src-tauri/src/`):**
  - Fixed UTF-8 byte-slice panic in `monitor/webhook.rs` (`validate_webhook_url`) and char-boundary panic in `recovery/codecs.rs` (`decode_hex`); trimmed leading whitespace and blocked Windows verbatim/forward-slash UNC paths in `tiering/firewall.rs`.
  - Guarded EBML header addition overflow in `media_repair/mkv.rs`, fixed trailing 3-byte Annex-B start code off-by-one in `media_repair/h264.rs`, required `bf_size >= expected_end` for RLE BMP headers in `media_repair/bmp.rs`, and removed panicking `unwrap()` / unchecked AVI step addition in `media_repair/riff.rs`.
  - Tracked running max end and saturating arithmetic in `surface_triage::dead_zones`, aligned zero-length bounds and filtered non-finite latencies in `plan_regions`, and added default threshold fallback when `LatencyBaseline` lacks a median.
  - Clamped `jobs/area.rs` block progress to 100 and replaced panicking `unwrap()` calls across `jobs/`, `model/forecast.rs`, and `cow_fs.rs` (`saturating_add` in `HardlinkTracker::reclaimable_bytes`).
  - Fixed `core/` volume/config edge cases: stripped `\\?\` verbatim prefixes in `resolve_source_volume`, replaced fixed `preferences.json.tmp` with unique temp filenames cleaned up on error in `write_preferences`, and removed an unreachable duplicate English branch in `require_write_unlocked`.
- **Exporter, CLI, Linux Privilege, Tiering, Space Map & Native GUI Fixes:**
  - Bounded `exporter/mod.rs` HTTP header reads to 16 KiB, capped concurrent connection threads, and sanitized non-finite `scrape_duration_secs` in `exporter/metrics.rs`; added `--version` / `-V` support in `cli/mod.rs`.
  - Required executable permission bits in `linux_priv::resolve_smartctl_trusted`, rejected `i64`-overflowing offsets in `read_raw_device_chunk`, mapped signal-killed `smartctl` status to `255`, and guarded negative timespec values in `platform_linux::monotonic_ns`.
  - Added POSIX mount-point filtering and dropped relative paths in `dev_workspace/wsl.rs`, supported forward-slash Linux game paths in `tiering/scoring.rs`, and normalized case/leading dots in `space_map/format.rs`.
  - Fixed `native_gui/linux_desktop.rs` SemVer prerelease numeric comparison (`version_gt`), full-URL whitespace/control/backslash validation, `open_url_or_path` leading-dash/control-char rejection, and partial `.part` download cleanup on I/O errors.
- **Frontend XSS Escaping, Formatters & Modal Hardening (`src/`):**
  - Escaped backend error strings, disk/health attributes, companion offload labels, and `helpers.options` / `jobProgress` inputs in `views/{performance,shell,tiering,helpers}.ts`.
  - Hardened `helpers.date` invalid-timestamp handling, `durationText` negative/non-finite guards, `ui.ts` `bytes`/`checkpointProgress`/`devEnvSnippet` validation, `modals.ts` `data:image/` scheme verification, and `main.ts` open-dialog `showModal` + `fmtVolume` confirmation formatting.
- **Linux Hardening, `native_gui` Contract Alignment & CLI Isolation:** Hardened Polkit `S_IFBLK` / TOCTOU checks, UDisks2 SMART units, `/proc/self/mountinfo` UTF-8 decoding, `io_uring` EOF/drain loops, and updater URL validation (`PR #6`); fixed `native_gui` benchmark/surface/recovery/optimize/smart payloads and `tiering.rs` `summary_en`; replaced `--cli bench` `preferences.json` mutation with RAII `EphemeralWriteUnlock`; honored `--data-dir`, `--smartctl`, `--portable`, and bundled Windows `smartctl.exe`; and made `tools/gen_backend_i18n.mjs` scan subdirectories recursively (`960` pairs).

## [v1.12.1] — 2026-12-07

### Fixed
- **Windows NVMe SMART fallback on `smartctl.exe` crashes (`0xC0000409` / code `3221226505`):** Added a read-only native Win32 NVMe fallback (`IOCTL_STORAGE_QUERY_PROPERTY`) decoding Identify Controller, Identify Namespace, SMART/Health Log (`0x02`), Error Information Log (`0x01`), and Device Self-test Log (`0x06`) when `smartctl.exe` crashes or returns incomplete NVMe data, including live identity checks, log reads, and surface watchdog polls.
- **Actionable NTSTATUS crash diagnostics & deduplication:** Report Windows crash exit codes (`>= 0x80000000`) with both hex and decimal values (e.g. `0xC0000409 / 3221226505`), include the first `stderr` line on non-JSON failures, and group repeated per-drive failures instead of repeating the same message across `/dev/pd*` and scan passes.
- **English backend error translation:** Fixed `src/i18n_backend.ts` so `/dev/pd*` prefixed errors and repeated parenthesised messages no longer leak Turkish text into the English UI.

## [v1.12.0] — 2026-12-03

### Added
- **Full Linux Port (`eframe`/`egui` + `--cli` + Universal Packaging):**
  - Pure-Rust native Linux desktop GUI (`src-tauri/src/native_gui/`) using `eframe`/`egui` (`wayland-dlopen`, `x11-dl`, `wayland-csd-adwaita`, `rfd` XDG Desktop Portal pickers, XDG `color-scheme` theme detection) with zero WebKitGTK, GTK, Qt, OpenSSL, or `libdbus` shared-library runtime dependencies (verified via `ldd` in CI).
  - Pure-Rust `zbus` `StatusNotifierItem` tray integration with **Vanilla GNOME 50 Tray Guard** (`has_status_notifier_watcher`) so closing exits cleanly when no tray host exists.
  - Zero-root hardware & SMART telemetry via `/sys/block`, `/sys/class/nvme`, `/proc/self/mountinfo`, `/proc/diskstats`, and `org.freedesktop.UDisks2` (`src-tauri/src/linux_udisks.rs`, `platform_linux.rs`).
  - On-demand Polkit privilege-separated helper (`pkexec ssd-sentinel --privileged-helper` in `src-tauri/src/linux_priv.rs`) with typed stdio JSON-RPC `HelperOp` allowlists for `smartctl`, `FITRIM`, sysfs tuning, `hdparm`, `fstrim.timer`, raw `O_DIRECT` sector reads, `btrfs check --readonly`, and `btrfs filesystem defragment`.
  - Asynchronous `io_uring` + 4K-aligned `O_DIRECT` benchmark engine (`src-tauri/src/io_linux.rs`) with graceful fallback to `pread`/`pwrite` + `POSIX_FADV_DONTNEED`, plus `FS_IOC_FIEMAP` extent mapping.
  - Linux recovery & forensics (`src-tauri/src/forensics.rs`, `recovery.rs`): Btrfs (`/.snapshots`, `<mount>/.snapshots`), ZFS (`.zfs/snapshot`), and Timeshift (`/run/timeshift/backup`) snapshot discovery, XDG `.trashinfo` / `.desktop` / Steam / Lutris / Heroic reconstruction, and raw NTFS `$MFT` / carving support.
  - Headless `--cli` mode (`src-tauri/src/cli.rs`) supporting `status`, `perf`, `smart`, `bench`, `dev`, `tier`, and `report` (`--json`, `--snapshot-dir`, `--redact`, `--confirm`, `--size-mib`).
  - Automated Linux CI and release packaging (`.deb`, `.rpm`, `.AppImage`, `ssd-sentinel-<ver>-linux-x86_64.tar.gz` with `install-portable.sh`, `SHA256SUMS-linux.txt`, and SLSA build provenance) alongside [`docs/LINUX.md`](docs/LINUX.md).
- **HDD Quick Open (Windows):** opt in to prepare the supported HDD app you switch to most. Your existing shortcut stays the same. Reads are capped at 16 MiB per pass and usage counts stay local.
- Open a local folder in a lightweight Shell window or choose local files for a one-off, read-only preparation.
- File recovery results are paginated. Search by name, folder, or extension and keep selections across pages.
- Screenshots and editable project files sort ahead of caches and build output. Both have their own filters.

### Security
- Updated `cookie` to `0.18.3` (`RUSTSEC-2026-0594`).

## [v1.11.0] — 2026-11-28

### Added
- **Windows x64 Portable `.zip` Edition:** Shipped `SSD-Sentinel_<version>_x64-portable.zip` (extract anywhere and run `ssd-sentinel.exe`). When `portable.txt` / `portable`, `--portable`, or `SSD_SENTINEL_PORTABLE=1` is present, `desktop::resolve_storage_paths` isolates SQLite (`history.sqlite3`), `preferences.json`, WebView2 (`webview2\`), and downloaded updates (`updates\`) strictly inside `<exe_dir>\data\` with zero `%LOCALAPPDATA%` writes (`tauri.conf.json` defers window creation to `.setup()`). Added Settings **Storage mode** indicator, SHA-256 verified portable `.zip` update flow, `tools/package_portable.ps1` (`npm run desktop:portable`), and CI release packaging + SLSA provenance attestation.
- **Anti-Regression i18n Guardrails:** Added `npm run check:i18n` (`tools/check_i18n.mjs`) and `npm run gen:i18n` (`tools/gen_backend_i18n.mjs`), `tests/i18n_backend.test.ts`, and a full-DOM Playwright **English purity sweep** across all 8 views (`tools/smoke_tauri.mjs`), wired into CI and Release workflows.
- **Linux Release Assets (Backported via Release Automation):** Attached `ssd-sentinel_1.11.0_amd64.deb`, `ssd-sentinel-1.11.0-1.x86_64.rpm`, `SSD-Sentinel-1.11.0-x86_64.AppImage`, `ssd-sentinel-1.11.0-linux-x86_64.tar.gz`, and `SHA256SUMS-linux.txt` with SLSA provenance attestation to the `v1.11.0` GitHub Release.

### Fixed
- **Complete English Localization:** Localized Rust job progress phases (`phase_bi`), Autopilot Safe Profile steps/scope & HDD/SSD advisories, pinpoint surface repair results/advice/scope, optimization messages/errors, tray notifications (`format_event_notification`), HTML reports (`report.rs`), `space-*` free-space alerts, deleted app categories/sources, `ReadFile` dry-run label, and added UI-boundary translation (`src/i18n_backend.ts`) for previously saved SQLite history/optimizations and forensic/media-repair output.

## [v1.10.3] — 2026-11-27

### Fixed
- **Administrator-mode drive detection ("No drives detected"):** Added `parse_scan_devices` to safely skip elevated controller `open_error` entries and missing `type` hints, built a `--scan-open` → `--scan` → Win32 `/dev/pd{N}` fallback chain with `-d`-less auto-detect retry in `probe_smart_target`, and introduced live-only `deduplicate_live_aliases` (`core.rs`) to merge Windows `/dev/csmi*`, `/dev/nvme*`, `/dev/pd*`, and `/dev/sd*` aliases of the same physical drive (preferring complete non-CSMI reads) while keeping strict replay and real identity-conflict rejections intact.
- **Admin/UAC `smartctl.exe` path normalization:** Added `strip_verbatim_prefix` (`\\?\` stripping) and an executable-sibling `smartmontools/bin/smartctl.exe` fallback in `desktop.rs`.

## [v1.10.2] — 2026-11-27

### Fixed
- **Reliable Windows disk & volume mapping:** Added Win32 `StorageDeviceIdProperty` (VPD Page 0x83 EUI-64/WWN/NGUID/SCSI Name String) and NVMe `Identify Controller` / `Identify Namespace` (`StorageAdapterProtocolSpecificProperty` / `StorageDeviceProtocolSpecificProperty`) queries alongside `\\.\PhysicalDrive0..31` fallback discovery, `DRIVE_REMOVABLE` USB SSD support, and same-disk multi-extent handling.
- **3-tier deterministic S3 physical matching:** Added normalized model matching (stripping `"NVMe "`/`"ATA "`/`"SCSI "` prefixes, device suffixes, and 16-char SCSI truncation), SATA hex-encoded and 16-bit byte-swapped serial decoding, `nvme_nguid` + `wwn` support, and a non-contradictory unique model + exact byte-capacity + bus fallback while still rejecting collisions and duplicate identities.
- **ReTrim alignment, serial redaction & granular diagnostics:** Aligned `ReTrim` validation (`os_model`, `-ExpectedDiskNumber`, normalized matching), redacted `nvme_serial` in diagnostic exports, and surfaced distinct messages for missing identity, matched disks without drive letters, non-admin access, and RAID/VMD collisions.

### Added
- **Startup auto-update check & banner:** Live sessions check GitHub Releases once on launch (disabled in snapshot replay, toggleable via Settings → `auto_check_updates`, default `true`) and display a dismissible top banner with one-click SHA-256 verified install.

## [v1.10.1] — 2026-11-26

### Fixed
- **NSIS installer language auto-detection:** Reordered `bundle.windows.nsis.languages` to `["English", "Turkish"]` (with `displayLanguageSelector: false`) so Turkish Windows auto-selects Turkish while English and all other Windows locales automatically use English installer buttons and dialogs instead of falling back to Turkish.
- **OS UI language auto-detection in Rust & Tray:** Added Win32 `GetUserDefaultUILanguage()` detection (`platform::detect_system_language`) so fresh installs without `preferences.json` match the Windows UI language across backend state, system tray menus, startup tooltip, tray notifications, and HTML report save dialogs.
- **Frontend locale detection & sync:** Defaulted `<html lang="en">` and `detectInitialLang()` fallback to English, extracted `resolveLangFromLocale`, made initial backend/frontend language sync symmetric, and added unit + Playwright `de-DE` auto-boot-to-English verification.

## [v1.10.0] — 2026-11-23

### Added
- **Default-on Read-Only Guard:** `read_only_guard` is enforced at the Rust core boundary for every mutating path (`start_job`, `disk_action`, tier relocate/rollback, `clean_dev_artifact`, `optimize`), persisted in `preferences.json`, and exposed through a toolbar + Settings **Write Guard** toggle. Every confirmation dialog now shows a structured `DryRunSpec` execution manifest before anything is written.
- **Developer Workspace & WSL2/Docker Storage Tools (`dev_workspace.rs`):** Read-only project artifact radar (`node_modules`, `target`, `.venv`, etc. paired with manifests; `.git`/`.env*` untouched), allowlisted package & local LLM model cache discovery (AI models offloadable via SHA-256 NTFS junctions, never deletable), WSL2/Docker `.vhdx` compaction (`wsl --shutdown` + `diskpart compact vdisk`), Win32 Long Paths (`LongPathsEnabled`) and NTFS 8.3 short-name controls with SQLite rollback, plus developer-focused recovery filtering.
- **NTFS safety test suite:** `ntfs_safety_integration` (fault-injected mid-copy cancel, forbidden-path firewall, read-only scanner immutability, read-only guard persistence, dev workspace archive roundtrip) plus a real cross-volume VHDX NTFS junction/rollback harness (`tools/vhdx_integration_test.ps1`).
- **Formal docs:** `docs/ARCHITECTURE.md` and `docs/SAFETY_SPEC.md`; updated `SECURITY.md`, `README.md`, `CONTRIBUTING.md`.
- **CI/CD & supply chain:** Playwright UI smoke gate, VHDX NTFS CI job, `cargo-audit` + `npm audit`, `src-tauri/deny.toml`, RC/beta/alpha pre-release channel and manual staging artifacts, SLSA build provenance attestation on tagged releases.

### Changed
- Renamed the `surface_ai` module to `surface_triage`; the diagnosis engine is a deterministic statistics + rules engine (offline) and is labelled as such.
- **Precision Storage Lab UI:** steel-cobalt interactive accent separated from emerald health status, monospace tabular telemetry, flatter bordered panels, new shield mark, refreshed screenshots; removed consumer/AI copy and sparkle icons.

### Security
- Updated `rusqlite` to 0.43 (`libsqlite3-sys` 0.40, RUSTSEC-2026-0459), `tokio` to 1.54.1 (RUSTSEC-2026-0384), `url` to 2.5.9 (RUSTSEC-2026-0592), and `rustix` to 1.1.6.

## [v1.9.0] — 2026-11-21

### Added
- **Bilingual TR / EN Interface & Tray:** Instant `TR | EN` switcher in the sidebar and Settings (`#language-setting`) persisted across `localStorage`, `preferences.json`, and Windows system tray menus/tooltips.
- **Per-Disk SMART Fault Isolation (`read_incomplete`):** Failing or unprivileged ATA/SATA SMART reads stay isolated in a non-blocking `.warning-banner` (`partial_warnings`) while healthy NVMe/SATA drives remain live (`stale: false`).
- **In-App GitHub Updater (`yuefdev/ssd-sentinel`):** Queries GitHub Releases (`check_updates`), validates download hosts against strict GitHub domains, downloads `-setup.exe`, verifies against published `SHA256SUMS.txt` before launch (`download_and_launch_update`), and opens official release notes (`open_release_url`).
- **Minimalist Desktop Icon & Matching Brand Mark:** Custom geometric obsidian + emerald squircle app icon (`icon.ico`, `icon.png`, StoreLogos, `assets/sentinel.svg`).
- **Chunked Tiering Cancellation & Cleanup Warnings:** Real-time progress reporting (`CopyProgress`), `AtomicBool` cancellation between chunks, direct non-blocked Stop button (`cancel_job`), and non-fatal `cleanup_warning` surfacing after junction/restore commits.
- **Launch & CI Infrastructure:** Automated `ci.yml` and tag-triggered `release.yml` workflows (attaching NSIS installer, `smartmontools 7.5` GPLv2+ source archive, and `SHA256SUMS.txt`).

### Changed
- Removed legacy Python v0.4 scaffolding and internal research artifacts into `_archive/` (gitignored).
- Replaced private serial fixtures with synthetic `smart-{0,1,2}.json` demo snapshots.
- Cleaned all `"AI"` promotional badges and legacy third-party naming labels across frontend views and TypeScript helpers.
- Fixed tooltip formatting so unknown metrics render `—` instead of `null`.
