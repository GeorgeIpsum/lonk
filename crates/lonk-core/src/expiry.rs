//! Link expiry: how long a link may live, and how durations and expiry
//! times are written.

/// The longest a link may be asked to live: ten years.
pub const MAX_EXPIRES_IN_SECS: u64 = 10 * 365 * 86_400;

/// Check an `expires_in` from a create request.
pub fn validate_expires_in(secs: u64) -> Result<(), String> {
  if secs == 0 {
    return Err("expires_in must be at least 1 second".into());
  }
  if secs > MAX_EXPIRES_IN_SECS {
    return Err(format!(
      "expires_in is too long (max {MAX_EXPIRES_IN_SECS} seconds, ten years)"
    ));
  }
  Ok(())
}

/// Parse a duration such as `90s`, `30m`, `12h`, `7d` or `2w` into seconds.
/// A unit is required: a bare number would be a guess.
pub fn parse_duration(input: &str) -> Result<u64, String> {
  let bad =
    || format!("invalid duration '{input}': use a number and a unit, e.g. 30m, 12h, 7d, 2w");
  let text = input.trim();
  let unit = text.chars().last().ok_or_else(bad)?;
  let per = match unit.to_ascii_lowercase() {
    's' => 1,
    'm' => 60,
    'h' => 3_600,
    'd' => 86_400,
    'w' => 7 * 86_400,
    _ => return Err(bad()),
  };
  let digits = &text[..text.len() - unit.len_utf8()];
  if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
    return Err(bad());
  }
  let secs = digits
    .parse::<u64>()
    .ok()
    .and_then(|n| n.checked_mul(per))
    .ok_or_else(bad)?;
  validate_expires_in(secs).map_err(|_| {
    if secs == 0 {
      format!("invalid duration '{input}': must be more than zero")
    } else {
      format!("invalid duration '{input}': the longest allowed is ten years")
    }
  })?;
  Ok(secs)
}

/// Unix seconds as UTC `YYYY-MM-DD HH:MM:SS`, the form `created_at` uses.
pub fn format_utc(unix: i64) -> String {
  let days = unix.div_euclid(86_400);
  let secs = unix.rem_euclid(86_400);
  // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z.rem_euclid(146_097);
  let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let day = doy - (153 * mp + 2) / 5 + 1;
  let month = if mp < 10 { mp + 3 } else { mp - 9 };
  let year = yoe + era * 400 + i64::from(month <= 2);
  format!(
    "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
    secs / 3_600,
    secs % 3_600 / 60,
    secs % 60
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn parses_each_unit() {
    assert_eq!(parse_duration("90s"), Ok(90));
    assert_eq!(parse_duration("30m"), Ok(1_800));
    assert_eq!(parse_duration("12h"), Ok(43_200));
    assert_eq!(parse_duration("7d"), Ok(604_800));
    assert_eq!(parse_duration("2w"), Ok(1_209_600));
    assert_eq!(parse_duration(" 1D "), Ok(86_400));
  }

  #[test]
  fn rejects_what_it_cannot_read_exactly() {
    for bad in [
      "", "7", "d", "-1d", "1.5h", "7 d", "1mo", "7days", "+7d", "٧d",
    ] {
      assert!(parse_duration(bad).is_err(), "{bad:?} was accepted");
    }
    assert!(parse_duration("0d").unwrap_err().contains("more than zero"));
    assert!(parse_duration("11w").is_ok());
    assert!(parse_duration("3651d").unwrap_err().contains("ten years"));
    assert!(parse_duration("99999999999999999999w").is_err());
  }

  #[test]
  fn expires_in_bounds() {
    assert!(validate_expires_in(0).is_err());
    assert!(validate_expires_in(1).is_ok());
    assert!(validate_expires_in(MAX_EXPIRES_IN_SECS).is_ok());
    assert!(validate_expires_in(MAX_EXPIRES_IN_SECS + 1).is_err());
  }

  #[test]
  fn formats_utc_like_sqlite() {
    assert_eq!(format_utc(0), "1970-01-01 00:00:00");
    assert_eq!(format_utc(951_782_399), "2000-02-28 23:59:59");
    assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00");
    assert_eq!(format_utc(1_798_329_600), "2026-12-27 00:00:00");
    assert_eq!(format_utc(4_102_444_799), "2099-12-31 23:59:59");
  }
}
