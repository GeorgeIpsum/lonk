pub mod admin;
pub mod db;
pub mod rate;
pub mod routes;
pub mod web_assets;
pub mod webhook;

use lonkd_auth::{Auth, AuthConfig, AuthState};
use rocket::{Build, Rocket};
use std::sync::Arc;

/// Server settings that are not about auth.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
  /// Largest metadata a link may carry, in bytes of compact JSON.
  pub metadata_max_bytes: usize,
  /// Query parameter name used for a link created with `"ref": true`.
  pub ref_param: String,
  /// Whether a link created without saying so allows pointers.
  pub pointable_default: bool,
  /// Limits for a pointable link created without stating them: the most
  /// pointers live at once, and the most ever made. `None` is no limit.
  pub max_live_pointers_default: Option<u16>,
  pub max_total_pointers_default: Option<u16>,
  /// Who may choose a link's slug.
  pub custom_slugs: SlugPolicy,
  /// Audit entries older than this many days are dropped. `None` keeps
  /// them all.
  pub audit_retention_days: Option<u32>,
  /// The most unexpired links one owner may have. `None` is no limit.
  /// Admins are exempt, and with auth off there are no owners.
  pub max_links_per_owner: Option<u32>,
  /// How fast one owner may create links. `None` is no limit. Admins are
  /// exempt, and with auth off nothing is limited.
  pub create_rate: Option<rate::Rate>,
  /// Links that expired longer ago than this many seconds are deleted.
  /// `None` keeps them until someone deletes them.
  pub purge_expired_after: Option<u64>,
  /// Where changes to links are sent. `None`: nowhere.
  pub webhook: Option<webhook::Webhook>,
  /// The most links one bulk request may carry.
  pub bulk_max: usize,
}

/// `Settings::bulk_max` unless the operator says otherwise, and its ceiling.
pub const DEFAULT_BULK_MAX: usize = 100;
pub const BULK_MAX_CEILING: usize = 1000;

/// Who may choose the slug of a link they create, instead of getting a
/// generated one.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SlugPolicy {
  Off,
  /// Admins only. With auth off there are none, so this is `Off`.
  #[default]
  Admin,
  /// Anyone who may create a link.
  User,
}

impl SlugPolicy {
  /// `admin`: whether the caller is one; `None` when auth is off.
  pub fn allows(self, admin: Option<bool>) -> bool {
    match self {
      SlugPolicy::Off => false,
      SlugPolicy::Admin => admin == Some(true),
      SlugPolicy::User => true,
    }
  }
}

impl Default for Settings {
  fn default() -> Self {
    Settings {
      metadata_max_bytes: lonk_core::metadata::DEFAULT_MAX_METADATA_BYTES,
      ref_param: lonk_core::metadata::DEFAULT_REF_PARAM.to_string(),
      pointable_default: false,
      max_live_pointers_default: None,
      max_total_pointers_default: None,
      custom_slugs: SlugPolicy::default(),
      audit_retention_days: None,
      max_links_per_owner: None,
      create_rate: None,
      purge_expired_after: None,
      webhook: None,
      bulk_max: DEFAULT_BULK_MAX,
    }
  }
}

