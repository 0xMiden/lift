#!/bin/sh
set -eu

# Run with the same Compose command, project and files as credit-roles-up.
# Checks that every role of the credit demo holds only its own keys, that a backend answers
# only its own token, that a desk reaches only its own backend, and that what a fund keeps and
# shows of its loans does not hold the borrower's account, and that a fund and the borrower hold
# no contact of each other.

parties="originator creditor investor borrower authority holder recovery"

check_backend=$(cat <<'SH'
role=$1
uid=$2
root=/var/lib/lift/credit-roles
test "$(id -u):$(id -g)" = "$uid:11010"
test ! -e /var/run/docker.sock
test -z "${LIFT_OPERATOR_TOKEN+x}"
test ! -e /distributor

for owner in originator creditor investor borrower authority holder recovery; do
    state=$root/$owner
    if [ "$role" = "$owner" ]; then
        test -r "$state/api.token"
        test -r "$state/message-identity.bin"
        test -r "$state/peers.json"
        test -r "$state/wallet.mac"
        test -n "$(find "$state/wallets" -type f -path '*/keys/*' -readable -print -quit)"
        test -n "$(find "$state/wallets" -type f -name wallet.sqlite3 -readable -print -quit)"
    else
        test ! -x "$state"
        test ! -r "$state/api.token"
        test ! -r "$state/message-identity.bin"
        test ! -r "$state/wallet.mac"
        test ! -r "$state/issuer.key"
        test ! -r "$state/bond.key"
        test ! -r "$state/role-state.json"
        awk -v dir="$state" '$5 == dir || index($5, dir "/") == 1 { exit 1 }' /proc/self/mountinfo
    fi
done

# A role's contacts are the roles it has to do with. A fund holds no contact and no account of
# the borrower, and the borrower none of a fund: the originator stands between them.
listed=$(grep -o '"role": *"[a-z]*"' "$root/$role/peers.json" | sed 's/.*"\([a-z]*\)"$/\1/' | sort | tr '\n' ' ')
expected='authority borrower creditor holder investor originator recovery '
if [ "$role" = creditor ] || [ "$role" = investor ]; then
    expected='authority creditor holder investor originator recovery '
elif [ "$role" = borrower ]; then
    expected='authority borrower holder originator recovery '
fi
if [ "$listed" != "$expected" ]; then
    echo "the $role's contacts are: $listed" >&2
    exit 1
fi

# Only the issuer holds the key that opens private stablecoin notes.
if [ "$role" = authority ]; then
    test -r "$root/authority/issuer.key"
    test "$(stat -c '%a' "$root/authority/issuer.key")" = 600
else
    test -z "$(find "$root/$role" -name 'issuer.key' -print -quit)"
fi
# Only the originator holds the key that opens private notes holding a bond.
if [ "$role" = originator ]; then
    test -r "$root/originator/nft-faucet.id"
    test -r "$root/originator/bond.key"
    test "$(stat -c '%a' "$root/originator/bond.key")" = 600
else
    test -z "$(find "$root/$role" -name 'bond.key' -print -quit)"
fi

# A running backend no longer shares anything with the provisioner.
awk '$5 ~ /^\/var\/lib\/lift\/credit-enrollment(\/|$)/ { exit 1 }' /proc/self/mountinfo
test ! -x /var/lib/lift/credit-provision
awk '$5 ~ /^\/var\/lib\/lift\/(roles|bootstrap|enrollment|issuers|credit-web|credit-provision)(\/|$)/ { exit 1 }' /proc/self/mountinfo

# The API answers its own token and nothing else. The message inbox takes no token: it
# accepts only an envelope signed by an enrolled sender, and rejects anything else.
# request METHOD PATH TOKEN BODY prints the status line.
request() {
    exec 3<>/dev/tcp/127.0.0.1/57331
    printf '%s %s HTTP/1.0\r\nHost: localhost\r\nContent-Length: %s\r\n' "$1" "$2" "${#4}" >&3
    if [ -n "$3" ]; then printf 'Authorization: Bearer %s\r\n' "$3" >&3; fi
    printf '\r\n%s' "$4" >&3
    head -n 1 <&3 | tr -d '\r'
    exec 3<&-
}
own=$(cat "$root/$role/api.token")
test "$(request GET /state '' '')" = 'HTTP/1.0 401 Unauthorized'
test "$(request GET /state "$3" '')" = 'HTTP/1.0 401 Unauthorized'
test "$(request GET /state "$own" '')" = 'HTTP/1.0 200 OK'
test "$(request POST /actions/claim '' '')" = 'HTTP/1.0 401 Unauthorized'
test "$(request POST /messages '' 'not an envelope')" = 'HTTP/1.0 400 Bad Request'
SH
)

