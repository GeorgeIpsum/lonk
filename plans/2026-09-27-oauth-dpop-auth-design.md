# Design: OAuth 2.0 auth with DPoP / mTLS sender-constrained tokens

Date: 2026-09-27
Status: approved; all four phases built (see "As built" at the end)

## Goal

Stop anonymous link creation on exposed instances, without a shared secret
that needs a redeploy when it leaks, and record who created each link.

- `lonkd` becomes an OAuth 2.0 **resource server**. It never issues tokens.
- A separate **Keycloak** (>= 26.4, the first release with DPoP officially
  supported) is the authorization server. The repo ships a compose stack and
  a realm import so the two come up together with one command.
- Access tokens must be **sender-constrained**: bound to a DPoP key
  (RFC 9449) or, alternatively, to a client certificate (RFC 8705). A plain
  bearer token is never accepted.
- Every link records its creator (`sub`) and the client it came through.
- **Machine-to-machine is the primary use.** Each machine is its own
  Keycloak client with a service account, so its links are tied to that
  client. Interactive login (CLI device flow, web UI) comes after.
- Issuer choice: Keycloak is the only candidate found that supports both
  DPoP and certificate-bound tokens. Rauthy (DPoP, no mTLS found) and
  FerrisKey (neither found, pre-1.0, needs PostgreSQL) were considered.
  `lonkd` itself stays issuer-neutral.

Supersedes the "auth on link creation" bullet in
`plans/future/untrusted-multi-user-hardening.md`. The SSRF policy and rate
limiting in that document stay deferred.

## Non-goals

- A built-in token issuer, user store or login page in lonk.
- SSRF allow/deny policy, rate limiting.
- DPoP server nonces (replay is handled by the `jti` cache and a short `iat`
  window; nonces can be added later without a wire change for clients that
  already retry on `use_dpop_nonce`).
- Instant revocation via token introspection (see "Revocation").

## Trust model and revocation

- Auth is **on when `LONK_OIDC_ISSUER` is set**, off otherwise. Off keeps
  today's behavior exactly (localhost, tests, quick start). When off and
  `ROCKET_ADDRESS` is not loopback, `lonkd` logs a startup warning.
- The private key (DPoP) or certificate key (mTLS) never leaves the client,
  so a leaked access or refresh token is useless on its own.
- Revocation happens in Keycloak: disable the user or client, or revoke the
  session. No new tokens are issued from that moment; an already-issued
  access token keeps working until it expires. The realm import sets the
  access-token lifespan to 300 s, so the worst-case cutoff is five minutes.
  No `lonkd` restart or redeploy is involved.
- Links created by a revoked principal keep redirecting. An admin removes
  them through the API (`GET /api/links?owner=<sub>` then `DELETE`).

## Workspace layout

```
crates/lonkd-auth/     # NEW library: token + proof verification, Rocket guard
crates/lonkd/          # uses the guard; owner columns; new routes
crates/lonk-cli/       # login, DPoP proofs, list/rm
packages/lonk-client/  # optional auth-header provider
web/                   # browser login flow
deploy/compose/        # NEW: compose.yml, lonk-realm.json, .env.example
```

### `lonkd-auth`

Library crate, no knowledge of links or SQLite. Dependencies: `rocket`
(guard only), `jsonwebtoken` (JWT + JWK), `sha2`, `base64`, `serde`,
`serde_json`, `ureq` (JWKS fetch), `x509-parser` or equivalent only if
needed for the proxy-header certificate path.

DPoP proof checking is implemented here on top of `jsonwebtoken` rather than
taking `dpop-verifier` (single maintainer, four major versions of API churn,
no audit found). The check is small and gets its own negative-test table.

Public surface:

- `AuthConfig { issuer, audience, jwks_url, public_url, roles_claim,
  mtls_cert_header, clock_skew }` with `AuthConfig::from_env() ->
  Option<AuthConfig>` (`None` = auth off) and a test constructor taking a
  static JWKS.
