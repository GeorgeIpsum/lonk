//! `lonkd <command>`: what an operator runs against the database file.

use lonkd::db::Db;
use std::process::Command;

fn lonkd(db: &std::path::Path) -> Command {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_lonkd"));
  cmd
    .env("LONK_DB", db)
    .env_remove("LONK_PURGE_EXPIRED_AFTER");
  cmd
}

fn seeded() -> (tempfile::TempDir, std::path::PathBuf) {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("lonk.db");
  let db = Db::open(path.to_str().unwrap()).unwrap();
  let long_ago = lonkd::db::now() - 40 * 86_400;
  let yesterday = lonkd::db::now() - 86_400;
  assert!(db
    .insert("old0001", "https://a.example/", "[]", None, Some(long_ago))
    .unwrap());
  assert!(db
    .insert("new0001", "https://b.example/", "[]", None, Some(yesterday))
    .unwrap());
  assert!(db
    .insert("keep001", "https://c.example/", "[]", None, None)
    .unwrap());
  (dir, path)
}

#[test]
fn purge_lists_on_a_dry_run_and_deletes_otherwise() {
  let (_dir, path) = seeded();
  let dry = lonkd(&path)
    .args(["purge", "--dry-run", "--older-than", "30d"])
    .output()
    .unwrap();
  assert_eq!(dry.status.code(), Some(0));
  assert_eq!(String::from_utf8_lossy(&dry.stdout), "old0001\n");
  assert!(String::from_utf8_lossy(&dry.stderr).contains("1 expired links would be deleted"));
  let db = Db::open(path.to_str().unwrap()).unwrap();
  assert!(db.get_managed("old0001").unwrap().is_some());

  // Without --older-than, the server's own setting is used.
  let real = lonkd(&path)
    .env("LONK_PURGE_EXPIRED_AFTER", "30d")
    .arg("purge")
    .output()
    .unwrap();
  assert_eq!(real.status.code(), Some(0));
  assert_eq!(String::from_utf8_lossy(&real.stdout), "old0001\n");
  assert!(db.get_managed("old0001").unwrap().is_none());
  assert!(db.get_managed("new0001").unwrap().is_some());
  assert!(db.get_managed("keep001").unwrap().is_some());
}

#[test]
fn purge_needs_to_know_how_old_and_unknown_commands_are_refused() {
  let (_dir, path) = seeded();
  let vague = lonkd(&path).arg("purge").output().unwrap();
  assert_eq!(vague.status.code(), Some(2));
  assert!(String::from_utf8_lossy(&vague.stderr).contains("--older-than"));
  let bad = lonkd(&path)
    .args(["purge", "--older-than", "soon"])
    .output()
    .unwrap();
  assert_eq!(bad.status.code(), Some(2));
  let unknown = lonkd(&path).arg("frobnicate").output().unwrap();
  assert_eq!(unknown.status.code(), Some(2));
  assert!(String::from_utf8_lossy(&unknown.stderr).contains("usage: lonkd"));
  let help = lonkd(&path).arg("--help").output().unwrap();
  assert_eq!(help.status.code(), Some(0));
  let db = Db::open(path.to_str().unwrap()).unwrap();
  assert!(db.get_managed("old0001").unwrap().is_some());
}

use lonkd::db::{Extras, Owner};
use serde_json::Value;

const ALICE: Owner<'static> = Owner {
  sub: "sub-alice",
  client: "machine-a",
};
const ADMIN: Owner<'static> = Owner {
  sub: "sub-admin",
  client: "ops",
};

