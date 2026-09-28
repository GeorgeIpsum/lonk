//! Logging in as a machine client: a P-256 key per profile, access tokens
//! from the issuer via `client_credentials` with a signed client assertion,
//! and a DPoP proof (RFC 9449) on every request.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Ask for a new token when the cached one has less than this left.
const EXPIRY_MARGIN_SECS: u64 = 30;
const METADATA_PATH: &str = "/.well-known/oauth-protected-resource";

fn b64url(bytes: &[u8]) -> String {
  URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256_b64url(data: &[u8]) -> String {
  b64url(&Sha256::digest(data))
}

fn now() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0)
}

fn unique_id() -> String {
  let mut bytes = [0u8; 16];
  OsRng.fill_bytes(&mut bytes);
  b64url(&bytes)
}

/// Profile names become file names; keep them to a safe alphabet.
fn file_stem(profile: &str) -> Result<&str, String> {
  let ok = !profile.is_empty()
    && !profile.starts_with('.')
    && profile
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
  if ok {
    Ok(profile)
  } else {
    Err(format!(
      "profile name {profile:?} cannot be used for login: use letters, digits, '.', '_' or '-'"
    ))
  }
}

pub fn key_path(profile: &str) -> Result<PathBuf, String> {
  Ok(
    lonk_core::paths::config_dir()
      .join("keys")
      .join(format!("{}.pem", file_stem(profile)?)),
  )
}

fn token_path(profile: &str) -> Result<PathBuf, String> {
  Ok(
    lonk_core::paths::config_dir()
      .join("tokens")
      .join(format!("{}.json", file_stem(profile)?)),
  )
}

/// Write `contents` readable by the owner only, in an owner-only directory.
fn write_private(path: &Path, contents: &[u8]) -> Result<(), String> {
  let fail = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir).map_err(fail)?;
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)?;
    }
  }
  // Remove first so the mode below applies even if a laxer file was there.
  match std::fs::remove_file(path) {
    Ok(()) => {}
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
    Err(e) => return Err(fail(e)),
  }
  let mut options = std::fs::OpenOptions::new();
  options.write(true).create_new(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
  }
  use std::io::Write;
  options
    .open(path)
    .and_then(|mut f| f.write_all(contents))
    .map_err(fail)
}

/// A profile's private key. It signs both the client assertion sent to the
/// issuer and the DPoP proofs sent everywhere.
pub struct Key(SigningKey);

impl Key {
  pub fn generate() -> Self {
    Key(SigningKey::random(&mut OsRng))
  }

