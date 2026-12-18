# SSD Sentinel CLI Reference

SSD Sentinel provides a full headless command-line interface sharing the Rust safety core (`read_only_guard`, physical drive verification, SQLite persistence, and snapshot replay):

- **`ssd-sentinel-cli`** — Dedicated console-subsystem executable (clean `stdout`/`stderr`, PowerShell/CMD piping, and exit codes on Windows; identical CLI on Linux).
- **`ssd-sentinel --cli <SUBCOMMAND>`** — Embedded CLI mode inside the main desktop binary (useful on Linux single-binary installs).

---

## Invocation & Global Flags

```text
ssd-sentinel-cli <SUBCOMMAND> [OPTIONS]
ssd-sentinel --cli <SUBCOMMAND> [OPTIONS]
ssd-sentinel [GUI_OPTIONS]
```

### Global & Entrypoint Flags (`src-tauri/src/main.rs`, `src-tauri/src/bin/ssd_sentinel_cli.rs`)

| Flag | Applies To | Description |
|---|---|---|
| `-h`, `--help` | Both | Print CLI and GUI usage summary and exit (`0`) |
| `-V`, `--version` | Both | Print version (`ssd-sentinel <ver>` / `ssd-sentinel-cli <ver>`) and exit (`0`) |
| `--cli <SUBCOMMAND>` | `ssd-sentinel` | Run headless CLI without initializing WebView2 or `eframe` |
| `--privileged-helper` | `ssd-sentinel` (Linux) | Internal Polkit stdio JSON-RPC helper (`src-tauri/src/linux_priv.rs`) |
| `--hdd-folder <PATH>` | `ssd-sentinel` (Windows) | Open a local folder in a lightweight Shell window |

### Common CLI & Storage Options

| Flag | Supported Subcommands | Description |
|---|---|---|
| `--json` | `status`, `check`, `watch`, `space`, `perf`, `smart`, `bench`, `dev`, `tier`, `report` | Emit machine-readable JSON output (NDJSON lines for `watch`; `bench` always outputs JSON) |
| `--snapshot-dir <DIR>` | `status`, `check`, `watch`, `exporter`, `smart`, `tier`, `report`, `bench` | Run strictly read-only against synthetic fixture JSON files (e.g., `src-tauri/tests/fixtures`) |
| `--data-dir <DIR>` | `status`, `check`, `watch`, `exporter`, `smart`, `tier`, `report`, `bench` | Override SQLite (`history.sqlite3`) and `preferences.json` directory |
| `--smartctl <PATH>` | `status`, `check`, `watch`, `exporter`, `smart`, `tier`, `report`, `bench` | Override `smartctl` executable path |
| `--portable` | `status`, `check`, `watch`, `exporter`, `smart`, `tier`, `report`, `bench` | Resolve storage to `./data` beside the executable |
| `--redact` | `report` | Redact serial numbers, WWN/EUI-64, API keys, and `data_dir` paths |
| `--confirm` | `bench` | Required acknowledgement for Safety Invariant S1 before writing temporary benchmark payload |
| `--size-mib <256\|1024\|4096>` | `bench` | Temporary benchmark payload size in MiB (default: `256`) |
| `--warn-temp <C>` | `check`, `watch`, `exporter` | Temperature warning threshold in °C (default: `55`) |
| `--crit-temp <C>` | `check`, `watch`, `exporter` | Temperature critical threshold in °C (default: `65`, must be `>= --warn-temp`) |
| `--min-health <PCT>` | `check`, `watch`, `exporter` | Minimum remaining health percentage before warning (`0..=100`, default: `50`) |
| `--interval <SEC>` | `watch`, `exporter` | Poll / background refresh interval in seconds (`>= 1`, default: `60` for `watch`, `30` for `exporter`) |
| `--webhook <URL>` | `watch` | HTTP/HTTPS webhook endpoint for alert & recovery notifications (`http://` / `https://` only) |
| `--webhook-format <FMT>` | `watch` | Payload schema: `generic` (default), `discord`, `slack`, `ntfy`, `gotify`, `telegram` |
| `--telegram-chat-id <ID>` | `watch` | Target Telegram chat/channel ID (required when `--webhook-format telegram`) |
| `--cooldown <SEC>` | `watch` | Minimum seconds between repeat alerts for ongoing issues (`0` = transition-only, default: `900`) |
| `--notify-recovery` | `watch` | Dispatch recovery webhook notification when an alerted drive returns to `ok` |
| `--bind <ADDR>` | `exporter` | TCP socket bind address for Prometheus HTTP server (default: `127.0.0.1:9477`) |
| `--once` | `watch`, `exporter` | Run one poll/render cycle, emit output, and exit cleanly (`0`) |
| `--path <DIR>` | `space` | Root directory to analyze read-only (default: `.`) |
| `--depth <N>` | `space` | Maximum tree depth in JSON/summary breakdown (`>= 1`, default: `3`) |
| `--top <N>` | `space` | Maximum entries for top directories, top files, and extensions (`>= 1`, default: `15`) |
| `--min-size <SIZE>` | `space` | Filter out files smaller than `<SIZE>` (supports plain bytes or `B`, `KB`/`KiB`, `MB`/`MiB`, `GB`/`GiB`, `TB`/`TiB`, e.g. `1MiB`) |
| `--category <CAT>` | `space` | Restrict breakdown to one category: `source_code`, `archives_images`, `media`, `documents`, `databases_models`, `binaries_packages`, `other` |
| `--same-fs` | `space` | Stay on the starting filesystem / Btrfs subvolume (do not cross mount/subvolume boundaries) |

