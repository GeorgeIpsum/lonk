//! `lonk` against a real `lonkd` with auth on. A small in-process HTTP server
//! plays the token issuer: it publishes a key set and answers the token
//! endpoint with tokens bound to whatever key the CLI proved possession of,
//! so `lonkd` verifies the CLI's real proofs end to end.

use lonkd_auth::dpop::jwk_thumbprint;
use lonkd_auth::testing::{access_token, jwks, token_claims, TestKey};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PORT_AUTH: u16 = 8921;
const PORT_OPEN: u16 = 8922;
const PORT_PEOPLE: u16 = 8924;
const PORT_EXPIRY: u16 = 8925;
const PORT_METADATA: u16 = 8926;
const PORT_POINTERS: u16 = 8927;
const PORT_LIMITS: u16 = 8928;
const PORT_MORE: u16 = 8929;
const PORT_SMALL_BULK: u16 = 8930;

struct ServerGuard(Child);

impl Drop for ServerGuard {
  fn drop(&mut self) {
    let _ = self.0.kill();
    let _ = self.0.wait();
  }
}

fn lonkd_bin() -> std::path::PathBuf {
  // The workspace's binaries are in the profile directory (target/debug/).
  // Where the test executable sits below it depends on the cargo version,
  // so walk up from it until lonkd turns up.
  let exe = std::env::current_exe().expect("test exe path");
  let name = format!("lonkd{}", std::env::consts::EXE_SUFFIX);
  exe
    .ancestors()
    .skip(1)
    .map(|dir| dir.join(&name))
    .find(|bin| bin.is_file())
    .unwrap_or_else(|| {
      panic!(
        "no lonkd binary above {} - run: cargo test --workspace (or cargo build -p lonkd)",
        exe.display()
      )
    })
}

fn start_lonkd(dbdir: &std::path::Path, port: u16, issuer: Option<&str>) -> ServerGuard {
  start_lonkd_with(dbdir, port, issuer, &[])
}

fn start_lonkd_with(
  dbdir: &std::path::Path,
  port: u16,
  issuer: Option<&str>,
  env: &[(&str, &str)],
) -> ServerGuard {
  let mut cmd = Command::new(lonkd_bin());
  cmd.envs(env.iter().copied());
  cmd
    .env("LONK_DB", dbdir.join(format!("live-{port}.db")))
    .env("ROCKET_ADDRESS", "127.0.0.1")
    .env("ROCKET_PORT", port.to_string())
    .env("ROCKET_LOG_LEVEL", "off")
    .env_remove("LONK_OIDC_ISSUER")
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  if let Some(issuer) = issuer {
    cmd
      .env("LONK_OIDC_ISSUER", issuer)
      .env("LONK_PUBLIC_URL", base(port));
  }
  let child = ServerGuard(cmd.spawn().expect("spawn lonkd"));
  let deadline = Instant::now() + Duration::from_secs(15);
  while Instant::now() < deadline {
    if TcpStream::connect(("127.0.0.1", port)).is_ok() {
      return child;
    }
    std::thread::sleep(Duration::from_millis(100));
  }
  panic!("lonkd did not start listening on {port}");
}

fn base(port: u16) -> String {
  format!("http://127.0.0.1:{port}")
}

fn b64_json(part: &str) -> Value {
  use base64_decode::decode;
  serde_json::from_slice(&decode(part)).expect("base64url JSON")
}

/// Just enough base64url decoding for the stub issuer; the test crate has no
/// base64 dependency of its own.
mod base64_decode {
  pub fn decode(s: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
      match c {
        b'A'..=b'Z' => (c - b'A') as u32,
        b'a'..=b'z' => (c - b'a' + 26) as u32,
        b'0'..=b'9' => (c - b'0' + 52) as u32,
        b'-' => 62,
        b'_' => 63,
        _ => panic!("not base64url: {c}"),
      }
    };
    let mut out = Vec::new();
    for chunk in s.as_bytes().chunks(4) {
      let n = chunk.iter().fold(0u32, |acc, c| (acc << 6) | val(*c)) << (6 * (4 - chunk.len()));
      let bytes = n.to_be_bytes();
      out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    out
  }
}

struct Issuer {
  url: String,
  token_requests: Arc<AtomicUsize>,
  people: Arc<People>,
}

/// The stub's state for browser logins. Its one person is `alice`.
#[derive(Default)]
struct People {
  /// Polls of the device code so far; the first is answered "pending".
  polls: AtomicUsize,
  /// The person refuses the login in the browser.
  deny: AtomicBool,
  /// The login has been revoked: refresh tokens stop working.
  revoked: AtomicBool,
  /// The one refresh token currently valid, and the key it is bound to.
  refresh: Mutex<Option<(String, String)>>,
}

