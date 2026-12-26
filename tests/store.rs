//! The promises the store makes, checked directly against SQLite.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use lalia::error::{Error, Res};
use lalia::registry::{self, COMMANDS, TYPES};
use lalia::store::{Listener, Limits, Store};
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
    /// Before an upgrade, a test restores the old schema. Handle fields common to all later formats here.
    fn reopen(self) -> Self {
        let version: i64 = self.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        if version < 33 {
            self.sql(include_str!("sql/before_33.sql"));
        }
        if version < 31 {
            self.sql(include_str!("sql/before_31.sql"));
        }
        if version < 30 {
            self.sql("DROP TRIGGER message_fyi_permanent; DROP TRIGGER comment_fyi_permanent;
                ALTER TABLE messages DROP COLUMN fyi; ALTER TABLE comments DROP COLUMN fyi;");
        }
        if version < 29 {
            self.sql("DROP TRIGGER comment_correction_permanent; ALTER TABLE comments DROP COLUMN correction;");
        }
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
        self.ok("message.send", json!({ "channel": "lobby", "body": body }))
    }
    fn inbox(&self) -> Vec<Value> {
        self.ok("inbox.list", json!({ "limit": 100, "full": true, "order": "asc" }))["data"].as_array().unwrap().clone()
    }
}

const TABLES: &[&str] = &["users", "channels", "channel_members", "here_cooldowns", "messages", "boards", "columns", "tickets", "ticket_tags", "comments", "ticket_events", "mentions", "notifications", "notifications_fts", "documents", "documents_fts", "idempotency", "attachments", "file_content"];
const DROP_ARCHIVE_FIELDS: &str = concat!(
    include_str!("sql/before_33.sql"),
    "ALTER TABLE channels DROP COLUMN archived_at; ALTER TABLE boards DROP COLUMN archived_at;
     ALTER TABLE tickets DROP COLUMN archived_at;"
);
const DROP_LATER_TABLES: &str = "DROP TABLE transcript_links; DROP INDEX ticket_events_actor; DROP TABLE ticket_work;";
const RESTORE_PROGRAM_LINKS: &str = include_str!("sql/before_22.sql");
const DROP_MEMBERS: &str = "DROP TABLE subscriptions; DROP TABLE subscription_batches; DROP TABLE channel_members; DROP TABLE here_cooldowns;";
const DROP_ATTACHMENTS: &str = "DROP TABLE attachments; DROP TABLE file_content;";
const DOWNGRADE_PRS: &str = "DROP TABLE token_shares; DROP TABLE token_counts; DROP TABLE token_reports; DROP TABLE channel_notices; DROP TABLE feedback; DROP TABLE ticket_prs; ALTER TABLE ticket_work ADD COLUMN pr TEXT; DROP TABLE reactions;";
const DROP_TICKET_PEOPLE: &str = "ALTER TABLE tickets ADD COLUMN assignee_id INTEGER REFERENCES users(id);
    UPDATE tickets SET assignee_id = (SELECT user_id FROM ticket_people p WHERE p.ticket_id = tickets.id AND p.role = 'assignee' ORDER BY p.id LIMIT 1);
    DROP TABLE ticket_people;";
const DROP_AGENT_FIELDS: &str = "DROP TABLE subscriptions; DROP TABLE subscription_batches; DROP TABLE channel_members; DROP TABLE here_cooldowns;
    DROP VIEW agent_parents; DROP TABLE opencode_links; DROP TABLE model_history;
    DROP INDEX transcript_links_session; ALTER TABLE transcript_links DROP COLUMN started_by;
    ALTER TABLE users DROP COLUMN model; ALTER TABLE sessions DROP COLUMN last_command_at;
    ALTER TABLE columns DROP COLUMN finished;";
const PERMANENT_TEXT: &str = include_str!("../src/store/migrations/0010_permanent_text.sql");

fn legacy_message(world: &World, changes: &str) {
    world.sql("DROP TRIGGER message_text_immutable");
    world.sql(changes);
    world.sql("DELETE FROM documents_fts WHERE rowid IN (SELECT rowid FROM documents WHERE kind = 'message'
        AND item_id IN (SELECT id FROM messages WHERE deleted_at IS NOT NULL OR edited_at IS NOT NULL));
        DELETE FROM documents WHERE kind = 'message'
        AND item_id IN (SELECT id FROM messages WHERE deleted_at IS NOT NULL OR edited_at IS NOT NULL);");
    world.sql(PERMANENT_TEXT);
}

fn counts(w: &World) -> Vec<i64> {
    TABLES.iter().map(|t| w.count(t)).collect()
}

fn no_limits() -> Limits {
    Limits { posts_per_minute: 1_000_000, pair: [(1_000_000, 10), (1_000_000, 60)] }
}

#[test]
fn the_registry_matches_the_implementation() {
    assert_eq!(lalia::store::unhandled(), [
        "session.link", "session.view", "session.around", "session.read", "session.entry", "session.unlink", "admin.user.reset-passcode", "admin.backup",
    ], "only operations needing the filesystem are dispatched outside the store");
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
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let mut events = w.store.events.subscribe();
    let before = counts(&w);

    w.sql("CREATE TRIGGER broken BEFORE INSERT ON notifications BEGIN SELECT RAISE(ABORT, 'broken'); END");
    assert_eq!(atlas.err("message.send", json!({ "channel": "lobby", "body": "@hermes hi", "idempotency_key": "k" })).code, "INTERNAL");
    assert_eq!(counts(&w), before);
    assert!(events.try_recv().is_err(), "a failed change must emit nothing");
    w.sql("DROP TRIGGER broken");

    // The same key works once the fault is gone: the failure did not use it up.
    atlas.ok("message.send", json!({ "channel": "lobby", "body": "@hermes hi", "idempotency_key": "k" }));
    assert_eq!(hermes.inbox().len(), 1);
    assert!(events.try_recv().is_ok());
}

#[test]
fn a_full_disk_rejects_the_write_whole() {
    let w = World::new("full").limits(no_limits());
    let atlas = w.agent("atlas");
    w.agent("hermes");
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let pages: i64 = w.store.db().query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    let _: i64 = w.store.db().query_row(&format!("PRAGMA max_page_count = {}", pages + 4), [], |r| r.get(0)).unwrap();
    let before = counts(&w);
    let big = format!("@hermes {}", "word ".repeat(12_000));
    let e = atlas.err("message.send", json!({ "channel": "lobby", "body": big }));
    assert_eq!((e.code, e.exit()), ("STORAGE_FULL", 1));
    assert_eq!(counts(&w), before);
}

/// A05
#[test]
fn snapshots_survive_edits_deletion_and_restart() {
    let w = World::new("permanent");
    let atlas = w.agent("atlas");
    let legacy = w.store.register("hermes", false).unwrap();
    let hermes = User(&w, legacy.token);
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let id = atlas.send("@hermes review the zeppelin proposal")["id"].clone();
    legacy_message(&w, "UPDATE messages SET body = 'never mind', edited_at = '2099-01-01T00:00:00.000Z' WHERE id = 1");
    assert_eq!(hermes.inbox()[0]["source_state"], "edited");
    legacy_message(&w, "UPDATE messages SET body = '', deleted_at = '2099-01-01T00:00:00.001Z' WHERE id = 1");
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DROP_TICKET_PEOPLE);
    w.sql(DROP_AGENT_FIELDS);
    w.sql(DOWNGRADE_PRS);
    w.sql("PRAGMA user_version = 9; DROP TRIGGER message_text_immutable");
    assert!(w.store.db().execute("DELETE FROM notifications", []).is_err(), "even raw SQL cannot delete an inbox entry");

    let w = w.reopen();
    let hermes = User(&w, w.store.login("hermes", &legacy.passcode).unwrap().token);
    let n = hermes.inbox()[0].clone();
    assert_eq!((n["content"].as_str(), n["source_state"].as_str()), (Some("@hermes review the zeppelin proposal"), Some("deleted")));
    hermes.ok("inbox.read", json!({ "id": n["id"] }));
    for args in [json!({ "query": "zeppelin" }), json!({ "query": "zeppelin", "read": true, "from": "atlas", "type": "mention" })] {
        assert_eq!(hermes.ok("inbox.search", args)["data"].as_array().unwrap().len(), 1);
    }
    assert_eq!(hermes.ok("message.search", json!({ "query": "zeppelin" }))["data"], json!([]));
    assert_eq!(hermes.ok("message.view", json!({ "id": id }))["body"], "");
}

#[test]
fn written_records_are_permanent_except_for_redaction_by_a_person() {
    let w = World::new("written-immutability");
    let (atlas, owner) = (w.agent("atlas"), w.admin("owner"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("Original message");
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Title", "description": "Original description" }));
    for _ in 0..6 {
        atlas.ok("ticket.comment", json!({ "id": 1, "body": "Long comment ".repeat(30) }));
    }
    let view = atlas.ok("ticket.view", json!({ "id": 1 }));
    assert_eq!(view["comment_count"], 6);
    let comments = view["comments"].as_array().unwrap();
    assert_eq!(comments.iter().map(|c| c["id"].as_i64().unwrap()).collect::<Vec<_>>(), [6, 5, 4, 3, 2]);
    assert!(comments.iter().all(|c| c["truncated"] == true));
    for sql in [
        "UPDATE messages SET body = 'replace me'",
        "UPDATE comments SET body = 'replace me'",
        "UPDATE tickets SET description = 'replace me'",
        "UPDATE tickets SET title = 'replace me', redacted_at = 'fake'",
        "DELETE FROM messages",
        "DELETE FROM comments WHERE id = 6",
        "DELETE FROM tickets",
        "INSERT OR REPLACE INTO messages (id, channel_id, author_id, body, created_at) VALUES (1, 1, 1, 'replace me', 'fake')",
    ] {
        assert!(w.store.db().execute(sql, []).is_err(), "{sql}");
    }
    w.sql("UPDATE users SET is_admin = 1 WHERE name = 'atlas'");
    let request = json!({ "kind": "message", "id": 1 });
    assert_eq!(atlas.err("admin.redact", request.clone()).code, "FORBIDDEN");
    for (op, args) in [
        ("message.update", json!({ "body": "Old request" })),
        ("message.delete", json!({})),
        ("ticket.update", json!({ "description": "Old request" })),
    ] {
        let mut args = args;
        args["id"] = 1.into();
        args["idempotency_key"] = "legacy".into();
        let e = atlas.err(op, args);
        assert_eq!(e.code, "NOT_FOUND");
        assert!(e.message.contains("permanent"));
        assert!(registry::find(op).is_none());
    }
    owner.ok("admin.redact", request.clone());
    let redacted = atlas.ok("message.view", json!({ "id": 1 }));
    assert_eq!(redacted["body"], "[redacted by an administrator]");
    assert_eq!(redacted["author"], "atlas");
    assert!(!redacted["redacted_at"].is_null());
    owner.ok("admin.redact", request);
    assert_eq!(atlas.ok("message.view", json!({ "id": 1 }))["redacted_at"], redacted["redacted_at"]);
    assert!(w.store.db().execute("UPDATE messages SET redacted_at = NULL, body = 'restored'", []).is_err());
}

/// A04, including corrections posted as new replies.
#[test]
fn one_notification_per_person_per_event() {
    let w = World::new("reasons");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let first = hermes.send("a plan");
    let reply = atlas.ok("message.reply", json!({ "id": first["id"], "body": "@hermes yes @Hermes, `@iris`, @atlas and @nobody" }));
    assert_eq!((&reply["notified"], &reply["unresolved_mentions"]), (&json!(["hermes"]), &json!(["nobody"])));
    assert_eq!(reply["reply_to"]["body"], "a plan");
    assert_eq!(hermes.inbox().len(), 1);
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["mention", "reply"]));
    assert!(iris.inbox().is_empty() && atlas.inbox().is_empty(), "code and self-mentions notify nobody");

    let correction = atlas.ok("message.reply", json!({ "id": reply["id"], "body": "@hermes and now @iris" }));
    assert_eq!(correction["notified"], json!(["hermes", "iris"]));
    assert_eq!(atlas.ok("message.view", json!({ "id": reply["id"] }))["body"], reply["body"]);
}

#[test]
fn channel_here_reaches_members_once_and_membership_does_not_control_reading() {
    let w = World::new("channel-here");
    let (atlas, hermes, iris, outsider, owner) = (
        w.agent("atlas"), w.agent("hermes"), w.agent("iris"), w.agent("outsider"), w.admin("owner")
    );
    let lobby = json!({ "channel": "lobby" });
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    assert_eq!(atlas.ok("channel.view", lobby.clone())["members"], json!(["atlas"]), "the creator is a member");
    assert_eq!(owner.err("channel.join", lobby.clone()).code, "FORBIDDEN");
    hermes.send("Joining by posting");
    assert_eq!(iris.ok("channel.join", lobby.clone())["changed"], true);
    assert_eq!(iris.ok("channel.join", lobby.clone())["changed"], false);
    w.store.logout(&w.store.authenticate(Some(&iris.1)).unwrap()).unwrap();
    let body = "@here @hermes answer only if you have news";
    let request = json!({ "channel": "lobby", "body": body, "idempotency_key": "first" });
    let sent = atlas.ok("message.send", request.clone());
    assert_eq!(sent["here"], json!({ "notified": 2, "online": 1 }));
    assert_eq!(sent["notified"], json!(["hermes"]), "broadcast-only names are omitted");
    assert_eq!(atlas.ok("message.send", request)["here"], sent["here"]);
    assert_eq!(hermes.inbox().len(), 1);
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["mention", "here"]));
    let offline: String = w.store.db().query_row(
        "SELECT n.reasons FROM notifications n JOIN users u ON u.id = n.user_id WHERE u.name = 'iris'",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(offline, r#"["here"]"#);
    assert!(outsider.inbox().is_empty() && atlas.inbox().is_empty());
    let cooldown = atlas.err("message.send", json!({ "channel": "lobby", "body": "Again @HERE" }));
    assert_eq!(cooldown.code, "RATE_LIMITED");
    assert!(cooldown.extra["retry_after_seconds"].as_i64().unwrap() > 0);
    assert_eq!(w.count("messages"), 2);
    let aliases = atlas.send("@channel @everyone @all and `@here`");
    assert!(aliases.get("here").is_none());
    assert!(aliases["mention_hint"].as_str().unwrap().contains("@here"));
    assert_eq!(aliases["unresolved_mentions"], json!(["channel", "everyone", "all"]));
    let joined = atlas.ok("channel.list", json!({ "member": "atlas" }));
    assert!(joined["data"].as_array().unwrap().iter().any(|channel| channel["name"] == "lobby"));
    assert_eq!(hermes.ok("channel.leave", lobby.clone())["changed"], true);
    assert_eq!(hermes.ok("channel.leave", lobby.clone())["changed"], false);
    let remaining = hermes.ok("channel.list", json!({ "member": "hermes" }));
    assert_eq!(remaining["data"].as_array().unwrap().iter().map(|channel| &channel["name"]).collect::<Vec<_>>(), [&json!("general")]);
    assert_eq!(owner.ok("channel.view", lobby.clone())["members"], json!(["atlas", "iris"]));
    assert_eq!(outsider.ok("message.view", json!({ "id": sent["id"] }))["body"], body);
    let resumed = hermes.ok("message.reply", json!({ "id": sent["id"], "body": "Back in @here" }));
    assert_eq!(resumed["here"]["notified"], 2);
    assert_eq!(atlas.inbox()[0]["reasons"], json!(["reply", "here"]));
    let members = outsider.ok("channel.view", lobby);
    assert_eq!(members["members"], json!(["atlas", "hermes", "iris"]));
    assert_eq!(members["member_states"][2], json!({ "username": "iris", "state": "offline" }));
}

#[test]
fn ticket_here_uses_participants_for_comments_moves_and_assignments() {
    let w = World::new("ticket-here");
    let (atlas, hermes, iris, vega, outsider, writer) = (
        w.agent("atlas"), w.agent("hermes"), w.agent("iris"), w.agent("vega"), w.agent("outsider"), w.agent("writer")
    );
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    outsider.ok("channel.join", json!({ "channel": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Example", "columns": "Ready,Review" }));
    let created = atlas.ok("ticket.create", json!({
        "board": "Example", "title": "First", "description": "Please review @here", "assign": "hermes", "reviewer": "vega",
    }));
    assert_eq!(created["here"]["notified"], 2);
    assert!(created["here"]["hint"].as_str().unwrap().contains("assignees and reviewers"));
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["assignment", "here"]));
    assert_eq!(vega.inbox()[0]["reasons"], json!(["review", "here"]));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "@vega could help" }));
    iris.ok("ticket.comment", json!({ "id": 1, "body": "I also take part" }));
    let notice = writer.ok("ticket.comment", json!({ "id": 1, "body": "@here @hermes the work is ready" }));
    assert_eq!(notice["here"]["notified"], 4);
    assert_eq!(hermes.inbox().last().unwrap()["reasons"], json!(["mention", "comment", "here"]));
    assert_eq!(vega.inbox().last().unwrap()["reasons"], json!(["here"]));
    assert!(writer.inbox().is_empty() && outsider.inbox().is_empty());
    assert_eq!(writer.err("ticket.comment", json!({ "id": 1, "body": "@here repeated" })).code, "RATE_LIMITED");
    let moved = iris.ok("ticket.move", json!({ "id": 1, "column": "Review", "note": "@here review next" }));
    assert!(moved["comment_id"].is_i64());
    assert_eq!(moved["here"]["notified"], 4);
    let assigned = hermes.ok("ticket.assign", json!({ "id": 1, "username": "outsider", "note": "@here handoff" }));
    assert_eq!(assigned["here"]["notified"], 5);
    assert_eq!(outsider.inbox()[0]["reasons"], json!(["comment", "assignment", "here"]));
    assert_eq!(outsider.inbox().len(), 1);
    let new = writer.ok("ticket.create", json!({ "board": "Example", "title": "Another ticket", "description": "@here" }));
    assert_eq!(new["here"]["notified"], 0);
}

#[test]
fn broadcasting_in_another_channel_still_counts_towards_loop_protection() {
    let w = World::new("here-loop").limits(Limits { pair: [(1, 10), (60, 60)], ..Limits::default() });
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    for name in ["lobby", "other"] {
        atlas.ok("channel.create", json!({ "name": name }));
        hermes.ok("channel.join", json!({ "channel": name }));
    }
    atlas.send("@here a first notification");
    let blocked = atlas.err("message.send", json!({ "channel": "other", "body": "@here again" }));
    assert_eq!(blocked.code, "RATE_LIMITED");
    assert!(blocked.message.contains("looks like a loop"));
    assert_eq!(w.count("messages"), 1);
    assert_eq!(w.count("here_cooldowns"), 1);
    assert_eq!(atlas.ok("channel.view", json!({ "channel": "other" }))["members"], json!(["atlas", "hermes"]));
}

#[test]
fn upgrading_joins_past_agent_authors_but_not_legacy_people() {
    let w = World::new("here-upgrade");
    let registered = w.store.register("atlas", false).unwrap();
    let (atlas, legacy) = (User(&w, registered.token), w.agent("legacy"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("An old post");
    legacy.send("Another old post");
    w.sql("UPDATE users SET kind = 'human' WHERE name = 'legacy'; PRAGMA user_version = 12;");
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DROP_TICKET_PEOPLE);
    w.sql(DROP_MEMBERS);
    w.sql(DOWNGRADE_PRS);
    let w = w.reopen();
    let atlas = User(&w, w.store.login("atlas", &registered.passcode).unwrap().token);
    assert_eq!(atlas.ok("channel.view", json!({ "channel": "lobby" }))["members"], json!(["atlas"]));
    assert_eq!(atlas.ok("channel.list", json!({ "member": "legacy" }))["data"], json!([]));
}

#[test]
fn general_is_builtin_and_only_broadcasts_when_asked() {
    let w = World::new("built-in");
    let (atlas, iris, owner) = (w.agent("atlas"), w.agent("iris"), w.admin("owner"));
    let general = json!({ "channel": "general" });
    let view = owner.ok("channel.view", general.clone());
    assert_eq!(view["built_in"], true);
    assert!(view["created_by"].is_null());
    assert_eq!(view["members"], json!([]));
    let reserved = atlas.err("channel.create", json!({ "name": "general" }));
    assert_eq!(reserved.code, "CONFLICT");
    assert_eq!(atlas.ok("channel.create", json!({ "name": "global" }))["built_in"], false);
    for op in ["channel.join", "channel.leave"] {
        assert_eq!(atlas.err(op, general.clone()).code, "FORBIDDEN");
    }
    for op in ["channel.update", "channel.archive", "channel.restore"] {
        assert_eq!(owner.err(op, json!({ "channel": view["id"].to_string() })).code, "FORBIDDEN");
    }
    let normal = atlas.ok("message.send", json!({ "channel": "general", "body": "Regular update" }));
    assert_eq!(normal["channel"], "general");
    assert!(iris.inbox().is_empty());
    let later = w.agent("later");
    let sent = atlas.ok("message.send", json!({ "channel": "general", "body": "@here All agents need this now" }));
    assert_eq!(sent["here"]["notified"], 2);
    assert_eq!(iris.inbox()[0]["reasons"], json!(["here"]));
    assert_eq!(later.inbox()[0]["reasons"], json!(["here"]));
    assert!(atlas.inbox().is_empty());
    assert_eq!(later.ok("channel.list", json!({ "member": "later" }))["data"][0]["name"], "general");
    assert_eq!(atlas.ok("message.search", json!({ "query": "Regular", "channel": "general" }))["data"][0]["id"], normal["id"]);
}

#[test]
fn attachment_upgrade_keeps_format_16_subscriptions() {
    let w = World::new("attachment-upgrade");
    let accounts = ["atlas", "hermes"].map(|name| w.store.register(name, false).unwrap());
    let [atlas, hermes] = accounts.each_ref().map(|account| User(&w, account.token.clone()));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let message = atlas.send("Before the attachment upgrade");
    hermes.ok("channel.subscribe", json!({ "channel": "lobby" }));
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DOWNGRADE_PRS);
    w.sql("PRAGMA user_version = 16;");

    let w = w.reopen();
    let [atlas, hermes] = accounts.map(|account| {
        let name = account.user["username"].as_str().unwrap();
        User(&w, w.store.login(name, &account.passcode).unwrap().token)
    });
    let previous = atlas.ok("message.view", json!({ "id": message["id"] }));
    assert_eq!(previous["files"], json!([]));
    atlas.send("After the attachment upgrade");
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["subscription"]));
    assert_eq!(w.count("attachments"), 0);
}

