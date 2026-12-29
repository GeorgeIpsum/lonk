use qrcode::render::svg;
use qrcode::QrCode;
use rocket::http::uri::Host;
use rocket::http::{ContentType, Status};
use rocket::request::FromParam;
use rocket::response::status;
use rocket::serde::json::Json;
use rocket::serde::Serialize;
use rocket::State;

use crate::db::{gen_slug, AuditFilter, Created, Db, Extras, ListFilter, Owner, Pointed, Switched};
use crate::rate::Limiter;
use crate::Settings;
use lonk_core::metadata::RefSetting;
use lonk_core::types::{
  AuditEntry, BulkCreateReq, BulkResult, CreateLinkReq, CreatePointerReq, LinkDetail, LinkResp,
  LinkSummary, PointerLimit, StatusResp, ValidResp, Whoami,
};
use lonkd_auth::{Access, Auth, AuthError, ReadAccess};

#[derive(Serialize)]
#[serde(crate = "rocket::serde")]
pub struct ErrorBody {
  pub error: String,
}

/// A JSON `{"error": …}` body with a status, plus a `WWW-Authenticate`
/// challenge on auth failures.
pub struct ApiError {
  status: Status,
  error: String,
  challenge: Option<String>,
  /// Seconds, for a `Retry-After` header.
  retry_after: Option<u64>,
}

impl<'r> rocket::response::Responder<'r, 'static> for ApiError {
  fn respond_to(self, req: &'r rocket::Request<'_>) -> rocket::response::Result<'static> {
    let mut res = Json(ErrorBody { error: self.error }).respond_to(req)?;
    res.set_status(self.status);
    if let Some(challenge) = self.challenge {
      res.set_raw_header("WWW-Authenticate", challenge);
    }
    if let Some(secs) = self.retry_after {
      res.set_raw_header("Retry-After", secs.to_string());
    }
    Ok(res)
  }
}

pub fn api_error(status: Status, msg: &str) -> ApiError {
  ApiError {
    status,
    error: msg.to_string(),
    challenge: None,
    retry_after: None,
  }
}

/// What the `Access` guard produced; routes turn a failure into a response
/// with `admit` so it carries the JSON body and the challenge.
pub type Gate = Result<Access, AuthError>;

fn admit(gate: Gate, auth: &Auth) -> Result<Access, ApiError> {
  gate.map_err(|e| ApiError {
    status: Status::from_code(e.status()).unwrap_or(Status::InternalServerError),
    challenge: auth
      .config()
      .and_then(|cfg| e.challenge(&cfg.metadata_url())),
    error: e.description,
    retry_after: None,
  })
}

fn not_found() -> ApiError {
  api_error(Status::NotFound, "no such link")
}

fn db_error(_: rusqlite::Error) -> ApiError {
  api_error(Status::InternalServerError, "database error")
}

/// 303 redirect that also carries a link's stored custom response headers.
pub struct RedirectWithHeaders {
  location: String,
  headers: Vec<(String, String)>,
}

impl<'r> rocket::response::Responder<'r, 'static> for RedirectWithHeaders {
  fn respond_to(self, _req: &'r rocket::Request<'_>) -> rocket::response::Result<'static> {
    let mut builder = rocket::Response::build();
    builder
      .status(Status::SeeOther)
      .raw_header("Location", self.location);
    for (name, value) in self.headers {
      builder.header_adjoin(rocket::http::Header::new(name, value));
    }
    Ok(builder.finalize())
  }
}

#[rocket::post("/api/links", data = "<body>")]
pub fn create_link(
  db: &State<Db>,
  auth: &State<Auth>,
  settings: &State<Settings>,
  limiter: &State<Limiter>,
  gate: Gate,
  body: Json<CreateLinkReq>,
) -> Result<status::Created<Json<LinkResp>>, ApiError> {
  let access = admit(gate, auth)?;
  let resp = create_one(db, settings, limiter, &access, body.into_inner())?;
  Ok(status::Created::new(resp.short_url.clone()).body(Json(resp)))
}

