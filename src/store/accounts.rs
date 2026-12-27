use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};

use super::*;
use super::presence::State;

/// Handles that would read as addressing everyone, which v0 does not support.
const RESERVED: &[&str] = &["all", "everyone", "channel", "here", "agents", "humans"];

/// An agent's username is its role, `-` and a number of at most this many digits.
const NUMBER_DIGITS: usize = 7;
const MAX_ROLE: usize = crate::mentions::MAX_NAME - 1 - NUMBER_DIGITS;

/// A fresh identity or fresh credentials. The only values that ever carry secrets.
pub struct Registration {
    pub user: Value,
    pub passcode: String,
    pub token: String,
    pub session_id: i64,
}

fn verifier(passcode: &str) -> Res<String> {
    Ok(Argon2::default().hash_password(passcode.as_bytes()).map_err(internal)?.to_string())
}

fn verify(passcode: &str, stored: &str) -> bool {
    if let Some(expected) = stored.strip_prefix("sha256:") {
        return agent_passcode_shape(passcode) && constant_time_digest_eq(expected, &hash(passcode));
    }
    PasswordHash::new(stored).is_ok_and(|h| Argon2::default().verify_password(passcode.as_bytes(), &h).is_ok())
}

fn constant_time_digest_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn agent_passcode() -> String {
    let random: String = secret().chars().filter(|c| *c != '-').take(20).collect();
    format!("lp_{random}")
}

fn agent_verifier(passcode: &str) -> String {
    format!("sha256:{}", hash(passcode))
}

fn agent_passcode_shape(passcode: &str) -> bool {
    passcode.strip_prefix("lp_").is_some_and(|suffix| {
        suffix.len() == 20 && suffix.bytes().all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
    })
}

fn wrong_passcode() -> Error {
    Error::new("INVALID_CREDENTIALS", "Unknown username or wrong passcode.")
}

