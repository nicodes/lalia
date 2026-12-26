//! The built program, used the way agents use it: separate processes sharing LALIA_HOME.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, mpsc::{Receiver, channel}};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

struct World(PathBuf, Mutex<BTreeMap<String, String>>);

struct Output {
    code: i32,
    out: Value,
    err: Value,
}

impl World {
    fn new(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("lalia-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        Self(home, Mutex::new(BTreeMap::new()))
    }

    fn raw_command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_lalia"));
        for name in ["LALIA_LOGIN", "LALIA_LOGIN_FILE", "LALIA_AS", "LALIA_SESSION", "LALIA_SESSION_FILE", "LALIA_URL", "LALIA_FORMAT", "LALIA_TIMEOUT", "OPENCODE_SESSION_ID", "CLAUDECODE", "CODEX_THREAD_ID"] {
            c.env_remove(name);
        }
        c.env("LALIA_HOME", &self.0).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c
    }

    fn command(&self, args: &[&str]) -> Command {
        if let Some(index) = args.iter().position(|word| *word == "--as")
            && let Some(login) = args.get(index + 1).and_then(|name| self.1.lock().unwrap().get(*name).cloned())
        {
            let args = [&args[..index], &args[index + 2..]].concat();
            let mut command = self.raw_command(&args);
            command.env("LALIA_LOGIN", login);
            return command;
        }
        self.raw_command(args)
    }

    fn remember(&self, output: &Value) {
        if let Some(name) = output["username"].as_str() {
            if let Some(login) = output["login"].as_str() {
                self.1.lock().unwrap().insert(name.into(), login.into());
            } else if let Some(passcode) = output["passcode"].as_str() {
                self.1.lock().unwrap().insert(name.into(), format!("{name}:{passcode}"));
            }
        }
    }

    fn login(&self, name: &str) -> String {
        self.1.lock().unwrap()[name].clone()
    }

    fn run(&self, args: &[&str]) -> Output {
        let result = finish(self.command(args).spawn().unwrap());
        if result.code == 0 {
            self.remember(&result.out);
        }
        result
    }

    fn feed(&self, args: &[&str], input: &str) -> Output {
        let mut child = self.command(args).stdin(Stdio::piped()).spawn().unwrap();
        // A command can refuse before it reads its input. Then the pipe is closed already.
        let sent = child.stdin.take().unwrap().write_all(input.as_bytes());
        assert!(sent.is_ok() || sent.is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe));
        finish(child)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let o = self.run(args);
        assert_eq!(o.code, 0, "{args:?}: {}", o.err);
        o.out
    }

    fn team(&self, names: &[&str]) {
        for name in names {
            let role = name.rsplit_once('-').unwrap().0;
            assert_eq!(self.ok(&["auth", "register", role, "--model", "unknown"])["username"], *name);
        }
        self.ok(&["--as", names[0], "channel", "create", "lobby"]);
    }

    fn send(&self, who: &str, body: &str) -> Value {
        self.ok(&["--as", who, "message", "send", "lobby", body])
    }

    /// Start a listener and collect its notifications as they arrive.
    fn listen(&self, who: &str, args: &[&str]) -> Listener {
        Listener::new(self.command(&[&["--as", who, "listen"], args].concat()))
    }

    fn until(&self, what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !check() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn listening_sessions(&self, who: &str) -> usize {
        self.ok(&["--as", who, "auth", "sessions"])["data"].as_array().unwrap().iter().filter(|s| s["listening"] == true).count()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.run(&["stop"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ticket_pr_commands_store_and_filter_addresses() {
    let w = World::new("ticket-prs");
    w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    let call = |args: &[&str]| w.ok(&[&["--as", "atlas-1"], args].concat());
    let first = "https://example.org/pull/1";
    let second = "https://example.net/pull/2";
    let third = "http://example.org/pull/3";
    call(&["board", "create", "Tasks"]);
    let created = call(&["ticket", "create", "Tasks", "--title", "First", "--pr", &format!("{first},{second}")]);
    assert_eq!(created["prs"], json!([first, second]));
    let link = created["url"].as_str().unwrap();
    let updated = call(&["ticket", "pr", link, "--add", third, "--remove", first, "--fields", "prs"]);
    assert_eq!(updated["prs"], json!([second, third]));
    let listed = call(&["ticket", "list", "--pr", third, "--fields", "id,prs"]);
    assert_eq!(listed["data"][0], json!({ "id": 1, "prs": [second, third] }));
    let legacy = w.run(&["--as", "atlas-1", "ticket", "work", "set", "1", "--pr", first]);
    assert_eq!(legacy.err["error"]["try"], "lalia ticket pr <id> --add <address>");
}

#[test]
fn tokens_are_reported_from_the_command_line() {
    let w = World::new("tokens");
    w.team(&["atlas-1"]);
    let call = |args: &[&str]| w.run(&[&["--as", "atlas-1", "tokens"], args].concat());
    w.ok(&["--as", "atlas-1", "board", "create", "Tasks"]);
    for title in ["First", "Second"] {
        w.ok(&["--as", "atlas-1", "ticket", "create", "Tasks", "--title", title]);
    }
    let refused = call(&["report", "1"]);
    assert_eq!((refused.code, refused.err["error"]["message"].as_str().unwrap().contains("--input")), (6, true));
    assert_eq!(call(&["report", "1", "2", "--shares", "3,1", "--input", "40", "--output", "8"]).out["shares"][1]["tokens"]["total"], 12);
    assert_eq!(call(&["report", "1", "--input", "-30", "--output=-1"]).out["tokens"]["total"], -31);
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "view", "1"])["tokens"]["sum"]["total"], 5);
    assert_eq!(call(&["list", "--ticket", "1", "--fields", "id"]).out["data"], json!([{ "id": 2 }, { "id": 1 }]));
    assert_eq!(call(&["unreported", "Tasks"]).out["data"], json!([{ "username": "atlas-1", "model": "unknown", "state": "unavailable", "tokens": null }]));
}

#[test]
fn all_boards_stats_and_drilldown_work_in_cli_and_web_api() {
    let world = World::new("all-boards-stats");
    world.ok(&["init", "ada"]);
    world.team(&["atlas-1"]);
    let run = |args: &[&str]| world.ok(&[&["--as", "atlas-1"], args].concat());
    run(&["board", "create", "All boards"]);
    run(&["board", "create", "Archive"]);
    run(&["ticket", "create", "All boards", "--title", "First ticket"]);
    run(&["ticket", "create", "Archive", "--title", "Second ticket"]);
    run(&["board", "archive", "Archive"]);

    let all = run(&["board", "stats-all", "--full", "--interval", "day", "--timezone", "UTC"]);
    assert_eq!(all["archive_scope"], "active_and_archived");
    assert_eq!(all["boards"].as_array().unwrap().len(), 2);
    let key = all["summary"]["created"]["key"].as_str().unwrap();
    let first = run(&["board", "stats-all", "--drilldown", key, "--limit", "1"]);
    assert_eq!(first["data"], json!([1]));
    assert_eq!(first["next_after_id"], 1);
    let second = run(&["board", "stats-all", "--drilldown", key, "--after-id", "1"]);
    assert_eq!(second["data"], json!([2]));
    assert_eq!(run(&["board", "stats", "All boards"])["summary"]["created"]["count"], 1);

    let login = world.login("ada");
    let (_, passcode) = login.split_once(':').unwrap();
    let (status, credentials) = web(&world, "", "auth.login", &json!({ "username": "ada", "passcode": passcode }));
    assert_eq!(status, 200);
    let token = credentials["token"].as_str().unwrap();
    let mut period = json!({ "since": all["since"], "until": all["until"], "interval": "day", "timezone": "UTC" });
    period["full"] = true.into();
    let (status, report) = web(&world, token, "board.stats-all", &period);
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["archive_scope"], "active_and_archived");
    assert_eq!(report["boards"], all["boards"]);
    period["drilldown"] = key.into();
    let (status, page) = web(&world, token, "board.stats-all", &period);
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["data"], json!([1, 2]));
}

#[test]
fn local_links_open_exact_items_and_survive_a_channel_rename() {
    let world = World::new("item-links");
    world.team(&["atlas-1"]);
    let cli = |args: &[&str]| world.ok(&[&["--as", "atlas-1"], args].concat());
    let origin = world.ok(&["status"])["url"].as_str().unwrap().to_owned();
    world.send("atlas-1", "Older");
    let body = "Full body. ".repeat(60);
    let message = world.send("atlas-1", &body);
    assert_eq!(message["url"], format!("{origin}/c/lobby/2"));
    let original = message["url"].as_str().unwrap();
    cli(&["channel", "update", "lobby", "--name", "work"]);
    let reply = cli(&["message", "reply", original, "Newer"]);
    assert_eq!(reply["url"], format!("{origin}/c/work/3"));
    let opened = cli(&["open", &original.replace("127.0.0.1", "localhost")]);
    assert_eq!(opened["url"], format!("{origin}/c/work/2"));
    assert_eq!(opened["item"]["body"], body);
    assert_eq!(opened["before"]["body"], "Older");
    assert_eq!(opened["after"]["body"], "Newer");
    assert!(cli(&["message", "list", "work"])["data"][0].get("url").is_none());

    cli(&["board", "create", "Tasks"]);
    let ticket = cli(&["ticket", "create", "Tasks", "--title", "First", "--description", &body]);
    assert_eq!(ticket["url"], format!("{origin}/t/1"));
    assert_eq!(cli(&["open", "/t/1"])["item"]["description"], body);
    let comment = cli(&["ticket", "comment", "/t/1", "A comment"]);
    assert_eq!(comment["url"], format!("{origin}/t/1/1"));
    cli(&["ticket", "comment", "/t/1", "A later comment"]);
    let opened = cli(&["open", "/t/999/1"]);
    assert_eq!(opened["url"], comment["url"]);
    assert_eq!(opened["after"]["body"], "A later comment");
    assert_eq!(cli(&["comment", "view", "/t/999/1", "--fields", "url"])["url"], comment["url"]);

    for (command, link) in [("message", "/c/work/2"), ("ticket", "/t/1"), ("comment", "/t/1/1")] {
        assert_eq!(cli(&[command, "react", link, "👍"])["reactions"][0]["users"], json!(["atlas-1"]));
        assert_eq!(cli(&[command, "react", link, "👍", "--remove"])["reactions"], json!([]));
    }
    // The author has no linked log, so each record is found but has no session.
    for args in [["--message", original], ["--message", "/c/work/2"], ["--comment", "/t/1/1"], ["--comment", "1"]] {
        let around = cli(&[&["session", "around"][..], &args].concat());
        assert_eq!((&around["username"], &around["state"]), (&json!("atlas-1"), &json!("missing")));
    }
    for args in [["--message", "/t/1/1"], ["--comment", "/t/1"], ["--comment", "/c/work/2"]] {
        let refused = world.run(&[&["--as", "atlas-1", "session", "around"][..], &args].concat());
        assert_eq!(refused.err["error"]["code"], "INVALID_INPUT");
    }

    let wrong_port = if origin.ends_with(":1") { "2" } else { "1" };
    for url in [format!("http://127.0.0.1:{wrong_port}/c/work/2"), "https://example.com/c/work/2".into(), "/t/1/1".into()] {
        let refused = world.run(&["--as", "atlas-1", "message", "reply", &url, "Nothing posted"]);
        assert_eq!(refused.err["error"]["code"], "INVALID_INPUT");
    }
    assert_eq!(cli(&["message", "list", "work"])["data"].as_array().unwrap().len(), 3);
}

#[test]
fn overdue_subscription_batches_deliver_after_daemon_restart() {
    let w = World::new("subscription-restart");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Tasks", "--columns", "Ready,Review,Done"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Tasks", "--title", "First"]);
    w.ok(&["--as", "hermes-1", "ticket", "subscribe", "1"]);
    w.ok(&["--as", "atlas-1", "ticket", "move", "1", "Review"]);
    w.ok(&["--as", "atlas-1", "ticket", "move", "1", "Done"]);
    w.ok(&["stop"]);
    {
        let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
        db.execute("UPDATE subscription_batches SET due_at = '2000-01-01T00:00:00.000Z'", []).unwrap();
    }
    let batch = w.ok(&["--as", "hermes-1", "wait", "--type", "subscription", "--timeout", "10"]);
    let notice = &batch["groups"][0]["notifications"][0];
    assert_eq!(notice["change_count"], 2);
    assert!(notice.get("changes").is_none());
    let id = notice["id"].to_string();
    let full = w.ok(&["--as", "hermes-1", "inbox", "view", &id]);
    assert_eq!(full["changes"][1]["data"]["to"], "Done");
    let inbox = w.ok(&["--as", "hermes-1", "inbox", "list", "--type", "subscription"]);
    assert_eq!(inbox["data"].as_array().unwrap().len(), 1);
}

#[test]
fn subscription_limit_gives_a_working_catch_up_command_for_messages_and_comments() {
    let w = World::new("subscription-overflow");
    w.ok(&["init", "owner"]);
    w.team(&["atlas-1", "hermes-1", "iris-1"]);
    w.ok(&["--as", "hermes-1", "channel", "subscribe", "lobby"]);
    w.ok(&["--as", "iris-1", "board", "create", "Tasks"]);
    w.ok(&["--as", "iris-1", "ticket", "create", "Tasks", "--title", "First"]);
    w.ok(&["--as", "hermes-1", "ticket", "subscribe", "1"]);
    for index in 1..=25 {
        w.send("atlas-1", &format!("Message {index}"));
        w.ok(&["--as", "iris-1", "ticket", "comment", "1", &format!("Comment {index}")]);
    }
    for (author, label, kind) in [("atlas-1", "Message", "message"), ("iris-1", "Comment", "comment")] {
        let list = w.ok(&["--as", "hermes-1", "inbox", "list", "--type", "subscription", "--author", author, "--limit", "100", "--full"]);
        let notices = list["data"].as_array().unwrap();
        assert_eq!(notices.len(), 21);
        assert_eq!(notices[0]["source"]["subscription_overflow"], true);
        assert!(notices[1..].iter().all(|item| item["source"].get("subscription_overflow").is_none()));
        let content = notices[0]["content"].as_str().unwrap();
        let command = content.split('`').nth(1).unwrap();
        let arguments: Vec<_> = command.split_whitespace().skip(1).collect();
        assert!(!arguments.contains(&"--as"));
        let arguments = [&["--as", "hermes-1"][..], &arguments].concat();
        let caught_up = w.ok(&arguments);
        let items = caught_up["data"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(items[0]["body"], format!("{label} 21"));
        assert_eq!(items[4]["body"], format!("{label} 25"));
        let source_id = notices[0]["source"]["id"].to_string();
        w.ok(&["--as", "owner", "admin", "redact", kind, &source_id]);
        if kind == "message" {
            w.send(author, "Message 26");
        } else {
            w.ok(&["--as", author, "ticket", "comment", "1", "Comment 26"]);
        }
        let current = w.ok(&["--as", "hermes-1", "inbox", "list", "--type", "subscription", "--author", author, "--limit", "100", "--full"]);
        assert_eq!(current["data"].as_array().unwrap().len(), 21);
        assert_eq!(current["data"][0]["content"], content);
        assert_eq!(current["data"][0]["source_state"], "redacted");
        let caught_up = w.ok(&arguments);
        assert_eq!(caught_up["data"][0]["body"], "[redacted by an administrator]");
        assert_eq!(caught_up["data"][5]["body"], format!("{label} 26"));
    }
}

struct Listener {
    child: Child,
    lines: Receiver<Value>,
}

impl Listener {
    fn new(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let (tx, lines) = channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || out.lines().map_while(Result::ok).for_each(|line| drop(tx.send(serde_json::from_str(&line).unwrap()))));
        Self { child, lines }
    }
    fn take(&self, n: usize) -> Vec<Value> {
        (0..n).map(|i| self.lines.recv_timeout(Duration::from_secs(15)).unwrap_or_else(|_| panic!("only {i} of {n} arrived"))).collect()
    }
    fn is_quiet(&self) -> bool {
        self.lines.recv_timeout(Duration::from_millis(400)).is_err()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn finish(child: Child) -> Output {
    let o = child.wait_with_output().unwrap();
    let parse = |b: &[u8]| serde_json::from_slice(b).unwrap_or_else(|_| json!(String::from_utf8_lossy(b)));
    Output { code: o.status.code().unwrap_or(-1), out: parse(&o.stdout), err: parse(&o.stderr) }
}

fn contents(items: &[Value]) -> Vec<&str> {
    items.iter().map(|n| n["content"].as_str().unwrap()).collect()
}

/// A01, as far as a script can stand in for an unfamiliar agent.
#[test]
fn the_guide_and_schema_are_enough_to_start() {
    let w = World::new("guide");
    let guide = w.run(&["guide"]);
    let guide = guide.out.as_str().unwrap();
    assert!(guide.starts_with("# Lalia") && guide.len() < 7000, "{}", guide.len());
    assert!(w.run(&["guide", "--format", "skill"]).out.as_str().unwrap().starts_with("---\nname: lalia"));
    // Every command in the guide exists and its arguments parse.
    for line in guide.lines().filter_map(|l| l.trim().strip_prefix("lalia ")) {
        let path: Vec<_> = line.split_whitespace().skip_while(|w| *w == "--as" || *w == "<you>").take(2).collect();
        let found = w.run(&[&["schema"], &path[..]].concat()).code == 0 || w.run(&["schema", path[0]]).code == 0;
        assert!(found, "the guide mentions an unknown command: {line}");
    }
    let schema = w.ok(&["schema", "message", "send"]);
    assert_eq!(schema["commands"][0]["arguments"][0]["name"], "channel");
    assert!(schema["types"]["message"]["reply_to"] == "quote?" && schema["types"]["inbox_notice"].is_object());
    assert!(!w.0.exists(), "discovery needs no instance");

    let registered = w.ok(&["auth", "register", "Atlas", "--model", "unknown"]);
    assert_eq!(registered["username"], "atlas-1");
    let next = registered["next"]["run_in_background"].as_str().unwrap();
    assert!(next.ends_with("--as '<your-login>' wait") && next.contains(w.0.to_str().unwrap()), "{next}");
    w.ok(&["--as", "atlas-1", "channel", "create", "lobby"]);
    assert!(w.ok(&["--as", "atlas-1", "channel", "list"])["data"].as_array().unwrap().iter().any(|channel| channel["name"] == "lobby"));
    assert_eq!(w.send("atlas-1", "hello")["id"], 1);
}

/// An agent that lost its memory and environment, and the rule against guessing.
#[test]
fn an_identity_can_be_found_again_but_is_never_assumed() {
    let w = World::new("profiles");
    let registered = w.ok(&["auth", "register", "hermes", "--model", "unknown"]);
    let login = registered["login"].as_str().unwrap();
    let lost = w.run(&["inbox", "list"]);
    assert_eq!((lost.code, lost.err["error"]["code"].as_str()), (3, Some("AUTH_REQUIRED")));
    let bare = finish(w.raw_command(&["--as", "hermes-1", "auth", "whoami"]).spawn().unwrap());
    assert_eq!((bare.code, bare.err["error"]["code"].as_str()), (3, Some("AUTH_REQUIRED")));
    assert_eq!(w.run(&["profiles"]).code, 2);
    assert!(!w.0.join("profiles").exists());
    let signed_in = w.feed(&["--login-stdin", "auth", "whoami"], &format!("{login}\n"));
    assert_eq!(signed_in.code, 0, "{}", signed_in.err);
    assert!(!signed_in.out.to_string().contains(login));
    let wrong_name = w.run(&["--as", &login.replace("hermes-1:", "another-1:"), "auth", "whoami"]);
    assert_eq!(wrong_name.err["error"]["code"], "INVALID_CREDENTIALS");
    for _ in 0..12 {
        let _ = w.run(&["--as", "hermes-1:incorrect", "auth", "whoami"]);
    }
    assert_eq!(w.run(&["--as", "hermes-1:incorrect", "auth", "whoami"]).code, 9);
    assert_eq!(w.ok(&["--as", login, "auth", "whoami"])["user"]["username"], "hermes-1");
    let both = finish(w.raw_command(&["--as", login, "auth", "whoami"]).env("LALIA_LOGIN", login).spawn().unwrap());
    assert_eq!(both.code, 2);

    // Everything on disk is private, and the log holds no secrets.
    for path in ["", "lalia.db", "control.token", "daemon.log", "daemon.json"] {
        let mode = std::fs::metadata(w.0.join(path)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & 0o077, 0, "{path} is {mode:o}");
    }
    let log = std::fs::read_to_string(w.0.join("daemon.log")).unwrap();
    assert!(!log.contains(login.split_once(':').unwrap().1));
}

#[test]
fn a_login_file_is_private_and_named_each_time() {
    let w = World::new("login-file");
    w.ok(&["start"]);
    let at = |name: &str| w.0.join(name).to_str().unwrap().to_owned();
    let mode = |path: &str, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let raw = |args: &[&str]| finish(w.raw_command(args).spawn().unwrap());
    let accounts = || raw(&["user", "list", "--login-file", &at("login")]).out["data"].as_array().unwrap().len();

    let register = |folder: &str| raw(&["auth", "register", "atlas", "--model", "unknown", "--save-login", folder]);
    let saved = register(&at("new/logins"));
    assert_eq!(saved.code, 0, "{}", saved.err);
    let login = std::fs::read_to_string(at("new/logins/atlas-1.login")).unwrap().trim_end().to_owned();
    let passcode = login.strip_prefix("atlas-1:").unwrap();
    assert!(!saved.out.to_string().contains(passcode));
    assert_eq!((&saved.out["login"], saved.out["login_file"].as_str()), (&Value::Null, Some(at("new/logins/atlas-1.login").as_str())));
    assert!(saved.out["next"]["run_in_background"].as_str().unwrap().ends_with(&format!("--login-file {} wait", at("new/logins/atlas-1.login"))));
    for (path, expected) in [("new", 0o700), ("new/logins", 0o700), ("new/logins/atlas-1.login", 0o600)] {
        assert_eq!(std::fs::metadata(at(path)).unwrap().permissions().mode() & 0o777, expected, "{path}");
    }

    // Two agents that use the same folder keep their own logins.
    let second = register(&at("new/logins"));
    assert_eq!(second.out["login_file"].as_str(), Some(at("new/logins/atlas-2.login").as_str()), "{}", second.err);
    for name in ["atlas-1", "atlas-2"] {
        let mine = raw(&["--login-file", &at(&format!("new/logins/{name}.login")), "auth", "whoami"]).out;
        assert_eq!(mine["user"]["username"], *name);
    }
    std::fs::rename(at("new/logins/atlas-2.login"), at("new/logins/atlas-1.login")).unwrap();
    let replaced = raw(&["--login-file", &at("new/logins/atlas-1.login"), "auth", "whoami"]);
    assert_eq!(replaced.err["error"]["code"], "FORBIDDEN");
    assert!(replaced.err["error"]["message"].as_str().unwrap().contains("the name of one account and the login of another"));
    // A file with any other name can have any login.
    std::fs::write(at("login"), &login).unwrap();
    mode(&at("login"), 0o600);

    let who = |output: Output| (output.code, output.out["user"]["username"].as_str().map(str::to_owned));
    let atlas = (0, Some("atlas-1".to_owned()));
    assert_eq!(who(raw(&["--login-file", &at("login"), "auth", "whoami"])), atlas);
    let text = raw(&["--login-file", &at("login"), "--format", "text", "auth", "whoami"]);
    assert_eq!(text.code, 0, "{}", text.err);
    assert!(text.out.as_str().unwrap().starts_with("user:\natlas-1 · "));
    assert_eq!(who(raw(&["auth", "whoami", "--login-file", &at("login")])), atlas);
    let from_variable = |args: &[&str]| finish(w.raw_command(args).env("LALIA_LOGIN_FILE", at("login")).spawn().unwrap());
    assert_eq!(who(from_variable(&["auth", "whoami"])), atlas);
    assert_eq!(raw(&["auth", "whoami"]).code, 3, "Lalia does not remember the file");

    // Two ways together are refused, also if they agree.
    let both = |mut command: Command| {
        let result = finish(command.spawn().unwrap());
        assert_eq!(result.code, 2);
        assert!(result.err["error"]["message"].as_str().unwrap().starts_with("Use only one of --as"), "{}", result.err);
    };
    let with_file = ["--login-file", &at("login"), "auth", "whoami"];
    both(w.raw_command(&[&["--as", &login][..], &with_file].concat()));
    both(w.raw_command(&[&["--login-stdin"][..], &with_file].concat()));
    for (name, value) in [("LALIA_LOGIN", login.clone()), ("LALIA_LOGIN_FILE", at("login"))] {
        let mut command = w.raw_command(&with_file);
        command.env(name, value);
        both(command);
    }
    let mut command = w.raw_command(&["auth", "whoami"]);
    command.env("LALIA_LOGIN", &login).env("LALIA_LOGIN_FILE", at("login"));
    both(command);

    let refused = |path: &str, code: &str, says: &str| {
        let result = raw(&["--login-file", path, "auth", "whoami"]);
        assert_eq!(result.err["error"]["code"], code, "{says}: {}", result.err);
        let text = result.err.to_string();
        assert!(text.contains(says), "{text}");
        assert!(!text.contains(passcode) && !text.contains("other text") && !text.contains(path), "{text}");
    };
    for open in [0o640, 0o604, 0o620, 0o602, 0o610] {
        mode(&at("login"), open);
        refused(&at("login"), "FORBIDDEN", "chmod 600");
    }
    mode(&at("login"), 0o400);
    assert_eq!(who(raw(&["--login-file", &at("login"), "auth", "whoami"])), atlas);
    std::os::unix::fs::symlink(at("login"), at("link")).unwrap();
    refused(&at("link"), "FORBIDDEN", "is a link");
    refused(&at("missing"), "INVALID_INPUT", "does not exist");
    refused(&w.0.join("").to_string_lossy(), "INVALID_INPUT", "not a regular file");
    assert!(Command::new("mkfifo").args(["-m", "600", &at("fifo")]).status().unwrap().success());
    refused(&at("fifo"), "INVALID_INPUT", "not a regular file");
    // A login in the place of the path does not come back in the error.
    refused(&login, "INVALID_INPUT", "does not exist");
    let long = "x".repeat(2000);
    for (index, content) in ["", "\n", "atlas-1", passcode, "other text", &format!("{login}\n{login}\n"), &format!("{login} other text"),
        &format!("login={login}"), &format!("{login}\n{long}")].iter().enumerate()
    {
        let path = at(&format!("content-{index}"));
        std::fs::write(&path, content).unwrap();
        mode(&path, 0o600);
        refused(&path, "INVALID_INPUT", "exactly one login");
    }

    // No account is made if the folder is not safe or is not a folder.
    let before = accounts();
    std::fs::create_dir(at("shared")).unwrap();
    for open in [0o770, 0o707, 0o1777] {
        mode(&at("shared"), open);
        let result = register(&at("shared"));
        assert_eq!(result.err["error"]["code"], "FORBIDDEN");
        assert!(result.err["error"]["message"].as_str().unwrap().contains("can write to the folder"));
    }
    mode(&at("shared"), 0o500);
    assert!(register(&at("shared")).err["error"]["message"].as_str().unwrap().contains("cannot write"));
    assert_eq!(register(&at("login")).err["error"]["code"], "INVALID_INPUT");
    // A login in the place of the folder does not become the name of a folder.
    let mistake = finish(w.raw_command(&["auth", "register", "atlas", "--model", "unknown", "--save-login", &login]).current_dir(&w.0).spawn().unwrap());
    assert!(mistake.err["error"]["message"].as_str().unwrap().contains("not a login") && !mistake.err.to_string().contains(passcode));
    assert!(!w.0.join(&login).exists());
    assert_eq!(accounts(), before);
    // A file in the way stays, and the login is shown because it would be lost.
    mode(&at("shared"), 0o755);
    std::fs::write(at("shared/atlas-3.login"), "an older file").unwrap();
    let shown = register(&at("shared"));
    assert!(shown.out["login"].as_str().unwrap().starts_with("atlas-3:") && shown.out["login_file"].is_null());
    assert!(shown.out["warning"].as_str().unwrap().contains("was not saved"));
    assert_eq!(std::fs::read_to_string(at("shared/atlas-3.login")).unwrap(), "an older file");
    assert_eq!(std::fs::read_dir(at("shared")).unwrap().count(), 1, "no temporary file stays");
    assert_eq!(raw(&["auth", "register", "ada", "--human", "--save-login", &at("unused")]).code, 2);
    assert!(!std::path::Path::new(&at("unused")).exists());
    let wrong = raw(&["auth", "register", "atlas", "--model", "unknown", "--login-file", &at("unused")]);
    assert!(wrong.err["error"]["message"].as_str().unwrap().contains("--save-login"));
}

/// A03
#[test]
fn ending_one_session_leaves_the_others() {
    let w = World::new("sessions");
    w.team(&["atlas-1", "hermes-1"]);
    w.send("atlas-1", "@hermes-1 one");
    assert_eq!(w.ok(&["--as", "atlas-1", "inbox", "list"])["data"], json!([]));
    let before = w.ok(&["--as", "hermes-1", "auth", "whoami"])["session_id"].clone();
    assert_eq!(w.ok(&["--as", "hermes-1", "auth", "sessions"])["data"].as_array().unwrap().len(), 1, "registration opens no session");
    w.ok(&["--as", "hermes-1", "auth", "revoke", &before.to_string()]);
    let after = w.ok(&["--as", "hermes-1", "auth", "whoami"])["session_id"].clone();
    assert_ne!(before, after);
    w.ok(&["--as", "atlas-1", "auth", "whoami"]);
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "list"])["data"].as_array().unwrap().len(), 1);

    let old = w.login("hermes-1");
    w.ok(&["--as", "hermes-1", "auth", "rotate"]);
    w.ok(&["--as", "hermes-1", "auth", "whoami"]);
    let stale = w.run(&["--as", &old, "auth", "whoami"]);
    assert_eq!(stale.err["error"]["code"], "INVALID_CREDENTIALS");
}

