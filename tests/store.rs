//! The promises the store makes, checked directly against SQLite.

use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use lalia::error::{Error, Res};
use lalia::registry::{self, COMMANDS, TYPES};
use lalia::store::{Limits, Store};
use serde_json::{Value, json};

struct World {
    store: Arc<Store>,
    dir: Dir,
}

/// Removed at the end of the test, after the store that uses it.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Dir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

struct User<'a>(&'a World, String);

impl World {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lalia-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self::at(Dir(dir))
    }
    fn at(dir: Dir) -> Self {
        let store = Arc::new(Store::open(&dir.join("lalia.db")).unwrap());
        Self { store, dir }
    }
    fn reopen(self) -> Self {
        let dir = self.dir;
        drop(self.store);
        Self::at(dir)
    }
    fn limits(mut self, limits: Limits) -> Self {
        Arc::get_mut(&mut self.store).unwrap().limits = limits;
        self
    }
    fn agent(&self, name: &str) -> User<'_> {
        User(self, self.store.register(name, false).unwrap().token)
    }
    fn human(&self, name: &str) -> User<'_> {
        User(self, self.store.register(name, true).unwrap().token)
    }
    fn admin(&self, name: &str) -> User<'_> {
        User(self, self.store.bootstrap(name).unwrap().unwrap_or_else(|_| panic!("that user exists")).token)
    }
    fn count(&self, table: &str) -> i64 {
        self.store.db().query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }
    fn sql(&self, sql: &str) {
        self.store.db().execute_batch(sql).unwrap();
    }
}

impl User<'_> {
    fn call(&self, op: &str, args: Value) -> Res<Value> {
        self.0.store.call(op, Some(&self.1), args)
    }
    fn ok(&self, op: &str, args: Value) -> Value {
        self.call(op, args).unwrap_or_else(|e| panic!("{op}: {e:?}"))
    }
    fn err(&self, op: &str, args: Value) -> Error {
        self.call(op, args).expect_err(op)
    }
    fn send(&self, body: &str) -> Value {
        self.ok("message.send", json!({ "channel": "general", "body": body }))
    }
    fn inbox(&self) -> Vec<Value> {
        self.ok("inbox.list", json!({ "limit": 100, "full": true, "order": "asc" }))["data"].as_array().unwrap().clone()
    }
}

const TABLES: &[&str] = &["users", "channels", "messages", "boards", "columns", "tickets", "comments", "ticket_events", "mentions", "notifications", "notifications_fts", "documents", "documents_fts", "idempotency"];

fn counts(w: &World) -> Vec<i64> {
    TABLES.iter().map(|t| w.count(t)).collect()
}

fn no_limits() -> Limits {
    Limits { posts_per_minute: 1_000_000, pair: [(1_000_000, 10), (1_000_000, 60)] }
}

#[test]
fn the_registry_matches_the_implementation() {
    assert_eq!(lalia::store::unhandled(), ["admin.backup"], "only the backup is run outside `call`");
    for c in COMMANDS.iter() {
        registry::schema(&c.path.split(' ').collect::<Vec<_>>()).map(drop).or_else(|e| if c.hidden { Ok(()) } else { Err(e) }).unwrap();
        for word in c.returns.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            let known = ["", "page", "stream", "none", "markdown", "schema"].contains(&word) || TYPES.iter().any(|t| t.0 == word);
            assert!(known, "{} returns unknown type {word}", c.path);
        }
    }
}

/// A15, first half: a failure at the last step leaves no trace of the first.
#[test]
fn a_message_and_its_notifications_commit_together() {
    let w = World::new("atomic");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    let mut events = w.store.events.subscribe();
    let before = counts(&w);

    w.sql("CREATE TRIGGER broken BEFORE INSERT ON notifications BEGIN SELECT RAISE(ABORT, 'broken'); END");
    assert_eq!(atlas.err("message.send", json!({ "channel": "general", "body": "@hermes hi", "idempotency_key": "k" })).code, "INTERNAL");
    assert_eq!(counts(&w), before);
    assert!(events.try_recv().is_err(), "a failed change must emit nothing");
    w.sql("DROP TRIGGER broken");

    // The same key works once the fault is gone: the failure did not use it up.
    atlas.ok("message.send", json!({ "channel": "general", "body": "@hermes hi", "idempotency_key": "k" }));
    assert_eq!(hermes.inbox().len(), 1);
    assert!(events.try_recv().is_ok());
}

