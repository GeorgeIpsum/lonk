use crate::metadata::RefSetting;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The largest value either pointer limit can take.
pub const MAX_POINTER_LIMIT: u16 = u16::MAX;

/// A pointer limit as a request states it: a number, or JSON `null` for
/// "no limit". (Leaving the field out is a third thing: the server's
/// default.) The number is checked by `validate_pointer_limit`, not here,
/// so that an out-of-range value gets a message that says so.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(untagged)]
pub enum PointerLimit {
  Max(i64),
  Unlimited,
}

/// A limit from 1 to `MAX_POINTER_LIMIT`.
pub fn validate_pointer_limit(field: &str, n: i64) -> Result<u16, String> {
  match u16::try_from(n) {
    Ok(n) if n >= 1 => Ok(n),
    _ => Err(format!(
      "{field} must be a whole number from 1 to {MAX_POINTER_LIMIT}, or null for no limit \
       (got {n})"
    )),
  }
}

// Keeps an explicit `null` apart from an absent field: `Option` alone
// would read both as `None`.
fn present<'de, D, T>(de: D) -> Result<Option<T>, D::Error>
where
  D: Deserializer<'de>,
  T: Deserialize<'de>,
{
  T::deserialize(de).map(Some)
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct CreateLinkReq {
  pub url: String,
  /// The slug to give the link, in place of a generated one. Whether the
  /// caller may choose is up to the server.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub slug: Option<String>,
  #[serde(default)]
  pub headers: Vec<(String, String)>,
  /// Seconds from now until the link stops working. Absent: it never does.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_in: Option<u64>,
  /// An opaque JSON object, returned only by `GET /api/links/<id>`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub metadata: Option<Value>,
  /// Append the link's slug to the destination as a query parameter.
  #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
  pub ref_param: Option<RefSetting>,
  /// Whether an admin may later create a pointer to this link. Absent: the
  /// server's default. Fixed at creation.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pointable: Option<bool>,
  /// The most pointers to this link that may be live at once. `null`: no
  /// limit. Absent: the server's default. Fixed at creation.
  #[serde(
    default,
    deserialize_with = "present",
    skip_serializing_if = "Option::is_none"
  )]
  pub max_live_pointers: Option<PointerLimit>,
  /// The most pointers to this link that may ever be made, live or not.
  /// `null`: no limit. Absent: the server's default. Fixed at creation.
  #[serde(
    default,
    deserialize_with = "present",
    skip_serializing_if = "Option::is_none"
  )]
  pub max_total_pointers: Option<PointerLimit>,
}

/// Body of `POST /api/links/bulk`.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct BulkCreateReq {
  pub links: Vec<CreateLinkReq>,
}

/// What became of one link of a bulk request.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(untagged)]
pub enum BulkResult {
  /// Created: the same object `POST /api/links` returns.
  Made(Box<LinkResp>),
  /// Not created: the status and message `POST /api/links` would have
  /// answered with.
  Refused { status: u16, error: String },
}

