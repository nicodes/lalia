use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};

use super::*;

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
    PasswordHash::new(stored).is_ok_and(|h| Argon2::default().verify_password(passcode.as_bytes(), &h).is_ok())
}

const USER: &str = "SELECT id, name, kind, is_admin, suspended_at IS NOT NULL, created_at, last_seen_at,
    EXISTS (SELECT 1 FROM sessions s WHERE s.user_id = users.id AND s.revoked_at IS NULL),
    CASE WHEN kind = 'agent' THEN (SELECT count(*) FROM notifications n WHERE n.user_id = users.id AND n.read_at IS NULL) END,
    CASE WHEN kind = 'agent' THEN (SELECT min(created_at) FROM notifications n WHERE n.user_id = users.id AND n.read_at IS NULL) END
    FROM users";

fn user_json(store: &Store, r: &Row, public_inbox: bool) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let (online, seen) = store.online(id);
    let seen = seen.map(stamp).max(r.get(6)?);
    let mut user = json!({
        "id": id, "username": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "admin": r.get::<_, bool>(3)?, "suspended": r.get::<_, bool>(4)?,
        "online": online, "last_seen_at": seen, "signed_in": r.get::<_, bool>(7)?, "created_at": r.get::<_, String>(5)?,
    });
    if public_inbox {
        user["unread"] = json!(r.get::<_, Option<i64>>(8)?);
        user["oldest_unread_at"] = json!(r.get::<_, Option<String>>(9)?);
    }
    Ok(user)
}

fn load(store: &Store, db: &Connection, id: i64) -> Res<Value> {
    db.query_row(&format!("{USER} WHERE id = ?1"), [id], |r| Ok(user_json(store, r, false)))?
}

fn open_session(store: &Store, tx: &Connection, user: i64) -> Res<(i64, String)> {
    let (token, now) = (secret(), stamp(Utc::now()));
    tx.execute("INSERT INTO sessions (user_id, token_hash, created_at, last_used_at) VALUES (?1, ?2, ?3, ?3)", params![user, hash(&token), now])?;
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
        self.create(human, false, |_| Ok(name))
    }

    /// An agent's account, named after its role and the role's next number: `engineer-3`.
    pub fn register_role(&self, role: &str) -> Res<Registration> {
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
        self.create(false, false, |tx| next_name(tx, &role))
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
        self.create(true, true, |_| Ok(name)).map(Ok)
    }

    pub fn has_admin(&self) -> bool {
        self.db().query_row("SELECT 1 FROM users WHERE is_admin", [], |_| Ok(())).is_ok()
    }

    fn create(&self, human: bool, admin: bool, name: impl FnOnce(&Connection) -> Res<String>) -> Res<Registration> {
        let passcode = secret();
        let verifier = verifier(&passcode)?;
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if admin {
            // Checked again here, because another one may have been made while hashing.
            no_administrator(&tx)?;
        }
        let name = name(&tx)?;
        tx.execute(
            "INSERT INTO users (name, kind, is_admin, verifier, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, if human { "human" } else { "agent" }, admin, verifier, stamp(Utc::now())],
        )
        .map_err(taken("Username", &name))?;
        let id = tx.last_insert_rowid();
        let (session_id, token) = open_session(self, &tx, id)?;
        let user = load(self, &tx, id)?;
        tx.commit()?;
        self.emit(sessions_changed());
        Ok(Registration { user, passcode, token, session_id })
    }

    pub fn login(&self, name: &str, passcode: &str) -> Res<Registration> {
        let find = "SELECT id, verifier FROM users WHERE name = ?1";
        let found: Option<(i64, String)> = self.db().query_row(find, [name.trim_start_matches('@')], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        // Hash outside the lock; it is deliberately slow.
        let (id, verified) = found.filter(|(_, v)| verify(passcode.trim(), v)).ok_or_else(|| Error::new("INVALID_CREDENTIALS", "Unknown username or wrong passcode."))?;
        self.finish_login(name, id, &verified)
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
        let passcode = secret();
        let verifier = verifier(&passcode)?;
        self.finish_rotation(me, passcode, &verifier)
    }

    fn finish_rotation(&self, me: &Actor, passcode: String, verifier: &str) -> Res<Registration> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The session may have ended while the new passcode was being hashed.
        still_valid(&tx, me)?;
        tx.execute("UPDATE users SET verifier = ?1 WHERE id = ?2", params![verifier, me.id])?;
        end_sessions(&tx, self, me.id, None)?;
        let (session_id, token) = open_session(self, &tx, me.id)?;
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
        let passcode = secret();
        let verifier = verifier(&passcode)?;
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = target(&tx)?;
        tx.execute("UPDATE users SET verifier = ?1 WHERE id = ?2", params![verifier, id])?;
        let retired = revoke_rows(&tx, id, None)?;
        let mut user = load(self, &tx, id)?;
        user["online"] = false.into();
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
    if args.flag("online") {
        let ids: Vec<_> = ctx.store.online_users().iter().map(i64::to_string).collect();
        filter.raw(format!("id IN ({})", ids.join(",")));
    }
    ctx.page(args, USER, "id", filter, false, |ctx, r| user_json(ctx.store, r, true))
}

pub fn online(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut args = args.clone();
    args.0.insert("online".into(), true.into());
    list(ctx, &args)
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.user_id(args.str("username"))?;
    ctx.tx.query_row(&format!("{USER} WHERE id = ?1"), [id], |r| Ok(user_json(ctx.store, r, true)))?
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