impl Settings {
  pub fn from_env() -> Result<Self, String> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
    let mut settings = Settings::default();
    if let Some(raw) = get("LONK_METADATA_MAX_BYTES") {
      let ceiling = lonk_core::metadata::MAX_METADATA_BYTES_CEILING;
      settings.metadata_max_bytes = match raw.trim().parse::<usize>() {
        Ok(n) if (2..=ceiling).contains(&n) => n,
        _ => {
          return Err(format!(
            "LONK_METADATA_MAX_BYTES must be a number of bytes from 2 to {ceiling} (got {raw:?})"
          ))
        }
      };
    }
    if let Some(name) = get("LONK_REF_PARAM") {
      lonk_core::metadata::validate_ref_param(&name).map_err(|e| format!("LONK_REF_PARAM: {e}"))?;
      settings.ref_param = name;
    }
    if let Some(raw) = get("LONK_POINTABLE_DEFAULT") {
      settings.pointable_default = match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => true,
        "false" | "no" | "0" => false,
        _ => {
          return Err(format!(
            "LONK_POINTABLE_DEFAULT must be true or false (got {raw:?})"
          ))
        }
      };
    }
    settings.max_live_pointers_default = limit_default(&get, "LONK_MAX_LIVE_POINTERS_DEFAULT")?;
    settings.max_total_pointers_default = limit_default(&get, "LONK_MAX_TOTAL_POINTERS_DEFAULT")?;
    if let Some(raw) = get("LONK_CUSTOM_SLUGS") {
      settings.custom_slugs = match raw.trim().to_ascii_lowercase().as_str() {
        "off" => SlugPolicy::Off,
        "admin" | "" => SlugPolicy::Admin,
        "user" => SlugPolicy::User,
        _ => {
          return Err(format!(
            "LONK_CUSTOM_SLUGS must be off, admin or user (got {raw:?})"
          ))
        }
      };
    }
    if let Some(raw) = get("LONK_MAX_LINKS_PER_OWNER").filter(|raw| !raw.trim().is_empty()) {
      settings.max_links_per_owner = match raw.trim().parse::<u32>() {
        Ok(n) if n >= 1 => Some(n),
        _ => {
          return Err(format!(
            "LONK_MAX_LINKS_PER_OWNER must be a whole number, 1 or more (got {raw:?})"
          ))
        }
      };
    }
    if let Some(raw) = get("LONK_CREATE_RATE").filter(|raw| !raw.trim().is_empty()) {
      settings.create_rate =
        Some(rate::Rate::parse(&raw).map_err(|e| format!("LONK_CREATE_RATE: {e}"))?);
    }
    if let Some(raw) = get("LONK_PURGE_EXPIRED_AFTER").filter(|raw| !raw.trim().is_empty()) {
      settings.purge_expired_after = Some(
        lonk_core::expiry::parse_duration(&raw)
          .map_err(|e| format!("LONK_PURGE_EXPIRED_AFTER: {e}"))?,
      );
    }
    let set = |name: &str| get(name).filter(|raw| !raw.trim().is_empty());
    if let Some(raw) = set("LONK_BULK_MAX") {
      settings.bulk_max = match raw.trim().parse::<usize>() {
        Ok(n) if (1..=BULK_MAX_CEILING).contains(&n) => n,
        _ => {
          return Err(format!(
            "LONK_BULK_MAX must be a number from 1 to {BULK_MAX_CEILING} (got {raw:?})"
          ))
        }
      };
    }
    if let Some(url) = set("LONK_WEBHOOK_URL") {
      let metadata = matches!(
        set("LONK_WEBHOOK_METADATA")
          .unwrap_or_default()
          .trim()
          .to_ascii_lowercase()
          .as_str(),
        "true" | "yes" | "1"
      );
      settings.webhook = Some(webhook::Webhook::new(
        url.trim().to_string(),
        set("LONK_WEBHOOK_SECRET"),
        metadata,
      )?);
    }
    if let Some(raw) = get("LONK_AUDIT_RETENTION_DAYS").filter(|raw| !raw.trim().is_empty()) {
      settings.audit_retention_days = match raw.trim().parse::<u32>() {
        Ok(days) if (1..=36500).contains(&days) => Some(days),
        _ => {
          return Err(format!(
            "LONK_AUDIT_RETENTION_DAYS must be a number of days from 1 to 36500 (got {raw:?})"
          ))
        }
      };
    }
    Ok(settings)
  }
}

/// A default pointer limit. Unset or empty: no limit.
fn limit_default(get: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Option<u16>, String> {
  let Some(raw) = get(name) else {
    return Ok(None);
  };
  if raw.trim().is_empty() {
    return Ok(None);
  }
  match raw.trim().parse::<u16>() {
    Ok(n) if n >= 1 => Ok(Some(n)),
    _ => Err(format!(
      "{name} must be a whole number from 1 to {} (got {raw:?})",
      lonk_core::types::MAX_POINTER_LIMIT
    )),
  }
}

/// How many expired links one purge transaction deletes.
pub const PURGE_BATCH: u32 = 500;

/// What the server tidies up by itself. Run at startup and then hourly.
pub fn housekeep(db: &db::Db, settings: &Settings) {
  // Before purging, so a link is announced as expired before it is gone.
  loop {
    match db.announce_expired(PURGE_BATCH) {
      Ok(n) if n < PURGE_BATCH as usize => break,
      Ok(_) => {}
      Err(e) => {
        eprintln!("lonkd: could not look for expired links: {e}");
        break;
      }
    }
  }
  if let Some(secs) = settings.purge_expired_after {
    // In batches, so a first run on an old database does not hold the
    // connection for long.
    loop {
      match db.purge_expired(secs as i64, PURGE_BATCH, false) {
        Ok(gone) if gone.len() < PURGE_BATCH as usize => break,
        Ok(_) => {}
        Err(e) => {
          eprintln!("lonkd: could not purge expired links: {e}");
          break;
        }
      }
    }
  }
  if let Some(days) = settings.audit_retention_days {
    if let Err(e) = db.trim_audit(i64::from(days) * 86_400) {
      eprintln!("lonkd: could not trim the audit log: {e}");
    }
  }
}

fn housekeeping(db: db::Db, settings: Settings) -> rocket::fairing::AdHoc {
  rocket::fairing::AdHoc::on_liftoff("housekeeping", move |_| {
    Box::pin(async move {
      if let Some(hook) = settings.webhook.clone() {
        let db = db.clone();
        rocket::tokio::spawn(async move {
          let mut tick = rocket::tokio::time::interval(std::time::Duration::from_secs(2));
          loop {
            tick.tick().await;
            let (db, hook) = (db.clone(), hook.clone());
            let _ =
              rocket::tokio::task::spawn_blocking(move || webhook::deliver_due(&db, &hook)).await;
          }
        });
      }
      rocket::tokio::spawn(async move {
        let mut tick = rocket::tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
          tick.tick().await;
          let (db, settings) = (db.clone(), settings.clone());
          let _ = rocket::tokio::task::spawn_blocking(move || housekeep(&db, &settings)).await;
        }
      });
    })
  })
}

