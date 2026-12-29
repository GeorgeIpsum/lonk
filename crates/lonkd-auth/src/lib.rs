//! OAuth 2.0 resource-server checks for `lonkd`: a signed access token from a
//! trusted issuer, bound to a key the caller proves possession of (DPoP,
//! RFC 9449) or to its TLS client certificate (RFC 8705), carrying a lonk
//! role. Knows nothing about links.

pub mod cert;
pub mod dpop;
pub mod http;
pub mod keys;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

use dpop::ReplayCache;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use keys::KeyStore;
use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};
use serde_json::Value;
use std::sync::Arc;
use url::Url;

pub const ROLE_USER: &str = "lonk-user";
pub const ROLE_ADMIN: &str = "lonk-admin";
/// May look up any live link by slug, metadata included, and nothing else.
pub const ROLE_READER: &str = "lonk-reader";
pub const METADATA_PATH: &str = "/.well-known/oauth-protected-resource";

const TOKEN_ALGS: [Algorithm; 4] = [
  Algorithm::RS256,
  Algorithm::PS256,
  Algorithm::ES256,
  Algorithm::EdDSA,
];

/// Where the issuer's signing keys come from.
#[derive(Debug, Clone, PartialEq)]
pub enum JwksSource {
  /// `jwks_uri` from the issuer's discovery document.
  Discover,
  /// An explicit JWKS URL, for when the issuer URL is not reachable from here.
  Url(String),
  /// A fixed JWKS document.
  Static(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthConfig {
  /// Required `iss`.
  pub issuer: String,
  /// Required member of `aud`.
  pub audience: String,
  pub jwks: JwksSource,
  /// External base URL of this server; proofs' `htu` is checked against it.
  pub public_url: String,
  /// Claim holding role names; dots walk into nested objects.
  pub roles_claim: String,
  pub clock_skew_secs: u64,
  pub web_client_id: String,
  pub cli_client_id: String,
  /// Request header in which a trusted reverse proxy forwards the verified
  /// TLS client certificate. `None`: certificate-bound tokens are refused.
  pub mtls_cert_header: Option<String>,
}

impl AuthConfig {
  /// `Ok(None)` when `LONK_OIDC_ISSUER` is unset or empty: auth is off.
  pub fn from_env() -> Result<Option<Self>, String> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
    let get = |name: &str| {
      get(name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    };
    let Some(issuer) = get("LONK_OIDC_ISSUER") else {
      return Ok(None);
    };
    let public_url =
      get("LONK_PUBLIC_URL").ok_or("LONK_PUBLIC_URL is required when LONK_OIDC_ISSUER is set")?;
    match Url::parse(&public_url) {
      Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => {}
      _ => {
        return Err(format!(
          "LONK_PUBLIC_URL is not an http(s) URL: {public_url}"
        ))
      }
    }
    Ok(Some(AuthConfig {
      issuer,
      audience: get("LONK_OIDC_AUDIENCE").unwrap_or_else(|| "lonk-api".into()),
      jwks: get("LONK_OIDC_JWKS_URL").map_or(JwksSource::Discover, JwksSource::Url),
      public_url,
      roles_claim: get("LONK_OIDC_ROLES_CLAIM").unwrap_or_else(|| "roles".into()),
      clock_skew_secs: 30,
      web_client_id: get("LONK_OIDC_WEB_CLIENT_ID").unwrap_or_else(|| "lonk-web".into()),
      cli_client_id: get("LONK_OIDC_CLI_CLIENT_ID").unwrap_or_else(|| "lonk-cli".into()),
      mtls_cert_header: get("LONK_MTLS_CERT_HEADER"),
    }))
  }

  fn base(&self) -> &str {
    self.public_url.trim_end_matches('/')
  }

  pub fn metadata_url(&self) -> String {
    format!("{}{METADATA_PATH}", self.base())
  }

  /// RFC 9728 protected-resource metadata, plus the client ids lonk's own
  /// clients should use.
  pub fn metadata(&self) -> Value {
    serde_json::json!({
      "resource": self.base(),
      "authorization_servers": [self.issuer],
      "bearer_methods_supported": ["header"],
      // Every token must be sender-constrained; DPoP is one of the two ways.
      "dpop_bound_access_tokens_required": self.mtls_cert_header.is_none(),
      "dpop_signing_alg_values_supported": ["ES256", "EdDSA"],
      "tls_client_certificate_bound_access_tokens": self.mtls_cert_header.is_some(),
      "lonk_audience": self.audience,
      "lonk_web_client_id": self.web_client_id,
      "lonk_cli_client_id": self.cli_client_id,
    })
  }
}

/// Config plus the live key set and replay cache.
pub struct AuthState {
  pub cfg: AuthConfig,
  keys: KeyStore,
  replay: ReplayCache,
}

impl AuthState {
  /// Loads the issuer's keys; fails if they cannot be fetched.
  pub fn new(cfg: AuthConfig) -> Result<Self, String> {
    let keys = match &cfg.jwks {
      JwksSource::Static(jwks) => KeyStore::fixed(jwks),
      JwksSource::Url(url) => KeyStore::remote(url.clone())?,
      JwksSource::Discover => KeyStore::remote(keys::discover_jwks_url(&cfg.issuer)?)?,
    };
    Ok(AuthState {
      cfg,
      keys,
      replay: ReplayCache::default(),
    })
  }
}

/// Who a verified request comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct Principal {
  /// The issuer's stable subject id (for a machine: its service account).
  pub sub: String,
  /// The OAuth client the token was issued to.
  pub client_id: String,
  pub roles: Vec<String>,
}

impl Principal {
  pub fn is_admin(&self) -> bool {
    self.roles.iter().any(|r| r == ROLE_ADMIN)
  }

