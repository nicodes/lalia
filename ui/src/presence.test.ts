import { expect, test } from "bun:test";
import type { User } from "./api";
import { idleExpired, sayState, stateOf } from "./presence";

const offline: User = {
  id: 1, username: "fixture-agent", kind: "agent", admin: false, suspended: false,
  online: false, signed_in: true, last_seen_at: "2026-01-01T00:00:00Z",
  created_at: "2026-01-01T00:00:00Z", unread: 0, oldest_unread_at: null,
  state: "offline", state_since: "2026-01-01T00:30:00Z", waiting_for: null,
  state_is_guess: false, started_by: null, model: null,
};

test("expired idle gets its own label without changing the offline group", () => {
  const expired = { ...offline, state_reason: "idle_deadline_expired", state_is_guess: true };
  expect(stateOf(expired)).toBe("offline");
  expect(idleExpired(expired)).toBe(true);
  expect(sayState(expired)).toBe("Last state: idle. No listener is connected.");
});

test("missing and unknown reasons never imply idle", () => {
  expect(sayState(offline)).toBe("Offline");
  expect(sayState({ ...offline, state_reason: "unknown", state_is_guess: true })).toBe("Offline (a guess)");
  expect(sayState({ ...offline, state: null, state_is_guess: true })).toBe("Offline (a guess)");
});

test("connected idle and waiting keep their normal labels", () => {
  expect(sayState({ ...offline, state: "idle", online: true })).toBe("Idle");
  expect(sayState({ ...offline, state: null, online: true })).toBe("Idle");
  expect(sayState({ ...offline, state: "waiting", waiting_for: "1 subagent" })).toBe("Waiting for 1 subagent");
});
