# Link pointers

Status: built on branch `feat/link-pointers` (stacked on
`feat/link-metadata`).

## Goal

An admin can create a new link that points to an existing one, for
example to "refresh" a link that has expired. Only admins can create
pointers. Whether a link may be pointed to is set when that link is
created and cannot be changed.

## Decisions (asked and answered)

1. **Direction.** The pointer is a new short URL. The old short URL is not
   revived; an expired link stays expired.
2. **What a pointer carries.** Everything from the old link except its
   expiry: destination, response headers, `ref` setting, metadata. Its
   slug, owner (the admin) and expiry are its own.
3. **Targets and lifetime.** Live or expired links can be pointed at. The
   pointer is a copy taken at creation, so deleting the old link does not
   break it. A pointer to a pointer resolves to the original.
4. **Default for "can be pointed to".** A server setting, with a
   per-profile default in the CLI and a per-link choice.

## Design

- **The setting.** `POST /api/links` takes an optional boolean
  `pointable`. Absent, the server's `LONK_POINTABLE_DEFAULT` (default
  `false`) applies. Stored in `links.pointable` (schema version 4) and
  never updated. Rows from before the migration are not pointable.
  Responses carry `"pointable": true` when it is.
- **Creating a pointer.** `POST /api/links/<id>/pointers` with
  `{"expires_in": <seconds>}` (optional). Returns `201` and the same body
  as link creation, plus `points_to`.
  - Not an admin: `403`, decided before the link is looked at, so the
    answer does not reveal whether the slug exists.
  - Unknown slug: `404`. Not pointable: `409`.
  - Auth off: `404`. There are no admins.
- **Storage.** One `INSERT ... SELECT` copies `url`, `headers`,
  `metadata`, `ref_param` and `pointable` from the target row, with
  `points_to = COALESCE(target.points_to, target.id)`. The redirect path
  is unchanged: a pointer is an ordinary row, so following it costs what
  following any link costs, and there are no chains to walk or cycles to
  guard against.
- **Clients.** CLI: `--pointable` / `--no-pointable` when shortening,
  `lonk setup --pointable yes|no|server` for the profile default,
  `lonk point <link> [--expires D]`. `lonk-client`: `pointable` on create,
  `createPointer(id, {expires_in})`. Web UI: the admin's Details view
  shows whether a link allows pointers and has a **Create pointer** button
  with an expiry choice.

## Choices made without asking

- **A pointer is itself pointable** (it inherits the flag, which must be
  true for it to exist). That is what lets a link be refreshed more than
  once after the original is gone.
- **`points_to` is informational.** It can name a deleted link. Nothing
  reads it to resolve anything.
- **`ref` appends the pointer's own slug**, and looking the pointer up
  returns the copied metadata, so a consuming service sees a pointer as
  it would any link.
- **The old link's owner has no rights over the pointer.** It is the
  admin's link: not in the owner's list, not theirs to delete.
- **The CLI applies the profile's default expiry to `lonk point`**, as it
  does to a new link.
- **`pointable` is accepted with auth off** and stored, though nothing can
  use it there. One request body works against any server.

## Security notes

- A pointer brings an expired destination back under a new slug. That is
  the feature, and it is why it needs both the admin role and the
  creator's consent, with the default off. A creator who needs an expiry
  to be final leaves `pointable` off.
- Admins could already read every link's metadata, so copying it into a
  link the admin owns discloses nothing new. A `lonk-reader` can read the
  copy as it could read the original while that was live. This does
  extend how long that metadata is readable: past the original's expiry,
  for as long as the pointer lives.
- The consent flag cannot be changed after creation, by anyone, through
  any route: there is no update route for links at all.
- Custom response headers (for example `Set-Cookie`) are copied too and
  will be sent again from the new slug.
- Deleting the original does not delete pointers to it. An owner who
  wants a destination gone has to ask an admin to remove the pointers;
  `points_to` in `GET /api/links?all=true` shows which they are.

## Testing

`cargo test --workspace` covers: the copy and its independence from the
target (database level); admin-only, consent, 403/404/409, auth off,
server default and opt-out, pointer of a pointer, expiry of its own (API
level); the CLI flags, profile default and `lonk point` against a live
server. The Compose smoke test and the browser role test cover pointers
against Keycloak.