- `Principal { sub: String, client_id: String, roles: Vec<String> }` with
  `is_admin()`.
- `Authenticated(Principal)`: Rocket request guard. Fails with 401 and a
  `WWW-Authenticate` challenge. When auth is off the guard is not used;
  routes take `Option<Authenticated>` via a wrapper described below.
- `verify(req_parts, &AuthState) -> Result<Principal, AuthError>`: the pure
  function behind the guard, so every rule is unit-testable without Rocket.

### Verification rules

In order; the first failure rejects the request.

1. **Scheme.** `Authorization: DPoP <jwt>` or `Authorization: Bearer <jwt>`.
   `Bearer` is only valid for a certificate-bound token.
2. **Access token.** Signature against the issuer's JWKS, algorithm from an
   allowlist (`RS256`, `PS256`, `ES256`, `EdDSA`), `iss` equals the
   configured issuer, `aud` contains the configured audience, `exp`/`nbf`
   within `clock_skew` (default 30 s).
   JWKS is cached in memory and refetched on an unknown `kid`, at most once
   every 30 s.
3. **Binding.** The token must carry `cnf.jkt` or `cnf["x5t#S256"]`.
   No `cnf` means reject.
   - `cnf.jkt` (DPoP): exactly one `DPoP` header; proof `typ` is
     `dpop+jwt`; `alg` is asymmetric and allowlisted (`ES256`, `EdDSA`);
     header `jwk` is a public key; signature verifies under that `jwk`;
     `htm` equals the request method; `htu` equals `public_url` + request
     path (query and fragment ignored); `iat` within 60 s of now; `jti`
     unseen within that window (in-memory cache with TTL eviction); `ath`
     equals base64url(SHA-256(access token)); the RFC 7638 thumbprint of
     `jwk` equals `cnf.jkt`.
   - `cnf["x5t#S256"]` (mTLS): a client certificate is present and the
     base64url SHA-256 of its DER encoding equals the claim. The certificate
     comes from Rocket's `mtls` feature when `lonkd` terminates TLS itself,
     or from the header named by `LONK_MTLS_CERT_HEADER` when a trusted
     reverse proxy terminates TLS. The header is ignored unless that
     variable is set.
4. **Roles.** The claim named by `roles_claim` (default `roles`, an array of
   strings) must contain `lonk-user` or `lonk-admin`.

Result: `Principal` with `sub`, `client_id` (`azp`, falling back to
`client_id`), and roles.

## Server (`lonkd`)

### Configuration

| Variable | Meaning | Default |
| --- | --- | --- |
| `LONK_OIDC_ISSUER` | Expected `iss`; setting it turns auth on | unset (auth off) |
| `LONK_OIDC_AUDIENCE` | Required `aud` | `lonk-api` |
| `LONK_OIDC_JWKS_URL` | Where to fetch keys, when the issuer URL is not reachable from `lonkd` (e.g. inside compose) | discovered from the issuer |
| `LONK_PUBLIC_URL` | External base URL of `lonkd`, used for `htu`; **required when auth is on** | unset |
| `LONK_OIDC_ROLES_CLAIM` | Claim holding role names | `roles` |
| `LONK_OIDC_WEB_CLIENT_ID` | Client id advertised to the web UI | `lonk-web` |
| `LONK_OIDC_CLI_CLIENT_ID` | Client id advertised to the CLI | `lonk-cli` |
| `LONK_MTLS_CERT_HEADER` | Trusted proxy header carrying the client certificate | unset |

`rocket_app(db_path)` becomes `rocket_app(db_path, auth: Option<AuthConfig>)`.
Startup fails fast if the issuer is set but `LONK_PUBLIC_URL` is missing or
the JWKS cannot be fetched.

### Routes

