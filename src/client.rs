//! Talks to the daemon, starting it when a command needs it.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid};
use crate::files::{self, Home};
use crate::registry::{self, Effect};

pub struct Client {
    pub home: Home,
    fixed_url: Option<String>,
    agent: ureq::Agent,
    temporary_session: Option<String>,
    pub timeout: Duration,
    /// When whoever is asking wants an answer, whatever it is.
    pub deadline: Option<Instant>,
}

fn failed(message: impl Into<String>) -> Error {
    Error::new("CONNECTION_FAILED", message)
}

/// Even a deadline that is already due allows one attempt this long.
const LAST_TRY: Duration = Duration::from_millis(400);

impl Client {
    pub(crate) fn configured_url() -> Res<Option<String>> {
        let fixed_url = std::env::var_os("LALIA_URL").filter(|u| !u.is_empty()).map(|u| {
            u.into_string().map(|url| url.trim_end_matches('/').to_string()).map_err(|_| invalid("LALIA_URL must be UTF-8."))
        }).transpose()?;
        let loopback = |u: &String| ["http://127.0.0.1:", "http://localhost:"].iter().any(|p| {
            u.strip_prefix(p).is_some_and(|port| port.parse::<u16>().is_ok_and(|n| n > 0))
        });
        if fixed_url.as_ref().is_some_and(|u| !loopback(u)) {
            return Err(invalid("LALIA_URL must be a loopback address such as http://127.0.0.1:7420."));
        }
        Ok(fixed_url)
    }

    pub fn new(home: Home, timeout: Duration) -> Res<Self> {
        let fixed_url = Self::configured_url()?;
        let config = ureq::Agent::config_builder().http_status_as_error(false).proxy(None).max_redirects(0).build();
        Ok(Self { home, fixed_url, agent: config.into(), temporary_session: None, timeout, deadline: None })
    }

    /// Whether to drive the daemon's life cycle, or just use the address we were given.
    pub fn is_remote(&self) -> bool {
        self.fixed_url.is_some()
    }

    pub fn end_on_drop(&mut self, token: &str) {
        self.temporary_session = Some(token.to_owned());
    }

    /// The running daemon for this LALIA_HOME, if there is one.
    pub fn running(&self) -> Option<Value> {
        if let Some(url) = &self.fixed_url {
            let mut info = self.health(url)?;
            info["url"] = json!(url);
            return Some(info);
        }
        let info: Value = serde_json::from_slice(&std::fs::read(self.home.daemon()).ok()?).ok()?;
        // Another program may have taken the port since, so check whose it is.
        let health = self.health(info["url"].as_str()?)?;
        (health["instance"] == info["instance"]).then_some(info)
    }

    /// `usual`, or what is left before the deadline but at least `least`.
    fn within(&self, usual: Duration, least: Duration) -> Duration {
        self.deadline.map_or(usual, |d| d.saturating_duration_since(Instant::now()).max(least).min(usual))
    }

    fn health(&self, url: &str) -> Option<Value> {
        let request = self.agent.get(format!("{url}/health")).config().timeout_global(Some(self.within(Duration::from_secs(2), LAST_TRY))).build();
        request.call().ok()?.body_mut().read_to_vec().ok().and_then(|b| serde_json::from_slice(&b).ok())
    }

    /// Return the daemon's details, starting it if necessary. Several callers may race
    /// here: each may launch a daemon, only one gets the lock, and all of them find it.
    pub fn start(&self) -> Res<Value> {
        let deadline = Instant::now() + self.within(Duration::from_secs(15), Duration::from_secs(1));
        if let Some(info) = self.running() {
            return Ok(info);
        }
        if let Some(url) = &self.fixed_url {
            return Err(failed(format!("Nothing answers at LALIA_URL {url}.")));
        }
        self.home.create()?;
        let mut child = self.launch()?;
        loop {
            std::thread::sleep(Duration::from_millis(25));
            if let Some(info) = self.running() {
                return Ok(info);
            }
            if Instant::now() > deadline {
                if self.deadline.is_some() {
                    return Err(Error::new("TIMEOUT", "The daemon was still starting."));
                }
                break;
            }
            match child.try_wait()?.map(|s| s.code()) {
                None => {}
                // Another daemon holds the lock. It is about to answer, or shutting down.
                Some(Some(6)) => {
                    std::thread::sleep(Duration::from_millis(100));
                    if self.running().is_none() {
                        child = self.launch()?;
                    }
                }
                Some(_) => break,
            }
        }
        Err(failed(format!("The daemon did not start. See {}", self.home.log().display())))
    }

    fn launch(&self) -> Res<Child> {
        let log = files::open_private(&self.home.log(), true)?;
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("serve").current_dir(&self.home.0).env("LALIA_HOME", &self.home.0);
        for name in ["LALIA_LOGIN", "LALIA_LOGIN_FILE", "LALIA_SESSION", "LALIA_SESSION_FILE", "LALIA_AS"] {
            command.env_remove(name);
        }
        command.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
        // Its own session, so closing the terminal or ending the agent leaves it running.
        // SAFETY: setsid is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
        Ok(command.spawn()?)
    }

