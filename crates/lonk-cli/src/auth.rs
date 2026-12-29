//! Logging in as a machine client: a P-256 key per profile, access tokens
//! from the issuer via `client_credentials` with a signed client assertion,
//! and a DPoP proof (RFC 9449) on every request.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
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
  getrandom::fill(&mut bytes).expect("the system has a source of randomness");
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
    Key(SigningKey::generate())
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
    let point = self.0.verifying_key().to_sec1_point(false);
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

/// What a lonk server says about logging in to it.
pub struct Discovery {
  /// The issuer it wants tokens from.
  pub issuer: String,
  /// The public client interactive logins should use, if it names one.
  pub cli_client_id: Option<String>,
}

/// `Ok(None)` if the server has auth off.
pub fn discover(agent: &ureq::Agent, base: &str) -> Result<Option<Discovery>, String> {
  let url = format!("{base}{METADATA_PATH}");
  match get_json(agent, &url) {
    Ok(meta) => {
      let issuer = meta["authorization_servers"][0]
        .as_str()
        .map(|s| s.trim_end_matches('/').to_string())
        .ok_or_else(|| format!("{url} names no authorization server"))?;
      Ok(Some(Discovery {
        issuer,
        cli_client_id: meta["lonk_cli_client_id"].as_str().map(str::to_string),
      }))
    }
    Err(e) => match *e {
      ureq::Error::Status(404, _) => Ok(None),
      ureq::Error::Status(code, _) => Err(format!("{url}: server returned {code}")),
      other => Err(other.to_string()),
    },
  }
}

/// One named endpoint from the issuer's OpenID Connect discovery document.
fn issuer_endpoint(agent: &ureq::Agent, issuer: &str, name: &str) -> Result<String, String> {
  let url = format!("{issuer}/.well-known/openid-configuration");
  let doc = get_json(agent, &url).map_err(|e| format!("cannot read {url}: {e}"))?;
  doc[name]
    .as_str()
    .map(str::to_string)
    .ok_or_else(|| format!("{url} has no {name}"))
}

#[derive(Serialize, Deserialize)]
struct TokenCache {
  issuer: String,
  client_id: String,
  token_endpoint: String,
  access_token: String,
  /// Unix seconds.
  expires_at: u64,
  /// Interactive logins only: what new access tokens are obtained with.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  refresh_token: Option<String>,
}

/// How a session proves it holds its token.
enum Proof {
  /// A DPoP proof signed with the profile's key, on every request.
  Key(Key),
  /// The TLS client certificate the session's agent presents.
  Certificate,
}

/// How a session gets a new access token when the cached one runs out.
#[derive(Clone, Copy, PartialEq)]
enum Renewal {
  /// A machine: ask again with its own credentials.
  ClientCredentials,
  /// A person: use the refresh token from their login.
  RefreshToken,
}

/// A token-endpoint failure: the OAuth error code, if the issuer gave one,
/// and something to show the user.
struct TokenError {
  code: Option<String>,
  message: String,
}

/// The page and code a person confirms a device login with.
pub struct DevicePrompt {
  pub verification_uri: String,
  /// The same page with the code already filled in, when the issuer offers it.
  pub verification_uri_complete: Option<String>,
  pub user_code: String,
}

/// A logged-in profile: everything needed to authenticate requests.
pub struct Session {
  profile: String,
  client_id: String,
  issuer: String,
  proof: Proof,
  renewal: Renewal,
  agent: ureq::Agent,
}

