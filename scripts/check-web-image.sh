#!/usr/bin/env bash
# Checks a built crisp-web image: runs it as a hardened pod would (non-root,
# read-only root, no capabilities, no writable volume) and asserts what
# client/nginx.conf promises over HTTP.
#
#   scripts/check-web-image.sh [image]      # default: crisp-web
#
# CONTAINER_ENGINE picks podman or docker (default: podman when installed).
# Needs curl and bun, with client/ dependencies installed: the expected
# Content-Security-Policy is read from client/rsbuild.config.ts.
set -euo pipefail

image=${1:-crisp-web}
engine=${CONTAINER_ENGINE:-$(command -v podman >/dev/null && echo podman || echo docker)}
root=$(cd "$(dirname "$0")/.." && pwd)

expected_csp=$(cd "$root/client" && bun -e '
  import { CONTENT_SECURITY_POLICY, HEADER_ONLY } from "./rsbuild.config.ts";
  console.log([...CONTENT_SECURITY_POLICY, ...HEADER_ONLY].join("; "));
')

failures=0
# expect <what> <actual> <expected>
expect() {
    if [ "$2" = "$3" ]; then
        echo "ok    $1"
    else
        printf 'FAIL  %s\n        expected: %s\n        actual:   %s\n' "$1" "$3" "$2"
        failures=$((failures + 1))
    fi
}

work=$(mktemp -d)
container=
cleanup() {
    status=$?
    if [ -n "$container" ]; then
        [ "$status" -eq 0 ] || "$engine" logs "$container" >&2 || true
        "$engine" rm -f "$container" >/dev/null
    fi
    rm -rf "$work"
}
trap cleanup EXIT

# Podman mounts a writable tmpfs over /tmp and /run by default; Kubernetes
# and Docker do not.
read_only=(--read-only)
[ "$engine" != podman ] || read_only+=(--read-only-tmpfs=false)
container=$("$engine" run -d "${read_only[@]}" --cap-drop ALL \
    --security-opt no-new-privileges -p 127.0.0.1::8080 "$image")
base="http://$("$engine" port "$container" 8080/tcp | head -n 1)"
curl -sS -o /dev/null --retry 20 --retry-delay 1 --retry-all-errors "$base/"

# get <path>: leaves the response in $work/head and $work/body.
get() {
    curl -sS -D "$work/head" -o "$work/body" "$base$1"
}
status() {
    awk 'NR == 1 { print $2 }' "$work/head"
}
header() {
    tr -d '\r' <"$work/head" | awk -v name="$1" '
        { at = index($0, ":") }
        tolower(substr($0, 1, at - 1)) == name { print substr($0, at + 2) }'
}

expect "the image's user is numeric and not root" \
    "$("$engine" image inspect --format '{{.Config.User}}' "$image" | grep -cE '^[1-9][0-9]*$')" 1
expect "the server does not run as root" \
    "$("$engine" exec "$container" sh -c '[ "$(id -u)" -ne 0 ] && echo non-root')" non-root
expect "the root filesystem is read-only" \
    "$("$engine" exec "$container" sh -c 'grep -cE "^[^ ]+ / [^ ]+ ro[, ]" /proc/mounts')" 1

get /index.html
cp "$work/body" "$work/index.html"
expect "/index.html is served" "$(status)" 200
expect "/index.html is the app" "$(grep -c 'id="root"' "$work/index.html")" 1

for path in / /settings /recipe/not-a-file; do
    get "$path"
    expect "$path answers 200" "$(status)" 200
    expect "$path is index.html" \
        "$(cmp -s "$work/body" "$work/index.html" && echo same || echo different)" same
    expect "$path is HTML" "$(header content-type)" text/html
    expect "$path carries the policy in client/rsbuild.config.ts" \
        "$(header content-security-policy)" "$expected_csp"
    expect "$path is revalidated" "$(header cache-control)" no-cache
done

get /sw.js
expect "/sw.js is served" "$(status)" 200
expect "/sw.js is JavaScript" "$(header content-type)" application/javascript
expect "/sw.js is revalidated" "$(header cache-control)" no-cache
expect "/sw.js carries the policy" "$(header content-security-policy)" "$expected_csp"

get /crisp-wasm/crisp_bg.wasm
expect "the engine is served" "$(status)" 200
expect "the engine is application/wasm" "$(header content-type)" application/wasm
expect "the engine, whose name has no hash, is revalidated" \
    "$(header cache-control)" no-cache

# Without a match the fallback answers 404, which the checks below report.
asset=$(grep -oE '/static/js/[^"]+\.js' "$work/index.html" | head -n 1 || true)
get "${asset:-/static/js/none-in-index.html}"
expect "a hashed asset is served" "$(status)" 200
expect "a hashed asset is cached for good" \
    "$(header cache-control)" "public, max-age=31536000, immutable"

for path in /static/js/missing.js /crisp-wasm/missing.wasm; do
    get "$path"
    expect "$path is missing, not the page" "$(status)" 404
    expect "$path is not cached" "$(header cache-control)" ""
    expect "$path carries the policy" "$(header content-security-policy)" "$expected_csp"
done

if [ "$failures" -gt 0 ]; then
    echo "$failures check(s) failed on $image" >&2
    exit 1
fi
echo "All checks passed on $image."
