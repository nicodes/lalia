//! Link an account to its session in a program, without storing or broadcasting any text of it.

mod logins;
mod monitor;
mod tokens;

pub(crate) use monitor::Monitor;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{Error, Res, internal, invalid, not_found};
use crate::programs::{self, Counted, Found, Log, Program, Session};
use crate::registry;
use crate::registry::Args;
use crate::store::{activity, feedback};
use crate::store::{Actor, Store, secret, stamp};
use crate::transcripts::{self, Outline};

// Give the program a fixed window to append the result and any delayed copies of it.
// Do not make any log readable under this binding until the window closes.
const DISCOVERY_WINDOW: TimeDelta = TimeDelta::seconds(12);
const SCAN_RETRY_WINDOW: TimeDelta = TimeDelta::minutes(1);

/// An account that waits for its link code to appear in a log.
#[derive(Clone)]
struct Pending {
    code: String,
    issued: DateTime<Utc>,
    /// The login that asked. If it ends, the link does not happen. A registration has
    /// none: nobody asked, so its link never takes the session of another account.
    login: Option<i64>,
    /// The program that the agent runs in, or `UNKNOWN` if its shell is not certain. Then a
    /// code in another program only counts if that program mirrors the session. If its own
    /// tool printed the code, that is the log of the agent that started this one.
    program: Option<String>,
}

#[derive(PartialEq, Eq)]
struct Link {
    id: String,
    linked_at: String,
    program: String,
    session: Session,
}

/// What a link did at once, before any code is found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Linked {
    Yes,
    /// The program did not confirm the session.
    Unknown,
    /// Another account has this session.
    Taken,
}

pub(crate) struct Sessions {
    programs: Vec<Box<dyn Program>>,
    workers: programs::OpenCodeWorkers,
    pending: Mutex<HashMap<i64, Pending>>,
    looking: Mutex<()>,
    counted: Mutex<HashMap<(String, Session), Counted>>,
}

/// The home directory that the programs use, if the daemon knows it.
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|path| path.is_absolute())
}

impl Sessions {
    pub fn new(home: Option<&Path>) -> Self {
        let workers = programs::OpenCodeWorkers::default();
        let programs = home.map(|home| programs::all_with_workers(home, workers.clone())).unwrap_or_default();
        Self { programs, workers, pending: Mutex::default(), looking: Mutex::default(), counted: Mutex::default() }
    }

    pub fn monitor(&self) -> Option<Monitor> {
        (!self.programs.is_empty()).then(|| Monitor::new(&self.programs))
    }

    pub fn claim_opencode_worker(&self, store: &Store, token: Option<&str>, session: &str, caller: u32) -> Res<bool> {
        let actor = store.authenticate(token)?;
        if actor.human {
            return Err(Error::new("FORBIDDEN", "Only an agent can claim a session worker."));
        }
        let links = list(store, actor.id, None)?;
        let Some(newest) = links.first() else { return Ok(false) };
        if !links.iter().take_while(|link| link.linked_at == newest.linked_at)
            .any(|link| link.program == "opencode" && link.session.id == session)
        {
            return Ok(false);
        }
        Ok(home().is_some_and(|home| self.workers.claim(&home, session, caller).is_some()))
    }

    fn program(&self, key: &str) -> Option<&dyn Program> {
        self.programs.iter().find(|program| program.key() == key).map(AsRef::as_ref)
    }

    fn json(&self, link: &Link) -> Value {
        let program = self.program(&link.program);
        let (session, subagent) = program.map_or_else(|| (link.session.id.clone(), None), |program| program.label(&link.session.id));
        json!({ "id": link.id, "program": program.map_or(link.program.as_str(), |program| program.name()),
            "session": transcripts::safe_label(&session), "subagent": subagent.as_deref().map(transcripts::safe_label),
            "linked_at": link.linked_at })
    }

