# Plan: webhooks

Date: 2026-11-05

Number 7 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- One operator-set target: `LONK_WEBHOOK_URL` and `LONK_WEBHOOK_SECRET`. No per-link or per-user targets, which would let users make the server call arbitrary addresses.
- Events: `link.created`, `link.deleted`, `link.disabled`, `link.enabled`, `pointer.created`, `link.expired`, `link.purged`.
- Schema: `webhook_outbox(id, event, body, attempts, next_try_at)`, written in the same transaction as the change; a background task delivers and deletes on 2xx.
- Retries with backoff for 24 hours, then the row is dropped and logged.
- Signed with HMAC-SHA256 over `timestamp.body`, sent in `Lonk-Signature` with the timestamp, so receivers can reject replays.
- Body: event, time, link id, owner, expiry, `points_to`. Never the URL's custom headers.
- `link.expired` is found by the hourly timer, so it can be up to an hour late; the guide says so.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- include link metadata in the body? It is the natural thing for a backend consumer, but it sends reader-gated data to another host. My default is off, with `LONK_WEBHOOK_METADATA=1` to turn it on.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
