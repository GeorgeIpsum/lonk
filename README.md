# lonk

Self-hosted link shortener with a REST API, QR codes, a CLI and a web UI,
in one Rust binary with a SQLite database. Optional extras: OAuth
authentication with link ownership, expiring links, per-link metadata for
consuming services, and admin-made pointers that refresh an expired link.

**[Full guide](https://georgeipsum.github.io/lonk/)** — API reference, CLI, authentication, custom headers, deployment.

## Server (`lonkd`)

```bash
cargo run --bin lonkd
```

By default the SQLite database lives next to the config at
`~/.config/lonk/lonk.db` (respects `$XDG_CONFIG_HOME` and `$LONK_CONFIG_DIR`);
set `LONK_DB` to override the path.

### API

Authentication is off by default, and then every route below is open to
anyone who can reach the server. **With [authentication](#authentication)
on, creating a link needs an access token**, as does everything else in
the "with auth on" column that is not marked public:

| Endpoint            | With auth on | Description                               |
| ------------------- | ------------ | ----------------------------------------- |
| `POST /api/links`   | token (user or admin) | `{"url": "https://…", "headers": [["Name","value"], …]}` → `201` with `{id, url, short_url, qr_url, headers}` (`headers` optional, max 16 pairs). Optional members: `slug`, `expires_in`, `metadata`, `ref`, `pointable`, `max_live_pointers`, `max_total_pointers` (see below). `401` without a token |
| `POST /api/links/bulk` | token (user or admin) | `{"links": [<as above>, …]}` → `200` with one result per link: the created link, or `{status, error}` |
| `POST /api/valid`   | public       | `{"url": "…"}` → `200` with `{valid: true}` or `{valid: false, error}` |
| `GET /api/features` | public       | `{auth, custom_slugs}`: whether auth is on, and whether anyone may choose slugs |
| `GET /<id>`         | public       | `303` redirect to the original URL, carrying the link's custom response headers |
| `GET /<id>/qr`      | public       | SVG QR code for the short link             |
| `GET /<id>/status`  | token (owner or admin) | Live dead-link check → `200` with `{id, url, alive, http_status?, error?}`; `404` if the slug is unknown |
| `GET /api/links`    | token (user or admin) | Your own links, newest first; `?all=true` for an admin |
| `GET /api/links/<id>` | token (owner, admin or reader) | One link with its metadata |
| `DELETE /api/links/<id>` | token (owner or admin) | Delete a link               |
| `POST /api/links/<id>/disable`, `/enable` | token (owner or admin) | Switch a link off without deleting it, and back on |
| `GET /api/audit`    | token (admin) | Who created, deleted, disabled and enabled what |
| `POST /api/links/<id>/pointers` | token (admin) | A new link that takes over from a pointable one |
| `GET /api/whoami`   | token (any lonk role) | The caller's subject, client and lonk roles |

The last seven exist only with authentication on; with it off they answer
`404`.

The [API reference](docs/guide/server.md) has every request, response and
status code.

### Authentication

Off by default, which suits localhost: anyone who can reach the server
can create links. Before exposing `lonkd`, set `LONK_OIDC_ISSUER` (and
`LONK_PUBLIC_URL`). From then on `POST /api/links` refuses any request
without a valid OAuth access token (`401`), and one whose token carries no
lonk role (`403`). Tokens must be bound to a key held by the client
(DPoP), so a leaked token cannot be reused and a client is revoked at the
issuer without redeploying anything. Links record their creator, and
`GET /api/links` / `DELETE /api/links/<id>` let callers manage their own.

```bash
cd deploy/compose && cp .env.example .env   # set KC_BOOTSTRAP_ADMIN_PASSWORD
docker compose up -d --build                # lonkd + Keycloak, auth on
```

The CLI logs in as a machine client with a key it generates itself:

```bash
lonk keygen > machine.pub.jwk                               # on the machine
deploy/compose/add-machine.sh build-server machine.pub.jwk  # on the server host
lonk login --client-id build-server                         # on the machine
lonk list                                                   # links you created
lonk rm Ab3dEf9
```

Machines that already have TLS client certificates can use those instead
(`lonk login --client-id <id> --cert … --key …`); `compose.mtls.yml` adds a
Caddy front that verifies them.

People sign in through a browser: the web UI shows **Sign in** and lists
your own links, and plain `lonk login` gives you a page and a code to
confirm. `deploy/compose/add-user.sh <name>` creates an account.

Three roles decide what a caller can do, and what the web UI shows them:

| Role | Can |
| --- | --- |
| `lonk-user` | create links, and list, look up and delete their own |
| `lonk-admin` | the same for everyone's links, read any link's metadata, create pointers |
| `lonk-reader` | look up any live link and its metadata, and nothing else |

See the [authentication guide](docs/guide/auth.md).

### Expiring links

`"expires_in": <seconds>` on create gives a link a lifetime. Once past it
the link answers `404` like an unknown one; its owner still sees it
listed as expired and can delete it. Without `expires_in` a link never
expires.

### Metadata and `ref`

A link can carry a JSON object (`"metadata": {...}`) for services that
consume short links. It is set at creation, never changed, and returned
only by `GET /api/links/<id>`: the redirect, the QR code and the list
never include it. It needs authentication on; a read-only client
(`lonk-reader`) is the intended consumer.

`"ref": true` makes the redirect add the link's slug to the destination
(`?lonk=<slug>`, or a name of your choice), so the destination can tell
which link was used and look its metadata up. A visitor can edit that
parameter, so treat it as a hint, not proof.

### Pointers

An admin can create a **pointer**: a new short link carrying the same
destination, headers, `ref` setting and metadata as an existing one, with
its own expiry. It is how an expired link gets a working successor; the
old short URL stays dead.

- Only links created with `"pointable": true` can be pointed at. The
  choice is fixed at creation and off by default.
- `max_live_pointers` and `max_total_pointers` (1 to 65535) bound how many
  pointers a link may have at once, and ever.
- A pointer is a copy, so it keeps working if the original is deleted.

### Custom slugs

`"slug": "spring-sale"` on `POST /api/links` (or `lonk --slug spring-sale
<url>`) names the link instead of generating a slug: 3 to 64 letters,
digits, `-` or `_`. `LONK_CUSTOM_SLUGS` sets who may: `off`, `admin` (the
default) or `user`.

### Webhooks

Set `LONK_WEBHOOK_URL` and `LONK_WEBHOOK_SECRET` and the server `POST`s a
signed JSON event for each change: `link.created`, `pointer.created`,
`link.disabled`, `link.enabled`, `link.deleted`, `link.expired`,
`link.purged`. Deliveries are retried for a day. See the
[guide](docs/guide/server.md#webhooks) for the body and how to check the
signature.

### Export and import

`lonkd export > links.ndjson` writes every link as one JSON object per
line, and `lonkd import links.ndjson` adds them to another server's
database, keeping slugs, owners, times and counts. See
[Moving links between servers](docs/guide/deployment.md#moving-links-between-servers).

### Cleaning up expired links

Expired links are kept until deleted. `LONK_PURGE_EXPIRED_AFTER=30d` makes
the server delete them that long after expiry (hourly), and `lonkd purge
[--dry-run] [--older-than 30d]` does it once by hand.

### Quotas and rate limits

With auth on, `LONK_MAX_LINKS_PER_OWNER` caps how many unexpired links one
owner may have (`409` at the cap) and `LONK_CREATE_RATE` (e.g. `30/min`)
how fast they may create them (`429` with `Retry-After`). Both are off by
default and never apply to admins.

### Visit counts

Each time a short link is followed the server adds one to its count and
notes the time, and nothing about the visitor. The link's owner and admins
see `"visits": {"count": 12, "last": "…"}` in the list and on lookup
(`lonk show`); `HEAD` requests, QR codes and status checks do not count.

### Custom response headers

Headers stored on a link are attached to the **303 redirect response** —
they are not (and cannot be) injected into the request your browser then
makes to the destination. Useful values: `Set-Cookie` (cookie on the lonk
domain), `Cache-Control` (redirect cacheability), `Referrer-Policy`
(e.g. `no-referrer` strips the Referer sent onward), `X-*` for
proxies/middleware. Structural headers (`Location`, `Content-Length`,
`Transfer-Encoding`, `Connection`, `Content-Type`, `Content-Encoding`)
are rejected.

### Dead-link checks

`GET /<id>/status` makes the server probe the stored destination: HEAD,
falling back to GET on 405/501, up to 5 redirects, 5s timeout per attempt;
the destination is alive when the final response is 2xx. Note: this means
anyone who can reach your lonkd can make it issue requests to stored URLs
and see whether they answered — on a self-hosted instance this is the same
trust level as creating links.

## CLI (`lonk`)

One-time setup, then shorten away:

```bash
lonk setup https://s.example.com     # writes ~/.config/lonk/config.toml
lonk https://example.com/some/very/long/url
lonk --qr https://example.com/a      # + scannable QR in the terminal
lonk --qr-svg https://example.com/a > code.svg
lonk --valid https://maybe.example   # local validation only, no network
lonk -H "Set-Cookie: seen=1; Path=/" -H "Cache-Control: no-store" https://example.com/a
lonk status Ab3dEf9                        # or: lonk status https://s.example.com/Ab3dEf9
                                           # prints "alive (200)" / "dead (404)" / "dead (<error>)"
                                           # exit 0 alive · 1 dead/unknown · 2 server unreachable
```

Options for the links you create (the last four need a server with
authentication on, and a login):

```bash
lonk --expires 30d https://example.com/a                 # stops working after 30 days
lonk --metadata '{"order": 1042}' https://example.com/a  # or --metadata @file.json
lonk --ref https://example.com/a                         # destination gets ?lonk=<slug>
lonk --pointable --max-total-pointers 3 https://example.com/a
lonk show Ab3dEf9                          # one link in full, with its metadata
lonk point Ab3dEf9 --expires 30d           # admin: a new link that takes over from it
```

`lonk setup` stores per-profile defaults for these (`--expires`, `--ref`,
`--pointable`, `--max-live-pointers`, `--max-total-pointers`), so a
profile can make every link expire or allow pointers without the flag.

Profiles let you target several servers:

```bash
lonk setup --profile work https://links.corp.example
lonk --profile work https://example.com/for-work
```

Multiple URLs print one short link per line, in input order; the first
invalid URL or failed request aborts the run (exit 1 for validation/usage
errors, exit 2 for network/server errors).

## Development

The workspace has four crates: `crates/lonk-core` (validation + wire
types), `crates/lonkd` (the server), `crates/lonkd-auth` (access-token
and DPoP verification for the server), `crates/lonk-cli` (the `lonk`
binary — install with `cargo install --path crates/lonk-cli`).

```bash
npm install && npm run build               # build lonk-client + the web UI (required before cargo)
cargo test --workspace                     # unit + integration tests
cd e2e && npm test                         # Playwright e2e (builds the UI, spawns lonkd)
cd e2e && BASE_URL=https://s.example.com npm test   # against a deployed instance
# sign-in tests, against the Compose stack from deploy/compose (see the file's header)
cd e2e && LONK_E2E_AUTH=1 BASE_URL=http://localhost:8000 npx playwright test auth roles
```

Building `lonkd` requires `web/dist` to exist — `build.rs` fails with the
command to run if it doesn't. Cargo never invokes npm itself.

## Running as a daemon

Build once, deploy one file — the web UI is embedded in the binary:

```bash
npm install && npm run build
cargo build --release
```

- **Linux (systemd):** see `deploy/lonkd.service` (install commands in its header).
- **macOS (launchd):** see `deploy/com.lonk.lonkd.plist` (starts at boot; header
  notes the login-time LaunchAgent alternative).

Both files show `LONK_WEB_DIR` (serve your own UI) and `ROCKET_ADDRESS`
(bind beyond localhost) as commented-out options.

## Hacking on the UI

The bundled UI lives in `web/` (Vite + TypeScript) and calls the API through
`packages/lonk-client`. Hot-reload development against a running server:

```bash
cargo run --bin lonkd          # API on :8000
npm -w web run dev             # UI on :5173, /api and short links proxied
```

To serve a **bespoke UI without rebuilding anything**, point `LONK_WEB_DIR`
at any directory with an `index.html`; `lonk-client` gives you typed API
calls (`createClient().createLink({ url })`, `validateUrl`, `linkStatus`,
and with authentication on `listLinks`, `getLink`, `deleteLink`,
`createPointer`, `whoami`).

## Roadmap

Deferred work is captured as pre-spec intent docs in
[`plans/future/`](plans/future/) — each notes the trigger that would make it
worth picking up:

- **[SQLite connection pool](plans/future/sqlite-connection-pool.md)** —
  replace the single mutex-guarded connection with a WAL pool for real
  concurrent reads/writes. Trigger: measurable contention or multi-user load.
- **[CLI polish](plans/future/cli-polish.md)** — small independent fixes
  (`--version`, `--valid` empty-arg exit code, atomic config save).
- **[Frontend & tooling hygiene](plans/future/frontend-and-tooling-hygiene.md)**
  — client robustness and test-cleanup nits.
- **[Untrusted-deployment hardening](plans/future/untrusted-multi-user-hardening.md)**
  — SSRF/open-redirect/rate-limit policy, needed only if lonk ever
  serves link creators you don't trust.
