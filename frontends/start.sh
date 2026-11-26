#!/usr/bin/env bash
set -euo pipefail
compose=("$@" -f frontends/compose.yaml)

ids=$("${compose[@]}" run --rm --no-deps -T --entrypoint drex-provision-roles provision-roles \
    issuer-accounts --enrollments /var/lib/lift/enrollment)
read -r ISSUER_GENESIS CCB_ACCOUNT BRL_ACCOUNT <<< "$ids"
export ISSUER_GENESIS CCB_ACCOUNT BRL_ACCOUNT

services=(ccb-issuer brl-issuer scd-web fidc-web debtor-web ccb-web brl-web)
"${compose[@]}" --parallel 1 build ccb-issuer scd-web fidc-web debtor-web ccb-web brl-web
"${compose[@]}" up --detach --no-build --no-deps --wait --wait-timeout 420 fidc scd borrower
"${compose[@]}" up --detach --no-build --no-deps "${services[@]}"