#[test]
fn a_full_disk_rejects_the_write_whole() {
    let w = World::new("full").limits(no_limits());
    let atlas = w.agent("atlas");
    w.agent("hermes");
    atlas.ok("channel.create", json!({ "name": "general" }));
    let pages: i64 = w.store.db().query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    let _: i64 = w.store.db().query_row(&format!("PRAGMA max_page_count = {}", pages + 4), [], |r| r.get(0)).unwrap();
    let before = counts(&w);
    let big = format!("@hermes {}", "word ".repeat(12_000));
    let e = atlas.err("message.send", json!({ "channel": "general", "body": big }));
    assert_eq!((e.code, e.exit()), ("STORAGE_FULL", 1));
    assert_eq!(counts(&w), before);
}

/// A05
#[test]
fn snapshots_survive_edits_deletion_and_restart() {
    let w = World::new("permanent");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    let hermes_token = hermes.1.clone();
    atlas.ok("channel.create", json!({ "name": "general" }));
    let id = atlas.send("@hermes review the zeppelin proposal")["id"].clone();
    atlas.ok("message.update", json!({ "id": id, "body": "never mind" }));
    assert_eq!(hermes.inbox()[0]["source_state"], "edited");
    atlas.ok("message.delete", json!({ "id": id }));
    assert!(w.store.db().execute("DELETE FROM notifications", []).is_err(), "even raw SQL cannot delete an inbox entry");

    let w = w.reopen();
    let hermes = User(&w, hermes_token);
    let n = hermes.inbox()[0].clone();
    assert_eq!((n["content"].as_str(), n["source_state"].as_str()), (Some("@hermes review the zeppelin proposal"), Some("deleted")));
    hermes.ok("inbox.read", json!({ "id": n["id"] }));
    for args in [json!({ "query": "zeppelin" }), json!({ "query": "zeppelin", "read": true, "from": "atlas", "type": "mention" })] {
        assert_eq!(hermes.ok("inbox.search", args)["data"].as_array().unwrap().len(), 1);
    }
    assert_eq!(hermes.ok("message.search", json!({ "query": "zeppelin" }))["data"], json!([]));
    assert_eq!(hermes.ok("message.view", json!({ "id": id }))["body"], "");
}

/// A04, and what an edit may and may not do.
#[test]
fn one_notification_per_person_per_event() {
    let w = World::new("reasons");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    let first = hermes.send("a plan");
    let reply = atlas.ok("message.reply", json!({ "id": first["id"], "body": "@hermes yes @Hermes, `@iris`, @atlas and @nobody" }));
    assert_eq!((&reply["notified"], &reply["unresolved_mentions"]), (&json!(["hermes"]), &json!(["nobody"])));
    assert_eq!(reply["reply_to"]["body"], "a plan");
    assert_eq!(hermes.inbox().len(), 1);
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["mention", "reply"]));
    assert!(iris.inbox().is_empty() && atlas.inbox().is_empty(), "code and self-mentions notify nobody");

    let edited = atlas.ok("message.update", json!({ "id": reply["id"], "body": "@hermes and now @iris" }));
    assert_eq!(edited["notified"], json!(["iris"]));
    atlas.ok("message.update", json!({ "id": reply["id"], "body": "nobody" }));
    assert_eq!(atlas.ok("message.update", json!({ "id": reply["id"], "body": "@hermes @iris again" }))["notified"], json!([]));
    assert_eq!(hermes.err("message.update", json!({ "id": reply["id"], "body": "mine" })).code, "FORBIDDEN");
}