/// Starts the stub issuer on an ephemeral port. Clients named `revoked` are
/// refused; a client named `ops` is an admin; everyone else is a plain user.
fn start_issuer() -> Issuer {
  let listener = TcpListener::bind("127.0.0.1:0").expect("bind issuer");
  let url = format!("http://{}", listener.local_addr().unwrap());
  let token_requests = Arc::new(AtomicUsize::new(0));
  let people = Arc::new(People::default());
  let (issuer_url, counter, state) = (url.clone(), token_requests.clone(), people.clone());
  let signing_key = TestKey::generate("stub-issuer-key");

  std::thread::spawn(move || {
    for stream in listener.incoming() {
      let Ok(mut stream) = stream else { continue };
      let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
      let mut request_line = String::new();
      if reader.read_line(&mut request_line).is_err() {
        continue;
      }
      let (mut length, mut dpop) = (0usize, None);
      loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
          break;
        }
        if let Some((name, value)) = line.split_once(':') {
          match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "dpop" => dpop = Some(value.trim().to_string()),
            _ => {}
          }
        }
      }
      let mut body = vec![0u8; length];
      let _ = reader.read_exact(&mut body);
      let body = String::from_utf8_lossy(&body).to_string();

      let path = request_line.split_whitespace().nth(1).unwrap_or("");
      let (status, reply) = match path {
        "/.well-known/openid-configuration" => (
          200,
          json!({"issuer": issuer_url, "token_endpoint": format!("{issuer_url}/token"),
                 "device_authorization_endpoint": format!("{issuer_url}/device"),
                 "jwks_uri": format!("{issuer_url}/certs")}),
        ),
        "/device" => (
          200,
          json!({"device_code": "device-code-1", "user_code": "WDJB-MJHT",
                 "verification_uri": format!("{issuer_url}/activate"),
                 "verification_uri_complete": format!("{issuer_url}/activate?user_code=WDJB-MJHT"),
                 "interval": 1, "expires_in": 60}),
        ),
        "/certs" => (200, jwks(&[&signing_key])),
        "/token" => {
          counter.fetch_add(1, Ordering::SeqCst);
          token_reply(&issuer_url, &signing_key, &state, &body, dpop.as_deref())
        }
        _ => (404, json!({"error": "not found"})),
      };
      let reply = reply.to_string();
      let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
      );
    }
  });
  Issuer {
    url,
    token_requests,
    people,
  }
}

/// The key a DPoP proof for the stub's token endpoint was signed with.
fn proof_thumbprint(issuer: &str, dpop: Option<&str>) -> Result<String, &'static str> {
  let proof = dpop.ok_or("DPoP proof is missing")?;
  let proof_header = b64_json(proof.split('.').next().unwrap_or(""));
  let proof_claims = b64_json(proof.split('.').nth(1).unwrap_or(""));
  if proof_claims["htu"] != format!("{issuer}/token") || proof_claims["htm"] != "POST" {
    return Err("DPoP proof is for another request");
  }
  jwk_thumbprint(&proof_header["jwk"]).ok_or("DPoP proof has no usable jwk")
}

/// Answers the two grants a person's login uses. Access tokens last 20 s,
/// inside the CLI's renewal margin, so every CLI run has to refresh.
fn person_reply(
  issuer: &str,
  key: &TestKey,
  people: &People,
  grant: &str,
  field: &dyn Fn(&str) -> Option<String>,
  dpop: Option<&str>,
) -> (u16, Value) {
  let refuse = |error: &str| (400, json!({"error": error}));
  if field("client_id").as_deref() != Some("lonk-cli") {
    return refuse("invalid_client");
  }
  let jkt = match proof_thumbprint(issuer, dpop) {
    Ok(jkt) => jkt,
    Err(why) => {
      return (
        400,
        json!({"error": "invalid_dpop_proof", "error_description": why}),
      )
    }
  };
  let mut refresh = people.refresh.lock().unwrap();
  if grant == "refresh_token" {
    let presented = field("refresh_token").unwrap_or_default();
    let current = refresh.clone();
    let valid = current.is_some_and(|(token, bound)| token == presented && bound == jkt);
    if !valid || people.revoked.load(Ordering::SeqCst) {
      return refuse("invalid_grant");
    }
  } else {
    if field("device_code").as_deref() != Some("device-code-1") {
      return refuse("invalid_grant");
    }
    if people.deny.load(Ordering::SeqCst) {
      return refuse("access_denied");
    }
    if people.polls.fetch_add(1, Ordering::SeqCst) == 0 {
      return refuse("authorization_pending");
    }
  }
  // Rotate: each refresh token works once.
  let next = format!("refresh-{}", people.polls.fetch_add(1, Ordering::SeqCst));
  *refresh = Some((next.clone(), jkt.clone()));
  let token = access_token(
    key,
    &token_claims(
      issuer,
      "lonk-api",
      "alice",
      "lonk-cli",
      &["lonk-user"],
      &jkt,
    ),
  );
  (
    200,
    json!({"access_token": token, "token_type": "DPoP", "expires_in": 20,
           "refresh_token": next}),
  )
}

