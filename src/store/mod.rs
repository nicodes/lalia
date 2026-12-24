//! SQLite storage and every operation on it. Each call is one transaction: a change, its
//! notifications and its retry record commit together, and events go out only afterwards.

mod accounts;
pub(crate) mod activity;
mod analytics;
mod archives;
mod attachments;
mod boards;
mod direct;
pub(crate) mod feedback;
mod notices;
mod here;
mod inbox;
mod logins;
mod messages;
mod missed_mentions;
mod subscriptions;
pub(crate) mod presence;
mod reactions;
mod search;
mod tags;
mod ticket_people;
mod ticket_prs;
mod ticket_status;
pub(crate) mod tokens;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::error::{Error, Res, internal, invalid, not_found};
use crate::registry::{self, Args, Auth, Command, Effect};
use presence::{Observation, Reading};

pub use accounts::Registration;
pub(crate) use accounts::normalize_model;

const SCHEMA_VERSION: i64 = 33;
const BUSY: Duration = Duration::from_secs(5);
const PREVIEW: usize = 200;
pub(crate) const STREAM_PREVIEW: usize = 2000;
const RETRY_WINDOW: TimeDelta = TimeDelta::hours(24);
/// How long after their last command somebody is still online, so that an agent does not
/// blink offline while it handles a notification.
const ONLINE_FOR: Duration = Duration::from_secs(120);

pub fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A random secret with 160 bits of entropy.
pub fn secret() -> String {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).expect("the operating system provides randomness");
    // 32 symbols without the easily confused i, l, o and u; 5 bits each.
    let symbols = b"0123456789abcdefghjkmnpqrstvwxyz";
    let bits = bytes.iter().fold(String::new(), |s, b| s + &format!("{b:08b}"));
    bits.as_bytes().chunks(5).enumerate().fold(String::new(), |mut s, (i, chunk)| {
        if i > 0 && i % 8 == 0 {
            s.push('-');
        }
        s.push(symbols[chunk.iter().fold(0, |n, b| n * 2 + (b - b'0') as usize)] as char);
        s
    })
}

/// Something changed. Events carry IDs only; clients fetch what they may see.
#[derive(Clone, Debug)]
pub struct Event {
    /// Deliver to this user only; everyone when absent.
    pub to: Option<i64>,
    pub body: Value,
}

#[derive(Clone)]
pub struct Limits {
    /// Messages, tickets and comments, each, per identity per minute.
    pub posts_per_minute: i64,
    /// Messages and comments by which one agent notifies the same user: (count, minutes).
    pub pair: [(i64, i64); 2],
}

impl Default for Limits {
    fn default() -> Self {
        Self { posts_per_minute: 60, pair: [(20, 10), (60, 60)] }
    }
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub id: i64,
    pub name: String,
    pub human: bool,
    pub admin: bool,
    pub session: i64,
}

/// Which notifications end an open `wait`, or go to an open `listen`.
#[derive(Clone, Default, PartialEq)]
pub struct Listener {
    /// The notification types that it accepts; none means all.
    pub types: Option<Vec<String>>,
    /// It gives an item for information only together with another item.
    pub defers: bool,
    /// So it does with each item that is not for this agent itself.
    pub direct: bool,
}

/// When a listener gives an item to its agent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    Never,
    Later,
    Now,
}

impl Listener {
    fn reach(&self, reasons: &[String], fyi: bool) -> Reach {
        if self.types.as_ref().is_some_and(|types| !reasons.iter().any(|reason| types.contains(reason))) {
            Reach::Never
        } else if self.defers && (fyi || self.direct && !reasons.iter().any(|reason| inbox::DIRECT.contains(&reason.as_str()))) {
            Reach::Later
        } else {
            Reach::Now
        }
    }
}

/// What a session is doing now. Lost on restart, except for what the database says.
#[derive(Default)]
struct Live {
    user: i64,
    /// Held long polls and event streams.
    connections: usize,
    /// Each open `wait` or `listen`.
    listeners: Vec<Listener>,
    /// When the newest listener connected.
    listened_at: Option<DateTime<Utc>>,
    /// The last `wait`, if an item ended it, and when. The agent handles the item now and then waits again.
    handling: Option<(Instant, Listener)>,
    web: bool,
    command: Option<Instant>,
}

impl Live {
    fn listening_since(&self) -> Option<DateTime<Utc>> {
        self.listened_at.filter(|_| !self.listeners.is_empty())
    }
}

#[derive(Default)]
struct Presence {
    sessions: HashMap<i64, Live>,
    programs: HashMap<i64, Observation>,
    announced: HashMap<i64, Reading>,
}

impl Presence {
    fn reach(&self, user: i64, reasons: &[String], fyi: bool, online: bool, online_for: Duration) -> Reach {
        self.sessions.values().filter(|session| session.user == user).flat_map(|session| {
            let handling = session.handling.iter().filter(|(since, _)| since.elapsed() < online_for)
                .map(|(_, listener)| listener.reach(reasons, fyi).min(Reach::Later));
            session.listeners.iter().filter(|_| online).map(|listener| listener.reach(reasons, fyi)).chain(handling)
        }).max().unwrap_or(Reach::Never)
    }
}

pub struct Store {
    db: Mutex<Connection>,
    live: Mutex<Presence>,
    pub events: broadcast::Sender<Event>,
    pub limits: Limits,
    pub online_for: Duration,
    pub instance: String,
    /// Redacted text may still be in the write-ahead log.
    erasing: AtomicBool,
}

/// What a handler works with: one open transaction on behalf of one identity.
pub(crate) struct Ctx<'a> {
    command: &'static str,
    tx: &'a Transaction<'a>,
    store: &'a Store,
    me: Actor,
    now: String,
    time: DateTime<Utc>,
    events: Vec<Event>,
    /// Set by redaction, which must also clear the write-ahead log.
    scrub: bool,
    uploads: Vec<crate::attachments::Upload>,
    /// What this command sends is for information: it does not end a `wait`.
    fyi: bool,
    /// What the daemon counted before the transaction, for a report of tokens.
    counted: Option<Res<tokens::Count>>,
}

type Handler = fn(&mut Ctx, &Args) -> Res<Value>;

