//! Combine the facts of linked programs with Lalia's short-lived connection and command signals.

use std::collections::HashMap;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;

use super::{Presence, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Working,
    Waiting,
    Idle,
    Offline,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Offline => "offline",
        }
    }

    pub fn online(self) -> bool {
        self != Self::Offline
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Reading {
    pub state: State,
    pub since: DateTime<Utc>,
    pub waiting_for: Option<String>,
    pub is_guess: bool,
    pub idle_deadline_expired: bool,
}

pub(crate) struct Observation {
    reading: Reading,
    while_listening: Option<Reading>,
    /// Only a listener that connected after this time counts for `while_listening`.
    listener_after: Option<DateTime<Utc>>,
    /// An idle session can outlive the client that was using it.
    pub inactive_after: Option<DateTime<Utc>>,
    commands: usize,
    agents: usize,
}

impl Observation {
    pub fn new(state: State, at: DateTime<Utc>) -> Self {
        Self {
            reading: Reading { state, since: at, waiting_for: None, is_guess: false, idle_deadline_expired: false },
            while_listening: None,
            listener_after: None,
            inactive_after: None,
            commands: 0,
            agents: 0,
        }
    }

    pub fn guess(mut self) -> Self {
        self.reading.is_guess = true;
        self
    }

    pub fn resting(at: DateTime<Utc>, commands: usize, agents: usize) -> Self {
        if commands == 0 && agents == 0 {
            return Self::new(State::Idle, at);
        }
        let mut observation = Self::new(State::Waiting, at);
        (observation.commands, observation.agents) = (commands, agents);
        observation.reading.waiting_for = Some(observation.waiting_for(None));
        observation
    }

    fn waiting_for(&self, names: Option<&str>) -> String {
        let count = |n, one, many| (n != 0).then(|| format!("{n} {}", if n == 1 { one } else { many }));
        let agents = count(self.agents, "subagent", "subagents")
            .map(|text| names.map_or_else(|| text.clone(), |names| format!("{text} ({names})")));
        [count(self.commands, "background command", "background commands"), agents]
            .into_iter().flatten().collect::<Vec<_>>().join(", ")
    }

    /// Set what runs behind the turn. A turn at rest becomes idle or waiting by it.
    pub fn with_background(mut self, commands: usize, agents: usize) -> Self {
        if (commands, agents) == (self.commands, self.agents) {
            return self;
        }
        (self.commands, self.agents) = (commands, agents);
        for reading in [Some(&mut self.reading), self.while_listening.as_mut()].into_iter().flatten() {
            if matches!(reading.state, State::Idle | State::Waiting) {
                *reading = Self::resting(reading.since, commands, agents).reading;
            }
        }
        if self.reading.state == State::Waiting {
            self.inactive_after = None;
        }
        self
    }

    /// Add what another program knows about the same session. Neither sees everything.
    pub fn merge(self, other: &Self) -> Self {
        let (commands, agents) = (self.commands.max(other.commands), self.agents.max(other.agents));
        self.with_background(commands, agents)
    }

    /// Do not wait for subagents that Lalia knows to be at rest.
    pub fn without_agents(self, resting: usize) -> Self {
        let (commands, agents) = (self.commands, self.agents.saturating_sub(resting));
        self.with_background(commands, agents)
    }

    /// The turn is open since `at`, but this is what the agent does. If it depends on a
    /// listener, the agent works until that listener connects.
    pub fn blocks(self, at: DateTime<Utc>, listener_after: Option<DateTime<Utc>>) -> Self {
        if listener_after.is_none() {
            return self;
        }
        Self {
            while_listening: Some(self.reading),
            listener_after,
            commands: self.commands,
            agents: self.agents,
            ..Self::new(State::Working, at)
        }
    }

    pub fn works(&self, listening_since: Option<DateTime<Utc>>) -> bool {
        matches!(self.resolve(Utc::now(), listening_since).state, State::Working | State::Waiting)
    }

    /// Name the subagents only when an account is known for each of them.
    pub fn name_agents(&mut self, names: &[String]) {
        if self.agents == 0 || names.len() != self.agents {
            return;
        }
        let text = self.waiting_for(Some(&names.join(", ")));
        for reading in [Some(&mut self.reading), self.while_listening.as_mut()].into_iter().flatten() {
            if reading.state == State::Waiting {
                reading.waiting_for = Some(text.clone());
            }
        }
    }

    pub fn closed_child(at: DateTime<Utc>, commands: usize, agents: usize) -> Self {
        let resting = Self::resting(at, commands, agents);
        Self {
            while_listening: Some(resting.reading),
            commands,
            agents,
            ..Self::new(State::Offline, at)
        }
    }

    #[cfg(test)]
    pub fn shown(&self, now: DateTime<Utc>, listening_since: Option<DateTime<Utc>>) -> (State, Option<String>) {
        let reading = self.resolve(now, listening_since);
        (reading.state, reading.waiting_for)
    }

    fn resolve(&self, now: DateTime<Utc>, listening_since: Option<DateTime<Utc>>) -> Reading {
        if let Some(since) = listening_since && let Some(reading) = &self.while_listening
            && self.listener_after.is_none_or(|after| since > after)
        {
            let mut reading = reading.clone();
            if self.listener_after.is_some() {
                reading.since = reading.since.max(since);
            }
            return reading;
        }
        if listening_since.is_none() && let Some(deadline) = self.inactive_after && now >= deadline {
            let mut reading = Self::new(State::Offline, deadline).guess().reading;
            reading.idle_deadline_expired = self.reading.state == State::Idle;
            return reading;
        }
        self.reading.clone()
    }
}

impl Store {
    pub fn check_online(&self) {
        self.announce(&mut self.live());
    }

    pub(crate) fn observe_programs(&self, observations: HashMap<i64, Observation>) {
        let mut live = self.live();
        live.programs = observations;
        self.announce(&mut live);
    }

    /// The accounts that listen for notifications, and since when.
    pub(crate) fn listening(&self) -> HashMap<i64, DateTime<Utc>> {
        let mut result = HashMap::new();
        for session in self.live().sessions.values() {
            if let Some(since) = session.listening_since() {
                let latest = result.entry(session.user).or_insert(since);
                *latest = since.max(*latest);
            }
        }
        result
    }

    /// Whether an agent was there at a time, or went away only later.
    pub(crate) fn was_online(&self, user: i64, at: DateTime<Utc>) -> bool {
        self.reading(user).is_some_and(|reading| reading.state.online() || reading.since > at)
    }

    pub(super) fn reading(&self, user: i64) -> Option<Reading> {
        self.live().announced.get(&user).cloned()
    }

    pub(super) fn readings(&self) -> HashMap<i64, Reading> {
        self.live().announced.clone()
    }

    pub(super) fn announce(&self, live: &mut Presence) {
        let now = Utc::now();
        let mut signals = HashMap::new();
        for session in live.sessions.values() {
            let (connected, listening, command): &mut (bool, Option<_>, Option<_>) = signals.entry(session.user).or_default();
            *connected |= session.connections > 0;
            *listening = (*listening).max(session.listening_since());
            if !session.web {
                *command = (*command).max(session.command);
            }
        }
        let mut readings = HashMap::new();
        for &user in live.programs.keys().chain(signals.keys()).chain(live.announced.keys()) {
            if readings.contains_key(&user) {
                continue;
            }
            let (connected, listening, command) = signals.get(&user).copied().unwrap_or_default();
            let mut reading = if let Some(observation) = live.programs.get(&user) {
                observation.resolve(now, listening)
            } else {
                let recently = command.and_then(|t| TimeDelta::from_std(t.elapsed()).ok());
                let window = TimeDelta::from_std(self.online_for).expect("online window");
                let (state, since) = match recently {
                    Some(age) if age < window => (State::Working, now - age),
                    _ if connected => (State::Idle, recently.map_or(now, |age| now - age + window)),
                    Some(age) => (State::Offline, now - age + window),
                    None => (State::Offline, now),
                };
                Observation::new(state, since).guess().reading
            };
            if let Some(previous) = live.announced.get(&user).filter(|previous| !previous.is_guess || reading.is_guess) {
                reading.since = if previous.state == reading.state { previous.since }
                    else { reading.since.clamp(previous.since, now.max(previous.since)) };
            } else {
                reading.since = reading.since.min(now);
            }
            readings.insert(user, reading);
        }
        if live.announced != readings {
            live.announced = readings;
            self.emit(json!({ "type": "online" }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_the_idle_deadline_transition_sets_the_reason() {
        let at = Utc::now();
        let deadline = at + TimeDelta::minutes(30);
        let mut idle = Observation::new(State::Idle, at);
        idle.inactive_after = Some(deadline);
        let before = idle.resolve(deadline - TimeDelta::milliseconds(1), None);
        assert_eq!((before.state, before.idle_deadline_expired), (State::Idle, false));
        let expired = idle.resolve(deadline, None);
        assert_eq!((expired.state, expired.is_guess, expired.idle_deadline_expired), (State::Offline, true, true));
        assert_eq!(expired.since, deadline);

        let mut working = Observation::new(State::Working, at);
        working.inactive_after = Some(deadline);
        let expired = working.resolve(deadline, None);
        assert_eq!((expired.state, expired.is_guess, expired.idle_deadline_expired), (State::Offline, true, false));
    }

    #[test]
    fn idle_deadline_reason_tracks_the_current_public_reading() {
        let dir = std::env::temp_dir().join(format!("lalia-presence-{}", crate::store::secret()));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("lalia.db")).unwrap();
        let agent = store.register("atlas", false).unwrap();
        let observer = store.register("observer", false).unwrap();
        let actor = store.authenticate(Some(&agent.token)).unwrap();
        let now = Utc::now();
        let mut idle = Observation::new(State::Idle, now - TimeDelta::minutes(31));
        idle.inactive_after = Some(now - TimeDelta::minutes(1));
        store.observe_programs(HashMap::from([(actor.id, idle)]));
        let view = || store.call("user.view", Some(&observer.token), json!({ "username": actor.name })).unwrap();
        let offline = store.reading(actor.id).unwrap();
        assert_eq!(offline.state, State::Offline);
        assert!(offline.is_guess);
        assert_eq!(view()["state_reason"], "idle_deadline_expired");
        store.connect(&actor, false);
        let idle = store.reading(actor.id).unwrap();
        assert_eq!(idle.state, State::Idle);
        assert!(!idle.is_guess);
        assert!(view().get("state_reason").is_none());
        store.disconnect(&actor, false);
        assert_eq!(view()["state_reason"], "idle_deadline_expired");

        store.observe_programs(HashMap::new());
        let missing = view();
        assert_eq!(missing["state_is_guess"], true);
        assert!(missing.get("state_reason").is_none());

        for (observation, state, is_guess) in [
            (Observation::new(State::Offline, now), "offline", false),
            (Observation::new(State::Offline, now).guess(), "offline", true),
            (Observation::new(State::Working, now), "working", false),
        ] {
            store.observe_programs(HashMap::from([(actor.id, observation)]));
            let user = view();
            assert_eq!(user["state"], state);
            assert_eq!(user["state_is_guess"], is_guess);
            assert!(user.get("state_reason").is_none());
        }
        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }
}
