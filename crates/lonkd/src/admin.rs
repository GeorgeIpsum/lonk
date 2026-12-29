//! Commands an operator runs on the server host, against the database
//! file: `lonkd <command>`. They need no token; access to the host is the
//! authorization.

use crate::db::Db;

pub const USAGE: &str = "\
usage: lonkd                     run the server
       lonkd purge [--dry-run] [--older-than DURATION]
                                 delete links that expired at least DURATION
                                 ago (default: LONK_PURGE_EXPIRED_AFTER);
                                 --dry-run only lists them";

/// `lonkd purge`. Returns the process exit code.
pub fn purge(db_path: &str, args: &[String], default_after: Option<u64>) -> i32 {
  let mut dry_run = false;
  let mut after = default_after;
  let mut args = args.iter();
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--dry-run" => dry_run = true,
      "--older-than" => {
        let parsed = args
          .next()
          .ok_or_else(|| "--older-than needs a duration, e.g. 30d".to_string())
          .and_then(|raw| lonk_core::expiry::parse_duration(raw));
        match parsed {
          Ok(secs) => after = Some(secs),
          Err(e) => {
            eprintln!("lonkd purge: {e}");
            return 2;
          }
        }
      }
      other => {
        eprintln!("lonkd purge: unknown argument {other:?}\n{USAGE}");
        return 2;
      }
    }
  }
  let Some(after) = after else {
    eprintln!(
      "lonkd purge: say how old with --older-than DURATION, or set LONK_PURGE_EXPIRED_AFTER"
    );
    return 2;
  };
  let db = match Db::open(db_path) {
    Ok(db) => db,
    Err(e) => {
      eprintln!("lonkd purge: cannot open {db_path}: {e}");
      return 1;
    }
  };
  let mut total = 0usize;
  loop {
    // A dry run deletes nothing, so one pass over everything is the list.
    let limit = if dry_run {
      u32::MAX
    } else {
      crate::PURGE_BATCH
    };
    let gone = match db.purge_expired(after as i64, limit, dry_run) {
      Ok(gone) => gone,
      Err(e) => {
        eprintln!("lonkd purge: {e}");
        return 1;
      }
    };
    for id in &gone {
      println!("{id}");
    }
    total += gone.len();
    if dry_run || gone.len() < crate::PURGE_BATCH as usize {
      break;
    }
  }
  if dry_run {
    eprintln!("{total} expired links would be deleted");
  } else {
    eprintln!("{total} expired links deleted");
  }
  0
}
