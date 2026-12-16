#!/usr/bin/env bash
# Test the actual wait-event state machine without relying on scheduler timing.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"${RUSTC:-rustc}" --edition 2021 --test "$REPO/os/src/task/family/events.rs" -o "$tmp/wait-events-test"
"$tmp/wait-events-test"
