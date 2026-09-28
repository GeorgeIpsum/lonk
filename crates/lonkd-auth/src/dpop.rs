//! DPoP proof verification (RFC 9449, resource-server side) and the replay cache.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use url::Url;

/// How far a proof's `iat` may be from the server clock, in either direction.
pub const PROOF_WINDOW_SECS: u64 = 60;
const MAX_JTI_LEN: usize = 256;
const REPLAY_CAPACITY: usize = 100_000;

pub fn b64url(bytes: &[u8]) -> String {
  URL_SAFE_NO_PAD.encode(bytes)
}

pub fn sha256_b64url(data: &[u8]) -> String {
  b64url(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

/// RFC 7638 thumbprint of a public EC or OKP JWK.
pub fn jwk_thumbprint(jwk: &Value) -> Option<String> {
  let field = |name: &str| jwk.get(name).and_then(Value::as_str);
  // Members in lexicographic order, no whitespace. Values are base64url or
  // registered names, so they never need JSON escaping; reject any that would.
  let safe = |s: &str| !s.contains(['"', '\\']) && !s.chars().any(char::is_control);
  let canonical = match field("kty")? {
    "EC" => {
      let (crv, x, y) = (field("crv")?, field("x")?, field("y")?);
      if !(safe(crv) && safe(x) && safe(y)) {
        return None;
      }
      format!(r#"{{"crv":"{crv}","kty":"EC","x":"{x}","y":"{y}"}}"#)
    }
    "OKP" => {
      let (crv, x) = (field("crv")?, field("x")?);
      if !(safe(crv) && safe(x)) {
        return None;
      }
      format!(r#"{{"crv":"{crv}","kty":"OKP","x":"{x}"}}"#)
    }
    _ => return None,
  };
  Some(sha256_b64url(canonical.as_bytes()))
}

/// Remembers proof identifiers for as long as a proof with that `iat` could
/// still be accepted, so each proof is usable once.
pub struct ReplayCache {
  seen: Mutex<HashMap<String, u64>>,
  capacity: usize,
}

impl Default for ReplayCache {
  fn default() -> Self {
    Self::with_capacity(REPLAY_CAPACITY)
  }
}

impl ReplayCache {
  pub fn with_capacity(capacity: usize) -> Self {
    ReplayCache {
      seen: Mutex::new(HashMap::new()),
      capacity,
    }
  }

  /// True the first time `key` is seen before `expires_at`; false on a repeat,
  /// or when the cache is full of live entries (fail closed).
  pub fn first_use(&self, key: String, now: u64, expires_at: u64) -> bool {
    let mut seen = self.seen.lock().unwrap();
    if seen.len() >= self.capacity {
      seen.retain(|_, exp| *exp > now);
      if seen.len() >= self.capacity {
        return false;
      }
    }
    match seen.get(&key) {
      Some(exp) if *exp > now => false,
      _ => {
        seen.insert(key, expires_at);
        true
      }
    }
  }
}

fn same_htu(a: &Url, b: &Url) -> bool {
  a.scheme() == b.scheme()
    && a.host_str() == b.host_str()
    && a.port_or_known_default() == b.port_or_known_default()
    && a.path() == b.path()
}

/// Everything a resource server must check about one proof.
/// `expected_htu` is the external URL of the request (query ignored).
pub fn verify_proof(
  proof: &str,
  method: &str,
  expected_htu: &Url,
  access_token: &str,
  expected_jkt: &str,
  now: u64,
  replay: &ReplayCache,
) -> Result<(), String> {
  let mut parts = proof.split('.');
  let (Some(head), Some(_), Some(_), None) =
    (parts.next(), parts.next(), parts.next(), parts.next())
  else {
    return Err("proof is not a compact JWS".into());
  };
  let header: Value = URL_SAFE_NO_PAD
    .decode(head)
    .ok()
    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    .ok_or("proof header is not base64url JSON")?;

  if header.get("typ").and_then(Value::as_str) != Some("dpop+jwt") {
    return Err("proof typ must be dpop+jwt".into());
  }
  let jwk = header
    .get("jwk")
    .filter(|j| j.is_object())
    .ok_or("proof has no jwk")?;
  let kty = jwk.get("kty").and_then(Value::as_str);
  let crv = jwk.get("crv").and_then(Value::as_str);
  let alg = match (header.get("alg").and_then(Value::as_str), kty, crv) {
    (Some("ES256"), Some("EC"), Some("P-256")) => Algorithm::ES256,
    (Some("EdDSA"), Some("OKP"), Some("Ed25519")) => Algorithm::EdDSA,
    (Some("ES256" | "EdDSA"), _, _) => return Err("proof jwk does not match its alg".into()),
    _ => return Err("proof alg must be ES256 or EdDSA".into()),
  };
  if jwk.get("d").is_some() {
    return Err("proof jwk contains a private key".into());
  }
  let thumbprint = jwk_thumbprint(jwk).ok_or("proof jwk is malformed")?;

  let typed: jsonwebtoken::jwk::Jwk =
    serde_json::from_value(jwk.clone()).map_err(|_| "proof jwk is malformed")?;
  let key = DecodingKey::from_jwk(&typed).map_err(|_| "proof jwk is not usable")?;
  let mut validation = Validation::new(alg);
  validation.required_spec_claims.clear();
  validation.validate_exp = false;
  validation.validate_aud = false;
  let claims = jsonwebtoken::decode::<Value>(proof, &key, &validation)
    .map_err(|_| "proof signature is invalid")?
    .claims;

  if claims.get("htm").and_then(Value::as_str) != Some(method) {
    return Err("proof htm does not match the request method".into());
  }
  let htu = claims
    .get("htu")
    .and_then(Value::as_str)
    .and_then(|s| Url::parse(s).ok())
    .ok_or("proof htu is missing or not a URL")?;
  if !same_htu(&htu, expected_htu) {
    return Err("proof htu does not match the request URL".into());
  }
  let iat = claims
    .get("iat")
    .and_then(Value::as_u64)
    .ok_or("proof has no iat")?;
  if iat.abs_diff(now) > PROOF_WINDOW_SECS {
    return Err("proof iat is outside the accepted window".into());
  }
  let jti = claims
    .get("jti")
    .and_then(Value::as_str)
    .filter(|j| !j.is_empty() && j.len() <= MAX_JTI_LEN)
    .ok_or("proof jti is missing or too long")?;
  if claims.get("ath").and_then(Value::as_str) != Some(&sha256_b64url(access_token.as_bytes())) {
    return Err("proof ath does not match the access token".into());
  }
  if thumbprint != expected_jkt {
    return Err("proof key is not the key the token is bound to".into());
  }
  // Last, so only otherwise-valid proofs take up cache space.
  let expires_at = iat + PROOF_WINDOW_SECS + 1;
  if !replay.first_use(format!("{thumbprint}:{jti}"), now, expires_at) {
    return Err("proof has already been used".into());
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::testing::{now, proof_with, TestKey};
  use serde_json::json;

  const HTU: &str = "https://s.example.com/api/links";
  const TOKEN: &str = "header.payload.signature";

  fn htu() -> Url {
    Url::parse(HTU).unwrap()
  }

  fn claims(jti: &str) -> Value {
    json!({"htm": "POST", "htu": HTU, "iat": now(), "jti": jti,
           "ath": sha256_b64url(TOKEN.as_bytes())})
  }

  fn check(proof: &str, key: &TestKey, replay: &ReplayCache) -> Result<(), String> {
    verify_proof(proof, "POST", &htu(), TOKEN, &key.jkt(), now(), replay)
  }

  fn err(proof: &str, key: &TestKey) -> String {
    check(proof, key, &ReplayCache::default()).unwrap_err()
  }

  #[test]
  fn thumbprint_matches_rfc7638_shape_for_ec() {
    // RFC 7638 is defined over the canonical member order; pin our serializer.
    let jwk = json!({"y": "yy", "kty": "EC", "x": "xx", "crv": "P-256", "kid": "ignored"});
    assert_eq!(
      jwk_thumbprint(&jwk).unwrap(),
      sha256_b64url(br#"{"crv":"P-256","kty":"EC","x":"xx","y":"yy"}"#)
    );
    assert_eq!(jwk_thumbprint(&json!({"kty": "oct", "k": "AAAA"})), None);
  }

  #[test]
  fn valid_proof_is_accepted_once() {
    let key = TestKey::generate("c");
    let replay = ReplayCache::default();
    let proof = proof_with(&key, json!({}), claims("j1"));
    assert_eq!(check(&proof, &key, &replay), Ok(()));
    assert!(check(&proof, &key, &replay)
      .unwrap_err()
      .contains("already been used"));
  }

  #[test]
  fn htu_ignores_query_and_default_port() {
    let key = TestKey::generate("c");
    let mut c = claims("j1");
    c["htu"] = json!("https://S.example.com:443/api/links?x=1#frag");
    let proof = proof_with(&key, json!({}), c);
    assert_eq!(check(&proof, &key, &ReplayCache::default()), Ok(()));
  }

  #[test]
  fn rejects_wrong_typ() {
    let key = TestKey::generate("c");
    let proof = proof_with(&key, json!({"typ": "JWT"}), claims("j"));
    assert!(err(&proof, &key).contains("typ"));
  }

  #[test]
  fn rejects_symmetric_and_none_alg() {
    let key = TestKey::generate("c");
    for alg in ["HS256", "none", "RS256"] {
      let proof = proof_with(&key, json!({"alg": alg}), claims("j"));
      assert!(err(&proof, &key).contains("alg"), "{alg}");
    }
  }

  #[test]
  fn rejects_private_key_in_jwk() {
    let key = TestKey::generate("c");
    let mut jwk = key.public_jwk();
    jwk["d"] = json!("c2VjcmV0");
    let proof = proof_with(&key, json!({"jwk": jwk}), claims("j"));
    assert!(err(&proof, &key).contains("private key"));
  }

  #[test]
  fn rejects_missing_jwk_and_mismatched_kty() {
    let key = TestKey::generate("c");
    let proof = proof_with(&key, json!({"jwk": null}), claims("j"));
    assert!(err(&proof, &key).contains("no jwk"));
    let proof = proof_with(
      &key,
      json!({"jwk": {"kty": "OKP", "crv": "Ed25519", "x": "AAAA"}}),
      claims("j"),
    );
    assert!(err(&proof, &key).contains("does not match its alg"));
  }

  #[test]
  fn rejects_signature_by_another_key() {
    let key = TestKey::generate("c");
    let other = TestKey::generate("o");
    // Signed by `other` but advertising `key`'s public jwk.
    let proof = proof_with(&other, json!({"jwk": key.public_jwk()}), claims("j"));
    assert!(err(&proof, &key).contains("signature"));
  }

  #[test]
  fn rejects_wrong_htm_htu_ath() {
    let key = TestKey::generate("c");
    for (field, value, needle) in [
      ("htm", json!("GET"), "htm"),
      ("htu", json!("https://s.example.com/api/other"), "htu"),
      ("htu", json!("https://evil.example.com/api/links"), "htu"),
      ("htu", json!("http://s.example.com/api/links"), "htu"),
      ("ath", json!(sha256_b64url(b"another.token.value")), "ath"),
      ("ath", Value::Null, "ath"),
    ] {
      let mut c = claims("j");
      c[field] = value;
      let proof = proof_with(&key, json!({}), c);
      assert!(err(&proof, &key).contains(needle), "{field}");
    }
  }

  #[test]
  fn rejects_stale_and_future_iat() {
    let key = TestKey::generate("c");
    for iat in [now() - PROOF_WINDOW_SECS - 5, now() + PROOF_WINDOW_SECS + 5] {
      let mut c = claims("j");
      c["iat"] = json!(iat);
      let proof = proof_with(&key, json!({}), c);
      assert!(err(&proof, &key).contains("iat"));
    }
  }

  #[test]
  fn rejects_missing_or_oversized_jti() {
    let key = TestKey::generate("c");
    for jti in [Value::Null, json!(""), json!("x".repeat(MAX_JTI_LEN + 1))] {
      let mut c = claims("j");
      c["jti"] = jti;
      let proof = proof_with(&key, json!({}), c);
      assert!(err(&proof, &key).contains("jti"));
    }
  }

  #[test]
  fn rejects_key_that_is_not_the_bound_key() {
    let key = TestKey::generate("c");
    let other = TestKey::generate("o");
    let proof = proof_with(&other, json!({}), claims("j"));
    // A self-consistent proof from `other`, checked against `key`'s thumbprint.
    assert!(err(&proof, &key).contains("bound"));
  }

  #[test]
  fn rejects_garbage() {
    let key = TestKey::generate("c");
    for junk in ["", "a.b", "a.b.c.d", "!!!.e30.sig"] {
      assert!(
        check(junk, &key, &ReplayCache::default()).is_err(),
        "{junk}"
      );
    }
  }

  #[test]
  fn replay_cache_expires_entries_and_fails_closed_when_full() {
    let cache = ReplayCache::with_capacity(2);
    assert!(cache.first_use("a".into(), 100, 200));
    assert!(!cache.first_use("a".into(), 150, 250));
    assert!(cache.first_use("b".into(), 150, 250));
    // Full of live entries: refuse rather than forget.
    assert!(!cache.first_use("c".into(), 160, 260));
    // "a" has expired by 200, which frees a slot.
    assert!(cache.first_use("c".into(), 200, 300));
    // By 251 "b" has expired too.
    assert!(cache.first_use("a".into(), 251, 300));
  }
}
