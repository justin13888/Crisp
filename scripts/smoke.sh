#!/usr/bin/env bash
# Runs the whole stack and drives it as its users would: the crisp-server and
# crisp-web images, PostgreSQL, and a mock OpenID Connect provider in
# containers, behind one origin, then tools/smoke against it with the real
# crisp-mcp. Everything is reachable on loopback only and removed at the end,
# whatever happens.
#
# Run it as `just smoke` (builds the images first) or `just smoke-run` (uses
# the images there are).
#
# CONTAINER_ENGINE picks podman (the default) or docker; CRISP_SERVER_IMAGE and
# CRISP_WEB_IMAGE the images to test.
set -euo pipefail

engine=${CONTAINER_ENGINE:-podman}
server_image=${CRISP_SERVER_IMAGE:-crisp-server}
web_image=${CRISP_WEB_IMAGE:-crisp-web}
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

cargo build -p crisp-mcp -p crisp-smoke
binaries=$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/debug

# Both ports are published under their own number, so the redirect URL and the
# issuer are the same inside the containers and out here.
read -r front_port provider_port < <(python3 -c '
import socket
sockets = [socket.socket() for _ in range(2)]
for each in sockets:
    each.bind(("127.0.0.1", 0))
print(*(each.getsockname()[1] for each in sockets))')
url=http://127.0.0.1:$front_port
issuer=http://127.0.0.1:$provider_port
client_secret=$(python3 -c 'import secrets; print(secrets.token_hex(16))')

run=crisp-smoke-$$
containers=()
cleanup() {
    status=$?
    trap - EXIT
    if [ "$status" -ne 0 ]; then
        for name in ${containers[@]+"${containers[@]}"}; do
            printf '\n--- %s ---\n' "$name" >&2
            "$engine" logs --tail 60 "$name" >&2 || true
        done
    fi
    # The first one owns the network the others joined, so it goes last.
    for ((i = ${#containers[@]} - 1; i >= 0; i--)); do
        "$engine" rm -f -v "${containers[i]}" >/dev/null || true
    done
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# start <name> <engine arguments...>: a container of this run.
start() {
    local name=$run-$1
    shift
    # Listed first, so one that was created but failed to start is removed too.
    containers+=("$name")
    "$engine" run -d --name "$name" "$@" >/dev/null
}

# The rest share the front's network, as the containers of one pod would.
start front \
    -p "127.0.0.1:$front_port:$front_port" -p "127.0.0.1:$provider_port:$provider_port" \
    -e "FRONT_PORT=$front_port" \
    -v "$root/tools/smoke/front.conf.template:/etc/nginx/templates/default.conf.template:ro,z" \
    docker.io/library/nginx:stable-alpine
network=(--network "container:$run-front")
# As deploy/ runs them.
hardened=(--read-only --cap-drop ALL --security-opt no-new-privileges)

start postgres "${network[@]}" \
    -e POSTGRES_USER=crisp -e POSTGRES_PASSWORD=crisp -e POSTGRES_DB=crisp \
    docker.io/library/postgres:17-alpine
start provider "${network[@]}" \
    -e "PORT=$provider_port" -e "ISSUER=$issuer" \
    -e CLIENT_ID=crisp -e "CLIENT_SECRET=$client_secret" \
    -e "REDIRECT_URL=$url/api/v1/auth/oidc/callback" \
    -e "LOGOUT_URL=$url/api/v1/auth/oidc/backchannel-logout" \
    -v "$root/tools/smoke/provider.js:/provider.js:ro,z" \
    docker.io/oven/bun:1-slim bun /provider.js
start web "${network[@]}" "${hardened[@]}" "$web_image"

# The server exits when PostgreSQL is not there yet. Over TCP, because the
# image's own setup phase answers on the socket.
for attempt in $(seq 60); do
    if "$engine" exec "$run-postgres" pg_isready -q -h 127.0.0.1 -U crisp; then
        break
    fi
    [ "$attempt" -lt 60 ] || { echo "PostgreSQL did not start" >&2; exit 1; }
    sleep 1
done

start server "${network[@]}" "${hardened[@]}" \
    -e CRISP_BIND_ADDR=0.0.0.0:8081 -e RUST_LOG=info,sqlx=warn,sea_orm_migration=warn \
    -e CRISP_DATABASE_URL=postgresql://crisp:crisp@127.0.0.1:5432/crisp \
    -e "CRISP_PLATFORM_SEED=$(python3 -c 'import secrets; print(secrets.token_hex(32))')" \
    -e CRISP_TRUSTED_PROXIES=127.0.0.1 \
    -e CRISP_READ_ACCESS=accounts \
    -e "CRISP_OIDC_ISSUER=$issuer" -e CRISP_OIDC_CLIENT_ID=crisp \
    -e "CRISP_OIDC_CLIENT_SECRET=$client_secret" \
    -e "CRISP_OIDC_REDIRECT_URL=$url/api/v1/auth/oidc/callback" \
    -e "CRISP_ALLOWED_ORIGINS=$url" \
    "$server_image"

for ready in "$url/api/v1/ready" "$url/index.html" "$issuer/keys"; do
    curl -fsS -o /dev/null --retry 60 --retry-delay 1 --retry-all-errors "$ready" 2>/dev/null ||
        { echo "$ready did not answer" >&2; exit 1; }
done

CRISP_SMOKE_URL=$url CRISP_SMOKE_ISSUER=$issuer CRISP_SMOKE_MCP=$binaries/crisp-mcp \
    "$binaries/crisp-smoke"
