#!/bin/sh
set -eu

# Run with the same Compose command, project and files as credit-roles-up.
#
# The issuer mints the starting balances at enrolment and tells each account holder about its
# note. An account claims what is addressed to it by itself, so normally this only waits until
# every starting balance has arrived. For an account whose holder switched that off, it asks
# the backend to claim, from inside its own container and with its own token. A presenter can
# do the same at the desk.

claim=$(cat <<'SH'
state=/var/lib/lift/credit-roles/$1
attempt=0
while [ "$attempt" -lt 120 ]; do
    current=$(drex-credit-role call --state "$state" GET /state)
    if printf '%s' "$current" | grep -q '"unclaimed":\[{'; then
        if printf '%s' "$current" | grep -q '"autoClaim":false'; then
            exec drex-credit-role call --state "$state" POST /actions/claim
        fi
    elif ! printf '%s' "$current" | grep -q '"balance":0[,}]'; then
        echo "the $1 holds its starting balance"
        exit 0
    fi
    attempt=$((attempt + 1))
    sleep 2
done
echo "no starting balance arrived for the $1" >&2
exit 1
SH
)

for role in creditor investor borrower holder; do
    "$@" exec -T "credit-$role" sh -ec "$claim" sh "$role"
done