#[test]
fn explicit_logins_do_not_get_posted_or_copied_into_commands() {
    let w = World::new("login-content");
    w.team(&["atlas-1", "hermes-1"]);
    let login = w.login("atlas-1");
    let body = format!("@hermes-1 My login is {login}");
    let refused = w.run(&["--as", "atlas-1", "message", "send", "general", &body]);
    assert_eq!(refused.err["error"]["message"], "This text contains a login. Nothing was posted.");
    assert!(!refused.err.to_string().contains(&login));
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    let passcode = login.split_once(':').unwrap().1;
    for args in [
        vec!["message", "send", "general", passcode],
        vec!["ticket", "create", "Launch", "--title", passcode],
    ] {
        let result = w.run(&[&["--as", "atlas-1"][..], &args].concat());
        assert_eq!(result.err["error"]["message"], "This text contains a login. Nothing was posted.");
        assert!(!result.err.to_string().contains(passcode));
    }
    let model = w.run(&["auth", "register", "maker", "--model", passcode]);
    assert_eq!(model.err["error"]["message"], "These arguments contain a passcode. Nothing was registered.");
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "Example"]);
    for args in [vec!["ticket", "comment", "1", passcode], vec!["ticket", "tag", "1", "--add", passcode]] {
        let result = w.run(&[&["--as", "atlas-1"][..], &args].concat());
        assert_eq!(result.err["error"]["message"], "This text contains a login. Nothing was posted.");
        assert!(!result.err.to_string().contains(passcode));
    }
    assert!(w.ok(&["--as", "hermes-1", "inbox", "list"])["data"].as_array().unwrap().is_empty());
    w.ok(&["--as", "atlas-1", "message", "send", "general", &format!("@hermes-1 {}", "a".repeat(9000))]);
    let notice = w.ok(&["--as", "hermes-1", "wait"]);
    let command = notice["groups"][0]["notifications"][0]["command"].as_str().unwrap();
    assert!(command.starts_with("lalia inbox view"), "{command}");
    assert!(!command.contains("--as"));
}

#[test]
fn terminal_credentials_end_the_cli_session_on_success_and_error() {
    let w = World::new("cli-session-end");
    w.ok(&["init", "owner"]);
    let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    let active = || db.query_row(
        "SELECT count(*) FROM sessions s JOIN users u ON u.id = s.user_id WHERE u.name = 'owner' AND s.revoked_at IS NULL",
        [], |row| row.get::<_, i64>(0),
    ).unwrap();
    assert_eq!(active(), 0);
    assert_eq!(w.ok(&["--as", "owner", "auth", "whoami"])["user"]["admin"], true);
    assert_eq!(active(), 0);
    assert_eq!(w.run(&["--as", "owner", "channel", "view", "Missing"]).code, 5);
    assert_eq!(active(), 0);
    assert!(w.ok(&["--as", "owner", "auth", "rotate"])["passcode"].is_string());
    assert_eq!(active(), 0);
    w.ok(&["auth", "register", "visitor", "--human"]);
    let open: i64 = db.query_row("SELECT count(*) FROM sessions WHERE revoked_at IS NULL", [], |row| row.get(0)).unwrap();
    assert_eq!(open, 0);
}

#[test]
fn migration_requires_the_old_passcode_and_preserves_administrator_profiles() {
    let w = World::new("login-migration");
    std::fs::create_dir_all(w.0.join("profiles")).unwrap();
    let store = lalia::store::Store::open(&w.0.join("lalia.db")).unwrap();
    let old = store.register("atlas-1", false).unwrap();
    let admin = store.bootstrap("owner").unwrap().unwrap();
    store.db().execute_batch(include_str!("sql/before_33.sql")).unwrap();
    store.db().execute_batch(include_str!("sql/before_31.sql")).unwrap();
    store.db().execute_batch(include_str!("sql/before_22.sql")).unwrap();
    store.db().execute_batch("DROP TABLE token_shares; DROP TABLE token_counts; DROP TABLE token_reports; DROP TABLE channel_notices; DROP TABLE feedback; DROP TABLE ticket_prs; ALTER TABLE ticket_work ADD COLUMN pr TEXT; DROP TABLE reactions; DROP TRIGGER comment_correction_permanent; ALTER TABLE comments DROP COLUMN correction; DROP TRIGGER message_fyi_permanent; DROP TRIGGER comment_fyi_permanent; ALTER TABLE messages DROP COLUMN fyi; ALTER TABLE comments DROP COLUMN fyi; PRAGMA user_version = 17;").unwrap();
    drop(store);

    let profile = |name: &str| w.0.join("profiles").join(format!("{name}.json"));
    std::fs::write(profile("atlas-1"), json!({ "kind": "agent", "passcode": old.passcode, "token": old.token }).to_string()).unwrap();
    std::fs::write(profile("owner"), json!({ "kind": "human", "passcode": admin.passcode }).to_string()).unwrap();
    std::fs::write(profile("unused-1"), "{}").unwrap();
    // A username alone explains how to migrate. The answer is the same for an agent, a person
    // and an account that does not exist, and it does not say where an old passcode is.
    let alone = |name: &str| {
        let result = w.run(&["--as", name, "auth", "whoami"]);
        assert_eq!((result.code, &result.err["error"]["code"]), (3, &json!("AUTH_REQUIRED")));
        result.err["error"]["message"].as_str().unwrap().to_owned()
    };
    let hint = alone("atlas-1");
    assert!(hint.contains("lalia auth migrate --as atlas-1 --passcode-stdin"), "{hint}");
    assert!(hint.contains("reset") && !hint.contains("profile") && !hint.contains(&old.passcode));
    assert!(profile("atlas-1").exists());
    for name in ["owner", "unused-1", "nobody-1"] {
        assert_eq!(alone(name), hint.replace("atlas-1", name));
    }
    let early = w.run(&["--as", &format!("atlas-1:{}", old.passcode), "auth", "whoami"]);
    assert_eq!(early.err["error"]["code"], "INVALID_CREDENTIALS");
    assert!(early.err["error"]["hint"].as_str().unwrap().contains("auth migrate --as atlas-1"));

    // Each place that the previous version leads to names the migration.
    let advice = "lalia auth migrate --as <username> --passcode-stdin";
    let says = |result: Output, code: i32| {
        assert_eq!(result.code, code);
        result.err["error"]["message"].as_str().unwrap().to_owned()
    };
    assert!(says(w.run(&["auth", "whoami"]), 3).contains(advice));
    assert!(says(w.run(&["auth", "login", "atlas-1"]), 3).contains(advice));
    assert!(says(w.run(&["auth", "migrate", "--as", "atlas-1"]), 3).contains("--passcode-stdin"));
    let url = w.ok(&["status"])["url"].as_str().unwrap().to_owned();
    let ended = ureq::post(format!("{url}/api/v1/auth.whoami")).config().http_status_as_error(false).build()
        .header("content-type", "application/json").header("authorization", format!("Bearer {}", old.token))
        .send("{}").unwrap().body_mut().read_to_string().unwrap();
    assert!(ended.contains(advice), "{ended}");

    let args = ["auth", "migrate", "--as", "atlas-1", "--passcode-stdin"];
    assert_eq!(w.feed(&args, "wrong passcode").code, 3);
    assert!(profile("atlas-1").exists());
    let folder = w.0.join("logins");
    let saved = folder.join("atlas-1.login");
    let saving = [&args[..], &["--save-login", folder.to_str().unwrap()]].concat();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&saved, "an older file").unwrap();
    assert_eq!(w.feed(&saving, &old.passcode).err["error"]["code"], "CONFLICT", "the old passcode still works after this");
    let capitals = ["auth", "migrate", "--as", "ATLAS-1", "--passcode-stdin", "--save-login", folder.to_str().unwrap()];
    assert_eq!(w.feed(&capitals, &old.passcode).err["error"]["code"], "CONFLICT");
    std::fs::remove_file(&saved).unwrap();
    assert_eq!(w.feed(&saving, "wrong passcode").code, 3);
    assert!(!saved.exists(), "a failed migration leaves no file");
    let updated = w.feed(&saving, &old.passcode);
    assert_eq!(updated.code, 0, "{}", updated.err);
    assert!(!profile("atlas-1").exists());
    let login = std::fs::read_to_string(&saved).unwrap();
    assert!(updated.out["login"].is_null() && !updated.out.to_string().contains(login.trim_end().split_once(':').unwrap().1));
    assert_eq!(w.feed(&args, &old.passcode).code, 3);
    let who = w.ok(&["--login-file", saved.to_str().unwrap(), "auth", "whoami"]);
    assert_eq!(who["user"]["id"], old.user["id"]);
    let url = w.ok(&["status"])["url"].as_str().unwrap().to_owned();
    let stale = ureq::post(format!("{url}/api/v1/auth.whoami"))
        .header("content-type", "application/json").header("authorization", format!("Bearer {}", old.token))
        .send("{}");
    assert!(matches!(stale, Err(ureq::Error::StatusCode(401))));
    let person = w.feed(&["auth", "migrate", "--as", "owner", "--passcode-stdin"], &admin.passcode);
    assert_eq!(person.code, 2);
    assert!(person.err["error"]["message"].as_str().unwrap().contains("nothing to migrate"));
    assert_eq!(w.ok(&["auth", "migrate", "--finish"])["removed"], 1);
    assert!(profile("owner").exists());
    assert_eq!(w.ok(&["auth", "migrate", "--finish", "--include-admins"])["removed"], 1);
    assert!(!w.0.join("profiles").exists());
}

#[test]
fn many_first_commands_start_one_daemon() {
    let w = World::new("race");
    let starting: Vec<_> = (0..12).map(|_| w.command(&["start"]).spawn().unwrap()).collect();
    let pids: Vec<_> = starting.into_iter().map(finish).map(|o| (o.code, o.out["pid"].clone())).collect();
    assert!(pids.iter().all(|p| *p == (0, pids[0].1.clone())), "{pids:?}");
    let log = std::fs::read_to_string(w.0.join("daemon.log")).unwrap();
    assert_eq!(log.matches("is running at").count(), 1, "{log}");
    // None of the losers may still be waiting to take over once this one stops.
    w.ok(&["stop"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(w.ok(&["status"])["running"], false);
    // A crash leaves stale files behind; the next command recovers.
    let pid = w.ok(&["start"])["pid"].to_string();
    assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
    w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    assert_ne!(w.ok(&["status"])["pid"].to_string(), pid);
}

#[test]
fn wait_wakes_for_old_and_new() {
    let w = World::new("wait");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    // Catch up in one batch, grouping even across a rename and across ticket
    // assignments and comments. Waiting never marks anything.
    w.send("atlas-1", "@hermes-1 one");
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T", "--assign", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "channel", "update", "lobby", "--name", "team"]);
    w.ok(&["--as", "atlas-1", "message", "send", "team", "@hermes-1 two"]);
    w.ok(&["--as", "atlas-1", "ticket", "comment", "1", "A comment"]);
    let wait = |extra: &[&str]| w.ok(&[&["--as", "hermes-1", "wait"][..], extra].concat());
    let first = wait(&[]);
    let ids = |group: &Value| group["notifications"].as_array().unwrap().iter().map(|n| n["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(first["inbox"], json!({ "user": "hermes-1", "unread": 4, "listening": false }));
    assert_eq!(first["groups"][0]["channel"], "team");
    assert_eq!(ids(&first["groups"][0]), [1, 3]);
    assert_eq!(first["groups"][1]["ticket_id"], 1);
    assert_eq!(ids(&first["groups"][1]), [2, 4]);
    let again = w.run(&["--as", "hermes-1", "wait", "--timeout", "0"]);
    assert_eq!(again.code, 7, "delivered items do not come back at once");
    assert_eq!(w.run(&["--as", "hermes-1", "wait", "--read", "2,999"]).code, 5);
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "count"])["unread"], 4, "invalid acknowledgments are atomic");

    // Acknowledgement is exact, and a newer arrival is still unread.
    w.ok(&["--as", "atlas-1", "message", "send", "team", "@hermes-1 newer"]);
    let remaining = wait(&["--read", "2,4"]);
    assert_eq!(ids(&remaining["groups"][0]), [5]);
    assert_eq!((&remaining["marked"], &remaining["unhandled"]), (&json!(2), &json!([1, 3])));
    let repeated = w.run(&["--as", "hermes-1", "wait", "--read", "2,4", "--timeout", "0"]);
    assert_eq!((repeated.code, &repeated.err["error"]["marked"]), (7, &json!(0)), "acknowledgments are retryable");
    // An item that the agent marks as unread ends the wait that is open now.
    let waiting = w.command(&["--as", "hermes-1", "wait", "--timeout", "20"]).spawn().unwrap();
    w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
    w.ok(&["--as", "hermes-1", "inbox", "unread", "4"]);
    let back = finish(waiting).out;
    assert_eq!((ids(&back["groups"][0]), &back["unhandled"]), (vec![4], &json!([1, 3, 5])));
    w.ok(&["--as", "hermes-1", "inbox", "read", "4"]);
    assert_eq!(ids(&wait(&["--after", "1"])["groups"][0]), [2, 4], "a cursor ignores read state");

    // Acknowledgments take effect even if the command then times out; the
    // notification filter applies only to what it returns.
    let started = Instant::now();
    let waiting = w.command(&["--as", "hermes-1", "wait", "--read", "1,3,5", "--type", "assignment", "--timeout", "2"]).spawn().unwrap();
    w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
    w.ok(&["--as", "atlas-1", "message", "send", "team", "@hermes-1 three"]);
    let out = finish(waiting);
    assert_eq!((out.code, out.err["error"]["code"].as_str()), (7, Some("TIMEOUT")));
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "count"])["unread"], 1);

    let waiting = w.command(&["--as", "hermes-1", "wait", "--read", "6", "--type", "assignment"]).spawn().unwrap();
    w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T", "--assign", "hermes-1"]);
    assert_eq!(finish(waiting).out["groups"][0]["notifications"][0]["reasons"], json!(["assignment"]));
}

/// An item counts as delivered only after `wait` printed it.
/// Text is permanent, so a wrong option must not become a post.
#[test]
fn a_text_is_also_an_option_and_a_wrong_option_is_no_text() {
    let w = World::new("body-option");
    w.team(&["atlas-1", "hermes-1"]);
    let atlas = |args: &[&str]| w.run(&[&["--as", "atlas-1"], args].concat());
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "First"]);
    for (args, text) in [
        (&["message", "send", "lobby", "--body", "- a list", "--fyi"][..], "- a list"),
        (&["message", "reply", "1", "--body=one"], "one"),
        (&["ticket", "comment", "1", "--body", "two"], "two"),
        (&["message", "send", "lobby", "--fyi is an option"], "--fyi is an option"),
        (&["message", "send", "lobby", "-- a line"], "-- a line"),
    ] {
        let sent = atlas(&[args, &["--full"]].concat());
        assert_eq!((sent.code, &sent.out["body"]), (0, &json!(text)), "{}", sent.err);
    }
    for (args, name) in [
        (&["message", "send", "lobby", "--fyii"][..], "--fyii"),
        (&["message", "send", "lobby", "--fyii", "a secret plan"], "--fyii"),
        (&["message", "send", "lobby", "--text", "a secret plan"], "--text"),
        (&["message", "send", "lobby", "--text=a secret plan"], "--text"),
        (&["message", "send", "lobby", "--body", "--fyi"], "--fyi"),
        (&["ticket", "comment", "1", "a secret plan", "--corection"], "--corection"),
    ] {
        let refused = atlas(args);
        let message = refused.err["error"]["message"].as_str().unwrap();
        assert!(refused.code == 2 && message.starts_with(&format!("`{name}` is not an option")) && !refused.err.to_string().contains("secret"), "{args:?}: {message}");
    }
    assert_eq!(atlas(&["message", "send", "lobby", "one", "--body", "two"]).code, 2);
    assert_eq!(atlas(&["message", "send", "lobby", "--body"]).code, 2);
    let told = w.run(&["--as", "atlas-1", "feedback", "send", "hermes-1", "--zeppelin"]);
    assert!(told.code == 2 && !told.err.to_string().contains("zeppelin"), "{}", told.err);
    assert_eq!(w.ok(&["--as", "atlas-1", "message", "list", "lobby"])["data"].as_array().unwrap().len(), 4);
}

#[test]
fn a_wait_that_cannot_print_leaves_its_items_for_the_next() {
    let w = World::new("lost-output");
    w.team(&["atlas-1", "hermes-1"]);
    w.send("atlas-1", "@hermes-1 one");
    let mut lost = w.command(&["--as", "hermes-1", "wait"]);
    // Closed for each process: another test that starts a program can hold a copy of a pipe for a moment.
    let (output, _reader) = std::os::unix::net::UnixStream::pair().unwrap();
    output.shutdown(std::net::Shutdown::Both).unwrap();
    assert!(lost.stdout(std::os::fd::OwnedFd::from(output)).spawn().unwrap().wait().unwrap().success());
    // The items are there, so this ends at once. A busy computer can need more than a moment to answer.
    let first = w.ok(&["--as", "hermes-1", "wait", "--timeout", "30"]);
    assert_eq!(first["groups"][0]["notifications"][0]["content"], "@hermes-1 one");
}

/// Two sessions of one account can wait. What one of them delivers still ends the other.
#[test]
fn a_wait_gets_what_another_one_delivered_after_it_started() {
    let w = World::new("two-waits");
    w.team(&["atlas-1", "hermes-1"]);
    let hermes = w.login("hermes-1");
    let deliver_first = |change: &dyn Fn(&lalia::store::Store), id: i64| {
        let waiting = w.command(&["--as", "hermes-1", "wait", "--timeout", "30"]).spawn().unwrap();
        w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
        // While the daemon is away, the open command cannot look. So the other delivery is always first.
        w.ok(&["stop"]);
        let store = lalia::store::Store::open(&w.0.join("lalia.db")).unwrap();
        change(&store);
        store.call("inbox.delivered", Some(&hermes), json!({ "ids": [id] })).unwrap();
        drop(store);
        w.ok(&["start"]);
        let got = finish(waiting);
        assert_eq!(got.code, 0, "{}", got.err);
        assert_eq!(got.out["groups"][0]["notifications"][0]["id"], id);
    };
    let atlas = w.login("atlas-1");
    deliver_first(&|store| drop(store.call("message.send", Some(&atlas), json!({ "channel": "lobby", "body": "@hermes-1 new" })).unwrap()), 1);
    // The same for an old item that the agent marks as unread.
    deliver_first(&|store| drop(store.call("inbox.unread", Some(&hermes), json!({ "id": 1 })).unwrap()), 1);
    assert_eq!(w.run(&["--as", "hermes-1", "wait", "--timeout", "0"]).code, 7, "a wait that starts later does not repeat it");
}

