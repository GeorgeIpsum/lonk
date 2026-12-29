//! Commands an operator runs on the server host, against the database
//! file: `lonkd <command>`. They need no token; access to the host is the
//! authorization.

use crate::db::Db;

pub const USAGE: &str = "\
usage: lonkd                     run the server
       lonkd purge [--dry-run] [--older-than DURATION]
                                 delete links that expired at least DURATION
                                 ago (default: LONK_PURGE_EXPIRED_AFTER);
                                 --dry-run only lists them
       lonkd export              write every link to standard output, one
                                 JSON object per line
       lonkd import FILE [--on-conflict fail|skip]
                                 add the links of an export (\"-\" reads
                                 standard input); a slug already in use
                                 stops the import, or with skip is left out";

/// The first line of an export.
pub const EXPORT_FORMAT: &str = "lonk-export";
pub const EXPORT_VERSION: u64 = 1;

fn open(command: &str, db_path: &str) -> Result<Db, i32> {
  Db::open(db_path).map_err(|e| {
    eprintln!("lonkd {command}: cannot open {db_path}: {e}");
    1
  })
}

/// `lonkd export`. Returns the process exit code.
pub fn export(db_path: &str, args: &[String], out: &mut dyn std::io::Write) -> i32 {
  if let Some(extra) = args.first() {
    eprintln!("lonkd export: unknown argument {extra:?}\n{USAGE}");
    return 2;
  }
  let db = match open("export", db_path) {
    Ok(db) => db,
    Err(code) => return code,
  };
  let rows = match db.export() {
    Ok(rows) => rows,
    Err(e) => {
      eprintln!("lonkd export: {e}");
      return 1;
    }
  };
  let header = serde_json::json!({
    "format": EXPORT_FORMAT,
    "version": EXPORT_VERSION,
    "schema": crate::db::SCHEMA_VERSION,
    "exported_at": lonk_core::expiry::format_utc(crate::db::now()),
  });
  let links = rows.iter().filter(|row| row["type"] == "link").count();
  for line in std::iter::once(&header).chain(&rows) {
    if let Err(e) = writeln!(out, "{line}") {
      eprintln!("lonkd export: {e}");
      return 1;
    }
  }
  eprintln!("{links} links exported");
  0
}

/// `lonkd import`. Returns the process exit code.
pub fn import(db_path: &str, args: &[String]) -> i32 {
  let mut file = None;
  let mut skip = false;
  let mut args = args.iter();
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--on-conflict" => match args.next().map(String::as_str) {
        Some("skip") => skip = true,
        Some("fail") => skip = false,
        other => {
          eprintln!("lonkd import: --on-conflict takes fail or skip (got {other:?})");
          return 2;
        }
      },
      path if file.is_none() && (path == "-" || !path.starts_with('-')) => file = Some(path),
      other => {
        eprintln!("lonkd import: unknown argument {other:?}\n{USAGE}");
        return 2;
      }
    }
  }
  let Some(file) = file else {
    eprintln!("lonkd import: which file?\n{USAGE}");
    return 2;
  };
  let text = if file == "-" {
    std::io::read_to_string(std::io::stdin())
  } else {
    std::fs::read_to_string(file)
  };
  let text = match text {
    Ok(text) => text,
    Err(e) => {
      eprintln!("lonkd import: cannot read {file}: {e}");
      return 1;
    }
  };
  let rows = match parse_export(&text) {
    Ok(rows) => rows,
    Err(e) => {
      eprintln!("lonkd import: {file}: {e}");
      return 1;
    }
  };
  // Opening brings this database up to date first.
  let db = match open("import", db_path) {
    Ok(db) => db,
    Err(code) => return code,
  };
  match db.import(&rows, skip) {
    Ok(done) => {
      eprintln!(
        "{} links imported, {} skipped (slug already in use)",
        done.links, done.skipped
      );
      0
    }
    Err(e) => {
      eprintln!("lonkd import: {file}: {e}; nothing was imported");
      1
    }
  }
}

/// The records of an export, after checking its first line says it is one
/// this version can read.
pub fn parse_export(text: &str) -> Result<Vec<serde_json::Value>, String> {
  let mut lines = text.lines().filter(|line| !line.trim().is_empty());
  let header: serde_json::Value = lines
    .next()
    .and_then(|line| serde_json::from_str(line).ok())
    .ok_or("not a lonk export (no header line)")?;
  if header["format"] != EXPORT_FORMAT {
    return Err("not a lonk export (no header line)".to_string());
  }
  if header["version"].as_u64() != Some(EXPORT_VERSION) {
    return Err(format!(
      "export format version {} is not one this lonkd reads (it reads {EXPORT_VERSION})",
      header["version"]
    ));
  }
  match header["schema"].as_i64() {
    Some(schema) if schema <= crate::db::SCHEMA_VERSION => {}
    schema => {
      return Err(format!(
        "the export is from a newer lonkd (schema {}; this one is {}): upgrade first",
        schema.map_or("?".to_string(), |s| s.to_string()),
        crate::db::SCHEMA_VERSION
      ))
    }
  }
  lines
    .enumerate()
    .map(|(n, line)| {
      serde_json::from_str(line).map_err(|e| format!("record {}: not JSON: {e}", n + 1))
    })
    .collect()
}

/// `lonkd purge`. Returns the process exit code.
pub fn purge(db_path: &str, args: &[String], settings: &crate::Settings) -> i32 {
  let mut dry_run = false;
  let mut after = settings.purge_expired_after;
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
  let db = match open("purge", db_path) {
    Ok(db) => db,
    Err(code) => return code,
  };
  // Queue `link.purged` events as the server's own purge does; the running
  // server sends them.
  if let Some(hook) = &settings.webhook {
    db.enable_webhooks(hook.metadata);
  }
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