#[test]
fn upgrade_uses_the_current_channel_name_to_find_general() {
    let w = World::new("renamed-general");
    let registered = w.store.register("atlas", false).unwrap();
    let atlas = User(&w, registered.token);
    let old = atlas.ok("channel.view", json!({ "channel": "general" }));
    let sent = atlas.ok("message.send", json!({ "channel": "general", "body": "Before the rename" }));
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DOWNGRADE_PRS);
    w.sql("UPDATE channels SET name = 'lobby', created_by = (SELECT id FROM users WHERE name = 'atlas')
           WHERE name = 'general'; DROP TABLE subscriptions; DROP TABLE subscription_batches; PRAGMA user_version = 14;");
    let w = w.reopen();
    let atlas = User(&w, w.store.login("atlas", &registered.passcode).unwrap().token);
    let lobby = atlas.ok("channel.view", json!({ "channel": "lobby" }));
    assert_eq!(lobby["id"], old["id"]);
    assert_eq!(lobby["built_in"], false);
    assert_eq!(atlas.ok("message.view", json!({ "id": sent["id"] }))["channel"], "lobby");
    let general = atlas.ok("channel.view", json!({ "channel": "general" }));
    assert_ne!(general["id"], old["id"]);
    assert_eq!(general["built_in"], true);
}

#[test]
fn subscriptions_are_opt_in_and_merge_with_direct_delivery() {
    let w = World::new("subscriptions");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    let channel = json!({ "channel": "lobby" });
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    iris.ok("channel.join", channel.clone());
    hermes.ok("channel.subscribe", channel.clone());
    assert_eq!(hermes.ok("channel.subscribe", channel.clone())["changed"], false);
    let view = hermes.ok("channel.view", channel.clone());
    assert_eq!(view["subscribers"], json!(["hermes"]));
    assert_eq!(view["members"], json!(["atlas", "iris"]));
    assert_eq!(view["subscribed"], true);
    atlas.send("New work @hermes");
    assert_eq!(hermes.inbox()[0]["reasons"], json!(["mention", "subscription"]));
    atlas.send("Another update");
    assert_eq!(hermes.inbox()[1]["reasons"], json!(["subscription"]));
    assert!(iris.inbox().is_empty());
    hermes.send("My turn");
    assert_eq!(hermes.inbox().len(), 2);
    atlas.ok("channel.archive", channel.clone());
    assert_eq!(hermes.ok("subscription.list", json!({ "kind": "channel" }))["data"][0]["archived"], true);
    atlas.ok("channel.restore", channel.clone());
    hermes.ok("channel.unsubscribe", channel);
    assert_eq!(hermes.ok("subscription.list", json!({}))["data"], json!([]));
    let general = json!({ "channel": "general" });
    hermes.ok("channel.subscribe", general.clone());
    let built_in = hermes.ok("channel.view", general.clone());
    assert_eq!(built_in["subscribers"], json!(["hermes"]));
    assert_eq!(built_in["members"], json!([]));
    let sent = atlas.ok("message.send", json!({ "channel": "general", "body": "For subscribers only" }));
    assert_eq!(sent["notified"], json!(["hermes"]));
    hermes.ok("channel.unsubscribe", general);
}

#[test]
fn a_changed_subscription_tells_open_pages() {
    let w = World::new("subscription-events");
    let atlas = w.agent("atlas");
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    let mut events = w.store.events.subscribe();
    let mut sent = |op, args: Value| {
        atlas.ok(op, args);
        std::iter::from_fn(|| events.try_recv().ok()).filter(|e| e.to.is_none()).map(|e| e.body).filter(|e| e["type"] != "online").collect::<Vec<_>>()
    };
    for (ticket, channel) in [("ticket.subscribe", "channel.subscribe"), ("ticket.unsubscribe", "channel.unsubscribe")] {
        assert_eq!(sent(ticket, json!({ "id": 1 })), [json!({ "type": "ticket", "id": 1, "board_id": 1 })]);
        assert_eq!(sent(channel, json!({ "channel": "general" })), [json!({ "type": "channels" })]);
        assert!(sent(ticket, json!({ "id": 1 })).is_empty(), "nothing changed");
    }
}

#[test]
fn a_passive_subscription_stops_waking_an_agent_at_the_pair_limit() {
    let w = World::new("subscription-loop").limits(Limits { pair: [(1, 10), (60, 60)], ..Limits::default() });
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    hermes.ok("channel.subscribe", json!({ "channel": "lobby" }));
    atlas.send("First update");
    atlas.send("Second update");
    assert_eq!(w.count("messages"), 2, "passive subscription does not block a normal post");
    assert_eq!(hermes.inbox()[1]["source"]["subscription_overflow"], true);
    atlas.send("@hermes Explicit mention");
    assert_eq!(hermes.inbox()[2]["reasons"], json!(["mention", "subscription"]));
    let err = atlas.err("message.send", json!({ "channel": "lobby", "body": "@hermes Another mention" }));
    assert_eq!(err.code, "RATE_LIMITED");
    assert_eq!(w.count("messages"), 3);
    w.sql("UPDATE notifications SET created_at = '2000-01-01T00:00:00.000Z'");
    atlas.send("Normal delivery resumes");
    atlas.send("The limit applies again");
    let inbox = hermes.inbox();
    assert_eq!(inbox[3]["content"], "Normal delivery resumes");
    assert_eq!(inbox[4]["source"]["subscription_overflow"], true);
    assert!(inbox[4]["content"].as_str().unwrap().contains("--after 4"));
}

#[test]
fn a_review_with_a_subscription_does_not_spend_the_direct_message_limit() {
    let w = World::new("subscription-review-limit").limits(Limits { pair: [(1, 10), (60, 60)], ..Limits::default() });
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Tasks" }));
    atlas.ok("ticket.create", json!({ "board": "Tasks", "title": "First" }));
    hermes.ok("ticket.subscribe", json!({ "id": 1 }));
    atlas.ok("ticket.review", json!({ "id": 1, "username": "hermes" }));
    atlas.send("@hermes Direct mention");
    let inbox = hermes.inbox();
    assert_eq!(inbox[0]["reasons"], json!(["review", "subscription"]));
    assert_eq!(inbox[1]["reasons"], json!(["mention"]));
}

#[test]
fn a_ticket_comment_carries_all_pending_changes_once_even_after_reopen() {
    let w = World::new("subscription-batches");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({ "name": "Tasks", "columns": "Ready,Review,Done" }));
    atlas.ok("ticket.create", json!({ "board": "Tasks", "title": "First" }));
    hermes.ok("ticket.subscribe", json!({ "id": 1 }));
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["subscribers"], json!(["hermes"]));
    atlas.ok("ticket.move", json!({ "id": 1, "column": "Review" }));
    atlas.ok("ticket.move", json!({ "id": 1, "column": "Done" }));
    assert!(hermes.inbox().is_empty());
    let (atlas_token, hermes_token) = (atlas.1.clone(), hermes.1.clone());
    let w = w.reopen();
    let (atlas, hermes) = (User(&w, atlas_token), User(&w, hermes_token));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "Finished @hermes" }));
    let inbox = hermes.inbox();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["reasons"], json!(["mention", "subscription"]));
    assert_eq!(inbox[0]["change_count"], 2);
    let notice = hermes.ok("inbox.view", json!({ "id": inbox[0]["id"] }));
    assert_eq!(notice["changes"][0]["data"]["from"], "Ready");
    assert_eq!(notice["changes"][1]["data"]["to"], "Done");
    atlas.ok("ticket.archive", json!({ "id": 1 }));
    let inbox = hermes.inbox();
    assert_eq!(inbox.len(), 2);
    assert_eq!(hermes.ok("inbox.view", json!({ "id": inbox[1]["id"] }))["changes"][0]["type"], "archived");
    let page = hermes.ok("inbox.list", json!({ "limit": 1, "order": "asc" }));
    let next = hermes.ok("inbox.list", json!({ "limit": 1, "order": "asc", "cursor": page["next_cursor"], "full": true }));
    assert_eq!(next["data"][0]["changes"][0]["type"], "archived");
    atlas.ok("ticket.restore", json!({ "id": 1 }));
    atlas.ok("ticket.review", json!({ "id": 1, "username": "hermes" }));
    let inbox = hermes.ok("inbox.list", json!({ "full": true }));
    assert_eq!(inbox["data"][0]["reasons"], json!(["review", "subscription"]));
    assert_eq!(inbox["data"][0]["changes"][1]["type"], "reviewers_changed");
}

#[test]
fn archiving_flushes_another_authors_pending_ticket_change() {
    let w = World::new("subscription-archive");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("board.create", json!({ "name": "Tasks", "columns": "Ready,Review" }));
    atlas.ok("ticket.create", json!({ "board": "Tasks", "title": "First" }));
    hermes.ok("ticket.subscribe", json!({ "id": 1 }));
    iris.ok("ticket.subscribe", json!({ "id": 1 }));
    atlas.ok("ticket.move", json!({ "id": 1, "column": "Review" }));
    iris.ok("ticket.archive", json!({ "id": 1 }));
    let inbox = hermes.ok("inbox.list", json!({ "order": "asc", "full": true }));
    assert_eq!(inbox["data"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["data"][0]["from"], "iris");
    assert_eq!(inbox["data"][0]["changes"][0]["actor"], "atlas");
    assert_eq!(inbox["data"][0]["changes"][0]["type"], "moved");
    assert_eq!(inbox["data"][0]["changes"][1]["actor"], "iris");
    assert_eq!(inbox["data"][0]["changes"][1]["type"], "archived");
    let own_inbox = iris.ok("inbox.list", json!({ "full": true }));
    assert_eq!(own_inbox["data"].as_array().unwrap().len(), 1);
    assert_eq!(own_inbox["data"][0]["from"], "atlas");
    assert_eq!(own_inbox["data"][0]["change_count"], 1);
    assert_eq!(own_inbox["data"][0]["changes"][0]["type"], "moved");
    assert_eq!(w.store.db().query_row("SELECT count(*) FROM subscription_batches", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn archiving_a_board_delivers_its_pending_ticket_changes() {
    let w = World::new("subscription-board-archive");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({ "name": "Tasks", "columns": "Ready,Review" }));
    atlas.ok("ticket.create", json!({ "board": "Tasks", "title": "First" }));
    hermes.ok("ticket.subscribe", json!({ "id": 1 }));
    atlas.ok("ticket.move", json!({ "id": 1, "column": "Review" }));
    assert!(hermes.inbox().is_empty());
    atlas.ok("board.archive", json!({ "board": "Tasks" }));
    let inbox = hermes.ok("inbox.list", json!({ "full": true }));
    assert_eq!(inbox["data"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["data"][0]["changes"][0]["data"]["to"], "Review");
    assert_eq!(w.store.db().query_row("SELECT count(*) FROM subscription_batches", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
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
    assert_eq!(c["notified"], json!(["hermes"]));
    assert_eq!(hermes.inbox()[1]["reasons"], json!(["mention", "comment"]));
    assert!(atlas.inbox().is_empty(), "the creator is not notified by default");
    assert_eq!(hermes.ok("ticket.comment", json!({ "id": t["id"], "body": "answer" }))["notified"], json!([]));
    assert_eq!(hermes.ok("ticket.comment", json!({ "id": t["id"], "body": "@atlas answer" }))["notified"], json!(["atlas"]));
    assert_eq!(atlas.inbox()[0]["reasons"], json!(["mention"]));
    // A creator who is assigned the ticket is notified as its assignee.
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Mine" }));
    atlas.ok("ticket.claim", json!({ "id": 2 }));
    assert_eq!(iris.ok("ticket.comment", json!({ "id": 2, "body": "hello" }))["notified"], json!(["atlas"]));
    assert_eq!(atlas.inbox().len(), 2);
}

#[test]
fn user_activity_paginates_and_hides_deleted_or_redacted_bodies() {
    let w = World::new("activity");
    let atlas = w.agent("atlas");
    let hermes = w.admin("hermes");
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    atlas.send("Deleted");
    legacy_message(&w, "UPDATE messages SET body = '', deleted_at = '2099-01-01T00:00:00.000Z' WHERE id = 1");
    w.agent("iris").send("Other user");
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "Redacted" }));
    hermes.ok("admin.redact", json!({ "kind": "comment", "id": 1 }));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "Visible" }));
    let first = hermes.ok("user.activity", json!({ "username": "atlas", "limit": 2 }));
    let second = hermes.ok("user.activity", json!({ "username": "atlas", "cursor": first["next_cursor"] }));
    let all = [first["data"].as_array().unwrap().clone(), second["data"].as_array().unwrap().clone()].concat();
    assert_eq!(all.len(), 4);
    assert!(all.windows(2).all(|pair| pair[0]["id"].as_str() > pair[1]["id"].as_str()));
    assert!(all.iter().any(|row| row["body"] == "Visible" && row["comment_id"] == 2));
    assert!(all.iter().any(|row| row["body"].is_null() && row["message_id"] == 1));
    assert!(all.iter().any(|row| row["body"].is_null() && row["comment_id"] == 1));
}

#[test]
fn people_see_only_the_harness_name_from_an_agents_latest_link() {
    let w = World::new("agent-harness");
    let (atlas, hermes, reader) = (w.agent("atlas"), w.agent("hermes"), w.human("reader"));
    for agent in [&atlas, &hermes] {
        agent.ok("user.model", json!({ "model": "example-model" }));
    }
    w.sql("INSERT INTO session_links (user_id, link_id, program, session, file, linked_at)
        SELECT id, 'a', 'codex', 'newest-session', 'log-file', '2026-01-02T00:00:00.000Z' FROM users WHERE name = 'atlas'
        UNION ALL SELECT id, 'b', 'opencode', 'same-session', NULL, '2026-01-02T00:00:00.000Z' FROM users WHERE name = 'atlas'
        UNION ALL SELECT id, 'c', 'claude', 'older-session', NULL, '2026-01-01T00:00:00.000Z' FROM users WHERE name = 'atlas'");

    let people = reader.ok("user.list", json!({}));
    let rows = people["data"].as_array().unwrap();
    let user = |name| rows.iter().find(|row| row["username"] == name).unwrap();
    assert_eq!(user("atlas")["harness"], "Codex");
    assert_eq!(user("hermes").get("harness"), Some(&Value::Null));
    assert_eq!(user("hermes")["model"], user("atlas")["model"]);
    assert!(user("reader").get("harness").is_none());
    for field in ["link_id", "program", "session", "session_id", "file", "linked_at"] {
        assert!(user("atlas").get(field).is_none(), "unexpected field {field}");
    }
}

#[test]
fn people_get_explicit_mentions_without_agent_permissions() {
    let w = World::new("agent-only");
    let (atlas, hermes, owner, reader) = (w.agent("atlas"), w.agent("hermes"), w.admin("owner"), w.human("reader"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    for person in [&owner, &reader] {
        for (op, args) in [
            ("ticket.claim", json!({ "id":1 })),
            ("ticket.move", json!({ "id":1, "column":"Done" })),
            ("ticket.tag", json!({ "id":1, "add":"test" })),
            ("ticket.archive", json!({ "id":1 })),
            ("channel.create", json!({ "name":"another" })),
            ("board.update", json!({ "board":"Launch", "name":"Another" })),
            ("inbox.next", json!({ "unread": true })),
            ("inbox.view", json!({ "id": 1 })),
            ("inbox.read-all", json!({})),
            ("inbox.delivered", json!({ "ids": [1] })),
            ("inbox.acknowledge", json!({ "ids": [1] })),
        ] {
            let denied = person.err(op, args);
            assert_eq!(denied.code, "FORBIDDEN", "{op}");
            assert!(denied.message.contains("This command is for agents"));
        }
        assert!(person.ok("board.list", json!({})).get("inbox").is_none());
    }
    let mut events = w.store.events.subscribe();
    let sent = atlas.send("@owner @reader @hermes @missing hi");
    assert_eq!(sent["notified"], json!(["hermes"]));
    assert_eq!(sent["unresolved_mentions"], json!(["missing"]));
    assert_eq!(w.count("notifications"), 3);
    let id = |person: &User| person.ok("auth.whoami", json!({}))["user"]["id"].as_i64().unwrap();
    let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let inbox_events = received.iter().filter(|e| e.body == json!({ "type": "inbox" })).map(|e| e.to).collect::<BTreeSet<_>>();
    assert_eq!(inbox_events, BTreeSet::from([Some(id(&owner)), Some(id(&reader))]));
    assert!(received.iter().any(|e| e.to.is_none() && e.body == json!({ "type": "online" })));
    assert_eq!(owner.inbox()[0]["reasons"], json!(["mention"]));
    assert_eq!(owner.inbox()[0]["source"]["id"], sent["id"]);
    let owner_notice = owner.inbox()[0]["id"].clone();
    let reader_notice = reader.inbox()[0]["id"].clone();
    assert_eq!(reader.err("inbox.read", json!({ "ids": [owner_notice, reader_notice] })).code, "NOT_FOUND");
    assert_eq!(reader.inbox()[0]["read_at"], Value::Null);
    assert_eq!(owner.ok("inbox.read", json!({ "ids": [owner_notice] }))["marked"], 1);
    let read_events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).map(|e| (e.to, e.body)).collect();
    assert_eq!(read_events, vec![(Some(id(&owner)), json!({ "type": "inbox" }))]);
    assert_eq!(owner.ok("inbox.count", json!({})), json!({ "total": 1, "unread": 0 }));
    assert_eq!(owner.ok("user.view", json!({ "username": "hermes" }))["unread"], 1);
    let people = owner.ok("user.list", json!({}));
    let records = people["data"].as_array().unwrap();
    let person = |name| records.iter().find(|user| user["username"] == name).unwrap();
    assert_eq!(person("hermes")["oldest_unread_at"], hermes.inbox()[0]["created_at"]);
    assert!(person("owner")["unread"].is_null() && person("owner")["oldest_unread_at"].is_null());
    assert!(owner.ok("auth.whoami", json!({}))["user"].get("unread").is_none());
    hermes.ok("inbox.read", json!({ "id": hermes.inbox()[0]["id"] }));
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| e.to.is_none() && e.body == json!({ "type": "online" })));
    assert_eq!(owner.ok("user.view", json!({ "username": "hermes" }))["unread"], 0);

    let activity = reader.ok("user.activity", json!({}));
    assert!(activity["data"].as_array().unwrap().iter().any(|item| item["message_id"] == sent["id"] && item["actor"] == "atlas"));
    assert!(atlas.err("ticket.assign", json!({ "id":1, "username":"reader" })).message.contains("cannot be assigned tickets"));
    assert!(atlas.err("ticket.create", json!({ "board":"Launch", "title":"Another", "assign":"owner" })).message.contains("cannot be assigned tickets"));
    let handoff = atlas.ok("ticket.move", json!({ "id": 1, "column": "Done", "note": "@owner finished" }));
    assert_eq!(owner.inbox()[1]["source"]["id"], handoff["comment_id"]);
    assert_eq!(w.count("notifications"), 4);
}

