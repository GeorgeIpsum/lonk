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
