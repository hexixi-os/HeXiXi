#!/usr/bin/env bash
# Exercise fd escrow against deterministic allocation failures on the host.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"${RUSTC:-rustc}" --edition 2021 --crate-name hx_abi --crate-type rlib \
    "$REPO/crates/hx-abi/src/lib.rs" -o "$tmp/libhx_abi.rlib"
"${RUSTC:-rustc}" --edition 2021 --test --extern "hx_abi=$tmp/libhx_abi.rlib" \
    "$REPO/tools/oscomp/tests/exec_files.rs" -o "$tmp/exec-files-test"
"$tmp/exec-files-test"
