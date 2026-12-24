use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::Barrier;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct World {
    store: Store,
    root: Scratch,
    sender: Registration,
    starter: Registration,
    worker: Registration,
}

fn name(user: &Registration) -> &str { user.user["username"].as_str().unwrap() }
fn id(user: &Registration) -> i64 { user.user["id"].as_i64().unwrap() }

impl World {
    fn new() -> Self {
        let root = Scratch(std::env::temp_dir().join(format!("lalia-missed-{}", secret())));
        fs::create_dir(&root.0).unwrap();
        let store = Store::open(&root.0.join("lalia.db")).unwrap();
        let add = |role, creator| store.register_agent(role, Some("unknown"), creator).unwrap();
        let (sender, starter) = (add("sender", None), add("starter", None));
        let worker = add("worker", Some(name(&starter)));
        Self { store, root, sender, starter, worker }
    }

    fn restart(self) -> Self {
        let Self { store, root, sender, starter, worker } = self;
        drop(store);
        let store = Store::open(&root.0.join("lalia.db")).unwrap();
        Self { store, root, sender, starter, worker }
    }

    fn call(&self, agent: &Registration, op: &str, args: Value) -> Value {
        self.store.call(op, Some(&agent.token), args).unwrap_or_else(|error| panic!("{op}: {error:?}"))
    }

    fn inbox(&self, agent: &Registration, args: Value) -> Vec<Value> {
        self.call(agent, "inbox.list", args)["data"].as_array().unwrap().clone()
    }

    fn mentions(&self) -> Vec<Value> {
        self.inbox(&self.worker, json!({"type": ["mention"], "unread": true}))
    }

    fn alerts(&self) -> Vec<Value> {
        self.inbox(&self.starter, json!({"type": [REASON]}))
    }

    fn send(&self, text: &str) -> Value {
        self.call(&self.sender, "message.send", json!({
            "channel": "general", "body": format!("@{} {text}", name(&self.worker))
        }))
    }

    fn overdue(&self) {
        self.store.flush_missed_mentions(Utc::now() + TimeDelta::minutes(3)).unwrap();
    }

    fn staged(&self) -> i64 {
        self.store.db().query_row("SELECT count(*) FROM missed_mentions", [], |r| r.get(0)).unwrap()
    }
}

#[test]
fn only_the_starter_sees_one_notice_at_the_deadline() {
    let w = World::new();
    let other = w.store.register_agent("peer", Some("unknown"), None).unwrap();
    w.send("synthetic text visible only in the original notice");
    let original = &w.mentions()[0];
    let at = DateTime::parse_from_rfc3339(original["created_at"].as_str().unwrap()).unwrap().to_utc();
    w.store.flush_missed_mentions(at + TimeDelta::milliseconds(119_999)).unwrap();
    assert!(w.alerts().is_empty());
    let mut events = w.store.events.subscribe();
    w.store.flush_missed_mentions(at + TimeDelta::minutes(2)).unwrap();
    let alert = &w.alerts()[0];
    let event = events.try_recv().unwrap();
    assert_eq!(event.to, Some(id(&w.starter)));
    assert_eq!(event.body, json!({"type": "notification", "id": alert["id"]}));
    assert_eq!(alert["source"], json!({"kind": "agent", "id": id(&w.worker), "agent": name(&w.worker)}));
    assert_eq!(alert["from"], "Lalia");
    assert_eq!(alert["source_state"], "available");
    assert_eq!(alert["files"], json!([]));
    assert!(!alert.to_string().contains("synthetic text"));
    for user in [&w.worker, &w.sender, &other] {
        assert!(w.inbox(user, json!({"type": [REASON]})).is_empty());
        let error = w.store.call("inbox.view", Some(&user.token), json!({"id": alert["id"]})).unwrap_err();
        assert_eq!(error.code, "NOT_FOUND");
    }
    assert_eq!(w.call(&other, "user.view", json!({"username": name(&w.starter)}))["unread"], 0);
    assert_eq!(w.call(&w.starter, "inbox.count", json!({}))["unread"], 1);
    assert!(w.inbox(&w.starter, json!({"author": name(&w.worker)})).is_empty());
    let batch = w.call(&w.starter, "inbox.next", json!({"unread": true, "fresh": true, "direct": true}));
    assert_eq!(batch["data"][0]["id"], alert["id"], "a starter's direct listener receives the notice");
    assert_eq!(w.mentions()[0]["id"], original["id"]);
}