fn token_reply(
  issuer: &str,
  key: &TestKey,
  people: &People,
  form: &str,
  dpop: Option<&str>,
) -> (u16, Value) {
  let field = |name: &str| {
    form
      .split('&')
      .filter_map(|pair| pair.split_once('='))
      .find(|(k, _)| *k == name)
      .map(|(_, v)| v.to_string())
  };
  let bad = |why: &str| {
    (
      400,
      json!({"error": "invalid_request", "error_description": why}),
    )
  };
  match field("grant_type").as_deref() {
    Some("client_credentials") => {}
    Some("refresh_token") => {
      return person_reply(issuer, key, people, "refresh_token", &field, dpop)
    }
    // urn:ietf:params:oauth:grant-type:device_code, form-encoded.
    Some(grant) if grant.ends_with("device_code") => {
      return person_reply(issuer, key, people, "device_code", &field, dpop)
    }
    _ => return bad("wrong grant_type"),
  }
  let Some(assertion) = field("client_assertion") else {
    return bad("no client_assertion");
  };
  let claims = b64_json(assertion.split('.').nth(1).unwrap_or(""));
  let client = claims["iss"].as_str().unwrap_or("").to_string();
  if claims["sub"] != claims["iss"] || claims["aud"] != issuer {
    return bad("client assertion has the wrong sub or aud");
  }
  if client == "revoked" {
    return (
      401,
      json!({"error": "invalid_client", "error_description": "Client disabled"}),
    );
  }
  let jkt = match proof_thumbprint(issuer, dpop) {
    Ok(jkt) => jkt,
    Err(why) => return bad(why),
  };
  let role = match client.as_str() {
    "ops" => "lonk-admin",
    "consumer" => "lonk-reader",
    _ => "lonk-user",
  };
  let sub = format!("service-account-{client}");
  let token = access_token(
    key,
    &token_claims(issuer, "lonk-api", &sub, &client, &[role], &jkt),
  );
  (
    200,
    json!({"access_token": token, "token_type": "DPoP", "expires_in": 300}),
  )
}

struct Cli {
  dir: tempfile::TempDir,
}

impl Cli {
  fn new() -> Self {
    Cli {
      dir: tempfile::tempdir().unwrap(),
    }
  }

  fn run(&self, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lonk"))
      .env("LONK_CONFIG_DIR", self.dir.path())
      .args(args)
      .stdin(Stdio::null())
      .output()
      .expect("run lonk")
  }

  /// Run and require success; returns stdout.
  fn ok(&self, args: &[&str]) -> String {
    let out = self.run(args);
    assert_eq!(
      out.status.code(),
      Some(0),
      "lonk {args:?} failed: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
  }

  /// Run and require this exit code; returns stderr.
  fn fails(&self, args: &[&str], code: i32) -> String {
    let out = self.run(args);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(code), "lonk {args:?}: {stderr}");
    stderr
  }
}

