#!/bin/sh
set -eu

# Run with the same Compose command and project as roles-up.
check_access=$(cat <<'SH'
role=$1
test ! -e /var/run/docker.sock
test ! -e /tmp/operator.token
test -z "${LIFT_OPERATOR_TOKEN+x}"

for owner in fidc scd borrower; do
    state=/var/lib/lift/roles/$owner
    if [ "$role" = "$owner" ]; then
        test -r "$state/message-identity.bin"
        test -r "$state/peers.json"
        test -r "$state/api.token"
        test -n "$(find "$state/keystore" -type f -name '0x*' -readable -print -quit)"
        test -r "$state/store.sqlite3"
        test -r "$state/loan"
        test -x "$state/loan"
        test -r "$state/logs/runtime.log"
    else
        test ! -r "$state/message-identity.bin"
        test ! -r "$state/message-peers.bin"
        test ! -r "$state/peers.json"
        test ! -r "$state/api.token"
        test ! -r "$state/wallet.mac"
        test ! -r "$state/store.sqlite3"
        test ! -x "$state/keystore"
        test ! -x "$state/wallet"
        test ! -x "$state/wallets"
        test ! -x "$state/loan"
        test ! -r "$state/logs/runtime.log"
    fi
done

test ! -x /var/lib/lift/bootstrap
test ! -x /var/lib/lift/enrollment
awk '$5 ~ /^\/var\/lib\/lift\/enrollment(\/|$)/ { exit 1 }' /proc/self/mountinfo

if [ "$role" = launcher ] || [ "$role" = relayer ] || [ "$role" = e2e ]; then
    test "$(id -u)" -ne 0
    awk '$5 ~ /^\/(var\/lib\/lift|distributor)(\/|$)/ { exit 1 }' /proc/self/mountinfo
fi
SH
)

for role in fidc scd borrower; do
    "$@" exec -T "$role" sh -ec "$check_access" sh "$role"
    printf '%s wallet and storage isolation passed\n' "$role"
done
"$@" exec -T relayer sh -ec "$check_access" sh relayer
printf 'Relayer storage isolation passed\n'
for client in launcher e2e; do
    "$@" run --rm --no-deps -T --entrypoint sh "$client" -ec "$check_access" sh "$client"
    printf '%s storage isolation passed\n' "$client"
done