  /// `Ok(None)` when the profile has no key yet.
  pub fn load(profile: &str) -> Result<Option<Self>, String> {
    let path = key_path(profile)?;
    let pem = match std::fs::read_to_string(&path) {
      Ok(pem) => pem,
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
      Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    SigningKey::from_pkcs8_pem(&pem)
      .map(|k| Some(Key(k)))
      .map_err(|_| format!("{} is not a PKCS#8 P-256 private key", path.display()))
  }

  pub fn save(&self, profile: &str) -> Result<PathBuf, String> {
    let path = key_path(profile)?;
    let pem = self
      .0
      .to_pkcs8_pem(LineEnding::LF)
      .map_err(|e| format!("cannot encode key: {e}"))?;
    write_private(&path, pem.as_bytes())?;
    Ok(path)
  }

  /// The four members RFC 7638 thumbprints are computed over.
  fn jwk_core(&self) -> Value {
    let point = self.0.verifying_key().to_encoded_point(false);
    json!({
      "kty": "EC", "crv": "P-256",
      "x": b64url(point.x().expect("uncompressed point has x")),
      "y": b64url(point.y().expect("uncompressed point has y")),
    })
  }

  /// RFC 7638 thumbprint; also used as the key id.
  pub fn thumbprint(&self) -> String {
    let jwk = self.jwk_core();
    let canonical = format!(
      r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
      jwk["x"].as_str().unwrap(),
      jwk["y"].as_str().unwrap()
    );
    sha256_b64url(canonical.as_bytes())
  }

  /// The public key as a JWK ready to register with the issuer.
  pub fn public_jwk(&self) -> Value {
    let mut jwk = self.jwk_core();
    jwk["kid"] = json!(self.thumbprint());
    jwk["use"] = json!("sig");
    jwk["alg"] = json!("ES256");
    jwk
  }

  fn sign(&self, header: &Value, claims: &Value) -> String {
    let input = format!(
      "{}.{}",
      b64url(header.to_string().as_bytes()),
      b64url(claims.to_string().as_bytes())
    );
    let signature: Signature = self.0.sign(input.as_bytes());
    format!("{input}.{}", b64url(&signature.to_bytes()))
  }

  /// A DPoP proof for one request. `access_token` is absent only on the
  /// token request itself.
  pub fn proof(
    &self,
    method: &str,
    url: &str,
    access_token: Option<&str>,
    nonce: Option<&str>,
  ) -> String {
    let htu = url.split(['?', '#']).next().unwrap_or(url);
    let mut claims = json!({"htm": method, "htu": htu, "iat": now(), "jti": unique_id()});
    if let Some(token) = access_token {
      claims["ath"] = json!(sha256_b64url(token.as_bytes()));
    }
    if let Some(nonce) = nonce {
      claims["nonce"] = json!(nonce);
    }
    self.sign(
      &json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": self.jwk_core()}),
      &claims,
    )
  }

  /// `private_key_jwt` client assertion (RFC 7523) for the token endpoint.
  fn client_assertion(&self, client_id: &str, issuer: &str) -> String {
    let iat = now();
    self.sign(
      &json!({"alg": "ES256", "typ": "JWT", "kid": self.thumbprint()}),
      &json!({"iss": client_id, "sub": client_id, "aud": issuer,
              "jti": unique_id(), "iat": iat, "exp": iat + 60}),
    )
  }
}

// ureq's error type is large; box it so every `Result` here stays small.
fn get_json(agent: &ureq::Agent, url: &str) -> Result<Value, Box<ureq::Error>> {
  agent
    .get(url)
    .call()
    .map_err(Box::new)?
    .into_json()
    .map_err(|e| Box::new(ureq::Error::from(e)))
}

/// The issuer a lonk server wants tokens from. `Ok(None)` if the server has
/// auth off.
pub fn discover_issuer(agent: &ureq::Agent, base: &str) -> Result<Option<String>, String> {
  let url = format!("{base}{METADATA_PATH}");
  match get_json(agent, &url) {
    Ok(meta) => meta["authorization_servers"][0]
      .as_str()
      .map(|s| Some(s.trim_end_matches('/').to_string()))
      .ok_or_else(|| format!("{url} names no authorization server")),
    Err(e) => match *e {
      ureq::Error::Status(404, _) => Ok(None),
      ureq::Error::Status(code, _) => Err(format!("{url}: server returned {code}")),
      other => Err(other.to_string()),
    },
  }
}

fn discover_token_endpoint(agent: &ureq::Agent, issuer: &str) -> Result<String, String> {
  let url = format!("{issuer}/.well-known/openid-configuration");
  let doc = get_json(agent, &url).map_err(|e| format!("cannot read {url}: {e}"))?;
  doc["token_endpoint"]
    .as_str()
    .map(str::to_string)
    .ok_or_else(|| format!("{url} has no token_endpoint"))
}

#[derive(Serialize, Deserialize)]
struct TokenCache {
  issuer: String,
  client_id: String,
  token_endpoint: String,
  access_token: String,
  /// Unix seconds.
  expires_at: u64,
}

/// How a session proves it holds its token.
enum Proof {
  /// A DPoP proof signed with the profile's key, on every request.
  Key(Key),
  /// The TLS client certificate the session's agent presents.
  Certificate,
}

/// A logged-in profile: everything needed to authenticate requests.
pub struct Session {
  profile: String,
  client_id: String,
  issuer: String,
  proof: Proof,
  agent: ureq::Agent,
}

impl Session {
  /// A session proving possession with the profile's key. Fails if the
  /// profile has none.
  pub fn with_key(
    profile: &str,
    client_id: &str,
    issuer: &str,
    agent: ureq::Agent,
  ) -> Result<Self, String> {
    let key = Key::load(profile)?.ok_or_else(|| {
      format!("profile '{profile}' has no key; run: lonk keygen --profile {profile}")
    })?;
    Ok(Self::new(
      profile,
      client_id,
      issuer,
      Proof::Key(key),
      agent,
    ))
  }

  /// A session whose `agent` presents a TLS client certificate.
  pub fn with_certificate(
    profile: &str,
    client_id: &str,
    issuer: &str,
    agent: ureq::Agent,
  ) -> Self {
    Self::new(profile, client_id, issuer, Proof::Certificate, agent)
  }

  fn new(profile: &str, client_id: &str, issuer: &str, proof: Proof, agent: ureq::Agent) -> Self {
    Session {
      profile: profile.to_string(),
      client_id: client_id.to_string(),
      issuer: issuer.trim_end_matches('/').to_string(),
      proof,
      agent,
    }
  }