#[test]
fn a_working_agent_can_acknowledge_without_escalation() {
    let w = World::new();
    w.store.observe_programs(HashMap::from([(id(&w.worker), Observation::new(presence::State::Working, Utc::now()))]));
    let status = w.call(&w.sender, "user.view", json!({"username": name(&w.worker)}));
    assert_eq!(status["state"], "working");
    assert_eq!(w.send("first")["not_listening"], json!([name(&w.worker)]));
    let first = w.mentions()[0]["id"].clone();
    w.call(&w.worker, "inbox.view", json!({"id": first}));
    assert_eq!(w.staged(), 1, "viewing an item does not acknowledge it");
    w.call(&w.worker, "inbox.read", json!({"ids": [first]}));
    w.call(&w.worker, "inbox.unread", json!({"id": first}));
    w.overdue();
    assert_eq!(w.staged(), 0);
    assert!(w.alerts().is_empty());
    w.send("new work");
    w.overdue();
    assert_eq!(w.alerts().len(), 1, "working alone does not resolve an absence");
}

#[test]
fn only_a_compatible_listener_and_its_grace_defer_the_check() {
    let w = World::new();
    w.send("work");
    let worker = w.store.authenticate(Some(&w.worker.token)).unwrap();
    let mentions = Listener { types: Some(vec!["mention".into()]), direct: true, defers: true };
    w.store.connect_for(&worker, false, mentions.clone());
    w.overdue();
    assert!(w.alerts().is_empty());
    w.store.disconnect_for(&worker, false, mentions.clone());
    w.store.finish_wait(&worker, Some(mentions));
    w.overdue();
    assert!(w.alerts().is_empty());
    w.store.live().sessions.get_mut(&worker.session).unwrap().handling.as_mut().unwrap().0
        = Instant::now() - Duration::from_secs(121);
    w.store.connect_for(&worker, false, Listener {
        types: Some(vec![REASON.into()]), direct: true, defers: true,
    });
    w.overdue();
    assert_eq!(w.alerts().len(), 1, "a filter for the starter notice does not accept a mention");
}

#[test]
fn replay_restart_and_repeated_mentions_do_not_repeat_the_alert() {
    let w = World::new();
    let args = json!({"channel": "general", "body": format!("@{} first", name(&w.worker)), "idempotency_key": "same"});
    let first = w.call(&w.sender, "message.send", args.clone())["id"].clone();
    let w = w.restart();
    assert_eq!(w.call(&w.sender, "message.send", args)["id"], first);
    assert_eq!(w.staged(), 1);
    w.overdue();
    let w = w.restart();
    w.send("second in the same absence");
    w.overdue();
    w.overdue();
    assert_eq!(w.alerts().len(), 1);
    let delivered = w.mentions()[0]["id"].clone();
    w.call(&w.worker, "inbox.delivered", json!({"ids": [delivered]}));
    assert_eq!(w.staged(), 0);
    assert_eq!(w.mentions().len(), 2, "delivery leaves existing work unread");
    w.send("after delivery");
    w.overdue();
    assert_eq!(w.alerts().len(), 2);
    w.call(&w.worker, "inbox.read-all", json!({}));
    w.send("after acknowledgment");
    w.overdue();
    assert_eq!(w.alerts().len(), 3);
}

