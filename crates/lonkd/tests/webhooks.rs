//! Webhooks: what is queued for which change, and how it is delivered.

use lonkd::db::{Db, Extras, Owner};
use lonkd::webhook::{deliver_due, signature, Webhook};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

const ALICE: Owner<'static> = Owner {
  sub: "sub-alice",
  client: "machine-a",
};
const ADMIN: Owner<'static> = Owner {
  sub: "sub-admin",
  client: "ops",
};
const SECRET: &str = "a-shared-secret-of-enough-length";

fn db(metadata: bool) -> Db {
  let db = Db::open(":memory:").unwrap();
  db.enable_webhooks(metadata);
  db
}

fn queued(db: &Db) -> Vec<Value> {
  db.due_webhooks(100)
    .unwrap()
    .iter()
    .map(|d| serde_json::from_str(&d.body).unwrap())
    .collect()
}

fn pointable(expires_at: Option<i64>) -> Extras<'static> {
  Extras {
    expires_at,
    metadata: Some(r#"{"order":7}"#),
    pointable: true,
    ..Extras::default()
  }
}

/// One request the receiver got: (headers, body).
type Got = (Vec<(String, String)>, String);

/// A receiver that answers each request with the next status in `statuses`.
fn receiver(statuses: Vec<u16>) -> (String, mpsc::Receiver<Got>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/hook", listener.local_addr().unwrap());
  let (tx, rx) = mpsc::channel();
  std::thread::spawn(move || {
    for status in statuses {
      let Ok((stream, _)) = listener.accept() else {
        return;
      };
      let mut reader = BufReader::new(stream);
      let mut headers = Vec::new();
      let mut length = 0;
      let mut line = String::new();
      reader.read_line(&mut line).unwrap(); // request line
      loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(": ") else {
          break;
        };
        if name.eq_ignore_ascii_case("content-length") {
          length = value.parse().unwrap();
        }
        headers.push((name.to_ascii_lowercase(), value.to_string()));
      }
      let mut body = vec![0; length];
      reader.read_exact(&mut body).unwrap();
      let _ = tx.send((headers, String::from_utf8(body).unwrap()));
      let mut stream = reader.into_inner();
      let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
      );
    }
  });
  (url, rx)
}

fn header<'a>(got: &'a Got, name: &str) -> &'a str {
  &got.0.iter().find(|(n, _)| n == name).unwrap().1
}

#[test]
fn each_change_queues_one_event_without_the_destination() {
  let db = db(false);
  let url = "https://example.com/secret?token=1";
  let headers = r#"[["X-Private","1"]]"#;
  assert!(db
    .insert_with("orig001", url, headers, Some(ALICE), pointable(None))
    .unwrap());
  db.insert_pointer("ptr0001", "orig001", ADMIN, None)
    .unwrap();
  assert!(db.set_disabled("orig001", false, ALICE).unwrap());
  assert!(!db.set_disabled("orig001", false, ALICE).unwrap()); // no change, no event
  assert!(db.set_disabled("orig001", true, ADMIN).unwrap());
  assert!(db.delete_as("orig001", Some(ADMIN)).unwrap());

  let events = queued(&db);
  let names: Vec<&str> = events
    .iter()
    .map(|e| e["event"].as_str().unwrap())
    .collect();
  assert_eq!(
    names,
    vec![
      "link.created",
      "pointer.created",
      "link.disabled",
      "link.enabled",
      "link.deleted"
    ]
  );
  assert_eq!(events[0]["link"]["id"], "orig001");
  assert_eq!(events[0]["link"]["owner_sub"], "sub-alice");
  assert_eq!(events[0]["link"]["owner_client"], "machine-a");
  assert_eq!(events[0]["actor"]["sub"], "sub-alice");
  assert_eq!(events[0]["at"].as_str().unwrap().len(), 19);
  assert_eq!(events[1]["link"]["id"], "ptr0001");
  assert_eq!(events[1]["link"]["points_to"], "orig001");
  // A deleted link is still described, as it was, and by whom it went.
  assert_eq!(events[4]["link"]["owner_sub"], "sub-alice");
  assert_eq!(events[4]["actor"]["sub"], "sub-admin");
  // Nothing a link carries is in any of them unless the operator asks.
  let text = serde_json::to_string(&events).unwrap();
  for private in ["example.com", "token=1", "X-Private", "order", "metadata"] {
    assert!(!text.contains(private), "{private} in {text}");
  }
}

