# Link metadata

Status: proposed, not built. Branch `feat/link-metadata` (stacked on
`feat/link-expiry`) holds this document only.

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
- At most **4096 bytes** once re-serialised compactly, and at most 16
  levels deep. Larger or deeper is 400.
- Stored exactly as re-serialised by the server; the response to the create
  call echoes it. Numbers go through `serde_json`, so integers beyond 64
  bits and high-precision decimals are not preserved exactly. Callers that
  need exactness should send those as strings.
- Opaque: the server never interprets a key or a value.
- Set at creation only, like expiry. No update route in this version.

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
links could otherwise be 2 MB, and the list is the route most likely to end
up in a log or a terminal scrollback.

### Who is a consumer

The request says metadata is "only ever usable by a consumer". Today the
only callers allowed to manage a link are its owner and admins, which fits
"the service that made the link reads its own metadata back" but not "one
service creates links, another resolves them". This design adds one role:

- **`lonk-reader`**: may call `GET /api/links/<id>` for any live link. May
  not create, list, probe or delete. A machine gets it with
  `add-machine.sh <name> <jwk> --reader`.

A reader must already know the slug; there is no way to enumerate links
with this role. This is the main thing to confirm before building: if the
only consumer is the creator, drop the role and the design gets smaller.

### Auth off

With auth off there are no callers to tell apart, so there is no consumer.
`GET /api/links/<id>` answers 404 (as the list and delete routes already
do), and a create request that includes `metadata` is refused with 400
("metadata needs authentication to be on"). Refusing is deliberate: the
alternatives are to store data nobody can read, or to let anyone who knows
a slug read it, which is exactly what the goal forbids.

### Storage

Schema version 3: `ALTER TABLE links ADD COLUMN metadata TEXT` (`NULL` =
none). Plain text in SQLite, like URLs and headers.

### Clients

- CLI: `lonk --metadata '<json>'` or `--metadata @file.json` when
  shortening (applies to every URL in the invocation; validated locally
  first). `lonk show <link>` prints the lookup response as JSON.
- `lonk-client`: `metadata` on `CreateLinkRequest`; `getLink(id)`.
- Web UI: nothing in this version. It neither sets nor shows metadata.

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
nothing narrower applies today. The 4096-byte and depth caps bound what a
link can hold; depth is bounded again by `serde_json`'s recursion limit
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

**Residual risks accepted:** admins and anyone with database access can
read all metadata; a reader who learns a slug can read that link's
metadata; consumers must validate what they read.

## Open questions

1. Is the consumer ever a different client from the creator? (Decides
   whether `lonk-reader` exists.)
2. Should metadata be changeable after creation?
3. Is 4096 bytes the right cap?

## Testing

- Core: object-only, size and depth limits, round trip.
- API with auth on: owner, admin, reader, stranger, anonymous on lookup;
  reader refused elsewhere; expired link per role; list omits metadata;
  redirect byte-identical with and without metadata; 404s identical.
- API with auth off: create with metadata is 400; lookup is 404.
- Migration from schema 2.
- CLI: `--metadata` inline and from a file, bad JSON rejected locally,
  `show`.
