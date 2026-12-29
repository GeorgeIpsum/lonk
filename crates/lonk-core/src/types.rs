use crate::metadata::RefSetting;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct CreateLinkReq {
  pub url: String,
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
}

/// Body of `POST /api/links/<id>/pointers`.
#[derive(Serialize, Deserialize, Debug, Default, PartialEq)]
pub struct CreatePointerReq {
  /// Seconds from now until the pointer stops working. Absent: it never does.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_in: Option<u64>,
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
}

/// `GET /api/whoami`: the caller as the server sees them.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Whoami {
  pub sub: String,
  pub client: String,
  /// The lonk roles the caller holds; other roles in the token are left out.
  pub roles: Vec<String>,
}

/// `GET /api/links/<id>`: a list row plus the link's metadata.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct LinkDetail {
  #[serde(flatten)]
  pub link: LinkSummary,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub metadata: Option<Value>,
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
      headers: vec![],
      expires_in: None,
      metadata: None,
      ref_param: None,
      pointable: None,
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
      alive: false,
      http_status: None,
      error: Some("connect timeout".into()),
    })
    .unwrap();
    assert!(!json.contains("http_status"));
    assert!(json.contains("connect timeout"));
  }
}
