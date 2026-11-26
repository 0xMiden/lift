#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/api.sh"
rpc=$(compose config --environment | sed -n 's/^LIFT_RPC_URL=//p')
rpc=${rpc:-http://sequencer:57291}

run_case() {
    local amount=$1
    shift
    compose run --rm --no-deps -T --entrypoint drex-provision-roles provision-roles \
        demo-agreements --rpc "$rpc" --enrollments /var/lib/lift/enrollment \
        --borrower-base-units "$amount" |
        compose run --rm --no-deps -T e2e --rpc "$rpc" e2e "$@"
}

run_case 1000000000
run_case 1000000001 --expect-rejection
