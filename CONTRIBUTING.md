# Contributing to SSD Sentinel

Thank you for helping improve **SSD Sentinel**! Before making changes—especially to storage, recovery, or Win32 I/O modules—please review [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) and [`docs/SAFETY_SPEC.md`](docs/SAFETY_SPEC.md).

---

## First contribution without a spare drive

[Choose a first issue](docs/FIRST_CONTRIBUTIONS.md) by language and see examples of small, testable changes.

Run this from the repository root with stable Rust and a C/C++ build toolchain. The CLI reads synthetic SMART fixtures. No administrator privileges or physical drive tests are needed.

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml --no-default-features --bin ssd-sentinel-cli -- status --snapshot-dir src-tauri/tests/fixtures --json
```

Check that the output describes the recorded drives. Keep the snapshot argument in place. For a small change, pick one [open task](https://github.com/yuefdev/ssd-sentinel/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22) and check for an existing PR first.

| If you want to work on | Start in | Focused check from the repository root |
| --- | --- | --- |
| SMART readings and forecasts | `src-tauri/src/model/` | `cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features --lib model::` |
| CLI alert rules | `src-tauri/src/monitor/` | `cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features --lib monitor::` |
| Views and translations | `src/views/` and `tests/` | `npm ci` then `npm test` |

Include a small synthetic input that shows the old behavior, the result you expect, and the tests you ran. For UI fixes, include the language and window size. Leave serial numbers, personal paths and real disk captures out of the PR. The checks below cover wider changes.

## Development Setup

### Prerequisites
- **Windows 10 or Windows 11 (x64)**
- **Rust** stable toolchain (`cargo`, `rustfmt`, `clippy`)
- **Node.js** `>= 22` and **npm**
- **smartmontools 7.5** placed locally (not checked into Git; see [THIRD_PARTY.md](THIRD_PARTY.md)):
  - `tools/smartmontools/bin/smartctl.exe`
  - `tools/smartmontools/bin/drivedb.h`
  - `tools/smartmontools/doc/COPYING.txt`
  - `tools/smartmontools/doc/checksums64.txt`

> **Tip:** You can test and develop most UI and Rust features **without touching physical disks** using `--snapshot-dir src-tauri/tests/fixtures`.

### Install Dependencies & Verify

```powershell
# 1. Install frontend dependencies
npm ci

# 2. Run the i18n guard, TypeScript unit tests and verify the production bundle
npm run check:i18n   # also part of `npm test`
npm test
npm run build

# 3. Run Rust formatting, linter, core tests, and desktop unit tests
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -j 1 -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --no-fail-fast -j 1
cargo test --manifest-path src-tauri/Cargo.toml --no-fail-fast -j 1

# 4. Run Playwright mock-IPC UI smoke tests across TR/EN views & 390px mobile layout
cargo run --manifest-path src-tauri/Cargo.toml --no-default-features -j 1 --example export_fixture -- results/rust-fixture.json
node tools/smoke_tauri.mjs results/smoke-dev

### 5. (Elevated PowerShell) Run real cross-volume NTFS VHDX integration suite
pwsh -NoProfile -File tools/vhdx_integration_test.ps1
```

### Linux Build, Test & Packaging Verification

**Prerequisites:** Linux (`x86_64` or `aarch64`), stable Rust toolchain (`cargo`, `rustfmt`, `clippy`), Node.js `>= 22` (for i18n/TS/site checks). No WebKitGTK, GTK, Qt, OpenSSL, or `libdbus` development headers are required for the `native-gui` or headless CLI builds.

```bash
# 1. Verify TypeScript unit tests, i18n guard, Vite build, and static site validation
npm ci
npm run check:i18n
npm test
npm run build
node tools/build_site.mjs

# 2. Verify Rust formatting, Clippy, headless core tests, and native-gui tests
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --no-default-features --all-targets -- -D warnings
cargo clippy --manifest-path src-tauri/Cargo.toml --no-default-features --features native-gui --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --no-fail-fast
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --features native-gui --no-fail-fast

# 3. Build native pure-Rust GUI + companion console CLI and verify zero C UI/SSL/D-Bus links
cargo build --manifest-path src-tauri/Cargo.toml --release --locked --no-default-features --features native-gui --bin ssd-sentinel
cargo build --manifest-path src-tauri/Cargo.toml --release --locked --no-default-features --bin ssd-sentinel-cli
ldd src-tauri/target/release/ssd-sentinel
if ldd src-tauri/target/release/ssd-sentinel | grep -Eiq "webkit|gtk|adwaita|qt|ssl|dbus|ayatana"; then
  echo "Forbidden runtime library link detected" >&2
  exit 1
fi

