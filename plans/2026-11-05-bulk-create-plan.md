# Plan: bulk create

Date: 2026-11-05

Number 8 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- `POST /api/links/bulk` with `{"links": [<same object as single create>, …]}`, at most `LONK_BULK_MAX` items (default 100); more returns 413.
- Not all-or-nothing: the response is an array in input order, each entry either the created link or `{"error": …, "status": n}`. The call itself returns 200.
- Same auth, validation, defaults, quota and rate accounting as single create, applied per item, inside one transaction for speed.
- CLI: `lonk --batch FILE` (or `-` for stdin), one URL per line, command-line flags apply to every line; prints `url<TAB>short` and exits non-zero if any line failed.
- Against an older server (404 on the route) the CLI falls back to single creates.
- Client: `createLinks()`. No web UI in the first version.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- all-or-nothing as an option (`"atomic": true`)? My default is to leave it out until someone needs it.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
