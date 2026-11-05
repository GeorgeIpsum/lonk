use lonk_core::types::{AuditEntry, LinkDetail, LinkSummary, PointerCounts, VisitCounts};
use rand::Rng;
use rusqlite::{Connection, OptionalExtension};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The one connection, shared: a clone is another handle to it.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>, Arc<Hooks>);

/// Whether changes are queued for the webhook, and with what.
#[derive(Default)]
struct Hooks {
  on: AtomicBool,
  metadata: AtomicBool,
}

/// One queued webhook delivery.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
  pub id: i64,
  pub event: String,
  /// The JSON to send, exactly as it will be signed.
  pub body: String,
  /// Failed tries so far.
  pub attempts: u32,
  /// Unix seconds.
  pub created_at: i64,
}

/// Who created a link: the issuer's subject id and the OAuth client used.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Owner<'a> {
  pub sub: &'a str,
  pub client: &'a str,
}

/// Which links `Db::list` returns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ListFilter<'a> {
  Owner(&'a str),
  /// Every link, including ones with no owner.
  All,
}

/// The `PRAGMA user_version` of a fully migrated database.
pub const SCHEMA_VERSION: i64 = 10;

/// Schema changes after the original `links` table, keyed by `PRAGMA user_version`.
fn migrate(conn: &Connection) -> rusqlite::Result<()> {
  let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
  if version < 1 {
    // 1: link ownership. Existing rows keep NULL owners.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN owner_sub TEXT;
       ALTER TABLE links ADD COLUMN owner_client TEXT;
       CREATE INDEX links_owner_sub ON links(owner_sub);
       PRAGMA user_version = 1;
       COMMIT;",
    )?;
  }
  if version < 2 {
    // 2: link expiry, in unix seconds. NULL (every existing row) is never.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN expires_at INTEGER;
       PRAGMA user_version = 2;
       COMMIT;",
    )?;
  }
  if version < 3 {
    // 3: metadata (compact JSON object; NULL is none) and the name of the
    // query parameter that carries the slug to the destination (NULL is off).
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN metadata TEXT;
       ALTER TABLE links ADD COLUMN ref_param TEXT;
       PRAGMA user_version = 3;
       COMMIT;",
    )?;
  }
  if version < 4 {
    // 4: whether an admin may point a new link at this one (existing rows:
    // no), and for a pointer the slug of the link it was copied from.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN pointable INTEGER NOT NULL DEFAULT 0;
       ALTER TABLE links ADD COLUMN points_to TEXT;
       PRAGMA user_version = 4;
       COMMIT;",
    )?;
  }
  if version < 5 {
    // 5: limits on a link's pointers (NULL, as on every existing row, is
    // no limit), and a count per original of the pointers ever made. The
    // count cannot come from the rows, since deleted pointers are gone;
    // it starts from the pointers that exist now.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN max_live_pointers INTEGER;
       ALTER TABLE links ADD COLUMN max_total_pointers INTEGER;
       CREATE INDEX links_points_to ON links(points_to, expires_at);
       CREATE TABLE pointer_families (
         root TEXT PRIMARY KEY,
         made INTEGER NOT NULL
       );
       INSERT INTO pointer_families (root, made)
         SELECT points_to, COUNT(*) FROM links WHERE points_to IS NOT NULL GROUP BY points_to;
       PRAGMA user_version = 5;
       COMMIT;",
    )?;
  }
  if version < 6 {
    // 6: how often a link has been followed, and when last (unix seconds;
    // NULL is never). Nothing about who followed it is kept.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN visits INTEGER NOT NULL DEFAULT 0;
       ALTER TABLE links ADD COLUMN last_visited_at INTEGER;
       PRAGMA user_version = 6;
       COMMIT;",
    )?;
  }
  if version < 7 {
    // 7: a link switched off without being deleted: when (unix seconds;
    // NULL, as on every existing row, is not disabled) and by whom.
    conn.execute_batch(
      "BEGIN;
       ALTER TABLE links ADD COLUMN disabled_at INTEGER;
       ALTER TABLE links ADD COLUMN disabled_by TEXT;
       PRAGMA user_version = 7;
       COMMIT;",
    )?;
  }
  if version < 8 {
    // 8: a record of who changed what. `detail` is a small JSON object or
    // NULL; it never holds a destination, headers or metadata.
    conn.execute_batch(
      "BEGIN;
       CREATE TABLE audit (
         id           INTEGER PRIMARY KEY,
         at           INTEGER NOT NULL,
         actor_sub    TEXT NOT NULL,
         actor_client TEXT NOT NULL,
         action       TEXT NOT NULL,
         link_id      TEXT,
         detail       TEXT
       );
       CREATE INDEX audit_link ON audit(link_id);
       PRAGMA user_version = 8;
       COMMIT;",
    )?;
  }
  if version < 9 {
    // 9: changes waiting to be sent to the webhook, and whether a link's
    // expiry has been announced. Links already expired count as announced,
    // so switching webhooks on does not replay the past.
    conn.execute_batch(
      "BEGIN;
       CREATE TABLE webhook_outbox (
         id          INTEGER PRIMARY KEY,
         event       TEXT NOT NULL,
         body        TEXT NOT NULL,
         attempts    INTEGER NOT NULL DEFAULT 0,
         next_try_at INTEGER NOT NULL,
         created_at  INTEGER NOT NULL
       );
       ALTER TABLE links ADD COLUMN expiry_announced INTEGER NOT NULL DEFAULT 0;
       UPDATE links SET expiry_announced = 1
         WHERE expires_at IS NOT NULL AND expires_at <= CAST(strftime('%s', 'now') AS INTEGER);
       PRAGMA user_version = 9;
       COMMIT;",
    )?;
  }
  if version < 10 {
    // 10: ids of audit entries and webhook deliveries are never reused.
    // Without AUTOINCREMENT SQLite hands out the largest id present plus
    // one, so once retention (or a drained queue) emptied a table its ids
    // started again: paging by audit id went wrong, and receivers that
    // deduplicate on the delivery id dropped real events.
    conn.execute_batch(
      "BEGIN;
       CREATE TABLE audit_new (
         id           INTEGER PRIMARY KEY AUTOINCREMENT,
         at           INTEGER NOT NULL,
         actor_sub    TEXT NOT NULL,
         actor_client TEXT NOT NULL,
         action       TEXT NOT NULL,
         link_id      TEXT,
         detail       TEXT
       );
       INSERT INTO audit_new SELECT id, at, actor_sub, actor_client, action, link_id, detail FROM audit;
       DROP TABLE audit;
       ALTER TABLE audit_new RENAME TO audit;
       CREATE INDEX audit_link ON audit(link_id);
       CREATE TABLE webhook_outbox_new (
         id          INTEGER PRIMARY KEY AUTOINCREMENT,
         event       TEXT NOT NULL,
         body        TEXT NOT NULL,
         attempts    INTEGER NOT NULL DEFAULT 0,
         next_try_at INTEGER NOT NULL,
         created_at  INTEGER NOT NULL
       );
       INSERT INTO webhook_outbox_new
         SELECT id, event, body, attempts, next_try_at, created_at FROM webhook_outbox;
       DROP TABLE webhook_outbox;
       ALTER TABLE webhook_outbox_new RENAME TO webhook_outbox;
       PRAGMA user_version = 10;
       COMMIT;",
    )?;
  }
  Ok(())
}

/// A link as a webhook event describes it, or `None` if webhooks are off
/// or there is no such link. Never the destination or its headers.
fn snapshot(
  conn: &Connection,
  hooks: &Hooks,
  id: &str,
) -> rusqlite::Result<Option<serde_json::Value>> {
  if !hooks.on.load(Ordering::Relaxed) {
    return Ok(None);
  }
  let with_metadata = hooks.metadata.load(Ordering::Relaxed);
  conn
    .query_row(
      "SELECT owner_sub, owner_client, expires_at, points_to, metadata FROM links WHERE id = ?1",
      [id],
      |row| {
        let mut link = serde_json::json!({
          "id": id,
          "owner_sub": row.get::<_, Option<String>>(0)?,
          "owner_client": row.get::<_, Option<String>>(1)?,
          "expires_at": row.get::<_, Option<i64>>(2)?.map(lonk_core::expiry::format_utc),
          "points_to": row.get::<_, Option<String>>(3)?,
        });
        if with_metadata {
          let metadata: Option<String> = row.get(4)?;
          link["metadata"] = metadata
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or(serde_json::Value::Null);
        }
        Ok(link)
      },
    )
    .optional()
}

