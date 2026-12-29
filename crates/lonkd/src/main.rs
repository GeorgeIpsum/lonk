fn db_path() -> String {
  std::env::var("LONK_DB").unwrap_or_else(|_| {
    let dir = lonk_core::paths::config_dir();
    std::fs::create_dir_all(&dir).expect("failed to create config dir");
    dir.join("lonk.db").to_string_lossy().into_owned()
  })
}

fn settings() -> lonkd::Settings {
  lonkd::Settings::from_env().unwrap_or_else(|e| {
    eprintln!("lonkd: {e}");
    std::process::exit(2);
  })
}

#[rocket::main]
async fn main() {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let code = match args.first().map(String::as_str) {
    None => {
      let auth = lonkd_auth::AuthConfig::from_env().unwrap_or_else(|e| {
        eprintln!("lonkd: {e}");
        std::process::exit(2);
      });
      match lonkd::rocket_app_with(&db_path(), auth, settings())
        .launch()
        .await
      {
        Ok(_) => 0,
        Err(e) => {
          // Rocket describes a failed launch when the error is dropped.
          drop(e);
          1
        }
      }
    }
    Some("purge") => lonkd::admin::purge(&db_path(), &args[1..], settings().purge_expired_after),
    Some("export") => lonkd::admin::export(&db_path(), &args[1..], &mut std::io::stdout().lock()),
    Some("import") => lonkd::admin::import(&db_path(), &args[1..]),
    Some("-h" | "--help" | "help") => {
      println!("{}", lonkd::admin::USAGE);
      0
    }
    Some(other) => {
      eprintln!("lonkd: unknown command {other:?}\n{}", lonkd::admin::USAGE);
      2
    }
  };
  std::process::exit(code);
}
