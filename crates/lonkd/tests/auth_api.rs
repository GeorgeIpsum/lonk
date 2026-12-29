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

fn world() -> World {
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
    client: Client::tracked(lonkd::rocket_app(&db_path, Some(cfg))).expect("valid rocket"),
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