/// Several links in one request: `{"links": [<as for POST /api/links>, …]}`.
/// Each is created or refused by itself, exactly as it would be alone, and
/// the answer lists what became of each, in order. It is `200` even if
/// some, or all, were refused.
#[rocket::post("/api/links/bulk", data = "<body>")]
pub fn create_links(
  db: &State<Db>,
  auth: &State<Auth>,
  settings: &State<Settings>,
  limiter: &State<Limiter>,
  gate: Gate,
  body: Json<BulkCreateReq>,
) -> Result<Json<Vec<BulkResult>>, ApiError> {
  let access = admit(gate, auth)?;
  let links = body.into_inner().links;
  if links.len() > settings.bulk_max {
    return Err(api_error(
      Status::PayloadTooLarge,
      &format!(
        "too many links in one request (max {}; got {})",
        settings.bulk_max,
        links.len()
      ),
    ));
  }
  let results = links
    .into_iter()
    .map(
      |link| match create_one(db, settings, limiter, &access, link) {
        Ok(made) => BulkResult::Made(Box::new(made)),
        Err(e) => BulkResult::Refused {
          status: e.status.code,
          error: e.error,
        },
      },
    )
    .collect();
  Ok(Json(results))
}

/// Create one link for `access`, or say why not.
fn create_one(
  db: &Db,
  settings: &Settings,
  limiter: &Limiter,
  access: &Access,
  body: CreateLinkReq,
) -> Result<LinkResp, ApiError> {
  let owner = match access {
    Access::Open => None,
    Access::Principal(p) => Some(Owner {
      sub: &p.sub,
      client: &p.client_id,
    }),
  };
  let admin = match access {
    Access::Open => None,
    Access::Principal(p) => Some(p.is_admin()),
  };
  if let Some(slug) = &body.slug {
    chosen_slug(slug, settings.custom_slugs, admin)?;
  }
  let parsed = lonk_core::validate_url(&body.url)
    .map_err(|e| api_error(Status::BadRequest, &e.to_string()))?;
  if body.headers.len() > lonk_core::MAX_HEADERS_PER_LINK {
    return Err(api_error(
      Status::BadRequest,
      &format!("too many headers (max {})", lonk_core::MAX_HEADERS_PER_LINK),
    ));
  }
  for (name, value) in &body.headers {
    lonk_core::validate_header(name, value)
      .map_err(|e| api_error(Status::BadRequest, &e.to_string()))?;
  }
  let headers_json = serde_json::to_string(&body.headers)
    .map_err(|_| api_error(Status::InternalServerError, "header encoding failed"))?;
  let expires_at = match body.expires_in {
    Some(secs) => {
      lonk_core::expiry::validate_expires_in(secs)
        .map_err(|e| api_error(Status::BadRequest, &e))?;
      Some(crate::db::now() + secs as i64)
    }
    None => None,
  };
  let metadata_json = match &body.metadata {
    // With auth off there is nobody who could be allowed to read it back.
    Some(_) if *access == Access::Open => {
      return Err(api_error(
        Status::BadRequest,
        "metadata needs authentication to be on",
      ))
    }
    Some(value) => Some(
      lonk_core::metadata::validate_metadata(value, settings.metadata_max_bytes)
        .map_err(|e| api_error(Status::BadRequest, &e))?,
    ),
    None => None,
  };
  let ref_param = match &body.ref_param {
    Some(RefSetting::On(true)) => Some(settings.ref_param.clone()),
    Some(RefSetting::Name(name)) => {
      lonk_core::metadata::validate_ref_param(name)
        .map_err(|e| api_error(Status::BadRequest, &e))?;
      Some(name.clone())
    }
    Some(RefSetting::On(false)) | None => None,
  };
  if let Some(name) = &ref_param {
    if lonk_core::metadata::has_query_param(&parsed, name) {
      return Err(api_error(
        Status::BadRequest,
        &format!("the url already has a {name:?} query parameter; pick another ref name"),
      ));
    }
  }
  let pointable = body.pointable.unwrap_or(settings.pointable_default);
  let max_live_pointers = pointer_limit(
    "max_live_pointers",
    body.max_live_pointers,
    settings.max_live_pointers_default,
    pointable,
  )?;
  let max_total_pointers = pointer_limit(
    "max_total_pointers",
    body.max_total_pointers,
    settings.max_total_pointers_default,
    pointable,
  )?;
  let extras = Extras {
    expires_at,
    metadata: metadata_json.as_deref(),
    ref_param: ref_param.as_deref(),
    pointable,
    max_live_pointers,
    max_total_pointers,
  };
  // Admins are not limited; neither is anyone with auth off, where there
  // is no caller to count against. This comes after validation, so a
  // request refused as invalid uses up none of the caller's rate.
  let limited = owner.filter(|_| admin == Some(false));
  if let Some(owner) = limited {
    limiter.take(owner.sub).map_err(too_fast)?;
  }
  let quota = limited.and(settings.max_links_per_owner);
  // A generated slug is drawn independently of anything in the request. A
  // chosen one gets a single try: taken is the caller's answer.
  let tries = if body.slug.is_some() { 1 } else { 8 };
  for _ in 0..tries {
    let id = body.slug.clone().unwrap_or_else(|| gen_slug(7));
    let made = db
      .insert_within(&id, parsed.as_str(), &headers_json, owner, extras, quota)
      .map_err(db_error)?;
    if made == Created::OverQuota {
      return Err(over_quota(quota.unwrap_or(0)));
    }
    if made == Created::Made {
      return Ok(LinkResp {
        metadata: metadata_json
          .as_deref()
          .and_then(|json| serde_json::from_str(json).ok()),
        pointable: extras.pointable,
        max_live_pointers,
        max_total_pointers,
        ref_param,
        points_to: None,
        expires_at: expires_at.map(lonk_core::expiry::format_utc),
        short_url: format!("/{id}"),
        qr_url: format!("/{id}/qr"),
        url: parsed.into(),
        headers: body.headers.clone(),
        id,
      });
    }
  }
  if body.slug.is_some() {
    return Err(slug_taken());
  }
  Err(api_error(
    Status::InternalServerError,
    "could not allocate a unique id",
  ))
}