#[test]
fn machine_login_end_to_end() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_AUTH, Some(&issuer.url));
  let base = base(PORT_AUTH);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);

  // Not logged in: creation is refused with a pointer to what to do.
  let err = cli.fails(&["https://example.com/a"], 2);
  assert!(err.contains("requires login"), "{err}");
  assert!(err.contains("lonk login"), "{err}");

  // A machine login needs a key.
  let err = cli.fails(&["login", "--client-id", "build-server"], 1);
  assert!(err.contains("lonk keygen"), "{err}");

  // keygen prints the public JWK and keeps the private key to its owner.
  let jwk: Value = serde_json::from_str(&cli.ok(&["keygen"])).unwrap();
  assert_eq!(
    (jwk["kty"].as_str(), jwk["crv"].as_str()),
    (Some("EC"), Some("P-256"))
  );
  assert!(jwk.get("d").is_none());
  let key_file = cli.dir.path().join("keys").join("default.pem");
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
      std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
      0o600
    );
  }
  // Running it again shows the same key rather than replacing it.
  let again: Value = serde_json::from_str(&cli.ok(&["keygen"])).unwrap();
  assert_eq!(again, jwk);

  // A client the issuer refuses does not get recorded as logged in.
  let err = cli.fails(&["login", "--client-id", "revoked"], 2);
  assert!(err.contains("refused client 'revoked'"), "{err}");
  assert!(err.contains("Client disabled"), "{err}");
  cli.fails(&["https://example.com/a"], 2);

  cli.ok(&["login", "--client-id", "build-server"]);
  let config = std::fs::read_to_string(cli.dir.path().join("config.toml")).unwrap();
  assert!(config.contains(r#"client_id = "build-server""#), "{config}");
  assert!(config.contains(&issuer.url), "{config}");

  // Create, list, probe, delete. The link points back at lonkd so the
  // status probe has something alive to reach without leaving the host.
  let short = cli.ok(&["-H", "X-Demo: 1", &format!("{base}/")]);
  let short = short.trim();
  assert!(short.starts_with(&format!("{base}/")), "{short}");
  let second = cli.ok(&["https://example.com/second"]);

  let listing = cli.ok(&["list"]);
  let lines: Vec<&str> = listing.lines().collect();
  assert_eq!(lines.len(), 2, "{listing}");
  assert!(
    lines[0].starts_with(second.trim()),
    "newest first: {listing}"
  );
  assert!(
    lines[0].contains("\thttps://example.com/second\t"),
    "{listing}"
  );
  assert!(lines[1].starts_with(short), "{listing}");
  assert_eq!(cli.ok(&["list", "--limit", "1"]).lines().count(), 1);

  assert_eq!(cli.ok(&["status", short]).trim(), "alive (200)");

  let err = cli.fails(&["list", "--all"], 1);
  assert!(err.contains("lonk-admin"), "{err}");

  assert!(cli.ok(&["rm", short]).contains("deleted"));
  assert_eq!(cli.ok(&["list"]).lines().count(), 1);
  let err = cli.fails(&["rm", short], 1);
  assert!(err.contains("no such link"), "{err}");

  // All of that used one access token: it is cached between runs.
  // (Two token requests so far: the refused client and the real login.)
  assert_eq!(issuer.token_requests.load(Ordering::SeqCst), 2);
  let cache = cli.dir.path().join("tokens").join("default.json");
  assert!(cache.exists());

  // A second profile is a second identity with its own key.
  cli.ok(&["setup", "--profile", "ops", &base]);
  let ops_jwk: Value = serde_json::from_str(&cli.ok(&["keygen", "--profile", "ops"])).unwrap();
  assert_ne!(ops_jwk["x"], jwk["x"]);
  cli.ok(&["login", "--profile", "ops", "--client-id", "ops"]);
  // It does not see the first profile's link as its own, but as an admin it
  // can list and delete it.
  assert_eq!(cli.ok(&["list", "--profile", "ops"]).lines().count(), 0);
  let everything = cli.ok(&["list", "--all", "--profile", "ops"]);
  assert_eq!(everything.lines().count(), 1, "{everything}");
  assert!(
    everything.trim_end().ends_with("\tbuild-server"),
    "{everything}"
  );
  assert!(cli
    .ok(&["rm", "--profile", "ops", second.trim()])
    .contains("deleted"));
  assert_eq!(cli.ok(&["list"]).lines().count(), 0);

  // A token that stops working is replaced without the user doing anything.
  let mut broken: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
  broken["access_token"] = json!("not.a.token");
  std::fs::write(&cache, broken.to_string()).unwrap();
  let before = issuer.token_requests.load(Ordering::SeqCst);
  cli.ok(&["https://example.com/after-refresh"]);
  assert_eq!(issuer.token_requests.load(Ordering::SeqCst), before + 1);

  // Replacing the key changes the identity: the server-side binding no
  // longer matches until the new key is registered. Here the stub issuer
  // accepts any key, so it simply keeps working with a fresh token.
  let replaced: Value = serde_json::from_str(&cli.ok(&["keygen", "--force"])).unwrap();
  assert_ne!(replaced["x"], jwk["x"]);
  assert!(
    !cache.exists(),
    "a token bound to the old key must be dropped"
  );

  // Logout forgets the login but keeps the key.
  cli.ok(&["logout"]);
  assert!(key_file.exists());
  assert!(!cache.exists());
  let err = cli.fails(&["https://example.com/a"], 2);
  assert!(err.contains("requires login"), "{err}");
  // Public parts keep working without a login.
  cli.ok(&["--valid", "https://example.com/a"]);
}

#[test]
fn setup_to_another_server_ends_the_login() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_AUTH + 2, Some(&issuer.url));
  let base = base(PORT_AUTH + 2);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);
  cli.ok(&["keygen"]);
  cli.ok(&["login", "--client-id", "build-server"]);
  let config_path = cli.dir.path().join("config.toml");

  // Same server again: still logged in.
  cli.ok(&["setup", &base]);
  assert!(std::fs::read_to_string(&config_path)
    .unwrap()
    .contains("client_id"));

  cli.ok(&["setup", "http://127.0.0.1:9"]);
  let config = std::fs::read_to_string(&config_path).unwrap();
  assert!(!config.contains("client_id"), "{config}");
  assert!(!cli.dir.path().join("tokens").join("default.json").exists());
}

#[test]
fn server_without_auth_needs_no_login_and_says_so() {
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_OPEN, None);
  let base = base(PORT_OPEN);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);
  cli.ok(&["keygen"]);

  let err = cli.fails(&["login", "--client-id", "build-server"], 1);
  assert!(err.contains("does not require login"), "{err}");

  let short = cli.ok(&["https://example.com/open"]);
  let err = cli.fails(&["list"], 1);
  assert!(err.contains("authentication is off"), "{err}");
  let err = cli.fails(&["rm", short.trim()], 1);
  assert!(err.contains("authentication is off"), "{err}");
}

#[test]
fn browser_login_end_to_end() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_PEOPLE, Some(&issuer.url));
  let base = base(PORT_PEOPLE);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);

  // Refused in the browser: nothing is recorded.
  issuer.people.deny.store(true, Ordering::SeqCst);
  let err = cli.fails(&["login"], 2);
  assert!(err.contains("denied"), "{err}");
  let config = || std::fs::read_to_string(cli.dir.path().join("config.toml")).unwrap();
  assert!(!config().contains("client_id"), "{}", config());
  issuer.people.deny.store(false, Ordering::SeqCst);

  // Confirmed: the CLI shows where to go, waits through "pending", and
  // records a login with no client id typed by the user.
  let out = cli.run(&["login"]);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(
    stderr.contains(&format!("{}/activate?user_code=WDJB-MJHT", issuer.url)),
    "{stderr}"
  );
  assert!(stderr.contains("WDJB-MJHT"), "{stderr}");
  assert!(stderr.contains("logged in"), "{stderr}");
  assert!(config().contains("interactive = true"), "{}", config());
  assert!(
    config().contains("client_id = \"lonk-cli\""),
    "{}",
    config()
  );
  assert!(cli.dir.path().join("keys").join("default.pem").exists());

  // Every run renews the short-lived token with the refresh token, which
  // the issuer rotates each time.
  let tokens =
    || std::fs::read_to_string(cli.dir.path().join("tokens").join("default.json")).unwrap();
  let before = tokens();
  let requests = issuer.token_requests.load(Ordering::SeqCst);
  let short = cli.ok(&["https://example.com/from-a-person"]);
  assert!(short.trim().starts_with(&base), "{short}");
  assert_eq!(issuer.token_requests.load(Ordering::SeqCst), requests + 1);
  assert_ne!(tokens(), before);
  let listed = cli.ok(&["list"]);
  assert!(
    listed.contains("https://example.com/from-a-person"),
    "{listed}"
  );

  // Revoked at the issuer: the next run says so and the login is dropped.
  issuer.people.revoked.store(true, Ordering::SeqCst);
  let err = cli.fails(&["list"], 2);
  assert!(
    err.contains("has ended") && err.contains("lonk login"),
    "{err}"
  );
  assert!(!cli.dir.path().join("tokens").join("default.json").exists());

  // Logging out forgets the login but keeps the server.
  cli.ok(&["logout"]);
  assert!(!config().contains("interactive"), "{}", config());
  assert!(config().contains(&base), "{}", config());
}

