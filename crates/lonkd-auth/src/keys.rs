//! The issuer's signing keys: a fixed set, or a cached remote JWKS.

use jsonwebtoken::jwk::Jwk;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Minimum gap between refetches triggered by an unknown `kid`.
pub const MIN_REFETCH: Duration = Duration::from_secs(30);

type Fetcher = Box<dyn Fn() -> Result<Vec<Jwk>, String> + Send + Sync>;

pub struct KeyStore {
  fetcher: Option<Fetcher>,
  min_refetch: Duration,
  inner: Mutex<Inner>,
}

struct Inner {
  keys: Vec<Jwk>,
  fetched_at: Instant,
}

impl KeyStore {
  /// A key set that never changes (tests, pinned keys).
  pub fn fixed(jwks: &serde_json::Value) -> Self {
    KeyStore {
      fetcher: None,
      min_refetch: MIN_REFETCH,
      inner: Mutex::new(Inner {
        keys: parse_jwks(jwks),
        fetched_at: Instant::now(),
      }),
    }
  }

  /// A key set loaded from `url` now and refetched when an unknown `kid` shows up.
  pub fn remote(url: String) -> Result<Self, String> {
    Self::with_fetcher(Box::new(move || fetch_jwks(&url)), MIN_REFETCH)
  }

  pub(crate) fn with_fetcher(fetcher: Fetcher, min_refetch: Duration) -> Result<Self, String> {
    let keys = fetcher()?;
    Ok(KeyStore {
      fetcher: Some(fetcher),
      min_refetch,
      inner: Mutex::new(Inner {
        keys,
        fetched_at: Instant::now(),
      }),
    })
  }

  /// The key for `kid`. A token without a `kid` only matches a single-key set.
  pub fn find(&self, kid: Option<&str>) -> Option<Jwk> {
    let mut inner = self.inner.lock().unwrap();
    let Some(kid) = kid else {
      return match inner.keys.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
      };
    };
    if let Some(key) = lookup(&inner.keys, kid) {
      return Some(key);
    }
    let fetcher = self.fetcher.as_ref()?;
    if inner.fetched_at.elapsed() < self.min_refetch {
      return None;
    }
    // Count failed attempts too, so a broken issuer is not hammered.
    inner.fetched_at = Instant::now();
    if let Ok(keys) = fetcher() {
      inner.keys = keys;
    }
    lookup(&inner.keys, kid)
  }
}

fn lookup(keys: &[Jwk], kid: &str) -> Option<Jwk> {
  keys
    .iter()
    .find(|k| k.common.key_id.as_deref() == Some(kid))
    .cloned()
}

/// Keeps every key that parses; issuers also publish encryption keys with
/// algorithms this crate has no use for, and those must not sink the set.
pub fn parse_jwks(jwks: &serde_json::Value) -> Vec<Jwk> {
  jwks
    .get("keys")
    .and_then(|k| k.as_array())
    .map(|keys| {
      keys
        .iter()
        .filter_map(|k| serde_json::from_value::<Jwk>(k.clone()).ok())
        .collect()
    })
    .unwrap_or_default()
}

fn agent() -> ureq::Agent {
  crate::http::agent(Duration::from_secs(5), 10, true)
}

pub fn fetch_jwks(url: &str) -> Result<Vec<Jwk>, String> {
  let body: serde_json::Value = agent()
    .get(url)
    .call()
    .map_err(|e| format!("cannot fetch JWKS from {url}: {e}"))?
    .body_mut()
    .read_json()
    .map_err(|e| format!("JWKS at {url} is not JSON: {e}"))?;
  let keys = parse_jwks(&body);
  if keys.is_empty() {
    return Err(format!("JWKS at {url} has no usable keys"));
  }
  Ok(keys)
}

/// `jwks_uri` from the issuer's OpenID Connect discovery document.
pub fn discover_jwks_url(issuer: &str) -> Result<String, String> {
  let url = format!(
    "{}/.well-known/openid-configuration",
    issuer.trim_end_matches('/')
  );
  let body: serde_json::Value = agent()
    .get(&url)
    .call()
    .map_err(|e| format!("cannot fetch {url}: {e}"))?
    .body_mut()
    .read_json()
    .map_err(|e| format!("{url} is not JSON: {e}"))?;
  body
    .get("jwks_uri")
    .and_then(|v| v.as_str())
    .map(str::to_string)
    .ok_or_else(|| format!("{url} has no jwks_uri"))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::testing::{jwks, TestKey};
  use std::sync::atomic::{AtomicUsize, Ordering};
  use std::sync::Arc;

  #[test]
  fn fixed_set_finds_by_kid_and_never_fetches() {
    let a = TestKey::generate("a");
    let store = KeyStore::fixed(&jwks(&[&a]));
    assert!(store.find(Some("a")).is_some());
    assert!(store.find(Some("zzz")).is_none());
  }

  #[test]
  fn missing_kid_matches_only_a_single_key_set() {
    let a = TestKey::generate("a");
    let b = TestKey::generate("b");
    assert!(KeyStore::fixed(&jwks(&[&a])).find(None).is_some());
    assert!(KeyStore::fixed(&jwks(&[&a, &b])).find(None).is_none());
  }

  #[test]
  fn unparseable_keys_are_skipped() {
    let a = TestKey::generate("a");
    let mut set = jwks(&[&a]);
    set["keys"]
      .as_array_mut()
      .unwrap()
      .push(serde_json::json!({"kty": "RSA", "kid": "enc", "alg": "not-a-real-alg", "use": "enc"}));
    let store = KeyStore::fixed(&set);
    assert!(store.find(Some("a")).is_some());
  }

  #[test]
  fn unknown_kid_triggers_one_refetch_that_picks_up_rotation() {
    let old = TestKey::generate("old");
    let new = TestKey::generate("new");
    let calls = Arc::new(AtomicUsize::new(0));
    let (c, first, second) = (calls.clone(), jwks(&[&old]), jwks(&[&old, &new]));
    let store = KeyStore::with_fetcher(
      Box::new(move || {
        let n = c.fetch_add(1, Ordering::SeqCst);
        Ok(parse_jwks(if n == 0 { &first } else { &second }))
      }),
      Duration::ZERO,
    )
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(store.find(Some("old")).is_some());
    assert_eq!(
      calls.load(Ordering::SeqCst),
      1,
      "known kid must not refetch"
    );
    assert!(store.find(Some("new")).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
  }

  #[test]
  fn refetch_is_rate_limited() {
    let old = TestKey::generate("old");
    let calls = Arc::new(AtomicUsize::new(0));
    let (c, set) = (calls.clone(), jwks(&[&old]));
    let store = KeyStore::with_fetcher(
      Box::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(parse_jwks(&set))
      }),
      Duration::from_secs(3600),
    )
    .unwrap();
    assert!(store.find(Some("nope")).is_none());
    assert!(store.find(Some("nope")).is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the initial fetch");
  }
}