# 4. Run headless CLI replay smoke tests (zero physical disk access)
./src-tauri/target/release/ssd-sentinel-cli --version
./src-tauri/target/release/ssd-sentinel-cli status --snapshot-dir src-tauri/tests/fixtures --json >/dev/null
./src-tauri/target/release/ssd-sentinel-cli check --snapshot-dir src-tauri/tests/fixtures --json >/dev/null || test $? -eq 1

# 5. Validate packaging scripts and build .deb package
bash -n packaging/linux/*.sh packaging/linux/PKGBUILD packaging/linux/PKGBUILD-bin
./packaging/linux/build-deb.sh
```

---

## Coding & Safety Standards

1. **Default Read-Only Guard & Strict Read-Only Boundaries:** Keep `Core::read_only_guard` defaulting to `true` and enforce `require_write_unlocked` on every mutating IPC command. Scanning, SMART telemetry, forensic parsing (`$MFT`, `$UsnJrnl`, `$I30`, carving), and preview must never write to target volumes.
2. **Dry-Run Preview & Confirmation Tokens:** Mutating UI flows must present an accurate `DryRunSpec` manifest inside `#confirmation` and pass deterministic IPC confirmation tokens validated in Rust `core.rs`.
3. **Honest Telemetry:** Never fabricate a `100%` score or `up_to_date` status when a required SMART read or network check fails or lacks data. Surface partial warnings cleanly via `read_incomplete` / `partial_warnings`.
4. **Zero Privacy Leakage in Fixtures & Tests:** Never commit real disk serial numbers, WWN/EUI-64 identifiers, user paths, or machine telemetry captures. Keep fixtures synthetic (`src-tauri/tests/fixtures/`).
5. **Bilingual Parity (`TR` / `EN`):** User-facing UI strings, badges, tooltips, and dialogs must support both Turkish and English cleanly via `L(tr, en)` and `src/i18n.ts`. In Rust use `core.t(tr, en)` / `phase_bi(core, tr, en)` (never a bare `phase(core, "...")`) for anything the user can read. `npm run check:i18n` enforces this in CI; after adding Turkish text to Rust, run `npm run gen:i18n` (and add a pair to `tools/backend_i18n_manual.mjs` for text that cannot use `core.t`). Never change `process::CANCELLED`; the UI translates it.
6. **Portable parity:** anything that writes files must use `core.config.data_dir` (never `%LOCALAPPDATA%` directly) so portable mode (`portable.txt` / `--portable`) keeps all data next to the executable.
7. **Clean-Room & Minimal External Bloat:** Implement storage logic against documented Windows APIs only, keep dependencies lean, pass `npm audit` / `cargo audit`, respect CSP rules in `src-tauri/tauri.conf.json`, and preserve upstream license headers (MIT for project code; GPLv2+ notice for `smartmontools`).

---

## Release & Staging Channels

- **Staging Dry-Run:** Trigger `.github/workflows/release.yml` via `workflow_dispatch` to validate NSIS bundling and inspect staged build artifacts without publishing a public GitHub Release.
- **Release Candidates (`v*-rc.*`, `v*-beta.*`):** Pushing an RC/beta tag builds, verifies, attests (`attest-build-provenance`), and publishes a GitHub **Pre-Release** for staging verification.
- **Production (`vX.Y.Z`):** Pushing a stable semver tag publishes a full GitHub Release with `SHA256SUMS.txt` and Build Provenance attestation.

---

## Submitting a Pull Request

1. Fork [`yuefdev/ssd-sentinel`](https://github.com/yuefdev/ssd-sentinel) and create a focused feature/fix branch from `main`.
2. Add or update unit/integration tests (`src-tauri/tests/`, crate unit tests, or `tests/ui.test.ts`) for behavior changes.
3. Verify all CI checks pass locally (`npm test`, `npm run build`, `cargo fmt --check`, `cargo clippy`, `cargo test`, `smoke_tauri.mjs`).
4. Fill out the PR checklist and explain what hardware/VHDX/snapshot scenarios you verified.

### Owner-selected auto-merge

After reviewing a ready PR targeting `main`, the repository owner can add the
`auto-merge` label. Check the merge box for confirmation. GitHub can merge
immediately if the branch is current and all four required checks have passed.
Otherwise it waits for Windows, Linux, NTFS VHDX and supply-chain CI and an
up-to-date branch. The bot never updates contributor branches or fixes conflicts.

- To cancel a pending bot request, remove the label and verify the merge box.
  GitHub's **Disable auto-merge** button also works.
- If GitHub clears the request after a push, review the changes and remove and
  reapply the label. The label alone does not indicate a pending merge.
- Use GitHub's merge controls directly for workflow changes and files that
  trigger Pages deployment. Bot merges can suppress push-triggered workflows.

Keep the required check names in the [bot](.github/workflows/auto-merge.yml),
[CI](.github/workflows/ci.yml) and the `main` ruleset in sync.
