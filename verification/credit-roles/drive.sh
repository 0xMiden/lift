#!/usr/bin/env bash
# Run with the same Compose command, project and files as credit-roles-up.
#
# Drives every role's API with that role's own token through the protocol test's scenarios and
# a secondary sale, restarts four backends after automatic issuance and continues the loan, and shows
# that the backends reject messages a role may not send. The last stage takes a bond through the
# lending pool, whose read-only backend the driver reads with that backend's own token.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
parties="originator creditor investor borrower authority holder recovery"

tokens="{"
for role in $parties pool; do
    token=$("$@" exec -T "credit-$role" cat "/var/lib/lift/credit-roles/$role/api.token")
    tokens="$tokens\"$role\":\"$token\","
done
export CREDIT_TOKENS="${tokens%,}}"
project=$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' \
    "$("$@" ps --quiet credit-originator)")

# The driver runs on the backends' network, in the desk image, which has Node and no key.
drive() {
    docker run --rm -i --network "${project}_default" -e CREDIT_TOKENS --entrypoint node \
        "${project}-credit-desk" - "$@" < "$here/drive.mjs"
}

compose=("$@")
with_scd_offline() (
    "${compose[@]}" stop credit-originator
    trap '"${compose[@]}" up --detach --no-deps --no-build --wait --wait-timeout 120 credit-originator' EXIT
    drive "$@"
)

drive setup tracking bond-open
with_scd_offline bond-fund
drive bond-issue

# Resend the exact acknowledged escrow envelope through the sender's ordinary outbox.
processed() {
    "$@" exec -T credit-originator cat /var/lib/lift/credit-roles/originator/role-state.json |
        node -e 'process.stdout.write(JSON.stringify(JSON.parse(require("fs").readFileSync(0)).processed))'
}
before=$(processed "$@")
"$@" exec -T credit-creditor sh -ec '
    dir=/var/lib/lift/credit-roles/creditor/outbox
    sent=$(ls -t "$dir"/originator-*.sent | head -1)
    test -n "$sent"
    replay="${sent%.sent}.env"
    cp "$sent" "$replay"
    for n in $(seq 1 90); do
        if [ ! -e "$replay" ]; then test -f "$sent" && test ! -e "${sent%.sent}.rejected"; exit; fi
        sleep 1
    done
    exit 1'
test "$(processed "$@")" = "$before"
echo "passed: duplicate escrow acknowledged once"

echo "== restart: the borrower's, the originator's and the issuer's backends, in the middle of a loan =="
"$@" restart credit-borrower credit-originator credit-creditor credit-authority
"$@" up --detach --no-deps --no-build --wait --wait-timeout 120 credit-borrower credit-originator credit-creditor credit-authority
drive bond-close

echo "== forgery: a backend rejects a message its sender may not send, and a fund and the borrower have no channel =="
# The account holder holds every contact: it forges a loan for the fund, and payments between
# the fund and the borrower in both directions. A fund and the borrower hold no contact of each
# other and refuse to seal a payment for each other.
for role in holder investor creditor borrower; do
    "$@" exec -T "credit-$role" drex-credit-role check-forgery "$role" --state "/var/lib/lift/credit-roles/$role"
done

drive reclaim-open
with_scd_offline reclaim-cancel
drive reclaim-close sale ccb-freeze ccb-seize
echo "== restart with an unclaimed replacement and a reclaimable payment =="
"$@" restart credit-originator credit-borrower credit-creditor credit-investor
"$@" up --detach --no-deps --no-build --wait --wait-timeout 120 credit-originator credit-borrower credit-creditor credit-investor
drive ccb-recover confiscation private-controls pool
echo "passed: all stages"