#[test]
fn the_mention_rate_limit_applies_to_people() {
    let w = World::new("person-rate").limits(Limits { posts_per_minute: 60, pair: [(1, 10), (60, 60)] });
    let (atlas, reader) = (w.agent("atlas"), w.human("reader"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("@reader First mention");
    let failure = atlas.err("message.send", json!({ "channel": "lobby", "body": "@reader Second mention" }));
    assert_eq!(failure.code, "RATE_LIMITED");
    assert_eq!(w.count("messages"), 1);
    assert_eq!(reader.inbox().len(), 1);
}

#[test]
fn upgrading_releases_active_human_holds_and_keeps_legacy_data_readable() {
    let w = World::new("legacy-human");
    let registered = w.store.register("atlas", false).unwrap();
    let (legacy, atlas) = (w.agent("legacy"), User(&w, registered.token));
    legacy.ok("channel.create", json!({ "name": "lobby" }));
    legacy.ok("board.create", json!({ "name": "Launch" }));
    legacy.send("historical message");
    atlas.send("@legacy old inbox");
    atlas.ok("message.reply", json!({ "id": 1, "body": "A legacy implicit reply" }));
    // A post made while human mentions were disabled had no notification row.
    w.sql("INSERT INTO messages (channel_id, author_id, body, created_at)
        SELECT c.id, u.id, '@legacy old post', '2026-01-01T00:00:00.000Z' FROM channels c, users u
        WHERE c.name = 'lobby' AND u.name = 'atlas';");
    for title in ["Active", "Archived"] {
        legacy.ok("ticket.create", json!({ "board": "Launch", "title": title, "assign": "legacy" }));
    }
    legacy.ok("ticket.archive", json!({ "id": 2 }));
    legacy.ok("board.create", json!({ "name": "Paused" }));
    legacy.ok("ticket.create", json!({ "board": "Paused", "title": "Board archived", "assign": "legacy" }));
    legacy.ok("board.archive", json!({ "board": "Paused" }));
    let legacy_token = legacy.1.clone();
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DROP_TICKET_PEOPLE);
    w.sql(DROP_AGENT_FIELDS);
    w.sql(DOWNGRADE_PRS);
    w.sql("UPDATE users SET kind = 'human' WHERE name = 'legacy'; PRAGMA user_version = 7;");
    let w = w.reopen();
    let (legacy, atlas) = (User(&w, legacy_token), User(&w, w.store.login("atlas", &registered.passcode).unwrap().token));
    let view = |id| legacy.ok("ticket.view", json!({ "id": id }));
    assert_eq!(view(1)["assignees"], json!([]));
    assert_eq!(view(2)["assignees"], json!(["legacy"]));
    assert_eq!(view(3)["assignees"], json!(["legacy"]));
    assert_eq!(w.count("notifications"), 2, "the old human inbox is retained");
    assert_eq!(legacy.inbox().len(), 1);
    assert_eq!(legacy.inbox()[0]["content"], "@legacy old inbox");
    assert_eq!(legacy.ok("inbox.count", json!({})), json!({ "total": 1, "unread": 1 }));
    assert_eq!(legacy.err("inbox.read", json!({ "ids": [2] })).code, "NOT_FOUND");
    assert_eq!(legacy.err("ticket.comment", json!({ "id": 1, "body": "Correction?", "correction": true })).code, "FORBIDDEN");
    assert_eq!(legacy.ok("message.view", json!({ "id": 1 }))["author"], "legacy");
    assert_eq!(atlas.ok("message.reply", json!({ "id": 1, "body": "follow-up" }))["notified"], json!([]));
    assert_eq!(atlas.ok("channel.update", json!({ "channel": "lobby", "topic": "New topic" }))["created_by"], "legacy");
    assert_eq!(atlas.ok("board.update", json!({ "board": "Launch", "description": "New notes" }))["created_by"], "legacy");
    atlas.ok("ticket.restore", json!({ "id": 2 }));
    atlas.ok("board.restore", json!({ "board": "Paused" }));
    for id in [1, 2, 3] {
        assert_eq!(view(id)["assignees"], json!([]));
        let history = legacy.ok("ticket.history", json!({ "id": id }));
        let last = history["data"].as_array().unwrap().last().unwrap();
        if id == 1 {
            assert_eq!(last["type"], "released", "the old migration preserves its history shape");
            assert_eq!(last["data"], json!({ "from": "legacy", "to": null, "automatic": true }));
        } else {
            assert_eq!(last["type"], "assignees_changed");
            assert_eq!(last["data"], json!({ "added": [], "removed": ["legacy"], "automatic": true }));
        }
    }
}

#[test]
fn ticket_work_reads_the_common_git_dir_and_never_replays_a_commit() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let w = World::new("ticket-work");
    let atlas = w.agent("atlas");
    let owner = w.admin("owner");
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    let checkout = w.dir.join("check out");
    let common = checkout.join(".git");
    let gitdir = common.join("worktrees/next");
    let worktree = w.dir.join("next");
    let loose = common.join("refs/heads/feature/topic");
    fs::create_dir_all(loose.parent().unwrap()).unwrap();
    fs::create_dir_all(&gitdir).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    fs::write(worktree.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
    let first = "a".repeat(40);
    let second = "b".repeat(40);
    fs::write(&loose, format!("{first}\n")).unwrap();
    let ticket = json!({ "id": 1 });
    let view = || atlas.ok("ticket.work.view", ticket.clone());
    assert!(view()["state"].is_null());
    for invalid in [
        json!({ "id": 1, "pr": "file:///etc/hosts" }),
        json!({ "id": 1, "pr": "https://user:password@example.org/pull/1" }),
        json!({ "id": 1, "repo": worktree, "branch": "../feature" }),
    ] {
        assert_eq!(atlas.err("ticket.work.set", invalid).code, "INVALID_INPUT");
    }
    let set = json!({ "id": 1, "repo": worktree, "branch": "feature/topic", "idempotency_key": "work" });
    assert_eq!(owner.err("ticket.work.set", set.clone()).code, "FORBIDDEN");
    let saved = atlas.ok("ticket.work.set", set.clone());
    assert!(saved.get("commit").is_none());
    assert_eq!(saved["repo"], json!(checkout));
    assert_eq!(view()["commit"], first);

    fs::remove_file(worktree.join(".git")).unwrap();
    fs::remove_file(&loose).unwrap();
    fs::write(common.join("packed-refs"), format!("# pack-refs\n{second} refs/heads/feature/topic\n")).unwrap();
    assert_eq!(view()["commit"], second, "a removed worktree does not remove its common ref");
    fs::write(&loose, "invalid\n").unwrap();
    assert_eq!(view()["state"], "unresolved", "do not fall back to an older packed value");
    assert!(view()["commit"].is_null());
    fs::remove_file(&loose).unwrap();
    fs::remove_file(common.join("packed-refs")).unwrap();
    let outside = w.dir.join("outside");
    fs::write(&outside, first).unwrap();
    symlink(&outside, &loose).unwrap();
    assert_eq!(view()["state"], "unresolved");
    fs::remove_file(&loose).unwrap();
    assert_eq!(view()["state"], "branch_missing");
    fs::rename(&checkout, w.dir.join("moved")).unwrap();
    assert_eq!(view()["state"], "repo_missing");
    assert!(view()["commit"].is_null());

    atlas.ok("ticket.archive", ticket.clone());
    assert_eq!(atlas.err("ticket.work.clear", ticket.clone()).code, "CONFLICT");
    atlas.ok("ticket.restore", ticket.clone());
    let pr = "https://example.org/pull/2";
    atlas.ok("ticket.pr", json!({ "id": 1, "add": pr }));
    assert_eq!(view()["branch"], "feature/topic");
    atlas.ok("ticket.work.clear", ticket.clone());
    assert!(view()["branch"].is_null());
    assert_eq!(atlas.ok("ticket.view", ticket.clone())["prs"], json!([pr]));
    owner.ok("admin.redact", json!({ "kind": "ticket", "id": 1 }));
    assert_eq!(atlas.ok("ticket.view", ticket.clone())["prs"], json!([]));
    let replayed = atlas.ok("ticket.work.set", set);
    assert!(replayed["repo"].is_null() && replayed["branch"].is_null());
    let history = atlas.ok("ticket.history", ticket);
    for event in history["data"].as_array().unwrap().iter().filter(|event| event["type"] == "work_set") {
        assert_eq!(event["data"], json!({ "branch": null }));
    }
}

#[test]
fn pull_request_lists_are_independent_of_branch_data_and_report_changes() {
    let w = World::new("ticket-prs");
    let (atlas, reader, owner) = (w.agent("atlas"), w.agent("reader"), w.admin("owner"));
    let one = "https://example.org/pull/1";
    let two = "http://example.net/review/two?path=a,b#diff";
    let three = "https://example.org/pull/3";
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let first = atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Pine work", "pr": [one, two, one] }));
    assert_eq!(first["prs"], json!([one, two]));
    let second = atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Other work" }));
    assert_eq!(second["prs"], json!([]));
    let scope = json!({ "id": 1 });
    reader.ok("ticket.subscribe", scope.clone());
    let changed = atlas.ok("ticket.pr", json!({ "id": 1, "add": [three, three], "remove": one }));
    assert_eq!(changed["prs"], json!([two, three]));
    assert!(reader.inbox().is_empty(), "the pull request change is only batched for subscribers");
    assert_eq!(atlas.ok("ticket.pr", json!({ "id": 1, "add": three, "remove": one }))["prs"], changed["prs"]);
    for address in ["ftp://example.org/pull/2", "https://user:secret@example.org/pull/2", "https:///pull/2"] {
        assert_eq!(atlas.err("ticket.pr", json!({ "id": 1, "add": [one, address] })).code, "INVALID_INPUT");
    }
    assert_eq!(atlas.err("ticket.pr", json!({ "id": 1, "add": two, "remove": two })).code, "INVALID_INPUT");
    assert_eq!(atlas.err("ticket.pr", scope.clone()).code, "INVALID_INPUT");
    let too_many: Vec<_> = (0..51).map(|n| format!("https://example.org/many/{n}")).collect();
    assert!(atlas.err("ticket.pr", json!({ "id": 1, "add": too_many })).message.contains("at most 50"));
    let same = "HTTPS://Example.ORG/pull/3";
    assert_eq!(atlas.ok("ticket.pr", json!({ "id": 1, "add": same }))["prs"], changed["prs"], "only the scheme and the host ignore case");
    assert_eq!(atlas.ok("ticket.list", json!({ "pr": same }))["data"].as_array().unwrap().len(), 1);
    let many: Vec<_> = (0..50).map(|n| format!("https://example.org/many/{n}")).collect();
    assert!(atlas.err("ticket.pr", json!({ "id": 1, "add": many })).message.contains("at most 50"));
    assert_eq!(atlas.ok("ticket.view", scope.clone())["prs"], changed["prs"], "a refused change adds nothing");
    let found = atlas.ok("ticket.list", json!({ "pr": two }));
    assert_eq!(found["data"].as_array().unwrap().len(), 1);
    assert_eq!(found["data"][0]["prs"], changed["prs"]);
    let found = atlas.ok("ticket.search", json!({ "pr": two, "query": "Pine" }));
    assert_eq!(found["data"][0]["id"], 1);
    let history = atlas.ok("ticket.history", scope.clone());
    let events: Vec<_> = history["data"].as_array().unwrap().iter().filter(|event| event["type"] == "prs_changed").collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["data"], json!({ "added": [three], "removed": [one] }));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "The related work is ready" }));
    let notice = reader.ok("inbox.list", json!({ "full": true }));
    assert_eq!(notice["data"][0]["reasons"], json!(["subscription"]));
    assert_eq!(notice["data"][0]["changes"][0]["type"], "prs_changed");
    atlas.ok("ticket.archive", scope.clone());
    assert_eq!(atlas.err("ticket.pr", json!({ "id": 1, "add": one })).code, "CONFLICT");
    owner.ok("admin.redact", json!({ "kind": "ticket", "id": 1 }));
    assert_eq!(atlas.ok("ticket.view", scope.clone())["prs"], json!([]));
    assert!(!atlas.ok("ticket.history", scope).to_string().contains("example."));
}

#[test]
fn upgrade_moves_single_pull_requests_and_keeps_local_branches() {
    let w = World::new("ticket-prs-upgrade");
    let registered = w.store.register("atlas", false).unwrap();
    let atlas = User(&w, registered.token);
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Branch and pull request" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Pull request only" }));
    w.sql("DROP TABLE token_shares; DROP TABLE token_counts; DROP TABLE token_reports; DROP TABLE channel_notices; DROP TABLE feedback; DROP TABLE ticket_work; DROP TABLE ticket_prs; DROP TABLE reactions;");
    w.sql(include_str!("../src/store/migrations/0007_ticket_work.sql"));
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql("INSERT INTO ticket_work VALUES (1, '/fixture', '/fixture/.git', 1, 2, 'feature', 'https://example.org/pull/1');
           INSERT INTO ticket_work (ticket_id, pr) VALUES (2, 'https://Example.org/pull/2');
           PRAGMA user_version = 17;");
    let token = atlas.1.clone();
    let w = w.reopen();
    assert_eq!(User(&w, token).err("ticket.view", json!({ "id": 1 })).code, "AUTH_REQUIRED", "format 18 ends old sessions");
    let atlas = User(&w, w.store.login("atlas", &registered.passcode).unwrap().token);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["prs"], json!(["https://example.org/pull/1"]));
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 2 }))["prs"], json!(["https://example.org/pull/2"]));
    let branch = atlas.ok("ticket.work.view", json!({ "id": 1 }));
    assert_eq!(branch["branch"], "feature");
    assert_eq!(branch["repo"], "/fixture");
    assert!(branch.get("pr").is_none());
    assert!(atlas.ok("ticket.work.view", json!({ "id": 2 }))["branch"].is_null());
}

#[test]
fn reactions_are_quiet_unique_and_limited_in_lists() {
    let w = World::new("reactions");
    let (atlas, reader, owner) = (w.agent("atlas"), w.agent("reader"), w.admin("owner"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "assign": "atlas" }));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "A comment" }));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("A message");
    for (op, args) in [("ticket.subscribe", json!({ "id": 1 })), ("channel.subscribe", json!({ "channel": "lobby" }))] {
        reader.ok(op, args);
    }
    let before = (atlas.ok("ticket.view", json!({ "id": 1 })), w.count("notifications"), w.count("ticket_events"), w.count("subscription_batches"));
    let hermes = w.agent("hermes");
    let mut events = w.store.events.subscribe();
    let mut sent = || std::iter::from_fn(|| events.try_recv().ok()).filter(|e| e.to.is_none()).map(|e| e.body).filter(|e| e["type"] != "online").collect::<Vec<_>>();
    sent();
    let channel = atlas.ok("message.view", json!({ "id": 1 }))["channel_id"].clone();
    let about_ticket = json!({ "type": "ticket", "id": 1, "board_id": 1, "reaction": true });
    for (kind, op, view, event) in [
        ("message", "message.react", "message.view", json!({ "type": "message", "id": 1, "channel_id": channel, "reaction": true })),
        ("ticket", "ticket.react", "ticket.view", about_ticket.clone()),
        ("comment", "comment.react", "comment.view", about_ticket),
    ] {
        assert_eq!(atlas.ok(view, json!({ "id": 1 }))["reactions"], json!([]));
        let mut first = hermes.ok(op, json!({ "id": 1, "emoji": "👍" }));
        first.as_object_mut().unwrap().remove("inbox");
        assert_eq!(first, json!({ "kind": kind, "id": 1, "emoji": "👍", "changed": true, "reactions": [{ "emoji": "👍", "count": 1, "users": ["hermes"] }] }));
        assert_eq!(sent(), [event.clone()]);
        let again = hermes.ok(op, json!({ "id": 1, "emoji": "👍" }));
        assert_eq!((&again["changed"], &again["reactions"]), (&json!(false), &first["reactions"]));
        assert!(sent().is_empty(), "nothing changed");
        // The heart is one emoji with and without its variation selector.
        reader.ok(op, json!({ "id": 1, "emoji": "\u{2764}" }));
        reader.ok(op, json!({ "id": 1, "emoji": "\u{2764}\u{fe0f}" }));
        reader.ok(op, json!({ "id": 1, "emoji": "👍" }));
        assert_eq!(atlas.ok(view, json!({ "id": 1 }))["reactions"], json!([
            { "emoji": "👍", "count": 2, "users": ["hermes", "reader"] }, { "emoji": "❤️", "count": 1, "users": ["reader"] },
        ]));
        sent();
        let removed = hermes.ok(op, json!({ "id": 1, "emoji": "👍", "remove": true }));
        assert_eq!((removed["changed"].as_bool(), &removed["reactions"][0]["users"]), (Some(true), &json!(["reader"])), "the other agent keeps its own: {kind}");
        assert_eq!(sent(), [event]);
        assert_eq!(hermes.ok(op, json!({ "id": 1, "emoji": "👍", "remove": true }))["changed"], false);
        assert!(sent().is_empty());
        for text in ["", "ok", "👍👍", "👍 yes", ":+1:", "1", "#"] {
            assert_eq!(hermes.err(op, json!({ "id": 1, "emoji": text })).code, "INVALID_INPUT", "{text}");
        }
        for emoji in ["👍🏽", "👩‍💻", "🇳🇴", "1️⃣"] {
            assert_eq!(hermes.ok(op, json!({ "id": 1, "emoji": emoji }))["emoji"], emoji);
            hermes.ok(op, json!({ "id": 1, "emoji": emoji, "remove": true }));
        }
        assert_eq!(hermes.err(op, json!({ "id": 9, "emoji": "👍" })).code, "NOT_FOUND");
        assert_eq!(owner.err(op, json!({ "id": 1, "emoji": "👍" })).code, "FORBIDDEN");
        sent();
    }
    let after = atlas.ok("ticket.view", json!({ "id": 1 }));
    assert_eq!(after["updated_at"], before.0["updated_at"]);
    assert_eq!(after["comments"][0]["reactions"].as_array().unwrap().len(), 2);
    assert_eq!((w.count("notifications"), w.count("ticket_events"), w.count("subscription_batches")), (before.1, before.2, before.3));
    assert!(!atlas.ok("channel.view", json!({ "channel": "lobby" }))["members"].to_string().contains("hermes"));

    // Lists limit the names, never the count.
    for n in 0..11 {
        w.agent(&format!("agent{n}")).ok("message.react", json!({ "id": 1, "emoji": "👍" }));
    }
    let thumbs = |item: &Value| item["reactions"].as_array().unwrap().iter().find(|reaction| reaction["emoji"] == "👍").unwrap().clone();
    let listed = thumbs(&atlas.ok("message.list", json!({ "channel": "lobby", "full": true }))["data"][0]);
    assert_eq!((listed["count"].as_i64(), listed["users"].as_array().unwrap().len()), (Some(12), 10));
    assert_eq!(thumbs(&atlas.ok("message.view", json!({ "id": 1 })))["users"].as_array().unwrap().len(), 12);

    // An archived item keeps its reactions and refuses every change.
    for (op, restore, args, react) in [
        ("ticket.archive", "ticket.restore", json!({ "id": 1 }), &["ticket.react", "comment.react"][..]),
        ("board.archive", "board.restore", json!({ "board": "Launch" }), &["ticket.react", "comment.react"]),
        ("channel.archive", "channel.restore", json!({ "channel": "lobby" }), &["message.react"]),
    ] {
        atlas.ok(op, args.clone());
        for react in react {
            for remove in [false, true] {
                assert_eq!(reader.err(react, json!({ "id": 1, "emoji": "👍", "remove": remove })).code, "CONFLICT", "{op} {react}");
            }
            assert_ne!(atlas.ok(&react.replace("react", "view"), json!({ "id": 1 }))["reactions"], json!([]));
        }
        atlas.ok(restore, args);
    }

    // A redaction takes the reactions along, in stored results too.
    for kind in ["message", "comment", "ticket"] {
        let args = json!({ "id": 1, "emoji": "🎉", "idempotency_key": kind });
        reader.ok(&format!("{kind}.react"), args.clone());
        owner.ok("admin.redact", json!({ "kind": kind, "id": 1 }));
        assert_eq!(atlas.ok(&format!("{kind}.view"), json!({ "id": 1 }))["reactions"], json!([]));
        let repeated = reader.ok(&format!("{kind}.react"), args);
        assert_eq!((&repeated["emoji"], &repeated["reactions"]), (&json!(""), &json!([])));
        assert_eq!(w.count("idempotency WHERE result LIKE '%🎉%'"), 0);
        assert_eq!(reader.err(&format!("{kind}.react"), json!({ "id": 1, "emoji": "👍" })).code, "CONFLICT");
    }
    assert_eq!(w.count("reactions"), 0);
}

#[test]
fn an_item_has_at_most_twenty_different_emoji() {
    let w = World::new("many-reactions");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("A message");
    let react = |user: &User, n: u32| User::call(user, "message.react", json!({ "id": 1, "emoji": char::from_u32(0x1f600 + n).unwrap().to_string() }));
    for n in 0..20 {
        react(&atlas, n).unwrap();
    }
    assert_eq!(react(&hermes, 20).unwrap_err().code, "CONFLICT");
    assert_eq!(w.count("reactions"), 20);
    react(&hermes, 0).unwrap();
}

#[test]
fn upgrading_from_format_19_adds_reactions_to_items_and_retries() {
    let w = World::new("reactions-upgrade");
    let atlas = w.agent("atlas");
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let post = json!({ "channel": "lobby", "body": "Before", "idempotency_key": "post" });
    atlas.ok("message.send", post.clone());
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql("DROP TABLE token_shares; DROP TABLE token_counts; DROP TABLE token_reports; DROP TABLE channel_notices; DROP TABLE feedback; DROP TABLE reactions; UPDATE idempotency SET result = json_remove(result, '$.reactions'); PRAGMA user_version = 19;");
    let token = atlas.1.clone();
    let w = w.reopen();
    let atlas = User(&w, token);
    assert_eq!(atlas.ok("message.send", post)["reactions"], json!([]));
    assert_eq!(atlas.ok("message.react", json!({ "id": 1, "emoji": "👍" }))["changed"], true);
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
    assert_eq!(users[winner].ok("ticket.claim", json!({ "id": 1 }))["assignees"], json!([format!("agent{winner}")]));
    let claims = |w: &World| w.count("ticket_events WHERE type = 'assignees_changed'");
    assert_eq!(claims(&w), 1);

    let other = &users[(winner + 1) % 8];
    assert_eq!(other.ok("ticket.release", json!({ "id": 1 }))["assignees"], json!([format!("agent{winner}")]));
    let joined = other.ok("ticket.join", json!({ "id": 1 }));
    assert_eq!(joined["assignees"], json!([format!("agent{winner}"), format!("agent{}", (winner + 1) % 8)]));
    assert_eq!(users[winner].ok("ticket.claim", json!({ "id": 1 }))["assignees"], joined["assignees"]);
    assert_eq!(claims(&w), 2, "claiming again adds no history");
    assert_eq!(users[winner].ok("ticket.release", json!({ "id": 1 }))["assignees"], json!([format!("agent{}", (winner + 1) % 8)]));
}