#[test]
fn expiry_from_the_flag_and_from_the_profile_default() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_EXPIRY, Some(&issuer.url));
  let base = base(PORT_EXPIRY);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);
  cli.ok(&["keygen"]);
  cli.ok(&["login", "--client-id", "build-server"]);
  let config = || std::fs::read_to_string(cli.dir.path().join("config.toml")).unwrap();
  // The expiry column of the newest link in `lonk list`.
  let newest_expiry = || {
    let listed = cli.ok(&["list"]);
    let fields: Vec<&str> = listed.lines().next().unwrap().split('\t').collect();
    assert_eq!(fields.len(), 4, "{listed}");
    fields[3].to_string()
  };
  let is_timestamp = |s: &str| s.len() == "2026-01-02 03:04:05".len() && s.starts_with("20");

  // No default: links never expire unless asked.
  cli.ok(&["https://example.com/forever"]);
  assert_eq!(newest_expiry(), "-");
  cli.ok(&["--expires", "7d", "https://example.com/week"]);
  assert!(is_timestamp(&newest_expiry()), "{}", newest_expiry());

  // A bad duration is caught before anything is created.
  let err = cli.fails(&["--expires", "soon", "https://example.com/bad"], 1);
  assert!(err.contains("invalid duration"), "{err}");
  let err = cli.fails(&["setup", "--expires", "7"], 1);
  assert!(err.contains("invalid duration"), "{err}");
  assert!(!cli.ok(&["list"]).contains("example.com/bad"));

  // A profile default, set without repeating the URL and without ending
  // the login.
  let out = cli.run(&["setup", "--expires", "30d"]);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(stderr.contains("expire after 30d"), "{stderr}");
  assert!(config().contains("expires = \"30d\""), "{}", config());
  assert!(config().contains("client_id"), "{}", config());
  cli.ok(&["https://example.com/by-default"]);
  let by_default = newest_expiry();
  assert!(is_timestamp(&by_default), "{by_default}");

  // The flag wins over the default, in both directions.
  cli.ok(&["--expires", "never", "https://example.com/kept"]);
  assert_eq!(newest_expiry(), "-");
  cli.ok(&["--expires", "1h", "https://example.com/hour"]);
  let hour = newest_expiry();
  assert!(
    is_timestamp(&hour) && hour < by_default,
    "{hour} vs {by_default}"
  );

  // An expired link is still listed, marked, and can be removed.
  let short = cli.ok(&["--expires", "1s", "https://example.com/blink"]);
  std::thread::sleep(Duration::from_millis(2100));
  assert!(
    newest_expiry().ends_with("(expired)"),
    "{}",
    newest_expiry()
  );
  cli.ok(&["rm", short.trim()]);

  // Clearing the default.
  cli.ok(&["setup", "--expires", "never"]);
  assert!(!config().contains("expires"), "{}", config());
  cli.ok(&["https://example.com/forever-again"]);
  assert_eq!(newest_expiry(), "-");
}

/// Where a short link sends people, without following it.
fn location(short: &str) -> String {
  let agent = ureq::Agent::from(ureq::Agent::config_builder().max_redirects(0).build());
  let res = agent.get(short.trim()).call().expect("short link answers");
  assert_eq!(res.status(), 303);
  res.headers()["Location"].to_str().unwrap().to_string()
}