fn handler(op: &str) -> Option<Handler> {
    Some(match op {
        "auth.whoami" => accounts::whoami,
        "auth.sessions" => accounts::sessions,
        "auth.revoke" => accounts::revoke,
        "user.list" | "user.search" => accounts::list,
        "user.online" => accounts::online,
        "user.view" => accounts::view,
        "user.model" => accounts::model,
        "user.activity" => activity::list,
        "admin.user.suspend" => accounts::suspend,
        "admin.user.unsuspend" => accounts::unsuspend,
        "admin.user.revoke-sessions" => accounts::revoke_sessions,
        "channel.create" => messages::create_channel,
        "channel.list" => messages::list_channels,
        "channel.view" => messages::view_channel,
        "channel.join" => messages::join_channel,
        "channel.leave" => messages::leave_channel,
        "channel.subscribe" | "ticket.subscribe" | "board.subscribe" => subscriptions::subscribe,
        "channel.unsubscribe" | "ticket.unsubscribe" | "board.unsubscribe" => subscriptions::unsubscribe,
        "subscription.list" => subscriptions::list,
        "channel.update" => messages::update_channel,
        "channel.archive" => messages::archive_channel,
        "channel.restore" => messages::restore_channel,
        "message.send" => messages::send,
        "message.reply" => messages::reply,
        "message.list" => messages::list,
        "message.view" => messages::view,
        "board.create" => boards::create,
        "board.list" => boards::list,
        "board.view" => boards::view,
        "board.stats" | "board.stats-all" => analytics::stats,
        "board.update" => boards::update,
        "board.archive" => boards::archive,
        "board.restore" => boards::restore,
        "column.create" => boards::create_column,
        "column.list" => boards::list_columns,
        "column.update" => boards::update_column,
        "column.move" => boards::move_column,
        "column.delete" => boards::delete_column,
        "ticket.create" => boards::create_ticket,
        "ticket.list" => boards::list_tickets,
        "ticket.view" => boards::view_ticket,
        "ticket.column-times" => analytics::ticket_column_times,
        "ticket.move" => boards::move_ticket,
        "ticket.close" => boards::close_ticket,
        "ticket.reopen" => boards::reopen_ticket,
        "ticket.claim" => boards::claim,
        "ticket.join" => boards::join,
        "ticket.release" => boards::release,
        "ticket.assign" => boards::assign,
        "ticket.review" => boards::review,
        "ticket.comment" => boards::comment,
        "ticket.comments" => boards::comments,
        "comment.view" => boards::view_comment,
        "ticket.history" => boards::history,
        "ticket.work.view" => boards::work,
        "ticket.work.set" => boards::set_work,
        "ticket.work.clear" => boards::clear_work,
        "ticket.pr" => boards::change_prs,
        "message.react" | "ticket.react" | "comment.react" => reactions::react,
        "ticket.tag" => boards::tag,
        "ticket.archive" => boards::archive_ticket,
        "ticket.restore" => boards::restore_ticket,
        "tag.list" => tags::list,
        "admin.release" => boards::force_release,
        "inbox.list" | "inbox.search" => inbox::list,
        "inbox.view" => inbox::view,
        "inbox.count" => inbox::count,
        "inbox.read" => inbox::read,
        "inbox.unread" => inbox::unread,
        "inbox.read-all" => inbox::read_all,
        "inbox.acknowledge" => inbox::acknowledge,
        "inbox.delivered" => inbox::delivered,
        "inbox.check-codex" => inbox::check_codex,
        "inbox.next" => inbox::next,
        "search" => search::all,
        "message.search" => search::in_messages,
        "ticket.search" => search::in_tickets,
        "admin.redact" => search::redact,
        "channel.notice" => notices::set,
        "channel.notices" => notices::history,
        "direct.send" => direct::send,
        "direct.list" => direct::list,
        "direct.chats" => direct::chats,
        "direct.read" => direct::read,
        "direct.ask" => direct::questions::ask,
        "direct.question" => direct::questions::view,
        "direct.submit" => direct::questions::submit,
        "direct.cancel" => direct::questions::cancel,
        "feedback.send" => feedback::send,
        "feedback.list" => feedback::list,
        "tokens.report" => tokens::report,
        "tokens.list" => tokens::list,
        "tokens.unreported" => tokens::agents,
        _ => return None,
    })
}

