import type { AgentState, User } from "./api";

export const STATES: AgentState[] = ["working", "waiting", "idle", "offline"];
export const stateOf = (u: User): AgentState => u.state ?? (u.online ? "idle" : "offline");

/** Only the server knows whether the current idle observation expired. */
export const idleExpired = (u: User) => u.state === "offline" && u.state_reason === "idle_deadline_expired";

export function sayState(u: User): string {
  if (idleExpired(u)) return "Last state: idle. No listener is connected.";
  const state = stateOf(u);
  const title = state[0]!.toUpperCase() + state.slice(1);
  const waiting = state === "waiting" && u.waiting_for ? ` for ${u.waiting_for}` : "";
  return `${title}${waiting}${u.state_is_guess ? " (a guess)" : ""}`;
}
