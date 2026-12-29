//! The outgoing HTTP client, set up one way for everything the server
//! fetches: issuer keys, destination checks and webhooks.

use std::sync::Arc;
use std::time::Duration;

/// The TLS provider ureq 2 used. rustls now steers new code to aws-lc-rs,
/// which needs a C toolchain to build; ring keeps the build as it was.
#[allow(deprecated)]
pub fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
  Arc::new(rustls::crypto::ring::default_provider())
}

/// An agent that gives up after `timeout` overall and follows at most
/// `redirects` redirects (none, and the redirect itself is the answer, when
/// that is 0). With `status_errors` off, a 4xx or 5xx answer is a response
/// like any other and only a failure to get an answer is an error.
pub fn agent(timeout: Duration, redirects: u32, status_errors: bool) -> ureq::Agent {
  let tls = ureq::tls::TlsConfig::builder()
    .unversioned_rustls_crypto_provider(tls_provider())
    .build();
  ureq::Agent::config_builder()
    .timeout_global(Some(timeout))
    .max_redirects(redirects)
    .http_status_as_error(status_errors)
    .tls_config(tls)
    .build()
    .into()
}
