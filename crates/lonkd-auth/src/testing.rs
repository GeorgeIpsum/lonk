//! Mint keys, access tokens and DPoP proofs for tests. Not for production use.

use crate::dpop::{b64url, jwk_thumbprint, sha256_b64url};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn now() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs()
}

fn unique() -> String {
  static N: AtomicU64 = AtomicU64::new(0);
  format!("jti-{}-{}", now(), N.fetch_add(1, Ordering::Relaxed))
}

/// A P-256 key pair.
pub struct TestKey {
  pair: EcdsaKeyPair,
  pub kid: String,
}

impl TestKey {
  pub fn generate(kid: &str) -> Self {
    let rng = SystemRandom::new();
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
      EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, doc.as_ref(), &rng).unwrap();
    TestKey {
      pair,
      kid: kid.to_string(),
    }
  }

  pub fn public_jwk(&self) -> Value {
    // Uncompressed point: 0x04 || X (32) || Y (32).
    let point = self.pair.public_key().as_ref();
    json!({"kty": "EC", "crv": "P-256", "x": b64url(&point[1..33]), "y": b64url(&point[33..65])})
  }

  pub fn jkt(&self) -> String {
    jwk_thumbprint(&self.public_jwk()).unwrap()
  }

  /// Compact JWS over `header` and `claims`, signed ES256 whatever `header` says.
  pub fn sign(&self, header: &Value, claims: &Value) -> String {
    let input = format!(
      "{}.{}",
      b64url(header.to_string().as_bytes()),
      b64url(claims.to_string().as_bytes())
    );
    let sig = self
      .pair
      .sign(&SystemRandom::new(), input.as_bytes())
      .unwrap();
    format!("{input}.{}", b64url(sig.as_ref()))
  }
}

/// A JWKS document publishing the given keys for signature use.
pub fn jwks(keys: &[&TestKey]) -> Value {
  let keys: Vec<Value> = keys
    .iter()
    .map(|k| {
      let mut jwk = k.public_jwk();
      jwk["kid"] = json!(k.kid);
      jwk["use"] = json!("sig");
      jwk["alg"] = json!("ES256");
      jwk
    })
    .collect();
  json!({ "keys": keys })
}

/// Claims of a well-formed, DPoP-bound access token valid for five minutes.
pub fn token_claims(
  issuer: &str,
  audience: &str,
  sub: &str,
  client: &str,
  roles: &[&str],
  jkt: &str,
) -> Value {
  json!({
    "iss": issuer, "aud": audience, "sub": sub, "azp": client,
    "iat": now(), "exp": now() + 300,
    "roles": roles, "cnf": {"jkt": jkt},
  })
}

/// Sign `claims` as an access token with the issuer's key.
pub fn access_token(issuer_key: &TestKey, claims: &Value) -> String {
  issuer_key.sign(
    &json!({"alg": "ES256", "typ": "JWT", "kid": issuer_key.kid}),
    claims,
  )
}

/// A correct proof for one request with `access_token`.
pub fn proof(key: &TestKey, htm: &str, htu: &str, access_token: &str) -> String {
  proof_with(
    key,
    json!({}),
    json!({"htm": htm, "htu": htu, "iat": now(), "jti": unique(),
           "ath": sha256_b64url(access_token.as_bytes())}),
  )
}

/// A proof with the given claims; `header_overrides` replaces header members
/// (a `null` value removes the member).
pub fn proof_with(key: &TestKey, header_overrides: Value, claims: Value) -> String {
  let mut header = json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": key.public_jwk()});
  if let Some(overrides) = header_overrides.as_object() {
    for (name, value) in overrides {
      if value.is_null() {
        header.as_object_mut().unwrap().remove(name);
      } else {
        header[name] = value.clone();
      }
    }
  }
  key.sign(&header, &claims)
}