impl Store {
    pub fn open(path: &Path) -> Res<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(BUSY)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        // The built-in channel migration replaces a table referenced by messages and members.
        // SQLite requires foreign keys off during that operation, then a check before commit.
        let rebuild_channels = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? < 15;
        db.pragma_update(None, "foreign_keys", !rebuild_channels)?;
        db.pragma_update(None, "secure_delete", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => {
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.execute("INSERT INTO meta VALUES ('instance', ?1)", [&secret()[..8]])?;
            }
            // Same tables, but redaction used to leave copies behind.
            1 => search::erase_leftovers(&tx)?,
            2..=SCHEMA_VERSION => {}
            newer => return Err(internal(format!("This database has format {newer}, but this build of Lalia only knows {SCHEMA_VERSION}."))),
        }
        if version < 3 {
            tx.execute_batch(include_str!("migrations/0003_column_descriptions.sql"))?;
        }
        if version < 4 {
            tx.execute_batch(include_str!("migrations/0004_ticket_tags.sql"))?;
        }
        if version < 5 {
            tx.execute_batch(include_str!("migrations/0005_archives.sql"))?;
        }
        if version < 6 {
            tx.execute_batch(include_str!("migrations/0006_transcript_links.sql"))?;
        }
        if version < 7 {
            tx.execute_batch(include_str!("migrations/0007_ticket_work.sql"))?;
        }
        if version < 8 {
            boards::release_legacy_human_holds(&tx, &stamp(Utc::now()))?;
        }
        if version < 9 {
            tx.execute_batch(include_str!("migrations/0009_transcript_history.sql"))?;
        }
        if version < 10 {
            tx.execute_batch(include_str!("migrations/0010_permanent_text.sql"))?;
        }
        if version < 11 {
            tx.execute_batch(include_str!("migrations/0011_agent_states.sql"))?;
        }
        if version < 12 {
            tx.execute_batch(include_str!("migrations/0012_finished_columns.sql"))?;
        }
        if version < 13 {
            tx.execute_batch(include_str!("migrations/0013_here_mentions.sql"))?;
        }
        if version < 14 {
            tx.execute_batch(include_str!("migrations/0014_ticket_people.sql"))?;
        }
        if version < 15 {
            tx.execute_batch(include_str!("migrations/0015_builtin_general.sql"))?;
        }
        if version < 16 {
            tx.execute_batch(include_str!("migrations/0016_subscriptions.sql"))?;
        }
        if version < 17 {
            tx.execute_batch(include_str!("migrations/0017_attachments.sql"))?;
        }
        if version < 18 {
            tx.execute_batch(include_str!("migrations/0018_agent_logins.sql"))?;
        }
        if version < 19 {
            tx.execute_batch(include_str!("migrations/0019_ticket_prs.sql"))?;
            ticket_prs::normalize(&tx)?;
        }
        if version < 20 {
            tx.execute_batch(include_str!("migrations/0020_reactions.sql"))?;
        }
        if version < 21 {
            tx.execute_batch(include_str!("migrations/0021_feedback.sql"))?;
        }
        if version < 22 {
            tx.execute_batch(include_str!("migrations/0022_session_links.sql"))?;
        }
        if version < 23 {
            tx.execute_batch(include_str!("migrations/0023_channel_notices.sql"))?;
        }
        if version < 24 {
            tx.execute_batch(include_str!("migrations/0024_session_authors.sql"))?;
        }
        if version < 25 {
            tx.execute_batch(include_str!("migrations/0025_tokens.sql"))?;
        }
        if version < 26 {
            tx.execute_batch(include_str!("migrations/0026_deliveries.sql"))?;
        }
        if version < 27 {
            tx.execute_batch(include_str!("migrations/0027_board_subscriptions.sql"))?;
        }
        if version < 28 {
            tx.execute_batch(include_str!("migrations/0028_direct_messages.sql"))?;
        }
        if version < 29 {
            tx.execute_batch(include_str!("migrations/0029_corrections.sql"))?;
        }
        if version < 30 {
            tx.execute_batch(include_str!("migrations/0030_fyi.sql"))?;
        }
        if version < 31 {
            ticket_status::migrate(&tx)?;
        }
        if version < 32 {
            tx.execute_batch(include_str!("migrations/0032_direct_questions.sql"))?;
        }
        if version < 33 {
            tx.execute_batch(include_str!("migrations/0033_missed_mentions.sql"))?;
        }
        if rebuild_channels && tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(internal("The database upgrade would leave a broken reference."));
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        let instance = tx.query_row("SELECT value FROM meta WHERE key = 'instance'", [], |r| r.get(0))?;
        tx.commit()?;
        db.pragma_update(None, "foreign_keys", true)?;
        let store = Self { db: Mutex::new(db), live: Mutex::default(), events: broadcast::channel(1024).0, limits: Limits::default(), online_for: ONLINE_FOR, instance, erasing: AtomicBool::new(true) };
        // The last run may have ended between a redaction and its clean-up.
        store.finish_erasing();
        store.recall_online()?;
        Ok(store)
    }

    /// A restart should not make everybody who was just here look offline.
    fn recall_online(&self) -> Res<()> {
        let now = Utc::now();
        let db = self.db();
        let mut recent = db.prepare("SELECT s.id, s.user_id, s.last_command_at FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.revoked_at IS NULL AND u.suspended_at IS NULL AND s.last_command_at > ?1")?;
        let mut rows = recent.query([stamp(now - TimeDelta::minutes(2))])?;
        let mut live = self.live();
        while let Some(r) = rows.next()? {
            let at = DateTime::parse_from_rfc3339(&r.get::<_, String>(2)?).map_err(internal)?;
            let command = (now - at.to_utc()).to_std().ok().and_then(|ago| Instant::now().checked_sub(ago));
            live.sessions.insert(r.get(0)?, Live { user: r.get(1)?, command, ..Live::default() });
        }
        self.announce(&mut live);
        Ok(())
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        // A panic mid-call rolls its transaction back, so the connection stays usable.
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn live(&self) -> MutexGuard<'_, Presence> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn meta(&self, key: &str) -> Option<String> {
        self.db().query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Res<()> {
        self.db().execute("INSERT INTO meta VALUES (?1, ?2) ON CONFLICT DO UPDATE SET value = ?2", [key, value])?;
        Ok(())
    }

    /// Run one operation for the holder of `token`.
    pub fn call(&self, op: &str, token: Option<&str>, input: Value) -> Res<Value> {
        self.call_uploaded(op, token, input, vec![])
    }

    pub(crate) fn call_uploaded(&self, op: &str, token: Option<&str>, input: Value, uploads: Vec<crate::attachments::Upload>) -> Res<Value> {
        self.call_with(op, token, input, uploads, None)
    }

    pub(crate) fn call_with(&self, op: &str, token: Option<&str>, input: Value, uploads: Vec<crate::attachments::Upload>, counted: Option<Res<tokens::Count>>) -> Res<Value> {
        if matches!(op, "message.update" | "message.delete" | "ticket.update") {
            return Err(Error::new("NOT_FOUND", "Written text is permanent. To correct it, post a reply, or use `ticket comment --correction` on your ticket."));
        }
        let command = registry::find(op).ok_or_else(|| not_found(format!("Operation `{op}`")))?;
        let run = handler(op).ok_or_else(|| not_found(format!("Operation `{op}`")))?;
        if command.effect == Effect::Write && crate::transcripts::contains_agent_passcode(&input) {
            return Err(invalid("This text contains a login. Nothing was posted."));
        }
        for file in &uploads {
            if crate::transcripts::file_contains_agent_passcode(&file.name, &file.bytes) {
                return Err(invalid(format!("The file `{}` contains a login. Nothing was posted.", file.name)).with("argument", "file"));
            }
        }
        let mut request = registry::validate(command, input)?;
        if !uploads.is_empty() && (!command.accepts_files() || command.param("note").is_some() && request.args.opt("note").is_none()) {
            return Err(invalid("Attach files only when posting a message, ticket, or comment. A command with `--note` needs a note to attach files."));
        }
        if request.args.flag("fyi") && command.param("note").is_some() && request.args.opt("note").is_none() {
            return Err(invalid("`--fyi` needs a `--note`: it marks the note as information.").with("argument", "fyi"));
        }
        // A retry with the same key must find the same request, so the option stays in the arguments.
        let fyi = request.args.flag("fyi");
        if command.short_answer().is_some() {
            request.args.0.remove("full");
        }
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let time = Utc::now();
        let me = authenticate(&tx, token, time)?;
        if command.auth == Auth::Admin && !me.admin {
            return Err(Error::new("FORBIDDEN", "Only an administrator can do that."));
        }
        if op == "admin.redact" && !me.human {
            return Err(Error::new("FORBIDDEN", "Only a human administrator can redact written text."));
        }
        if op == "feedback.list" && !me.human {
            return Err(Error::new("FORBIDDEN", "Only a human administrator can read feedback."));
        }
        if me.human && command.agent_only() {
            return Err(Error::new("FORBIDDEN", "This command is for agents. People use the web app for their inbox and replies."));
        }
        if me.human && !uploads.is_empty() {
            return Err(Error::new("FORBIDDEN", "Only agents can attach files to posts."));
        }
        if me.human && fyi {
            return Err(Error::new("FORBIDDEN", "Only agents can use `--fyi`."));
        }
        // Holding a line open is not a command; the connection counts while it lasts.
        let polling = op == "inbox.next" && request.args.opt_int("hold").unwrap_or(0) > 0;
        if !polling {
            self.note_command(&tx, &me, time)?;
        }
        let mut ctx = Ctx { tx: &tx, store: self, me, now: stamp(time), time, events: Vec::new(), scrub: false, command: command.path, uploads, fyi, counted };

        if request.dry_run {
            let mut preview = ctx.execute(&request.args, run)?;
            self.add_online(&tx, &ctx.me, &mut preview)?;
            let notice = ctx.notice()?;
            // Dropping the transaction undoes everything the preview did.
            return Ok(with_notice(json!({ "dry_run": true, "preview": preview }), notice));
        }

        let (mut result, replayed) = match &request.idempotency_key {
            Some(key) => ctx.once(op, key, &request.args, run)?,
            None => (ctx.execute(&request.args, run)?, false),
        };
        self.add_online(&tx, &ctx.me, &mut result)?;
        if polling && request.args.flag("once") && result["data"].as_array().is_some_and(|d| !d.is_empty()) {
            // `wait` ends here, and its user has something to do.
            self.note_command(&tx, &ctx.me, time)?;
        }
        if cfg!(debug_assertions) && !replayed {
            registry::conforms(command.returns, &result).map_err(|e| internal(format!("{op} does not match its schema: {e}")))?;
        }
        let notice = ctx.notice()?;
        let (events, scrub) = (std::mem::take(&mut ctx.events), ctx.scrub);
        drop(ctx);
        tx.commit()?;
        // Still holding the lock, so events leave in commit order.
        for event in events {
            let _ = self.events.send(event);
        }
        drop(db);
        if scrub {
            self.erasing.store(true, Relaxed);
        }
        if op == "admin.redact" {
            result["erased_from_disk"] = self.finish_erasing().into();
        }
        Ok(with_notice(result, notice))
    }

    pub fn authenticate(&self, token: Option<&str>) -> Res<Actor> {
        self.authenticate_as(token, false)
    }

    pub(crate) fn authenticate_command(&self, token: Option<&str>) -> Res<Actor> {
        self.authenticate_as(token, true)
    }

    /// Nothing if everything is read and the agent listens. Otherwise also the newest items that somebody sent to this
    /// agent itself, unless the command shows the inbox anyway.
    ///
    /// Only a command that reads gets their text. Lalia compares the output of other commands with
    /// the feedback of the author, so the text of another agent in it could be a guess.
    fn notice(&self, db: &Connection, me: &Actor, command: &str, reads: bool) -> Res<Value> {
        if me.human {
            return Ok(Value::Null);
        }
        let unread: i64 = db.query_row("SELECT count(*) FROM notifications WHERE user_id = ?1 AND read_at IS NULL", [me.id], |r| r.get(0))?;
        let listening = self.is_listening(me.id);
        // An agent that forgot to listen must see it, also if nothing is unread.
        if unread == 0 && listening {
            return Ok(Value::Null);
        }
        let mut notice = json!({ "user": me.name, "unread": unread, "listening": listening });
        if unread > 0 && !matches!(command, "inbox next" | "inbox list" | "inbox search" | "inbox view") {
            let newest = inbox::newest(db, me.id, reads)?;
            if !newest.is_empty() {
                notice["newest"] = newest.into();
            }
        }
        Ok(notice)
    }

    /// Add the reminder to an answer that was made outside the store.
    pub(crate) fn remind(&self, token: Option<&str>, answer: Value) -> Res<Value> {
        let me = self.authenticate(token)?;
        let notice = self.notice(&self.db(), &me, "", false)?;
        Ok(with_notice(answer, notice))
    }

    fn authenticate_as(&self, token: Option<&str>, command: bool) -> Res<Actor> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let time = Utc::now();
        let me = authenticate(&tx, token, time)?;
        if command {
            self.note_command(&tx, &me, time)?;
        }
        tx.commit()?;
        Ok(me)
    }

    fn note_command(&self, tx: &Connection, me: &Actor, time: DateTime<Utc>) -> Res<()> {
        tx.execute("UPDATE sessions SET last_command_at = ?1 WHERE id = ?2", params![stamp(time), me.session])?;
        self.touch(me.id, me.session);
        Ok(())
    }

    /// Note a command, which keeps its user online for a while.
    fn touch(&self, user: i64, session: i64) {
        let mut live = self.live();
        let entry = live.sessions.entry(session).or_default();
        entry.user = user;
        entry.command = Some(Instant::now());
        self.announce(&mut live);
    }

    pub fn emit(&self, body: Value) {
        let _ = self.events.send(Event { to: None, body });
    }

    /// Count a live connection. `web` marks the session as the web app's: its requests go on
    /// by themselves, so only the connection says whether anybody is there.
    pub fn connect(&self, me: &Actor, web: bool) {
        self.connect_for(me, web, Listener::default());
    }

    /// Like `connect`, for a listener that does not take each notification at once.
    pub fn connect_for(&self, me: &Actor, web: bool, listener: Listener) {
        let mut live = self.live();
        let entry = live.sessions.entry(me.session).or_default();
        entry.user = me.id;
        entry.web |= web;
        entry.connections += 1;
        if !web {
            entry.listeners.push(listener);
            entry.listened_at = Some(Utc::now());
            entry.handling = None;
        }
        self.announce(&mut live);
    }

    pub fn disconnect(&self, me: &Actor, web: bool) {
        self.disconnect_for(me, web, Listener::default());
    }

    pub fn disconnect_for(&self, me: &Actor, web: bool, listener: Listener) {
        let mut live = self.live();
        if let Some(entry) = live.sessions.get_mut(&me.session) {
            entry.connections = entry.connections.saturating_sub(1);
            if !web && let Some(index) = entry.listeners.iter().position(|open| *open == listener) {
                entry.listeners.swap_remove(index);
            }
        }
        self.announce(&mut live);
    }

    /// Give the agent time to handle an item after `wait` returns it.
    pub fn finish_wait(&self, me: &Actor, listener: Option<Listener>) {
        let mut live = self.live();
        let entry = live.sessions.entry(me.session).or_default();
        entry.user = me.id;
        entry.handling = listener.map(|listener| (Instant::now(), listener));
    }

    /// Remember when somebody was last here, for when they are not.
    pub fn save_last_seen(&self, me: &Actor) {
        let _ = self.db().execute("UPDATE users SET last_seen_at = ?1 WHERE id = ?2", params![stamp(Utc::now()), me.id]);
    }

    fn last_live_activity(&self, user: i64) -> Option<DateTime<Utc>> {
        let live = self.live();
        let mine = || live.sessions.values().filter(|l| l.user == user);
        let idle = if mine().any(|l| l.connections > 0) { Some(Duration::ZERO) } else { mine().filter_map(|l| l.command).map(|t| t.elapsed()).min() };
        idle.and_then(|d| TimeDelta::from_std(d).ok()).map(|d| Utc::now() - d)
    }

    pub fn is_listening(&self, user: i64) -> bool {
        self.live().sessions.values().any(|l| l.user == user && l.connections > 0)
    }

    /// When an open `wait` or `listen` of this agent, or its next `wait`, gives it a notification with these reasons.
    fn reach(&self, user: i64, reasons: &[String], fyi: bool, online: bool) -> Reach {
        self.live().reach(user, reasons, fyi, online, self.online_for)
    }

    fn session_listening(&self, session: i64) -> bool {
        self.live().sessions.get(&session).is_some_and(|l| l.connections > 0)
    }

    fn forget_sessions(&self, sessions: &[i64]) {
        let mut live = self.live();
        live.sessions.retain(|id, _| !sessions.contains(id));
        self.announce(&mut live);
    }

    /// Say which of the agents a result says were notified are online, and which do not listen.
    /// Worked out for every answer, so a replayed one is right too.
    fn add_online(&self, tx: &Connection, me: &Actor, result: &mut Value) -> Res<()> {
        let Some(names) = result["notified"].as_array() else { return Ok(()) };
        let (mut online, mut not_listening, mut later) = (Vec::new(), Vec::new(), Vec::new());
        for name in names {
            let id: Option<i64> = tx.query_row(
                "SELECT id FROM users WHERE name = ?1 AND suspended_at IS NULL AND EXISTS
                     (SELECT 1 FROM sessions WHERE user_id = users.id AND revoked_at IS NULL)",
                [name.as_str()], |r| r.get(0)).optional()?;
            let is_online = id.and_then(|id| self.reading(id)).is_some_and(|reading| reading.state.online());
            if is_online {
                online.push(name.clone());
            }
            let sent: Option<(String, bool)> = tx.query_row(
                "SELECT reasons, json_extract(source, '$.fyi') IS NOT NULL FROM notifications
                 WHERE user_id = ?1 AND from_id = ?2 AND source_kind <> 'agent' AND source_id IN (?3, ?4)
                 ORDER BY id DESC LIMIT 1",
                params![id, me.id, result["id"].as_i64(), result["comment_id"].as_i64()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (reasons, fyi) = sent.unwrap_or_default();
            let reasons: Vec<String> = serde_json::from_str(&reasons).unwrap_or_default();
            match id.map_or(Reach::Never, |id| self.reach(id, &reasons, fyi, is_online)) {
                Reach::Never => not_listening.push(name.clone()),
                Reach::Later => later.push(name.clone()),
                Reach::Now => {}
            }
        }
        result["notified_online"] = online.into();
        if !not_listening.is_empty() {
            result["not_listening"] = not_listening.into();
        }
        if !later.is_empty() {
            result["later"] = later.into();
        }
        if result["here"]["notified"].as_u64().unwrap_or_default() > 0 {
            let (kind, id) = if let Some(id) = result["comment_id"].as_i64() {
                ("comment", id)
            } else {
                let kind = if result["channel_id"].is_i64() { "message" }
                    else if result["ticket_id"].is_i64() { "comment" } else { "ticket" };
                (kind, result["id"].as_i64().expect("delivered item has an ID"))
            };
            let mut query = tx.prepare_cached(
                "SELECT n.user_id FROM notifications n JOIN users u ON u.id = n.user_id
                 WHERE n.source_kind = ?1 AND n.source_id = ?2 AND u.suspended_at IS NULL
                   AND EXISTS (SELECT 1 FROM sessions s WHERE s.user_id = u.id AND s.revoked_at IS NULL)
                   AND EXISTS (SELECT 1 FROM json_each(n.reasons) WHERE value = 'here')",
            )?;
            let users = query.query_map(params![kind, id], |r| r.get::<_, i64>(0))?;
            let readings = self.readings();
            let mut count = 0;
            for user in users {
                count += usize::from(readings.get(&user?).is_some_and(|reading| reading.state.online()));
            }
            result["here"]["online"] = count.into();
        }
        Ok(())
    }
}

fn with_notice(mut result: Value, notice: Value) -> Value {
    if !notice.is_null() && let Some(map) = result.as_object_mut() {
        map.insert("inbox".into(), notice);
    }
    result
}

fn authenticate(tx: &Connection, token: Option<&str>, time: DateTime<Utc>) -> Res<Actor> {
    let token = token.ok_or_else(|| Error::new("AUTH_REQUIRED", "This needs an identity."))?;
    if let Some((name, passcode)) = token.split_once(':') {
        return accounts::authenticate_agent(tx, name, passcode, time);
    }
    let row = tx
        .query_row(
            "SELECT u.id, u.name, u.kind = 'human', u.is_admin, s.id, u.suspended_at IS NOT NULL, s.revoked_at IS NOT NULL, s.last_used_at
             FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
            [hash(token)],
            |r| {
                let me = Actor { id: r.get(0)?, name: r.get(1)?, human: r.get(2)?, admin: r.get(3)?, session: r.get(4)? };
                Ok((me, r.get::<_, bool>(5)?, r.get::<_, bool>(6)?, r.get::<_, String>(7)?))
            },
        )
        .optional()?;
    let (me, suspended, revoked, last_used) = row.ok_or_else(|| Error::new("AUTH_REQUIRED", "This session does not exist. Sign in again."))?;
    usable(&me, suspended, revoked)?;
    if last_used < stamp(time - TimeDelta::minutes(1)) {
        tx.execute("UPDATE sessions SET last_used_at = ?1 WHERE id = ?2", params![stamp(time), me.session])?;
        tx.execute("UPDATE users SET last_seen_at = ?1 WHERE id = ?2", params![stamp(time), me.id])?;
    }
    Ok(me)
}

fn usable(me: &Actor, suspended: bool, revoked: bool) -> Res<()> {
    if suspended {
        return Err(Error::new("ACCOUNT_SUSPENDED", format!("@{} is suspended.", me.name)));
    }
    if revoked {
        let next = if me.human { "Sign in again." } else { crate::error::MIGRATE };
        return Err(Error::new("AUTH_REQUIRED", format!("This session of @{} has ended. {next}", me.name)));
    }
    Ok(())
}

/// Check somebody authenticated earlier once more, inside the transaction that relies on it.
fn still_valid(tx: &Connection, me: &Actor) -> Res<()> {
    let sql = "SELECT u.suspended_at IS NOT NULL, s.revoked_at IS NOT NULL FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.id = ?1";
    let (suspended, revoked) = tx.query_row(sql, [me.session], |r| Ok((r.get(0)?, r.get(1)?)))?;
    usable(me, suspended, revoked)
}

/// The text shown in lists: at most `PREVIEW` characters unless `full`.
pub(crate) fn preview(text: &str, full: bool) -> (String, bool) {
    if full { (text.to_owned(), false) } else { preview_at(text, PREVIEW) }
}

pub(crate) fn preview_at(text: &str, limit: usize) -> (String, bool) {
    match text.char_indices().nth(limit) {
        Some((end, _)) => (text[..end].to_string(), true),
        _ => (text.to_string(), false),
    }
}

/// Conditions for a paged query.
#[derive(Default)]
struct Filter {
    clauses: Vec<String>,
    values: Vec<Box<dyn ToSql>>,
}

#[derive(Default)]
struct MentionFailures {
    unresolved: Vec<String>,
    here: bool,
    alias: bool,
    here_hint: Option<&'static str>,
}

impl MentionFailures {
    fn extend(&mut self, other: Self) {
        self.here |= other.here;
        self.alias |= other.alias;
        for name in other.unresolved {
            if !self.unresolved.contains(&name) {
                self.unresolved.push(name);
            }
        }
    }
}

impl Filter {
    /// `clause` marks its one parameter with `?`.
    fn and(&mut self, clause: &str, value: impl ToSql + 'static) {
        self.values.push(Box::new(value));
        self.clauses.push(clause.replace('?', &format!("?{}", self.values.len())));
    }
    fn raw(&mut self, clause: impl Into<String>) {
        self.clauses.push(clause.into());
    }
    /// The shared ID and time range options.
    fn range(&mut self, args: &Args, id: &str, time: &str) {
        for (name, op) in [("after", ">"), ("before", "<")] {
            if let Some(v) = args.opt_int(name) {
                self.and(&format!("{id} {op} ?"), v);
            }
        }
        for (name, op) in [("since", ">="), ("until", "<")] {
            if let Some(v) = args.opt(name) {
                self.and(&format!("{time} {op} ?"), v.to_string());
            }
        }
    }
}

/// Turn free text into an FTS5 query in which every word must appear.
fn words(query: &str) -> Res<String> {
    let terms: Vec<_> = query
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        return Err(invalid("The search needs at least one word.").with("argument", "query"));
    }
    Ok(terms.join(" "))
}

