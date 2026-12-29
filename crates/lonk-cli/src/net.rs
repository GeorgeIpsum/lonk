//! The HTTP agent for a profile: default trust, or a private CA and/or a TLS
//! client certificate.

use std::sync::Arc;
use std::time::Duration;

// Long enough for a `status` probe, which the server may spend a while on.
const TIMEOUT: Duration = Duration::from_secs(30);

fn read_certs(path: &str) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
  let file = std::fs::File::open(path).map_err(|e| format!("cannot read {path}: {e}"))?;
  let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::BufReader::new(file))
    .collect::<Result<_, _>>()
    .map_err(|e| format!("{path} is not valid PEM: {e}"))?;
  if certs.is_empty() {
    return Err(format!("{path} contains no PEM certificate"));
  }
  Ok(certs)
}

fn read_key(path: &str) -> Result<rustls::pki_types::PrivateKeyDer<'static>, String> {
  let file = std::fs::File::open(path).map_err(|e| format!("cannot read {path}: {e}"))?;
  rustls_pemfile::private_key(&mut std::io::BufReader::new(file))
    .map_err(|e| format!("{path} is not valid PEM: {e}"))?
    .ok_or_else(|| format!("{path} contains no PEM private key"))
}

/// The TLS provider ureq 2 used. rustls now steers new code to aws-lc-rs,
/// which needs a C toolchain to build; ring keeps the build as it was.
#[allow(deprecated)]
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
  Arc::new(rustls::crypto::ring::default_provider())
}

/// `ca`: an extra CA to trust besides the public ones. `client`: certificate
/// and key files to present when the server asks for a client certificate.
///
/// A 4xx or 5xx answer from this agent is a response, not an error: go
/// through [`send`], which sorts the two apart and keeps the answer.
pub fn agent(ca: Option<&str>, client: Option<(&str, &str)>) -> Result<ureq::Agent, String> {
  use ureq::tls::{Certificate, ClientCert, PrivateKey, RootCerts, TlsConfig};
  let mut tls = TlsConfig::builder().unversioned_rustls_crypto_provider(tls_provider());
  if let Some(path) = ca {
    // The public roots and this one. A certificate that is not a usable
    // CA is refused here, by name, and not left to fail a handshake later.
    let mut roots: Vec<Certificate<'static>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS
      .iter()
      .map(|der| Certificate::from_der(der.as_ref()).to_owned())
      .collect();
    let mut check = rustls::RootCertStore::empty();
    for cert in read_certs(path)? {
      check
        .add(cert.clone())
        .map_err(|e| format!("{path} is not a usable CA certificate: {e}"))?;
      roots.push(Certificate::from_der(cert.as_ref()).to_owned());
    }
    tls = tls.root_certs(RootCerts::new_with_certs(&roots));
  }
  if let Some((cert, key)) = client {
    let chain: Vec<Certificate<'static>> = read_certs(cert)?
      .iter()
      .map(|der| Certificate::from_der(der.as_ref()).to_owned())
      .collect();
    let key_der = read_key(key)?;
    // The same check rustls makes when it is handed the pair.
    tls_provider()
      .key_provider
      .load_private_key(key_der.clone_key())
      .map_err(|e| format!("{cert} and {key} cannot be used together: {e}"))?;
    let pem = std::fs::read(key).map_err(|e| format!("cannot read {key}: {e}"))?;
    let key = PrivateKey::from_pem(&pem)
      .map_err(|e| format!("{key} is not valid PEM: {e}"))?
      .to_owned();
    tls = tls.client_cert(Some(ClientCert::new_with_certs(&chain, key)));
  }
  Ok(
    ureq::Agent::config_builder()
      .timeout_global(Some(TIMEOUT))
      .http_status_as_error(false)
      .tls_config(tls.build())
      .build()
      .into(),
  )
}

/// An answer from a server, whatever its status.
pub struct Response(ureq::http::Response<ureq::Body>);

impl Response {
  pub fn header(&self, name: &str) -> Option<&str> {
    self.0.headers().get(name).and_then(|v| v.to_str().ok())
  }

  pub fn into_json<T: serde::de::DeserializeOwned>(mut self) -> Result<T, String> {
    self.0.body_mut().read_json().map_err(|e| e.to_string())
  }
}

/// Why a request did not end in a 2xx or 3xx answer.
pub enum Error {
  /// The server answered with this 4xx or 5xx status.
  Status(u16, Box<Response>),
  /// No answer: the reason, in words.
  Transport(String),
}

impl std::fmt::Display for Error {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Error::Status(code, _) => write!(f, "status code {code}"),
      Error::Transport(why) => f.write_str(why),
    }
  }
}