    fn hidden_feedback(&self, store: &Store, reader: &Actor, link: &Link) -> Res<Option<transcripts::Repeats>> {
        if reader.human {
            return Ok(None);
        }
        let origins = self.program(&link.program).map_or_else(Vec::new, |program| program.origins(&link.session));
        feedback::repeats(&store.db(), &link.program, &link.session, &origins).map(Some)
    }

    /// The log of a link, or one line that says why it is not available.
    fn open(&self, link: &Link) -> Result<Box<dyn Log>, String> {
        self.program(&link.program).ok_or("This version of Lalia does not know the program of this session.")?.open(&link.session)
    }

    pub fn call(&self, store: &Store, token: Option<&str>, op: &str, input: Value) -> Res<Value> {
        let actor = store.authenticate_command(token)?;
        let command = registry::find(op).ok_or_else(|| not_found("Session operation"))?;
        if op == "session.link" {
            if actor.human {
                return Err(Error::new("FORBIDDEN", "Only an agent can request a session link."));
            }
            let args = registry::validate(command, input)?.args;
            if self.programs.is_empty() {
                return Err(Error::new("CONFLICT", "The daemon has no home directory, so it cannot find sessions."));
            }
            let (code, linked) = self.link(store, actor.id, Some(actor.session), args.opt("program"), args.opt("session"))?;
            let mut result = json!({ "link_code": code });
            if let Some(linked) = linked && let Some(program) = args.opt("program").and_then(|key| self.program(key)) {
                let name = program.name();
                result["linked"] = (linked == Linked::Yes).into();
                result["note"] = if linked != Linked::Yes {
                    format!("{name} did not confirm this session. Lalia still looks for the link code in the logs of other programs.")
                } else {
                    format!("Linked to this {name} session. If another program also keeps a log of it, Lalia finds that log with the link code.")
                }.into();
            }
            if args.opt("program") == Some(programs::UNKNOWN) {
                result["note"] = "More than one agent program can be the owner of this shell, so nothing is linked yet. To link the session, give `--program`, and `--session` if the shell has the ID of the session.".into();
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
            let links = list(store, user, None)?;
            // The programs that know this session, in the order of preference.
            let newest = links.iter().take_while(|link| link.linked_at == links[0].linked_at);
            let mut problem = None;
            for link in newest {
                match self.open(link) {
                    Ok(_) => {
                        let note = problem.map(|problem| format!("{problem} This is the log that {} keeps.", self.json(link)["program"].as_str().unwrap_or_default()));
                        return Ok(json!({ "link": self.json(link), "state": "ok", "note": note }));
                    }
                    Err(reason) => problem = problem.or(Some(reason)),
                }
            }
            return Ok(json!({ "link": links.first().map(|link| self.json(link)), "state": "missing", "note": problem }));
        }
        let given = args.opt("link_id");
        if op == "session.unlink" {
            let mut pending = self.pending.lock().expect("session links mutex");
            // Remove every link to this session, also those of an older time and those
            // of another program that knows the same session.
            let deleted = store.db().execute(
                "WITH RECURSIVE same(linked_at) AS (
                     SELECT linked_at FROM session_links WHERE user_id = ?1 AND link_id = ?2
                     UNION SELECT other.linked_at FROM same
                       JOIN session_links l ON l.user_id = ?1 AND l.linked_at = same.linked_at
                       JOIN session_links other ON other.user_id = ?1 AND other.program = l.program
                        AND (other.session = l.session OR other.file = l.file)
                 ) DELETE FROM session_links WHERE user_id = ?1 AND linked_at IN (SELECT linked_at FROM same)",
                params![user, given])?;
            if deleted == 0 {
                return Err(changed());
            }
            pending.remove(&user);
            store.emit(json!({ "type": "people" }));
            return Ok(json!({ "unlinked": true }));
        }
        // A cursor is a place in one log, and the current link can change between two pages.
        if given.is_none() && ["before", "after"].iter().any(|name| args.opt(name).is_some()) {
            return Err(invalid("Add --link-id with the `link_id` of the page that gave you this cursor.").with("argument", "link_id"));
        }
        let mut links = list(store, user, given)?;
        if links.is_empty() {
            return Err(if given.is_some() { changed() } else { Error::new("NOT_FOUND", format!("`{username}` has no linked session.")) });
        }
        // Several programs can know the newest session. Take the first one that can be read.
        links.retain({ let newest = links[0].linked_at.clone(); move |link| link.linked_at == newest });
        let index = links.iter().position(|link| self.open(link).is_ok()).unwrap_or(0);
        let link = links.swap_remove(index);
        let mut log = self.open(&link).map_err(unavailable)?;
        let outline = Outline { args: &args, username, link_id: &link.id, hidden: self.hidden_feedback(store, &actor, &link)? };
        let answer = match op {
            "session.read" => transcripts::read(log.as_mut(), &outline).map(|mut page| {
                page["link_id"] = link.id.as_str().into();
                page
            }),
            "session.entry" => transcripts::entry(log.as_mut(), &outline),
            _ => Err(not_found("Session operation")),
        }?;
        if list(store, user, Some(&link.id))?.is_empty() {
            return Err(changed());
        }
        Ok(answer)
    }