  /// The agent requests of this session must go through.
  pub fn agent(&self) -> &ureq::Agent {
    &self.agent
  }

  fn cached(&self) -> Option<TokenCache> {
    let path = token_path(&self.profile).ok()?;
    let cache: TokenCache = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    // A cache from another login (different client or issuer) is not ours.
    (cache.issuer == self.issuer && cache.client_id == self.client_id).then_some(cache)
  }

  /// Drop the cached token, so the next request fetches a new one.
  pub fn forget_token(&self) {
    forget_token(&self.profile);
  }

  fn request_token(
    &self,
    endpoint: &str,
    nonce: Option<&str>,
  ) -> Result<ureq::Response, Box<ureq::Error>> {
    let request = self.agent.post(endpoint);
    match &self.proof {
      // private_key_jwt client authentication plus a DPoP proof.
      Proof::Key(key) => request
        .set("DPoP", &key.proof("POST", endpoint, None, nonce))
        .send_form(&[
          ("grant_type", "client_credentials"),
          (
            "client_assertion_type",
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
          ),
          (
            "client_assertion",
            &key.client_assertion(&self.client_id, &self.issuer),
          ),
        ]),
      // tls_client_auth: the certificate on the connection is the credential.
      Proof::Certificate => request.send_form(&[
        ("grant_type", "client_credentials"),
        ("client_id", &self.client_id),
      ]),
    }
    .map_err(Box::new)
  }