fn too_fast(wait_secs: u64) -> ApiError {
  ApiError {
    retry_after: Some(wait_secs),
    ..api_error(
      Status::TooManyRequests,
      &format!("you are creating links too fast; try again in {wait_secs}s"),
    )
  }
}

fn over_quota(max: u32) -> ApiError {
  api_error(
    Status::Conflict,
    &format!(
      "you have reached this server's limit of {max} links; delete some, or wait for some to expire"
    ),
  )
}

fn slug_taken() -> ApiError {
  api_error(Status::Conflict, "that slug is taken")
}

/// Whether the caller may give a link the slug they ask for. `admin` is
/// `None` when auth is off.
fn chosen_slug(slug: &str, policy: crate::SlugPolicy, admin: Option<bool>) -> Result<(), ApiError> {
  if !policy.allows(admin) {
    return Err(api_error(
      Status::Forbidden,
      match policy {
        crate::SlugPolicy::Admin if admin.is_some() => {
          "choosing a slug requires the lonk-admin role"
        }
        _ => "this server does not let you choose a slug",
      },
    ));
  }
  lonk_core::validate_slug(slug).map_err(|e| api_error(Status::BadRequest, &e))
}

/// The limit a new link stores: what the request says, else the server's
/// default. A link that does not allow pointers stores none, and a request
/// that gives it a number is refused instead of quietly ignored.
fn pointer_limit(
  field: &str,
  asked: Option<PointerLimit>,
  default: Option<u16>,
  pointable: bool,
) -> Result<Option<u16>, ApiError> {
  match asked {
    Some(PointerLimit::Max(_)) if !pointable => Err(api_error(
      Status::BadRequest,
      &format!("{field} is only for a link that allows pointers (\"pointable\": true)"),
    )),
    Some(PointerLimit::Max(n)) => lonk_core::types::validate_pointer_limit(field, n)
      .map(Some)
      .map_err(|e| api_error(Status::BadRequest, &e)),
    Some(PointerLimit::Unlimited) => Ok(None),
    None if pointable => Ok(default),
    None => Ok(None),
  }
}

