use rocket::http::{ContentType, Header, Status};
use rocket::local::blocking::Client;

fn client() -> Client {
  Client::tracked(lonkd::rocket_app(":memory:", None)).expect("valid rocket instance")
}

#[test]
fn create_link_returns_201_with_expected_shape() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/some/long/path"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Created);
  let body: serde_json::Value = res.into_json().expect("json body");
  let id = body["id"].as_str().expect("id is a string");
  assert_eq!(id.len(), 7);
  assert_eq!(body["url"], "https://example.com/some/long/path");
  assert_eq!(body["short_url"], format!("/{id}"));
  assert_eq!(body["qr_url"], format!("/{id}/qr"));
}

#[test]
fn create_link_rejects_unparseable_url() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "not a url"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::BadRequest);
  let body: serde_json::Value = res.into_json().expect("json body");
  assert!(!body["error"].as_str().expect("error message").is_empty());
}

#[test]
fn redirect_round_trip() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/target"}"#)
    .dispatch();
  let body: serde_json::Value = res.into_json().expect("json body");
  let short_url = body["short_url"].as_str().unwrap().to_string();

  let res = client.get(&short_url).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  assert_eq!(
    res.headers().get_one("Location"),
    Some("https://example.com/target")
  );
}

#[test]
fn redirect_unknown_id_is_404() {
  let client = client();
  let res = client.get("/zzzzzzz").dispatch();
  assert_eq!(res.status(), Status::NotFound);
  let body: serde_json::Value = res.into_json().expect("json body");
  assert!(body["error"].as_str().is_some());
}

#[test]
fn qr_returns_svg_for_known_id() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/qr-me"}"#)
    .dispatch();
  let body: serde_json::Value = res.into_json().expect("json body");
  let qr_url = body["qr_url"].as_str().unwrap().to_string();

  let res = client
    .get(&qr_url)
    .header(Header::new("Host", "lonk.example"))
    .dispatch();
  assert_eq!(res.status(), Status::Ok);
  assert_eq!(res.content_type(), Some(ContentType::SVG));
  let svg = res.into_string().expect("svg body");
  assert!(svg.contains("<svg"));
}

#[test]
fn qr_unknown_id_is_404() {
  let client = client();
  let res = client.get("/zzzzzzz/qr").dispatch();
  assert_eq!(res.status(), Status::NotFound);
}

#[test]
fn index_serves_create_form() {
  let client = client();
  let res = client.get("/").dispatch();
  assert_eq!(res.status(), Status::Ok);
  assert_eq!(res.content_type(), Some(ContentType::HTML));
  let html = res.into_string().expect("html body");
  assert!(html.contains("id=\"url\""));
}

#[test]
fn create_link_rejects_non_http_scheme() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "ftp://example.com/file"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::BadRequest);
}

#[test]
fn valid_endpoint_accepts_good_url() {
  let client = client();
  let res = client
    .post("/api/valid")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/ok"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Ok);
  let body: serde_json::Value = res.into_json().expect("json body");
  assert_eq!(body["valid"], true);
  assert!(body.get("error").is_none() || body["error"].is_null());
}

#[test]
fn valid_endpoint_rejects_bad_url() {
  let client = client();
  for bad in [
    r#"{"url": "not a url"}"#,
    r#"{"url": "ftp://example.com/f"}"#,
  ] {
    let res = client
      .post("/api/valid")
      .header(ContentType::JSON)
      .body(bad)
      .dispatch();
    assert_eq!(res.status(), Status::Ok);
    let body: serde_json::Value = res.into_json().expect("json body");
    assert_eq!(body["valid"], false);
    assert!(!body["error"].as_str().expect("error message").is_empty());
  }
}

#[test]
fn create_link_with_headers_echoes_and_redirect_carries_them() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(
      r#"{"url": "https://example.com/hdr",
          "headers": [["Set-Cookie","a=1"],["Set-Cookie","b=2"],["X-Track","yes"]]}"#,
    )
    .dispatch();
  assert_eq!(res.status(), Status::Created);
  let body: serde_json::Value = res.into_json().expect("json body");
  assert_eq!(body["headers"][0][0], "Set-Cookie");
  let short_url = body["short_url"].as_str().unwrap().to_string();

  let res = client.get(&short_url).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  assert_eq!(
    res.headers().get_one("Location"),
    Some("https://example.com/hdr")
  );
  let cookies: Vec<_> = res.headers().get("Set-Cookie").collect();
  assert_eq!(cookies, vec!["a=1", "b=2"]);
  assert_eq!(res.headers().get_one("X-Track"), Some("yes"));
}

