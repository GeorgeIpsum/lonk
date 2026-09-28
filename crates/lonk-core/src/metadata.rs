//! Per-link metadata (an opaque JSON object only API consumers can read)
//! and the `ref` query parameter that tells a destination which link a
//! visitor came through.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

/// Metadata size limit, in bytes of compact JSON, unless the server says otherwise.
pub const DEFAULT_MAX_METADATA_BYTES: usize = 16_384;
/// The highest limit a server may be configured with.
pub const MAX_METADATA_BYTES_CEILING: usize = 524_288;
/// How deeply metadata may nest; the top-level object is level 1.
pub const MAX_METADATA_DEPTH: usize = 16;
/// The `ref` query parameter's name unless the server or the link says otherwise.
pub const DEFAULT_REF_PARAM: &str = "lonk";

fn depth(value: &Value) -> usize {
  match value {
    Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
    Value::Object(members) => 1 + members.values().map(depth).max().unwrap_or(0),
    _ => 0,
  }
}

/// Check a link's metadata and return it as the compact JSON to store.
pub fn validate_metadata(value: &Value, max_bytes: usize) -> Result<String, String> {
  if !value.is_object() {
    return Err("metadata must be a JSON object".to_string());
  }
  let levels = depth(value);
  if levels > MAX_METADATA_DEPTH {
    return Err(format!(
      "metadata is nested too deeply ({levels} levels, max {MAX_METADATA_DEPTH})"
    ));
  }
  let compact = serde_json::to_string(value).map_err(|e| format!("metadata: {e}"))?;
  if compact.len() > max_bytes {
    return Err(format!(
      "metadata too large ({} bytes, max {max_bytes})",
      compact.len()
    ));
  }
  Ok(compact)
}

/// The `ref` member of a create request: `true` for the server's parameter
/// name, a string for a name of the caller's choosing, `false` for none.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum RefSetting {
  On(bool),
  Name(String),
}

/// A usable `ref` parameter name: 1-32 of `A-Z a-z 0-9 _ -`.
pub fn validate_ref_param(name: &str) -> Result<(), String> {
  let ok = (1..=32).contains(&name.len())
    && name
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
  if ok {
    Ok(())
  } else {
    Err(format!(
      "invalid ref parameter name {name:?}: use 1-32 letters, digits, '_' or '-'"
    ))
  }
}

/// Whether `url` already carries a query parameter called `name`.
pub fn has_query_param(url: &Url, name: &str) -> bool {
  url.query_pairs().any(|(key, _)| key == name)
}

/// `url` with `name=slug` appended to its query. The existing query is kept
/// byte for byte and any fragment stays at the end.
pub fn with_ref(url: &str, name: &str, slug: &str) -> String {
  let Ok(mut parsed) = Url::parse(url) else {
    return url.to_string();
  };
  parsed.query_pairs_mut().append_pair(name, slug);
  parsed.into()
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn metadata_must_be_an_object() {
    for bad in [json!([1]), json!("label"), json!(3), json!(true)] {
      assert!(validate_metadata(&bad, 100).is_err(), "{bad}");
    }
    assert_eq!(validate_metadata(&json!({}), 100).unwrap(), "{}");
  }

  #[test]
  fn metadata_is_stored_compact_and_measured_that_way() {
    let value: Value = serde_json::from_str("{ \"a\" :  [1, 2],\n \"b\": \"x\" }").unwrap();
    let compact = validate_metadata(&value, 100).unwrap();
    assert_eq!(compact, r#"{"a":[1,2],"b":"x"}"#);
    assert!(validate_metadata(&value, compact.len()).is_ok());
    let e = validate_metadata(&value, compact.len() - 1).unwrap_err();
    assert!(e.contains("too large"), "{e}");
  }

  #[test]
  fn metadata_depth_is_capped() {
    let nest = |levels: usize| {
      let mut v = json!(1);
      for _ in 0..levels {
        v = json!({ "k": v });
      }
      v
    };
    assert!(validate_metadata(&nest(MAX_METADATA_DEPTH), 10_000).is_ok());
    assert!(validate_metadata(&nest(MAX_METADATA_DEPTH + 1), 10_000).is_err());
    // Arrays count as levels too.
    let mut v = json!({});
    for _ in 0..MAX_METADATA_DEPTH {
      v = json!([v]);
    }
    assert!(validate_metadata(&json!({ "k": v }), 10_000).is_err());
  }

  #[test]
  fn ref_setting_reads_booleans_and_names() {
    let read = |s: &str| serde_json::from_str::<RefSetting>(s).unwrap();
    assert_eq!(read("true"), RefSetting::On(true));
    assert_eq!(read("false"), RefSetting::On(false));
    assert_eq!(read(r#""src""#), RefSetting::Name("src".into()));
    assert!(serde_json::from_str::<RefSetting>("3").is_err());
  }

  #[test]
  fn ref_param_names_are_plain() {
    for ok in ["lonk", "utm_source", "via-link", "a", &"a".repeat(32)] {
      assert!(validate_ref_param(ok).is_ok(), "{ok}");
    }
    for bad in ["", "a b", "a=b", "a&b", "é", "a#", "a%20", &"a".repeat(33)] {
      assert!(validate_ref_param(bad).is_err(), "{bad}");
    }
  }

  #[test]
  fn with_ref_appends_and_keeps_the_rest() {
    assert_eq!(
      with_ref("https://e.com/a", "lonk", "Ab3"),
      "https://e.com/a?lonk=Ab3"
    );
    assert_eq!(
      with_ref("https://e.com/a?x=1&y=a%20b+c", "lonk", "Ab3"),
      "https://e.com/a?x=1&y=a%20b+c&lonk=Ab3"
    );
    assert_eq!(
      with_ref("https://e.com/a?x=1#frag", "lonk", "Ab3"),
      "https://e.com/a?x=1&lonk=Ab3#frag"
    );
    assert_eq!(
      with_ref("https://e.com/#frag", "src", "Ab3"),
      "https://e.com/?src=Ab3#frag"
    );
  }

  #[test]
  fn has_query_param_matches_decoded_names_exactly() {
    let url = Url::parse("https://e.com/a?lonk=1&x%5F=2").unwrap();
    assert!(has_query_param(&url, "lonk"));
    assert!(has_query_param(&url, "x_"));
    assert!(!has_query_param(&url, "lon"));
    assert!(!has_query_param(
      &Url::parse("https://e.com/a").unwrap(),
      "lonk"
    ));
  }
}