  /// Holds the read-only role (possibly alongside others).
  pub fn is_reader(&self) -> bool {
    self.roles.iter().any(|r| r == ROLE_READER)
  }

  /// May create links and manage its own: `lonk-user` or `lonk-admin`.
  /// `lonk-reader` alone does not count.
  pub fn can_manage(&self) -> bool {
    self.roles.iter().any(|r| r == ROLE_USER || r == ROLE_ADMIN)
  }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ErrorKind {
  /// No credentials at all.
  Missing,
  InvalidToken,
  InvalidProof,
  /// Valid credentials without a lonk role.
  Forbidden,
  /// The server is misconfigured.
  Internal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthError {
  pub kind: ErrorKind,
  pub description: String,
}

impl AuthError {
  fn new(kind: ErrorKind, description: impl Into<String>) -> Self {
    AuthError {
      kind,
      description: description.into(),
    }
  }

  pub fn status(&self) -> u16 {
    match self.kind {
      ErrorKind::Missing | ErrorKind::InvalidToken | ErrorKind::InvalidProof => 401,
      ErrorKind::Forbidden => 403,
      ErrorKind::Internal => 500,
    }
  }

  /// `WWW-Authenticate` value for 401 and 403 responses.
  pub fn challenge(&self, metadata_url: &str) -> Option<String> {
    let code = match self.kind {
      ErrorKind::Missing => None,
      ErrorKind::InvalidToken => Some("invalid_token"),
      ErrorKind::InvalidProof => Some("invalid_dpop_proof"),
      ErrorKind::Forbidden => Some("insufficient_scope"),
      ErrorKind::Internal => return None,
    };
    let mut value = String::from("DPoP ");
    if let Some(code) = code {
      // Descriptions are fixed ASCII strings from this crate; strip the two
      // characters that could break out of a quoted-string anyway.
      let description = self.description.replace(['"', '\\'], "");
      value.push_str(&format!(
        r#"error="{code}", error_description="{description}", "#
      ));
    }
    value.push_str(&format!(
      r#"algs="ES256 EdDSA", resource_metadata="{metadata_url}""#
    ));
    Some(value)
  }
}

/// The parts of an HTTP request the checks depend on.
#[derive(Debug, Clone, Default)]
pub struct RequestParts {
  /// Upper-case method.
  pub method: String,
  /// Path without the query string.
  pub path: String,
  pub authorization: Option<String>,
  /// Every `DPoP` header value on the request.
  pub dpop: Vec<String>,
  /// DER of the TLS client certificate the proxy verified, if any.
  pub client_cert: Option<Vec<u8>>,
}

fn now_secs() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0)
}

/// Walk a dotted claim path to an array of strings.
fn roles_at(claims: &Value, path: &str) -> Vec<String> {
  let mut node = claims;
  // Try the literal name first so a flat claim that contains dots still works.
  if claims.get(path).is_none() {
    for part in path.split('.') {
      match node.get(part) {
        Some(next) => node = next,
        None => return Vec::new(),
      }
    }
  } else {
    node = &claims[path];
  }
  node
    .as_array()
    .map(|items| {
      items
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
    })
    .unwrap_or_default()
}

/// All checks for one request, in the order the design spec lists them.
pub fn verify(parts: &RequestParts, state: &AuthState) -> Result<Principal, AuthError> {
  use ErrorKind::*;
  let cfg = &state.cfg;

  // 1. Scheme.
  let authorization = parts
    .authorization
    .as_deref()
    .ok_or_else(|| AuthError::new(Missing, "authentication required"))?;
  let (scheme, token) = authorization
    .split_once(' ')
    .map(|(s, t)| (s, t.trim()))
    .filter(|(_, t)| !t.is_empty() && !t.contains(' '))
    .ok_or_else(|| AuthError::new(InvalidToken, "malformed Authorization header"))?;
  let is_dpop = scheme.eq_ignore_ascii_case("DPoP");
  if !is_dpop && !scheme.eq_ignore_ascii_case("Bearer") {
    return Err(AuthError::new(
      InvalidToken,
      "unsupported authorization scheme",
    ));
  }

  // 2. Access token.
  let bad_token = |msg: &str| AuthError::new(InvalidToken, msg);
  let header =
    jsonwebtoken::decode_header(token).map_err(|_| bad_token("access token is not a JWT"))?;
  if !TOKEN_ALGS.contains(&header.alg) {
    return Err(bad_token("access token algorithm is not allowed"));
  }
  let jwk = state
    .keys
    .find(header.kid.as_deref())
    .ok_or_else(|| bad_token("access token is signed by an unknown key"))?;
  let key = DecodingKey::from_jwk(&jwk).map_err(|_| bad_token("issuer key is not usable"))?;
  let mut validation = Validation::new(header.alg);
  validation.set_issuer(&[&cfg.issuer]);
  validation.set_audience(&[&cfg.audience]);
  validation.set_required_spec_claims(&["exp", "iss", "aud"]);
  validation.validate_nbf = true;
  validation.leeway = cfg.clock_skew_secs;
  let claims = jsonwebtoken::decode::<Value>(token, &key, &validation)
    .map_err(|e| {
      use jsonwebtoken::errors::ErrorKind as E;
      bad_token(match e.kind() {
        E::ExpiredSignature => "access token has expired",
        E::ImmatureSignature => "access token is not valid yet",
        E::InvalidIssuer => "access token is from another issuer",
        E::InvalidAudience => "access token is for another audience",
        E::MissingRequiredClaim(_) => "access token lacks a required claim",
        _ => "access token signature is invalid",
      })
    })?
    .claims;

  // 3. Binding. A token may be bound to a DPoP key, a client certificate,
  // or both; every binding it carries must hold, and it must carry one.
  let cnf = claims.get("cnf");
  let jkt = cnf.and_then(|c| c.get("jkt")).and_then(Value::as_str);
  let x5t = cnf.and_then(|c| c.get("x5t#S256")).and_then(Value::as_str);
  if jkt.is_none() && x5t.is_none() {
    return Err(bad_token("access token is not sender-constrained"));
  }
  if let Some(x5t) = x5t {
    if cfg.mtls_cert_header.is_none() {
      return Err(bad_token(
        "certificate-bound tokens are not enabled on this server",
      ));
    }
    let der = parts
      .client_cert
      .as_deref()
      .ok_or_else(|| bad_token("certificate-bound token sent without a client certificate"))?;
    if cert::thumbprint(der) != x5t {
      return Err(bad_token(
        "client certificate is not the one the token is bound to",
      ));
    }
  }
  if let Some(jkt) = jkt {
    if !is_dpop {
      return Err(bad_token(
        "DPoP-bound token must use the DPoP authorization scheme",
      ));
    }
    let proof = match parts.dpop.as_slice() {
      [one] => one,
      [] => return Err(AuthError::new(InvalidProof, "DPoP proof is missing")),
      _ => {
        return Err(AuthError::new(
          InvalidProof,
          "more than one DPoP proof was sent",
        ))
      }
    };
    let htu = Url::parse(&format!("{}{}", cfg.base(), parts.path))
      .map_err(|_| AuthError::new(Internal, "public URL is not a valid base URL"))?;
    dpop::verify_proof(
      proof,
      &parts.method,
      &htu,
      token,
      jkt,
      now_secs(),
      &state.replay,
    )
    .map_err(|msg| AuthError::new(InvalidProof, msg))?;
  }

  // 4. Identity and roles.
  let text = |name: &str| claims.get(name).and_then(Value::as_str).map(str::to_string);
  let sub = text("sub")
    .filter(|s| !s.is_empty())
    .ok_or_else(|| bad_token("access token has no subject"))?;
  let client_id = text("azp")
    .or_else(|| text("client_id"))
    .unwrap_or_else(|| sub.clone());
  let roles = roles_at(&claims, &cfg.roles_claim);
  // Any lonk role identifies a caller. What each role may do is decided by
  // the guards below: `Access` refuses a reader, `ReadAccess` admits one.
  if !roles
    .iter()
    .any(|r| r == ROLE_USER || r == ROLE_ADMIN || r == ROLE_READER)
  {
    return Err(AuthError::new(Forbidden, "this identity has no lonk role"));
  }
  Ok(Principal {
    sub,
    client_id,
    roles,
  })
}

/// Rocket managed state: `None` means auth is off.
pub struct Auth(pub Option<Arc<AuthState>>);

impl Auth {
  pub fn config(&self) -> Option<&AuthConfig> {
    self.0.as_deref().map(|s| &s.cfg)
  }
}

/// Request guard. Use `Result<Access, AuthError>` in a route to build the
/// error response yourself.
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
  /// Auth is off; the caller is anonymous and unrestricted, as before.
  Open,
  Principal(Principal),
}