    fn post(&self, url: &str, token: Option<&str>, body: &Value, upload: Option<&[u8]>, timeout: Duration, write: Option<&str>) -> Res<Value> {
        let interrupted = |message: String| {
            let Some(op) = write else { return failed(message) };
            let (advice, retryable) = if body["idempotency_key"].is_string() {
                ("Retry with the same idempotency key and arguments within 24 hours.", true)
            } else if op == "auth.register" {
                ("Check `lalia user search` from an existing account before retrying. A lost login cannot be shown again.", false)
            } else if op == "auth.migrate" {
                ("The old login may already have been replaced. Ask an administrator to reset it if the new login did not arrive.", false)
            } else {
                ("Look up the affected item or account before retrying.", false)
            };
            failed(format!("The write outcome is unknown. {advice}")).with("outcome", "unknown")
                .with("retry_advice", advice).with("retryable", retryable)
        };
        let mut request = self.agent.post(url).header("content-type", if upload.is_some() { crate::attachments::CONTENT_TYPE } else { "application/json" });
        if let Some(token) = token {
            request = request.header("authorization", authorization(token));
        }
        let json = upload.is_none().then(|| body.to_string());
        let data = upload.or_else(|| json.as_deref().map(str::as_bytes)).expect("one request body");
        let mut response = request.config().timeout_global(Some(timeout)).build().send(data).map_err(|e| interrupted(format!("The daemon did not answer: {e}")))?;
        let status = response.status();
        let bytes = response.body_mut().with_config().limit(64 << 20).read_to_vec().map_err(|e| interrupted(format!("The answer was cut short: {e}")))?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| interrupted(format!("The answer was not valid JSON: {e}")))?;
        if status.is_success() {
            return Ok(value);
        }
        Err(Error::from_json(&value).unwrap_or_else(|| interrupted(format!("The daemon answered {status}."))))
    }

    /// Call one operation, starting the daemon first if necessary.
    pub fn call(&self, op: &str, token: Option<&str>, args: &Value) -> Res<Value> {
        let info = self.start()?;
        self.call_at(info["url"].as_str().unwrap_or_default(), op, token, args)
    }

    pub(crate) fn call_at(&self, origin: &str, op: &str, token: Option<&str>, args: &Value) -> Res<Value> {
        self.post(&format!("{origin}/api/v1/{op}"), token, args, None, self.timeout, changing(op, args))
    }

    pub(crate) fn upload_at(&self, origin: &str, op: &str, token: &str, args: &Value, bytes: &[u8]) -> Res<Value> {
        self.post(&format!("{origin}/api/v1/uploads/{op}"),
            Some(token), args, Some(bytes), self.timeout, changing(op, args))
    }

    pub(crate) fn download(&self, token: &str, id: i64) -> Res<Vec<u8>> {
        let info = self.start()?;
        let url = info["url"].as_str().unwrap_or_default();
        let mut response = self.agent.get(format!("{url}/api/v1/files/{id}")).header("authorization", authorization(token))
            .config().timeout_global(Some(self.timeout)).build().call().map_err(|e| failed(format!("The daemon did not answer: {e}")))?;
        let status = response.status();
        let bytes = response.body_mut().with_config().limit(crate::attachments::FILE_LIMIT as u64).read_to_vec()
            .map_err(|e| failed(format!("The answer was cut short: {e}")))?;
        if status.is_success() {
            return Ok(bytes);
        }
        Err(serde_json::from_slice(&bytes).ok().and_then(|value| Error::from_json(&value))
            .unwrap_or_else(|| failed(format!("The daemon answered {status}."))))
    }

    /// Call a daemon that must already be running. Listeners use this so that they do not
    /// bring back a daemon somebody stopped.
    pub fn call_running(&self, op: &str, token: Option<&str>, args: &Value, timeout: Duration) -> Res<Value> {
        let info = self.running().ok_or_else(|| failed("The daemon is not running."))?;
        let timeout = self.within(timeout, LAST_TRY);
        self.post(&format!("{}/api/v1/{op}", info["url"].as_str().unwrap_or_default()), token, args, None, timeout, changing(op, args))
    }

    /// An action reserved for whoever can read LALIA_HOME.
    pub fn control(&self, info: &Value, action: &str, args: &Value) -> Res<Value> {
        let token = std::fs::read_to_string(self.home.control())?;
        self.post(&format!("{}/control/{action}", info["url"].as_str().unwrap_or_default()), Some(&token), args, None, self.timeout,
            matches!(action, "init" | "stop" | "backup").then_some(action))
    }

    /// Presence evidence is optional. A closed daemon or older CLI setup still works as before.
    pub(crate) fn claim_opencode_worker(&self, info: &Value, token: &str) {
        if !cfg!(target_os = "linux") || self.is_remote() {
            return;
        }
        let Some(("opencode", crate::programs::Here::Session(session))) = crate::programs::here(crate::agent_sessions::home().as_deref()) else { return };
        let (Some(origin), Ok(control)) = (info["url"].as_str(), std::fs::read_to_string(self.home.control())) else { return };
        let body = json!({ "session": session, "caller": std::process::id() }).to_string();
        let _ = self.agent.post(format!("{origin}/control/opencode-worker"))
            .header("authorization", authorization(token)).header("x-lalia-control", control)
            .header("content-type", "application/json").config()
            .timeout_global(Some(self.within(Duration::from_secs(2), LAST_TRY))).build().send(body.as_bytes());
    }
}

/// An agent sends its login with every request; a person's command sends a session token.
fn authorization(token: &str) -> String {
    if token.contains(':') {
        format!("Basic {}", STANDARD.encode(token))
    } else {
        format!("Bearer {token}")
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(token) = self.temporary_session.take() {
            // This credential belongs only to this CLI invocation. Do not
            // start a daemon just to clean it up if the daemon stopped.
            let _ = self.call_running("auth.logout", Some(&token), &json!({}), Duration::from_secs(2));
        }
    }
}

fn changing<'a>(op: &'a str, args: &Value) -> Option<&'a str> {
    (args["dry_run"] != true && registry::find(op).is_some_and(|command| {
        matches!(command.effect, Effect::Write | Effect::Credential)
            || matches!(op, "auth.register" | "auth.migrate" | "auth.logout" | "auth.rotate")
    })).then_some(op)
}
