# Plan: custom slugs

Date: 2026-11-05

Number 2 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- `POST /api/links` and `POST /api/links/<id>/pointers` accept an optional `slug`.
- Rules: 3 to 64 characters of `A-Z a-z 0-9 - _`; no dots, so a slug can never shadow a web asset file.
- Reserved list rejected with 400: `api`, `assets`, `index`, `qr`, `status`, anything starting with `.`.
- Taken slug, or one with a `pointer_families` row, returns 409. Same `INSERT OR IGNORE … WHERE NOT EXISTS` path as today, without the retry loop.
- Who may choose: `LONK_CUSTOM_SLUGS=off|admin|user`, default `admin`. With auth off, `off` or anyone.
- CLI: `lonk --slug NAME <url>`. Web UI: optional field, shown only to roles allowed to use it.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- case-sensitive slugs (as generated ids are) or case-insensitive uniqueness? My default is case-sensitive, to match existing ids.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
