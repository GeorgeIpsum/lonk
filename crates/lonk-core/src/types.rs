use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct CreateLinkReq {
  pub url: String,
  #[serde(default)]
  pub headers: Vec<(String, String)>,
  /// Seconds from now until the link stops working. Absent: it never does.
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
    };
    let json = serde_json::to_string(&row).unwrap();
    assert!(!json.contains("owner"));
    assert!(!json.contains("expire"));
    assert_eq!(serde_json::from_str::<LinkSummary>(&json).unwrap(), row);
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