All value flags support both `--flag value` and `--flag=value` forms.

---

## Subcommands

### `status`
Inspects detected physical drives, health percentage, temperature, and device paths.

```bash
ssd-sentinel-cli status [--json] [--snapshot-dir <DIR>]
ssd-sentinel --cli status [--json] [--snapshot-dir <DIR>]
```

- **Default output:** One summary line per drive: `[<id>] <model> (<type>) · health <pct> · temp <°C> · written <total> · dev <device>`. `written` is the drive's lifetime host writes (`metrics.written_bytes` in the JSON) in decimal units (`B` to `TB`); a missing counter shows `—`, and a real zero shows `0 B`.
- **`--json`:** Pretty-printed full core state JSON (`disks`, `partial_warnings`, `source`, `stale`, `engine`, etc.).

### `check` (Nagios / Zabbix / Cron / systemd Health Gate)
Evaluates every detected physical drive against health and temperature thresholds and exits with monitoring-standard status codes.

```bash
ssd-sentinel-cli check [--warn-temp 55] [--crit-temp 65] [--min-health 50] [--json]
ssd-sentinel --cli check --snapshot-dir src-tauri/tests/fixtures --json
```

| Exit Code | Meaning | Trigger Condition |
|---:|---|---|
| `0` | **OK** | All drives report `ok` status, `temperature_c < --warn-temp`, `health.percent >= --min-health`, and `read_incomplete == false` |
| `1` | **WARNING** | Any drive has `read_incomplete == true`, `health.status` of `warning` or `unknown`, `temperature_c >= --warn-temp`, or `health.percent < --min-health` |
| `2` | **CRITICAL** | `stale == true`, zero drives detected, any drive has `health.status` in `["critical", "failing"]`, or `temperature_c >= --crit-temp` |
| `3` | **UNKNOWN / ERROR** | Invalid threshold flag values or core initialization error |

- **Automated Linux monitoring:** Reference user units are provided in [`packaging/linux/ssd-sentinel-check.service`](../packaging/linux/ssd-sentinel-check.service) and [`packaging/linux/ssd-sentinel-check.timer`](../packaging/linux/ssd-sentinel-check.timer).

### `watch` (Continuous Daemon & Webhook Alerting)
Polls all drives on a fixed `--interval`, tracks per-drive alert states (`ok` / `warning` / `critical`), suppresses duplicate alerts during `--cooldown`, dispatches immediate escalation alerts (`warning -> critical`), optionally sends recovery alerts (`--notify-recovery`), and exits cleanly on `SIGINT` / `SIGTERM` / `Ctrl-C`.

