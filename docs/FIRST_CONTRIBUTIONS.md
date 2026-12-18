# SSD Sentinel · Contribution guide

[Open starter issues](https://github.com/yuefdev/ssd-sentinel/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22+no%3Aassignee) · [Rust](https://github.com/yuefdev/ssd-sentinel/issues?q=is%3Aissue+is%3Aopen+label%3ARust) · [TypeScript](https://github.com/yuefdev/ssd-sentinel/issues?q=is%3Aissue+is%3Aopen+label%3ATypeScript) · [Pull requests](https://github.com/yuefdev/ssd-sentinel/pulls)

Use the links above to find open work. The examples below stay useful after they close. Before starting, check the issue status, comments and linked pull requests. If someone is already working on it, a second test case or a review may be more useful than a competing patch. Each issue links to the relevant file and gives a focused test command.

## First contributions

- Rust · [#51 Keep NVMe power counters and capacity when a primary field is invalid](https://github.com/yuefdev/ssd-sentinel/issues/51)
- TypeScript · [#52 Draw isolated history samples on both sides of a gap](https://github.com/yuefdev/ssd-sentinel/issues/52)
- Rust · [#53 Preserve fractional thresholds in CLI health check reasons](https://github.com/yuefdev/ssd-sentinel/issues/53)
- TypeScript · [#54 Expose the current surface scan step to screen readers](https://github.com/yuefdev/ssd-sentinel/issues/54)
- Rust · [#57 Include lifetime host reads in the HTML drive report](https://github.com/yuefdev/ssd-sentinel/issues/57)
- TypeScript · [#58 Match Office extensions exactly in recovery search](https://github.com/yuefdev/ssd-sentinel/issues/58)

## More involved tasks

- Rust · [#55 Stop estimating daily writes across a counter reset](https://github.com/yuefdev/ssd-sentinel/issues/55)
- TypeScript · [#56 Give mixed SMART raw values a consistent sort order](https://github.com/yuefdev/ssd-sentinel/issues/56)
- Rust · [#59 Export the drive-reported temperature limit for Prometheus](https://github.com/yuefdev/ssd-sentinel/issues/59)
- Rust on Windows · [#60 Test that one drive’s write alert never mutes another drive](https://github.com/yuefdev/ssd-sentinel/issues/60)

## Test locally

Use the [setup guide](../CONTRIBUTING.md). Run commands from the repository root. For frontend tests use Node.js 24 and run `npm ci` once. For Rust core tasks install stable Rust and a C/C++ build toolchain. The Windows tray test also needs the desktop prerequisites.

To see how a snapshot becomes drive metrics, run the CLI on the bundled synthetic examples.

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml --no-default-features --bin ssd-sentinel-cli -- status --snapshot-dir src-tauri/tests/fixtures --json
```

Keep the snapshot argument in place. No physical drive operations are needed for these tasks. Use synthetic inputs in tests and leave machine identifiers out of bug reports.

## Share your fix

In your PR, link the issue, show what changed with a small example and list the checks you ran. Mention any platform checks you couldn't run.