/// Body of `POST /api/links/<id>/pointers`.
#[derive(Serialize, Deserialize, Debug, Default, PartialEq)]
pub struct CreatePointerReq {
  /// Seconds from now until the pointer stops working. Absent: it never does.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_in: Option<u64>,
  /// The slug to give the pointer, in place of a generated one.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub slug: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct LinkResp {
  pub id: String,
  pub url: String,
  pub short_url: String,
  pub qr_url: String,
  // default keeps a newer CLI compatible with pre-headers lonkd responses
  #[serde(default)]
  pub headers: Vec<(String, String)>,
  /// UTC, `YYYY-MM-DD HH:MM:SS`. Absent on a link that never expires, and
  /// from a server too old to know about expiry.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_at: Option<String>,
  /// The metadata as stored. Absent if none was sent, and from a server
  /// too old to know about metadata.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub metadata: Option<Value>,
  /// Name of the query parameter that carries the slug to the destination.
  #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
  pub ref_param: Option<String>,
  /// An admin may create pointers to this link.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub pointable: bool,
  /// This link is a pointer: a copy of the link with this slug, made by an
  /// admin. The original may since have expired or been deleted.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub points_to: Option<String>,
  /// The most pointers to this link's original that may be live at once.
  /// Absent: no limit.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_live_pointers: Option<u16>,
  /// The most pointers to this link's original that may ever be made.
  /// Absent: no limit.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_total_pointers: Option<u16>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct ValidResp {
  pub valid: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct StatusResp {
  pub id: String,
  pub url: String,
  /// The link is switched off: the destination was still checked, but the
  /// short link does not lead there.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub disabled: bool,
  pub alive: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub http_status: Option<u16>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub error: Option<String>,
}

/// One row of `GET /api/links`.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct LinkSummary {
  pub id: String,
  pub url: String,
  /// UTC, `YYYY-MM-DD HH:MM:SS`.
  pub created_at: String,
  #[serde(default)]
  pub headers: Vec<(String, String)>,
  /// Issuer subject of the creator; absent on links made before auth was on.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub owner_sub: Option<String>,
  /// OAuth client the creator used.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub owner_client: Option<String>,
  /// UTC, `YYYY-MM-DD HH:MM:SS`. Absent on a link that never expires.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_at: Option<String>,
  /// The link has passed `expires_at` and no longer redirects.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub expired: bool,
  /// Name of the query parameter that carries the slug to the destination.
  #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
  pub ref_param: Option<String>,
  /// An admin may create pointers to this link.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub pointable: bool,
  /// This link is a pointer: a copy of the link with this slug, made by an
  /// admin. The original may since have expired or been deleted.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub points_to: Option<String>,
  /// The most pointers to this link's original that may be live at once.
  /// Absent: no limit.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_live_pointers: Option<u16>,
  /// The most pointers to this link's original that may ever be made.
  /// Absent: no limit.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_total_pointers: Option<u16>,
  /// How often the link has been followed. Sent to the link's owner and to
  /// admins; absent for anyone else, and from a server too old to count.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub visits: Option<VisitCounts>,
  /// The link has been switched off by its owner or an admin: it no longer
  /// redirects, but is kept and can be switched back on.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub disabled: bool,
}

/// How often a link has been followed. A visit is a `GET` of the short
/// link that redirected; nothing about the visitor is recorded.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct VisitCounts {
  pub count: u64,
  /// UTC, `YYYY-MM-DD HH:MM:SS`. Absent if never followed.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub last: Option<String>,
  /// Visits to the link's original and all its pointers together. Sent to
  /// admins only, on lookup of a link that allows pointers.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub family: Option<u64>,
}

/// One row of `GET /api/audit`: a change, and who made it.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct AuditEntry {
  /// Increases with time; pass the last one seen as `before` for the next page.
  pub id: i64,
  /// UTC, `YYYY-MM-DD HH:MM:SS`.
  pub at: String,
  pub actor_sub: String,
  pub actor_client: String,
  /// `link.create`, `link.delete`, `link.disable`, `link.enable`,
  /// `pointer.create`, `link.purge`, `links.export` or `links.import`.
  pub action: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub link_id: Option<String>,
  /// A few facts about the change, e.g. `{"points_to": "…"}`, or
  /// `{"owner": "…"}` when the actor changed someone else's link.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub detail: Option<Value>,
}

/// `GET /api/whoami`: the caller as the server sees them.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Whoami {
  pub sub: String,
  pub client: String,
  /// The lonk roles the caller holds; other roles in the token are left out.
  pub roles: Vec<String>,
  /// The caller may choose the slug of a link they create.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub custom_slugs: bool,
  /// How many links the caller may have, if the server limits that for them.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub quota: Option<Quota>,
}