#[test]
fn metadata_ref_and_the_reader_role() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_METADATA, Some(&issuer.url));
  let base = base(PORT_METADATA);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);
  cli.ok(&["keygen"]);
  cli.ok(&["login", "--client-id", "build-server"]);
  let config = || std::fs::read_to_string(cli.dir.path().join("config.toml")).unwrap();
  let slug = |short: &str| short.trim().rsplit('/').next().unwrap().to_string();
  let shown =
    |cli: &Cli, link: &str| -> Value { serde_json::from_str(&cli.ok(&["show", link])).unwrap() };

  // Bad input is caught before anything is created, and never echoed.
  let err = cli.fails(
    &[
      "--metadata",
      r#"{"secret": oops}"#,
      "https://example.com/bad",
    ],
    1,
  );
  assert!(
    err.contains("not valid JSON") && !err.contains("oops"),
    "{err}"
  );
  let err = cli.fails(&["--metadata", "[1]", "https://example.com/bad"], 1);
  assert!(err.contains("must be a JSON object"), "{err}");
  let err = cli.fails(
    &["--metadata", "@/no/such/file", "https://example.com/bad"],
    1,
  );
  assert!(err.contains("cannot read"), "{err}");
  let err = cli.fails(&["--ref=a b", "https://example.com/bad"], 1);
  assert!(err.contains("invalid ref parameter name"), "{err}");
  assert_eq!(cli.ok(&["list"]), "");

  // Inline metadata, and a ref parameter with the server's name.
  let short = cli.ok(&[
    "--metadata",
    r#"{"order": 7, "note": "line\u001b[31m"}"#,
    "--ref",
    "https://example.com/a?x=1",
  ]);
  let id = slug(&short);
  assert_eq!(
    location(&short),
    format!("https://example.com/a?x=1&lonk={id}")
  );
  let out = cli.ok(&["show", short.trim()]);
  assert!(!out.contains('\u{1b}'), "raw escape reached the terminal");
  let body: Value = serde_json::from_str(&out).unwrap();
  assert_eq!(body["metadata"]["order"], 7);
  assert_eq!(body["ref"], "lonk");
  assert_eq!(body["url"], "https://example.com/a?x=1");
  // `lonk list` does not show metadata.
  assert!(!cli.ok(&["list"]).contains("order"));

  // From a file; the same metadata goes on every URL of the invocation.
  let file = tmp.path().join("meta.json");
  std::fs::write(&file, r#"{ "batch": "b-1" }"#).unwrap();
  let arg = format!("@{}", file.display());
  let out = cli.ok(&[
    "--metadata",
    &arg,
    "https://example.com/1",
    "https://example.com/2",
  ]);
  for short in out.lines() {
    assert_eq!(shown(&cli, short)["metadata"]["batch"], "b-1");
    assert_eq!(location(short), shown(&cli, short)["url"]);
  }

  // A profile default for ref, set without repeating the URL or ending the login.
  let out = cli.run(&["setup", "--ref=via"]);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(stderr.contains("?via=<slug>"), "{stderr}");
  assert!(config().contains("ref = \"via\""), "{}", config());
  assert!(config().contains("client_id"), "{}", config());
  let short = cli.ok(&["https://example.com/d"]);
  assert_eq!(
    location(&short),
    format!("https://example.com/d?via={}", slug(&short))
  );
  // The flag wins over the default, in both directions.
  let short = cli.ok(&["--no-ref", "https://example.com/e"]);
  assert_eq!(location(&short), "https://example.com/e");
  let short = cli.ok(&["--ref=src", "https://example.com/f"]);
  assert_eq!(
    location(&short),
    format!("https://example.com/f?src={}", slug(&short))
  );
  // A clash with the destination's own parameter is the server's to refuse.
  let err = cli.fails(&["https://example.com/g?via=1"], 2);
  assert!(err.contains("already has"), "{err}");
  cli.ok(&["setup", "--ref"]);
  assert!(config().contains("ref = true"), "{}", config());
  let short = cli.ok(&["https://example.com/h"]);
  assert_eq!(
    location(&short),
    format!("https://example.com/h?lonk={}", slug(&short))
  );
  cli.ok(&["setup", "--no-ref"]);
  assert!(!config().contains("ref"), "{}", config());
  let short = cli.ok(&["https://example.com/i"]);
  assert_eq!(location(&short), "https://example.com/i");

  // A separate consumer: reads any live link by slug, and nothing else.
  let reader = Cli::new();
  reader.ok(&["setup", &base]);
  reader.ok(&["keygen"]);
  reader.ok(&["login", "--client-id", "consumer"]);
  assert_eq!(shown(&reader, &id)["metadata"]["order"], 7);
  let err = reader.fails(&["show", "nosuch1"], 1);
  assert!(err.contains("no such link"), "{err}");
  for refused in [
    &["https://example.com/nope"][..],
    &["list"],
    &["rm", &id],
    &["status", &id],
  ] {
    let out = reader.run(refused);
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(!out.status.success(), "{refused:?} succeeded");
    assert!(err.contains("lonk-reader"), "{refused:?}: {err}");
  }
  assert_eq!(shown(&cli, &id)["id"], id.as_str());
}