pub(super) fn authenticate_agent(db: &Connection, name: &str, passcode: &str, time: DateTime<Utc>) -> Res<Actor> {
    let (id, name, admin, stored, suspended): (i64, String, bool, String, bool) = db.query_row(
        "SELECT id, name, is_admin, verifier, suspended_at IS NOT NULL FROM users WHERE name = ?1 AND kind = 'agent'",
        [name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    ).optional()?.ok_or_else(wrong_passcode)?;
    // Legacy passcodes are accepted only by the one-time, slow migration command.
    if !stored.starts_with("sha256:") || !verify(passcode, &stored) {
        return Err(wrong_passcode());
    }
    if suspended {
        return Err(Error::new("ACCOUNT_SUSPENDED", format!("@{name} is suspended.")));
    }
    let now = stamp(time);
    let existing: Option<(i64, String)> = db.query_row(
        "SELECT id, last_used_at FROM sessions WHERE user_id = ?1 AND token_hash LIKE 'direct:%' AND revoked_at IS NULL",
        [id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let session = match existing {
        Some((session, last_used)) => {
            if last_used < stamp(time - TimeDelta::minutes(1)) {
                db.execute("UPDATE sessions SET last_used_at = ?1 WHERE id = ?2", params![now, session])?;
                db.execute("UPDATE users SET last_seen_at = ?1 WHERE id = ?2", params![now, id])?;
            }
            session
        }
        None => db.query_row(
            // This records presence without a bearer credential. No bearer
            // hash can contain the `direct:` namespace marker.
            "INSERT INTO sessions (user_id, token_hash, created_at, last_used_at)
             VALUES (?1, ?2, ?3, ?3) RETURNING id",
            params![id, format!("direct:{}", hash(&secret())), now], |r| r.get(0),
        )?,
    };
    Ok(Actor { id, name, admin, human: false, session })
}

/// Everybody can see an agent's public unread total.
const USER: &str = "SELECT id, name, kind, is_admin, suspended_at, created_at, last_seen_at,
    EXISTS (SELECT 1 FROM sessions s WHERE s.user_id = users.id AND s.revoked_at IS NULL),
    CASE WHEN kind = 'agent' THEN (SELECT count(*) FROM notifications n WHERE n.user_id = users.id AND n.read_at IS NULL AND n.source_kind NOT IN ('direct', 'agent')) END,
    CASE WHEN kind = 'agent' THEN (SELECT min(created_at) FROM notifications n WHERE n.user_id = users.id AND n.read_at IS NULL AND n.source_kind NOT IN ('direct', 'agent')) END,
    (SELECT name FROM users p WHERE p.id = (SELECT parent_id FROM agent_parents WHERE user_id = users.id)), model,
    (SELECT max(revoked_at) FROM sessions s WHERE s.user_id = users.id),
    CASE WHEN kind = 'agent' THEN (SELECT program FROM session_links WHERE user_id = users.id ORDER BY linked_at DESC, rowid LIMIT 1) END
    FROM users";

fn user_json(store: &Store, r: &Row, public_inbox: bool, reading: Option<&Reading>) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let suspended_at: Option<String> = r.get(4)?;
    let suspended = suspended_at.is_some();
    let signed_in: bool = r.get(7)?;
    let kind: String = r.get(2)?;
    let agent = kind == "agent";
    let signed_out_at: Option<String> = r.get(12)?;
    // A new agent can work before its first command signs it in.
    let present = signed_in || agent && signed_out_at.is_none();
    let reading = reading.filter(|_| present && !suspended);
    let state = reading.map_or(State::Offline, |r| r.state);
    let created: String = r.get(5)?;
    let seen = store.last_live_activity(id).map(stamp).max(r.get(6)?);
    let forced_offline = suspended_at.or(if signed_in { None } else { signed_out_at });
    let mut user = json!({
        "id": id, "username": r.get::<_, String>(1)?, "kind": kind, "admin": r.get::<_, bool>(3)?, "suspended": suspended,
        "online": state.online(), "last_seen_at": seen, "signed_in": signed_in, "created_at": created,
        "state": agent.then(|| state.name()),
        "state_since": agent.then(|| reading.map(|r| stamp(r.since)).or(forced_offline).or_else(|| seen.clone()).unwrap_or(created)),
        "waiting_for": reading.filter(|_| agent).and_then(|r| r.waiting_for.as_deref()),
        "state_is_guess": agent && signed_in && !suspended && reading.is_none_or(|r| r.is_guess),
        "started_by": r.get::<_, Option<String>>(10)?,
        "model": r.get::<_, Option<String>>(11)?,
    });
    if agent {
        let program: Option<String> = r.get(13)?;
        user["harness"] = json!(program.as_deref().and_then(crate::programs::name));
        if reading.is_some_and(|r| r.idle_deadline_expired) {
            user["state_reason"] = "idle_deadline_expired".into();
        }
    }
    if public_inbox {
        user["unread"] = json!(r.get::<_, Option<i64>>(8)?);
        user["oldest_unread_at"] = json!(r.get::<_, Option<String>>(9)?);
    }
    Ok(user)
}

fn load(store: &Store, db: &Connection, id: i64) -> Res<Value> {
    db.query_row(&format!("{USER} WHERE id = ?1"), [id], |r| Ok(user_json(store, r, false, store.reading(id).as_ref())))?
}

fn open_session(store: &Store, tx: &Connection, user: i64) -> Res<(i64, String)> {
    let (token, now) = (secret(), stamp(Utc::now()));
    tx.execute("INSERT INTO sessions (user_id, token_hash, created_at, last_used_at, last_command_at) VALUES (?1, ?2, ?3, ?3, ?3)", params![user, hash(&token), now])?;
    let id = tx.last_insert_rowid();
    tx.execute("UPDATE users SET last_seen_at = ?1 WHERE id = ?2", params![now, user])?;
    store.touch(user, id);
    Ok((id, token))
}

fn no_administrator(db: &Connection) -> Res<()> {
    match db.query_row("SELECT name FROM users WHERE is_admin", [], |r| r.get::<_, String>(0)).optional()? {
        Some(admin) => Err(Error::new("CONFLICT", format!("This instance already has an administrator, @{admin}."))),
        None => Ok(()),
    }
}

fn username(name: &str) -> Res<String> {
    let name = name.trim_start_matches('@').to_ascii_lowercase();
    let valid = (2..=crate::mentions::MAX_NAME).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.ends_with(|c: char| c.is_ascii_alphanumeric());
    if !valid || RESERVED.contains(&name.as_str()) {
        return Err(invalid("A username is 2-32 letters, digits, '-' or '_', starts and ends with a letter or digit, and does not address everyone.").with("argument", "username"));
    }
    Ok(name)
}

/// One above every number the role has had, whoever holds it. Lalia never makes a number
/// with a leading zero or more than NUMBER_DIGITS digits, so names like that do not count.
fn next_name(tx: &Connection, role: &str) -> Res<String> {
    let prefix = format!("{role}-");
    // Not LIKE: `_` is a wildcard there.
    let mut statement = tx.prepare("SELECT substr(name, ?1 + 1) FROM users WHERE substr(name, 1, ?1) = ?2")?;
    let rows = statement.query_map(params![prefix.len() as i64, prefix], |r| r.get::<_, String>(0))?;
    let mut top = 0;
    for number in rows {
        let number = number?;
        if number.len() <= NUMBER_DIGITS && !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit()) {
            top = top.max(number.parse::<u64>().unwrap_or(0));
        }
    }
    let next = (top + 1).to_string();
    if next.len() > NUMBER_DIGITS {
        return Err(Error::new("CONFLICT", format!("The role `{role}` has used every number. Choose another role.")).with("argument", "role"));
    }
    Ok(prefix + &next)
}

fn revoke_rows(tx: &Connection, user: i64, only: Option<i64>) -> Res<Vec<i64>> {
    let mut statement = tx.prepare("UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL AND (?3 IS NULL OR id = ?3) RETURNING id")?;
    Ok(statement.query_map(params![stamp(Utc::now()), user, only], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

/// End sessions and wake anything waiting on them. Returns how many ended.
fn end_sessions(tx: &Connection, store: &Store, user: i64, only: Option<i64>) -> Res<usize> {
    let ids = revoke_rows(tx, user, only)?;
    store.forget_sessions(&ids);
    Ok(ids.len())
}

/// Tells waiting connections to check that their session still exists.
pub(super) fn sessions_changed() -> Value {
    json!({ "type": "people" })
}

impl Store {
    /// An account with this exact username: for people, and for tests.
    pub fn register(&self, name: &str, human: bool) -> Res<Registration> {
        let name = username(name)?;
        self.create(human, false, None, None, |_| Ok(name))
    }

    /// An agent's account, named after its role and the role's next number: `engineer-3`.
    pub fn register_role(&self, role: &str) -> Res<Registration> {
        self.register_role_with(role, None, None)
    }

    pub(crate) fn register_agent(&self, role: &str, model: Option<&str>, creator: Option<&str>) -> Res<Registration> {
        self.register_role_with(role, Some(normalize_model(model)?), creator)
    }

    /// Take the model from the program if the agent did not give it.
    pub(crate) fn learn_model(&self, user: i64, model: &str) -> Res<bool> {
        let Ok(model) = normalize_model(Some(model)) else { return Ok(false) };
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<String> = tx.query_row("SELECT model FROM users WHERE id = ?1", [user], |r| r.get(0))?;
        if model == UNKNOWN_MODEL || previous.as_deref().is_some_and(|model| model != UNKNOWN_MODEL) {
            return Ok(false);
        }
        tx.execute("UPDATE users SET model = ?1 WHERE id = ?2", params![model, user])?;
        record_model(&tx, user, previous.as_deref(), &model, &stamp(Utc::now()))?;
        tx.commit()?;
        Ok(true)
    }

    fn register_role_with(&self, role: &str, model: Option<String>, creator: Option<&str>) -> Res<Registration> {
        let role = role.trim().to_ascii_lowercase();
        let valid = (2..=MAX_ROLE).contains(&role.len())
            && role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && role.starts_with(|c: char| c.is_ascii_alphabetic())
            && role.ends_with(|c: char| c.is_ascii_alphabetic());
        if !valid || RESERVED.contains(&role.as_str()) {
            let message = format!("A role is 2-{MAX_ROLE} letters, digits, '-' or '_', starts and ends with a letter, and does not address everyone, for example `engineer`. Lalia adds the number.");
            return Err(invalid(message).with("argument", "role"));
        }
        // Decided inside the transaction that inserts it, so two registrations never get the same number.
        self.create(false, false, model.as_deref(), creator, |tx| next_name(tx, &role))
    }

    /// Create the first administrator, or promote an existing user to be it.
    pub fn bootstrap(&self, name: &str) -> Res<Result<Registration, Value>> {
        let name = name.trim_start_matches('@');
        {
            let db = self.db();
            no_administrator(&db)?;
            let existing = db.query_row("SELECT id FROM users WHERE name = ?1", [name], |r| r.get::<_, i64>(0)).optional()?;
            if let Some(id) = existing {
                db.execute("UPDATE users SET is_admin = 1 WHERE id = ?1", [id])?;
                return Ok(Err(load(self, &db, id)?));
            }
        }
        let name = username(name)?;
        self.create(true, true, None, None, |_| Ok(name)).map(Ok)
    }

    pub fn has_admin(&self) -> bool {
        self.db().query_row("SELECT 1 FROM users WHERE is_admin", [], |_| Ok(())).is_ok()
    }

    pub(crate) fn admin_names(&self) -> Res<Vec<String>> {
        let db = self.db();
        let mut query = db.prepare("SELECT name FROM users WHERE is_admin")?;
        Ok(query.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?)
    }

    pub(crate) fn is_human(&self, name: &str) -> Res<bool> {
        Ok(self.db().query_row("SELECT kind = 'human' FROM users WHERE name = ?1", [name], |row| row.get(0))
            .optional()?.unwrap_or(false))
    }

    fn create(&self, human: bool, admin: bool, model: Option<&str>, creator: Option<&str>, name: impl FnOnce(&Connection) -> Res<String>) -> Res<Registration> {
        let (passcode, verifier) = if model.is_some() {
            let passcode = agent_passcode();
            let verifier = agent_verifier(&passcode);
            (passcode, verifier)
        } else {
            let passcode = secret();
            let verifier = verifier(&passcode)?;
            (passcode, verifier)
        };
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if admin {
            // Checked again here, because another one may have been made while hashing.
            no_administrator(&tx)?;
        }
        let creator = creator.map(|creator| {
            let creator = creator.trim_start_matches('@').to_ascii_lowercase();
            tx.query_row("SELECT id FROM users WHERE name = ?1 AND kind = 'agent'", [&creator], |r| r.get::<_, i64>(0)).optional()?
                .ok_or_else(|| not_found(format!("The agent `{creator}`")).with("argument", "started_by"))
        }).transpose()?;
        let name = name(&tx)?;
        let now = stamp(Utc::now());
        tx.execute(
            "INSERT INTO users (name, kind, is_admin, verifier, created_at, model, started_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![name, if human { "human" } else { "agent" }, admin, verifier, now, model, creator],
        )
        .map_err(taken("Username", &name))?;
        let id = tx.last_insert_rowid();
        if let Some(model) = model {
            record_model(&tx, id, None, model, &now)?;
        }
        // An agent sends its login with each command, so it needs no session of its own.
        let (session_id, token) = if model.is_some() { (0, format!("{name}:{passcode}")) } else { open_session(self, &tx, id)? };
        let user = load(self, &tx, id)?;
        tx.commit()?;
        self.emit(sessions_changed());
        Ok(Registration { user, passcode, token, session_id })
    }

    pub fn login(&self, name: &str, passcode: &str) -> Res<Registration> {
        self.login_for(name, passcode, false)
    }

    pub(crate) fn login_human(&self, name: &str, passcode: &str) -> Res<Registration> {
        self.login_for(name, passcode, true)
    }

    fn login_for(&self, name: &str, passcode: &str, human_only: bool) -> Res<Registration> {
        let find = "SELECT id, verifier FROM users WHERE name = ?1 AND (NOT ?2 OR kind = 'human')";
        let found: Option<(i64, String)> = self.db().query_row(find, params![name.trim_start_matches('@'), human_only], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        // Hash outside the lock; it is deliberately slow.
        let (id, verified) = found.filter(|(_, v)| verify(passcode.trim(), v)).ok_or_else(|| Error::new("INVALID_CREDENTIALS", "Unknown username or wrong passcode."))?;
        self.finish_login(name, id, &verified)
    }

    pub(crate) fn migrate_agent(&self, name: &str, old_passcode: &str) -> Res<Value> {
        let old: Option<(i64, String)> = self.db().query_row(
            "SELECT id, verifier FROM users WHERE name = ?1 AND kind = 'agent' AND suspended_at IS NULL",
            [name], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        // Match the exact verifier again inside the write transaction.
        let (id, old) = old.filter(|(_, v)| !v.starts_with("sha256:") && verify(old_passcode, v)).ok_or_else(wrong_passcode)?;
        let passcode = agent_passcode();
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE users SET verifier = ?1 WHERE id = ?2 AND verifier = ?3 AND suspended_at IS NULL",
            params![agent_verifier(&passcode), id, old],
        )? != 1 {
            return Err(wrong_passcode());
        }
        let retired = revoke_rows(&tx, id, None)?;
        let user = load(self, &tx, id)?;
        tx.commit()?;
        self.forget_sessions(&retired);
        self.emit(sessions_changed());
        Ok(json!({ "user": user, "passcode": passcode }))
    }

    fn finish_login(&self, name: &str, id: i64, verified: &str) -> Res<Registration> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current, suspended): (String, bool) = tx.query_row("SELECT verifier, suspended_at IS NOT NULL FROM users WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        // The passcode may have been replaced while it was being checked.
        if current != verified {
            return Err(Error::new("INVALID_CREDENTIALS", "Unknown username or wrong passcode."));
        }
        if suspended {
            return Err(Error::new("ACCOUNT_SUSPENDED", format!("@{name} is suspended.")));
        }
        let (session_id, token) = open_session(self, &tx, id)?;
        let user = load(self, &tx, id)?;
        tx.commit()?;
        self.emit(sessions_changed());
        Ok(Registration { user, passcode: String::new(), token, session_id })
    }

    pub fn logout(&self, me: &Actor) -> Res<Value> {
        let db = self.db();
        end_sessions(&db, self, me.id, Some(me.session))?;
        let session = session(self, &db, me.session, me.session)?;
        drop(db);
        self.emit(sessions_changed());
        Ok(session)
    }

    pub fn rotate(&self, me: &Actor) -> Res<Registration> {
        let passcode = if me.human { secret() } else { agent_passcode() };
        let verifier = if me.human { verifier(&passcode)? } else { agent_verifier(&passcode) };
        self.finish_rotation(me, passcode, &verifier)
    }

    fn finish_rotation(&self, me: &Actor, passcode: String, verifier: &str) -> Res<Registration> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The session may have ended while the new passcode was being hashed.
        still_valid(&tx, me)?;
        tx.execute("UPDATE users SET verifier = ?1 WHERE id = ?2", params![verifier, me.id])?;
        end_sessions(&tx, self, me.id, None)?;
        let (session_id, token) = if me.human { open_session(self, &tx, me.id)? } else { (0, format!("{}:{passcode}", me.name)) };
        let user = load(self, &tx, me.id)?;
        tx.commit()?;
        self.emit(sessions_changed());
        Ok(Registration { user, passcode, token, session_id })
    }

    pub fn reset_passcode(&self, token: Option<&str>, username: &str) -> Res<Value> {
        let authorized = |actor: Actor| {
            if actor.human && actor.admin { Ok(()) }
            else { Err(Error::new("FORBIDDEN", "Only a human administrator can reset passcodes.")) }
        };
        authorized(self.authenticate(token)?)?;
        let username = username.trim_start_matches('@');
        self.replace_passcode(|tx| {
            authorized(authenticate(tx, token, Utc::now())?)?;
            tx.query_row("SELECT id FROM users WHERE name = ?1", [username], |r| r.get(0))
                .optional()?.ok_or_else(|| not_found(format!("User @{username}")))
        })
    }

    /// The CLI calls this only while holding the local daemon lock as the file owner.
    pub(crate) fn recover_admin(&self, username: &str) -> Res<Value> {
        self.replace_passcode(|tx| {
            tx.query_row(
                "SELECT id FROM users WHERE name = ?1 AND is_admin AND kind = 'human' AND (SELECT count(*) FROM users WHERE is_admin) = 1",
                [username.trim_start_matches('@')], |r| r.get(0),
            ).optional()?.ok_or_else(|| Error::new("FORBIDDEN", "Recovery requires the username of the sole human administrator."))
        })
    }

    fn replace_passcode(&self, target: impl FnOnce(&Connection) -> Res<i64>) -> Res<Value> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = target(&tx)?;
        let human = tx.query_row("SELECT kind = 'human' FROM users WHERE id = ?1", [id], |r| r.get::<_, bool>(0))?;
        let passcode = if human { secret() } else { agent_passcode() };
        let verifier = if human { verifier(&passcode)? } else { agent_verifier(&passcode) };
        tx.execute("UPDATE users SET verifier = ?1 WHERE id = ?2", params![verifier, id])?;
        let retired = revoke_rows(&tx, id, None)?;
        let user = load(self, &tx, id)?;
        tx.commit()?;
        self.forget_sessions(&retired);
        self.emit(sessions_changed());
        Ok(json!({ "user": user, "passcode": passcode }))
    }
}

const SESSION: &str = "SELECT id, created_at, last_used_at, revoked_at FROM sessions";

fn session_json(store: &Store, r: &Row, current: i64) -> Res<Value> {
    let id: i64 = r.get(0)?;
    Ok(json!({
        "id": id, "current": id == current, "listening": store.session_listening(id),
        "created_at": r.get::<_, String>(1)?, "last_used_at": r.get::<_, String>(2)?, "revoked_at": r.get::<_, Option<String>>(3)?,
    }))
}

fn session(store: &Store, db: &Connection, id: i64, current: i64) -> Res<Value> {
    db.query_row(&format!("{SESSION} WHERE id = ?1"), [id], |r| Ok(session_json(store, r, current)))?
}

pub fn whoami(ctx: &mut Ctx, _: &Args) -> Res<Value> {
    Ok(json!({ "user": load(ctx.store, ctx.tx, ctx.me.id)?, "session_id": ctx.me.session }))
}

pub fn sessions(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("user_id = ?", ctx.me.id);
    ctx.page(args, SESSION, "id", filter, true, |ctx, r| session_json(ctx.store, r, ctx.me.session))
}

pub fn revoke(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    ctx.tx
        .query_row("SELECT 1 FROM sessions WHERE id = ?1 AND user_id = ?2", [args.id(), ctx.me.id], |_| Ok(()))
        .optional()?
        .ok_or_else(|| not_found(format!("Session {}", args.id())))?;
    end_sessions(ctx.tx, ctx.store, ctx.me.id, Some(args.id()))?;
    ctx.emit(sessions_changed());
    session(ctx.store, ctx.tx, args.id(), ctx.me.session)
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    if let Some(query) = args.opt("query") {
        filter.and("instr(name, ?) > 0", query.trim_start_matches('@').to_ascii_lowercase());
    }
    if let Some(parent) = args.opt("started_by") {
        filter.and("id IN (SELECT user_id FROM agent_parents WHERE parent_id = (SELECT id FROM users WHERE name = ?))",
            parent.trim_start_matches('@').to_ascii_lowercase());
    }
    if let Some(model) = args.opt("model") {
        filter.and("model = ?", normalize_model(Some(model))?);
    }
    let readings = ctx.store.readings();
    let active = "suspended_at IS NULL AND (EXISTS (SELECT 1 FROM sessions s WHERE s.user_id = users.id AND s.revoked_at IS NULL)
        OR kind = 'agent' AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.user_id = users.id))";
    let ids_in = |matches: &dyn Fn(State) -> bool| {
        readings.iter().filter(|(_, r)| matches(r.state)).map(|(id, _)| id.to_string()).collect::<Vec<_>>().join(",")
    };
    if args.flag("online") {
        filter.raw(format!("{active} AND id IN ({})", ids_in(&State::online)));
    }
    if let Some(state) = args.opt("state") {
        filter.raw("kind = 'agent'");
        if state == "offline" {
            filter.raw(format!("NOT ({active} AND id IN ({}))", ids_in(&State::online)));
        } else {
            filter.raw(format!("{active} AND id IN ({})", ids_in(&|s| s.name() == state)));
        }
    }
    ctx.page(args, USER, "id", filter, false, |ctx, r| user_json(ctx.store, r, true, readings.get(&r.get::<_, i64>(0)?)))
}

