# Plan: expiry cleanup

Date: 2026-11-05

Number 6 of nine planned additions, built in this order: visit-counts, custom-slugs, soft-disable, audit-log, quotas-and-rate-limits, expiry-cleanup, webhooks, bulk-create, export-import.
Each is its own branch and pull request, and each schema change takes the next `PRAGMA user_version`.

## Design

- `LONK_PURGE_EXPIRED_AFTER` (for example `30d`); unset means never purge, as today.
- A background task runs hourly and deletes links whose `expires_at` is older than that, in batches of 500, through the existing `delete` path so family rows are handled the same way.
- A purged original does not affect its pointers (they are copies). The family row stays while any member exists, so limits and "slug not reissued" still hold.
- Once a whole family is gone its slugs can be issued again, same as manual deletion today.
- Each batch writes one `link.purge` audit row with the count.
- Also `lonkd purge --dry-run` to print what would go, for a first run on an old database.

## Decisions taken by default

These were open when the plan was approved; the stated default is what gets built.

- purge disabled links after the same period? My default is no; disabling is meant to keep the record.

## Also updated

- `lonk-client` types, the web UI where the feature shows, `docs/guide/`, the README.
- `deploy/compose/smoke-test.mjs` and tests in `crates/lonkd/tests/`.
