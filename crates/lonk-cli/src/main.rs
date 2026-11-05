mod args;
mod auth;
mod config;
mod net;

use args::{Cli, Cmd};
use clap::Parser;
use lonk_core::metadata::RefSetting;
use lonk_core::types::PointerLimit;

const EXIT_OK: i32 = 0;
const EXIT_USAGE: i32 = 1;
const EXIT_NETWORK: i32 = 2;

fn main() {
  let cli = match Cli::try_parse() {
    Ok(cli) => cli,
    Err(e) => {
      let code = match e.kind() {
        clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => EXIT_OK,
        _ => EXIT_USAGE,
      };
      let _ = e.print();
      std::process::exit(code);
    }
  };
  std::process::exit(run(cli));
}

fn run(cli: Cli) -> i32 {
  match &cli.cmd {
    Some(Cmd::Setup {
      base_url,
      cacert,
      expires,
      ref_param,
      no_ref,
      pointable,
      max_live_pointers,
      max_total_pointers,
    }) => {
      let profile = cli.profile.as_deref().unwrap_or("default");
      run_setup(
        base_url.clone(),
        cacert.as_deref(),
        expires.as_deref(),
        (ref_param.as_deref(), *no_ref),
        pointable.as_deref(),
        (max_live_pointers.as_deref(), max_total_pointers.as_deref()),
        profile,
      )
    }
    Some(Cmd::Point {
      target,
      expires,
      slug,
    }) => run_point(
      target,
      expires.as_deref(),
      slug.as_deref(),
      cli.profile.as_deref(),
    ),
    Some(Cmd::Show { target }) => run_show(target, cli.profile.as_deref()),
    Some(Cmd::Status { ref target }) => run_status(target, cli.profile.as_deref()),
    Some(Cmd::Keygen { force }) => run_keygen(profile_name(&cli), *force),
    Some(Cmd::Login {
      client_id,
      cert,
      key,
    }) => run_login(
      client_id.as_deref(),
      cert.as_deref().zip(key.as_deref()),
      profile_name(&cli),
    ),
    Some(Cmd::Logout) => run_logout(profile_name(&cli)),
    Some(Cmd::List { all, owner, limit }) => {
      run_list(*all, owner.as_deref(), *limit, cli.profile.as_deref())
    }
    Some(Cmd::Audit {
      link,
      actor,
      action,
      limit,
    }) => run_audit(
      [
        ("link", link.as_deref()),
        ("actor", actor.as_deref()),
        ("action", action.as_deref()),
      ],
      *limit,
      cli.profile.as_deref(),
    ),
    Some(Cmd::Rm { targets }) => run_rm(targets, cli.profile.as_deref()),
    Some(Cmd::Disable { targets }) => run_switch(targets, false, cli.profile.as_deref()),
    Some(Cmd::Enable { targets }) => run_switch(targets, true, cli.profile.as_deref()),
    None if cli.valid => run_valid(&cli.urls),
    None if cli.batch.is_some() && !cli.urls.is_empty() => {
      eprintln!("--batch reads its URLs from the file: give no URLs on the command line");
      EXIT_USAGE
    }
    None => run_shorten(&cli),
  }
}

fn profile_name(cli: &Cli) -> &str {
  cli.profile.as_deref().unwrap_or("default")
}

fn run_valid(urls: &[String]) -> i32 {
  let mut ok = true;
  for url in urls {
    match lonk_core::validate_url(url) {
      Ok(_) => println!("valid"),
      Err(e) => {
        println!("invalid: {e}");
        ok = false;
      }
    }
  }
  if ok {
    EXIT_OK
  } else {
    EXIT_USAGE
  }
}

use std::io::IsTerminal;
use std::io::Write;

/// Parse and validate repeatable -H "Name: value" flags.
fn parse_headers(raw: &[String]) -> Result<Vec<(String, String)>, String> {
  if raw.len() > lonk_core::MAX_HEADERS_PER_LINK {
    return Err(format!(
      "too many headers (max {})",
      lonk_core::MAX_HEADERS_PER_LINK
    ));
  }
  raw
    .iter()
    .map(|h| {
      let (name, value) = h
        .split_once(':')
        .ok_or_else(|| format!("invalid header {h:?}: expected \"Name: value\""))?;
      let (name, value) = (name.trim().to_string(), value.trim().to_string());
      lonk_core::validate_header(&name, &value).map_err(|e| e.to_string())?;
      Ok((name, value))
    })
    .collect()
}

