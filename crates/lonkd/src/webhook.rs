//! Sending queued changes to the operator's webhook.
//!
//! Each delivery is a `POST` of the event's JSON with
//! `Lonk-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`,
//! keyed with the shared secret, so the receiver can tell it came from this
//! server and reject replays of old ones.

use crate::db::{now, Db, Delivery};
use sha2::{Digest, Sha256};

/// Where changes are sent.
#[derive(Clone, PartialEq)]
pub struct Webhook {
  pub url: String,
  pub secret: String,
  /// Whether events carry each link's metadata.
  pub metadata: bool,
}

// The secret stays out of logs and panics.
impl std::fmt::Debug for Webhook {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Webhook")
      .field("url", &self.url)
      .field("secret", &"…")
      .field("metadata", &self.metadata)
      .finish()
  }
}

/// The shortest secret accepted.
pub const MIN_SECRET_LEN: usize = 16;
/// A delivery still failing this long after its event is dropped.
pub const GIVE_UP_AFTER_SECS: i64 = 86_400;
/// How many deliveries one pass sends.
const BATCH: u32 = 20;

impl Webhook {
  pub fn new(url: String, secret: Option<String>, metadata: bool) -> Result<Self, String> {
    lonk_core::validate_url(&url).map_err(|e| format!("LONK_WEBHOOK_URL: {e}"))?;
    match secret {
      Some(secret) if secret.len() >= MIN_SECRET_LEN => Ok(Webhook {
        url,
        secret,
        metadata,
      }),
      Some(_) => Err(format!(
        "LONK_WEBHOOK_SECRET must be at least {MIN_SECRET_LEN} characters"
      )),
      None => Err("LONK_WEBHOOK_URL needs LONK_WEBHOOK_SECRET, to sign what is sent".to_string()),
    }
  }
}

fn sha256(parts: &[&[u8]]) -> Vec<u8> {
  let mut hasher = Sha256::new();
  for part in parts {
    hasher.update(part);
  }
  hasher.finalize().to_vec()
}

/// HMAC-SHA256 (RFC 2104).
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
  const BLOCK: usize = 64;
  let mut block = [0u8; BLOCK];
  if key.len() > BLOCK {
    block[..32].copy_from_slice(&sha256(&[key]));
  } else {
    block[..key.len()].copy_from_slice(key);
  }
  let inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
  let outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
  sha256(&[&outer, &sha256(&[&inner, message])])
}

/// The `Lonk-Signature` header for `body` sent at unix time `at`.
pub fn signature(secret: &str, at: i64, body: &str) -> String {
  let signed = format!("{at}.{body}");
  let mac = hmac_sha256(secret.as_bytes(), signed.as_bytes());
  let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
  format!("t={at},v1={hex}")
}

/// Seconds to wait after the `attempts`-th failure: 30s, 2m, 10m, then hourly.
pub fn backoff(attempts: u32) -> i64 {
  match attempts {
    0 => 30,
    1 => 120,
    2 => 600,
    _ => 3600,
  }
}

fn send(hook: &Webhook, delivery: &Delivery) -> Result<(), String> {
  let agent = ureq::AgentBuilder::new()
    .redirects(0)
    .timeout(std::time::Duration::from_secs(5))
    .build();
  let result = agent
    .post(&hook.url)
    .set("Content-Type", "application/json")
    .set("User-Agent", "lonkd-webhook")
    .set("Lonk-Event", &delivery.event)
    .set("Lonk-Delivery", &delivery.id.to_string())
    .set(
      "Lonk-Signature",
      &signature(&hook.secret, now(), &delivery.body),
    )
    .send_string(&delivery.body);
  match result {
    Ok(resp) if resp.status() / 100 == 2 => Ok(()),
    Ok(resp) => Err(format!("status {}", resp.status())),
    Err(ureq::Error::Status(code, _)) => Err(format!("status {code}")),
    Err(ureq::Error::Transport(t)) => Err(t.to_string()),
  }
}

/// Send what is due. Returns how many deliveries were accepted. A failed
/// one is retried later with backoff, and after a day is dropped.
pub fn deliver_due(db: &Db, hook: &Webhook) -> usize {
  let due = match db.due_webhooks(BATCH) {
    Ok(due) => due,
    Err(e) => {
      eprintln!("lonkd: could not read the webhook queue: {e}");
      return 0;
    }
  };
  let mut sent = 0;
  for delivery in due {
    // Too old to be worth acting on, whether or not it was ever tried:
    // a webhook switched back on after days must not replay them.
    let stale = now() - delivery.created_at >= GIVE_UP_AFTER_SECS;
    let outcome = if stale {
      eprintln!(
        "lonkd: dropping webhook delivery {} ({}): undelivered for a day",
        delivery.id, delivery.event
      );
      db.webhook_done(delivery.id)
    } else {
      match send(hook, &delivery) {
        Ok(()) => {
          sent += 1;
          db.webhook_done(delivery.id)
        }
        Err(_) => db.webhook_failed(delivery.id, backoff(delivery.attempts)),
      }
    };
    if let Err(e) = outcome {
      eprintln!("lonkd: could not update the webhook queue: {e}");
    }
  }
  sent
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn hmac_matches_the_rfc_4231_vectors() {
    let hex = |bytes: Vec<u8>| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    assert_eq!(
      hex(hmac_sha256(&[0x0b; 20], b"Hi There")),
      "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
      hex(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
      "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // A key longer than the block is hashed first.
    assert_eq!(
      hex(hmac_sha256(
        &[0xaa; 131],
        b"Test Using Larger Than Block-Size Key - Hash Key First"
      )),
      "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
  }

  #[test]
  fn the_signature_covers_the_time_and_the_body() {
    let sig = signature("0123456789abcdef", 1_700_000_000, r#"{"a":1}"#);
    assert!(sig.starts_with("t=1700000000,v1="));
    assert_eq!(sig.len(), "t=1700000000,v1=".len() + 64);
    assert_ne!(
      sig,
      signature("0123456789abcdef", 1_700_000_001, r#"{"a":1}"#)
    );
    assert_ne!(
      sig,
      signature("0123456789abcdef", 1_700_000_000, r#"{"a":2}"#)
    );
    assert_ne!(
      sig,
      signature("another-secret-xx", 1_700_000_000, r#"{"a":1}"#)
    );
  }

  #[test]
  fn a_webhook_needs_a_real_url_and_a_long_enough_secret() {
    let secret = || Some("0123456789abcdef".to_string());
    assert!(Webhook::new("https://hooks.example/lonk".into(), secret(), false).is_ok());
    assert!(Webhook::new("ftp://hooks.example".into(), secret(), false).is_err());
    assert!(Webhook::new("https://hooks.example".into(), None, false).is_err());
    assert!(Webhook::new("https://hooks.example".into(), Some("short".into()), false).is_err());
    let shown = format!(
      "{:?}",
      Webhook::new("https://h.example".into(), secret(), false)
    );
    assert!(!shown.contains("0123456789abcdef"), "{shown}");
  }
}