/// Queue a webhook event, as part of the change it reports. `link` is its
/// `snapshot`; with none (webhooks off) nothing is queued.
fn announce(
  conn: &Connection,
  event: &str,
  link: Option<serde_json::Value>,
  actor: Option<Owner<'_>>,
) -> rusqlite::Result<()> {
  let Some(link) = link else {
    return Ok(());
  };
  let now = now();
  let body = serde_json::json!({
    "event": event,
    "at": lonk_core::expiry::format_utc(now),
    "link": link,
    "actor": actor.map(|a| serde_json::json!({ "sub": a.sub, "client": a.client })),
  });
  conn.execute(
    "INSERT INTO webhook_outbox (event, body, next_try_at, created_at) VALUES (?1, ?2, ?3, ?3)",
    rusqlite::params![event, body.to_string(), now],
  )?;
  Ok(())
}

/// One more row of the audit log, as part of the change it records. With
/// no actor (auth off) nothing is recorded: there is nobody to name.
fn record(
  conn: &Connection,
  actor: Option<Owner<'_>>,
  action: &str,
  link: Option<&str>,
  detail: Option<serde_json::Value>,
) -> rusqlite::Result<()> {
  let Some(actor) = actor else {
    return Ok(());
  };
  conn.execute(
    "INSERT INTO audit (at, actor_sub, actor_client, action, link_id, detail)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    rusqlite::params![
      now(),
      actor.sub,
      actor.client,
      action,
      link,
      detail.map(|d| d.to_string())
    ],
  )?;
  Ok(())
}

/// Which audit entries `Db::audit` returns; `None` is any.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AuditFilter<'a> {
  pub link: Option<&'a str>,
  pub actor: Option<&'a str>,
  pub action: Option<&'a str>,
}

/// Now, in unix seconds.
pub fn now() -> i64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map_or(0, |d| d.as_secs() as i64)
}

/// A link as its owner or an admin sees it, expired or not.
#[derive(Debug, PartialEq)]
pub struct Managed {
  pub url: String,
  /// `None` if unowned.
  pub owner_sub: Option<String>,
  pub expired: bool,
  /// Who disabled it, if it is disabled.
  pub disabled_by: Option<String>,
  pub disabled: bool,
}

/// What following a link needs. Deliberately without metadata: no public
/// route ever reads that column.
#[derive(Debug, PartialEq)]
pub struct Target {
  pub url: String,
  pub headers: Vec<(String, String)>,
  pub ref_param: Option<String>,
}

/// The optional parts of a new link.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Extras<'a> {
  /// Unix seconds; `None` is never.
  pub expires_at: Option<i64>,
  /// Compact JSON, already validated.
  pub metadata: Option<&'a str>,
  pub ref_param: Option<&'a str>,
  pub pointable: bool,
  /// `None` is no limit.
  pub max_live_pointers: Option<u16>,
  pub max_total_pointers: Option<u16>,
}

/// What became of an attempt to create a link.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Created {
  Made,
  /// The slug is in use; try another.
  IdTaken,
  /// The owner already has as many unexpired links as they may.
  OverQuota,
}

/// What became of an attempt to disable or enable a link.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Switched {
  Changed,
  /// It was already so, or there is no such link.
  Unchanged,
  /// An admin disabled it, and the caller is not one.
  Held,
}

/// What became of an attempt to create a pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pointed {
  Made,
  /// The new slug is in use; try another.
  IdTaken,
  /// No such target.
  Missing,
  NotPointable,
  /// As many live pointers as the original allows.
  LiveLimit,
  /// As many pointers as the original allows have been made.
  TotalLimit,
}

// Matches rows that still redirect; ?N is the current time.
macro_rules! live {
  ($n:literal) => {
    concat!("(expires_at IS NULL OR expires_at > ?", $n, ")")
  };
}

// Matches rows that redirect: live, and not disabled. A disabled link is
// still "live" where pointers are counted, or disabling one would free a slot.
macro_rules! follows {
  ($n:literal) => {
    concat!(live!($n), " AND disabled_at IS NULL")
  };
}

