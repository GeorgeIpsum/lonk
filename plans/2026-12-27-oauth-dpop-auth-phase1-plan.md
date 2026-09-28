# Phase 1 plan: lonkd as a DPoP resource server, with Keycloak alongside

Implements phase 1 of `plans/2026-12-27-oauth-dpop-auth-design.md`.
On approval this plan is saved as `plans/2026-12-27-oauth-dpop-auth-phase1-plan.md`.

## Scope

- In: `lonkd-auth` crate (DPoP only), `lonkd` routes and migration, compose stack, docs.
- Out: CLI login, `lonk-client` and web UI changes, mTLS binding (phases 2 to 4).
- Known gap until phase 2: with auth on, the bundled CLI and web UI cannot create links.
- Auth stays off unless `LONK_OIDC_ISSUER` is set, so existing behavior and tests are untouched.

## Ground rules

- Branch `feat/oauth-dpop-auth` off `main`; first commit is the design spec.
- One commit per task, tests first, each dated three months back as you asked.
- `cargo fmt`, `cargo clippy` and `cargo test --workspace` pass after every task.

## Tasks

### A. `crates/lonkd-auth`

1. Scaffold the crate and add it to the workspace (`jsonwebtoken`, `sha2`, `base64`, `serde`, `ureq`, `rocket`).
2. Test helpers behind a `test-util` feature: generate keys, mint access tokens and DPoP proofs.
3. Key set: static JWKS for tests; fetched JWKS with cache, refetch on unknown `kid` at most every 30 s.
4. Access-token check: algorithm allowlist, `iss`, `aud`, `exp`/`nbf` with 30 s skew, `cnf` required.
5. DPoP proof check: `typ`, asymmetric `alg`, public `jwk`, signature, `htm`, `htu`, `iat` window, `ath`, thumbprint equals `cnf.jkt`.
6. Replay cache: in-memory `jti` set with TTL eviction; a repeated `jti` is rejected.
7. Roles claim to `Principal { sub, client_id, roles }`; require `lonk-user` or `lonk-admin`.
8. `verify()` as one pure function, with the full negative-test table from the spec.
9. `AuthConfig::from_env()` and the Rocket guard; 401 carries the `WWW-Authenticate: DPoP` challenge.
10. A token bound only to a certificate is rejected with a clear "mTLS not enabled" error for now.

### B. `lonk-core` and `lonkd`

11. `LinkSummary` wire type in `lonk-core::types`.
12. Migration gated by `PRAGMA user_version`: `owner_sub`, `owner_client`, index; test against a pre-migration database.
13. Db methods: insert with owner, list by owner with paging, delete, fetch owner.
14. `rocket_app(db_path, auth)`; fail fast if the issuer is set without `LONK_PUBLIC_URL` or the JWKS is unreachable.
15. `POST /api/links` requires a principal when auth is on and stores the owner.
16. `GET /<id>/status` restricted to owner or admin; non-owners get 404.
17. New `GET /api/links` (own links; `?owner=` for admin) and `DELETE /api/links/<id>`; both 404 when auth is off.
18. `GET /.well-known/oauth-protected-resource`; 404 when auth is off.
19. Startup warning when auth is off and the bind address is not loopback.
20. API tests: existing suite unchanged with auth off; new auth-on module covering every row of the spec's routes table and legacy unowned links.

### C. Keycloak in tandem (`deploy/compose/`)

21. `lonk-realm.json`: realm, the two roles, `lonk-web` and `lonk-cli` clients, shared scope with the `lonk-api` audience and flat `roles` mappers, 300 s token lifetime.
22. `compose.yml` and `.env.example`; compose refuses to start without an admin password.
23. `add-machine.sh` and `rm-machine.sh` using `kcadm` inside the Keycloak container.
24. Live test, ignored by default: bring the stack up, register a machine, mint a DPoP token, then create, list, probe and delete a link; confirm an unbound or replayed request is refused.

### D. Docs

25. New `docs/guide/auth.md`; update `server.md` (variables, routes), `deployment.md`, `README.md`.
26. Trim the auth bullet from `plans/future/untrusted-multi-user-hardening.md`; mark the spec approved.

## Done when

- The full workspace test suite passes with auth off and on.
- The live test passes against the compose stack on Keycloak 26.4.
- A fresh checkout reaches a working authenticated `POST /api/links` by following `docs/guide/auth.md` alone.

## Open points for your review

- `/status` returning 404 (not 403) to non-owners.
- Disabling list and delete entirely when auth is off.
- Shipping phase 1 before the CLI can log in, versus holding it until phase 2 is ready.
