#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/api.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
marker="lift-issuance-check-$(basename "$work")"

check_api() {
    local participant=$1 method=$2 path=$3 other=$4 token url status
    url=$(role_url "$participant")
    if compose exec -T "$participant" sh -c 'test "${LIFT_DEMO_API:-}" = 1'; then
        status=$(curl --noproxy '*' --silent --show-error --max-time 20 --output /dev/null --write-out '%{http_code}' \
            "$url/dashboard")
        test "$status" = 200
        printf '%s served its demo dashboard without a credential\n' "$participant"
    else
        token=$(role_token "$other")
        status=$(curl --noproxy '*' --silent --show-error --max-time 15 --output /dev/null --write-out '%{http_code}' \
            --request "$method" --header "Authorization: Bearer $token" "$url$path")
        test "$status" = 401
        printf '%s rejected a token from another role\n' "$participant"
    fi
    status=$(curl --noproxy '*' --silent --show-error --max-time 15 --output /dev/null --write-out '%{http_code}' \
        --data-binary "$marker" "$url/messages")
    test "$status" = 400
    printf '%s rejected an invalid envelope\n' "$participant"
}

check_api fidc POST /loans/unknown/reserve scd
check_api scd POST /loans/unknown/settle borrower
check_api borrower POST /loans/unknown/accept fidc

compose logs --no-color > "$work/shared.log"
compose run --rm --no-deps -T launcher >> "$work/shared.log"
if LC_ALL=C grep -aFq "$marker" "$work/shared.log"; then
    printf 'Plaintext payload appeared in shared output\n' >&2
    exit 1
fi
printf 'Shared logs and launcher output contained no test payload\n'