/// A single path segment that looks like a link id (never contains `.`),
/// as opposed to a static asset filename (`index.html`, `extra.css`, ...).
///
/// Generated slugs are alphanumeric only (see `gen_slug`), so a `.` can never
/// appear in a real id. Rejecting here makes Rocket forward requests for
/// dotted single-segment paths (e.g. `favicon.ico`) past this route to the
/// next matching one - the embedded/override web asset catch-all - instead
/// of this route swallowing them with a "no such link" 404.
pub struct LinkId<'r>(pub &'r str);

impl<'r> FromParam<'r> for LinkId<'r> {
  type Error = &'r str;

  fn from_param(param: &'r str) -> Result<Self, Self::Error> {
    if param.contains('.') {
      Err(param)
    } else {
      Ok(LinkId(param))
    }
  }
}

fn redirect(id: &str, target: Option<crate::db::Target>) -> Result<RedirectWithHeaders, ApiError> {
  match target {
    Some(target) => Ok(RedirectWithHeaders {
      location: match &target.ref_param {
        Some(name) => lonk_core::metadata::with_ref(&target.url, name, id),
        None => target.url,
      },
      headers: target.headers,
    }),
    None => Err(not_found()),
  }
}

/// Following a link. This, and nothing else, counts as a visit.
#[rocket::get("/<id>")]
pub fn follow_link(db: &State<Db>, id: LinkId<'_>) -> Result<RedirectWithHeaders, ApiError> {
  redirect(id.0, db.visit(id.0).map_err(db_error)?)
}

/// The same answer as `GET`, without counting a visit: `HEAD` is what link
/// previewers and checkers send, not people following the link.
#[rocket::head("/<id>")]
pub fn peek_link(db: &State<Db>, id: LinkId<'_>) -> Result<RedirectWithHeaders, ApiError> {
  redirect(id.0, db.get_link(id.0).map_err(db_error)?)
}

#[rocket::get("/<id>/qr")]
pub fn qr_svg(
  db: &State<Db>,
  id: &str,
  host: Option<&Host<'_>>,
  proto: ForwardedProto,
) -> Result<(ContentType, String), ApiError> {
  if db.get_url(id).map_err(db_error)?.is_none() {
    return Err(api_error(Status::NotFound, "no such link"));
  }
  let host = host.map_or_else(|| "localhost:8000".to_string(), |h| h.to_string());
  let short = format!("{}://{}/{}", proto.0, host, id);
  let code = QrCode::new(short.as_bytes())
    .map_err(|_| api_error(Status::InternalServerError, "qr encoding failed"))?;
  let image = code.render::<svg::Color>().min_dimensions(256, 256).build();
  Ok((ContentType::SVG, image))
}

#[rocket::post("/api/valid", data = "<body>")]
pub fn valid_url(body: Json<CreateLinkReq>) -> Json<ValidResp> {
  match lonk_core::validate_url(&body.url) {
    Ok(_) => Json(ValidResp {
      valid: true,
      error: None,
    }),
    Err(e) => Json(ValidResp {
      valid: false,
      error: Some(e.to_string()),
    }),
  }
}

/// Live destination check: (alive, final http status if any, transport error if any).
/// HEAD with a one-shot GET retry on 405/501; <=5 redirects; 5s timeout; alive = final 2xx.
fn check_destination(url: &str) -> (bool, Option<u16>, Option<String>) {
  let agent = ureq::AgentBuilder::new()
    .redirects(5)
    .timeout(std::time::Duration::from_secs(5))
    .build();
  let result = match agent.head(url).call() {
    Err(ureq::Error::Status(405 | 501, _)) => agent.get(url).call(),
    other => other,
  };
  match result {
    Ok(resp) => (resp.status() / 100 == 2, Some(resp.status()), None),
    Err(ureq::Error::Status(code, _)) => (false, Some(code), None),
    Err(ureq::Error::Transport(t)) => (false, None, Some(t.to_string())),
  }
}

