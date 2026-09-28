# Link metadata

Status: approved and built on branch `feat/link-metadata` (stacked on
`feat/link-expiry`). See "As built" at the end for where the code differs
from the text below.

## Goal

A link can carry a JSON document supplied when it is created. A consumer
that looks the link up through the API gets the document back. Following
the short link, or anything else a member of the public can do with it,
reveals nothing about the metadata: not its content, not its size, not
whether there is any.

## Design

### Creating

`POST /api/links` accepts an optional `metadata` member:

```json
{"url": "https://example.com/a", "metadata": {"campaign": "spring", "order": 1042}}
```

- Must be a JSON **object**. Arrays, strings, numbers and `null` at the top
  level are rejected with 400. (An object leaves room to add keys later and
  rules out "metadata": "some string" being mistaken for a label.)
- At most `LONK_METADATA_MAX_BYTES` once re-serialised compactly
  (default **16384**, settable up to **524288**), and at most 16 levels
  deep. Larger or deeper is 400. See "Size cap" below.
- Stored exactly as re-serialised by the server; the response to the create
  call echoes it. Numbers go through `serde_json`, so integers beyond 64
  bits and high-precision decimals are not preserved exactly. Callers that
  need exactness should send those as strings.
- Opaque: the server never interprets a key or a value.
- Immutable: set at creation only, like expiry. There is no update route
  (decided). To change metadata, delete the link and create another.

### Looking up

New route, the only place metadata is ever returned after creation:

```
GET /api/links/<id>
200 {"id": "...", "url": "...", "created_at": "...", "headers": [...],
     "owner_sub": "...", "owner_client": "...", "expires_at": "...",
     "expired": true, "metadata": {...}}
```

- `metadata` is omitted when the link has none.
- Response carries `Cache-Control: no-store`.
- Who may call it (see "Who is a consumer" below): the link's owner, an
  admin, or a caller with the new `lonk-reader` role. Everyone else gets
  the same 404 as for an unknown slug.
- Expired links: owner and admin still get them (with `"expired": true`),
  matching `GET /api/links`. A `lonk-reader` gets 404: to a consumer an
  expired link is gone.

`GET /api/links` (the list) does **not** include metadata. A page of 500
links could otherwise be hundreds of megabytes at the highest cap, and the
list is the route most likely to end up in a log or a terminal scrollback.

### Size cap

512 KiB (524288 bytes) was asked for. It works: it fits under Rocket's
1 MiB JSON body limit (send the body compact; a pretty-printed 512 KiB
document can exceed 1 MiB on the wire), SQLite keeps large values on
overflow pages that the redirect query never reads, and the list omits
metadata. The costs are all in volume:

- There is no per-owner quota or rate limit on creating links, so any
  `lonk-user` can add 512 KiB per request: 2,000 links is 1 GB of database
  and of every backup.
- Each create and each lookup holds the whole document in memory.

So the cap is a server setting, `LONK_METADATA_MAX_BYTES`, default 16384
(ample for identifiers, labels and small structured records), with 524288
as the highest value the server accepts at start-up. A deployment whose
users are all trusted machines can raise it to the full 512 KiB.

### Who is a consumer

The request says metadata is "only ever usable by a consumer". Today the
only callers allowed to manage a link are its owner and admins, which fits
"the service that made the link reads its own metadata back" but not "one
service creates links, another resolves them". This design adds one role:

- **`lonk-reader`**: may call `GET /api/links/<id>` for any live link. May
  not create, list, probe or delete. A machine gets it with
  `add-machine.sh <name> <jwk> --reader`.

A reader must already know the slug; there is no way to enumerate links
with this role. Decided: the role is in, because some clients should be
able to read and nothing else.

It is a realm role like `lonk-user` and `lonk-admin`, not an OAuth scope:
that is how `lonkd-auth` already authorises, and it keeps one mechanism.
The roles do not nest. A client that both creates and reads other
clients' links is given both `lonk-user` and `lonk-reader`.

### Auth off

With auth off there are no callers to tell apart, so there is no consumer.
`GET /api/links/<id>` answers 404 (as the list and delete routes already
do), and a create request that includes `metadata` is refused with 400
("metadata needs authentication to be on"). Refusing is deliberate: the
alternatives are to store data nobody can read, or to let anyone who knows
a slug read it, which is exactly what the goal forbids.

### Storage

Schema version 3: `ALTER TABLE links ADD COLUMN metadata TEXT` (`NULL` =
none) and `ADD COLUMN ref INTEGER NOT NULL DEFAULT 0`. Plain text in SQLite, like URLs and headers.

### Clients

- CLI: `lonk --metadata '<json>'` or `--metadata @file.json` when
  shortening (applies to every URL in the invocation; validated locally
  first). `lonk show <link>` prints the lookup response as JSON.
- `lonk-client`: `metadata` on `CreateLinkRequest`; `getLink(id)`.
- Web UI: nothing in this version. It neither sets nor shows metadata.

## Telling the destination which link was used

