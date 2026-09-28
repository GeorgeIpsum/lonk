//! TLS client certificates as a trusted reverse proxy forwards them.
//!
//! `lonkd` does not terminate TLS for this: the proxy verifies the client's
//! certificate against its CA and passes the certificate on in a header.
//! Nothing here validates a chain; it only recovers the certificate's bytes
//! so their hash can be compared with the token's `cnf["x5t#S256"]`.

use crate::dpop::sha256_b64url;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;

/// RFC 8705 `x5t#S256`: base64url SHA-256 of the DER certificate.
pub fn thumbprint(der: &[u8]) -> String {
  sha256_b64url(der)
}

fn percent_decode(input: &str) -> Option<Vec<u8>> {
  let bytes = input.as_bytes();
  let mut out = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    if bytes[i] == b'%' {
      let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
      out.push(u8::from_str_radix(hex, 16).ok()?);
      i += 3;
    } else {
      out.push(bytes[i]);
      i += 1;
    }
  }
  Some(out)
}

fn base64_any(text: &str) -> Option<Vec<u8>> {
  let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
  [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD]
    .iter()
    .find_map(|engine| engine.decode(&compact).ok())
}

/// The leaf certificate's DER from a forwarded-certificate header value.
///
/// Accepts what the common proxies emit:
/// - base64 DER (Caddy's `certificate_der_base64`, HAProxy's `ssl_c_der,base64`),
/// - an RFC 9440 `Client-Cert` byte sequence (`:base64:`),
/// - PEM, URL-encoded (nginx's `$ssl_client_escaped_cert`) or with its line
///   breaks turned into spaces (Apache).
///
/// `None` for an empty or unrecognisable value.
pub fn from_header(value: &str) -> Option<Vec<u8>> {
  let mut text = value.trim().to_string();
  if text.contains('%') {
    text = String::from_utf8(percent_decode(&text)?).ok()?;
  }
  const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
  const END: &str = "-----END CERTIFICATE-----";
  let body = match text.find(BEGIN) {
    Some(start) => {
      let rest = &text[start + BEGIN.len()..];
      // Only the first certificate: the leaf.
      &rest[..rest.find(END)?]
    }
    None => text.trim_matches(':'),
  };
  // DER certificates are an ASN.1 SEQUENCE; reject anything else outright.
  base64_any(body).filter(|der| der.first() == Some(&0x30) && der.len() > 4)
}

#[cfg(test)]
mod tests {
  use super::*;

  const DER: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 0xfb, 0xff, 0xfe, 0x00, 0x10, 0x20];

  fn pem(der: &[u8]) -> String {
    format!(
      "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
      STANDARD.encode(der)
    )
  }

  #[test]
  fn reads_base64_der_as_caddy_and_haproxy_send_it() {
    assert_eq!(from_header(&STANDARD.encode(DER)).as_deref(), Some(DER));
    assert_eq!(
      from_header(&format!("  {}  ", STANDARD_NO_PAD.encode(DER))).as_deref(),
      Some(DER)
    );
  }

  #[test]
  fn reads_rfc9440_byte_sequence() {
    assert_eq!(
      from_header(&format!(":{}:", STANDARD.encode(DER))).as_deref(),
      Some(DER)
    );
  }

  #[test]
  fn reads_url_encoded_pem_as_nginx_sends_it() {
    let escaped: String = pem(DER)
      .bytes()
      .map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' => (b as char).to_string(),
        other => format!("%{other:02X}"),
      })
      .collect();
    assert!(escaped.contains("%0A") && escaped.contains("%20"));
    assert_eq!(from_header(&escaped).as_deref(), Some(DER));
  }

  #[test]
  fn reads_pem_with_spaces_for_newlines_and_takes_only_the_leaf() {
    let chain = format!("{}{}", pem(DER), pem(&[0x30, 0x03, 1, 2, 3, 4, 5])).replace('\n', " ");
    assert_eq!(from_header(&chain).as_deref(), Some(DER));
  }

  #[test]
  fn rejects_empty_and_garbage() {
    for junk in [
      "",
      "   ",
      "not base64 !!!",
      "-----BEGIN CERTIFICATE-----AAAA",
      "%ZZ",
      "%",
    ] {
      assert_eq!(from_header(junk), None, "{junk:?}");
    }
    // Valid base64 of something that is not a DER SEQUENCE.
    assert_eq!(from_header(&STANDARD.encode(b"hello world")), None);
  }

  #[test]
  fn thumbprint_is_base64url_sha256_of_the_der() {
    assert_eq!(thumbprint(DER), sha256_b64url(DER));
    assert_eq!(thumbprint(DER).len(), 43);
    assert_ne!(thumbprint(DER), thumbprint(&DER[..DER.len() - 1]));
  }
}