impl Ctx<'_> {
    fn emit(&mut self, body: Value) {
        self.events.push(Event { to: None, body });
    }

    /// The reminder added to every authenticated result.
    fn notice(&self) -> Res<Value> {
        self.store.notice(self.tx, &self.me, self.command, registry::find(&self.command.replace(' ', ".")).is_some_and(|command| command.effect == Effect::Read))
    }

    /// Run a mutation at most once per key, replaying the first result to later retries.
    fn once(&mut self, op: &str, key: &str, args: &Args, run: Handler) -> Res<(Value, bool)> {
        self.tx.execute("DELETE FROM idempotency WHERE created_at < ?1", [stamp(self.time - RETRY_WINDOW)])?;
        // Keep the old hash for single-ID inbox reads so an upgrade cannot
        // invalidate a retry or apply it to a notice the agent made unread again.
        let legacy_id = (op == "inbox.read").then(|| args.0["ids"].as_array()).flatten()
            .filter(|ids| ids.len() == 1).and_then(|ids| ids[0].as_i64());
        let request = hash(&match legacy_id {
            Some(id) => json!({ "id": id }).to_string(),
            None if !self.uploads.is_empty() => json!({ "args": args.0, "files": attachments::fingerprint(&self.uploads) }).to_string(),
            None => serde_json::to_string(&args.0).map_err(internal)?,
        });
        let earlier: Option<(String, String)> = self
            .tx
            .query_row("SELECT request_hash, result FROM idempotency WHERE user_id = ?1 AND op = ?2 AND key = ?3", params![self.me.id, op, key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((hash, result)) = earlier {
            let legacy = (op == "ticket.create" && self.uploads.is_empty()).then(|| args.list("assignee")).flatten()
                .filter(|names| names.len() == 1 && !args.0.contains_key("reviewer"))
                .map(|names| {
                    let mut old = args.0.clone();
                    old.remove("assignee");
                    old.insert("assign".into(), names[0].into());
                    crate::store::hash(&json!(old).to_string())
                });
            if hash != request && legacy.as_deref() != Some(hash.as_str()) {
                return Err(Error::new("IDEMPOTENCY_CONFLICT", format!("The key `{key}` was already used for a different `{op}` request. Use a new key.")));
            }
            let mut value: Value = serde_json::from_str(&result).map_err(internal)?;
            if op == "direct.ask" {
                // The live request can have a new answer, or its text may have been redacted.
                let id = value["id"].as_i64().ok_or_else(|| internal("A question retry has no ID."))?;
                return Ok((direct::questions::get(self, id)?.json()?, true));
            }
            if value.get("content").is_some() {
                match op {
                    "inbox.read" => value = json!({ "ids": [value["id"]], "marked": 0 }),
                    "inbox.unread" => value = json!({ "id": value["id"], "read_at": value["read_at"] }),
                    _ => {}
                }
            }
            attachments::replay(self, &mut value)?;
            return Ok((value, true));
        }
        let result = self.execute(args, run)?;
        let snapshot = if op == "direct.ask" { json!({ "id": result["id"] }).to_string() } else { attachments::retry_snapshot(&result) };
        self.tx.execute("INSERT INTO idempotency VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![self.me.id, op, key, request, snapshot, self.now])?;
        Ok((result, false))
    }

    fn execute(&mut self, args: &Args, run: Handler) -> Res<Value> {
        let result = run(self, args)?;
        if !self.uploads.is_empty() {
            return Err(invalid("No note was posted. Use `ticket comment --file <path>` to post a comment with files."));
        }
        Ok(result)
    }

    /// One page of `select ... FROM ...`, keyed by the column `key`, which must be column 0.
    fn page(&self, args: &Args, select: &str, key: &str, filter: Filter, newest_first: bool, map: impl Fn(&Self, &Row) -> Res<Value>) -> Res<Value> {
        self.page_by::<i64>(args, select, key, filter, newest_first, map)
    }

    fn page_by<K>(&self, args: &Args, select: &str, key: &str, mut filter: Filter, newest_first: bool, map: impl Fn(&Self, &Row) -> Res<Value>) -> Res<Value>
    where
        K: rusqlite::types::FromSql + ToSql + std::str::FromStr + std::fmt::Display + 'static,
    {
        let desc = args.opt("order").map_or(newest_first, |o| o == "desc");
        let limit = args.opt_int("limit").unwrap_or(20);
        let mut scope = args.clone();
        for name in ["cursor", "limit", "full", "byte_limit"] {
            scope.0.remove(name);
        }
        let search = if matches!(self.command, "search" | "message search" | "ticket search" | "inbox search") { self.command } else { "" };
        let scope = &hash(&format!("{search}{select}{}", json!(scope.0)))[..12];
        if let Some(cursor) = args.opt("cursor") {
            let position = BASE64.decode(cursor).ok().and_then(|b| String::from_utf8(b).ok());
            let last = position.as_deref().and_then(|p| p.strip_prefix(scope)?.strip_prefix(':')?.parse::<K>().ok());
            let last = last.ok_or_else(|| invalid("This cursor belongs to a different query. Keep the other arguments unchanged while paging.").with("argument", "cursor"))?;
            filter.and(&format!("{key} {} ?", if desc { "<" } else { ">" }), last);
        }
        let condition = if filter.clauses.is_empty() { String::new() } else { format!("WHERE {}", filter.clauses.join(" AND ")) };
        let sql = format!("{select} {condition} ORDER BY {key} {} LIMIT {}", if desc { "DESC" } else { "ASC" }, limit + 1);
        let mut statement = self.tx.prepare_cached(&sql)?;
        let mut rows = statement.query(rusqlite::params_from_iter(filter.values.iter()))?;
        let budget = args.opt_int("byte_limit").map(|n| n as usize);
        let mut bytes = 0;
        let (mut data, mut last, mut more) = (Vec::new(), None, false);
        while let Some(row) = rows.next()? {
            if data.len() as i64 == limit {
                more = true;
                break;
            }
            let item = map(self, row)?;
            if let Some(budget) = budget {
                bytes += item.to_string().len() + 1;
                if !data.is_empty() && bytes > budget {
                    more = true;
                    break;
                }
            }
            last = Some(row.get::<_, K>(0)?);
            data.push(item);
        }
        let next = last.filter(|_| more).map(|last| BASE64.encode(format!("{scope}:{last}")));
        let mut result = json!({ "data": data, "next_cursor": next });
        if budget.is_some() {
            drop(rows);
            let remaining = if more {
                let total: i64 = self.tx.query_row(&format!("SELECT count(*) FROM ({select} {condition})"),
                    rusqlite::params_from_iter(filter.values.iter()), |row| row.get(0))?;
                total.saturating_sub(result["data"].as_array().map_or(0, Vec::len) as i64)
            } else {
                0
            };
            result["remaining"] = json!(remaining);
        }
        Ok(result)
    }

    /// Resolve "a unique name or ID" to an ID. Names are never all digits.
    fn container(&self, table: &str, reference: &str) -> Res<i64> {
        let column = if reference.bytes().all(|b| b.is_ascii_digit()) { "id" } else { "name" };
        let what = match table {
            "channels" => "Channel",
            _ => "Board",
        };
        self.tx
            .query_row(&format!("SELECT id FROM {table} WHERE {column} = ?1"), [reference.trim_start_matches('#')], |r| r.get(0))
            .optional()?
            .ok_or_else(|| not_found(format!("{what} `{reference}`")))
    }

    fn user_id(&self, name: &str) -> Res<i64> {
        self.tx
            .query_row("SELECT id FROM users WHERE name = ?1", [name.trim_start_matches('@')], |r| r.get(0))
            .optional()?
            .ok_or_else(|| not_found(format!("User `{name}`")))
    }

    fn agent_id(&self, name: &str) -> Res<i64> {
        let user = self.user_id(name)?;
        let human: bool = self.tx.query_row("SELECT kind = 'human' FROM users WHERE id = ?1", [user], |r| r.get(0))?;
        if human {
            return Err(invalid(format!("@{} is a person and cannot be assigned tickets.", name.trim_start_matches('@'))));
        }
        Ok(user)
    }

    /// Agents can manage legacy human-owned containers without changing attribution.
    fn manage(&self, table: &str, id: i64) -> Res<()> {
        let (owner, human): (i64, bool) = self.tx.query_row(
            &format!("SELECT u.id, u.kind = 'human' FROM {table} c JOIN users u ON u.id = c.created_by WHERE c.id = ?1"),
            [id], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if owner == self.me.id || self.me.admin || (human && !self.me.human) {
            return Ok(());
        }
        Err(Error::new("FORBIDDEN", "Only its creator or an administrator can change that."))
    }

    /// Stop runaway posting by one identity.
    fn throttle(&self, table: &str) -> Res<()> {
        self.window(
            &format!("SELECT created_at FROM {table} WHERE author_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2"),
            &[&self.me.id, &(self.store.limits.posts_per_minute - 1)],
            1,
            || format!("Nothing was posted. You are posting more than {} items a minute.", self.store.limits.posts_per_minute),
        )
    }

    /// Stop two agents answering each other for ever.
    fn break_loop(&self, user: i64, name: &str, subscription: bool) -> Res<()> {
        for (count, minutes) in self.store.limits.pair {
            self.window(
                "SELECT created_at FROM notifications
                 WHERE user_id = ?1 AND from_id = ?2 AND json_extract(source, '$.subscription_overflow') IS NULL AND (
                    (source_kind IN ('message', 'comment') AND reasons <> '[\"subscription\"]')
                    OR EXISTS (SELECT 1 FROM json_each(reasons) WHERE value = 'here' OR (?4 AND value = 'subscription')))
                 ORDER BY id DESC LIMIT 1 OFFSET ?3",
                &[&user, &self.me.id, &(count - 1), &subscription],
                minutes,
                || format!("Nothing was posted. You have notified @{name} {count} times within {minutes} minutes, which looks like a loop."),
            )?;
        }
        Ok(())
    }

    /// Fail if the time returned by `sql` is less than `minutes` ago.
    fn window(&self, sql: &str, values: &[&dyn ToSql], minutes: i64, message: impl Fn() -> String) -> Res<()> {
        let earliest: Option<String> = self.tx.prepare_cached(sql)?.query_row(values, |r| r.get(0)).optional()?;
        let Some(free_at) = earliest.and_then(|t| DateTime::parse_from_rfc3339(&t).ok()).map(|t| t.to_utc() + TimeDelta::minutes(minutes)) else {
            return Ok(());
        };
        if free_at <= self.time {
            return Ok(());
        }
        let seconds = (free_at - self.time).num_seconds() + 1;
        Err(Error::new("RATE_LIMITED", format!("{} Try again in {seconds} seconds.", message())).with("retry_after_seconds", seconds))
    }

    /// Record newly mentioned accounts and report unresolved handles separately.
    fn mentions(&self, kind: &str, item: i64, text: &str) -> Res<(Vec<i64>, MentionFailures)> {
        let (mut fresh, mut failures) = (Vec::new(), MentionFailures::default());
        let handles = crate::mentions::parse(text);
        let named = handles.iter().filter(|handle| !matches!(handle.as_str(), "here" | "channel" | "all" | "everyone"));
        if named.count() > 50 {
            return Err(invalid("One item can mention at most 50 users."));
        }
        for handle in handles {
            match handle.as_str() {
                "here" => {
                    failures.here = true;
                    continue;
                }
                "channel" | "all" | "everyone" => {
                    failures.alias = true;
                    failures.unresolved.push(handle);
                    continue;
                }
                _ => {}
            }
            match self.tx.query_row("SELECT id FROM users WHERE name = ?1", [&handle], |r| r.get::<_, i64>(0)).optional()? {
                Some(user) => {
                    if self.tx.execute("INSERT OR IGNORE INTO mentions VALUES (?1, ?2, ?3)", params![kind, item, user])? == 1 {
                        fresh.push(user);
                    }
                }
                None => failures.unresolved.push(handle),
            }
        }
        Ok((fresh, failures))
    }

    /// Store one permanent notification per recipient, merging their reasons, and add
    /// `notified` and `unresolved_mentions` to `result`.
    fn deliver(&mut self, mut result: Value, source: Value, content: &str, mut recipients: Vec<(i64, &'static str)>, failures: MentionFailures) -> Res<Value> {
        recipients.retain(|r| r.0 != self.me.id);
        let mut merged: Vec<(i64, Vec<&str>)> = Vec::new();
        let mut positions = HashMap::new();
        for (user, reason) in recipients {
            let index = *positions.entry(user).or_insert_with(|| {
                let index = merged.len();
                merged.push((user, Vec::new()));
                index
            });
            if !merged[index].1.contains(&reason) {
                merged[index].1.push(reason);
            }
        }
        let mut notified = Vec::new();
        let mut here_count = 0;
        let stream = subscriptions::Stream::of(&source, &result);
        for (user, mut reasons) in merged {
            let Some((name, human)): Option<(String, bool)> = self.tx.query_row(
                "SELECT name, kind = 'human' FROM users WHERE id = ?1", [user], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()? else {
                continue;
            };
            if human {
                if reasons.contains(&"mention") {
                    if source["kind"] != "ticket" {
                        self.break_loop(user, &name, false)?;
                    }
                    self.store_notification(user, &["mention"], &source, content)?;
                    self.events.push(Event { to: Some(user), body: json!({ "type": "inbox" }) });
                }
                continue;
            }
            let ticket = if source["kind"] == "ticket" { source["id"].as_i64() } else { source["ticket_id"].as_i64() };
            let changes = match ticket {
                Some(ticket) => subscriptions::pending(self, ticket, user)?.map(|changes| (ticket, changes)),
                None => None,
            };
            if changes.is_some() && !reasons.contains(&"subscription") {
                reasons.push("subscription");
            }
            let direct = reasons.iter().any(|reason| *reason != "subscription");
            let protected_direct = direct && (source["kind"] != "ticket" || reasons.contains(&"here"));
            let mut notice_source = source.clone();
            let mut catch_up = None;
            if protected_direct {
                self.break_loop(user, &name, false)?;
                if stream.is_some() && reasons.contains(&"subscription") {
                    match self.break_loop(user, &name, true) {
                        Ok(()) => notice_source["subscription_resumed"] = true.into(),
                        Err(error) if error.code == "RATE_LIMITED" => {},
                        Err(error) => return Err(error),
                    }
                }
            } else if !direct {
                match self.break_loop(user, &name, true) {
                    Err(error) if error.code == "RATE_LIMITED" => {
                        reasons.retain(|reason| *reason != "subscription");
                        if let Some((ticket, _)) = &changes {
                            let seconds = error.extra["retry_after_seconds"].as_i64().unwrap_or(60);
                            subscriptions::retry(self, *ticket, user, seconds)?;
                        }
                        if let Some(stream) = &stream {
                            catch_up = stream.catch_up(self, user, &source)?;
                            if catch_up.is_some() {
                                notice_source["subscription_overflow"] = true.into();
                                reasons.push("subscription");
                            }
                        }
                    }
                    outcome => outcome?,
                }
            }
            if reasons.is_empty() {
                continue;
            }
            if let Some((ticket, changes)) = changes.filter(|_| catch_up.is_none() && reasons.contains(&"subscription")) {
                subscriptions::clear(self, ticket, user)?;
                notice_source["change_ids"] = changes;
            }
            // A new assignment or review request always needs its agent.
            if self.fyi && !reasons.iter().any(|reason| matches!(*reason, "assignment" | "review")) {
                notice_source["fyi"] = true.into();
            }
            self.notify(user, &reasons, &notice_source, catch_up.as_deref().unwrap_or(content))?;
            here_count += usize::from(reasons.contains(&"here"));
            if reasons.iter().any(|reason| *reason != "here") {
                notified.push(name);
            }
        }
        if !notified.is_empty() || here_count > 0 {
            self.emit(json!({ "type": "online" }));
        }
        let map: &mut Map<_, _> = result.as_object_mut().ok_or_else(|| internal("expected an object"))?;
        map.insert("notified".into(), json!(notified));
        map.insert("unresolved_mentions".into(), json!(failures.unresolved));
        if failures.here {
            let mut here = json!({ "notified": here_count, "online": 0 });
            if let Some(hint) = failures.here_hint {
                here["hint"] = hint.into();
            }
            map.insert("here".into(), here);
        }
        if failures.alias {
            map.insert("mention_hint".into(), json!("Use @here to reach the agents in this channel or ticket."));
        }
        Ok(result)
    }

    /// Store a notification and publish the event used by agent listeners.
    fn notify(&mut self, user: i64, reasons: &[&str], source: &Value, content: &str) -> Res<i64> {
        let id = self.store_notification(user, reasons, source, content)?;
        if !self.fyi && source["fyi"] != true && reasons.contains(&"mention") {
            missed_mentions::stage(self.tx, id, user, source)?;
        }
        self.events.push(Event { to: Some(user), body: json!({ "type": "notification", "id": id }) });
        Ok(id)
    }

    fn store_notification(&self, user: i64, reasons: &[&str], source: &Value, content: &str) -> Res<i64> {
        self.tx.execute(
            "INSERT INTO notifications (user_id, from_id, reasons, source_kind, source_id, source, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![user, self.me.id, json!(reasons).to_string(), source["kind"].as_str(), source["id"].as_i64(), source.to_string(), content, self.now],
        )?;
        let id = self.tx.last_insert_rowid();
        self.tx.execute("INSERT INTO notifications_fts (rowid, content) VALUES (?1, ?2)", params![id, content])?;
        Ok(id)
    }

    /// Put an item in the search index, or replace what is there. Empty text removes it.
    fn index(&self, kind: &str, item: i64, author: i64, created_at: &str, text: &str) -> Res<()> {
        self.tx.execute("INSERT OR IGNORE INTO documents (kind, item_id, author_id, created_at) VALUES (?1, ?2, ?3, ?4)", params![kind, item, author, created_at])?;
        let id: i64 = self.tx.query_row("SELECT id FROM documents WHERE kind = ?1 AND item_id = ?2", params![kind, item], |r| r.get(0))?;
        self.tx.execute("DELETE FROM documents_fts WHERE rowid = ?1", [id])?;
        if !text.is_empty() {
            self.tx.execute("INSERT INTO documents_fts (rowid, content) VALUES (?1, ?2)", params![id, text])?;
        }
        Ok(())
    }
}

/// Channel, board and column names: unique, and never mistakable for an ID.
fn check_container_name(name: &str, slug: bool) -> Res<()> {
    let ok = !name.bytes().all(|b| b.is_ascii_digit())
        && (!slug || ((2..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')));
    if ok {
        return Ok(());
    }
    let rule = if slug { "2-32 lower-case letters, digits, '-' or '_', and not only digits" } else { "more than just digits" };
    Err(invalid(format!("`{name}` cannot be used: a name must be {rule}.")).with("argument", "name"))
}

fn taken(what: &str, name: &str) -> impl FnOnce(rusqlite::Error) -> Error {
    let message = format!("{what} `{name}` already exists.");
    move |e| match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => Error::new("NAME_TAKEN", message),
        _ => e.into(),
    }
}

/// Every operation the daemon must be able to run, for the drift test.
pub fn unhandled() -> Vec<String> {
    let remote = |c: &&Command| c.effect != Effect::Local;
    registry::COMMANDS.iter().filter(remote).map(Command::op).filter(|op| handler(op).is_none()).collect()
}

impl Store {
    /// Write a consistent copy of the database to a new, private file.
    pub fn backup(&self, me: &Actor, path: &str) -> Res<Value> {
        if !me.admin {
            return Err(Error::new("FORBIDDEN", "Only an administrator can do that."));
        }
        self.backup_local(path)
    }

    pub(crate) fn backup_local(&self, path: &str) -> Res<Value> {
        use std::os::unix::fs::PermissionsExt;
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err(invalid("The path must be absolute.").with("argument", "path"));
        }
        let destination = crate::files::create_new(path)
            .map_err(|e| invalid(format!("Cannot create {}: {e}", path.display())).with("argument", "path"))?;
        if let Err(error) = destination.set_permissions(std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(path);
            return Err(error.into());
        }
        // SQLite accepts an existing file as long as it is empty.
        let copied = self.db().execute("VACUUM INTO ?1", [path.to_string_lossy()]);
        if let Err(e) = copied {
            let _ = std::fs::remove_file(path);
            return Err(e.into());
        }
        Ok(json!({ "path": path.to_string_lossy(), "bytes": std::fs::metadata(path)?.len() }))
    }
}

impl Store {
    /// Empty the write-ahead log, where text erased by a redaction lives on until then.
    /// Another process reading the database can prevent it; the daemon then tries again
    /// every few seconds, and every start does it first. Returns whether nothing is left.
    pub fn finish_erasing(&self) -> bool {
        if !self.erasing.load(Relaxed) {
            return true;
        }
        let db = self.db();
        let _ = db.busy_timeout(Duration::from_millis(250));
        let blocked = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0));
        let _ = db.busy_timeout(BUSY);
        let done = matches!(blocked, Ok(0));
        self.erasing.store(!done, Relaxed);
        done
    }
}