/// A caller's unexpired links against the most they may have.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Quota {
  pub used: u64,
  pub max: u32,
}

/// `GET /api/links/<id>`: a list row plus the link's metadata.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct LinkDetail {
  #[serde(flatten)]
  pub link: LinkSummary,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub metadata: Option<Value>,
  /// How many pointers the link's original has. Sent to admins only, and
  /// only for a link that allows pointers.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pointers: Option<PointerCounts>,
}

/// Pointers to one original, counting pointers made from its pointers.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct PointerCounts {
  /// Existing and not expired.
  pub live: u64,
  /// Ever made, including expired and deleted ones.
  pub total: u64,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn link_summary_omits_absent_owner() {
    let row = LinkSummary {
      id: "Ab3dEf9".into(),
      url: "https://e.com/".into(),
      created_at: "2026-01-02 03:04:05".into(),
      headers: vec![],
      owner_sub: None,
      owner_client: None,
      expires_at: None,
      expired: false,
      ref_param: None,
      pointable: false,
      points_to: None,
      max_live_pointers: None,
      max_total_pointers: None,
      visits: None,
      disabled: false,
    };
    let json = serde_json::to_string(&row).unwrap();
    assert!(!json.contains("owner"));
    assert!(!json.contains("expire"));
    assert!(!json.contains("ref"));
    assert!(!json.contains("point"));
    assert_eq!(serde_json::from_str::<LinkSummary>(&json).unwrap(), row);
  }

  #[test]
  fn link_detail_is_a_flat_object() {
    let detail: LinkDetail = serde_json::from_str(
      r#"{"id":"Ab3dEf9","url":"https://e.com/","created_at":"2026-01-02 03:04:05",
          "ref":"lonk","metadata":{"order":7}}"#,
    )
    .unwrap();
    assert_eq!(detail.link.ref_param.as_deref(), Some("lonk"));
    assert_eq!(detail.metadata, Some(serde_json::json!({"order": 7})));
    let json = serde_json::to_value(&detail).unwrap();
    assert_eq!(json["id"], "Ab3dEf9");
    assert_eq!(json["metadata"]["order"], 7);
    assert!(json.get("link").is_none());
  }

  #[test]
  fn create_req_carries_metadata_and_ref_only_when_set() {
    let req: CreateLinkReq =
      serde_json::from_str(r#"{"url":"https://e.com/x","metadata":{"a":1},"ref":true}"#).unwrap();
    assert_eq!(req.metadata, Some(serde_json::json!({"a": 1})));
    assert_eq!(req.ref_param, Some(RefSetting::On(true)));
    let plain: CreateLinkReq = serde_json::from_str(r#"{"url":"https://e.com/x"}"#).unwrap();
    let json = serde_json::to_string(&plain).unwrap();
    assert!(
      !json.contains("metadata") && !json.contains("ref"),
      "{json}"
    );
  }

  #[test]
  fn a_pointer_limit_is_a_number_null_or_absent() {
    let req = |json: &str| serde_json::from_str::<CreateLinkReq>(json).unwrap();
    let absent = req(r#"{"url":"https://e.com/x"}"#);
    assert_eq!(absent.max_live_pointers, None);
    assert_eq!(absent.max_total_pointers, None);
    let set = req(r#"{"url":"https://e.com/x","max_live_pointers":3,"max_total_pointers":null}"#);
    assert_eq!(set.max_live_pointers, Some(PointerLimit::Max(3)));
    assert_eq!(set.max_total_pointers, Some(PointerLimit::Unlimited));
    // All three states survive a round trip.
    let json = serde_json::to_string(&set).unwrap();
    assert!(json.contains(r#""max_total_pointers":null"#), "{json}");
    assert_eq!(req(&json), set);
    assert!(!serde_json::to_string(&absent).unwrap().contains("pointers"));
    // Not a whole number: refused as malformed.
    for bad in ["1.5", "\"3\"", "true"] {
      let json = format!(r#"{{"url":"https://e.com/x","max_live_pointers":{bad}}}"#);
      assert!(
        serde_json::from_str::<CreateLinkReq>(&json).is_err(),
        "{bad}"
      );
    }
  }

  #[test]
  fn pointer_limits_run_from_1_to_65535() {
    assert_eq!(validate_pointer_limit("max_live_pointers", 1), Ok(1));
    assert_eq!(
      validate_pointer_limit("max_live_pointers", 65535),
      Ok(65535)
    );
    for bad in [0, -1, 65536, i64::MAX] {
      let e = validate_pointer_limit("max_live_pointers", bad).unwrap_err();
      assert!(
        e.contains("max_live_pointers") && e.contains("65535"),
        "{e}"
      );
    }
  }

  #[test]
  fn valid_resp_omits_error_key_when_none() {
    let json = serde_json::to_string(&ValidResp {
      valid: true,
      error: None,
    })
    .unwrap();
    assert_eq!(json, r#"{"valid":true}"#);
  }

  #[test]
  fn link_resp_roundtrip() {
    let resp = LinkResp {
      id: "Ab3dEf9".into(),
      url: "https://example.com/x".into(),
      short_url: "/Ab3dEf9".into(),
      qr_url: "/Ab3dEf9/qr".into(),
      headers: vec![("X-A".into(), "1".into())],
      expires_at: Some("2027-01-02 03:04:05".into()),
      metadata: Some(serde_json::json!({"k": [1, 2]})),
      ref_param: Some("lonk".into()),
      pointable: true,
      points_to: Some("Zz9yXw8".into()),
      max_live_pointers: Some(2),
      max_total_pointers: Some(65535),
    };
    let json = serde_json::to_string(&resp).unwrap();
    assert_eq!(serde_json::from_str::<LinkResp>(&json).unwrap(), resp);
  }

  #[test]
  fn link_resp_headers_default_when_absent() {
    // a pre-headers lonkd omits the headers key entirely
    let resp: LinkResp = serde_json::from_str(
      r#"{"id":"Ab3dEf9","url":"https://e.com/x","short_url":"/Ab3dEf9","qr_url":"/Ab3dEf9/qr"}"#,
    )
    .unwrap();
    assert_eq!(resp.headers, vec![]);
    assert_eq!(resp.expires_at, None);
  }

  #[test]
  fn create_req_omits_expiry_unless_asked() {
    let never = CreateLinkReq {
      url: "https://e.com/x".into(),
      slug: None,
      headers: vec![],
      expires_in: None,
      metadata: None,
      ref_param: None,
      pointable: None,
      max_live_pointers: None,
      max_total_pointers: None,
    };
    assert!(!serde_json::to_string(&never)
      .unwrap()
      .contains("expires_in"));
    let req: CreateLinkReq =
      serde_json::from_str(r#"{"url":"https://e.com/x","expires_in":3600}"#).unwrap();
    assert_eq!(req.expires_in, Some(3600));
  }

  #[test]
  fn create_req_headers_default_to_empty() {
    let req: CreateLinkReq = serde_json::from_str(r#"{"url":"https://example.com/x"}"#).unwrap();
    assert_eq!(req.headers, vec![]);
    let req: CreateLinkReq =
      serde_json::from_str(r#"{"url":"https://e.com/x","headers":[["Set-Cookie","a=1"]]}"#)
        .unwrap();
    assert_eq!(
      req.headers,
      vec![("Set-Cookie".to_string(), "a=1".to_string())]
    );
  }

  #[test]
  fn status_resp_omits_absent_fields() {
    let json = serde_json::to_string(&StatusResp {
      id: "a".into(),
      url: "https://e.com/".into(),
      disabled: false,
      alive: false,
      http_status: None,
      error: Some("connect timeout".into()),
    })
    .unwrap();
    assert!(!json.contains("http_status"));
    assert!(json.contains("connect timeout"));
  }
}
