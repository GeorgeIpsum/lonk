# A maximum number of pointers per link

Status: design only, not built. Extends
`2026-12-28-link-pointers-design.md`.

## Goal

The creator of a link can bound how many pointers it may have. Today a
pointable link can be pointed at any number of times; `pointable` is a
yes or no.

## Design

- **The setting.** `POST /api/links` takes an optional `max_pointers`.
  - A whole number from 1 to 10000: at most that many pointers.
  - `null`: no limit, stated explicitly.
  - Absent: the server's `LONK_MAX_POINTERS_DEFAULT` applies (unset by
    default, meaning no limit).
  - Like `pointable`, the value is resolved when the link is created,
    stored, and never changed. A later change to the server default does
    not touch existing links.
  - `max_pointers` on a link that is not pointable is a `400`, and so is
    `0`: "no pointers" is already spelled `"pointable": false`, and two
    spellings of it would drift apart.
- **What is counted.** Pointers that exist and have not expired, across
  the whole family: every row whose `points_to` is the original's slug.
  A pointer made from a pointer counts against the same limit, because
  it records the original, not the pointer it was made from. The
  original itself is not counted.
- **Inheritance.** A pointer copies `max_pointers` with the rest of the
  row. The limit therefore survives the original's deletion, and it does
  not matter which member of the family an admin points at.
- **Enforcement.** In the same `INSERT ... SELECT` that makes the
  pointer, with the count as a condition:

  ```sql
  INSERT INTO links (...)
  SELECT ... FROM links t
  WHERE t.id = :target AND t.pointable
    AND (t.max_pointers IS NULL OR
         (SELECT COUNT(*) FROM links p
          WHERE p.points_to = COALESCE(t.points_to, t.id)
            AND (p.expires_at IS NULL OR p.expires_at > :now))
         < t.max_pointers)
  ```

  SQLite has one writer at a time, so two admins racing for the last
  slot cannot both get it. No counter is stored, so nothing can fall out
  of step with the rows.
- **Refusal.** `409` with `"this link has reached its pointer limit"`.
  The order of checks stays as it is: `403` for a non-admin before the
  link is looked at, then `404`, then `409` not pointable, then `409`
  limit reached. Only admins ever see the limit refusal.
- **Schema (version 5).** `ALTER TABLE links ADD COLUMN max_pointers
  INTEGER` (NULL = no limit, which is what every existing row gets) and
  `CREATE INDEX links_points_to ON links(points_to)` so the count does
  not scan the table.
- **Responses.** `max_pointers` appears on create, list and lookup when
  it is set. `GET /api/links/<id>` adds `pointers` (the current count)
  for an admin on a pointable link, so a client can show "2 of 3"
  without listing everything.
- **Clients.**
  - CLI: `--max-pointers N` when shortening (implies `--pointable`),
    `lonk setup --max-pointers N|none|server` for the profile default.
    `lonk point` prints the server's refusal as it does the others.
  - `lonk-client`: `max_pointers?: number | null` on create;
    `pointers?: number` on `LinkDetail`.
  - Web UI: the admin's Details view shows "Pointers: 2 of 3" and
    disables **Create pointer** at the limit.
  - Compose: `LONK_MAX_POINTERS_DEFAULT` passed through `compose.yml`
    and `.env.example`.

## Decisions to confirm

1. **Live pointers or pointers ever made.** The design counts pointers
   that exist and have not expired, so a slot comes back when a pointer
   expires or an admin deletes it. With a limit of 1, a link can be
   refreshed again each time its one pointer lapses, without end.
   The alternative is a lifetime count: a limit of 3 means three
   refreshes and then the destination is gone for good. That gives the
   creator a stronger promise (it bounds how long an expiry can be
   outlived) but needs a stored counter that is copied through the
   family and incremented on every member, and it cannot be undone if an
   admin makes a pointer by mistake.
   Recommendation: live count, as designed. Choose lifetime if the limit
   is meant as a guarantee to the creator and not as a cap on clutter.
2. **A hard ceiling set by the server.** Not included. With one, an
   operator could refuse `null` or large values. Without one, the
   operator sets only the default.
3. **The range.** 1 to 10000 is arbitrary; the upper bound exists to
   keep the value a sane integer.

## Security notes

- The limit is the creator's, and like `pointable` no route can change
  it afterwards, for anyone.
- Under the live count an admin can free a slot by deleting a pointer.
  The limit bounds how many short URLs reach the destination at once,
  not how long the destination can be kept alive. Decision 1 is where
  that changes.
- `pointers` is returned to admins only. Owners and readers learn the
  limit but not how much of it is used; the count would otherwise tell
  an owner about links that are not theirs.
- A limit does not change what a pointer discloses: the notes in the
  pointers design about metadata and copied headers still apply to each
  one.

## Testing

- Database: the limit holds at N and N+1; an expired pointer and a
  deleted pointer each free a slot; a pointer of a pointer counts
  against the original's limit; the limit holds after the original is
  deleted; NULL means no limit.
- API: `400` for `0`, a negative, a fraction, above the range, and for
  `max_pointers` without `pointable`; server default applied and
  overridden by `null`; `409` with the limit message; `pointers` shown
  to admins only.
- CLI: `--max-pointers`, the profile default, refusal message from
  `lonk point`, and the error against a server too old to return the
  field.
- Smoke test and browser role test: one limit case each.