| Route | Auth off | Auth on |
| --- | --- | --- |
| `POST /api/links` | open (as today) | `lonk-user`; stores owner |
| `GET /<id>/status` | open (as today) | owner of the link, or `lonk-admin` |
| `GET /api/links` (new) | 404 | caller's links; `?owner=<sub>` for `lonk-admin` |
| `DELETE /api/links/<id>` (new) | 404 | owner, or `lonk-admin`; `204` |
| `GET /<id>`, `GET /<id>/qr`, `POST /api/valid`, static assets | open | open |
| `GET /.well-known/oauth-protected-resource` (new) | 404 | open |

- 401 responses carry `WWW-Authenticate: DPoP error="…",
  resource_metadata="<public_url>/.well-known/oauth-protected-resource"`.
  A valid token without the needed role or ownership gets 403. `DELETE` and
  `/status` on someone else's link return 404, not 403, so slugs are not
  confirmed to non-owners.
- The metadata document follows RFC 9728: `resource`,
  `authorization_servers`, `dpop_bound_access_tokens_required: true`,
  `tls_client_certificate_bound_access_tokens: true`, plus two extension
  members `lonk_web_client_id` and `lonk_cli_client_id`. Clients configure
  themselves from the lonk base URL alone; a 404 here means auth is off.
- `GET /api/links` returns `[{id, url, created_at, headers}]`, newest first,
  `?limit` (default 100, max 500) and `?before=<created_at>` for paging.
  New wire type `LinkSummary` in `lonk-core::types`.

### Database

`links` gains `owner_sub TEXT` and `owner_client TEXT` (both nullable) and an
index on `owner_sub`. Migration on open, gated by `PRAGMA user_version`
(0 -> 1). Existing rows keep `NULL` owners: they keep redirecting, never
appear in a non-admin list, and only `lonk-admin` may delete or probe them.

## Keycloak, set up in tandem

`deploy/compose/`:

- `compose.yml`: `keycloak` (pinned 26.4+ image, `--import-realm`, realm file
  mounted read-only) and `lonkd` (the GHCR image) with the variables above
  filled in. `LONK_OIDC_JWKS_URL` points at the in-network Keycloak address
  while `LONK_OIDC_ISSUER` is the browser-visible one.
- `.env.example`: hostnames/ports and `KC_BOOTSTRAP_ADMIN_PASSWORD`. Compose
  refuses to start if the password is unset; no default password ships.
- `lonk-realm.json`: realm `lonk` with
  - roles `lonk-user`, `lonk-admin`;
  - client `lonk-web`: public, authorization code + PKCE, DPoP required,
    redirect URI and web origin from `LONK_PUBLIC_URL`;
  - client `lonk-cli`: public, device authorization grant, DPoP required;
  - no machine clients: those are created per machine by the script below;
  - a shared client scope adding the `lonk-api` audience and a flat `roles`
    claim from realm roles;
  - access-token lifespan 300 s; self-registration off.
- `add-machine.sh <name> <public-jwk-file>`: runs `kcadm` inside the
  Keycloak container to create a confidential client `<name>` with a
  service account, the Signed JWT authenticator with the given public key,
  "Require DPoP bound tokens" on, the shared client scope, and the
  `lonk-user` role on its service account. `--mtls <subject-dn>` creates the
  X.509-authenticated, certificate-bound variant instead. `rm-machine.sh
  <name>` disables the client.
- `compose.mtls.yml` (overlay): a TLS-terminating proxy that requests client
  certificates and forwards them to both services, with Keycloak's X.509
  lookup provider configured to match.

`docs/guide/auth.md` walks through: copy `.env.example`, `docker compose
up`, `lonk keygen`, `add-machine.sh`, `lonk login --client-id`, then the
interactive path (create a user, grant `lonk-user`, `lonk login`).
A production section covers HTTPS, `KC_HOSTNAME`, an external database and
pointing `lonkd` at an existing Keycloak or any other issuer that can emit
`cnf`-bound tokens with the audience and roles claim.

## CLI (`lonk`)

Machine clients (primary):

- `lonk keygen [--profile P]`: creates the profile's ES256 (P-256) key at
  `keys/<profile>.pem`, mode 0600, and prints the public JWK for
  `add-machine.sh`. The same key signs client assertions and DPoP proofs.
