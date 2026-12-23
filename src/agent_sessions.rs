//! Link an account to a harness log without storing transcript text or broadcasting it.

mod claude;
mod opencode;
mod monitor;

pub(crate) use opencode::opencode_id;
pub(crate) use monitor::Monitor;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid, not_found};
use crate::registry;
use crate::registry::Args;
use crate::store::{activity, feedback};
use crate::store::{Actor, Store, secret, stamp};
use crate::transcripts::{self, Location, Outline};

// Give the harness a fixed window to append the result and any delayed projections.
// Do not make any transcript readable under this binding until the window closes.
const DISCOVERY_WINDOW: TimeDelta = TimeDelta::seconds(12);
const SCAN_RETRY_WINDOW: TimeDelta = TimeDelta::minutes(1);

#[derive(Clone)]
struct Pending {
    code: String,
    issued: DateTime<Utc>,
    session: i64,
}

#[derive(PartialEq, Eq)]
struct Link {
    id: String,
    linked_at: String,
    location: Location,
}

impl Link {
    fn json(&self) -> Value {
        json!({ "id": self.id, "harness": "claude", "session": transcripts::safe_label(&self.location.session),
            "subagent": self.location.subagent.as_deref().map(transcripts::safe_label), "linked_at": self.linked_at })
    }
}

fn hidden_feedback(store: &Store, reader: &Actor, link: &Link) -> Res<Option<transcripts::Hidden>> {
    (!reader.human).then(|| Ok(transcripts::Hidden::new(feedback::repeats(&store.db(), &link.location)?))).transpose()
}

pub(crate) struct Sessions {
    home: Option<PathBuf>,
    pending: Mutex<HashMap<i64, Pending>>,
    looking: Mutex<()>,
}