Asked after the first draft: could a default header tell the destination
server which short link a visitor came through, so its backend can look
the metadata up?

Not with a header. The 303 goes to the browser; the browser then makes a
new request to the destination and forwards none of the redirect's
response headers. The only thing the redirect controls in that second
request is the URL. So the design offers a query parameter instead:

- Create option `"ref": true`. When the link is followed, the server
  appends `lonk=<slug>` to the destination's query string:
  `https://shop.example/a?x=1` becomes `https://shop.example/a?x=1&lonk=Ab3xY7q`.
  Any fragment stays at the end.
- The parameter name is a server setting, `LONK_REF_PARAM`, default
  `lonk`. A create request with `ref` whose URL already has that
  parameter is 400.
- Off unless asked for. Appending to every link would break destinations
  with signed or strictly validated query strings and change existing
  links. The CLI gets `--ref`, and a profile can make it the default
  (`ref = true`), in the same way as `expires`.
- `url` in API responses stays the URL as submitted; a `ref` boolean is
  added to the create, list and lookup responses.
- Works with auth on or off. It involves no metadata.

The consumer's flow: receive the request, read `lonk`, call
`GET /api/links/<slug>` with a `lonk-reader` credential, use `metadata`.

What this does and does not expose:

- The slug is already public (it is the short link). The parameter says
  nothing about metadata, and is added whether or not the link has any, so
  the rule that the public side reveals nothing about metadata holds.
  Reading metadata still needs a credential.
- **The parameter is a claim, not proof.** Anyone can open the destination
  with any `lonk=` value, or remove it. The consumer must check that the
  `url` in the lookup response is the URL it is serving before trusting
  the metadata, and must cope with the parameter being absent. A signed
  parameter would prove the visit came through `lonkd`, but adds key
  management for little gain and is left out.
- The parameter stays in the visitor's address bar, so it is in browser
  history, in the destination's access logs and analytics, and in the URL
  if the visitor shares it on. Someone following a shared copy looks like
  a visitor through the short link.

If the creator controls the destination and needs only a small key there,
they can put their own identifier in the destination URL when creating
the link and need neither `ref` nor metadata.

## Referer

Question asked alongside: do we add a `Referer` header when sending people
on to the destination?

No, and we cannot: `Referer` is a request header the **browser** sends to
the destination. A redirecting server has no way to set it. What the
destination sees today:

- Link clicked on a web page: the browser carries the *original* page's
  referrer across the 303 (subject to that page's referrer policy). The
  destination learns which page the click came from. It does **not** learn
  the short URL.
- Link typed, scanned from a QR code, or opened from an app: no `Referer`.
- `lonkd` sets no `Referrer-Policy` on redirects. A link's creator can
  already set one per link with a custom response header
  (`-H 'Referrer-Policy: no-referrer'`), and browsers apply it to the
  redirect hop.
- The server-side status probe (`GET /<id>/status`) sends no `Referer`.

For metadata this is moot: metadata is never in a URL, so there is nothing
for a referrer to carry. Recommendation: leave the default as it is.
Sending `Referrer-Policy: no-referrer` on every redirect would hide the
originating page from destinations, which breaks their analytics and is a
behaviour change unrelated to this feature; the per-link header covers the
people who want it.

## Security review

Checked against the code on this branch.

**1. Does anything public reveal metadata?** The public surface is
`GET /<id>` (303 with `Location` and the link's custom headers),
`GET /<id>/qr`, `POST /api/valid`, and, with auth off, `GET /<id>/status`
and `POST /api/links`. Requirement for the implementation:

- The redirect and QR queries must not select the `metadata` column at
  all, so no code path can put it in a response by accident and response
  time and size do not vary with it. A test asserts the redirect response
  (status, every header, body) is byte-identical for two links that differ
  only in metadata.
- `GET /<id>/status` returns `id`, `url`, `alive`, `http_status`, `error`
  only. Unchanged.
- The slug is random and generated before metadata is looked at; it must
  stay independent of it.
- 404 for "exists but you may not read it" is identical to 404 for
  "does not exist" (the existing `not_found()`), so the lookup route cannot
  be used to test whether a slug exists.

**2. Creator-controlled leaks.** A creator can still copy metadata into a
custom response header or the destination URL themselves. That is their
choice and outside what the server can prevent; the docs should say that
headers and the URL are public and metadata is not.

**3. Abuse of storage.** The JSON body limit is Rocket's default 1 MiB and
nothing narrower applies today. The size and depth caps bound what one
link can hold, but not how many links a user makes (see "Size cap"); a
deployment that raises the cap towards 512 KiB is trusting its
`lonk-user` clients with its disk. Depth is bounded again by `serde_json`'s recursion limit
(128) before our check runs, so a deeply nested body cannot overflow the
stack. With auth off metadata is refused outright, so the open create
route gains no new storage.

**4. Injection.** Metadata is never placed in a header, a URL, SQL text
(bound parameter only), a log line or HTML. The web UI does not render it.
The CLI prints it only as serialised JSON, which escapes control
characters, so it cannot drive a terminal. Consumers must treat the
content as untrusted input from whoever created the link: with
`lonk-reader`, one client is reading data another client wrote.

**5. Authorisation.** Lookup uses the same DPoP or certificate checks as
every other protected route. The new role is read-only and cannot
enumerate. Admins can read any link's metadata; that follows from the
existing meaning of admin and should be stated in the docs. A token with
only `lonk-reader` must be refused on create, list, status and delete
(today those require `lonk-user` or `lonk-admin`; the role check must not
be loosened to "any lonk role").

**6. Caching and logs.** `no-store` on the lookup response. Rocket's
request log records method and path, not bodies; nothing in `lonkd` logs a
request or response body. The CLI must not echo metadata in error
messages.

**7. At rest.** Metadata is plaintext in the SQLite file and in any backup
of it, readable by whoever can read the database. It is not a place for
secrets (tokens, passwords, personal data that needs encryption), and the
docs must say so. Encrypting the column would only help against someone
who has the file but not the server's key, and is left out.

**8. Old clients and servers.** An older server ignores `metadata` and
stores nothing. As with expiry, the CLI must treat a create response that
lacks the metadata it sent as an error rather than report success.

**9. The `ref` parameter.** Covered in its own section: it exposes only
the public slug, is independent of metadata, and must be treated by the
consumer as an unverified claim checked against the lookup's `url`. The
redirect query reads the `ref` flag but still not the `metadata` column,
and the byte-identical test compares two links with the same `ref`
setting.

**Residual risks accepted:** admins and anyone with database access can
read all metadata; a reader who learns a slug can read that link's
metadata; consumers must validate what they read.

## Decisions

1. Consumers can be separate clients: the read-only `lonk-reader` role is
   in.
2. Metadata is immutable.
3. Size cap is configurable, default 16 KiB, up to 512 KiB.

4. The `ref` query parameter is in, configurable per link and per CLI
   profile.

## As built

- **`ref` takes a name as well as a boolean.** `"ref": true` uses the
  server's `LONK_REF_PARAM`; `"ref": "via"` names the parameter for that
  link (1-32 of `A-Z a-z 0-9 _ -`). The name is resolved at creation and
  stored in a `ref_param TEXT` column (`NULL` = off), not as the boolean
  flag described above, so changing the server default never alters an
  existing link. Responses return the name as `ref`.
- **CLI:** `--ref[=NAME]` and `--no-ref` when shortening; the same two
  flags on `lonk setup` set or clear the profile default (`ref = true` or
  `ref = "via"` in `config.toml`). The profile default, like the default
  expiry, survives pointing the profile at another server.
- **`"metadata": null` is treated as absent** rather than rejected; every
  other non-object is 400.
- **The reader role is enforced by type.** `lonkd-auth` now identifies a
  caller holding any of the three roles, and the `Access` request guard
  that every existing route uses refuses a caller without `lonk-user` or
  `lonk-admin`. Only the new `ReadAccess` guard, used by the lookup route
  alone, admits a reader. A route added later is closed to readers unless
  it asks for `ReadAccess` by name.
- **Ownership needs a managing role.** The owner rule on lookup applies
  only to a caller who also holds `lonk-user` or `lonk-admin`.
- `LONK_METADATA_MAX_BYTES` accepts 2 to 524288; anything else stops
  `lonkd` at start-up. The CLI checks metadata against the 524288 ceiling
  locally, since it cannot know the server's setting, and the server
  applies its own.
- `add-machine.sh` takes `--reader` (and `--user` with it for both
  roles), and creates the realm role if the realm predates it.
- **Web UI by role** (asked for after the first build). `GET /api/whoami`
  reports the caller's lonk roles and the page arranges itself: a creator
  sees the form and their links as before; an admin also gets a Details
  view with metadata, a switch to list everyone's links, and lookup by
  slug; a reader-only person gets lookup alone, without metadata. The
  roles only decide what is drawn. Hiding metadata from the reader view is
  presentational, since the role can read it through the API. Metadata is
  rendered with `textContent` in a `<pre>`, never as markup. The web UI
  still cannot set metadata or `ref`.
- The Compose scripts now use one Keycloak admin session file per run and
  remove it afterwards; two scripts running at once used to fail on a
  shared lock.

Checked: `cargo test --workspace`; the Compose smoke test against
Keycloak 26.4 with a real `lonk-reader` machine (38 checks); the existing
Playwright suite.

## Testing

- Core: object-only, size and depth limits, round trip.
- API with auth on: owner, admin, reader, stranger, anonymous on lookup;
  reader refused elsewhere; expired link per role; list omits metadata;
  redirect byte-identical with and without metadata; 404s identical.
- API with auth off: create with metadata is 400; lookup is 404.
- Size cap: default, raised by setting, a setting above 524288 refused at
  start-up.
- `ref`: parameter appended (with and without an existing query, with a
  fragment), clash with an existing parameter is 400, off by default.
- Migration from schema 2.
- CLI: `--metadata` inline and from a file, bad JSON rejected locally,
  `show`.
