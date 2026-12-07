#!/usr/bin/env bash
set -euo pipefail

# Compile the same peer against both locked workspaces and exchange fresh encrypted V1 messages.
ref=$(git rev-parse --verify "${1:?pass the deployed Git revision}^{commit}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/from-base" "$work/from-current"
sh verification/roles/checkout-revision.sh "$ref" "$work/base"
if [ -x "$work/base/scripts/prepare-credit-sdk.sh" ]; then
    "$work/base/scripts/prepare-credit-sdk.sh"
fi
probe=verification/atomic-ccb/examples/v1-peer.rs
mkdir -p "$work/base/$(dirname "$probe")"
cp "$probe" "$work/base/$probe"
mkdir -p "${CARGO_TARGET_DIR:-target}"
targets=$(cd "${CARGO_TARGET_DIR:-target}" && pwd)
build_peer() {
    (cd "$1" && cargo build --target-dir "$2" --locked --release \
        -p drex-atomic-ccb-verification --example v1-peer)
    cp "$2/release/examples/v1-peer" "$3"
}
# Identically named workspace crates from different revisions need separate build artifacts.
build_peer "$work/base" "$targets/v1-compat/$ref" "$work/base-peer"
build_peer "$PWD" "$targets" "$work/current-peer"
"$work/base-peer" write "$work/from-base"
"$work/current-peer" read "$work/from-base"
"$work/current-peer" write "$work/from-current"
"$work/base-peer" read "$work/from-current"
printf 'All five V1 handoffs passed in both directions between %s and the working tree.\n' "$ref"