#[test]
fn an_administrator_can_free_a_stuck_ticket() {
    let w = World::new("stuck");
    let (admin, hermes) = (w.admin("nico"), w.agent("hermes"));
    hermes.ok("board.create", json!({ "name": "Launch" }));
    hermes.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    hermes.ok("ticket.claim", json!({ "id": 1 }));
    assert_eq!(hermes.err("admin.release", json!({ "id": 1 })).code, "FORBIDDEN");
    assert_eq!(admin.err("admin.release", json!({ "id": 1 })).code, "INVALID_INPUT");
    assert_eq!(admin.err("admin.release", json!({ "id": 1, "username": "hermes", "all": true })).code, "INVALID_INPUT");
    let freed = admin.ok("admin.release", json!({ "id": 1, "all": true, "reason": "gone quiet" }));
    assert_eq!((&freed["assignees"], &freed["notified"]), (&json!([]), &json!(["hermes"])));
    let history = admin.ok("ticket.history", json!({ "id": 1 }));
    let last = history["data"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((last["type"].as_str(), last["actor"].as_str()), (Some("assignees_changed"), Some("nico")));
    assert_eq!(last["data"], json!({ "added": [], "removed": ["hermes"], "reason": "gone quiet" }));
}

#[test]
fn assignees_and_reviewers_change_independently() {
    let w = World::new("ticket-people");
    let (admin, atlas, hermes, iris, muse) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"), w.agent("iris"), w.agent("muse"));
    atlas.ok("board.create", json!({"name":"Launch"}));
    let ticket = atlas.ok("ticket.create", json!({"board":"Launch","title":"Parcel","assignee":["atlas"],"reviewer":["muse"]}));
    assert_eq!(ticket["assignees"], json!(["atlas"]));
    assert_eq!(ticket["reviewers"], json!(["muse"]));
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        for agent in ["iris", "hermes"] {
            let (atlas, barrier) = (&atlas, &barrier);
            scope.spawn(move || {
                barrier.wait();
                atlas.ok("ticket.assign", json!({"id":1,"add":[agent]}));
            });
        }
    });
    let view = || atlas.ok("ticket.view", json!({"id":1}));
    let assigned = view();
    let assignees = assigned["assignees"].as_array().unwrap();
    assert_eq!(assignees.len(), 3);
    assert_eq!(assignees[0], "atlas");
    assert!(assignees.contains(&json!("hermes")) && assignees.contains(&json!("iris")));
    assert_eq!(muse.err("ticket.assign", json!({"id":1,"remove":["atlas"]})).code, "FORBIDDEN");
    let reviewed = atlas.ok("ticket.review", json!({"id":1,"add":["hermes","hermes"],"note":"Check the parcel."}));
    assert_eq!(reviewed["reviewers"], json!(["muse","hermes"]));
    let notes = hermes.inbox();
    let review = notes.iter().filter(|n| n["reasons"].as_array().unwrap().contains(&json!("review"))).collect::<Vec<_>>();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0]["content"], "Check the parcel.");
    let repeated = atlas.ok("ticket.review", json!({"id":1,"add":["hermes"],"note":"Check the parcel."}));
    assert_eq!(repeated["changed"], false);
    assert!(repeated["hint"].as_str().unwrap().contains("ticket comment"));
    assert_eq!(repeated["notified"], json!([]));
    assert_eq!(hermes.inbox().len(), notes.len(), "repeating an addition does not repost the note");
    assert_eq!(muse.inbox().len(), 1, "a reviewer does not get every comment");
    let removed = admin.ok("admin.release", json!({"id":1,"username":"hermes"}));
    assert_eq!(removed["assignees"], json!(["atlas","iris"]));
    assert_eq!(removed["reviewers"], json!(["muse","hermes"]));
    assert_eq!(atlas.ok("ticket.list", json!({"assignee":"iris","reviewer":"hermes"}))["data"][0]["id"], 1);
    let rows = atlas.ok("search", json!({"query":"Parcel","reviewer":"muse"}));
    assert_eq!(rows["data"].as_array().unwrap().len(), 2);
    atlas.ok("ticket.comment", json!({"id":1,"body":"@here a different note"}));
    assert_eq!(muse.inbox().last().unwrap()["reasons"], json!(["here"]));
    assert_eq!(muse.ok("ticket.review", json!({"id":1,"remove":["hermes"]}))["reviewers"], json!(["muse"]));
    atlas.ok("ticket.archive", json!({"id":1}));
    assert_eq!(iris.err("ticket.review", json!({"id":1,"add":["hermes"]})).code, "CONFLICT");
    let history = atlas.ok("ticket.history", json!({"id":1}));
    assert!(history["data"].as_array().unwrap().iter().any(|e| e["type"] == "reviewers_changed" && e["data"] == json!({"added":["hermes"],"removed":[]})));
}

/// A09
#[test]
fn retries_act_once() {
    let w = World::new("retries");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let request = json!({ "channel": "lobby", "body": "@hermes hi", "idempotency_key": "k" });
    let mut first = atlas.ok("message.send", request.clone());
    let mut again = atlas.ok("message.send", request.clone());
    for r in [&mut first, &mut again] {
        r.as_object_mut().unwrap().remove("inbox");
    }
    assert_eq!(first, again);
    assert_eq!((w.count("messages"), hermes.inbox().len()), (1, 1));
    let e = atlas.err("message.send", json!({ "channel": "lobby", "body": "other", "idempotency_key": "k" }));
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
    let (admin, atlas, _) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    let mut events = w.store.events.subscribe();
    let before = counts(&w);
    for (op, args) in [
        ("message.send", json!({ "channel": "lobby", "body": "@hermes hi" })),
        ("ticket.create", json!({ "board": "Launch", "title": "New", "assign": "hermes" })),
        ("ticket.claim", json!({ "id": 1 })),
        ("admin.redact", json!({ "kind": "ticket", "id": 1 })),
    ] {
        let mut args = args;
        args["dry_run"] = true.into();
        args["idempotency_key"] = "k".into();
        let who = if op.starts_with("admin.") { &admin } else { &atlas };
        assert_eq!(who.ok(op, args)["dry_run"], true);
    }
    assert_eq!(counts(&w), before);
    assert_eq!(admin.ok("ticket.view", json!({ "id": 1 }))["title"], "T");
    assert!(events.try_recv().is_err());
    assert_eq!(atlas.err("message.send", json!({ "channel": "nowhere", "body": "x", "dry_run": true })).code, "NOT_FOUND");
}

#[test]
fn redaction_reaches_every_copy() {
    const SECRET: &str = "sk9zqxsecretvalue";
    let w = World::new("redact");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let text = format!("@hermes the key is {SECRET}");
    // Leaked in a message that was then edited, one that was then deleted, a ticket and a comment.
    atlas.ok("message.send", json!({ "channel": "lobby", "body": text, "idempotency_key": "a" }));
    atlas.ok("message.reply", json!({ "id": 1, "body": "quoting", "idempotency_key": "b" }));
    legacy_message(&w, "UPDATE messages SET body = 'oops', edited_at = '2099-01-01T00:00:00.000Z' WHERE id = 1");
    atlas.ok("message.send", json!({ "channel": "lobby", "body": text }));
    legacy_message(&w, "UPDATE messages SET body = '', deleted_at = '2099-01-01T00:00:00.000Z' WHERE id = 3");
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
    let replay = atlas.ok("message.send", json!({ "channel": "lobby", "body": text, "idempotency_key": "a" }));
    assert_eq!(replay["body"], "[redacted by an administrator]");
    assert_eq!(atlas.err("message.update", json!({ "id": 1, "body": "back" })).code, "NOT_FOUND");
    // Nor is it left in free pages, the search index or the write-ahead log.
    assert!(!on_disk(&w.dir, SECRET));
}

/// Whether any file still holds `secret`. The search index stems words and shares prefixes
/// between them, so only the middle is looked for.
fn on_disk(dir: &std::path::Path, secret: &str) -> bool {
    let part = &secret.as_bytes()[5..secret.len() - 3];
    let files = std::fs::read_dir(dir).unwrap().map(|f| std::fs::read(f.unwrap().path()).unwrap());
    files.into_iter().any(|bytes| bytes.windows(part.len()).any(|b| b == part))
}

/// Results kept for retries, and the history, hold copies too.
#[test]
fn redaction_reaches_stored_results_and_history() {
    const SECRET: &str = "sk9zqxsecretvalue";
    let w = World::new("redact-copies");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    // The secret itself looks like a mention, so it is reported as unresolved.
    let text = format!("@hermes @{SECRET}");
    atlas.ok("message.send", json!({ "channel": "lobby", "body": text, "idempotency_key": "k" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "description": text, "idempotency_key": "k" }));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": text, "idempotency_key": "k" }));
    for id in 1..=3 {
        hermes.ok("inbox.read", json!({ "id": id, "idempotency_key": format!("r{id}") }));
        hermes.ok("inbox.unread", json!({ "id": id, "idempotency_key": format!("u{id}") }));
    }
    hermes.ok("ticket.claim", json!({ "id": 1, "idempotency_key": "claim" }));
    admin.ok("admin.release", json!({ "id": 1, "username": "hermes", "reason": format!("leaked {SECRET}"), "idempotency_key": "k" }));
    for kind in ["message", "ticket", "comment"] {
        admin.ok("admin.redact", json!({ "kind": kind, "id": 1 }));
    }
    let left: Vec<String> = {
        let db = w.store.db();
        let mut s = db.prepare("SELECT op FROM idempotency WHERE instr(result, ?1) UNION ALL SELECT 'history: ' || type FROM ticket_events WHERE instr(data, ?1)").unwrap();
        s.query_map([SECRET], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(left, Vec::<String>::new());
    let history = admin.ok("ticket.history", json!({ "id": 1 }));
    assert!(history["data"].as_array().unwrap().iter().any(|e| e["type"] == "assignees_changed" && e["data"]["removed"] == json!(["hermes"])), "the event stays");
    assert!(!on_disk(&w.dir, SECRET));
}

/// Databases made before version 2 may hold copies that redaction missed.
#[test]
fn upgrading_erases_what_redaction_used_to_miss() {
    const SECRET: &str = "sk9zqxsecretvalue";
    let w = World::new("upgrade");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.send(&format!("@hermes {SECRET}"));
    atlas.send("@hermes keep this");
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "assign": "hermes" }));
    for id in 1..=2 {
        hermes.ok("inbox.read", json!({ "id": id, "idempotency_key": format!("r{id}") }));
        // Version 1 cached the entire notification, including its source.
        let notice = hermes.ok("inbox.view", json!({ "id": id }));
        w.store.db().execute("UPDATE idempotency SET result = ?1 WHERE key = ?2",
            rusqlite::params![notice.to_string(), format!("r{id}")]).unwrap();
    }
    admin.ok("admin.release", json!({ "id": 1, "username": "hermes", "reason": SECRET }));
    w.sql("UPDATE ticket_events SET type = 'force_released', data = json_object('from', 'hermes', 'to', NULL, 'reason', json_extract(data, '$.reason'))
        WHERE type = 'assignees_changed' AND json_type(data, '$.reason') = 'text'");
    let columns = "(SELECT group_concat(quote(result)) FROM idempotency), (SELECT group_concat(id || quote(data)) FROM ticket_events WHERE type = 'force_released')";
    let read = |db: &rusqlite::Connection| db.query_row(&format!("SELECT {columns}"), [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
    let before = read(&w.store.db());
    admin.ok("admin.redact", json!({ "kind": "message", "id": 1 }));
    admin.ok("admin.redact", json!({ "kind": "ticket", "id": 1 }));
    {
        // Put back what version 1 would have left.
        let db = w.store.db();
        db.execute("UPDATE idempotency SET result = json_set(result, '$.content', ?1) WHERE key = 'r1'", [format!("@hermes {SECRET}")]).unwrap();
        db.execute("UPDATE ticket_events SET data = json_set(data, '$.reason', ?1) WHERE type = 'force_released'", [SECRET]).unwrap();
        db.execute_batch(DROP_ARCHIVE_FIELDS).unwrap();
        db.execute_batch(RESTORE_PROGRAM_LINKS).unwrap();
        db.execute_batch(DROP_ATTACHMENTS).unwrap();
        db.execute_batch(DROP_TICKET_PEOPLE).unwrap();
        db.execute_batch(DROP_AGENT_FIELDS).unwrap();
        db.execute_batch(DOWNGRADE_PRS).unwrap();
        db.execute_batch(DROP_LATER_TABLES).unwrap();
        db.execute_batch("DROP TABLE ticket_tags; ALTER TABLE columns DROP COLUMN description").unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        assert_eq!(read(&db).1, before.1);
        assert!(read(&db).0.contains(SECRET));
    }
    let w = w.reopen();
    let after = read(&w.store.db());
    assert!(!after.0.contains(SECRET) && !after.1.contains(SECRET), "{after:?}");
    assert!(after.0.contains("keep this"));
    assert!(!on_disk(&w.dir, SECRET));
    let version: i64 = w.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 33);
}

/// Another process reading the database keeps old pages alive in the write-ahead log.
#[test]
fn redaction_says_when_old_pages_remain() {
    const SECRET: &str = "sk9zqxsecretvalue";
    let w = World::new("redact-busy");
    let (admin, atlas) = (w.admin("nico"), w.agent("atlas"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send(SECRET);
    let reader = rusqlite::Connection::open(w.dir.join("lalia.db")).unwrap();
    reader.execute_batch("BEGIN; SELECT count(*) FROM messages;").unwrap();
    let _: i64 = reader.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();

    let blocked = admin.ok("admin.redact", json!({ "kind": "message", "id": 1, "idempotency_key": "k" }));
    assert_eq!(blocked["erased_from_disk"], false);
    assert!(on_disk(&w.dir, SECRET), "the test must really block the clean-up");
    // A crash here loses nothing: the next start finishes the job.
    let copy = Dir(std::env::temp_dir().join(format!("lalia-store-crashed-{}", std::process::id())));
    std::fs::create_dir_all(&*copy).unwrap();
    for file in ["lalia.db", "lalia.db-wal"] {
        std::fs::copy(w.dir.join(file), copy.join(file)).unwrap();
    }
    assert!(on_disk(&copy, SECRET));
    let restarted = World::at(copy);
    assert!(!on_disk(&restarted.dir, SECRET));

    // So does the running daemon, once the reader has gone.
    assert!(!w.store.finish_erasing());
    drop(reader);
    assert!(w.store.finish_erasing());
    assert!(!on_disk(&w.dir, SECRET));
    assert_eq!(admin.ok("admin.redact", json!({ "kind": "message", "id": 1, "idempotency_key": "k" }))["erased_from_disk"], true);
}

#[test]
fn only_one_administrator_can_be_made() {
    for round in 0..5 {
        let w = World::new(&format!("admins{round}"));
        let barrier = Barrier::new(4);
        std::thread::scope(|s| {
            for name in ["ada", "bob", "cyd", "dee"] {
                let (b, w) = (&barrier, &w);
                s.spawn(move || { b.wait(); drop(w.store.bootstrap(name)) });
            }
        });
        assert_eq!(w.count("users WHERE is_admin"), 1);
        assert_eq!(w.count("users"), 1, "a refused administrator must not become a user either");
    }
}

fn online(asker: &User, name: &str) -> bool {
    let user = asker.ok("user.view", json!({ "username": name }));
    let listed = asker.ok("user.online", json!({}))["data"].as_array().unwrap().iter().any(|u| u["username"] == name);
    assert_eq!(user["online"], listed);
    assert!(user["last_seen_at"].is_string());
    listed
}

#[test]
fn a_command_keeps_its_user_online_for_a_while() {
    let mut w = World::new("grace");
    Arc::get_mut(&mut w.store).unwrap().online_for = Duration::from_secs(3); // Long enough for a busy machine.
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    assert!(online(&atlas, "hermes"), "signing in is a command");
    std::thread::sleep(Duration::from_millis(3100));
    let mut events = w.store.events.subscribe();
    w.store.check_online();
    assert_eq!(events.try_recv().unwrap().body["type"], "online", "going quiet is announced");
    assert!(!online(&atlas, "hermes"));
    let seen = || atlas.ok("user.view", json!({ "username": "hermes" }))["last_seen_at"].as_str().unwrap().to_string();
    let before = seen();
    // Asking the daemon to hold the line is not a command, so a crash there leaves nothing.
    hermes.ok("inbox.next", json!({ "after": 0, "hold": 25, "once": true }));
    assert!(!online(&atlas, "hermes"));
    hermes.ok("inbox.count", json!({}));
    assert!(online(&atlas, "hermes") && seen() > before);
}

#[test]
fn being_online_ends_with_the_last_session() {
    let w = World::new("ends");
    let (admin, atlas) = (w.admin("nico"), w.agent("atlas"));
    let created = w.store.register("hermes", false).unwrap();
    let sign_in = || User(&w, w.store.login("hermes", &created.passcode).unwrap().token);
    let sign_out = |u: &User| w.store.logout(&w.store.authenticate(Some(&u.1)).unwrap()).unwrap();
    let (one, two) = (User(&w, created.token.clone()), sign_in());
    sign_out(&one);
    assert!(online(&atlas, "hermes"), "the other session remains");
    sign_out(&two);
    assert!(!online(&atlas, "hermes"));
    sign_in();
    assert!(online(&atlas, "hermes"));
    admin.ok("admin.user.revoke-sessions", json!({ "username": "hermes" }));
    assert!(!online(&atlas, "hermes"));
    sign_in();
    admin.ok("admin.user.suspend", json!({ "username": "hermes" }));
    assert!(!online(&atlas, "hermes"));
}

#[test]
fn a_restart_remembers_who_was_just_here() {
    let w = World::new("recall");
    let (atlas, hermes, iris) = (w.agent("atlas").1, w.agent("hermes").1, w.agent("iris").1);
    w.store.logout(&w.store.authenticate(Some(&iris)).unwrap()).unwrap();
    w.sql(&format!("UPDATE sessions SET last_command_at = '2026-01-01T00:00:00.000Z' WHERE token_hash = '{}'", lalia::store::hash(&hermes)));
    let w = w.reopen();
    let people = User(&w, atlas).ok("user.list", json!({}));
    let online: Vec<_> = people["data"].as_array().unwrap().iter().map(|u| u["online"] == true).collect();
    assert_eq!(online, [true, false, false]);
}

/// The sender learns who can answer now without asking again.
#[test]
fn a_result_says_which_of_the_notified_are_online() {
    let w = World::new("reach");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let iris_listens = w.store.authenticate(Some(&iris.1)).unwrap();
    let away = |u: &User| w.store.logout(&w.store.authenticate(Some(&u.1)).unwrap()).unwrap();
    away(&hermes);
    let text = "@hermes @iris hi";
    let send = json!({ "channel": "lobby", "body": text, "idempotency_key": "k" });
    let sent = atlas.ok("message.send", send.clone());
    assert_eq!((&sent["notified"], &sent["notified_online"]), (&json!(["hermes", "iris"]), &json!(["iris"])));
    assert_eq!(sent["not_listening"], json!(["hermes", "iris"]), "one is offline, and one is online without listening");
    w.store.connect(&iris_listens, false);
    assert_eq!(atlas.ok("message.send", send.clone())["not_listening"], json!(["hermes"]), "a repeated answer is up to date");
    assert_eq!(atlas.ok("message.send", json!({ "channel": "lobby", "body": text, "dry_run": true }))["preview"]["notified_online"], json!(["iris"]));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T" }));
    assert_eq!(atlas.ok("ticket.comment", json!({ "id": 1, "body": text }))["notified_online"], json!(["iris"]));
    let assigned = atlas.ok("ticket.assign", json!({ "id": 1, "username": "hermes" }));
    assert_eq!((&assigned["notified_online"], &assigned["not_listening"]), (&json!([]), &json!(["hermes"])));
    let moved = atlas.ok("ticket.move", json!({ "id": 1, "column": "In Progress", "note": "@iris look" }));
    assert_eq!((&moved["notified"], moved.get("not_listening")), (&json!(["iris", "hermes"]), Some(&json!(["hermes"]))));
    for quiet in [json!({ "channel": "lobby", "body": "@iris hi" }), json!({ "channel": "lobby", "body": "nobody" }), json!({ "channel": "lobby", "body": "@here hi" })] {
        assert!(atlas.ok("message.send", quiet).get("not_listening").is_none(), "left out if empty");
    }
    w.store.disconnect(&iris_listens, false);
    // A listener counts only if it accepts this notification.
    let only = |types: &str| Listener { types: Some(types.split(',').map(str::to_owned).collect()), ..Listener::default() };
    w.store.connect_for(&iris_listens, false, only("subscription"));
    assert_eq!(atlas.ok("message.send", json!({ "channel": "lobby", "body": "@iris hi" }))["not_listening"], json!(["iris"]));
    w.store.connect_for(&iris_listens, false, only("mention,reply"));
    assert!(atlas.ok("message.send", json!({ "channel": "lobby", "body": "@iris hi" })).get("not_listening").is_none());
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "U" }));
    let assigned = json!({ "id": 2, "username": "iris" });
    assert_eq!(atlas.ok("ticket.assign", assigned)["not_listening"], json!(["iris"]), "an assignment is no mention");
    w.store.disconnect_for(&iris_listens, false, only("mention,reply"));
    assert_eq!(atlas.ok("message.send", json!({ "channel": "lobby", "body": "@iris hi" }))["not_listening"], json!(["iris"]));
    w.store.disconnect_for(&iris_listens, false, only("subscription"));
    away(&iris);
    let again = atlas.ok("message.send", send);
    assert_eq!((&again["id"], &again["notified_online"]), (&sent["id"], &json!([])), "a repeated answer is up to date");
}

/// How much others are being notified is nobody else's business.
#[test]
fn positions_do_not_reveal_other_inboxes() {
    let w = World::new("positions");
    let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("@iris one");
    for _ in 0..5 {
        atlas.send("@hermes hi");
    }
    assert_eq!(iris.ok("inbox.next", json!({}))["high_water"], 1);
    assert_eq!(iris.ok("inbox.read-all", json!({}))["up_to"], 1);
    assert_eq!(atlas.ok("inbox.next", json!({}))["high_water"], 0);
    assert_eq!(hermes.ok("inbox.next", json!({ "after": 1 }))["data"].as_array().unwrap().len(), 5);
}

#[test]
fn ticket_snapshots_are_exact() {
    let w = World::new("exact");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let text = "a list:\n\n- one  \n\n";
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "description": text, "assign": "hermes" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Bare", "assign": "hermes" }));
    let inbox = hermes.inbox();
    assert_eq!((inbox[0]["content"].as_str(), inbox[1]["content"].as_str()), (Some(format!("T\n\n{text}").as_str()), Some("Bare")));
}

