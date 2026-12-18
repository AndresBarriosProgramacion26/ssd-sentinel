#!/usr/bin/env bash
set -euo pipefail

if (( EUID == 0 )); then
  echo "Run this installer regression test as a non-root user." >&2
  exit 1
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/bin" "$work/home" "$work/repo/packaging/linux" "$work/repo/src-tauri"
cp "$repo_root/packaging/linux/install.sh" "$work/repo/packaging/linux/install.sh"

# The copied installer only gets dirname and a recorder, never Cargo or install.
ln -s "$(type -P dirname)" "$work/bin/dirname"
cat > "$work/bin/cargo" <<'CARGO'
#!/bin/sh
printf '%s\n' "$*" >> "$CARGO_LOG"
exit 99
CARGO
chmod +x "$work/bin/cargo"

fail() {
  printf '%s\n' "$1" >&2
  cat "$work/stdout" "$work/stderr" >&2
  exit 1
}

check() {
  local option=$1 expected_status=$2 message=$3 stream=$4 status=0
  env -i PATH="$work/bin" HOME="$work/home" XDG_DATA_HOME="$work/home/data" \
    CARGO_LOG="$work/cargo.log" "$BASH" "$work/repo/packaging/linux/install.sh" "$option" \
    > "$work/stdout" 2> "$work/stderr" || status=$?

  [[ ! -e "$work/cargo.log" ]] || fail "$option unexpectedly invoked Cargo."
  [[ "$status" == "$expected_status" ]] || fail "$option exited $status (expected $expected_status)."
  grep -Fq -- "$message" "$work/$stream" || fail "$option did not print '$message' on $stream."
}

check --system 1 '--system install requires root' stderr
check --help 0 'Usage:' stdout
echo "Linux installer exits before invoking Cargo for unprivileged --system and --help."
