# Limits on the number of pointers per link

Status: built on branch `feat/pointer-limits` (stacked on
`feat/link-pointers`). Extends `2026-12-28-link-pointers-design.md`.
Differences from the design are under [As built](#as-built).

## Goal

The creator of a link can bound its pointers in two independent ways:

- **Live limit:** how many pointers may be live at once.
- **Total limit:** how many pointers may ever be made, live or not.

Today a pointable link can be pointed at any number of times;
`pointable` is a yes or no.

## Decisions (asked and answered)

1. Both limits exist, and a link can carry either, both or neither.
2. The largest value either limit can take is 65535 (it fits an
   unsigned 16-bit integer, `u16` in the server and CLI).

## Design

- **The settings.** `POST /api/links` takes two optional fields,
  `max_live_pointers` and `max_total_pointers`. Each is:
  - a whole number from 1 to 65535; or
  - `null`: no limit, stated explicitly; or
  - absent: the server's default applies
    (`LONK_MAX_LIVE_POINTERS_DEFAULT`, `LONK_MAX_TOTAL_POINTERS_DEFAULT`;
    both unset by default, meaning no limit).

  Like `pointable`, each value is resolved when the link is created,
  stored, and never changed. A later change to a server default does not
  touch existing links.
  - Either field on a link that is not pointable is a `400`, and so is
    `0`: "no pointers" is already spelled `"pointable": false`.
  - A live limit above the total limit is accepted. It is redundant, not
    wrong, and refusing it would make a per-link value clash with a
    server default the caller never saw. The tighter limit wins.
- **The family.** Both limits apply to the whole family: the original
  and every pointer whose `points_to` is the original's slug. A pointer
  made from a pointer records the original, so it counts against the
  same limits. A pointer copies both limits with the rest of the row, so
  they survive the original's deletion and it does not matter which
  member an admin points at.
- **Live count.** Counted from the rows when a pointer is made: rows in
  the family that exist and have not expired. The original is not
  counted. A slot comes back when a pointer expires or is deleted.
- **Total count.** Rows cannot be counted, because deleted pointers are
  gone. A new table holds one counter per family:

  ```sql
  CREATE TABLE pointer_families (
    root TEXT PRIMARY KEY,   -- the original's slug
    made INTEGER NOT NULL    -- pointers ever made
  );
  ```

  The counter is kept for every family, limited or not, so the number is
  always there to report. It only goes up: expiry and deletion do not
  give a slot back, and there is no route to reset it.
- **Enforcement.** One transaction per pointer:
  1. Read the target row (pointable, both limits, root slug).
  2. Refuse if `made >= max_total_pointers`.
  3. Refuse if the live count `>= max_live_pointers`.
  4. Insert the pointer and add one to `made` (creating the family row
     at 1 if it is the first).

  SQLite has one writer at a time and the transaction is opened for
  writing (`BEGIN IMMEDIATE`), so two admins racing for the last slot
  cannot both get it. A refused request does not use up a total slot.
- **Refusals.** Both are `409`, told apart by the message:
  `"this link has reached its limit of live pointers"` and
  `"this link has reached its limit of pointers"`. The total limit is
  checked first, since it is the one that cannot be waited out. The
  order of the earlier checks stays: `403` for a non-admin before the
  link is looked at, then `404`, then `409` not pointable. Only admins
  ever see a limit refusal.
- **Schema (version 5).**
  - `ALTER TABLE links ADD COLUMN max_live_pointers INTEGER` and
    `max_total_pointers INTEGER` (NULL = no limit, which is what every
    existing row gets).
  - `CREATE INDEX links_points_to ON links(points_to, expires_at)`, so
    the live count reads the index alone.
  - `pointer_families`, filled from the pointers that exist at migration
    time. Pointers deleted before the migration are not counted; there
    is no record of them.
- **Slug reuse.** A new link must not be given a slug that has a family
  row, or it would inherit a dead family's counter and its pointers'
  `points_to`. The slug generator already retries on a collision; a
  family row counts as one. The family row is removed when the last
  member of the family (original and pointers) is deleted, which is the
  point at which nothing is left to point at.
- **Responses.** `max_live_pointers` and `max_total_pointers` appear on
  create, list and lookup when set. `GET /api/links/<id>` adds
  `"pointers": {"live": 2, "total": 5}` for an admin on a pointable
  link.
- **Clients.**
  - CLI: `--max-live-pointers N` and `--max-total-pointers N` when
    shortening (each implies `--pointable`); `lonk setup
    --max-live-pointers N|none|server` and the same for total, for the
    profile defaults. `lonk point` prints the server's refusal.
  - `lonk-client`: both fields as `number | null` on create;
    `pointers?: {live: number, total: number}` on `LinkDetail`.
  - Web UI: the admin's Details view shows "Pointers: 2 live of 3, 5
    made of 10" and disables **Create pointer** at either limit, saying
    which.
  - Compose: both server defaults passed through `compose.yml` and
    `.env.example`.

## Cost of many pointers

There are no chains. A pointer is a full copy of the row, and a pointer
made from a pointer records the original's slug, not the pointer's. Any
number of pointers "each pointing to the previous" are that many
ordinary rows that all name the same original.

- **Following a link:** one primary-key lookup, the same for the first
  pointer and the last. The redirect never reads `points_to`.
- **Making a pointer:** the live count walks the family's index entries,
  at most 65535 of them, without touching the rows. That should be
  around a millisecond or less (not measured), and it happens only on an admin's request. The total
  check is one row.
- **Listing:** paged already; family size does not change a page's cost.
- **Storage:** this is the real cost. Every pointer carries its own copy
  of the metadata and headers. At the default 16 KiB metadata cap, a
  full family of 65535 is up to about 1 GiB; at the 512 KiB ceiling it
  is up to about 32 GiB. Expired pointers keep their rows until deleted.

So 65535 is safe for speed, and the bound that matters is disk. Sharing
one copy of the metadata across a family would remove that cost but
would undo "the pointer survives the original's deletion" unless the
shared copy is reference-counted; not proposed here.

## Decisions to confirm

1. **Whether `null` (no limit) stays.** The design keeps it, and keeps
   "no limit" as what links get when the server sets no default, so
   links made before this feature and servers that do not configure it
   behave as they do today. If 65535 is meant as a ceiling on every
   family, `null` goes away, absent means 65535, and existing pointable
   links get 65535 for both limits in the migration.

## Security notes

- The limits are the creator's, and like `pointable` no route can change
  them afterwards, for anyone.
- The live limit bounds how many short URLs reach the destination at
  once. An admin can free a slot by deleting a pointer, so on its own it
  does not bound how long a destination can be kept alive.
- The total limit does: after N pointers the destination cannot be
  brought back again by anyone. A creator who wants an expiry to be
  outlived at most N times sets it.
- The total counter cannot be lowered through the API. An admin who
  makes a pointer by mistake has spent a slot.
- `pointers` is returned to admins only. Owners and readers learn the
  limits but not how much is used; the counts would otherwise tell an
  owner about links that are not theirs.
- A limit does not change what a pointer discloses: the notes in the
  pointers design about metadata and copied headers still apply to each
  one.

## As built

- **`null` stays** (decided): no limit, stated explicitly. Absent with no
  server default is also no limit.
- **Wrongly typed values are `422`, not `400`.** A number outside 1 to
  65535 gets `400` and a message naming the range. A fraction, a string
  or a boolean fails when the body is parsed, as any wrongly typed member
  does, and gets the server's usual `422`.
- **`null` on a link that is not pointable is accepted** and stores
  nothing; only a number there is refused.
- **Server defaults are skipped for a link that is not pointable**, so
  setting them does not make every plain link's creation fail.
- **CLI profile limits** are stored as text (`"3"` or `"none"`) and sent
  only with a link the command itself makes pointable (a flag, or the
  profile's `--pointable yes`). With the profile on `--pointable server`
  the CLI cannot know whether the link will be pointable, so it leaves
  the limits to the server too.
- **`--max-live-pointers none` does not imply `--pointable`**; a number
  does.
- **The web UI** shows "1 live of 3, 2 made (no limit)" and replaces the
  **Create pointer** button with the reason at a limit. The server still
  decides.
- **Enforcement** is a transaction with the checks as separate
  statements, not one `INSERT ... SELECT` with the count in its `WHERE`,
  so that each refusal can say which limit it was.

## Testing

- Database: each limit holds at N and N+1; an expired pointer and a
  deleted pointer each free a live slot and neither frees a total slot;
  a pointer of a pointer counts against the original's limits; both
  limits hold after the original is deleted; NULL means no limit; a
  refused request leaves `made` unchanged; the migration fills
  `pointer_families` from existing pointers; a slug with a family row is
  not reissued, and the family row goes with the last member.
- API: `400` for `0`, a negative, a fraction, above the range, and for
  either field without `pointable`; server defaults applied and
  overridden by `null`; the two `409` messages, total first; live above
  total accepted; `pointers` shown to admins only.
- CLI: both flags, both profile defaults, refusal messages from
  `lonk point`, and the error against a server too old to return the
  fields.
- Smoke test and browser role test: one case per limit.