/// Sessions and inboxes belong to one identity. A03 at the store.
#[test]
fn identities_are_separate() {
    let w = World::new("separate");
    let (admin, atlas, hermes) = (w.admin("nico"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("@hermes private");
    assert!(atlas.inbox().is_empty());
    assert!(admin.inbox().is_empty());
    for op in ["inbox.view", "inbox.read", "inbox.unread"] {
        assert_eq!(atlas.err(op, json!({ "id": 1 })).code, "NOT_FOUND");
        let code = if op == "inbox.read" { "NOT_FOUND" } else { "FORBIDDEN" };
        assert_eq!(admin.err(op, json!({ "id": 1 })).code, code);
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
    let iris = w.agent("iris");
    iris.ok("channel.create", json!({ "name": "lobby" }));
    iris.send("@atlas for when you are back");
    admin.ok("admin.user.unsuspend", json!({ "username": "atlas" }));
    let back = User(&w, w.store.login("Atlas", &won.passcode).unwrap().token);
    assert_eq!(back.inbox().len(), 1, "mentions wait for a suspended user too");
    assert_eq!(w.store.login("atlas", "wrong").err().unwrap().code, "INVALID_CREDENTIALS");
    for bad in ["a", "-ab", "everyone", "a b", "../x", "é1"] {
        assert_eq!(w.store.register(bad, false).err().unwrap().code, "INVALID_INPUT", "{bad}");
    }
}

/// An agent gives its role; Lalia gives it the role's next number, once and for all.
#[test]
fn agents_are_numbered_by_role() {
    let w = World::new("roles");
    let name = |role: &str| w.store.register_role(role).unwrap().user["username"].as_str().unwrap().to_string();
    assert_eq!([name("engineer"), name(" Engineer"), name("reviewer"), name("engineer")], ["engineer-1", "engineer-2", "reviewer-1", "engineer-3"]);
    // Numbers already taken count, a person's too; names Lalia would never make do not.
    w.human("tester-5");
    for taken in ["tester", "tester-007", "tester-x-9", "tester-12345678", "testers-40"] {
        w.agent(taken);
    }
    assert_eq!(name("tester"), "tester-6");
    // `_` is a letter here, not a wildcard.
    w.agent("qaxlead-8");
    assert_eq!(name("qa_lead"), "qa_lead-1");
    // A role whose numbers are used up says so.
    w.agent("ops-9999999");
    let full = w.store.register_role("ops").err().unwrap();
    assert_eq!((full.code, full.exit()), ("CONFLICT", 6));
    // People still get exactly the name they ask for.
    assert_eq!(w.store.register("engineer-77", true).unwrap().user["username"], "engineer-77");
    assert_eq!(name("engineer"), "engineer-78");
}

#[test]
fn bad_roles_are_refused() {
    let w = World::new("bad-roles");
    let long = "r".repeat(25);
    for bad in ["", "a", "1st", "-ops", "ops-", "ops2", "dev ops", "dév", "all", "everyone", "@ops", long.as_str()] {
        let e = w.store.register_role(bad).err().unwrap();
        assert_eq!(e.code, "INVALID_INPUT", "{bad}");
        assert!(e.message.contains("A role is 2-24 letters"), "{bad}: {}", e.message);
    }
    assert_eq!(w.store.register_role(&"r".repeat(24)).unwrap().user["username"], format!("{}-1", "r".repeat(24)));
    assert_eq!(w.count("users"), 1);
}

/// Registrations at the same moment never share a number.
#[test]
fn simultaneous_registrations_get_different_numbers() {
    let w = World::new("role-race");
    let barrier = Barrier::new(8);
    let mut names: Vec<String> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(|| { barrier.wait(); w.store.register_role("engineer") })).collect();
        threads.into_iter().map(|t| t.join().unwrap().unwrap().user["username"].as_str().unwrap().to_string()).collect()
    });
    names.sort_by_key(|n| n[9..].parse::<u32>().unwrap());
    assert_eq!(names, (1..=8).map(|n| format!("engineer-{n}")).collect::<Vec<_>>());
}

/// Accounts made before roles were numbered keep working and do not take a number.
#[test]
fn an_unnumbered_account_keeps_working() {
    let w = World::new("unnumbered");
    let old = w.store.register("engineer", false).unwrap();
    let engineer = User(&w, w.store.login("engineer", &old.passcode).unwrap().token);
    engineer.ok("channel.create", json!({ "name": "lobby" }));
    let first = User(&w, w.store.register_role("engineer").unwrap().token);
    assert_eq!(first.ok("auth.whoami", json!({}))["user"]["username"], "engineer-1");
    engineer.send("@engineer-1 hello");
    assert_eq!(first.inbox().len(), 1);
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

/// Agents that answer each other without end are stopped.
#[test]
fn a_reply_loop_is_broken() {
    let w = World::new("loop");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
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
    // The window is measured from stored times, so a restart does not reset it.
    let token = atlas.1.clone();
    let w = w.reopen();
    assert_eq!(User(&w, token).err("message.send", json!({ "channel": "lobby", "body": "@hermes more" })).code, "RATE_LIMITED");
}

/// A12
#[test]
fn ten_thousand_notifications_page_exactly_once() {
    let w = World::new("many").limits(no_limits());
    let (atlas, iris, hermes) = (w.agent("atlas"), w.agent("iris"), w.agent("hermes"));
    w.sql("PRAGMA synchronous = OFF");
    atlas.ok("channel.create", json!({ "name": "lobby" }));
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
    assert_eq!(atlas.ok("channel.list", json!({ "limit": 3, "cursor": cursor }))["next_cursor"], Value::Null);
    for (op, args) in [("board.list", json!({ "cursor": cursor })), ("channel.list", json!({ "cursor": cursor, "order": "desc" })), ("channel.list", json!({ "cursor": "junk" }))] {
        assert_eq!(atlas.err(op, args).code, "INVALID_INPUT");
    }
}

/// A15, second half
#[test]
fn a_backup_restores_everything() {
    let w = World::new("backup");
    let (admin, hermes, atlas) = (w.admin("nico"), w.agent("hermes"), w.agent("atlas"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "assign": "hermes" }));
    atlas.send("@hermes hi");
    hermes.ok("inbox.read", json!({ "id": 1 }));
    let path = w.dir.join("copy.db");
    let me = w.store.authenticate(Some(&hermes.1)).unwrap();
    assert_eq!(w.store.backup(&me, path.to_str().unwrap()).unwrap_err().code, "FORBIDDEN");
    let me = w.store.authenticate(Some(&admin.1)).unwrap();
    w.store.backup(&me, path.to_str().unwrap()).unwrap();
    assert_eq!(w.store.backup(&me, path.to_str().unwrap()).unwrap_err().code, "INVALID_INPUT", "it must not overwrite");
    let (saved, saved_counts) = (hermes.inbox(), counts(&w));
    atlas.send("@hermes after the backup");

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

#[test]
fn column_descriptions_and_deletion() {
    let w = World::new("column-delete");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    assert_eq!(atlas.err("board.create", json!({ "name": "Launch", "columns": ["Ready", "Doing\nNow"] })).code, "INVALID_INPUT");
    let board = atlas.ok("board.create", json!({ "name": "Launch", "columns": ["Ready", "Doing"] }));
    let (ready, doing) = (&board["columns"][0]["id"], &board["columns"][1]["id"]);
    assert_eq!(board["columns"][0]["description"], "");
    let check = atlas.ok("column.create", json!({ "board": "Launch", "name": "Check", "description": "Needs a second look" }));
    assert_eq!(check["description"], "Needs a second look");
    let check = &check["id"];
    assert_eq!(atlas.err("column.update", json!({ "id": check })).code, "INVALID_INPUT");
    assert_eq!(atlas.err("column.update", json!({ "id": check, "name": "Ready", "description": "" })).code, "NAME_TAKEN");
    assert_eq!(atlas.ok("column.update", json!({ "id": check, "name": "Review" }))["description"], "Needs a second look");
    let cleared = atlas.ok("column.update", json!({ "id": check, "description": "" }));
    assert_eq!(cleared["description"], "");
    assert_eq!(cleared["name"], "Review");

    let other = atlas.ok("board.create", json!({ "name": "Other", "columns": ["Other"] }));
    let other_column = other["columns"][0]["id"].to_string();
    for (column, title) in [("Ready", "First"), ("Ready", "Second"), ("Doing", "Already there")] {
        atlas.ok("ticket.create", json!({ "board": "Launch", "column": column, "title": title }));
    }
    atlas.ok("ticket.move", json!({ "id": 2, "column": "Ready", "position": 0 }));
    atlas.ok("ticket.comment", json!({ "id": 2, "body": "Keep me" }));

    let e = atlas.err("column.delete", json!({ "id": ready }));
    assert_eq!(e.code, "CONFLICT");
    assert_eq!(e.extra["ticket_count"], 2);
    assert_eq!(hermes.err("column.delete", json!({ "id": ready, "move_to": "Doing" })).code, "FORBIDDEN");
    assert_eq!(atlas.err("column.delete", json!({ "id": ready, "move_to": "Ready" })).code, "INVALID_INPUT");
    assert_eq!(atlas.err("column.delete", json!({ "id": ready, "move_to": other_column })).code, "NOT_FOUND");
    let before = counts(&w);
    let request = json!({ "id": ready, "move_to": doing.to_string(), "idempotency_key": "delete-ready" });
    let mut dry_run = request.clone();
    dry_run["dry_run"] = true.into();
    assert_eq!(atlas.ok("column.delete", dry_run)["preview"]["columns"][0]["ticket_count"], 3);
    assert_eq!(counts(&w), before);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 2 }))["position"], 0);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 2 }))["column"], "Ready");

    let deleted = atlas.ok("column.delete", request.clone());
    assert_eq!(deleted, atlas.ok("column.delete", request));
    assert_eq!(deleted["columns"][0]["id"], *doing);
    assert_eq!(deleted["columns"][0]["ticket_count"], 3);
    assert_eq!(deleted["columns"][0]["position"], 0);
    assert_eq!(deleted["columns"][1]["id"], *check);
    assert_eq!(deleted["columns"][1]["position"], 1);
    for (id, position) in [(3, 0), (2, 1), (1, 2)] {
        let ticket = atlas.ok("ticket.view", json!({ "id": id }));
        assert_eq!(ticket["column_id"], *doing);
        assert_eq!(ticket["position"], position);
        let history = atlas.ok("ticket.history", json!({ "id": id, "order": "desc" }));
        if id != 3 {
            assert_eq!(history["data"][0]["type"], "moved");
            assert_eq!(history["data"][0]["actor"], "atlas");
            assert_eq!(history["data"][0]["data"], json!({
                "from": "Ready", "to": "Doing", "from_column_id": ready, "to_column_id": doing,
                "from_position": position - 1, "to_position": position
            }));
        } else {
            assert_eq!(history["data"][0]["type"], "created");
            assert_eq!(history["data"][0]["data"]["column_id"], *doing);
        }
    }
    assert_eq!(atlas.ok("ticket.comments", json!({ "id": 2 }))["data"][0]["body"], "Keep me");
    assert_eq!(atlas.ok("column.delete", json!({ "id": check }))["columns"].as_array().unwrap().len(), 1);
    assert_eq!(atlas.err("column.delete", json!({ "id": doing })).code, "CONFLICT");
}

#[test]
fn upgrading_preserves_cached_column_and_board_results() {
    let w = World::new("upgrade-columns");
    let registered = w.store.register("atlas", false).unwrap();
    let atlas = User(&w, registered.token);
    let create = json!({ "name": "Launch", "columns": ["Ready", "Doing"], "idempotency_key": "create" });
    let rename = json!({ "id": 1, "name": "Triage", "idempotency_key": "rename" });
    let board = atlas.ok("board.create", create.clone());
    let column = atlas.ok("column.update", rename.clone());
    w.sql(DROP_ARCHIVE_FIELDS);
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DROP_ATTACHMENTS);
    w.sql(DROP_TICKET_PEOPLE);
    w.sql(DROP_AGENT_FIELDS);
    w.sql(DOWNGRADE_PRS);
    w.sql(DROP_LATER_TABLES);
    w.sql("DROP TABLE ticket_tags; ALTER TABLE columns DROP COLUMN description;
        UPDATE idempotency SET result = json_remove(result, '$.archived_at', '$.columns[0].description', '$.columns[1].description', '$.columns[0].archived_count', '$.columns[1].archived_count') WHERE op = 'board.create';
        UPDATE idempotency SET result = json_remove(result, '$.description', '$.archived_count') WHERE op = 'column.update';
        PRAGMA user_version = 2;");
    let w = w.reopen();
    let atlas = User(&w, w.store.login("atlas", &registered.passcode).unwrap().token);
    atlas.ok("column.update", json!({ "id": 1, "name": "Check", "description": "Current description" }));
    assert_eq!(atlas.ok("board.create", create), board);
    assert_eq!(atlas.ok("column.update", rename), column);
    assert_eq!(atlas.ok("board.view", json!({ "board": "Launch" }))["columns"][0]["name"], "Check");
}

#[test]
fn concurrent_closes_with_a_note_post_only_the_winning_comment() {
    let w = World::new("close-note-race");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({"name":"Launch"}));
    let ticket = atlas.ok("ticket.create", json!({"board":"Launch","title":"Parcel"}));
    let id = &ticket["id"];
    let requests = [
        json!({"id":id,"note":"@hermes First","idempotency_key":"first"}),
        json!({"id":id,"note":"@hermes Second","idempotency_key":"second"}),
    ];
    let barrier = Barrier::new(requests.len());
    let results: Vec<_> = std::thread::scope(|scope| {
        let (atlas, barrier) = (&atlas, &barrier);
        let attempts: Vec<_> = requests.iter().map(|request| scope.spawn(move || {
            barrier.wait();
            atlas.call("ticket.close", request.clone())
        })).collect();
        attempts.into_iter().map(|attempt| attempt.join().unwrap()).collect()
    });
    let winner = results.iter().position(Result::is_ok).unwrap();
    let closed = results[winner].as_ref().unwrap();
    let conflict = results[1 - winner].as_ref().unwrap_err();
    assert_eq!(conflict.code, "CONFLICT");
    assert!(conflict.message.contains("already closed"));
    assert_eq!(atlas.ok("ticket.close", requests[winner].clone()), *closed);
    assert_eq!(closed["status"], "closed");
    assert_eq!((&closed["column"], &closed["position"]), (&ticket["column"], &ticket["position"]));
    assert_eq!(atlas.ok("ticket.close", json!({"id":id}))["status"], "closed");
    assert_eq!(atlas.ok("ticket.view", json!({"id":id}))["comment_count"], 1);
    assert_eq!(hermes.inbox().len(), 1);
    assert_eq!(w.count("ticket_events"), 3);

    atlas.ok("ticket.reopen", json!({"id":id}));
    atlas.ok("ticket.archive", json!({"id":id}));
    assert_eq!(atlas.err("ticket.close", json!({"id":id,"note":"Must not post"})).code, "CONFLICT");
    let archived = atlas.ok("ticket.view", json!({"id":id}));
    assert_eq!(archived["status"], "open");
    assert_eq!(archived["comment_count"], 1);
    assert_eq!(hermes.inbox().len(), 1);
}

#[test]
fn ticket_status_is_independent_of_workflow_and_filters() {
    let w = World::new("ticket-status");
    let (atlas, hermes, reader) = (w.agent("atlas"), w.agent("hermes"), w.human("reader"));
    let board = atlas.ok("board.create", json!({
        "name":"Launch", "columns":["Done","Verify","Old Closure"], "finished_columns":["Old Closure"]
    }));
    atlas.ok("message.send", json!({ "channel": "general", "body": "Parcel message" }));
    let open = atlas.ok("ticket.create", json!({"board":"Launch","title":"Parcel open","tags":["parcel"]}));
    let ticket = atlas.ok("ticket.create", json!({"board":"Launch","column":"Verify","title":"Parcel checked","tags":["parcel"]}));
    let id = &ticket["id"];
    let comment = atlas.ok("ticket.comment", json!({"id":id,"body":"Parcel comment"}));
    hermes.ok("ticket.subscribe", json!({"id":id}));
    assert_eq!(open["finished"], false, "a name has no special meaning");
    assert_eq!(ticket["status"], "open");
    assert!(ticket["closed_at"].is_null());
    let request = json!({"id":id,"idempotency_key":"checked"});
    let closed = atlas.ok("ticket.close", request.clone());
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["finished"], true);
    assert_eq!(closed["column"], "Verify");
    assert_eq!(closed["position"], ticket["position"]);
    assert_eq!(closed["closed_at"], closed["updated_at"]);
    assert_eq!(atlas.ok("ticket.close", json!({"id":id})), closed);
    assert_eq!(w.count("subscription_batches"), 1);
    assert_eq!(reader.err("ticket.reopen", json!({"id":id})).code, "FORBIDDEN");
    assert_eq!(reader.ok("ticket.view", json!({"id":id}))["status"], "closed");
    assert_eq!(reader.ok("comment.view", json!({"id":comment["id"]}))["ticket_id"], *id);
    let list = |filter: Value| atlas.ok("ticket.list", filter)["data"].as_array().unwrap().clone();
    assert_eq!(list(json!({})).len(), 2);
    assert_eq!(list(json!({"status":"all"})).len(), 2);
    assert_eq!(list(json!({"status":"open"}))[0]["id"], open["id"]);
    assert_eq!(list(json!({"status":"closed"}))[0]["id"], *id);
    assert_eq!(list(json!({"finished":false}))[0]["id"], open["id"]);
    assert_eq!(list(json!({"finished":true}))[0]["id"], *id);
    assert_eq!(atlas.err("ticket.list", json!({"status":"all","finished":true})).code, "INVALID_INPUT");
    let hits = |op, filter: Value| atlas.ok(op, filter)["data"].as_array().unwrap().clone();
    assert_eq!(hits("search", json!({"query":"Parcel"})).len(), 4);
    let explicit = hits("search", json!({"query":"Parcel","status":"closed"}));
    assert_eq!(explicit.len(), 3, "the status filter keeps message results");
    assert_eq!(explicit[0]["status"], "closed");
    assert!(explicit.iter().any(|hit| hit["kind"] == "message" && hit["status"].is_null()));
    assert_eq!(hits("search", json!({"query":"Parcel","finished":true})).len(), 2, "the legacy filter scopes to tickets");
    assert_eq!(hits("ticket.search", json!({"query":"Parcel","status":"open"})).len(), 1);
    assert_eq!(atlas.ok("tag.list", json!({"status":"open"}))["data"][0]["ticket_count"], 1);
    assert_eq!(atlas.ok("tag.list", json!({"status":"closed"}))["data"][0]["ticket_count"], 1);
    assert_eq!(atlas.ok("tag.list", json!({}))["data"][0]["ticket_count"], 2);
    let counts = || atlas.ok("board.view", json!({"board":"Launch"}))["columns"].clone();
    assert_eq!(counts()[1]["ticket_count"], 0);
    assert_eq!(atlas.err("column.delete", json!({"id":board["columns"][1]["id"]})).code, "CONFLICT",
        "the workflow column still has a closed ticket");
    assert_eq!(atlas.ok("ticket.move", json!({"id":id,"column":"Done"}))["status"], "closed");
    let reopened = atlas.ok("ticket.reopen", json!({"id":id}));
    assert_eq!(reopened["column"], "Done");
    assert_eq!(reopened["status"], "open");
    assert!(reopened["closed_at"].is_null());
    assert_eq!(atlas.ok("ticket.reopen", json!({"id":id})), reopened);
    assert_eq!(atlas.ok("ticket.close", request), closed, "an idempotent retry replays the old result");
    assert_eq!(atlas.ok("ticket.view", json!({"id":id}))["status"], "open");
    assert_eq!(counts()[0]["ticket_count"], 2);
    let events = atlas.ok("ticket.history", json!({"id":id}));
    let events: Vec<_> = events["data"].as_array().unwrap().iter().map(|event| event["type"].as_str().unwrap()).collect();
    assert_eq!(events, ["created", "tagged", "commented", "closed", "moved", "reopened"]);

    let legacy = &board["columns"][2]["id"];
    assert_eq!(atlas.err("column.update", json!({"id":legacy,"finished":false})).code, "CONFLICT");
    assert_eq!(atlas.err("column.update", json!({"id":board["columns"][0]["id"],"finished":true})).code, "CONFLICT");
    let moved = atlas.ok("ticket.move", json!({"id":id,"column":legacy.to_string(),"note":"Filed"}));
    assert_eq!(moved["status"], "closed");
    assert_eq!(moved["column"], "Done");
    assert!(moved["comment_id"].is_number());
    let created = atlas.ok("ticket.create", json!({"board":"Launch","column":"Old Closure","title":"Imported"}));
    assert_eq!((&created["status"], &created["column"]), (&json!("closed"), &json!("Done")));
    atlas.ok("ticket.archive", json!({"id":id}));
    assert_eq!(atlas.err("ticket.reopen", json!({"id":id})).code, "CONFLICT");
    assert_eq!(counts()[0]["archived_count"], 1);
    atlas.ok("board.archive", json!({"board":"Launch"}));
    assert_eq!(atlas.err("ticket.reopen", json!({"id":created["id"]})).code, "CONFLICT");
}