impl Db {
  pub fn open(path: &str) -> rusqlite::Result<Self> {
    let conn = Connection::open(path)?;
    conn.execute(
      "CREATE TABLE IF NOT EXISTS links (
         id         TEXT PRIMARY KEY,
         url        TEXT NOT NULL,
         created_at TEXT NOT NULL,
         headers    TEXT NOT NULL DEFAULT '[]'
       )",
      [],
    )?;
    migrate(&conn)?;
    Ok(Db(Arc::new(Mutex::new(conn)), Arc::new(Hooks::default())))
  }

  /// Returns Ok(false) if `id` already exists. `headers_json` is a JSON array
  /// of [name, value] pairs (already validated by the caller). `owner` is
  /// `None` when auth is off. `expires_at` is unix seconds; `None` is never.
  pub fn insert(
    &self,
    id: &str,
    url: &str,
    headers_json: &str,
    owner: Option<Owner<'_>>,
    expires_at: Option<i64>,
  ) -> rusqlite::Result<bool> {
    let extras = Extras {
      expires_at,
      ..Extras::default()
    };
    self.insert_with(id, url, headers_json, owner, extras)
  }

  /// `insert`, with metadata and a ref parameter as well.
  pub fn insert_with(
    &self,
    id: &str,
    url: &str,
    headers_json: &str,
    owner: Option<Owner<'_>>,
    extras: Extras<'_>,
  ) -> rusqlite::Result<bool> {
    self
      .insert_within(id, url, headers_json, owner, extras, None)
      .map(|made| made == Created::Made)
  }

  /// `insert_with`, refused if the owner already has `quota` unexpired
  /// links. Counting and inserting are one transaction, so two requests
  /// cannot both take the last place.
  pub fn insert_within(
    &self,
    id: &str,
    url: &str,
    headers_json: &str,
    owner: Option<Owner<'_>>,
    extras: Extras<'_>,
    quota: Option<u32>,
  ) -> rusqlite::Result<Created> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let (Some(owner), Some(quota)) = (owner, quota) {
      if owned(&tx, owner.sub)? >= u64::from(quota) {
        return Ok(Created::OverQuota);
      }
    }
    // A slug that still names a family of pointers is not given out again,
    // even after the original it named is deleted.
    let n = tx.execute(
      "INSERT OR IGNORE INTO links
         (id, url, created_at, headers, owner_sub, owner_client, expires_at, metadata, ref_param,
          pointable, max_live_pointers, max_total_pointers)
       SELECT ?1, ?2, datetime('now'), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11
       WHERE NOT EXISTS (SELECT 1 FROM pointer_families WHERE root = ?1)",
      rusqlite::params![
        id,
        url,
        headers_json,
        owner.map(|o| o.sub),
        owner.map(|o| o.client),
        extras.expires_at,
        extras.metadata,
        extras.ref_param,
        extras.pointable,
        extras.max_live_pointers,
        extras.max_total_pointers
      ],
    )?;
    if n != 1 {
      return Ok(Created::IdTaken);
    }
    record(&tx, owner, "link.create", Some(id), None)?;
    announce(&tx, "link.created", snapshot(&tx, &self.1, id)?, owner)?;
    tx.commit()?;
    Ok(Created::Made)
  }

  /// How many unexpired links `sub` owns: what a quota counts.
  pub fn owned_links(&self, sub: &str) -> rusqlite::Result<u64> {
    owned(&self.0.lock().unwrap(), sub)
  }

  /// Create `id` as a pointer to `target`: a copy of everything the target
  /// carries except its owner and expiry, taken now, so it no longer
  /// depends on the target. A pointer to a pointer records the original,
  /// and the original's limits count every pointer in that family.
  pub fn insert_pointer(
    &self,
    id: &str,
    target: &str,
    owner: Owner<'_>,
    expires_at: Option<i64>,
  ) -> rusqlite::Result<Pointed> {
    let mut conn = self.0.lock().unwrap();
    // One write transaction: the checks and the insert cannot be split by
    // another writer, so the last slot is given out once.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let found = tx
      .query_row(
        "SELECT pointable, max_live_pointers, max_total_pointers, COALESCE(points_to, id)
         FROM links WHERE id = ?1",
        [target],
        |row| {
          Ok((
            row.get::<_, bool>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, String>(3)?,
          ))
        },
      )
      .optional()?;
    let Some((pointable, max_live, max_total, root)) = found else {
      return Ok(Pointed::Missing);
    };
    if !pointable {
      return Ok(Pointed::NotPointable);
    }
    // The total first: it is the limit that cannot be waited out.
    let counts = counts(&tx, &root)?;
    if max_total.is_some_and(|max| counts.total >= max as u64) {
      return Ok(Pointed::TotalLimit);
    }
    if max_live.is_some_and(|max| counts.live >= max as u64) {
      return Ok(Pointed::LiveLimit);
    }
    let n = tx.execute(
      "INSERT OR IGNORE INTO links
         (id, url, created_at, headers, owner_sub, owner_client, expires_at, metadata, ref_param,
          pointable, points_to, max_live_pointers, max_total_pointers)
       SELECT ?1, url, datetime('now'), headers, ?2, ?3, ?4, metadata, ref_param,
              pointable, ?6, max_live_pointers, max_total_pointers
       FROM links
       WHERE id = ?5 AND NOT EXISTS (SELECT 1 FROM pointer_families WHERE root = ?1)",
      rusqlite::params![id, owner.sub, owner.client, expires_at, target, root],
    )?;
    if n != 1 {
      return Ok(Pointed::IdTaken);
    }
    tx.execute(
      "INSERT INTO pointer_families (root, made) VALUES (?1, 1)
       ON CONFLICT(root) DO UPDATE SET made = made + 1",
      [&root],
    )?;
    record(
      &tx,
      Some(owner),
      "pointer.create",
      Some(id),
      Some(serde_json::json!({ "points_to": target })),
    )?;
    announce(
      &tx,
      "pointer.created",
      snapshot(&tx, &self.1, id)?,
      Some(owner),
    )?;
    tx.commit()?;
    Ok(Pointed::Made)
  }

  /// How many pointers the family of link `id` has: `id`'s own if it is an
  /// original, its original's if it is a pointer. `None` if there is no
  /// such link.
  pub fn pointer_counts(&self, id: &str) -> rusqlite::Result<Option<PointerCounts>> {
    let conn = self.0.lock().unwrap();
    let root: Option<String> = conn
      .query_row(
        "SELECT COALESCE(points_to, id) FROM links WHERE id = ?1",
        [id],
        |row| row.get(0),
      )
      .optional()?;
    root.map(|root| counts(&conn, &root)).transpose()
  }

  /// One link with its metadata, expired or not. The only query that reads
  /// the metadata column.
  pub fn get_detail(&self, id: &str) -> rusqlite::Result<Option<LinkDetail>> {
    let conn = self.0.lock().unwrap();
    let now = now();
    conn
      .query_row(
        "SELECT id, url, created_at, headers, owner_sub, owner_client, expires_at, ref_param,
                pointable, points_to, max_live_pointers, max_total_pointers, visits,
                last_visited_at, disabled_at, metadata
         FROM links WHERE id = ?1",
        [id],
        |row| {
          let metadata: Option<String> = row.get(15)?;
          Ok(LinkDetail {
            link: summary(row, now)?,
            metadata: metadata.and_then(|json| serde_json::from_str(&json).ok()),
            // For the route to fill in, for the callers who may see it.
            pointers: None,
          })
        },
      )
      .optional()
  }

  /// A link for managing (probing, deleting), whether or not it has expired.
  pub fn get_managed(&self, id: &str) -> rusqlite::Result<Option<Managed>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        "SELECT url, owner_sub, expires_at, disabled_by, disabled_at FROM links WHERE id = ?1",
        [id],
        |row| {
          Ok(Managed {
            url: row.get(0)?,
            owner_sub: row.get(1)?,
            expired: row.get::<_, Option<i64>>(2)?.is_some_and(|at| at <= now()),
            disabled_by: row.get(3)?,
            disabled: row.get::<_, Option<i64>>(4)?.is_some(),
          })
        },
      )
      .optional()
  }

  /// Newest first, expired links included (marked as such). `before` is the
  /// id of the last row of the previous page.
  pub fn list(
    &self,
    filter: ListFilter<'_>,
    before: Option<&str>,
    limit: u32,
  ) -> rusqlite::Result<Vec<LinkSummary>> {
    let owner = match filter {
      ListFilter::Owner(sub) => Some(sub),
      ListFilter::All => None,
    };
    let conn = self.0.lock().unwrap();
    let mut stmt = conn.prepare(
      "SELECT id, url, created_at, headers, owner_sub, owner_client, expires_at, ref_param,
              pointable, points_to, max_live_pointers, max_total_pointers, visits,
              last_visited_at, disabled_at
       FROM links
       WHERE (?1 IS NULL OR owner_sub = ?1)
         AND (?2 IS NULL OR rowid < (SELECT rowid FROM links WHERE id = ?2))
       ORDER BY rowid DESC LIMIT ?3",
    )?;
    let now = now();
    let rows = stmt.query_map(rusqlite::params![owner, before, limit], |row| {
      summary(row, now)
    })?;
    rows.collect()
  }

  /// Switch a link off (`on` false) or back on, with an admin's say.
  /// Returns whether that changed anything: disabling a disabled link keeps
  /// the first record of when and by whom, and enabling an enabled one does
  /// nothing.
  pub fn set_disabled(&self, id: &str, on: bool, actor: Owner<'_>) -> rusqlite::Result<bool> {
    self
      .switch(id, on, actor, true)
      .map(|done| done == Switched::Changed)
  }

  /// `set_disabled` for a caller who may not be an admin. The check that
  /// an owner is not undoing an admin's disable and the change itself are
  /// one transaction, so an admin disabling the link at the same moment
  /// cannot slip in between them.
  pub fn switch(
    &self,
    id: &str,
    on: bool,
    actor: Owner<'_>,
    admin: bool,
  ) -> rusqlite::Result<Switched> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let found: Option<(Option<String>, Option<String>, bool)> = tx
      .query_row(
        "SELECT owner_sub, disabled_by, disabled_at IS NOT NULL FROM links WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
      )
      .optional()?;
    let Some((owner, disabled_by, disabled)) = found else {
      return Ok(Switched::Unchanged);
    };
    if on && disabled && !admin && disabled_by != owner {
      return Ok(Switched::Held);
    }
    let n = if on {
      tx.execute(
        "UPDATE links SET disabled_at = NULL, disabled_by = NULL
         WHERE id = ?1 AND disabled_at IS NOT NULL",
        [id],
      )?
    } else {
      tx.execute(
        "UPDATE links SET disabled_by = ?2, disabled_at = ?3
         WHERE id = ?1 AND disabled_at IS NULL",
        rusqlite::params![id, actor.sub, now()],
      )?
    };
    if n == 1 {
      let action = if on { "link.enable" } else { "link.disable" };
      record(&tx, Some(actor), action, Some(id), others(owner, actor))?;
      let event = if on { "link.enabled" } else { "link.disabled" };
      announce(&tx, event, snapshot(&tx, &self.1, id)?, Some(actor))?;
    }
    tx.commit()?;
    Ok(if n == 1 {
      Switched::Changed
    } else {
      Switched::Unchanged
    })
  }

  /// `delete`, recorded as done by `actor`.
  pub fn delete_as(&self, id: &str, actor: Option<Owner<'_>>) -> rusqlite::Result<bool> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let found: Option<(String, Option<String>)> = tx
      .query_row(
        "SELECT COALESCE(points_to, id), owner_sub FROM links WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
      )
      .optional()?;
    let Some((root, owner)) = found else {
      return Ok(false);
    };
    announce(&tx, "link.deleted", snapshot(&tx, &self.1, id)?, actor)?;
    remove(&tx, id, &root)?;
    if let Some(actor) = actor {
      record(
        &tx,
        Some(actor),
        "link.delete",
        Some(id),
        others(owner, actor),
      )?;
    }
    tx.commit()?;
    Ok(true)
  }

  /// Delete links that expired more than `secs` seconds ago, at most
  /// `limit` of them, oldest first, and return their slugs. Disabled links
  /// are left: disabling is for keeping the record. With `dry_run` nothing
  /// is deleted. A purge that deleted anything is one audit entry.
  pub fn purge_expired(
    &self,
    secs: i64,
    limit: u32,
    dry_run: bool,
  ) -> rusqlite::Result<Vec<String>> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let due: Vec<(String, String)> = {
      let mut stmt = tx.prepare(
        "SELECT id, COALESCE(points_to, id) FROM links
         WHERE expires_at IS NOT NULL AND expires_at <= ?1 AND disabled_at IS NULL
         ORDER BY expires_at, rowid LIMIT ?2",
      )?;
      let rows = stmt.query_map(rusqlite::params![now() - secs, limit], |row| {
        Ok((row.get(0)?, row.get(1)?))
      })?;
      rows.collect::<rusqlite::Result<_>>()?
    };
    if !dry_run && !due.is_empty() {
      for (id, root) in &due {
        announce(&tx, "link.purged", snapshot(&tx, &self.1, id)?, None)?;
        remove(&tx, id, root)?;
      }
      record(
        &tx,
        Some(SYSTEM),
        "link.purge",
        None,
        Some(serde_json::json!({ "count": due.len() })),
      )?;
      tx.commit()?;
    }
    Ok(due.into_iter().map(|(id, _)| id).collect())
  }

  /// Queue changes for the webhook from now on. `metadata`: whether events
  /// carry each link's metadata.
  pub fn enable_webhooks(&self, metadata: bool) {
    self.1.metadata.store(metadata, Ordering::Relaxed);
    self.1.on.store(true, Ordering::Relaxed);
  }

  /// Announce links that have expired since the last call: one
  /// `link.expired` event each, at most `limit`. Expiry is not a change
  /// anyone makes, so it is found by looking. Links are marked as announced
  /// whether or not webhooks are on, so switching them on replays nothing.
  pub fn announce_expired(&self, limit: u32) -> rusqlite::Result<usize> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let due: Vec<String> = {
      let mut stmt = tx.prepare(
        "SELECT id FROM links
         WHERE expiry_announced = 0 AND expires_at IS NOT NULL AND expires_at <= ?1
         ORDER BY expires_at LIMIT ?2",
      )?;
      let rows = stmt.query_map(rusqlite::params![now(), limit], |row| row.get(0))?;
      rows.collect::<rusqlite::Result<_>>()?
    };
    for id in &due {
      announce(&tx, "link.expired", snapshot(&tx, &self.1, id)?, None)?;
      tx.execute("UPDATE links SET expiry_announced = 1 WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(due.len())
  }

  /// Queued webhook deliveries that are due, oldest first.
  pub fn due_webhooks(&self, limit: u32) -> rusqlite::Result<Vec<Delivery>> {
    let conn = self.0.lock().unwrap();
    let mut stmt = conn.prepare(
      "SELECT id, event, body, attempts, created_at FROM webhook_outbox
       WHERE next_try_at <= ?1 ORDER BY id LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![now(), limit], |row| {
      Ok(Delivery {
        id: row.get(0)?,
        event: row.get(1)?,
        body: row.get(2)?,
        attempts: row.get(3)?,
        created_at: row.get(4)?,
      })
    })?;
    rows.collect()
  }

  /// A delivery was accepted, or is given up on: forget it.
  pub fn webhook_done(&self, id: i64) -> rusqlite::Result<()> {
    let conn = self.0.lock().unwrap();
    conn.execute("DELETE FROM webhook_outbox WHERE id = ?1", [id])?;
    Ok(())
  }

  /// A delivery failed: try again `wait_secs` from now.
  pub fn webhook_failed(&self, id: i64, wait_secs: i64) -> rusqlite::Result<()> {
    let conn = self.0.lock().unwrap();
    conn.execute(
      "UPDATE webhook_outbox SET attempts = attempts + 1, next_try_at = ?2 WHERE id = ?1",
      rusqlite::params![id, now() + wait_secs],
    )?;
    Ok(())
  }

  /// Everything needed to rebuild the links elsewhere: one JSON object per
  /// link (`"type": "link"`, in creation order) and per pointer family
  /// (`"type": "family"`). The audit log and queued webhooks are not part
  /// of it. Recorded in the audit log, since it copies every owner's
  /// destinations and metadata.
  pub fn export(&self) -> rusqlite::Result<Vec<serde_json::Value>> {
    let mut conn = self.0.lock().unwrap();
    let tx = conn.transaction()?;
    let mut out: Vec<serde_json::Value> = Vec::new();
    {
      let mut stmt = tx.prepare(&format!(
        "SELECT {} FROM links ORDER BY rowid",
        EXPORT_COLUMNS.join(", ")
      ))?;
      let mut rows = stmt.query([])?;
      while let Some(row) = rows.next()? {
        let mut link = serde_json::Map::new();
        link.insert("type".into(), "link".into());
        for (i, name) in EXPORT_COLUMNS.iter().enumerate() {
          let value = match row.get_ref(i)? {
            rusqlite::types::ValueRef::Null => serde_json::Value::Null,
            rusqlite::types::ValueRef::Integer(n) => n.into(),
            rusqlite::types::ValueRef::Text(text) => {
              let text = String::from_utf8_lossy(text);
              // Stored as JSON text; exported as the JSON it is.
              if JSON_COLUMNS.contains(name) {
                serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
              } else {
                text.into_owned().into()
              }
            }
            _ => serde_json::Value::Null,
          };
          link.insert((*name).into(), value);
        }
        out.push(link.into());
      }
    }
    let links = out.len();
    {
      let mut stmt = tx.prepare("SELECT root, made FROM pointer_families ORDER BY root")?;
      let rows = stmt.query_map([], |row| {
        Ok(serde_json::json!({
          "type": "family",
          "root": row.get::<_, String>(0)?,
          "made": row.get::<_, i64>(1)?,
        }))
      })?;
      for family in rows {
        out.push(family?);
      }
    }
    record(
      &tx,
      Some(SYSTEM),
      "links.export",
      None,
      Some(serde_json::json!({ "count": links })),
    )?;
    tx.commit()?;
    Ok(out)
  }

  /// Add exported `rows` to this database, all or none. A link whose slug
  /// is in use here (by a link, or by a family of pointers) is a conflict:
  /// with `skip` it is left out and counted, otherwise the import fails.
  /// Slugs, owners, times, counts and state are kept as exported.
  pub fn import(&self, rows: &[serde_json::Value], skip: bool) -> Result<Imported, String> {
    let fail = |e: rusqlite::Error| format!("database error: {e}");
    let mut conn = self.0.lock().unwrap();
    let tx = conn
      .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
      .map_err(fail)?;
    let mut done = Imported::default();
    // The slugs this database uses before anything is added: as links, and
    // as the roots of pointer families. Decided up front, so what the
    // import itself adds is never mistaken for a conflict.
    let mut in_use = std::collections::HashSet::new();
    for row in rows.iter().filter(|row| row["type"] == "link") {
      for slug in [row["id"].as_str(), row["points_to"].as_str()]
        .into_iter()
        .flatten()
      {
        let taken: bool = tx
          .query_row(
            "SELECT EXISTS (SELECT 1 FROM links WHERE id = ?1 OR points_to = ?1)
                 OR EXISTS (SELECT 1 FROM pointer_families WHERE root = ?1)",
            [slug],
            |r| r.get(0),
          )
          .map_err(fail)?;
        if taken {
          in_use.insert(slug.to_string());
        }
      }
    }
    for (n, row) in rows.iter().enumerate() {
      let at = |why: &str| format!("record {}: {why}", n + 1);
      match row["type"].as_str() {
        Some("link") => {
          let id = row["id"]
            .as_str()
            .ok_or_else(|| at("a link without an id"))?;
          let plain = !id.is_empty()
            && id.len() <= lonk_core::MAX_SLUG_LEN
            && id
              .bytes()
              .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
          if !plain {
            return Err(at(&format!("{id:?} is not a slug")));
          }
          let url = row["url"]
            .as_str()
            .ok_or_else(|| at("a link without a url"))?;
          lonk_core::validate_url(url).map_err(|e| at(&format!("{id}: {e}")))?;
          if !row["created_at"].is_string() || !row["headers"].is_array() {
            return Err(at(&format!("{id}: created_at or headers is missing")));
          }
          // Its own slug, or the slug of the family it would join: a
          // pointer must not be counted with pointers that are not its kin.
          let clash = [Some(id), row["points_to"].as_str()]
            .into_iter()
            .flatten()
            .find(|slug| in_use.contains(*slug));
          if clash.is_some() && skip {
            done.skipped += 1;
            continue;
          }
          if let Some(slug) = clash {
            return Err(at(&format!(
              "{id}: the slug {slug} is already in use here (--on-conflict skip leaves such links out)"
            )));
          }
          let values: Vec<rusqlite::types::Value> = EXPORT_COLUMNS
            .iter()
            .map(|name| match &row[*name] {
              serde_json::Value::Null => rusqlite::types::Value::Null,
              json if JSON_COLUMNS.contains(name) => rusqlite::types::Value::Text(json.to_string()),
              serde_json::Value::String(text) => rusqlite::types::Value::Text(text.clone()),
              serde_json::Value::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
              other => rusqlite::types::Value::Integer(other.as_i64().unwrap_or(0)),
            })
            .collect();
          // Columns that cannot be NULL fall back to their defaults when
          // the export is from a version that did not have them.
          let sql = format!(
            "INSERT INTO links ({}) VALUES ({})",
            EXPORT_COLUMNS.join(", "),
            EXPORT_COLUMNS
              .iter()
              .enumerate()
              .map(
                |(i, name)| match NOT_NULL_DEFAULTS.iter().find(|(n, _)| n == name) {
                  Some((_, default)) => format!("COALESCE(?{}, {default})", i + 1),
                  None => format!("?{}", i + 1),
                }
              )
              .collect::<Vec<_>>()
              .join(", ")
          );
          tx.execute(&sql, rusqlite::params_from_iter(values))
            .map_err(|e| at(&format!("{id}: {e}")))?;
          done.links += 1;
        }
        Some("family") => {
          let root = row["root"]
            .as_str()
            .ok_or_else(|| at("a family without a root"))?;
          let made = row["made"]
            .as_i64()
            .ok_or_else(|| at("a family without a count"))?;
          // Kept only if a member came with it; a skipped family's count
          // stays whatever this database already has.
          if !in_use.contains(root) {
            tx.execute(
              "INSERT OR IGNORE INTO pointer_families (root, made)
               SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM links WHERE id = ?1 OR points_to = ?1)",
              rusqlite::params![root, made],
            )
            .map_err(fail)?;
          }
        }
        _ => return Err(at("neither a link nor a family")),
      }
    }
    record(
      &tx,
      Some(SYSTEM),
      "links.import",
      None,
      Some(serde_json::json!({ "count": done.links, "skipped": done.skipped })),
    )
    .map_err(fail)?;
    tx.commit().map_err(fail)?;
    Ok(done)
  }

  /// The audit log, newest first. `before` is the id of the last entry of
  /// the previous page.
  pub fn audit(
    &self,
    filter: AuditFilter<'_>,
    before: Option<i64>,
    limit: u32,
  ) -> rusqlite::Result<Vec<AuditEntry>> {
    let conn = self.0.lock().unwrap();
    let mut stmt = conn.prepare(
      "SELECT id, at, actor_sub, actor_client, action, link_id, detail FROM audit
       WHERE (?1 IS NULL OR link_id = ?1) AND (?2 IS NULL OR actor_sub = ?2)
         AND (?3 IS NULL OR action = ?3) AND (?4 IS NULL OR id < ?4)
       ORDER BY id DESC LIMIT ?5",
    )?;
    let rows = stmt.query_map(
      rusqlite::params![filter.link, filter.actor, filter.action, before, limit],
      |row| {
        let detail: Option<String> = row.get(6)?;
        Ok(AuditEntry {
          id: row.get(0)?,
          at: lonk_core::expiry::format_utc(row.get(1)?),
          actor_sub: row.get(2)?,
          actor_client: row.get(3)?,
          action: row.get(4)?,
          link_id: row.get(5)?,
          detail: detail.and_then(|json| serde_json::from_str(&json).ok()),
        })
      },
    )?;
    rows.collect()
  }

  /// Drop audit entries older than `secs` seconds. Returns how many.
  pub fn trim_audit(&self, secs: i64) -> rusqlite::Result<usize> {
    let conn = self.0.lock().unwrap();
    conn.execute("DELETE FROM audit WHERE at < ?1", [now() - secs])
  }

  /// Returns Ok(false) if there was no such link.
  pub fn delete(&self, id: &str) -> rusqlite::Result<bool> {
    self.delete_as(id, None)
  }

  /// The destination of a link that still redirects.
  pub fn get_url(&self, id: &str) -> rusqlite::Result<Option<String>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        concat!("SELECT url FROM links WHERE id = ?1 AND ", follows!(2)),
        rusqlite::params![id, now()],
        |row| row.get(0),
      )
      .optional()
  }

  /// How often the links of `id`'s family (the original and its pointers)
  /// have been followed, all together. `None` if there is no such link.
  pub fn family_visits(&self, id: &str) -> rusqlite::Result<Option<u64>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        "SELECT (SELECT COALESCE(SUM(visits), 0) FROM links
                 WHERE id = root.slug OR points_to = root.slug)
         FROM (SELECT COALESCE(points_to, id) AS slug FROM links WHERE id = ?1) AS root",
        [id],
        |row| row.get::<_, i64>(0),
      )
      .optional()
      .map(|n| n.map(|n| n as u64))
  }

  /// What following a link that still redirects needs, counting the visit.
  pub fn visit(&self, id: &str) -> rusqlite::Result<Option<Target>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        concat!(
          "UPDATE links SET visits = visits + 1, last_visited_at = ?2 WHERE id = ?1 AND ",
          follows!(2),
          " RETURNING url, headers, ref_param"
        ),
        rusqlite::params![id, now()],
        |row| {
          Ok(Target {
            url: row.get(0)?,
            headers: serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or_default(),
            ref_param: row.get(2)?,
          })
        },
      )
      .optional()
  }

  /// What following a link that still redirects needs, without counting.
  pub fn get_link(&self, id: &str) -> rusqlite::Result<Option<Target>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        concat!(
          "SELECT url, headers, ref_param FROM links WHERE id = ?1 AND ",
          follows!(2)
        ),
        rusqlite::params![id, now()],
        |row| {
          Ok(Target {
            url: row.get(0)?,
            headers: serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or_default(),
            ref_param: row.get(2)?,
          })
        },
      )
      .optional()
  }
}