/// What goes in a request's body.
pub enum Payload<'a> {
  None,
  Json(&'a serde_json::Value),
  Form(&'a [(&'a str, &'a str)]),
}

/// One request. `Ok` only for an answer below 400.
pub fn send(
  agent: &ureq::Agent,
  method: &str,
  url: &str,
  headers: &[(&str, String)],
  payload: Payload<'_>,
) -> Result<Response, Error> {
  let transport = |e: &dyn std::fmt::Display| Error::Transport(e.to_string());
  let mut request = ureq::http::Request::builder().method(method).uri(url);
  for (name, value) in headers {
    request = request.header(*name, value);
  }
  let result = match payload {
    Payload::None => agent.run(request.body(()).map_err(|e| transport(&e))?),
    Payload::Json(json) => agent.run(
      request
        .header("Content-Type", "application/json")
        .body(json.to_string())
        .map_err(|e| transport(&e))?,
    ),
    Payload::Form(fields) => agent.run(
      request
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(
          ::url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter())
            .finish(),
        )
        .map_err(|e| transport(&e))?,
    ),
  };
  let response = result.map_err(|e| transport(&e))?;
  match response.status().as_u16() {
    code if code >= 400 => Err(Error::Status(code, Box::new(Response(response)))),
    _ => Ok(Response(response)),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn file(dir: &tempfile::TempDir, name: &str, contents: &str) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, contents).unwrap();
    path.to_str().unwrap().to_string()
  }

  #[test]
  fn default_agent_needs_no_files() {
    assert!(agent(None, None).is_ok());
  }

  #[test]
  fn missing_and_empty_files_are_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope.pem");
    let missing = missing.to_str().unwrap();
    assert!(agent(Some(missing), None).unwrap_err().contains("nope.pem"));

    let empty = file(&dir, "empty.pem", "not a certificate\n");
    let err = agent(Some(&empty), None).unwrap_err();
    assert!(err.contains("no PEM certificate"), "{err}");
    let err = agent(None, Some((&empty, &empty))).unwrap_err();
    assert!(err.contains("no PEM certificate"), "{err}");
  }

  #[test]
  fn garbage_inside_pem_armor_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let bad = file(
      &dir,
      "bad.pem",
      "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    );
    assert!(agent(Some(&bad), None).is_err());
  }

  /// A CA, and a certificate it signed for `name`: (CA PEM, cert PEM, key PEM).
  fn issue(ca: &(rcgen::Certificate, rcgen::KeyPair), name: &str) -> (String, String) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec![name.to_string()])
      .unwrap()
      .signed_by(&key, &ca.0, &ca.1)
      .unwrap();
    (cert.pem(), key.serialize_pem())
  }

  fn authority() -> (rcgen::Certificate, rcgen::KeyPair) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    (params.self_signed(&key).unwrap(), key)
  }

  /// An HTTPS server on a free port that answers every request `200`, and
  /// only completes a handshake with a client certificate from `ca`.
  fn tls_server(ca: &(rcgen::Certificate, rcgen::KeyPair), dir: &tempfile::TempDir) -> String {
    let provider = tls_provider();
    let (cert, key) = issue(ca, "127.0.0.1");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.0.der().clone()).unwrap();
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
      Arc::new(roots),
      provider.clone(),
    )
    .build()
    .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
      .with_safe_default_protocol_versions()
      .unwrap()
      .with_client_cert_verifier(verifier)
      .with_single_cert(
        read_certs(&file(dir, "server.pem", &cert)).unwrap(),
        read_key(&file(dir, "server.key", &key)).unwrap(),
      )
      .unwrap();
    let config = Arc::new(config);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
      use std::io::{Read, Write};
      for tcp in listener.incoming().flatten() {
        let Ok(conn) = rustls::ServerConnection::new(config.clone()) else {
          continue;
        };
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        // A refused handshake ends the read with an error: next caller.
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
          match tls.read(&mut buf) {
            Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
            _ => break,
          }
        }
        let _ =
          tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        tls.conn.send_close_notify();
        let _ = tls.flush();
      }
    });
    url
  }

  #[test]
  fn a_private_ca_and_a_client_certificate_are_both_used() {
    let dir = tempfile::tempdir().unwrap();
    let ca = authority();
    let url = tls_server(&ca, &dir);
    let ca_file = file(&dir, "ca.pem", &ca.0.pem());
    let (cert, key) = issue(&ca, "a-machine");
    let (cert, key) = (
      file(&dir, "client.pem", &cert),
      file(&dir, "client.key", &key),
    );
    let get = |agent: ureq::Agent| send(&agent, "GET", &url, &[], Payload::None);

    // Trusting the CA and presenting the certificate: an answer.
    let both = agent(Some(&ca_file), Some((&cert, &key))).unwrap();
    assert!(get(both).is_ok());

    // Without the CA the server is a stranger.
    let Err(Error::Transport(why)) = get(agent(None, Some((&cert, &key))).unwrap()) else {
      panic!("an unknown issuer was trusted");
    };
    assert!(
      why.to_lowercase().contains("unknownissuer") || why.contains("certificate"),
      "{why}"
    );

    // Without a client certificate the server ends the handshake.
    assert!(get(agent(Some(&ca_file), None).unwrap()).is_err());

    // A certificate from somebody else's CA is no better.
    let other = authority();
    let (cert, key) = issue(&other, "an-impostor");
    let (cert, key) = (
      file(&dir, "other.pem", &cert),
      file(&dir, "other.key", &key),
    );
    assert!(get(agent(Some(&ca_file), Some((&cert, &key))).unwrap()).is_err());
  }
}