/// A database with one of everything a link can carry.
fn rich() -> (tempfile::TempDir, std::path::PathBuf) {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("lonk.db");
  let db = Db::open(path.to_str().unwrap()).unwrap();
  let extras = Extras {
    expires_at: Some(lonkd::db::now() + 3600),
    metadata: Some(r#"{"order":7,"tags":["a","b"]}"#),
    ref_param: Some("lonk"),
    pointable: true,
    max_live_pointers: Some(2),
    max_total_pointers: None,
  };
  let headers = r#"[["Set-Cookie","a=1"],["X-Demo","x"]]"#;
  assert!(db
    .insert_with(
      "orig001",
      "https://example.com/a?x=1",
      headers,
      Some(ALICE),
      extras
    )
    .unwrap());
  db.insert_pointer("ptr0001", "orig001", ADMIN, None)
    .unwrap();
  db.insert_pointer("ptr0002", "orig001", ADMIN, None)
    .unwrap();
  assert!(db.delete("ptr0002").unwrap()); // made 2, one left
  assert!(db
    .insert("plain01", "https://example.com/b", "[]", None, None)
    .unwrap());
  db.visit("orig001").unwrap();
  db.visit("orig001").unwrap();
  assert!(db.set_disabled("plain01", false, ADMIN).unwrap());
  (dir, path)
}

fn export(path: &std::path::Path) -> String {
  let out = lonkd(path).arg("export").output().unwrap();
  assert_eq!(
    out.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8(out.stdout).unwrap()
}

/// An export without its header, which carries the time it was made.
fn records(export: &str) -> Vec<Value> {
  export
    .lines()
    .skip(1)
    .map(|line| serde_json::from_str(line).unwrap())
    .collect()
}

#[test]
fn an_export_imported_elsewhere_is_the_same_links() {
  let (_dir, path) = rich();
  let exported = export(&path);
  let header: Value = serde_json::from_str(exported.lines().next().unwrap()).unwrap();
  assert_eq!(header["format"], "lonk-export");
  assert_eq!(header["schema"], lonkd::db::SCHEMA_VERSION);
  let rows = records(&exported);
  assert_eq!(rows.len(), 4); // three links and one family
  assert_eq!(rows[0]["id"], "orig001");
  assert_eq!(rows[0]["metadata"]["tags"][1], "b");
  assert_eq!(rows[0]["headers"][0][0], "Set-Cookie");
  assert_eq!(rows[0]["visits"], 2);
  assert_eq!(
    rows[3],
    serde_json::json!({"type": "family", "root": "orig001", "made": 2})
  );

  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("links.ndjson");
  std::fs::write(&file, &exported).unwrap();
  let fresh = dir.path().join("fresh.db");
  let done = lonkd(&fresh).arg("import").arg(&file).output().unwrap();
  assert_eq!(
    done.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&done.stderr)
  );
  assert!(String::from_utf8_lossy(&done.stderr).contains("3 links imported, 0 skipped"));
  assert_eq!(records(&export(&fresh)), rows);

  // And it behaves the same: order, state, counts and limits.
  let db = Db::open(fresh.to_str().unwrap()).unwrap();
  let listed = db.list(lonkd::db::ListFilter::All, None, 10).unwrap();
  let order: Vec<&str> = listed.iter().map(|l| l.id.as_str()).collect();
  assert_eq!(order, vec!["plain01", "ptr0001", "orig001"]);
  assert!(db.get_link("plain01").unwrap().is_none(), "still disabled");
  assert_eq!(
    db.get_link("ptr0001").unwrap().unwrap().url,
    "https://example.com/a?x=1"
  );
  let counts = db.pointer_counts("orig001").unwrap().unwrap();
  assert_eq!((counts.live, counts.total), (1, 2));
  let detail = db.get_detail("orig001").unwrap().unwrap();
  assert_eq!(detail.link.owner_sub.as_deref(), Some("sub-alice"));
  assert_eq!(detail.metadata.unwrap()["order"], 7);
}

#[test]
fn a_slug_already_in_use_stops_an_import_unless_told_to_skip() {
  let (_dir, path) = rich();
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("links.ndjson");
  std::fs::write(&file, export(&path)).unwrap();
  let target = dir.path().join("target.db");
  {
    let db = Db::open(target.to_str().unwrap()).unwrap();
    assert!(db
      .insert("ptr0001", "https://mine.example/", "[]", None, None)
      .unwrap());
  }
  let refused = lonkd(&target).arg("import").arg(&file).output().unwrap();
  assert_eq!(refused.status.code(), Some(1));
  let why = String::from_utf8_lossy(&refused.stderr).to_string();
  assert!(
    why.contains("ptr0001") && why.contains("nothing was imported"),
    "{why}"
  );
  let db = Db::open(target.to_str().unwrap()).unwrap();
  assert!(db.get_managed("orig001").unwrap().is_none());

  let skipped = lonkd(&target)
    .args(["import", "--on-conflict", "skip"])
    .arg(&file)
    .output()
    .unwrap();
  assert_eq!(skipped.status.code(), Some(0));
  assert!(String::from_utf8_lossy(&skipped.stderr).contains("2 links imported, 1 skipped"));
  // The link that was here is untouched.
  assert_eq!(
    db.get_managed("ptr0001").unwrap().unwrap().url,
    "https://mine.example/"
  );
  assert!(db.get_managed("orig001").unwrap().is_some());
  // Importing the same file again adds nothing.
  let again = lonkd(&target)
    .args(["import", "--on-conflict", "skip"])
    .arg(&file)
    .output()
    .unwrap();
  assert!(String::from_utf8_lossy(&again.stderr).contains("0 links imported, 3 skipped"));
}

#[test]
fn an_import_refuses_what_it_cannot_read() {
  let dir = tempfile::tempdir().unwrap();
  let target = dir.path().join("target.db");
  let try_import = |text: &str| {
    let file = dir.path().join("in.ndjson");
    std::fs::write(&file, text).unwrap();
    let out = lonkd(&target).arg("import").arg(&file).output().unwrap();
    (
      out.status.code(),
      String::from_utf8_lossy(&out.stderr).to_string(),
    )
  };
  let header = |schema: i64| format!(r#"{{"format":"lonk-export","version":1,"schema":{schema}}}"#);
  let (code, why) = try_import("id,url\nabc,https://example.com\n");
  assert_eq!(code, Some(1));
  assert!(why.contains("not a lonk export"), "{why}");
  let (code, why) = try_import(&header(lonkd::db::SCHEMA_VERSION + 1));
  assert_eq!(code, Some(1));
  assert!(why.contains("newer lonkd"), "{why}");
  // One bad record and nothing of the file is kept.
  let good = r#"{"type":"link","id":"good001","url":"https://example.com/","created_at":"2026-01-01 00:00:00","headers":[]}"#;
  for bad in [
    r#"{"type":"link","id":"bad.dot","url":"https://example.com/","created_at":"2026-01-01 00:00:00","headers":[]}"#,
    r#"{"type":"link","id":"bad0001","url":"javascript:alert(1)","created_at":"2026-01-01 00:00:00","headers":[]}"#,
    r#"{"type":"mystery"}"#,
    "not json",
  ] {
    let (code, why) = try_import(&format!("{}\n{good}\n{bad}\n", header(1)));
    assert_eq!(code, Some(1), "{bad}");
    assert!(why.contains("record 2"), "{bad}: {why}");
    let db = Db::open(target.to_str().unwrap()).unwrap();
    assert!(db.get_managed("good001").unwrap().is_none(), "{bad}");
  }
  // An export from before a column existed still imports, with defaults.
  let (code, why) = try_import(&format!("{}\n{good}\n", header(1)));
  assert_eq!(code, Some(0), "{why}");
  let db = Db::open(target.to_str().unwrap()).unwrap();
  assert_eq!(
    db.get_link("good001").unwrap().unwrap().url,
    "https://example.com/"
  );
  let (code, _) = lonkd(&target)
    .args(["import", "--on-conflict", "maybe", "x"])
    .output()
    .map(|o| (o.status.code(), ()))
    .unwrap();
  assert_eq!(code, Some(2));
}

#[test]
fn a_manual_purge_queues_webhook_events_when_a_webhook_is_configured() {
  let (_dir, path) = seeded();
  let purge = |hooked: bool| {
    let mut cmd = lonkd(&path);
    cmd.args(["purge", "--older-than", "30d"]);
    if hooked {
      cmd
        .env("LONK_WEBHOOK_URL", "http://127.0.0.1:1/hook")
        .env("LONK_WEBHOOK_SECRET", "for-tests-only-not-real");
    }
    assert_eq!(cmd.output().unwrap().status.code(), Some(0));
  };
  purge(true);
  let db = Db::open(path.to_str().unwrap()).unwrap();
  let queued = db.due_webhooks(10).unwrap();
  assert_eq!(queued.len(), 1);
  assert_eq!(queued[0].event, "link.purged");
  assert!(queued[0].body.contains("old0001"));
}

#[test]
fn an_import_does_not_merge_pointers_into_an_unrelated_family() {
  // The source: a pointer whose original has been deleted, so the
  // original's slug survives only as the family's root.
  let dir = tempfile::tempdir().unwrap();
  let source = dir.path().join("source.db");
  {
    let db = Db::open(source.to_str().unwrap()).unwrap();
    let extras = Extras {
      pointable: true,
      ..Extras::default()
    };
    assert!(db
      .insert_with("shared1", "https://a.example/", "[]", Some(ALICE), extras)
      .unwrap());
    db.insert_pointer("theirptr", "shared1", ADMIN, None)
      .unwrap();
    assert!(db.delete("shared1").unwrap());
  }
  let file = dir.path().join("links.ndjson");
  std::fs::write(&file, export(&source)).unwrap();

  // The target: an unrelated link that happens to use the same slug.
  let target = dir.path().join("target.db");
  let db = Db::open(target.to_str().unwrap()).unwrap();
  let limited = Extras {
    pointable: true,
    max_live_pointers: Some(1),
    ..Extras::default()
  };
  assert!(db
    .insert_with("shared1", "https://b.example/", "[]", Some(ALICE), limited)
    .unwrap());

  let refused = lonkd(&target).arg("import").arg(&file).output().unwrap();
  assert_eq!(refused.status.code(), Some(1));
  let why = String::from_utf8_lossy(&refused.stderr).to_string();
  assert!(why.contains("theirptr") && why.contains("shared1"), "{why}");
  assert!(db.get_managed("theirptr").unwrap().is_none());

  let skipped = lonkd(&target)
    .args(["import", "--on-conflict", "skip"])
    .arg(&file)
    .output()
    .unwrap();
  assert_eq!(skipped.status.code(), Some(0));
  assert!(String::from_utf8_lossy(&skipped.stderr).contains("0 links imported, 1 skipped"));
  // The target's link still has its whole limit to itself.
  let counts = db.pointer_counts("shared1").unwrap().unwrap();
  assert_eq!((counts.live, counts.total), (0, 0));
}