fn owned(conn: &Connection, sub: &str) -> rusqlite::Result<u64> {
  conn
    .query_row(
      concat!(
        "SELECT COUNT(*) FROM links WHERE owner_sub = ?1 AND ",
        live!(2)
      ),
      rusqlite::params![sub, now()],
      |row| row.get::<_, i64>(0),
    )
    .map(|n| n as u64)
}

/// What an import did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Imported {
  pub links: usize,
  /// Left out because their slug was in use.
  pub skipped: usize,
}

/// The columns of `links` an export carries: all of them.
const EXPORT_COLUMNS: &[&str] = &[
  "id",
  "url",
  "created_at",
  "headers",
  "owner_sub",
  "owner_client",
  "expires_at",
  "metadata",
  "ref_param",
  "pointable",
  "points_to",
  "max_live_pointers",
  "max_total_pointers",
  "visits",
  "last_visited_at",
  "disabled_at",
  "disabled_by",
  "expiry_announced",
];
/// Those of them that hold JSON text.
const JSON_COLUMNS: &[&str] = &["headers", "metadata"];
/// Those of them that cannot be NULL, with what a missing value becomes.
const NOT_NULL_DEFAULTS: &[(&str, &str)] = &[
  ("headers", "'[]'"),
  ("pointable", "0"),
  ("visits", "0"),
  ("expiry_announced", "0"),
];