    /// Link a new account to the session that registered it, if that is certain. Returns
    /// a code to print if a link still depends on it, and whether the link is done. False
    /// means that another account has the session.
    pub fn register(&self, store: &Store, user: i64, program: &str, session: Option<&str>) -> Res<(Option<String>, Option<bool>)> {
        let (code, linked) = self.link(store, user, None, Some(program), session)?;
        Ok(((linked != Some(Linked::Taken)).then_some(code), match linked {
            Some(Linked::Yes) => Some(true),
            Some(Linked::Taken) => Some(false),
            Some(Linked::Unknown) | None => None,
        }))
    }

    fn link(&self, store: &Store, user: i64, login: Option<i64>, program: Option<&str>, session: Option<&str>) -> Res<(String, Option<Linked>)> {
        let issued = Utc::now();
        let mut linked = None;
        if let Some(session) = session {
            let program = program.and_then(|key| self.program(key))
                .ok_or_else(|| invalid("Lalia does not know this program.").with("argument", "program"))?;
            linked = Some(if !program.confirm(session) {
                Linked::Unknown
            } else if save(store, user, login, program.key(), &Session { id: session.into(), file: None }, issued)? {
                Linked::Yes
            } else {
                Linked::Taken
            });
        }
        let code = secret();
        if linked != Some(Linked::Taken) {
            self.pending.lock().expect("session links mutex").insert(user, Pending { code: code.clone(), issued, login, program: program.map(str::to_owned) });
        }
        Ok((code, linked))
    }

