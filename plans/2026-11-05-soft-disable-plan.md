# Plan: soft disable

Date: 2026-11-05

Number 3 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- Schema: `disabled_at INTEGER`, `disabled_by TEXT`.
- Routes: `POST /api/links/<id>/disable` and `/enable`; owner or admin; both idempotent.
- A disabled link answers `GET /<id>` and `/qr` with 404 "no such link", the same as an expired one, so outsiders learn nothing.
- `/status` and API lookups report `"disabled": true` to the owner, admins and readers.
- Disabling changes no link content, so the immutability rule holds. Expiry keeps running while disabled.
- Pointers are copies, so disabling a link does not disable its pointers, and a disabled pointer still counts as live against `max_live_pointers` (otherwise toggling would dodge the limit).
- Admins can still create a pointer to a disabled link, as they can for an expired one.
- CLI: `lonk disable <id>`, `lonk enable <id>`. Web UI: a toggle in Details.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- should an owner be able to re-enable a link an admin disabled? My default is no: only an admin undoes an admin's disable.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