- `lonk login --client-id ID [--profile P]`: reads the protected-resource
  metadata from the profile's base URL, discovers the issuer, and stores the
  client id in the profile. Tokens are then fetched on demand with
  `client_credentials`, a `private_key_jwt` client assertion and a DPoP
  proof; there is no refresh token, the CLI simply requests a new access
  token when the cached one (`tokens/<profile>.json`, mode 0600) is within
  30 s of expiry.
- mTLS variant: `lonk login --client-id ID --cert C --key K` uses
  `client_credentials` with `tls_client_auth` and sends the certificate on
  API calls (certificate-bound token, `Authorization: Bearer`).
- Every authenticated request carries `Authorization: DPoP …` and a fresh
  proof. A 401 from a server the profile is not logged in to prints "this
  server requires login: run `lonk login`" and exits 2.
- `lonk logout`, `lonk list`, `lonk rm <id>`.

Interactive users (later phase):

- `lonk login` with no `--client-id` runs the device authorization grant
  against `lonk-cli` (prints the verification URL and code, polls), with a
  DPoP proof on token requests and a DPoP-bound refresh token.

New dependencies: `p256`, `sha2`, `base64`, `rand`. Flows are a handful of
form posts with `ureq`; the `oauth2` crate is not used because it has no
DPoP support.

## Client library and web UI

- `lonk-client` stays dependency-free. `createClient(baseUrl, { auth })`
  where `auth(method, url)` resolves to extra request headers; the library
  calls it for the routes that need it. Adds `listLinks`, `deleteLink`,
  `authMetadata`.
- `web/` fetches the metadata on load. If auth is on and there is no
  session, it shows a "Sign in" button: authorization code + PKCE against
  Keycloak with a non-extractable P-256 `CryptoKeyPair` kept in IndexedDB,
  so the key cannot be read by script. Tokens live in memory and
  `sessionStorage`. Uses `oauth4webapi` for the flow and DPoP proofs.
  The signed-in view adds the caller's links with a delete action.

## Testing

- `lonkd-auth` unit tests mint their own keys, tokens and proofs. Negative
  table: wrong `iss`/`aud`, expired, unknown `kid`, no `cnf`, wrong `htm`,
  wrong `htu`, stale `iat`, replayed `jti`, bad `ath`, thumbprint mismatch,
  symmetric or `none` proof `alg`, private key in proof `jwk`, missing or
  wrong client certificate, missing role.
- `lonkd/tests/api.rs`: existing tests run with auth off unchanged; a new
  module runs with a static test JWKS and covers each row of the routes
  table, the migration, and legacy-row handling.
- CLI tests against a stub issuer for device flow, refresh and proof shape.
- A live suite (same pattern as the existing `*_live.rs` tests) and a
  Playwright spec run against the compose stack: browser login, create,
  list, delete; CLI login via a pre-provisioned service account.

## Phasing

1. `lonkd-auth` with DPoP, `lonkd` routes, migration, metadata, compose
   stack, realm import and `add-machine.sh`, `docs/guide/auth.md`.
2. CLI for machine clients: `keygen`, `login --client-id`, proofs,
   `list`/`rm`.
3. mTLS: certificate binding in `lonkd-auth`, proxy overlay, CLI
   certificate login.
4. Interactive users: CLI device flow, `lonk-client` auth hook, web UI
   login.

Each phase is shippable; phases 1 and 2 together give working, revocable
machine access.

## To verify during planning

- Keycloak issues a `cnf["x5t#S256"]`-bound access token on
  `client_credentials` with the X.509 authenticator behind a proxy. Not yet
  tested; do this at the start of phase 3.
- Keycloak accepts DPoP proofs on the device authorization grant for a
  public client and binds the refresh token.
- The exact Keycloak X.509 lookup-provider options for a proxy-forwarded
  client certificate, and the header format each proxy emits.
- `oauth4webapi` covers code + PKCE + DPoP with a non-extractable key as
  expected.