/// With auth on, only a link's owner or an admin may probe it or delete it.
/// Everyone else gets the same 404 as for a slug that does not exist.
fn may_manage(access: &Access, owner_sub: Option<&str>) -> bool {
  match access {
    Access::Open => true,
    Access::Principal(p) => p.is_admin() || owner_sub == Some(p.sub.as_str()),
  }
}

#[rocket::get("/<id>/status")]
pub async fn link_status(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  id: &str,
) -> Result<Json<StatusResp>, ApiError> {
  let access = admit(gate, auth)?;
  // An expired link is gone for everyone, its owner included.
  let (url, disabled) = match db.get_managed(id).map_err(db_error)? {
    Some(link) if !link.expired && may_manage(&access, link.owner_sub.as_deref()) => {
      (link.url, link.disabled)
    }
    _ => return Err(not_found()),
  };
  let check_url = url.clone();
  // ureq is blocking; keep the 5s worst case off Rocket's async workers.
  let (alive, http_status, error) =
    rocket::tokio::task::spawn_blocking(move || check_destination(&check_url))
      .await
      .map_err(|_| api_error(Status::InternalServerError, "status check failed"))?;
  Ok(Json(StatusResp {
    id: id.to_string(),
    url,
    disabled,
    alive,
    http_status,
    error,
  }))
}

const LIST_DEFAULT_LIMIT: u32 = 100;
const LIST_MAX_LIMIT: u32 = 500;