uid=11011
previous=
for role in $parties; do
    token=$("$@" exec -T "credit-$role" cat "/var/lib/lift/credit-roles/$role/api.token")
    # another role's token must not open this role's API
    other=${previous:-0000}
    "$@" exec -T "credit-$role" bash -ec "$check_backend" sh "$role" "$uid" "$other"
    printf '%s keys, storage and API isolation passed\n' "$role"
    previous=$token
    uid=$((uid + 1))
done

# A fund is not told who borrows: the originator sends it a loan without the borrower's account,
# and only once the borrower accepted. So neither what a fund's API shows nor what it saved of
# its loans holds that account. The borrower's own saved loans are the control: they do, as
# soon as it has one. A fund's list of contacts does not name the borrower either.
state_of() {
    "$@" exec -T "credit-$role" drex-credit-role call --state "/var/lib/lift/credit-roles/$role" GET /state
}
role=borrower
borrower=$(state_of "$@" | sed -n 's/.*"roles":{"borrower":{"account":"0x\([0-9a-f]*\)".*/\1/p')
test "${#borrower}" = 30
check_loans=$(cat <<'SH'
role=$1
borrower=$2
# the loans are the "party" part of what the role saved
loans=$(sed -n 's/.*"party":\(.*\),"processed":.*/\1/p' "/var/lib/lift/credit-roles/$role/role-state.json" 2>/dev/null || true)
held=no
if printf '%s' "$loans" | grep -q -i "$borrower"; then held=yes; fi
if [ "$role" = borrower ]; then
    # nothing to compare with before the first loan
    if [ -n "$loans" ] && [ "$loans" != '[]' ] && [ "$held" != yes ]; then
        echo "the control failed: the borrower's saved loans do not hold its account" >&2
        exit 1
    fi
elif [ "$held" = yes ]; then
    echo "the $role's saved loans hold the borrower's account" >&2
    exit 1
fi
SH
)
for role in creditor investor; do
    if state_of "$@" | grep -q -i "$borrower"; then
        echo "the $role's API shows the borrower's account" >&2
        exit 1
    fi
    if state_of "$@" | grep -q -e '"borrower":"0x' -e '"accepted":'; then
        echo "the $role's API shows a borrower or an acceptance" >&2
        exit 1
    fi
    "$@" exec -T "credit-$role" sh -ec "$check_loans" sh "$role" "$borrower"
    if "$@" exec -T "credit-$role" grep -q -i "$borrower" "/var/lib/lift/credit-roles/$role/peers.json"; then
        echo "the $role's contacts hold the borrower's account" >&2
        exit 1
    fi
    printf '%s keeps and shows no account of the borrower in its loans or its contacts\n' "$role"
done
"$@" exec -T credit-borrower sh -ec "$check_loans" sh borrower "$borrower"

# A desk mounts its backend's token and nothing else, and no other backend is on its network.
check_desk=$(cat <<'SH'
test "$(id -u)" -ne 0
test ! -e /var/run/docker.sock
test ! -e /var/lib/lift
awk '$5 ~ /^\/(var\/lib\/lift|distributor)(\/|$)/ { exit 1 }' /proc/self/mountinfo
awk '$5 == "/run/credit-token" && $6 !~ /(^|,)ro(,|$)/ { exit 1 }' /proc/self/mountinfo
test "$(ls /run/credit-token)" = api.token
node -e '
const [own, ...others] = process.argv.slice(1);
const probe = async (host) => {
  try {
    const response = await fetch(`http://${host}:57331/state`, { signal: AbortSignal.timeout(4000) });
    return String(response.status);
  } catch { return "unreachable"; }
};
(async () => {
  const status = await probe(own);
  if (status !== "401") throw new Error(`own backend without the token: ${status}`);
  for (const host of [...others, "sequencer"]) {
    const reached = await probe(host);
    if (reached !== "unreachable") throw new Error(`${host} is reachable from this desk: ${reached}`);
  }
})().catch((error) => { console.error(error.message); process.exit(1); });
' "$@"
SH
)
for role in $parties; do
    others=
    for other in $parties; do
        if [ "$other" != "$role" ]; then others="$others credit-$other"; fi
    done
    # shellcheck disable=SC2086
    "$@" exec -T "credit-$role-web" sh -ec "$check_desk" sh "credit-$role" $others
    printf '%s desk reaches only its own backend\n' "$role"
done

