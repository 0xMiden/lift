# Sourced by the Compose API checks with the same Compose arguments as roles-up.
compose_command=("$@")

compose() { "${compose_command[@]}" "$@"; }

role_url() {
    local port address
    port=$(compose exec -T "$1" sh -ec '
        address=${LIFT_LISTEN_ADDR:-0.0.0.0:57331}
        printf "%s" "${address##*:}"
    ') || return
    address=$(compose port "$1" "$port") || return
    printf 'http://%s' "$address"
}

role_token() {
    compose exec -T "$1" cat api.token
}

role() {
    local participant=$1 method=$2 path=$3 url token
    shift 3
    url=$(role_url "$participant") || return
    token=$(role_token "$participant") || return
    curl --noproxy '*' --silent --show-error --fail-with-body --max-time 300 \
        --request "$method" --header "Authorization: Bearer $token" \
        --header 'Content-Type: application/octet-stream' "$url$path" "$@"
}