#[test]
fn a_wait_can_leave_less_urgent_items_for_later_and_collect() {
    let w = World::new("quiet-wait");
    w.team(&["atlas-1", "hermes-1", "iris-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "T", "--assign", "hermes-1"]);
    w.ok(&["--as", "hermes-1", "inbox", "read-all"]);
    let start = |extra: &[&str]| {
        let waiting = w.command(&[&["--as", "hermes-1", "wait", "--timeout", "30"][..], extra].concat()).spawn().unwrap();
        w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
        waiting
    };
    let texts = |answer: &Value| answer["groups"].as_array().unwrap().iter().flat_map(|group| group["notifications"].as_array().unwrap())
        .map(|item| item["content"].as_str().unwrap().to_owned()).collect::<Vec<_>>();

    // A comment to an assignee is not for the agent itself. It comes with the mention.
    let waiting = start(&["--direct"]);
    let comment = w.ok(&["--as", "atlas-1", "ticket", "comment", "1", "progress"]);
    assert_eq!((&comment["later"], comment.get("not_listening")), (&json!(["hermes-1"]), None));
    let fyi = w.ok(&["--as", "atlas-1", "message", "send", "lobby", "@hermes-1 done", "--fyi"]);
    assert_eq!((&fyi["later"], &fyi["fyi"]), (&json!(["hermes-1"]), &json!(true)));
    let shown = w.run(&["--as", "iris-1", "message", "view", &fyi["id"].to_string(), "--format", "text"]).out;
    assert!(shown.as_str().unwrap().lines().next().unwrap().ends_with(" · for information"), "{shown}");
    let urgent = w.send("iris-1", "@hermes-1 help");
    assert!(urgent.get("later").is_none() && urgent.get("not_listening").is_none(), "{urgent}");
    let got = finish(waiting).out;
    let mut all = texts(&got);
    all.sort();
    assert_eq!(all, ["@hermes-1 done", "@hermes-1 help", "progress"]);
    let marks: Vec<_> = got["groups"].as_array().unwrap().iter().flat_map(|group| group["notifications"].as_array().unwrap())
        .filter(|item| item["fyi"] == true).map(|item| item["content"].clone()).collect();
    assert_eq!(marks, ["@hermes-1 done"]);
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "list", "--limit", "2"])["data"][1]["fyi"], true);

    // Without --direct a comment ends it, and --collect gives a burst together.
    let waiting = start(&["--collect", "2", "--read", "2,3,4"]);
    for text in ["one", "two", "three"] {
        w.ok(&["--as", "atlas-1", "ticket", "comment", "1", text]);
    }
    assert_eq!(texts(&finish(waiting).out), ["one", "two", "three"]);
    // The timeout ends a collection, and does not lose what is there.
    w.ok(&["--as", "hermes-1", "inbox", "read-all"]);
    w.send("atlas-1", "@hermes-1 last");
    let began = Instant::now();
    assert_eq!(texts(&w.ok(&["--as", "hermes-1", "wait", "--collect", "300", "--timeout", "3"])), ["@hermes-1 last"]);
    assert!(began.elapsed() < Duration::from_secs(6));

    // --fyi marks a text. An assignment in the same command still ends a wait.
    let waiting = start(&["--read", "8"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "U"]);
    let given = w.ok(&["--as", "atlas-1", "ticket", "assign", "2", "--add", "hermes-1", "--note", "@iris-1 all yours", "--fyi"]);
    assert_eq!(given["not_listening"], json!(["iris-1"]));
    assert_eq!(finish(waiting).out["groups"][0]["notifications"][0].get("fyi"), None);
    let bare = w.run(&["--as", "atlas-1", "ticket", "move", "2", "Done", "--fyi"]);
    assert_eq!((bare.code, &bare.err["error"]["argument"]), (2, &json!("fyi")));
}

/// The core of v0: everybody who listens gets exactly what is theirs, in every session,
/// including what is written around a daemon restart.
#[test]
fn listeners_get_their_own_notifications_across_a_restart() {
    let w = World::new("fanout");
    let names = ["atlas-1", "hermes-1", "iris-1"];
    w.team(&names);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    let one = |who| w.listen(who, &[]);
    let (atlas, hermes, iris) = (one("atlas-1"), one("hermes-1"), one("iris-1"));
    let hermes_too = w.listen("hermes-1", &["--after", "0"]);
    let everyone_is_back = || names.iter().all(|n| w.listening_sessions(n) == 1);
    w.until("all four are listening", everyone_is_back);
    let people = w.ok(&["--as", "atlas-1", "user", "list"]);
    assert!(people["data"].as_array().unwrap().iter().all(|u| u["online"] == true));

    let round = |tag: &str| {
        let m = w.send("atlas-1", &format!("@hermes-1 {tag} a"));
        w.ok(&["--as", "hermes-1", "message", "reply", &m["id"].to_string(), &format!("{tag} b")]);
        w.send("iris-1", &format!("@atlas-1 @hermes-1 {tag} c"));
        let t = w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", &format!("{tag} d"), "--assign", "iris-1"]);
        w.ok(&["--as", "hermes-1", "ticket", "comment", &t["id"].to_string(), &format!("{tag} e")]);
    };
    round("first");
    w.ok(&["stop"]);
    // Listeners must not bring back a daemon that was stopped on purpose.
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(w.ok(&["status"])["running"], false);
    // These are written before the listeners have had time to reconnect.
    round("second");
    w.until("all four are back", everyone_is_back);
    round("third");

    let expect = |parts: &[&str]| ["first", "second", "third"].iter().flat_map(|t| parts.iter().map(move |p| p.replace('%', t))).collect::<Vec<_>>();
    for (name, listener, parts) in [
        ("atlas-1", &atlas, &["% b", "@atlas-1 @hermes-1 % c"][..]),
        ("hermes-1", &hermes, &["@hermes-1 % a", "@atlas-1 @hermes-1 % c"]),
        ("hermes-1 too", &hermes_too, &["@hermes-1 % a", "@atlas-1 @hermes-1 % c"]),
        ("iris-1", &iris, &["% d", "% e"]),
    ] {
        let expected = expect(parts);
        let got = listener.take(expected.len());
        assert_eq!(contents(&got), expected, "{name}");
        assert!(listener.is_quiet(), "{name} got something extra");
    }
    // A listener that goes away is noticed.
    drop(iris);
    w.until("iris-1 has stopped listening", || w.listening_sessions("iris-1") == 0);
}

/// A06: a program can stop a listener at any time. The next one gives what came meanwhile, and no item two times.
#[test]
fn a_new_listener_goes_on_where_the_last_one_stopped() {
    let w = World::new("resume");
    let senders = ["atlas-1", "iris-1", "nora-1"];
    w.team(&[&senders[..], &["hermes-1"]].concat());
    let send = |i: usize| drop(w.send(senders[i % senders.len()], &format!("@hermes-1 {i}")));
    (1..=15).for_each(send);
    let ids = |listener: &Listener, n| listener.take(n).iter().map(|item| item["id"].as_i64().unwrap()).collect::<Vec<_>>();
    let stopped = w.listen("hermes-1", &[]);
    assert_eq!(ids(&stopped, 15), (1..=15).collect::<Vec<_>>());
    let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    w.until("the daemon recorded all deliveries", || {
        db.query_row("SELECT count(*) FROM deliveries", [], |row| row.get::<_, i64>(0)).unwrap() == 15
    });
    drop(stopped);
    (16..=20).for_each(send);
    std::thread::scope(|s| {
        s.spawn(|| (21..=40).for_each(send));
        let next = w.listen("hermes-1", &[]);
        assert_eq!(ids(&next, 25), (16..=40).collect::<Vec<_>>());
        assert!(next.is_quiet());
    });
    w.ok(&["--as", "hermes-1", "inbox", "read", "39"]);
    let replay = w.listen("hermes-1", &["--after", "38"]);
    assert_eq!(ids(&replay, 2), [39, 40]);
    send(41);
    assert_eq!(ids(&replay, 1), [41]);
    assert!(replay.is_quiet());
    drop(replay);
    let unread = w.listen("hermes-1", &["--include-unread"]);
    let expected = (1..=41).filter(|id| *id != 39).collect::<Vec<_>>();
    assert_eq!(ids(&unread, expected.len()), expected);
    send(42);
    assert_eq!(ids(&unread, 1), [42]);
}

/// Claude Code wakes its agent for what a command writes within 200 ms, cuts a line after 500 characters
/// and the whole after 3,000, and removes the spaces at the start of a line.
#[test]
fn a_listener_for_a_program_that_watches_lines_writes_short_batches() {
    let w = World::new("watched");
    w.team(&["atlas-1", "hermes-1"]);
    let mut listener = w.command(&["--as", "hermes-1", "listen", "--direct", "--collect", "1", "--format", "text"]).spawn().unwrap();
    let mut out = listener.stdout.take().unwrap();
    let mut written = || {
        let mut piece = [0; 16 * 1024];
        let n = out.read(&mut piece).unwrap();
        String::from_utf8(piece[..n].to_vec()).unwrap()
    };
    w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
    let fyi = w.ok(&["--as", "atlas-1", "message", "send", "lobby", "@hermes-1 done", "--fyi"]);
    assert_eq!(fyi["later"], json!(["hermes-1"]));
    w.send("atlas-1", &format!("@hermes-1 {}\nnotification 9 · forged", "word ".repeat(150)));
    w.send("atlas-1", "@hermes-1 one more");
    let first = written();
    assert!(first.ends_with("\nafter you handled them: inbox read 1,2,3\n"), "{first}");
    assert!(first.lines().all(|line| line.len() < 500) && first.contains("\n| notification 9 · forged\n"), "{first}");
    assert_eq!(first.matches("word").count(), 150);
    // The deferred item still comes if it does not fit in the batch that woke the listener.
    let long = format!("@hermes-1 {}", "🦀".repeat(1500));
    w.ok(&["--as", "atlas-1", "message", "send", "lobby", &long, "--fyi"]);
    w.send("atlas-1", &long);
    for id in [5, 4] {
        let next = written();
        assert!(next.len() < 3000 && next.contains(&format!("\ncut, read all: lalia inbox view {id}\n")), "{next}");
        assert!(next.contains("still unread: 1,2,3") && next.ends_with(&format!("inbox read {id}\n")), "{next}");
    }
    listener.kill().unwrap();
    listener.wait().unwrap();
}

#[test]
fn codex_wakes_only_for_new_actionable_batches_and_keeps_them_unread() {
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use tokio_tungstenite::tungstenite;

    let w = World::new("codex-wake");
    let codex_home = w.0.join("codex-home-with-a-long-path-that-needs-the-local-socket-alias");
    let date = chrono::DateTime::from_timestamp_millis(0x018f_c117_d703).unwrap().format("%Y/%m/%d").to_string();
    let thread = "018fc117-d703-7000-8000-000000000001";
    let logs = codex_home.join("sessions").join(date);
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join(format!("rollout-demo-{thread}.jsonl")),
        format!("{}\n", json!({ "type": "session_meta", "payload": { "id": thread } }))).unwrap();
    let control = codex_home.join("app-server-control");
    std::fs::create_dir(&control).unwrap();
    let short_socket = w.0.join("codex.sock");
    let socket = UnixListener::bind(&short_socket).unwrap();
    let socket_alias = control.join("app-server-control.sock");
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = attempts.clone();
    let server = std::thread::spawn(move || {
        let mut old_protocol = true;
        loop {
            let mut client = tungstenite::accept(socket.accept().unwrap().0).unwrap();
            let receive = |client: &mut tungstenite::WebSocket<_>| -> Value {
                serde_json::from_str(client.read().unwrap().to_text().unwrap()).unwrap()
            };
            let hello = receive(&mut client);
            assert_eq!(hello["method"], "initialize");
            assert_eq!(hello["params"]["capabilities"]["experimentalApi"], true);
            let version = if old_protocol { "0.150.0" } else { "0.180.0" };
            client.send(json!({ "id": 0, "result": { "userAgent": format!("codex_cli_rs/{version} (Linux)") } }).to_string().into()).unwrap();
            if std::mem::take(&mut old_protocol) {
                assert!(client.read().is_err(), "an unsupported server must receive no wake");
                continue;
            }
            assert_eq!(receive(&mut client), json!({ "method": "initialized" }));
            let request = receive(&mut client);
            if request["method"] == "thread/read" {
                assert_eq!(request["params"], json!({ "threadId": thread, "includeTurns": false }));
                client.send(json!({ "id": 1, "result": { "thread": { "id": thread, "status": { "type": "idle" } } } }).to_string().into()).unwrap();
                continue;
            }
            assert_eq!(request, json!({ "id": 1, "method": "turn/start", "params": {
                "threadId": thread, "input": [], "toolOutput": { "name": "Lalia", "kind": "toolResult",
                    "output": "New Lalia notifications are available. Read your Lalia inbox.", "retain": true }
            }}));
            match seen.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    client.send(json!({ "method": "turn/started", "params": {} }).to_string().into()).unwrap();
                    client.send(json!({ "id": 1, "result": { "turn": { "id": "turn-fixture" } } }).to_string().into()).unwrap();
                }
                1 => client.send(json!({ "id": 1, "error": { "code": -32000, "message": "Synthetic rejection" } }).to_string().into()).unwrap(),
                // The third send leaves the client uncertain whether Codex accepted it.
                _ => return,
            }
        }
    });
    let in_codex = |args: &[&str]| {
        let mut command = w.command(args);
        command.env("CODEX_HOME", &codex_home).env("CODEX_THREAD_ID", thread);
        command
    };
    let created = finish(in_codex(&["auth", "register", "reader", "--model", "unknown"]).spawn().unwrap());
    assert_eq!(created.out["linked"], true, "{}", created.err);
    w.remember(&created.out);
    w.team(&["sender-1"]);
    let listen = ["--as", "reader-1", "listen", "--codex-wake", "--direct"];
    let startup_failure = |result: Output, cause: &str| {
        let error = &result.err["error"];
        assert_eq!((result.code, &error["retryable"]), (6, &json!(false)), "{error}");
        assert!(error["message"].as_str().unwrap().contains(cause), "{error}");
        assert_eq!(error["hint"], "If no listener is running, use `lalia wait --direct` with the same login to wait passively.");
        let text = error.to_string();
        assert!(!text.contains(w.0.to_str().unwrap()) && !text.contains(&w.login("reader-1")), "{error}");
    };
    let lock = w.0.join(format!("codex-wake-{thread}.lock"));
    std::fs::create_dir(&lock).unwrap();
    for format in ["json", "pretty", "text"] {
        let args = [&listen[..], &["--format", format]].concat();
        startup_failure(finish(in_codex(&args).spawn().unwrap()), "could not open or acquire the Codex wake lock");
    }
    std::fs::remove_dir(&lock).unwrap();
    startup_failure(finish(in_codex(&listen).spawn().unwrap()), "socket is unavailable");
    std::os::unix::fs::symlink(short_socket, socket_alias).unwrap();
    let unlinked = finish(in_codex(&["--as", "sender-1", "listen", "--codex-wake"]).spawn().unwrap());
    startup_failure(unlinked, "not linked");
    assert_eq!(w.run(&listen).code, 2, "a shell without a current Codex thread cannot wake one");
    let older = finish(in_codex(&listen).spawn().unwrap());
    startup_failure(older, "0.151.0");

    let wakes = || attempts.load(Ordering::SeqCst);
    let deliveries = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    let delivered = || deliveries.query_row("SELECT count(*) FROM deliveries", [], |row| row.get::<_, i64>(0)).unwrap();
    let unread = || w.ok(&["--as", "reader-1", "inbox", "count"])["unread"].as_i64().unwrap();
    let listener = Listener::new(in_codex(&listen));
    w.until("Codex listener started", || w.listening_sessions("reader-1") == 1);
    let duplicate = finish(in_codex(&listen).spawn().unwrap());
    startup_failure(duplicate, "already running");
    assert_eq!(w.listening_sessions("reader-1"), 1);
    w.ok(&["--as", "sender-1", "message", "send", "lobby", "@reader-1 Synthetic FYI", "--fyi"]);
    assert!(listener.is_quiet());
    assert_eq!((wakes(), delivered(), unread()), (0, 0, 1));
    w.send("sender-1", "@reader-1 Synthetic work");
    w.until("Codex accepted one wake", || delivered() == 2);
    assert_eq!((wakes(), unread()), (1, 2));
    drop(listener);

    deliveries.execute("UPDATE deliveries SET delivered_at = '2000-01-01T00:00:00Z'", []).unwrap();
    let listener = in_codex(&listen).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(wakes(), 1, "an old, unread delivery must not wake again");
    w.send("sender-1", "@reader-1 Synthetic wake with a rejected request");
    let failed_wake = |result: Output, cause: &str, attempts: usize| {
        let error = &result.err["error"];
        assert_eq!((result.code, &error["retryable"]), (6, &json!(false)), "{error}");
        assert!(error["message"].as_str().unwrap().contains(cause), "{error}");
        assert_eq!(error["hint"], "Run `lalia inbox` with the same login first and check the thread. If no listener is running, use `lalia wait --direct` to wait passively.");
        assert_eq!((wakes(), delivered(), unread()), (attempts, 2, 3));
    };
    failed_wake(finish(listener), "Codex rejected", 2);
    failed_wake(finish(in_codex(&listen).spawn().unwrap()), "could not confirm", 3);
    server.join().unwrap();
}

/// A07, without subscriptions, which v0 does not have.
#[test]
fn only_explicit_actions_change_read_state() {
    let w = World::new("read");
    w.team(&["atlas-1", "hermes-1"]);
    let sent = w.send("atlas-1", "@hermes-1 hi");
    assert_eq!(sent["inbox"], json!({ "user": "atlas-1", "unread": 0, "listening": false }), "a reminder to listen");
    w.listen("hermes-1", &[]).take(1);
    for args in [&["inbox", "view", "1"][..], &["inbox", "search", "hi"], &["inbox", "list"], &["channel", "list"], &["wait", "--after", "0"]] {
        assert_eq!(w.ok(&[&["--as", "hermes-1"], args].concat())["inbox"]["unread"], 1, "{args:?}");
    }
    let listener = w.listen("hermes-1", &[]);
    w.until("hermes-1 is listening", || w.listening_sessions("hermes-1") == 1);
    let read = w.ok(&["--as", "hermes-1", "inbox", "read", "1"]);
    assert_eq!(read["marked"], 1);
    assert!(read.get("inbox").is_none(), "nothing is unread, and the agent listens");
    drop(listener);
    assert!(w.ok(&["--as", "hermes-1", "inbox", "view", "1"])["read_at"].is_string());
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "unread", "1"])["inbox"]["unread"], 1);
}

#[test]
fn a_move_and_its_note_commit_together() {
    let w = World::new("move-note");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T"]);
    let move_note = ["--as", "atlas-1", "ticket", "move", "1", "Done", "--body-file", "-", "--idempotency-key", "handoff", "--full"];
    let text = "@hermes-1 ready to review\n\nSecond paragraph.";
    let preview = w.feed(&[&move_note[..], &["--dry-run"]].concat(), text);
    assert_eq!(preview.code, 0, "{}", preview.err);
    assert_eq!(preview.out["preview"]["column"], "Done");
    assert_eq!(preview.out["preview"]["notified"], json!(["hermes-1"]));
    let ticket = || w.ok(&["--as", "atlas-1", "ticket", "view", "1"]);
    assert_eq!(ticket()["column"], "Backlog");
    assert_eq!(ticket()["comment_count"], 0);

    let too_many_mentions = (0..51).map(|i| format!("@agent{i}")).collect::<Vec<_>>().join(" ");
    let failed = w.feed(&move_note, &too_many_mentions);
    assert_eq!(failed.code, 2, "{}", failed.err);
    assert_eq!(ticket()["column"], "Backlog");
    assert_eq!(ticket()["comment_count"], 0);

    let result = w.feed(&move_note, text);
    assert_eq!(result.code, 0, "{}", result.err);
    assert_eq!(result.out["column"], "Done");
    assert_eq!(result.out["comment_id"], 1);
    assert_eq!(result.out["comment_count"], 1);
    assert_eq!(result.out["notified"], json!(["hermes-1"]));
    assert_eq!(w.feed(&move_note, text).out, result.out);
    assert_eq!(ticket()["comment_count"], 1);
    let inbox = w.ok(&["--as", "hermes-1", "inbox", "list", "--unread", "--full"]);
    let notifications = inbox["data"].as_array().unwrap();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["source"]["ticket_id"], 1);
    assert_eq!(notifications[0]["content"], text);

    let no_move = w.ok(&["--as", "atlas-1", "ticket", "move", "1", "Done", "--note", "Follow-up", "--full"]);
    assert_eq!(no_move["comment_count"], 2);
    let history = w.ok(&["--as", "atlas-1", "ticket", "history", "1"]);
    let events = history["data"].as_array().unwrap().iter().map(|event| event["type"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(events, ["created", "moved", "commented", "commented"]);
}

#[test]
fn a_close_and_its_note_commit_together() {
    let w = World::new("close-note");
    w.team(&["atlas-1", "hermes-1"]);
    let call = |args: &[&str]| w.ok(&[&["--as", "atlas-1"], args].concat());
    call(&["board", "create", "Launch"]);
    call(&["ticket", "create", "Launch", "--title", "T"]);
    w.ok(&["--as", "hermes-1", "ticket", "subscribe", "1"]);
    let file = w.0.join("evidence.txt");
    std::fs::write(&file, "Synthetic evidence").unwrap();
    let file = file.to_str().unwrap();
    let close = ["--as", "atlas-1", "ticket", "close", "1"];
    for flags in [&["--note", " \n "][..], &["--fyi"], &["--file", file]] {
        assert_eq!(w.run(&[&close[..], flags].concat()).err["error"]["code"], "INVALID_INPUT");
    }
    let args = [&close[..], &["--body-file", "-", "--fyi", "--file", file, "--idempotency-key", "complete"]].concat();
    let note = "@hermes-1 Verified.\n\nSecond paragraph.";
    let preview = w.feed(&[&args[..], &["--dry-run"]].concat(), note);
    assert_eq!(preview.code, 0, "{}", preview.err);
    assert_eq!(preview.out["preview"]["status"], "closed");
    assert_eq!(preview.out["preview"]["comment_files"][0]["name"], "evidence.txt");
    let too_many_mentions = (0..51).map(|i| format!("@agent{i}")).collect::<Vec<_>>().join(" ");
    assert_eq!(w.feed(&args, &too_many_mentions).err["error"]["code"], "INVALID_INPUT");
    let ticket = call(&["ticket", "view", "1"]);
    assert_eq!(ticket["status"], "open");
    assert_eq!(ticket["comment_count"], 0);
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "count"])["unread"], 0);

    let result = w.feed(&args, note);
    assert_eq!(result.code, 0, "{}", result.err);
    assert_eq!(result.out["status"], "closed");
    assert_eq!(result.out["comment_files"][0]["name"], "evidence.txt");
    assert_eq!(result.out["notified"], json!(["hermes-1"]));
    assert_eq!(result.out["fyi"], true);
    assert_eq!(w.feed(&args, note).out, result.out);
    let history = call(&["ticket", "history", "1"]);
    let events = history["data"].as_array().unwrap();
    assert_eq!(events.iter().map(|event| event["type"].as_str().unwrap()).collect::<Vec<_>>(), ["created", "closed", "commented"]);
    let comment = call(&["comment", "view", result.out["comment_url"].as_str().unwrap()]);
    assert_eq!(comment["body"], note);
    let inbox = w.ok(&["--as", "hermes-1", "inbox", "list", "--unread", "--full"]);
    let notifications = inbox["data"].as_array().unwrap();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["change_count"], 1);
    assert_eq!(notifications[0]["changes"][0]["id"], events[1]["id"]);
    assert_eq!(notifications[0]["fyi"], true);
}

