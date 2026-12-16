#!/bin/sh
# Build the demo node with the same protocol as the credit desks.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
node_rev=cb483a65e9ad45cdfe5a1297fb2c8b779ede3053
protocol_rev=$(git -C "$root" rev-parse :deps/protocol)
node_dir=${1:-"$root/.drex/credit-v2/node-$node_rev-$protocol_rev"}
patch="$root/deps/node-credit.patch"
if [ ! -e "$node_dir/.git" ]; then
    mkdir -p "$node_dir"
    git -C "$node_dir" init --quiet
fi
if ! git -C "$node_dir" rev-parse --verify --quiet HEAD >/dev/null; then
    if ! git -C "$node_dir" cat-file -e "$node_rev^{commit}" 2>/dev/null; then
        git -C "$node_dir" fetch --depth=1 https://github.com/0xMiden/node.git "$node_rev"
    fi
    git -C "$node_dir" checkout --quiet --detach "$node_rev"
fi
test "$(git -C "$node_dir" rev-parse HEAD)" = "$node_rev"
if ! git -C "$node_dir" apply --reverse --check "$patch" 2>/dev/null; then
    git -C "$node_dir" apply "$patch"
fi
test "$(git -C "$root/deps/protocol" rev-parse HEAD)" = "$protocol_rev"
vendor="$node_dir/deps/protocol"
if [ ! -d "$vendor" ]; then
    mkdir -p "$node_dir/deps"
    unpack=$(mktemp -d "$node_dir/deps/.protocol.XXXXXX")
    trap 'rm -rf "$unpack"' EXIT
    git -C "$root/deps/protocol" archive --output="$unpack/source.tar" "$protocol_rev"
    mkdir "$unpack/source"
    tar -xf "$unpack/source.tar" -C "$unpack/source"
    printf '%s\n' "$protocol_rev" > "$unpack/source/.lift-credit-revision"
    mv "$unpack/source" "$vendor"
fi
test "$(cat "$vendor/.lift-credit-revision")" = "$protocol_rev"
