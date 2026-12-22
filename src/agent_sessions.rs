//! Link an account to a harness log without storing transcript text or broadcasting it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid, not_found};
use crate::registry;
use crate::store::{Store, secret, stamp};
use crate::transcripts::{self, Location};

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

struct Link {
    id: String,
    linked_at: String,
    location: Location,
}

pub(crate) struct Sessions {
    home: Option<PathBuf>,
    pending: Mutex<HashMap<i64, Pending>>,
}

impl Sessions {
    pub fn new() -> Self {
        Self {
            home: std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()),
            pending: Mutex::default(),
        }
    }

    pub fn call(&self, store: &Store, token: Option<&str>, op: &str, input: Value) -> Res<Value> {
        let actor = store.authenticate(token)?;
        let command = registry::find(op).ok_or_else(|| not_found("Session operation"))?;
        if op == "session.link" {
            if actor.human {
                return Err(Error::new("FORBIDDEN", "Only an agent can request a session link."));
            }
            registry::validate(command, input)?;
            if self.home.is_none() {
                return Err(Error::new("CONFLICT", "The daemon has no transcript home."));
            }
            let code = secret();
            self.pending.lock().expect("session links mutex").insert(actor.id, Pending {
                code: code.clone(), issued: Utc::now(), session: actor.session,
            });
            return Ok(json!({ "link_code": code }));
        }
        if !actor.human || !actor.admin {
            return Err(Error::new("FORBIDDEN", "Only a human administrator can access session transcripts."));
        }
        let args = registry::validate(command, input)?.args;
        let username = args.str("username").trim_start_matches('@');
        let user: i64 = store.db().query_row("SELECT id FROM users WHERE name = ?1 AND kind = 'agent'", [username], |r| r.get(0))
            .optional()?.ok_or_else(|| not_found("Agent"))?;
        let link = load(store, user)?;
        if op == "session.view" {
            let Some(link) = link else { return Ok(json!({ "link": null, "state": "missing" })) };
            let present = self.home.as_ref().is_some_and(|home| link.location.open(home).is_ok());
            return Ok(json!({
                "link": { "id": link.id, "harness": "claude", "session": link.location.session, "subagent": link.location.subagent, "linked_at": link.linked_at },
                "state": if present { "ok" } else { "missing" },
            }));
        }
        let link = link.filter(|link| link.id == args.str("link_id")).ok_or_else(changed)?;
        if op == "session.unlink" {
            let mut pending = self.pending.lock().expect("session links mutex");
            if store.db().execute("DELETE FROM transcript_links WHERE user_id = ?1 AND link_id = ?2", params![user, link.id])? != 1 {
                return Err(changed());
            }
            pending.remove(&user);
            return Ok(json!({ "unlinked": true }));
        }
        let mut file = self.home.as_ref().and_then(|home| link.location.open(home).ok()).ok_or_else(|| not_found("Transcript"))?;
        let answer = match op {
            "session.read" => {
                let (before, after) = (args.opt("before"), args.opt("after"));
                if before.is_some() && after.is_some() {
                    return Err(invalid("Use either before or after, not both."));
                }
                transcripts::read(&mut file, before, after, args.opt_int("limit").unwrap_or(30) as usize)
            }
            "session.entry" => transcripts::entry(&mut file, args.str("id")),
            _ => Err(not_found("Session operation")),
        }?;
        // A replacement or unlink during the file read invalidates this page.
        if !load(store, user)?.is_some_and(|current| current.id == link.id) {
            return Err(changed());
        }
        Ok(answer)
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
                                     WHERE s.id = ?9 AND u.id = ?1 AND s.revoked_at IS NULL AND u.suspended_at IS NULL)
                     ON CONFLICT(user_id) DO UPDATE SET link_id = excluded.link_id, project = excluded.project,
                       session = excluded.session, subagent = excluded.subagent, device = excluded.device,
                       inode = excluded.inode, linked_at = excluded.linked_at",
                    params![user, secret(), location.project, location.session, location.subagent,
                        location.device, location.inode, stamp(Utc::now()), request.session],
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

fn load(store: &Store, user: i64) -> Res<Option<Link>> {
    Ok(store.db().query_row(
        "SELECT link_id, linked_at, project, session, subagent, device, inode FROM transcript_links WHERE user_id = ?1",
        [user], |r| Ok(Link {
            id: r.get(0)?, linked_at: r.get(1)?,
            location: Location { project: r.get(2)?, session: r.get(3)?, subagent: r.get(4)?, device: r.get(5)?, inode: r.get(6)? },
        }),
    ).optional()?)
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
        let sessions = Sessions { home: Some(home.clone()), pending: Mutex::default() };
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
        assert!(load(&store, user).unwrap().is_none(), "the early parent result is not published");
        assert!(sessions.pending.lock().unwrap().contains_key(&user));
        fs::write(&child, format!("{}\n", result(issued + TimeDelta::seconds(9)))).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(load(&store, user).unwrap().is_none());
        assert!(!sessions.pending.lock().unwrap().contains_key(&user));
        fs::remove_file(parent).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(load(&store, user).unwrap().is_none(), "an ambiguous code cannot later be replayed");
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }
}