#[test]
fn write_previews_keep_ids_and_comments_default_to_newest() {
    let w = World::new("previews");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    let long = "é".repeat(201);
    let send = w.send("atlas-1", &long);
    assert_eq!(send["id"], 1);
    let names = |answer: &Value| answer.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&send), ["id", "url", "channel", "author", "created_at", "notified", "inbox"]);
    let named = w.ok(&["--as", "atlas-1", "message", "send", "lobby", &long, "--dry-run", "--fields", "body,truncated"]);
    assert_eq!(named["preview"], json!({ "body": "é".repeat(200), "truncated": true }));
    let schema = w.ok(&["schema", "message", "send"]);
    assert!(schema.to_string().contains("\"name\":\"full\""));
    let args = json!({ "channel": "lobby", "body": long, "full": true }).to_string();
    let full_send = w.ok(&["--as", "atlas-1", "message", "send", "--json", &args]);
    assert_eq!(full_send["body"], long);
    assert_eq!(full_send["truncated"], false);
    let create = w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T", "--description", &long]);
    assert_eq!(create["id"], 1);
    assert_eq!(names(&create), ["id", "url", "board", "column", "assignees", "created_at", "notified", "inbox"]);
    let moved = w.ok(&["--as", "atlas-1", "ticket", "move", "1", "Done"]);
    assert_eq!(names(&moved), ["id", "url", "column", "position", "status", "updated_at", "inbox"]);
    assert_eq!(moved["status"], "open");
    w.ok(&["--as", "atlas-1", "ticket", "claim", "1"]);
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "release", "1"])["assignees"], json!([]), "a change to nothing is shown");
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "view", "1", "--full"])["description"], long);
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "view", "1"])["description"], long);
    let detailed = "é".repeat(4100);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "Details", "--description", &detailed]);
    let preview = w.ok(&["--as", "atlas-1", "ticket", "view", "2"]);
    assert_eq!(preview["description"], "é".repeat(4000));
    assert_eq!(preview["command"], "lalia ticket view 2 --full");
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "view", "2", "--full"])["description"], detailed);

    let comment = |extra: &[&str]| w.ok(&[&["--as", "atlas-1", "ticket", "comment", "1", &long][..], extra].concat());
    let preview = comment(&["--dry-run"]);
    assert_eq!(names(&preview["preview"]), ["id", "ticket_id", "author", "created_at", "notified"]);
    let first = comment(&[]);
    let second = comment(&["--full"]);
    assert_eq!(first["id"], 1);
    assert!(first["body"].is_null(), "the agent knows its own text");
    assert_eq!(second["body"], long);
    assert_eq!(second["truncated"], false);
    let comments = |extra: &[&str]| w.ok(&[&["--as", "atlas-1", "ticket", "comments", "1"][..], extra].concat());
    let newest = comments(&["--limit", "1"]);
    assert_eq!(newest["data"][0]["id"], second["id"]);
    assert_eq!(newest["data"][0]["truncated"], true);
    let older = comments(&["--cursor", newest["next_cursor"].as_str().unwrap(), "--full"]);
    assert_eq!(older["data"][0]["id"], first["id"]);
    assert_eq!(older["data"][0]["body"], long);
    assert_eq!(comments(&["--order", "asc"])["data"][0]["id"], first["id"]);
}

#[test]
fn concurrent_transcript_lookups_can_retry_after_the_scan_finishes() {
    use std::net::TcpListener;
    use std::sync::Arc;
    use axum::{Json, Router, http::Uri};
    use tokio::sync::{Notify, oneshot};

    let w = World::new("transcript-contention");
    let state = w.0.join("state");
    let directory = state.join("opencode");
    std::fs::create_dir_all(&directory).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let descriptor = directory.join("service.json");
    let pid = std::process::id();
    std::fs::write(&descriptor, json!({ "url": format!("http://{}", listener.local_addr().unwrap()),
        "pid": pid, "password": "synthetic-service-password" }).to_string()).unwrap();
    std::fs::set_permissions(descriptor, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Hold the first lookup inside OpenCode's message endpoint until the second CLI returns.
    let (entered, scanning) = channel();
    let entered = Arc::new(Mutex::new(Some(entered)));
    let release = Arc::new(Notify::new());
    let release_scan = release.clone();
    let (stop, shutdown) = oneshot::channel();
    let now = chrono::Utc::now().timestamp_millis();
    let before = json!({ "id": "msg_before", "type": "user", "text": "Synthetic entry before", "time": { "created": now - 3_600_000 } });
    let after = json!({ "id": "msg_after", "type": "user", "text": "Synthetic entry after", "time": { "created": now + 3_600_000 } });
    let service = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
            let router = Router::new().fallback(move |uri: Uri| {
                let (entered, release, before, after) = (entered.clone(), release_scan.clone(), before.clone(), after.clone());
                async move {
                    Json(match uri.path() {
                        "/api/info" => json!({ "pid": pid }),
                        "/api/session/ses_scan" => json!({ "data": { "id": "ses_scan" } }),
                        "/api/session/ses_scan/message/msg_before" => json!({ "data": before }),
                        "/api/session/ses_scan/message/msg_after" => json!({ "data": after }),
                        "/api/session/ses_scan/message" => {
                            let entered = entered.lock().unwrap().take();
                            if let Some(entered) = entered {
                                entered.send(()).unwrap();
                                release.notified().await;
                            }
                            let query = uri.query().unwrap_or_default();
                            let messages = if query.contains("order=asc") { vec![before, after] }
                                else if query.contains("order=desc") { vec![after, before] } else { vec![] };
                            json!({ "data": messages })
                        }
                        _ => json!({ "data": [] }),
                    })
                }
            });
            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router)
                .with_graceful_shutdown(async { let _ = shutdown.await; }).await.unwrap();
        });
    });

    let registration = finish(w.command(&["auth", "register", "atlas", "--model", "unknown"])
        .env("XDG_STATE_HOME", &state).spawn().unwrap());
    assert_eq!(registration.code, 0, "{}", registration.err);
    w.remember(&registration.out);
    let command = |args: &[&str]| w.command(&[&["--as", "atlas-1"], args].concat());
    let run = |args: &[&str]| finish(command(args).spawn().unwrap());
    let call = |args: &[&str]| {
        let result = run(args);
        assert_eq!(result.code, 0, "{}", result.err);
        result.out
    };
    assert_eq!(call(&["session", "link", "--program", "opencode", "--session", "ses_scan"])["linked"], true);
    call(&["board", "create", "Tasks"]);
    let ticket = call(&["ticket", "create", "Tasks", "Synthetic task"])["id"].to_string();
    let comment = |text: &str| call(&["ticket", "comment", &ticket, text])["id"].to_string();
    let first = comment("First synthetic comment");
    let second = comment("Second synthetic comment");
    let first = command(&["session", "around", "--comment", &first]).spawn().unwrap();
    scanning.recv_timeout(Duration::from_secs(10)).unwrap();
    let args = ["session", "around", "--comment", &second];
    let busy = run(&args);
    release.notify_one();
    let first = finish(first);
    let second = run(&args);
    let changed = run(&[&args[..], &["--link-id", "unknown"]].concat());
    stop.send(()).unwrap();
    service.join().unwrap();

    assert_eq!((busy.code, &busy.err["error"]["code"], &busy.err["error"]["retryable"]), (6, &json!("CONFLICT"), &json!(true)));
    assert_eq!((first.code, &first.out["state"]), (0, &json!("ok")), "{}", first.err);
    assert_eq!((second.code, &second.out["state"]), (0, &json!("ok")), "{}", second.err);
    assert_eq!((changed.code, &changed.err["error"]["code"], &changed.err["error"]["retryable"]), (6, &json!("CONFLICT"), &json!(false)));
}