impl Sessions {
    pub fn new() -> Self {
        Self {
            home: std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()),
            pending: Mutex::default(),
            looking: Mutex::default(),
        }
    }

    pub fn call(&self, store: &Store, token: Option<&str>, op: &str, input: Value) -> Res<Value> {
        let actor = store.authenticate_command(token)?;
        let command = registry::find(op).ok_or_else(|| not_found("Session operation"))?;
        if op == "session.link" {
            if actor.human {
                return Err(Error::new("FORBIDDEN", "Only an agent can request a session link."));
            }
            let args = registry::validate(command, input)?.args;
            let home = self.home.as_ref().ok_or_else(|| Error::new("CONFLICT", "The daemon has no transcript home."))?;
            let issued = Utc::now();
            let mut opencode = None;
            if let Some(session) = args.opt("opencode_session") {
                if !opencode_id(session) {
                    return Err(invalid("Give a local OpenCode session ID.").with("argument", "opencode_session"));
                }
                let found = opencode::Server::local(home).and_then(|server| server.session(session)).is_some();
                opencode = Some(found);
                if found {
                    store.db().execute(
                        "INSERT INTO opencode_links (user_id, link_id, session, linked_at)
                         SELECT ?1, ?2, ?3, ?4 WHERE EXISTS
                         (SELECT 1 FROM sessions s JOIN users u ON u.id = s.user_id
                          WHERE s.id = ?5 AND u.id = ?1 AND s.revoked_at IS NULL AND u.suspended_at IS NULL)",
                        params![actor.id, secret(), session, stamp(issued), actor.session],
                    )?;
                }
            }
            let code = secret();
            self.pending.lock().expect("session links mutex").insert(actor.id, Pending {
                code: code.clone(), issued, session: actor.session,
            });
            let mut result = json!({ "link_code": code });
            if let Some(found) = opencode {
                result["opencode"] = if found { "state_only" } else { "not_found" }.into();
                result["note"] = if found {
                    "Lalia shows the state of this OpenCode session, but cannot read its log. Only if Claude Code started the session can the log become available."
                } else {
                    "The local OpenCode service did not confirm this session, so Lalia did not link its state or its log. Only if Claude Code started the session can the link still succeed."
                }.into();
            }
            return Ok(result);
        }
        if (op == "session.unlink" && !(actor.human && actor.admin)) || (actor.human && !actor.admin) {
            return Err(Error::new("FORBIDDEN", "Agents and human administrators can read transcripts. Only a human administrator can unlink them."));
        }
        let args = registry::validate(command, input)?.args;
        if op == "session.around" {
            return self.around(store, &actor, &args);
        }
        let username = args.str("username").trim_start_matches('@');
        let user: i64 = store.db().query_row("SELECT id FROM users WHERE name = ?1 AND kind = 'agent'", [username], |r| r.get(0))
            .optional()?.ok_or_else(|| not_found("Agent"))?;
        if op == "session.view" {
            let claude = load(store, user, None)?;
            let native = store.db().query_row(
                "SELECT link_id, session, linked_at FROM opencode_links WHERE user_id = ?1
                 ORDER BY linked_at DESC, rowid DESC LIMIT 1", [user],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            ).optional()?;
            if let Some((id, session, at)) = native && claude.as_ref().is_none_or(|link| link.linked_at < at) {
                return Ok(json!({ "link": { "id": id, "harness": "opencode", "session": transcripts::safe_label(&session),
                    "subagent": null, "linked_at": at }, "state": "state_only" }));
            }
            let present = claude.as_ref().is_some_and(|link| self.home.as_ref().is_some_and(|home| link.location.open(home).is_ok()));
            return Ok(json!({ "link": claude.as_ref().map(Link::json), "state": if present { "ok" } else { "missing" } }));
        }
        let link = load(store, user, Some(args.str("link_id")))?;
        if op == "session.unlink" {
            let mut pending = self.pending.lock().expect("session links mutex");
            // Re-linking the same file records another link. Unlink all pointers
            // to that file for this account so an older pointer cannot expose it.
            let deleted = if let Some(link) = link {
                store.db().execute("DELETE FROM transcript_links WHERE user_id = ?1 AND device = ?2 AND inode = ?3",
                    params![user, link.location.device, link.location.inode])?
            } else {
                store.db().execute("DELETE FROM opencode_links WHERE user_id = ?1 AND session =
                    (SELECT session FROM opencode_links WHERE user_id = ?1 AND link_id = ?2)", params![user, args.str("link_id")])?
            };
            if deleted == 0 {
                return Err(changed());
            }
            pending.remove(&user);
            return Ok(json!({ "unlinked": true }));
        }
        let Some(link) = link else {
            return Err(if native(store, user, Some(args.str("link_id")))? {
                Error::new("CONFLICT", "Lalia can show the state of this OpenCode session, but cannot read its log.")
            } else {
                changed()
            });
        };
        let mut file = self.home.as_ref().and_then(|home| link.location.open(home).ok()).ok_or_else(|| not_found("Transcript"))?;
        let outline = Outline { args: &args, username, link_id: &link.id, hidden: hidden_feedback(store, &actor, &link)? };
        let answer = match op {
            "session.read" => transcripts::read(&mut file, &outline),
            "session.entry" => transcripts::entry(&mut file, &outline),
            _ => Err(not_found("Session operation")),
        }?;
        if load(store, user, Some(&link.id))?.is_none() {
            return Err(changed());
        }
        Ok(answer)
    }

    fn around(&self, store: &Store, actor: &Actor, args: &Args) -> Res<Value> {
        let moment = activity::moment(store, args)?;
        let reply = |state: &str, reason: Option<&str>, link: Option<&Link>, page: Option<Value>, candidates: Vec<Value>, next: Option<&str>| {
            json!({ "username": moment.username, "at": stamp(moment.at), "state": state, "reason": reason,
                "link": link.map(Link::json), "page": page, "candidates": candidates, "next_candidate": next })
        };
        let missing = |reason| Ok(reply("missing", Some(reason), None, None, vec![], None));
        let Some(home) = &self.home else { return missing("The daemon has no transcript home.") };
        // Only one whole-file lookup at a time; tail reads and ordinary commands
        // keep running on separate blocking workers without this lock.
        let _scan = self.looking.try_lock().map_err(|_| Error::new("CONFLICT", "A transcript time lookup is running. Try again shortly."))?;
        let explicit = args.opt("link_id");
        let links = list(store, moment.user, explicit)?;
        if explicit.is_some() && links.is_empty() {
            if native(store, moment.user, explicit)? {
                return missing("Lalia can show the state of this OpenCode session, but cannot read its log.");
            }
            return Err(changed());
        }
        let mut unavailable = HashSet::new();
        let mut covering = Vec::new();
        let mut seen = HashSet::new();
        for link in &links {
            let identity = (link.location.device, link.location.inode);
            if seen.contains(&identity) {
                continue;
            }
            let Ok(mut file) = link.location.open(home) else {
                unavailable.insert(identity);
                continue;
            };
            seen.insert(identity);
            unavailable.remove(&identity);
            if let Some(anchor) = transcripts::locate(&mut file, &moment)? {
                covering.push((link, anchor));
            }
        }
        if list(store, moment.user, explicit)? != links {
            return Err(changed());
        }
        let unavailable = !unavailable.is_empty();
        if covering.is_empty() {
            return missing(if unavailable { "A linked transcript file is gone or unavailable." }
                else if explicit.is_none() && native(store, moment.user, None)? {
                    "No readable log covers this time. This agent has a linked OpenCode session, and Lalia can show only the state of that session."
                } else { "No linked session covers this time." });
        }
        let mut confirmed = covering.iter().filter(|(_, anchor)| anchor.confirmed);
        let unique_match = confirmed.next().filter(|_| confirmed.next().is_none());
        let selected = unique_match.or_else(|| (covering.len() == 1 && !unavailable).then(|| &covering[0]));
        if let Some((link, anchor)) = selected {
            let mut file = link.location.open(home).map_err(|_| not_found("Transcript"))?;
            let outline = Outline { args, username: &moment.username, link_id: &link.id, hidden: hidden_feedback(store, &actor, &link)? };
            let page = transcripts::around(&mut file, *anchor, &outline)?;
            if load(store, moment.user, Some(&link.id))?.is_none() {
                return Err(changed());
            }
            return Ok(reply("ok", None, Some(link), Some(page), vec![], None));
        }
        let start = if let Some(after) = args.opt("candidate_after") {
            covering.iter().position(|(link, _)| link.id == after).ok_or_else(changed)? + 1
        } else {
            0
        };
        let end = (start + 16).min(covering.len());
        let candidates = covering[start..end].iter().map(|(link, _)| link.json()).collect();
        let next = (end < covering.len()).then(|| covering[end - 1].0.id.as_str());
        let reason = if unavailable { "A linked log is unavailable. Choose a candidate to inspect it." }
            else { "More than one session covers this time. Choose a candidate with --link-id." };
        Ok(reply("ambiguous", Some(reason), None, None, candidates, next))
    }

    pub fn scan(&self, store: &Store) -> Res<()> {
        self.scan_due(store, Utc::now())
    }

    fn scan_due(&self, store: &Store, now: DateTime<Utc>) -> Res<()> {
        let Some(home) = &self.home else { return Ok(()) };
        let active = {
            let mut pending = self.pending.lock().expect("session links mutex");
            pending.retain(|_, p| now - p.issued < DISCOVERY_WINDOW + SCAN_RETRY_WINDOW);
            pending.iter().filter(|(_, p)| now - p.issued >= DISCOVERY_WINDOW)
                .map(|(&user, p)| (p.code.clone(), (user, p.clone()))).collect::<HashMap<_, _>>()
        };
        let Some(first) = active.values().map(|(_, p)| p.issued).min() else { return Ok(()) };
        let mut matches = HashMap::<i64, Location>::new();
        let mut ambiguous = HashSet::new();
        let mut incomplete = false;
        // A file's mtime may lag the realtime clock by a filesystem tick. Use it
        // only to narrow the search; the result record itself still must be new.
        let since = SystemTime::from(first) - Duration::from_secs(1);
        let first_record = DateTime::from_timestamp_millis(first.timestamp_millis()).expect("valid issuance time");
        transcripts::candidates(home, since, |location, mut file| {
            let Ok(codes) = transcripts::codes(&mut file, first_record) else {
                incomplete = true;
                return;
            };
            for (code, at) in codes {
                if let Some((user, p)) = active.get(&code)
                    && at.timestamp_millis() >= p.issued.timestamp_millis()
                    && at.timestamp_millis() < (p.issued + DISCOVERY_WINDOW).timestamp_millis()
                {
                    if let Some(previous) = matches.insert(*user, location.clone()) && previous != location {
                        ambiguous.insert(*user);
                    }
                }
            }
        });
        if incomplete {
            return Ok(());
        }
        let mut pending = self.pending.lock().expect("session links mutex");
        for (user, request) in active.into_values() {
            if !pending.get(&user).is_some_and(|current| current.code == request.code) {
                continue;
            }
            if !ambiguous.contains(&user) && let Some(location) = matches.remove(&user) {
                let db = store.db();
                db.execute(
                    "INSERT INTO transcript_links (user_id, link_id, project, session, subagent, device, inode, linked_at)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
                       WHERE EXISTS (SELECT 1 FROM sessions s JOIN users u ON u.id = s.user_id
                                      WHERE s.id = ?9 AND u.id = ?1 AND s.revoked_at IS NULL AND u.suspended_at IS NULL)",
                    params![user, secret(), location.project, location.session, location.subagent,
                         location.device, location.inode, stamp(request.issued), request.session],
                )?;
            }
            pending.remove(&user);
        }
        Ok(())
    }
}

fn changed() -> Error {
    Error::new("CONFLICT", "The linked session changed. Reload the session link.")
}

/// Whether the account has an OpenCode link. Such a link gives state but no log.
fn native(store: &Store, user: i64, id: Option<&str>) -> Res<bool> {
    Ok(store.db().query_row("SELECT EXISTS (SELECT 1 FROM opencode_links WHERE user_id = ?1 AND (?2 IS NULL OR link_id = ?2))",
        params![user, id], |r| r.get(0))?)
}

fn load(store: &Store, user: i64, id: Option<&str>) -> Res<Option<Link>> {
    Ok(store.db().query_row(
        "SELECT link_id, linked_at, project, session, subagent, device, inode
         FROM transcript_links WHERE user_id = ?1 AND (?2 IS NULL OR link_id = ?2)
         ORDER BY linked_at DESC, rowid DESC LIMIT 1",
        params![user, id], link_row).optional()?)
}

fn list(store: &Store, user: i64, id: Option<&str>) -> Res<Vec<Link>> {
    let db = store.db();
    let mut query = db.prepare("SELECT link_id, linked_at, project, session, subagent, device, inode
        FROM transcript_links WHERE user_id = ?1 AND (?2 IS NULL OR link_id = ?2)
        ORDER BY linked_at DESC, rowid DESC")?;
    let links = query.query_map(params![user, id], link_row)?;
    Ok(links.collect::<Result<Vec<_>, _>>()?)
}

fn link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Link> {
    Ok(Link {
        id: r.get(0)?, linked_at: r.get(1)?,
        location: Location { project: r.get(2)?, session: r.get(3)?, subagent: r.get(4)?, device: r.get(5)?, inode: r.get(6)? },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_code_in_two_transcripts_cannot_link_either() {
        let home = std::env::temp_dir().join(format!("lalia-session-{}", secret()));
        let project = home.join(".claude/projects/demo");
        let subagents = project.join("parent/subagents");
        fs::create_dir_all(&subagents).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let registration = store.register("atlas", false).unwrap();
        let user = registration.user["id"].as_i64().unwrap();
        let sessions = Sessions { home: Some(home.clone()), pending: Mutex::default(), looking: Mutex::default() };
        let code = sessions.call(&store, Some(&registration.token), "session.link", json!({})).unwrap();
        let issued = sessions.pending.lock().unwrap()[&user].issued;
        let record = |at, block| json!({
            "type": "user", "timestamp": stamp(at), "message": { "content": [block] },
        });
        let untrusted = record(issued, json!({ "type": "text", "text": code.to_string() }));
        fs::write(project.join("prompt.jsonl"), format!("{untrusted}\n")).unwrap();

        let result = |at| record(at, json!({ "type": "tool_result", "tool_use_id": "tool-1", "content": code.to_string() }));
        let parent = project.join("parent.jsonl");
        let child = subagents.join("agent-child.jsonl");
        fs::write(&parent, format!("{}\n", result(issued + TimeDelta::seconds(1)))).unwrap();
        sessions.scan_due(&store, issued + TimeDelta::seconds(7)).unwrap();
        assert!(load(&store, user, None).unwrap().is_none(), "the early parent result is not published");
        assert!(sessions.pending.lock().unwrap().contains_key(&user));
        fs::write(&child, format!("{}\n", result(issued + TimeDelta::seconds(9)))).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(load(&store, user, None).unwrap().is_none());
        assert!(!sessions.pending.lock().unwrap().contains_key(&user));
        fs::remove_file(parent).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(load(&store, user, None).unwrap().is_none(), "an ambiguous code cannot later be replayed");
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn an_opencode_link_offers_state_but_no_log() {
        let home = std::env::temp_dir().join(format!("lalia-native-{}", secret()));
        fs::create_dir_all(&home).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let agent = store.register_role("atlas").unwrap();
        let sessions = Sessions { home: Some(home.clone()), pending: Mutex::default(), looking: Mutex::default() };
        let call = |op, args| sessions.call(&store, Some(&agent.token), op, args);
        store.db().execute("INSERT INTO opencode_links (user_id, link_id, session, linked_at) VALUES (?1, 'native', 'ses_demo', ?2)",
            params![agent.user["id"].as_i64(), stamp(Utc::now())]).unwrap();
        let view = call("session.view", json!({ "username": "atlas-1" })).unwrap();
        assert_eq!((&view["state"], &view["link"]["harness"]), (&json!("state_only"), &json!("opencode")));
        let read = call("session.read", json!({ "username": "atlas-1", "link_id": "native" })).err().unwrap();
        assert_eq!(read.code, "CONFLICT");
        assert!(read.message.contains("cannot read its log"));
        for link in [None, Some("native")] {
            let mut args = json!({ "username": "atlas-1", "at": stamp(Utc::now()) });
            if let Some(link) = link {
                args["link_id"] = link.into();
            }
            let around = call("session.around", args).unwrap();
            assert_eq!(around["state"], "missing");
            assert!(around["reason"].as_str().unwrap().contains("OpenCode session"));
        }
        assert!(call("session.read", json!({ "username": "atlas-1", "link_id": "other" })).err().unwrap().message.contains("changed"));
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn context_uses_historical_links_and_resolves_overlaps_by_the_record() {
        let home = std::env::temp_dir().join(format!("lalia-history-{}", secret()));
        let project = home.join(".claude/projects/demo");
        fs::create_dir_all(&project).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let owner = store.bootstrap("owner").unwrap().unwrap();
        let author = store.register_role("atlas").unwrap();
        let reader = store.register_role("reader").unwrap();
        let user = author.user["id"].as_i64().unwrap();
        let sessions = Sessions { home: Some(home.clone()), pending: Mutex::default(), looking: Mutex::default() };
        let write = |op, args| store.call(op, Some(&author.token), args).unwrap();
        write("channel.create", json!({ "name": "demo" }));
        write("board.create", json!({ "name": "Example" }));
        let ticket = write("ticket.create", json!({ "board": "Example", "title": "Do the work" }));
        let comment = write("ticket.comment", json!({ "id": ticket["id"], "body": "First comment" }));
        let event = write("ticket.history", json!({ "id": ticket["id"] }))["data"][0]["id"].clone();
        let message = write("message.send", json!({ "channel": "demo", "body": "A finished task" }));
        let at = DateTime::parse_from_rfc3339(message["created_at"].as_str().unwrap()).unwrap().to_utc();
        let assistant = |at, content| json!({ "type": "assistant", "timestamp": stamp(at), "message": { "content": content } });
        let result = |at, id, output| json!({ "type": "user", "timestamp": stamp(at), "message": { "content": [
            { "type": "image" },
            { "type": "tool_result", "tool_use_id": id, "content": output }
        ] } });
        let earlier = at - TimeDelta::seconds(20);
        let later = at + TimeDelta::seconds(20);
        let link = |name, records: &[Value]| {
            let code = sessions.call(&store, Some(&author.token), "session.link", json!({})).unwrap();
            let issued = sessions.pending.lock().unwrap()[&user].issued;
            let path = project.join(format!("{name}.jsonl"));
            let mut data = records.iter().map(Value::to_string).collect::<Vec<_>>();
            data.push(result(issued, "link", code.to_string()).to_string());
            fs::write(path, data.join("\n") + "\n").unwrap();
            sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
            let linked = load(&store, user, None).unwrap().unwrap();
            assert_eq!(linked.location.session, name);
            linked.id
        };
        let old = link("old", &[
            assistant(later, json!("last by time")),
            // Real projected results can be appended before their call records.
            result(at, "toolu_oc1", message.to_string()),
            assistant(at, json!([{
                "type": "tool_use", "name": "mcp__opencode__action", "id": "toolu_oc1",
                "input": { "action": "shell lalia --as atlas-1 message send demo 'A finished task'" },
            }])),
            assistant(earlier, json!("old note")),
        ]);
        let new = link("new", &[
            assistant(earlier, json!("new note")),
            result(at, "not-a-call", message.to_string()),
            assistant(later, json!("new latest")),
        ]);
        store.call("admin.user.suspend", Some(&owner.token), json!({ "username": "atlas-1" })).unwrap();
        let around = |args| sessions.call(&store, Some(&reader.token), "session.around", args).unwrap();
        let match_by_message = around(json!({ "message": message["id"], "limit": 2 }));
        assert_eq!(match_by_message["link"]["id"], old);
        assert_eq!(match_by_message["page"]["data"][1]["kind"], "result");
        let confirmed = &match_by_message["page"];
        assert_eq!(confirmed["anchor"], confirmed["data"][1]["id"]);
        assert!(confirmed["anchor"].as_str().unwrap().ends_with(":1"));
        assert_eq!(confirmed["confirmed"], true);
        for args in [
            json!({ "comment": comment["id"] }),
            json!({ "event": event }),
            json!({ "username": "atlas-1", "at": stamp(at) }),
        ] {
            let answer = around(args);
            assert_eq!(answer["state"], "ambiguous");
            assert_eq!(answer["candidates"].as_array().unwrap().len(), 2);
        }
        let chosen = around(json!({ "username": "atlas-1", "at": stamp(at), "link_id": new, "kind": "text", "text": "note" }));
        assert_eq!(chosen["link"]["id"], new);
        assert_eq!(chosen["page"]["data"].as_array().unwrap().len(), 1);
        assert_eq!(chosen["page"]["data"][0]["text"], "new note");
        assert!(chosen["page"]["anchor"].as_str().unwrap().ends_with(":1"));
        assert_eq!(chosen["page"]["confirmed"], false);
        assert_eq!(around(json!({ "username": "atlas-1", "at": stamp(earlier - TimeDelta::seconds(1)) }))["state"], "missing");
        fs::remove_file(project.join("old.jsonl")).unwrap();
        assert_eq!(around(json!({ "message": message["id"], "link_id": old }))["state"], "missing");
        assert_eq!(around(json!({ "message": message["id"] }))["state"], "ambiguous");
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }
}