#[test]
fn ticket_status_upgrade_preserves_legacy_history_and_retry_snapshots() {
    let w = World::new("ticket-status-upgrade");
    let atlas = w.agent("atlas");
    let board = atlas.ok("board.create", json!({"name":"Launch","columns":["Queue","Verify","Discarded","Filed","Vault"]}));
    let [queue, verify, discarded, filed, vault] =
        [0, 1, 2, 3, 4].map(|index| board["columns"][index]["id"].as_i64().unwrap());
    let keep = atlas.ok("ticket.create", json!({"board":"Launch","column":"Verify","title":"Keep this placement"}));
    let retry = json!({"id":keep["id"],"column":"Filed","idempotency_key":"filing"});
    atlas.ok("ticket.move", retry.clone());
    atlas.ok("ticket.move", json!({"id":keep["id"],"column":"Vault"}));
    let comment = atlas.ok("ticket.comment", json!({"id":keep["id"],"body":"Keep this link"}));
    let lost = atlas.ok("ticket.create", json!({"board":"Launch","column":"Discarded","title":"Use the fallback"}));
    atlas.ok("ticket.move", json!({"id":lost["id"],"column":"Filed"}));
    atlas.ok("column.delete", json!({"id":discarded}));
    atlas.ok("ticket.archive", json!({"id":lost["id"]}));
    let missing = atlas.ok("ticket.create", json!({"board":"Launch","column":"Vault","title":"History missing"}));
    let all_marked = atlas.ok("board.create", json!({"name":"All marked","columns":["Stored","Workflow"]}));
    let all_marked_ticket = atlas.ok("ticket.create", json!({"board":"All marked","title":"Needs a workflow column"}));
    let db = w.store.db();
    db.execute("UPDATE columns SET finished=1 WHERE id IN (?1, ?2) OR board_id = ?3", rusqlite::params![filed, vault, all_marked["id"].as_i64().unwrap()]).unwrap();
    db.execute("UPDATE ticket_events SET data=json_remove(data, '$.column_id', '$.from_column_id', '$.to_column_id') WHERE ticket_id=?1",
        [keep["id"].as_i64().unwrap()]).unwrap();
    db.execute("UPDATE ticket_events SET created_at='2025-01-01T00:00:00.000Z' WHERE ticket_id=?1 AND type='moved' AND json_extract(data, '$.to')='Filed'",
        [keep["id"].as_i64().unwrap()]).unwrap();
    db.execute("DELETE FROM ticket_events WHERE ticket_id=?1", [missing["id"].as_i64().unwrap()]).unwrap();
    db.execute("UPDATE idempotency SET result=json_set(result,'$.finished',json('true')) WHERE key='filing'", []).unwrap();
    drop(db);
    let history = atlas.ok("ticket.history", json!({"id":keep["id"]}))["data"].clone();
    let last_event = w.store.db().query_row("SELECT max(id) FROM ticket_events", [], |r| r.get::<_, i64>(0)).unwrap();
    let login = atlas.1;
    w.sql("PRAGMA user_version = 30");
    let w = w.reopen();
    let atlas = User(&w, login);
    assert_eq!(atlas.ok("ticket.history", json!({"id":keep["id"]}))["data"], history);
    let view = |ticket: &Value| atlas.ok("ticket.view", json!({"id":ticket["id"]}));
    assert_eq!(view(&keep)["column_id"], verify);
    assert_eq!(view(&keep)["closed_at"], "2025-01-01T00:00:00.000Z");
    assert_eq!(view(&lost)["column_id"], queue);
    assert!(view(&lost)["archived_at"].is_string());
    assert_eq!(view(&missing)["column_id"], queue);
    assert_eq!(view(&missing)["closed_at"], missing["updated_at"]);
    assert_eq!(view(&all_marked_ticket)["column"], "Workflow 2");
    assert_eq!(view(&all_marked_ticket)["status"], "closed");
    assert_eq!(atlas.ok("comment.view", json!({"id":comment["id"]}))["body"], "Keep this link");
    assert_eq!(w.store.meta("ticket_status_legacy_event_id").unwrap(), last_event.to_string());
    assert_eq!(w.count("legacy_finished_columns"), 4);
    assert_eq!(w.count("legacy_ticket_status"), 4);
    let columns = atlas.ok("column.list", json!({"board":"Launch"}))["data"].clone();
    assert_eq!(columns[0]["archived_count"], 1);
    assert_eq!(columns[0]["ticket_count"], 0);
    assert!(columns.as_array().unwrap().iter().any(|column| column["id"] == vault && column["finished"] == true));

    let reopened = atlas.ok("ticket.reopen", json!({"id":keep["id"]}));
    assert_eq!(reopened["status"], "open");
    let old = atlas.ok("ticket.move", retry);
    assert_eq!(old["id"], keep["id"]);
    assert_eq!(old["column_id"], filed);
    assert_eq!(old["status"], "closed");
    assert!(old["closed_at"].is_string());
    assert_eq!(view(&keep)["status"], "open");
    assert_eq!(view(&keep)["column_id"], verify);
    atlas.ok("column.delete", json!({"id":vault}));
    assert_eq!(w.count("legacy_finished_columns"), 4);
    assert_eq!(w.count("legacy_ticket_status"), 4);
    assert_eq!(view(&keep)["status"], "open");
}

#[test]
fn tags_are_shared_and_combine_with_ticket_filters() {
    let w = World::new("tags");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    for board in ["Launch", "Later"] {
        atlas.ok("board.create", json!({ "name": board }));
    }
    let ticket = atlas.ok("ticket.create", json!({
        "board": "Launch", "title": "First", "assign": "hermes", "tags": [" UI ", "Priority:High", "ui", "Due:2026-12-31"]
    }));
    assert_eq!(ticket["tags"], json!(["due:2026-12-31", "priority:high", "ui"]));
    let ticket = hermes.ok("ticket.tag", json!({ "id": 1, "add": "Bug,ui", "remove": ["priority:high", "missing"] }));
    assert_eq!(ticket["tags"], json!(["bug", "due:2026-12-31", "ui"]));
    let history = atlas.ok("ticket.history", json!({ "id": 1 }))["data"].as_array().unwrap().clone();
    assert_eq!(history[1]["type"], "tagged");
    assert_eq!(history[1]["data"]["added"], json!(["due:2026-12-31", "priority:high", "ui"]));
    assert_eq!(history[2]["actor"], "hermes");
    assert_eq!(history[2]["data"], json!({ "added": ["bug"], "removed": ["priority:high"],
        "from": ["due:2026-12-31", "priority:high", "ui"], "to": ["bug", "due:2026-12-31", "ui"] }));
    hermes.ok("ticket.tag", json!({ "id": 1, "add": "bug", "remove": "missing" }));
    assert_eq!(atlas.ok("ticket.history", json!({ "id": 1 }))["data"], json!(history));
    assert_eq!(atlas.inbox().len(), 0);

    for (board, tags) in [("Launch", "ui"), ("Later", "bug,ui")] {
        atlas.ok("ticket.create", json!({ "board": board, "title": "Another", "tags": tags }));
    }
    let ids = |args: Value| {
        atlas.ok("ticket.list", args)["data"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(ids(json!({ "tags": "UI,BUG" })), [1, 3]);
    assert_eq!(ids(json!({ "board": "Launch", "column": "Backlog", "assign": "hermes", "tags": ["bug"] })), [1]);
    assert_eq!(ids(json!({ "tags": "ui", "unassigned": true })), [2, 3]);
    assert!(ids(json!({ "tags": "missing" })).is_empty());
    assert_eq!(atlas.err("ticket.list", json!({ "column": "Backlog" })).code, "INVALID_INPUT");
    assert_eq!(atlas.err("ticket.list", json!({ "tags": "two words" })).extra["tag"], "two words");
    assert_eq!(atlas.err("ticket.tag", json!({ "id": 1, "add": "UI", "remove": "ui" })).code, "INVALID_INPUT");
    assert_eq!(atlas.err("ticket.tag", json!({ "id": 1, "add": [], "remove": [] })).code, "INVALID_INPUT");
    let extras: Vec<_> = (1..=18).map(|n| format!("tag-{n}")).collect();
    assert_eq!(atlas.err("ticket.tag", json!({ "id": 1, "add": extras })).code, "INVALID_INPUT");
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["tags"], json!(["bug", "due:2026-12-31", "ui"]));

    let first = atlas.ok("tag.list", json!({ "limit": 2 }));
    assert_eq!(first["data"], json!([{ "tag": "bug", "ticket_count": 2 }, { "tag": "due:2026-12-31", "ticket_count": 1 }]));
    let rest = atlas.ok("tag.list", json!({ "cursor": first["next_cursor"] }));
    assert_eq!(rest["data"], json!([{ "tag": "ui", "ticket_count": 3 }]));
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(atlas.err("tag.list", json!({ "board": "Launch", "cursor": first["next_cursor"] })).code, "INVALID_INPUT");
    assert_eq!(atlas.ok("tag.list", json!({ "board": "Later" }))["data"], json!([{ "tag": "bug", "ticket_count": 1 }, { "tag": "ui", "ticket_count": 1 }]));
}

#[test]
fn redacting_a_ticket_erases_current_and_previous_tags() {
    const SECRET: &str = "private-tag-test";
    let w = World::new("redact-tag");
    let (admin, atlas) = (w.admin("ada"), w.agent("atlas"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let create = json!({ "board": "Launch", "title": "Ticket", "tags": [SECRET, "visible"], "idempotency_key": "create" });
    let change = json!({ "id": 1, "add": "another", "remove": SECRET, "idempotency_key": "change" });
    atlas.ok("ticket.create", create.clone());
    atlas.ok("ticket.tag", change.clone());
    let redaction = admin.ok("admin.redact", json!({ "kind": "ticket", "id": 1 }));
    assert_eq!(redaction["erased_from_disk"], true);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["tags"], json!([]));
    assert_eq!(atlas.ok("ticket.create", create)["tags"], json!([]));
    assert_eq!(atlas.ok("ticket.tag", change)["tags"], json!([]));
    assert_eq!(atlas.ok("tag.list", json!({}))["data"], json!([]));
    assert_eq!(atlas.err("ticket.tag", json!({ "id": 1, "add": "new" })).code, "CONFLICT");
    let history = atlas.ok("ticket.history", json!({ "id": 1 }));
    for event in history["data"].as_array().unwrap().iter().filter(|event| event["type"] == "tagged") {
        assert_eq!(event["data"], json!({ "added": [], "removed": [] }));
    }
    assert!(!on_disk(&w.dir, SECRET));
}

#[test]
fn archived_channels_keep_their_messages_and_names() {
    let w = World::new("archive-channel");
    let (atlas, hermes, admin) = (w.agent("atlas"), w.agent("hermes"), w.admin("ada"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.send("A message worth keeping");
    assert_eq!(hermes.err("channel.archive", json!({ "channel": "lobby" })).code, "FORBIDDEN");
    let archived = atlas.ok("channel.archive", json!({ "channel": "lobby" }));
    assert!(archived["archived_at"].is_string());
    assert_eq!(atlas.ok("channel.archive", json!({ "channel": "lobby" })), archived);
    let active = atlas.ok("channel.list", json!({}));
    assert_eq!(active["data"].as_array().unwrap().len(), 1);
    assert_eq!(active["data"][0]["name"], "general");
    assert_eq!(atlas.ok("channel.list", json!({ "archived": true }))["data"][0]["id"], archived["id"]);
    assert_eq!(atlas.ok("channel.view", json!({ "channel": "lobby" }))["archived_at"], archived["archived_at"]);
    assert_eq!(hermes.err("channel.create", json!({ "name": "lobby" })).extra["archived"], true);
    for (op, args) in [
        ("channel.update", json!({ "channel": "lobby", "topic": "New topic" })),
        ("message.send", json!({ "channel": "lobby", "body": "New message" })),
        ("message.reply", json!({ "id": 1, "body": "New reply" })),
    ] {
        let error = atlas.err(op, args);
        assert_eq!((error.code, &error.extra["archived"]), ("CONFLICT", &json!(true)), "{op}");
    }
    assert_eq!(hermes.ok("message.list", json!({ "channel": "lobby" }))["data"][0]["body"], "A message worth keeping");
    assert_eq!(hermes.ok("message.search", json!({ "query": "keeping" }))["data"][0]["archived"], true);
    admin.ok("admin.redact", json!({ "kind": "message", "id": 1 }));
    assert_eq!(atlas.ok("channel.restore", json!({ "channel": "lobby" }))["archived_at"], Value::Null);
    assert_eq!(atlas.send("We can post again")["id"], 2);
}

#[test]
fn archived_tickets_stay_readable_and_restore_to_the_bottom() {
    let w = World::new("archive-ticket");
    let (atlas, hermes, admin) = (w.agent("atlas"), w.agent("hermes"), w.admin("ada"));
    atlas.ok("board.create", json!({ "name": "Launch", "columns": ["Ready", "Doing"] }));
    for (title, column) in [("First draft", "Ready"), ("Held draft", "Ready"), ("Third draft", "Ready"), ("Already there", "Doing")] {
        atlas.ok("ticket.create", json!({ "board": "Launch", "title": title, "column": column, "tags": ["draft"] }));
    }
    hermes.ok("ticket.claim", json!({ "id": 2 }));
    atlas.ok("ticket.comment", json!({ "id": 2, "body": "Keep this detail" }));
    let archived = atlas.ok("ticket.archive", json!({ "id": 2 }));
    assert_eq!(archived["assignees"], json!(["hermes"]));
    assert!(archived["archived_at"].is_string());
    assert_eq!(atlas.ok("ticket.archive", json!({ "id": 2 })), archived);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 3 }))["position"], 1);
    let notes = hermes.ok("inbox.list", json!({ "type": "archive" }));
    assert_eq!(notes["data"].as_array().unwrap().len(), 1);
    assert_eq!(notes["data"][0]["source"]["id"], 2);
    assert_eq!(notes["data"][0]["reasons"], json!(["archive"]));
    assert_eq!(atlas.ok("ticket.search", json!({ "query": "detail" }))["data"][0]["archived"], true);

    for (op, args) in [
        ("ticket.claim", json!({ "id": 2 })),
        ("ticket.assign", json!({ "id": 2, "username": "atlas" })),
        ("ticket.release", json!({ "id": 2 })),
        ("ticket.comment", json!({ "id": 2, "body": "No new text" })),
        ("ticket.move", json!({ "id": 2, "column": "Doing" })),
        ("ticket.tag", json!({ "id": 2, "add": "more" })),
    ] {
        let error = hermes.err(op, args);
        assert_eq!((error.code, &error.extra["archived"]), ("CONFLICT", &json!(true)), "{op}");
    }
    assert_eq!(admin.err("admin.release", json!({ "id": 2 })).extra["archived"], true);

    // Move the active cards off, leaving a source column that contains only archived tickets.
    atlas.ok("ticket.move", json!({ "id": 1, "column": "Doing", "position": 0 }));
    atlas.ok("ticket.move", json!({ "id": 3, "column": "Doing" }));
    let error = atlas.err("column.delete", json!({ "id": 1 }));
    assert_eq!(error.extra["archived_count"], 1);
    assert_eq!(error.extra["ticket_count"], 0);
    let board = atlas.ok("column.delete", json!({ "id": 1, "move_to": "Doing" }));
    assert_eq!(board["columns"][0]["ticket_count"], 3);
    assert_eq!(board["columns"][0]["archived_count"], 1);
    let restored = atlas.ok("ticket.restore", json!({ "id": 2 }));
    assert_eq!(restored["column"], "Doing");
    assert_eq!(restored["position"], 3);
    assert_eq!(restored["archived_at"], Value::Null);
    assert_eq!(restored["tags"], json!(["draft"]));
    assert_eq!(atlas.ok("ticket.restore", json!({ "id": 2 })), restored);
    let history = atlas.ok("ticket.history", json!({ "id": 2, "order": "desc" }));
    assert_eq!(history["data"][0]["type"], "restored");
    assert_eq!(history["data"][1]["type"], "moved");
    assert_eq!(history["data"][2]["type"], "archived");
}

#[test]
fn archived_boards_make_their_contents_read_only_without_archiving_them() {
    let w = World::new("archive-board");
    let (atlas, hermes, admin) = (w.agent("atlas"), w.agent("hermes"), w.admin("ada"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Stay active", "tags": ["draft"] }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Put away", "tags": ["draft"] }));
    atlas.ok("ticket.archive", json!({ "id": 2 }));
    assert_eq!(atlas.ok("tag.list", json!({}))["data"][0]["ticket_count"], 1);
    assert_eq!(hermes.err("board.archive", json!({ "board": "Launch" })).code, "FORBIDDEN");
    let board = atlas.ok("board.archive", json!({ "board": "Launch" }));
    assert_eq!(atlas.ok("board.list", json!({}))["data"], json!([]));
    assert_eq!(atlas.ok("board.list", json!({ "archived": true }))["data"][0]["id"], board["id"]);
    assert_eq!(atlas.ok("ticket.list", json!({}))["data"], json!([]));
    assert_eq!(atlas.ok("ticket.list", json!({ "archived": true }))["data"][0]["id"], 2);
    let active = atlas.ok("ticket.list", json!({ "board": "Launch" }));
    assert_eq!(active["data"][0]["id"], 1);
    assert_eq!(active["data"][0]["archived_at"], Value::Null);
    assert_eq!(active["data"][0]["board_archived_at"], board["archived_at"]);
    assert_eq!(atlas.ok("tag.list", json!({ "board": "Launch" }))["data"], json!([]));
    assert_eq!(atlas.err("board.create", json!({ "name": "launch" })).extra["archived"], true);

    for (op, args) in [
        ("board.update", json!({ "board": "Launch", "name": "Another" })),
        ("column.create", json!({ "board": "Launch", "name": "Another" })),
        ("column.update", json!({ "id": 1, "name": "Another" })),
        ("column.move", json!({ "id": 1, "position": 1 })),
        ("column.delete", json!({ "id": 1, "move_to": "Done" })),
        ("ticket.create", json!({ "board": "Launch", "title": "Another" })),
        ("ticket.archive", json!({ "id": 1 })),
        ("ticket.restore", json!({ "id": 2 })),
        ("ticket.comment", json!({ "id": 1, "body": "No new text" })),
    ] {
        let error = atlas.err(op, args);
        assert_eq!((error.code, &error.extra["archived"]), ("CONFLICT", &json!(true)), "{op}");
    }
    assert_eq!(atlas.ok("ticket.search", json!({ "query": "active" }))["data"][0]["archived"], true);
    admin.ok("admin.redact", json!({ "kind": "ticket", "id": 2 }));
    atlas.ok("board.restore", json!({ "board": "Launch" }));
    assert_eq!(atlas.ok("tag.list", json!({}))["data"][0]["ticket_count"], 1);
    assert_eq!(atlas.ok("ticket.search", json!({ "query": "active" }))["data"][0]["archived"], false);
    assert!(atlas.ok("ticket.view", json!({ "id": 2 }))["archived_at"].is_string());
}