- Rocket 0.5 `mtls` feature exposes the peer certificate DER for the
  thumbprint.

## Verified (2026-09-27, Keycloak 26.4 `start-dev`, throwaway container)

`client_credentials` with Signed JWT client authentication (ES256, key
registered as an inline JWKS) and a DPoP proof on the token request:

- Returns `token_type: DPoP` and an access token whose `cnf.jkt` equals the
  proof key's RFC 7638 thumbprint. Works with one key for both the client
  assertion and the proof, and with two separate keys.
- With "Require DPoP bound tokens" on, a request without a proof is refused
  (`invalid_request`, "DPoP proof is missing"). A client assertion signed by
  the wrong key is refused (`invalid_client`).
- No refresh token is issued; default access-token lifetime is 300 s.
- Out of the box the token has `aud: "account"`, roles only under
  `realm_access.roles`, `sub` set to the service account's UUID and the
  client name in `azp`/`client_id`. So the realm import's audience mapper
  and flat `roles` mapper are both required, and `owner_client` is the
  human-readable owner while `owner_sub` is the stable one.
- Client attributes used: `use.jwks.string`, `jwks.string`,
  `token.endpoint.auth.signing.alg`, `dpop.bound.access.tokens`, with
  `clientAuthenticatorType: client-jwt`.

## As built: phase 1 differences from the text above

- **Paging cursor.** `GET /api/links` takes `?before=<link id>`, not a
  `created_at` value: timestamps have one-second resolution and would skip
  rows that share a second.
- **Admin listing.** `?all=true` (admin only) lists every link including
  unowned ones, in addition to `?owner=<sub>`. Rows carry `owner_sub` and
  `owner_client`.
- **Mappers, not a shared client scope.** The audience and roles mappers
  are attached to each client directly (in `lonk-realm.json` and by
  `add-machine.sh`). Defining client scopes in a realm import risks
  replacing Keycloak's built-in ones.
- **Roles claim path.** `LONK_OIDC_ROLES_CLAIM` accepts a dotted path such
  as `realm_access.roles`, so an issuer without a flat roles mapper works.
- **Metadata.** The document also carries `lonk_audience`,
  `bearer_methods_supported` and `dpop_signing_alg_values_supported`, and
  does not advertise certificate-bound tokens until phase 3 adds them.
- **`AuthConfig`.** No `mtls_cert_header` yet; a token bound only to a
  certificate is refused with an explicit message.
- **Live test.** `deploy/compose/smoke-test.mjs` (Node, no dependencies)
  rather than a Rust `*_live.rs` test, so it can drive `add-machine.sh` and
  doubles as a reference client. Passed 28 checks against Keycloak 26.4,
  whose tokens are RS256-signed.
- **Key generation.** There is no `lonk keygen` until phase 2; the guide
  gives a Node one-liner.

## As built: phase 2 differences from the text above

- **Issuer pinned at login.** `lonk login` stores the discovered issuer in
  the profile next to the client id, so later runs do not re-read the
  server's metadata to decide where to send client assertions.
- **`login` verifies before recording.** It fetches a token first; a client
  the issuer refuses is not written to the profile.
- **Key id.** The public JWK's `kid` is the key's RFC 7638 thumbprint.
- **`keygen` is idempotent.** It prints the existing public key unless
  `--force` is given.
- **Stale tokens.** On a `401` with a cached token the CLI drops it,
  fetches a new one and retries once.
- **Nonces.** The CLI retries a token request once with the issuer's
  `DPoP-Nonce` if one is demanded.
- **`setup` ends a login** when it points the profile at a different server.
- **mTLS login** (`--cert`/`--key`) is phase 3, with the server side.
- **Verified** against Keycloak 26.4 through the compose stack: `keygen`,
  `add-machine.sh`, `login`, create, `list`, `status`, `rm`, and refusal of
  a new token after `rm-machine.sh`.

## As built: phase 3 differences from the text above

