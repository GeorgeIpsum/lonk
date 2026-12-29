---
title: The lonk CLI
---

[← lonk guide](index.md)

# The `lonk` CLI

## Install

```bash
cargo install --path crates/lonk-cli
```

Installs the `lonk` binary (crate name `lonk-cli`, binary name `lonk`) to
your cargo bin directory.

## Setup

`lonk` talks to a server through a **profile** — a name mapped to a base
URL, stored in `config.toml` under the config directory (see the
environment variable table in [Running the server](server.md)):
`$LONK_CONFIG_DIR`, else `$XDG_CONFIG_HOME/lonk`, else `~/.config/lonk`.

```bash
lonk setup https://s.example.com
```

writes the `default` profile:

```
profile 'default' -> https://s.example.com saved to /home/you/.config/lonk/config.toml
```

The base URL is validated (must parse as `http://`/`https://`, and must
not carry a query string or fragment) and trimmed of a trailing slash
before saving.

**Default expiry:** links are permanent unless you say otherwise. To give
every link made with a profile a lifetime, set a default on it:

```bash
lonk setup --expires 30d          # existing profile: no need to repeat the URL
lonk setup --expires never        # back to permanent links
```

See [Expiring links](#expiring-links) for the duration format and for
overriding the default per link.

**Default ref:** likewise, a profile can make every link carry its slug to
its destination (see [`--ref`](#telling-the-destination-which-link-was-used---ref)):

```bash
lonk setup --ref                  # use the server's parameter name
lonk setup --ref=via              # or one of your own
lonk setup --no-ref               # back to plain links
```

**Default pointability:** whether links made with a profile allow
[pointers](#pointers---pointable-point):

```bash
lonk setup --pointable yes        # every new link allows pointers
lonk setup --pointable no         # none does, whatever the server defaults to
lonk setup --pointable server     # leave it to the server (the default)
```

**Default pointer limits**, for links the profile makes pointable:

```bash
lonk setup --max-live-pointers 1 --max-total-pointers 10
lonk setup --max-total-pointers none      # no limit, whatever the server defaults to
lonk setup --max-live-pointers server     # leave it to the server (the default)
```

They are sent only with a link that `--pointable`, a limit flag or the
profile's `--pointable yes` makes pointable. With the profile on
`--pointable server`, the server's own limit defaults apply.

These defaults are your preferences, not the server's: they survive
pointing the profile at a different server.

**Private CA:** if the server's certificate is signed by a CA your system
doesn't know, name it once and the profile trusts it for the server and for
its token issuer:

```bash
lonk setup https://lonk.internal.example --cacert ca.pem
```

**Interactive first run:** if you shorten a URL (or run `lonk status`)
before ever running `setup`, and no `default` profile exists, and stdin
is a terminal, `lonk` prompts once instead of failing — any command that
needs to resolve the `default` profile triggers this, not just
shortening:

```
Base URL of your lonk server: 
```

Whatever you type is validated and saved as the `default` profile, then
the run continues. If stdin isn't a terminal (e.g. in a script or CI) and
no profile exists, `lonk` exits with an error instead of hanging:

```
no server configured; run: lonk setup <base-url>
```

**`--profile`** targets a named profile instead of `default`, for setup
and for every other subcommand:

```bash
lonk setup --profile work https://links.corp.example
lonk --profile work https://example.com/for-work
lonk --profile work status Ab3dEf9
```

Shortening (or `status`) against a profile that was never set up fails
fast with the exact command to fix it:

```
profile 'work' not found; run: lonk setup --profile work <base-url>
```

## Shortening URLs

```bash
lonk https://example.com/some/very/long/url
```

prints the full short URL on stdout:

```
https://s.example.com/Ab3dEf9
```

Pass multiple URLs to shorten them all in one invocation; they're
processed **in input order** and each short link is printed on its own
line as soon as it's created:

```bash
lonk https://example.com/a https://example.com/b
```

```
https://s.example.com/Nbn3yAv
https://s.example.com/szE6G7s
```

This is **fail-fast**: local validation runs for every URL (and every
`-H` header) before any network request is made, so a bad URL anywhere in
the list aborts the whole run before anything is created; a request that
fails partway through (e.g. the server rejects the third of five URLs)
stops there — the short links already printed for the first two were
already created.

### Many at once (`--batch`)

```bash
lonk --batch urls.txt
lonk --batch urls.txt --expires 30d      # options apply to every link
grep -v internal all-urls.txt | lonk --batch -
```

`--batch FILE` shortens every URL in a file, one per line (`-` reads
standard input; blank lines and lines starting with `#` are skipped). It
sends them in one request per 100 links and prints one line per link
made, the URL and its short link separated by a tab:

```
https://example.com/a	http://127.0.0.1:8000/QnbppZy
https://example.com/b	http://127.0.0.1:8000/tm5kE5M
```

Every URL is checked locally first, and nothing is sent if one is
malformed. After that the run carries on past links the server refuses
(for example at a [quota](server.md#quotas-and-rate-limits)): each refusal
is printed to standard error as `<url>: <reason>`, and the exit code is
non-zero if any link was not made. `--batch` cannot be combined with URLs
on the command line, `--slug`, `--qr` or `--qr-svg`. Against a server too
old for [bulk creation](server.md#post-apilinksbulk) it falls back to one
request per link. If the server takes fewer links per request than
that (a lower `LONK_BULK_MAX`), the batch is split into smaller requests
until it fits.

### Choosing the slug (`--slug`)

```bash
lonk --slug spring-sale https://example.com/spring
# http://127.0.0.1:8000/spring-sale
```

`--slug` takes exactly one URL. The name is 3 to 64 letters, digits, `-`
or `_`, and is case-sensitive. The server decides who may choose: by
default only admins (see [Choosing the slug](server.md#choosing-the-slug)).
If you may not, or the slug is taken or reserved, nothing is created and
the server's reason is printed, exit `1`. `lonk point --slug NAME <link>`
names a new pointer the same way.

## Expiring links

```bash
lonk --expires 7d https://example.com/a
```

makes a link that stops working after seven days: from then on it answers
`404`, as if it had never existed. Durations are a whole number and a
unit: `s`, `m`, `h`, `d` or `w` (`90s`, `30m`, `12h`, `7d`, `2w`), up to
ten years. The flag applies to every URL in the invocation, and a bad
duration is rejected before anything is created.

Without `--expires`, the profile's default applies if it has one (see
[Setup](#setup)); otherwise the link is permanent. `--expires never` makes
a permanent link despite a default. An expiry cannot be changed once the
link exists.

If the server is too old to know about expiry, `lonk` says so and exits
`2` rather than leave you with a permanent link you believe is temporary;
the link it names was still created.

## Metadata (`--metadata`, `show`)

```bash
lonk --metadata '{"campaign": "spring", "order": 1042}' https://example.com/a
lonk --metadata @order.json https://example.com/a      # read it from a file
```

stores a JSON object with the link. It needs a server with
[authentication](auth.md) on. Nothing about the short link shows it; it
comes back only from the API, to you, to admins, and to clients with the
read-only `lonk-reader` role:

```bash
lonk show Ab3xY7q            # or the full short URL
```

```json
{
  "created_at": "2026-09-28 10:00:00",
  "headers": [],
  "id": "Ab3xY7q",
  "metadata": {
    "campaign": "spring",
    "order": 1042
  },
  "owner_client": "build-server",
  "owner_sub": "...",
  "url": "https://example.com/a",
  "visits": {
    "count": 12,
    "last": "2026-11-05 09:30:00"
  }
}
```

`visits` is how often the link has been followed and when last (see
[Visit counts](server.md#visit-counts)). You get it for your own links and
as an admin, not as a `lonk-reader` client.

The metadata must be a JSON object, at most 16 levels deep and within the
server's size limit (16 KiB unless the server says otherwise); invalid
JSON is rejected before anything is created. It applies to every URL in
the invocation and cannot be changed afterwards. It is stored as plain
text on the server, so it is not a place for secrets. `lonk list` does not
print it.

`lonk show` works for your own links, and for any link if you are an
admin. Logged in as a `lonk-reader` client it works for any link that has
not expired, and nothing else does. A link you may not see is reported
exactly like one that does not exist: `no such link: <slug>`, exit `1`.

## Telling the destination which link was used (`--ref`)

```bash
lonk --ref https://example.com/a?x=1
```

makes the short link redirect to `https://example.com/a?x=1&lonk=<slug>`,
so the destination's server can tell which link a visitor used (and, with
a reader credential, look up its metadata). `--ref=via` names the
parameter `via` instead of the server's default. `--no-ref` makes a plain
link despite a [profile default](#setup).

If the URL already has a parameter with that name the server refuses the
link; pick another name. The parameter is visible to the visitor and can
be edited or removed by them, so a destination should treat it as a hint:
see [the API reference](server.md#telling-the-destination-which-link-was-used).

## Pointers (`--pointable`, `point`)

A pointer is a new link that takes over from an existing one, typically
one that has expired. Only an admin can create one, and only for a link
whose creator allowed it:

```bash
lonk --pointable --expires 7d https://example.com/a    # creator: allow pointers
```

`--no-pointable` refuses them. With neither flag the profile's default
applies (see [Setup](#setup)), and failing that the server's. The choice
is fixed once the link exists; `lonk show` reports `"pointable": true` on a
link that allows them.

Later, as an admin:

```bash
lonk point Ab3dEf9 --expires 30d       # or the full short URL
```

prints a new short link with the same destination, response headers, ref
setting and metadata as `Ab3dEf9`, and its own expiry (`--expires`, else
the profile's default, else none). The old short link is not revived: if
it had expired it stays expired. The pointer is a copy, so it keeps
working if the old link is deleted, and `lonk show` on it reports the old
slug as `points_to`.

Failures (exit `1`): `no such link: [slug]`,
`[slug]: this link does not allow pointers`, or one of the limit refusals
below. Without the admin role the server refuses (exit `2`).

### Limiting pointers

```bash
lonk --max-live-pointers 1 https://example.com/a      # one live pointer at a time
lonk --max-total-pointers 3 https://example.com/b     # three pointers, ever
lonk --max-live-pointers 1 --max-total-pointers 3 https://example.com/c
```

Either flag makes the link pointable by itself. Values run from `1` to
`65535`; `none` asks for no limit, overriding the profile's and the
server's defaults. Like `--pointable`, the limits are fixed once the link
exists.

- `--max-live-pointers` counts pointers that still work. When one expires
  or is deleted, another can be made.
- `--max-total-pointers` counts every pointer ever made, so it bounds how
  many times the link can be refreshed. Deleting a pointer does not give
  the slot back.

Both count pointers made from pointers too. At a limit, `lonk point`
prints `<slug>: this link has reached its limit of live pointers` or
`... its limit of pointers`. `lonk show` reports the limits, and for an
admin how many are used: `"pointers": {"live": 1, "total": 2}`.

## Custom response headers (`-H`)

```bash
lonk -H "Set-Cookie: seen=1; Path=/" -H "Cache-Control: no-store" https://example.com/a
```

`-H`/`--header` takes `"Name: value"` and is repeatable, up to 16 pairs
(over the limit: `too many headers (max 16)`). Each pair is parsed and
validated locally — name 1–128 bytes of HTTP token characters, not one of
the six structural headers, value ≤1024 visible-ASCII bytes with no
CR/LF/NUL — **before** any network traffic; the full rules and worked
example are in [Custom response headers](headers.md).

## QR codes

```bash
lonk --qr https://example.com/a       # short link, then a scannable QR in the terminal
lonk --qr-svg https://example.com/a > code.svg   # short link to stderr, SVG to stdout
```

`--qr` and `--qr-svg` are mutually exclusive. `--qr-svg` requires exactly
one URL (`--qr-svg requires exactly one URL` otherwise) since the SVG
goes to stdout in place of the short-link text; `--qr` has no such
restriction and prints a QR block under each short link when shortening
several URLs at once.

## `--valid`

```bash
lonk --valid https://maybe.example
```

Runs the same local validation as shortening (scheme must be `http` or
`https`, URL must parse) but makes **no network request and needs no
profile or config file** — useful in scripts. Prints `valid` or `invalid:
[reason]` per URL and exits non-zero if any URL was invalid.

## `status`

```bash
lonk status Ab3dEf9
# or, equivalently:
lonk status https://s.example.com/Ab3dEf9
```

Accepts either a bare slug or a full short URL (the last non-empty path
segment is used as the slug). Calls the configured server's `GET
/[id]/status` (documented in [Running the server](server.md)) and prints
one of:

```
alive (200)
dead (404)
dead (<transport error>)
```

Unknown slugs print `no such link: [slug]` (the server's `404` translated
to a CLI message).

## Logging in

A server with [authentication](auth.md) on refuses to create links for
anonymous callers:

```
https://example.com/a: this server requires login: run `lonk login` (machines: `lonk keygen`, then `lonk login --client-id <id>`)
```

**As yourself.** Run `lonk login` and confirm in a browser:

```
$ lonk login
To log in, open this page in a browser:

  https://id.example.com/realms/lonk/device?user_code=WDJB-MJHT

and confirm the code WDJB-MJHT
Waiting for you to finish in the browser...
profile 'default' logged in to https://s.example.com with a browser login (issuer https://id.example.com/realms/lonk)
```

The browser can be on another device, so this works over SSH. The login
lasts until you run `lonk logout`, your account is disabled, or it goes
unused for longer than the issuer allows (30 days by default on Keycloak).
When it ends, commands say so and ask you to run `lonk login` again. Links
you create are yours in the web UI too.

**As a machine.** A script or server logs in as a *machine client*: an
identity registered with the server's token issuer, proven by a private key
that never leaves the machine. There is no password or API key to store.

```bash
lonk keygen > machine.pub.jwk          # once per profile
# hand machine.pub.jwk to whoever runs the issuer; they register it under a client id
lonk login --client-id build-server
lonk https://example.com/a             # now works
```

- **`lonk keygen`** creates the profile's private key at
  `<config dir>/keys/<profile>.pem` (readable by you only) and prints the
  public half as a JWK on stdout. Run again, it prints the same public key
  rather than replacing it; `--force` makes a new one, which must then be
  registered again.
- **`lonk login --client-id <id>`** asks the server which issuer it trusts,
  fetches a first token to prove the registration works, and records the
  client id and issuer in the profile. If the issuer refuses, nothing is
  recorded and the reason is printed.
- **`lonk logout`** forgets the login, of either kind. The key is kept.
  It does not end a browser login's session at the issuer; disable the
  account or end its sessions there if a machine is lost.

After that every command authenticates on its own. Access tokens last a
few minutes; they are cached in `<config dir>/tokens/` (with a browser
login's refresh token, readable by you only) and renewed when they run out. Each profile has its own key and login, so `--profile` works
as before. Pointing a profile at a different server with `lonk setup` ends
its login.

On the [bundled Compose stack](auth.md#registering-a-machine), registering
the key is `./add-machine.sh build-server machine.pub.jwk`.

**With a TLS client certificate instead.** Where machines already have
client certificates, skip `keygen` and log in with the certificate:

```bash
lonk login --client-id build-server --cert build-server.pem --key build-server.key
```

The profile records the two file paths (as absolute paths) and presents the
certificate on every request; the files must stay where they are. See
[Client certificates](auth.md#client-certificates-mtls) for the server
side.

## `list` and `rm`

Only on servers with authentication on, where links have owners.

```bash
lonk list
lonk rm Ab3dEf9 https://s.example.com/Zz9yXw8
```

`list` prints the links you created, newest first, one per line and
tab-separated: short URL, destination, creation time (UTC), expiry time
(UTC, or `-` for a permanent link).

```
https://s.example.com/Zz9yXw8	https://example.com/second	2026-01-02 03:04:05	2026-01-09 03:04:05
https://s.example.com/Ab3dEf9	https://example.com/first	2026-01-02 03:04:01	-
```

A link past its expiry stays in the list with ` (expired)` after the time,
until you `rm` it. A disabled link has ` (disabled)` there.

- `--limit N` stops after `N` links (default 100).
- `--all` lists every link on the server and `--owner <sub>` one owner's
  links; both need the admin role and add a fifth column with the owning
  client's name (`-` for links created before authentication was on).

`rm` deletes links by slug or short URL and prints `deleted <slug>` for
each. A link that does not exist, or that belongs to someone else, is
reported as `no such link: <slug>` and stops the run. Admins can delete
anyone's links.

## `disable` and `enable`

```bash
lonk disable Ab3dEf9      # stops redirecting; everything else is kept
lonk enable Ab3dEf9
```

`disable` switches links off without deleting them: the short link answers
as if it did not exist, while its destination, metadata, visit count and
pointers stay. `enable` switches them back on. Both take slugs or short
URLs, print `disabled <slug>` or `enabled <slug>` for each, and work on
your own links (any link, for an admin). If an admin disabled your link,
only an admin can enable it. See
[the API reference](server.md#post-apilinksiddisable-and-enable).

## `audit`

```bash
lonk audit                       # the 100 most recent changes
lonk audit --link Ab3dEf9        # one link's history
lonk audit --action link.delete --limit 20
```

For admins: the server's [audit log](server.md#get-apiaudit), newest
first, one change per line and tab-separated: time (UTC), action, slug,
the client that made the change, and any detail as JSON (`-` if none).

```
2026-11-05 09:31:10	link.delete	k3TqW0z	ops	{"owner":"…"}
2026-11-05 09:12:44	link.create	k3TqW0z	build-server	-
```

`--actor <sub>` keeps one person's or machine's changes. Without the admin
role the server's refusal is printed, exit `1`.

## Exit codes

| Code | Meaning |
| ---- | ------- |
| `0`  | Success: a URL was valid, a link was created, or `status` found the destination alive. |
| `1`  | Usage or validation error: bad arguments, an invalid URL or header, `--valid` found an invalid URL, unknown profile, `status` found the destination dead/unknown (including an unknown slug), `rm` named a link that isn't yours to delete, `list` asked for more than your role allows, or `login` had no key or no server that wants one. |
| `2`  | Network or server error: the request couldn't reach the server, the server returned an unexpected error, the server requires a login you don't have, or the issuer refused to issue a token. |

`clap` argument-parsing failures (missing required value, unknown flag)
also exit `1`, except `--help`/`--version`, which print and exit `0`.
