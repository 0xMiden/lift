#!/bin/sh
# Materialize the Rust client at its checked revision and apply the demo's executor adapter.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
sdk="$root/deps/client"
rev=706173c6c4d025c3deafdd59738db417b5c8c9f8
if [ ! -d "$sdk/.git" ]; then
    mkdir -p "$sdk"
    git -C "$sdk" init --quiet
    git -C "$sdk" fetch --depth=1 https://github.com/0xMiden/miden-client.git "$rev"
    git -C "$sdk" checkout --quiet --detach FETCH_HEAD
fi
test "$(git -C "$sdk" rev-parse HEAD)" = "$rev"
patch="$root/deps/client-credit.patch"
if ! git -C "$sdk" apply --reverse --check "$patch" 2>/dev/null; then
    git -C "$sdk" apply "$patch"
fi