pub fn online(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut args = args.clone();
    args.0.insert("online".into(), true.into());
    list(ctx, &args)
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.user_id(args.str("username"))?;
    ctx.tx.query_row(&format!("{USER} WHERE id = ?1"), [id], |r| Ok(user_json(ctx.store, r, true, ctx.store.reading(id).as_ref())))?
}

const UNKNOWN_MODEL: &str = "unknown";

pub(crate) fn normalize_model(raw: Option<&str>) -> Res<String> {
    let raw = raw.ok_or_else(|| invalid("Give your model with `--model gpt-6.2-sol`, or `--model unknown` if you do not know it.").with("argument", "model"))?;
    let id = raw.split('#').next().unwrap_or_default().rsplit('/').next().unwrap_or_default().trim().to_lowercase();
    if id.is_empty() || id.chars().count() > 64 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("Give a model ID of 1 to 64 characters with no spaces, for example `gpt-6.2-sol`.").with("argument", "model"));
    }
    Ok(id)
}

fn record_model(db: &Connection, user: i64, previous: Option<&str>, model: &str, at: &str) -> Res<()> {
    db.execute("INSERT INTO model_history (user_id, previous_model, model, changed_at) VALUES (?1, ?2, ?3, ?4)",
        params![user, previous, model, at])?;
    Ok(())
}

