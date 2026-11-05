use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
  name = "lonk",
  about = "Shorten URLs via a lonk server",
  arg_required_else_help = true
)]
pub struct Cli {
  /// URLs to shorten (http:// or https://)
  #[arg(value_name = "URL")]
  pub urls: Vec<String>,

  /// Print a scannable unicode QR code after each short link
  #[arg(long, conflicts_with = "qr_svg")]
  pub qr: bool,

  /// Print the QR code as SVG text to stdout (exactly one URL)
  #[arg(long = "qr-svg")]
  pub qr_svg: bool,

  /// Validate URLs locally and exit; no config or network needed
  #[arg(long)]
  pub valid: bool,

  /// Use a named profile from the config file (default: "default")
  #[arg(long, global = true, value_name = "NAME")]
  pub profile: Option<String>,

  /// Custom response header for the created link(s), "Name: value" (repeatable)
  #[arg(short = 'H', long = "header", value_name = "NAME: VALUE")]
  pub headers: Vec<String>,

  /// Make the created link(s) stop working after this long, e.g. 30m, 12h,
  /// 7d, 2w; "never" overrides a profile default
  #[arg(long, value_name = "DURATION")]
  pub expires: Option<String>,

  /// JSON object to store with the created link(s), or @FILE to read it
  /// from a file; only API consumers can read it back (see `lonk show`)
  #[arg(long, value_name = "JSON|@FILE")]
  pub metadata: Option<String>,

