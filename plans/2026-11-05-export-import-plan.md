# Plan: export and import

Date: 2026-11-05

Number 9 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- Operator commands on the server binary, run against the database file: `lonkd export > links.ndjson` and `lonkd import links.ndjson`.
- Server-side on purpose: the file holds every owner's URLs, headers and metadata, so it should need access to the host, not just an admin token.
- Format: first line is a header (`format`, schema version, time); then one JSON object per link with every column, then `pointer_families` rows.
- Import keeps ids, owners, creation and expiry times, visit counts and disabled state. It runs in one transaction and migrates the target first.
- Conflicts on an existing id: `--on-conflict fail|skip`, default `fail`. No overwrite, since links are immutable.
- Import refuses a file from a newer schema version.
- Audit rows and the webhook outbox are not exported.
- The guide's backup section says when to use this and when a plain SQLite file copy is enough.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- also an admin API route for export? My default is no, for the reason above.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