pub fn model(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let model = normalize_model(args.opt("model"))?;
    let previous: Option<String> = ctx.tx.query_row("SELECT model FROM users WHERE id = ?1", [ctx.me.id], |r| r.get(0))?;
    if previous.as_deref() != Some(&model) {
        ctx.tx.execute("UPDATE users SET model = ?1 WHERE id = ?2", params![model, ctx.me.id])?;
        record_model(ctx.tx, ctx.me.id, previous.as_deref(), &model, &ctx.now)?;
        ctx.emit(sessions_changed());
    }
    load(ctx.store, ctx.tx, ctx.me.id)
}

pub fn suspend(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let user = ctx.user_id(args.str("username"))?;
    if user == ctx.me.id {
        return Err(Error::new("CONFLICT", "You cannot suspend yourself."));
    }
    ctx.tx.execute("UPDATE users SET suspended_at = ?1 WHERE id = ?2 AND suspended_at IS NULL", params![ctx.now, user])?;
    end_sessions(ctx.tx, ctx.store, user, None)?;
    ctx.emit(sessions_changed());
    load(ctx.store, ctx.tx, user)
}

pub fn unsuspend(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let user = ctx.user_id(args.str("username"))?;
    ctx.tx.execute("UPDATE users SET suspended_at = NULL WHERE id = ?1", [user])?;
    ctx.emit(sessions_changed());
    load(ctx.store, ctx.tx, user)
}