/// `auth: None` leaves the API open, exactly as before auth existed.
/// Panics if the database cannot be opened or the issuer's keys cannot be loaded.
pub fn rocket_app(db_path: &str, auth: Option<AuthConfig>) -> Rocket<Build> {
  rocket_app_with(db_path, auth, Settings::default())
}

/// `rocket_app` with non-default settings.
pub fn rocket_app_with(
  db_path: &str,
  auth: Option<AuthConfig>,
  settings: Settings,
) -> Rocket<Build> {
  let db = db::Db::open(db_path).expect("failed to open database");
  if let Some(hook) = &settings.webhook {
    db.enable_webhooks(hook.metadata);
  }
  let auth = auth.map(|cfg| {
    Arc::new(AuthState::new(cfg).unwrap_or_else(|e| panic!("failed to set up auth: {e}")))
  });
  let rocket = rocket::build();
  if auth.is_none() && !binds_loopback_only(&rocket) {
    eprintln!(
      "warning: lonkd is listening beyond localhost with auth off: anyone who can reach it \
       can create links and probe their destinations. Set LONK_OIDC_ISSUER to require tokens."
    );
  }
  rocket
    .attach(housekeeping(db.clone(), settings.clone()))
    .manage(db)
    .manage(Auth(auth))
    .manage(rate::Limiter::new(settings.create_rate))
    .manage(settings)
    .manage(web_assets::web_source_from_env())
    .mount(
      "/",
      rocket::routes![
        routes::create_link,
        routes::create_links,
        routes::list_links,
        routes::delete_link,
        routes::get_link,
        routes::create_pointer,
        routes::whoami,
        routes::features,
        routes::auth_metadata,
        routes::follow_link,
        routes::peek_link,
        routes::audit_log,
        routes::disable_link,
        routes::enable_link,
        routes::qr_svg,
        routes::valid_url,
        routes::link_status,
        web_assets::index,
        web_assets::assets
      ],
    )
    .register("/", rocket::catchers![routes::default_catcher])
}

fn binds_loopback_only(rocket: &Rocket<Build>) -> bool {
  rocket
    .figment()
    .extract_inner::<std::net::IpAddr>("address")
    .map(|addr| addr.is_loopback())
    .unwrap_or(true)
}

#[cfg(test)]
mod tests {
  use super::{Settings, SlugPolicy};

