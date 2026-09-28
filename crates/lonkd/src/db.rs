use lonk_core::types::{LinkDetail, LinkSummary};
use rand::Rng;
use rusqlite::{Connection, OptionalExtension};
use std::sync::Mutex;

pub struct Db(Mutex<Connection>);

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
  Ok(())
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
}

// Matches rows that still redirect; ?N is the current time.
macro_rules! live {
  ($n:literal) => {
    concat!("(expires_at IS NULL OR expires_at > ?", $n, ")")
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
    Ok(Db(Mutex::new(conn)))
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
    let conn = self.0.lock().unwrap();
    let n = conn.execute(
      "INSERT OR IGNORE INTO links
         (id, url, created_at, headers, owner_sub, owner_client, expires_at, metadata, ref_param,
          pointable)
       VALUES (?1, ?2, datetime('now'), ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
      rusqlite::params![
        id,
        url,
        headers_json,
        owner.map(|o| o.sub),
        owner.map(|o| o.client),
        extras.expires_at,
        extras.metadata,
        extras.ref_param,
        extras.pointable
      ],
    )?;
    Ok(n == 1)
  }

  /// Create `id` as a pointer to `target`: a copy of everything the target
  /// carries except its owner and expiry, taken now, so it no longer
  /// depends on the target. A pointer to a pointer records the original.
  /// Returns Ok(false) if `id` is taken, or `target` is missing or does not
  /// allow pointers.
  pub fn insert_pointer(
    &self,
    id: &str,
    target: &str,
    owner: Owner<'_>,
    expires_at: Option<i64>,
  ) -> rusqlite::Result<bool> {
    let conn = self.0.lock().unwrap();
    let n = conn.execute(
      "INSERT OR IGNORE INTO links
         (id, url, created_at, headers, owner_sub, owner_client, expires_at, metadata, ref_param,
          pointable, points_to)
       SELECT ?1, url, datetime('now'), headers, ?2, ?3, ?4, metadata, ref_param,
              pointable, COALESCE(points_to, id)
       FROM links WHERE id = ?5 AND pointable = 1",
      rusqlite::params![id, owner.sub, owner.client, expires_at, target],
    )?;
    Ok(n == 1)
  }

  /// One link with its metadata, expired or not. The only query that reads
  /// the metadata column.
  pub fn get_detail(&self, id: &str) -> rusqlite::Result<Option<LinkDetail>> {
    let conn = self.0.lock().unwrap();
    let now = now();
    conn
      .query_row(
        "SELECT id, url, created_at, headers, owner_sub, owner_client, expires_at, ref_param,
                pointable, points_to, metadata
         FROM links WHERE id = ?1",
        [id],
        |row| {
          let metadata: Option<String> = row.get(10)?;
          Ok(LinkDetail {
            link: summary(row, now)?,
            metadata: metadata.and_then(|json| serde_json::from_str(&json).ok()),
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
        "SELECT url, owner_sub, expires_at FROM links WHERE id = ?1",
        [id],
        |row| {
          Ok(Managed {
            url: row.get(0)?,
            owner_sub: row.get(1)?,
            expired: row.get::<_, Option<i64>>(2)?.is_some_and(|at| at <= now()),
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
              pointable, points_to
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

  /// Returns Ok(false) if there was no such link.
  pub fn delete(&self, id: &str) -> rusqlite::Result<bool> {
    let conn = self.0.lock().unwrap();
    Ok(conn.execute("DELETE FROM links WHERE id = ?1", [id])? == 1)
  }

  /// The destination of a link that still redirects.
  pub fn get_url(&self, id: &str) -> rusqlite::Result<Option<String>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        concat!("SELECT url FROM links WHERE id = ?1 AND ", live!(2)),
        rusqlite::params![id, now()],
        |row| row.get(0),
      )
      .optional()
  }

  /// What following a link that still redirects needs.
  pub fn get_link(&self, id: &str) -> rusqlite::Result<Option<Target>> {
    let conn = self.0.lock().unwrap();
    conn
      .query_row(
        concat!(
          "SELECT url, headers, ref_param FROM links WHERE id = ?1 AND ",
          live!(2)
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

/// A row selected as `id, url, created_at, headers, owner_sub, owner_client,
/// expires_at, ref_param, pointable, points_to`.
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
        })
      );
      let version: i64 = db
        .0
        .lock()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
      assert_eq!(version, 4);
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
      pointable: false,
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

    assert!(db.insert_pointer("ptr0001", "orig001", BOB, None).unwrap());
    // Not without the target's consent, not to nothing, not over a taken slug.
    assert!(!db.insert_pointer("ptr0002", "closed1", BOB, None).unwrap());
    assert!(!db.insert_pointer("ptr0002", "nosuch1", BOB, None).unwrap());
    assert!(!db.insert_pointer("closed1", "orig001", BOB, None).unwrap());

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
    assert!(db
      .insert_pointer("ptr0003", "ptr0001", ALICE, Some(now() + 60))
      .unwrap());
    assert!(db.delete("orig001").unwrap());
    assert!(db.delete("ptr0001").unwrap());
    let last = db.get_detail("ptr0003").unwrap().unwrap();
    assert_eq!(last.link.points_to.as_deref(), Some("orig001"));
    assert_eq!(last.metadata, Some(serde_json::json!({"order": 7})));
    assert!(db.get_link("ptr0003").unwrap().is_some());
  }

  #[test]
  fn get_link_unknown_id_is_none() {
    let db = Db::open(":memory:").unwrap();
    assert_eq!(db.get_link("nope").unwrap(), None);
  }
}
