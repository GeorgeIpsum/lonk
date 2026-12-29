---
title: Authentication
---

[← lonk guide](index.md)

# Authentication

Out of the box `lonkd` has no authentication: anyone who can reach it can
create links. That is fine on localhost and wrong on anything exposed. This
page turns on OAuth 2.0 access control with **sender-constrained tokens**,
so that there is no shared secret to leak and rotate.

- `lonkd` is a *resource server*. It never issues tokens; it checks tokens
  issued by an OpenID Connect provider you run next to it. The repo ships a
  ready-made setup for [Keycloak](https://www.keycloak.org/) 26.4 or newer.
- Every access token is bound to a private key that stays on the client
  ([DPoP, RFC 9449](https://www.rfc-editor.org/rfc/rfc9449)). Each request
  carries a fresh, single-use proof signed with that key. A token copied out
  of a log or a proxy is useless without the key.
- Alternatively a token can be bound to the client's TLS certificate
  ([RFC 8705](https://www.rfc-editor.org/rfc/rfc8705)), for environments
  that already issue client certificates. See
  [Client certificates](#client-certificates-mtls).
- Every link records who created it. Callers manage only their own links;
  admins manage all of them.

People sign in through a browser, in the bundled web UI or with
`lonk login`. Machines authenticate with a key or a certificate of their
own and never see a password.

## What changes when auth is on

Auth is on when `LONK_OIDC_ISSUER` is set, and off otherwise.

| Route | Auth off | Auth on |
| --- | --- | --- |
| `POST /api/links` | open | needs a token; the link records its owner |
| `POST /api/links/bulk` | open | needs a token, like `POST /api/links` |
| `GET /<id>/status` | open | the link's owner, or an admin |
| `GET /api/links` | 404 | the caller's links |
| `DELETE /api/links/<id>` | 404 | the link's owner, or an admin |
| `POST /api/links/<id>/disable`, `/enable` | 404 | the link's owner, or an admin |
| `GET /api/audit` | 404 | admins: who changed what |
| `GET /api/links/<id>` | 404 | the link's owner, an admin, or a read-only client |
| `POST /api/links/<id>/pointers` | 404 | an admin |
| `GET /api/whoami` | 404 | any caller with a lonk role |
| `GET /<id>`, `GET /<id>/qr`, `POST /api/valid`, `GET /api/features`, the web UI | open | open |
| `GET /.well-known/oauth-protected-resource` | 404 | open |

Short links themselves always redirect for everyone; auth governs who may
create and manage them.

## Quick start with Docker Compose

`deploy/compose/` runs Keycloak and `lonkd` together, with a `lonk` realm
imported on first start.

```bash
cd deploy/compose
cp .env.example .env          # then set KC_BOOTSTRAP_ADMIN_PASSWORD in it
docker compose up -d --build
```

Compose refuses to start until the password is set; no default ships.
After a minute or so:

- `lonkd` is at <http://localhost:8000>, refusing anonymous link creation.
- Keycloak's admin console is at <http://localhost:8080> (user `admin`, the
  password you chose).

Both are published on loopback only. To check the whole stack end to end
(needs Node 20+):

```bash
node smoke-test.mjs
```

It registers two throwaway machine clients, gets tokens, creates, lists,
probes and deletes links, confirms that stolen and replayed credentials are
refused, and cleans up after itself.

## Adding a person

From `deploy/compose/` on the host running the stack:

```bash
./add-user.sh alice              # role: lonk-user
./add-user.sh root-ops --admin   # role: lonk-admin
./add-user.sh support --reader   # role: lonk-reader
```

The script prints a temporary password. On first sign-in Keycloak has the
person replace it and fill in their name and email.

- **Web UI.** With auth on, the page shows **Sign in**. It sends the
  browser to Keycloak and back (authorization code with PKCE), then lists
  the person's own links with a delete button next to each. The page signs
  its requests with a key the browser holds but script cannot export, so a
  token lifted from the page is useless elsewhere. The session lasts for
  the browser tab. What the page shows after that depends on the person's
  role; see [What each role sees in the web UI](#what-each-role-sees-in-the-web-ui).
- **CLI.** `lonk login` prints a Keycloak page and a short code; the person
  confirms it in any browser, on any device. See
  [The `lonk` CLI](cli.md#logging-in).

To cut a person off:

```bash
./rm-user.sh alice               # disable and end sessions; --delete removes the account
```

As with machines, a token already issued keeps working until it expires
(five minutes at most), and the person's links keep redirecting.

You can also manage people in Keycloak's admin console (realm `lonk`,
**Users**), which is where to connect an existing directory or single
sign-on. Whoever should use lonk needs the `lonk-user` or `lonk-admin`
realm role.

## Registering a machine

Each machine (a CI job, a service, a script host) gets its own Keycloak
client, identified by a key pair it generates itself.

1. **Generate a key pair on the machine.** With the `lonk` CLI:

   ```bash
   lonk setup https://s.example.com
   lonk keygen > machine.pub.jwk
   ```

   The private key stays in the CLI's config directory. Only
   `machine.pub.jwk` is handed over. (Without the CLI, any tool that
   produces a P-256 key and its public JWK with a `kid` will do.)

2. **Register the public key**, from `deploy/compose/` on the host running
   the stack:

   ```bash
   ./add-machine.sh build-server machine.pub.jwk          # role: lonk-user
   ./add-machine.sh ops-console ops.pub.jwk --admin       # role: lonk-admin
   ./add-machine.sh shop-backend shop.pub.jwk --reader    # role: lonk-reader
   ```

   `--reader` is for a service that only consumes links: it can look up
   any live link by slug, [metadata](server.md#metadata) included, and
   cannot create, list, probe or delete. Add `--user` as well for a
   machine that also creates links of its own. A stack set up before
   this role existed gets it added to its realm the first time
   `--reader` is used.

   The script refuses a file that contains a private key.

3. **Log in on the machine**, with the name it was registered under:

   ```bash
   lonk login --client-id build-server
   lonk https://example.com/some/long/url
   ```

   See [The `lonk` CLI](cli.md#logging-in) for `list`, `rm` and `logout`.

To cut a machine off:

```bash
./rm-machine.sh build-server            # disable; --delete removes it
```

Keycloak issues it no more tokens from that moment. A token it already
holds keeps working until it expires, which is five minutes at most. Nothing
is redeployed and no other machine is affected. Its links keep redirecting;
an admin can remove them (see below).

Both scripts log in to Keycloak with the bootstrap admin credentials from
`.env`. If you replace that account, register clients from the admin
console instead; the settings to copy are in `add-machine.sh`.

## Client certificates (mTLS)

A machine can authenticate with a TLS client certificate instead of a DPoP
key. Keycloak then binds its tokens to that certificate, and `lonkd`
accepts a token only on a connection that presented the same certificate.

`lonkd` does not terminate TLS for this. A reverse proxy does: it verifies
the client certificate against your CA and forwards it to `lonkd` and to
Keycloak in a request header. The repo ships this as a Compose overlay
using [Caddy](https://caddyserver.com/).

```bash
cd deploy/compose
./make-certs.sh                                   # private CA + server certificate, in certs/
echo 'COMPOSE_FILE=compose.yml:compose.mtls.yml' >> .env
docker compose up -d --build
```

With the overlay, Keycloak is at <https://localhost:8443> and `lonkd` at
<https://localhost:8444>, both behind Caddy; the plain-HTTP ports are no
longer published. Set `KEYCLOAK_URL` and `LONK_PUBLIC_URL` in `.env` if you
use other addresses, and pass extra host names to `make-certs.sh` so the
server certificate covers them. Clients must trust `certs/ca.pem`.

Register a machine and log it in:

```bash
./issue-client-cert.sh build-server      # certs/clients/build-server.pem and .key
./add-machine.sh build-server --mtls     # Keycloak client matching subject CN=build-server

# on the machine, with the certificate, its key and ca.pem copied over
lonk setup https://localhost:8444 --cacert ca.pem
lonk login --client-id build-server --cert build-server.pem --key build-server.key
lonk https://example.com/some/long/url
```

`node smoke-test-mtls.mjs` checks the overlay end to end, including that a
token is refused without its certificate, with another valid certificate,
and with a forged certificate header. DPoP machines keep working through
the same proxy; to run the first smoke test against the overlay, give it
the HTTPS addresses and the CA:

```bash
KEYCLOAK_URL=https://localhost:8443 LONK_PUBLIC_URL=https://localhost:8444 \
  NODE_EXTRA_CA_CERTS=certs/ca.pem node smoke-test.mjs
```

Things to know:

- **The CA is the identity provider here.** Keycloak matches a machine by
  certificate subject, so anyone holding `certs/ca.key` can mint a
  certificate for any registered machine. Guard it accordingly.
  `rm-machine.sh` cuts a machine off regardless of its certificate.
- **The header is trusted.** `LONK_MTLS_CERT_HEADER` names the header
  `lonkd` reads the certificate from. Set it only when nothing but your
  proxy can reach `lonkd`, and the proxy overwrites the header on every
  request (the shipped `Caddyfile` does: without a verified certificate the
  value is empty). While it is unset, certificate-bound tokens are refused.
- **No proof, no replay protection of its own.** A certificate-bound token
  is sent as `Authorization: Bearer <token>` with no `DPoP` header. What
  makes it useless elsewhere is the TLS connection.
- **Other proxies.** `lonkd` reads the forwarded certificate as base64 DER
  (Caddy, HAProxy), as an RFC 9440 `Client-Cert` value, or as PEM, either
  URL-encoded (nginx) or with spaces for line breaks (Apache). Keycloak
  needs its matching `x509cert-lookup` provider; the overlay uses
  `haproxy`, which reads the base64 DER that Caddy sends.
- A token carrying both bindings must satisfy both.

## Calling the API

The `lonk` CLI does all of this for you. For your own client, there are
two things to do: get a token from Keycloak, then present it to `lonkd`
with a proof. `deploy/compose/smoke-test.mjs` contains a complete
working client in dependency-free JavaScript (`getToken` and `api`).

**1. Find the issuer.** `GET /.well-known/oauth-protected-resource` on
`lonkd` returns the issuer under `authorization_servers`; the issuer's
`/.well-known/openid-configuration` gives its `token_endpoint`.

**2. Get a token.** `POST` to the token endpoint with:

- form fields `grant_type=client_credentials`,
  `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`,
  and `client_assertion`: a JWT signed with the machine's key (header `alg:
  ES256` and the key's `kid`; claims `iss` and `sub` both the client name,
  `aud` the issuer URL, a unique `jti`, and a short `exp`);
- a `DPoP` header: a proof JWT for `POST` and the token endpoint URL (see
  below, without `ath`).

The response has `token_type: DPoP` and an `access_token` valid for five
minutes. There is no refresh token; ask again when it is about to expire.

**3. Call lonkd.** Every authenticated request carries two headers:

```
Authorization: DPoP <access_token>
DPoP: <proof>
```

The proof is a JWT with header
`{"typ": "dpop+jwt", "alg": "ES256", "jwk": [the public key]}` and claims:

| Claim | Value |
| --- | --- |
| `htm` | the request method, e.g. `POST` |
| `htu` | the request URL without its query string, e.g. `https://s.example.com/api/links` |
| `iat` | now, in seconds; `lonkd` accepts 60 s either side of its own clock |
| `jti` | a value never used before; each proof is accepted once |
| `ath` | base64url of the SHA-256 of the access token |

`ES256` (P-256) and `EdDSA` (Ed25519) proof keys are accepted.

**Failures.** A `401` carries a `WWW-Authenticate: DPoP …` header naming
the problem (`invalid_token` or `invalid_dpop_proof`, with a description)
and the metadata URL. A `403` means the token is valid but lacks the role
for that request.

## Owners, roles and admins

`lonkd` reads role names from the token's `roles` claim:

- **`lonk-user`** may create links, and list, probe and delete *their own*.
- **`lonk-admin`** may also list, probe and delete anyone's, read
  anyone's metadata, and create [pointers](server.md#post-apilinksidpointers)
  to links whose creators allowed it.
- **`lonk-reader`** may look up any link that has not expired by its slug
  (`GET /api/links/ID`), metadata included, and nothing else: every other
  route answers `403`. It cannot list, so it has to be told the slug. The
  roles do not include one another; a client that needs to create links
  and read other clients' holds both `lonk-user` and `lonk-reader`.

A token with none of these roles is refused with `403`, so sharing the Keycloak
realm with other applications does not hand their users link creation.

### What each role sees in the web UI

| Role | The page shows |
| --- | --- |
| `lonk-user` | The form for creating links, and **Your links** with each link's [visit count](server.md#visit-counts), a **Disable**/**Enable** button and a delete button. |
| `lonk-admin` | The same, plus: a **Custom slug** field on the form (shown to anyone the server [lets choose slugs](server.md#choosing-the-slug)); a **Details** button on each link that shows it in full, **including its visits and metadata**, with a **Create pointer** button if the link allows pointers and how many of its [pointer limits](server.md#pointer-limits) are used; a **Show everyone's links** switch that lists every link on the server with the client that made it; **Look up a link** by slug or short URL; and **Activity**, the most recent entries of the [audit log](server.md#get-apiaudit). |
| `lonk-reader` only | **Look up a link** and nothing else: no form and no list. A lookup shows the destination, dates, creator and `ref` parameter of any link that has not expired, and **not** its metadata. |

The page asks the server who is signed in (`GET /api/whoami`, which
returns the caller's `sub`, `client` and lonk `roles`, plus `custom_slugs`
and `quota` where they apply) and arranges itself
accordingly. That is presentation only: every request is still checked by
the server, so editing the page gains nothing.

Hiding metadata from the read-only view is likewise a choice made in the
page. The `lonk-reader` role itself can read metadata through the API,
which is what a consuming service needs; a person with that role could
read it with `lonk show` or their own request.

The web UI cannot set metadata or `ref` on a link; use the CLI or the API
for that.

The owner of a link is the token's `sub`: a person's Keycloak user id, or
for a machine the id of its service account. A person owns the same links
whether they made them in the web UI or with the CLI. The client name is stored alongside it and returned as
`owner_client`.

```
GET    /api/links                    the caller's links, newest first
GET    /api/links?limit=50&before=ID next page: links older than ID (limit 1–500, default 100)
GET    /api/links?owner=SUB          admin: one owner's links
GET    /api/links?all=true           admin: every link, unowned ones included
GET    /api/whoami                   the caller's sub, client and lonk roles; any role
GET    /api/links/ID                 one link with its metadata; owner, admin or reader
POST   /api/links/ID/pointers        admin: a new link that takes over from a pointable one
DELETE /api/links/ID                 204; owner or admin
POST   /api/links/ID/disable         204; owner or admin: the link stops redirecting but is kept
GET    /api/audit                    admin: who changed what, newest first (?link=, ?actor=, ?action=, ?before=, ?limit=)
POST   /api/links/ID/enable          204; owner or admin (only an admin undoes an admin's disable)
```

Each row is `{id, url, created_at, headers, owner_sub, owner_client}`.
Asking about someone else's link (`/status`, `GET /api/links/ID` without
the reader role, or `DELETE`) returns the same `404` as a link that does
not exist.

**Links from before auth was on** have no owner. They keep redirecting.
They do not show up in anyone's own list, and only an admin can probe or
delete them.

## Configuration

| Variable | Meaning | Default |
| --- | --- | --- |
| `LONK_OIDC_ISSUER` | Issuer URL tokens must come from. Setting it turns auth on. | unset (auth off) |
| `LONK_PUBLIC_URL` | The base URL clients use to reach `lonkd`. Proofs are checked against it, so it must match exactly what clients call. **Required when auth is on.** | unset |
| `LONK_OIDC_AUDIENCE` | Value the token's `aud` must contain. | `lonk-api` |
| `LONK_OIDC_JWKS_URL` | Where to fetch the issuer's signing keys, when the issuer URL is not reachable from `lonkd` itself (as inside Compose). | discovered from the issuer |
| `LONK_OIDC_ROLES_CLAIM` | Claim holding role names. Dots walk into nested objects, e.g. `realm_access.roles`. | `roles` |
| `LONK_MTLS_CERT_HEADER` | Request header in which your reverse proxy forwards the verified TLS client certificate. Setting it lets `lonkd` accept certificate-bound tokens; see [Client certificates](#client-certificates-mtls) for when that is safe. | unset (certificate-bound tokens refused) |
| `LONK_OIDC_WEB_CLIENT_ID` | Client id advertised to the web UI in the metadata. | `lonk-web` |
| `LONK_OIDC_CLI_CLIENT_ID` | Client id advertised to the CLI in the metadata. | `lonk-cli` |

`lonkd` exits at startup if the issuer is set but `LONK_PUBLIC_URL` is
missing, or if the signing keys cannot be fetched. Keys are cached and
refetched when a token names one `lonkd` has not seen, at most every 30
seconds, so Keycloak's key rotation needs no restart.

With auth off, `lonkd` prints a warning at startup if it is listening on
anything other than loopback.

## Production

The Compose file is a starting point, not a production deployment:

- It runs Keycloak with `start-dev`: plain HTTP and an embedded database.
  For real use run Keycloak in production mode behind HTTPS with an
  external database, following Keycloak's own server guides.
- The mTLS overlay adds HTTPS through Caddy with a private CA from
  `make-certs.sh`, which is right for a lab and for machine-only use. For
  anything public, give Caddy real host names and let it obtain public
  certificates, keeping the private CA for client certificates only.
- Serve `lonkd` over HTTPS too, and set `KEYCLOAK_URL` and
  `LONK_PUBLIC_URL` in `.env` to the public `https://` addresses. Tokens
  carry the first as their issuer and proofs are checked against the
  second.
- Change the published addresses (`KEYCLOAK_BIND`, `LONKD_BIND`) only once
  the above is in place.
- Replace the bootstrap admin with a personal admin account.

## Using an existing Keycloak or another provider

`lonkd` is not tied to the bundled realm. Point `LONK_OIDC_ISSUER` at any
provider whose access tokens are JWTs that:

- are signed with `RS256`, `PS256`, `ES256` or `EdDSA` by a key in its JWKS;
- contain your `LONK_OIDC_AUDIENCE` in `aud`;
- are DPoP-bound (carry `cnf.jkt`) or certificate-bound (carry
  `cnf["x5t#S256"]`);
- list `lonk-user`, `lonk-admin` or `lonk-reader` in the roles claim.

In Keycloak that is two protocol mappers per client (an audience mapper and
a realm-role mapper, both visible in `lonk-realm.json`), "Require DPoP
bound tokens" on the client, and the realm roles.
