# Plan: visit counts

Date: 2026-11-05

Number 1 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- Schema: `visits INTEGER NOT NULL DEFAULT 0` and `last_visited_at INTEGER` on `links`.
- Counted only in `follow_link` (`GET /<id>`), in the same lock as the lookup: one `UPDATE … RETURNING` replaces the `SELECT`.
- Not counted: `/status`, `/qr`, any `/api` route, expired or missing links.
- Each pointer counts its own visits. Admin lookup of a pointable link also gets a family total.
- Returned as `"visits": {"count": n, "last": "<time>"}` on `GET /api/links/<id>` and in list rows, to the owner and admins only.
- Nothing about the visitor is stored (no IP, user agent or referrer).
- Cost: every redirect becomes a write on the single connection. Fine at current scale; noted against the connection-pool plan.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- should `lonk-reader` see counts? My default is no.
- `HEAD` requests (link previewers) count as visits unless we exclude them. My default is to exclude them.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