  /// Add the link's slug to the destination as a query parameter, so the
  /// destination can tell which link was used; --ref=NAME picks the
  /// parameter's name (default: the server's, normally "lonk")
  #[arg(
    long = "ref",
    value_name = "NAME",
    num_args = 0..=1,
    require_equals = true,
    default_missing_value = "",
    conflicts_with = "no_ref"
  )]
  pub ref_param: Option<String>,
  /// Do not add it, whatever the profile's default says
  #[arg(long = "no-ref")]
  pub no_ref: bool,

  /// Let an admin later create a pointer to the created link(s): a new
  /// link that takes over from this one, e.g. after it expires
  #[arg(long, conflicts_with = "no_pointable")]
  pub pointable: bool,
  /// Do not allow pointers, whatever the profile or the server defaults to
  #[arg(long = "no-pointable")]
  pub no_pointable: bool,
  /// Allow pointers, but at most N of them live at once (1 to 65535);
  /// "none" for no limit, whatever the profile or the server defaults to
  #[arg(long, value_name = "N|none", conflicts_with = "no_pointable")]
  pub max_live_pointers: Option<String>,
  /// Allow pointers, but at most N of them ever, live or not (1 to 65535);
  /// "none" for no limit
  #[arg(long, value_name = "N|none", conflicts_with = "no_pointable")]
  pub max_total_pointers: Option<String>,

  /// Shorten every URL in FILE (one per line; "-" reads stdin; blank lines
  /// and lines starting with # are skipped), in as few requests as
  /// possible. Prints "URL<TAB>SHORT" per link and carries on past URLs
  /// the server refuses; the other options apply to every link
  #[arg(long, value_name = "FILE", conflicts_with_all = ["qr", "qr_svg", "slug", "valid"])]
  pub batch: Option<String>,

  /// Give the created link this slug instead of a generated one (exactly
  /// one URL; 3 to 64 letters, digits, '-' or '_'). The server decides who
  /// may: by default only admins
  #[arg(long, value_name = "NAME")]
  pub slug: Option<String>,

  #[command(subcommand)]
  pub cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
  /// Configure the server base URL (first-time setup or reconfigure)
  Setup {
    /// e.g. https://s.example.com (prompts if omitted)
    base_url: Option<String>,
    /// Also trust this CA certificate (PEM) for the server and its token issuer
    #[arg(long, value_name = "FILE")]
    cacert: Option<String>,
    /// Default lifetime for links made with this profile, e.g. 30d;
    /// "never" removes the default
    #[arg(long, value_name = "DURATION")]
    expires: Option<String>,
    /// Add the slug to the destination of links made with this profile
    /// (see `lonk --help`); --ref=NAME picks the parameter's name
    #[arg(
      long = "ref",
      value_name = "NAME",
      num_args = 0..=1,
      require_equals = true,
      default_missing_value = "",
      conflicts_with = "no_ref"
    )]
    ref_param: Option<String>,
    /// Stop doing so
    #[arg(long = "no-ref")]
    no_ref: bool,
    /// Whether links made with this profile allow pointers: yes, no, or
    /// server to leave it to the server's default
    #[arg(long, value_name = "yes|no|server")]
    pointable: Option<String>,
    /// The most live pointers a pointable link made with this profile
    /// allows: a number, none for no limit, or server to leave it to the
    /// server's default
    #[arg(long, value_name = "N|none|server")]
    max_live_pointers: Option<String>,
    /// Likewise for the most pointers ever made
    #[arg(long, value_name = "N|none|server")]
    max_total_pointers: Option<String>,
  },
  /// Check whether a short link's destination is alive
  Status {
    /// Slug or full short URL (e.g. Ab3dEf9 or https://s.example.com/Ab3dEf9)
    target: String,
  },
  /// Create this profile's login key and print its public half (JWK)
  Keygen {
    /// Replace an existing key (the old one stops working once re-registered)
    #[arg(long)]
    force: bool,
  },
  /// Log in to a server that requires authentication
  Login {
    /// Log in as this machine client instead of as yourself in a browser
    #[arg(long = "client-id", value_name = "ID")]
    client_id: Option<String>,
    /// Log in with this TLS client certificate (PEM) instead of the profile's key
    #[arg(long, value_name = "FILE", requires = "key", requires = "client_id")]
    cert: Option<String>,
    /// Private key (PEM) for --cert
    #[arg(long, value_name = "FILE", requires = "cert")]
    key: Option<String>,
  },
  /// Forget this profile's login (the key is kept)
  Logout,
  /// List the links you created, newest first
  List {
    /// Every link on the server (needs the admin role)
    #[arg(long, conflicts_with = "owner")]
    all: bool,
    /// Links of one owner, by subject id (needs the admin role)
    #[arg(long, value_name = "SUB")]
    owner: Option<String>,
    /// Stop after this many links
    #[arg(long, value_name = "N", default_value_t = 100)]
    limit: u32,
  },
  /// Print one link as JSON, with its metadata (yours, or any live link
  /// with the reader role)
  Show {
    /// Slug or full short URL
    target: String,
  },
  /// Create a new link that takes over from an existing one, expired or
  /// not: same destination, headers and metadata, its own expiry (needs
  /// the admin role, and a link that allows pointers)
  Point {
    /// Slug or full short URL of the link to point at
    target: String,
    /// Make the new link stop working after this long; "never" overrides a
    /// profile default
    #[arg(long, value_name = "DURATION")]
    expires: Option<String>,
    /// Give the new link this slug instead of a generated one
    #[arg(long, value_name = "NAME")]
    slug: Option<String>,
  },
  /// Delete links you created
  Rm {
    /// Slugs or full short URLs
    #[arg(value_name = "LINK", required = true)]
    targets: Vec<String>,
  },
  /// Print who changed what on the server, newest first (needs the admin
  /// role): time, action, link, who, and any detail
  Audit {
    /// Only changes to this link (slug or full short URL)
    #[arg(long, value_name = "LINK")]
    link: Option<String>,
    /// Only changes made by this subject id
    #[arg(long, value_name = "SUB")]
    actor: Option<String>,
    /// Only this kind of change, e.g. link.delete
    #[arg(long, value_name = "ACTION")]
    action: Option<String>,
    /// Stop after this many entries
    #[arg(long, value_name = "N", default_value_t = 100)]
    limit: u32,
  },
  /// Switch links off without deleting them: they stop redirecting but
  /// keep everything else, and `lonk enable` brings them back
  Disable {
    /// Slugs or full short URLs
    #[arg(value_name = "LINK", required = true)]
    targets: Vec<String>,
  },
  /// Switch disabled links back on
  Enable {
    /// Slugs or full short URLs
    #[arg(value_name = "LINK", required = true)]
    targets: Vec<String>,
  },
}

#[cfg(test)]
mod tests {
  use super::*;
  use clap::Parser;