- **Proxy header only.** `lonkd` takes the client certificate from the
  header named by `LONK_MTLS_CERT_HEADER`. Terminating TLS in `lonkd`
  itself (Rocket's `mtls` feature) was not built: the shipped setup puts
  Caddy in front, and a second, untested path through the same check was
  not worth carrying.
- **Caddy, with Keycloak's `haproxy` lookup provider.** Caddy forwards the
  leaf certificate as base64 DER (`certificate_der_base64`), which is the
  format that provider reads. Flags:
  `--spi-x509cert-lookup--provider=haproxy` and
  `--spi-x509cert-lookup--haproxy--ssl-client-cert=SSL_CLIENT_CERT`.
- **Client matching.** `add-machine.sh <name> --mtls` registers a
  `client-x509` client matching subject `CN=<name>` exactly, with
  certificate-bound access tokens on. There is no `--mtls <subject-dn>`
  argument; `issue-client-cert.sh <name>` issues the matching certificate.
- **Both bindings.** A token carrying `cnf.jkt` and `cnf["x5t#S256"]` must
  pass both checks.
- **Metadata.** `tls_client_certificate_bound_access_tokens` is true, and
  `dpop_bound_access_tokens_required` false, exactly when the header is
  configured.
- **CLI.** `lonk setup --cacert` (trust a private CA for the profile) was
  added alongside `lonk login --cert --key`; without it the CLI could not
  reach a stack with a private CA at all.
- **Plain-HTTP ports are unpublished** by the overlay (`ports: !reset []`,
  needs Compose 2.24+), so the trusted header cannot be reached around
  Caddy.
- **Verified** on Keycloak 26.4 through Caddy: `smoke-test-mtls.mjs` (14
  checks), `smoke-test.mjs` over HTTPS (28 checks), and the CLI by hand for
  both a DPoP and a certificate login, including a wrong certificate and a
  certificate/key mismatch.

## As built: phase 4 differences from the text above

- **No `oauth4webapi`.** The web UI's sign-in is written directly on
  `fetch` and WebCrypto (`web/src/auth.ts`, `web/src/dpop.ts`, about 350
  lines). The `lonk-client` auth hook needs a DPoP proof for every API
  call, which the library does not expose on its own, so using it would
  have meant two proof implementations. The flow is a public client with
  PKCE and no use of the ID token beyond display, so the checks to get
  right are few: `state`, the `iss` response parameter, the discovery
  document's `issuer`, and `token_type: DPoP`. `web/` stays
  dependency-free at runtime.
- **`dpop_jkt`** is sent on the authorization request, binding the code to
  the page's key as well as the tokens.
- **Sign-out** ends the Keycloak session too (`end_session_endpoint` with
  `id_token_hint`), which needed `post.logout.redirect.uris` on `lonk-web`
  in the realm import. A realm imported before this change needs that
  attribute added by hand (client `lonk-web`, valid post logout redirect
  URIs: `+`).
- **CLI refresh tokens are offline tokens.** `lonk login` asks for
  `offline_access`, so the login outlives the browser session it was
  confirmed in. The refresh token sits in `tokens/<profile>.json` (0600)
  and is useless without the profile's key. `lonk logout` does not revoke
  it at the issuer.
- **`add-user.sh` and `rm-user.sh`** were added; the text above only
  described doing this in the admin console.
- **Vite dev server.** Sign-in redirects to the page's own origin, which
  must be a registered redirect URI; the realm registers
  `LONK_PUBLIC_URL` only, so sign-in does not work from `npm run dev`
  without adding the dev origin to `lonk-web`.
- **Verified** on Keycloak 26.4 (`e2e/tests/auth.spec.ts`): first sign-in
  with a temporary password, create, list, reload, token renewal, delete
  and sign-out in the browser; `lonk login` confirmed in the browser, then
  create, list, delete, token renewal, and refusal after `rm-user.sh`.
  Both open questions from "To verify during planning" hold: Keycloak
  accepts DPoP proofs on the device grant for a public client and binds
  the refresh token. Not run: the browser sign-in through the Caddy
  overlay.