#[test]
fn fyi_private_ineligible_and_closed_items_do_not_escalate() {
    let w = World::new();
    let human = w.store.register("person", true).unwrap();
    let orphan = w.store.register_agent("orphan", Some("unknown"), None).unwrap();
    w.call(&w.sender, "message.send", json!({
        "channel": "general", "body": format!("@{} FYI", name(&w.worker)), "fyi": true
    }));
    w.call(&human, "direct.send", json!({"username": name(&w.worker), "body": "Private example"}));
    w.call(&w.sender, "message.send", json!({
        "channel": "general", "body": format!("@{} @{} generic notice", name(&human), name(&orphan))
    }));
    assert_eq!(w.staged(), 1);

    w.call(&w.sender, "board.create", json!({"name": "Example"}));
    let ticket = w.call(&w.sender, "ticket.create", json!({
        "board": "Example", "title": format!("For @{}", name(&w.worker))
    }))["id"].clone();
    w.call(&w.sender, "ticket.comment", json!({"id": ticket, "body": format!("@{} check", name(&w.worker))}));
    w.call(&w.sender, "ticket.close", json!({"id": ticket}));
    w.call(&w.sender, "ticket.reopen", json!({"id": ticket}));
    assert_eq!(w.staged(), 1, "reopening does not revive a cleared candidate");
    w.call(&w.sender, "ticket.comment", json!({"id": ticket, "body": format!("@{} new", name(&w.worker))}));
    w.call(&w.sender, "ticket.archive", json!({"id": ticket}));
    assert_eq!(w.staged(), 1);

    let edited = w.send("older message")["id"].as_i64().unwrap();
    w.store.db().execute_batch("DROP TRIGGER message_text_immutable;").unwrap();
    w.store.db().execute("UPDATE messages SET body = 'Removed handle', edited_at = ?1 WHERE id = ?2",
        params![stamp(Utc::now() + TimeDelta::seconds(1)), edited]).unwrap();
    w.overdue();
    assert_eq!(w.staged(), 0);
    assert!(w.alerts().is_empty());

    w.send("never escalate after suspension");
    w.store.db().execute("UPDATE users SET suspended_at = ?1 WHERE id = ?2", params![stamp(Utc::now()), id(&w.worker)]).unwrap();
    w.overdue();
    assert!(w.alerts().is_empty());
}

#[test]
fn upgrading_does_not_stage_old_mentions() {
    let w = World::new();
    w.send("before the upgrade");
    w.store.db().execute_batch(include_str!("../../../tests/sql/before_33.sql")).unwrap();
    w.store.db().pragma_update(None, "user_version", 32).unwrap();
    let w = w.restart();
    w.overdue();
    assert_eq!(w.mentions().len(), 1);
    assert!(w.alerts().is_empty());
    assert_eq!(w.staged(), 0);
    w.send("new mention");
    w.overdue();
    assert_eq!(w.alerts().len(), 1);
    assert_eq!(w.store.db().pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 33);
}

#[test]
fn redaction_ends_an_alerted_absence() {
    let w = World::new();
    let admin = w.store.bootstrap("admin").unwrap().unwrap();
    let first = w.send("will be redacted")["id"].clone();
    w.overdue();
    assert_eq!(w.alerts().len(), 1);
    w.call(&admin, "admin.redact", json!({"kind": "message", "id": first}));
    assert_eq!(w.staged(), 0);
    w.send("new work after redaction");
    w.overdue();
    assert_eq!(w.alerts().len(), 2);
}

#[test]
fn the_handoff_is_atomic_even_on_retry_or_concurrent_checks() {
    let w = World::new();
    w.send("work");
    w.store.db().execute_batch("CREATE TRIGGER fail_alert BEFORE INSERT ON missed_mention_alerts
        BEGIN SELECT RAISE(ABORT, 'test alert failure'); END;").unwrap();
    let mut events = w.store.events.subscribe();
    let due = Utc::now() + TimeDelta::minutes(3);
    assert!(w.store.flush_missed_mentions(due).is_err());
    assert!(events.try_recv().is_err(), "an uncommitted notice never leaves the transaction");
    assert!(w.alerts().is_empty());
    assert_eq!(w.staged(), 1);
    w.store.db().execute_batch("DROP TRIGGER fail_alert").unwrap();
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                start.wait();
                w.store.flush_missed_mentions(due).unwrap();
            });
        }
    });
    assert_eq!(w.alerts().len(), 1);
}
