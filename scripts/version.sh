#!/usr/bin/env bash
# Prints the version. The one place it is written is [workspace.package]
# in Cargo.toml; the daemon, the app bundle and the release all read it there.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
V="$(sed -n '/^\[workspace\.package\]/,/^\[workspace\.dependencies\]/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml")"
[[ "$V" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "no valid version in Cargo.toml: '$V'" >&2; exit 1; }
echo "$V"
