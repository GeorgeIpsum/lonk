//! The API with auth on: a static test issuer stands in for Keycloak.

use lonkd::db::Db;
use lonkd_auth::testing::{access_token, jwks, proof, token_claims, TestKey};
use lonkd_auth::{AuthConfig, JwksSource};
use rocket::http::{ContentType, Header, Method, Status};
use rocket::local::blocking::{Client, LocalResponse};
use serde_json::Value;

const ISS: &str = "https://id.example.com/realms/lonk";
const BASE: &str = "https://s.example.com";
// Nothing listens on port 1, so status probes fail fast without leaving the host.
const DEAD_URL: &str = "http://127.0.0.1:1/";

struct World {
  client: Client,
  issuer: TestKey,
  _dir: tempfile::TempDir,
  db_path: String,
}

/// One caller: a key pair plus the identity the issuer vouches for.
struct Caller {
  key: TestKey,
  sub: &'static str,
  client: &'static str,
  roles: &'static [&'static str],
}

fn caller(sub: &'static str, client: &'static str, roles: &'static [&'static str]) -> Caller {
  Caller {
    key: TestKey::generate(client),
    sub,
    client,
    roles,
  }
}

fn alice() -> Caller {
  caller("sub-alice", "machine-a", &["lonk-user"])
}
fn bob() -> Caller {
  caller("sub-bob", "machine-b", &["lonk-user"])
}
fn admin() -> Caller {
  caller("sub-admin", "ops", &["lonk-admin"])
}

fn reader() -> Caller {
  caller("sub-reader", "consumer", &["lonk-reader"])
}

fn world() -> World {
  world_with(lonkd::Settings::default())
}

fn world_with(settings: lonkd::Settings) -> World {
  let issuer = TestKey::generate("iss-1");
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("lonk.db").to_str().unwrap().to_string();
  let cfg = AuthConfig {
    issuer: ISS.into(),
    audience: "lonk-api".into(),
    jwks: JwksSource::Static(jwks(&[&issuer])),
    public_url: BASE.into(),
    roles_claim: "roles".into(),
    clock_skew_secs: 30,
    web_client_id: "lonk-web".into(),
    cli_client_id: "lonk-cli".into(),
    mtls_cert_header: Some("X-Client-Cert".into()),
  };
  World {
    client: Client::tracked(lonkd::rocket_app_with(&db_path, Some(cfg), settings))
      .expect("valid rocket"),
    issuer,
    _dir: dir,
    db_path,
  }
}

impl World {
  fn token(&self, who: &Caller) -> String {
    access_token(
      &self.issuer,
      &token_claims(
        ISS,
        "lonk-api",
        who.sub,
        who.client,
        who.roles,
        &who.key.jkt(),
      ),
    )
  }

  /// A correctly authenticated request: fresh token, fresh proof for this
  /// method and path.
  fn send(&self, who: &Caller, method: Method, uri: &str, body: Option<&str>) -> LocalResponse<'_> {
    let token = self.token(who);
    let path = uri.split('?').next().unwrap();
    let dpop = proof(&who.key, method.as_str(), &format!("{BASE}{path}"), &token);
    let mut req = self
      .client
      .req(method, uri.to_string())
      .header(Header::new("Authorization", format!("DPoP {token}")))
      .header(Header::new("DPoP", dpop));
    if let Some(body) = body {
      req = req.header(ContentType::JSON).body(body.to_string());
    }
    req.dispatch()
  }

  fn create(&self, who: &Caller, url: &str) -> String {
    let res = self.send(
      who,
      Method::Post,
      "/api/links",
      Some(&format!(r#"{{"url": "{url}"}}"#)),
    );
    assert_eq!(res.status(), Status::Created);
    let body: Value = res.into_json().unwrap();
    body["id"].as_str().unwrap().to_string()
  }

  fn list(&self, who: &Caller, uri: &str) -> Vec<Value> {
    let res = self.send(who, Method::Get, uri, None);
    assert_eq!(res.status(), Status::Ok, "{uri}");
    res.into_json().unwrap()
  }

  /// A link from before auth was switched on: no owner.
  fn legacy_link(&self, id: &str) {
    let db = Db::open(&self.db_path).unwrap();
    assert!(db.insert(id, DEAD_URL, "[]", None, None).unwrap());
  }
}

fn ids(rows: &[Value]) -> Vec<&str> {
  rows.iter().map(|r| r["id"].as_str().unwrap()).collect()
}

#[test]
fn metadata_points_clients_at_the_issuer() {
  let w = world();
  let res = w
    .client
    .get("/.well-known/oauth-protected-resource")
    .dispatch();
  assert_eq!(res.status(), Status::Ok);
  let meta: Value = res.into_json().unwrap();
  assert_eq!(meta["resource"], BASE);
  assert_eq!(meta["authorization_servers"][0], ISS);
  // This world accepts certificate-bound tokens too, so DPoP is one of two
  // ways to hold a token, not the only one.
  assert_eq!(meta["tls_client_certificate_bound_access_tokens"], true);
  assert_eq!(meta["dpop_bound_access_tokens_required"], false);
}

#[test]
fn create_without_credentials_is_401_with_a_challenge_and_stores_nothing() {
  let w = world();
  let res = w
    .client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/x"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Unauthorized);
  let challenge = res
    .headers()
    .get_one("WWW-Authenticate")
    .unwrap()
    .to_string();
  assert!(challenge.starts_with("DPoP "), "{challenge}");
  assert!(challenge.contains(&format!(
    r#"resource_metadata="{BASE}/.well-known/oauth-protected-resource""#
  )));
  let body: Value = res.into_json().unwrap();
  assert_eq!(body["error"], "authentication required");
  assert!(w.list(&admin(), "/api/links?all=true").is_empty());
}

#[test]
fn create_with_a_valid_token_records_the_owner() {
  let w = world();
  let a = alice();
  let id = w.create(&a, "https://example.com/mine");
  let rows = w.list(&a, "/api/links");
  assert_eq!(ids(&rows), [id.as_str()]);
  assert_eq!(rows[0]["url"], "https://example.com/mine");
  assert_eq!(rows[0]["owner_sub"], "sub-alice");
  assert_eq!(rows[0]["owner_client"], "machine-a");
}

#[test]
fn public_routes_stay_open() {
  let w = world();
  let id = w.create(&alice(), "https://example.com/target");
  let res = w.client.get(format!("/{id}")).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  assert_eq!(
    res.headers().get_one("Location"),
    Some("https://example.com/target")
  );
  assert_eq!(
    w.client.get(format!("/{id}/qr")).dispatch().status(),
    Status::Ok
  );
  let res = w
    .client
    .post("/api/valid")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Ok);
  assert_eq!(w.client.get("/").dispatch().status(), Status::Ok);
}

#[test]
fn a_token_without_a_lonk_role_is_403() {
  let w = world();
  let nobody = caller("sub-nobody", "other-app", &["offline_access"]);
  let res = w.send(
    &nobody,
    Method::Post,
    "/api/links",
    Some(r#"{"url": "https://example.com/x"}"#),
  );
  assert_eq!(res.status(), Status::Forbidden);
  assert!(res.headers().get_one("WWW-Authenticate").is_some());
}

#[test]
fn a_stolen_token_is_useless_without_the_key() {
  let w = world();
  let a = alice();
  let token = w.token(&a);
  let body = r#"{"url": "https://example.com/x"}"#;
  let post = |headers: Vec<Header<'static>>| {
    let mut req = w
      .client
      .post("/api/links")
      .header(ContentType::JSON)
      .body(body);
    for h in headers {
      req = req.header(h);
    }
    req.dispatch().status()
  };
  // As a bearer token, with no proof, and with the thief's own proof.
  assert_eq!(
    post(vec![Header::new(
      "Authorization",
      format!("Bearer {token}")
    )]),
    Status::Unauthorized
  );
  assert_eq!(
    post(vec![Header::new("Authorization", format!("DPoP {token}"))]),
    Status::Unauthorized
  );
  let thief = TestKey::generate("thief");
  assert_eq!(
    post(vec![
      Header::new("Authorization", format!("DPoP {token}")),
      Header::new(
        "DPoP",
        proof(&thief, "POST", &format!("{BASE}/api/links"), &token)
      ),
    ]),
    Status::Unauthorized
  );
  assert!(w.list(&a, "/api/links").is_empty());
}