  #[test]
  fn parses_urls_and_flags() {
    let cli =
      Cli::try_parse_from(["lonk", "--qr", "https://a.example", "https://b.example"]).unwrap();
    assert!(cli.qr);
    assert_eq!(cli.urls, vec!["https://a.example", "https://b.example"]);
    assert!(cli.cmd.is_none());
  }

  #[test]
  fn parses_setup_subcommand_with_profile() {
    let cli =
      Cli::try_parse_from(["lonk", "setup", "--profile", "work", "https://s.example"]).unwrap();
    match cli.cmd {
      Some(Cmd::Setup { base_url, .. }) => {
        assert_eq!(base_url.as_deref(), Some("https://s.example"))
      }
      other => panic!("expected setup, got {other:?}"),
    }
    assert_eq!(cli.profile.as_deref(), Some("work"));
  }

  #[test]
  fn qr_and_qr_svg_conflict() {
    assert!(Cli::try_parse_from(["lonk", "--qr", "--qr-svg", "https://a.example"]).is_err());
  }

  #[test]
  fn zero_args_is_an_error_that_shows_help() {
    let err = Cli::try_parse_from(["lonk"]).unwrap_err();
    assert_eq!(
      err.kind(),
      clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
  }

  #[test]
  fn parses_repeated_headers() {
    let cli = Cli::try_parse_from([
      "lonk",
      "-H",
      "X-A: 1",
      "--header",
      "X-B: 2",
      "https://a.example",
    ])
    .unwrap();
    assert_eq!(cli.headers, vec!["X-A: 1", "X-B: 2"]);
  }

  #[test]
  fn parses_login_commands() {
    let cli = Cli::try_parse_from(["lonk", "login", "--client-id", "build-server"]).unwrap();
    match cli.cmd {
      Some(Cmd::Login {
        client_id, cert, ..
      }) => {
        assert_eq!(client_id.as_deref(), Some("build-server"));
        assert_eq!(cert, None);
      }
      other => panic!("expected login, got {other:?}"),
    }
    assert!(matches!(
      Cli::try_parse_from(["lonk", "keygen", "--force"])
        .unwrap()
        .cmd,
      Some(Cmd::Keygen { force: true })
    ));
    assert!(matches!(
      Cli::try_parse_from(["lonk", "logout"]).unwrap().cmd,
      Some(Cmd::Logout)
    ));
  }

  #[test]
  fn certificate_login_needs_cert_key_and_client_id_together() {
    let ok = [
      "lonk",
      "login",
      "--client-id",
      "m",
      "--cert",
      "c.pem",
      "--key",
      "k.pem",
    ];
    assert!(Cli::try_parse_from(ok).is_ok());
    assert!(Cli::try_parse_from(["lonk", "login", "--client-id", "m", "--cert", "c.pem"]).is_err());
    assert!(Cli::try_parse_from(["lonk", "login", "--client-id", "m", "--key", "k.pem"]).is_err());
    assert!(Cli::try_parse_from(["lonk", "login", "--cert", "c.pem", "--key", "k.pem"]).is_err());
  }

  #[test]
  fn parses_expires_for_shortening_and_for_setup() {
    let cli = Cli::try_parse_from(["lonk", "--expires", "7d", "https://a.example"]).unwrap();
    assert_eq!(cli.expires.as_deref(), Some("7d"));
    let cli = Cli::try_parse_from(["lonk", "setup", "--expires", "never"]).unwrap();
    assert_eq!(cli.expires, None);
    match cli.cmd {
      Some(Cmd::Setup {
        base_url, expires, ..
      }) => {
        assert_eq!(base_url, None);
        assert_eq!(expires.as_deref(), Some("never"));
      }
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn parses_metadata_ref_and_show() {
    let cli = Cli::try_parse_from([
      "lonk",
      "--metadata",
      r#"{"a":1}"#,
      "--ref",
      "https://a.example",
    ])
    .unwrap();
    assert_eq!(cli.metadata.as_deref(), Some(r#"{"a":1}"#));
    assert_eq!(cli.ref_param.as_deref(), Some(""));
    assert_eq!(cli.urls, vec!["https://a.example"]);

    let cli = Cli::try_parse_from(["lonk", "--ref=via", "https://a.example"]).unwrap();
    assert_eq!(cli.ref_param.as_deref(), Some("via"));
    let cli = Cli::try_parse_from(["lonk", "--no-ref", "https://a.example"]).unwrap();
    assert!(cli.no_ref && cli.ref_param.is_none());
    assert!(Cli::try_parse_from(["lonk", "--ref", "--no-ref", "https://a.example"]).is_err());

    match Cli::try_parse_from(["lonk", "setup", "--ref=via"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Setup {
        ref_param, no_ref, ..
      }) => assert_eq!((ref_param.as_deref(), no_ref), (Some("via"), false)),
      other => panic!("{other:?}"),
    }
    match Cli::try_parse_from(["lonk", "show", "Ab3dEf9"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Show { target }) => assert_eq!(target, "Ab3dEf9"),
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn parses_pointable_and_point() {
    let cli = Cli::try_parse_from(["lonk", "--pointable", "https://a.example"]).unwrap();
    assert!(cli.pointable && !cli.no_pointable);
    let cli = Cli::try_parse_from(["lonk", "--no-pointable", "https://a.example"]).unwrap();
    assert!(cli.no_pointable && !cli.pointable);
    assert!(
      Cli::try_parse_from(["lonk", "--pointable", "--no-pointable", "https://a.example"]).is_err()
    );
    let cli = Cli::try_parse_from([
      "lonk",
      "--max-live-pointers",
      "2",
      "--max-total-pointers=none",
      "https://a.example",
    ])
    .unwrap();
    assert_eq!(cli.max_live_pointers.as_deref(), Some("2"));
    assert_eq!(cli.max_total_pointers.as_deref(), Some("none"));
    assert!(Cli::try_parse_from([
      "lonk",
      "--no-pointable",
      "--max-live-pointers",
      "2",
      "https://a.example"
    ])
    .is_err());
    match Cli::try_parse_from(["lonk", "setup", "--max-total-pointers", "server"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Setup {
        max_total_pointers, ..
      }) => assert_eq!(max_total_pointers.as_deref(), Some("server")),
      other => panic!("{other:?}"),
    }
    match Cli::try_parse_from(["lonk", "setup", "--pointable", "yes"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Setup { pointable, .. }) => assert_eq!(pointable.as_deref(), Some("yes")),
      other => panic!("{other:?}"),
    }
    match Cli::try_parse_from(["lonk", "point", "Ab3dEf9", "--expires", "7d"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Point {
        target, expires, ..
      }) => {
        assert_eq!(
          (target.as_str(), expires.as_deref()),
          ("Ab3dEf9", Some("7d"))
        )
      }
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn parses_list_and_rm() {
    match Cli::try_parse_from(["lonk", "list"]).unwrap().cmd {
      Some(Cmd::List { all, owner, limit }) => {
        assert!(!all);
        assert_eq!(owner, None);
        assert_eq!(limit, 100);
      }
      other => panic!("expected list, got {other:?}"),
    }
    assert!(Cli::try_parse_from(["lonk", "list", "--all", "--owner", "x"]).is_err());
    match Cli::try_parse_from(["lonk", "rm", "Ab3dEf9", "https://s.example/Zz9"])
      .unwrap()
      .cmd
    {
      Some(Cmd::Rm { targets }) => assert_eq!(targets.len(), 2),
      other => panic!("expected rm, got {other:?}"),
    }
    assert!(Cli::try_parse_from(["lonk", "rm"]).is_err());
    for verb in ["disable", "enable"] {
      assert!(Cli::try_parse_from(["lonk", verb, "Ab3dEf9"]).is_ok());
      assert!(Cli::try_parse_from(["lonk", verb]).is_err());
    }
  }

  #[test]
  fn parses_status_subcommand() {
    let cli = Cli::try_parse_from(["lonk", "status", "Ab3dEf9"]).unwrap();
    match cli.cmd {
      Some(Cmd::Status { target }) => assert_eq!(target, "Ab3dEf9"),
      other => panic!("expected status, got {other:?}"),
    }
  }
}
