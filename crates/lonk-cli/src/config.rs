use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
pub struct Config {
  #[serde(default)]
  pub profiles: BTreeMap<String, Profile>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct Profile {
  pub base_url: String,
  /// OAuth client this profile logs in as; absent when not logged in.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub client_id: Option<String>,
  /// Token issuer pinned at login.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub issuer: Option<String>,
  /// A person logged in through a browser, as opposed to a machine client.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub interactive: bool,
  /// Extra CA certificate (PEM file) to trust for this server and its issuer.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub ca_cert: Option<String>,
  /// TLS client certificate and key (PEM files) this profile logs in with,
  /// instead of a DPoP key.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub client_cert: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub client_key: Option<String>,
  /// How long links made with this profile live unless `--expires` says
  /// otherwise, e.g. "30d". Absent: they never expire.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires: Option<String>,
  /// Whether links made with this profile carry their slug to the
  /// destination unless `--ref`/`--no-ref` says otherwise: `true` for the
  /// server's parameter name, or a name. Absent: they do not.
  #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
  pub ref_param: Option<lonk_core::metadata::RefSetting>,
  /// Whether links made with this profile allow pointers unless
  /// `--pointable`/`--no-pointable` says otherwise. Absent: the server's
  /// default decides.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pointable: Option<bool>,
  /// Pointer limits for links this profile makes pointable, unless
  /// `--max-live-pointers`/`--max-total-pointers` says otherwise: a number
  /// as text, or "none" for no limit. Absent: the server's default decides.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_live_pointers: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub max_total_pointers: Option<String>,
}

impl Profile {
  pub fn new(base_url: String) -> Self {
    Profile {
      base_url,
      client_id: None,
      issuer: None,
      interactive: false,
      ca_cert: None,
      client_cert: None,
      client_key: None,
      expires: None,
      ref_param: None,
      pointable: None,
      max_live_pointers: None,
      max_total_pointers: None,
    }
  }

  /// Forget the login, keeping the server and its CA.
  pub fn log_out(&mut self) {
    self.client_id = None;
    self.issuer = None;
    self.interactive = false;
    self.client_cert = None;
    self.client_key = None;
  }
}

pub fn config_path() -> PathBuf {
  lonk_core::paths::config_dir().join("config.toml")
}

impl Config {
  pub fn load(path: &Path) -> Result<Self, String> {
    match std::fs::read_to_string(path) {
      Ok(s) => toml::from_str(&s).map_err(|e| format!("malformed config {}: {e}", path.display())),
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
      Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
  }

  pub fn save(&self, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
      std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let body = toml::to_string_pretty(self).map_err(|e| format!("cannot serialize config: {e}"))?;
    std::fs::write(path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))
  }

  pub fn base_url(&self, profile: &str) -> Option<&str> {
    self.profiles.get(profile).map(|p| p.base_url.as_str())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn missing_file_loads_empty_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::load(&dir.path().join("config.toml")).unwrap();
    assert_eq!(cfg, Config::default());
  }

  #[test]
  fn save_then_load_roundtrip_with_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    let mut cfg = Config::default();
    cfg.profiles.insert(
      "default".into(),
      Profile::new("https://s.example.com".into()),
    );
    cfg.profiles.insert(
      "work".into(),
      Profile {
        base_url: "https://links.corp.example".into(),
        client_id: Some("build-server".into()),
        issuer: Some("https://id.corp.example/realms/lonk".into()),
        interactive: true,
        ca_cert: Some("/etc/lonk/ca.pem".into()),
        client_cert: Some("/etc/lonk/client.pem".into()),
        client_key: Some("/etc/lonk/client.key".into()),
        expires: Some("30d".into()),
        ref_param: Some(lonk_core::metadata::RefSetting::Name("via".into())),
        pointable: Some(false),
        max_live_pointers: Some("3".into()),
        max_total_pointers: Some("none".into()),
      },
    );
    cfg.save(&path).unwrap();
    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded, cfg);
    assert_eq!(loaded.base_url("work"), Some("https://links.corp.example"));
    assert_eq!(loaded.base_url("nope"), None);
  }

  #[test]
  fn config_written_before_login_existed_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
      &path,
      "[profiles.default]\nbase_url = \"https://s.example.com\"\n",
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(
      cfg.profiles["default"],
      Profile::new("https://s.example.com".into())
    );
    // And a logged-out profile serializes without the login keys.
    cfg.save(&path).unwrap();
    assert!(!std::fs::read_to_string(&path)
      .unwrap()
      .contains("client_id"));
  }

  #[test]
  fn ref_default_is_true_or_a_name() {
    use lonk_core::metadata::RefSetting;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (toml, expected) in [
      ("ref = true", RefSetting::On(true)),
      ("ref = \"via\"", RefSetting::Name("via".into())),
    ] {
      std::fs::write(
        &path,
        format!("[profiles.default]\nbase_url = \"https://s.example.com\"\n{toml}\n"),
      )
      .unwrap();
      let cfg = Config::load(&path).unwrap();
      assert_eq!(cfg.profiles["default"].ref_param, Some(expected));
      cfg.save(&path).unwrap();
      assert!(std::fs::read_to_string(&path).unwrap().contains(toml));
    }
  }

  #[test]
  fn malformed_toml_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "profiles = 42").unwrap();
    assert!(Config::load(&path).is_err());
  }
}