#[test]
fn a_captured_request_cannot_be_replayed_or_redirected() {
  let w = world();
  let a = alice();
  let token = w.token(&a);
  let dpop = proof(&a.key, "POST", &format!("{BASE}/api/links"), &token);
  let send = |method: Method, uri: &str| {
    w.client
      .req(method, uri.to_string())
      .header(ContentType::JSON)
      .header(Header::new("Authorization", format!("DPoP {token}")))
      .header(Header::new("DPoP", dpop.clone()))
      .body(r#"{"url": "https://example.com/x"}"#)
      .dispatch()
      .status()
  };
  // The proof was made for POST /api/links: no good for another route.
  assert_eq!(send(Method::Get, "/api/links"), Status::Unauthorized);
  assert_eq!(send(Method::Post, "/api/links"), Status::Created);
  assert_eq!(send(Method::Post, "/api/links"), Status::Unauthorized);
  assert_eq!(w.list(&a, "/api/links").len(), 1);
}

#[test]
fn status_is_for_the_owner_or_an_admin() {
  let w = world();
  let (a, b) = (alice(), bob());
  let id = w.create(&a, DEAD_URL);
  let uri = format!("/{id}/status");

  let res = w.send(&a, Method::Get, &uri, None);
  assert_eq!(res.status(), Status::Ok);
  let body: Value = res.into_json().unwrap();
  assert_eq!(body["alive"], false);

  assert_eq!(
    w.send(&admin(), Method::Get, &uri, None).status(),
    Status::Ok
  );
  // Someone else's link looks exactly like a missing one.
  assert_eq!(
    w.send(&b, Method::Get, &uri, None).status(),
    Status::NotFound
  );
  assert_eq!(
    w.send(&b, Method::Get, "/nosuch1/status", None).status(),
    Status::NotFound
  );
  assert_eq!(w.client.get(uri).dispatch().status(), Status::Unauthorized);
}

#[test]
fn list_shows_only_the_callers_links_unless_admin() {
  let w = world();
  let (a, b, root) = (alice(), bob(), admin());
  let a1 = w.create(&a, "https://example.com/a1");
  let b1 = w.create(&b, "https://example.com/b1");
  let a2 = w.create(&a, "https://example.com/a2");
  w.legacy_link("old0001");

  assert_eq!(ids(&w.list(&a, "/api/links")), [a2.as_str(), a1.as_str()]);
  assert_eq!(ids(&w.list(&b, "/api/links")), [b1.as_str()]);
  // Naming yourself is allowed; naming anyone else, or everyone, is not.
  assert_eq!(w.list(&a, "/api/links?owner=sub-alice").len(), 2);
  for uri in ["/api/links?owner=sub-bob", "/api/links?all=true"] {
    assert_eq!(
      w.send(&a, Method::Get, uri, None).status(),
      Status::Forbidden
    );
  }

  assert!(w.list(&root, "/api/links").is_empty());
  assert_eq!(
    ids(&w.list(&root, "/api/links?owner=sub-alice")),
    [a2.as_str(), a1.as_str()]
  );
  let everything = w.list(&root, "/api/links?all=true");
  assert_eq!(
    ids(&everything),
    ["old0001", a2.as_str(), b1.as_str(), a1.as_str()]
  );
  assert!(everything[0].get("owner_sub").is_none());

  assert_eq!(
    w.client.get("/api/links").dispatch().status(),
    Status::Unauthorized
  );
}

#[test]
fn list_pages_with_limit_and_before() {
  let w = world();
  let a = alice();
  let made: Vec<String> = (0..3)
    .map(|n| w.create(&a, &format!("https://example.com/{n}")))
    .collect();
  let first = w.list(&a, "/api/links?limit=2");
  assert_eq!(ids(&first), [made[2].as_str(), made[1].as_str()]);
  let rest = w.list(&a, &format!("/api/links?limit=2&before={}", made[1]));
  assert_eq!(ids(&rest), [made[0].as_str()]);
  // Out-of-range limits are clamped, not rejected.
  assert_eq!(w.list(&a, "/api/links?limit=0").len(), 1);
  assert_eq!(w.list(&a, "/api/links?limit=100000").len(), 3);
}

#[test]
fn delete_is_for_the_owner_or_an_admin() {
  let w = world();
  let (a, b, root) = (alice(), bob(), admin());
  let mine = w.create(&a, "https://example.com/mine");
  let other = w.create(&a, "https://example.com/other");
  let uri = format!("/api/links/{mine}");

  assert_eq!(
    w.client.delete(uri.clone()).dispatch().status(),
    Status::Unauthorized
  );
  assert_eq!(
    w.send(&b, Method::Delete, &uri, None).status(),
    Status::NotFound
  );
  assert_eq!(
    w.client.get(format!("/{mine}")).dispatch().status(),
    Status::SeeOther,
    "a refused delete must leave the link alone"
  );

  assert_eq!(
    w.send(&a, Method::Delete, &uri, None).status(),
    Status::NoContent
  );
  assert_eq!(
    w.client.get(format!("/{mine}")).dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    w.send(&a, Method::Delete, &uri, None).status(),
    Status::NotFound
  );

  assert_eq!(
    w.send(&root, Method::Delete, &format!("/api/links/{other}"), None)
      .status(),
    Status::NoContent
  );
  assert!(w.list(&a, "/api/links").is_empty());
}

#[test]
fn legacy_unowned_links_redirect_for_all_but_are_managed_only_by_admins() {
  let w = world();
  let (a, root) = (alice(), admin());
  w.legacy_link("old0001");

  assert_eq!(
    w.client.get("/old0001").dispatch().status(),
    Status::SeeOther
  );
  assert!(w.list(&a, "/api/links").is_empty());
  assert_eq!(
    w.send(&a, Method::Get, "/old0001/status", None).status(),
    Status::NotFound
  );
  assert_eq!(
    w.send(&a, Method::Delete, "/api/links/old0001", None)
      .status(),
    Status::NotFound
  );

  assert_eq!(
    w.send(&root, Method::Get, "/old0001/status", None).status(),
    Status::Ok
  );
  assert_eq!(
    w.send(&root, Method::Delete, "/api/links/old0001", None)
      .status(),
    Status::NoContent
  );
  assert_eq!(
    w.client.get("/old0001").dispatch().status(),
    Status::NotFound
  );
}

#[test]
fn an_expired_link_is_listed_as_such_and_can_only_be_deleted() {
  let w = world();
  let (a, b) = (alice(), bob());
  let live = w.create(&a, "https://example.com/live");
  {
    let db = Db::open(&w.db_path).unwrap();
    let owner = lonkd::db::Owner {
      sub: a.sub,
      client: a.client,
    };
    let past = Some(lonkd::db::now() - 60);
    assert!(db
      .insert("gone001", DEAD_URL, "[]", Some(owner), past)
      .unwrap());
  }
  assert_eq!(
    w.client.get("/gone001").dispatch().status(),
    Status::NotFound
  );
  // Not even its owner can probe it: there is nothing left to probe.
  assert_eq!(
    w.send(&a, Method::Get, "/gone001/status", None).status(),
    Status::NotFound
  );

  let rows = w.list(&a, "/api/links");
  assert_eq!(ids(&rows), ["gone001", live.as_str()]);
  assert_eq!(rows[0]["expired"], true);
  assert!(rows[0]["expires_at"].is_string());
  assert!(rows[1].get("expired").is_none());
  assert!(rows[1].get("expires_at").is_none());

  // The owner tidies it away; nobody else can.
  assert_eq!(
    w.send(&b, Method::Delete, "/api/links/gone001", None)
      .status(),
    Status::NotFound
  );
  assert_eq!(
    w.send(&a, Method::Delete, "/api/links/gone001", None)
      .status(),
    Status::NoContent
  );
  assert_eq!(ids(&w.list(&a, "/api/links")), [live.as_str()]);
}

#[test]
fn an_authenticated_create_can_set_an_expiry() {
  let w = world();
  let a = alice();
  let res = w.send(
    &a,
    Method::Post,
    "/api/links",
    Some(r#"{"url": "https://example.com/week", "expires_in": 604800}"#),
  );
  assert_eq!(res.status(), Status::Created);
  let body: Value = res.into_json().unwrap();
  let rows = w.list(&a, "/api/links");
  assert_eq!(rows[0]["expires_at"], body["expires_at"]);
  assert!(rows[0].get("expired").is_none());
}

#[test]
fn expired_token_is_refused_with_a_reason() {
  let w = world();
  let a = alice();
  let mut claims = token_claims(ISS, "lonk-api", a.sub, a.client, a.roles, &a.key.jkt());
  claims["exp"] = serde_json::json!(lonkd_auth::testing::now() - 3600);
  let token = access_token(&w.issuer, &claims);
  let res = w
    .client
    .get("/api/links")
    .header(Header::new("Authorization", format!("DPoP {token}")))
    .header(Header::new(
      "DPoP",
      proof(&a.key, "GET", &format!("{BASE}/api/links"), &token),
    ))
    .dispatch();
  assert_eq!(res.status(), Status::Unauthorized);
  let challenge = res.headers().get_one("WWW-Authenticate").unwrap();
  assert!(
    challenge.contains(r#"error="invalid_token""#),
    "{challenge}"
  );
  assert!(challenge.contains("expired"), "{challenge}");
}

// --- certificate-bound tokens (the proxy forwards the verified certificate) ---

const CERT_A: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 1, 2, 3, 4];
const CERT_B: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 9, 9, 9, 9];

/// Base64 DER, as Caddy's `certificate_der_base64` placeholder produces.
fn forwarded(der: &[u8]) -> String {
  const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let mut out = String::new();
  for chunk in der.chunks(3) {
    let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | *b as u32) << (8 * (3 - chunk.len()));
    for i in 0..4 {
      if i <= chunk.len() {
        out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
      } else {
        out.push('=');
      }
    }
  }
  out
}

impl World {
  /// A token for `who` bound to `cert` instead of a DPoP key.
  fn cert_token(&self, who: &Caller, cert: &[u8]) -> String {
    let mut claims = token_claims(ISS, "lonk-api", who.sub, who.client, who.roles, "unused");
    claims["cnf"] = serde_json::json!({"x5t#S256": lonkd_auth::cert::thumbprint(cert)});
    access_token(&self.issuer, &claims)
  }

