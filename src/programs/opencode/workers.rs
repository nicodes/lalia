//! A local OpenCode shell can identify the private server of its current turn.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};

#[derive(Clone, Default)]
pub(crate) struct Workers(Arc<Mutex<HashMap<String, Turn>>>);

#[derive(Clone, Copy)]
struct Turn {
    busy: DateTime<Utc>,
    process: Process,
}

#[derive(Clone, Copy)]
struct Process {
    pid: u32,
    birth: u64,
}

impl Workers {
    #[cfg(target_os = "linux")]
    pub(crate) fn claim(&self, home: &Path, session: &str, caller: u32) -> Option<()> {
        let server = super::Server::local(home)?;
        let process = private_server(caller, server.pid)?;
        let info = server.session(session)?;
        let busy = super::millis(&info["time"]["busy"]).filter(|_| super::busy(&info))?;
        if process.alive() != Some(true) {
            return None;
        }
        let mut claims = self.0.lock().expect("OpenCode workers mutex");
        if claims.get(session).is_none_or(|previous| previous.busy <= busy) {
            claims.insert(session.to_owned(), Turn { busy, process });
        }
        Some(())
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn claim(&self, _: &Path, _: &str, _: u32) -> Option<()> { None }

    pub(super) fn stopped(&self, session: &str, busy: DateTime<Utc>) -> bool {
        let turn = self.0.lock().expect("OpenCode workers mutex").get(session).copied();
        turn.is_some_and(|turn| turn.busy == busy && turn.process.alive() == Some(false))
    }
}

impl Process {
    #[cfg(target_os = "linux")]
    fn alive(self) -> Option<bool> {
        match std::fs::read_to_string(format!("/proc/{}/stat", self.pid)) {
            Ok(stat) => {
                let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
                let ended = matches!(fields.next()?, "Z" | "X");
                let birth: u64 = fields.nth(18)?.parse().ok()?;
                Some(!ended && self.birth == birth)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn alive(self) -> Option<bool> {
        let _ = (self.pid, self.birth);
        None
    }
}

#[cfg(target_os = "linux")]
fn private_server(caller: u32, shared: u32) -> Option<Process> {
    use std::os::unix::fs::MetadataExt;

    let executable = std::fs::metadata(format!("/proc/{shared}/exe")).ok()?;
    crate::programs::ancestors_from(caller).into_iter().take_while(|pid| *pid != shared).find_map(|pid| {
        let process = Process { pid, birth: crate::programs::claude::proc_start(pid)? };
        let candidate = std::fs::metadata(format!("/proc/{pid}/exe")).ok()?;
        (candidate.dev() == executable.dev() && candidate.ino() == executable.ino()
            && private_command(pid) && process.alive() == Some(true)).then_some(process)
    })
}

#[cfg(target_os = "linux")]
fn private_command(pid: u32) -> bool {
    use std::io::Read;

    let Ok(file) = std::fs::File::open(format!("/proc/{pid}/cmdline")) else { return false };
    // OpenCode launches its private server with these arguments. Its CLI and shared server are
    // the same executable. Read a fixed prefix, without inspecting the client's prompt.
    let mut args = file.take(4096);
    let mut byte = [0];
    loop {
        if args.read_exact(&mut byte).is_err() { return false }
        if byte[0] == 0 { break }
    }
    b"serve\0--stdio\0--port\x000\0".iter().all(|expected| {
        args.read_exact(&mut byte).is_ok() && byte[0] == *expected
    }) && matches!(args.read(&mut byte), Ok(0))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use super::super::{Active, Server};
    use crate::store::presence::State;
    use serde_json::json;

    #[test]
    fn a_claim_applies_only_to_its_process_and_turn() {
        let workers = Workers::default();
        let now = Utc::now();
        let old = now - chrono::TimeDelta::hours(3);
        let busy = DateTime::from_timestamp_millis(old.timestamp_millis()).unwrap();
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        let birth = crate::programs::claude::proc_start(pid).unwrap();
        workers.0.lock().unwrap().insert("ses_fixture".into(), Turn { busy, process: Process { pid, birth } });
        let mut server = Server {
            url: "http://127.0.0.1:0".into(), port: 0, pid: 0, born: None, credentials: String::new(),
            client: ureq::Agent::config_builder().proxy(None).build().into(), registered_at: busy,
            shells: HashMap::new(), sessions: HashMap::new(),
            active: Some(Active { sessions: Default::default(), children: HashMap::new() }),
        };
        let session = |id, at: DateTime<Utc>| json!({ "id": id, "time": { "busy": at.timestamp_millis() } });
        let state = |server: &mut Server, id, busy| server.observe(&session(id, busy), now, &workers).0.shown(now, None).0;
        assert_eq!(state(&mut server, "ses_fixture", busy), State::Working, "an old turn can still have a live owner");
        assert_eq!(Process { pid, birth: birth + 1 }.alive(), Some(false), "a reused PID is not the owner");
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(state(&mut server, "ses_fixture", busy), State::Offline);
        assert_eq!(state(&mut server, "ses_other", busy), State::Working, "another session has no claim");
        assert_eq!(state(&mut server, "ses_fixture", now), State::Working, "a resumed turn ignores its predecessor's claim");

        let mut active = server.active.take().unwrap();
        assert_eq!(state(&mut server, "ses_fixture", busy), State::Working, "an unavailable active list cannot exclude shared work");
        active.sessions.insert("ses_fixture".into());
        server.active = Some(active);
        assert_eq!(state(&mut server, "ses_fixture", busy), State::Working, "the shared service now owns this turn");
    }
}