    fn around(&self, store: &Store, actor: &Actor, args: &Args) -> Res<Value> {
        let moment = activity::moment(store, args)?;
        let reply = |state: &str, reason: Option<&str>, link: Option<&Link>, page: Option<Value>, candidates: Vec<Value>, next: Option<&str>| {
            json!({ "username": moment.username, "at": stamp(moment.at), "state": state, "reason": reason,
                "link": link.map(|link| self.json(link)), "page": page, "candidates": candidates, "next_candidate": next })
        };
        let missing = |reason: &str| Ok(reply("missing", Some(reason), None, None, vec![], None));
        if self.programs.is_empty() {
            return missing("The daemon has no home directory, so it cannot find sessions.");
        }
        // Only one whole-file lookup at a time; tail reads and ordinary commands
        // keep running on separate blocking workers without this lock.
        let _scan = self.looking.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::new("CONFLICT", "A transcript time lookup is running. Try again shortly.").with("retryable", true),
            TryLockError::Poisoned(_) => internal("The transcript time lookup slot is unavailable."),
        })?;
        let explicit = args.opt("link_id");
        let links = list(store, moment.user, explicit)?;
        if explicit.is_some() && links.is_empty() {
            return Err(changed());
        }
        let mut closed = HashMap::new();
        let mut covering = Vec::new();
        let mut seen = HashSet::new();
        // Links that started together show the same session, so one log of them is enough.
        for same in links.chunk_by(|a, b| a.linked_at == b.linked_at) {
            // A session that was linked again has the same file or, without one, the same ID.
            let identities = same.iter().map(|link| (&link.program, link.session.file.as_ref().unwrap_or(&link.session.id))).collect::<Vec<_>>();
            if !identities.iter().any(|identity| seen.contains(identity)) {
                let mut problem = None;
                let opened = same.iter().find_map(|link| match self.open(link) {
                    Ok(log) => Some((link, log)),
                    Err(reason) => {
                        problem.get_or_insert(reason);
                        None
                    }
                });
                let Some((link, mut log)) = opened else {
                    let problem = problem.expect("a link");
                    closed.extend(identities.into_iter().map(|identity| (identity, problem.clone())));
                    continue;
                };
                if let Some(anchor) = transcripts::locate(log.as_mut(), &moment)? {
                    covering.push((link, anchor));
                }
            }
            for identity in identities {
                closed.remove(&identity);
                seen.insert(identity);
            }
        }
        if list(store, moment.user, explicit)? != links {
            return Err(changed());
        }
        let problem = closed.into_values().next();
        if covering.is_empty() {
            return missing(&match problem {
                Some(problem) => format!("No readable log covers this time. {problem}"),
                None => "No linked session covers this time.".into(),
            });
        }
        let mut confirmed = covering.iter().filter(|(_, anchor)| anchor.confirmed);
        let unique_match = confirmed.next().filter(|_| confirmed.next().is_none());
        let selected = unique_match.or_else(|| (covering.len() == 1 && problem.is_none()).then(|| &covering[0]));
        if let Some((link, anchor)) = selected {
            let mut log = self.open(link).map_err(unavailable)?;
            let outline = Outline { args, username: &moment.username, link_id: &link.id, hidden: self.hidden_feedback(store, actor, link)? };
            let page = transcripts::around(log.as_mut(), anchor, &outline)?;
            if list(store, moment.user, Some(&link.id))?.is_empty() {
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
        let candidates = covering[start..end].iter().map(|(link, _)| self.json(link)).collect();
        let next = (end < covering.len()).then(|| covering[end - 1].0.id.as_str());
        let reason = if problem.is_some() { "A linked log is unavailable. Choose a candidate to inspect it." }
            else { "More than one session covers this time. Choose a candidate with --link-id." };
        Ok(reply("ambiguous", Some(reason), None, None, candidates, next))
    }

    pub fn scan(&self, store: &Store) -> Res<()> {
        self.scan_due(store, Utc::now())
    }

    fn scan_due(&self, store: &Store, now: DateTime<Utc>) -> Res<()> {
        let active = {
            let mut pending = self.pending.lock().expect("session links mutex");
            pending.retain(|_, p| now - p.issued < DISCOVERY_WINDOW + SCAN_RETRY_WINDOW);
            pending.iter().filter(|(_, p)| now - p.issued >= DISCOVERY_WINDOW)
                .map(|(&user, p)| (p.code.clone(), (user, p.clone()))).collect::<HashMap<_, _>>()
        };
        let Some(first) = active.values().map(|(_, p)| p.issued).min() else { return Ok(()) };
        // A file's mtime may lag the realtime clock by a filesystem tick. Use it
        // only to narrow the search; the result record itself still must be new.
        let since = SystemTime::from(first) - Duration::from_secs(1);
        let first_record = DateTime::from_timestamp_millis(first.timestamp_millis()).expect("valid issuance time");
        let mut matches = HashMap::<(i64, &str), HashSet<Session>>::new();
        for program in &self.programs {
            let complete = program.find_codes(since, first_record, &mut |Found { session, code, at, own_tool }| {
                if let Some((user, p)) = active.get(&code)
                    && at.timestamp_millis() >= p.issued.timestamp_millis()
                    && at.timestamp_millis() < (p.issued + DISCOVERY_WINDOW).timestamp_millis()
                    && !(own_tool && p.program.as_deref().is_some_and(|key| key != program.key()))
                {
                    matches.entry((*user, program.key())).or_default().insert(session);
                }
            });
            if !complete {
                return Ok(());
            }
        }
        let mut pending = self.pending.lock().expect("session links mutex");
        // If one command registered several accounts, the first one gets the link.
        let mut matches = matches.into_iter().collect::<Vec<_>>();
        matches.sort_by_key(|((user, _), _)| (pending.get(user).map(|request| request.issued), *user));
        for ((user, program), sessions) in matches {
            // A code in two logs of a program links neither.
            if sessions.len() == 1 && let Some(request) = pending.get(&user).filter(|request| active.contains_key(&request.code)) {
                for session in &sessions {
                    save(store, user, request.login, program, session, request.issued)?;
                }
            }
        }
        pending.retain(|user, p| !active.get(&p.code).is_some_and(|(asked, _)| asked == user));
        Ok(())
    }
}