/// The caller's links, newest first. Admins may pass `owner=<sub>` for
/// someone else's or `all=true` for every link, unowned ones included.
/// Not available while auth is off: there are no owners to list by.
#[rocket::get("/api/links?<owner>&<all>&<before>&<limit>")]
pub fn list_links(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  owner: Option<&str>,
  all: Option<bool>,
  before: Option<&str>,
  limit: Option<u32>,
) -> Result<Json<Vec<LinkSummary>>, ApiError> {
  let Access::Principal(who) = admit(gate, auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  let filter = match (all.unwrap_or(false), owner) {
    (true, _) => ListFilter::All,
    (false, Some(sub)) => ListFilter::Owner(sub),
    (false, None) => ListFilter::Owner(&who.sub),
  };
  if filter != ListFilter::Owner(&who.sub) && !who.is_admin() {
    return Err(api_error(
      Status::Forbidden,
      "listing other owners' links requires the lonk-admin role",
    ));
  }
  let limit = limit.unwrap_or(LIST_DEFAULT_LIMIT).clamp(1, LIST_MAX_LIMIT);
  db.list(filter, before, limit).map(Json).map_err(db_error)
}

#[rocket::delete("/api/links/<id>")]
pub fn delete_link(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  id: &str,
) -> Result<Status, ApiError> {
  let access = admit(gate, auth)?;
  if access == Access::Open {
    return Err(api_error(Status::NotFound, "Not Found"));
  }
  // Expired links can still be deleted: that is how an owner tidies up.
  match db.get_managed(id).map_err(db_error)? {
    Some(link) if may_manage(&access, link.owner_sub.as_deref()) => {}
    _ => return Err(not_found()),
  }
  let actor = match &access {
    Access::Open => None,
    Access::Principal(p) => Some(Owner {
      sub: &p.sub,
      client: &p.client_id,
    }),
  };
  db.delete_as(id, actor).map_err(db_error)?;
  Ok(Status::NoContent)
}

/// Switch a link off without deleting it: it stops redirecting (the public
/// sees the same 404 as for a slug that does not exist) and keeps its
/// metadata, pointers and counts. For the link's owner or an admin.
/// Disabling a disabled link changes nothing.
/// Not available while auth is off.
#[rocket::post("/api/links/<id>/disable")]
pub fn disable_link(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  id: &str,
) -> Result<Status, ApiError> {
  let Access::Principal(who) = admit(gate, auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  match db.get_managed(id).map_err(db_error)? {
    Some(link) if who.is_admin() || link.owner_sub.as_deref() == Some(who.sub.as_str()) => {}
    _ => return Err(not_found()),
  }
  let actor = Owner {
    sub: &who.sub,
    client: &who.client_id,
  };
  db.set_disabled(id, false, actor).map_err(db_error)?;
  Ok(Status::NoContent)
}

/// Switch a disabled link back on. For the link's owner or an admin, except
/// that what an admin disabled on someone else's link only an admin
/// enables. Enabling a link that is not disabled changes nothing.
#[rocket::post("/api/links/<id>/enable")]
pub fn enable_link(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  id: &str,
) -> Result<Status, ApiError> {
  let Access::Principal(who) = admit(gate, auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  match db.get_managed(id).map_err(db_error)? {
    Some(link) if who.is_admin() || link.owner_sub.as_deref() == Some(who.sub.as_str()) => {}
    _ => return Err(not_found()),
  }
  let actor = Owner {
    sub: &who.sub,
    client: &who.client_id,
  };
  // Whether an admin holds the link disabled is decided together with the
  // change, not before it.
  if db
    .switch(id, true, actor, who.is_admin())
    .map_err(db_error)?
    == Switched::Held
  {
    return Err(api_error(
      Status::Forbidden,
      "an admin disabled this link; only an admin can enable it",
    ));
  }
  Ok(Status::NoContent)
}

/// Who changed what, newest first: links created, deleted, disabled and
/// enabled, and pointers made. Admins only. Filter with `link` (a slug),
/// `actor` (a `sub`) and `action`; page with `before` (the `id` of the last
/// entry seen) and `limit`.
/// Not available while auth is off: nothing is recorded without a caller.
#[rocket::get("/api/audit?<link>&<actor>&<action>&<before>&<limit>")]
#[allow(clippy::too_many_arguments)]
pub fn audit_log(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Gate,
  link: Option<&str>,
  actor: Option<&str>,
  action: Option<&str>,
  before: Option<i64>,
  limit: Option<u32>,
) -> Result<NoStore<Json<Vec<AuditEntry>>>, ApiError> {
  let Access::Principal(who) = admit(gate, auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  if !who.is_admin() {
    return Err(api_error(
      Status::Forbidden,
      "the audit log requires the lonk-admin role",
    ));
  }
  let filter = AuditFilter {
    link,
    actor,
    action,
  };
  let limit = limit.unwrap_or(LIST_DEFAULT_LIMIT).clamp(1, LIST_MAX_LIMIT);
  db.audit(filter, before, limit)
    .map(|rows| NoStore(Json(rows)))
    .map_err(db_error)
}

/// A lookup response; never to be stored by anything in between.
pub struct NoStore<T>(pub T);

impl<'r, T: rocket::response::Responder<'r, 'static>> rocket::response::Responder<'r, 'static>
  for NoStore<T>
{
  fn respond_to(self, req: &'r rocket::Request<'_>) -> rocket::response::Result<'static> {
    let mut res = self.0.respond_to(req)?;
    res.set_raw_header("Cache-Control", "no-store");
    Ok(res)
  }
}

/// One link with its metadata: the only route that returns metadata after
/// creation. For the link's owner, an admin, or (live links only) a caller
/// with the `lonk-reader` role. Anyone else gets the same 404 as for a slug
/// that does not exist, so the route cannot be used to test for one.
/// Not available while auth is off: there is nobody to restrict it to.
#[rocket::get("/api/links/<id>")]
pub fn get_link(
  db: &State<Db>,
  auth: &State<Auth>,
  gate: Result<ReadAccess, AuthError>,
  id: &str,
) -> Result<NoStore<Json<LinkDetail>>, ApiError> {
  let Access::Principal(who) = admit(gate.map(|read| read.0), auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  let Some(detail) = db.get_detail(id).map_err(db_error)? else {
    return Err(not_found());
  };
  let manages = who.is_admin()
    || (who.can_manage() && detail.link.owner_sub.as_deref() == Some(who.sub.as_str()));
  // To a reader an expired link is gone, as it is to the public.
  if manages || (who.is_reader() && !detail.link.expired) {
    let mut detail = detail;
    if !manages {
      // How much a link is used is for whoever runs it, not for readers.
      detail.link.visits = None;
    }
    if who.is_admin() && detail.link.pointable {
      if let Some(visits) = &mut detail.link.visits {
        visits.family = db.family_visits(id).map_err(db_error)?;
      }
    }
    // How much of a link's limits is used says something about links that
    // are not the owner's, so only an admin is told.
    if who.is_admin() && detail.link.pointable {
      detail.pointers = db.pointer_counts(id).map_err(db_error)?;
    }
    Ok(NoStore(Json(detail)))
  } else {
    Err(not_found())
  }
}

/// A pointer: a new link, owned by the admin who makes it, that carries
/// everything link `<id>` does (destination, headers, ref, metadata) except
/// its expiry. It is how a link that has expired gets a working successor.
/// Admins only, and only for a link whose creator allowed it (`pointable`).
/// The copy is taken now, so the pointer survives the original's deletion.
/// Not available while auth is off: there are no admins.
#[rocket::post("/api/links/<id>/pointers", data = "<body>")]
pub fn create_pointer(
  db: &State<Db>,
  auth: &State<Auth>,
  settings: &State<Settings>,
  gate: Gate,
  id: &str,
  body: Json<CreatePointerReq>,
) -> Result<status::Created<Json<LinkResp>>, ApiError> {
  let Access::Principal(who) = admit(gate, auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  // Before looking at the link, so the answer says nothing about it.
  if !who.is_admin() {
    return Err(api_error(
      Status::Forbidden,
      "creating a pointer requires the lonk-admin role",
    ));
  }
  let expires_at = match body.expires_in {
    Some(secs) => {
      lonk_core::expiry::validate_expires_in(secs)
        .map_err(|e| api_error(Status::BadRequest, &e))?;
      Some(crate::db::now() + secs as i64)
    }
    None => None,
  };
  if let Some(slug) = &body.slug {
    chosen_slug(slug, settings.custom_slugs, Some(true))?;
  }
  let owner = Owner {
    sub: &who.sub,
    client: &who.client_id,
  };
  let tries = if body.slug.is_some() { 1 } else { 8 };
  for _ in 0..tries {
    let new_id = body.slug.clone().unwrap_or_else(|| gen_slug(7));
    let refusal = match db
      .insert_pointer(&new_id, id, owner, expires_at)
      .map_err(db_error)?
    {
      Pointed::Made => None,
      Pointed::IdTaken if body.slug.is_some() => return Err(slug_taken()),
      Pointed::IdTaken => continue,
      Pointed::Missing => return Err(not_found()),
      Pointed::NotPointable => Some("this link does not allow pointers"),
      Pointed::TotalLimit => Some("this link has reached its limit of pointers"),
      Pointed::LiveLimit => Some("this link has reached its limit of live pointers"),
    };
    if let Some(why) = refusal {
      return Err(api_error(Status::Conflict, why));
    }
    let Some(made) = db.get_detail(&new_id).map_err(db_error)? else {
      break;
    };
    let resp = LinkResp {
      short_url: format!("/{new_id}"),
      qr_url: format!("/{new_id}/qr"),
      id: new_id,
      url: made.link.url,
      headers: made.link.headers,
      expires_at: made.link.expires_at,
      metadata: made.metadata,
      ref_param: made.link.ref_param,
      pointable: made.link.pointable,
      points_to: made.link.points_to,
      max_live_pointers: made.link.max_live_pointers,
      max_total_pointers: made.link.max_total_pointers,
    };
    return Ok(status::Created::new(resp.short_url.clone()).body(Json(resp)));
  }
  Err(api_error(
    Status::InternalServerError,
    "could not create the pointer",
  ))
}

/// Who the caller is and which lonk roles they hold, so a UI can show what
/// they may do. It decides nothing: every route checks for itself.
/// Not available while auth is off.
#[rocket::get("/api/whoami")]
pub fn whoami(
  db: &State<Db>,
  auth: &State<Auth>,
  settings: &State<Settings>,
  gate: Result<ReadAccess, AuthError>,
) -> Result<NoStore<Json<Whoami>>, ApiError> {
  let Access::Principal(who) = admit(gate.map(|read| read.0), auth)? else {
    return Err(api_error(Status::NotFound, "Not Found"));
  };
  let lonk_roles = [
    lonkd_auth::ROLE_USER,
    lonkd_auth::ROLE_ADMIN,
    lonkd_auth::ROLE_READER,
  ];
  // Only for callers the quota applies to: admins have none.
  let quota = match settings.max_links_per_owner {
    Some(max) if who.can_manage() && !who.is_admin() => Some(lonk_core::types::Quota {
      used: db.owned_links(&who.sub).map_err(db_error)?,
      max,
    }),
    _ => None,
  };
  Ok(NoStore(Json(Whoami {
    quota,
    custom_slugs: who.can_manage() && settings.custom_slugs.allows(Some(who.is_admin())),
    roles: lonk_roles
      .iter()
      .filter(|role| who.roles.iter().any(|held| held == *role))
      .map(|role| role.to_string())
      .collect(),
    sub: who.sub,
    client: who.client_id,
  })))
}

/// What an anonymous caller may do here that a page cannot otherwise find
/// out. With auth on, `whoami` answers this for the person signed in; with
/// auth off there is nobody to ask about, so this is the only way to tell.
#[rocket::get("/api/features")]
pub fn features(auth: &State<Auth>, settings: &State<Settings>) -> Json<serde_json::Value> {
  let open = auth.config().is_none();
  Json(serde_json::json!({
    "auth": !open,
    "custom_slugs": open && settings.custom_slugs.allows(None),
  }))
}

/// RFC 9728 metadata telling clients which issuer to get tokens from.
/// 404 while auth is off, which is how clients tell.
#[rocket::get("/.well-known/oauth-protected-resource")]
pub fn auth_metadata(auth: &State<Auth>) -> Option<Json<serde_json::Value>> {
  auth.config().map(|cfg| Json(cfg.metadata()))
}

/// "https" when a proxy says so via X-Forwarded-Proto, else "http".
pub struct ForwardedProto(pub &'static str);

#[rocket::async_trait]
impl<'r> rocket::request::FromRequest<'r> for ForwardedProto {
  type Error = std::convert::Infallible;

  async fn from_request(
    req: &'r rocket::Request<'_>,
  ) -> rocket::request::Outcome<Self, Self::Error> {
    let proto = match req.headers().get_one("X-Forwarded-Proto") {
      Some("https") => "https",
      _ => "http",
    };
    rocket::request::Outcome::Success(ForwardedProto(proto))
  }
}

#[rocket::catch(default)]
pub fn default_catcher(status: Status, _req: &rocket::Request<'_>) -> Json<ErrorBody> {
  Json(ErrorBody {
    error: status.reason_lossy().to_string(),
  })
}

#[cfg(test)]
mod tests {
  use super::check_destination;
  use std::io::{BufRead, BufReader, Write};
  use std::net::TcpListener;

  /// HEAD returns 405, forcing the one-shot GET retry, which returns 200.
  #[test]
  fn check_destination_retries_get_on_405() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");

    let handle = std::thread::spawn(move || {
      for _ in 0..2 {
        let (stream, _) = listener.accept().expect("accept connection");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut request_line = String::new();
        reader
          .read_line(&mut request_line)
          .expect("read request line");
        // Drain the rest of the request head.
        loop {
          let mut line = String::new();
          reader.read_line(&mut line).expect("read header line");
          if line == "\r\n" || line.is_empty() {
            break;
          }
        }
        let mut stream = reader.into_inner();
        let response = if request_line.starts_with("HEAD") {
          "HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        } else {
          "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        };
        stream
          .write_all(response.as_bytes())
          .expect("write response");
        stream.flush().expect("flush response");
      }
    });

    let url = format!("http://{addr}/");
    let result = check_destination(&url);

    handle.join().expect("server thread panicked");
    assert_eq!(result, (true, Some(200), None));
  }
}
