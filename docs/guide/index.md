---
title: lonk guide
---

# lonk

lonk is a self-hosted link shortener: a REST API for creating short links
(with QR codes and optional custom response headers), live dead-link
checks, a `lonk` command-line client, and an embeddable web UI — all served
from a single Rust binary with a SQLite database.

Beyond plain short links, all optional:

- **[Authentication](auth.md):** off by default, so anyone who can reach
  the server can create links. Turned on, creating and managing links
  needs an OAuth access token bound to the client (DPoP or a TLS client
  certificate), issued by Keycloak or another provider; following a link
  stays public. Links record who made them, and three roles (user, admin,
  read-only) decide who can do what.
- **[Expiry](server.md#expiry):** a link can stop working after a set
  time, with a default per CLI profile.
- **[Metadata](server.md#metadata):** a link can carry a JSON object that
  only API consumers can read back, and can
  [tell its destination which link was used](server.md#telling-the-destination-which-link-was-used).
- **[Pointers](server.md#post-apilinksidpointers):** an admin can give an
  expired link a working successor, within
  [limits](server.md#pointer-limits) the link's creator sets.
- **[Custom slugs](server.md#choosing-the-slug):** admins (or everyone, if
  the server says so) can name a link instead of getting a generated slug.
- **[Disabling](server.md#post-apilinksiddisable-and-enable):** a link can
  be switched off without deleting it, and back on.
- **[Audit log](server.md#get-apiaudit):** admins can see who created,
  deleted, disabled and enabled which links.
- **[Quotas and rate limits](server.md#quotas-and-rate-limits):** optional
  caps on how many links one owner may have and how fast they create them.
- **[Webhooks](server.md#webhooks):** a signed `POST` to your backend for
  each change to a link.
- **[Visit counts](server.md#visit-counts):** how often each link has been
  followed and when last, for its owner and admins. Nothing about visitors
  is stored.

## Quick start

```bash
git clone https://github.com/GeorgeIpsum/lonk && cd lonk
npm install && npm run build
cargo run --bin lonkd            # web UI + API on http://127.0.0.1:8000
cargo install --path crates/lonk-cli
lonk setup http://127.0.0.1:8000 && lonk https://example.com/some/long/url
```

The first two commands build the web UI (required once, before `cargo`
builds `lonkd` — see [Customizing the UI](customizing.md)). `cargo run
--bin lonkd` starts the server; `cargo install` puts the `lonk` binary on
your `PATH`; the last line configures the CLI's default profile and prints
your first short link.

## Guide

- [Running the server](server.md) — `lonkd`, environment variables, full
  API reference with request/response examples: creating links, expiry,
  metadata, lookups, pointers and their limits.
- [The `lonk` CLI](cli.md) — install, `setup` and per-profile defaults,
  shortening URLs, expiry, metadata and `show`, `--ref`, pointers and
  `point`, headers, QR codes, `status`, logging in, `list`, `rm`, exit
  codes.
- [Custom response headers](headers.md) — what they can and can't do,
  use cases, validation rules.
- [Customizing the UI](customizing.md) — the bundled web UI, hot-reload
  development, and serving your own UI via `LONK_WEB_DIR`.
- [Authentication](auth.md) — requiring OAuth tokens bound to a client
  key (DPoP) or a TLS client certificate, with Keycloak set up alongside;
  signing in as a person or a machine, link ownership, the user, admin
  and read-only roles and what each sees in the web UI, revoking a client.
- [Deployment](deployment.md) — running `lonkd` as a systemd service or
  launchd daemon, logs, exposure caveats, backups.