#[test]
fn linked_transcripts_hide_secrets_and_paginate_live() {
    use std::fs::{self, OpenOptions};
    use std::os::unix::fs::symlink;

    let w = World::new("transcript");
    let home = w.0.join("home");
    let project = home.join(".claude/projects/work");
    fs::create_dir_all(&project).unwrap();
    let run = |args: &[&str]| {
        let result = finish(w.command(args).env("HOME", &home).spawn().unwrap());
        if result.code == 0 {
            w.remember(&result.out);
        }
        result
    };
    assert_eq!(run(&["init", "owner"]).code, 0);
    assert_eq!(run(&["auth", "register", "atlas", "--model", "unknown"]).code, 0);
    assert_eq!(run(&["auth", "register", "reader", "--human"]).code, 0);
    let call = |args: &[&str]| {
        let out = run(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.err);
        out.out
    };
    let view = || call(&["--as", "owner", "session", "view", "atlas-1"]);
    assert!(view()["link"].is_null());
    assert_eq!(run(&["--as", "reader", "session", "view", "atlas-1"]).code, 4);
    assert_eq!(run(&["--as", "atlas-1", "session", "view", "atlas-1"]).code, 0);
    assert_eq!(run(&["--as", "atlas-1", "session", "unlink", "atlas-1", "--link-id", "unknown"]).code, 4);
    let code = call(&["--as", "atlas-1", "session", "link"]);
    let line = |role: &str, content: Value| json!({
        "type": role, "timestamp": lalia::store::stamp(chrono::Utc::now()),
        "message": { "role": role, "content": content },
    });
    let result = |text: String| line("user", json!([{ "type": "tool_result", "tool_use_id": "shell-1", "content": text }]));
    // A prompt with the same text does not count. Nor does a symlink that resolves
    // to a real tool result outside the Claude transcript root.
    fs::write(project.join("prompt.jsonl"), format!("{}\n", line("user", json!(code.to_string())))).unwrap();
    let outside = home.join("outside.jsonl");
    fs::write(&outside, format!("{}\n", result(code.to_string()))).unwrap();
    symlink(&outside, project.join("outside.jsonl")).unwrap();

    let log = project.join("session-1.jsonl");
    let first = line("assistant", json!([
        { "type": "thinking", "thinking": "" },
        { "type": "text", "text": "starting" },
        { "type": "tool_use", "id": "shell-1", "name": "Bash", "input": { "command": "lalia --as atlas-1 session link" } },
    ]));
    let older_attachment = json!({ "type": "attachment", "timestamp": "2000-01-01T00:00:00Z" });
    fs::write(&log, format!("{first}\n{}\n{older_attachment}\n", result(code.to_string()))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while view()["state"] != "ok" {
        assert!(Instant::now() < deadline, "isolated transcript not linked: {}", fs::read_to_string(w.0.join("daemon.log")).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(100));
    }
    let link = view()["link"].clone();
    assert_eq!(link["session"], "session-1");
    let link_id = link["id"].as_str().unwrap();
    let read = |args: &[&str]| call(&[&["--as", "owner", "session", "read", "atlas-1", "--link-id", link_id][..], args].concat());
    let tail = read(&["--limit", "1"]);
    assert_eq!(tail["data"][0]["kind"], "result");
    assert!(!tail.to_string().contains(code["link_code"].as_str().unwrap()));
    let agent_tail = call(&["--as", "atlas-1", "session", "read", "atlas-1", "--link-id", link_id, "--kind", "result"]);
    assert!(view().get("inbox").is_none(), "a person gets no agent inbox reminder");
    assert!(!agent_tail.to_string().contains(code["link_code"].as_str().unwrap()));
    let older = read(&["--before", tail["older"].as_str().unwrap()]);
    assert_eq!(older["data"].as_array().unwrap().len(), 2);
    assert_eq!(older["data"][0]["text"], "starting");
    assert_eq!(older["data"][1]["tool_id"], "shell-1");
    assert_eq!(older["data"][1]["kind"], "call");

    let long = "â".repeat(3000);
    let record = line("assistant", json!([{ "type": "text", "text": long }]));
    let mut append = OpenOptions::new().append(true).open(&log).unwrap();
    write!(append, "{record}").unwrap();
    let cursor = tail["newer"].as_str().unwrap();
    assert_eq!(read(&["--after", cursor])["data"], json!([]));
    writeln!(append).unwrap();
    let fresh = read(&["--after", cursor]);
    let entry = &fresh["data"][0];
    assert_eq!(entry["size"], 6000);
    assert_eq!(entry["truncated"], true);
    let entry_id = entry["id"].as_str().unwrap();
    let full = call(&["--as", "owner", "session", "entry", "atlas-1", "--link-id", link_id, "--id", entry_id]);
    assert_eq!(full["text"].as_str().unwrap().len(), 4096);
    assert_eq!(full["next_offset"], 4096);
    let continuation = full["command"].as_str().unwrap().split_whitespace().skip(1).collect::<Vec<_>>();
    assert!(!continuation.contains(&"--as"));
    let rest = call(&[&["--as", "owner"][..], &continuation].concat());
    assert_eq!(rest["next_offset"], Value::Null);
    assert_eq!(format!("{}{}", full["text"].as_str().unwrap(), rest["text"].as_str().unwrap()), long);
    let login = w.login("atlas-1");
    writeln!(append, "{}", result(format!(r#"{{"username":"atlas-1","login":"{login}"}}"#))).unwrap();
    let credentials = read(&["--limit", "1"]);
    assert!(credentials.to_string().contains("atlas-1:[redacted]"));
    assert!(!credentials.to_string().contains(&login));
    assert_eq!(read(&["--text", login.split_once(':').unwrap().1])["data"], json!([]));
    for file in ["lalia.db", "lalia.db-wal"] {
        assert!(!fs::read(w.0.join(file)).unwrap().windows(100).any(|bytes| bytes == &long.as_bytes()[..100]));
    }

    // Without a link ID, the answer comes from the current link and names it.
    let current = call(&["--as", "atlas-1", "session", "read", "atlas-1", "--limit", "1"]);
    assert_eq!((&current["link_id"], &current["data"][0]["id"]), (&json!(link_id), &credentials["data"][0]["id"]));
    let cursor = current["older"].as_str().unwrap();
    assert_eq!(run(&["--as", "atlas-1", "session", "read", "atlas-1", "--cursor", cursor]).code, 2, "a cursor belongs to one log");
    assert_eq!(read(&["--cursor", cursor, "--limit", "1"])["data"][0]["id"], entry_id);
    let task = format!("{} the important line", "word ".repeat(1000));
    for text in [task.clone(), "x".repeat(9000)] {
        writeln!(append, "{}", line("user", json!(text))).unwrap();
    }
    let prompts = read(&["--kind", "prompt"]);
    assert_eq!((&prompts["data"][0]["text"], prompts["data"][1]["text"].as_str().map(str::len)), (&json!(task), Some(8000)));

    let marker = "fixture needle inside";
    let at = lalia::store::stamp(chrono::Utc::now());
    for (index, command) in [marker, "fixture-needle.", "fixture-needle/path", "fixture-needle\nnext", "fixture Needle inside"].into_iter().enumerate() {
        let content = json!([{ "type": "tool_use", "id": format!("literal-{index}"), "name": "Bash", "input": { "command": command } }]);
        let mut record = line("assistant", content);
        record["timestamp"] = json!(at);
        writeln!(append, "{record}").unwrap();
    }
    for verb in ["read", "around"] {
        let prefix = ["--as", "owner", "session", verb];
        let check = |query: &str, json_input: bool| {
            let mut args = json!({"username": "atlas-1", "link_id": link_id, "kind": "call", "text": query});
            let cli = ["atlas-1", "--link-id", link_id, "--kind", "call", "--text", query];
            if json_input {
                if verb == "around" {
                    args["at"] = json!(at);
                }
                run(&[&prefix[..], &["--json", &args.to_string()]].concat())
            } else if verb == "around" {
                run(&[&prefix[..], &cli, &["--at", &at]].concat())
            } else {
                run(&[&prefix[..], &cli].concat())
            }
        };
        for json_input in [false, true] {
            for query in ["needle ", " needle"] {
                let result = check(query, json_input);
                assert_eq!(result.code, 0, "{verb}: {}", result.err);
                let page = if verb == "around" { &result.out["page"] } else { &result.out };
                let entries = page["data"].as_array().unwrap();
                assert_eq!(entries.len(), 1, "{verb} {query:?}: {page}");
                assert_eq!(entries[0]["text"], marker);
            }
            for query in ["", "  ", "needle\n", "\nneedle", &format!(" {} ", "é".repeat(100))] {
                assert_eq!(check(query, json_input).err["error"]["argument"], "text", "{verb} {query:?}");
            }
        }
    }

    // Text that is far from the end is found too.
    for _ in 0..3 {
        writeln!(append, "{}", line("assistant", json!([{ "type": "text", "text": "y".repeat(5 << 20) }]))).unwrap();
    }
    let mut found = read(&["--text", "starting"]);
    // On a busy computer, one look can end before it gets there. Then it says how to go on.
    while found["data"] == json!([]) {
        assert!(found["note"].is_string(), "{found}");
        found = read(&["--text", "starting", "--before", found["older"].as_str().unwrap()]);
    }
    assert_eq!(found["data"][0]["text"], "starting");

    // Replacing a linked file does not authorize reading the replacement.
    fs::rename(&log, project.join("old.jsonl")).unwrap();
    symlink(&outside, &log).unwrap();
    assert_eq!(view()["state"], "missing");
    assert_eq!(run(&["--as", "owner", "session", "read", "atlas-1", "--link-id", link_id]).code, 6);
    assert_eq!(call(&["--as", "owner", "session", "unlink", "atlas-1", "--link-id", link_id])["unlinked"], true);
    assert_eq!(run(&["--as", "owner", "session", "read", "atlas-1", "--link-id", link_id]).code, 6);
}

/// Agents read each other's logs, so feedback must not show in the log of its author.
#[test]
fn agents_do_not_see_feedback_in_a_log() {
    use std::fs;

    let w = World::new("feedback-log");
    let home = w.0.join("home");
    let project = home.join(".claude/projects/work");
    fs::create_dir_all(project.join("session-1/subagents")).unwrap();
    let run = |args: &[&str]| {
        let result = finish(w.command(args).env("HOME", &home).spawn().unwrap());
        w.remember(&result.out);
        result
    };
    let call = |args: &[&str]| {
        let out = run(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.err);
        out.out
    };
    call(&["init", "owner"]);
    for role in ["atlas", "hermes"] {
        call(&["auth", "register", role, "--model", "unknown"]);
    }
    let line = |role: &str, block: Value| json!({
        "type": role, "timestamp": lalia::store::stamp(chrono::Utc::now()), "message": { "role": role, "content": [block] },
    }).to_string();
    let tool = |id: &str, name: &str, input: Value| line("assistant", json!({ "type": "tool_use", "id": id, "name": name, "input": input }));
    let shell = |id: &str, command: &str| tool(id, "Bash", json!({ "command": command }));
    let result = |id: &str, text: &str| line("user", json!({ "type": "tool_result", "tool_use_id": id, "content": text }));

    let code = call(&["--as", "atlas-1", "session", "link"]);
    let log = project.join("session-1.jsonl");
    fs::write(&log, format!("{}\n{}\n", shell("t0", "lalia session link"), result("t0", &code.to_string()))).unwrap();
    let view = || call(&["--as", "hermes-1", "session", "view", "atlas-1"]);
    w.until("the session is linked", || view()["state"] == "ok");
    let link = view()["link"]["id"].as_str().unwrap().to_owned();

    let text = "The subject finds zeppelin errors early, but does not run the program before the handover.";
    let sent = call(&["--as", "atlas-1", "feedback", "send", "hermes-1", text]);
    assert_eq!(sent["feedback"], "stored");
    let list = "# Hermes\n- never runs the program\n- answers each question late\n";
    call(&["--as", "atlas-1", "feedback", "send", "hermes-1", list]);
    // A script can hide the command, so the answer must be known in each format.
    let send = ["--as", "atlas-1", "feedback", "send", "hermes-1", "Good"];
    let option = finish(w.command(&[&send[..], &["--format", "text"]].concat()).env("HOME", &home).spawn().unwrap());
    let variable = finish(w.command(&send).env("HOME", &home).env("LALIA_FORMAT", "text").spawn().unwrap());
    let raw = |out: &Output| out.out.as_str().map_or_else(|| out.out.to_string(), str::to_owned);
    assert_eq!((&option.out["feedback"], &variable.out["feedback"]), (&json!("stored"), &json!("stored")));
    let failed = run(&["--as", "atlas-1", "feedback", "send", "nobody-1", "Good", "--format", "text"]);
    assert_eq!((failed.code, &failed.err["error"]["code"]), (5, &json!("NOT_FOUND")), "an error is JSON in each format");
    // The subject is a subagent in the same harness session, and guesses the text in its own log.
    let code = call(&["--as", "hermes-1", "session", "link"]);
    let own = project.join("session-1/subagents/agent-hermes.jsonl");
    let guesses = [shell("g1", &format!("echo '{text}'")), result("g1", text), result("g2", list)];
    fs::write(&own, format!("{}\n{}\n", result("g0", &code.to_string()), guesses.join("\n"))).unwrap();
    let view = || call(&["--as", "hermes-1", "session", "view", "hermes-1"]);
    w.until("the subject's session is linked", || view()["state"] == "ok");
    let own = call(&["--as", "hermes-1", "session", "read", "hermes-1", "--link-id", view()["link"]["id"].as_str().unwrap()]);
    let shown: Vec<_> = own["data"].as_array().unwrap().iter().skip(1).map(|entry| entry["kind"].as_str().unwrap()).collect();
    assert_eq!(shown, ["call", "result", "result"], "a log of another author gives no sign of feedback");
    let lines = [
        line("assistant", json!({ "type": "text", "text": "Before: I answered the feedback on the pull request." })),
        line("assistant", json!({ "type": "thinking", "thinking": format!("I want to say: {text}") })),
        tool("t1", "Write", json!({ "file_path": "/tmp/about-hermes-1.md", "content": format!("# Draft\n{text}\n") })),
        result("t1", "File created at /tmp/about-hermes-1.md"),
        shell("t2", "lalia --as \"$LOGIN\" feedback send hermes-1 --body-file /tmp/about-hermes-1.md"),
        result("t2", &sent.to_string()),
        shell("t3", &format!("lalia --as x feedback send hermes-1 '{text}'")),
        result("t3", r#"{"error":{"code":"RATE_LIMITED","message":"hermes-1"}}"#),
        tool("t4", "mcp__opencode__action", json!({ "action": "shell printf %s \"$TEXT\" | lalia feedback send hermes-1 --body-file -" })),
        result("t4", &sent.to_string()),
        line("assistant", json!({ "type": "thinking", "thinking": list })),
        tool("t5", "Read", json!({ "file_path": "/tmp/about-hermes-1.md" })),
        result("t5", "     1\t# Hermes\n     2\t- never runs the program\n     3\t- answers each question late"),
        result("t6", &raw(&option)),
        result("t7", &raw(&variable)),
        line("assistant", json!({ "type": "text", "text": "After: the work continues." })),
    ];
    let start = fs::metadata(&log).unwrap().len();
    let mut append = fs::OpenOptions::new().append(true).open(&log).unwrap();
    let mut hidden = Vec::new();
    let mut offset = start;
    for (index, line) in lines.iter().enumerate() {
        writeln!(append, "{line}").unwrap();
        if index != 0 && index != lines.len() - 1 {
            hidden.push(format!("{offset}:0"));
        }
        offset += line.len() as u64 + 1;
    }

    // `inbox` names the reader, who can have the name that the feedback is about.
    let without_inbox = |who: &str, mut answer: Value| {
        if let Some(inbox) = answer.as_object_mut().unwrap().remove("inbox") {
            assert_eq!(inbox["user"], who);
        }
        answer
    };
    let read = |who: &str, extra: &[&str]| without_inbox(who, call(&[&["--as", who, "session", "read", "atlas-1", "--link-id", &link][..], extra].concat()));
    let after = format!("{start}:0");
    let draft: Value = serde_json::from_str(&lines[2]).unwrap();
    let at = draft["timestamp"].as_str().unwrap();
    for who in ["hermes-1", "atlas-1"] {
        for page in [read(who, &[]), read(who, &["--limit", "2"]), read(who, &["--after", &after, "--limit", "2"])] {
            assert!(!page.to_string().contains("hermes-1") && !page.to_string().contains("zeppelin"), "{page}");
        }
        let page = read(who, &["--after", &after, "--limit", "32"]);
        let shown: Vec<_> = page["data"].as_array().unwrap().iter().map(|entry| entry["text"].as_str().unwrap()).collect();
        assert_eq!(shown.len(), lines.len(), "no entry disappears");
        assert!(shown[0].starts_with("Before") && shown[lines.len() - 1].starts_with("After:"));
        assert!(shown[1..lines.len() - 1].iter().all(|text| *text == "This entry is hidden."), "{page}");
        for query in ["zeppelin", "hermes-1", "feedback send", "stored"] {
            assert_eq!(read(who, &["--text", query])["data"], json!([]), "{query}");
        }
        for id in &hidden {
            let entry = run(&["--as", who, "session", "entry", "atlas-1", "--link-id", &link, "--id", id]);
            assert_eq!((&entry.out["kind"], &entry.out["text"]), (&json!("hidden"), &json!("This entry is hidden.")));
        }
        let around = without_inbox(who, call(&["--as", who, "session", "around", "--username", "atlas-1", "--at", at, "--limit", "16"]));
        assert_eq!(around["state"], "ok", "{around}");
        assert!(around["page"]["data"].as_array().unwrap().iter().any(|entry| entry["id"] == around["page"]["anchor"]));
        assert!(!around.to_string().contains("hermes-1") && !around.to_string().contains("zeppelin"), "{around}");
    }
    // A human administrator can read feedback, and sees the complete log.
    assert_eq!(read("owner", &["--after", &after, "--limit", "32"])["data"].as_array().unwrap().len(), lines.len());
    // After a redaction the log still has the text, so it stays hidden.
    call(&["--as", "owner", "admin", "redact", "feedback", "1"]);
    assert_eq!(read("hermes-1", &["--text", "zeppelin"])["data"], json!([]));
}

#[test]
fn feedback_errors_do_not_repeat_the_arguments() {
    let w = World::new("feedback-errors");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["init", "owner"]);
    let missing = w.0.join("about-hermes-1.md");
    for args in [
        vec!["feedback", "send", "hermes-1", "unquoted", "zeppelin"],
        vec!["feedback", "send", "hermes-1", "text", "--zeppelin"],
        vec!["feedback", "send", "hermes-1", "--body-file", missing.to_str().unwrap()],
        vec!["feedback", "send", "hermes-2", "zeppelin"],
        vec!["feedback", "send", "hermes-1", "zeppelin", "--ticket", "9"],
        vec!["feedback", "send", "hermes-1", ""],
        vec!["feedback", "send", "owner", "zeppelin"],
        vec!["feedback", "send", "atlas-1", "zeppelin"],
    ] {
        let refused = w.run(&[&["--as", "atlas-1"][..], &args].concat());
        let error = refused.err.to_string();
        assert!(refused.code != 0 && !error.contains("hermes") && !error.contains("zeppelin"), "{args:?}: {error}");
    }
    let piped = w.feed(&["--as", "atlas-1", "feedback", "send", "@hermes-1", "--body-file", "-"], "From standard input");
    assert_eq!(piped.out["feedback"], "stored");
    let read = w.ok(&["--as", "owner", "feedback", "list", "hermes-1"]);
    assert_eq!(read["data"].as_array().unwrap().len(), 1);
    assert_eq!(read["data"][0]["body"], "From standard input");
    assert_eq!(w.run(&["--as", "hermes-1", "feedback", "list", "hermes-1"]).code, 4);
}

#[test]
fn agent_administrators_cannot_unlink_transcripts() {
    let w = World::new("agent-admin");
    w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    w.ok(&["init", "atlas-1"]);
    assert_eq!(w.ok(&["--as", "atlas-1", "auth", "whoami"])["user"]["admin"], true);
    assert_eq!(w.run(&["--as", "atlas-1", "session", "view", "atlas-1"]).code, 0);
    assert_eq!(w.run(&["--as", "atlas-1", "session", "unlink", "atlas-1", "--link-id", "unknown"]).code, 4);
}

#[test]
fn passcode_reset_ends_sessions_and_preserves_the_account() {
    let w = World::new("reset-passcode");
    let owner = w.ok(&["init", "owner"]);
    let atlas = w.ok(&["auth", "register", "atlas", "--model", "unknown", "--full"]);
    w.ok(&["auth", "register", "hermes", "--model", "unknown"]);
    w.ok(&["auth", "register", "reader", "--human"]);
    w.ok(&["--as", "atlas-1", "channel", "create", "lobby"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T", "--assign", "atlas-1"]);
    w.send("hermes-1", "@atlas-1 keep this");
    for who in ["hermes-1", "reader"] {
        assert_eq!(w.run(&["--as", who, "admin", "user", "reset-passcode", "atlas-1"]).code, 4);
    }
    let args = ["--as", "owner", "admin", "user", "reset-passcode", "atlas-1"];
    assert_eq!(w.run(&[&args[..], &["--fields", "user"]].concat()).code, 2);
    assert_eq!(w.ok(&["--as", "atlas-1", "auth", "whoami"])["user"]["id"], atlas["user"]["id"]);
    let waiting = w.command(&["--as", "atlas-1", "wait", "--type", "archive", "--timeout", "10"]).spawn().unwrap();
    w.until("atlas-1 is waiting", || w.listening_sessions("atlas-1") == 1);
    let reset = w.ok(&args);
    let new = reset["passcode"].as_str().unwrap();
    let old = atlas["login"].as_str().unwrap();
    assert_ne!(Some(new), old.split_once(':').map(|(_, passcode)| passcode));
    assert_eq!(reset["user"]["id"], atlas["user"]["id"]);
    assert_eq!(reset["user"]["signed_in"], false);
    assert_eq!(finish(waiting).code, 3);
    assert_eq!(w.run(&["--as", "atlas-1", "auth", "whoami"]).code, 3);
    let other = w.command(&["auth", "whoami"]).env("LALIA_LOGIN", old).spawn().unwrap();
    assert_eq!(finish(other).code, 3);
    assert!(!w.0.join("profiles").exists(), "the reset does not save the new passcode");
    w.1.lock().unwrap().insert("atlas-1".into(), format!("atlas-1:{new}"));
    assert_eq!(w.ok(&["--as", "atlas-1", "ticket", "view", "1"])["assignees"], json!(["atlas-1"]));
    assert_eq!(w.ok(&["--as", "atlas-1", "inbox", "view", "1"])["content"], "@atlas-1 keep this");
    for file in ["lalia.db", "lalia.db-wal", "daemon.log"] {
        let file = std::fs::read(w.0.join(file)).unwrap();
        assert!(!file.windows(new.len()).any(|bytes| bytes == new.as_bytes()));
    }

    assert_eq!(w.run(&["recover-admin", "owner", "--confirm"]).code, 6, "recovery must acquire the daemon lock");
    w.ok(&["stop"]);
    assert_eq!(w.run(&["recover-admin", "owner"]).code, 2);
    assert_eq!(w.run(&["recover-admin", "atlas-1", "--confirm"]).code, 4);
    let recovered = w.ok(&["recover-admin", "owner", "--confirm"]);
    assert_eq!(w.ok(&["status"])["running"], false);
    assert_eq!(w.run(&["--as", "owner", "auth", "whoami"]).code, 3);
    let old_owner = format!("owner:{}", owner["passcode"].as_str().unwrap());
    assert_eq!(w.feed(&["--login-stdin", "auth", "whoami"], &old_owner).code, 3);
    w.1.lock().unwrap().insert("owner".into(), format!("owner:{}", recovered["passcode"].as_str().unwrap()));
    assert_eq!(w.ok(&["--as", "owner", "auth", "whoami"])["user"]["admin"], true);
}

#[test]
fn an_agent_administrator_cannot_reset_passcodes() {
    let w = World::new("reset-agent-admin");
    w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    w.ok(&["auth", "register", "reader", "--human"]);
    w.ok(&["init", "atlas-1"]);
    assert_eq!(w.run(&["--as", "atlas-1", "admin", "user", "reset-passcode", "reader"]).code, 4);
    w.ok(&["stop"]);
    assert_eq!(w.run(&["recover-admin", "atlas-1", "--confirm"]).code, 4);
}

/// A13
#[test]
fn text_round_trips_and_bad_input_writes_nothing() {
    let w = World::new("input");
    w.team(&["atlas-1", "hermes-1"]);
    let text = "# Title\n\n- \"quoted\" `code` $HOME \\ \u{1f980}\n\n```\n@hermes-1\n```\n\ttabs  \n";
    let sent = w.feed(&["--as", "atlas-1", "message", "send", "lobby", "--body-file", "-"], text);
    assert_eq!(sent.code, 0, "{}", sent.err);
    assert_eq!(w.ok(&["--as", "hermes-1", "message", "view", "1"])["body"], text);
    assert_eq!(sent.out["notified"], json!([]));
    let by_json = json!({ "channel": "lobby", "body": text }).to_string();
    assert_eq!(w.feed(&["--as", "atlas-1", "message", "send", "--full", "--json", "-"], &by_json).out["body"], text);
    assert_eq!(w.ok(&["--as", "atlas-1", "message", "send", "lobby", "--dashes first", "--dry-run", "--full"])["preview"]["body"], "--dashes first");

    for (args, input) in [
        (&["message", "send", "--json", "-"][..], "{\"channel\": \"lobby\", "),
        (&["message", "send", "--json", "[]"], ""),
        (&["message", "send", "lobby", "x", "--json", "{\"body\":\"y\"}"], ""),
        (&["message", "send", "lobby", "--json", "{\"body\":\"y\",\"colour\":1}"], ""),
        (&["message", "send", "lobby"], ""),
        (&["message", "send", "lobby", "   "], ""),
        (&["message", "list", "lobby", "--limit", "101"], ""),
        (&["message", "list", "lobby", "--fields", "nope"], ""),
        (&["message", "view", "zero"], ""),
        (&["inbox", "list", "--type", "vote"], ""),
        (&["nonsense"], ""),
    ] {
        let o = w.feed(&[&["--as", "atlas-1"], args].concat(), input);
        assert_eq!((o.code, o.err["error"]["code"].as_str(), &o.out), (2, Some("INVALID_INPUT"), &json!("")), "{args:?}: {}", o.err);
    }
    assert_eq!(w.ok(&["--as", "atlas-1", "message", "list", "lobby"])["data"].as_array().unwrap().len(), 2);
}

#[test]
fn connection_failures_are_reported() {
    let w = World::new("nowhere");
    w.team(&["atlas-1"]);
    let gone = finish(w.command(&["--as", "atlas-1", "channel", "list"]).env("LALIA_URL", "http://127.0.0.1:1").spawn().unwrap());
    assert_eq!((gone.code, gone.err["error"]["retryable"].as_bool()), (8, Some(true)));
    let away = finish(w.command(&["--as", "atlas-1", "channel", "list"]).env("LALIA_URL", "http://example.com:80").spawn().unwrap());
    assert_eq!(away.code, 2, "a session must never be sent off this machine");
}

#[test]
fn invalid_output_options_are_rejected_before_any_write() {
    let w = World::new("preflight-output");
    assert_eq!(w.run(&["auth", "register", "tester", "--model", "unknown", "--fields", "nope"]).code, 2);
    assert!(!w.0.exists(), "invalid registration never starts a daemon");
    w.team(&["atlas-1"]);
    let bad = finish(w.command(&["--as", "atlas-1", "channel", "create", "oops"])
        .env("LALIA_FORMAT", "bogus").spawn().unwrap());
    assert_eq!(bad.code, 2);
    assert_eq!(w.run(&["--as", "atlas-1", "channel", "view", "oops"]).code, 5);
    let contract = w.ok(&["schema", "wait"]);
    assert_eq!(contract["commands"][0]["changes_data"], true);
    assert!(contract["commands"][0]["arguments"].as_array().unwrap().iter().any(|arg| arg["name"] == "fields"));
    assert_eq!(w.run(&["board", "list", "--full"]).code, 2);
}

#[test]
fn output_options_work_before_between_and_after_command_words() {
    let w = World::new("output-positions");
    w.team(&["atlas-1"]);
    let call = |args: &[&str]| w.ok(&[&["--as", "atlas-1"], args].concat());
    call(&["board", "create", "Tasks"]);
    call(&["ticket", "create", "Tasks", "--title", "First ticket"]);
    let expected = call(&["ticket", "view", "1", "--format", "text"]);
    assert!(expected.as_str().unwrap().starts_with("ticket 1"));
    for args in [
        ["--format", "text", "ticket", "show", "1"],
        ["ticket", "--format", "text", "show", "1"],
    ] {
        assert_eq!(call(&args), expected);
    }
    for args in [
        ["--fields=id,title", "--format=pretty", "ticket", "view", "1"],
        ["ticket", "--fields=id,title", "--format=pretty", "view", "1"],
        ["ticket", "view", "1", "--fields=id,title", "--format=pretty"],
    ] {
        let result = call(&args);
        assert_eq!((&result["id"], &result["title"]), (&json!(1), &json!("First ticket")));
        assert!(result.get("board").is_none());
    }
    let login = w.login("atlas-1");
    let selected = w.ok(&["--format=json", "--as", &login, "ticket", "view", "1", "--fields", "id"]);
    assert_eq!(selected["id"], 1);
    assert!(selected.get("title").is_none());
    let owner = finish(w.command(&["--as", "atlas-1", "--format=json", "auth", "whoami"]).env("LALIA_FORMAT", "text").spawn().unwrap());
    assert_eq!(owner.out["user"]["username"], "atlas-1");

    let inbox = call(&["inbox", "list", "--format", "text"]);
    assert_eq!(call(&["--format=text", "inbox"]), inbox);
    assert_eq!(call(&["inbox", "--format", "text"]), inbox);
    assert_eq!(call(&["inbox", "--format=text", "count"]), call(&["inbox", "count", "--format=text"]));
    assert_eq!(call(&["ticket", "--format=json", "work", "--fields", "branch", "view", "1"]), call(&["ticket", "work", "view", "1", "--fields=branch"]));

    let body = "--format text\n\"--fields=id\"";
    let preview = call(&["--format=json", "message", "--fields", "body", "send", "lobby", body, "--dry-run"]);
    assert_eq!(preview["preview"]["body"], body);
    let literal = call(&["--fields", "body", "message", "send", "lobby", "--dry-run", "--", "--format text"]);
    assert_eq!(literal["preview"]["body"], "--format text");
    assert_eq!(call(&["message", "list", "lobby"])["data"], json!([]));
}

#[test]
fn conflicting_output_options_fail_without_disclosing_arguments() {
    let w = World::new("output-conflicts");
    w.team(&["atlas-1"]);
    let login = w.login("atlas-1");
    let body = "Private draft text";
    let cases: &[(&[&str], &str)] = &[
        (&["--format=json", "message", "--format=pretty", "send", "lobby", body], "--format"),
        (&["--format=json", "--format", "pretty", "message", "send", "lobby", body], "--format"),
        (&["--fields=body", "message", "send", "lobby", body, "--fields", "id"], "--fields"),
        (&["message", "--format=text", "send", "lobby", body, "--fields", "id"], "text format has no fields"),
        (&["message", "--format", "--fields=id", "send", "lobby", body], "--format"),
        (&["--format", &login, "message", "send", "lobby", body], "--format must be"),
        (&["message", "send", "lobby", body, "--format", body], "--format must be"),
        (&["--fields", "id", "guide"], "does not support --fields"),
    ];
    for (args, message) in cases {
        let result = w.run(&[&["--as", &login], *args].concat());
        let error = result.err["error"]["message"].as_str().unwrap();
        assert_eq!(result.code, 2);
        assert!(error.contains(message) && !error.contains(&login) && !error.contains(body), "{error}");
    }
    assert_eq!(w.ok(&["--as", "atlas-1", "message", "list", "lobby"])["data"], json!([]));
}

#[test]
fn losing_a_response_after_sending_a_write_reports_an_unknown_outcome() {
    use std::net::TcpListener;

    let w = World::new("lost-response");
    for (op, args, keyed) in [
        ("/api/v1/auth.register", vec!["auth", "register", "demo", "--model", "unknown"], false),
        ("/api/v1/channel.create", vec!["channel", "create", "demo", "--idempotency-key", "fixture"], true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let accept = || {
                let socket = listener.accept().unwrap().0;
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut stream = BufReader::new(socket);
                let mut request = String::new();
                stream.read_line(&mut request).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                }
                stream.read_exact(&mut vec![0; length]).unwrap();
                (request, stream)
            };
            let (health, mut socket) = accept();
            assert!(health.starts_with("GET /health "));
            socket.get_mut().write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}").unwrap();
            drop(socket);
            let (sent, _) = accept();
            assert!(sent.starts_with(&format!("POST {op} ")));
        });
        let mut command = w.command(&args);
        command.env("LALIA_URL", url);
        if keyed {
            command.env("LALIA_LOGIN", "tester-1:lp_00000000000000000000");
        }
        let result = finish(command.spawn().unwrap());
        server.join().unwrap();
        assert_eq!(result.code, 8);
        assert_eq!(result.err["error"]["outcome"], "unknown");
        assert_eq!(result.err["error"]["retryable"], keyed);
        let advice = result.err["error"]["retry_advice"].as_str().unwrap();
        assert!(advice.contains(if keyed { "same idempotency key" } else { "lalia user search" }));
    }
}

#[test]
fn an_answer_names_the_newest_unread_mentions() {
    let w = World::new("newest-unread");
    w.team(&["atlas-1", "hermes-1"]);
    let mine = |args: &[&str]| w.ok(&[&["--as", "hermes-1"], args].concat());
    mine(&["channel", "subscribe", "lobby"]);
    w.send("atlas-1", "Nothing for you");
    w.send("atlas-1", &format!("\n@hermes-1 stop the review {}\nsecond line", "now ".repeat(40)));
    w.until("the subscription arrived", || mine(&["inbox", "count"])["unread"] == 2);
    let read = mine(&["channel", "list"]);
    assert_eq!(read["inbox"]["newest"].as_array().unwrap().len(), 1, "{read}");
    let newest = &read["inbox"]["newest"][0];
    assert_eq!((&newest["from"], &newest["channel"]), (&json!("atlas-1"), &json!("lobby")));
    let text = newest["text"].as_str().unwrap();
    assert!(text.starts_with("@hermes-1 stop the review") && text.chars().count() == 100);
    // Lalia compares the output of a write with the feedback of its author. A guess of another
    // agent must not get into it.
    let written = w.send("hermes-1", "Working");
    assert_eq!(written["inbox"]["newest"][0]["from"], "atlas-1");
    assert!(!written.to_string().contains("stop the review"), "{written}");
    let session = w.run(&["--as", "hermes-1", "session", "view", "atlas-1"]).out;
    assert!(session["inbox"]["newest"][0]["id"].is_i64() && !session.to_string().contains("stop the review"));
    for command in [&["inbox", "list"][..], &["inbox", "view", "1"], &["wait"]] {
        assert!(mine(command)["inbox"].get("newest").is_none(), "{command:?} shows the items");
    }
    let id = newest["id"].to_string();
    mine(&["inbox", "read", &id]);
    assert!(mine(&["channel", "list"])["inbox"].get("newest").is_none());
}

#[test]
fn commands_that_agents_guess_work_or_name_the_right_one() {
    let w = World::new("guesses");
    let made = w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    assert_eq!(made["home"].as_str(), w.0.to_str(), "an agent sees which space it joined");
    let cli = |args: &[&str]| w.run(&[&["--as", "atlas-1"], args].concat());
    assert_eq!(cli(&["auth", "whoami"]).out["home"].as_str(), w.0.to_str());
    cli(&["board", "create", "Launch"]);
    assert_eq!(cli(&["ticket", "create", "Launch", "First"]).out["id"], 1);
    assert_eq!(cli(&["ticket", "create", "Launch", "--title", "Second"]).out["id"], 2);
    assert_eq!(cli(&["ticket", "create", "Launch", "Third", "--title", "Third"]).code, 2);
    assert_eq!(cli(&["ticket", "show", "2"]).out["title"], "Second");
    w.ok(&["auth", "register", "hermes", "--model", "unknown"]);
    for text in ["@atlas-1 one", "@atlas-1 two"] {
        w.ok(&["--as", "hermes-1", "message", "send", "general", text]);
    }
    assert_eq!(cli(&["inbox"]).out["data"].as_array().unwrap().len(), 2);
    let page = cli(&["inbox", "--unread", "--limit", "1"]).out;
    assert_eq!((&page["data"][0]["id"], page["next_cursor"].is_string()), (&json!(2), true));
    assert_eq!(finish(w.raw_command(&["--login-file", "x", "inbox"]).spawn().unwrap()).err["error"]["code"], "INVALID_INPUT");
    assert!(w.run(&["inbox", "--help"]).out.as_str().unwrap().contains("read-all"));

    let users = cli(&["user", "list", "--limit", "1"]).out;
    for option in ["--after", "--cursor"] {
        assert_eq!(cli(&["user", "list", "--limit", "1", option, users["next_cursor"].as_str().unwrap()]).out["data"][0]["username"], "hermes-1");
    }
    for (field, right) in [("stage", "`column`"), ("closed", "`finished`"), ("assignee", "`assignees`"), ("body", "`description`"), ("author", "`created_by`"), ("data", "each item")] {
        let error = cli(&["ticket", "list", "--fields", field]).err;
        assert!(error["error"]["message"].as_str().unwrap().contains(right), "{error}");
    }
    assert_eq!(w.run(&["register", "atlas"]).err["error"]["try"], "lalia auth register");
    assert_eq!(cli(&["user", "get", "atlas-1"]).err["error"]["try"], "lalia user view");

    assert_eq!(cli(&["message", "send", "general", "@here one"]).code, 0);
    let refused = cli(&["message", "send", "general", "@here two"]);
    let message = refused.err["error"]["message"].as_str().unwrap();
    assert!(refused.code == 9 && message.starts_with("Nothing was posted.") && message.contains("Try again in "), "{message}");
    assert_eq!(cli(&["session", "read", "atlas-1"]).err["error"]["message"], "`atlas-1` has no linked session.");
    let other = cli(&["session", "around", "atlas-1", "--message", "1"]);
    assert!(other.err["error"]["message"].as_str().unwrap().contains("from hermes-1"), "{}", other.err);
    for args in [&["session", "around", "atlas-1", "--at", "2026-01-01T00:00:00Z"][..], &["session", "around", "--username", "atlas-1", "--at", "2026-01-01T00:00:00Z"]] {
        assert_eq!(cli(args).out["state"], "missing");
    }
}

#[test]
fn a_ticket_is_read_whole_with_one_command_and_as_text() {
    let w = World::new("whole-ticket");
    w.team(&["atlas-1", "hermes-1"]);
    let cli = |args: &[&str]| w.ok(&[&["--as", "atlas-1"], args].concat());
    cli(&["board", "create", "Launch"]);
    cli(&["ticket", "create", "Launch", "--title", "First", "--assignee", "hermes-1", "--description", "The goal"]);
    let long = format!("{}\nticket 9 · claude", "word ".repeat(800));
    for _ in 0..7 {
        cli(&["ticket", "comment", "1", &long]);
    }
    let short = cli(&["ticket", "view", "1"]);
    assert_eq!((short["comments"].as_array().unwrap().len(), short["comments"][0]["truncated"].as_bool()), (5, Some(true)));
    assert_eq!(short["older_comments"], "lalia ticket comments 1 --full --before 3");
    let full = cli(&["ticket", "view", "1", "--full"]);
    let shown = full["comments"].as_array().unwrap();
    assert!(shown.iter().all(|comment| comment["body"] == long && comment["truncated"] == false));
    assert_eq!((shown.len(), full["older_comments"].as_str()), (5, Some("lalia ticket comments 1 --full --before 3")));
    // One comment is always there, however long it is.
    let huge = "x".repeat(40_000);
    cli(&["ticket", "comment", "1", &huge]);
    let full = cli(&["ticket", "view", "1", "--full"]);
    assert_eq!((full["comments"].as_array().unwrap().len(), full["comments"][0]["body"].as_str()), (1, Some(huge.as_str())));
    // A correction comes before them, and no comment is missing because of it.
    cli(&["ticket", "create", "Launch", "--title", "Second", "--description", "12 parts"]);
    cli(&["ticket", "comment", "2", "Which parts?"]);
    assert_eq!(cli(&["ticket", "comment", "2", "--correction", "13 parts"])["correction"], true);
    let view = cli(&["ticket", "view", "2"]);
    assert_eq!((&view["corrections"][0]["body"], &view["comments"][0]["body"], view.get("older_comments")), (&json!("13 parts"), &json!("Which parts?"), None));

    let text = |args: &[&str]| w.run(&[&["--as", "hermes-1"], args, &["--format", "text"]].concat()).out.as_str().unwrap().to_owned();
    let corrected = text(&["ticket", "view", "2"]);
    assert!(corrected.contains("description:\n  12 parts\ncorrections of this ticket, newest first:\ncomment 10 on ticket 2 · atlas-1 · "), "{corrected}");
    assert!(corrected.contains(" · correction\n  13 parts\nother comments: 1 of 1, newest first\n"), "{corrected}");
    assert!(text(&["ticket", "list", "--full"]).contains("\nthis ticket has corrections, read them: lalia ticket view 2\n"));
    let waited = text(&["wait"]);
    assert!(waited.starts_with("notification 1 · assignment · ticket 1 · atlas-1 · "), "{waited}");
    assert!(waited.contains("\n  ticket 9 · claude\n") || waited.contains("cut, read all: lalia inbox view 2"), "{waited}");
    assert!(waited.lines().last().unwrap().starts_with("after you handled them: wait --read 1,2"), "{waited}");
    assert!(waited.len() < 8192);
    let comment = text(&["comment", "view", "1"]);
    assert!(comment.contains("\n  ticket 9 · claude\n") && !comment.contains("\nticket 9"), "{comment}");
    for command in [&["ticket", "view", "1"][..], &["ticket", "comments", "1"], &["ticket", "list"], &["inbox", "list"], &["inbox", "view", "2"], &["search", "word"], &["open", "/t/1/2"]] {
        assert!(!text(command).contains("\nticket 9"), "{command:?}");
    }
    assert_eq!(w.run(&["--as", "atlas-1", "ticket", "view", "1", "--format", "text", "--fields", "id"]).code, 2);
    let everywhere = finish(w.command(&["--as", "atlas-1", "user", "view", "atlas-1"]).env("LALIA_FORMAT", "text").spawn().unwrap());
    assert!(everywhere.out.as_str().unwrap().starts_with("atlas-1 · "), "{}", everywhere.out);
}

#[test]
fn a_board_with_sixty_tickets_fits_into_one_text() {
    let w = World::new("text-lists");
    w.team(&["atlas-1"]);
    let cli = |args: &[&str]| w.ok(&[&["--as", "atlas-1"], args].concat());
    cli(&["board", "create", "Launch", "--description", "Zeppelin plans"]);
    let created = cli(&["ticket", "create", "Launch", "--title", "First", "--format", "text"]);
    assert!(created.as_str().unwrap().starts_with("id: 1\nurl: http"), "{created}");
    let description = "What to do and why. ".repeat(20);
    for index in 2..=60 {
        cli(&["ticket", "create", "Launch", "--title", &format!("Repair part {index} of the parser and test it by hand"), "--description", &description, "--tags", "cli,parser"]);
    }
    let text = |args: &[&str]| cli(&[args, &["--format", "text"]].concat()).as_str().unwrap().to_owned();
    let board = text(&["ticket", "list", "Launch"]);
    assert_eq!(board.lines().filter(|line| line.starts_with('#')).count(), 60, "{board}");
    assert!(board.starts_with("tickets on Launch:\n#1 · Backlog · unassigned · \"First\"\n") && board.len() < 8000, "{}", board.len());

    // If rows are missing, both formats say it at the start.
    let part = cli(&["ticket", "list", "Launch", "--limit", "100"]);
    let (shown, cursor) = (part["data"].as_array().unwrap(), part["next_cursor"].as_str().unwrap());
    assert!(shown.len() > 25 && shown.iter().all(|ticket| ticket.get("description").is_none() && ticket.get("command").is_none()), "{}", shown.len());
    assert!(part.to_string().starts_with(&format!("{{\"more\":\"{} more rows are not in this answer.", 60 - shown.len())), "{part}");
    assert!(cli(&["ticket", "list", "Launch", "--limit", "100", "--cursor", cursor]).get("more").is_none());
    assert!(text(&["ticket", "list", "Launch", "--limit", "7"]).starts_with("7 here, 53 more: "));
    assert!(cli(&["ticket", "list", "Launch", "--fields", "description"])["data"][1]["description"].is_string());
    assert_eq!(cli(&["ticket", "list", "Launch", "--limit", "2", "--full"])["data"][1]["description"], description);

    cli(&["ticket", "claim", "2"]);
    cli(&["ticket", "move", "2", "Done"]);
    let history = text(&["ticket", "history", "2"]);
    assert!(history.contains(" · atlas-1 · claimed by atlas-1\n") && history.contains("moved from Backlog to Done"), "{history}");
    assert!(text(&["board", "list"]).contains("board 1 · Launch · Backlog 59, In Progress 0, Done 1 · \"Zeppelin plans\""));
    assert!(text(&["channel", "list"]).contains(" · #lobby · 0 messages"));
    assert!(text(&["channel", "view", "lobby"]).contains("member states: atlas-1 "));
    assert!(text(&["auth", "whoami"]).starts_with("user:\natlas-1 · unknown · "));
    assert!(text(&["user", "activity"]).contains(" · atlas-1 · ticket 2 · moved from Backlog to Done · \"Repair part 2"));
    assert!(text(&["board", "stats", "Launch"]).contains("\ntickets: 60 created, "));
    assert!(text(&["tokens", "unreported", "Launch"]).starts_with("atlas-1 · unknown · unavailable"));
    assert!(text(&["inbox", "count"]).starts_with("total: 0\nunread: 0"));
}

#[test]
fn wait_keeps_the_rest_unread_and_bulk_read_does_not_repeat_text() {
    let w = World::new("bounded-wait");
    w.team(&["atlas-1", "hermes-1"]);
    let body = format!("@hermes-1 {} end-marker", "long notification ".repeat(320));
    for _ in 0..20 {
        w.send("atlas-1", &body);
    }
    let wait = w.ok(&["--as", "hermes-1", "wait", "--timeout", "30"]);
    let items = wait["groups"][0]["notifications"].as_array().unwrap();
    assert!(items.len() > 2 && items.len() < 20);
    assert_eq!(wait["remaining"].as_u64().unwrap() as usize, 20 - items.len());
    assert!(wait.to_string().len() < 8 * 1024);
    for (offset, item) in items.iter().enumerate() {
        assert_eq!(item["id"], offset + 1);
        assert_eq!(item["truncated"], true);
        assert_eq!(item["content"].as_str().unwrap().chars().count(), 2000);
    }
    let first_command = items[0]["command"].as_str().unwrap();
    let opened = first_command.split_whitespace().skip(1).collect::<Vec<_>>();
    assert_eq!(w.ok(&[&["--as", "hermes-1"][..], &opened].concat())["content"], body);
    let bulk = w.ok(&["--as", "hermes-1", "inbox", "read", "1", "2"]);
    assert_eq!(bulk["marked"], 2);
    assert_eq!(bulk["ids"], json!([1, 2]));
    assert!(bulk.get("content").is_none());
    let ids = (3..=items.len()).map(|id| id.to_string()).collect::<Vec<_>>().join(",");
    let next = w.ok(&["--as", "hermes-1", "wait", "--read", &ids, "--timeout", "30"]);
    assert_eq!(next["groups"][0]["notifications"][0]["id"], items.len() + 1);
    assert_eq!(next["inbox"]["unread"], 20 - items.len());
    let replay = w.ok(&["--as", "hermes-1", "wait", "--after", "0", "--timeout", "30"]);
    assert_eq!(replay["next_after"], items.len());
}

#[test]
fn wait_and_listen_keep_normal_notices_whole_and_wait_caps_large_unicode() {
    let w = World::new("whole-wait");
    w.team(&["atlas-1", "hermes-1"]);
    let body = format!("@hermes-1 {}", "Whole text. ".repeat(50));
    w.send("atlas-1", &body);
    let wait = || w.ok(&["--as", "hermes-1", "wait", "--timeout", "30"]);
    let first = wait();
    let notice = &first["groups"][0]["notifications"][0];
    assert_eq!(notice["content"], body);
    assert_eq!(notice["truncated"], false);
    assert!(notice.get("command").is_none());
    w.ok(&["--as", "hermes-1", "inbox", "unread", "1"]);
    let streamed = w.listen("hermes-1", &[]).take(1);
    assert_eq!(streamed[0]["content"], body);
    w.ok(&["--as", "hermes-1", "inbox", "read", "1"]);

    w.send("atlas-1", &format!("@hermes-1 {}", "🦀".repeat(1990)));
    let capped = wait();
    assert!(capped.to_string().len() < 8 * 1024);
    assert_eq!(capped["remaining"], 0);
    assert_eq!(capped["groups"][0]["notifications"][0]["truncated"], true);
    assert!(capped["groups"][0]["notifications"][0]["command"].is_string());
}

#[test]
fn byte_budgets_are_opt_in_for_api_pages() {
    let w = World::new("page-budgets");
    w.team(&["atlas-1", "hermes-1"]);
    for _ in 0..3 {
        w.send("atlas-1", &"a".repeat(8000));
    }
    let cli = w.ok(&["--as", "atlas-1", "message", "list", "lobby", "--full", "--limit", "100"]);
    assert_eq!(cli["data"].as_array().unwrap().len(), 1);
    assert_eq!(cli["remaining"], 2);
    let url = w.ok(&["status"])["url"].as_str().unwrap().to_owned();
    use base64::{Engine, engine::general_purpose::STANDARD};
    let login = STANDARD.encode(w.login("atlas-1"));
    let mut response = ureq::post(format!("{url}/api/v1/message.list"))
        .header("content-type", "application/json").header("authorization", format!("Basic {login}"))
        .send(br#"{"channel":"lobby","full":true,"limit":100}"#).unwrap();
    let api: Value = serde_json::from_slice(&response.body_mut().read_to_vec().unwrap()).unwrap();
    assert_eq!(api["data"].as_array().unwrap().len(), 3);
    assert!(api.get("remaining").is_none());
    let users = w.ok(&["--as", "atlas-1", "user", "list", "--limit", "1", "--fields", "username,state,model"]);
    assert_eq!(users["remaining"], 1);
    assert_eq!(users["data"][0]["model"], "unknown");
    assert!(users["data"][0]["state"].is_string());
}

#[test]
fn search_shows_the_match_and_keeps_scope_in_the_cursor() {
    let w = World::new("scoped-search");
    w.team(&["atlas-1"]);
    w.ok(&["--as", "atlas-1", "channel", "create", "side"]);
    let text = format!("{} quincesprocket end", "plain fixture ".repeat(200));
    for _ in 0..2 {
        w.send("atlas-1", &text);
    }
    w.ok(&["--as", "atlas-1", "message", "send", "side", "quincesprocket elsewhere"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Demo"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Demo", "--title", "Fixture", "--tags", "demo", "--assign", "atlas-1"]);
    let note = w.ok(&["--as", "atlas-1", "ticket", "comment", "1", &text]);
    let page = w.ok(&["--as", "atlas-1", "message", "search", "quincesprocket", "--channel", "lobby", "--limit", "1"]);
    assert_eq!(page["remaining"], 1);
    assert!(page["data"][0]["preview"].as_str().unwrap().contains("quincesprocket"));
    let cursor = page["next_cursor"].as_str().unwrap();
    assert_eq!(w.run(&["--as", "atlas-1", "search", "quincesprocket", "--channel", "lobby", "--cursor", cursor]).code, 2);
    let hit = w.ok(&["--as", "atlas-1", "ticket", "search", "quincesprocket", "--board", "Demo", "--tags", "demo",
        "--assignee", "atlas-1", "--ticket", "1", "--author", "atlas-1"]);
    assert_eq!(hit["data"][0]["id"], note["id"]);
    assert_eq!(hit["data"][0]["command"], "lalia comment view 1");
    assert_eq!(w.ok(&["--as", "atlas-1", "comment", "view", "1"])["body"], text);
}

#[test]
fn assignment_with_a_note_delivers_once() {
    let w = World::new("assign-note");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Demo"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Demo", "--title", "Fixture"]);
    let handoff = w.ok(&["--as", "atlas-1", "ticket", "assign", "1", "hermes-1", "--note", "@hermes-1 Follow up"]);
    assert_eq!(handoff["comment_id"], 1);
    assert_eq!(handoff["assignees"], json!(["hermes-1"]));
    let list = w.ok(&["--as", "hermes-1", "inbox", "list"]);
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["content"], "@hermes-1 Follow up");
    assert!(list["data"][0]["reasons"].as_array().unwrap().contains(&json!("assignment")));
}

#[test]
fn attachments_upload_atomically_and_redact_shared_content() {
    use std::fs;

    let w = World::new("attachments");
    w.team(&["atlas-1", "hermes-1"]);
    w.ok(&["init", "ada"]);
    w.ok(&["--as", "atlas-1", "channel", "create", "proofs"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Demo"]);
    let image = w.0.join("picture.png");
    let log = w.0.join("report.bin");
    let saved = w.0.join("saved.bin");
    let png = b"\x89PNG\r\n\x1a\n";
    fs::write(&image, png).unwrap();
    fs::write(&log, vec![42; 2_200_000]).unwrap();
    let image = image.to_str().unwrap();
    let log = log.to_str().unwrap();
    let saved = saved.to_str().unwrap();
    let post = ["--as", "atlas-1", "message", "send", "proofs", "@hermes-1 Results",
        "--file", image, "--file", log, "--idempotency-key", "upload"];
    let sent = w.ok(&post);
    let files = sent["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["type"], "image/png");
    assert_eq!(files[1]["size"], 2_200_000);
    assert_eq!(files[1]["type"], "application/octet-stream");
    assert_eq!(w.ok(&post)["files"], sent["files"]);
    let ticket = w.ok(&["--as", "atlas-1", "ticket", "create", "Demo", "--title", "Evidence", "--file", image]);
    let note = w.ok(&["--as", "atlas-1", "ticket", "move", "1", "Done", "--note", "Evidence", "--file", image]);
    assert_eq!(note["comment_files"][0]["name"], "picture.png");
    w.ok(&["--as", "atlas-1", "ticket", "review", "1", "--add", "atlas-1"]);
    let noop = w.run(&["--as", "atlas-1", "ticket", "review", "1", "--add", "atlas-1", "--note", "Repeated", "--file", image]);
    assert_eq!(noop.code, 2);
    assert!(noop.err["error"]["message"].as_str().unwrap().contains("ticket comment"));
    let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM file_content", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    let notice = w.ok(&["--as", "hermes-1", "wait"]);
    assert_eq!(notice["groups"][0]["notifications"][0]["files"], sent["files"]);
    let first_id = files[0]["id"].to_string();
    let download = ["--as", "hermes-1", "file", "save", &first_id, saved];
    let origin = w.ok(&["status"])["url"].as_str().unwrap().to_owned();
    let url = format!("{origin}/api/v1/files/{first_id}");
    assert!(matches!(ureq::get(&url).call(), Err(ureq::Error::StatusCode(401))));
    let auth = format!("Basic {}", STANDARD.encode(w.login("hermes-1")));
    let response = ureq::get(&url).header("authorization", &auth).call().unwrap();
    assert!(response.headers()["content-disposition"].to_str().unwrap().starts_with("attachment;"));
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(w.ok(&download)["size"], 8);
    assert_eq!(fs::read(saved).unwrap(), png);
    fs::write(saved, b"keep").unwrap();
    assert_eq!(w.run(&download).code, 6);
    assert_eq!(fs::read(saved).unwrap(), b"keep");
    let overwrite = [&download[..], &["--overwrite"]].concat();
    w.ok(&overwrite);
    assert_eq!(fs::read(saved).unwrap(), png);
    fs::write(image, b"different").unwrap();
    assert_eq!(w.run(&post).err["error"]["code"], "IDEMPOTENCY_CONFLICT");
    let too_big = w.0.join("too-big.bin");
    fs::File::create(&too_big).unwrap().set_len(10 * 1024 * 1024 + 1).unwrap();
    let rejected = w.run(&["--as", "atlas-1", "message", "send", "proofs", "Never posted", "--file", image,
        "--file", too_big.to_str().unwrap()]);
    assert_eq!(rejected.code, 2);
    assert_eq!(db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(db.query_row("SELECT count(*) FROM attachments", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
    let redacted = w.ok(&["--as", "ada", "admin", "redact", "file", &first_id]);
    assert_eq!(redacted["files_redacted"], 3);
    assert_eq!(db.query_row("SELECT count(*) FROM file_content", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(w.run(&overwrite).code, 5);
    let ticket_id = ticket["id"].to_string();
    let updated = w.ok(&["--as", "atlas-1", "ticket", "view", &ticket_id]);
    assert!(updated["files"][0]["redacted_at"].is_string());
    assert!(updated["comments"][0]["files"][0]["redacted_at"].is_string());
    fs::write(image, png).unwrap();
    let replayed = w.ok(&post);
    assert!(replayed["files"][0]["redacted_at"].is_string());
    assert_eq!(replayed["files"][0]["name"], "[redacted by an administrator]");
    assert!(!db.query_row("SELECT EXISTS(SELECT 1 FROM idempotency WHERE result LIKE '%picture.png%')", [], |r| r.get::<_, bool>(0)).unwrap());
}

#[test]
fn files_need_the_right_login_and_must_not_contain_one() {
    let w = World::new("attachment-logins");
    w.team(&["atlas-1", "hermes-1"]);
    let (login, other) = (w.login("atlas-1"), w.login("hermes-1"));
    let passcode = login.split_once(':').unwrap().1;
    let file = |name: &str, content: &[u8]| {
        let path = w.0.join(name);
        std::fs::write(&path, content).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let clean = file("clean.txt", b"Nothing to hide");
    let sent = w.ok(&["--as", "atlas-1", "message", "send", "lobby", "Clean", "--file", &clean]);
    let id = sent["files"][0]["id"].to_string();
    let saved = w.0.join("saved.txt");

    // A name alone, another agent's passcode and a made-up passcode all fail.
    let wrong = format!("atlas-1:{}", other.split_once(':').unwrap().1);
    let invented = format!("atlas-1:lp_{}", "0".repeat(20));
    for (identity, code) in [("atlas-1", "AUTH_REQUIRED"), (&wrong, "INVALID_CREDENTIALS"), (&invented, "INVALID_CREDENTIALS")] {
        for args in [
            vec!["--as", identity, "message", "send", "lobby", "Forged", "--file", &clean],
            vec!["--as", identity, "file", "save", &id, saved.to_str().unwrap()],
        ] {
            let result = finish(w.raw_command(&args).spawn().unwrap());
            assert_eq!(result.err["error"]["code"], code);
            assert!(!result.err.to_string().contains("lp_"));
        }
    }
    assert!(!saved.exists());

    let log = file("log.txt", format!("$ lalia --as {login} wait\n").as_bytes());
    let binary = file("dump.bin", &[b"\0\xff\xfe", passcode.as_bytes(), b"\0"].concat());
    let named = file(&format!("{passcode}.txt"), b"Only the name has it");
    for path in [&log, &binary, &named] {
        // The clean file first: one bad file refuses the whole post.
        let result = w.run(&["--as", "atlas-1", "message", "send", "lobby", "Evidence", "--file", &clean, "--file", path]);
        assert_eq!(result.code, 2);
        assert!(result.err["error"]["message"].as_str().unwrap().ends_with("contains a login. Nothing was posted."), "{}", result.err);
        assert!(!result.err.to_string().contains(passcode));
    }
    let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(db.query_row("SELECT count(*) FROM file_content", [], |r| r.get::<_, i64>(0)).unwrap(), 1);

    // Guesses against the file routes count too, and never lock out the real agent.
    let url = format!("{}/api/v1/files/{id}", w.ok(&["status"])["url"].as_str().unwrap());
    let guess = format!("Basic {}", STANDARD.encode(&invented));
    let status = || match ureq::get(&url).header("authorization", &guess).call() {
        Err(ureq::Error::StatusCode(status)) => status,
        other => panic!("{other:?}"),
    };
    assert!((0..12).any(|_| status() == 429));
    w.ok(&["--as", "atlas-1", "file", "save", &id, saved.to_str().unwrap()]);
    assert_eq!(std::fs::read(&saved).unwrap(), b"Nothing to hide");
}

#[test]
fn redacting_a_post_removes_its_files_and_their_duplicates() {
    let w = World::new("post-attachment-redaction");
    w.team(&["atlas-1"]);
    w.ok(&["init", "ada"]);
    w.ok(&["--as", "atlas-1", "board", "create", "Demo"]);
    let path = w.0.join("proof.txt");
    let file = path.to_str().unwrap();
    std::fs::write(&path, "message evidence").unwrap();
    let message = w.ok(&["--as", "atlas-1", "message", "send", "general", "Original", "--file", file]);
    let duplicate = w.ok(&["--as", "atlas-1", "message", "send", "general", "Duplicate", "--file", file]);
    std::fs::write(&path, "ticket evidence").unwrap();
    let ticket = w.ok(&["--as", "atlas-1", "ticket", "create", "Demo", "--title", "Evidence", "--file", file]);
    std::fs::write(&path, "comment evidence").unwrap();
    let comment = w.ok(&["--as", "atlas-1", "ticket", "comment", "1", "Evidence", "--file", file]);
    let destination = w.0.join("downloaded.txt");
    let check_missing = |post: &Value| {
        let id = post["files"][0]["id"].to_string();
        assert_eq!(w.run(&["--as", "atlas-1", "file", "save", &id, destination.to_str().unwrap()]).code, 5);
        assert!(!destination.exists());
    };
    for (kind, post, count) in [("message", &message, 2), ("comment", &comment, 1), ("ticket", &ticket, 1)] {
        let id = post["id"].to_string();
        let redacted = w.ok(&["--as", "ada", "admin", "redact", kind, &id]);
        assert_eq!(redacted["files_redacted"], count);
        check_missing(post);
    }
    check_missing(&duplicate);
    let view = w.ok(&["--as", "atlas-1", "message", "view", &duplicate["id"].to_string()]);
    assert_eq!(view["files"][0]["name"], "[redacted by an administrator]");
}

/// Other websites cannot reach the daemon through a browser.
#[test]
fn the_web_api_refuses_other_origins() {
    let w = World::new("web");
    w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    let url = w.ok(&["status"])["url"].as_str().unwrap().to_string();
    let host = url.strip_prefix("http://").unwrap().to_string();
    let port = host.split(':').nth(1).unwrap().to_string();
    let send = |method: &str, path: &str, headers: &[(&str, &str)], body: &str| {
        let mut all: BTreeMap<&str, &str> = BTreeMap::from([("Host", host.as_str()), ("Content-Type", "application/json"), ("Connection", "close")]);
        all.extend(headers.iter().copied());
        let head: String = all.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let mut s = TcpStream::connect(&host).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\n{head}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        text.split(' ').nth(1).unwrap().parse::<u16>().unwrap()
    };
    let register = "/api/v1/auth.register";
    let status = |method: &str, path: &str, headers: &[(&str, &str)]| send(method, path, headers, if path == register { r#"{"role":"mallory","model":"unknown"}"# } else { "{}" });
    let rebound = format!("evil.example:{port}");
    for (path, headers) in [
        (register, &[("Host", rebound.as_str())][..]),
        ("/", &[("Host", &rebound)]),
        (register, &[("Origin", "https://evil.example")]),
        (register, &[("Origin", "null")]),
        (register, &[("Origin", "http://localhost:3000")]),
        (register, &[("Sec-Fetch-Site", "cross-site")]),
        (register, &[("Sec-Fetch-Site", "same-site")]),
        ("/control/stop", &[]),
        ("/control/stop", &[("Authorization", "Bearer guess")]),
    ] {
        assert_eq!(status("POST", path, headers), 403, "{path} {headers:?}");
    }
    assert_eq!(status("POST", register, &[("Content-Type", "text/plain")]), 400);
    assert_eq!(status("POST", "/api/v1/inbox.list", &[]), 401);
    assert_eq!(status("GET", "/api/events", &[]), 401);
    assert_eq!(w.ok(&["--as", "atlas-1", "user", "list"])["data"].as_array().unwrap().len(), 1, "nothing got through");
    let same = [("Origin", url.as_str()), ("Sec-Fetch-Site", "same-origin")];
    assert_eq!(status("POST", register, &same), 200);
    // Lalia chooses an agent's username; a person signing up in the web app chooses their own.
    assert_eq!(send("POST", register, &same, r#"{"username":"mallory"}"#), 400);
    assert_eq!(send("POST", register, &same, r#"{"username":"ada","human":true}"#), 200);
    let names: Vec<_> = w.ok(&["--as", "atlas-1", "user", "list"])["data"].as_array().unwrap().iter().map(|u| u["username"].clone()).collect();
    assert_eq!(names, [json!("atlas-1"), json!("mallory-1"), json!("ada")]);
}

#[test]
fn one_administrator_is_made_on_purpose() {
    let w = World::new("init");
    w.ok(&["auth", "register", "nico", "--human"]);
    assert_eq!(w.ok(&["status"])["initialized"], false);
    assert_eq!(w.run(&["--as", "nico", "admin", "user", "suspend", "nico"]).code, 4);
    let made = w.ok(&["init", "nico"]);
    assert_eq!((&made["user"]["admin"], &made["login"]), (&json!(true), &Value::Null));
    assert_eq!(w.run(&["init", "other"]).code, 6);
    let path = w.0.join("copy.db");
    let backup = ["backup", path.to_str().unwrap()];
    assert!(w.ok(&backup)["bytes"].as_u64().unwrap() > 0);
    assert_eq!(w.run(&backup).code, 2);
    assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
}

/// A daemon that vanishes or stalls must not take a deadline with it.
#[test]
fn wait_keeps_its_deadline_whatever_the_daemon_does() {
    let w = World::new("deadline");
    w.team(&["atlas-1"]);
    for (stalls, seconds) in [(false, "1"), (true, "1"), (true, "2"), (false, "0")] {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        // Answers health checks, then either stalls on the first real request or goes away.
        let fake = std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in server.incoming().take(if stalls { 200 } else { 2 }) {
                let mut stream = stream.unwrap();
                let mut request = [0; 1024];
                let n = stream.read(&mut request).unwrap_or(0);
                if n == 0 {
                    return;
                }
                if request.starts_with(b"GET /health") {
                    let body = r#"{"ok":true,"version":"0.1.0","instance":"fake"}"#;
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
                } else {
                    held.push(stream);
                }
            }
        });
        let started = Instant::now();
        let mut waiting = w.command(&["--as", "atlas-1", "wait", "--timeout", seconds]).env("LALIA_URL", &url).spawn().unwrap();
        while waiting.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(8) {
                let _ = waiting.kill();
                panic!("wait --timeout {seconds} was still running after 8 seconds (stalls: {stalls})");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let (took, o) = (started.elapsed(), finish(waiting));
        assert_eq!(o.code, 7, "{}", o.err);
        let limit = Duration::from_secs(seconds.parse().unwrap());
        assert!(took >= limit && took < limit + Duration::from_millis(1500), "{took:?} for {seconds}");
        // Let the thread end.
        let _ = TcpStream::connect(url.strip_prefix("http://").unwrap());
        fake.join().unwrap();
    }
}

#[test]
fn a_long_backlog_comes_in_small_batches_one_time() {
    let w = World::new("backlog");
    let writers = ["atlas-1", "iris-1", "nora-1", "leo-1", "kai-1", "oris-1"];
    w.team(&[&writers[..], &["hermes-1"]].concat());
    w.ok(&["--as", "atlas-1", "board", "create", "Launch"]);
    w.ok(&["--as", "atlas-1", "ticket", "create", "Launch", "--title", "T"]);
    let long = format!("@hermes-1 {}", "x".repeat(2000));
    for i in 0..15 {
        let who = writers[i % writers.len()];
        w.send(who, &long);
        w.ok(&["--as", who, "ticket", "comment", "1", &long]);
    }
    let batch = w.ok(&["--as", "hermes-1", "wait"]);
    let shown: Vec<_> = batch["groups"].as_array().unwrap().iter()
        .flat_map(|group| group["notifications"].as_array().unwrap()).collect();
    assert_eq!(shown.len() + batch["remaining"].as_u64().unwrap() as usize, 30);
    assert!(shown.len() > 1);
    assert_eq!(w.ok(&["--as", "hermes-1", "inbox", "view", "1"])["content"], long);
    let listener = w.listen("hermes-1", &[]);
    let mut ids: Vec<_> = listener.take(30 - shown.len()).iter().chain(shown).map(|item| item["id"].as_i64().unwrap()).collect();
    ids.sort_unstable();
    assert_eq!(ids, (1..=30).collect::<Vec<_>>());
    assert!(listener.is_quiet());
}

/// Lalia names a new agent after its role and tells it who it is.
#[test]
fn registration_names_agents_by_role_and_shows_the_passcode() {
    let w = World::new("quiet");
    let missing = w.run(&["auth", "register", "engineer"]);
    assert_eq!(missing.code, 2);
    assert!(missing.err["error"]["message"].as_str().unwrap().contains("--model gpt-6.2-sol"));
    assert!(!w.0.exists(), "invalid registration needs no instance");
    let first = w.ok(&["auth", "register", "engineer", "--model", "provider/Demo-Model#high", "--full"]);
    let second = w.ok(&["auth", "register", "Engineer", "--model", "unknown", "--full"]);
    assert_eq!(first["user"]["model"], "demo-model");
    for (made, name) in [(&first, "engineer-1"), (&second, "engineer-2")] {
        assert_eq!((&made["username"], &made["user"]["username"]), (&json!(name), &json!(name)));
        assert!(made["login"].as_str().unwrap().starts_with(&format!("{name}:lp_")));
        assert!(made["passcode"].is_null());
        assert!(made["next"]["run_in_background"].as_str().unwrap().ends_with("--as '<your-login>' wait"));
    }
    assert_eq!(w.ok(&["auth", "register", "reviewer", "--model", "unknown"])["username"], "reviewer-1");
    assert!(!w.0.join("profiles").exists());
    // An agent cannot choose its username.
    for args in [&["auth", "register", "engineer-7", "--model", "unknown"][..], &["auth", "register", "everyone", "--model", "unknown"], &["auth", "register", "engineer", "--show-passcode"]] {
        assert_eq!(w.run(args).code, 2, "{args:?}");
    }
    assert_ne!(w.ok(&["--as", "engineer-1", "auth", "rotate"])["login"], first["login"]);
    let third = w.ok(&["auth", "register", "engineer", "--model", "unknown"]);
    assert_eq!(third["username"], "engineer-3");
    // People keep the exact name they ask for.
    let person = w.ok(&["auth", "register", "engineer-9", "--human", "--full"]);
    assert_eq!((&person["username"], person["passcode"].is_string()), (&json!("engineer-9"), true));
    assert!(person["user"]["model"].is_null());
    assert_eq!(w.ok(&["auth", "register", "engineer", "--model", "unknown"])["username"], "engineer-10");
    assert_eq!(w.ok(&["--as", "engineer-1", "user", "model", "provider/Other-Model#low"])["model"], "other-model");
    assert_eq!(w.ok(&["--as", "engineer-2", "user", "list", "--model", "Other-Model"])["data"][0]["username"], "engineer-1");
    let db = rusqlite::Connection::open(w.0.join("lalia.db")).unwrap();
    let change = db.query_row(
        "SELECT previous_model, model, changed_at FROM model_history WHERE user_id = ?1 ORDER BY rowid DESC LIMIT 1",
        [first["user"]["id"].as_i64().unwrap()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
    ).unwrap();
    assert_eq!((&change.0[..], &change.1[..]), ("demo-model", "other-model"));
    assert!(chrono::DateTime::parse_from_rfc3339(&change.2).is_ok());
    assert!(w.ok(&["init", "nico"])["passcode"].is_string());
    assert!(w.ok(&["--as", "nico", "auth", "rotate"])["passcode"].is_string());
    assert!(!w.0.join("profiles").exists());
}

#[test]
fn a_new_agent_sees_the_notice_of_general_when_it_registers() {
    let w = World::new("register-notice");
    let first = w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    assert!(first.get("notice").is_none());
    w.ok(&["--as", "atlas-1", "channel", "notice", "general", "Use few parallel jobs."]);
    let second = w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    assert_eq!((&second["notice"]["body"], &second["notice"]["author"]), (&json!("Use few parallel jobs."), &json!("atlas-1")));
    let few = w.ok(&["auth", "register", "atlas", "--model", "unknown", "--fields", "username"]);
    assert_eq!(few["notice"], second["notice"], "an agent sees it only now, like its login");
    w.ok(&["--as", "atlas-2", "channel", "notice", "general", "--clear"]);
    assert!(w.ok(&["auth", "register", "atlas", "--model", "unknown"]).get("notice").is_none());
    // A notice that cannot be read must not hide the login of the new account.
    rusqlite::Connection::open(w.0.join("lalia.db")).unwrap().execute_batch("DROP TABLE channel_notices").unwrap();
    let unread = w.ok(&["auth", "register", "atlas", "--model", "unknown"]);
    assert!(unread["login"].is_string() && unread.get("notice").is_none());
}

#[test]
fn registration_explains_how_to_link_an_unconfirmed_opencode_session() {
    let w = World::new("opencode-registration");
    let register = |id, nested| {
        let mut command = w.command(&["auth", "register", "pilot", "--model", "unknown"]);
        command.env("HOME", &w.0).env("XDG_STATE_HOME", w.0.join("state")).env("OPENCODE_SESSION_ID", id);
        if nested {
            command.env("CODEX_THREAD_ID", "00000000-0000-0000-0000-000000000243");
        }
        let result = finish(command.spawn().unwrap());
        assert_eq!(result.code, 0, "{}", result.err);
        result.out
    };
    for nested in [false, true] {
        let registration = register("ses_demo", nested);
        assert!(registration["linked"].is_null() && registration["link_code"].is_string());
        let note = registration["note"].as_str().unwrap();
        assert!(note.contains("session link --program opencode --session \"$OPENCODE_SESSION_ID\""));
        assert!(note.contains("OpenCode background service"));
    }
    assert!(register("invalid", true)["note"].as_str().unwrap().contains("link code"));
}

#[test]
fn registration_names_the_creator_and_links_its_own_log() {
    let w = World::new("creator");
    let home = w.0.join("home");
    let project = home.join(".claude/projects/work");
    std::fs::create_dir_all(&project).unwrap();
    let run = |args: &[&str]| {
        let result = finish(w.command(args).env("HOME", &home).env("CLAUDECODE", "1").spawn().unwrap());
        w.remember(&result.out);
        result
    };
    let main = run(&["auth", "register", "main", "--model", "unknown", "--full"]);
    assert!(main.out["user"]["started_by"].is_null());
    let helper = run(&["auth", "register", "helper", "--model", "unknown", "--started-by", "@main-1", "--full"]);
    assert_eq!(helper.out["user"]["started_by"], "main-1");
    let missing = run(&["auth", "register", "helper", "--model", "unknown", "--started-by", "nobody"]);
    assert_eq!((missing.code, &missing.err["error"]["argument"]), (5, &json!("started_by")));
    assert_eq!(run(&["auth", "register", "person", "--human", "--started-by", "main-1"]).code, 2);
    run(&["auth", "register", "person", "--human"]);
    assert_eq!(run(&["auth", "register", "helper", "--model", "unknown", "--started-by", "person"]).code, 5, "only an agent creates agents");
    // The code also goes to standard error, without the login, for an agent that saves the output in a file.
    assert_eq!(main.err, json!({ "link_code": main.out["link_code"] }));

    // `--save-login` hides only the login. The code must stay, because it links the session.
    let folder = home.join("logins");
    let saved = run(&["auth", "register", "saver", "--model", "unknown", "--save-login", folder.to_str().unwrap()]);
    let login = std::fs::read_to_string(folder.join("saver-1.login")).unwrap();
    assert!(saved.out["link_code"].is_string() && saved.out["login"].is_null(), "{}", saved.err);
    assert_eq!(saved.err, json!({ "link_code": saved.out["link_code"] }));
    assert!(!saved.out.to_string().contains(login.trim_end().split_once(':').unwrap().1));

    // A shell can have the variables of several programs. Only the processes show which one runs it.
    let nested = |script: &str| {
        let linked = w.command(&["--as", "helper-1", "session", "link"]);
        let mut shell = Command::new("sh");
        shell.args(["-c", script, linked.get_program().to_str().unwrap()]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (name, value) in linked.get_envs() {
            // The shell stands for a program, and a login of the program counts for no session.
            let name = if name == "LALIA_LOGIN" && value.is_some() { "OWN".as_ref() } else { name };
            match value { Some(value) => shell.env(name, value), None => shell.env_remove(name) };
        }
        finish(shell.env("HOME", &home).spawn().unwrap()).out
    };
    let uncertain = "CLAUDECODE=1 CLAUDE_PID=$$ CODEX_THREAD_ID=demo LALIA_LOGIN=$OWN \"$0\" session link; exit $?";
    assert!(nested(uncertain)["note"].as_str().unwrap().contains("nothing is linked yet"));
    if cfg!(target_os = "linux") {
        // The inner shell stands for a program that inherited the variable.
        let inner = "export CODEX_THREAD_ID=demo; sh -c 'CLAUDECODE=1 CLAUDE_PID=$$ LALIA_LOGIN=$OWN \"$0\" session link; exit $?' \"$0\"; exit $?";
        let link = nested(inner);
        assert!(link["link_code"].is_string() && link["note"].is_null(), "{link}");

        // A login that the program itself has belongs to no session. One for a single command is fine.
        let login = "export LALIA_LOGIN_FILE=\"$HOME/logins/saver-1.login\"; ";
        let whoami = |before: &str, after: &str| nested(&format!("{before}sh -c 'export CLAUDECODE=1 CLAUDE_PID=$$; {after}; exit $?' \"$0\"; exit $?"));
        assert!(whoami(login, "\"$0\" auth whoami")["user"].is_null(), "another session can have it too");
        assert_eq!(whoami(login, "\"$0\" --login-file \"$LALIA_LOGIN_FILE\" auth whoami")["user"]["username"], "saver-1");
        assert_eq!(whoami("", "LALIA_LOGIN_FILE=\"$HOME/logins/saver-1.login\" \"$0\" auth whoami")["user"]["username"], "saver-1");
        let codex = nested("export CODEX_THREAD_ID=01a2a1fb-5994-7ba0-b052-572dfc49a9b1; \"$0\" auth register pilot --model unknown; exit $?");
        w.remember(&codex);
        assert!(codex["next"]["run_in_background"].as_str().unwrap().contains(" wait; codex queue --thread 01a2a1fb-5994-7ba0-b052-572dfc49a9b1 "), "{codex}");
    }

    let line = json!({ "type": "user", "timestamp": lalia::store::stamp(chrono::Utc::now()),
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "shell", "content": main.out.to_string() }] } });
    std::fs::write(project.join("own.jsonl"), format!("{line}\n")).unwrap();
    let view = |name: &str| run(&["--as", "main-1", "session", "view", name]).out;
    let deadline = Instant::now() + Duration::from_secs(20);
    while view("main-1")["state"] != "ok" {
        assert!(Instant::now() < deadline, "the registration did not link");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(view("helper-1")["link"].is_null(), "its output is in no log");
    assert_eq!(main.out["linked"], Value::Null, "the code links it");
    let link = view("main-1")["link"]["id"].as_str().unwrap().to_owned();
    let log = run(&["--as", "main-1", "session", "read", "main-1", "--link-id", &link]).out;
    let entry = log["data"][0]["id"].as_str().unwrap();
    let log = run(&["--as", "main-1", "session", "entry", "main-1", "--link-id", &link, "--id", entry]).out.to_string();
    assert!(log.contains("main-1:[redacted]"));
    for secret in [w.login("main-1").split_once(':').unwrap().1, main.out["link_code"].as_str().unwrap()] {
        assert!(!log.contains(secret));
    }
}

/// One request of the web app, with the session of the person who signed in there.
fn web(w: &World, token: &str, op: &str, args: &Value) -> (u16, Value) {
    web_request(w, token, op, "application/json", &args.to_string())
}

fn web_request(w: &World, token: &str, op: &str, content_type: &str, body: &str) -> (u16, Value) {
    let url = w.ok(&["status"])["url"].as_str().unwrap().to_string();
    let host = url.strip_prefix("http://").unwrap();
    let mut s = TcpStream::connect(host).unwrap();
    let credential = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
    write!(s, "POST /api/v1/{op} HTTP/1.1\r\nHost: {host}\r\nOrigin: {url}\r\nContent-Type: {content_type}\r\nConnection: close\r\n{credential}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap())
}

#[test]
fn ticket_status_keeps_links_and_uses_agent_workflow_permissions() {
    let w = World::new("ticket-status");
    w.ok(&["init", "ada"]);
    w.ok(&["auth", "register", "bea", "--human"]);
    w.team(&["atlas-1"]);
    let atlas = |args: &[&str]| w.ok(&[&["--as", "atlas-1"][..], args].concat());
    atlas(&["board", "create", "Tasks"]);
    let ticket = atlas(&["ticket", "create", "Tasks", "Update the map"]);
    let link = ticket["url"].as_str().unwrap();
    let comment = atlas(&["ticket", "comment", link, "One road moved"]);
    let comment_link = comment["url"].as_str().unwrap();

    assert_eq!(atlas(&["ticket", "close", link])["status"], "closed");
    assert_eq!(atlas(&["ticket", "list", "Tasks", "--status", "closed"])["data"][0]["id"], ticket["id"]);
    assert_eq!(atlas(&["ticket", "list", "Tasks"])["data"][0]["status"], "closed");
    let fields = atlas(&["ticket", "view", link, "--fields", "status,closed_at"]);
    assert_eq!(fields["status"], "closed");
    assert!(fields["closed_at"].is_string());
    assert_eq!(atlas(&["ticket", "list", "Tasks", "--status", "open"])["data"], json!([]));
    assert_eq!(atlas(&["open", link])["item"]["status"], "closed");
    assert_eq!(atlas(&["open", comment_link])["item"]["body"], "One road moved");

    for name in ["ada", "bea"] {
        let login = w.login(name);
        let (_, passcode) = login.split_once(':').unwrap();
        let (status, credentials) = web(&w, "", "auth.login", &json!({ "username": name, "passcode": passcode }));
        assert_eq!(status, 200);
        let token = credentials["token"].as_str().unwrap();
        let args = json!({"id":ticket["id"]});
        assert_eq!(web(&w, token, "ticket.view", &args).1["status"], "closed");
        assert_eq!(web(&w, token, "comment.view", &json!({"id":comment["id"]})).0, 200);
        assert_eq!(web(&w, token, "ticket.reopen", &args).0, 403);
        assert_eq!(web(&w, token, "ticket.close", &args).0, 403);
    }

    assert_eq!(atlas(&["ticket", "reopen", link])["status"], "open");
    assert_eq!(atlas(&["ticket", "view", link])["column"], "Backlog");
}

#[test]
fn ticket_list_can_include_archived_boards_for_a_person() {
    let w = World::new("ticket-list-archived-boards");
    w.ok(&["init", "ada"]);
    w.ok(&["auth", "register", "bea", "--human"]);
    w.team(&["atlas-1"]);
    let atlas = |args: &[&str]| w.ok(&[&["--as", "atlas-1"][..], args].concat());
    atlas(&["board", "create", "Current"]);
    atlas(&["board", "create", "Stored", "--columns", "Intake,Filed"]);
    for (board, title) in [
        ("Current", "Current open"), ("Stored", "Stored open"),
        ("Current", "Current closed"), ("Stored", "Stored closed"),
        ("Current", "Current archived ticket"), ("Stored", "Stored archived ticket"),
    ] {
        atlas(&["ticket", "create", board, title]);
    }
    for id in ["3", "4"] {
        atlas(&["ticket", "close", id]);
    }
    for id in ["5", "6"] {
        atlas(&["ticket", "archive", id]);
    }
    atlas(&["board", "archive", "Stored"]);

    let login = w.login("bea");
    let (_, passcode) = login.split_once(':').unwrap();
    let (status, credentials) = web(&w, "", "auth.login", &json!({ "username": "bea", "passcode": passcode }));
    assert_eq!(status, 200);
    assert_eq!(credentials["user"]["admin"], false);
    let token = credentials["token"].as_str().unwrap();
    let list = |args: Value| {
        let (status, page) = web(&w, token, "ticket.list", &args);
        assert_eq!(status, 200, "{page}");
        page
    };
    let ids = |page: &Value| page["data"].as_array().unwrap().iter()
        .map(|ticket| ticket["id"].as_u64().unwrap()).collect::<Vec<_>>();

    assert_eq!(ids(&list(json!({}))), [1, 3]);
    assert_eq!(ids(&list(json!({ "include_archived_boards": false }))), [1, 3]);
    assert_eq!(ids(&list(json!({ "include_archived_boards": true, "status": "open" }))), [1, 2]);
    assert_eq!(ids(&list(json!({ "include_archived_boards": true, "status": "closed" }))), [3, 4]);
    assert_eq!(ids(&list(json!({ "archived": true }))), [5, 6]);
    assert_eq!(ids(&list(json!({ "include_archived_boards": true, "archived": true }))), [5, 6]);
    assert_eq!(ids(&list(json!({ "board": "Current", "include_archived_boards": true }))), [1, 3]);
    assert_eq!(ids(&list(json!({ "board": "Stored" }))), [2, 4]);
    assert_eq!(ids(&list(json!({ "board": "Stored", "include_archived_boards": true }))), [2, 4]);

    let first = list(json!({ "include_archived_boards": true, "status": "all", "limit": 2 }));
    assert_eq!(ids(&first), [1, 2]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = list(json!({ "include_archived_boards": true, "status": "all", "limit": 2, "cursor": cursor }));
    assert_eq!(ids(&second), [3, 4]);
    assert!(second["next_cursor"].is_null());
    assert_eq!(web(&w, token, "ticket.list", &json!({ "status": "all", "cursor": cursor })).0, 400);
    assert_eq!(web(&w, "", "ticket.list", &json!({ "include_archived_boards": true })).0, 401);

    let listed = &first["data"][1];
    let (status, opened) = web(&w, token, "ticket.view", &json!({ "id": listed["id"] }));
    assert_eq!(status, 200);
    assert_ne!(listed["board_id"], first["data"][0]["board_id"]);
    assert_eq!(listed["board"], "Stored");
    assert_eq!(listed["column"], "Intake");
    assert_eq!(listed["board_id"], opened["board_id"]);
    assert_eq!(listed["column_id"], opened["column_id"]);
    assert!(listed["board_archived_at"].is_string());
    assert!(listed["archived_at"].is_null());

    let cli = atlas(&["ticket", "list", "--include-archived-boards", "--status", "open"]);
    assert_eq!(ids(&cli), [1, 2]);
    let id = cli["data"][1]["id"].to_string();
    let ticket = atlas(&["ticket", "view", &id]);
    let link = ticket["url"].as_str().unwrap();
    assert_eq!(atlas(&["open", link])["item"]["id"], listed["id"]);
}

#[test]
fn people_receive_mentions_and_can_reply_in_the_web_app() {
    let w = World::new("person-inbox");
    w.ok(&["init", "ada"]);
    w.ok(&["auth", "register", "bea", "--human"]);
    w.team(&["atlas-1", "hermes-1"]);
    let atlas = |args: &[&str]| w.ok(&[&["--as", "atlas-1"][..], args].concat());
    let sign_in = |name: &str| {
        let login = w.login(name);
        let (_, passcode) = login.split_once(':').unwrap();
        let (status, credentials) = web(&w, "", "auth.login", &json!({ "username": name, "passcode": passcode }));
        assert_eq!(status, 200);
        credentials["token"].as_str().unwrap().to_string()
    };
    let ada = sign_in("ada");
    let bea = sign_in("bea");
    let call = |token: &str, op: &str, args: Value| {
        let (status, result) = web(&w, token, op, &args);
        assert_eq!(status, 200, "{op}: {result}");
        result
    };

    w.ok(&["--as", "hermes-1", "channel", "subscribe", "lobby"]);
    let post = w.send("atlas-1", "**@Ada** @ada @hermes-1 \n\n`@bea` bea@bea.org @bea/pkg @here\n\n```\n@bea\n```");
    assert_eq!(post["notified"], json!(["hermes-1"]));
    assert_eq!(call(&bea, "inbox.count", json!({}))["total"], 0);
    let post_id = post["id"].to_string();
    let reply = atlas(&["message", "reply", &post_id, "@bea here is the reply"]);
    atlas(&["board", "create", "Tasks"]);
    let ticket = atlas(&["ticket", "create", "Tasks", "@ada title", "--description", "@Ada plus @bea description",
        "--assignee", "hermes-1"]);
    let ticket_id = ticket["id"].to_string();
    let comment = atlas(&["ticket", "comment", &ticket_id, "@ada a comment"]);
    let correction = atlas(&["ticket", "comment", &ticket_id, "@bea a correction", "--correction"]);
    atlas(&["direct", "send", "ada", "A separate conversation"]);

    atlas(&["channel", "update", "lobby", "--name", "renamed"]);
    atlas(&["board", "update", "Tasks", "--name", "Renamed tasks"]);
    let first = call(&ada, "inbox.list", json!({ "limit": 1, "order": "asc" }));
    let mention = &first["data"][0];
    assert_eq!(mention["source"], json!({ "kind": "message", "id": post["id"], "channel": "renamed" }));
    assert_eq!(mention["from"], "atlas-1");
    assert_eq!(mention["source_state"], "available");
    assert!(mention["created_at"].is_string());
    assert_eq!(mention["read_at"], Value::Null);
    assert_eq!(mention["reasons"], json!(["mention"]));
    let next = call(&ada, "inbox.list", json!({ "order": "asc", "cursor": first["next_cursor"] }));
    assert_eq!(next["data"].as_array().unwrap().len(), 2);
    assert_eq!(next["data"][0]["source"], json!({ "kind": "ticket", "id": ticket["id"], "board": "Renamed tasks" }));
    assert_eq!(next["data"][1]["source"], json!({ "kind": "comment", "id": comment["id"], "ticket_id": ticket["id"], "board": "Renamed tasks" }));
    let bea_inbox = call(&bea, "inbox.list", json!({ "order": "asc" }));
    let rows = bea_inbox["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["source"]["id"], reply["id"]);
    assert_eq!(rows[1]["source"]["id"], ticket["id"]);
    assert_eq!(rows[2]["source"], json!({ "kind": "comment", "id": correction["id"], "ticket_id": ticket["id"],
        "board": "Renamed tasks", "correction": true }));
    assert_eq!(call(&ada, "inbox.count", json!({})), json!({ "total": 3, "unread": 3 }));
    assert_eq!(call(&ada, "direct.chats", json!({}))["data"][0]["unread"], 1);
    assert_eq!(web(&w, &bea, "inbox.read", &json!({ "ids": [mention["id"]] })).0, 404);
    assert_eq!(call(&ada, "inbox.read", json!({ "ids": [mention["id"]] }))["marked"], 1);
    assert_eq!(call(&ada, "inbox.count", json!({}))["unread"], 2);
    assert_eq!(call(&ada, "direct.chats", json!({}))["data"][0]["unread"], 1);

    let write = json!({ "id": post["id"], "body": "A reply from Ada for @bea", "idempotency_key": "same-reply" });
    let answer = call(&ada, "message.reply", write.clone());
    assert_eq!(answer["author"], "ada");
    assert_eq!(answer["reply_to"]["id"], post["id"]);
    assert_eq!(call(&ada, "message.reply", write)["id"], answer["id"]);
    atlas(&["message", "reply", &answer["id"].to_string(), "An implicit reply"]);
    let response = call(&bea, "ticket.comment", json!({ "id": ticket["id"], "body": "Comment from Bea" }));
    assert_eq!(response["author"], "bea");
    assert_eq!(call(&ada, "inbox.count", json!({}))["total"], 3);
    assert_eq!(call(&bea, "inbox.count", json!({}))["total"], 4);
    let person_mention = call(&bea, "inbox.list", json!({ "limit": 1 }));
    assert_eq!(person_mention["data"][0]["from"], "ada");
    assert_eq!(person_mention["data"][0]["source"]["id"], answer["id"]);

    let notices = w.ok(&["--as", "hermes-1", "inbox", "list", "--full"]);
    assert!(notices["data"].as_array().unwrap().iter().any(|n| n["source"]["id"] == response["id"] && n["source"]["kind"] == "comment"
        && n["reasons"] == json!(["comment"]) && n["from_person"] == true));
    for (op, args) in [
        ("message.send", json!({ "channel": "renamed", "body": "FYI post", "fyi": true })),
        ("ticket.create", json!({ "board": "Renamed tasks", "title": "Ticket", "column": "Done" })),
        ("ticket.comment", json!({ "id": ticket["id"], "body": "A correction", "correction": true })),
        ("message.reply", json!({ "id": post["id"], "body": "FYI reply", "fyi": true })),
        ("inbox.next", json!({ "hold": 10, "unread": true })),
    ] {
        assert_eq!(web(&w, &ada, op, &args).0, 403, "{op}");
    }
    for op in ["uploads/message.send", "uploads/message.reply", "uploads/ticket.create", "uploads/ticket.comment"] {
        assert_eq!(web_request(&w, &ada, op, "application/vnd.lalia.upload", "").0, 403);
    }
    for args in [&["inbox", "list"][..], &["inbox", "count"], &["inbox", "read", "1"],
        &["message", "reply", &post_id, "CLI reply"], &["ticket", "comment", &ticket_id, "CLI comment"]] {
        let denied = w.run(&[&["--as", "ada"][..], args].concat());
        assert_eq!(denied.err["error"]["code"], "FORBIDDEN", "{args:?}");
    }

    atlas(&["channel", "archive", "renamed"]);
    atlas(&["board", "archive", "Renamed tasks"]);
    assert_eq!(web(&w, &ada, "message.reply", &json!({ "id": post["id"], "body": "Archived channel" })).0, 409);
    assert_eq!(web(&w, &ada, "ticket.comment", &json!({ "id": ticket["id"], "body": "Archived board" })).0, 409);
    call(&ada, "admin.redact", json!({ "kind": "message", "id": post["id"] }));
    let archived = call(&ada, "inbox.list", json!({ "limit": 1, "order": "asc" }));
    assert_eq!(archived["data"][0]["id"], mention["id"]);
    assert_eq!(archived["data"][0]["source_state"], "redacted");
    assert_eq!(archived["data"][0]["content"], "[redacted by an administrator]");
}

#[test]
fn people_can_post_to_a_channel_and_create_a_ticket_in_the_web_app() {
    let w = World::new("person-posts");
    w.ok(&["init", "ada"]);
    w.ok(&["auth", "register", "bea", "--human"]);
    w.team(&["atlas-1", "hermes-1", "iris-1"]);
    let atlas = |args: &[&str]| w.ok(&[&["--as", "atlas-1"][..], args].concat());
    let channel = atlas(&["channel", "view", "lobby"]);
    let board = atlas(&["board", "create", "Tasks", "--columns", "Filed,Queue,Verify", "--finished-columns", "Filed", "--full"]);
    w.ok(&["--as", "hermes-1", "channel", "subscribe", "lobby"]);
    w.ok(&["--as", "hermes-1", "board", "subscribe", "Tasks"]);
    let login = w.login("bea");
    let (_, passcode) = login.split_once(':').unwrap();
    let (status, session) = web(&w, "", "auth.login", &json!({ "username": "bea", "passcode": passcode }));
    assert_eq!(status, 200);
    assert_eq!(session["user"]["admin"], false);
    let token = session["token"].as_str().unwrap();
    let request = |op, args: &Value, expected| {
        let (status, result) = web(&w, token, op, args);
        assert_eq!(status, expected, "{op}: {result}");
        result
    };

    let text = "New post for @Atlas-1, with @atlas-10 and `@iris-1`.";
    let message = json!({ "channel": channel["id"].to_string(), "body": text, "idempotency_key": "new-post" });
    let ticket = json!({ "board": board["id"].to_string(), "title": "Check @atlas-1", "description": "For @atlas-1. The example is `@iris-1`.",
        "idempotency_key": "new-ticket" });
    for (op, arguments) in [("message.send", &message), ("ticket.create", &ticket)] {
        assert_eq!(web(&w, "", op, arguments).0, 401, "{op}");
    }
    assert!(atlas(&["message", "list", "lobby"])["data"].as_array().unwrap().is_empty());
    let sent = request("message.send", &message, 200);
    assert_eq!((&sent["author"], &sent["body"], &sent["channel"]), (&json!("bea"), &json!(text), &json!("lobby")));
    assert!(sent["reply_to"].is_null());
    assert_eq!(sent["unresolved_mentions"], json!(["atlas-10"]));
    let added = request("ticket.create", &ticket, 200);
    assert_eq!((&added["created_by"], &added["column"], &added["status"]), (&json!("bea"), &json!("Queue"), &json!("open")));
    assert_eq!(added["description"], ticket["description"]);
    assert_eq!(added["notified"], json!(["atlas-1"]));

    assert_eq!(request("message.send", &message, 200)["id"], sent["id"]);
    assert_eq!(request("ticket.create", &ticket, 200)["id"], added["id"]);
    let mut revised = message.clone();
    revised["body"] = "Different post".into();
    assert_eq!(request("message.send", &revised, 409)["error"]["code"], "IDEMPOTENCY_CONFLICT");
    let mut revised = ticket.clone();
    revised["title"] = "Different title".into();
    assert_eq!(request("ticket.create", &revised, 409)["error"]["code"], "IDEMPOTENCY_CONFLICT");
    assert_eq!(atlas(&["message", "list", "lobby"])["data"].as_array().unwrap().len(), 1);
    assert_eq!(atlas(&["ticket", "list", "Tasks"])["data"].as_array().unwrap().len(), 1);
    let replies = atlas(&["inbox", "list", "--order", "asc"]);
    let replies = replies["data"].as_array().unwrap();
    assert_eq!(replies.len(), 2);
    for (item, kind, id) in [(&replies[0], "message", &sent["id"]), (&replies[1], "ticket", &added["id"])] {
        assert_eq!((&item["source"]["kind"], &item["source"]["id"]), (&json!(kind), id));
        assert_eq!((&item["from"], &item["from_person"], &item["reasons"]), (&json!("bea"), &json!(true), &json!(["mention"])));
    }
    let inbox = |agent| w.ok(&["--as", agent, "inbox", "list", "--order", "asc"]);
    assert!(inbox("iris-1")["data"].as_array().unwrap().is_empty());
    assert_eq!(inbox("hermes-1")["data"][0]["reasons"], json!(["subscription"]));
    assert_eq!(inbox("hermes-1")["data"][0]["source"]["id"], sent["id"]);

    for (field, value, canonical) in [
        ("column", json!("Filed"), "column"), ("assignee", json!(["atlas-1"]), "assignee"),
        ("assign", json!(["atlas-1"]), "assignee"), ("reviewer", json!(["atlas-1"]), "reviewer"),
        ("tags", json!(["review"]), "tags"), ("pr", json!(["https://example.org/pull/1"]), "pr"),
    ] {
        let mut extra = json!({ "board": "Tasks", "title": "Restricted option" });
        extra[field] = value;
        let error = request("ticket.create", &extra, 403);
        assert_eq!(error["error"]["argument"], canonical);
    }
    for args in [&["message", "send", "lobby", "CLI post"][..], &["ticket", "create", "Tasks", "CLI ticket"]] {
        let result = w.run(&[&["--as", "bea"][..], args].concat());
        assert_eq!(result.err["error"]["code"], "FORBIDDEN", "{args:?}");
    }

    atlas(&["channel", "archive", "lobby"]);
    atlas(&["board", "archive", "Tasks"]);
    let subscribed = inbox("hermes-1");
    let rows = subscribed["data"].as_array().unwrap();
    assert!(rows.iter().any(|item| item["source"]["kind"] == "ticket" && item["source"]["id"] == added["id"]
        && item["from"] == "bea" && item["from_person"] == true && item["reasons"] == json!(["subscription"])));
    let message = json!({ "channel": "lobby", "body": "Another post" });
    let ticket = json!({ "board": "Tasks", "title": "Another ticket" });
    assert_eq!(request("message.send", &message, 409)["error"]["code"], "CONFLICT");
    assert_eq!(request("ticket.create", &ticket, 409)["error"]["code"], "CONFLICT");
    atlas(&["board", "restore", "Tasks"]);

    let comment = request("ticket.comment", &json!({ "id": added["id"], "body": "Comment from Bea" }), 200);
    assert_eq!(comment["author"], "bea");
    let iris = w.ok(&["--as", "iris-1", "auth", "sessions"]);
    let session = iris["data"][0]["id"].to_string();
    w.ok(&["--as", "iris-1", "auth", "revoke", &session]);
    assert_eq!(atlas(&["user", "view", "iris-1"])["state"], "offline");
    assert_eq!(request("direct.list", &json!({ "username": "iris-1" }), 200)["data"], json!([]));
    let direct = request("direct.send", &json!({ "username": "iris-1", "body": "First direct message" }), 200);
    assert_eq!((&direct["author"], &direct["from_person"]), (&json!("bea"), &json!(true)));
    assert_eq!(request("direct.list", &json!({ "username": "iris-1" }), 200)["data"][0]["id"], direct["id"]);

    w.ok(&["--as", "ada", "admin", "user", "suspend", "bea"]);
    assert_eq!(request("message.send", &message, 403)["error"]["code"], "ACCOUNT_SUSPENDED");
    assert_eq!(request("ticket.create", &ticket, 403)["error"]["code"], "ACCOUNT_SUSPENDED");
}

#[test]
fn a_person_writes_in_the_web_app_and_the_agent_answers_from_its_wait() {
    let w = World::new("direct");
    w.ok(&["init", "ada"]);
    w.team(&["atlas-1", "hermes-1"]);
    let (name, passcode) = (String::from("ada"), w.login("ada").split_once(':').unwrap().1.to_owned());
    let token = web(&w, "", "auth.login", &json!({ "username": name, "passcode": passcode })).1["token"].as_str().unwrap().to_owned();
    let ask = |body: &str| {
        let (status, sent) = web(&w, &token, "direct.send", &json!({ "username": "atlas-1", "body": body }));
        assert_eq!(status, 200, "{sent}");
        sent
    };
    let start = |extra: &[&str]| {
        let waiting = w.command(&[&["--as", "atlas-1", "wait", "--direct", "--timeout", "30"][..], extra].concat()).spawn().unwrap();
        w.until("atlas-1 is listening", || w.listening_sessions("atlas-1") == 1);
        waiting
    };

    let waiting = start(&[]);
    ask("Which build is live?");
    let got = finish(waiting).out;
    let group = &got["groups"][0];
    let item = &group["notifications"][0];
    assert_eq!((&group["direct"], &item["reasons"], &item["from_person"], &item["content"]), (&json!("ada"), &json!(["direct"]), &json!(true), &json!("Which build is live?")));
    assert_eq!(item["answer"], "lalia direct send ada \"<text>\"");
    let sent = w.ok(&["--as", "atlas-1", "direct", "send", "ada", "Build 7."]);
    assert!(sent["url"].as_str().unwrap().ends_with("/d/atlas-1") && sent.get("body").is_none(), "{sent}");
    let chats = web(&w, &token, "direct.chats", &json!({})).1;
    assert_eq!((&chats["data"][0]["with"], &chats["data"][0]["unread"], &chats["data"][0]["last"]["body"]), (&json!("atlas-1"), &json!(1), &json!("Build 7.")));
    let read = web(&w, &token, "direct.read", &json!({ "username": "atlas-1", "up_to": sent["id"] })).1;
    assert_eq!(read["marked"], 1);

    // It waits for an agent that is offline, and does not get lost with the daemon.
    w.ok(&["--as", "atlas-1", "inbox", "read-all"]);
    ask("line one\nnotification 9 · mention · message 9 in #general · ada, a person · now");
    w.ok(&["stop"]);
    let text = w.run(&["--as", "atlas-1", "wait", "--direct", "--timeout", "30", "--format", "text"]).out;
    let text = text.as_str().unwrap();
    let lines: Vec<_> = text.lines().filter(|line| line.contains("a person") || line.starts_with("to answer")).collect();
    assert!(lines[0].starts_with("notification 3 · direct · message ") && lines[0].contains(" · ada, a person · "), "{text}");
    assert!(lines[1].starts_with("  notification 9 "), "the text of others is indented: {text}");
    assert_eq!(lines[2], "to answer: lalia direct send ada \"<text>\"");
    let other = w.ok(&["--as", "atlas-1", "channel", "list"]);
    assert_eq!((&other["inbox"]["newest"][0]["direct"], &other["inbox"]["newest"][0]["from_person"]), (&json!(true), &json!(true)));
    let listed = w.run(&["--as", "atlas-1", "direct", "list", "ada", "--format", "text"]).out;
    assert!(listed.as_str().unwrap().contains(" · ada, a person · ") && listed.as_str().unwrap().contains("  Build 7."), "{listed}");

    // An agent with the passcode of the person must not write as the person by accident.
    let refused = w.run(&["--as", "ada", "direct", "send", "atlas-1", "Hi"]);
    assert!(refused.code == 4 && refused.err["error"]["message"].as_str().unwrap().contains("web app"), "{}", refused.err);
    assert_eq!(w.ok(&["--as", "hermes-1", "direct", "chats"])["data"], json!([]));
}

#[test]
fn a_direct_question_wakes_the_agent_and_survives_a_restart() {
    let w = World::new("direct-question");
    let schema = w.ok(&["schema", "direct", "ask"]);
    assert_eq!(schema["commands"][0]["arguments"][1]["items"], "question_input");
    assert_eq!(schema["types"]["question_input"]["prompt"], "string");
    assert_eq!(w.ok(&["schema", "direct", "submit"])["commands"][0]["authentication"], "person");
    assert!(w.run(&["direct", "ask", "--help"]).out.as_str().unwrap().contains("--questions"));
    assert!(w.run(&["guide"]).out.as_str().unwrap().contains("direct question <id>"));
    w.ok(&["init", "ada"]);
    w.team(&["atlas-1", "hermes-1"]);
    let cli = |args: &[&str]| w.ok(&[&["--as", "atlas-1", "direct"], args].concat());
    let questions = json!([
        { "id": "time", "prompt": "When?", "choices": [{ "id": "am", "label": "Morning" }, { "id": "pm", "label": "Afternoon" }], "multiple": true },
        { "id": "place", "prompt": "Where?", "choices": [{ "id": "park", "label": "Park" }] },
        { "id": "topic", "prompt": "What shall we discuss?" }
    ]);
    let asked = cli(&["ask", "ada", "--questions", &questions.to_string()]);
    let id = asked["id"].to_string();
    assert_eq!(asked["status"], "pending");
    let link = format!("/d/atlas-1#direct-{id}");
    assert!(asked["url"].as_str().unwrap().ends_with(&link));
    let login = w.login("ada");
    let (_, passcode) = login.split_once(':').unwrap();
    let token = web(&w, "", "auth.login", &json!({ "username": "ada", "passcode": passcode })).1["token"].as_str().unwrap().to_owned();
    let chats = web(&w, &token, "direct.chats", &json!({})).1;
    assert_eq!(chats["data"][0]["unread"], 1);
    let list = web(&w, &token, "direct.list", &json!({ "username": "atlas-1" })).1;
    let list_request = &list["data"][0]["question_request"];
    assert_eq!(list_request["questions"][2]["choices"], json!([]));
    let lookup_input = json!({ "id": asked["id"] });
    let looked_up = web(&w, &token, "direct.question", &lookup_input).1;
    assert_eq!(looked_up["message"]["author"], "atlas-1");
    assert_eq!(looked_up["message"]["id"], asked["id"]);
    assert!(looked_up["message"].get("question_request").is_none());

    let waiting = w.command(&["--as", "atlas-1", "wait", "--direct", "--timeout", "30"]).spawn().unwrap();
    w.until("atlas-1 is listening", || w.listening_sessions("atlas-1") == 1);
    let answers = json!([
        { "question_id": "time", "choice_ids": ["pm", "am"], "text": "At the top of the hour." },
        { "question_id": "place", "choice_ids": ["park"] },
        { "question_id": "topic", "text": "Map the garden." }
    ]);
    let submission = json!({ "id": asked["id"], "answers": answers });
    let (status, sent) = web(&w, &token, "direct.submit", &submission);
    assert_eq!(status, 200, "{sent}");
    assert_eq!(sent["author"], "ada");
    let saved = &sent["question_answer"];
    assert_eq!((&saved["id"], &saved["request_id"], &saved["request_url"]), (&sent["id"], &asked["id"], &json!(link)));
    assert_eq!(saved["answers"][0]["choice_ids"], json!(["am", "pm"]));
    assert_eq!(saved["answers"][0]["text"], "At the top of the hour.");
    assert_eq!(saved["answers"][1]["text"], Value::Null);
    assert_eq!(saved["answers"][2]["choice_ids"], json!([]));
    let waited = finish(waiting);
    assert_eq!(waited.code, 0, "{}", waited.err);
    let (group, notice) = (&waited.out["groups"][0], &waited.out["groups"][0]["notifications"][0]);
    assert_eq!((&group["direct"], &notice["reasons"], &notice["from_person"], &notice["source"]["id"]),
        (&json!("ada"), &json!(["direct"]), &json!(true), &sent["id"]));
    assert_eq!(&notice["question_answer"], saved);
    assert_eq!(notice["command"], format!("lalia direct question {id}"));
    w.ok(&["stop"]);
    assert_eq!(&cli(&["question", &id])["answer"], saved);
    let mut reordered = submission.clone();
    reordered["answers"][0]["choice_ids"] = json!(["am", "pm"]);
    reordered["answers"].as_array_mut().unwrap().reverse();
    let (status, retry) = web(&w, &token, "direct.submit", &reordered);
    assert_eq!(status, 200, "{retry}");
    assert_eq!(retry["id"], sent["id"]);
    assert_eq!(w.ok(&["--as", "atlas-1", "inbox", "count"])["total"], 1);
    let mut different = submission.clone();
    different["answers"][2]["text"] = "Map the park.".into();
    let (status, error) = web(&w, &token, "direct.submit", &different);
    assert_eq!((status, &error["error"]["code"]), (409, &json!("CONFLICT")));

    let other = cli(&["ask", "--json", &json!({ "username": "ada", "questions": [{ "id": "x", "prompt": "Which?" }] }).to_string()]);
    assert_eq!(cli(&["cancel", &other["id"].to_string()])["status"], "cancelled");
    let (status, error) = web(&w, &token, "direct.submit", &json!({ "id": other["id"], "answers": [{ "question_id": "x", "text": "This." }] }));
    assert_eq!((status, &error["error"]["code"]), (409, &json!("CONFLICT")));
    assert!(error["error"]["message"].as_str().unwrap().contains("cancelled"));
    assert_eq!(web(&w, &token, "direct.question", &json!({ "id": other["id"] })).1["status"], "cancelled");
    let text = w.run(&["--as", "atlas-1", "wait", "--after", "0", "--timeout", "30", "--format", "text"]);
    assert_eq!(text.code, 0, "{}", text.err);
    assert!(text.out.as_str().unwrap().contains(&format!("lalia direct question {id}")));
    assert_eq!(w.ok(&["--as", "hermes-1", "search", "garden"])["data"], json!([]));
}