#[test]
fn create_link_without_headers_redirect_is_plain() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/plain"}"#)
    .dispatch();
  let body: serde_json::Value = res.into_json().expect("json body");
  assert_eq!(body["headers"].as_array().unwrap().len(), 0);
  let res = client.get(body["short_url"].as_str().unwrap()).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  assert_eq!(res.headers().get_one("X-Track"), None);
}

#[test]
fn create_link_rejects_invalid_headers() {
  let client = client();
  let cases = [
    r#"{"url":"https://e.com/x","headers":[["Bad Name","v"]]}"#,
    r#"{"url":"https://e.com/x","headers":[["X-Ok","a\r\nInjected: yes"]]}"#,
    r#"{"url":"https://e.com/x","headers":[["Location","https://evil.example"]]}"#,
  ];
  for case in cases {
    let res = client
      .post("/api/links")
      .header(ContentType::JSON)
      .body(case)
      .dispatch();
    assert_eq!(res.status(), Status::BadRequest, "accepted: {case}");
  }
}

#[test]
fn create_link_rejects_too_many_headers() {
  let client = client();
  let headers: Vec<String> = (0..17).map(|i| format!(r#"["X-H{i}","v"]"#)).collect();
  let body = format!(
    r#"{{"url":"https://e.com/x","headers":[{}]}}"#,
    headers.join(",")
  );
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(body)
    .dispatch();
  assert_eq!(res.status(), Status::BadRequest);
  let body: serde_json::Value = res.into_json().expect("json body");
  assert!(body["error"].as_str().unwrap().contains("max 16"));
}

#[test]
fn status_unknown_id_is_404() {
  let client = client();
  let res = client.get("/zzzzzzz/status").dispatch();
  assert_eq!(res.status(), Status::NotFound);
}

#[test]
fn owner_routes_and_auth_metadata_do_not_exist_while_auth_is_off() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/keep"}"#)
    .dispatch();
  let body: serde_json::Value = res.into_json().expect("json body");
  let id = body["id"].as_str().unwrap().to_string();

  assert_eq!(
    client.get("/api/links").dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    client.get("/api/links?all=true").dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    client
      .delete(format!("/api/links/{id}"))
      .dispatch()
      .status(),
    Status::NotFound
  );
  // The anonymous delete must not have removed anything.
  assert_eq!(
    client.get(format!("/{id}")).dispatch().status(),
    Status::SeeOther
  );
  assert_eq!(
    client
      .get("/.well-known/oauth-protected-resource")
      .dispatch()
      .status(),
    Status::NotFound
  );
}

#[test]
fn a_link_without_expiry_never_mentions_one() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/forever"}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Created);
  let body: serde_json::Value = res.into_json().unwrap();
  assert!(body.get("expires_at").is_none(), "{body}");
}

#[test]
fn a_link_with_expiry_redirects_until_then_and_not_after() {
  let client = client();
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/brief", "expires_in": 1}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Created);
  let body: serde_json::Value = res.into_json().unwrap();
  let expires_at = body["expires_at"].as_str().expect("expires_at");
  assert_eq!(
    expires_at.len(),
    "2026-01-02 03:04:05".len(),
    "{expires_at}"
  );
  let short = body["short_url"].as_str().unwrap().to_string();

  assert_eq!(client.get(&short).dispatch().status(), Status::SeeOther);
  std::thread::sleep(std::time::Duration::from_millis(2100));
  // Gone, and indistinguishable from a link that never existed.
  let res = client.get(&short).dispatch();
  assert_eq!(res.status(), Status::NotFound);
  let gone: serde_json::Value = res.into_json().unwrap();
  let never: serde_json::Value = client.get("/zzzzzzz").dispatch().into_json().unwrap();
  assert_eq!(gone, never);
  assert_eq!(
    client.get(format!("{short}/qr")).dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    client.get(format!("{short}/status")).dispatch().status(),
    Status::NotFound
  );
}

