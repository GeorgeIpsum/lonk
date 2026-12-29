//! How fast one owner may create links: a token bucket per owner, in memory.
//! A restart forgets it, which only ever lets a caller go sooner.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// `count` creations per `per_secs` seconds, e.g. 30 a minute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
  pub count: u32,
  pub per_secs: u32,
}

impl Rate {
  /// `N/sec`, `N/min`, `N/hour` or `N/day`.
  pub fn parse(raw: &str) -> Result<Rate, String> {
    let bad = || format!("expected a rate like 30/min or 500/day (got {raw:?})");
    let (count, unit) = raw.trim().split_once('/').ok_or_else(bad)?;
    let per_secs = match unit.trim().to_ascii_lowercase().as_str() {
      "s" | "sec" | "second" => 1,
      "m" | "min" | "minute" => 60,
      "h" | "hour" => 3600,
      "d" | "day" => 86_400,
      _ => return Err(bad()),
    };
    match count.trim().parse::<u32>() {
      Ok(count) if (1..=1_000_000).contains(&count) => Ok(Rate { count, per_secs }),
      _ => Err(bad()),
    }
  }

  /// Seconds for one token to come back.
  fn interval(self) -> f64 {
    f64::from(self.per_secs) / f64::from(self.count)
  }
}

struct Bucket {
  tokens: f64,
  at: Instant,
}

/// Buckets beyond this many are pruned of the ones that have refilled.
const PRUNE_ABOVE: usize = 10_000;

pub struct Limiter {
  rate: Option<Rate>,
  buckets: Mutex<HashMap<String, Bucket>>,
}

impl Limiter {
  pub fn new(rate: Option<Rate>) -> Self {
    Limiter {
      rate,
      buckets: Mutex::new(HashMap::new()),
    }
  }

  /// Take one creation for `who`. `Err` is how many seconds until the next
  /// one is allowed (at least 1).
  pub fn take(&self, who: &str) -> Result<(), u64> {
    self.take_at(who, Instant::now())
  }

  fn take_at(&self, who: &str, now: Instant) -> Result<(), u64> {
    let Some(rate) = self.rate else {
      return Ok(());
    };
    let full = f64::from(rate.count);
    let mut buckets = self.buckets.lock().unwrap();
    if buckets.len() > PRUNE_ABOVE {
      buckets
        .retain(|_, b| b.tokens + now.duration_since(b.at).as_secs_f64() / rate.interval() < full);
    }
    let bucket = buckets.entry(who.to_string()).or_insert(Bucket {
      tokens: full,
      at: now,
    });
    let gained = now.duration_since(bucket.at).as_secs_f64() / rate.interval();
    bucket.tokens = (bucket.tokens + gained).min(full);
    bucket.at = now;
    if bucket.tokens >= 1.0 {
      bucket.tokens -= 1.0;
      Ok(())
    } else {
      let wait = (1.0 - bucket.tokens) * rate.interval();
      // Less a hair, so rounding noise does not add a whole second.
      Err(((wait - 1e-6).ceil() as u64).max(1))
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::time::Duration;

  #[test]
  fn rates_parse_and_reject() {
    assert_eq!(
      Rate::parse("30/min"),
      Ok(Rate {
        count: 30,
        per_secs: 60
      })
    );
    assert_eq!(
      Rate::parse(" 500 / Day "),
      Ok(Rate {
        count: 500,
        per_secs: 86_400
      })
    );
    for bad in ["", "30", "0/min", "-1/min", "30/week", "x/min", "1.5/s"] {
      assert!(Rate::parse(bad).is_err(), "{bad}");
    }
  }

  #[test]
  fn a_burst_is_allowed_then_one_at_a_time_per_owner() {
    let limiter = Limiter::new(Some(Rate {
      count: 2,
      per_secs: 60,
    }));
    let start = Instant::now();
    assert_eq!(limiter.take_at("a", start), Ok(()));
    assert_eq!(limiter.take_at("a", start), Ok(()));
    assert_eq!(limiter.take_at("a", start), Err(30));
    // Someone else is not affected.
    assert_eq!(limiter.take_at("b", start), Ok(()));
    let later = start + Duration::from_secs(10);
    assert_eq!(limiter.take_at("a", later), Err(20));
    let refilled = start + Duration::from_secs(31);
    assert_eq!(limiter.take_at("a", refilled), Ok(()));
    assert!(limiter.take_at("a", refilled).is_err());
  }

  #[test]
  fn no_rate_means_no_limit() {
    let limiter = Limiter::new(None);
    for _ in 0..1000 {
      assert_eq!(limiter.take("a"), Ok(()));
    }
  }
}