impl Session {
  /// A machine session proving possession with the profile's key. Fails if
  /// the profile has none.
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
      Renewal::ClientCredentials,
      agent,
    ))
  }

  /// A machine session whose `agent` presents a TLS client certificate.
  pub fn with_certificate(
    profile: &str,
    client_id: &str,
    issuer: &str,
    agent: ureq::Agent,
  ) -> Self {
    Self::new(
      profile,
      client_id,
      issuer,
      Proof::Certificate,
      Renewal::ClientCredentials,
      agent,
    )
  }

  /// A person's session from an earlier `device_login`.
  pub fn interactive(
    profile: &str,
    client_id: &str,
    issuer: &str,
    agent: ureq::Agent,
  ) -> Result<Self, String> {
    let key = Key::load(profile)?
      .ok_or_else(|| format!("profile '{profile}' has lost its key; run: lonk login"))?;
    Ok(Self::new(
      profile,
      client_id,
      issuer,
      Proof::Key(key),
      Renewal::RefreshToken,
      agent,
    ))
  }

  fn new(
    profile: &str,
    client_id: &str,
    issuer: &str,
    proof: Proof,
    renewal: Renewal,
    agent: ureq::Agent,
  ) -> Self {
    Session {
      profile: profile.to_string(),
      client_id: client_id.to_string(),
      issuer: issuer.trim_end_matches('/').to_string(),
      proof,
      renewal,
      agent,
    }
  }

  /// Log a person in with the device authorization grant (RFC 8628): show
  /// them a page and a code via `prompt`, then wait for them to confirm it
  /// in a browser. The profile's key is created if it has none; the tokens
  /// are bound to it.
  pub fn device_login(
    profile: &str,
    client_id: &str,
    issuer: &str,
    agent: ureq::Agent,
    prompt: impl FnOnce(&DevicePrompt),
  ) -> Result<Self, String> {
    let key = match Key::load(profile)? {
      Some(key) => key,
      None => {
        let key = Key::generate();
        key.save(profile)?;
        key
      }
    };
    let session = Self::new(
      profile,
      client_id,
      issuer,
      Proof::Key(key),
      Renewal::RefreshToken,
      agent,
    );
    let issuer = &session.issuer;
    let device_endpoint = issuer_endpoint(&session.agent, issuer, "device_authorization_endpoint")
      .map_err(|e| format!("{e} (the issuer does not offer device login)"))?;
    let token_endpoint = issuer_endpoint(&session.agent, issuer, "token_endpoint")?;

    let start: Value = session
      .agent
      .post(&device_endpoint)
      // offline_access: a refresh token that outlives the browser session,
      // so the login lasts until it is revoked or goes unused for too long.
      .send_form(&[("client_id", client_id), ("scope", "openid offline_access")])
      .map_err(|e| match e {
        ureq::Error::Status(code, resp) => {
          let body: Value = resp.into_json().unwrap_or(Value::Null);
          format!(
            "the issuer refused to start a login for client '{client_id}': {}",
            body["error_description"]
              .as_str()
              .or(body["error"].as_str())
              .map(str::to_string)
              .unwrap_or_else(|| format!("status {code}"))
          )
        }
        other => format!("cannot reach the issuer: {other}"),
      })?
      .into_json()
      .map_err(|e| format!("bad device authorization response: {e}"))?;
    let text = |name: &str| start[name].as_str().map(str::to_string);
    let device_code =
      text("device_code").ok_or("device authorization response has no device_code")?;
    prompt(&DevicePrompt {
      verification_uri: text("verification_uri")
        .ok_or("device authorization response has no verification_uri")?,
      verification_uri_complete: text("verification_uri_complete"),
      user_code: text("user_code").ok_or("device authorization response has no user_code")?,
    });

    let mut interval = start["interval"].as_u64().unwrap_or(5);
    let deadline = now() + start["expires_in"].as_u64().unwrap_or(600);
    loop {
      std::thread::sleep(std::time::Duration::from_secs(interval));
      if now() > deadline {
        return Err(
          "the login code expired before it was confirmed; run `lonk login` again".into(),
        );
      }
      let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("device_code", device_code.as_str()),
        ("client_id", client_id),
      ];
      match session.token_request(&token_endpoint, &|| {
        form
          .iter()
          .map(|(k, v)| (k.to_string(), v.to_string()))
          .collect()
      }) {
        Ok(body) => {
          let cache = session.accept(&token_endpoint, &body, None)?;
          if cache.refresh_token.is_none() {
            return Err("the issuer gave no refresh token, so the login could not be kept".into());
          }
          session.store(&cache)?;
          return Ok(session);
        }
        Err(e) => match e.code.as_deref() {
          Some("authorization_pending") => {}
          Some("slow_down") => interval += 5,
          Some("access_denied") => return Err("the login was denied in the browser".into()),
          Some("expired_token") => {
            return Err(
              "the login code expired before it was confirmed; run `lonk login` again".into(),
            )
          }
          _ => return Err(e.message),
        },
      }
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

  fn store(&self, cache: &TokenCache) -> Result<(), String> {
    let json = serde_json::to_vec(cache).map_err(|e| e.to_string())?;
    write_private(&token_path(&self.profile)?, &json)
  }

  /// Make the next request get a new access token. A person's refresh token
  /// is kept: forgetting it would log them out.
  pub fn forget_token(&self) {
    match (self.renewal, self.cached()) {
      (Renewal::RefreshToken, Some(mut cache)) if cache.refresh_token.is_some() => {
        cache.expires_at = 0;
        let _ = self.store(&cache);
      }
      _ => forget_token(&self.profile),
    }
  }

  /// POST `form()` to the token endpoint, with a DPoP proof when this
  /// session has a key. `form` is called per attempt because a client
  /// assertion may only be used once.
  fn token_request(
    &self,
    endpoint: &str,
    form: &dyn Fn() -> Vec<(String, String)>,
  ) -> Result<Value, TokenError> {
    let send = |nonce: Option<&str>| {
      let mut request = self.agent.post(endpoint);
      if let Proof::Key(key) = &self.proof {
        request = request.set("DPoP", &key.proof("POST", endpoint, None, nonce));
      }
      let fields = form();
      let fields: Vec<(&str, &str)> = fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
      request.send_form(&fields).map_err(Box::new)
    };
    let mut result = send(None);
    // An issuer may demand a server-chosen nonce in the proof: retry once with it.
    let nonce = match &result {
      Err(e) => match e.as_ref() {
        ureq::Error::Status(_, resp) => resp.header("DPoP-Nonce").map(str::to_string),
        _ => None,
      },
      Ok(_) => None,
    };
    if let Some(nonce) = nonce {
      result = send(Some(&nonce));
    }
    match result {
      Ok(resp) => resp.into_json().map_err(|e| TokenError {
        code: None,
        message: format!("bad token response: {e}"),
      }),
      Err(e) => match *e {
        ureq::Error::Status(status, resp) => {
          let body: Value = resp.into_json().unwrap_or(Value::Null);
          let code = body["error"].as_str().map(str::to_string);
          let reason = body["error_description"]
            .as_str()
            .map(str::to_string)
            .or_else(|| code.clone())
            .unwrap_or_else(|| format!("status {status}"));
          Err(TokenError {
            code,
            message: format!("the issuer refused client '{}': {reason}", self.client_id),
          })
        }
        other => Err(TokenError {
          code: None,
          message: format!("cannot reach the issuer: {other}"),
        }),
      },
    }
  }

  /// Turn a token response into a cache entry, refusing a token that is not
  /// bound the way this session can prove.
  fn accept(
    &self,
    endpoint: &str,
    body: &Value,
    previous_refresh: Option<String>,
  ) -> Result<TokenCache, String> {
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
      // The issuer may rotate the refresh token or leave it as it was.
      refresh_token: body["refresh_token"]
        .as_str()
        .map(str::to_string)
        .or(previous_refresh),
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
    let fresh = match self.renewal {
      Renewal::ClientCredentials => {
        let endpoint = match cached {
          Some(cache) => cache.token_endpoint,
          None => issuer_endpoint(&self.agent, &self.issuer, "token_endpoint")?,
        };
        let form = || -> Vec<(String, String)> {
          let mut fields = vec![("grant_type".to_string(), "client_credentials".to_string())];
          match &self.proof {
            // private_key_jwt client authentication.
            Proof::Key(key) => {
              fields.push((
                "client_assertion_type".into(),
                "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".into(),
              ));
              fields.push((
                "client_assertion".into(),
                key.client_assertion(&self.client_id, &self.issuer),
              ));
            }
            // tls_client_auth: the certificate on the connection is the credential.
            Proof::Certificate => fields.push(("client_id".into(), self.client_id.clone())),
          }
          fields
        };
        let body = self
          .token_request(&endpoint, &form)
          .map_err(|e| e.message)?;
        self.accept(&endpoint, &body, None)?
      }
      Renewal::RefreshToken => {
        let expired = || {
          format!(
            "the login for profile '{}' has ended; run: lonk login",
            self.profile
          )
        };
        let Some(TokenCache {
          token_endpoint,
          refresh_token: Some(refresh_token),
          ..
        }) = cached
        else {
          return Err(expired());
        };
        let form = || {
          vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.clone()),
            ("client_id".to_string(), self.client_id.clone()),
          ]
        };
        match self.token_request(&token_endpoint, &form) {
          Ok(body) => self.accept(&token_endpoint, &body, Some(refresh_token.clone()))?,
          // The refresh token was revoked, expired, or the user was disabled.
          Err(e) if e.code.as_deref() == Some("invalid_grant") => {
            forget_token(&self.profile);
            return Err(expired());
          }
          Err(e) => return Err(e.message),
        }
      }
    };
    self.store(&fresh)?;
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