```bash
# Single fixture poll with JSON output
ssd-sentinel-cli watch --snapshot-dir src-tauri/tests/fixtures --once --json

# Continuous Discord alerting with recovery notifications and 15-minute cooldown
ssd-sentinel-cli watch \
  --interval 60 \
  --warn-temp 55 --crit-temp 65 --min-health 50 \
  --webhook https://discord.com/api/webhooks/... \
  --webhook-format discord \
  --cooldown 900 --notify-recovery

# Telegram Bot API alerting
ssd-sentinel-cli watch \
  --webhook https://api.telegram.org/bot<TOKEN>/sendMessage \
  --webhook-format telegram \
  --telegram-chat-id -1001234567890 \
  --notify-recovery
```

- **Strict URL validation:** `--webhook` accepts only `http://` and `https://` endpoints without embedded credentials or control characters.
- **Supported webhook formats (`--webhook-format`):** `generic`, `discord`, `slack`, `ntfy`, `gotify`, `telegram`.
- **Reference Linux systemd user unit:** [`packaging/linux/ssd-sentinel-watch.service`](../packaging/linux/ssd-sentinel-watch.service).

### `exporter` (Prometheus `/metrics` & `/healthz` Server)
Runs a lightweight zero-external-HTTP-crate (`std::net::TcpListener`) Prometheus exporter with background snapshot refreshes so `/metrics` scrapes never block on `smartctl`.

```bash
# Print one Prometheus exposition snapshot to stdout and exit
ssd-sentinel-cli exporter --snapshot-dir src-tauri/tests/fixtures --once

# Serve /metrics and /healthz continuously on localhost:9477
ssd-sentinel-cli exporter --bind 127.0.0.1:9477 --interval 30
```

- **Endpoints:** `GET /metrics` (Prometheus v0.0.4 text exposition), `GET /healthz` (JSON readiness/freshness summary), `GET /`.
- **Exported Metrics:** `ssd_sentinel_up`, `ssd_sentinel_build_info{version="..."}`, `ssd_sentinel_stale`, `ssd_sentinel_drives_total`, `ssd_sentinel_last_refresh_timestamp_seconds`, `ssd_sentinel_scrape_duration_seconds`, `ssd_sentinel_drive_check_severity`, `ssd_sentinel_drive_read_incomplete`, `ssd_sentinel_drive_health_percent`, `ssd_sentinel_drive_temperature_celsius`, `ssd_sentinel_drive_temperature_limit_celsius`, `ssd_sentinel_drive_capacity_bytes`, `ssd_sentinel_drive_power_on_hours`, `ssd_sentinel_drive_power_cycles_total`, `ssd_sentinel_drive_written_bytes_total`, `ssd_sentinel_drive_read_bytes_total`, `ssd_sentinel_drive_percentage_used`, `ssd_sentinel_drive_media_errors_total`, `ssd_sentinel_drive_unsafe_shutdowns_total`.
- **Drive temperature limit:** `ssd_sentinel_drive_temperature_limit_celsius` uses the same labels as current temperature (`id`, `device`, `model`, `type`). Only drives that report an operating limit emit a sample. The limit does not replace the configured `--warn-temp` or `--crit-temp` thresholds.
- **Grafana & systemd templates:** Import [`packaging/monitoring/grafana-dashboard.json`](../packaging/monitoring/grafana-dashboard.json) into Grafana and manage the daemon via [`packaging/linux/ssd-sentinel-exporter.service`](../packaging/linux/ssd-sentinel-exporter.service).

### `space` (Strictly Read-Only Space Breakdown & Treemap)
Walks `--path` in parallel (`std::thread::scope`) strictly read-only without following symlinks, deduplicates hardlinked `(dev, ino)` inodes so shared files are not double-counted, detects mount & Btrfs subvolume boundaries (`--same-fs`), optionally filters by minimum file size (`--min-size`) and category (`--category`), and summarizes bounded-depth directory trees, top directories/files, extensions, and categories.

```bash
ssd-sentinel-cli space [--path <DIR>] [--depth 3] [--top 15] [--min-size <SIZE>] [--category <CAT>] [--same-fs] [--json]
ssd-sentinel --cli space --path . --depth 2 --top 5 --min-size 1MiB --category media --same-fs --json
```