pub fn revoke_sessions(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let user = ctx.user_id(args.str("username"))?;
    end_sessions(ctx.tx, ctx.store, user, None)?;
    ctx.emit(sessions_changed());
    load(ctx.store, ctx.tx, user)
}

/// Hashing a passcode takes a while and happens outside the lock. These play out what may
/// happen meanwhile.
#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (Store, Registration, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("lalia-accounts-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("lalia.db")).unwrap();
        let atlas = store.register("atlas", false).unwrap();
        (store, atlas, dir)
    }

    fn stored(store: &Store) -> String {
        store.db().query_row("SELECT verifier FROM users WHERE name = 'atlas'", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn a_login_checked_against_an_old_passcode_is_refused() {
        let (store, atlas, dir) = store("login");
        let me = store.authenticate(Some(&atlas.token)).unwrap();
        let verified = stored(&store);
        store.rotate(&me).unwrap();
        let late = store.finish_login("atlas", me.id, &verified);
        assert_eq!(late.err().map(|e| e.code), Some("INVALID_CREDENTIALS"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rotation_cannot_outlive_its_session() {
        let (store, atlas, dir) = store("rotation");
        let admin = store.bootstrap("nico").unwrap().ok().unwrap().token;
        let me = store.authenticate(Some(&atlas.token)).unwrap();
        for (op, code) in [("admin.user.revoke-sessions", "AUTH_REQUIRED"), ("admin.user.suspend", "ACCOUNT_SUSPENDED")] {
            let before = stored(&store);
            store.call(op, Some(&admin), json!({ "username": "atlas" })).unwrap();
            let late = store.finish_rotation(&me, "new".into(), "new verifier");
            assert_eq!(late.err().map(|e| e.code), Some(code));
            assert_eq!(stored(&store), before);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