#[test]
fn pointers_from_the_cli() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_POINTERS, Some(&issuer.url));
  let base = base(PORT_POINTERS);
  let login = |client: &str| {
    let cli = Cli::new();
    cli.ok(&["setup", &base]);
    cli.ok(&["keygen"]);
    cli.ok(&["login", "--client-id", client]);
    cli
  };
  let (user, ops) = (login("build-server"), login("ops"));
  let config = || std::fs::read_to_string(user.dir.path().join("config.toml")).unwrap();
  let shown = |cli: &Cli, link: &str| -> Value {
    serde_json::from_str(&cli.ok(&["show", link.trim()])).unwrap()
  };

  // Off unless asked: this server's default is no.
  let closed = user.ok(&["https://example.com/closed"]);
  assert!(shown(&user, &closed).get("pointable").is_none());
  let err = ops.fails(&["point", closed.trim()], 1);
  assert!(err.contains("does not allow pointers"), "{err}");

  // Asked for on the link; it expires almost at once.
  let brief = user.ok(&[
    "--pointable",
    "--expires",
    "1s",
    "--metadata",
    r#"{"order": 7}"#,
    "https://example.com/brief",
  ]);
  assert_eq!(shown(&user, &brief)["pointable"], true);
  // Only an admin may point, and the refusal says nothing about the link.
  let err = user.fails(&["point", brief.trim()], 2);
  assert!(err.contains("lonk-admin"), "{err}");
  std::thread::sleep(Duration::from_millis(2100));
  let dead = ureq::get(brief.trim()).call();
  assert!(matches!(dead, Err(ureq::Error::StatusCode(404))));

  // The admin refreshes it: a new short link to the same place, carrying
  // the same metadata, with an expiry of its own.
  let fresh = ops.ok(&["point", brief.trim(), "--expires", "7d"]);
  assert_ne!(fresh, brief);
  assert_eq!(location(&fresh), "https://example.com/brief");
  let detail = shown(&ops, &fresh);
  assert_eq!(
    detail["points_to"],
    brief.trim().rsplit('/').next().unwrap()
  );
  assert_eq!(detail["metadata"]["order"], 7);
  assert!(detail["expires_at"].is_string() && detail.get("expired").is_none());
  assert_eq!(detail["owner_client"], "ops");
  // Still dead under its old address.
  assert!(ureq::get(brief.trim()).call().is_err());
  let err = ops.fails(&["point", "nosuch1"], 1);
  assert!(err.contains("no such link"), "{err}");
  let err = ops.fails(&["point", brief.trim(), "--expires", "soon"], 1);
  assert!(err.contains("invalid duration"), "{err}");

  // A profile default, and the flag overriding it both ways.
  let out = user.run(&["setup", "--pointable", "yes"]);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(stderr.contains("allow pointers"), "{stderr}");
  assert!(config().contains("pointable = true"), "{}", config());
  assert!(config().contains("client_id"), "{}", config());
  let by_default = user.ok(&["https://example.com/by-default"]);
  assert_eq!(shown(&user, &by_default)["pointable"], true);
  let refused = user.ok(&["--no-pointable", "https://example.com/refused"]);
  assert!(shown(&user, &refused).get("pointable").is_none());
  user.ok(&["setup", "--pointable", "no"]);
  assert!(config().contains("pointable = false"), "{}", config());
  let allowed = user.ok(&["--pointable", "https://example.com/allowed"]);
  assert_eq!(shown(&user, &allowed)["pointable"], true);
  user.ok(&["setup", "--pointable", "server"]);
  assert!(!config().contains("pointable"), "{}", config());
  let err = user.fails(&["setup", "--pointable", "maybe"], 1);
  assert!(err.contains("yes, no or server"), "{err}");
}