Supported `--min-size` units use binary/IEC multipliers (`B`, `K`/`KB`/`KiB`, `M`/`MB`/`MiB`, `G`/`GB`/`GiB`, `T`/`TB`/`TiB`). Valid `--category` values are `source_code`, `archives_images`, `media`, `documents`, `databases_models`, `binaries_packages`, and `other`.

### `perf`
Samples live per-disk throughput (MB/s), IOPS, and queue depth (`/proc/diskstats` on Linux, Win32 PDH/performance counters on Windows).

```bash
ssd-sentinel-cli perf [--json]
```

### `smart`
Displays the full SMART attribute table for a single drive matched by `id` or `device` path.

```bash
ssd-sentinel-cli smart <DISK_ID_OR_DEVICE> [--json] [--snapshot-dir <DIR>]
```

### `bench`
Runs a Direct-I/O storage benchmark (`io_uring` + `O_DIRECT` on Linux, Win32 IOCP on Windows) on the drive owning `<MOUNT_OR_LETTER>`.

```bash
ssd-sentinel-cli bench <MOUNT_OR_LETTER> [--size-mib 256] --confirm
```

- **Safety Invariant S1:** `--confirm` is mandatory; running without `--confirm` fails closed with exit code `2`.
- **Preferences Isolation:** Confirmed CLI benchmarks use an ephemeral in-memory `EphemeralWriteUnlock` guard scoped strictly to the CLI invocation and **never** alter `read_only_guard` or `minimise_to_tray` inside `preferences.json`.
- **Snapshot Replay Guard:** Snapshot replay mode unconditionally rejects benchmark writes (`core::Core::live_disk` enforces `source == "live"`).

### `dev`
Scans a directory read-only for rebuildable developer build/package caches (`node_modules`, `target`, `.venv`, etc. — `.git` and `.env*` are untouched).

```bash
ssd-sentinel-cli dev [PATH] [--json]
```

### `tier`
Analyzes hot/cold storage tiering candidates for `<DISK_ID>` on `<MOUNT_OR_LETTER>` strictly read-only.

```bash
ssd-sentinel-cli tier <DISK_ID> <MOUNT_OR_LETTER> [--json] [--snapshot-dir <DIR>]
```

### `report`
Exports a full diagnostic report as HTML or JSON.

```bash
ssd-sentinel-cli report ./report.html --redact
ssd-sentinel-cli report ./state.json --redact --json --snapshot-dir src-tauri/tests/fixtures
```

- Output is JSON if `<OUT_PATH>` ends with `.json` **or** `--json` is passed; otherwise rendered as self-contained HTML (`src-tauri/src/report.rs`).
- `--redact` strips `serial`, `os_serial`, `nvme_serial`, `serial_number`, `api_key`, `ai_api_key`, and `data_dir` fields.

---

## Data Directory & `smartctl` Resolution

CLI invocations resolve storage paths cleanly across both platforms (`src-tauri/src/cli/`):

1. **`--data-dir <DIR>`** overrides all defaults (never deleted on exit).
2. **`--snapshot-dir <DIR>`** (without `--data-dir`) uses an isolated temporary replay directory in `%TEMP%` / `/tmp` and cleans it up automatically on exit.
3. **Portable mode** (`--portable`, `SSD_SENTINEL_PORTABLE=1`, or `portable.txt`/`portable` beside the executable) stores SQLite and preferences in `<exe_dir>/data`.
4. **Default persistent location:**
   - **Windows:** `%LOCALAPPDATA%\com.ssdsentinel.desktop`
   - **Linux:** `$XDG_DATA_HOME/ssd-sentinel` (or `~/.local/share/ssd-sentinel`)

On Windows, `platform::discover_smartctl()` checks `<exe_dir>\smartmontools\bin\smartctl.exe` before falling back to `System32\smartctl.exe`.

---

## General Exit Codes

For all subcommands except `check`:

| Code | Meaning |
|---:|---|
| `0` | Success |
| `1` | Runtime error (core initialization failure, disk/mount not found, I/O or job failure) |
| `2` | CLI usage/argument error, invalid flag value, missing `--confirm` (Safety Lock S1), or unknown subcommand |

*(For `check`, exit codes follow monitoring conventions: `0=OK`, `1=WARNING`, `2=CRITICAL`, `3=ERROR`.)*