  fn from(pairs: &'static [(&'static str, &'static str)]) -> Result<Settings, String> {
    Settings::from_lookup(|name| {
      pairs
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_string())
    })
  }

  #[test]
  fn settings_default_and_override() {
    assert_eq!(from(&[]).unwrap(), Settings::default());
    assert_eq!(Settings::default().metadata_max_bytes, 16_384);
    assert_eq!(Settings::default().ref_param, "lonk");
    let set = from(&[
      ("LONK_METADATA_MAX_BYTES", "524288"),
      ("LONK_REF_PARAM", "via"),
    ])
    .unwrap();
    assert_eq!(
      (set.metadata_max_bytes, set.ref_param.as_str()),
      (524_288, "via")
    );
  }

  #[test]
  fn settings_out_of_range_are_refused() {
    for bad in ["524289", "0", "1", "-5", "lots", ""] {
      let e = from(Box::leak(Box::new([("LONK_METADATA_MAX_BYTES", bad)]))).unwrap_err();
      assert!(e.contains("LONK_METADATA_MAX_BYTES"), "{e}");
    }
    assert!(from(&[("LONK_REF_PARAM", "a b")]).is_err());
    assert!(from(&[("LONK_REF_PARAM", "")]).is_err());
    assert!(from(&[("LONK_POINTABLE_DEFAULT", "maybe")]).is_err());
    for bad in ["0", "65536", "-1", "2.5", "none"] {
      for name in [
        "LONK_MAX_LIVE_POINTERS_DEFAULT",
        "LONK_MAX_TOTAL_POINTERS_DEFAULT",
      ] {
        let e = from(Box::leak(Box::new([(name, bad)]))).unwrap_err();
        assert!(e.contains(name) && e.contains("65535"), "{e}");
      }
    }
    let limits = from(&[
      ("LONK_MAX_LIVE_POINTERS_DEFAULT", "3"),
      ("LONK_MAX_TOTAL_POINTERS_DEFAULT", "65535"),
    ])
    .unwrap();
    assert_eq!(limits.max_live_pointers_default, Some(3));
    assert_eq!(limits.max_total_pointers_default, Some(65535));
    // Empty is unset, which is how Compose passes a variable left blank.
    let blank = from(&[("LONK_MAX_LIVE_POINTERS_DEFAULT", " ")]).unwrap();
    assert_eq!(blank.max_live_pointers_default, None);
    assert_eq!(Settings::default().custom_slugs, SlugPolicy::Admin);
    for (raw, policy) in [
      ("off", SlugPolicy::Off),
      ("Admin", SlugPolicy::Admin),
      ("user", SlugPolicy::User),
    ] {
      let settings = from(Box::leak(Box::new([("LONK_CUSTOM_SLUGS", raw)]))).unwrap();
      assert_eq!(settings.custom_slugs, policy);
    }
    assert!(from(&[("LONK_CUSTOM_SLUGS", "everyone")]).is_err());
    let limited = from(&[
      ("LONK_MAX_LINKS_PER_OWNER", "100"),
      ("LONK_CREATE_RATE", "30/min"),
    ])
    .unwrap();
    assert_eq!(limited.max_links_per_owner, Some(100));
    assert_eq!(
      limited.create_rate,
      Some(crate::rate::Rate {
        count: 30,
        per_secs: 60
      })
    );
    assert!(from(&[("LONK_MAX_LINKS_PER_OWNER", "0")]).is_err());
    assert!(from(&[("LONK_CREATE_RATE", "fast")])
      .unwrap_err()
      .contains("LONK_CREATE_RATE"));
    assert_eq!(Settings::default().bulk_max, 100);
    assert_eq!(from(&[("LONK_BULK_MAX", "250")]).unwrap().bulk_max, 250);
    assert!(from(&[("LONK_BULK_MAX", "0")]).is_err());
    assert!(from(&[("LONK_BULK_MAX", "1001")]).is_err());
    assert_eq!(Settings::default().webhook, None);
    // Long enough to be accepted; a name, so scanners do not take it for real.
    const SIGNING: &str = "for-tests-only-not-real";
    let hooked = from(&[
      ("LONK_WEBHOOK_URL", "https://hooks.example/lonk"),
      ("LONK_WEBHOOK_SECRET", SIGNING),
      ("LONK_WEBHOOK_METADATA", "true"),
    ])
    .unwrap();
    let hook = hooked.webhook.unwrap();
    assert!(hook.metadata && hook.url == "https://hooks.example/lonk");
    assert!(from(&[("LONK_WEBHOOK_URL", "https://hooks.example/lonk")])
      .unwrap_err()
      .contains("LONK_WEBHOOK_SECRET"));
    // A secret alone does nothing.
    assert_eq!(
      from(&[("LONK_WEBHOOK_SECRET", SIGNING)]).unwrap().webhook,
      None
    );
    assert_eq!(Settings::default().purge_expired_after, None);
    let purging = from(&[("LONK_PURGE_EXPIRED_AFTER", "30d")]).unwrap();
    assert_eq!(purging.purge_expired_after, Some(30 * 86_400));
    assert!(from(&[("LONK_PURGE_EXPIRED_AFTER", "soon")])
      .unwrap_err()
      .contains("LONK_PURGE_EXPIRED_AFTER"));
    assert_eq!(Settings::default().audit_retention_days, None);
    let kept = from(&[("LONK_AUDIT_RETENTION_DAYS", "90")]).unwrap();
    assert_eq!(kept.audit_retention_days, Some(90));
    assert_eq!(
      from(&[("LONK_AUDIT_RETENTION_DAYS", "")])
        .unwrap()
        .audit_retention_days,
      None
    );
    assert!(from(&[("LONK_AUDIT_RETENTION_DAYS", "0")]).is_err());
    assert!(!SlugPolicy::Admin.allows(None) && SlugPolicy::User.allows(None));
    assert!(!Settings::default().pointable_default);
    assert!(
      from(&[("LONK_POINTABLE_DEFAULT", "true")])
        .unwrap()
        .pointable_default
    );
    assert!(
      !from(&[("LONK_POINTABLE_DEFAULT", "No")])
        .unwrap()
        .pointable_default
    );
  }
}