/// Nothing that an agent can call may tell it that feedback exists.
#[test]
fn only_a_human_administrator_learns_about_feedback() {
    let w = World::new("feedback").limits(no_limits());
    let owner = User(&w, w.store.bootstrap("owner").unwrap().unwrap().token);
    let person = User(&w, w.store.register("person", true).unwrap().token);
    let (atlas, hermes, chief) = (w.agent("atlas"), w.agent("hermes"), w.agent("chief"));
    w.sql("UPDATE users SET is_admin = 1 WHERE name = 'chief'");
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let ticket = atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Check it", "assignee": ["hermes"] }))["id"].clone();
    hermes.ok("ticket.subscribe", json!({ "id": ticket }));

    // Everything an agent can read, with nothing left out that grows with a write.
    let seen = |who: &User| {
        let mut seen = Vec::new();
        for (op, args) in [
            ("search", json!({ "query": "zeppelin" })), ("message.search", json!({ "query": "zeppelin" })), ("ticket.search", json!({ "query": "zeppelin" })),
            ("inbox.search", json!({ "query": "zeppelin" })), ("inbox.list", json!({})), ("inbox.count", json!({})), ("subscription.list", json!({})),
            ("ticket.view", json!({ "id": ticket })), ("ticket.history", json!({ "id": ticket })), ("ticket.comments", json!({ "id": ticket })),
            ("ticket.list", json!({})), ("board.stats", json!({ "board": "Launch", "full": true, "since": "2020-01-01T00:00:00Z", "until": "2020-02-01T00:00:00Z" })),
            ("board.view", json!({ "board": "Launch" })), ("user.activity", json!({})), ("user.activity", json!({ "username": "atlas" })), ("channel.view", json!({ "channel": "general" })),
        ] {
            seen.push(who.ok(op, args));
        }
        for name in ["atlas", "hermes"] {
            let mut user = who.ok("user.view", json!({ "username": name }));
            for field in ["last_seen_at", "state", "state_since", "online"] {
                user.as_object_mut().unwrap().remove(field);
            }
            seen.push(user);
        }
        json!(seen)
    };
    let before = [&atlas, &hermes, &chief].map(seen);
    let mut events = w.store.events.subscribe();

    let text = "@hermes @here finds zeppelin errors, see #1";
    let args = json!({ "username": "@Hermes", "text": text, "ticket": ticket, "idempotency_key": "one" });
    let mut trial = args.clone();
    trial["dry_run"] = true.into();
    assert_eq!(atlas.ok("feedback.send", trial)["preview"], json!({ "feedback": "stored" }));
    assert_eq!(w.count("feedback"), 0);
    let answer = |value: Value| { let mut value = value; value.as_object_mut().unwrap().remove("inbox"); value };
    for _ in 0..2 {
        assert_eq!(answer(atlas.ok("feedback.send", args.clone())), json!({ "feedback": "stored" }));
    }
    assert_eq!(w.count("feedback"), 1, "a repeated key stores it once");
    let changed = atlas.err("feedback.send", json!({ "username": "hermes", "text": "Other", "idempotency_key": "one" }));
    assert_eq!(changed.code, "IDEMPOTENCY_CONFLICT");
    assert!(!changed.to_json().to_string().contains("zeppelin"));
    let kept: String = w.store.db().query_row("SELECT group_concat(result) FROM idempotency WHERE op = 'feedback.send'", [], |r| r.get(0)).unwrap();
    assert_eq!(kept, r#"{"feedback":"stored"}"#);
    // An agent that reviews its creator, or an administrator, needs no permission.
    hermes.ok("feedback.send", json!({ "username": "chief", "text": "Clear briefs" }));

    assert_eq!([&atlas, &hermes, &chief].map(seen), before);
    let owner_id = owner.ok("auth.whoami", json!({}))["user"]["id"].as_i64();
    let mut told = 0;
    while let Ok(event) = events.try_recv() {
        if event.to != owner_id {
            assert!(!event.body.to_string().contains("feedback") && event.body["type"] != "notification", "{}", event.body);
        } else if event.body["type"] == "feedback" {
            told += 1;
        }
    }
    assert_eq!(told, 2);

    // Reading fails in the same way with and without feedback, also for the author and an agent administrator.
    for who in [&atlas, &hermes, &chief, &person] {
        let some = who.err("feedback.list", json!({ "username": "hermes" }));
        assert_eq!(some.code, "FORBIDDEN");
        for name in ["atlas", "nobody"] {
            assert_eq!(who.err("feedback.list", json!({ "username": name })).to_json(), some.to_json());
        }
        let redact = |id: i64| who.err("admin.redact", json!({ "kind": "feedback", "id": id })).to_json();
        assert_eq!(redact(1), redact(99));
    }
    assert_eq!(atlas.err("feedback.send", json!({ "username": "atlas", "text": "Perfect" })).code, "INVALID_INPUT");
    assert_eq!(person.err("feedback.send", json!({ "username": "atlas", "text": "Good" })).code, "FORBIDDEN");

    atlas.ok("feedback.send", json!({ "username": "hermes", "text": "Second" }));
    let page = owner.ok("feedback.list", json!({ "username": "hermes", "limit": 1 }));
    assert_eq!((&page["data"][0]["body"], &page["data"][0]["ticket_id"]), (&json!("Second"), &Value::Null));
    let older = owner.ok("feedback.list", json!({ "username": "hermes", "limit": 1, "cursor": page["next_cursor"] }));
    let first = &older["data"][0];
    assert_eq!((&first["username"], &first["author"], &first["body"]), (&json!("hermes"), &json!("atlas"), &json!(text)));
    assert_eq!((&first["ticket_id"], &first["ticket_title"], &older["next_cursor"]), (&ticket, &json!("Check it"), &Value::Null));

    for change in ["UPDATE feedback SET body = 'x'", "DELETE FROM feedback", "UPDATE feedback SET author_id = 1"] {
        assert!(w.store.db().execute(change, []).is_err(), "{change}");
    }
    for _ in 0..2 {
        assert_eq!(owner.ok("admin.redact", json!({ "kind": "feedback", "id": first["id"] }))["erased_from_disk"], true);
    }
    let redacted = &owner.ok("feedback.list", json!({ "username": "hermes" }))["data"][1];
    assert_eq!(redacted["body"], "[redacted by an administrator]");
    assert!(redacted["redacted_at"].is_string());
    assert!(!on_disk(&w.dir, "finds zeppelin errors"));
}

/// An announcement that is still true also reaches the agents that come later.
#[test]
fn a_channel_has_one_notice_that_wakes_nobody() {
    let w = World::new("notice");
    let owner = w.admin("owner");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    let set = |who: &User, text: &str| who.ok("channel.notice", json!({ "channel": "lobby", "text": text }))["notice"].clone();
    let lobby = json!({ "channel": "lobby" });
    assert_eq!(atlas.ok("channel.view", lobby.clone())["notice"], Value::Null);
    let refused = hermes.err("channel.notice", json!({ "channel": "lobby", "text": "Hi" }));
    assert_eq!((refused.code, refused.message.contains("channel join")), ("FORBIDDEN", true));
    assert_eq!(hermes.ok("channel.join", lobby.clone())["notice"], Value::Null);

    // The creator is a member from the start, so it does not have to join.
    let first = set(&atlas, "The machine is **busy**. @hermes @here");
    assert_eq!((&first["body"], &first["author"]), (&json!("The machine is **busy**. @hermes @here"), &json!("atlas")));
    assert_eq!(set(&atlas, "The machine is **busy**. @hermes @here"), first, "the same text is no change");
    assert!(hermes.inbox().is_empty());
    let iris = w.agent("iris");
    assert_eq!(iris.ok("channel.join", lobby.clone())["notice"], first);
    let second = set(&hermes, "Use few parallel jobs.");
    for channel in [iris.ok("channel.view", lobby.clone()), iris.ok("channel.list", json!({}))["data"][1].clone()] {
        assert_eq!(channel["notice"], second);
    }

    let long = |n| json!({ "channel": "lobby", "text": "é".repeat(n) });
    assert_eq!(hermes.ok("channel.notice", { let mut args = long(500); args["dry_run"] = true.into(); args })["dry_run"], true);
    for wrong in [long(501), lobby.clone(), json!({ "channel": "lobby", "text": "x", "clear": true }), json!({ "channel": "lobby", "text": " " }),
        json!({ "channel": "lobby", "text": "lp_0123456789abcdefghjk" })] {
        assert_eq!(hermes.err("channel.notice", wrong).code, "INVALID_INPUT");
    }
    assert_eq!(hermes.err("channel.view", json!({ "channel": "none" })).code, "NOT_FOUND");

    let clear = json!({ "channel": "lobby", "clear": true });
    assert_eq!(atlas.ok("channel.notice", clear.clone())["notice"], Value::Null);
    atlas.ok("channel.notice", clear);
    let history = iris.ok("channel.notices", lobby.clone());
    let changes: Vec<_> = history["data"].as_array().unwrap().iter().map(|n| (n["author"].as_str().unwrap(), n["body"].as_str())).collect();
    assert_eq!(changes, [("atlas", None), ("hermes", Some("Use few parallel jobs.")), ("atlas", first["body"].as_str())]);

    // Every agent is a member of the built-in channel.
    let secret = json!({ "channel": "general", "text": "zeppelin", "idempotency_key": "k" });
    let notice = atlas.ok("channel.notice", secret.clone())["notice"].clone();
    assert_eq!(hermes.err("admin.redact", json!({ "kind": "notice", "id": notice["id"] })).code, "FORBIDDEN");
    owner.ok("admin.redact", json!({ "kind": "notice", "id": notice["id"] }));
    assert_eq!(iris.ok("channel.view", json!({ "channel": "general" }))["notice"], Value::Null);
    let answers = [iris.ok("channel.notices", json!({ "channel": "general" })), atlas.ok("channel.notice", secret)];
    assert!(answers.iter().all(|answer| !answer.to_string().contains("zeppelin")), "{answers:?}");
    assert!(answers[0]["data"][0]["redacted_at"].is_string());
    assert_eq!(answers[1]["notice"], Value::Null, "a repeated answer agrees with the channel");
    atlas.ok("channel.archive", lobby);
    assert_eq!(hermes.err("channel.notice", json!({ "channel": "lobby", "text": "late" })).code, "CONFLICT");
}

#[test]
fn format_22_keeps_the_links_of_both_programs() {
    let w = World::new("program-links");
    w.sql(RESTORE_PROGRAM_LINKS);
    w.sql(DOWNGRADE_PRS);
    w.sql("INSERT INTO users (name, kind, is_admin, verifier, created_at) VALUES ('main', 'agent', 0, 'x', 'now'), ('child', 'agent', 0, 'x', 'now'), ('other', 'agent', 0, 'x', 'now');
        INSERT INTO transcript_links SELECT id, 'main', 'demo', 'one', NULL, 7, -8, '1', NULL FROM users WHERE name = 'main';
        INSERT INTO transcript_links SELECT id, 'copy', 'demo', 'one', 'agent-two', 7, 9, '2', (SELECT id FROM users WHERE name = 'main') FROM users WHERE name = 'child';
        INSERT INTO opencode_links SELECT id, 'own', 'ses_two', '2', (SELECT id FROM users WHERE name = 'other') FROM users WHERE name = 'child';
        PRAGMA user_version = 18;");
    let w = w.reopen();
    let db = w.store.db();
    let mut query = db.prepare("SELECT link_id || ' ' || program || ' ' || session || ' ' || coalesce(file, '') FROM session_links ORDER BY rowid").unwrap();
    let links = query.query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(links, ["main claude demo/one 7:-8", "own opencode ses_two ", "copy claude demo/one/agent-two 7:9"]);
    assert_eq!(db.query_row("SELECT count(*) FROM session_authors JOIN session_links USING (user_id, program, session)", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
    let creator: String = db.query_row("SELECT p.name FROM agent_parents a JOIN users p ON p.id = a.parent_id JOIN users u ON u.id = a.user_id WHERE u.name = 'child'",
        [], |r| r.get(0)).unwrap();
    assert_eq!(creator, "other");
}

/// The tokens of a ticket are the sum of what each agent reported, and nobody is notified.
#[test]
fn agents_report_and_correct_tokens_by_hand() {
    let w = World::new("tokens");
    let owner = w.admin("owner");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("board.create", json!({ "name": "Launch", "columns": ["Work", "Done"] }));
    for title in ["First", "Second", "Third"] {
        atlas.ok("ticket.create", json!({ "board": "Launch", "title": title, "assignee": "hermes" }));
    }
    let inbox = hermes.inbox().len();
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["tokens"], Value::Null);

    let one = atlas.ok("tokens.report", json!({ "tickets": [1], "input": 100, "output": 20, "cached": 5000 }));
    assert_eq!((&one["self_reported"], &one["divided"]), (&json!(true), &json!(false)));
    assert_eq!(one["tokens"], json!({ "total": 120, "input": 100, "output": 20, "cached": 5000 }));
    let shared = hermes.ok("tokens.report", json!({ "tickets": [1, 2], "shares": "70,30", "input": 10, "output": 1 }));
    assert_eq!(shared["divided"], true);
    let parts: Vec<_> = shared["shares"].as_array().unwrap().iter().map(|share| (&share["ticket_id"], &share["tokens"]["input"], &share["tokens"]["output"])).collect();
    assert_eq!(parts, [(&json!(1), &json!(7), &json!(1)), (&json!(2), &json!(3), &json!(0))]);
    let tokens = atlas.ok("ticket.view", json!({ "id": 1 }))["tokens"].clone();
    assert_eq!(tokens["sum"], json!({ "total": 128, "input": 107, "output": 21, "cached": 5000, "self_reported": 128, "divided": 8 }));
    assert_eq!((&tokens["agents"][0]["username"], &tokens["agents"][1]["tokens"]["total"]), (&json!("atlas"), &json!(8)));

    // A correction is a new report. It can only take away what this agent reported there.
    for wrong in [json!({ "tickets": [1], "input": -101 }), json!({ "tickets": [1], "output": -21, "input": 500 }), json!({ "tickets": [2], "input": -1 }),
        json!({ "board": "Launch", "cached": -1 }), json!({ "input": 1 }), json!({ "tickets": [1], "board": "Launch", "input": 1 }), json!({ "tickets": [1, 1], "input": 1 }),
        json!({ "tickets": [1], "input": 0 }), json!({ "tickets": [1, 2], "shares": "1", "input": 1 }), json!({ "tickets": [1, 2], "shares": "1,0", "input": 1 }),
        json!({ "tickets": [1, 2], "shares": "1,x", "input": 1 }), json!({ "board": "Launch", "shares": "1", "input": 1 })] {
        assert_eq!(atlas.err("tokens.report", wrong.clone()).code, "INVALID_INPUT", "{wrong}");
    }
    atlas.ok("tokens.report", json!({ "tickets": [1], "input": -40 }));
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["tokens"]["sum"]["input"], 67);
    let retry = json!({ "board": "Launch", "output": 9, "idempotency_key": "k" });
    assert_eq!(hermes.ok("tokens.report", retry.clone())["id"], hermes.ok("tokens.report", retry)["id"]);
    assert_eq!(atlas.ok("tokens.report", json!({ "tickets": [3], "input": 7, "dry_run": true }))["dry_run"], true);
    assert_eq!(owner.err("tokens.report", json!({ "tickets": [1], "input": 1 })).code, "FORBIDDEN");
    assert_eq!(atlas.err("tokens.report", json!({ "tickets": [9], "input": 1 })).code, "NOT_FOUND");
    assert_eq!(hermes.inbox().len(), inbox);

    let ids = |args: Value| owner.ok("tokens.list", args)["data"].as_array().unwrap().iter().map(|report| report["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(ids(json!({})), [4, 3, 2, 1]);
    assert_eq!((ids(json!({ "ticket": 2 })), ids(json!({ "agent": "atlas" })), ids(json!({ "board": "Launch", "limit": 1 }))), (vec![2], vec![3, 1], vec![4]));

    atlas.ok("ticket.tag", json!({ "id": 1, "add": "api,ui" }));
    atlas.ok("ticket.close", json!({ "id": 1 }));
    w.sql("UPDATE users SET model = 'model-a' WHERE name = 'atlas';");
    let stats = |args: Value| {
        let mut args = args;
        args["board"] = "Launch".into();
        args["full"] = true.into();
        owner.ok("board.stats", args)["tokens"].clone()
    };
    let all = stats(json!({}));
    assert_eq!((&all["sum"]["total"], &all["no_ticket"]["total"]), (&json!(100), &json!(9)));
    assert_eq!((&all["tickets"][0]["id"], &all["tickets"][0]["title"], &all["tickets"][0]["tokens"]["total"]), (&json!(1), &json!("First"), &json!(88)));
    assert_eq!((&all["agents"][0]["username"], &all["agents"][0]["model"], &all["agents"][1]["model"]), (&json!("atlas"), &json!("model-a"), &Value::Null));
    assert_eq!(all["models"], json!([{ "name": "model-a", "tokens": all["agents"][0]["tokens"], "finished_tickets": 1, "median_per_finished_ticket": 80 }]));
    assert_eq!(all["tags"].as_array().unwrap().iter().map(|tag| &tag["tokens"]["total"]).collect::<Vec<_>>(), [&json!(88), &json!(88)]);
    let hers = stats(json!({ "agents": "hermes" }));
    assert_eq!((&hers["sum"]["total"], &hers["sum"]["divided"], &hers["no_ticket"]["total"]), (&json!(20), &json!(11), &json!(9)));
    let tagged = stats(json!({ "tags": "ui" }));
    assert_eq!((&tagged["sum"]["total"], &tagged["no_ticket"]["total"]), (&json!(88), &json!(0)));
    assert_eq!(stats(json!({ "since": "2020-01-01", "until": "2020-02-01" }))["sum"]["total"], 0);
    assert!(owner.ok("board.stats", json!({ "board": "Launch" })).get("tokens").is_none());

    atlas.ok("ticket.archive", json!({ "id": 3 }));
    assert_eq!(atlas.err("tokens.report", json!({ "tickets": [3], "input": 1 })).code, "CONFLICT");
}

#[test]
fn a_wait_gets_an_item_again_only_after_a_while() {
    let w = World::new("deliveries");
    let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    let send = |body: &str, fyi: bool| atlas.ok("message.send", json!({ "channel": "lobby", "body": body, "fyi": fyi }));
    let next = |more: Value| {
        let mut args = json!({ "unread": true, "fresh": true, "whole": true, "limit": 50, "byte_limit": 8192 });
        args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        hermes.ok("inbox.next", args)
    };
    let ids = |answer: &Value| answer["data"].as_array().unwrap().iter().map(|item| item["id"].as_i64().unwrap()).collect::<Vec<_>>();
    send("@hermes for information", true);
    assert_eq!(ids(&next(json!({}))), [0; 0], "it does not end a wait");
    send(&format!("@hermes {}", "long ".repeat(1000)), false);
    let both = next(json!({}));
    assert_eq!((ids(&both), &both["wakes"]), (vec![2, 1], &json!(1)), "what ends the wait comes first");
    assert_eq!((&both["data"][0]["truncated"], both["data"][0]["content"].as_str().unwrap().len()), (&json!(false), 5008));
    assert_eq!(ids(&next(json!({}))), [2, 1], "nobody saved that they arrived");

    hermes.ok("inbox.delivered", json!({ "ids": [2, 1] }));
    let after = next(json!({}));
    assert_eq!((ids(&after), &after["unhandled"]), (vec![], &json!([1, 2])));
    assert_eq!(atlas.ok("inbox.delivered", json!({ "ids": [1, 2] }))["marked"], 0, "these belong to somebody else");
    assert_eq!(atlas.call("inbox.unread", json!({ "id": 2 })).unwrap_err().code, "NOT_FOUND");
    assert_eq!(ids(&next(json!({}))), [0; 0], "nobody else can bring them back");
    hermes.ok("inbox.unread", json!({ "id": 2 }));
    assert_eq!(ids(&next(json!({}))), [2]);
    hermes.ok("inbox.delivered", json!({ "ids": [2] }));
    w.sql("UPDATE deliveries SET delivered_at = '2020-01-01T00:00:00.000Z'");
    assert_eq!(ids(&next(json!({}))), [2, 1], "the agent probably lost them");

    // Without space, the items that do not end the wait stay for the next one.
    hermes.ok("inbox.read-all", json!({}));
    send("@hermes first", true);
    for _ in 0..5 {
        send(&format!("@hermes {}", "x".repeat(2000)), false);
    }
    let full = next(json!({}));
    assert_eq!((ids(&full), &full["remaining"]), (vec![4, 5, 6], &json!(3)));
    // An @here is for each agent itself; a comment for an assignee is not.
    hermes.ok("inbox.read-all", json!({}));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "T", "assign": ["hermes"] }));
    hermes.ok("inbox.read-all", json!({}));
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "progress" }));
    assert_eq!(ids(&next(json!({ "direct": true }))), [0; 0]);
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "@here stop" }));
    assert_eq!(ids(&next(json!({ "direct": true }))).len(), 2);
}

/// What a third party can read, with nothing in it that grows with its own reading.
fn seen_by_others(who: &User) -> Value {
    let person = who.ok("auth.whoami", json!({}))["user"]["kind"] == "human";
    let mut seen = Vec::new();
    for (op, args) in [
        ("search", json!({ "query": "zeppelin" })), ("message.search", json!({ "query": "zeppelin" })), ("ticket.search", json!({ "query": "zeppelin" })),
        ("user.activity", json!({})), ("user.activity", json!({ "username": "ada" })), ("user.activity", json!({ "username": "atlas" })),
        ("channel.list", json!({})), ("channel.view", json!({ "channel": "general" })), ("message.list", json!({ "channel": "general" })), ("ticket.list", json!({})),
        ("direct.chats", json!({})), ("direct.list", json!({ "username": if person { "atlas" } else { "ada" } })),
        ("inbox.list", json!({})), ("inbox.count", json!({})), ("inbox.search", json!({ "query": "zeppelin" })), ("inbox.next", json!({ "unread": true })),
    ] {
        if !(person && op.starts_with("inbox.")) {
            let mut answer = who.ok(op, args);
            answer.as_object_mut().unwrap().remove("now");
            seen.push(answer);
        }
    }
    for name in ["ada", "atlas"] {
        let mut user = who.ok("user.view", json!({ "username": name }));
        for field in ["last_seen_at", "state", "state_since", "online"] {
            user.as_object_mut().unwrap().remove(field);
        }
        seen.push(user);
    }
    json!(seen)
}

#[test]
fn only_the_two_who_take_part_learn_about_a_direct_message() {
    let w = World::new("direct").limits(no_limits());
    let (ada, bob, atlas, iris) = (w.admin("ada"), w.human("bob"), w.agent("atlas"), w.agent("iris"));
    w.sql("UPDATE users SET is_admin = 1 WHERE name IN ('bob', 'iris')");
    // The time of the last command decides who is online, and that may send an event of its own.
    let id = |who: &User| who.ok("auth.whoami", json!({}))["user"]["id"].as_i64();
    let two = [id(&ada), id(&atlas)];
    let before = [&bob, &iris].map(seen_by_others);
    let mut events = w.store.events.subscribe();

    let text = "The zeppelin leaves at noon. @iris @bob @here #1";
    let first = ada.ok("direct.send", json!({ "username": "@Atlas", "body": text }));
    assert_eq!((&first["person"], &first["agent"], &first["author"], &first["from_person"], &first["body"]),
        (&json!("ada"), &json!("atlas"), &json!("ada"), &json!(true), &json!(text)));
    let second = atlas.ok("direct.send", json!({ "username": "ada", "body": "The zeppelin is ready." }));
    assert_eq!((&second["author"], &second["from_person"]), (&json!("atlas"), &json!(false)));
    let ids = |value: &Value| value["data"].as_array().unwrap().iter().map(|item| item["id"].clone()).collect::<Vec<_>>();
    for (who, other, unread) in [(&ada, "atlas", 1), (&atlas, "ada", 1)] {
        let page = who.ok("direct.list", json!({ "username": other, "limit": 1 }));
        let older = who.ok("direct.list", json!({ "username": other, "limit": 1, "cursor": page["next_cursor"] }));
        assert_eq!((ids(&page), ids(&older), &older["next_cursor"]), (vec![second["id"].clone()], vec![first["id"].clone()], &Value::Null));
        let chats = who.ok("direct.chats", json!({}));
        let chat = &chats["data"][0];
        assert_eq!((chats["data"].as_array().unwrap().len(), &chat["with"], &chat["unread"], &chat["last"]["id"]), (1, &json!(other), &json!(unread), &second["id"]));
    }
    assert_eq!(ada.ok("direct.read", json!({ "username": "atlas", "up_to": first["id"] }))["marked"], 0, "the newer one stays unread");
    assert_eq!(ada.ok("direct.read", json!({ "username": "atlas", "up_to": second["id"] }))["marked"], 1);
    assert_eq!(ada.ok("direct.chats", json!({}))["data"][0]["unread"], 0);
    let item = atlas.inbox().remove(0);
    assert_eq!((&item["reasons"], &item["from"], &item["from_person"], &item["content"]), (&json!(["direct"]), &json!("ada"), &json!(true), &json!(text)));
    atlas.ok("inbox.read", json!({ "ids": [item["id"]] }));
    assert_eq!(atlas.ok("direct.chats", json!({}))["data"][0]["unread"], 0, "the inbox and the conversation agree");
    atlas.ok("inbox.unread", json!({ "id": item["id"] }));
    atlas.ok("inbox.read-all", json!({}));
    atlas.ok("inbox.unread", json!({ "id": item["id"] }));

    assert_eq!([&bob, &iris].map(seen_by_others), before);
    let mut told = vec![];
    while let Ok(event) = events.try_recv() {
        if event.body["type"] == "direct" {
            told.push((event.to, event.body["with"].as_str().unwrap().to_owned()));
        }
        assert!(two.contains(&event.to), "{:?} {}", event.to, event.body);
    }
    let (person, agent) = ((two[0], "atlas".to_owned()), (two[1], "ada".to_owned()));
    assert_eq!(told, [person.clone(), agent.clone(), agent, person.clone(), person]);

    // An ID from the conversation of others looks like one that does not exist.
    for (who, other) in [(&bob, "atlas"), (&iris, "ada")] {
        for (op, args) in [("admin.redact", json!({ "kind": "direct", "id": 0 })), ("direct.read", json!({ "username": other, "up_to": 0 })), ("direct.list", json!({ "username": other, "before": 0 }))] {
            let answer = |id: &Value| {
                let mut args = args.clone();
                *args.as_object_mut().unwrap().values_mut().find(|value| **value == 0).unwrap() = id.clone();
                who.call(op, args).map_or_else(|error| error.to_json(), |answer| answer).to_string().replace(&id.to_string(), "ID")
            };
            assert_eq!(answer(&first["id"]), answer(&json!(7)), "{op}");
        }
    }
    assert_eq!(bob.err("admin.redact", json!({ "kind": "direct", "id": first["id"] })).code, "NOT_FOUND", "an administrator who does not take part");
    assert_eq!(iris.err("inbox.view", json!({ "id": item["id"] })).code, "NOT_FOUND");
    // An ID of their own does not tell how many messages others wrote: it is a time.
    let own = bob.ok("direct.send", json!({ "username": "iris", "body": "Hi" }));
    let at = chrono::DateTime::parse_from_rfc3339(own["created_at"].as_str().unwrap()).unwrap().timestamp_millis();
    assert!((0..10).contains(&(own["id"].as_i64().unwrap() - at)), "{own}");
}