/// The actor of what the server does by itself.
pub const SYSTEM: Owner<'static> = Owner {
  sub: "lonkd",
  client: "lonkd",
};

/// Delete link `id`, whose family is `root`, and the family's record if
/// that was its last member: the count of pointers made outlives each
/// pointer, but with nothing left to point at it has nothing left to limit.
fn remove(conn: &Connection, id: &str, root: &str) -> rusqlite::Result<()> {
  conn.execute("DELETE FROM links WHERE id = ?1", [id])?;
  conn.execute(
    "DELETE FROM pointer_families
     WHERE root = ?1 AND NOT EXISTS (SELECT 1 FROM links WHERE id = ?1 OR points_to = ?1)",
    [root],
  )?;
  Ok(())
}

/// What an audit entry says when the actor acted on a link that is not
/// theirs: whose it is (`null` for a link with no owner).
fn others(owner: Option<String>, actor: Owner<'_>) -> Option<serde_json::Value> {
  (owner.as_deref() != Some(actor.sub)).then(|| serde_json::json!({ "owner": owner }))
}

/// Live and ever-made pointers of the original with slug `root`.
fn counts(conn: &Connection, root: &str) -> rusqlite::Result<PointerCounts> {
  let live: i64 = conn.query_row(
    concat!(
      "SELECT COUNT(*) FROM links WHERE points_to = ?1 AND ",
      live!(2)
    ),
    rusqlite::params![root, now()],
    |row| row.get(0),
  )?;
  let made: Option<i64> = conn
    .query_row(
      "SELECT made FROM pointer_families WHERE root = ?1",
      [root],
      |row| row.get(0),
    )
    .optional()?;
  Ok(PointerCounts {
    live: live as u64,
    total: made.unwrap_or(0) as u64,
  })
}

