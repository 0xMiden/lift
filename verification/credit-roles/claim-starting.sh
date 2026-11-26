#!/bin/sh
set -eu

# Run with the same Compose command, project and files as credit-roles-up.
#
# The issuer mints the starting balances at enrolment and tells each account holder about its
# note. This asks each holder's backend, from inside its own container and with its own token,
# to claim what arrived. A presenter can do the same at each desk.

claim=$(cat <<'SH'
state=/var/lib/lift/credit-roles/$1
attempt=0
while [ "$attempt" -lt 90 ]; do
    if drex-credit-role call --state "$state" GET /state | grep -q '"unclaimed":\[{'; then
        exec drex-credit-role call --state "$state" POST /actions/claim
    fi
    attempt=$((attempt + 1))
    sleep 2
done
echo "no note arrived for the $1" >&2
exit 1
SH
)

for role in creditor investor borrower holder; do
    "$@" exec -T "credit-$role" sh -ec "$claim" sh "$role"
done
