---
title: Running the server
---

[← lonk guide](index.md)

# Running the server

```bash
cargo run --bin lonkd
```

`lonkd` serves the REST API and the web UI from the same port (the web UI
is embedded in the binary — see [Customizing the UI](customizing.md) to
swap it out or run it separately in development). Data is stored in a
single SQLite file.

## Environment variables

| Variable          | Meaning                                                        | Default |
| ------------------ | --------------------------------------------------------------- | ------- |
| `LONK_CONFIG_DIR`  | Directory used to resolve the default `LONK_DB` path.           | `$XDG_CONFIG_HOME/lonk` if set, else `~/.config/lonk` |
| `LONK_DB`          | Path to the SQLite database file.                                | `<LONK_CONFIG_DIR>/lonk.db` (the directory is created automatically when this default is used; if you set `LONK_DB` explicitly, its parent directory must already exist) |
| `LONK_WEB_DIR`     | Serve the web UI from this directory instead of the build embedded in the binary. Any non-empty value switches to directory mode; unset (or empty) serves the embedded UI. Short-link routes take precedence over your files for some paths — see [Route precedence](customizing.md#route-precedence). | unset (embedded UI) |
| `LONK_METADATA_MAX_BYTES` | Largest [metadata](#metadata) one link may carry, in bytes of compact JSON. From `2` to `524288`; `lonkd` exits at startup on anything else. | `16384` |
| `LONK_REF_PARAM`   | Name of the query parameter a link created with `"ref": true` adds to its destination (see [Telling the destination which link was used](#telling-the-destination-which-link-was-used)). | `lonk` |
| `LONK_POINTABLE_DEFAULT` | Whether a link created without a `pointable` member allows [pointers](#post-apilinksidpointers): `true` or `false`. | `false` |
| `LONK_MAX_LIVE_POINTERS_DEFAULT` | The most pointers a pointable link may have live at once, when its creator does not say (see [Pointer limits](#pointer-limits)). From `1` to `65535`. | unset (no limit) |
| `LONK_MAX_TOTAL_POINTERS_DEFAULT` | Likewise for the most pointers ever made for it, live or not. | unset (no limit) |
| `LONK_CUSTOM_SLUGS` | Who may [choose a link's slug](#choosing-the-slug): `off`, `admin` (only `lonk-admin`) or `user` (anyone who may create links). With auth off there are no admins, so `admin` means nobody. | `admin` |
| `LONK_MAX_LINKS_PER_OWNER` | The most unexpired links one owner may have (see [Quotas and rate limits](#quotas-and-rate-limits)). | unset (no limit) |
| `LONK_CREATE_RATE` | How fast one owner may create links: `N/sec`, `N/min`, `N/hour` or `N/day`, e.g. `30/min`. | unset (no limit) |
| `LONK_PURGE_EXPIRED_AFTER` | Delete links this long after they expire, e.g. `30d` (see [Cleaning up expired links](#cleaning-up-expired-links)). | unset (keep them) |
| `LONK_BULK_MAX` | The most links one [`POST /api/links/bulk`](#post-apilinksbulk) request may carry. From `1` to `1000`. | `100` |
| `LONK_WEBHOOK_URL` | Where to `POST` an event for each change to a link (see [Webhooks](#webhooks)). | unset (no webhook) |
| `LONK_WEBHOOK_SECRET` | The shared secret that signs each event. At least 16 characters; required with `LONK_WEBHOOK_URL`. | unset |
| `LONK_WEBHOOK_METADATA` | `true` to include each link's [metadata](#metadata) in its events. | `false` |
| `LONK_AUDIT_RETENTION_DAYS` | Days to keep [audit log](#get-apiaudit) entries; older ones are dropped at startup and then hourly. From `1` to `36500`. | unset (keep all) |
| `ROCKET_ADDRESS`   | Address `lonkd` binds to.                                        | `127.0.0.1` |
| `ROCKET_PORT`      | Port `lonkd` binds to.                                           | `8000` |

Authentication is off unless `LONK_OIDC_ISSUER` is set; that variable and
the other `LONK_OIDC_*` settings are covered in
[Authentication](auth.md#configuration).

`LONK_CONFIG_DIR` and `LONK_DB` are independent: `LONK_CONFIG_DIR` only
matters for computing the *default* database path (and, for the CLI, its
`config.toml`); setting `LONK_DB` directly overrides that computation
entirely.

## API reference

| Endpoint            | With auth on | Description                               |
| ------------------- | ------------ | ----------------------------------------- |
| `POST /api/links`   | token (user or admin) | Create a short link, optionally with custom response headers, an expiry, metadata and pointer settings. |
| `POST /api/links/bulk` | token (user or admin) | Create several links in one request. |
| `POST /api/valid`   | public       | Validate a URL locally, no link is created. |
| `GET /api/features` | public       | Whether auth is on, and whether anyone may choose slugs. |
| `GET /<id>`          | public       | `303` redirect to the original URL, carrying the link's custom response headers. |
| `GET /<id>/qr`       | public       | SVG QR code that encodes the short link's URL. |
| `GET /<id>/status`   | token (owner or admin) | Live dead-link check against the stored destination. |
| `GET /api/links`     | token (user or admin) | The caller's links.              |
| `GET /api/links/<id>` | token (owner, admin or reader) | One link with its metadata. |
| `DELETE /api/links/<id>` | token (owner or admin) | Delete a link.               |
| `POST /api/links/<id>/disable`, `/enable` | token (owner or admin) | Switch a link off without deleting it, and back on. |
| `GET /api/audit`     | token (admin) | Who changed what. |
| `POST /api/links/<id>/pointers` | token (admin) | A new link that takes over from a pointable one. |
| `GET /api/whoami`    | token (any lonk role) | The caller as the server sees them. |
| `GET /.well-known/oauth-protected-resource` | public | Which issuer to get tokens from. |

**Who can create links depends on whether [authentication](auth.md) is
on.**

- **Off (the default):** every route is open. Anyone who can reach
  `lonkd` can create links. The last eight routes in the table do not exist
  and answer `404`.
- **On (`LONK_OIDC_ISSUER` set):** every route marked "token" needs an
  access token and a proof that the caller holds its key.
  `POST /api/links` without them answers `401`, and `403` if the token carries
  no lonk role or only the read-only one. Following a link, its QR code
  and `POST /api/valid` stay public.

The examples below are against a server with authentication off, so they
show no `Authorization` header. With it on, add the token and proof as
described under [Calling the API](auth.md#calling-the-api).

All error responses share one shape: `{"error": "<message>"}`, with an
HTTP status appropriate to the failure (`400` for validation errors, `404`
for unknown links, `500` for server-side failures).

### `POST /api/links`

With [authentication](auth.md) on this route needs a token: `401` without
one, `403` without the `lonk-user` or `lonk-admin` role. With it off,
anyone can call it.

Body: `{"url": "<http(s) url>", "headers": [["Name", "value"], ...], "expires_in": <seconds>}` —
`headers` is optional and defaults to `[]`; at most 16 pairs (see
[Custom response headers](headers.md) for the validation rules).
`expires_in` is optional; without it the link never expires (see
[Expiry](#expiry) below). Two more optional members, `metadata` and `ref`,
are covered under [Metadata](#metadata) and
[Telling the destination which link was used](#telling-the-destination-which-link-was-used),
and `pointable`, `max_live_pointers` and `max_total_pointers` under
[Pointers](#post-apilinksidpointers). `slug` is covered under
[Choosing the slug](#choosing-the-slug).

Without headers:

```bash
curl -s -X POST http://127.0.0.1:8000/api/links \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/some/long/url"}'
```

```json
{"id":"QnbppZy","url":"https://example.com/some/long/url","short_url":"/QnbppZy","qr_url":"/QnbppZy/qr","headers":[]}
```

With headers:

```bash
curl -s -X POST http://127.0.0.1:8000/api/links \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/a","headers":[["Set-Cookie","seen=1; Path=/"],["Cache-Control","no-store"]]}'
```

```json
{"id":"tm5kE5M","url":"https://example.com/a","short_url":"/tm5kE5M","qr_url":"/tm5kE5M/qr","headers":[["Set-Cookie","seen=1; Path=/"],["Cache-Control","no-store"]]}
```

#### Choosing the slug

A link normally gets a generated 7-character slug. `"slug"` asks for a
particular one:

```json
{"url": "https://example.com/spring", "slug": "spring-sale"}
```

- **Who may.** Set by [`LONK_CUSTOM_SLUGS`](#environment-variables): by
  default only admins. Anyone else gets `403`, and no link is made.
  [`GET /api/whoami`](auth.md#what-each-role-sees-in-the-web-ui) reports
  `"custom_slugs": true` to callers who may. With authentication off
  there is no `whoami`; `GET /api/features` answers
  `{"auth": false, "custom_slugs": true}` when everyone may, which is how
  the web UI knows to show the field.
- **What is allowed.** 3 to 64 characters from `A-Z a-z 0-9 - _`. Slugs
  are case-sensitive, like generated ones: `Sale` and `sale` are two
  links. `api`, `assets`, `index`, `qr` and `status` are reserved in any
  case. Anything else is `400`.
- **Taken.** `409`, `{"error":"that slug is taken"}`, if a link has the
  slug, or if it still names a [family of pointers](#pointer-limits)
  whose original was deleted.
- **Pointers.** [`POST /api/links/<id>/pointers`](#post-apilinksidpointers)
  takes `"slug"` the same way.
- **Afterwards.** The slug cannot be changed, and deleting the link frees
  it for anyone allowed to choose slugs. A link that has expired still
  holds its slug until it is deleted.

#### Cleaning up expired links

An expired link stops redirecting but stays in the database, so its owner
can still see and delete it. To have the server delete them after a while,
set `LONK_PURGE_EXPIRED_AFTER` to how long to keep them past their expiry
(`12h`, `30d`, `8w`, the same forms as the CLI's `--expires`). The server
then purges at startup and once an hour.

- **What goes.** Links whose expiry passed at least that long ago. Links
  that never expire are never purged, and neither are
  [disabled](#post-apilinksiddisable-and-enable) links, since disabling is
  for keeping the record.
- **Pointers.** A [pointer](#post-apilinksidpointers) is a copy, so
  purging an expired original leaves its pointers working. The family's
  [limits](#pointer-limits) keep counting, and the original's slug is not
  issued again while any of its pointers exists.
- **Record.** Each purge that deletes anything writes one `link.purge`
  entry to the [audit log](#get-apiaudit) with the number deleted.
- **By hand.** `lonkd purge` does the same once, on the server host:

  ```bash
  lonkd purge --dry-run --older-than 30d   # list what would go, delete nothing
  lonkd purge --older-than 30d             # delete, printing each slug
  lonkd purge                              # use LONK_PURGE_EXPIRED_AFTER
  ```

  It works on the database file (`LONK_DB`), needs no token, and is safe
  to run while the server is up. Run the dry run first on an old database.
  With a [webhook](#webhooks) configured in its environment it queues a
  `link.purged` event per link, which the running server delivers.

#### Quotas and rate limits

Two optional limits on how much one owner can create. Both are off unless
set, apply only with [authentication](auth.md) on, and never apply to
admins.

| Variable | Limits | Over the limit |
| --- | --- | --- |
| `LONK_MAX_LINKS_PER_OWNER` | unexpired links one owner has at once | `409`, `{"error":"you have reached this server's limit of 100 links; …"}` |
| `LONK_CREATE_RATE` | how fast one owner creates links | `429` with a `Retry-After` header, in seconds |

- **The quota** counts links that have not expired, disabled ones
  included. Deleting a link, or letting one expire, makes room. Counting
  and creating happen in one transaction, so parallel requests cannot
  overshoot. [`GET /api/whoami`](auth.md#what-each-role-sees-in-the-web-ui)
  reports `"quota": {"used": 12, "max": 100}` to callers it applies to.
- **The rate** allows a burst of `N` and then refills evenly: `30/min` is
  30 at once, then one every two seconds. A request refused as invalid
  uses none of it. It is kept in memory, so a restart resets it.
- **Owners, not addresses.** Both count per owner (the token's `sub`), so
  a person's CLI and browser share them. With auth off there are no
  owners and neither applies; limit requests at your reverse proxy
  instead. Following links is never rate limited by `lonkd`.

#### Expiry

`expires_in` is a whole number of seconds from now, from `1` to
`315360000` (ten years). The response then carries `expires_at`, in UTC:

```bash
curl -s -X POST http://127.0.0.1:8000/api/links \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/a","expires_in":604800}'
```

```json
{"id":"k3TqW0z","url":"https://example.com/a","short_url":"/k3TqW0z","qr_url":"/k3TqW0z/qr","headers":[],"expires_at":"2027-01-03 12:00:00"}
```

From that moment `GET /<id>`, `/<id>/qr` and `/<id>/status` answer `404`,
exactly as for a link that never existed. An expiry cannot be changed
after creation. The row is kept, so the slug is never given to another
link; with [authentication](auth.md) on, the owner still sees it in
`GET /api/links` (with `"expired": true`) and can delete it. The server
sets no expiry of its own: a request without `expires_in` makes a permanent
link.

#### Metadata

With [authentication](auth.md) on, a link can carry a JSON object of your
own:

```json
{"url": "https://example.com/a", "metadata": {"campaign": "spring", "order": 1042}}
```

The create response echoes it, and afterwards exactly one route returns
it: [`GET /api/links/<id>`](#get-apilinksid), to the link's owner, an
admin, or a client with the read-only `lonk-reader` role. Nothing a
visitor can reach shows it or is affected by it: not the redirect, the QR
code, the status probe, or the list of links.

- It must be an object, at most 16 levels deep and at most
  `LONK_METADATA_MAX_BYTES` (default 16384) once the server has
  re-serialised it compactly. The server stores that compact form: key
  order and whitespace are not preserved, and numbers beyond 64-bit
  integers or double precision should be sent as strings.
- It is set when the link is created and cannot be changed. To change it,
  delete the link and create another.
- The server never interprets it.
- It is stored as plain text in the database and its backups, and admins
  can read all of it. Do not put secrets in it.
- With authentication off there is nobody to restrict reading to, so a
  request with `metadata` is refused: `400`,
  `{"error":"metadata needs authentication to be on"}`.

Custom response headers and the destination URL are sent to every
visitor. If you copy something from the metadata into either, it is
public.

The size limit is per link. Nothing limits how many links a client
creates, so raise `LONK_METADATA_MAX_BYTES` towards its 512 KiB ceiling
only if you trust every client that can create links with your disk.

#### Telling the destination which link was used

A destination server cannot normally tell that a visitor arrived through
a short link, let alone which one: browsers do not pass a redirect's
headers on, and the `Referer` they send names the page the link was
clicked on, never the short link. With `"ref": true` the redirect adds
the link's slug to the destination's query string instead:

```bash
curl -s -X POST http://127.0.0.1:8000/api/links \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/a?x=1","ref":true}'
```

```json
{"id":"Ab3xY7q","url":"https://example.com/a?x=1","short_url":"/Ab3xY7q","qr_url":"/Ab3xY7q/qr","headers":[],"ref":"lonk"}
```

```
$ curl -i -s http://127.0.0.1:8000/Ab3xY7q
HTTP/1.1 303 See Other
location: https://example.com/a?x=1&lonk=Ab3xY7q
```

- `"ref": true` uses the server's parameter name (`LONK_REF_PARAM`,
  default `lonk`). `"ref": "via"` uses a name of your own for this link:
  1 to 32 letters, digits, `_` or `-`. The name in use is stored with the
  link and returned as `ref`, so changing the server's default later does
  not change existing links.
- Off unless asked for. `"ref": false` is the same as leaving it out.
- The existing query string is kept as it is and a fragment stays at the
  end. If the URL already has a parameter with that name the request is
  refused with `400`; pick another name.
- `url` in every response is the URL you submitted, without the
  parameter.
- Works with authentication on or off, with or without metadata.

A destination that wants the link's metadata reads the parameter and
calls [`GET /api/links/<id>`](#get-apilinksid) with a `lonk-reader`
credential. Two things to keep in mind when doing so:

- **The parameter is a claim, not proof.** Anyone can open your page with
  any value in it, or none. Before relying on the metadata, check that
  the `url` in the lookup response is the URL you are serving, and treat
  the metadata as input from whoever created the link.
- The parameter stays in the visitor's address bar: it ends up in browser
  history, in your access logs and analytics, and in the URL if the
  visitor shares it.

The response is `201 Created`. Rejected input comes back `400`, e.g. too
many header pairs:

```json
{"error":"too many headers (max 16)"}
```

or an invalid URL:

```json
{"error":"invalid url: relative URL without a base"}
```

### `POST /api/links/bulk`

Several links in one request. The body is `{"links": [...]}`, where each
member is exactly what [`POST /api/links`](#post-apilinks) takes:

```bash
curl -s -X POST http://127.0.0.1:8000/api/links/bulk \
  -H 'Content-Type: application/json' \
  -d '{"links":[{"url":"https://example.com/a"},{"url":"not a url"},{"url":"https://example.com/c","expires_in":3600}]}'
```

```json
[
  {"id":"QnbppZy","url":"https://example.com/a","short_url":"/QnbppZy","qr_url":"/QnbppZy/qr","headers":[]},
  {"status":400,"error":"invalid url: relative URL without a base"},
  {"id":"tm5kE5M","url":"https://example.com/c","short_url":"/tm5kE5M","qr_url":"/tm5kE5M/qr","headers":[],"expires_at":"2026-11-05 10:31:10"}
]
```

- **Each link stands alone.** A link is created or refused exactly as it
  would be by itself, and one refusal does not stop the rest. The request
  is not a transaction: the links that succeeded exist.
- **The answer** is `200` with one result per link, in the order sent:
  the created link, or `{"status", "error"}` with what `POST /api/links`
  would have answered. It is `200` even if every link was refused, so
  check each result. A result has an `id` only if the link was created.
- **Limits.** At most [`LONK_BULK_MAX`](#environment-variables) links
  (100 by default); more is `413` and nothing is created. The whole body
  must also fit in 1 MiB, which matters with large
  [metadata](#metadata). With [quotas or a rate limit](#quotas-and-rate-limits)
  set, each link counts as one, so the tail of a large request can be
  refused with `409` or `429`.
- **Auth** is the same as for `POST /api/links`: open with auth off, a
  token with `lonk-user` or `lonk-admin` with it on. Each link created is
  one [audit](#get-apiaudit) entry and one [webhook](#webhooks) event.

### `POST /api/valid`

Body: `{"url": "<string>"}`. Always `200`; validates locally, no link is
created and no network request is made.

```bash
curl -s -X POST http://127.0.0.1:8000/api/valid \
  -H 'Content-Type: application/json' -d '{"url":"https://example.com/a"}'
# {"valid":true}

curl -s -X POST http://127.0.0.1:8000/api/valid \
  -H 'Content-Type: application/json' -d '{"url":"not a url"}'
# {"valid":false,"error":"invalid url: relative URL without a base"}
```

### `GET /<id>`

`303 See Other` to the stored URL. Any custom response headers saved on
the link are attached to this response (see
[Custom response headers](headers.md)):

```bash
curl -i -s http://127.0.0.1:8000/QnbppZy
```

```
HTTP/1.1 303 See Other
location: https://example.com/some/long/url
content-length: 0
```

```bash
curl -i -s http://127.0.0.1:8000/tm5kE5M
```

```
HTTP/1.1 303 See Other
location: https://example.com/a
set-cookie: seen=1; Path=/
cache-control: no-store
content-length: 0
```

Unknown ids return `404`: `{"error":"no such link"}`.

#### Visit counts

Each `GET` that redirects adds one to the link's visit count and records
the time. That is all that is kept: nothing about the visitor (address,
browser, referrer) is stored.

- **What counts.** Only a `GET /<id>` that answered with the redirect.
  `HEAD /<id>` gives the same answer without counting, since that is what
  link checkers and previewers send. The QR code, the status check and
  every `/api` route do not count, and neither does a request for a link
  that has expired or does not exist.
- **Who sees it.** The link's owner and admins, as
  `"visits": {"count": 12, "last": "2026-11-05 09:30:00"}` in
  [`GET /api/links`](auth.md#calling-the-api) rows and
  [`GET /api/links/<id>`](#get-apilinksid). `last` is absent until the
  first visit. A `lonk-reader` client is not sent `visits`.
- **Pointers.** A [pointer](#post-apilinksidpointers) is its own link and
  counts its own visits. An admin looking up a link that allows pointers
  also gets `"family"`: the visits to the original and all its pointers
  together.
- **Auth off.** Visits are still counted, but both routes that report them
  need authentication, so nothing shows them until it is switched on.

### `GET /<id>/qr`

Returns `200` with `Content-Type: image/svg+xml` and an SVG QR code that
encodes the full short URL (scheme + host from the request, or
`X-Forwarded-Proto`/`Host` behind a proxy):

```bash
curl -s http://127.0.0.1:8000/QnbppZy/qr | head -c 120
# <?xml version="1.0" standalone="yes"?><svg xmlns="http://www.w3.org/2000/svg" ...
```

Unknown ids return `404`: `{"error":"no such link"}`.

### `GET /api/links/<id>`

One link with its [metadata](#metadata). Needs
[authentication](auth.md#calling-the-api) on, and a token:

```json
{"id":"Ab3xY7q","url":"https://example.com/a?x=1","created_at":"2026-09-28 10:00:00","headers":[],"owner_sub":"...","owner_client":"build-server","ref":"lonk","metadata":{"campaign":"spring","order":1042}}
```

`metadata`, `ref`, `expires_at` and `expired` are absent when they do not
apply. The owner and admins also get [`visits`](#visit-counts). For a link that allows pointers, an admin also gets
`"pointers": {"live": 1, "total": 4}` (see
[Pointer limits](#pointer-limits)). The response carries `Cache-Control: no-store`.

| Caller | Sees |
| --- | --- |
| The link's owner, or an admin | the link, expired or not |
| A client with the `lonk-reader` role | any link that has not expired |
| Anyone else with a valid token | `404`, the same as for a slug that does not exist |

So the route cannot be used to find out whether a slug exists. With
authentication off it always answers `404`.

### `POST /api/links/<id>/pointers`

A **pointer** is a new link that takes over from an existing one. It is
how a link that has expired gets a working successor: the old short URL
stays dead, and the pointer is a new short URL to the same place.

```bash
# as an admin, with a token and proof (see Authentication)
POST /api/links/k3TqW0z/pointers
{"expires_in": 604800}
```

```json
{"id":"Pq8LmN2","url":"https://example.com/a","short_url":"/Pq8LmN2","qr_url":"/Pq8LmN2/qr","headers":[],"expires_at":"2027-01-10 12:00:00","pointable":true,"points_to":"k3TqW0z"}
```

- **Who:** only a caller with the `lonk-admin` role. Everyone else gets
  `403`, whether or not the link exists. With authentication off the route
  answers `404`: there are no admins.
- **Which links:** only one created with `"pointable": true`, expired or
  not. Otherwise `409`, `{"error":"this link does not allow pointers"}`.
  Whether a link is pointable is decided when it is created and never
  changes: the creator's `pointable` member if given, else the server's
  `LONK_POINTABLE_DEFAULT`. Links made before this feature are not
  pointable. A link that is says so with `"pointable": true` in create,
  list and lookup responses.
- **What the pointer gets:** the destination, response headers, `ref`
  setting, metadata and pointability of the link it points at. Its slug,
  its owner (the admin who made it) and its expiry are its own:
  `expires_in` is optional and works as on a new link, and without it the
  pointer never expires. The body may be `{}`.
- **It is a copy, taken at that moment.** Deleting the old link later does
  not affect the pointer. `points_to` records the old link's slug for
  reference and may name a link that no longer exists. A pointer made from
  a pointer records the original's slug.
- A link created with `ref` adds the *pointer's* slug to the destination,
  and `GET /api/links/<pointer>` returns the copied metadata, so a
  destination that looks links up needs no change.
- The old link's owner does not own the pointer: they do not see it in
  their list and cannot delete it. They can still delete their own link.

Since a pointer brings an expired destination back, a creator who wants an
expiry to be final should leave `pointable` off (and the server default
off).

#### Pointer limits

A link that allows pointers can bound them in two ways, both set when the
link is created and never changed:

```json
{"url": "https://example.com/a", "pointable": true, "max_live_pointers": 1, "max_total_pointers": 10}
```

| Member | Limits | A slot comes back when |
| --- | --- | --- |
| `max_live_pointers` | pointers that exist and have not expired | a pointer expires or is deleted |
| `max_total_pointers` | pointers ever made, live or not | never |

- **Values:** a whole number from `1` to `65535`, or `null` for no limit.
  Left out, the server's `LONK_MAX_LIVE_POINTERS_DEFAULT` or
  `LONK_MAX_TOTAL_POINTERS_DEFAULT` applies, and unset those mean no
  limit. A number outside the range is `400`; so is either member on a
  link that is not pointable. Anything that is not a whole number or
  `null` is `422`, like any wrongly typed member.
- **Either, both or neither.** A live limit above the total limit is
  accepted; the tighter one decides.
- **The whole family counts.** A pointer copies both limits, and a pointer
  made from a pointer counts against the original's, so pointing at a
  pointer does not get around them. They go on applying after the
  original is deleted.
- **Refusals** are `409`: `{"error":"this link has reached its limit of
  pointers"}` (total; checked first) or `{"error":"this link has reached
  its limit of live pointers"}`. A refused request does not use up a slot.
- **What each limit is for.** The live limit bounds how many short URLs
  reach the destination at once; an admin can free a slot by deleting a
  pointer. The total limit bounds how many times the link can be refreshed
  at all: once it is reached, nobody can bring the destination back.
- **Reading them.** A link with limits carries `max_live_pointers` and
  `max_total_pointers` in create, list and lookup responses. An admin
  looking a pointable link up also gets `"pointers": {"live": n, "total":
  n}` for its family; owners and readers do not.
- **The total cannot be reset.** A pointer made by mistake has used a slot
  even if it is deleted at once. The count is dropped only when the
  original and every pointer to it are gone. Pointers deleted before the
  server was upgraded to count them are not included.

Every pointer stores its own copy of the link's metadata and headers, so
the limits also bound how much disk one link's family can take: up to
65535 times `LONK_METADATA_MAX_BYTES` with no tighter limit set.

### `POST /api/links/<id>/disable` and `/enable`

Switch a link off without deleting it, and back on. Needs
[authentication](auth.md#calling-the-api) on; both take no body and answer
`204`.

```
POST /api/links/k3TqW0z/disable
POST /api/links/k3TqW0z/enable
```

- **What disabling does.** The link stops redirecting: `GET /<id>` and
  `GET /<id>/qr` answer `404` `{"error":"no such link"}`, exactly as for a
  slug that does not exist, so the public cannot tell a disabled link from
  none. Everything else is kept: destination, headers, metadata, expiry,
  [visit count](#visit-counts) and pointers. Nothing about the link's
  content changes, and its expiry keeps running.
- **Who may.** The link's owner or an admin. Anyone else gets the `404`
  they would get for a missing link.
- **An admin's disable holds.** If an admin disables someone else's link,
  its owner cannot enable it: `403`, `{"error":"an admin disabled this
  link; only an admin can enable it"}`. Owners undo their own disables.
- **Repeating is harmless.** Disabling a disabled link, or enabling one
  that is not disabled, answers `204` and changes nothing.
- **Seeing it.** List rows and [`GET /api/links/<id>`](#get-apilinksid)
  carry `"disabled": true`, for the owner, admins and `lonk-reader`
  clients. [`GET /<id>/status`](#get-idstatus) still checks the
  destination and adds `"disabled": true`.
- **Pointers.** A pointer is a copy, so disabling a link does not disable
  its pointers, and an admin can still point a new link at it. A disabled
  pointer still counts as live against
  [`max_live_pointers`](#pointer-limits); delete it to free the slot.

Use it to pull a link while you look into something. To remove a link for
good, [delete it](auth.md#calling-the-api).

### `GET /api/audit`

The audit log: who changed what, newest first. Admins only (`403` for
anyone else), and only with [authentication](auth.md#calling-the-api) on.

```json
[
  {"id":41,"at":"2026-11-05 09:31:10","actor_sub":"…","actor_client":"ops","action":"link.delete","link_id":"k3TqW0z","detail":{"owner":"…"}},
  {"id":40,"at":"2026-11-05 09:30:02","actor_sub":"…","actor_client":"ops","action":"pointer.create","link_id":"Zz9yXw8","detail":{"points_to":"k3TqW0z"}},
  {"id":39,"at":"2026-11-05 09:12:44","actor_sub":"…","actor_client":"build-server","action":"link.create","link_id":"k3TqW0z"}
]
```

| `action` | Recorded when | `detail` |
| --- | --- | --- |
| `link.create` | a link is created | none |
| `pointer.create` | an admin creates a pointer | `points_to`: the link it was made from |
| `link.disable`, `link.enable` | a link's state actually changes | `owner`, if it is not the actor's own link |
| `link.delete` | a link is deleted | `owner`, if it is not the actor's own link |
| `links.export`, `links.import` | an operator runs [`lonkd export` or `lonkd import`](deployment.md#moving-links-between-servers) | `count` (and `skipped` for an import); the actor is `lonkd` |
| `link.purge` | the server [deletes expired links](#cleaning-up-expired-links) | `count`: how many; the actor is `lonkd` and there is no `link_id` |

- **What is in it.** The time, the actor (`sub` and client), the action
  and the slug. `detail.owner` is the owner's `sub`, or `null` for a link
  with no owner. A link's destination, headers and metadata are never
  written to the log, and reads (lookups, lists, visits) are not recorded.
- **Filters.** `?link=<slug>`, `?actor=<sub>` and `?action=<action>`, in
  any combination.
- **Paging.** `?limit=` (1 to 500, default 100) and `?before=<id>` for
  entries older than the one with that `id`.
- **Consistency.** An entry is written in the same database transaction
  as the change, so the log and the links cannot disagree. Entries outlive
  the links they mention.
- **Retention.** Everything is kept unless
  [`LONK_AUDIT_RETENTION_DAYS`](#environment-variables) is set.
- **Auth off.** There is no caller to name, so nothing is recorded and the
  route answers `404`.

### Webhooks

With `LONK_WEBHOOK_URL` and `LONK_WEBHOOK_SECRET` set, the server sends
one `POST` to that URL for each change to a link, so a backend can react
without polling. There is one target, set by whoever runs the server;
callers cannot register their own.

```
POST /lonk-events HTTP/1.1
Content-Type: application/json
Lonk-Event: link.created
Lonk-Delivery: 41
Lonk-Signature: t=1793957470,v1=5f8b…

{"event":"link.created","at":"2026-11-05 09:31:10","link":{"id":"k3TqW0z","owner_sub":"…","owner_client":"build-server","expires_at":null,"points_to":null},"actor":{"sub":"…","client":"build-server"}}
```

| `event` | Sent when |
| --- | --- |
| `link.created` | a link is created |
| `pointer.created` | an admin creates a pointer; `link.points_to` names the original |
| `link.disabled`, `link.enabled` | a link's state actually changes |
| `link.deleted` | a link is deleted; `link` describes it as it was |
| `link.expired` | a link's expiry has passed |
| `link.purged` | the server [deletes an expired link](#cleaning-up-expired-links) |

- **The body.** `event`, `at` (UTC), `link` (`id`, `owner_sub`,
  `owner_client`, `expires_at`, `points_to`) and `actor` (`sub`, `client`).
  `actor` is `null` for what the server does itself (`link.expired`,
  `link.purged`) and with auth off, where owners are `null` too. The
  destination and its response headers are never sent.
- **Metadata.** Left out unless `LONK_WEBHOOK_METADATA=true`, which adds
  `link.metadata`. Metadata is otherwise readable only by a link's owner,
  admins and `lonk-reader` clients, so switch it on only for a receiver
  you would give that role.
- **Checking the signature.** `Lonk-Signature` is `t=<unix seconds>,
  v1=<hex>`, where the hex is HMAC-SHA256 of `<t>.<body>` keyed with the
  secret. Recompute it over the raw body, compare in constant time, and
  refuse a `t` more than a few minutes old to rule out replays:

  ```js
  import { createHmac, timingSafeEqual } from 'node:crypto';

  function verified(secret, header, rawBody) {
    const { t, v1 } = Object.fromEntries(header.split(',').map((part) => part.split('=')));
    const expected = createHmac('sha256', secret).update(`${t}.${rawBody}`).digest('hex');
    const fresh = Math.abs(Date.now() / 1000 - Number(t)) < 300;
    return fresh && v1?.length === expected.length && timingSafeEqual(Buffer.from(v1), Buffer.from(expected));
  }
  ```

- **Delivery.** An event is queued in the same database transaction as
  its change, then sent within a few seconds, in order. Any `2xx` answer
  accepts it. Anything else (or no answer within 5 seconds) is retried
  after 30 seconds, 2 minutes, 10 minutes and then hourly, for 24 hours,
  after which it is dropped and logged. An event older than that is never
  sent, even if it was never tried. Redirects are not followed.
- **Duplicates and order.** A retry repeats the same `Lonk-Delivery`
  number, so a receiver can ignore one it has already handled. Numbers
  are never reused for another event. A failing
  event does not hold up later ones, so do not rely on strict order after
  a failure.
- **`link.expired` is late.** Expiry is noticed by an hourly check, so the
  event can arrive up to an hour after the link stopped working. Links
  that had already expired when webhooks were first available are not
  announced.
- **Switching it off** stops queueing. Events already queued stay in the
  database and are sent if the webhook is configured again within their
  24 hours.

### `GET /<id>/status`

Makes `lonkd` probe the stored destination live (see the note below) and
reports whether it's reachable. Always `200` for a known id; `404` for an
unknown one.

Alive:

```bash
curl -s http://127.0.0.1:8000/jtrstNQ/status
```

```json
{"id":"jtrstNQ","url":"https://example.com/","alive":true,"http_status":200}
```

Dead, with an HTTP status from the destination:

```json
{"id":"LZiPehB","url":"https://example.com/nonexistent-lonk-test-path","alive":false,"http_status":404}
```

Dead/unknown, transport failure (DNS, connection refused, timeout — no
HTTP status to report):

```json
{"id":"fzpAKv9","url":"https://this-domain-should-not-exist-lonk-test.invalid/","alive":false,"error":"https://this-domain-should-not-exist-lonk-test.invalid/: Dns Failed: resolve dns name 'this-domain-should-not-exist-lonk-test.invalid:443': failed to lookup address information: nodename nor servname provided, or not known"}
```

(the exact transport-error text is platform-dependent; the shape — `alive:
false` with `error` set and no `http_status` — is what's guaranteed.)

Unknown id:

```bash
curl -s -i http://127.0.0.1:8000/doesnotexist/status
```

```
HTTP/1.1 404 Not Found
content-type: application/json

{"error":"no such link"}
```

The probe is HEAD, falling back to a one-shot GET on `405`/`501`, up to 5
redirects, 5s timeout; `alive` is true when the final response is `2xx`.
**Note:** with authentication off, anyone who can reach your `lonkd` can
use `/status` to make it issue requests to any URL that's ever been
shortened and observe whether it answered — on a self-hosted instance this
is the same trust level as being able to create links, but it's worth
knowing before binding `ROCKET_ADDRESS` beyond localhost (see
[Deployment](deployment.md)). With [authentication](auth.md) on, only a
link's owner or an admin can probe it.