/// Validate a server base URL and normalize it for path-appending:
/// endpoints are built as `{base}/api/links` etc., so a query string or
/// fragment would corrupt every request the profile ever makes.
fn normalize_base_url(raw: &str) -> Result<String, String> {
  let parsed = lonk_core::validate_url(raw.trim()).map_err(|e| e.to_string())?;
  if parsed.query().is_some() {
    return Err("base url must not contain a query string".to_string());
  }
  if parsed.fragment().is_some() {
    return Err("base url must not contain a fragment".to_string());
  }
  Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// An existing file's absolute path, so the profile works from any directory.
fn absolute(path: &str) -> Result<String, String> {
  std::fs::canonicalize(path)
    .map_err(|e| format!("cannot read {path}: {e}"))?
    .to_str()
    .map(str::to_string)
    .ok_or_else(|| format!("{path} is not a UTF-8 path"))
}

/// `--expires` as given: `Ok(None)` for "never", else the seconds.
fn parse_expires(raw: &str) -> Result<Option<u64>, String> {
  if raw.trim().eq_ignore_ascii_case("never") {
    return Ok(None);
  }
  lonk_core::expiry::parse_duration(raw).map(Some)
}

/// `--ref[=NAME]` / `--no-ref` as given: `Ok(None)` if neither was.
fn parse_ref(name: Option<&str>, off: bool) -> Result<Option<RefSetting>, String> {
  match (name, off) {
    (_, true) => Ok(Some(RefSetting::On(false))),
    (Some(""), _) => Ok(Some(RefSetting::On(true))),
    (Some(name), _) => {
      lonk_core::metadata::validate_ref_param(name)?;
      Ok(Some(RefSetting::Name(name.to_string())))
    }
    (None, false) => Ok(None),
  }
}

/// `--metadata` as given, inline or `@file`, checked as far as it can be
/// without the server. Errors never quote the metadata itself.
fn parse_metadata(raw: &str) -> Result<serde_json::Value, String> {
  let text = match raw.strip_prefix('@') {
    Some(file) => std::fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?,
    None => raw.to_string(),
  };
  let value: serde_json::Value =
    serde_json::from_str(&text).map_err(|e| format!("--metadata is not valid JSON: {e}"))?;
  lonk_core::metadata::validate_metadata(&value, lonk_core::metadata::MAX_METADATA_BYTES_CEILING)?;
  Ok(value)
}

/// A pointer limit as typed: a number from 1 to 65535, or "none".
fn parse_limit(flag: &str, raw: &str) -> Result<PointerLimit, String> {
  let raw = raw.trim();
  if raw.eq_ignore_ascii_case("none") {
    return Ok(PointerLimit::Unlimited);
  }
  match raw.parse::<u16>() {
    Ok(n) if n >= 1 => Ok(PointerLimit::Max(n.into())),
    _ => Err(format!(
      "{flag} takes a whole number from 1 to {} or none (got {raw:?})",
      lonk_core::types::MAX_POINTER_LIMIT
    )),
  }
}

/// `lonk setup`'s form of the same: `Some(None)` for "server", which
/// removes the profile's default.
fn parse_limit_default(flag: &str, raw: Option<&str>) -> Result<Option<Option<String>>, String> {
  let Some(raw) = raw.map(str::trim) else {
    return Ok(None);
  };
  if raw.eq_ignore_ascii_case("server") {
    return Ok(Some(None));
  }
  match parse_limit(flag, raw) {
    Ok(PointerLimit::Unlimited) => Ok(Some(Some("none".to_string()))),
    Ok(PointerLimit::Max(n)) => Ok(Some(Some(n.to_string()))),
    Err(e) => Err(e.replace(" or none ", ", none or server ")),
  }
}

fn run_setup(
  base_url: Option<String>,
  cacert: Option<&str>,
  expires: Option<&str>,
  ref_flags: (Option<&str>, bool),
  pointable: Option<&str>,
  limit_flags: (Option<&str>, Option<&str>),
  profile: &str,
) -> i32 {
  let limits = parse_limit_default("--max-live-pointers", limit_flags.0).and_then(|live| {
    Ok((
      live,
      parse_limit_default("--max-total-pointers", limit_flags.1)?,
    ))
  });
  let (live_default, total_default) = match limits {
    Ok(limits) => limits,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  // `Some(None)` hands the choice back to the server.
  let pointable = match pointable
    .map(|raw| raw.trim().to_ascii_lowercase())
    .as_deref()
  {
    None => None,
    Some("yes") => Some(Some(true)),
    Some("no") => Some(Some(false)),
    Some("server") => Some(None),
    Some(other) => {
      eprintln!("--pointable takes yes, no or server (got {other:?})");
      return EXIT_USAGE;
    }
  };
  let ref_default = match parse_ref(ref_flags.0, ref_flags.1) {
    Ok(choice) => choice,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let path = config::config_path();
  let mut cfg = match config::Config::load(&path) {
    Ok(c) => c,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  // Changing an option of an existing profile needs no URL.
  let existing = cfg.base_url(profile).map(str::to_string);
  let keep = existing.filter(|_| {
    cacert.is_some()
      || expires.is_some()
      || ref_default.is_some()
      || pointable.is_some()
      || live_default.is_some()
      || total_default.is_some()
  });
  let raw = match base_url.or(keep).or_else(prompt_base_url) {
    Some(url) => url,
    None => {
      eprintln!("no base url given and stdin is not a terminal");
      eprintln!("usage: lonk setup <base-url>   (e.g. lonk setup https://s.example.com)");
      return EXIT_USAGE;
    }
  };
  let base = match normalize_base_url(&raw) {
    Ok(base) => base,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };

  // Check the CA file now, not on the first request.
  let cacert = match cacert.map(|file| {
    let file = absolute(file)?;
    net::agent(Some(&file), None).map(|_| file)
  }) {
    Some(Ok(file)) => Some(file),
    Some(Err(e)) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
    None => None,
  };
  // `Some(None)` clears the default; `None` leaves it as it is.
  let expires = match expires.map(|raw| parse_expires(raw).map(|secs| secs.map(|_| raw.trim()))) {
    Some(Ok(value)) => Some(value.map(str::to_string)),
    Some(Err(e)) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
    None => None,
  };

  // Pointing a profile at a different server ends its login there. The
  // default expiry and ref are the user's preferences, not the server's:
  // they stay.
  let same_server = cfg.base_url(profile) == Some(base.as_str());
  if !same_server {
    let mut fresh = config::Profile::new(base.clone());
    fresh.expires = cfg.profiles.get(profile).and_then(|p| p.expires.clone());
    fresh.ref_param = cfg.profiles.get(profile).and_then(|p| p.ref_param.clone());
    fresh.pointable = cfg.profiles.get(profile).and_then(|p| p.pointable);
    if let Some(old) = cfg.profiles.get(profile) {
      fresh.max_live_pointers = old.max_live_pointers.clone();
      fresh.max_total_pointers = old.max_total_pointers.clone();
    }
    cfg.profiles.insert(profile.to_string(), fresh);
    auth::forget_token(profile);
  }
  let mut default_expiry = None;
  let mut default_ref = None;
  let mut default_pointable = None;
  let mut default_limits = (None, None);
  if let Some(entry) = cfg.profiles.get_mut(profile) {
    if let Some(choice) = live_default {
      entry.max_live_pointers = choice;
    }
    if let Some(choice) = total_default {
      entry.max_total_pointers = choice;
    }
    default_limits = (
      entry.max_live_pointers.clone(),
      entry.max_total_pointers.clone(),
    );
    match ref_default {
      Some(RefSetting::On(false)) => entry.ref_param = None,
      Some(choice) => entry.ref_param = Some(choice),
      None => {}
    }
    default_ref = entry.ref_param.clone();
    if let Some(choice) = pointable {
      entry.pointable = choice;
    }
    default_pointable = entry.pointable;
    if let Some(cacert) = cacert {
      entry.ca_cert = Some(cacert);
    }
    if let Some(expires) = expires {
      entry.expires = expires;
    }
    default_expiry = entry.expires.clone();
  }
  if let Err(e) = cfg.save(&path) {
    eprintln!("{e}");
    return EXIT_USAGE;
  }
  eprintln!("profile '{profile}' -> {base} saved to {}", path.display());
  if let Some(after) = default_expiry {
    eprintln!("new links expire after {after} unless --expires says otherwise");
  }
  match default_ref {
    Some(RefSetting::Name(name)) => {
      eprintln!("new links add ?{name}=<slug> to their destination unless --no-ref is given")
    }
    Some(RefSetting::On(true)) => {
      eprintln!("new links add their slug to their destination unless --no-ref is given")
    }
    _ => {}
  }
  match default_pointable {
    Some(true) => eprintln!("new links allow pointers unless --no-pointable is given"),
    Some(false) => eprintln!("new links do not allow pointers unless --pointable is given"),
    None => {}
  }
  for (limit, what) in [
    (default_limits.0, "live at once"),
    (default_limits.1, "in total"),
  ] {
    match limit.as_deref() {
      Some("none") => eprintln!("links made pointable here allow any number of pointers {what}"),
      Some(n) => eprintln!("links made pointable here allow at most {n} pointer(s) {what}"),
      None => {}
    }
  }
  EXIT_OK
}

/// Interactive base-url prompt. None when stdin is not a TTY or the line is empty.
fn prompt_base_url() -> Option<String> {
  if !std::io::stdin().is_terminal() {
    return None;
  }
  eprint!("Base URL of your lonk server: ");
  let _ = std::io::stderr().flush();
  let mut line = String::new();
  std::io::stdin().read_line(&mut line).ok()?;
  let line = line.trim().to_string();
  if line.is_empty() {
    None
  } else {
    Some(line)
  }
}

/// The URLs of a `--batch` file (`-` is stdin): one per line, skipping
/// blank lines and lines starting with `#`.
fn read_batch(path: &str) -> Result<Vec<String>, String> {
  let text = if path == "-" {
    std::io::read_to_string(std::io::stdin()).map_err(|e| format!("cannot read stdin: {e}"))?
  } else {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?
  };
  Ok(
    text
      .lines()
      .map(str::trim)
      .filter(|line| !line.is_empty() && !line.starts_with('#'))
      .map(str::to_string)
      .collect(),
  )
}

/// How many links `--batch` sends per request: the server's default limit.
const BATCH_CHUNK: usize = 100;

/// `--batch`: create `urls` a chunk per request, printing `url<TAB>short`
/// for each one made and the reason on stderr for each one refused.
fn shorten_batch(
  target: &Target,
  urls: &[String],
  headers: &[(String, String)],
  extras: &LinkExtras,
) -> i32 {
  let mut worst = EXIT_OK;
  // In order; a chunk the server finds too large is split and tried again.
  let mut pending: Vec<&[String]> = urls.chunks(BATCH_CHUNK).rev().collect();
  while let Some(chunk) = pending.pop() {
    let links: Vec<_> = chunk
      .iter()
      .map(|url| link_req(url, headers, extras))
      .collect();
    let body = serde_json::json!(lonk_core::types::BulkCreateReq { links });
    let results: Vec<lonk_core::types::BulkResult> =
      match call(target, "POST", "/api/links/bulk", Some(&body)) {
        Ok(resp) => match resp.into_json() {
          Ok(results) => results,
          Err(e) => {
            eprintln!("bad response: {e}");
            return EXIT_NETWORK;
          }
        },
        // More links than the server takes at once (its limit may be
        // below ours), or too many bytes: halve the chunk.
        Err(CallError::Status(413, _)) if chunk.len() > 1 => {
          let (first, rest) = chunk.split_at(chunk.len() / 2);
          pending.push(rest);
          pending.push(first);
          continue;
        }
        // A server from before bulk creation, or a single link that is
        // still too much for a bulk request: one request per link.
        Err(CallError::Status(404 | 405 | 413, _)) => {
          for url in chunk {
            match shorten_one(target, url, headers, extras) {
              Ok(short) => println!("{url}\t{short}"),
              Err((code, msg)) => {
                eprintln!("{url}: {msg}");
                worst = worst.max(code);
              }
            }
          }
          continue;
        }
        Err(e) => {
          eprintln!("{}", e.message());
          return EXIT_NETWORK;
        }
      };
    if results.len() != chunk.len() {
      eprintln!(
        "bad response: {} results for {} links",
        results.len(),
        chunk.len()
      );
      return EXIT_NETWORK;
    }
    for (url, result) in chunk.iter().zip(results) {
      match result {
        lonk_core::types::BulkResult::Made(made) => match made_link(target, extras, *made) {
          Ok(short) => println!("{url}\t{short}"),
          Err((code, msg)) => {
            eprintln!("{url}: {msg}");
            worst = worst.max(code);
          }
        },
        lonk_core::types::BulkResult::Refused { error, .. } => {
          eprintln!("{url}: {error}");
          worst = worst.max(EXIT_USAGE);
        }
      }
    }
  }
  worst
}

fn run_shorten(cli: &Cli) -> i32 {
  let from_file;
  let urls: &[String] = match &cli.batch {
    Some(path) => {
      from_file = match read_batch(path) {
        Ok(urls) => urls,
        Err(e) => {
          eprintln!("{e}");
          return EXIT_USAGE;
        }
      };
      &from_file
    }
    None => &cli.urls,
  };
  if urls.is_empty() {
    match &cli.batch {
      Some(path) => eprintln!("no URLs in {path}"),
      None => eprintln!("no URL given; usage: lonk [OPTIONS] <URL>..."),
    }
    return EXIT_USAGE;
  }

  // 1. parse and validate headers, fail fast before any network traffic
  let headers = match parse_headers(&cli.headers) {
    Ok(h) => h,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };

  if let Some(slug) = &cli.slug {
    if urls.len() != 1 {
      eprintln!("--slug names one link: give exactly one URL");
      return EXIT_USAGE;
    }
    if let Err(e) = lonk_core::validate_slug(slug) {
      eprintln!("--slug: {e}");
      return EXIT_USAGE;
    }
  }

  // 2. local validation, fail fast before any network traffic
  for url in urls {
    if let Err(e) = lonk_core::validate_url(url) {
      eprintln!("{url}: {e}");
      return EXIT_USAGE;
    }
  }
  if cli.qr_svg && urls.len() != 1 {
    eprintln!("--qr-svg requires exactly one URL");
    return EXIT_USAGE;
  }

  // 3. an expiry on the command line, checked before any network traffic
  let asked = match cli.expires.as_deref().map(parse_expires) {
    Some(Ok(expiry)) => Some(expiry),
    Some(Err(e)) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
    None => None,
  };

  // 3b. metadata and the ref parameter, likewise
  let metadata = match cli.metadata.as_deref().map(parse_metadata) {
    Some(Ok(value)) => Some(value),
    Some(Err(e)) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
    None => None,
  };
  let asked_ref = match parse_ref(cli.ref_param.as_deref(), cli.no_ref) {
    Ok(choice) => choice,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };

  let asked_limits = cli
    .max_live_pointers
    .as_deref()
    .map(|raw| parse_limit("--max-live-pointers", raw))
    .transpose()
    .and_then(|live| {
      let total = cli
        .max_total_pointers
        .as_deref()
        .map(|raw| parse_limit("--max-total-pointers", raw))
        .transpose()?;
      Ok((live, total))
    });
  let (asked_live, asked_total) = match asked_limits {
    Ok(limits) => limits,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };

  // 4. resolve the server (and login, if any) from the profile
  let target = match resolve_target(cli.profile.as_deref()) {
    Ok(t) => t,
    Err(code) => return code,
  };

  // 5. no expiry asked for: fall back to the profile's default, if it has one
  let expires_in = match asked {
    Some(expiry) => expiry,
    None => match profile_expiry(cli.profile.as_deref().unwrap_or("default")) {
      Ok(expiry) => expiry,
      Err(e) => {
        eprintln!("{e}");
        return EXIT_USAGE;
      }
    },
  };

  // 5b. likewise for ref; "off" is simply not asking the server for it
  let ref_param = match asked_ref {
    Some(choice) => Some(choice),
    None => match profile_ref(cli.profile.as_deref().unwrap_or("default")) {
      Ok(choice) => choice,
      Err(e) => {
        eprintln!("{e}");
        return EXIT_USAGE;
      }
    },
  }
  .filter(|choice| *choice != RefSetting::On(false));
  // 5c. pointers. A limit given as a number asks for a pointable link.
  let entry = profile_entry(cli.profile.as_deref().unwrap_or("default"));
  let limit_given = |limit: Option<PointerLimit>| matches!(limit, Some(PointerLimit::Max(_)));
  // The flag, else the profile, else (None) whatever the server defaults to.
  let pointable = match (cli.pointable, cli.no_pointable) {
    (true, _) => Some(true),
    (_, true) => Some(false),
    _ if limit_given(asked_live) || limit_given(asked_total) => Some(true),
    _ => entry.as_ref().and_then(|p| p.pointable),
  };
  // The profile's limits go only with a link this command makes pointable:
  // the server refuses a limit on a link that is not.
  let profile_limit = |flag: &str, saved: Option<&String>| match saved {
    Some(raw) if pointable == Some(true) => parse_limit(flag, raw)
      .map(Some)
      .map_err(|e| format!("the profile has a bad default: {e}")),
    _ => Ok(None),
  };
  let limits = entry.as_ref().map_or(Ok((None, None)), |p| {
    Ok((
      profile_limit("max_live_pointers", p.max_live_pointers.as_ref())?,
      profile_limit("max_total_pointers", p.max_total_pointers.as_ref())?,
    ))
  });
  let (profile_live, profile_total): (Option<PointerLimit>, Option<PointerLimit>) = match limits {
    Ok(limits) => limits,
    Err::<_, String>(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let extras = LinkExtras {
    slug: cli.slug.clone(),
    expires_in,
    metadata,
    ref_param,
    pointable,
    max_live_pointers: asked_live.or(profile_live),
    max_total_pointers: asked_total.or(profile_total),
  };

  if cli.batch.is_some() {
    return shorten_batch(&target, urls, &headers, &extras);
  }

  // 6. shorten in input order, fail fast
  for (i, url) in urls.iter().enumerate() {
    match shorten_one(&target, url, &headers, &extras) {
      Ok(short) => {
        if i > 0 && cli.qr {
          println!();
        }
        emit(&short, cli);
      }
      Err((code, msg)) => {
        eprintln!("{url}: {msg}");
        return code;
      }
    }
  }
  EXIT_OK
}

/// Resolve the profile's base url; Err carries the exit code (already reported).
fn resolve_base_url(profile: Option<&str>) -> Result<String, i32> {
  let path = config::config_path();
  let mut cfg = config::Config::load(&path).map_err(|e| {
    eprintln!("{e}");
    EXIT_USAGE
  })?;
  let name = profile.unwrap_or("default");
  if let Some(base) = cfg.base_url(name) {
    return Ok(base.trim_end_matches('/').to_string());
  }
  if profile.is_some() {
    eprintln!("profile '{name}' not found; run: lonk setup --profile {name} <base-url>");
    return Err(EXIT_USAGE);
  }
  // default profile missing: one-time interactive setup on a TTY
  match prompt_base_url() {
    Some(raw) => match normalize_base_url(&raw) {
      Ok(base) => {
        cfg
          .profiles
          .insert("default".into(), config::Profile::new(base.clone()));
        cfg.save(&path).map_err(|e| {
          eprintln!("{e}");
          EXIT_USAGE
        })?;
        Ok(base)
      }
      Err(e) => {
        eprintln!("{e}");
        Err(EXIT_USAGE)
      }
    },
    None => {
      eprintln!("no server configured; run: lonk setup <base-url>");
      Err(EXIT_USAGE)
    }
  }
}

/// A bare slug passes through; a full short URL contributes its last path segment.
fn extract_slug(target: &str) -> Result<String, String> {
  if !target.starts_with("http://") && !target.starts_with("https://") {
    return Ok(target.to_string());
  }
  let parsed = lonk_core::validate_url(target).map_err(|e| e.to_string())?;
  parsed
    .path_segments()
    .and_then(|segments| segments.filter(|s| !s.is_empty()).last())
    .map(String::from)
    .ok_or_else(|| format!("no slug in url {target:?}"))
}

/// A profile resolved to a server, plus its login if it has one.
struct Target {
  base: String,
  agent: ureq::Agent,
  session: Option<auth::Session>,
}

const LOGIN_HINT: &str = "this server requires login: run `lonk login` \
   (machines: `lonk keygen`, then `lonk login --client-id <id>`)";

/// Open the login a profile records, if any, over the right kind of agent.
fn open_session(name: &str, profile: &config::Profile) -> Result<Option<auth::Session>, String> {
  let (Some(client_id), Some(issuer)) = (&profile.client_id, &profile.issuer) else {
    return Ok(None);
  };
  let ca = profile.ca_cert.as_deref();
  if profile.interactive {
    let agent = net::agent(ca, None)?;
    return auth::Session::interactive(name, client_id, issuer, agent).map(Some);
  }
  Ok(Some(match (&profile.client_cert, &profile.client_key) {
    (Some(cert), Some(key)) => {
      auth::Session::with_certificate(name, client_id, issuer, net::agent(ca, Some((cert, key)))?)
    }
    _ => auth::Session::with_key(name, client_id, issuer, net::agent(ca, None)?)?,
  }))
}

/// Resolve the profile's server and login; Err carries the exit code (already reported).
fn resolve_target(profile: Option<&str>) -> Result<Target, i32> {
  let base = resolve_base_url(profile)?;
  let name = profile.unwrap_or("default");
  let report = |e: String| {
    eprintln!("{e}");
    EXIT_USAGE
  };
  let cfg = config::Config::load(&config::config_path()).map_err(report)?;
  let entry = cfg.profiles.get(name);
  let session = match entry {
    Some(entry) => open_session(name, entry).map_err(report)?,
    None => None,
  };
  let agent = match &session {
    // A certificate login must present the certificate on every request.
    Some(session) => session.agent().clone(),
    None => net::agent(entry.and_then(|e| e.ca_cert.as_deref()), None).map_err(report)?,
  };
  Ok(Target {
    base,
    agent,
    session,
  })
}

enum CallError {
  /// The server answered with this status; the message is its `error` text.
  Status(u16, String),
  /// No answer from the server, or no token from the issuer.
  Other(String),
}

impl CallError {
  fn message(self) -> String {
    match self {
      CallError::Status(_, msg) | CallError::Other(msg) => msg,
    }
  }
}

/// One API request, authenticated when the profile is logged in.
fn call(
  target: &Target,
  method: &str,
  path: &str,
  body: Option<&serde_json::Value>,
) -> Result<ureq::Response, CallError> {
  let url = format!("{}{path}", target.base);
  let mut retried = false;
  loop {
    let mut req = target.agent.request(method, &url);
    if let Some(session) = &target.session {
      for (name, value) in session.headers(method, &url).map_err(CallError::Other)? {
        req = req.set(name, &value);
      }
    }
    let result = match body {
      Some(body) => req.send_json(body),
      None => req.call(),
    };
    let (code, resp) = match result {
      Ok(resp) => return Ok(resp),
      Err(ureq::Error::Transport(t)) => return Err(CallError::Other(t.to_string())),
      Err(ureq::Error::Status(code, resp)) => (code, resp),
    };
    if code == 401 {
      match &target.session {
        None => return Err(CallError::Status(code, LOGIN_HINT.to_string())),
        // The cached token may have been made useless early (issuer keys
        // rotated, say): get a new one and try once more.
        Some(session) if !retried => {
          session.forget_token();
          retried = true;
          continue;
        }
        Some(_) => {}
      }
    }
    let msg = resp
      .into_json::<serde_json::Value>()
      .ok()
      .and_then(|v| v["error"].as_str().map(String::from))
      .unwrap_or_else(|| format!("server returned {code}"));
    return Err(CallError::Status(code, msg));
  }
}

fn run_status(target: &str, profile: Option<&str>) -> i32 {
  let slug = match extract_slug(target) {
    Ok(slug) => slug,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  match call(&target, "GET", &format!("/{slug}/status"), None) {
    Ok(resp) => {
      let body: lonk_core::types::StatusResp = match resp.into_json() {
        Ok(body) => body,
        Err(e) => {
          eprintln!("bad response: {e}");
          return EXIT_NETWORK;
        }
      };
      if body.disabled {
        eprintln!("{slug} is disabled; this is its destination");
      }
      if body.alive {
        println!("alive ({})", body.http_status.unwrap_or(0));
        EXIT_OK
      } else {
        match (body.http_status, body.error) {
          (Some(code), _) => println!("dead ({code})"),
          (None, Some(err)) => println!("dead ({err})"),
          (None, None) => println!("dead"),
        }
        EXIT_USAGE
      }
    }
    Err(CallError::Status(404, _)) => {
      eprintln!("no such link: {slug}");
      EXIT_USAGE
    }
    Err(e) => {
      eprintln!("{}", e.message());
      EXIT_NETWORK
    }
  }
}

/// The profile's default link lifetime in seconds; `None` if it has none.
fn profile_expiry(profile: &str) -> Result<Option<u64>, String> {
  let cfg = config::Config::load(&config::config_path())?;
  match cfg.profiles.get(profile).and_then(|p| p.expires.as_deref()) {
    Some(raw) => {
      parse_expires(raw).map_err(|e| format!("profile '{profile}' has a bad default expiry: {e}"))
    }
    None => Ok(None),
  }
}

/// The profile's default for the ref parameter; `None` if it has none.
fn profile_ref(profile: &str) -> Result<Option<RefSetting>, String> {
  let cfg = config::Config::load(&config::config_path())?;
  match cfg.profiles.get(profile).and_then(|p| p.ref_param.clone()) {
    Some(RefSetting::Name(name)) => {
      lonk_core::metadata::validate_ref_param(&name)
        .map_err(|e| format!("profile '{profile}' has a bad default ref: {e}"))?;
      Ok(Some(RefSetting::Name(name)))
    }
    other => Ok(other),
  }
}

/// The named profile as saved, if it exists and the config can be read.
fn profile_entry(profile: &str) -> Option<config::Profile> {
  let cfg = config::Config::load(&config::config_path()).ok()?;
  cfg.profiles.get(profile).cloned()
}

/// The optional parts of the links one invocation creates.
struct LinkExtras {
  /// `None` leaves the server to generate one.
  slug: Option<String>,
  expires_in: Option<u64>,
  metadata: Option<serde_json::Value>,
  ref_param: Option<RefSetting>,
  /// `None` leaves it to the server's default.
  pointable: Option<bool>,
  /// Likewise.
  max_live_pointers: Option<PointerLimit>,
  max_total_pointers: Option<PointerLimit>,
}

/// POST one url; Ok(full short url), Err((exit code, message)).
fn link_req(
  url: &str,
  headers: &[(String, String)],
  extras: &LinkExtras,
) -> lonk_core::types::CreateLinkReq {
  lonk_core::types::CreateLinkReq {
    url: url.to_string(),
    slug: extras.slug.clone(),
    headers: headers.to_vec(),
    expires_in: extras.expires_in,
    metadata: extras.metadata.clone(),
    ref_param: extras.ref_param.clone(),
    pointable: extras.pointable,
    max_live_pointers: extras.max_live_pointers,
    max_total_pointers: extras.max_total_pointers,
  }
}

fn shorten_one(
  target: &Target,
  url: &str,
  headers: &[(String, String)],
  extras: &LinkExtras,
) -> Result<String, (i32, String)> {
  let body = serde_json::to_value(link_req(url, headers, extras))
    .map_err(|e| (EXIT_USAGE, e.to_string()))?;
  let resp = call(target, "POST", "/api/links", Some(&body)).map_err(|e| match e {
    // The server's answer to the slug asked for: not allowed, or taken.
    CallError::Status(403 | 409, msg) if extras.slug.is_some() => (EXIT_USAGE, msg),
    e => (EXIT_NETWORK, e.message()),
  })?;
  let body: lonk_core::types::LinkResp = resp
    .into_json()
    .map_err(|e| (EXIT_NETWORK, format!("bad response: {e}")))?;
  made_link(target, extras, body)
}

/// The full short url of a link the server says it made, unless the server
/// was too old to do all that was asked of it.
fn made_link(
  target: &Target,
  extras: &LinkExtras,
  body: lonk_core::types::LinkResp,
) -> Result<String, (i32, String)> {
  let expires_in = extras.expires_in;
  let short = format!("{}{}", target.base, body.short_url);
  if extras.slug.as_ref().is_some_and(|asked| *asked != body.id) {
    return Err((
      EXIT_NETWORK,
      format!("the server is too old to let you choose a slug; it made {short} instead"),
    ));
  }
  // A server from before link expiry ignores the request for one. Saying
  // nothing would leave a permanent link the user believes is temporary.
  if expires_in.is_some() && body.expires_at.is_none() {
    return Err((
      EXIT_NETWORK,
      format!("the server does not support link expiry; {short} was created and will not expire"),
    ));
  }
  // Likewise for the other two: an older server drops what it does not know.
  if extras.metadata.is_some() && body.metadata.is_none() {
    return Err((
      EXIT_NETWORK,
      format!("the server does not support link metadata; {short} was created without it"),
    ));
  }
  if extras.ref_param.is_some() && body.ref_param.is_none() {
    return Err((
      EXIT_NETWORK,
      format!("the server does not support --ref; {short} was created without it"),
    ));
  }
  if extras.pointable == Some(true) && !body.pointable {
    return Err((
      EXIT_NETWORK,
      format!("the server does not support pointers; {short} was created and does not allow them"),
    ));
  }
  let dropped = |asked: Option<PointerLimit>, stored: Option<u16>| {
    matches!(asked, Some(PointerLimit::Max(_))) && stored.is_none()
  };
  if dropped(extras.max_live_pointers, body.max_live_pointers)
    || dropped(extras.max_total_pointers, body.max_total_pointers)
  {
    return Err((
      EXIT_NETWORK,
      format!(
        "the server does not support pointer limits; {short} was created and allows any \
         number of pointers"
      ),
    ));
  }
  Ok(short)
}

fn run_point(
  target: &str,
  expires: Option<&str>,
  new_slug: Option<&str>,
  profile: Option<&str>,
) -> i32 {
  let slug = match extract_slug(target) {
    Ok(slug) => slug,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  if let Some(Err(e)) = new_slug.map(lonk_core::validate_slug) {
    eprintln!("--slug: {e}");
    return EXIT_USAGE;
  }
  // Like a new link: the flag, else the profile's default expiry.
  let expires_in = match expires {
    Some(raw) => parse_expires(raw),
    None => profile_expiry(profile.unwrap_or("default")),
  };
  let expires_in = match expires_in {
    Ok(expiry) => expiry,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  let body = serde_json::json!(lonk_core::types::CreatePointerReq {
    expires_in,
    slug: new_slug.map(str::to_string),
  });
  match call(
    &target,
    "POST",
    &format!("/api/links/{slug}/pointers"),
    Some(&body),
  ) {
    Ok(resp) => match resp.into_json::<lonk_core::types::LinkResp>() {
      Ok(made) if new_slug.is_some_and(|asked| asked != made.id) => {
        eprintln!(
          "{} is too old to let you choose a slug; it made {}{} instead",
          target.base, target.base, made.short_url
        );
        EXIT_USAGE
      }
      Ok(made) => {
        println!("{}{}", target.base, made.short_url);
        EXIT_OK
      }
      Err(e) => {
        eprintln!("bad response: {e}");
        EXIT_NETWORK
      }
    },
    Err(CallError::Status(404, _)) => {
      eprintln!("no such link: {slug}");
      EXIT_USAGE
    }
    Err(CallError::Status(409, msg)) => {
      eprintln!("{slug}: {msg}");
      EXIT_USAGE
    }
    Err(e) => {
      eprintln!("{}", e.message());
      EXIT_NETWORK
    }
  }
}

fn run_show(target: &str, profile: Option<&str>) -> i32 {
  let slug = match extract_slug(target) {
    Ok(slug) => slug,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  match call(&target, "GET", &format!("/api/links/{slug}"), None) {
    Ok(resp) => {
      // Re-serialised, so control characters in metadata stay escaped.
      let printed = resp
        .into_json::<serde_json::Value>()
        .and_then(|body| Ok(serde_json::to_string_pretty(&body)?));
      match printed {
        Ok(json) => {
          println!("{json}");
          EXIT_OK
        }
        Err(e) => {
          eprintln!("bad response: {e}");
          EXIT_NETWORK
        }
      }
    }
    Err(CallError::Status(404, _)) => {
      eprintln!("no such link: {slug}");
      EXIT_USAGE
    }
    Err(e) => {
      eprintln!("{}", e.message());
      EXIT_NETWORK
    }
  }
}

fn run_keygen(profile: &str, force: bool) -> i32 {
  let existing = match auth::Key::load(profile) {
    Ok(key) => key,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let key = match existing {
    Some(key) if !force => {
      eprintln!("profile '{profile}' already has a key; its public half is below (use --force to replace it)");
      key
    }
    _ => {
      let key = auth::Key::generate();
      match key.save(profile) {
        Ok(path) => eprintln!(
          "private key for profile '{profile}' written to {}",
          path.display()
        ),
        Err(e) => {
          eprintln!("{e}");
          return EXIT_USAGE;
        }
      }
      // A new key is a new identity: any token bound to the old one is dead.
      auth::forget_token(profile);
      key
    }
  };
  eprintln!(
    "register this public key with the token issuer, then run: lonk login --client-id <id>"
  );
  println!("{}", key.public_jwk());
  EXIT_OK
}

fn run_login(client_id: Option<&str>, certificate: Option<(&str, &str)>, profile: &str) -> i32 {
  let path = config::config_path();
  let mut cfg = match config::Config::load(&path) {
    Ok(cfg) => cfg,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  let Some(entry) = cfg.profiles.get(profile).cloned() else {
    eprintln!("profile '{profile}' not found; run: lonk setup --profile {profile} <base-url>");
    return EXIT_USAGE;
  };
  let base = entry.base_url.trim_end_matches('/').to_string();
  let ca = entry.ca_cert.as_deref();

  // The agent that will carry this login: with the certificate, if that is
  // how the machine authenticates.
  let certificate = match certificate.map(|(cert, key)| Ok((absolute(cert)?, absolute(key)?))) {
    Some(Ok(files)) => Some(files),
    Some(Err(e)) => {
      let e: String = e;
      eprintln!("{e}");
      return EXIT_USAGE;
    }
    None => None,
  };
  let agent = match net::agent(
    ca,
    certificate.as_ref().map(|(c, k)| (c.as_str(), k.as_str())),
  ) {
    Ok(agent) => agent,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };

  let found = match auth::discover(&agent, &base) {
    Ok(Some(found)) => found,
    Ok(None) => {
      eprintln!("{base} does not require login");
      return EXIT_USAGE;
    }
    Err(e) => {
      eprintln!("{e}");
      return EXIT_NETWORK;
    }
  };
  let issuer = found.issuer;

  // Each branch proves the login works before anything is recorded.
  let interactive = client_id.is_none();
  let (client_id, how) = match client_id {
    // A person, confirming in a browser.
    None => {
      let Some(client_id) = found.cli_client_id else {
        eprintln!("{base} does not say which client to log in with; use --client-id");
        return EXIT_USAGE;
      };
      let login = auth::Session::device_login(profile, &client_id, &issuer, agent, |prompt| {
        eprintln!("To log in, open this page in a browser:");
        eprintln!();
        eprintln!(
          "  {}",
          prompt
            .verification_uri_complete
            .as_deref()
            .unwrap_or(&prompt.verification_uri)
        );
        eprintln!();
        eprintln!("and confirm the code {}", prompt.user_code);
        eprintln!("Waiting for you to finish in the browser...");
      });
      if let Err(e) = login {
        eprintln!("{e}");
        return EXIT_NETWORK;
      }
      (client_id, "a browser login")
    }
    Some(client_id) => {
      let session = if certificate.is_some() {
        auth::Session::with_certificate(profile, client_id, &issuer, agent)
      } else {
        match auth::Session::with_key(profile, client_id, &issuer, agent) {
          Ok(session) => session,
          Err(e) => {
            eprintln!("{e}");
            return EXIT_USAGE;
          }
        }
      };
      session.forget_token();
      if let Err(e) = session.token() {
        eprintln!("{e}");
        return EXIT_NETWORK;
      }
      let how = if certificate.is_some() {
        "its TLS client certificate"
      } else {
        "its key"
      };
      (client_id.to_string(), how)
    }
  };

  if let Some(entry) = cfg.profiles.get_mut(profile) {
    entry.interactive = interactive;
    entry.client_id = Some(client_id.clone());
    entry.issuer = Some(issuer.clone());
    (entry.client_cert, entry.client_key) = certificate.unzip();
  }
  if let Err(e) = cfg.save(&path) {
    eprintln!("{e}");
    return EXIT_USAGE;
  }
  if interactive {
    eprintln!("profile '{profile}' logged in to {base} with {how} (issuer {issuer})");
  } else {
    eprintln!(
      "profile '{profile}' logged in to {base} as '{client_id}' with {how} (issuer {issuer})"
    );
  }
  EXIT_OK
}

fn run_logout(profile: &str) -> i32 {
  let path = config::config_path();
  let mut cfg = match config::Config::load(&path) {
    Ok(cfg) => cfg,
    Err(e) => {
      eprintln!("{e}");
      return EXIT_USAGE;
    }
  };
  auth::forget_token(profile);
  match cfg.profiles.get_mut(profile) {
    Some(entry) if entry.client_id.is_some() => {
      entry.log_out();
      if let Err(e) = cfg.save(&path) {
        eprintln!("{e}");
        return EXIT_USAGE;
      }
      eprintln!("profile '{profile}' logged out (its key is kept)");
    }
    _ => eprintln!("profile '{profile}' was not logged in"),
  }
  EXIT_OK
}

/// Largest page the server serves.
const LIST_PAGE: u32 = 500;

fn run_list(all: bool, owner: Option<&str>, limit: u32, profile: Option<&str>) -> i32 {
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  let show_owner = all || owner.is_some();
  let mut remaining = limit;
  let mut before: Option<String> = None;
  while remaining > 0 {
    let page = remaining.min(LIST_PAGE);
    let mut path = format!("/api/links?limit={page}");
    if all {
      path.push_str("&all=true");
    }
    // Subject ids and slugs are URL-safe in practice, but encode the few
    // characters that would change the query's meaning.
    let encode = |v: &str| {
      v.replace('%', "%25")
        .replace('&', "%26")
        .replace('#', "%23")
        .replace('+', "%2B")
        .replace(' ', "%20")
    };
    if let Some(owner) = owner {
      path.push_str(&format!("&owner={}", encode(owner)));
    }
    if let Some(before) = &before {
      path.push_str(&format!("&before={}", encode(before)));
    }
    let rows: Vec<lonk_core::types::LinkSummary> = match call(&target, "GET", &path, None) {
      Ok(resp) => match resp.into_json() {
        Ok(rows) => rows,
        Err(e) => {
          eprintln!("bad response: {e}");
          return EXIT_NETWORK;
        }
      },
      Err(CallError::Status(404, _)) => {
        eprintln!(
          "{} does not track link owners (authentication is off)",
          target.base
        );
        return EXIT_USAGE;
      }
      Err(CallError::Status(403, msg)) => {
        eprintln!("{msg}");
        return EXIT_USAGE;
      }
      Err(e) => {
        eprintln!("{}", e.message());
        return EXIT_NETWORK;
      }
    };
    for row in &rows {
      let expires = match (&row.expires_at, row.expired) {
        (Some(at), true) => format!("{at} (expired)"),
        (Some(at), false) => at.clone(),
        (None, _) => "-".to_string(),
      };
      let expires = if row.disabled {
        format!("{expires} (disabled)")
      } else {
        expires
      };
      let mut line = format!(
        "{}/{}\t{}\t{}\t{}",
        target.base, row.id, row.url, row.created_at, expires
      );
      if show_owner {
        line.push('\t');
        line.push_str(row.owner_client.as_deref().unwrap_or("-"));
      }
      println!("{line}");
    }
    if (rows.len() as u32) < page {
      break;
    }
    remaining -= page;
    before = rows.last().map(|r| r.id.clone());
  }
  EXIT_OK
}

/// `lonk audit`: the server's record of changes, newest first.
fn run_audit(filters: [(&str, Option<&str>); 3], limit: u32, profile: Option<&str>) -> i32 {
  let mut query = String::new();
  for (name, value) in filters {
    let Some(value) = value else { continue };
    // A link may be given as its short URL, like everywhere else.
    let value = if name == "link" {
      match extract_slug(value) {
        Ok(slug) => slug,
        Err(e) => {
          eprintln!("{e}");
          return EXIT_USAGE;
        }
      }
    } else {
      value.to_string()
    };
    let encoded = value
      .replace('%', "%25")
      .replace('&', "%26")
      .replace('#', "%23")
      .replace('+', "%2B")
      .replace(' ', "%20");
    query.push_str(&format!("&{name}={encoded}"));
  }
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  let mut remaining = limit;
  let mut before: Option<i64> = None;
  while remaining > 0 {
    let page = remaining.min(LIST_PAGE);
    let mut path = format!("/api/audit?limit={page}{query}");
    if let Some(before) = before {
      path.push_str(&format!("&before={before}"));
    }
    let rows: Vec<lonk_core::types::AuditEntry> = match call(&target, "GET", &path, None) {
      Ok(resp) => match resp.into_json() {
        Ok(rows) => rows,
        Err(e) => {
          eprintln!("bad response: {e}");
          return EXIT_NETWORK;
        }
      },
      Err(CallError::Status(404, _)) => {
        eprintln!(
          "{} has no audit log (authentication is off, or the server is too old)",
          target.base
        );
        return EXIT_USAGE;
      }
      Err(CallError::Status(403, msg)) => {
        eprintln!("{msg}");
        return EXIT_USAGE;
      }
      Err(e) => {
        eprintln!("{}", e.message());
        return EXIT_NETWORK;
      }
    };
    for row in &rows {
      println!(
        "{}\t{}\t{}\t{}\t{}",
        row.at,
        row.action,
        row.link_id.as_deref().unwrap_or("-"),
        row.actor_client,
        row
          .detail
          .as_ref()
          .map_or("-".to_string(), |d| d.to_string())
      );
    }
    if (rows.len() as u32) < page {
      break;
    }
    remaining -= page;
    before = rows.last().map(|r| r.id);
  }
  EXIT_OK
}

/// `lonk disable` (`on` false) and `lonk enable`.
fn run_switch(targets: &[String], on: bool, profile: Option<&str>) -> i32 {
  let mut slugs = Vec::new();
  for target in targets {
    match extract_slug(target) {
      Ok(slug) => slugs.push(slug),
      Err(e) => {
        eprintln!("{e}");
        return EXIT_USAGE;
      }
    }
  }
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  let (verb, done) = if on {
    ("enable", "enabled")
  } else {
    ("disable", "disabled")
  };
  for slug in slugs {
    match call(&target, "POST", &format!("/api/links/{slug}/{verb}"), None) {
      Ok(_) => println!("{done} {slug}"),
      // The route itself is missing, as opposed to the link.
      Err(CallError::Status(404, msg)) if msg == "Not Found" => {
        eprintln!(
          "{} cannot {verb} links (authentication is off, or the server is too old)",
          target.base
        );
        return EXIT_USAGE;
      }
      Err(CallError::Status(404, _)) => {
        eprintln!("no such link: {slug}");
        return EXIT_USAGE;
      }
      Err(CallError::Status(403, msg)) => {
        eprintln!("{slug}: {msg}");
        return EXIT_USAGE;
      }
      Err(e) => {
        eprintln!("{slug}: {}", e.message());
        return EXIT_NETWORK;
      }
    }
  }
  EXIT_OK
}

fn run_rm(targets: &[String], profile: Option<&str>) -> i32 {
  let mut slugs = Vec::new();
  for target in targets {
    match extract_slug(target) {
      Ok(slug) => slugs.push(slug),
      Err(e) => {
        eprintln!("{e}");
        return EXIT_USAGE;
      }
    }
  }
  let target = match resolve_target(profile) {
    Ok(t) => t,
    Err(code) => return code,
  };
  for slug in slugs {
    match call(&target, "DELETE", &format!("/api/links/{slug}"), None) {
      Ok(_) => println!("deleted {slug}"),
      // The route itself is missing, as opposed to the link.
      Err(CallError::Status(404, msg)) if msg == "Not Found" => {
        eprintln!(
          "{} cannot delete links (authentication is off)",
          target.base
        );
        return EXIT_USAGE;
      }
      Err(CallError::Status(404, _)) => {
        // Also what the server says about links that belong to someone else.
        eprintln!("no such link: {slug}");
        return EXIT_USAGE;
      }
      Err(e) => {
        eprintln!("{slug}: {}", e.message());
        return EXIT_NETWORK;
      }
    }
  }
  EXIT_OK
}

/// Print the short url, plus a QR code (unicode to stdout, or SVG to stdout
/// with the url on stderr) when `--qr`/`--qr-svg` was requested.
fn emit(short: &str, cli: &Cli) {
  if cli.qr_svg {
    let svg = match qr_svg(short) {
      Ok(s) => s,
      Err(e) => {
        eprintln!("{e}");
        std::process::exit(EXIT_USAGE);
      }
    };
    eprintln!("{short}");
    println!("{svg}");
    return;
  }
  println!("{short}");
  if cli.qr {
    match qr_unicode(short) {
      Ok(q) => println!("{q}"),
      Err(e) => {
        eprintln!("{e}");
        std::process::exit(EXIT_USAGE);
      }
    }
  }
}

fn qr_unicode(content: &str) -> Result<String, String> {
  let code =
    qrcode::QrCode::new(content.as_bytes()).map_err(|e| format!("qr encoding failed: {e}"))?;
  Ok(code.render::<qrcode::render::unicode::Dense1x2>().build())
}

fn qr_svg(content: &str) -> Result<String, String> {
  let code =
    qrcode::QrCode::new(content.as_bytes()).map_err(|e| format!("qr encoding failed: {e}"))?;
  Ok(
    code
      .render::<qrcode::render::svg::Color>()
      .min_dimensions(256, 256)
      .build(),
  )
}
