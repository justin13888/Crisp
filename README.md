# Crisp

A lightning-fast, offline-first cookbook for recording, sharing, and **cooking
from** recipes.

Every recipe is one self-contained, signed `.crisp` file: text, quantities,
timers, temperatures, and photos in a single canonical-CBOR document, signed
with a post-quantum hybrid signature. Files move between devices and people
as-is; a Crisp server can endorse and index them, but nothing needs one.

- **Offline first.** The web app installs as a PWA and works with no network:
  your library, the editor, and cook mode run entirely on the device.
- **Built for the stove.** Cook mode shows one step at a time in large type,
  with the step's ingredients scaled and converted, tap-to-start timers that
  survive a phone lock, a mise-en-place checklist, and the screen kept awake.
- **Yours.** Your identity is a random key that never leaves your device
  except as a passphrase-protected backup file.

## Repository layout

| Path | What | Stack |
| --- | --- | --- |
| [`spec/`](spec/) | The Crisp v1 format — [`crisp-v1.cddl`](spec/crisp-v1.cddl) (structure), [`README.md`](spec/README.md) (semantics, crypto, verification), [`compliance/`](spec/compliance/) (test suite), [`openapi.json`](spec/openapi.json) (server contract) | CDDL, OpenAPI 3.2 |
| [`core/`](core/) | `crisp-core` — the only implementation of the format: canonical CBOR, Composite ML-DSA, identities and key files, the A–E verifier, authoring, scaling/units/formatting | Rust |
| [`server/`](server/) | `crisp-server` — stores, verifies, endorses, and indexes bundles | Rust, [kynos](https://crates.io/crates/kynos), PostgreSQL |
| [`wasm/`](wasm/) | `crisp-wasm` — `crisp-core` plus the [spargen](https://crates.io/crates/spargen)-generated server client, compiled to WebAssembly with generated TypeScript types | Rust → WASM |
| [`mcp/`](mcp/) | `crisp-mcp` — an MCP server that lets an LLM write, edit, sign, store, and publish recipes ([docs/mcp.md](docs/mcp.md)) | Rust, [rmcp](https://crates.io/crates/rmcp) |
| [`client/`](client/) | The web app — a thin UI over `crisp-wasm` | React, TypeScript, rsbuild, Bun |
| [`tools/ingredients/`](tools/ingredients/) | `crisp-ingredients` — regenerates the ingredient index in [`spec/ingredients/`](spec/ingredients/) from pinned open data and committed rules ([design](docs/ingredient-index.md)) | Rust |
| [`tools/smoke/`](tools/smoke/) | `crisp-smoke` — drives the whole running stack as its users would (`just smoke`) | Rust |
| [`deploy/`](deploy/) | Kubernetes manifests for the server, the web app, PostgreSQL, and the ingress ([docs/deployment.md](docs/deployment.md)) | Kustomize |

`core`, `server`, `wasm`, `mcp`, and the crates in `tools/` form a Cargo
workspace; `client` is toolchained with Bun. The server's OpenAPI document is generated from its routes and the
client is generated from that document, so the two cannot drift.

## Prerequisites

- [Rust](https://rustup.rs) (`rust-toolchain.toml` pins the channel) and the
  WASM target: `rustup target add wasm32-unknown-unknown`
- `wasm-bindgen-cli` at the version in `Cargo.lock`:
  `cargo install wasm-bindgen-cli --version <version> --locked`
- [Bun](https://bun.sh) and [just](https://github.com/casey/just)
- Docker or Podman, for PostgreSQL (only needed to run a server)
- Optional: [Lefthook](https://github.com/evilmartians/lefthook) (`lefthook install`)

## Getting started

```bash
just wasm                # build the client engine into client/public/crisp-wasm
cd client
bun install
bun run dev              # http://localhost:3000
```

That is all you need to write and cook recipes. To run a server as well:

```bash
cp server/.env.example server/.env   # then set CRISP_PLATFORM_SEED (openssl rand -hex 32)
just dev                             # PostgreSQL via Compose + the server on :8080
```

`just dev` and `compose.yaml` are for local development only: they use fixed
database credentials, publish PostgreSQL on the host, and put nothing in
front of the server. A public server runs only as a container on Kubernetes
behind an ingress that terminates TLS: follow
[`docs/deployment.md`](docs/deployment.md), which covers the images, the
Kustomize manifests in [`deploy/`](deploy/), a
[private server step by step](docs/deployment.md#a-private-server-step-by-step),
secrets, platform-key custody, backups, migrations, and incident runbooks.
What a public server defends against, and how, is in
[`docs/threat-model.md`](docs/threat-model.md).

### Server configuration

The four secrets are read from files: `NAME_FILE` holds the path of a file with
the value, read once at startup, with one trailing newline ignored. Each can
also be set directly as `NAME`, for local development; a process's environment
is readable by anything running as the same user and inherited by its children.
Setting both forms, or naming a file that cannot be read, stops the server at
startup. An empty file, like an empty variable, counts as unset.

| Variable | Required | Default | Meaning |
| --- | --- | --- | --- |
| `CRISP_DATABASE_URL_FILE` or `CRISP_DATABASE_URL` | yes | — | PostgreSQL URL |
| `CRISP_DB_MAX_CONNECTIONS` | | `10` | Connection-pool size |
| `CRISP_DB_ACQUIRE_TIMEOUT_SECS` | | `5` | How long a request waits for a pooled connection (including opening one) before it answers 503 |
| `CRISP_DB_STATEMENT_TIMEOUT_SECS` | | `30` | Server-side `statement_timeout` on every connection, migrations included; a cancelled statement answers 503 |
| `CRISP_DB_MIGRATION_LOCK_TIMEOUT_SECS` | | `300` | How long boot waits for another replica's migration run to release the migration lock before it fails ([migrations](docs/deployment.md#migrations)) |
| `CRISP_PLATFORM_SEED_FILE` or `CRISP_PLATFORM_SEED` | yes | — | 64 hex chars; the endorsement key's seed — keep it secret and stable ([custody](docs/deployment.md#platform-key-custody)) |
| `CRISP_PLATFORM_RETIRED_SEEDS_FILE` or `CRISP_PLATFORM_RETIRED_SEEDS` | | none | Comma-separated `SEED_HEX@VALID_UNTIL` retired keys the server still holds during a graceful rotation ([rotation](docs/deployment.md#rotation-policy)) |
| `CRISP_BIND_ADDR` | | `127.0.0.1:8080` | Listen address; plaintext HTTP/1.1, never TLS. The image sets `0.0.0.0:8080`, the pod's port behind the Service and ingress; never bind `0.0.0.0` on a host |
| `CRISP_ALLOWED_ORIGINS` | | any | Comma-separated CORS origins |
| `CRISP_MAX_BUNDLE_BYTES` | | 16 MiB | Largest accepted upload |
| `CRISP_QUOTA_BYTES_PER_ACCOUNT` | | 256 MiB | Endorsed bytes one account may store across all its revisions; at least `CRISP_MAX_BUNDLE_BYTES`, and set well above it, since the endorsed bundle is larger than the upload. Past it a publish answers 403 `quota_exceeded` |
| `CRISP_QUOTA_BUNDLES_PER_ACCOUNT` | | `5000` | Bundles (revisions) one account may store; past it a publish answers 403 `quota_exceeded` |
| `CRISP_MAX_STORED_BYTES` | | no cap | Endorsed bytes the whole server may store; past it a publish answers 507 `storage_full` |
| `CRISP_MAX_UPLOADS` | | `4` | Uploads in flight at once in one server process, held open or being published; past it one is refused 503 with `Retry-After` before its body is read. Allow about 150 MB of memory for each ([memory](docs/deployment.md#memory)) |
| `CRISP_MAX_UPLOADS_PER_ACCOUNT` | | `2` | The same for one account; past it 429 with `Retry-After` |
| `CRISP_MAX_DOWNLOADS` | | `4` | Bundles being sent at once by one server process; past it one waits up to 5 seconds, then is refused 503 with `Retry-After`. Allow about 50 MB of memory for each ([memory](docs/deployment.md#memory)) |
| `CRISP_MAX_DOWNLOADS_PER_CLIENT` | | `2` | The same for one client IP; past it 429 with `Retry-After` |
| `CRISP_VERIFY_CONCURRENCY` | | CPU count | Signature verifications and endorsements run at once; more wait their turn |
| `CRISP_SESSION_TTL_SECS` | | 30 days | Session lifetime |
| `CRISP_CHALLENGE_TTL_SECS` | | 5 minutes | Login challenge lifetime |
| `CRISP_PURGE_INTERVAL_SECS` | | 10 minutes | How often expired sessions, challenges, provider logins, and device codes are purged |
| `CRISP_READ_ACCESS` | | `public` | Who may browse, search, and download recipes and read account profiles: `public` for anyone, `accounts` for a signed-in account ([private servers](docs/deployment.md#private-servers)) |
| `CRISP_OIDC_ISSUER` | | none | The OpenID Connect provider's issuer URL. Set with the client id, the redirect URL, and a client secret or key, it makes registering and signing in need a login there as well as the Crisp key ([private servers](docs/deployment.md#private-servers)) |
| `CRISP_OIDC_CLIENT_ID` | with the issuer | — | This server's client id at the provider |
| `CRISP_OIDC_CLIENT_SECRET_FILE` or `CRISP_OIDC_CLIENT_SECRET` | with the issuer, unless the key is set | — | Its client secret — keep it secret |
| `CRISP_OIDC_CLIENT_KEY_FILE` or `CRISP_OIDC_CLIENT_KEY` | with the issuer, instead of the secret | — | Its Ed25519 private key, PKCS#8 DER in base64 on one line, for a provider that enforces FAPI 2.0 ([how](docs/deployment.md#signing-in-with-a-client-key)) — keep it secret |
| `CRISP_OIDC_REDIRECT_URL` | with the issuer | — | The server's public callback URL, ending in `/api/v1/auth/oidc/callback`, as registered at the provider |
| `CRISP_OIDC_SESSION_TTL_SECS` | | 24 hours | Lifetime of a session signed in through the provider; replaces `CRISP_SESSION_TTL_SECS` there |
| `CRISP_DEVICE_SESSION_TTL_SECS` | | 1 hour | Lifetime of a session an [approved agent device](docs/mcp.md#servers-that-sign-in-through-a-provider) signed in for; needs the issuer |
| `CRISP_DEVICE_APPROVAL_TTL_SECS` | | 30 days | How long a device stays approved after its owner's last sign-in through the provider; needs the issuer |
| `CRISP_LIMIT_REGISTER` | | `10/3600` | Registrations per client IP, as `REQUESTS/SECONDS` |
| `CRISP_LIMIT_CHALLENGE` | | `10/300` | Login challenges per username |
| `CRISP_LIMIT_CHALLENGE_PEER` | | `30/60` | Login challenges per client IP, any username |
| `CRISP_LIMIT_LOGIN` | | `30/60` | Logins per client IP; starting a login at the OpenID Connect provider counts as one too |
| `CRISP_LIMIT_DEVICE_CODE` | | `10/3600` | New approval codes for agent devices per account |
| `CRISP_LIMIT_DEVICE_APPROVE` | | `20/600` | Approval codes looked up and approved per account |
| `CRISP_LIMIT_PUBLISH` | | `60/3600` | Uploads per account |
| `CRISP_LIMIT_SUGGEST` | | `20/3600` | Ingredient-index suggestions per account |
| `CRISP_LIMIT_REPORT` | | `20/3600` | Reports filed against documents per account |
| `CRISP_LIMIT_QUERY` | | `120/60` | Browse and search requests per client IP, shared |
| `CRISP_TRUSTED_PROXIES` | | none | Comma-separated proxy addresses or `address/prefix` networks whose forwarding header names the client: in a cluster, the pod CIDR ([trusted proxies](#ingress-and-client-addresses)); unset logs a WARN at startup |
| `CRISP_PROXY_HEADER` | | `x-forwarded-for` | The header those proxies write: `x-forwarded-for` or `forwarded` (RFC 7239) |
| `CRISP_HEADER_TIMEOUT_SECS` | | `30` | Time a client has to send a request head; also how long an idle keep-alive connection is kept |
| `CRISP_BODY_IDLE_TIMEOUT_SECS` | | `30` | Time a request body may go without a byte arriving before the request is answered 408 |
| `CRISP_RESPONSE_IDLE_TIMEOUT_SECS` | | `30` | Time a client may take nothing of its answer before its connection is closed; the kernel keeps it, on Linux only |
| `CRISP_MAX_CONNECTIONS` | | `1024` | Open connections; more wait in the accept backlog. Each HTTP/1.1 connection carries one request at a time, and can hold about 0.2 MB of memory; an answer left unread on a closed connection is not counted ([sizing](docs/deployment.md#memory)) |
| `CRISP_ADMIN_USR_IDS` | | none | Comma-separated `usr…` ids of the accounts that may call the `/admin` moderation routes ([policy](docs/public-server-policy.md#41-administrators)) |
| `CRISP_ABUSE_CONTACT` | | none | Where to report abuse or send a takedown notice (e-mail or web address), advertised by `GET /server-info`; a WARN is logged at startup when unset |
| `CRISP_TERMS_URL` | | none | The operator's terms of service (`http(s)` URL), advertised by `GET /server-info` and shown at registration; a WARN is logged at startup when unset |
| `RUST_LOG` | | `info` | Log filter |
| `CRISP_LOG_FORMAT` | | `text` | `text` for human-readable lines, `json` for one JSON object per event |
| `CRISP_METRICS_BIND_ADDR` | | `127.0.0.1:9464` | Listen address of the separate, unauthenticated Prometheus listener (`GET /metrics`); `off` disables it; must differ from `CRISP_BIND_ADDR`. In a pod, `0.0.0.0:9464` for an in-cluster scraper, never behind the ingress ([metrics](docs/deployment.md#observability)) |

**Probes and database outages.** `GET /api/v1/health` is the liveness probe:
it answers 200 whenever the process serves and never touches PostgreSQL.
`GET /api/v1/ready` is the readiness probe: 200 while the database answers a
ping, 503 otherwise. While the database is unreachable, overloaded, or a
statement times out, every operation that needs it answers 503
`application/problem+json` with `code: "unavailable"` — never 401, so a
client keeps its session token and retries. At boot the server connects once
and exits non-zero if PostgreSQL is unavailable; it does not retry itself,
and relies on the kubelet's restart backoff for retry. In the cluster, `health`
is the startup and liveness probe and `ready` the readiness probe
([manifests](docs/deployment.md#first-deployment)).

### Ingress and client addresses

The server speaks plaintext HTTP/1.1 and never terminates TLS. A public
server runs as a pod behind a Kubernetes ingress (an Ingress controller or a
Gateway API implementation) that terminates TLS, offers HTTP/2 to clients,
and forwards HTTP/1.1 to the pod. HTTP/1.1 is the only upstream protocol
supported: the listener refuses h2c, and the reasons are in
[Protocol](docs/deployment.md#protocol). The work is split between them:

| Protection | Where | How |
| --- | --- | --- |
| TLS, `Strict-Transport-Security`, HTTP/2 to clients | ingress | Only the ingress knows the client's scheme; the server has no TLS setting at all |
| Total time to read a request body | ingress | Traefik's buffering middleware and entry-point read timeout; a Gateway route's `timeouts.request` |
| Request body size | both | The ingress caps it a little above `CRISP_MAX_BUNDLE_BYTES`, so the server's `413` problem still reaches the client |
| Request-head and body-idle timeouts, connection cap | both | The server's `CRISP_HEADER_TIMEOUT_SECS`, `CRISP_BODY_IDLE_TIMEOUT_SECS`, `CRISP_MAX_CONNECTIONS` also hold if the ingress is misconfigured |
| Per-operation rate limits (`CRISP_LIMIT_*`) | server | Keyed by the client address below |
| Who reaches the pod | NetworkPolicy | Only the ingress controller reaches the API port, so only it can name a client |
| `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY` | server | On every response, so a downloaded bundle is never rendered as anything but `application/octet-stream` |

**Trusted proxies.** Forwarding headers are written by whoever sends the
request, so by default the server believes none of them: the client is the
TCP peer, and behind an ingress every client shares the ingress's budgets,
which start-up warns about. Set `CRISP_TRUSTED_PROXIES` to the network the
ingress controller connects from, the cluster's pod CIDR (e.g.
`10.244.0.0/16`; [how to find it](docs/deployment.md#client-addresses)). The
server then reads the header named by `CRISP_PROXY_HEADER`
(`X-Forwarded-For` by default) from the right: the element a trusted peer
wrote names the client, unless that address is itself trusted, in which case
the next element to its left is read. Anything further left was written by
the client and is ignored, so a client cannot choose the address it is
limited by. This holds only while nothing but the ingress can reach the
server: the NetworkPolicies in `deploy/` admit only the
controller's namespace, and the Service is `ClusterIP`. Trust nothing wider
than the pod CIDR. The startup log line `client addresses` prints the policy
and header in force.

[`deploy/`](deploy/) routes one hostname through Traefik or a Gateway API
implementation, `/api` to the server and the rest to the web app
([how](docs/deployment.md#first-deployment)).

Whatever terminates TLS should allow a little more than
`CRISP_MAX_BUNDLE_BYTES` (16 MiB), so an oversized upload reaches the server
and gets its documented `413` `application/problem+json` answer. Per-client
connection limits and address bans, where you want them, also belong there.

## Writing your first recipe

1. **Create your identity** — *Settings → Identity*. Pick a display name and a
   passphrase, then **download the backup** (`crisp-identity.crispkey`). The
   key never leaves the device otherwise; without it you cannot revise your
   recipes as the same author.
2. **New recipe** — type the title, yield (`24` / `cookies`), and times
   (`20 min`, `1h 30m`, `1:30`).
3. **Ingredients** — amounts are parsed as you type: `1 1/2 cups`, `1½ cups`,
   `200 g`, `2-3 tbsp`, `~1 tsp`, `3 cloves`, `to taste`. Paste a whole list
   at once; a line ending in `:` starts a group. Mark salt-for-the-water style
   amounts **fixed** so they never scale, and add an alternative measure
   (`120 g` next to `1 cup`) for metric cooks.
4. **Steps** — one paragraph per step. Attach the ingredients the step uses
   (with a portion, e.g. half the butter), timers (several per step; mark
   oven and resting waits **passive**), heat level, and temperature.
5. **Save** — the draft is sealed into a signed `.crisp` file in your library.
   Editing it later creates a new revision of the same recipe; editing someone
   else's creates your own fork.
6. **Share** — *Export* hands you the `.crisp` file (share sheet on phones);
   *Import* (or drag-and-drop, or "Open with Crisp") adds one.
7. **Cook** — *Start cooking*: tick off the mise en place, then follow one
   step at a time. Swipe or use ←/→ and Space; number keys start a step's
   timers. Progress and timers survive reloads and a locked phone.

## Authoring with an LLM

`crisp-mcp` lets an LLM client such as Claude Code or Claude Desktop write
recipes into your library and sign them with your own key. Skills in
[`crisp-skills`](https://github.com/justin13888/crisp-skills) tell the model
how to research a dish: separate verifiable facts from preference, cite every
source, and never present one version as the definitive recipe. For setup,
see [docs/mcp.md](docs/mcp.md).

## Development

| Command | What it does |
| --- | --- |
| `just test` | All Rust tests (includes the compliance suite and OpenAPI contract checks) |
| `just lint` / `just format-check` | Clippy (`-D warnings`) / rustfmt |
| `just wasm` | Build `crisp-wasm` and refresh `client/src/generated/crisp.d.ts` |
| `just wasm-test` | Run the WASM tests under Node |
| `just openapi` | Regenerate `spec/openapi.json` from the server's routes |
| `just compliance` | Regenerate the compliance suite in `spec/compliance/` |
| `just ingredients` / `just ingredients-check` | Regenerate the ingredient index in `spec/ingredients/` / fail if it is stale |
| `just coverage` | Rust coverage report |
| `just manifests-check` | Render and validate every supported combination of `deploy/` |
| `just smoke` | Build both images, run the whole stack in containers, and drive it through the web API and `crisp-mcp` |
| `just dev` | PostgreSQL + the server |
| `bun test` / `bun run typecheck` / `bun run build` (in `client/`) | Client unit tests, types, production build |
| `bun x biome format .` / `bun x biome lint .` (in `client/`) | Client formatting and lint |
| `bun run e2e` (in `client/`) | Playwright end-to-end suite (phone and tablet) |

CI runs the check behind every command above on every pull request, except
`just dev`, `just openapi`, and `just compliance`; the last two regenerate
checked-in files, which `just test` verifies are current. CI also runs the
file-length gate (`just file-size`).

## License

Crisp is licensed under the GNU AGPL-3.0. Network use of a modified version
requires sharing the corresponding source.
