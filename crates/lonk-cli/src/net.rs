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

/// `ca`: an extra CA to trust besides the public ones. `client`: certificate
/// and key files to present when the server asks for a client certificate.
pub fn agent(ca: Option<&str>, client: Option<(&str, &str)>) -> Result<ureq::Agent, String> {
  let builder = ureq::AgentBuilder::new().timeout(TIMEOUT);
  if ca.is_none() && client.is_none() {
    return Ok(builder.build());
  }
  let mut roots = rustls::RootCertStore::empty();
  roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
  if let Some(path) = ca {
    for cert in read_certs(path)? {
      roots
        .add(cert)
        .map_err(|e| format!("{path} is not a usable CA certificate: {e}"))?;
    }
  }
  let config =
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
      .with_safe_default_protocol_versions()
      .map_err(|e| e.to_string())?
      .with_root_certificates(roots);
  let config = match client {
    Some((cert, key)) => config
      .with_client_auth_cert(read_certs(cert)?, read_key(key)?)
      .map_err(|e| format!("{cert} and {key} cannot be used together: {e}"))?,
    None => config.with_no_client_auth(),
  };
  Ok(builder.tls_config(Arc::new(config)).build())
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
}
