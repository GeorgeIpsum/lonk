# Link expiry

Status: built on `feat/link-expiry` (stacked on `feat/oauth-dpop-auth`).

## Goal

A link may be given a lifetime when it is created. After that it stops
redirecting. Expiry is optional everywhere, and the base default is no
expiry. A CLI profile can carry a default lifetime for the links made with
it.

## Decisions

- **Set at creation only.** `POST /api/links` takes an optional
  `expires_in` in seconds, 1 to 315360000 (ten years). Relative, so client
  clock skew cannot matter. There is no way to change or remove an expiry
  afterwards; delete the link and make another.
- **Stored as an absolute time.** Schema version 2 adds
  `links.expires_at INTEGER` (unix seconds, `NULL` = never). Existing rows
  are `NULL`, so nothing that exists today starts expiring.
- **Expired means 404.** `GET /<id>`, `/<id>/qr` and `/<id>/status` answer
  exactly as for an unknown slug. 410 was considered; 404 was chosen so an
  expired link reveals nothing, the same rule the auth work uses for links
  the caller may not manage.
- **Rows are kept.** An expired row stays until its owner or an admin
  deletes it. That keeps the slug from ever being handed to a different
  destination, and lets the owner see what lapsed. Consequence: the table
  does not shrink on its own. A purge job is left out until someone needs
  it. With auth off there is no delete route, so expired rows there stay
  for good.
- **Listing.** `GET /api/links` includes expired links, with `expires_at`
  and `"expired": true`. `expires_at` uses the same UTC
  `YYYY-MM-DD HH:MM:SS` form as `created_at`.
- **No server-side default or cap** beyond the ten-year bound. A request
  without `expires_in` makes a permanent link.
- **CLI.** `lonk --expires <duration>` (`s`, `m`, `h`, `d`, `w`; a unit is
  required) or `--expires never`. `lonk setup --expires <duration|never>`
  stores a per-profile default as the string the user typed
  (`expires = "30d"` in `config.toml`); it works on an existing profile
  without repeating the URL and survives pointing the profile at another
  server. Order: flag, then profile default, then no expiry. `lonk list`
  gains an expiry column (fourth; the admin-only owner column moves to
  fifth).
- **Old servers.** A server from before this change ignores `expires_in`
  and returns no `expires_at`. The CLI treats that as an error (exit 2,
  naming the link that was created); the web UI shows a warning under the
  link.
- **Web UI.** A select next to the URL field: never (default), 1 hour,
  1 day, 7 days, 30 days. "Your links" shows the expiry in local time and
  strikes through expired links.

## Not done

- Changing an expiry after creation.
- A server-wide default or maximum lifetime.
- Purging expired rows.
- A remembered default in the web UI.
