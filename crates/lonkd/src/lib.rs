pub mod db;
pub mod routes;
pub mod web_assets;

use lonkd_auth::{Auth, AuthConfig, AuthState};
use rocket::{Build, Rocket};
use std::sync::Arc;

/// `auth: None` leaves the API open, exactly as before auth existed.
/// Panics if the database cannot be opened or the issuer's keys cannot be loaded.
pub fn rocket_app(db_path: &str, auth: Option<AuthConfig>) -> Rocket<Build> {
  let db = db::Db::open(db_path).expect("failed to open database");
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
    .manage(db)
    .manage(Auth(auth))
    .manage(web_assets::web_source_from_env())
    .mount(
      "/",
      rocket::routes![
        routes::create_link,
        routes::list_links,
        routes::delete_link,
        routes::auth_metadata,
        routes::follow_link,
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