/// Request guard for the one read-only route: like `Access`, but a caller
/// whose only role is `lonk-reader` is admitted too.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadAccess(pub Access);

fn outcome<T>(result: Result<T, AuthError>) -> Outcome<T, AuthError> {
  match result {
    Ok(value) => Outcome::Success(value),
    Err(e) => {
      let status = Status::from_code(e.status()).unwrap_or(Status::InternalServerError);
      Outcome::Error((status, e))
    }
  }
}

/// What `Access` adds on top of authentication: a role that may create and
/// manage links. Every route but the lookup goes through this.
pub fn require_manage(access: Access) -> Result<Access, AuthError> {
  match &access {
    Access::Principal(p) if !p.can_manage() => Err(AuthError::new(
      ErrorKind::Forbidden,
      "the lonk-reader role can only look links up",
    )),
    _ => Ok(access),
  }
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for Access {
  type Error = AuthError;

  async fn from_request(req: &'r Request<'_>) -> Outcome<Self, Self::Error> {
    outcome(authenticate(req).await.and_then(require_manage))
  }
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ReadAccess {
  type Error = AuthError;

  async fn from_request(req: &'r Request<'_>) -> Outcome<Self, Self::Error> {
    outcome(authenticate(req).await.map(ReadAccess))
  }
}

async fn authenticate(req: &Request<'_>) -> Result<Access, AuthError> {
  let Some(auth) = req.rocket().state::<Auth>() else {
    return Err(AuthError::new(
      ErrorKind::Internal,
      "auth state is not configured",
    ));
  };
  let Some(state) = auth.0.clone() else {
    return Ok(Access::Open);
  };
  let parts = RequestParts {
    method: req.method().as_str().to_string(),
    path: req.uri().path().as_str().to_string(),
    authorization: req.headers().get_one("Authorization").map(str::to_string),
    dpop: req.headers().get("DPoP").map(str::to_string).collect(),
    // Only ever read from the header the operator named: anything else a
    // client sends is just a header.
    client_cert: state.cfg.mtls_cert_header.as_deref().and_then(|name| {
      let mut values = req.headers().get(name);
      match (values.next(), values.next()) {
        (Some(one), None) => cert::from_header(one),
        _ => None,
      }
    }),
  };
  // A key-set refetch does blocking network I/O; keep it off the async workers.
  match rocket::tokio::task::spawn_blocking(move || verify(&parts, &state)).await {
    Ok(Ok(principal)) => Ok(Access::Principal(principal)),
    Ok(Err(e)) => Err(e),
    Err(_) => Err(AuthError::new(ErrorKind::Internal, "auth check failed")),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::testing::{access_token, jwks, now, proof, token_claims, TestKey};
  use serde_json::json;

  const ISS: &str = "https://id.example.com/realms/lonk";
  const BASE: &str = "https://s.example.com";
  const HTU: &str = "https://s.example.com/api/links";

  struct Fixture {
    issuer: TestKey,
    client: TestKey,
    state: AuthState,
  }

  fn fixture() -> Fixture {
    let issuer = TestKey::generate("iss-1");
    let cfg = AuthConfig {
      issuer: ISS.into(),
      audience: "lonk-api".into(),
      jwks: JwksSource::Static(jwks(&[&issuer])),
      public_url: BASE.into(),
      roles_claim: "roles".into(),
      clock_skew_secs: 30,
      web_client_id: "lonk-web".into(),
      cli_client_id: "lonk-cli".into(),
      mtls_cert_header: None,
    };
    Fixture {
      issuer,
      client: TestKey::generate("client"),
      state: AuthState::new(cfg).unwrap(),
    }
  }

  impl Fixture {
    fn claims(&self) -> Value {
      token_claims(
        ISS,
        "lonk-api",
        "sub-1",
        "machine-1",
        &[ROLE_USER],
        &self.client.jkt(),
      )
    }

    /// POST /api/links with `claims` as the token and a correct proof.
    fn request(&self, claims: &Value) -> RequestParts {
      let token = access_token(&self.issuer, claims);
      RequestParts {
        method: "POST".into(),
        path: "/api/links".into(),
        dpop: vec![proof(&self.client, "POST", HTU, &token)],
        authorization: Some(format!("DPoP {token}")),
        client_cert: None,
      }
    }

    fn check(&self, claims: &Value) -> Result<Principal, AuthError> {
      verify(&self.request(claims), &self.state)
    }

    fn kind(&self, claims: &Value) -> ErrorKind {
      self.check(claims).unwrap_err().kind
    }
  }

  #[test]
  fn valid_request_yields_principal() {
    let f = fixture();
    assert_eq!(
      f.check(&f.claims()),
      Ok(Principal {
        sub: "sub-1".into(),
        client_id: "machine-1".into(),
        roles: vec![ROLE_USER.into()],
      })
    );
  }

  #[test]
  fn admin_role_is_recognised() {
    let f = fixture();
    let mut c = f.claims();
    c["roles"] = json!([ROLE_ADMIN]);
    assert!(f.check(&c).unwrap().is_admin());
    assert!(!f.check(&f.claims()).unwrap().is_admin());
  }

  #[test]
  fn missing_authorization_is_a_bare_challenge() {
    let f = fixture();
    let e = verify(&RequestParts::default(), &f.state).unwrap_err();
    assert_eq!((e.kind, e.status()), (ErrorKind::Missing, 401));
    let challenge = e.challenge("https://s.example.com/meta").unwrap();
    assert!(challenge.starts_with("DPoP algs="), "{challenge}");
    assert!(challenge.contains(r#"resource_metadata="https://s.example.com/meta""#));
  }

  #[test]
  fn malformed_or_foreign_schemes_are_rejected() {
    let f = fixture();
    for value in [
      "DPoP",
      "DPoP ",
      "Basic dXNlcjpwYXNz",
      "DPoP a b",
      "DPoP not-a-jwt",
    ] {
      let mut req = f.request(&f.claims());
      req.authorization = Some(value.into());
      assert_eq!(
        verify(&req, &f.state).unwrap_err().kind,
        ErrorKind::InvalidToken,
        "{value}"
      );
    }
  }

  #[test]
  fn rejects_wrong_issuer_audience_and_expiry() {
    let f = fixture();
    let cases: [(&str, Value, &str); 5] = [
      ("iss", json!("https://evil.example.com"), "another issuer"),
      ("aud", json!("account"), "another audience"),
      ("aud", Value::Null, "required claim"),
      ("exp", json!(now() - 3600), "expired"),
      ("nbf", json!(now() + 3600), "not valid yet"),
    ];
    for (claim, value, needle) in cases {
      let mut c = f.claims();
      if value.is_null() {
        c.as_object_mut().unwrap().remove(claim);
      } else {
        c[claim] = value;
      }
      let e = f.check(&c).unwrap_err();
      assert_eq!(e.kind, ErrorKind::InvalidToken, "{claim}");
      assert!(e.description.contains(needle), "{claim}: {}", e.description);
    }
  }

  #[test]
  fn audience_may_be_one_of_several() {
    let f = fixture();
    let mut c = f.claims();
    c["aud"] = json!(["account", "lonk-api"]);
    assert!(f.check(&c).is_ok());
  }

  #[test]
  fn rejects_token_signed_by_unknown_or_wrong_key() {
    let f = fixture();
    // Unknown kid.
    let stranger = TestKey::generate("someone-else");
    let token = access_token(&stranger, &f.claims());
    let mut req = f.request(&f.claims());
    req.dpop = vec![proof(&f.client, "POST", HTU, &token)];
    req.authorization = Some(format!("DPoP {token}"));
    let e = verify(&req, &f.state).unwrap_err();
    assert!(e.description.contains("unknown key"), "{}", e.description);
    // Right kid, wrong key.
    let forger = TestKey::generate("iss-1");
    let token = access_token(&forger, &f.claims());
    req.dpop = vec![proof(&f.client, "POST", HTU, &token)];
    req.authorization = Some(format!("DPoP {token}"));
    let e = verify(&req, &f.state).unwrap_err();
    assert!(e.description.contains("signature"), "{}", e.description);
  }

  #[test]
  fn rejects_disallowed_token_algorithms() {
    let f = fixture();
    for alg in ["HS256", "none"] {
      let token = f.issuer.sign(
        &json!({"alg": alg, "typ": "JWT", "kid": "iss-1"}),
        &f.claims(),
      );
      let mut req = f.request(&f.claims());
      req.authorization = Some(format!("DPoP {token}"));
      assert_eq!(
        verify(&req, &f.state).unwrap_err().kind,
        ErrorKind::InvalidToken,
        "{alg}"
      );
    }
  }

  #[test]
  fn rejects_unbound_token() {
    let f = fixture();
    let mut c = f.claims();
    c.as_object_mut().unwrap().remove("cnf");
    let e = f.check(&c).unwrap_err();
    assert!(e.description.contains("sender-constrained"));
    // And a plain bearer presentation of it fares no better.
    let mut req = f.request(&c);
    req.authorization = req.authorization.map(|a| a.replace("DPoP ", "Bearer "));
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidToken
    );
  }

  // Stand-ins for certificates: only the bytes matter to the thumbprint.
  const CERT: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 1, 2, 3, 4];
  const OTHER_CERT: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 9, 9, 9, 9];

  impl Fixture {
    fn with_mtls(mut self) -> Self {
      self.state.cfg.mtls_cert_header = Some("X-Client-Cert".into());
      self
    }

    /// A bearer request with a token bound to `CERT`, presenting `cert`.
    fn cert_request(&self, cert: Option<&[u8]>) -> RequestParts {
      let mut claims = self.claims();
      claims["cnf"] = json!({"x5t#S256": cert::thumbprint(CERT)});
      RequestParts {
        method: "POST".into(),
        path: "/api/links".into(),
        authorization: Some(format!("Bearer {}", access_token(&self.issuer, &claims))),
        dpop: vec![],
        client_cert: cert.map(<[u8]>::to_vec),
      }
    }
  }

  #[test]
  fn certificate_bound_tokens_are_refused_unless_mtls_is_configured() {
    let f = fixture();
    let e = verify(&f.cert_request(Some(CERT)), &f.state).unwrap_err();
    assert!(e.description.contains("not enabled"), "{}", e.description);
  }

  #[test]
  fn certificate_bound_token_needs_the_matching_certificate() {
    let f = fixture().with_mtls();
    let who = verify(&f.cert_request(Some(CERT)), &f.state).unwrap();
    assert_eq!(who.client_id, "machine-1");

    let e = verify(&f.cert_request(None), &f.state).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidToken);
    assert!(e.description.contains("without a client certificate"));

    let e = verify(&f.cert_request(Some(OTHER_CERT)), &f.state).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidToken);
    assert!(e.description.contains("not the one the token is bound to"));
  }

  #[test]
  fn certificate_bound_token_is_reusable_but_only_with_the_certificate() {
    // No proof, so nothing single-use: the TLS session is the possession check.
    let f = fixture().with_mtls();
    let req = f.cert_request(Some(CERT));
    assert!(verify(&req, &f.state).is_ok());
    assert!(verify(&req, &f.state).is_ok());
  }

  #[test]
  fn a_token_with_both_bindings_must_satisfy_both() {
    let f = fixture().with_mtls();
    let mut claims = f.claims();
    claims["cnf"]["x5t#S256"] = json!(cert::thumbprint(CERT));
    // Valid proof, no certificate.
    assert_eq!(f.kind(&claims), ErrorKind::InvalidToken);
    // Valid proof and certificate.
    let mut req = f.request(&claims);
    req.client_cert = Some(CERT.to_vec());
    assert!(verify(&req, &f.state).is_ok());
    // Certificate, no proof.
    let mut req = f.request(&claims);
    req.client_cert = Some(CERT.to_vec());
    req.dpop.clear();
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
  }

  #[test]
  fn dpop_tokens_still_work_when_mtls_is_configured() {
    let f = fixture().with_mtls();
    assert!(f.check(&f.claims()).is_ok());
    // And a certificate on the connection does not excuse a missing proof.
    let mut req = f.request(&f.claims());
    req.client_cert = Some(CERT.to_vec());
    req.dpop.clear();
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
  }

  #[test]
  fn rejects_bound_token_sent_as_bearer() {
    let f = fixture();
    let mut req = f.request(&f.claims());
    req.authorization = req.authorization.map(|a| a.replace("DPoP ", "Bearer "));
    let e = verify(&req, &f.state).unwrap_err();
    assert!(e.description.contains("DPoP authorization scheme"));
  }

  #[test]
  fn rejects_missing_duplicate_and_foreign_proofs() {
    let f = fixture();
    let mut req = f.request(&f.claims());
    let good = req.dpop[0].clone();
    req.dpop.clear();
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
    req.dpop = vec![good.clone(), good];
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
    // A stolen token with the thief's own, otherwise perfect, proof.
    let thief = TestKey::generate("thief");
    let token = access_token(&f.issuer, &f.claims());
    req.dpop = vec![proof(&thief, "POST", HTU, &token)];
    req.authorization = Some(format!("DPoP {token}"));
    let e = verify(&req, &f.state).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidProof);
    assert!(e.description.contains("bound"));
  }

  #[test]
  fn proof_is_tied_to_method_and_path() {
    let f = fixture();
    let mut req = f.request(&f.claims());
    req.method = "DELETE".into();
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
    let mut req = f.request(&f.claims());
    req.path = "/api/links/abc".into();
    assert_eq!(
      verify(&req, &f.state).unwrap_err().kind,
      ErrorKind::InvalidProof
    );
  }

  #[test]
  fn replayed_request_is_rejected() {
    let f = fixture();
    let req = f.request(&f.claims());
    assert!(verify(&req, &f.state).is_ok());
    let e = verify(&req, &f.state).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidProof);
    assert!(e.description.contains("already been used"));
  }

  #[test]
  fn a_reader_is_identified_but_may_not_manage() {
    let f = fixture();
    let mut c = f.claims();
    c["roles"] = json!([ROLE_READER]);
    let reader = f.check(&c).unwrap();
    assert!(reader.is_reader() && !reader.can_manage() && !reader.is_admin());
    let e = require_manage(Access::Principal(reader)).unwrap_err();
    assert_eq!((e.kind, e.status()), (ErrorKind::Forbidden, 403));

    c["roles"] = json!([ROLE_READER, ROLE_USER]);
    let both = f.check(&c).unwrap();
    assert!(both.is_reader() && both.can_manage());
    assert!(require_manage(Access::Principal(both)).is_ok());
    let user = f.check(&f.claims()).unwrap();
    assert!(!user.is_reader() && user.can_manage());
    assert_eq!(require_manage(Access::Open), Ok(Access::Open));
  }

  #[test]
  fn missing_role_is_forbidden_not_unauthenticated() {
    let f = fixture();
    for roles in [
      json!([]),
      json!(["offline_access"]),
      Value::Null,
      json!("lonk-user"),
    ] {
      let mut c = f.claims();
      c["roles"] = roles;
      let e = f.check(&c).unwrap_err();
      assert_eq!((e.kind, e.status()), (ErrorKind::Forbidden, 403));
    }
  }

  #[test]
  fn roles_claim_can_be_a_dotted_path() {
    let mut f = fixture();
    f.state.cfg.roles_claim = "realm_access.roles".into();
    let mut c = f.claims();
    c.as_object_mut().unwrap().remove("roles");
    assert_eq!(f.kind(&c), ErrorKind::Forbidden);
    c["realm_access"] = json!({"roles": [ROLE_USER]});
    assert!(f.check(&c).is_ok());
  }

  #[test]
  fn client_id_falls_back_to_client_id_claim_then_sub() {
    let f = fixture();
    let mut c = f.claims();
    c.as_object_mut().unwrap().remove("azp");
    assert_eq!(f.check(&c).unwrap().client_id, "sub-1");
    c["client_id"] = json!("from-client-id");
    assert_eq!(f.check(&c).unwrap().client_id, "from-client-id");
    c.as_object_mut().unwrap().remove("sub");
    assert_eq!(f.kind(&c), ErrorKind::InvalidToken);
  }

  #[test]
  fn challenge_names_the_error() {
    let f = fixture();
    let mut c = f.claims();
    c["exp"] = json!(now() - 3600);
    let challenge = f.check(&c).unwrap_err().challenge("https://m").unwrap();
    assert!(
      challenge.contains(r#"error="invalid_token""#),
      "{challenge}"
    );
    assert!(challenge.contains("expired"));
  }

  fn env(pairs: &[(&str, &str)]) -> Result<Option<AuthConfig>, String> {
    let owned: Vec<(String, String)> = pairs
      .iter()
      .map(|(k, v)| (k.to_string(), v.to_string()))
      .collect();
    AuthConfig::from_lookup(move |name| {
      owned
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
    })
  }

  #[test]
  fn config_is_off_without_an_issuer() {
    assert_eq!(env(&[]), Ok(None));
    assert_eq!(env(&[("LONK_OIDC_ISSUER", "  ")]), Ok(None));
    assert_eq!(
      env(&[("LONK_PUBLIC_URL", "https://s.example.com")]),
      Ok(None)
    );
  }

  #[test]
  fn config_requires_a_valid_public_url() {
    assert!(env(&[("LONK_OIDC_ISSUER", ISS)])
      .unwrap_err()
      .contains("LONK_PUBLIC_URL"));
    assert!(env(&[
      ("LONK_OIDC_ISSUER", ISS),
      ("LONK_PUBLIC_URL", "s.example.com")
    ])
    .is_err());
    assert!(env(&[
      ("LONK_OIDC_ISSUER", ISS),
      ("LONK_PUBLIC_URL", "ftp://s.example.com")
    ])
    .is_err());
  }

  #[test]
  fn config_defaults_and_overrides() {
    let cfg = env(&[
      ("LONK_OIDC_ISSUER", ISS),
      ("LONK_PUBLIC_URL", "https://s.example.com/"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(cfg.audience, "lonk-api");
    assert_eq!(cfg.roles_claim, "roles");
    assert_eq!(cfg.jwks, JwksSource::Discover);
    assert_eq!(
      cfg.metadata_url(),
      "https://s.example.com/.well-known/oauth-protected-resource"
    );
    let meta = cfg.metadata();
    assert_eq!(meta["resource"], "https://s.example.com");
    assert_eq!(meta["authorization_servers"], json!([ISS]));
    assert_eq!(meta["dpop_bound_access_tokens_required"], true);
    assert_eq!(meta["lonk_cli_client_id"], "lonk-cli");

    let cfg = env(&[
      ("LONK_OIDC_ISSUER", ISS),
      ("LONK_PUBLIC_URL", "https://s.example.com"),
      ("LONK_OIDC_AUDIENCE", "other"),
      ("LONK_OIDC_JWKS_URL", "http://keycloak:8080/certs"),
      ("LONK_OIDC_ROLES_CLAIM", "realm_access.roles"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(cfg.audience, "other");
    assert_eq!(
      cfg.jwks,
      JwksSource::Url("http://keycloak:8080/certs".into())
    );
    assert_eq!(cfg.roles_claim, "realm_access.roles");
    assert_eq!(cfg.mtls_cert_header, None);
    assert_eq!(
      cfg.metadata()["tls_client_certificate_bound_access_tokens"],
      false
    );

    let cfg = env(&[
      ("LONK_OIDC_ISSUER", ISS),
      ("LONK_PUBLIC_URL", "https://s.example.com"),
      ("LONK_MTLS_CERT_HEADER", "X-Client-Cert"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(cfg.mtls_cert_header.as_deref(), Some("X-Client-Cert"));
    let meta = cfg.metadata();
    assert_eq!(meta["tls_client_certificate_bound_access_tokens"], true);
    assert_eq!(meta["dpop_bound_access_tokens_required"], false);
  }
}
