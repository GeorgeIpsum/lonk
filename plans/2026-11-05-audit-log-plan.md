# Plan: audit log

Date: 2026-11-05

Number 4 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- Schema: `audit(id INTEGER PRIMARY KEY, at INTEGER, actor_sub TEXT, actor_client TEXT, action TEXT, link_id TEXT, detail TEXT)`.
- Written in the same transaction as the change it records.
- Actions: `link.create`, `link.delete`, `link.disable`, `link.enable`, `pointer.create`, later `link.purge` and `export`/`import`.
- `detail` holds small facts only (for example the pointed-to id, or "deleted another owner's link"). Never the URL, headers or metadata.
- `GET /api/audit?link=&actor=&action=&before=&limit=`, admin only, newest first, same paging as the link list.
- Retention: `LONK_AUDIT_RETENTION_DAYS`, unset keeps everything; trimmed by the background timer.
- With auth off there is no actor, so nothing is recorded and the route returns 404.
- CLI: `lonk audit [--link ID]`. Web UI: admin-only page, plain table.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
