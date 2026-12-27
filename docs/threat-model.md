# Threat model: a public crisp-server

This document states who attacks a public Crisp server, what they are after,
and what stops them. It covers `crisp-server` deployed as
[`docs/deployment.md`](deployment.md) describes, the web client in `client/`,
and the protocol between them. The format's own threats (forgery, tampering,
parser attacks on a bundle) are in spec §10; this document relies on them and
does not repeat them.

Where a mitigation names a mechanism, the mechanism is in the code or the spec
today. Residual risks are listed at the end of each section, and the last
section records the security review of `server/` and the client-server
protocol.

## Deployment assumed

The supported topology is one server pod on Kubernetes behind an ingress
that terminates TLS; the server speaks plaintext HTTP/1.1 on the pod network
and never terminates TLS, and a NetworkPolicy admits only the ingress
controller to its API port ([Topology](deployment.md#topology)). The ingress
owns TLS, HSTS, and the total time to read a request body; the server owns
its own request-head and body-idle timeouts, connection cap, and
per-operation rate budgets, so they hold even if the ingress is
misconfigured. Rate budgets are keyed by client address only when
`CRISP_TRUSTED_PROXIES` names the network the ingress connects from;
otherwise every client shares the ingress's budget, and start-up warns.
PostgreSQL is reachable only from the cluster.

## Assets

| Asset | Why it matters |
| --- | --- |
| Platform endorsement key (`CRISP_PLATFORM_SEED_FILE`) | Signs every endorsement and every key-set and revocation-list signature; its `usr…` id is the login audience. Whoever holds it speaks as the server. |
| Account sessions | A bearer token publishes, unpublishes, and deletes as its account. |
| OpenID Connect client secret (`CRISP_OIDC_CLIENT_SECRET_FILE`) | Lets its holder redeem this server's authorization codes at the provider, though not without the PKCE verifier only the server has. |
| OpenID Connect client key (`CRISP_OIDC_CLIENT_KEY_FILE`), in place of that secret | The same, for its holder. Unlike the secret it is never sent: the provider holds only the public half. |
| Identity keys | A cook's seed signs their recipes and logins. It never reaches the server; the client stores it wrapped in a key file (spec §8.6). |
| Agent device keys | With the identity key, one signs an agent in to a private server. It stays on the agent's machine in a file only its user can read. |
| Stored bundles and the index | What the server is for; also what quotas bound and backups protect. |
| Reputation of endorsements | An endorsement says "published here at `signed_at`". Endorsing abusive content, or endorsing as someone else, spends that reputation. |
| Availability | Verification and signing are CPU-heavy; the database is shared by every request. |
| Moderation records | The audit trail and tombstones are the evidence for takedowns and suspensions. |

## Adversaries

1. **Anonymous internet client.** Can call every unauthenticated route,
   register any number of accounts (each a free key pair), and send arbitrary
   bytes. Wants to exhaust resources, enumerate accounts, or get content
   endorsed.
2. **Registered user.** Holds a valid session. Wants to publish as someone
   else, exceed quotas, take over other documents, or get abusive or unlawful
   content endorsed.
3. **Network attacker.** Sits between client and ingress. TLS stops them except
   on first contact with a server whose certificate they can forge, and on
   any hop left in clear text.
4. **Malicious or compromised server.** A server the client talks to may lie:
   relay another server's login challenge, offer a different key set, or
   withhold revocations.
5. **Insider or cluster compromise.** Someone with the cluster, the
   `crisp-server` Secret, a backup, or an administrator account.

## Threats and mitigations

### Platform key

| Threat | Mitigation |
| --- | --- |
| Seed read from the cluster or a backup | A Kubernetes Secret readable only by the operators who deploy, mounted as a read-only file so it is not in the server's environment ([Secrets](deployment.md#secrets-and-configuration)), never in the database, never logged (`Debug` omits it); custody rules in [Platform key custody](deployment.md#platform-key-custody). |
| A leaked key endorses arbitrary bundles, backdated into its window | Compromise runbook: the key leaves the trusted set entirely (spec §8.4); a key set it signs proves nothing, so clients must re-pin by hand. |
| A server swaps its key without the cook noticing | Clients pin the key set per server and accept a change only when a current pinned key signed it (spec §8.5). |
| A retired key that leaked revokes everything | Only a key pinned as current may sign a revocation list (spec §8.8). |

Residual: first contact is trust on first use. A network attacker who can
impersonate the server at that moment pins their own key; TLS is the only
defence there.

### Sessions and login

| Threat | Mitigation |
| --- | --- |
| Login replay | The challenge nonce is consumed atomically before anything else (`DELETE … RETURNING`); a second use fails. |
| Relaying another server's challenge | The login signature binds the server's platform `usr…` id as audience (spec §8.7). |
| Account enumeration through challenges | An unknown username gets a decoy nonce that can never be redeemed. |
| Token theft from the database | Sessions are stored as a digest of the token, never the token. |
| Brute-forcing challenges or logins | `CRISP_LIMIT_CHALLENGE` (per username), `CRISP_LIMIT_CHALLENGE_PEER` and `CRISP_LIMIT_LOGIN` (per client address). |
| Cross-site request forgery | Authentication is a bearer header, never a cookie, so a cross-site page cannot ride a session; `CRISP_ALLOWED_ORIGINS` is required in production ([Secrets and configuration](deployment.md#secrets-and-configuration)). |
| A suspended account keeps working | Suspension deletes its sessions and challenges in the same transaction; login refuses it after the signature verifies. |

Residual: a token is valid for `CRISP_SESSION_TTL_SECS` (30 days by default;
24 hours through a provider and 1 hour for an approved device, below)
and is held in the browser's storage, so script running in the client's
origin can read it. The client's Content-Security-Policy admits script only
from that origin, which narrows this to a compromise of the files the origin
serves (see the review findings).

### Private access through a provider

These apply where `CRISP_OIDC_ISSUER` or `CRISP_READ_ACCESS=accounts` is set
([Private servers](deployment.md#private-servers)).

| Threat | Mitigation |
| --- | --- |
| A stolen key file, or a stolen provider password, signs in | A session needs both: the provider's login and the key's signature over a fresh challenge. The key-only routes are refused 403 `oidc_required`. |
| A forged or substituted ID token | Signature, `iss`, `aud`, `azp`, `exp`, `iat`, and `nonce` are checked. Algorithms are an allowlist (Ed25519, ES256, PS256, RS256, ML-DSA-65); `none` and every HMAC are refused, and a key verifies only its own algorithm. |
| A stolen authorization code | The server is a confidential client and uses PKCE (S256); the login's `state` is consumed before the code is sent, so a callback works once. |
| A login's parameters are read or changed in the browser | With a client key they are pushed to the provider over an authenticated request (PAR), and the browser carries only a reference. Without one, `state`, `nonce`, and PKCE catch a change, but the parameters are visible in the URL. |
| A client assertion is captured and replayed | It names the provider as its only audience, carries a fresh `jti`, and expires after a minute. The code exchange also carries a DPoP proof by a key made for that login, and Crisp keeps no token. |
| A mix-up: another provider's answer is passed off as this one's | A callback whose `iss` names another issuer is refused before its code is sent. One without `iss` is refused too where the provider's discovery document sets `authorization_response_iss_parameter_supported` (RFC 9207), and always where the server has a client key. |
| Login cross-site request forgery: a victim finishes the attacker's login | The one-time code the web app receives is good only with a verifier the server gave to the browser that began that login, and only together with the key's signature. |
| The one-time code leaks | It is in the URL fragment, which is sent to no server, is removed from the address bar on arrival, works once, and expires in five minutes. The provider's own tokens never leave the server. |
| The callback as an open redirect | It returns only to the page named at the start, which must be on the redirect URL's origin or in `CRISP_ALLOWED_ORIGINS`. |
| A user the provider removed keeps a session | Back-channel logout deletes the sessions it names on every replica; `CRISP_OIDC_SESSION_TTL_SECS` (24 hours) bounds what a lost logout leaves. |
| A logout races a sign-in | Logins, codes, and logouts are ordered in PostgreSQL; a logout ends every login that began before it, whichever replica either reaches. |
| A forged or replayed logout token | Verified like an ID token, with the logout event required and a `nonce` refused; each `jti` is accepted once, for as long as the token could be replayed. |
| Floods of forged tokens, or a provider outage | Provider keys are cached, an unknown key id re-reads them at most every 30 seconds, and a failed read is remembered for 5. The provider is never asked about an existing session. |
| Reading a private server without an account | The guard on each read route runs before its handler; a test fails when a route is added without one and is not listed as open. |

Residual: the provider is trusted. Whoever controls it, or its signing key,
can log anyone out and can open new accounts, but cannot act as an existing
account without that account's key. Usernames are not hidden: the sign-in
routes stay open, and registering a taken one is refused by name to anyone
the provider admits. The logout endpoint has no rate budget, so that no
logout is dropped; its cost is one signature check.

### Agent devices

An agent such as `crisp-mcp` has no browser, so on a server with a provider
its owner approves its machine once
([how](mcp.md#servers-that-sign-in-through-a-provider)).

| Threat | Mitigation |
| --- | --- |
| A stolen key file signs an agent in | A sign-in needs the identity key's signature and that of a device key the owner approved, both over a fresh challenge. An unknown device is given a code and no session. |
| A signature is relayed or reused | Both keys sign the server's `usr…` id, the single-use nonce, and the device key's fingerprint, under a domain of their own. Neither signature works for another server, another device, or a web sign-in. |
| A code is guessed or phished | A code is known only to the account whose identity key asked for it, so it approves nothing in anyone else's account. It lives 15 minutes, works once, and looking codes up is limited per account (`CRISP_LIMIT_DEVICE_APPROVE`). |
| A thief of the key file gets the owner to approve their device | The web app shows the device's name and key fingerprint before approving, and the approval names that fingerprint. The name is the device's own claim, limited to 64 characters that cannot hide or reorder text; the fingerprint is what to compare. New codes are limited per account (`CRISP_LIMIT_DEVICE_CODE`). |
| An agent approves another device, or takes the account over | Only a session opened through the provider lists, approves, or removes devices. A device's session never has administrator rights and cannot delete the account. |
| A lost or stolen machine | Its owner removes it under Settings, which ends its sessions in the same transaction; a sign-in racing the removal leaves none. Suspending the account stops all its devices at once. |
| A user the provider removed keeps an agent | An approval counts for 30 days after the owner's last sign-in through the provider (`CRISP_DEVICE_APPROVAL_TTL_SECS`), checked on every request. Suspending the account is immediate. |

Residual: a back-channel logout leaves approved devices alone by design, so a
user removed at the provider keeps an agent until the approval lapses or an
administrator suspends the account. Whoever copies both key files from a
machine is that device until it is removed: the device key is a file, not a
hardware key.

### Publication and endorsement

| Threat | Mitigation |
| --- | --- |
| Publishing as someone else, or taking over a document id | The full A–E verification runs on every upload; E1 requires the document owner's signature, and the caller must be one of the bundle's authors. |
| A crafted bundle exhausts memory or CPU | `CRISP_MAX_BUNDLE_BYTES` caps the body; the spec §12 limits bound the parser; verification runs on a bounded CPU pool (`CRISP_VERIFY_CONCURRENCY`). |
| Uploads held open exhaust memory | The session, the publish budget, and the uploads in flight, per account and in total (`CRISP_MAX_UPLOADS_PER_ACCOUNT`, `CRISP_MAX_UPLOADS`), are checked before any of the body is read ([sizing](deployment.md#memory)). |
| Downloads left unread exhaust memory | The downloads in flight, per client address and in total (`CRISP_MAX_DOWNLOADS_PER_CLIENT`, `CRISP_MAX_DOWNLOADS`), are bounded before a bundle is loaded; the kernel's send buffer, which no slot counts, is kept small on each connection and, while connections are open, bounded by `CRISP_MAX_CONNECTIONS`; and a client that takes nothing of its answer for `CRISP_RESPONSE_IDLE_TIMEOUT_SECS` is disconnected ([sizing](deployment.md#memory)). |
| Double endorsement | An upload already carrying any endorsement is refused. |
| Filling the disk | Per-account byte and bundle quotas and an optional server-wide cap ([policy §2](public-server-policy.md#2-quotas)); `CRISP_LIMIT_PUBLISH` per account. |
| Abusive or unlawful content stays endorsed | Takedown removes the bundles and **revokes their endorsements**; connected clients then fail them with `E.SIG.REVOKED` (spec §8.8). A revoked bundle is never endorsed again, even after the takedown is lifted. |
| Sybil accounts | `CRISP_LIMIT_REGISTER` per client address; suspension refuses the key at registration. |

Residual: enough accounts can hold every upload slot between them, and others
are then refused `503` until one frees. That costs publishing, not the server,
and suspending an account ends its sessions. Enough client addresses can hold
every download slot in the same way, with no account where reading is public;
that costs downloading. How long a slot can be held is the ingress's to bound,
in both directions: it must limit the total time to read the upload, and buffer
or time the response. The server ends only a transfer that has stopped, so
behind an ingress that does neither, a client that keeps trickling holds its
slot for as long as it does. Traefik's buffering and a Gateway route's
`timeouts.request` cover the response.

Residual: `CRISP_MAX_CONNECTIONS` does not count a connection the server has
closed, but the kernel keeps an answer left unread on it, up to about 0.2 MB,
until the client takes it or has taken nothing for
`CRISP_RESPONSE_IDLE_TIMEOUT_SECS`; one that keeps taking a little can hold it
longer. How many there are depends on the rate of requests and how long each is
held, with no account needed where reading is public. An ingress that buffers
responses takes them at once; otherwise the pod's memory limit needs room for
them ([sizing](deployment.md#memory)).

Residual: revocation reaches only readers that contact the server; copies
held offline keep verifying (spec §8.8, §11.3). The endorsement's time is the
server's clock.

### Availability

| Threat | Mitigation |
| --- | --- |
| Slowloris and idle connections | Request-head, body-idle, and response-idle timeouts and a connection cap in the server, total body time in the ingress. |
| Unfinished requests exhaust memory without an account | Every body but an upload is capped at 64 KiB, so one held open on each of `CRISP_MAX_CONNECTIONS` connections fits the pod's memory ([sizing](deployment.md#memory)). |
| Expensive queries | Browse, search, and the revocation list share `CRISP_LIMIT_QUERY`; page size and offset are clamped. |
| Panics | Recovered into a 500 that carries none of the panic's payload. |
| Database outage | Every database-backed route answers 503, never 500 or 401; `/ready` reports it, `/health` does not. |

Residual: the revocation list is returned whole and signed per request, so
its cost grows with the number of takedowns. It is bounded by the query
budget today; pagination or a cached signature becomes worthwhile once the
list holds thousands of entries.

### Moderation and insiders

| Threat | Mitigation |
| --- | --- |
| Silent administrator action | Every action, ingredient-suggestion triage included, writes an append-only `moderation_actions` row (a trigger refuses `UPDATE` and `DELETE`) and an INFO log in one transaction. |
| Report spam flooding the queue, or refused reports repeated to load the database | Each account spends `CRISP_LIMIT_REPORT` (20 per hour by default) per report, refused or not, before the document is looked up, and holds at most 20 open ones ([policy §4.2](public-server-policy.md#42-reports-and-notices)). |
| A non-administrator reaches `/admin` | Admin routes require a session whose account is listed in `CRISP_ADMIN_USR_IDS`. |
| The account list exposes who uses the server | `GET /admin/accounts`, which names each account's last sign-in and provider user, is an admin route; the web app shows it only once the server has answered it. Each reading is logged with the administrator's id. |
| An administrator's token leaks while removing someone | The web app suspends accounts with the session it holds, so no token is copied out of the browser. |
| Cluster compromise | Out of scope for the server's own controls; the runbooks cover rotating the platform key and restoring the database. |

### Ingredient index

| Threat | Mitigation |
| --- | --- |
| A server or user injects ingredient data into other hosts | The index is embedded at build time from the repository; servers never fetch or sync it ([ingredient-index.md](ingredient-index.md) §1). |
| Poisoned or vandalized entries via suggestions | A server never applies a suggestion to the index it serves: suggestions reach the index only after a server administrator accepts them, exports them as override lines, and a maintainer merges the resulting pull request with the regenerated report in review ([ingredient-index.md](ingredient-index.md) §6). The export is data an administrator pastes into a review, never applied by the server or the importer unread. |
| Suggestion spam flooding the triage queue | Each account spends `CRISP_LIMIT_SUGGEST` (20 per hour by default) per suggestion, refused or not, and holds at most 50 open ones; a suggestion must fit the embedded index (a declared shard, known slugs, bounded text) or is refused 400; a name the entry already has is refused 409. Accounts are bounded by `CRISP_LIMIT_REGISTER`, and a spamming account can be suspended ([policy §4.6](public-server-policy.md#46-ingredient-suggestions)). |
| Tampered source snapshots | Each source is pinned by SHA-256 and the importer stops on a mismatch; CI regenerates the index and fails on any difference. |
| A recipe's code misleads a reader | A code never changes how `name` renders, and verification ignores whether the index knows it (spec §13); hints are advisory, the recipe's own allergen and diet fields stay authoritative. |

## Security review

Review of `server/` and the client-server protocol, at the head of #90.
Each area below was read in the code, not inferred from documentation.

| Area | Result |
| --- | --- |
| Login challenge and session issue (`server/src/auth.rs`, `server/src/storage/sessions.rs`) | Sound: single-use nonce consumed first, audience-bound signature, decoy challenges, digested tokens, suspension checked after the signature. |
| Bearer authentication and admin authorization (`server/src/auth/bearer.rs`, `server/src/config/moderation.rs`) | Sound: a failed lookup is 503 or 500, never a false 401; admin scope comes from configuration only. |
| Upload path (`server/src/bundles.rs`) | Sound: size cap before reading, verification on the CPU pool, author check, pre-endorsed refusal, tombstone and revocation checks before storing. |
| CORS and response headers (`server/src/routes.rs`) | Sound for a bearer-token API; HSTS is the ingress's. |
| Rate limiting behind the ingress (`server/src/limits.rs`) | Sound when `CRISP_TRUSTED_PROXIES` is set; documented as required, and start-up warns when it is not. |
| Key pinning, rotation, and revocation (`core/src/verify/keyset.rs`, `core/src/verify/revocation.rs`) | Sound; trust on first use is the accepted residual risk. |
| Web client storage of tokens and keys (`client/src/lib/store/`) | **Finding, fixed in #92:** the client sent no Content-Security-Policy, so nothing limited what script could read the token store. It now runs under one that admits script only from its own origin, as a `<meta>` tag in the build and a header with `frame-ancestors 'none'` from the host ([Serving the web client](deployment.md#serving-the-web-client)). |
| Web client use of revocations (`client/src/lib/servers.tsx`, `client/src/lib/pins.ts`, `client/src/lib/library.ts`) | **Gap, closed in #93:** the client did not fetch or apply revocation lists. It now fetches the selected server's list each time it connects, accepts it only when a current pinned key signed it, and keeps what it accepted when a later list is refused, missing, or omits entries. Every file it opens or lists is checked against each known server's keys and held revocations; the recipe page and library cards give a withdrawn endorsement its own badge, while import results show it only as signed by its author. A list that cannot be fetched or is refused leaves only a warning in the client's log. A validly signed list that omits revocations, or an older one replayed, goes undetected: held entries stay, but the client neither learns of the omitted ones nor warns. A server that is not selected is not asked. |