/// Save a link while the login that asked for it is valid. False means that it was not
/// saved, because the login ended or because another account has the session.
fn save(store: &Store, user: i64, login: Option<i64>, program: &str, session: &Session, at: DateTime<Utc>) -> Res<bool> {
    let db = store.db();
    // The account ran here, also if it gets no link.
    db.execute("INSERT OR IGNORE INTO session_authors (user_id, program, session, file) VALUES (?1, ?2, ?3, ?4)", params![user, program, session.id, session.file])?;
    let saved = db.execute(
        "INSERT INTO session_links (user_id, link_id, program, session, file, linked_at)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6
          WHERE EXISTS (SELECT 1 FROM users WHERE id = ?1 AND suspended_at IS NULL)
            AND CASE WHEN ?7 IS NULL
                THEN NOT EXISTS (SELECT 1 FROM session_links WHERE program = ?3 AND session = ?4 AND user_id != ?1)
                ELSE EXISTS (SELECT 1 FROM sessions WHERE id = ?7 AND user_id = ?1 AND revoked_at IS NULL) END",
        params![user, secret(), program, session.id, session.file, stamp(at), login],
    )? != 0;
    drop(db);
    if saved {
        store.emit(json!({ "type": "people" }));
    }
    Ok(saved)
}

fn unavailable(reason: String) -> Error {
    Error::new("CONFLICT", reason)
}

fn changed() -> Error {
    Error::new("CONFLICT", "The linked session changed. Reload the session link.")
}

const LINK: &str = "l.link_id, l.linked_at, l.program, l.session, l.file";