# For the public hostnames, Caddy reaches the desks and Midenscan. A desk gives an
# unsigned visitor no data.
if [ -n "$("$@" ps --quiet credit-caddy 2>/dev/null || true)" ]; then
    for role in $parties; do
        test -z "$(docker port "$("$@" ps --quiet "credit-$role-web")")"
        "$@" exec -T "credit-$role-web" sh -ec 'test -n "$CREDIT_DESK_PASSWORD"; test -n "$CREDIT_PRESENTER_PASSWORD"
            test "$CREDIT_DESK_PASSWORD" != "$CREDIT_PRESENTER_PASSWORD"
            # The desk keeps who holds its seat in a volume of its own, so that a restart signs
            # nobody out. It holds the seats and nothing else: no password and no session.
            test "$CREDIT_SEAT_FILE" = /run/credit-seat/seats.json
            test -w /run/credit-seat
            awk '"'"'$5 == "/run/credit-seat" { found = 1 } END { exit !found }'"'"' /proc/self/mountinfo
            test -z "$(find /run/credit-seat -type f ! -name seats.json ! -name "seats.json.*.tmp" -print -quit)"
            if [ -e "$CREDIT_SEAT_FILE" ]; then
                if grep -q -F -e "$CREDIT_DESK_PASSWORD" -e "$CREDIT_PRESENTER_PASSWORD" "$CREDIT_SEAT_FILE"; then exit 1; fi
            fi'
    done
    check_caddy=$(cat <<'SH'
view_lock=$1
view_default=$2
shift 2
test ! -e /var/run/docker.sock
test ! -e /var/lib/lift
test ! -e /run/credit-token
awk '$5 ~ /^\/(var\/lib\/lift|distributor|run\/credit-token)(\/|$)/ { exit 1 }' /proc/self/mountinfo
test -z "$(env | grep -i -e password -e token || true)"
for host in "$@" sequencer explorer-database explorer-indexer; do
    if wget -q -T 4 -O /dev/null "http://$host:57331/state" 2>/dev/null; then echo "$host is reachable from Caddy" >&2; exit 1; fi
    if nslookup "$host" >/dev/null 2>&1; then echo "$host resolves from Caddy" >&2; exit 1; fi
done
# a desk answers Caddy, and an unsigned visitor gets the configured sign-in and no data
for query in '' '?view=business' '?view=advanced'; do
    view=$view_default
    if [ "$view_lock" != 1 ] && [ -n "$query" ]; then view=${query#'?view='}; fi
    page=$(wget -q -T 6 -O - "http://credit-creditor-web:3000/$query")
    echo "$page" | grep -q 'name="password"'
    if [ "$view" = advanced ]; then
        layout='This desk has its own backend process'
    else
        layout='This desk runs on a system of its own'
    fi
    echo "$page" | grep -q "<footer>$layout"
    if [ "$view_lock" = 1 ]; then
        if echo "$page" | grep -q 'class="view-switch"'; then echo "a locked desk has a view switch" >&2; exit 1; fi
    else
        echo "$page" | grep -q 'class="view-switch"'
        echo "$page" | grep -q -e "<button[^>]*value=\"$view\"[^>]*aria-pressed=\"true\"" \
            -e "<button[^>]*aria-pressed=\"true\"[^>]*value=\"$view\""
    fi
    if echo "$page" | grep -q -e 'Stablecoin balance' -e '0x[0-9a-f]\{30\}'; then echo "an unsigned visitor got data" >&2; exit 1; fi
done
wget -q -T 6 -O /dev/null http://explorer-frontend:3000/
wget -q -T 6 -O /dev/null --header='Content-Type: application/json' \
    --post-data='{"query":"{__typename}"}' http://explorer-backend:8199/graphql
SH
    )
    view_settings=$("$@" exec -T credit-creditor-web sh -ec '
        case "${CREDIT_VIEW_LOCK:-}" in 1) lock=1 ;; *) lock=0 ;; esac
        case "${CREDIT_VIEW_DEFAULT:-}" in advanced) view=advanced ;; *) view=business ;; esac
        printf "%s %s\n" "$lock" "$view"')
    backends=
    for role in $parties; do backends="$backends credit-$role"; done
    # shellcheck disable=SC2086
    "$@" exec -T credit-caddy sh -ec "$check_caddy" sh $view_settings $backends
    published=$("$@" port credit-caddy 80; "$@" port credit-caddy 443)
    test "$(printf '%s\n' "$published" | wc -l | tr -d ' ')" = 2
    printf 'Front door isolation passed for the desks and Midenscan\n'
fi

# The provisioner holds the distributor and no role's state.
check_provisioner=$(cat <<'SH'
test "$(id -u):$(id -g)" = 10001:11010
test ! -e /var/run/docker.sock
test -z "${LIFT_OPERATOR_TOKEN+x}"
awk '$5 ~ /^\/var\/lib\/lift\/(credit-roles|credit-token|roles|issuers)(\/|$)/ { exit 1 }' /proc/self/mountinfo
for role in originator creditor investor borrower authority holder recovery; do
    test ! -x "/var/lib/lift/credit-roles/$role"
    # what a role and the provisioner exchanged holds no key
    test -z "$(find "/var/lib/lift/credit-enrollment/$role" -type f \
        ! -name contact.json ! -name funding.bin ! -name directory.json ! -name stablecoin.txt -print -quit)"
done
SH
)
"$@" run --rm --no-deps -T --entrypoint sh credit-provision -ec "$check_provisioner"
printf 'Provisioner isolation passed\n'
