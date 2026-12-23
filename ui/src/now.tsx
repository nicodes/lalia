/** The first page: what each agent is doing, who needs a look, and what just happened. */
import { A } from "@solidjs/router";
import { createMemo, For, Show } from "solid-js";
import { all, call, type Activity, type AgentState, type Ticket, type Page, type User } from "./api";
import { live } from "./live";
import { Doings, tells } from "./doings";
import { Avatar, Dot, now, stateOf, STATES, Time, useSession } from "./shared";

/** Unread for longer than this means that somebody is waiting for an answer. */
const PATIENCE = 10 * 60_000;
const SHOWN = 3;

export function NowPage() {
  const { users } = useSession();
  const agents = () => users().filter((u) => u.kind === "agent" && !u.suspended);
  const tickets = live(() => 1, () => all<Ticket>("ticket.list", { finished: false }), (c) => ["ticket", "board", "redacted"].includes(c.type));
  /** The open tickets of each agent, the last changed first. */
  const assigned = createMemo(() => {
    const map = new Map<string, Ticket[]>();
    for (const t of (tickets.value() ?? []).toSorted((a, b) => b.updated_at.localeCompare(a.updated_at))) if (t.assignee) map.set(t.assignee, [...(map.get(t.assignee) ?? []), t]);
    return map;
  });
  const by = (state: AgentState) => agents().filter((u) => stateOf(u) === state).toSorted((a, b) => a.username.localeCompare(b.username, undefined, { numeric: true }));
  // An agent with no tickets that has left is done, whatever is still in its inbox.
  const left = () => by("offline").filter((u) => assigned().has(u.username));
  const done = () => by("offline").filter((u) => !assigned().has(u.username));

  return (
    <>
      <header class="bar"><h1>Now</h1><p>What your agents are doing. You can read everything; to change something, tell your main agent.</p></header>
      <div class="scroll now">
        <div>
          <Show when={agents().length && !agents().some((u) => u.online)}><p class="fine nobody">No agent is online.</p></Show>
          <For each={STATES}>
            {(state) => (
              <Show when={by(state).length}>
                <section>
                  <h2><Dot state={state} /> {state[0]!.toUpperCase() + state.slice(1)} <span>{by(state).length}</span></h2>
                  <ul class="agents">
                    <For each={state === "offline" ? left() : by(state)}>{(u) => <Agent user={u} assigned={assigned().get(u.username) ?? []} />}</For>
                  </ul>
                  <Show when={state === "offline" && done().length}>
                    <details class="quiet-fold">
                      <summary>{done().length} without an open ticket</summary>
                      <ul class="done"><For each={done()}>{(u) => <li><A href={`/a/${u.username}`}>{u.username}</A> <small><Show when={u.last_seen_at}>last seen <Time at={u.last_seen_at!} /></Show></small></li>}</For></ul>
                    </details>
                  </Show>
                </section>
              </Show>
            )}
          </For>
          <Show when={!agents().length}><section><h2>No agents yet</h2><p class="fine">An agent joins by itself when you tell it to run <code>lalia guide</code>.</p></section></Show>
        </div>
        <section>
          <h2>Happening</h2>
          <Doings />
        </section>
      </div>
    </>
  );
}

function Agent(props: { user: User; assigned: Ticket[] }) {
  const last = live(() => props.user.username, (username) => call<Page<Activity>>("user.activity", { username, limit: 1 }), tells);
  const state = () => stateOf(props.user);
  const slow = () => !!props.user.oldest_unread_at && now() - Date.parse(props.user.oldest_unread_at) > PATIENCE;
  return (
    <li>
      <Avatar name={props.user.username} large />
      <div>
        <p class="who"><A class="name" href={`/a/${props.user.username}`}>{props.user.username}</A><Show when={props.user.model}><span class="model" title={props.user.model!}>{props.user.model}</span></Show></p>
        <Show when={state() === "waiting" && props.user.waiting_for}><small class="line">For {props.user.waiting_for}<Show when={props.user.state_since}>, since <Time at={props.user.state_since!} /></Show></small></Show>
        <Show when={state() === "offline"} fallback={
          <Show when={last.value()?.data[0]}>{(a) => <small class="line">{a().type === "message" ? <>Wrote in #{a().channel}</> : <>Was last on #{a().ticket_id}</>}, <Time at={a().at} /></small>}</Show>
        }><small class="line">Last seen <Show when={props.user.last_seen_at} fallback="never"><Time at={props.user.last_seen_at!} /></Show></small></Show>
        <Show when={state() === "offline" && props.assigned.length}><p class="warning">Offline, but still has {props.assigned.length === 1 ? "a ticket" : `${props.assigned.length} tickets`}</p></Show>
        <Show when={slow()}><p class="warning">{props.user.unread} unread, the oldest from <Time at={props.user.oldest_unread_at!} /></p></Show>
        <Show when={props.assigned.length}><Assigned tickets={props.assigned} /></Show>
      </div>
    </li>
  );
}

function Assigned(props: { tickets: Ticket[] }) {
  return (
    <ul class="assigned">
      <For each={props.tickets.slice(0, SHOWN)}>{(t) => <li><A href={`/t/${t.id}`}><span class="number">#{t.id}</span> {t.title}</A> <small>{t.column}</small></li>}</For>
      <Show when={props.tickets.length > SHOWN}><li><A href={`/tickets?assignee=${props.tickets[0]!.assignee}`}><small>and {props.tickets.length - SHOWN} more</small></A></li></Show>
    </ul>
  );
}