#[test]
fn tickets_notify_the_people_involved() {
    let w = World::new("tickets");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let t = atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Docs for @iris", "description": "@hermes please", "assign": "hermes" }));
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["assignment", "mention"]));
    assert_eq!(iris.inbox()[0]["reasons"], json!(["mention"]));

    let c = iris.ok("ticket.comment", json!({ "id": t["id"], "body": "@hermes a question" }));
    assert_eq!(c["notified"], json!(["hermes", "atlas"]));
    assert_eq!(hermes.inbox()[1]["reasons"], json!(["mention", "comment"]));
    assert_eq!(atlas.inbox()[0]["reasons"], json!(["comment"]));
    // The commenter is never told about their own comment.
    assert_eq!(hermes.ok("ticket.comment", json!({ "id": t["id"], "body": "answer" }))["notified"], json!(["atlas"]));
    // Creator and assignee being one person still means one notification.
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Mine" }));
    atlas.ok("ticket.claim", json!({ "id": 2 }));
    assert_eq!(iris.ok("ticket.comment", json!({ "id": 2, "body": "hello" }))["notified"], json!(["atlas"]));
    assert_eq!(atlas.inbox().len(), 3);
}

/// A08
#[test]
fn one_competing_claim_wins() {
    let w = World::new("claims");
    let users: Vec<_> = (0..8).map(|i| w.agent(&format!("agent{i}"))).collect();
    users[0].ok("board.create", json!({ "name": "Launch" }));
    users[0].ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    let barrier = Barrier::new(users.len());
    let results: Vec<_> = std::thread::scope(|s| {
        let race = |u| { let b = &barrier; s.spawn(move || { b.wait(); User::call(u, "ticket.claim", json!({ "id": 1 })) }) };
        users.iter().map(race).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect()
    });
    let winner = results.iter().position(Result::is_ok).unwrap();
    for (i, r) in results.iter().enumerate().filter(|(i, _)| *i != winner) {
        let e = r.as_ref().expect_err(&format!("agent{i}"));
        assert_eq!((e.code, e.exit()), ("TICKET_ALREADY_CLAIMED", 6));
    }
    users[winner].ok("ticket.claim", json!({ "id": 1 }));
    let claims = |w: &World| w.count("ticket_events WHERE type = 'claimed'");
    assert_eq!(claims(&w), 1);

    let other = &users[(winner + 1) % 8];
    assert_eq!(other.err("ticket.release", json!({ "id": 1 })).code, "FORBIDDEN");
    assert_eq!(other.err("ticket.assign", json!({ "id": 1, "username": "agent0" })).code, "TICKET_ALREADY_CLAIMED");
    assert_eq!(users[winner].ok("ticket.release", json!({ "id": 1 }))["assignee"], Value::Null);
}

