#!/bin/sh
# Prepare the deployed source, including the gitlinks recorded by that revision.
set -eu
ref=${1:?pass the deployed Git revision}
dest=${2:?pass a new checkout directory}
git clone --quiet --no-checkout --no-hardlinks "$(git rev-parse --show-toplevel)" "$dest"
git -C "$dest" checkout --quiet --detach "$ref"
git -C "$dest" submodule update --init