#[test]
fn metadata_is_sent_only_when_the_operator_says_so() {
  let db = db(true);
  assert!(db
    .insert_with(
      "orig001",
      "https://example.com/",
      "[]",
      Some(ALICE),
      pointable(None)
    )
    .unwrap());
  assert!(db
    .insert("bare001", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  let events = queued(&db);
  assert_eq!(events[0]["link"]["metadata"]["order"], 7);
  assert!(events[1]["link"]["metadata"].is_null());
}

#[test]
fn nothing_is_queued_while_webhooks_are_off() {
  let db = Db::open(":memory:").unwrap();
  assert!(db
    .insert("abc1234", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  assert!(db.delete_as("abc1234", Some(ALICE)).unwrap());
  assert!(db.due_webhooks(100).unwrap().is_empty());
}

#[test]
fn expiry_and_purging_are_announced_once_each() {
  let db = db(false);
  let past = lonkd::db::now() - 40 * 86_400;
  let future = lonkd::db::now() + 3600;
  for (id, at) in [
    ("past001", Some(past)),
    ("soon001", Some(future)),
    ("ever001", None),
  ] {
    assert!(db
      .insert(id, "https://example.com/", "[]", Some(ALICE), at)
      .unwrap());
  }
  let before = queued(&db).len();
  assert_eq!(db.announce_expired(500).unwrap(), 1);
  assert_eq!(db.announce_expired(500).unwrap(), 0);
  let settings = lonkd::Settings {
    purge_expired_after: Some(30 * 86_400),
    ..lonkd::Settings::default()
  };
  lonkd::housekeep(&db, &settings);
  let events = queued(&db);
  let late: Vec<(&str, &str)> = events[before..]
    .iter()
    .map(|e| {
      (
        e["event"].as_str().unwrap(),
        e["link"]["id"].as_str().unwrap(),
      )
    })
    .collect();
  assert_eq!(
    late,
    vec![("link.expired", "past001"), ("link.purged", "past001")]
  );
  assert!(events.last().unwrap()["actor"].is_null());
}

#[test]
fn a_delivery_is_signed_and_forgotten_once_accepted() {
  let db = db(false);
  assert!(db
    .insert("abc1234", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  let (url, rx) = receiver(vec![204]);
  let hook = Webhook::new(url, Some(SECRET.into()), false).unwrap();
  assert_eq!(deliver_due(&db, &hook), 1);
  assert!(db.due_webhooks(100).unwrap().is_empty());

  let got = rx.recv().unwrap();
  assert_eq!(header(&got, "lonk-event"), "link.created");
  assert_eq!(header(&got, "content-type"), "application/json");
  assert!(header(&got, "lonk-delivery").parse::<i64>().is_ok());
  // The receiver can check the signature with the secret alone.
  let sent = header(&got, "lonk-signature");
  let at: i64 = sent
    .strip_prefix("t=")
    .and_then(|rest| rest.split(',').next())
    .unwrap()
    .parse()
    .unwrap();
  assert_eq!(sent, signature(SECRET, at, &got.1));
  assert!((lonkd::db::now() - at).abs() <= 5);
  let body: Value = serde_json::from_str(&got.1).unwrap();
  assert_eq!(body["link"]["id"], "abc1234");
}

#[test]
fn a_refused_delivery_is_kept_and_retried_later() {
  let db = db(false);
  assert!(db
    .insert("abc1234", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  let (url, rx) = receiver(vec![500]);
  let hook = Webhook::new(url, Some(SECRET.into()), false).unwrap();
  assert_eq!(deliver_due(&db, &hook), 0);
  assert!(rx.recv().is_ok());
  // Still queued, but not due until the backoff has passed.
  assert!(db.due_webhooks(100).unwrap().is_empty());
  assert_eq!(deliver_due(&db, &hook), 0);
  assert_eq!(lonkd::webhook::backoff(0), 30);
  assert_eq!(lonkd::webhook::backoff(9), 3600);

  // A receiver that is not there at all is the same.
  let nowhere = Webhook::new("http://127.0.0.1:1/".into(), Some(SECRET.into()), false).unwrap();
  assert!(db
    .insert("def5678", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  assert_eq!(deliver_due(&db, &nowhere), 0);
  assert!(db.due_webhooks(100).unwrap().is_empty());
}

#[test]
fn a_running_server_delivers_by_itself() {
  let (url, rx) = receiver(vec![200]);
  let settings = lonkd::Settings {
    webhook: Some(Webhook::new(url, Some(SECRET.into()), false).unwrap()),
    ..lonkd::Settings::default()
  };
  let client =
    rocket::local::blocking::Client::tracked(lonkd::rocket_app_with(":memory:", None, settings))
      .unwrap();
  let res = client
    .post("/api/links")
    .header(rocket::http::ContentType::JSON)
    .body(r#"{"url": "https://example.com/a"}"#)
    .dispatch();
  assert_eq!(res.status(), rocket::http::Status::Created);
  let made: Value = res.into_json().unwrap();
  let got = rx
    .recv_timeout(std::time::Duration::from_secs(15))
    .expect("the webhook was called");
  let body: Value = serde_json::from_str(&got.1).unwrap();
  assert_eq!(body["event"], "link.created");
  assert_eq!(body["link"]["id"], made["id"]);
  // With auth off there is no owner and no actor to name.
  assert!(body["link"]["owner_sub"].is_null() && body["actor"].is_null());
}

#[test]
fn delivery_ids_are_not_reused_once_the_queue_drains() {
  let db = db(false);
  let (url, rx) = receiver(vec![200, 200]);
  let hook = Webhook::new(url, Some(SECRET.into()), false).unwrap();
  let mut ids = Vec::new();
  for slug in ["abc1234", "def5678"] {
    assert!(db
      .insert(slug, "https://example.com/", "[]", Some(ALICE), None)
      .unwrap());
    assert_eq!(deliver_due(&db, &hook), 1);
    assert!(db.due_webhooks(100).unwrap().is_empty());
    ids.push(header(&rx.recv().unwrap(), "lonk-delivery").to_string());
  }
  assert_ne!(ids[0], ids[1]);
}

#[test]
fn a_delivery_older_than_a_day_is_dropped_without_being_sent() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("lonk.db");
  let db = Db::open(path.to_str().unwrap()).unwrap();
  db.enable_webhooks(false);
  assert!(db
    .insert("abc1234", "https://example.com/", "[]", Some(ALICE), None)
    .unwrap());
  rusqlite::Connection::open(&path)
    .unwrap()
    .execute(
      "UPDATE webhook_outbox SET created_at = created_at - 2 * 86400",
      [],
    )
    .unwrap();
  // A receiver that would accept it, and must never be asked.
  let (url, rx) = receiver(vec![200]);
  let hook = Webhook::new(url, Some(SECRET.into()), false).unwrap();
  assert_eq!(deliver_due(&db, &hook), 0);
  assert!(db.due_webhooks(100).unwrap().is_empty());
  assert!(rx.try_recv().is_err());
}