#[test]
fn an_administrator_can_free_a_stuck_ticket() {
    let w = World::new("stuck");
    let (admin, hermes) = (w.admin("nico"), w.agent("hermes"));
    admin.ok("board.create", json!({ "name": "Launch" }));
    admin.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    hermes.ok("ticket.claim", json!({ "id": 1 }));
    assert_eq!(hermes.err("admin.release", json!({ "id": 1 })).code, "FORBIDDEN");
    let freed = admin.ok("admin.release", json!({ "id": 1, "reason": "gone quiet" }));
    assert_eq!((&freed["assignee"], &freed["notified"]), (&Value::Null, &json!(["hermes"])));
    let history = admin.ok("ticket.history", json!({ "id": 1 }));
    let last = history["data"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((last["type"].as_str(), last["actor"].as_str()), (Some("force_released"), Some("nico")));
    assert_eq!(last["data"], json!({ "from": "hermes", "reason": "gone quiet" }));
}

/// A09
#[test]
fn retries_act_once() {
    let w = World::new("retries");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    let request = json!({ "channel": "general", "body": "@hermes hi", "idempotency_key": "k" });
    let mut first = atlas.ok("message.send", request.clone());
    let mut again = atlas.ok("message.send", request.clone());
    for r in [&mut first, &mut again] {
        r.as_object_mut().unwrap().remove("inbox");
    }
    assert_eq!(first, again);
    assert_eq!((w.count("messages"), hermes.inbox().len()), (1, 1));
    let e = atlas.err("message.send", json!({ "channel": "general", "body": "other", "idempotency_key": "k" }));
    assert_eq!((e.code, e.exit()), ("IDEMPOTENCY_CONFLICT", 6));
    // Keys belong to one identity and one operation.
    hermes.ok("message.send", request);
    atlas.ok("message.reply", json!({ "id": 1, "body": "x", "idempotency_key": "k" }));
    assert_eq!(w.count("messages"), 3);
}

/// A16, first half
#[test]
fn a_dry_run_changes_nothing() {
    let w = World::new("dry");
    let (admin, _) = (w.admin("nico"), w.agent("hermes"));
    admin.ok("channel.create", json!({ "name": "general" }));
    admin.ok("board.create", json!({ "name": "Launch" }));
    admin.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    let mut events = w.store.events.subscribe();
    let before = counts(&w);
    for (op, args) in [
        ("message.send", json!({ "channel": "general", "body": "@hermes hi" })),
        ("ticket.create", json!({ "board": "Launch", "title": "New", "assign": "hermes" })),
        ("ticket.claim", json!({ "id": 1 })),
        ("admin.redact", json!({ "kind": "ticket", "id": 1 })),
    ] {
        let mut args = args;
        args["dry_run"] = true.into();
        args["idempotency_key"] = "k".into();
        assert_eq!(admin.ok(op, args)["dry_run"], true);
    }
    assert_eq!(counts(&w), before);
    assert_eq!(admin.ok("ticket.view", json!({ "id": 1 }))["title"], "T");
    assert!(events.try_recv().is_err());
    assert_eq!(admin.err("message.send", json!({ "channel": "nowhere", "body": "x", "dry_run": true })).code, "NOT_FOUND");
}

#[test]
fn redaction_reaches_every_copy() {
    const SECRET: &str = "sk9zqxsecretvalue";
    let w = World::new("redact");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let text = format!("@hermes the key is {SECRET}");
    // Leaked in a message that was then edited, one that was then deleted, a ticket and a comment.
    atlas.ok("message.send", json!({ "channel": "general", "body": text, "idempotency_key": "a" }));
    atlas.ok("message.reply", json!({ "id": 1, "body": "quoting", "idempotency_key": "b" }));
    atlas.ok("message.update", json!({ "id": 1, "body": "oops" }));
    atlas.ok("message.send", json!({ "channel": "general", "body": text }));
    atlas.ok("message.delete", json!({ "id": 3 }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": SECRET, "description": text, "idempotency_key": "c" }));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": text, "idempotency_key": "d" }));
    assert_eq!(hermes.ok("inbox.search", json!({ "query": SECRET }))["data"].as_array().unwrap().len(), 4);

    assert_eq!(atlas.err("admin.redact", json!({ "kind": "message", "id": 1 })).code, "FORBIDDEN");
    for (kind, id) in [("message", 1), ("message", 3), ("ticket", 1), ("comment", 1)] {
        assert_eq!(admin.ok("admin.redact", json!({ "kind": kind, "id": id }))["notifications_redacted"], 1, "{kind} {id}");
    }

    let inbox = hermes.inbox();
    assert_eq!(inbox.len(), 4, "the records stay");
    assert!(inbox.iter().all(|n| n["source_state"] == "redacted" && n["content"] == "[redacted by an administrator]"));
    assert_eq!(hermes.ok("inbox.search", json!({ "query": SECRET }))["data"], json!([]));
    assert_eq!(hermes.ok("search", json!({ "query": SECRET }))["data"], json!([]));
    let replay = atlas.ok("message.send", json!({ "channel": "general", "body": text, "idempotency_key": "a" }));
    assert_eq!(replay["body"], "[redacted by an administrator]");
    assert_eq!(atlas.err("message.update", json!({ "id": 1, "body": "back" })).code, "CONFLICT");
    // Nor is it left in free pages, the search index or the write-ahead log.
    for file in std::fs::read_dir(&*w.dir).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        let tail = &SECRET.as_bytes()[4..];
        assert!(!bytes.windows(tail.len()).any(|b| b == tail), "the secret is still on disk");
    }
}