#[test]
fn expiry_out_of_range_is_rejected() {
  let client = client();
  for (body, why) in [
    (
      r#"{"url": "https://example.com/x", "expires_in": 0}"#,
      "at least 1",
    ),
    (
      r#"{"url": "https://example.com/x", "expires_in": 315360001}"#,
      "too long",
    ),
  ] {
    let res = client
      .post("/api/links")
      .header(ContentType::JSON)
      .body(body)
      .dispatch();
    assert_eq!(res.status(), Status::BadRequest, "{body}");
    let err: serde_json::Value = res.into_json().unwrap();
    assert!(err["error"].as_str().unwrap().contains(why), "{err}");
  }
  // Ten years exactly is allowed.
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(r#"{"url": "https://example.com/x", "expires_in": 315360000}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Created);
}

fn post(client: &Client, body: &str) -> (Status, serde_json::Value) {
  let res = client
    .post("/api/links")
    .header(ContentType::JSON)
    .body(body)
    .dispatch();
  (res.status(), res.into_json().expect("json body"))
}

fn location(client: &Client, id: &str) -> String {
  let res = client.get(format!("/{id}")).dispatch();
  assert_eq!(res.status(), Status::SeeOther);
  res.headers().get_one("Location").unwrap().to_string()
}

#[test]
fn ref_appends_the_slug_to_the_destination() {
  let client = client();
  let (status, body) = post(&client, r#"{"url": "https://example.com/a", "ref": true}"#);
  assert_eq!(status, Status::Created);
  assert_eq!(body["ref"], "lonk");
  assert_eq!(body["url"], "https://example.com/a");
  let id = body["id"].as_str().unwrap();
  assert_eq!(
    location(&client, id),
    format!("https://example.com/a?lonk={id}")
  );

  // A name chosen for this link; existing query and fragment are kept.
  let (_, body) = post(
    &client,
    r#"{"url": "https://example.com/a?x=1&y=a%20b#top", "ref": "via"}"#,
  );
  assert_eq!(body["ref"], "via");
  let id = body["id"].as_str().unwrap();
  assert_eq!(
    location(&client, id),
    format!("https://example.com/a?x=1&y=a%20b&via={id}#top")
  );
}

#[test]
fn ref_is_off_unless_asked_for() {
  let client = client();
  for body in [
    r#"{"url": "https://example.com/a?x=1"}"#,
    r#"{"url": "https://example.com/a?x=1", "ref": false}"#,
  ] {
    let (status, body) = post(&client, body);
    assert_eq!(status, Status::Created);
    assert!(body.get("ref").is_none());
    assert_eq!(
      location(&client, body["id"].as_str().unwrap()),
      "https://example.com/a?x=1"
    );
  }
}

#[test]
fn ref_rejects_bad_names_and_clashes() {
  let client = client();
  for body in [
    r#"{"url": "https://example.com/a", "ref": "a b"}"#,
    r#"{"url": "https://example.com/a", "ref": "a&b=c"}"#,
    r#"{"url": "https://example.com/a", "ref": ""}"#,
    r#"{"url": "https://example.com/a?lonk=mine", "ref": true}"#,
    r#"{"url": "https://example.com/a?via=mine", "ref": "via"}"#,
  ] {
    let (status, reply) = post(&client, body);
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(!reply["error"].as_str().unwrap().is_empty());
  }
  // A clash is only with the name in use.
  let (status, _) = post(
    &client,
    r#"{"url": "https://example.com/a?lonk=mine", "ref": "via"}"#,
  );
  assert_eq!(status, Status::Created);
}

#[test]
fn the_server_wide_ref_name_is_a_setting() {
  let settings = lonkd::Settings {
    ref_param: "from".to_string(),
    ..lonkd::Settings::default()
  };
  let client = Client::tracked(lonkd::rocket_app_with(":memory:", None, settings)).unwrap();
  let (_, body) = post(&client, r#"{"url": "https://example.com/a", "ref": true}"#);
  assert_eq!(body["ref"], "from");
  let id = body["id"].as_str().unwrap();
  assert_eq!(
    location(&client, id),
    format!("https://example.com/a?from={id}")
  );
}

#[test]
fn metadata_is_refused_and_lookup_is_absent_while_auth_is_off() {
  let client = client();
  let (status, body) = post(
    &client,
    r#"{"url": "https://example.com/a", "metadata": {"order": 7}}"#,
  );
  assert_eq!(status, Status::BadRequest);
  assert_eq!(body["error"], "metadata needs authentication to be on");

  let (_, body) = post(&client, r#"{"url": "https://example.com/a"}"#);
  let id = body["id"].as_str().unwrap();
  assert_eq!(
    client.get(format!("/api/links/{id}")).dispatch().status(),
    Status::NotFound
  );
  assert_eq!(
    client.get("/api/whoami").dispatch().status(),
    Status::NotFound
  ); // Pointers need an admin, and without auth there are none. The setting
     // itself is accepted, so one request body works on any server.
  let (status, body) = post(
    &client,
    r#"{"url": "https://example.com/a", "pointable": true}"#,
  );
  assert_eq!(status, Status::Created);
  let res = client
    .post(format!(
      "/api/links/{}/pointers",
      body["id"].as_str().unwrap()
    ))
    .header(ContentType::JSON)
    .body("{}")
    .dispatch();
  assert_eq!(res.status(), Status::NotFound);
}

#[test]
fn with_auth_off_nobody_chooses_a_slug_unless_the_server_lets_everyone() {
  let body = r#"{"url": "https://example.com/s", "slug": "chosen"}"#;
  let default = client();
  let res = default
    .post("/api/links")
    .header(ContentType::JSON)
    .body(body)
    .dispatch();
  assert_eq!(res.status(), Status::Forbidden);

  let settings = lonkd::Settings {
    custom_slugs: lonkd::SlugPolicy::User,
    ..lonkd::Settings::default()
  };
  let open = Client::tracked(lonkd::rocket_app_with(":memory:", None, settings)).unwrap();
  let res = open
    .post("/api/links")
    .header(ContentType::JSON)
    .body(body)
    .dispatch();
  assert_eq!(res.status(), Status::Created);
  assert_eq!(open.get("/chosen").dispatch().status(), Status::SeeOther);
}

#[test]
fn with_auth_off_there_is_no_audit_log() {
  let client = client();
  assert_eq!(
    client.get("/api/audit").dispatch().status(),
    Status::NotFound
  );
}

#[test]
fn with_auth_off_quotas_and_rates_do_not_apply() {
  let settings = lonkd::Settings {
    max_links_per_owner: Some(1),
    create_rate: Some(lonkd::rate::Rate {
      count: 1,
      per_secs: 3600,
    }),
    ..lonkd::Settings::default()
  };
  let client = Client::tracked(lonkd::rocket_app_with(":memory:", None, settings)).unwrap();
  for _ in 0..3 {
    let res = client
      .post("/api/links")
      .header(ContentType::JSON)
      .body(r#"{"url": "https://example.com/a"}"#)
      .dispatch();
    assert_eq!(res.status(), Status::Created);
  }
}

#[test]
fn bulk_create_works_with_auth_off() {
  let client = client();
  let res = client
    .post("/api/links/bulk")
    .header(ContentType::JSON)
    .body(r#"{"links": [{"url": "https://example.com/a"}, {"url": "ftp://nope"}]}"#)
    .dispatch();
  assert_eq!(res.status(), Status::Ok);
  let results: serde_json::Value = res.into_json().unwrap();
  let id = results[0]["id"].as_str().unwrap();
  assert_eq!(
    client.get(format!("/{id}")).dispatch().status(),
    Status::SeeOther
  );
  assert_eq!(results[1]["status"], 400);
}

#[test]
fn features_tell_a_page_whether_anyone_may_choose_slugs() {
  let default = client();
  let body: serde_json::Value = default.get("/api/features").dispatch().into_json().unwrap();
  assert_eq!(
    body,
    serde_json::json!({"auth": false, "custom_slugs": false})
  );

  let settings = lonkd::Settings {
    custom_slugs: lonkd::SlugPolicy::User,
    ..lonkd::Settings::default()
  };
  let open = Client::tracked(lonkd::rocket_app_with(":memory:", None, settings)).unwrap();
  let body: serde_json::Value = open.get("/api/features").dispatch().into_json().unwrap();
  assert_eq!(
    body,
    serde_json::json!({"auth": false, "custom_slugs": true})
  );
}
