#!/bin/sh
# Build the demo node from its pinned RPC revision and Marti's protocol revision.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
node_dir=${1:-"$root/.drex/credit-v2/node"}
node_rev=cb483a65e9ad45cdfe5a1297fb2c8b779ede3053
patch="$root/deps/node-credit.patch"
if [ ! -e "$node_dir/.git" ]; then
    mkdir -p "$node_dir"
    git -C "$node_dir" init --quiet
    git -C "$node_dir" fetch --depth=1 https://github.com/0xMiden/node.git "$node_rev"
    git -C "$node_dir" checkout --quiet --detach FETCH_HEAD
fi
test "$(git -C "$node_dir" rev-parse HEAD)" = "$node_rev"
if ! git -C "$node_dir" apply --reverse --check "$patch" 2>/dev/null; then
    git -C "$node_dir" apply "$patch"
fi