/// The links of an account, or only one of them. The newest come first, and of those that
/// started together the program that confirmed its session at once.
fn list(store: &Store, user: i64, id: Option<&str>) -> Res<Vec<Link>> {
    let db = store.db();
    let mut query = db.prepare(&format!("SELECT {LINK} FROM session_links l
        WHERE l.user_id = ?1 AND (?2 IS NULL OR l.link_id = ?2) ORDER BY l.linked_at DESC, l.rowid"))?;
    let links = query.query_map(params![user, id], link_row)?;
    Ok(links.collect::<Result<Vec<_>, _>>()?)
}

fn link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Link> {
    Ok(Link { id: r.get(0)?, linked_at: r.get(1)?, program: r.get(2)?, session: Session { id: r.get(3)?, file: r.get(4)? } })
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
        let sessions = Sessions::new(Some(&home));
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
        assert!(list(&store, user, None).unwrap().is_empty(), "the early parent result is not published");
        assert!(sessions.pending.lock().unwrap().contains_key(&user));
        fs::write(&child, format!("{}\n", result(issued + TimeDelta::seconds(9)))).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(list(&store, user, None).unwrap().is_empty());
        assert!(!sessions.pending.lock().unwrap().contains_key(&user));
        fs::remove_file(parent).unwrap();
        sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
        assert!(list(&store, user, None).unwrap().is_empty(), "an ambiguous code cannot later be replayed");
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_log_of_an_agent_that_only_started_another_program_is_not_linked() {
        let home = std::env::temp_dir().join(format!("lalia-started-{}", secret()));
        let project = home.join(".claude/projects/demo");
        fs::create_dir_all(&project).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let sessions = Sessions::new(Some(&home));
        // No OpenCode answers here. The code alone must not lead to the wrong log.
        let shell = json!({ "stdout": "", "stderr": "" });
        for (name, program, session, result, links) in [
            ("shell", "opencode", Some("ses_demo"), &shell, 0), ("mirror", "opencode", Some("ses_demo"), &json!("text of a plugin"), 1),
            ("nested", programs::UNKNOWN, None, &shell, 0), ("own", "claude", None, &shell, 1),
        ] {
            let user = store.register(name, false).unwrap().user["id"].as_i64().unwrap();
            let (code, linked) = sessions.register(&store, user, program, session).unwrap();
            assert!(linked.is_none());
            let issued = sessions.pending.lock().unwrap()[&user].issued;
            let record = json!({ "type": "user", "timestamp": stamp(issued), "toolUseResult": result, "message": { "content": [
                { "type": "tool_result", "tool_use_id": "tool", "content": json!({ "link_code": code }).to_string() }] } });
            fs::write(project.join(format!("{name}.jsonl")), format!("{record}\n")).unwrap();
            sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
            assert_eq!(list(&store, user, None).unwrap().len(), links, "{name}");
        }
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn feedback_is_found_by_the_log_of_its_author_in_each_program() {
        let path = std::env::temp_dir().join(format!("lalia-authors-{}", secret()));
        let store = Store::open(&path).unwrap();
        let [author, subject] = ["atlas", "hermes"].map(|name| store.register(name, false).unwrap().user["id"].as_i64().unwrap());
        store.db().execute("INSERT INTO feedback (subject_id, author_id, body, created_at, fingerprint) VALUES (?1, ?2, '', '', ?3)",
            params![subject, author, transcripts::Repeats::fingerprint("finds zeppelin errors early")]).unwrap();
        let session = |id: &str, file: Option<&str>| Session { id: id.into(), file: file.map(str::to_owned) };
        assert!(save(&store, author, None, "opencode", &session("ses_one", None), Utc::now()).unwrap());
        assert!(save(&store, author, None, "claude", &session("demo/one", Some("1:2")), Utc::now()).unwrap());
        for (program, session, found) in [
            ("opencode", session("ses_one", None), true), ("opencode", session("ses_two", None), false), ("claude", session("ses_one", None), false),
            ("claude", session("demo/one", Some("1:2")), true), ("claude", session("demo/one", Some("1:3")), false),
        ] {
            assert_eq!(!feedback::repeats(&store.db(), program, &session, &[]).unwrap().is_empty(), found, "{program} {session:?}");
        }
        drop(store);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_draft_is_hidden_in_a_fork_and_in_the_log_of_a_subagent() {
        let home = std::env::temp_dir().join(format!("lalia-drafts-{}", secret()));
        let project = home.join(".claude/projects/demo");
        fs::create_dir_all(&project).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let sessions = Sessions::new(Some(&home));
        let text = "Hermes never runs the program before it reports that the work is done.";
        let start = |name: &str, log: &str, from: Option<&str>| {
            let registration = store.register(name, false).unwrap();
            let user = registration.user["id"].as_i64().unwrap();
            let record = |at: &str, copied: bool| json!({ "type": "user", "timestamp": at, "message": { "content": text },
                "forkedFrom": from.filter(|_| copied).map(|from| json!({ "sessionId": from, "messageUuid": "one" })) });
            let path = project.join(format!("{log}.jsonl"));
            fs::write(&path, format!("{}\n{}\n{}\n", record("2026-01-01T00:00:00Z", true), record("2026-01-03T00:00:00Z", true), record("2026-01-04T00:00:00Z", false))).unwrap();
            let file = Some(std::os::unix::fs::MetadataExt::ino(&fs::metadata(&path).unwrap()))
                .map(|inode| format!("{}:{inode}", std::os::unix::fs::MetadataExt::dev(&fs::metadata(&path).unwrap())));
            save(&store, user, None, "claude", &Session { id: format!("demo/{log}"), file }, Utc::now()).unwrap();
            (user, registration.token)
        };
        let (author, _) = start("atlas", "author", None);
        let (second, _) = start("echo", "author", None);
        let (_, reader) = start("iris", "reader", None);
        let (child, _) = start("maker", "child", None);
        let (subject, _) = start("hermes", "fork", Some("author"));
        start("nova", "second", Some("fork"));
        store.db().execute("UPDATE users SET started_by = ?1 WHERE id IN (?2, ?3)", params![author, child, subject]).unwrap();
        store.db().execute("INSERT INTO feedback (subject_id, author_id, body, created_at, fingerprint) VALUES (?1, ?2, '', '2026-01-02T00:00:00.000Z', ?3)",
            params![subject, author, transcripts::Repeats::fingerprint(text)]).unwrap();
        let hidden = |name: &str| {
            let link = sessions.call(&store, Some(&reader), "session.view", json!({ "username": name })).unwrap()["link"]["id"].clone();
            let page = sessions.call(&store, Some(&reader), "session.read", json!({ "username": name, "link_id": link })).unwrap();
            page["data"].as_array().unwrap().iter().map(|entry| entry["kind"] == "hidden").collect::<Vec<_>>()
        };
        assert_eq!(hidden("atlas"), [true, true, true], "the author");
        assert_eq!(hidden("maker"), [true, false, false], "a subagent of the author");
        assert_eq!(hidden("hermes"), [true, true, false], "a fork that the feedback is about: only the copied entries");
        assert_eq!(hidden("nova"), [true, false, false], "a fork of a fork: the other fork can have written the second one");
        assert_eq!(hidden("iris"), [false, false, false], "another agent can only guess");
        // An account without a link of its own ran in the session too.
        assert!(list(&store, second, None).unwrap().is_empty());
        store.db().execute_batch("DROP TRIGGER feedback_immutable").unwrap();
        store.db().execute("UPDATE feedback SET author_id = ?1", [second]).unwrap();
        assert_eq!(hidden("atlas"), [true, true, true]);
        store.db().execute("DELETE FROM session_links WHERE user_id = ?1", [author]).unwrap();
        store.db().execute("UPDATE feedback SET author_id = ?1", [author]).unwrap();
        assert_eq!(hidden("nova"), [true, false, false], "an author without its old link");
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_registration_never_takes_the_session_of_another_account() {
        let home = std::env::temp_dir().join(format!("lalia-register-{}", secret()));
        let subagents = home.join(".claude/projects/demo/main/subagents");
        fs::create_dir_all(&subagents).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let sessions = Sessions::new(Some(&home));
        let register = |name: &str, log: &Path| {
            let account = store.register(name, false).unwrap();
            let user = account.user["id"].as_i64().unwrap();
            let (code, _) = sessions.register(&store, user, "claude", None).unwrap();
            let issued = sessions.pending.lock().unwrap()[&user].issued;
            let record = json!({ "type": "user", "timestamp": stamp(issued), "message": { "content": [
                { "type": "tool_result", "tool_use_id": "tool", "content": json!({ "username": name, "link_code": code }).to_string() }] } });
            let mut data = fs::read_to_string(log).unwrap_or_default();
            data.push_str(&format!("{record}\n"));
            fs::write(log, data).unwrap();
            sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
            list(&store, user, None).unwrap().first().map(|link| link.session.id.clone())
        };
        let main = home.join(".claude/projects/demo/main.jsonl");
        assert_eq!(register("main", &main).as_deref(), Some("demo/main"));
        assert_eq!(register("elsewhere", &main), None, "the parent registered it");
        assert_eq!(register("child", &subagents.join("agent-one.jsonl")).as_deref(), Some("demo/main/agent-one"));
        drop(store);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_program_that_does_not_answer_leaves_the_log_of_the_other_one() {
        let home = std::env::temp_dir().join(format!("lalia-native-{}", secret()));
        let project = home.join(".claude/projects/demo");
        fs::create_dir_all(&project).unwrap();
        let store = Store::open(&home.join("store.db")).unwrap();
        let agent = store.register_role("atlas").unwrap();
        let user = agent.user["id"].as_i64().unwrap();
        let sessions = Sessions::new(Some(&home));
        let call = |op, args| sessions.call(&store, Some(&agent.token), op, args);
        let at = Utc::now();
        assert!(save(&store, user, None, "opencode", &Session { id: "ses_demo".into(), file: None }, at).unwrap());
        let native = list(&store, user, None).unwrap()[0].id.clone();
        let around = |link: Option<&str>| {
            let mut args = json!({ "username": "atlas-1", "at": stamp(at) });
            if let Some(link) = link {
                args["link_id"] = link.into();
            }
            call("session.around", args).unwrap()
        };

        let view = call("session.view", json!({ "username": "atlas-1" })).unwrap();
        assert_eq!((&view["state"], &view["link"]["program"]), (&json!("missing"), &json!("OpenCode")));
        assert!(view["note"].as_str().unwrap().contains("does not answer"));
        let read = call("session.read", json!({ "username": "atlas-1", "link_id": native })).err().unwrap();
        assert_eq!((read.code, read.message.contains("does not answer")), ("CONFLICT", true));
        for link in [None, Some(native.as_str())] {
            let around = around(link);
            assert_eq!(around["state"], "missing");
            assert!(around["reason"].as_str().unwrap().contains("does not answer"));
        }
        assert!(call("session.read", json!({ "username": "atlas-1", "link_id": "other" })).err().unwrap().message.contains("changed"));

        // Claude Code mirrors the same session.
        let log = project.join("mirror.jsonl");
        let line = |seconds| json!({ "type": "user", "timestamp": stamp(at + TimeDelta::seconds(seconds)), "message": { "content": "mirrored" } });
        fs::write(&log, format!("{}\n{}\n", line(-5), line(5))).unwrap();
        let metadata = fs::metadata(&log).unwrap();
        use std::os::unix::fs::MetadataExt;
        let file = Some(format!("{}:{}", metadata.dev(), metadata.ino()));
        assert!(save(&store, user, None, "claude", &Session { id: "demo/mirror".into(), file }, at).unwrap());
        let view = call("session.view", json!({ "username": "atlas-1" })).unwrap();
        assert_eq!((&view["state"], &view["link"]["program"]), (&json!("ok"), &json!("Claude Code")));
        assert!(view["note"].as_str().unwrap().ends_with("This is the log that Claude Code keeps."));
        let page = call("session.read", json!({ "username": "atlas-1", "link_id": view["link"]["id"] })).unwrap();
        assert_eq!(page["data"].as_array().unwrap().len(), 2);
        assert_eq!(around(None)["link"]["program"], "Claude Code");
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
        let sessions = Sessions::new(Some(&home));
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
            // Links of one moment show one session.
            std::thread::sleep(Duration::from_millis(2));
            let code = sessions.call(&store, Some(&author.token), "session.link", json!({})).unwrap();
            let issued = sessions.pending.lock().unwrap()[&user].issued;
            let path = project.join(format!("{name}.jsonl"));
            let mut data = records.iter().map(Value::to_string).collect::<Vec<_>>();
            data.push(result(issued, "link", code.to_string()).to_string());
            fs::write(path, data.join("\n") + "\n").unwrap();
            sessions.scan_due(&store, issued + DISCOVERY_WINDOW).unwrap();
            let linked = list(&store, user, None).unwrap().remove(0);
            assert_eq!(linked.session.id, format!("demo/{name}"));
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