#[test]
fn direct_messages_say_why_they_cannot_be_sent() {
    let w = World::new("direct-refused");
    let (ada, bob, atlas, _iris) = (w.admin("ada"), w.human("bob"), w.agent("atlas"), w.agent("iris"));
    for (who, to, code, part) in [
        (&atlas, "nobody", "NOT_FOUND", "user search"), (&atlas, "iris", "INVALID_INPUT", "message send"), (&ada, "bob", "INVALID_INPUT", "username of an agent"),
        (&atlas, "atlas", "INVALID_INPUT", "yourself"), (&bob, "bob", "INVALID_INPUT", "yourself"),
    ] {
        for (op, args) in [("direct.send", json!({ "username": to, "body": "Hi" })), ("direct.list", json!({ "username": to })), ("direct.read", json!({ "username": to, "up_to": 1 }))] {
            let error = who.err(op, args);
            assert!(error.code == code && error.message.contains(part), "{op} {to}: {error:?}");
        }
    }
    for text in [" ", &format!("login: iris:lp_{}", "0123456789abcdefghjk")] {
        assert_eq!(ada.err("direct.send", json!({ "username": "atlas", "body": text })).code, "INVALID_INPUT");
    }
    atlas.ok("direct.send", json!({ "username": "bob", "body": "Before" }));
    ada.ok("admin.user.suspend", json!({ "username": "bob" }));
    let error = atlas.err("direct.send", json!({ "username": "bob", "body": "After" }));
    assert!(error.code == "CONFLICT" && error.message.contains("suspended"), "{error:?}");
    assert_eq!(atlas.ok("direct.list", json!({ "username": "bob" }))["data"][0]["body"], "Before", "the old text stays readable");
    assert_eq!(w.count("direct_messages"), 1);
}

#[test]
fn an_agent_cannot_flood_a_person_who_can_chat_quickly() {
    let w = World::new("direct-limits");
    let (ada, atlas) = (w.admin("ada"), w.agent("atlas"));
    // More than a message every two seconds, each with an answer.
    for turn in 0..30 {
        ada.ok("direct.send", json!({ "username": "atlas", "body": format!("Question {turn}") }));
        atlas.ok("direct.send", json!({ "username": "ada", "body": format!("Answer {turn}") }));
    }
    let more = |count| (0..count).find_map(|_| atlas.call("direct.send", json!({ "username": "ada", "body": "More" })).err());
    assert!(more(19).is_none());
    let stopped = more(1).unwrap();
    assert!(stopped.code == "RATE_LIMITED" && stopped.message.contains("without an answer"), "{stopped:?}");
    assert!(stopped.extra["retry_after_seconds"].as_i64().unwrap() > 0);
    ada.ok("direct.send", json!({ "username": "atlas", "body": "Go on" }));
    assert!(more(1).is_none());
}

#[test]
fn a_direct_message_is_permanent_and_redaction_reaches_every_copy() {
    let w = World::new("direct-redact");
    let (ada, atlas) = (w.admin("ada"), w.agent("atlas"));
    let asked = ada.ok("direct.send", json!({ "username": "atlas", "body": "The zeppelin code", "idempotency_key": "one" }));
    let told = json!({ "username": "ada", "body": "The zeppelin answer", "idempotency_key": "two" });
    let answered = atlas.ok("direct.send", told.clone());
    assert_eq!(atlas.ok("direct.send", told.clone())["id"], answered["id"], "a repeated key sends it once");
    for change in ["UPDATE direct_messages SET body = 'x'", "DELETE FROM direct_messages", "UPDATE direct_messages SET author_id = person_id, redacted_at = 'now', body = '[redacted by an administrator]' WHERE author_id = agent_id",
        "INSERT OR REPLACE INTO direct_messages SELECT id, person_id, agent_id, author_id, 'x', created_at, NULL FROM direct_messages"] {
        assert!(w.store.db().execute(change, []).is_err(), "{change}");
    }
    assert_eq!(atlas.err("admin.redact", json!({ "kind": "direct", "id": answered["id"] })).code, "FORBIDDEN");
    for id in [&asked["id"], &answered["id"], &answered["id"]] {
        let done = ada.ok("admin.redact", json!({ "kind": "direct", "id": id }));
        assert_eq!((&done["notifications_redacted"], &done["erased_from_disk"]), (&json!(1), &json!(true)));
    }
    let erased = "[redacted by an administrator]";
    for item in atlas.ok("direct.list", json!({ "username": "ada" }))["data"].as_array().unwrap() {
        assert!(item["body"] == erased && item["redacted_at"].is_string(), "{item}");
    }
    assert_eq!((&atlas.inbox()[0]["content"], &atlas.inbox()[0]["source_state"]), (&json!(erased), &json!("redacted")));
    assert_eq!(atlas.ok("inbox.search", json!({ "query": "zeppelin" }))["data"], json!([]));
    assert_eq!(atlas.ok("direct.send", told)["body"], erased);
    assert!(!on_disk(&w.dir, "The zeppelin code") && !on_disk(&w.dir, "The zeppelin answer"));
}

#[test]
fn upgrading_from_format_27_adds_direct_messages() {
    let w = World::new("direct-upgrade");
    let (ada, atlas, hermes) = (w.admin("ada").1, w.agent("atlas").1, w.agent("hermes").1);
    User(&w, atlas.clone()).ok("message.send", json!({ "channel": "general", "body": "@hermes keep this" }));
    w.sql("DROP TRIGGER direct_questions_redact; DROP TABLE direct_questions; DROP TABLE direct_messages; PRAGMA user_version = 27;");
    let w = w.reopen();
    let version: i64 = w.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 33);
    let (ada, hermes) = (User(&w, ada), User(&w, hermes));
    ada.ok("direct.send", json!({ "username": "hermes", "body": "Hi" }));
    let items = hermes.inbox();
    assert_eq!((&items[0]["content"], items[0].get("from_person"), &items[1]["content"]), (&json!("@hermes keep this"), None, &json!("Hi")));
    // `wait --direct` gets it like a mention: again only after a while.
    let next = || hermes.ok("inbox.next", json!({ "unread": true, "fresh": true, "direct": true, "type": "direct" }));
    assert_eq!((next()["data"].as_array().unwrap().len(), &next()["wakes"]), (1, &json!(1)));
    hermes.ok("inbox.delivered", json!({ "ids": [2] }));
    assert_eq!((&next()["data"], &next()["unhandled"]), (&json!([]), &json!([2])));
    w.sql("UPDATE deliveries SET delivered_at = '2020-01-01T00:00:00.000Z'");
    assert_eq!(next()["data"][0]["content"], "Hi");
}

#[test]
fn direct_questions_validate_and_reuse_the_conversation_limits() {
    let w = World::new("direct-question-limits");
    let (ada, atlas, _iris) = (w.admin("ada"), w.agent("atlas"), w.agent("iris"));
    let question = json!({ "id": "place", "prompt": "Where?", "choices": [{ "id": "here", "label": "Here" }, { "id": "there", "label": "There" }] });
    let request = json!({ "username": "ada", "questions": [question] });
    for bad in [json!([]), json!(vec![&question; 6]), json!([question, question]),
        json!([{ "id": "?", "prompt": "Where?" }]), json!([{ "id": "place", "prompt": " " }]),
        json!([{ "id": "place", "prompt": "Where?", "choices": [{ "id": "x", "label": "One" }, { "id": "x", "label": "Two" }] }]),
        json!([{ "id": "place", "prompt": "Where?", "multiple": "yes" }])
    ] {
        assert_eq!(atlas.err("direct.ask", json!({ "username": "ada", "questions": bad })).code, "INVALID_INPUT");
    }
    assert_eq!(atlas.err("direct.ask", json!({ "username": "iris", "questions": [question] })).code, "INVALID_INPUT");
    assert_eq!(ada.err("direct.ask", json!({ "username": "atlas", "questions": [question] })).code, "FORBIDDEN");
    assert_eq!(w.count("direct_messages"), 0);
    let asked = atlas.ok("direct.ask", request.clone());
    let id = &asked["id"];
    for answers in [json!([]), json!([{ "question_id": "other", "text": "Somewhere" }]), json!([{ "question_id": "place", "text": " " }]),
        json!([{ "question_id": "place", "choice_ids": ["absent"] }]), json!([{ "question_id": "place", "choice_ids": ["here", "here"] }]),
        json!([{ "question_id": "place", "choice_ids": ["here", "there"] }]),
        json!([{ "question_id": "place", "text": "x".repeat(4001) }])
    ] {
        assert_eq!(ada.err("direct.submit", json!({ "id": id, "answers": answers })).code, "INVALID_INPUT");
    }
    assert_eq!(atlas.ok("direct.question", json!({ "id": id }))["status"], "pending");
    assert_eq!(w.count("notifications"), 1);

    let mut sent = 1;
    loop {
        match atlas.call("direct.ask", request.clone()) {
            Ok(_) => sent += 1,
            Err(error) => {
                assert_eq!(error.code, "RATE_LIMITED");
                assert!(error.message.contains("without an answer"), "{error:?}");
                break;
            }
        }
        assert!(sent < 50, "question requests must count against the unanswered direct message limit");
    }
    assert_eq!(w.count("direct_messages"), sent);
    ada.ok("admin.user.suspend", json!({ "username": "atlas" }));
    let error = ada.err("direct.submit", json!({ "id": id, "answers": [{ "question_id": "place", "text": "Somewhere" }] }));
    assert!(error.code == "CONFLICT" && error.message.contains("suspended"), "{error:?}");
    assert_eq!(w.count("direct_messages"), sent);
}

#[test]
fn direct_question_and_answer_redactions_are_independent() {
    let w = World::new("direct-question-redaction").limits(no_limits());
    let (ada, bob, atlas, iris) = (w.admin("ada"), w.human("bob"), w.agent("atlas"), w.agent("iris"));
    w.sql("UPDATE users SET is_admin = 1 WHERE name IN ('bob', 'iris')");
    for (key, ask_first) in [("one", true), ("two", false)] {
        let prompt = format!("A rare seahorse {key}");
        let reply = format!("A rare chameleon {key}");
        let ask = json!({ "username": "ada", "questions": [{ "id": "animal", "prompt": prompt }], "idempotency_key": key });
        let asked = atlas.ok("direct.ask", ask.clone());
        let id = &asked["id"];
        let input = json!({ "id": id, "answers": [{ "question_id": "animal", "text": reply }] });
        let lookup = json!({ "id": id });
        for (outsider, redaction_error) in [(&bob, "NOT_FOUND"), (&iris, "FORBIDDEN")] {
            assert_eq!(outsider.err("direct.question", lookup.clone()).code, "NOT_FOUND");
            assert_eq!(outsider.err("admin.redact", json!({ "kind": "direct", "id": id })).code, redaction_error);
        }
        assert_eq!(bob.err("direct.submit", input.clone()).code, "NOT_FOUND");
        assert_eq!(atlas.err("direct.submit", input.clone()).code, "FORBIDDEN");
        assert_eq!(iris.err("direct.cancel", lookup.clone()).code, "NOT_FOUND");
        assert_eq!(ada.err("direct.cancel", lookup.clone()).code, "FORBIDDEN");
        let answer = ada.ok("direct.submit", input.clone());
        let answer_id = &answer["id"];
        assert_eq!(atlas.ok("direct.ask", ask.clone())["answer"]["id"], *answer_id);
        let redact = |id: &Value| {
            let result = ada.ok("admin.redact", json!({ "kind": "direct", "id": id }));
            assert_eq!(result["erased_from_disk"], true, "{result}");
        };
        if ask_first { redact(id); } else { redact(answer_id); }
        let restored = atlas.ok("direct.question", lookup.clone());
        assert_eq!(restored["status"], if ask_first { "redacted" } else { "submitted" });
        let notice = atlas.inbox().pop().unwrap();
        if ask_first {
            assert_eq!(restored["questions"], json!([]));
            assert_eq!(restored["answer"], answer["question_answer"]);
            assert_eq!(notice["question_answer"], answer["question_answer"]);
            assert!(!on_disk(&w.dir, &prompt) && on_disk(&w.dir, &reply));
            redact(answer_id);
        } else {
            assert_eq!(restored["questions"][0]["prompt"], prompt);
            assert!(restored["answer"].is_null() && notice.get("question_answer").is_none());
            assert_eq!(notice["source_state"], "redacted");
            assert!(on_disk(&w.dir, &prompt) && !on_disk(&w.dir, &reply));
            redact(id);
        }
        assert!(ada.err("direct.submit", input).message.contains("redacted"));
        let retry = atlas.ok("direct.ask", ask);
        assert_eq!((&retry["questions"], &retry["answer"], &retry["status"]), (&json!([]), &Value::Null, &json!("redacted")));
        assert!(atlas.inbox().last().unwrap().get("question_answer").is_none());
        assert_eq!(atlas.ok("inbox.search", json!({ "query": "chameleon" }))["data"], json!([]));
        assert!(!on_disk(&w.dir, &prompt) && !on_disk(&w.dir, &reply));
    }
}

#[test]
fn upgrading_from_format_31_keeps_the_old_direct_message_shape() {
    let w = World::new("direct-question-upgrade");
    let (ada, atlas) = (w.admin("ada").1, w.agent("atlas").1);
    let old = User(&w, ada.clone()).ok("direct.send", json!({ "username": "atlas", "body": "Old message" }));
    w.sql("DROP TRIGGER direct_questions_redact; DROP TABLE direct_questions; PRAGMA user_version = 31;");
    let w = w.reopen();
    let version: i64 = w.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 33);
    let atlas = User(&w, atlas);
    let old_row = &atlas.ok("direct.list", json!({ "username": "ada" }))["data"][0];
    assert_eq!(old_row["id"], old["id"]);
    assert!(old_row.get("question_request").is_none() && old_row.get("question_answer").is_none());
    assert_eq!(atlas.ok("direct.ask", json!({ "username": "ada", "questions": [{ "id": "name", "prompt": "What name?" }] }))["status"], "pending");
    assert_eq!(w.count("direct_questions"), 1);
}

#[test]
fn a_correction_stands_below_the_description_until_it_is_redacted() {
    let w = World::new("corrections");
    let (admin, atlas, hermes, iris) = (w.admin("ada"), w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Count the parts", "description": "There are 12 parts.", "assignee": ["hermes"] }));
    let comment = |who: &User, body: &str, correction: bool| who.ok("ticket.comment", json!({ "id": 1, "body": body, "correction": correction }));
    let view = |full: bool| atlas.ok("ticket.view", json!({ "id": 1, "full": full }));
    let ids = |list: &Value| list.as_array().unwrap().iter().map(|c| c["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(iris.err("ticket.comment", json!({ "id": 1, "body": "15 parts", "correction": true })).code, "FORBIDDEN");
    assert!(comment(&iris, "Which parts?", false).get("correction").is_none());
    assert!(view(true).get("corrections").is_none() && hermes.inbox()[0].get("read_corrections").is_none());

    // The creator and an assignee can, and the assignee hears about it as about each comment.
    let first = comment(&atlas, "There are 13 zeppelin parts.", true);
    assert_eq!((&first["correction"], &first["notified"]), (&json!(true), &json!(["hermes"])));
    comment(&hermes, "There are 14 parts.", true);
    (0..6).for_each(|_| drop(comment(&iris, "Thanks", false)));
    for full in [false, true] {
        let ticket = view(full);
        let fields: Vec<_> = ticket.as_object().unwrap().keys().skip_while(|name| *name != "description").take(3).collect();
        assert_eq!(fields, ["description", "corrections", "comments"]);
        assert_eq!((ids(&ticket["corrections"]), &ticket["comment_count"]), (vec![3, 2], &json!(9)));
        assert_eq!(ids(&ticket["comments"]), if full { vec![9, 8, 7, 6, 5, 4, 1] } else { vec![9, 8, 7, 6, 5] });
    }
    assert_eq!(ids(&atlas.ok("ticket.comments", json!({ "id": 1 }))["data"]).len(), 9);
    assert_eq!(atlas.ok("search", json!({ "query": "zeppelin" }))["data"][0]["id"], 2);

    // Whoever gets the ticket later sees that there is one.
    let command = json!("lalia ticket view 1");
    assert_eq!(atlas.ok("ticket.list", json!({ "full": true }))["data"][0]["read_corrections"], command);
    atlas.ok("ticket.assign", json!({ "id": 1, "username": "iris" }));
    hermes.ok("ticket.review", json!({ "id": 1, "add": ["atlas"], "note": "Please look" }));
    let given = |who: &User, reason: &str| who.inbox().into_iter().find(|item| item["reasons"][0] == reason).unwrap();
    assert_eq!((&given(&iris, "assignment")["read_corrections"], &given(&atlas, "review")["read_corrections"]), (&command, &command));
    assert!(hermes.inbox().iter().filter(|item| item["source"]["kind"] == "comment").all(|item| item.get("read_corrections").is_none()));

    // One that is too long is cut, and the ticket stays readable. Others are whole without `--full` too.
    comment(&atlas, &"y".repeat(2000), true);
    comment(&atlas, &"x".repeat(40_000), true);
    for full in [false, true] {
        let ticket = view(full);
        let shown = |i: usize| (ticket["corrections"][i]["truncated"].as_bool().unwrap(), ticket["corrections"][i]["body"].as_str().unwrap().len());
        assert!(shown(0).0 && shown(0).1 < 1000 && shown(1) == (false, 2000) && shown(2).1 == "There are 14 parts.".len(), "{ticket}");
    }

    for change in ["UPDATE comments SET correction = 0 WHERE id = 2", "UPDATE comments SET correction = 1 WHERE id = 1"] {
        assert!(w.store.db().execute(change, []).is_err(), "{change}");
    }
    for id in [2, 2, 3, 11, 12] {
        admin.ok("admin.redact", json!({ "kind": "comment", "id": id }));
    }
    let ticket = view(true);
    assert!(ticket.get("corrections").is_none() && ticket["comment_count"] == 12 && !ticket.to_string().contains("zeppelin"), "{ticket}");
    assert!(atlas.ok("ticket.list", json!({ "full": true }))["data"][0].get("read_corrections").is_none());
    assert!(!on_disk(&w.dir, "13 zeppelin parts"));
}

#[test]
fn upgrading_from_format_28_keeps_comments_and_adds_corrections() {
    let w = World::new("corrections-upgrade");
    let atlas = w.agent("atlas").1;
    let user = User(&w, atlas.clone());
    user.ok("board.create", json!({ "name": "Launch" }));
    user.ok("ticket.create", json!({ "board": "Launch", "title": "Count the parts" }));
    user.ok("ticket.comment", json!({ "id": 1, "body": "Before" }));
    let before = user.ok("ticket.view", json!({ "id": 1 }));
    w.sql("PRAGMA user_version = 28;");
    let w = w.reopen();
    let version: i64 = w.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 33);
    let atlas = User(&w, atlas);
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 })), before);
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "After", "correction": true }));
    assert_eq!(atlas.ok("ticket.view", json!({ "id": 1 }))["corrections"][0]["body"], "After");
    assert!(w.store.db().execute("UPDATE comments SET body = 'x'", []).is_err());
}

#[test]
fn a_text_sent_for_information_shows_it_and_old_text_only_with_proof() {
    let w = World::new("fyi-mark");
    let (admin, atlas, hermes) = (w.admin("ada"), w.agent("atlas"), w.agent("hermes"));
    atlas.ok("channel.create", json!({ "name": "lobby" }));
    atlas.ok("board.create", json!({ "name": "Launch" }));
    atlas.ok("ticket.create", json!({ "board": "Launch", "title": "Count the parts" }));
    let send = |body: &str, fyi: bool| atlas.ok("message.send", json!({ "channel": "lobby", "body": body, "fyi": fyi }));
    assert_eq!(send("@hermes done", true)["fyi"], true);
    assert!(send("@hermes help", false).get("fyi").is_none());
    send("Nobody hears this", true);
    hermes.ok("message.reply", json!({ "id": 2, "body": "Yes", "fyi": true }));
    // The note of a move or an assignment is a comment. The assignment itself has no mark in the inbox.
    atlas.ok("ticket.assign", json!({ "id": 1, "username": "hermes", "note": "All yours", "fyi": true }));
    assert_eq!(atlas.ok("ticket.move", json!({ "id": 1, "column": "Done", "note": "Ready", "fyi": true }))["fyi"], true);
    atlas.ok("ticket.comment", json!({ "id": 1, "body": "Look" }));

    fn marks(who: &User) -> (BTreeSet<i64>, BTreeSet<i64>) {
        let marked = |list: &Value| list.as_array().unwrap().iter().filter(|item| item["fyi"] == true).map(|item| item["id"].as_i64().unwrap()).collect::<BTreeSet<_>>();
        let (messages, comments) = (who.ok("message.list", json!({ "channel": "lobby" })), who.ok("ticket.comments", json!({ "id": 1 })));
        for (op, list) in [("message.view", &messages), ("comment.view", &comments)] {
            assert!(list["data"].as_array().unwrap().iter().all(|item| who.ok(op, json!({ "id": item["id"] })).get("fyi") == item.get("fyi")));
        }
        assert_eq!(marked(&who.ok("ticket.view", json!({ "id": 1 }))["comments"]), marked(&comments["data"]));
        (marked(&messages["data"]), marked(&comments["data"]))
    }
    assert_eq!(marks(&hermes), ([1, 3, 4].into(), [1, 2].into()));
    for change in ["UPDATE messages SET fyi = 0 WHERE id = 1", "UPDATE messages SET fyi = 1 WHERE id = 2", "UPDATE comments SET fyi = 0 WHERE id = 1"] {
        assert!(w.store.db().execute(change, []).is_err(), "{change}");
    }
    admin.ok("admin.redact", json!({ "kind": "message", "id": 1 }));
    assert_eq!(marks(&hermes).0, [1, 3, 4].into(), "a redaction erases the text, not how it was sent");

    // Before format 30 only the notifications had it. Message 3 notified nobody, and comment 1 gave the ticket to its agent.
    let hermes = hermes.1;
    w.sql("PRAGMA user_version = 29;");
    let w = w.reopen();
    let version: i64 = w.store.db().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 33);
    assert_eq!(marks(&User(&w, hermes)), ([1, 4].into(), [2].into()));
    assert!(w.store.db().execute("UPDATE messages SET fyi = 1 WHERE id = 3", []).is_err());
}