/// A row selected as `id, url, created_at, headers, owner_sub, owner_client,
/// expires_at, ref_param, pointable, points_to, max_live_pointers,
/// max_total_pointers, visits, last_visited_at, disabled_at`.
fn summary(row: &rusqlite::Row<'_>, now: i64) -> rusqlite::Result<LinkSummary> {
  let expires_at: Option<i64> = row.get(6)?;
  Ok(LinkSummary {
    id: row.get(0)?,
    url: row.get(1)?,
    created_at: row.get(2)?,
    headers: serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default(),
    owner_sub: row.get(4)?,
    owner_client: row.get(5)?,
    expires_at: expires_at.map(lonk_core::expiry::format_utc),
    expired: expires_at.is_some_and(|at| at <= now),
    ref_param: row.get(7)?,
    pointable: row.get(8)?,
    points_to: row.get(9)?,
    max_live_pointers: row.get(10)?,
    max_total_pointers: row.get(11)?,
    visits: Some(VisitCounts {
      count: row.get::<_, i64>(12)? as u64,
      last: row
        .get::<_, Option<i64>>(13)?
        .map(lonk_core::expiry::format_utc),
      family: None,
    }),
    disabled: row.get::<_, Option<i64>>(14)?.is_some(),
  })
}

const SLUG_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

