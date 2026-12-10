#!/usr/bin/env bash
# Test the actual wait-event state machine without relying on scheduler timing.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"${RUSTC:-rustc}" --edition 2021 --test "$REPO/tools/oscomp/tests/wait_events.rs" -o "$tmp/wait-events-test"
"$tmp/wait-events-test"