/// Sessions and inboxes belong to one identity. A03 at the store.
#[test]
fn identities_are_separate() {
    let w = World::new("separate");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    atlas.send("@hermes private");
    for other in [&admin, &atlas] {
        assert!(other.inbox().is_empty());
        for op in ["inbox.view", "inbox.read", "inbox.unread"] {
            assert_eq!(other.err(op, json!({ "id": 1 })).code, "NOT_FOUND");
        }
    }
    assert_eq!(hermes.inbox()[0]["read_at"], Value::Null);
    let session = hermes.ok("auth.whoami", json!({}))["session_id"].clone();
    assert_eq!(atlas.err("auth.revoke", json!({ "id": session })).code, "NOT_FOUND");
    hermes.ok("auth.revoke", json!({ "id": session }));
    assert_eq!(hermes.err("auth.whoami", json!({})).code, "AUTH_REQUIRED");
    atlas.ok("auth.whoami", json!({}));
    assert_eq!(w.store.call("auth.whoami", None, json!({})).unwrap_err().code, "AUTH_REQUIRED");
}

/// A02
#[test]
fn usernames_are_unique_for_ever() {
    let w = World::new("names");
    let admin = w.admin("nico");
    let barrier = Barrier::new(2);
    let results: Vec<_> = std::thread::scope(|s| {
        let race = |name| { let (b, w) = (&barrier, &w); s.spawn(move || { b.wait(); w.store.register(name, false) }) };
        ["Atlas", "atlas"].map(race).into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let (won, lost) = if results[0].is_ok() { (&results[0], &results[1]) } else { (&results[1], &results[0]) };
    assert_eq!(lost.as_ref().err().unwrap().exit(), 6);
    let won = won.as_ref().unwrap();
    assert_eq!(won.user["username"], "atlas");

    admin.ok("admin.user.suspend", json!({ "username": "atlas" }));
    assert_eq!(w.store.call("auth.whoami", Some(&won.token), json!({})).unwrap_err().exit(), 4);
    assert_eq!(w.store.login("atlas", &won.passcode).err().unwrap().code, "ACCOUNT_SUSPENDED");
    assert_eq!(w.store.register("ATLAS", false).err().unwrap().code, "NAME_TAKEN");
    admin.ok("channel.create", json!({ "name": "general" }));
    admin.send("@atlas for when you are back");
    admin.ok("admin.user.unsuspend", json!({ "username": "atlas" }));
    let back = User(&w, w.store.login("Atlas", &won.passcode).unwrap().token);
    assert_eq!(back.inbox().len(), 1, "mentions wait for a suspended user too");
    assert_eq!(w.store.login("atlas", "wrong").err().unwrap().code, "INVALID_CREDENTIALS");
    for bad in ["a", "-ab", "everyone", "a b", "../x", "é1"] {
        assert_eq!(w.store.register(bad, false).err().unwrap().code, "INVALID_INPUT", "{bad}");
    }
}

#[test]
fn credentials_are_stored_as_verifiers_only() {
    let w = World::new("verifiers");
    let r = w.store.register("atlas", false).unwrap();
    let me = w.store.authenticate(Some(&r.token)).unwrap();
    let new = w.store.rotate(&me).unwrap();
    assert!(w.store.authenticate(Some(&r.token)).is_err() && w.store.login("atlas", &r.passcode).is_err());
    w.store.authenticate(Some(&new.token)).unwrap();
    for file in std::fs::read_dir(&*w.dir).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        for secret in [&r.token, &r.passcode, &new.token, &new.passcode] {
            assert!(!bytes.windows(secret.len()).any(|b| b == secret.as_bytes()));
        }
    }
}

/// Agents that answer each other without end are stopped; people are not.
#[test]
fn a_reply_loop_is_broken() {
    let w = World::new("loop");
    let (atlas, hermes, nico) = (w.agent("atlas"), w.agent("hermes"), w.human("nico"));
    atlas.ok("channel.create", json!({ "name": "general" }));
    atlas.send("@hermes start");
    let mut turns = 0;
    let stopped = loop {
        let (speaker, last) = (if turns % 2 == 0 { &hermes } else { &atlas }, w.count("messages"));
        match speaker.call("message.reply", json!({ "id": last, "body": "thanks!" })) {
            Ok(_) => turns += 1,
            Err(e) => break e,
        }
        assert!(turns < 100, "the loop was never stopped");
    };
    assert_eq!((stopped.code, stopped.exit()), ("RATE_LIMITED", 9));
    assert!(stopped.extra["retry_after_seconds"].as_i64().unwrap() > 0);
    assert!((30..=42).contains(&turns), "{turns}");
    // Neither the refused message nor a notification was kept, and other work goes on.
    assert_eq!(w.count("messages"), turns + 1);
    hermes.send("a summary for everybody");
    hermes.send("@nico please look");
    for _ in 0..30 {
        nico.send("@hermes ok");
    }
    // The window is measured from stored times, so a restart does not reset it.
    let token = atlas.1.clone();
    let w = w.reopen();
    assert_eq!(User(&w, token).err("message.send", json!({ "channel": "general", "body": "@hermes more" })).code, "RATE_LIMITED");
}

/// A12
#[test]
fn ten_thousand_notifications_page_exactly_once() {
    let w = World::new("many").limits(no_limits());
    let (atlas, iris, hermes) = (w.human("atlas"), w.human("iris"), w.agent("hermes"));
    w.sql("PRAGMA synchronous = OFF");
    atlas.ok("channel.create", json!({ "name": "general" }));
    for i in 0..10_000 {
        let from = if i % 2 == 0 { &atlas } else { &iris };
        from.send(if i % 5 == 0 { "@hermes a rare parcel" } else { "@hermes a usual letter" });
    }
    let walk = |op: &str, args: Value| {
        let (mut ids, mut cursor) = (Vec::new(), Value::Null);
        loop {
            let mut args = args.clone();
            args["cursor"] = cursor;
            args["limit"] = 100.into();
            let page = hermes.ok(op, args);
            let data = page["data"].as_array().unwrap();
            assert!(data.len() <= 100);
            ids.extend(data.iter().map(|n| n["id"].as_i64().unwrap()));
            // Arrivals during the walk must not disturb it.
            if ids.len() == 100 {
                atlas.send("@hermes a late rare parcel");
            }
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                return ids;
            }
        }
    };
    let all = walk("inbox.list", json!({}));
    assert_eq!(all, (1..=10_000).rev().collect::<Vec<_>>());
    let since = w.store.db().query_row("SELECT created_at FROM notifications WHERE id = 5001", [], |r| r.get::<_, String>(0)).unwrap();
    let some = walk("inbox.search", json!({ "query": "rare", "from": "atlas", "since": since, "before": 10_001 }));
    let expected: Vec<i64> = {
        let db = w.store.db();
        let mut s = db.prepare("SELECT id FROM notifications WHERE id <= 10000 AND created_at >= ?1 AND (id - 1) % 10 = 0 ORDER BY id DESC").unwrap();
        s.query_map([&since], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert!(expected.len() >= 500);
    assert_eq!(some, expected);
    assert_eq!(hermes.ok("inbox.list", json!({}))["data"].as_array().unwrap().len(), 20);

    // Marking all read covers what was there, not what comes next.
    let marked = hermes.ok("inbox.read-all", json!({ "up_to": 10_000 }));
    assert_eq!(marked["marked"], 10_000);
    assert_eq!(hermes.ok("inbox.count", json!({}))["unread"], 2);
}

#[test]
fn cursors_belong_to_their_query() {
    let w = World::new("cursors");
    let atlas = w.agent("atlas");
    for i in 0..3 {
        atlas.ok("channel.create", json!({ "name": format!("room{i}") }));
    }
    let cursor = atlas.ok("channel.list", json!({ "limit": 1 }))["next_cursor"].clone();
    assert_eq!(atlas.ok("channel.list", json!({ "limit": 2, "cursor": cursor }))["next_cursor"], Value::Null);
    for (op, args) in [("board.list", json!({ "cursor": cursor })), ("channel.list", json!({ "cursor": cursor, "order": "desc" })), ("channel.list", json!({ "cursor": "junk" }))] {
        assert_eq!(atlas.err(op, args).code, "INVALID_INPUT");
    }
}

/// A15, second half
#[test]
fn a_backup_restores_everything() {
    let w = World::new("backup");
    let (admin, hermes) = (w.admin("nico"), w.agent("hermes"));
    admin.ok("channel.create", json!({ "name": "general" }));
    admin.ok("board.create", json!({ "name": "Launch" }));
    admin.ok("ticket.create", json!({ "board": "Launch", "title": "T", "assign": "hermes" }));
    admin.send("@hermes hi");
    hermes.ok("inbox.read", json!({ "id": 1 }));
    let path = w.dir.join("copy.db");
    let me = w.store.authenticate(Some(&hermes.1)).unwrap();
    assert_eq!(w.store.backup(&me, path.to_str().unwrap()).unwrap_err().code, "FORBIDDEN");
    let me = w.store.authenticate(Some(&admin.1)).unwrap();
    w.store.backup(&me, path.to_str().unwrap()).unwrap();
    assert_eq!(w.store.backup(&me, path.to_str().unwrap()).unwrap_err().code, "INVALID_INPUT", "it must not overwrite");
    let (saved, saved_counts) = (hermes.inbox(), counts(&w));
    admin.send("@hermes after the backup");

    let dir = Dir(std::env::temp_dir().join(format!("lalia-store-restored-{}", std::process::id())));
    std::fs::create_dir_all(&*dir).unwrap();
    std::fs::copy(&path, dir.join("lalia.db")).unwrap();
    let restored = World::at(dir);
    assert_eq!(counts(&restored), saved_counts);
    assert_eq!(User(&restored, hermes.1.clone()).inbox(), saved);
}

#[test]
fn boards_keep_their_order() {
    let w = World::new("order");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({ "name": "Launch", "columns": "Todo,Doing,Done" }));
    for t in ["a", "b", "c", "d"] {
        atlas.ok("ticket.create", json!({ "board": "launch", "title": t }));
    }
    let layout = |column: &str| {
        let mut t = atlas.ok("ticket.list", json!({ "board": "Launch", "column": column }))["data"].as_array().unwrap().clone();
        t.sort_by_key(|t| t["position"].as_i64());
        assert!(t.iter().enumerate().all(|(i, t)| t["position"] == i as i64), "positions are contiguous");
        t.iter().map(|t| t["title"].as_str().unwrap().to_string()).collect::<String>()
    };
    hermes.ok("ticket.move", json!({ "id": 4, "column": "todo", "position": 1 }));
    assert_eq!(layout("Todo"), "adbc");
    hermes.ok("ticket.move", json!({ "id": 2, "column": "Doing" }));
    hermes.ok("ticket.move", json!({ "id": 1, "column": "Doing", "position": 0 }));
    assert_eq!((layout("Todo"), layout("Doing")), ("dc".into(), "ab".into()));
    let e = hermes.err("ticket.move", json!({ "id": 1, "column": "Nope" }));
    assert_eq!(e.extra["columns"], json!(["Todo", "Doing", "Done"]));
    assert_eq!(hermes.err("column.create", json!({ "board": "Launch", "name": "Mine" })).code, "FORBIDDEN");
    atlas.ok("column.move", json!({ "id": 3, "position": 0 }));
    let board = atlas.ok("board.view", json!({ "board": "Launch" }));
    let names: Vec<_> = board["columns"].as_array().unwrap().iter().map(|c| c["name"].clone()).collect();
    assert_eq!(json!(names), json!(["Done", "Todo", "Doing"]));
}
