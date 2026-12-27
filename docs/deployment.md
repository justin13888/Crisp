# Deploying and operating crisp-server

This guide covers running `crisp-server` in production: the supported
topology, the protocol it speaks, secrets, the platform endorsement key,
backups, migrations, scaling, observability, and upgrades. It ends with
runbooks for the incidents that need one. The manifests are in
[`deploy/`](../deploy/); to run a server for yourself and people you know,
start at [A private server, step by step](#a-private-server-step-by-step). For local development use
`just dev` and the development [`compose.yaml`](../compose.yaml) instead;
neither is safe on a reachable host, and neither is a production path.

## Topology

`crisp-server` is deployed **only as a container on Kubernetes, behind an
Ingress or a Gateway API gateway**. There is no other supported way to run a
public server: no host reverse proxy, no Compose stack, no systemd unit, and
no server exposed directly.

```
Internet ──TLS──▶ ingress controller ──HTTP/1.1──▶ Service crisp-server ──▶ pod :8080 ──▶ PostgreSQL
                  (terminates TLS)     (cluster      (ClusterIP)              │
                                        network)                      :9464 metrics ◀── in-cluster scraper
```

- **The ingress terminates TLS; the server never does.** The server has no
  TLS listener and reads no certificate, key, or TLS setting, and the image
  carries none. It speaks plaintext HTTP/1.1 on the pod network only
  ([Protocol](#protocol)).
- **One or more server replicas** behind one Service, rolled out with the
  `RollingUpdate` strategy. Replicas keep no state of their own: accounts,
  bundles, sessions, and the rate-limit counters all live in PostgreSQL, and
  boot migrations are serialised by an advisory lock. See
  [Scaling](#scaling).
- **PostgreSQL outside the server's pod**: a managed instance (RDS, Cloud SQL,
  Neon, …) with `sslmode=require` in its URL, or a cluster run by
  an operator such as CloudNativePG. Use its point-in-time recovery alongside
  the logical [backups](#backups) below.
- **Only the ingress controller reaches the API port**, enforced by a
  NetworkPolicy, and only the metrics scraper reaches the metrics port
  ([First deployment](#first-deployment)).

What the ingress enforces and what the server does:

| Concern | Where | Why there |
| --- | --- | --- |
| TLS, certificates, `Strict-Transport-Security` | ingress | The server never terminates TLS and cannot know the client's scheme. |
| HTTP/2 and HTTP/3 to clients | ingress | The server speaks HTTP/1.1 to the ingress only ([Protocol](#protocol)). |
| Total time to read a request body | ingress | The ingress buffers or times the whole body; the server only bounds idle gaps. |
| Request body size | both | The ingress caps it a little above `CRISP_MAX_BUNDLE_BYTES` (16 MiB), so an oversized upload still reaches the server's documented `413` problem; the server's cap is the authority. Every body but an upload is capped at 64 KiB, by the server alone ([Memory](#memory)). |
| Request-head, body-idle, and response-idle timeouts, connection cap | both | The server's own limits (`CRISP_HEADER_TIMEOUT_SECS`, `CRISP_BODY_IDLE_TIMEOUT_SECS`, `CRISP_RESPONSE_IDLE_TIMEOUT_SECS`, `CRISP_MAX_CONNECTIONS`) still hold if the ingress is misconfigured. |
| Uploads in flight (`CRISP_MAX_UPLOADS`, `CRISP_MAX_UPLOADS_PER_ACCOUNT`) | server | They protect the server's memory, and only it knows the account; an ingress that buffers bodies also keeps slow uploads from holding them ([Memory](#memory)). |
| Downloads in flight (`CRISP_MAX_DOWNLOADS`, `CRISP_MAX_DOWNLOADS_PER_CLIENT`) | server | They protect the same memory; an ingress that buffers responses keeps slow readers from holding them ([Memory](#memory)). |
| Rate budgets (`CRISP_LIMIT_*`) | server | They key on the account and username as well as the address, which only the server knows; the ingress supplies the client address through `CRISP_TRUSTED_PROXIES` ([Client addresses](#client-addresses)). |
| Who can reach the pod | NetworkPolicy | A forwarding header is believed only from the ingress, so nothing else may connect to the API port. |

What each choice defends against is in the [threat model](threat-model.md).

**Footguns this topology rules out.** Each of these breaks an assumption
above, and none is supported:

- exposing the server any way but through the ingress: a `NodePort` or
  `LoadBalancer` Service, `hostNetwork` or `hostPort`, a published container
  port on a host, or `kubectl port-forward --address 0.0.0.0`;
- binding `CRISP_BIND_ADDR` to `0.0.0.0` anywhere but a pod network (the
  code default is loopback; the image and the ConfigMap set
  `0.0.0.0:8080`, which is right inside a pod, and only there);
- trusting a proxy range broader than the network the ingress connects from:
  `CRISP_TRUSTED_PROXIES` is the pod CIDR, never `10.0.0.0/8` or the like
  (a zero-length prefix is refused at startup);
- routing `/metrics` or the metrics port through the Ingress or Gateway;
- configuring the ingress to speak h2c or TLS to the backend;
- more replicas times `CRISP_DB_MAX_CONNECTIONS` than the database's
  `max_connections` allows ([Scaling](#scaling)).

## Protocol

The ingress-to-server hop is **plaintext HTTP/1.1**, and nothing else is
supported or served: `crisp-server` builds kynos without its `http2` and
`tls` features, so the listener refuses a prior-knowledge HTTP/2 (h2c)
preface and holds no TLS code at all
([`server/src/routes.rs`](../server/src/routes.rs)). HTTP/2, and HTTP/3
where the controller offers it, are still negotiated with clients by the
ingress, which owns TLS.

Why HTTP/1.1 rather than h2c for the upstream hop:

- It is what every common ingress controller and Gateway API implementation
  speaks to a backend by default. h2c needs an explicit opt-in per Service
  (Traefik's `h2c` scheme, the `kubernetes.io/h2c` `appProtocol`, or an
  Envoy/HAProxy cluster option), and some controllers have no h2c upstream
  at all.
- It needs no per-Service configuration: the Service declares
  `appProtocol: http` only to make the choice explicit.
- Keep-alive connection reuse gives the ingress the benefit h2c's
  multiplexing would on a low-latency in-cluster hop: the controller keeps a
  pool of warm connections to the pod.
- Bundle upload and download, sign-in, and search have no streaming or
  many-small-requests workload where h2c on the last hop pays for itself.

Each HTTP/1.1 connection carries one request at a time, so
`CRISP_MAX_CONNECTIONS` (default 1024) also bounds the requests in flight.

## Cluster prerequisites

- A Kubernetes cluster, 1.30 or later, with a NetworkPolicy-enforcing CNI
  (Calico, Cilium, …), and `kubectl`.
- An ingress controller (Traefik 3.5 or later for the component in `deploy/`)
  or a Gateway API implementation, with certificates (e.g. cert-manager with
  ACME), and a DNS name.
- PostgreSQL 17 or 18, the major versions the server is tested on, reachable
  from the `crisp` namespace, or the
  [CloudNativePG](https://cloudnative-pg.io) operator and its
  [Barman Cloud plugin](https://cloudnative-pg.io/plugin-barman-cloud/) (which
  needs cert-manager), both in the `cnpg-system` namespace, to run one.
- Off-cluster storage for backups (object storage or another machine).
- A secret store for the platform seed outside the cluster (a password
  manager vault, a cloud secret manager, or an offline copy; see
  [Platform key custody](#platform-key-custody)), and Secrets encrypted at
  rest in the cluster.

## Secrets and configuration

The server reads its secrets from files and everything else from environment
variables. In the `crisp` namespace the secrets are in a Secret, mounted as
files, and the rest is in a ConfigMap. The full variable list is in the
[README](../README.md#server-configuration).

| The file named by | Instead of the variable |
| --- | --- |
| `CRISP_DATABASE_URL_FILE` | `CRISP_DATABASE_URL` |
| `CRISP_PLATFORM_SEED_FILE` | `CRISP_PLATFORM_SEED` |
| `CRISP_PLATFORM_RETIRED_SEEDS_FILE` | `CRISP_PLATFORM_RETIRED_SEEDS` |
| `CRISP_OIDC_CLIENT_SECRET_FILE` | `CRISP_OIDC_CLIENT_SECRET` |
| `CRISP_OIDC_CLIENT_KEY_FILE` | `CRISP_OIDC_CLIENT_KEY` |

Use the files on any deployment. A process's environment is readable in
`/proc/<pid>/environ` by anything running as the same user, is inherited by
every child process, and ends up in crash reports and debugging output. The
server reads each file once, at startup, and ignores one trailing newline. An
empty file counts as unset. It refuses to start when both forms of a secret are
set, or when a file it is given cannot be read.

[`deploy/base`](../deploy/base/server.yaml) sets all five and mounts the Secret
read-only at `/run/secrets/crisp`. The keys below keep the variables' names,
and each becomes the file of that name.

**The Secret**, named `crisp-server`, holds:

| Key | When |
| --- | --- |
| `CRISP_PLATFORM_SEED` | always |
| `CRISP_OIDC_CLIENT_SECRET` | on a [private server](#private-servers), which `deploy/` is unless you change it |
| `CRISP_OIDC_CLIENT_KEY` | instead of the client secret, for a provider that [enforces FAPI 2.0](#signing-in-with-a-client-key) |
| `CRISP_DATABASE_URL` | unless the `cloudnative-pg` component supplies the database |
| `CRISP_PLATFORM_RETIRED_SEEDS` | during a [rotation](#rotation-policy) |

No manifest contains it. Create it from values read off the terminal, so none
reaches shell history or a process's arguments:

```bash
kubectl apply -f deploy/base/namespace.yaml
read -rs seed     # the platform seed from your secret store (openssl rand -hex 32, generated once)
read -rs client   # the client secret from your OpenID Connect provider
read -rs url      # postgresql://crisp:…@db.example.internal:5432/crisp?sslmode=require
kubectl -n crisp create secret generic crisp-server --from-env-file=<(
  printf 'CRISP_PLATFORM_SEED=%s\nCRISP_OIDC_CLIENT_SECRET=%s\n' "$seed" "$client"
  [ -z "$url" ] || printf 'CRISP_DATABASE_URL=%s\n' "$url")
unset seed client url
```

Press Enter at the last prompt when CloudNativePG runs the database. Its
component mounts the URL the operator writes instead, and has the server
require TLS.

The keys that are not always there, `CRISP_OIDC_CLIENT_SECRET`,
`CRISP_OIDC_CLIENT_KEY`, and `CRISP_PLATFORM_RETIRED_SEEDS`, may be left out:
the base puts an empty file where the Secret has none. The Secret itself must
exist, or the pods wait in `ContainerCreating`.

Restrict `get`/`list` on Secrets in the namespace to the operators who can
deploy (anyone who can read the Secret, or exec into the pod, holds the
seed), and keep Secrets encrypted at rest. A Secret synced from an external
manager (External Secrets Operator, the Secrets Store CSI driver) works the
same way, as long as it is named `crisp-server` and carries these keys.

**The ConfigMap** holds the rest. [`deploy/base/server.env`](../deploy/base/server.env)
is its content, and an overlay replaces values in it, as
[the example](../deploy/overlays/example/kustomization.yaml) does with
`behavior: merge`. Set at least the hostname (`CRISP_OIDC_REDIRECT_URL`,
`CRISP_ALLOWED_ORIGINS`), the provider (`CRISP_OIDC_ISSUER`,
`CRISP_OIDC_CLIENT_ID`), and the pod CIDR (`CRISP_TRUSTED_PROXIES`; see
[Client addresses](#client-addresses)).

A **public** server sets `CRISP_READ_ACCESS=public`, and these three as well
([policy](public-server-policy.md), §4):

| Variable | Example |
| --- | --- |
| `CRISP_ADMIN_USR_IDS` | `usr1...` |
| `CRISP_ABUSE_CONTACT` | `mailto:abuse@example.com` |
| `CRISP_TERMS_URL` | `https://example.com/terms` |

To let anyone register there, also remove the three `CRISP_OIDC_*` values, by
setting each to nothing (`CRISP_OIDC_ISSUER=`), and leave the client secret
or key out of the Secret. `just manifests-check` reports both changes on an
overlay of yours, because it holds every overlay to being private.

Notes:

- `CRISP_ALLOWED_ORIGINS` is required in production. Leaving it empty allows
  any origin, which is a development convenience only.
- `CRISP_VERIFY_CONCURRENCY` defaults to the CPUs the container may use,
  which follows its CPU limit; set it to match the CPU request if the pod
  has no limit.
- A changed ConfigMap value rolls the pods when you apply it, because the
  ConfigMap's name carries a hash of its content. A changed Secret reaches the
  server only when the pod restarts:
  `kubectl -n crisp rollout restart deployment/crisp-server`.

### Rate limits

The server budgets its expensive operations and answers `429` with
`Retry-After` when one is spent. Each `CRISP_LIMIT_*` value is
`REQUESTS/SECONDS`; an unset or empty value keeps the default below.

| Variable | Default | Keyed by |
| --- | --- | --- |
| `CRISP_LIMIT_REGISTER` | `10/3600` | client IP |
| `CRISP_LIMIT_CHALLENGE` | `10/300` | submitted username |
| `CRISP_LIMIT_CHALLENGE_PEER` | `30/60` | client IP |
| `CRISP_LIMIT_LOGIN` | `30/60` | client IP |
| `CRISP_LIMIT_PUBLISH` | `60/3600` | authenticated account |
| `CRISP_LIMIT_SUGGEST` | `20/3600` | authenticated account (ingredient-index suggestions) |
| `CRISP_LIMIT_REPORT` | `20/3600` | authenticated account (reports against documents) |
| `CRISP_LIMIT_QUERY` | `120/60` | client IP (browse and search share it) |

The per-username challenge budget and the per-account publish, suggestion,
and report budgets are unaffected by the ingress and can usually keep their
defaults.

The counters live in PostgreSQL (the `rate_limits` table), so every replica
spends from the same budget and a restart or a reschedule forgets nothing.
Each throttled request spends with one atomic statement on the database's
clock, one extra round trip on those operations only. If the database cannot
answer that statement, the request is refused `503` and the failure logged
at ERROR: an outage never lifts the budgets. The purge task deletes idle
counters on its interval (`CRISP_PURGE_INTERVAL_SECS`), which keeps the table
bounded by the keys active within one budget period. Every replica must run
with the same `CRISP_LIMIT_*` values; a rolling update that changes one
briefly enforces both.

### Memory

An upload stays in memory from its first byte until its answer has been sent,
and a downloaded bundle from when it is loaded until it has been sent. So how
many of each are in flight at once decides how much memory the server needs.

| Variable | Default | Past it |
| --- | --- | --- |
| `CRISP_MAX_UPLOADS` | `4` | `503` with `Retry-After`, before the body is read |
| `CRISP_MAX_UPLOADS_PER_ACCOUNT` | `2` | `429` with `Retry-After`, before the body is read |
| `CRISP_MAX_DOWNLOADS` | `4` | waits up to 5 seconds, then `503` with `Retry-After` |
| `CRISP_MAX_DOWNLOADS_PER_CLIENT` | `2` | waits up to 5 seconds, then `429` with `Retry-After` |

These count one pod's, not the deployment's: the memory is the pod's. The
per-account and per-client bounds keep one caller from taking every slot. A
download counts against its client's address, because reading may need no
account, so set `CRISP_TRUSTED_PROXIES` ([Client addresses](#client-addresses)):
without it every client shares the ingress's two. A small bundle gives its slot
back within milliseconds, so many downloads at once only take turns.

A client can hold a slot for as long as it keeps sending a byte within
`CRISP_BODY_IDLE_TIMEOUT_SECS`, and then keeps taking some of its answer within
`CRISP_RESPONSE_IDLE_TIMEOUT_SECS`. One that takes nothing for that long is
disconnected. Neither bounds the total time, and to the server the client is
the ingress, so the ingress must also buffer or time both the request body and
the response. Traefik's buffering middleware and a Gateway route's
`timeouts.request`, which the components in `deploy/` set, cover the response.

Set five values together:

- the **memory limit** of the pod, 1 GiB in `deploy/base`;
- `CRISP_MAX_BUNDLE_BYTES`, the most one upload can be;
- `CRISP_MAX_UPLOADS`, how many of those there can be;
- `CRISP_MAX_DOWNLOADS`, how many bundles can be on their way out;
- `CRISP_MAX_CONNECTIONS`, how many clients can leave an answer unread or a
  request unfinished on an open connection, 512 in `deploy/base`.

An upload held open takes about its own size. Publishing it takes about nine
times that for a moment, because the server decodes, endorses, and stores it:
about 150 MB for a bundle of 16 MiB. A download takes about three times its
size, for the bundle, the database connection that loaded it, and the socket:
about 50 MB. The end of an answer frees its slot once the kernel has it, but the
pod's limit still counts it until the client takes it. The server keeps that
buffer small, so a connection holds at most about 0.2 MB outside the slots. So,
for open connections, the limit needs about
`(9 × CRISP_MAX_UPLOADS + 3 × CRISP_MAX_DOWNLOADS) × CRISP_MAX_BUNDLE_BYTES + 0.2 MB × CRISP_MAX_CONNECTIONS`,
and room for everything else. The four uploads that `deploy/base` allows peaked
at 0.7 GB when published together, eight at 1.2 GB. With 90 clients asking for
a bundle of 16.7 MB and reading none of it, the four downloads it allows peaked
at 0.2 GB, eight at 0.4 GB. A thousand connections that each left a bundle of
60 kB unread, small enough to free its slot, held 0.16 GB. Together the bounds
in `deploy/base` come to about 1 GB, so raise the limit before raising any of
them.

No variable bounds the answers left unread on closed connections. When the
server closes a connection after its answer, as `Connection: close` asks, an
answer small enough for the kernel's buffer frees both its slot and its place
under `CRISP_MAX_CONNECTIONS` at once. The kernel still holds it, and the pod's
limit still counts it, until the client takes it or has taken nothing for
`CRISP_RESPONSE_IDLE_TIMEOUT_SECS`. So this memory grows with the rate of such
requests. From clients that take nothing, it comes to about
`0.2 MB × CRISP_RESPONSE_IDLE_TIMEOUT_SECS` for each one a second: 6 MB at the
default of 30 seconds. That is not an upper bound: a client that keeps taking a
little can hold its buffer longer. Leave room for this memory above the sum of
the bounds, or lower the timeout. The server's client is the ingress, so one
that takes each answer promptly, by buffering it, leaves almost none.

Every request body but an upload is capped at 64 KiB, which no variable
changes. Most are read before the server knows who is asking, so a client
without an account can hold one unfinished on each connection. Its buffer grows
by doubling, so allow 128 KiB for each: 64 MiB for the 512 connections of
`deploy/base`, counted in its 1 GB.

`deploy/base` also sets `MALLOC_MMAP_THRESHOLD_=1048576`, which the C library
reads. Without it the allocator keeps large buffers after they are freed, and a
few rounds of four such uploads grew the server past 1 GiB.

### Client addresses

The server sees the ingress controller connect from its pod's address, never
from the client. `CRISP_TRUSTED_PROXIES` names the networks whose forwarding
header is believed, so the client-IP budgets count the client the ingress
forwards in `X-Forwarded-For`. Controller pods are rescheduled onto new
addresses, so name the cluster's **pod CIDR**, not a single address:

```bash
# The per-node ranges; their common supernet is the pod CIDR (often 10.244.0.0/16).
kubectl get nodes -o jsonpath='{range .items[*]}{.spec.podCIDR}{"\n"}{end}'
```

Some CNIs allocate pod addresses from their own pools rather than the node's
`podCIDR` (Calico's IP pools, a cloud VPC CNI); use the range the CNI
reports. Trust nothing wider: the NetworkPolicy keeps every other pod in
that range off the API port, and that is what makes believing the range safe.

Start-up logs the policy in force at INFO, as the `client addresses` line,
whose `trusted_proxies` field names the header and the networks (e.g.
`X-Forwarded-For from 10.244.0.0/16`). Left unset, nobody is trusted
(`trusted_proxies=nobody`), and start-up logs a WARN saying so when it reads
the configuration: every client-IP budget is then
one limit shared by all clients, so with the defaults the whole server
accepts 10 registrations an hour and 30 sign-ins a minute, and a single
client can spend them for everyone.

The ingress must write the client's address itself rather than pass a
client's header through (Traefik and Envoy Gateway do by default), and it must
see the client's address in the first place: behind a cloud load balancer,
set `externalTrafficPolicy: Local` on the controller's own Service, or accept
the PROXY protocol from the load balancer, or every client arrives as a node
address. The full trust model is in the
[README](../README.md#ingress-and-client-addresses).

### Private servers

Two settings, independent of each other, keep a server to people you know:

- `CRISP_READ_ACCESS=accounts` makes browsing, searching, downloading, and
  reading account profiles need a session. Health, readiness, `server-info`,
  platform keys, the revocation list, and the sign-in routes stay open. On
  its own it does not decide who may have an account: registration is open.
- `CRISP_OIDC_*` makes registering and signing in need a login at your OpenID
  Connect provider as well as the Crisp key, so the provider decides who may
  have an account.

**Set up the provider.** Register a confidential web client that uses the
authorization code flow with PKCE, and give it:

| At the provider | Value |
| --- | --- |
| Redirect URL | `https://crisp.example.com/api/v1/auth/oidc/callback`, also in `CRISP_OIDC_REDIRECT_URL` |
| Back-channel logout URL | `https://crisp.example.com/api/v1/auth/oidc/backchannel-logout` |
| Client authentication | `client_secret_basic` or `client_secret_post`; or `private_key_jwt` with a [client key](#signing-in-with-a-client-key) |
| ID and logout token signatures | RS256, PS256, ES256, EdDSA (Ed25519), or ML-DSA-65 (RFC 9964) |

Without back-channel logout at the provider, leave that URL out: a logout there
then ends no Crisp session, and each lasts until it expires.

For Zitadel, the [walkthrough](#a-private-server-step-by-step) has each step.
Then set `CRISP_OIDC_ISSUER`, exactly as the provider's discovery document
spells it, `CRISP_OIDC_CLIENT_ID`, and `CRISP_OIDC_REDIRECT_URL` in the
ConfigMap and `CRISP_OIDC_CLIENT_SECRET` in the Secret, or
`CRISP_OIDC_CLIENT_KEY` in its place. Both URLs must be
`https`, except on a loopback address. A web client on another origin than
the redirect URL must be listed in `CRISP_ALLOWED_ORIGINS`: a sign-in returns
the browser only to one of those.

The pod must reach the provider over HTTPS for discovery, its keys, the code
exchange, and pushed requests where it has a client key. The provider must
reach the logout URL through the ingress. Allow both where a NetworkPolicy or
firewall is in the way.

What to expect:

- **Turning it on ends every session** made with the key alone. Existing
  accounts are kept, and each is linked to the provider user who next signs
  in with its key. One user may link several keys; a key belongs to one user.
- **Turning it on is not instant across replicas.** Until a rolling update
  has replaced the last pod, that pod still admits key-only sign-ins and
  anonymous reads. Scale to zero first if that matters.
- **A session lasts 24 hours** (`CRISP_OIDC_SESSION_TTL_SECS`) and ends at once
  when the provider delivers a logout. A provider that never calls the logout
  URL leaves removed users in for at most that long.
- **A provider outage stops new sign-ins only.** Existing sessions keep
  working. Logouts sent meanwhile are answered `503` while the server cannot
  verify them, and a provider that does not retry has lost them.
- **Changing the issuer locks existing accounts out**: each stays linked to
  the user it had at the old one, and sessions from the old one end. Remove
  the accounts' rows in `oidc_identities` to let them link again.
- **`crisp-mcp` is approved once per machine.** Its first sign-in shows a code
  that the user approves in the web app under Settings
  ([how](mcp.md#servers-that-sign-in-through-a-provider)). A back-channel
  logout leaves approved machines signed in. One stops when its owner removes
  it, when the account is suspended, or when its owner has not signed in
  through the provider for 30 days (`CRISP_DEVICE_APPROVAL_TTL_SECS`). To stop
  the agents of a user you removed from the provider sooner, suspend the
  account ([how](#removing-someone)), which needs an administrator.

### Signing in with a client key

A provider that enforces FAPI 2.0 takes no client secret. Give the server an
Ed25519 key instead, and leave the secret unset; it refuses to start with both.

1. Generate the key, and put it in the Secret as `CRISP_OIDC_CLIENT_KEY`:

   ```bash
   openssl genpkey -algorithm ed25519 -outform DER | base64 -w0
   ```

2. Register the public half at the provider, for `private_key_jwt`. The server
   logs it as a JWK at startup, with its thumbprint, so start the server once
   to read it:

   ```bash
   kubectl -n crisp logs deployment/crisp-server | grep 'register this public key'
   ```

The server then signs a one-minute assertion for each request instead of
sending a secret, pushes the login's parameters to the provider so that the
browser carries only a reference to them (PAR), proves possession of a
throwaway key when it exchanges the code (DPoP), and refuses a callback that
does not name the issuer (`iss`).

The provider's discovery document must list:

| Field | Value |
| --- | --- |
| `token_endpoint_auth_methods_supported` | `private_key_jwt` |
| `token_endpoint_auth_signing_alg_values_supported` | `EdDSA` |
| `dpop_signing_alg_values_supported` | `EdDSA` |
| `pushed_authorization_request_endpoint` | the endpoint's URL |

The server refuses to start where one is missing, and names it. If the provider
is down at that moment the server starts anyway, and checks at the next sign-in
instead. A provider that accepts only ES256 or PS256 from its clients does not
work with a client key. Client authentication by TLS certificate and tokens
bound to one are not supported.

To replace the key, register the new one beside the old one, change the Secret,
restart the server, and then remove the old one at the provider.

## A private server, step by step

This sets up a server that only people in your own identity provider can use:
one hostname, Traefik, CloudNativePG, and [Zitadel](https://zitadel.com). Any
OpenID Connect provider works; only step 2 is Zitadel's, and
[Private servers](#private-servers) lists what another one needs. Any gateway
works too: for a Gateway API one and a database of your own, copy
`overlays/example-gateway` in step 1 instead, and see
[Your own gateway](#your-own-gateway) for anything else. The examples use
`crisp.example.com` for Crisp and `id.example.com` for Zitadel. You need the
[prerequisites](#cluster-prerequisites) and a private bucket for backups.

1. **Copy the example overlay** and change every value marked `change`:

   ```bash
   cp -r deploy/overlays/example deploy/overlays/mine
   $EDITOR deploy/overlays/mine/kustomization.yaml
   just manifests-check deploy/overlays/mine   # optional; needs podman or docker
   ```

   Where Traefik does not run in the `traefik` namespace (k3s runs it in
   `kube-system`), also patch the `crisp-ingress` NetworkPolicy, or it will
   refuse Traefik:

   ```yaml
   - target: { kind: NetworkPolicy, name: crisp-ingress }
     patch: |
       - op: replace
         path: /spec/ingress/0/from/0/namespaceSelector/matchLabels/kubernetes.io~1metadata.name
         value: kube-system
   ```

2. **Create the application in Zitadel**, in the project whose users may have
   Crisp accounts:

   1. Add an application of type **Web**, with the authentication method
      **Basic** (Crisp also sends PKCE).
   2. Redirect URI: `https://crisp.example.com/api/v1/auth/oidc/callback`.
   3. Back-channel logout URI:
      `https://crisp.example.com/api/v1/auth/oidc/backchannel-logout`. **Set it
      before anyone signs in**: Zitadel
      [registers the notification at each sign-in](https://zitadel.com/docs/guides/integrate/back-channel-logout),
      so a logout never ends a session from before it was set. Where your
      version's console does not show the field, set the application's
      `backchannel_logout_uri` through the API.
   4. Copy the client id into the overlay (`CRISP_OIDC_CLIENT_ID`), and keep
      the client secret for step 3.
   5. In the project's settings, turn on **Check Role Assignment on
      Authentication**, then add a role and assign it to the people you want.
      Without it, every user who can log in to Zitadel may register.
   6. Recommended: sign with **Ed25519**, by creating and activating an
      `ed25519` [web key](https://zitadel.com/docs/guides/integrate/login/oidc/webkeys).
      The key signs for the whole instance, so do this only if your other
      applications accept EdDSA. Crisp accepts Zitadel's default RSA keys too.

   `CRISP_OIDC_ISSUER` is the instance's own URL, `https://id.example.com`,
   exactly as `issuer` in
   `https://id.example.com/.well-known/openid-configuration` spells it.

3. **Create the Secrets**: `crisp-server` as in
   [Secrets and configuration](#secrets-and-configuration), without a database
   URL, and the bucket's credentials:

   ```bash
   read -rs id; read -rs key
   kubectl -n crisp create secret generic crisp-backup --from-env-file=<(
     printf 'ACCESS_KEY_ID=%s\nACCESS_SECRET_KEY=%s\n' "$id" "$key")
   unset id key
   ```

   Store the platform seed outside the cluster too
   ([Platform key custody](#platform-key-custody)).

4. **Apply it**, and wait. The server's pods stay in `ContainerCreating` until
   CloudNativePG has made the database and written its Secret:

   ```bash
   kubectl apply -k deploy/overlays/mine
   kubectl -n crisp wait --for=condition=Ready cluster/crisp-db --timeout=10m
   kubectl -n crisp rollout status deployment/crisp-server
   kubectl -n crisp get backups                 # the first one completes
   ```

5. **Check that it is private.** `server-info` answers with both modes on, and
   reading without an account is refused:

   ```bash
   curl -fsS https://crisp.example.com/api/v1/server-info | jq '{oidc_sign_in, reads_need_account}'
   curl -sS -o /dev/null -w '%{http_code}\n' https://crisp.example.com/api/v1/recipes   # 401
   ```

6. **Create your account.** Open `https://crisp.example.com`, create your
   identity under *Settings → Identity*, download its backup, and register on
   this server, which sends you through Zitadel. Then sign out at Zitadel: the
   web app's session must end at once. If it does not, check step 2.3.

7. **Make yourself the administrator.** Only an administrator can suspend an
   account, and none exists until you name one. Copy your user id (`usr1...`)
   from *Settings → Identity*, set it in the overlay's `configMapGenerator`,
   and apply again, which rolls the server:

   ```yaml
   - CRISP_ADMIN_USR_IDS=usr1...      # comma-separated for more than one
   ```

   ```bash
   kubectl apply -k deploy/overlays/mine
   kubectl -n crisp rollout status deployment/crisp-server
   ```

8. **Connect your agent.** Install [`crisp-mcp`](mcp.md#install) with
   `CRISP_SERVER_URL=https://crisp.example.com` and approve its code under
   *Settings → Devices* ([how](mcp.md#servers-that-sign-in-through-a-provider)).

### Removing someone

Deactivate them in Zitadel first, so they cannot sign in or register again.
Whether that also sends a back-channel logout is up to Zitadel, so do not count
on it: without one, their web session ends within 24 hours and their agents
within 30 days of their last sign-in.

To end both at once, suspend their account as well
([policy](public-server-policy.md#44-suspension)). As an administrator
(step 7), open *Settings → Accounts* in the web app:

1. **Find the account.** Each one shows its username, its `usr1...` id, and its
   last sign-in through the web app; "unknown" means that none is on record.
   *Provider user* is the user's ID in Zitadel. Someone who linked several keys
   has one account for each; those stand together, and each needs suspending.
2. **Suspend it.** Choose the reason, and whether to take their published
   recipes down too, which otherwise stay. The answer counts the sessions it
   ended.

**Unsuspend** reverses the suspension, but not the takedowns.

The section is missing when your account is not in `CRISP_ADMIN_USR_IDS`, and it
never offers to suspend your own account. An agent cannot do any of this: a
device is never an administrator.

## First deployment

The manifests are a [Kustomize](https://kustomize.io) tree, which `kubectl`
renders by itself:

| Path | What |
| --- | --- |
| [`deploy/base`](../deploy/base/) | The `crisp` namespace, and for `crisp-server` and `crisp-web` each a Deployment, a ClusterIP Service, and a NetworkPolicy that admits nothing. Private by default |
| [`components/cloudnative-pg`](../deploy/components/cloudnative-pg/) | A PostgreSQL cluster with WAL archiving and a daily backup to object storage. Leave it out to use another database, named by `CRISP_DATABASE_URL` in the Secret |
| [`components/ingress-traefik`](../deploy/components/ingress-traefik/) | An Ingress on one hostname, `/api` to the server and the rest to the web app, with HSTS, a body cap, and TLS 1.3 only, X25519MLKEM768 preferred |
| [`components/gateway-api`](../deploy/components/gateway-api/) | The same routes as an HTTPRoute, attached to a Gateway you already have |
| [`components/gateway`](../deploy/components/gateway/) | A Gateway for that route, where there is none to share |
| [`components/pod-monitor`](../deploy/components/pod-monitor/) | A PodMonitor for the Prometheus Operator, and the one policy that opens the metrics port, to the `monitoring` namespace |
| [`overlays/example`](../deploy/overlays/example/) | Base, CloudNativePG, and Traefik joined on one hostname |
| [`overlays/example-gateway`](../deploy/overlays/example-gateway/) | Base and `gateway-api` on your Gateway, with a PostgreSQL of your own |

Copy an example overlay rather than editing the tree, so an upgrade does not
conflict with your values. Each component's `kustomization.yaml` says what it
needs installed and what to patch. `just manifests-check` renders every
combination and checks it against the Kubernetes and CRD schemas; name your
overlay (`just manifests-check deploy/overlays/mine`) to check it too.

**From a repository of your own**, such as the one Flux or Argo CD reads, name
the tree by release instead of copying it. Pin `ref` to the same release as the
images, and change the two together:

```yaml
resources:
  - https://github.com/justin13888/Crisp//deploy/base?ref=<release tag>
components:
  - https://github.com/justin13888/Crisp//deploy/components/gateway-api?ref=<release tag>
```

Flux builds this from a `Kustomization` whose `path` is your overlay, unless its
controller runs with `--no-remote-bases`.

### Your own gateway

`deploy/base` contains no gateway, so any that meets these terms works. Leave
both ingress components out, and add to your overlay:

- a route on one hostname that sends `/api` to the Service `crisp-server` and
  everything else to `crisp-web`, both on port 80, as plaintext HTTP/1.1, with
  the path unchanged;
- a NetworkPolicy that admits the gateway's pods to the `http` port of both
  apps, because the base admits nobody. Copy
  [the one here](../deploy/components/gateway-api/network-policy.yaml) and
  change the namespace;
- a limit on the total time to read a request body, and buffering or a time
  limit for the response, so no client holds an upload's or a download's
  [memory](#memory) indefinitely.

The gateway must offer TLS 1.3, which
[`crisp-mcp`](mcp.md#server-address-tls-and-limits) requires, write the client's
address into `X-Forwarded-For` itself, and accept request bodies a little over
16 MiB.

### Images and first apply

**The images** are published for each release as
`ghcr.io/justin13888/crisp-server` and `ghcr.io/justin13888/crisp-web`, and the
overlay's `images` names the release to run. Deploy a pinned tag or digest,
never `latest`. To build your own instead, from a release tag with the
repository root as the context (the Dockerfiles pin their base images by
digest):

```bash
git checkout <release tag>
podman build -f server/Dockerfile -t registry.example.com/crisp-server:1.2.3 .
podman build -f client/Dockerfile -t registry.example.com/crisp-web:1.2.3 .
podman push registry.example.com/crisp-server:1.2.3
podman push registry.example.com/crisp-web:1.2.3
```

and set `newName: registry.example.com/crisp-server` beside `newTag` in the
overlay. (`docker build` and `docker push` work the same.) Both images run as
an unprivileged user and write nothing to their filesystem. The server listens
on 8080 (the API) and, once `CRISP_METRICS_BIND_ADDR` binds it, 9464 (metrics);
the web app on 8080.

**Apply it**, after creating the [Secret](#secrets-and-configuration):

```bash
kubectl apply -k deploy/overlays/mine
```

The kubelet's probes come from the node, which most CNIs admit whatever the
policy says; if yours does not, add the node CIDR for the `http` ports.

**At the ingress.** Both components add `Strict-Transport-Security` and forward
plaintext HTTP/1.1. Per-client connection limits and address bans, where you
want them, also belong there.

- *Traefik* writes the client's address into `X-Forwarded-For` and believes no
  client-sent forwarding header unless told to. Bound the total time to read a
  request on the `websecure` entry point in its static configuration, e.g.
  `--entryPoints.websecure.transport.respondingTimeouts.readTimeout=120s`. To
  require the post-quantum key exchange, leave only `X25519MLKEM768` in the
  `crisp` TLSOption's `curvePreferences`; clients without it then cannot
  connect.
- *Gateway API* has no portable setting for the TLS version, the key exchange,
  or a body-size limit: set them with your implementation's own policy
  resource. The server's own cap still answers `413` without one. Allow a
  little more than `CRISP_MAX_BUNDLE_BYTES` (16 MiB), so an oversized upload
  reaches that answer. The NetworkPolicy names the namespace the
  implementation's data-plane pods run in.

**Check it.** Wait for the rollout, then read `server-info` through a
loopback port-forward and through the ingress:

```bash
kubectl -n crisp rollout status deployment/crisp-server
kubectl -n crisp port-forward deployment/crisp-server 8080:8080 &   # loopback only
curl -fsS http://127.0.0.1:8080/api/v1/server-info
kill %1
curl -fsS https://crisp.example.com/api/v1/server-info
kubectl -n crisp logs deployment/crisp-server | grep -e 'client addresses' -e 'CRISP_TRUSTED_PROXIES'
```

Record the platform key's `usr_id` from `server-info` next to the seed in your
secret store: it is how you later confirm a restored seed is the right one.
The `client addresses` line must name the pod CIDR, and the log must hold no
`CRISP_TRUSTED_PROXIES is unset` WARN.

The image also carries a `HEALTHCHECK` against `GET /api/v1/health`, for
running it locally with `podman run` or `docker run`; Kubernetes ignores it
and uses the probes above.

### Verifying a release

The release workflow signs a provenance attestation for both images and for
each `crisp-mcp` archive. Releases up to `0.1.0-rc.1` have none. With the
[GitHub CLI](https://cli.github.com/) signed in, check that this repository
built what you are about to run:

```bash
gh attestation verify oci://ghcr.io/justin13888/crisp-server:<version> -R justin13888/Crisp
gh attestation verify oci://ghcr.io/justin13888/crisp-web:<version> -R justin13888/Crisp
gh attestation verify crisp-mcp-x86_64-unknown-linux-gnu.tar.gz -R justin13888/Crisp
```

It fails for anything built elsewhere, your own builds included. A tag can
move after you check it, so deploy the digest the command prints: in the
overlay's `images`, `digest: sha256:…` in place of `newTag`.

Each image also carries an SBOM, which lists its operating system packages:

```bash
docker buildx imagetools inspect ghcr.io/justin13888/crisp-server:<version> \
  --format '{{ json .SBOM.SPDX }}'
```

The SBOM does not list what is compiled into Crisp itself, so a package's
absence from it does not mean the release is unaffected by an advisory. Look
for a Rust crate in `Cargo.lock` (the server, `crisp-mcp`, and the web app's
engine) and for an npm package in `client/bun.lock` (the web app), both at the
release's tag:

```bash
git show v<version>:Cargo.lock | grep -A1 '^name = "<crate>"$'
git show v<version>:client/bun.lock | grep -F '"<package>@'
```

Both files cover more than ships, such as test and build tools, so a match
means the release may be affected.

## Serving the web client

`deploy/` runs the web client from the `crisp-web` image, on the server's own
hostname, and needs nothing from this section. It is for serving the client
some other way.

The web client is static files: `cd client && bun run build` writes them to
`client/dist/` (run `just wasm` first, so the engine is included). Serve
them from their own origin, e.g. `app.example.com`, the origin you list in
`CRISP_ALLOWED_ORIGINS`. Any path that is not a file serves `index.html`,
because routes such as `/settings` are resolved in the page.

**Which server the app uses.** Until the cook connects to another server in
Settings, a production build uses the origin that serves the page. To make
that work, route `/api/` on the client's name to `crisp-server` and the rest
to the static files; the app and the API then share one origin, and CORS does
not apply between them. When the API has its own name instead, as in the
examples below, each cook enters its address (`https://api.example.com`) once
under Settings. A server a cook already connected to is kept across releases.
Development builds (`bun run dev`) use `http://localhost:8080`.

**Content-Security-Policy.** The session token and the unlocked identity key
live in the client's origin, so the client runs under a policy that lets
script, styles, workers, and the WASM engine come only from that origin
(threat model, [Security review](threat-model.md#security-review)). The
build puts the policy in a `<meta>` tag in `dist/index.html`, so it holds on
any static host. A `<meta>` policy cannot carry `frame-ancestors`, so the
host also sends the policy as a header with `frame-ancestors 'none'` added,
which stops another site from framing the app to trick a cook into clicking
through it. Both copies are enforced, so they must allow the same things.
The policy is defined once, as `CONTENT_SECURITY_POLICY` and `HEADER_ONLY` in
[`client/rsbuild.config.ts`](../client/rsbuild.config.ts), which is what
`bun run preview` sends; copy the header from there when it changes:

```
Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; font-src 'self'; connect-src 'self' https: http://localhost:* http://127.0.0.1:*; worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'
```

`connect-src` allows any `https:` server, because the cook chooses which
Crisp servers to use, plus a server on the cook's own machine.
A plain-`http` server anywhere else is refused unless it is the origin serving
the page; a page served over `https` could not reach one anyway.

**Caddy:**

```caddy
app.example.com {
	root * /srv/crisp/client/dist
	try_files {path} /index.html
	file_server
	header {
		Strict-Transport-Security "max-age=31536000; includeSubDomains"
		Content-Security-Policy "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; font-src 'self'; connect-src 'self' https: http://localhost:* http://127.0.0.1:*; worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
	}
}
```

**nginx** (inside the `server` block for the client's name):

```nginx
root /srv/crisp/client/dist;
location / {
    try_files $uri /index.html;
}
add_header Strict-Transport-Security "max-age=31536000; includeSubDomains" always;
add_header Content-Security-Policy "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; font-src 'self'; connect-src 'self' https: http://localhost:* http://127.0.0.1:*; worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'" always;
```

Check it after deploying: `curl -sI https://app.example.com/ | grep -i content-security-policy`
prints the header, and the browser console on the app shows no
`Content-Security-Policy` errors while you unlock a key and connect to the
server.

## Platform key custody

`CRISP_PLATFORM_SEED` is the 32-byte seed from which the server derives its
Composite ML-DSA endorsement key ([`server/src/platform.rs`](../server/src/platform.rs)).
Every published bundle carries an endorsement signed with it, clients pin its
public key set per server on first contact (spec §8.5), and its `usr…` id is
the audience every login signature is bound to (spec §8.7). Treat the seed as
the server's identity.

**Generate** it once with a CSPRNG on a trusted machine:
`openssl rand -hex 32`. Never derive it from a password, never reuse one across
servers, and never copy one from an example or a development `.env`.

**Store** it in exactly two places:

1. the `crisp-server` Secret in the `crisp` namespace (encrypted at rest,
   readable only by the operators who can deploy), and
2. a secret store outside the cluster — a cloud secret manager or
   password-manager vault with access limited to the operators who can
   deploy, or a printed copy in a safe.

Never put it in a repository, a manifest, a ConfigMap, a CI variable that
untrusted branches can read, a chat, a ticket, a log, or a database backup.
The server never logs it: its `Debug` output omits the secret half.
Retired seeds in `CRISP_PLATFORM_RETIRED_SEEDS` are secrets with the same
custody for as long as they are listed.

**Back it up** separately from the database. A database backup without the
seed restores a server that cannot sign as itself; a seed without a database
backup is still the server's identity. Check the off-cluster copy after every
change by deriving the `usr_id` (start a throwaway server with it, or compare
with `server-info`) and matching it against the recorded value.

**Access**: only the people who can deploy the server can read the seed.
Rotate their access, not the seed, when someone leaves, unless they could have
copied it (then follow [Platform key compromise](#runbook-platform-key-compromise)).

### Rotation policy

The server holds **one current key**, published first in `server-info` with
`valid_until` unset, and optionally **retired keys** listed in
`CRISP_PLATFORM_RETIRED_SEEDS` as `SEED_HEX@VALID_UNTIL` entries. Each retired
key is published after the current key with its `valid_until`, keeps the
endorsements it made up to that instant verifying, and, with the current key,
signs the published key set (`key_set_signatures`). A client that pinned the
old key as current accepts a set that key signed without asking the cook
(spec §8.5); logins move to the new key's `usr…` id at once, and existing
sessions keep working because a session token does not depend on the key.

A **graceful rotation** — scheduled, or because the custody of a seed that has
not leaked is ending:

1. Generate a new seed (`openssl rand -hex 32`) and store it as the custody
   section says.
2. In the Secret, move the old seed into `CRISP_PLATFORM_RETIRED_SEEDS` with
   `@VALID_UNTIL` set to the current Unix time (`date +%s`), and set
   `CRISP_PLATFORM_SEED` to the new seed. Keep any earlier retired entries
   (comma-separated, in `retired` below):

   ```bash
   read -rs old; read -rs new; retired="$old@$(date +%s)"
   kubectl -n crisp patch secret crisp-server --type merge --patch-file <(printf \
     '{"stringData":{"CRISP_PLATFORM_SEED":"%s","CRISP_PLATFORM_RETIRED_SEEDS":"%s"}}' \
     "$new" "$retired")
   unset old new retired
   ```

3. Restart: `kubectl -n crisp rollout restart deployment/crisp-server`, then
   `kubectl -n crisp rollout status deployment/crisp-server`.
4. Check `server-info`: the new `usr_id` first with no `valid_until`, the old
   one after it with the instant from step 2, and one key-set signature per key.
5. Keep the retired entry for as long as clients may still connect for the
   first time since the rotation: a client accepts the new key only from a set
   its pinned key signed. A client that never saw the signed set before the
   entry is removed sees a key mismatch, as after a compromise. Six months is
   a reasonable default.
6. Then remove the entry. Clients that already updated keep the retired key
   pinned, so its endorsements keep verifying there; clients that first
   connect afterwards do not trust it, and authors republish to get an
   endorsement by the current key.

Endorsements stay valid across a graceful rotation, so rotate on a schedule
if you like (yearly is ample) — but never put a seed that may have leaked in
`CRISP_PLATFORM_RETIRED_SEEDS`: a retired key can still sign key sets, and
its holder can backdate endorsements into its window. A compromise follows the
runbook below instead.

## Backups

Bundles are stored inline in PostgreSQL (`BYTEA`), so the database is the
whole server state and its backup size grows with published content (up to
`CRISP_MAX_BUNDLE_BYTES` per revision). The platform seed is backed up
separately (above).

**With the `cloudnative-pg` component**, the operator archives WAL
continuously and takes a base backup every day at 03:00, both to the bucket in
the overlay, kept for 30 days. Check now and then that backups complete
(`kubectl -n crisp get backups`) and that one restores: to restore, to any
point in those 30 days, create a new `Cluster` that
[recovers from the object store](https://cloudnative-pg.io/plugin-barman-cloud/docs/usage/#restoring-a-cluster),
with the plugin parameters `barmanObjectName: crisp-backup` and
`serverName: crisp-db`, then point the server at it. The logical backups below
are for a database of your own.

The component's defaults suit a small private server: two instances (a primary
and a standby), 10 GiB of storage each, and those 30 days. Patch
`spec.instances` and `spec.storage.size` on the `crisp-db` Cluster and
`spec.retentionPolicy` on the `crisp-backup` ObjectStore in your overlay to
change them. Storage can grow later but not shrink.

**With a database of your own**, take a logical backup daily with `pg_dump`'s custom format, which is
compressed and restores selectively. The server's image has no PostgreSQL
client, so run one in a throwaway pod in the namespace. This shell function,
used by the backup and restore below, starts one that reads
`CRISP_DATABASE_URL` from the Secret; Kubernetes expands `$(CRISP_DATABASE_URL)`
inside the pod, so the password never reaches the command line or the pod's
spec. Set `image` to your database's major version, `postgres:17-alpine` or
`postgres:18-alpine`:

```bash
# crisp_pg PROGRAM [ARG...]: runs a PostgreSQL client in the namespace
# $CRISP_NS (default crisp), its standard input and output attached here.
crisp_pg() {
  local command image=postgres:17-alpine   # the database's major version
  command=$(printf '"%s",' "$@"); command="[${command%,}]"
  kubectl -n "${CRISP_NS:-crisp}" run crisp-pg --rm -i --quiet --restart=Never \
    --image="$image" --overrides='{"apiVersion":"v1","spec":{
      "securityContext":{"runAsNonRoot":true,"runAsUser":70,"seccompProfile":{"type":"RuntimeDefault"}},
      "containers":[{"name":"crisp-pg","image":"'"$image"'",
        "stdin":true,"stdinOnce":true,"command":'"$command"',
        "env":[{"name":"CRISP_DATABASE_URL","valueFrom":{"secretKeyRef":{"name":"crisp-server","key":"CRISP_DATABASE_URL"}}}],
        "securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}'
}
```

```bash
#!/usr/bin/env bash
# crisp-backup — run daily from a machine with access to the crisp namespace
# and a PostgreSQL client of its own, of the same major version as crisp_pg's
# (for the pg_restore --list check).
set -euo pipefail
source crisp-pg.sh            # the crisp_pg function above
stamp=$(date -u +%Y%m%dT%H%M%SZ)
out=/var/backups/crisp/crisp-$stamp.dump
install -d -m 0700 /var/backups/crisp
crisp_pg pg_dump '--dbname=$(CRISP_DATABASE_URL)' --format=custom > "$out.partial"
pg_restore --list "$out.partial" > /dev/null   # a truncated dump fails here
mv "$out.partial" "$out"
# Ship off-cluster (encrypted at rest there), then prune local copies.
# rclone copy "$out" remote:crisp-backups/
find /var/backups/crisp -name 'crisp-*.dump' -mtime +7 -delete
```

Retention: keep 7 daily, 4 weekly, and 6 monthly backups off-cluster.
Encrypt them at rest and restrict who can read them: they hold every
account's public keys, every session's token digest, and every published
bundle.

`pg_dump` takes a consistent snapshot without stopping the server. For
recovery points finer than a day, use the managed provider's or the
operator's point-in-time recovery (WAL archiving).

**Test restores** at least quarterly, and after every PostgreSQL major
upgrade, by running [Database restore](#runbook-database-restore) against a
scratch database and a scratch namespace, never production: create a
`crisp-restore-test` namespace with its own Secret whose
`CRISP_DATABASE_URL` names the scratch database, run
`deploy/base` there from an overlay with `namespace: crisp-restore-test` and no
ingress component, and run the runbook with `CRISP_NS=crisp-restore-test`
exported and `-n crisp-restore-test` in place of `-n crisp` in **every**
command (without it, the commands act on production). Check `server-info` and a known bundle there
through a port-forward, then delete the namespace.

## Migrations

The schema is created and upgraded by SeaORM migrations
([`server/src/db.rs`](../server/src/db.rs)), which the server applies at boot
before it serves anything ([`server/src/lib.rs`](../server/src/lib.rs)).
Startup logs `connected to PostgreSQL; applying migrations`, and a failed
migration exits the process before it binds, so the startup probe never
passes and the pod restarts with the kubelet's backoff.

Replicas starting together never race on the schema. Before migrating, each
takes the session-level PostgreSQL advisory lock `7165905901627338087`
(`0x63726973705f6d67`, the bytes of `crisp_mg`; [`server/src/db/migrate.rs`](../server/src/db/migrate.rs))
on a dedicated connection and holds it until its migrations finish. The
first replica applies what is pending; each one after it waits, then finds
nothing pending and proceeds. The logs say which: `another replica holds the
migration lock; waiting`, then `migration lock acquired` and `migrations
applied; migration lock released` with `waited_ms` and `applied` fields. A
replica that dies mid-migration releases the lock with its connection. A
wait longer than `CRISP_DB_MIGRATION_LOCK_TIMEOUT_SECS` (default 300, the
same five minutes the startup probe allows) fails the start with `timed out
… waiting for the migration lock`; find the session holding it with
`SELECT pid, backend_start FROM pg_locks JOIN pg_stat_activity USING (pid)
WHERE locktype = 'advisory' AND classid = 1668442483 AND objid = 1885302119;`
before you intervene.

The stance:

- **Migrations run at boot**, under the lock, so a release cannot run
  against a schema it does not expect and no separate migration Job is
  needed.
- **Migrations are forward-only in production.** A migration's `down` exists
  for development; production rolls back by restoring the pre-upgrade backup
  ([Bad migration](#runbook-bad-migration)).
- **Back up before every upgrade** that ships a migration. Release notes say
  when one does; `git diff <old>..<new> -- server/src/db.rs` shows it.
- **Migrations are additive** (new tables, nullable columns, new indexes).
  A `RollingUpdate` runs the previous release against the migrated schema
  until its last pod stops, and additive migrations keep that safe and keep
  a rollback of the binary alone possible. A release whose migration is not
  additive says so in its notes; roll it out by scaling to zero first
  (`kubectl -n crisp scale deployment/crisp-server --replicas=0`, then set
  the image and scale back up).

## Scaling

Run **as many replicas as the load needs** behind the one Service, with the
`RollingUpdate` strategy from [First deployment](#first-deployment). Every
piece of state a replica uses is in PostgreSQL, so any replica can serve any
request:

- **Migrations** run at boot under an advisory lock, so replicas starting
  together serialise and the schema is applied once ([Migrations](#migrations)).
- **Rate budgets** are counted in PostgreSQL, so N replicas grant one
  budget, not N ([Rate limits](#rate-limits)).
- **The purge task** runs on every replica, and that is safe: each pass is an
  idempotent `DELETE` of expired rows, so concurrent passes delete each row
  once between them and a pass that finds nothing does nothing.
- **Sessions** are rows in PostgreSQL, so the ingress needs no session
  affinity.

**Size the connection pools against the database.** Each replica opens up to
`CRISP_DB_MAX_CONNECTIONS` (default 10) connections, plus one more for the
length of its boot migration, so `replicas × (CRISP_DB_MAX_CONNECTIONS + 1)`,
counted at the surge of a rollout (`replicas + maxSurge`), must stay below
the database's `max_connections` less what its operators and backups use.
Each throttled request spends one statement from that pool, so lower the
per-replica pool as you add replicas rather than raising `max_connections`.

Scale out for availability and request concurrency; scale up for
verification, which is CPU-bound: raise the pod's CPU request (and
`CRISP_VERIFY_CONCURRENCY` with it) and memory (and `CRISP_MAX_UPLOADS`
and `CRISP_MAX_DOWNLOADS`, [Memory](#memory)). A HorizontalPodAutoscaler on
CPU works, within the pool budget above.

## Observability

**Logs.** The server writes human-readable `tracing` lines to stdout. Every
request is traced at INFO and correlated with a server-generated request id,
returned to the client in the `x-request-id` header, which ties a client
report to the server's lines. `RUST_LOG` sets the filter, e.g.
`RUST_LOG=info,crisp_server=debug`. Set `CRISP_LOG_FORMAT=json` to write one
JSON object per event instead (its fields, level, target, and current span),
so a log store can query `request_id`, `operation_id`, `status`, or `usr_id`
directly. The kubelet rotates container logs (by default 5 files of 10 MiB);
ship them to your log store with the cluster's log collector (Fluent Bit,
Vector, the provider's agent) for longer retention.

```bash
kubectl -n crisp logs -f deployment/crisp-server
```

**Health.** `GET /api/v1/health` is the liveness and startup probe and never
touches PostgreSQL; `GET /api/v1/ready` is the readiness probe and answers
`503` while the database is unreachable. `kubectl -n crisp get pods` shows
the result, and `kubectl -n crisp describe pod` the probe failures.

**Metrics.** The server serves Prometheus metrics (OpenMetrics text) at
`GET /metrics` on a listener of its own, `CRISP_METRICS_BIND_ADDR`
(default `127.0.0.1:9464`; `off` disables it). It is never served on the
API listener, so the ingress cannot expose it and it is not part of
`spec/openapi.json`. The listener has no authentication: in the pod, bind it
on `0.0.0.0:9464` (as the ConfigMap does), keep it off the Service the Ingress
routes to, and let the NetworkPolicy admit only the scraper's namespace.
With the Prometheus Operator, add
[`components/pod-monitor`](../deploy/components/pod-monitor/), which scrapes
the pod's `metrics` port directly and admits the scraper to it.

Never add the metrics port to an Ingress, a Gateway route, or a Service of
type `NodePort` or `LoadBalancer`. The series, all prefixed `crisp_`:

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `http_requests_total` | counter | `operation`, `status` | Responses sent, by OpenAPI `operationId` (`<unmatched>` for an unknown path) and status code |
| `http_request_duration_seconds` | histogram | `operation` | Time to produce the response head |
| `cpu_job_duration_seconds` | histogram | `job` | Signature verification and endorsement time on the bounded pool: `publish` (verify and endorse a bundle), `register`, `login` |
| `cpu_job_wait_seconds` | histogram | `job` | Time a job waited for a slot (`CRISP_VERIFY_CONCURRENCY`) |
| `db_pool_connections`, `db_pool_idle_connections`, `db_pool_max_connections` | gauge | | PostgreSQL pool occupancy, sampled at each scrape |
| `purge_runs_total` | counter | `outcome` (`ok`, `error`) | Background purge passes; a failed rate-limit purge also counts as `error` |
| `purged_rows_total` | counter | `kind` (`session`, `challenge`, `rate_limit`) | Expired rows and idle rate-limit counters the purge deleted |

Starting points for alerts:

```promql
# Error rate: share of responses that are 5xx, per operation.
sum by (operation) (rate(crisp_http_requests_total{status=~"5.."}[5m]))
  / sum by (operation) (rate(crisp_http_requests_total[5m]))
# p95 latency per operation.
histogram_quantile(0.95, sum by (operation, le) (rate(crisp_http_request_duration_seconds_bucket[5m])))
# Verification saturating its pool: uploads waiting for a slot.
histogram_quantile(0.95, sum by (le) (rate(crisp_cpu_job_wait_seconds_bucket{job="publish"}[5m])))
# Pool exhausted: every connection in use.
crisp_db_pool_connections - crisp_db_pool_idle_connections >= crisp_db_pool_max_connections
# The purge is failing.
increase(crisp_purge_runs_total{outcome="error"}[1h]) > 0
```

Alert also on pod restarts and readiness (`kube_pod_container_status_restarts_total`,
`kube_pod_status_ready` from kube-state-metrics), the pod's CPU and memory
against its requests, and the database's storage, which grows with content.

## Upgrades

**crisp-server:**

1. Read the release's changes; note any migration.
2. Take a backup ([Backups](#backups)).
3. Set the new release in your overlay's `images`, for the server and the web
   app together, and apply it:

   ```bash
   git checkout <new tag>          # the manifests change with releases too
   $EDITOR deploy/overlays/mine/kustomization.yaml
   kubectl apply -k deploy/overlays/mine
   kubectl -n crisp rollout status deployment/crisp-server
   ```

   If you build the images yourself, build and push them first
   ([First deployment](#first-deployment)). Base-image security fixes arrive
   as new digests in the Dockerfiles, so at least monthly, even without a
   release, copy the current digests from `master`'s, rebuild, and roll out.
4. Watch the logs (`kubectl -n crisp logs -f deployment/crisp-server`) for the
   migration and `platform endorsement key ready`, and check that the
   `usr_id` in `server-info` is unchanged.

A release also carries the ingredient index it was built with: upgrading the
server and the web client together is how a self-hosted deployment receives
new ingredients and names. There is no separate index download and no sync
with other servers ([ingredient-index.md](ingredient-index.md#6-suggestions-and-releases)).

**PostgreSQL:** minor versions arrive through the managed provider's or the
operator's maintenance. For a major version, follow its upgrade procedure, or
back up, create a database on the new version, point `CRISP_DATABASE_URL` at
it, and restore ([Database restore](#runbook-database-restore)). Once
the backup is taken, move `crisp_pg`'s image and the backup machine's client
to the new major too: `pg_dump` refuses a server newer than itself.

## Runbooks

### Runbook: platform key compromise

The seed has leaked, or someone who could have copied it is no longer trusted.
An attacker holding it can endorse arbitrary bundles as this server and accept
login signatures bound to its id.

1. Generate a new seed (`openssl rand -hex 32`) and replace it in the
   off-cluster secret store and in the Secret (as in
   [Rotation policy](#rotation-policy), step 2, but setting
   `CRISP_PLATFORM_RETIRED_SEEDS` to the remaining trusted entries, or `""`).
   Keep the old seed offline for the investigation; do not delete it yet.
   Do **not** list the compromised seed in `CRISP_PLATFORM_RETIRED_SEEDS`
   (remove it if it is there): the compromised key must leave the trusted set
   (spec §8.4), and a set it signed proves nothing, since the attacker can sign
   one too. Keep other retired entries only if their seeds are not exposed.
2. Restart: `kubectl -n crisp rollout restart deployment/crisp-server`.
3. Record the new `usr_id` from `server-info`.
4. Announce the rotation through a channel users already trust, with the old
   and new `usr_id`, the time window of the compromise, and the instruction to
   accept the new key only if it matches the announced id. Clients show a key
   mismatch, because no key they pinned signed the new set, and replace their
   whole pin only when the cook chooses **Trust new keys**.
5. Bundles endorsed by the old key before the compromise remain authentic, but
   clients that replaced their pin stop verifying their endorsement. Users can
   republish them to get a new endorsement; the author signature is
   unaffected.
6. Review the access that exposed the seed, and record the incident.

### Runbook: platform key loss

The seed is gone from the cluster and from the secret store. Nothing can recover
it: the server must take a new key, and since no key clients pinned can sign
the new set, with the same client-side consequences as a compromise. Follow steps 1–5 of the compromise runbook, announcing a loss rather
than a compromise. Then fix the custody gap that allowed it.

### Runbook: database restore

Restore from a `pg_dump --format=custom` file after data loss or corruption,
or into a scratch project to test a backup. With the `cloudnative-pg`
component, recover a new `Cluster` from the object store instead
([Backups](#backups)).

1. Stop the server so nothing writes during the restore:
   `kubectl -n crisp scale deployment/crisp-server --replicas=0`
2. Copy the chosen dump to the machine you run `kubectl` on, and verify it
   lists: `pg_restore --list crisp-<stamp>.dump | head`.
3. Replace the database contents with the dump, through the `crisp_pg`
   function from [Backups](#backups):

   ```bash
   crisp_pg pg_restore '--dbname=$(CRISP_DATABASE_URL)' --clean --if-exists \
     --no-owner --exit-on-error < crisp-<stamp>.dump
   ```

4. Start the server at the replica count you run, e.g.
   `kubectl -n crisp scale deployment/crisp-server --replicas=2`. The first
   replica to take the migration lock applies any migration newer than the
   dump at boot. The restored dump carries the `rate_limits` counters it was
   taken with; they are idle within one budget period.
5. Check `kubectl -n crisp rollout status deployment/crisp-server` (ready),
   `server-info` (the `usr_id` you recorded), and that a recently published
   bundle downloads.
6. Everything published after the dump's timestamp is lost from the server;
   authors still hold their signed files and can republish them.

### Runbook: bad migration

A release's migration failed at boot, or succeeded but broke the service.

1. **Migration failed at boot:** the server exits before serving and the pod
   restarts in `CrashLoopBackOff`. With `maxUnavailable: 0` the old pods keep
   serving meanwhile. On PostgreSQL, SeaORM runs each pending migration in a
   transaction of its own, so a failure rolls back only the migration that
   failed: the ones before it in the same boot stay applied, which an
   additive migration makes harmless to the previous release. Roll back the
   image:
   `kubectl -n crisp rollout undo deployment/crisp-server`, then
   `kubectl -n crisp rollout status deployment/crisp-server`.
   If the old release fails to start against the schema, continue with step 2.
2. **Migration applied but the release is broken:** scale the server to zero,
   restore the backup taken before the upgrade
   ([Database restore](#runbook-database-restore)), roll the Deployment back
   to the previous image with `rollout undo`, and scale it back to the
   replica count you run.
   Publications since the backup are lost from the server, as in a restore.
3. File an issue with the server's logs from the failed boot, and do not retry
   the upgrade until a fixed release exists.
