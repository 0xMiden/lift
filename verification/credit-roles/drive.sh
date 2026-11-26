#!/usr/bin/env bash
# Run with the same Compose command, project and files as credit-roles-up.
#
# Drives every role's API with that role's own token through the protocol test's scenarios and
# a secondary sale, restarts three backends in the middle of a loan and continues it, and shows
# that the backends reject messages a role may not send.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
parties="originator creditor investor borrower authority holder recovery"

tokens="{"
for role in $parties; do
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

drive setup tracking bond-open

echo "== restart: the borrower's, the originator's and the issuer's backends, in the middle of a loan =="
"$@" restart credit-borrower credit-originator credit-authority
"$@" up --detach --no-deps --no-build --wait --wait-timeout 120 credit-borrower credit-originator credit-authority
drive bond-close

echo "== forgery: a backend rejects a message its sender may not send =="
"$@" exec -T credit-borrower drex-credit-role check-forgery borrower --state /var/lib/lift/credit-roles/borrower
"$@" exec -T credit-investor drex-credit-role check-forgery investor --state /var/lib/lift/credit-roles/investor

drive sale confiscation
echo "passed: all stages"