pub fn gen_slug(len: usize) -> String {
  let mut rng = rand::thread_rng();
  (0..len)
    .map(|_| SLUG_CHARS[rng.gen_range(0..SLUG_CHARS.len())] as char)
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn insert_then_get_roundtrip() {
    let db = Db::open(":memory:").unwrap();
    assert!(db
      .insert("abc1234", "https://example.com/", "[]", None, None)
      .unwrap());
    assert_eq!(
      db.get_url("abc1234").unwrap(),
      Some("https://example.com/".to_string())
    );
  }

  #[test]
  fn get_unknown_id_is_none() {
    let db = Db::open(":memory:").unwrap();
    assert_eq!(db.get_url("nope").unwrap(), None);
  }

  #[test]
  fn insert_duplicate_id_returns_false() {
    let db = Db::open(":memory:").unwrap();
    assert!(db
      .insert("abc1234", "https://example.com/", "[]", None, None)
      .unwrap());
    assert!(!db
      .insert("abc1234", "https://other.example/", "[]", None, None)
      .unwrap());
    // original mapping is untouched
    assert_eq!(
      db.get_url("abc1234").unwrap(),
      Some("https://example.com/".to_string())
    );
  }

  #[test]
  fn gen_slug_has_len_and_charset() {
    let slug = gen_slug(7);
    assert_eq!(slug.len(), 7);
    assert!(slug.bytes().all(|b| SLUG_CHARS.contains(&b)));
  }

  #[test]
  fn get_link_returns_url_and_headers() {
    let db = Db::open(":memory:").unwrap();
    let headers = r#"[["Set-Cookie","a=1"],["Set-Cookie","b=2"],["X-Demo","x"]]"#;
    assert!(db
      .insert("abc1234", "https://example.com/", headers, None, None)
      .unwrap());
    let target = db.get_link("abc1234").unwrap().unwrap();
    assert_eq!(target.url, "https://example.com/");
    assert_eq!(target.ref_param, None);
    assert_eq!(
      target.headers,
      vec![
        ("Set-Cookie".to_string(), "a=1".to_string()),
        ("Set-Cookie".to_string(), "b=2".to_string()),
        ("X-Demo".to_string(), "x".to_string()),
      ]
    );
  }

  const ALICE: Owner<'static> = Owner {
    sub: "sub-alice",
    client: "machine-a",
  };
  const BOB: Owner<'static> = Owner {
    sub: "sub-bob",
    client: "machine-b",
  };

  fn ids(rows: &[LinkSummary]) -> Vec<&str> {
    rows.iter().map(|r| r.id.as_str()).collect()
  }

  #[test]
  fn migration_upgrades_a_pre_ownership_database_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let path = path.to_str().unwrap();
    {
      // The schema lonkd shipped before ownership existed.
      let conn = Connection::open(path).unwrap();
      conn
        .execute_batch(
          "CREATE TABLE links (
             id TEXT PRIMARY KEY, url TEXT NOT NULL, created_at TEXT NOT NULL,
             headers TEXT NOT NULL DEFAULT '[]');
           INSERT INTO links (id, url, created_at) VALUES ('old0001', 'https://old.example/', '2026-01-01 00:00:00');",
        )
        .unwrap();
    }
    for _ in 0..2 {
      // Twice: the second open must be a no-op, not a failed ALTER.
      let db = Db::open(path).unwrap();
      assert_eq!(
        db.get_managed("old0001").unwrap(),
        Some(Managed {
          url: "https://old.example/".to_string(),
          owner_sub: None,
          expired: false,
          disabled_by: None,
          disabled: false,
        })
      );
      let version: i64 = db
        .0
        .lock()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
      assert_eq!(version, SCHEMA_VERSION);
    }
    let db = Db::open(path).unwrap();
    assert!(db
      .insert("new0001", "https://new.example/", "[]", Some(ALICE), None)
      .unwrap());
    assert_eq!(
      ids(&db.list(ListFilter::All, None, 10).unwrap()),
      ["new0001", "old0001"]
    );
  }

  #[test]
  fn insert_records_owner_and_list_filters_by_it() {
    let db = Db::open(":memory:").unwrap();
    db.insert("a000001", "https://a.example/1", "[]", Some(ALICE), None)
      .unwrap();
    db.insert("b000001", "https://b.example/1", "[]", Some(BOB), None)
      .unwrap();
    db.insert("n000001", "https://n.example/1", "[]", None, None)
      .unwrap();
    db.insert(
      "a000002",
      "https://a.example/2",
      r#"[["X-A","1"]]"#,
      Some(ALICE),
      None,
    )
    .unwrap();

    let mine = db.list(ListFilter::Owner("sub-alice"), None, 10).unwrap();
    assert_eq!(ids(&mine), ["a000002", "a000001"]);
    assert_eq!(mine[0].owner_client.as_deref(), Some("machine-a"));
    assert_eq!(mine[0].headers, vec![("X-A".to_string(), "1".to_string())]);
    assert_eq!(mine[0].created_at.len(), "2026-01-02 03:04:05".len());

    let all = db.list(ListFilter::All, None, 10).unwrap();
    assert_eq!(ids(&all), ["a000002", "n000001", "b000001", "a000001"]);
    assert_eq!(all[1].owner_sub, None);

    assert_eq!(
      db.get_managed("b000001")
        .unwrap()
        .unwrap()
        .owner_sub
        .as_deref(),
      Some("sub-bob")
    );
    assert!(db
      .list(ListFilter::Owner("nobody"), None, 10)
      .unwrap()
      .is_empty());
  }

  #[test]
  fn list_pages_with_limit_and_before() {
    let db = Db::open(":memory:").unwrap();
    for n in 1..=5 {
      db.insert(
        &format!("a00000{n}"),
        "https://a.example/",
        "[]",
        Some(ALICE),
        None,
      )
      .unwrap();
    }
    let filter = ListFilter::Owner("sub-alice");
    let first = db.list(filter, None, 2).unwrap();
    assert_eq!(ids(&first), ["a000005", "a000004"]);
    let second = db.list(filter, Some("a000004"), 2).unwrap();
    assert_eq!(ids(&second), ["a000003", "a000002"]);
    let third = db.list(filter, Some("a000002"), 2).unwrap();
    assert_eq!(ids(&third), ["a000001"]);
    assert!(db.list(filter, Some("nosuch1"), 2).unwrap().is_empty());
  }

  #[test]
  fn delete_removes_only_that_link() {
    let db = Db::open(":memory:").unwrap();
    db.insert("a000001", "https://a.example/", "[]", Some(ALICE), None)
      .unwrap();
    db.insert("a000002", "https://a.example/", "[]", Some(ALICE), None)
      .unwrap();
    assert!(db.delete("a000001").unwrap());
    assert!(!db.delete("a000001").unwrap());
    assert_eq!(db.get_url("a000001").unwrap(), None);
    assert!(db.get_url("a000002").unwrap().is_some());
  }

  #[test]
  fn expired_links_stop_redirecting_but_stay_manageable() {
    let db = Db::open(":memory:").unwrap();
    let url = "https://a.example/";
    db.insert("never01", url, "[]", Some(ALICE), None).unwrap();
    db.insert("later01", url, "[]", Some(ALICE), Some(now() + 3600))
      .unwrap();
    db.insert("past001", url, "[]", Some(ALICE), Some(now() - 1))
      .unwrap();
    // Expiring this very second counts as expired.
    db.insert("now0001", url, "[]", Some(ALICE), Some(now()))
      .unwrap();

    for live in ["never01", "later01"] {
      assert!(db.get_url(live).unwrap().is_some(), "{live}");
      assert!(db.get_link(live).unwrap().is_some(), "{live}");
      assert!(!db.get_managed(live).unwrap().unwrap().expired, "{live}");
    }
    for dead in ["past001", "now0001"] {
      assert_eq!(db.get_url(dead).unwrap(), None, "{dead}");
      assert_eq!(db.get_link(dead).unwrap(), None, "{dead}");
      assert!(db.get_managed(dead).unwrap().unwrap().expired, "{dead}");
    }

    let rows = db.list(ListFilter::Owner("sub-alice"), None, 10).unwrap();
    assert_eq!(ids(&rows), ["now0001", "past001", "later01", "never01"]);
    assert_eq!(
      rows.iter().map(|r| r.expired).collect::<Vec<_>>(),
      [true, true, false, false]
    );
    assert_eq!(rows[3].expires_at, None);
    assert_eq!(
      rows[2].expires_at.as_ref().unwrap().len(),
      rows[2].created_at.len()
    );

    // An expired link can still be deleted, and its slug is not handed out
    // again while the row exists.
    assert!(!db.insert("past001", url, "[]", None, None).unwrap());
    assert!(db.delete("past001").unwrap());
  }

  #[test]
  fn metadata_and_ref_are_stored_and_only_detail_returns_metadata() {
    let db = Db::open(":memory:").unwrap();
    let extras = Extras {
      expires_at: Some(now() - 1),
      metadata: Some(r#"{"order":7}"#),
      ref_param: Some("src"),
      ..Extras::default()
    };
    db.insert_with("m000001", "https://a.example/", "[]", Some(ALICE), extras)
      .unwrap();
    db.insert("p000001", "https://a.example/", "[]", Some(ALICE), None)
      .unwrap();

    // Expired links are still looked up; the route decides who sees them.
    let detail = db.get_detail("m000001").unwrap().unwrap();
    assert_eq!(detail.metadata, Some(serde_json::json!({"order": 7})));
    assert_eq!(detail.link.ref_param.as_deref(), Some("src"));
    assert_eq!(detail.link.owner_sub.as_deref(), Some("sub-alice"));
    assert!(detail.link.expired);

    let plain = db.get_detail("p000001").unwrap().unwrap();
    assert_eq!((plain.metadata, plain.link.ref_param), (None, None));
    assert_eq!(db.get_detail("nope").unwrap(), None);

    let rows = db.list(ListFilter::All, None, 10).unwrap();
    assert_eq!(rows[1].ref_param.as_deref(), Some("src"));
    assert!(!serde_json::to_string(&rows).unwrap().contains("order"));
  }

  #[test]
  fn a_pointer_is_a_copy_that_outlives_its_target() {
    let db = Db::open(":memory:").unwrap();
    let extras = Extras {
      expires_at: Some(now() - 1),
      metadata: Some(r#"{"order":7}"#),
      ref_param: Some("src"),
      pointable: true,
      ..Extras::default()
    };
    let headers = r#"[["X-Demo","x"]]"#;
    db.insert_with(
      "orig001",
      "https://a.example/",
      headers,
      Some(ALICE),
      extras,
    )
    .unwrap();
    db.insert("closed1", "https://a.example/", "[]", Some(ALICE), None)
      .unwrap();
    assert_eq!(db.get_link("orig001").unwrap(), None, "expired");

    let point = |id: &str, target: &str| db.insert_pointer(id, target, BOB, None).unwrap();
    assert_eq!(point("ptr0001", "orig001"), Pointed::Made);
    // Not without the target's consent, not to nothing, not over a taken slug.
    assert_eq!(point("ptr0002", "closed1"), Pointed::NotPointable);
    assert_eq!(point("ptr0002", "nosuch1"), Pointed::Missing);
    assert_eq!(point("closed1", "orig001"), Pointed::IdTaken);

    let target = db.get_link("ptr0001").unwrap().unwrap();
    assert_eq!(target.url, "https://a.example/");
    assert_eq!(target.headers, vec![("X-Demo".into(), "x".into())]);
    assert_eq!(target.ref_param.as_deref(), Some("src"));
    let detail = db.get_detail("ptr0001").unwrap().unwrap();
    assert_eq!(detail.metadata, Some(serde_json::json!({"order": 7})));
    assert_eq!(detail.link.points_to.as_deref(), Some("orig001"));
    assert_eq!(detail.link.owner_sub.as_deref(), Some("sub-bob"));
    assert!(detail.link.pointable && !detail.link.expired);
    assert_eq!(detail.link.expires_at, None);

    // A pointer to a pointer records the original, and none of them needs
    // the original to still exist.
    assert_eq!(
      db.insert_pointer("ptr0003", "ptr0001", ALICE, Some(now() + 60))
        .unwrap(),
      Pointed::Made
    );
    assert!(db.delete("orig001").unwrap());
    assert!(db.delete("ptr0001").unwrap());
    let last = db.get_detail("ptr0003").unwrap().unwrap();
    assert_eq!(last.link.points_to.as_deref(), Some("orig001"));
    assert_eq!(last.metadata, Some(serde_json::json!({"order": 7})));
    assert!(db.get_link("ptr0003").unwrap().is_some());
  }

  /// A pointable link with the given limits.
  fn limited(db: &Db, id: &str, live: Option<u16>, total: Option<u16>) {
    let extras = Extras {
      pointable: true,
      max_live_pointers: live,
      max_total_pointers: total,
      ..Extras::default()
    };
    assert!(db
      .insert_with(id, "https://a.example/", "[]", Some(ALICE), extras)
      .unwrap());
  }

  fn counts_of(db: &Db, id: &str) -> (u64, u64) {
    let c = db.pointer_counts(id).unwrap().unwrap();
    (c.live, c.total)
  }

  #[test]
  fn the_live_limit_counts_pointers_that_still_redirect() {
    let db = Db::open(":memory:").unwrap();
    limited(&db, "orig001", Some(2), None);
    let point = |id: &str, target: &str, expires_at: Option<i64>| {
      db.insert_pointer(id, target, BOB, expires_at).unwrap()
    };
    assert_eq!(point("ptr0001", "orig001", None), Pointed::Made);
    // A pointer of a pointer uses the original's second slot.
    assert_eq!(point("ptr0002", "ptr0001", None), Pointed::Made);
    let second = db.get_detail("ptr0002").unwrap().unwrap().link;
    assert_eq!(second.max_live_pointers, Some(2));
    assert_eq!(second.max_total_pointers, None);
    // Full, whichever member is pointed at.
    for target in ["orig001", "ptr0001", "ptr0002"] {
      assert_eq!(point("ptr0003", target, None), Pointed::LiveLimit);
    }
    assert_eq!(
      counts_of(&db, "orig001"),
      (2, 2),
      "a refusal counts for nothing"
    );

    // Deleting a pointer frees a slot; one that has expired never held one.
    assert!(db.delete("ptr0001").unwrap());
    assert_eq!(point("ptr0003", "orig001", Some(now() - 1)), Pointed::Made);
    assert_eq!(point("ptr0004", "orig001", None), Pointed::Made);
    assert_eq!(point("ptr0005", "orig001", None), Pointed::LiveLimit);
    assert_eq!(counts_of(&db, "ptr0004"), (2, 4));

    // The limit outlives the original.
    assert!(db.delete("orig001").unwrap());
    assert_eq!(point("ptr0005", "ptr0004", None), Pointed::LiveLimit);
    assert!(db.delete("ptr0002").unwrap());
    assert_eq!(point("ptr0005", "ptr0004", None), Pointed::Made);
    assert_eq!(
      db.get_detail("ptr0005")
        .unwrap()
        .unwrap()
        .link
        .points_to
        .as_deref(),
      Some("orig001")
    );
  }

  #[test]
  fn the_total_limit_counts_every_pointer_ever_made() {
    let db = Db::open(":memory:").unwrap();
    limited(&db, "orig001", None, Some(2));
    let point = |id: &str, target: &str, expires_at: Option<i64>| {
      db.insert_pointer(id, target, BOB, expires_at).unwrap()
    };
    assert_eq!(counts_of(&db, "orig001"), (0, 0));
    assert_eq!(point("ptr0001", "orig001", Some(now() - 1)), Pointed::Made);
    assert_eq!(point("ptr0002", "ptr0001", None), Pointed::Made);
    assert_eq!(point("ptr0003", "orig001", None), Pointed::TotalLimit);
    // Neither expiry nor deletion gives a slot back.
    assert!(db.delete("ptr0001").unwrap());
    assert!(db.delete("ptr0002").unwrap());
    assert_eq!(counts_of(&db, "orig001"), (0, 2));
    assert_eq!(point("ptr0003", "orig001", None), Pointed::TotalLimit);
    assert_eq!(counts_of(&db, "orig001"), (0, 2));
    assert_eq!(db.pointer_counts("nosuch1").unwrap(), None);
  }

  #[test]
  fn with_both_limits_the_total_is_reported_first_and_no_limit_means_none() {
    let db = Db::open(":memory:").unwrap();
    limited(&db, "both001", Some(1), Some(1));
    limited(&db, "free001", None, None);
    let point = |id: &str, target: &str| db.insert_pointer(id, target, BOB, None).unwrap();
    assert_eq!(point("ptr0001", "both001"), Pointed::Made);
    assert_eq!(point("ptr0002", "both001"), Pointed::TotalLimit);
    for n in 0..20 {
      assert_eq!(point(&format!("free1{n:02}"), "free001"), Pointed::Made);
    }
    assert_eq!(counts_of(&db, "free001"), (20, 20));
    // One family's count is not another's.
    assert_eq!(counts_of(&db, "both001"), (1, 1));
  }

  #[test]
  fn a_slug_that_names_a_family_is_not_given_out_again() {
    let db = Db::open(":memory:").unwrap();
    limited(&db, "orig001", None, Some(1));
    limited(&db, "other01", None, None);
    let point = |id: &str, target: &str| db.insert_pointer(id, target, BOB, None).unwrap();
    assert_eq!(point("ptr0001", "orig001"), Pointed::Made);
    assert!(db.delete("orig001").unwrap());
    // While a pointer remains, the original's slug stays reserved: a new
    // link there would inherit the family and its spent limit.
    assert!(!db
      .insert("orig001", "https://b.example/", "[]", None, None)
      .unwrap());
    assert_eq!(point("orig001", "other01"), Pointed::IdTaken);
    // With the last member gone the family is forgotten and the slug is free.
    assert!(db.delete("ptr0001").unwrap());
    assert!(!db.delete("ptr0001").unwrap());
    limited(&db, "orig001", None, Some(1));
    assert_eq!(counts_of(&db, "orig001"), (0, 0));
    assert_eq!(point("ptr0002", "orig001"), Pointed::Made);
  }

  #[test]
  fn migration_counts_the_pointers_that_already_exist() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.db");
    let path = path.to_str().unwrap();
    {
      // The schema as of version 4, with one original and two pointers.
      let conn = Connection::open(path).unwrap();
      conn
        .execute_batch(
          "CREATE TABLE links (
             id TEXT PRIMARY KEY, url TEXT NOT NULL, created_at TEXT NOT NULL,
             headers TEXT NOT NULL DEFAULT '[]', owner_sub TEXT, owner_client TEXT,
             expires_at INTEGER, metadata TEXT, ref_param TEXT,
             pointable INTEGER NOT NULL DEFAULT 0, points_to TEXT);
           INSERT INTO links (id, url, created_at, pointable, points_to) VALUES
             ('orig001', 'https://a.example/', '2026-01-01 00:00:00', 1, NULL),
             ('ptr0001', 'https://a.example/', '2026-01-02 00:00:00', 1, 'orig001'),
             ('ptr0002', 'https://a.example/', '2026-01-03 00:00:00', 1, 'orig001');
           PRAGMA user_version = 4;",
        )
        .unwrap();
    }
    let db = Db::open(path).unwrap();
    assert_eq!(counts_of(&db, "orig001"), (2, 2));
    let original = db.get_detail("orig001").unwrap().unwrap().link;
    assert_eq!(
      (original.max_live_pointers, original.max_total_pointers),
      (None, None)
    );
    assert_eq!(
      db.insert_pointer("ptr0003", "ptr0002", BOB, None).unwrap(),
      Pointed::Made
    );
    assert_eq!(counts_of(&db, "ptr0001"), (3, 3));
  }

  #[test]
  fn get_link_unknown_id_is_none() {
    let db = Db::open(":memory:").unwrap();
    assert_eq!(db.get_link("nope").unwrap(), None);
  }
}
