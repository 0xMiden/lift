#!/bin/sh
# Materialize the Rust client at its checked revision and apply the demo's executor adapter.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
sdk="$root/deps/client"
rev=706173c6c4d025c3deafdd59738db417b5c8c9f8
if [ ! -e "$sdk/.git" ]; then
    mkdir -p "$sdk"
    git -C "$sdk" init --quiet
fi
if ! git -C "$sdk" rev-parse --verify --quiet HEAD >/dev/null; then
    if ! git -C "$sdk" cat-file -e "$rev^{commit}" 2>/dev/null; then
        git -C "$sdk" fetch --depth=1 https://github.com/0xMiden/miden-client.git "$rev"
    fi
    git -C "$sdk" checkout --quiet --detach "$rev"
fi
test "$(git -C "$sdk" rev-parse HEAD)" = "$rev"
patch="$root/deps/client-credit.patch"
# A previous demo setup used a fixed protocol revision in the patched manifest.
# Only replace the exact generated file, leaving any local SDK edits alone.
if [ "$(git -C "$sdk" hash-object Cargo.toml)" = 4ffb44162e8bbffcf7c702200c4dc4c6048be483 ]; then
    git -C "$sdk" diff HEAD -- Cargo.toml | git -C "$sdk" apply --reverse
    git -C "$sdk" apply --include=Cargo.toml "$patch"
fi
if ! git -C "$sdk" apply --reverse --check "$patch" 2>/dev/null; then
    git -C "$sdk" apply "$patch"
fi