  fn post_with(&self, headers: Vec<Header<'static>>) -> Status {
    let mut req = self
      .client
      .post("/api/links")
      .header(ContentType::JSON)
      .body(r#"{"url": "https://example.com/mtls"}"#);
    for h in headers {
      req = req.header(h);
    }
    req.dispatch().status()
  }
}

#[test]
fn certificate_bound_token_works_with_the_forwarded_certificate() {
  let w = world();
  let a = alice();
  let token = w.cert_token(&a, CERT_A);
  let bearer = || Header::new("Authorization", format!("Bearer {token}"));

  assert_eq!(
    w.post_with(vec![
      bearer(),
      Header::new("X-Client-Cert", forwarded(CERT_A))
    ]),
    Status::Created
  );
  // No single-use proof here: the same token and certificate work again.
  assert_eq!(
    w.post_with(vec![
      bearer(),
      Header::new("X-Client-Cert", forwarded(CERT_A))
    ]),
    Status::Created
  );
  let rows = w.list(&a, "/api/links");
  assert_eq!(rows.len(), 2);
  assert_eq!(rows[0]["owner_client"], "machine-a");
}

#[test]
fn certificate_bound_token_is_refused_without_the_right_certificate() {
  let w = world();
  let a = alice();
  let token = w.cert_token(&a, CERT_A);
  let bearer = || Header::new("Authorization", format!("Bearer {token}"));

  // No certificate, an empty header (what the proxy sends for a client
  // without one), another certificate, the header under another name, and
  // two copies of the header.
  assert_eq!(w.post_with(vec![bearer()]), Status::Unauthorized);
  assert_eq!(
    w.post_with(vec![bearer(), Header::new("X-Client-Cert", "")]),
    Status::Unauthorized
  );
  assert_eq!(
    w.post_with(vec![
      bearer(),
      Header::new("X-Client-Cert", forwarded(CERT_B))
    ]),
    Status::Unauthorized
  );
  assert_eq!(
    w.post_with(vec![
      bearer(),
      Header::new("Client-Cert", forwarded(CERT_A))
    ]),
    Status::Unauthorized
  );
  assert_eq!(
    w.post_with(vec![
      bearer(),
      Header::new("X-Client-Cert", forwarded(CERT_A)),
      Header::new("X-Client-Cert", forwarded(CERT_A)),
    ]),
    Status::Unauthorized
  );
  assert!(w.list(&a, "/api/links").is_empty());
}

const WITH_METADATA: &str =
  r#"{"url": "https://example.com/m", "metadata": {"order": 7, "tags": ["a", "b"]}}"#;

fn create_body(w: &World, who: &Caller, body: &str) -> Value {
  let res = w.send(who, Method::Post, "/api/links", Some(body));
  assert_eq!(res.status(), Status::Created, "{body}");
  res.into_json().unwrap()
}

#[test]
fn metadata_comes_back_on_lookup_for_owner_admin_and_reader_only() {
  let w = world();
  let (a, b) = (alice(), bob());
  let made = create_body(&w, &a, WITH_METADATA);
  let expected = serde_json::json!({"order": 7, "tags": ["a", "b"]});
  assert_eq!(made["metadata"], expected);
  let id = made["id"].as_str().unwrap();
  let uri = format!("/api/links/{id}");

  for who in [&a, &admin(), &reader()] {
    let res = w.send(who, Method::Get, &uri, None);
    assert_eq!(res.status(), Status::Ok, "{}", who.sub);
    assert_eq!(res.headers().get_one("Cache-Control"), Some("no-store"));
    let body: Value = res.into_json().unwrap();
    assert_eq!(body["metadata"], expected);
    assert_eq!(body["id"], id);
    assert_eq!(body["url"], "https://example.com/m");
    assert_eq!(body["owner_sub"], "sub-alice");
  }

  // Another user gets exactly what a slug that does not exist gets.
  let other = w.send(&b, Method::Get, &uri, None);
  assert_eq!(other.status(), Status::NotFound);
  let other = other.into_string().unwrap();
  for who in [&b, &reader(), &admin()] {
    let missing = w.send(who, Method::Get, "/api/links/nosuch1", None);
    assert_eq!(missing.status(), Status::NotFound);
    assert_eq!(missing.into_string().unwrap(), other);
  }

  // No credentials: challenged, and told nothing.
  let anon = w.client.get(uri.clone()).dispatch();
  assert_eq!(anon.status(), Status::Unauthorized);
  assert!(!anon.into_string().unwrap().contains("order"));

  // A link without metadata has no such member.
  let plain = w.create(&a, "https://example.com/plain");
  let res = w.send(&a, Method::Get, &format!("/api/links/{plain}"), None);
  let body: Value = res.into_json().unwrap();
  assert!(body.get("metadata").is_none());
}

#[test]
fn the_list_never_includes_metadata() {
  let w = world();
  let a = alice();
  create_body(&w, &a, WITH_METADATA);
  for (who, uri) in [(&a, "/api/links"), (&admin(), "/api/links?all=true")] {
    let res = w.send(who, Method::Get, uri, None);
    let text = res.into_string().unwrap();
    assert!(
      !text.contains("metadata") && !text.contains("order"),
      "{text}"
    );
  }
}

#[test]
fn a_reader_can_look_up_and_do_nothing_else() {
  let w = world();
  let (a, r) = (alice(), reader());
  let id = w.create(&a, DEAD_URL);
  let refused = [
    (Method::Post, "/api/links".to_string(), Some(WITH_METADATA)),
    (Method::Get, "/api/links".to_string(), None),
    (Method::Get, "/api/links?all=true".to_string(), None),
    (Method::Get, format!("/{id}/status"), None),
    (Method::Delete, format!("/api/links/{id}"), None),
  ];
  for (method, uri, body) in refused {
    let res = w.send(&r, method, &uri, body);
    assert_eq!(res.status(), Status::Forbidden, "{method} {uri}");
    assert!(res.headers().get_one("WWW-Authenticate").is_some());
  }
  // Nothing was created or deleted.
  assert_eq!(ids(&w.list(&admin(), "/api/links?all=true")), [id.as_str()]);
  assert_eq!(
    w.send(&r, Method::Get, &format!("/api/links/{id}"), None)
      .status(),
    Status::Ok
  );

  // Holding both roles gives both abilities.
  let both = caller("sub-both", "pipeline", &["lonk-user", "lonk-reader"]);
  let mine = w.create(&both, "https://example.com/both");
  for link in [&id, &mine] {
    assert_eq!(
      w.send(&both, Method::Get, &format!("/api/links/{link}"), None)
        .status(),
      Status::Ok
    );
  }
  // ...but still not managing someone else's link.
  assert_eq!(
    w.send(&both, Method::Delete, &format!("/api/links/{id}"), None)
      .status(),
    Status::NotFound
  );
}

#[test]
fn an_expired_link_is_gone_for_a_reader_but_not_its_owner() {
  let w = world();
  let a = alice();
  {
    let db = Db::open(&w.db_path).unwrap();
    let owner = lonkd::db::Owner {
      sub: a.sub,
      client: a.client,
    };
    let extras = lonkd::db::Extras {
      expires_at: Some(lonkd::db::now() - 60),
      metadata: Some(r#"{"order":7}"#),
      ref_param: None,
      ..Default::default()
    };
    assert!(db
      .insert_with("gone001", DEAD_URL, "[]", Some(owner), extras)
      .unwrap());
  }
  for who in [&a, &admin()] {
    let res = w.send(who, Method::Get, "/api/links/gone001", None);
    assert_eq!(res.status(), Status::Ok);
    let body: Value = res.into_json().unwrap();
    assert_eq!(body["expired"], true);
    assert_eq!(body["metadata"]["order"], 7);
  }
  for who in [&reader(), &bob()] {
    assert_eq!(
      w.send(who, Method::Get, "/api/links/gone001", None)
        .status(),
      Status::NotFound
    );
  }
}

#[test]
fn legacy_unowned_links_are_looked_up_by_admins_and_readers_only() {
  let w = world();
  w.legacy_link("old0001");
  for (who, status) in [
    (admin(), Status::Ok),
    (reader(), Status::Ok),
    (alice(), Status::NotFound),
  ] {
    assert_eq!(
      w.send(&who, Method::Get, "/api/links/old0001", None)
        .status(),
      status,
      "{}",
      who.sub
    );
  }
}

/// Everything a member of the public receives when following a link.
fn followed(w: &World, id: &str) -> (Status, Vec<(String, String)>, Option<String>) {
  let res = w.client.get(format!("/{id}")).dispatch();
  let headers = res
    .headers()
    .iter()
    .map(|h| (h.name().to_string(), h.value().to_string()))
    .collect();
  (res.status(), headers, res.into_string())
}

#[test]
fn following_a_link_is_identical_with_and_without_metadata() {
  let w = world();
  let a = alice();
  let headers = r#""headers": [["X-Demo", "1"]]"#;
  let plain = create_body(
    &w,
    &a,
    &format!(r#"{{"url": "https://example.com/same", {headers}}}"#),
  );
  let big = "x".repeat(8000);
  let loaded = create_body(
    &w,
    &a,
    &format!(
      r#"{{"url": "https://example.com/same", {headers}, "metadata": {{"secret": "{big}"}}}}"#
    ),
  );
  let (plain, loaded) = (
    plain["id"].as_str().unwrap(),
    loaded["id"].as_str().unwrap(),
  );
  let seen = followed(&w, plain);
  assert_eq!(seen.0, Status::SeeOther);
  assert!(seen.1.iter().any(|(name, _)| name == "Location"));
  assert_eq!(seen, followed(&w, loaded));

  // The QR code and the status probe say nothing about it either.
  let qr = w.client.get(format!("/{loaded}/qr")).dispatch();
  assert!(!qr.into_string().unwrap().contains("secret"));
  let status = w.send(&a, Method::Get, &format!("/{loaded}/status"), None);
  let status = status.into_string().unwrap();
  assert!(!status.contains("secret") && !status.contains("metadata"));
}

#[test]
fn metadata_must_be_an_object_within_the_size_and_depth_limits() {
  let w = world_with(lonkd::Settings {
    metadata_max_bytes: 64,
    ..lonkd::Settings::default()
  });
  let a = alice();
  let post = |metadata: &str| {
    let body = format!(r#"{{"url": "https://example.com/x", "metadata": {metadata}}}"#);
    w.send(&a, Method::Post, "/api/links", Some(&body))
  };
  // {"k":"…"} is 8 bytes around the value.
  assert_eq!(
    post(&format!(r#"{{"k": "{}"}}"#, "v".repeat(56))).status(),
    Status::Created
  );
  let res = post(&format!(r#"{{"k": "{}"}}"#, "v".repeat(57)));
  assert_eq!(res.status(), Status::BadRequest);
  let body: Value = res.into_json().unwrap();
  assert!(body["error"].as_str().unwrap().contains("max 64"));

  for bad in ["[1, 2]", r#""label""#, "3", "true"] {
    assert_eq!(post(bad).status(), Status::BadRequest, "{bad}");
  }
  let deep = format!("{}1{}", r#"{"k":"#.repeat(17), "}".repeat(17));
  let res = post(&deep);
  assert_eq!(res.status(), Status::BadRequest);
  assert!(res.into_string().unwrap().contains("nested"));

  // null is the same as leaving it out.
  let res = post("null");
  assert_eq!(res.status(), Status::Created);
  let body: Value = res.into_json().unwrap();
  assert!(body.get("metadata").is_none());
  // Only the two accepted links exist.
  assert_eq!(w.list(&a, "/api/links").len(), 2);
}

#[test]
fn the_ref_parameter_is_listed_and_looked_up_but_reveals_no_metadata() {
  let w = world();
  let a = alice();
  let made = create_body(
    &w,
    &a,
    r#"{"url": "https://example.com/r?x=1", "ref": true, "metadata": {"order": 7}}"#,
  );
  let id = made["id"].as_str().unwrap();
  assert_eq!(made["ref"], "lonk");
  assert_eq!(made["url"], "https://example.com/r?x=1");
  let res = w.client.get(format!("/{id}")).dispatch();
  assert_eq!(
    res.headers().get_one("Location").unwrap(),
    format!("https://example.com/r?x=1&lonk={id}")
  );
  assert_eq!(w.list(&a, "/api/links")[0]["ref"], "lonk");

  // The consumer's check: the looked-up url is the one it is serving.
  let res = w.send(&reader(), Method::Get, &format!("/api/links/{id}"), None);
  let body: Value = res.into_json().unwrap();
  assert_eq!(body["url"], "https://example.com/r?x=1");
  assert_eq!(body["ref"], "lonk");
  assert_eq!(body["metadata"]["order"], 7);
}

#[test]
fn whoami_reports_the_callers_lonk_roles_and_nothing_else() {
  let w = world();
  let mixed = caller(
    "sub-mixed",
    "pipeline",
    &["offline_access", "lonk-reader", "lonk-user"],
  );
  for (who, roles) in [
    (alice(), serde_json::json!(["lonk-user"])),
    (admin(), serde_json::json!(["lonk-admin"])),
    (reader(), serde_json::json!(["lonk-reader"])),
    (mixed, serde_json::json!(["lonk-user", "lonk-reader"])),
  ] {
    let res = w.send(&who, Method::Get, "/api/whoami", None);
    assert_eq!(res.status(), Status::Ok, "{}", who.sub);
    assert_eq!(res.headers().get_one("Cache-Control"), Some("no-store"));
    let body: Value = res.into_json().unwrap();
    assert_eq!(body["roles"], roles);
    assert_eq!(body["sub"], who.sub);
    assert_eq!(body["client"], who.client);
  }
  assert_eq!(
    w.client.get("/api/whoami").dispatch().status(),
    Status::Unauthorized
  );
  let nobody = caller("sub-nobody", "other-app", &["offline_access"]);
  assert_eq!(
    w.send(&nobody, Method::Get, "/api/whoami", None).status(),
    Status::Forbidden
  );
}

const POINTABLE: &str = r#"{"url": "https://example.com/p?x=1", "pointable": true, "ref": true,
  "headers": [["X-Demo", "1"]], "metadata": {"order": 7}, "expires_in": 3600}"#;

fn point(w: &World, who: &Caller, target: &str, body: &str) -> (Status, Value) {
  let uri = format!("/api/links/{target}/pointers");
  let res = w.send(who, Method::Post, &uri, Some(body));
  (res.status(), res.into_json().unwrap())
}

#[test]
fn an_admin_points_a_new_link_at_one_that_allows_it() {
  let w = world();
  let a = alice();
  let original = create_body(&w, &a, POINTABLE);
  assert_eq!(original["pointable"], true);
  let old = original["id"].as_str().unwrap();

  let (status, made) = point(&w, &admin(), old, r#"{"expires_in": 60}"#);
  assert_eq!(status, Status::Created);
  let new = made["id"].as_str().unwrap();
  assert_ne!(new, old);
  assert_eq!(made["points_to"], old);
  assert_eq!(made["url"], "https://example.com/p?x=1");
  assert_eq!(made["headers"], serde_json::json!([["X-Demo", "1"]]));
  assert_eq!(made["metadata"]["order"], 7);
  assert_eq!(made["ref"], "lonk");
  assert_eq!(made["pointable"], true);
  assert_eq!(made["short_url"], format!("/{new}"));
  // Its own expiry, not the original's hour.
  assert!(made["expires_at"].as_str().unwrap() < original["expires_at"].as_str().unwrap());

  // Following it: the original's destination and headers, its own slug.
  let res = w.client.get(format!("/{new}")).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  assert_eq!(
    res.headers().get_one("Location").unwrap(),
    format!("https://example.com/p?x=1&lonk={new}")
  );
  assert_eq!(res.headers().get_one("X-Demo"), Some("1"));

  // It belongs to the admin: the original's owner neither lists it nor
  // can look it up or delete it; a reader can read it like any live link.
  assert_eq!(ids(&w.list(&a, "/api/links")), [old]);
  let uri = format!("/api/links/{new}");
  assert_eq!(
    w.send(&a, Method::Get, &uri, None).status(),
    Status::NotFound
  );
  assert_eq!(
    w.send(&a, Method::Delete, &uri, None).status(),
    Status::NotFound
  );
  let res = w.send(&reader(), Method::Get, &uri, None);
  let seen: Value = res.into_json().unwrap();
  assert_eq!(seen["points_to"], old);
  assert_eq!(seen["metadata"]["order"], 7);
  assert_eq!(seen["owner_sub"], "sub-admin");
  let mine = w.list(&admin(), "/api/links");
  assert_eq!(mine[0]["points_to"], old);

  // No expiry asked for: the pointer never expires.
  let (_, forever) = point(&w, &admin(), old, "{}");
  assert!(forever.get("expires_at").is_none());
}

#[test]
fn a_pointer_refreshes_an_expired_link_and_survives_its_deletion() {
  let w = world();
  let a = alice();
  {
    let db = Db::open(&w.db_path).unwrap();
    let owner = lonkd::db::Owner {
      sub: a.sub,
      client: a.client,
    };
    let extras = lonkd::db::Extras {
      expires_at: Some(lonkd::db::now() - 60),
      metadata: Some(r#"{"order":7}"#),
      ref_param: None,
      pointable: true,
      ..Default::default()
    };
    assert!(db
      .insert_with(
        "gone001",
        "https://example.com/old",
        "[]",
        Some(owner),
        extras
      )
      .unwrap());
  }
  assert_eq!(
    w.client.get("/gone001").dispatch().status(),
    Status::NotFound
  );
  let (status, made) = point(&w, &admin(), "gone001", "{}");
  assert_eq!(status, Status::Created);
  let new = made["id"].as_str().unwrap().to_string();
  let follow = |id: &str| {
    let res = w.client.get(format!("/{id}")).dispatch();
    (
      res.status(),
      res.headers().get_one("Location").map(str::to_string),
    )
  };
  assert_eq!(
    follow(&new),
    (
      Status::SeeOther,
      Some("https://example.com/old".to_string())
    )
  );
  // The old short link itself stays dead.
  assert_eq!(follow("gone001").0, Status::NotFound);

  // A pointer to the pointer records the original, and both keep working
  // once the original is gone.
  let (_, second) = point(&w, &admin(), &new, "{}");
  assert_eq!(second["points_to"], "gone001");
  assert_eq!(
    w.send(&a, Method::Delete, "/api/links/gone001", None)
      .status(),
    Status::NoContent
  );
  assert_eq!(follow(&new).0, Status::SeeOther);
  assert_eq!(follow(second["id"].as_str().unwrap()).0, Status::SeeOther);
  let res = w.send(&reader(), Method::Get, &format!("/api/links/{new}"), None);
  let seen: Value = res.into_json().unwrap();
  assert_eq!(seen["metadata"]["order"], 7);
}

#[test]
fn one_link_can_have_several_independent_pointers() {
  let w = world();
  let a = alice();
  let original = create_body(&w, &a, POINTABLE);
  let old = original["id"].as_str().unwrap();

  let (first_status, first) = point(&w, &admin(), old, r#"{"expires_in": 60}"#);
  let (second_status, second) = point(&w, &admin(), old, "{}");
  assert_eq!(first_status, Status::Created);
  assert_eq!(second_status, Status::Created);
  let one = first["id"].as_str().unwrap();
  let two = second["id"].as_str().unwrap();
  assert_ne!(one, two);
  assert_ne!(one, old);
  assert_ne!(two, old);

  // Both name the same original and carry the same copy, each with its
  // own expiry.
  for made in [&first, &second] {
    assert_eq!(made["points_to"], old);
    assert_eq!(made["url"], "https://example.com/p?x=1");
    assert_eq!(made["metadata"]["order"], 7);
  }
  assert!(first.get("expires_at").is_some());
  assert!(second.get("expires_at").is_none());

  // All three redirect at once, each appending its own slug.
  let location = |id: &str| {
    let res = w.client.get(format!("/{id}")).dispatch();
    res.headers().get_one("Location").map(str::to_string)
  };
  for id in [old, one, two] {
    assert_eq!(
      location(id),
      Some(format!("https://example.com/p?x=1&lonk={id}"))
    );
  }

  // The admin's list shows both under the original's slug.
  let mine = w.list(&admin(), "/api/links");
  let family: Vec<&str> = mine
    .iter()
    .filter(|row| row["points_to"] == old)
    .map(|row| row["id"].as_str().unwrap())
    .collect();
  assert_eq!(family.len(), 2);
  assert!(family.contains(&one) && family.contains(&two));

  // Deleting one pointer leaves the other and the original alone.
  let uri = format!("/api/links/{one}");
  assert_eq!(
    w.send(&admin(), Method::Delete, &uri, None).status(),
    Status::NoContent
  );
  assert_eq!(location(one), None);
  assert!(location(two).is_some());
  assert!(location(old).is_some());
}

fn limited(live: &str, total: &str) -> String {
  format!(
    r#"{{"url": "https://example.com/l", "pointable": true,
        "max_live_pointers": {live}, "max_total_pointers": {total}}}"#
  )
}

#[test]
fn the_live_limit_frees_a_slot_and_the_total_limit_does_not() {
  let w = world();
  let a = alice();
  let made = create_body(&w, &a, &limited("1", "3"));
  assert_eq!(made["max_live_pointers"], 1);
  assert_eq!(made["max_total_pointers"], 3);
  let old = made["id"].as_str().unwrap();
  let counts = |id: &str| {
    let res = w.send(&admin(), Method::Get, &format!("/api/links/{id}"), None);
    res.into_json::<Value>().unwrap()["pointers"].clone()
  };
  assert_eq!(counts(old), serde_json::json!({"live": 0, "total": 0}));

  let (status, first) = point(&w, &admin(), old, "{}");
  assert_eq!(status, Status::Created);
  // The pointer carries the limits, and the list shows them.
  assert_eq!(first["max_live_pointers"], 1);
  assert_eq!(first["max_total_pointers"], 3);
  assert_eq!(w.list(&a, "/api/links")[0]["max_total_pointers"], 3);
  let one = first["id"].as_str().unwrap();

  // One live pointer is all this link allows, whichever member is asked.
  for target in [old, one] {
    let (status, body) = point(&w, &admin(), target, "{}");
    assert_eq!(status, Status::Conflict);
    assert_eq!(
      body["error"],
      "this link has reached its limit of live pointers"
    );
  }
  assert_eq!(counts(one), serde_json::json!({"live": 1, "total": 1}));

  // Deleting it frees the live slot, but it still counts toward the total.
  let delete = |id: &str| {
    let uri = format!("/api/links/{id}");
    assert_eq!(
      w.send(&admin(), Method::Delete, &uri, None).status(),
      Status::NoContent
    );
  };
  delete(one);
  let (_, second) = point(&w, &admin(), old, "{}");
  delete(second["id"].as_str().unwrap());
  let (status, third) = point(&w, &admin(), old, "{}");
  assert_eq!(status, Status::Created);
  assert_eq!(counts(old), serde_json::json!({"live": 1, "total": 3}));

  // Three have been made. With both limits reached the total is the one
  // reported, and freeing the live slot no longer helps.
  let total = "this link has reached its limit of pointers";
  assert_eq!(point(&w, &admin(), old, "{}").1["error"], total);
  delete(third["id"].as_str().unwrap());
  let (status, body) = point(&w, &admin(), old, "{}");
  assert_eq!(status, Status::Conflict);
  assert_eq!(body["error"], total);
  assert_eq!(counts(old), serde_json::json!({"live": 0, "total": 3}));
}

#[test]
fn only_an_admin_sees_how_many_pointers_a_link_has() {
  let w = world();
  let a = alice();
  let made = create_body(&w, &a, &limited("2", "null"));
  assert_eq!(made["max_live_pointers"], 2);
  assert!(made.get("max_total_pointers").is_none());
  let old = made["id"].as_str().unwrap();
  point(&w, &admin(), old, "{}");
  let uri = format!("/api/links/{old}");
  let seen = |who: &Caller| w.send(who, Method::Get, &uri, None).into_json::<Value>();
  assert_eq!(seen(&admin()).unwrap()["pointers"]["live"], 1);
  // The owner and a reader learn the limit, not how much of it is used.
  for who in [&a, &reader()] {
    let body = seen(who).unwrap();
    assert_eq!(body["max_live_pointers"], 2);
    assert!(body.get("pointers").is_none(), "{body}");
  }
  // A link that allows no pointers has no counts to show.
  let plain = create_body(&w, &a, r#"{"url": "https://example.com/plain"}"#);
  let uri = format!("/api/links/{}", plain["id"].as_str().unwrap());
  let body: Value = w
    .send(&admin(), Method::Get, &uri, None)
    .into_json()
    .unwrap();
  assert!(body.get("pointers").is_none(), "{body}");
}

#[test]
fn pointer_limits_are_checked_when_the_link_is_created() {
  let w = world();
  let a = alice();
  let create = |body: &str| {
    let res = w.send(&a, Method::Post, "/api/links", Some(body));
    (res.status(), res.into_json::<Value>())
  };
  for bad in ["0", "-1", "65536"] {
    for body in [limited(bad, "null"), limited("null", bad)] {
      let (status, json) = create(&body);
      assert_eq!(status, Status::BadRequest, "{body}");
      let error = json.unwrap()["error"].as_str().unwrap().to_string();
      assert!(error.contains("from 1 to 65535"), "{error}");
    }
  }
  // Not a whole number at all: malformed, like any wrongly typed field.
  for bad in ["1.5", "\"3\""] {
    let (status, _) = create(&limited(bad, "null"));
    assert_eq!(status, Status::UnprocessableEntity, "{bad}");
  }
  // A limit on a link that allows no pointers is a mistake, not a no-op.
  for field in ["max_live_pointers", "max_total_pointers"] {
    let body = format!(r#"{{"url": "https://example.com/x", "{field}": 2}}"#);
    let (status, json) = create(&body);
    assert_eq!(status, Status::BadRequest);
    let error = json.unwrap()["error"].as_str().unwrap().to_string();
    assert!(
      error.contains(field) && error.contains("pointable"),
      "{error}"
    );
  }
  // The ends of the range, and a live limit above the total, are fine.
  let (status, json) = create(&limited("65535", "1"));
  assert_eq!(status, Status::Created);
  let json = json.unwrap();
  assert_eq!(json["max_live_pointers"], 65535);
  assert_eq!(json["max_total_pointers"], 1);
  // The tighter limit wins.
  let old = json["id"].as_str().unwrap();
  assert_eq!(point(&w, &admin(), old, "{}").0, Status::Created);
  assert_eq!(
    point(&w, &admin(), old, "{}").1["error"],
    "this link has reached its limit of pointers"
  );
  assert!(
    w.list(&a, "/api/links").len() == 1,
    "refusals stored nothing"
  );
}

#[test]
fn the_server_sets_pointer_limits_when_the_creator_does_not() {
  let w = world_with(lonkd::Settings {
    max_live_pointers_default: Some(1),
    max_total_pointers_default: Some(5),
    ..lonkd::Settings::default()
  });
  let a = alice();
  let url = r#""url": "https://example.com/d""#;
  let defaulted = create_body(&w, &a, &format!(r#"{{{url}, "pointable": true}}"#));
  assert_eq!(defaulted["max_live_pointers"], 1);
  assert_eq!(defaulted["max_total_pointers"], 5);
  // Stated values win, and null removes a limit the server would set.
  let own = create_body(&w, &a, &limited("4", "null"));
  assert_eq!(own["max_live_pointers"], 4);
  assert!(own.get("max_total_pointers").is_none());
  // A link that allows no pointers gets no limits, default or not.
  let closed = create_body(&w, &a, &format!("{{{url}}}"));
  assert!(closed.get("max_live_pointers").is_none());
  assert!(closed.get("max_total_pointers").is_none());

  let old = defaulted["id"].as_str().unwrap();
  assert_eq!(point(&w, &admin(), old, "{}").0, Status::Created);
  assert_eq!(point(&w, &admin(), old, "{}").0, Status::Conflict);
  let unlimited = own["id"].as_str().unwrap();
  for _ in 0..4 {
    assert_eq!(point(&w, &admin(), unlimited, "{}").0, Status::Created);
  }
  assert_eq!(point(&w, &admin(), unlimited, "{}").0, Status::Conflict);
}

#[test]
fn pointers_need_an_admin_and_the_creators_consent() {
  let w = world();
  let a = alice();
  let open = create_body(&w, &a, POINTABLE);
  let open = open["id"].as_str().unwrap();
  let closed = create_body(&w, &a, r#"{"url": "https://example.com/closed"}"#);
  assert!(closed.get("pointable").is_none());
  let closed = closed["id"].as_str().unwrap();
  let refused = create_body(
    &w,
    &a,
    r#"{"url": "https://example.com/no", "pointable": false}"#,
  );

  // Not the owner, not another user, not a reader: and they are told the
  // same whether or not the link exists or allows it.
  for who in [&a, &bob(), &reader()] {
    for target in [open, closed, "nosuch1"] {
      let (status, _) = point(&w, who, target, "{}");
      assert_eq!(status, Status::Forbidden, "{} {target}", who.sub);
    }
  }
  let uri = format!("/api/links/{open}/pointers");
  let anon = w
    .client
    .post(uri)
    .header(ContentType::JSON)
    .body("{}")
    .dispatch();
  assert_eq!(anon.status(), Status::Unauthorized);

  // An admin, but the creator did not allow it.
  for target in [closed, refused["id"].as_str().unwrap()] {
    let (status, body) = point(&w, &admin(), target, "{}");
    assert_eq!(status, Status::Conflict);
    assert_eq!(body["error"], "this link does not allow pointers");
  }
  w.legacy_link("old0001");
  assert_eq!(point(&w, &admin(), "old0001", "{}").0, Status::Conflict);
  assert_eq!(point(&w, &admin(), "nosuch1", "{}").0, Status::NotFound);
  let (status, _) = point(&w, &admin(), open, r#"{"expires_in": 0}"#);
  assert_eq!(status, Status::BadRequest);
  // Nothing was created by any of that.
  assert_eq!(w.list(&admin(), "/api/links?all=true").len(), 4);
}

#[test]
fn the_server_decides_pointability_when_the_creator_does_not() {
  let w = world_with(lonkd::Settings {
    pointable_default: true,
    ..lonkd::Settings::default()
  });
  let a = alice();
  let by_default = create_body(&w, &a, r#"{"url": "https://example.com/d"}"#);
  assert_eq!(by_default["pointable"], true);
  let opted_out = create_body(
    &w,
    &a,
    r#"{"url": "https://example.com/o", "pointable": false}"#,
  );
  assert!(opted_out.get("pointable").is_none());
  let rows = w.list(&a, "/api/links");
  assert!(rows[0].get("pointable").is_none());
  assert_eq!(rows[1]["pointable"], true);
  let target = by_default["id"].as_str().unwrap();
  assert_eq!(point(&w, &admin(), target, "{}").0, Status::Created);
  let target = opted_out["id"].as_str().unwrap();
  assert_eq!(point(&w, &admin(), target, "{}").0, Status::Conflict);
}

fn lookup(w: &World, who: &Caller, id: &str) -> Value {
  let res = w.send(who, Method::Get, &format!("/api/links/{id}"), None);
  assert_eq!(res.status(), Status::Ok, "{id}");
  res.into_json().unwrap()
}

#[test]
fn only_following_a_link_counts_as_a_visit() {
  let w = world();
  let id = w.create(&alice(), DEAD_URL);
  let fresh = lookup(&w, &alice(), &id);
  assert_eq!(fresh["visits"]["count"], 0);
  assert!(fresh["visits"].get("last").is_none());

  assert_eq!(followed(&w, &id).0, Status::SeeOther);
  assert_eq!(followed(&w, &id).0, Status::SeeOther);
  // None of these is someone following the link.
  let head = w.client.head(format!("/{id}")).dispatch();
  assert_eq!(head.status(), Status::SeeOther);
  assert_eq!(head.headers().get_one("Location"), Some(DEAD_URL));
  assert_eq!(
    w.client.get(format!("/{id}/qr")).dispatch().status(),
    Status::Ok
  );
  let status_uri = format!("/{id}/status");
  assert_eq!(
    w.send(&alice(), Method::Get, &status_uri, None).status(),
    Status::Ok
  );
  assert_eq!(followed(&w, "nosuch1").0, Status::NotFound);

  let seen = lookup(&w, &alice(), &id);
  assert_eq!(seen["visits"]["count"], 2);
  assert!(seen["visits"]["last"].as_str().unwrap().len() == 19);
  let rows = w.list(&alice(), "/api/links");
  assert_eq!(rows[0]["visits"]["count"], 2);
}

#[test]
fn visits_are_for_the_owner_and_admins_and_an_expired_link_gets_none() {
  let w = world();
  let id = w.create(&alice(), DEAD_URL);
  followed(&w, &id);
  assert_eq!(lookup(&w, &admin(), &id)["visits"]["count"], 1);
  assert!(lookup(&w, &reader(), &id).get("visits").is_none());

  let gone = create_body(
    &w,
    &alice(),
    r#"{"url": "https://example.com/x", "expires_in": 60}"#,
  );
  let gone = gone["id"].as_str().unwrap();
  rusqlite::Connection::open(&w.db_path)
    .unwrap()
    .execute("UPDATE links SET expires_at = 1 WHERE id = ?1", [gone])
    .unwrap();
  assert_eq!(followed(&w, gone).0, Status::NotFound);
  assert_eq!(lookup(&w, &alice(), gone)["visits"]["count"], 0);
}

#[test]
fn an_admin_sees_the_visits_of_a_whole_family_of_pointers() {
  let w = world();
  let original = create_body(
    &w,
    &alice(),
    r#"{"url": "https://example.com/f", "pointable": true}"#,
  );
  let original = original["id"].as_str().unwrap();
  let (status, pointer) = point(&w, &admin(), original, "{}");
  assert_eq!(status, Status::Created);
  let pointer = pointer["id"].as_str().unwrap();
  followed(&w, original);
  followed(&w, pointer);
  followed(&w, pointer);

  let seen = lookup(&w, &admin(), pointer);
  assert_eq!(seen["visits"]["count"], 2);
  assert_eq!(seen["visits"]["family"], 3);
  assert_eq!(lookup(&w, &admin(), original)["visits"]["family"], 3);
  // The owner sees their own link's count and nothing about the others.
  let own = lookup(&w, &alice(), original);
  assert_eq!(own["visits"]["count"], 1);
  assert!(own["visits"].get("family").is_none());
}

fn slug_world(policy: lonkd::SlugPolicy) -> World {
  world_with(lonkd::Settings {
    custom_slugs: policy,
    ..lonkd::Settings::default()
  })
}

fn create_status(w: &World, who: &Caller, body: &str) -> (Status, Value) {
  let res = w.send(who, Method::Post, "/api/links", Some(body));
  (res.status(), res.into_json().unwrap())
}

#[test]
fn by_default_only_an_admin_chooses_a_slug() {
  let w = world();
  let body = r#"{"url": "https://example.com/s", "slug": "spring-sale"}"#;
  let (status, refused) = create_status(&w, &alice(), body);
  assert_eq!(status, Status::Forbidden);
  assert_eq!(
    refused["error"],
    "choosing a slug requires the lonk-admin role"
  );
  assert_eq!(followed(&w, "spring-sale").0, Status::NotFound);

  let (status, made) = create_status(&w, &admin(), body);
  assert_eq!(status, Status::Created);
  assert_eq!(made["id"], "spring-sale");
  assert_eq!(made["short_url"], "/spring-sale");
  assert_eq!(followed(&w, "spring-sale").0, Status::SeeOther);

  let (status, taken) = create_status(&w, &admin(), body);
  assert_eq!(status, Status::Conflict);
  assert_eq!(taken["error"], "that slug is taken");
  // Slugs are case-sensitive, like generated ones.
  let other = r#"{"url": "https://example.com/s", "slug": "Spring-Sale"}"#;
  assert_eq!(create_status(&w, &admin(), other).0, Status::Created);
}

#[test]
fn the_server_decides_who_chooses_slugs() {
  let body = r#"{"url": "https://example.com/s", "slug": "mine"}"#;
  let open = slug_world(lonkd::SlugPolicy::User);
  assert_eq!(create_status(&open, &alice(), body).0, Status::Created);
  let whoami = |w: &World, who: &Caller| -> Value {
    w.send(who, Method::Get, "/api/whoami", None)
      .into_json()
      .unwrap()
  };
  assert_eq!(whoami(&open, &alice())["custom_slugs"], true);
  assert!(whoami(&open, &reader()).get("custom_slugs").is_none());

  let off = slug_world(lonkd::SlugPolicy::Off);
  let (status, refused) = create_status(&off, &admin(), body);
  assert_eq!(status, Status::Forbidden);
  assert_eq!(
    refused["error"],
    "this server does not let you choose a slug"
  );
  assert!(whoami(&off, &admin()).get("custom_slugs").is_none());

  let default = world();
  assert_eq!(whoami(&default, &admin())["custom_slugs"], true);
  assert!(whoami(&default, &alice()).get("custom_slugs").is_none());
}

#[test]
fn a_chosen_slug_must_be_plain_and_not_reserved() {
  let w = world();
  for bad in ["ab", "has.dot", "has space", "a/b", "api", "Status", "qr"] {
    let body = format!(r#"{{"url": "https://example.com/s", "slug": "{bad}"}}"#);
    let (status, _) = create_status(&w, &admin(), &body);
    assert_eq!(status, Status::BadRequest, "{bad}");
  }
  let long = format!(
    r#"{{"url": "https://example.com/s", "slug": "{}"}}"#,
    "a".repeat(65)
  );
  assert_eq!(create_status(&w, &admin(), &long).0, Status::BadRequest);
}

#[test]
fn a_pointer_can_be_given_a_slug_and_a_family_slug_is_not_reissued() {
  let w = world();
  let original = create_body(
    &w,
    &admin(),
    r#"{"url": "https://example.com/p", "slug": "launch", "pointable": true}"#,
  );
  assert_eq!(original["id"], "launch");
  let (status, pointer) = point(&w, &admin(), "launch", r#"{"slug": "launch-2"}"#);
  assert_eq!(status, Status::Created);
  assert_eq!(pointer["id"], "launch-2");
  assert_eq!(pointer["points_to"], "launch");
  let (status, taken) = point(&w, &admin(), "launch", r#"{"slug": "launch-2"}"#);
  assert_eq!(status, Status::Conflict);
  assert_eq!(taken["error"], "that slug is taken");
  assert_eq!(
    point(&w, &admin(), "launch", r#"{"slug": "a.b"}"#).0,
    Status::BadRequest
  );

  // With the original gone but a pointer left, its slug still names the family.
  let gone = w.send(&admin(), Method::Delete, "/api/links/launch", None);
  assert_eq!(gone.status(), Status::NoContent);
  let again = r#"{"url": "https://example.com/other", "slug": "launch"}"#;
  assert_eq!(create_status(&w, &admin(), again).0, Status::Conflict);
}

fn switch(w: &World, who: &Caller, id: &str, to: &str) -> Status {
  w.send(who, Method::Post, &format!("/api/links/{id}/{to}"), None)
    .status()
}

#[test]
fn a_disabled_link_stops_redirecting_and_comes_back_when_enabled() {
  let w = world();
  let id = w.create(&alice(), DEAD_URL);
  followed(&w, &id);
  assert_eq!(switch(&w, &alice(), &id, "disable"), Status::NoContent);
  // To the public it is exactly a slug that does not exist.
  assert_eq!(followed(&w, &id), followed(&w, "nosuch1"));
  assert_eq!(
    w.client.head(format!("/{id}")).dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    w.client.get(format!("/{id}/qr")).dispatch().status(),
    Status::NotFound
  );
  // Its owner, admins and readers are told; nothing else about it changed.
  for who in [alice(), admin(), reader()] {
    assert_eq!(lookup(&w, &who, &id)["disabled"], true);
  }
  assert_eq!(lookup(&w, &alice(), &id)["visits"]["count"], 1);
  assert_eq!(w.list(&alice(), "/api/links")[0]["disabled"], true);
  let status: Value = w
    .send(&alice(), Method::Get, &format!("/{id}/status"), None)
    .into_json()
    .unwrap();
  assert_eq!(status["disabled"], true);
  // Again is fine.
  assert_eq!(switch(&w, &alice(), &id, "disable"), Status::NoContent);

  assert_eq!(switch(&w, &alice(), &id, "enable"), Status::NoContent);
  assert_eq!(followed(&w, &id).0, Status::SeeOther);
  assert!(lookup(&w, &alice(), &id).get("disabled").is_none());
  assert_eq!(switch(&w, &alice(), &id, "enable"), Status::NoContent);
}

#[test]
fn disabling_is_for_the_owner_or_an_admin_and_an_admins_disable_stays() {
  let w = world();
  let id = w.create(&alice(), DEAD_URL);
  for to in ["disable", "enable"] {
    assert_eq!(switch(&w, &bob(), &id, to), Status::NotFound);
    assert_eq!(switch(&w, &reader(), &id, to), Status::Forbidden);
    assert_eq!(switch(&w, &alice(), "nosuch1", to), Status::NotFound);
  }
  assert_eq!(followed(&w, &id).0, Status::SeeOther);

  assert_eq!(switch(&w, &admin(), &id, "disable"), Status::NoContent);
  let res = w.send(
    &alice(),
    Method::Post,
    &format!("/api/links/{id}/enable"),
    None,
  );
  assert_eq!(res.status(), Status::Forbidden);
  let body: Value = res.into_json().unwrap();
  assert_eq!(
    body["error"],
    "an admin disabled this link; only an admin can enable it"
  );
  // The owner disabling it as well does not take the admin's hold away.
  assert_eq!(switch(&w, &alice(), &id, "disable"), Status::NoContent);
  assert_eq!(switch(&w, &alice(), &id, "enable"), Status::Forbidden);
  assert_eq!(followed(&w, &id).0, Status::NotFound);
  assert_eq!(switch(&w, &admin(), &id, "enable"), Status::NoContent);
  assert_eq!(followed(&w, &id).0, Status::SeeOther);
}

#[test]
fn a_disabled_pointer_still_uses_its_live_slot_and_pointers_are_independent() {
  let w = world();
  let original = create_body(&w, &alice(), &limited("1", "null"));
  let original = original["id"].as_str().unwrap();
  let (status, first) = point(&w, &admin(), original, "{}");
  assert_eq!(status, Status::Created);
  let first = first["id"].as_str().unwrap();

  assert_eq!(switch(&w, &admin(), first, "disable"), Status::NoContent);
  let (status, refused) = point(&w, &admin(), original, "{}");
  assert_eq!(status, Status::Conflict);
  assert_eq!(
    refused["error"],
    "this link has reached its limit of live pointers"
  );
  assert_eq!(switch(&w, &admin(), first, "enable"), Status::NoContent);

  // Disabling the original leaves its pointer working, and it can still
  // be pointed at.
  assert_eq!(switch(&w, &alice(), original, "disable"), Status::NoContent);
  assert_eq!(followed(&w, original).0, Status::NotFound);
  assert_eq!(followed(&w, first).0, Status::SeeOther);
  assert!(lookup(&w, &admin(), first).get("disabled").is_none());
}

fn audit(w: &World, who: &Caller, query: &str) -> Vec<Value> {
  w.list(who, &format!("/api/audit{query}"))
}

#[test]
fn the_audit_log_records_who_changed_what() {
  let w = world();
  let body = r#"{"url": "https://example.com/secret?token=1", "pointable": true,
                 "metadata": {"private": "yes"}, "headers": [["X-Private", "1"]]}"#;
  let made = create_body(&w, &alice(), body);
  let id = made["id"].as_str().unwrap();
  let (_, pointer) = point(&w, &admin(), id, "{}");
  let pointer = pointer["id"].as_str().unwrap();
  switch(&w, &alice(), id, "disable");
  switch(&w, &alice(), id, "disable"); // no change, no entry
  switch(&w, &admin(), id, "enable");
  let gone = w.send(&admin(), Method::Delete, &format!("/api/links/{id}"), None);
  assert_eq!(gone.status(), Status::NoContent);
  // Reading leaves no trace.
  followed(&w, pointer);
  lookup(&w, &admin(), pointer);

  let log = audit(&w, &admin(), "");
  let seen: Vec<(&str, &str, &str)> = log
    .iter()
    .map(|e| {
      (
        e["action"].as_str().unwrap(),
        e["link_id"].as_str().unwrap(),
        e["actor_sub"].as_str().unwrap(),
      )
    })
    .collect();
  assert_eq!(
    seen,
    vec![
      ("link.delete", id, "sub-admin"),
      ("link.enable", id, "sub-admin"),
      ("link.disable", id, "sub-alice"),
      ("pointer.create", pointer, "sub-admin"),
      ("link.create", id, "sub-alice"),
    ]
  );
  assert_eq!(log[3]["detail"]["points_to"], id);
  // Acting on someone else's link says whose; on your own, nothing.
  assert_eq!(log[0]["detail"]["owner"], "sub-alice");
  assert_eq!(log[1]["detail"]["owner"], "sub-alice");
  assert!(log[2].get("detail").is_none());
  assert_eq!(log[4]["actor_client"], "machine-a");
  assert_eq!(log[4]["at"].as_str().unwrap().len(), 19);
  // The log never repeats what a link carries.
  let text = serde_json::to_string(&log).unwrap();
  for private in ["example.com", "token=1", "X-Private", "private"] {
    assert!(!text.contains(private), "{private} in {text}");
  }
}

#[test]
fn the_audit_log_is_for_admins_and_can_be_filtered_and_paged() {
  let w = world();
  let a = w.create(&alice(), DEAD_URL);
  let b = w.create(&bob(), DEAD_URL);
  switch(&w, &bob(), &b, "disable");
  for who in [alice(), reader()] {
    let res = w.send(&who, Method::Get, "/api/audit", None);
    assert_eq!(res.status(), Status::Forbidden);
  }
  assert_eq!(
    w.client.get("/api/audit").dispatch().status(),
    Status::Unauthorized
  );

  assert_eq!(audit(&w, &admin(), "").len(), 3);
  let for_link = audit(&w, &admin(), &format!("?link={b}"));
  assert_eq!(for_link.len(), 2);
  assert!(for_link.iter().all(|e| e["link_id"] == b.as_str()));
  let by_alice = audit(&w, &admin(), "?actor=sub-alice");
  assert_eq!(by_alice.len(), 1);
  assert_eq!(by_alice[0]["link_id"], a.as_str());
  assert_eq!(audit(&w, &admin(), "?action=link.disable").len(), 1);

  let first = audit(&w, &admin(), "?limit=2");
  assert_eq!(first.len(), 2);
  let rest = audit(&w, &admin(), &format!("?limit=2&before={}", first[1]["id"]));
  assert_eq!(rest.len(), 1);
  assert_eq!(rest[0]["action"], "link.create");
  assert_eq!(rest[0]["link_id"], a.as_str());
}

#[test]
fn old_audit_entries_are_trimmed_when_the_server_says_so() {
  let w = world();
  w.create(&alice(), DEAD_URL);
  w.create(&alice(), DEAD_URL);
  let conn = rusqlite::Connection::open(&w.db_path).unwrap();
  conn
    .execute(
      "UPDATE audit SET at = at - 40 * 86400 WHERE id = (SELECT MIN(id) FROM audit)",
      [],
    )
    .unwrap();
  let db = Db::open(&w.db_path).unwrap();
  let keep_all = lonkd::Settings::default();
  lonkd::housekeep(&db, &keep_all);
  assert_eq!(audit(&w, &admin(), "").len(), 2);
  let month = lonkd::Settings {
    audit_retention_days: Some(30),
    ..lonkd::Settings::default()
  };
  lonkd::housekeep(&db, &month);
  assert_eq!(audit(&w, &admin(), "").len(), 1);
}

#[test]
fn an_owner_cannot_have_more_unexpired_links_than_the_server_allows() {
  let w = world_with(lonkd::Settings {
    max_links_per_owner: Some(2),
    ..lonkd::Settings::default()
  });
  let whoami = |who: &Caller| -> Value {
    w.send(who, Method::Get, "/api/whoami", None)
      .into_json()
      .unwrap()
  };
  let first = w.create(&alice(), DEAD_URL);
  let expiring = create_body(
    &w,
    &alice(),
    r#"{"url": "https://example.com/x", "expires_in": 60}"#,
  );
  assert_eq!(whoami(&alice())["quota"]["used"], 2);
  assert_eq!(whoami(&alice())["quota"]["max"], 2);

  let (status, refused) = create_status(&w, &alice(), r#"{"url": "https://example.com/3"}"#);
  assert_eq!(status, Status::Conflict);
  assert!(refused["error"]
    .as_str()
    .unwrap()
    .contains("limit of 2 links"));
  assert_eq!(w.list(&alice(), "/api/links").len(), 2);
  // It is per owner, and admins have none.
  w.create(&bob(), DEAD_URL);
  for _ in 0..3 {
    w.create(&admin(), DEAD_URL);
  }
  assert!(whoami(&admin()).get("quota").is_none());

  // An expired link no longer counts, and neither does a deleted one.
  rusqlite::Connection::open(&w.db_path)
    .unwrap()
    .execute(
      "UPDATE links SET expires_at = 1 WHERE id = ?1",
      [expiring["id"].as_str().unwrap()],
    )
    .unwrap();
  assert_eq!(whoami(&alice())["quota"]["used"], 1);
  w.create(&alice(), DEAD_URL);
  let gone = w.send(
    &alice(),
    Method::Delete,
    &format!("/api/links/{first}"),
    None,
  );
  assert_eq!(gone.status(), Status::NoContent);
  w.create(&alice(), DEAD_URL);
  assert!(whoami(&reader()).get("quota").is_none());
}

#[test]
fn creating_links_too_fast_is_429_with_a_retry_after() {
  let w = world_with(lonkd::Settings {
    create_rate: Some(lonkd::rate::Rate {
      count: 2,
      per_secs: 3600,
    }),
    ..lonkd::Settings::default()
  });
  w.create(&alice(), DEAD_URL);
  // A request refused as invalid does not use up the rate.
  assert_eq!(
    create_status(&w, &alice(), r#"{"url": "not a url"}"#).0,
    Status::BadRequest
  );
  w.create(&alice(), DEAD_URL);
  let res = w.send(
    &alice(),
    Method::Post,
    "/api/links",
    Some(r#"{"url": "https://example.com/3"}"#),
  );
  assert_eq!(res.status(), Status::TooManyRequests);
  let wait: u64 = res
    .headers()
    .get_one("Retry-After")
    .unwrap()
    .parse()
    .unwrap();
  assert!((1..=1800).contains(&wait), "{wait}");
  let body: Value = res.into_json().unwrap();
  assert!(body["error"].as_str().unwrap().contains("too fast"));
  assert_eq!(w.list(&alice(), "/api/links").len(), 2);
  // Per owner, and not for admins.
  w.create(&bob(), DEAD_URL);
  for _ in 0..4 {
    w.create(&admin(), DEAD_URL);
  }
}

fn expire(w: &World, id: &str, secs_ago: i64) {
  rusqlite::Connection::open(&w.db_path)
    .unwrap()
    .execute(
      "UPDATE links SET expires_at = CAST(strftime('%s', 'now') AS INTEGER) - ?2 WHERE id = ?1",
      rusqlite::params![id, secs_ago],
    )
    .unwrap();
}

#[test]
fn links_expired_long_enough_ago_are_purged_and_the_rest_are_kept() {
  let w = world();
  let expiring = r#"{"url": "https://example.com/x", "expires_in": 60}"#;
  let new_one = |who: &Caller| {
    create_body(&w, who, expiring)["id"]
      .as_str()
      .unwrap()
      .to_string()
  };
  let (old, recent, off) = (new_one(&alice()), new_one(&alice()), new_one(&bob()));
  let permanent = w.create(&alice(), DEAD_URL);
  expire(&w, &old, 40 * 86_400);
  expire(&w, &recent, 86_400);
  expire(&w, &off, 40 * 86_400);
  // Disabling is for keeping the record, so a disabled link is not purged.
  assert_eq!(switch(&w, &bob(), &off, "disable"), Status::NoContent);

  let db = Db::open(&w.db_path).unwrap();
  lonkd::housekeep(&db, &lonkd::Settings::default());
  assert_eq!(w.list(&admin(), "/api/links?all=true").len(), 4);
  assert_eq!(
    db.purge_expired(30 * 86_400, 500, true).unwrap(),
    vec![old.clone()]
  );
  assert_eq!(w.list(&admin(), "/api/links?all=true").len(), 4);

  let month = lonkd::Settings {
    purge_expired_after: Some(30 * 86_400),
    ..lonkd::Settings::default()
  };
  lonkd::housekeep(&db, &month);
  let all = w.list(&admin(), "/api/links?all=true");
  let mut left = ids(&all);
  left.sort_unstable();
  let mut expected = vec![recent.as_str(), off.as_str(), permanent.as_str()];
  expected.sort_unstable();
  assert_eq!(left, expected);

  let purges = audit(&w, &admin(), "?action=link.purge");
  assert_eq!(purges.len(), 1);
  assert_eq!(purges[0]["actor_sub"], "lonkd");
  assert_eq!(purges[0]["detail"]["count"], 1);
  assert!(purges[0].get("link_id").is_none());
  // Nothing more to do: no second entry.
  lonkd::housekeep(&db, &month);
  assert_eq!(audit(&w, &admin(), "?action=link.purge").len(), 1);
}

#[test]
fn purging_an_expired_original_leaves_its_pointers_and_their_limits() {
  let w = world();
  let original = create_body(
    &w,
    &alice(),
    r#"{"url": "https://example.com/l", "pointable": true, "expires_in": 60,
        "max_total_pointers": 1}"#,
  );
  let original = original["id"].as_str().unwrap();
  let (status, pointer) = point(&w, &admin(), original, "{}");
  assert_eq!(status, Status::Created);
  let pointer = pointer["id"].as_str().unwrap();
  expire(&w, original, 40 * 86_400);

  let db = Db::open(&w.db_path).unwrap();
  assert_eq!(
    db.purge_expired(30 * 86_400, 500, false).unwrap(),
    vec![original.to_string()]
  );
  assert_eq!(followed(&w, pointer).0, Status::SeeOther);
  // The family outlives its original: the limit still holds through the
  // pointer, and the original's slug is not given out again.
  let (status, _) = point(&w, &admin(), pointer, "{}");
  assert_eq!(status, Status::Conflict);
  let reuse = format!(r#"{{"url": "https://example.com/n", "slug": "{original}"}}"#);
  assert_eq!(create_status(&w, &admin(), &reuse).0, Status::Conflict);
}

fn bulk(w: &World, who: &Caller, body: &str) -> (Status, Value) {
  let res = w.send(who, Method::Post, "/api/links/bulk", Some(body));
  (res.status(), res.into_json().unwrap())
}

#[test]
fn a_bulk_request_creates_what_it_can_and_reports_each_link_in_order() {
  let w = world();
  let body = r#"{"links": [
    {"url": "https://example.com/1"},
    {"url": "not a url"},
    {"url": "https://example.com/3", "expires_in": 3600, "metadata": {"n": 3}},
    {"url": "https://example.com/4", "slug": "chosen"},
    {"url": "https://example.com/5", "max_live_pointers": 2}
  ]}"#;
  let (status, results) = bulk(&w, &alice(), body);
  assert_eq!(status, Status::Ok);
  let results = results.as_array().unwrap();
  assert_eq!(results.len(), 5);
  assert_eq!(results[0]["url"], "https://example.com/1");
  assert_eq!(results[0]["id"].as_str().unwrap().len(), 7);
  assert_eq!(results[1]["status"], 400);
  assert!(results[1]["error"]
    .as_str()
    .unwrap()
    .contains("invalid url"));
  assert!(results[1].get("id").is_none());
  assert_eq!(results[2]["metadata"]["n"], 3);
  assert!(results[2]["expires_at"].is_string());
  // The same refusals as one at a time: a user choosing a slug, a limit
  // on a link that does not allow pointers.
  assert_eq!(results[3]["status"], 403);
  assert_eq!(results[4]["status"], 400);

  // Exactly the two that succeeded exist, owned and recorded as usual.
  let mine = w.list(&alice(), "/api/links");
  assert_eq!(mine.len(), 2);
  assert_eq!(mine[0]["id"], results[2]["id"]);
  assert_eq!(mine[1]["id"], results[0]["id"]);
  assert_eq!(audit(&w, &admin(), "?action=link.create").len(), 2);
  let first = results[0]["id"].as_str().unwrap();
  assert_eq!(followed(&w, first).0, Status::SeeOther);
}

#[test]
fn a_bulk_request_needs_a_token_and_has_a_size_limit() {
  let w = world_with(lonkd::Settings {
    bulk_max: 2,
    ..lonkd::Settings::default()
  });
  let three = r#"{"links": [{"url": "https://e.com/1"}, {"url": "https://e.com/2"},
                             {"url": "https://e.com/3"}]}"#;
  let (status, refused) = bulk(&w, &alice(), three);
  assert_eq!(status, Status::PayloadTooLarge);
  assert!(refused["error"].as_str().unwrap().contains("max 2"));
  assert!(w.list(&alice(), "/api/links").is_empty());

  let (status, none) = bulk(&w, &alice(), r#"{"links": []}"#);
  assert_eq!(status, Status::Ok);
  assert_eq!(none.as_array().unwrap().len(), 0);

  let res = w
    .client
    .post("/api/links/bulk")
    .header(ContentType::JSON)
    .body(r#"{"links": [{"url": "https://e.com/1"}]}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Unauthorized);
  assert_eq!(bulk(&w, &reader(), r#"{"links": []}"#).0, Status::Forbidden);
}

#[test]
fn a_bulk_request_counts_each_link_against_the_quota_and_the_rate() {
  let quota = world_with(lonkd::Settings {
    max_links_per_owner: Some(2),
    ..lonkd::Settings::default()
  });
  let three = r#"{"links": [{"url": "https://e.com/1"}, {"url": "https://e.com/2"},
                             {"url": "https://e.com/3"}]}"#;
  let (_, results) = bulk(&quota, &alice(), three);
  assert!(results[0].get("id").is_some() && results[1].get("id").is_some());
  assert_eq!(results[2]["status"], 409);
  assert_eq!(quota.list(&alice(), "/api/links").len(), 2);

  let rate = world_with(lonkd::Settings {
    create_rate: Some(lonkd::rate::Rate {
      count: 1,
      per_secs: 3600,
    }),
    ..lonkd::Settings::default()
  });
  let (_, results) = bulk(&rate, &alice(), three);
  assert!(results[0].get("id").is_some());
  assert_eq!(results[1]["status"], 429);
  assert_eq!(results[2]["status"], 429);
}

#[test]
fn an_owner_cannot_enable_past_an_admins_hold_at_the_database_either() {
  use lonkd::db::{Owner, Switched};
  let w = world();
  let id = w.create(&alice(), DEAD_URL);
  let db = Db::open(&w.db_path).unwrap();
  let owner = Owner {
    sub: "sub-alice",
    client: "machine-a",
  };
  let ops = Owner {
    sub: "sub-admin",
    client: "ops",
  };
  // The check is part of the change: it does not matter what the caller
  // saw before the admin stepped in.
  assert_eq!(db.switch(&id, false, ops, true).unwrap(), Switched::Changed);
  assert_eq!(db.switch(&id, true, owner, false).unwrap(), Switched::Held);
  assert_eq!(followed(&w, &id).0, Status::NotFound);
  assert_eq!(db.switch(&id, true, ops, true).unwrap(), Switched::Changed);
  assert_eq!(
    db.switch(&id, true, owner, false).unwrap(),
    Switched::Unchanged
  );
  assert_eq!(
    db.switch(&id, false, owner, false).unwrap(),
    Switched::Changed
  );
  assert_eq!(
    db.switch(&id, true, owner, false).unwrap(),
    Switched::Changed
  );
}

#[test]
fn audit_ids_are_not_reused_after_the_log_is_emptied() {
  let w = world();
  w.create(&alice(), DEAD_URL);
  w.create(&alice(), DEAD_URL);
  let before = audit(&w, &admin(), "")[0]["id"].as_i64().unwrap();
  rusqlite::Connection::open(&w.db_path)
    .unwrap()
    .execute("UPDATE audit SET at = 1", [])
    .unwrap();
  let db = Db::open(&w.db_path).unwrap();
  assert_eq!(db.trim_audit(86_400).unwrap(), 2);
  assert!(audit(&w, &admin(), "").is_empty());
  w.create(&alice(), DEAD_URL);
  let after = audit(&w, &admin(), "")[0]["id"].as_i64().unwrap();
  assert!(after > before, "{after} follows {before}");
}

#[test]
fn features_say_what_anyone_may_do_only_with_auth_off() {
  let w = slug_world(lonkd::SlugPolicy::User);
  let res = w.client.get("/api/features").dispatch();
  assert_eq!(res.status(), Status::Ok);
  let body: Value = res.into_json().unwrap();
  // With auth on, what a caller may do is whoami's to say.
  assert_eq!(
    body,
    serde_json::json!({"auth": true, "custom_slugs": false})
  );
}