#[test]
fn pointer_limits_from_the_cli() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_LIMITS, Some(&issuer.url));
  let base = base(PORT_LIMITS);
  let login = |client: &str| {
    let cli = Cli::new();
    cli.ok(&["setup", &base]);
    cli.ok(&["keygen"]);
    cli.ok(&["login", "--client-id", client]);
    cli
  };
  let (user, ops) = (login("build-server"), login("ops"));
  let config = || std::fs::read_to_string(user.dir.path().join("config.toml")).unwrap();
  let shown = |cli: &Cli, link: &str| -> Value {
    serde_json::from_str(&cli.ok(&["show", link.trim()])).unwrap()
  };

  // A limit asks for a pointable link by itself.
  let link = user.ok(&[
    "--max-live-pointers",
    "1",
    "--max-total-pointers",
    "2",
    "https://example.com/limited",
  ]);
  let detail = shown(&user, &link);
  assert_eq!(detail["pointable"], true);
  assert_eq!(detail["max_live_pointers"], 1);
  assert_eq!(detail["max_total_pointers"], 2);
  // Its owner is not told how many pointers there are; an admin is.
  assert!(detail.get("pointers").is_none());

  let first = ops.ok(&["point", link.trim()]);
  let err = ops.fails(&["point", link.trim()], 1);
  assert!(err.contains("limit of live pointers"), "{err}");
  assert_eq!(shown(&ops, &link)["pointers"]["live"], 1);
  // Deleting the pointer frees the live slot; the second uses up the total.
  ops.ok(&["rm", first.trim()]);
  let second = ops.ok(&["point", link.trim()]);
  ops.ok(&["rm", second.trim()]);
  let err = ops.fails(&["point", link.trim()], 1);
  assert!(err.contains("limit of pointers"), "{err}");
  let counts = shown(&ops, &link)["pointers"].clone();
  assert_eq!(counts, serde_json::json!({"live": 0, "total": 2}));

  // Bad values never reach the server.
  for bad in ["0", "65536", "many", "-1"] {
    let flag = format!("--max-live-pointers={bad}");
    let err = user.fails(&[&flag, "https://example.com/bad"], 1);
    assert!(err.contains("from 1 to 65535"), "{err}");
  }

  // Profile defaults go with links the profile makes pointable.
  let out = user.run(&[
    "setup",
    "--pointable",
    "yes",
    "--max-live-pointers",
    "3",
    "--max-total-pointers",
    "none",
  ]);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(stderr.contains("at most 3 pointer(s) live"), "{stderr}");
  assert!(
    config().contains(r#"max_live_pointers = "3""#),
    "{}",
    config()
  );
  assert!(
    config().contains(r#"max_total_pointers = "none""#),
    "{}",
    config()
  );
  let by_default = shown(&user, &user.ok(&["https://example.com/by-default"]));
  assert_eq!(by_default["max_live_pointers"], 3);
  assert!(by_default.get("max_total_pointers").is_none());
  // The flag overrides the profile, and a link made not pointable gets none.
  let own = shown(
    &user,
    &user.ok(&["--max-live-pointers", "none", "https://example.com/own"]),
  );
  assert_eq!(own["pointable"], true);
  assert!(own.get("max_live_pointers").is_none());
  let closed = shown(
    &user,
    &user.ok(&["--no-pointable", "https://example.com/closed"]),
  );
  assert!(closed.get("pointable").is_none() && closed.get("max_live_pointers").is_none());

  user.ok(&[
    "setup",
    "--max-live-pointers",
    "server",
    "--max-total-pointers",
    "server",
  ]);
  assert!(!config().contains("max_"), "{}", config());
  let err = user.fails(&["setup", "--max-live-pointers", "lots"], 1);
  assert!(err.contains("none or server"), "{err}");
}

#[test]
fn slugs_disabling_the_audit_log_and_batches_from_the_cli() {
  let issuer = start_issuer();
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd(tmp.path(), PORT_MORE, Some(&issuer.url));
  let base = base(PORT_MORE);
  let login = |client: &str| {
    let cli = Cli::new();
    cli.ok(&["setup", &base]);
    cli.ok(&["keygen"]);
    cli.ok(&["login", "--client-id", client]);
    cli
  };
  let (user, ops) = (login("build-server"), login("ops"));

  // Choosing a slug is an admin's by default.
  let err = user.fails(&["--slug", "spring", "https://example.com/s"], 1);
  assert!(err.contains("lonk-admin"), "{err}");
  let named = ops.ok(&["--slug", "spring", "https://example.com/s"]);
  assert_eq!(named.trim(), format!("{base}/spring"));
  let err = ops.fails(&["--slug", "spring", "https://example.com/s"], 1);
  assert!(err.contains("taken"), "{err}");

  // A batch: one request, one line per link, comments and blanks skipped.
  let file = tmp.path().join("urls.txt");
  std::fs::write(
    &file,
    "# campaign links\nhttps://example.com/a\n\nhttps://example.com/b\n",
  )
  .unwrap();
  let out = user.ok(&["--batch", file.to_str().unwrap(), "--expires", "1h"]);
  let lines: Vec<(&str, &str)> = out
    .lines()
    .map(|line| line.split_once('\t').unwrap())
    .collect();
  assert_eq!(lines.len(), 2);
  assert_eq!(lines[0].0, "https://example.com/a");
  assert_eq!(lines[1].0, "https://example.com/b");
  assert!(lines.iter().all(|(_, short)| short.starts_with(&base)));
  let listed = user.ok(&["list"]);
  assert_eq!(listed.lines().count(), 2);
  assert!(
    !listed.contains("\t-"),
    "the expiry applies to each: {listed}"
  );
  let err = user.fails(
    &["--batch", file.to_str().unwrap(), "https://example.com/c"],
    1,
  );
  assert!(err.contains("no URLs on the command line"), "{err}");

  // Disabling keeps the link; an admin's disable is the admin's to undo.
  let link = lines[0].1;
  assert_eq!(
    user.ok(&["disable", link]).trim().split(' ').next(),
    Some("disabled")
  );
  assert!(user.ok(&["list"]).contains("(disabled)"));
  user.ok(&["enable", link]);
  ops.ok(&["disable", link]);
  let err = user.fails(&["enable", link], 1);
  assert!(err.contains("only an admin"), "{err}");
  ops.ok(&["enable", link]);

  // The audit log is for admins.
  let err = user.fails(&["audit"], 1);
  assert!(err.contains("lonk-admin"), "{err}");
  let slug = link.rsplit('/').next().unwrap();
  let trail = ops.ok(&["audit", "--link", link]);
  let actions: Vec<&str> = trail
    .lines()
    .map(|line| line.split('\t').nth(1).unwrap())
    .collect();
  assert_eq!(
    actions,
    vec![
      "link.enable",
      "link.disable",
      "link.enable",
      "link.disable",
      "link.create"
    ]
  );
  assert!(trail
    .lines()
    .all(|line| line.split('\t').nth(2) == Some(slug)));
  assert_eq!(ops.ok(&["audit", "--limit", "1"]).lines().count(), 1);
}

#[test]
fn a_batch_larger_than_the_server_takes_at_once_is_split() {
  let tmp = tempfile::tempdir().unwrap();
  let _server = start_lonkd_with(tmp.path(), PORT_SMALL_BULK, None, &[("LONK_BULK_MAX", "2")]);
  let base = base(PORT_SMALL_BULK);
  let cli = Cli::new();
  cli.ok(&["setup", &base]);
  let file = tmp.path().join("urls.txt");
  let urls: Vec<String> = (0..5).map(|n| format!("https://example.com/{n}")).collect();
  std::fs::write(&file, urls.join("\n")).unwrap();
  let out = cli.ok(&["--batch", file.to_str().unwrap()]);
  let made: Vec<&str> = out
    .lines()
    .map(|line| line.split_once('\t').unwrap().0)
    .collect();
  // Every link, and in the order given.
  assert_eq!(made, urls);
}