  fn fetch_token(&self, endpoint: &str) -> Result<TokenCache, String> {
    let mut result = self.request_token(endpoint, None);
    // An issuer may demand a server-chosen nonce in the proof: retry once with it.
    let nonce = match &result {
      Err(e) => match e.as_ref() {
        ureq::Error::Status(_, resp) => resp.header("DPoP-Nonce").map(str::to_string),
        _ => None,
      },
      Ok(_) => None,
    };
    if let Some(nonce) = nonce {
      result = self.request_token(endpoint, Some(&nonce));
    }
    let body: Value = match result {
      Ok(resp) => resp
        .into_json()
        .map_err(|e| format!("bad token response: {e}"))?,
      Err(e) => match *e {
        ureq::Error::Status(code, resp) => {
          let body: Value = resp.into_json().unwrap_or(Value::Null);
          let reason = body["error_description"]
            .as_str()
            .or(body["error"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("status {code}"));
          return Err(format!(
            "the issuer refused client '{}': {reason}",
            self.client_id
          ));
        }
        other => return Err(format!("cannot reach the issuer: {other}")),
      },
    };
    let access_token = body["access_token"]
      .as_str()
      .ok_or("token response has no access_token")?;
    // Catch a misconfigured client here, where the fix can be named,
    // rather than as an unexplained 401 from the server later.
    match &self.proof {
      Proof::Key(_) => {
        if !body["token_type"]
          .as_str()
          .is_some_and(|t| t.eq_ignore_ascii_case("DPoP"))
        {
          return Err(format!(
            "the issuer gave client '{}' a token that is not DPoP-bound; \
             turn on \"Require DPoP bound tokens\" for it",
            self.client_id
          ));
        }
      }
      Proof::Certificate => {
        let bound = access_token
          .split('.')
          .nth(1)
          .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
          .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
          .is_some_and(|claims| claims["cnf"]["x5t#S256"].is_string());
        if !bound {
          return Err(format!(
            "the issuer gave client '{}' a token that is not bound to its certificate; \
             turn on certificate-bound access tokens for it",
            self.client_id
          ));
        }
      }
    }
    Ok(TokenCache {
      issuer: self.issuer.clone(),
      client_id: self.client_id.clone(),
      token_endpoint: endpoint.to_string(),
      access_token: access_token.to_string(),
      expires_at: now() + body["expires_in"].as_u64().unwrap_or(60),
    })
  }

  /// A usable access token: the cached one, or a new one from the issuer.
  pub fn token(&self) -> Result<String, String> {
    let cached = self.cached();
    if let Some(cache) = &cached {
      if cache.expires_at > now() + EXPIRY_MARGIN_SECS {
        return Ok(cache.access_token.clone());
      }
    }
    let endpoint = match cached {
      Some(cache) => cache.token_endpoint,
      None => discover_token_endpoint(&self.agent, &self.issuer)?,
    };
    let fresh = self.fetch_token(&endpoint)?;
    let json = serde_json::to_vec(&fresh).map_err(|e| e.to_string())?;
    write_private(&token_path(&self.profile)?, &json)?;
    Ok(fresh.access_token)
  }

  /// The headers that authenticate one request.
  pub fn headers(&self, method: &str, url: &str) -> Result<Vec<(&'static str, String)>, String> {
    let token = self.token()?;
    Ok(match &self.proof {
      Proof::Key(key) => {
        let proof = key.proof(method, url, Some(&token), None);
        vec![("Authorization", format!("DPoP {token}")), ("DPoP", proof)]
      }
      Proof::Certificate => vec![("Authorization", format!("Bearer {token}"))],
    })
  }
}

pub fn forget_token(profile: &str) {
  if let Ok(path) = token_path(profile) {
    let _ = std::fs::remove_file(path);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use lonkd_auth::dpop::{jwk_thumbprint, verify_proof, ReplayCache};

  #[test]
  fn thumbprint_agrees_with_the_server_implementation() {
    let key = Key::generate();
    assert_eq!(Some(key.thumbprint()), jwk_thumbprint(&key.public_jwk()));
    let jwk = key.public_jwk();
    assert_eq!(jwk["kid"], key.thumbprint());
    assert!(
      jwk.get("d").is_none(),
      "public JWK must not carry the private part"
    );
  }

  #[test]
  fn proofs_pass_the_servers_verification() {
    let key = Key::generate();
    let token = "aaa.bbb.ccc";
    let proof = key.proof(
      "POST",
      "https://s.example.com/api/links?x=1",
      Some(token),
      None,
    );
    let htu = url::Url::parse("https://s.example.com/api/links").unwrap();
    let replay = ReplayCache::default();
    assert_eq!(
      verify_proof(
        &proof,
        "POST",
        &htu,
        token,
        &key.thumbprint(),
        now(),
        &replay
      ),
      Ok(())
    );
    // Each call makes a new proof (fresh jti), so a second request is not a replay.
    let again = key.proof("POST", "https://s.example.com/api/links", Some(token), None);
    assert_ne!(proof, again);
    assert_eq!(
      verify_proof(
        &again,
        "POST",
        &htu,
        token,
        &key.thumbprint(),
        now(),
        &replay
      ),
      Ok(())
    );
  }

  #[test]
  fn token_request_proof_has_no_ath_and_carries_a_nonce_when_asked() {
    let key = Key::generate();
    let proof = key.proof("POST", "https://id.example.com/token", None, Some("n-1"));
    let claims: Value = serde_json::from_slice(
      &URL_SAFE_NO_PAD
        .decode(proof.split('.').nth(1).unwrap())
        .unwrap(),
    )
    .unwrap();
    assert!(claims.get("ath").is_none());
    assert_eq!(claims["nonce"], "n-1");
    assert_eq!(claims["htu"], "https://id.example.com/token");
  }

  #[test]
  fn client_assertion_names_the_client_and_issuer() {
    let key = Key::generate();
    let jwt = key.client_assertion("build-server", "https://id.example.com/realms/lonk");
    let part = |n: usize| -> Value {
      serde_json::from_slice(
        &URL_SAFE_NO_PAD
          .decode(jwt.split('.').nth(n).unwrap())
          .unwrap(),
      )
      .unwrap()
    };
    let (header, claims) = (part(0), part(1));
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["kid"], key.thumbprint());
    assert_eq!(claims["iss"], "build-server");
    assert_eq!(claims["sub"], "build-server");
    assert_eq!(claims["aud"], "https://id.example.com/realms/lonk");
    assert_eq!(
      claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
      60
    );
  }

  #[test]
  fn profile_names_that_would_escape_the_key_directory_are_refused() {
    for bad in ["", "../x", "a/b", ".hidden", "sp ace"] {
      assert!(file_stem(bad).is_err(), "{bad:?}");
    }
    for good in ["default", "work", "ci-1", "a.b_c"] {
      assert_eq!(file_stem(good), Ok(good));
    }
  }

  #[cfg(unix)]
  #[test]
  fn private_files_are_owner_only_even_when_replacing_a_laxer_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys").join("k.pem");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_private(&path, b"new").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
  }

  #[test]
  fn key_survives_a_pem_round_trip() {
    let key = Key::generate();
    let pem = key.0.to_pkcs8_pem(LineEnding::LF).unwrap();
    assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----"));
    let back = Key(SigningKey::from_pkcs8_pem(&pem).unwrap());
    assert_eq!(back.thumbprint(), key.thumbprint());
  }
}
