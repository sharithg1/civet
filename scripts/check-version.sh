#!/usr/bin/env bash
# Print the release version and optionally check that it matches a tag.
#
#   scripts/check-version.sh            # prints the version
#   scripts/check-version.sh v0.1.5     # ... and fails unless it is 0.1.5 (leading "v" optional)
#
# The one source is [workspace.package] version in the root Cargo.toml,
# inherited by every crate (civetd and the GPUI app alike; the app refuses
# daemons built from another version). scripts/bundle.sh writes it into
# Civet.app's Info.plist.
# Used by scripts/release.sh, scripts/bundle.sh and the release workflow.
set -euo pipefail

cd "$(dirname "$0")/.."

# `version = "…"` inside [workspace.package] of the root Cargo.toml.
cv=$(awk '
    /^\[/ { in_pkg = ($0 == "[workspace.package]") }
    in_pkg && /^version[ \t]*=/ {
        v = $0; sub(/^[^"]*"/, "", v); sub(/".*$/, "", v); print v; exit
    }
' Cargo.toml)
[ -n "$cv" ] || { echo "error: no version in Cargo.toml [workspace.package]" >&2; exit 1; }

status=0
if [ $# -gt 0 ] && [ "$cv" != "${1#v}" ]; then
    echo "error: tag $1 does not match Cargo.toml ($cv);" \
        "run scripts/release.sh ${1#v} and tag that commit" >&2
    status=1
fi
[ "$status" = 0 ] || exit 1
echo "$cv"
