# Plan: quotas and rate limits

Date: 2026-11-05

Number 5 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- Quota: `LONK_MAX_LINKS_PER_OWNER` caps unexpired links per owner (`owner_sub`, else `owner_client`). Over the cap, create returns 409 with a clear message.
- Rate: `LONK_CREATE_RATE` (for example `30/min`) as an in-memory token bucket per owner on `POST /api/links`, the pointer route and bulk create. Over the rate returns 429 with `Retry-After`.
- Admins are exempt from both. Both unset by default, so nothing changes for existing installs.
- Buckets reset on restart; acceptable for one process.
- With auth off the only key is the client address, which is wrong behind Caddy unless we trust a forwarded header. Plan: rate limiting applies only with auth on, and the guide says to limit at the proxy otherwise.
- `GET /api/whoami` gains `"quota": {"used": n, "max": n}` so the CLI and web UI can show it.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- should redirects be rate limited too? My default is no; that belongs at the proxy.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
