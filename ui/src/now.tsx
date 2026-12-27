/** The first page: what each agent is doing, who needs a look, and what just happened. */
import { A } from "@solidjs/router";
import { createMemo, For, Show } from "solid-js";
import { all, call, type Activity, type AgentState, type Ticket, type Page, type User } from "./api";
import { live } from "./live";
import { Doings, tells } from "./doings";
import { AgentDot, Avatar, Dot, now, sayState, stateOf, STATES, Time, useSession } from "./shared";

/** Unread for longer than this means that somebody is waiting for an answer. */
const PATIENCE = 10 * 60_000;
const SHOWN = 3;
const slow = (u: User) => !!u.oldest_unread_at && now() - Date.parse(u.oldest_unread_at) > PATIENCE;

export function NowPage() {
  const { users } = useSession();
  const agents = () => users().filter((u) => u.kind === "agent" && !u.suspended);
  const tickets = live(() => 1, () => all<Ticket>("ticket.list", { status: "open" }), (c) => ["ticket", "board", "redacted"].includes(c.type));
  /** The open tickets of each agent, the last changed first. */
  const byAgent = (names: (t: Ticket) => string[]) => createMemo(() => {
    const map = new Map<string, Ticket[]>();
    for (const t of (tickets.value() ?? []).toSorted((a, b) => b.updated_at.localeCompare(a.updated_at))) for (const n of names(t)) map.set(n, [...(map.get(n) ?? []), t]);
    return map;
  });
  const assigned = byAgent((t) => t.assignees);
  const reviewed = byAgent((t) => t.reviewers);
  const by = (state: AgentState) => agents().filter((u) => stateOf(u) === state).toSorted((a, b) => a.username.localeCompare(b.username, undefined, { numeric: true }));
  // An agent with no tickets that has left is done. The fold says if somebody still waits for its answer.
  const busy = (u: User) => assigned().has(u.username) || reviewed().has(u.username);
  const left = () => by("offline").filter(busy);
  const done = () => by("offline").filter((u) => !busy(u));

  return (
    <>
      <header class="bar"><h1>Now</h1><p>What your agents are doing.</p></header>
      <div class="scroll now">
        <div>
          <Show when={agents().length && !agents().some((u) => u.online)}><p class="fine nobody">No agent is online.</p></Show>
          <For each={STATES}>
            {(state) => (
              <Show when={by(state).length}>
                <section>
                  <h2><Dot state={state} /> {state[0]!.toUpperCase() + state.slice(1)} <span>{by(state).length}</span></h2>
                  <ul class="agents">
                    <For each={state === "offline" ? left() : by(state)}>{(u) => <Agent user={u} assigned={assigned().get(u.username) ?? []} reviewed={reviewed().get(u.username) ?? []} />}</For>
                  </ul>
                  <Show when={state === "offline" && done().length}>
                    <details class="quiet-fold">
                      <summary><span>{done().length} without an open ticket<Show when={done().some(slow)}>, <b>{done().filter(slow).length} with old unread messages</b></Show></span></summary>
                      <ul class="done"><For each={done()}>{(u) => <li><A href={`/a/${u.username}`}><AgentDot user={u} decorative /> {u.username}</A> <small>{sayState(u)}<Show when={u.last_seen_at}> · Last seen <Time at={u.last_seen_at!} /></Show></small><Show when={slow(u)}><Unread user={u} /></Show></li>}</For></ul>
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

function Agent(props: { user: User; assigned: Ticket[]; reviewed: Ticket[] }) {
  const { users } = useSession();
  /** Its tickets that no other assignee can go on with now. */
  const alone = () => props.assigned.filter((t) => !t.assignees.some((n) => n !== props.user.username && users().some((u) => u.username === n && u.online)));
  const last = live(() => props.user.username, (username) => call<Page<Activity>>("user.activity", { username, limit: 1 }), tells);
  const state = () => stateOf(props.user);
  return (
    <li>
      <Avatar name={props.user.username} large />
      <div>
        <p class="who"><A class="name" href={`/a/${props.user.username}`}>{props.user.username}</A><Show when={props.user.model}><span class="model" title={props.user.model!}>{props.user.model}</span></Show></p>
        <Show when={state() === "waiting" && props.user.waiting_for}><small class="line">For {props.user.waiting_for}<Show when={props.user.state_since}>, since <Time at={props.user.state_since!} /></Show></small></Show>
        <Show when={state() === "offline"} fallback={
          <Show when={last.value()?.data[0]}>{(a) => <small class="line">{a().type === "message" ? <>Wrote in #{a().channel}</> : <>Was last on #{a().ticket_id}</>}, <Time at={a().at} /></small>}</Show>
        }>
          <small class="line">{sayState(props.user)}</small>
          <small class="line">Last seen <Show when={props.user.last_seen_at} fallback="never"><Time at={props.user.last_seen_at!} /></Show></small>
        </Show>
        <Show when={state() === "offline" && props.assigned.length}>
          <Show when={alone().length} fallback={<small class="line">Another assignee is online</small>}><p class="warning">Still has {alone().length === 1 ? "a ticket" : `${alone().length} tickets`}</p></Show>
        </Show>
        <Show when={slow(props.user)}><Unread user={props.user} /></Show>
        <Show when={props.assigned.length}><Tickets tickets={props.assigned} more={`open=1&assignee=${props.user.username}`} /></Show>
        <Show when={props.reviewed.length}><Tickets tickets={props.reviewed} more={`open=1&reviewer=${props.user.username}`} label="Reviews" /></Show>
      </div>
    </li>
  );
}

const Unread = (props: { user: User }) => <p class="warning">{props.user.unread} unread, the oldest from <Time at={props.user.oldest_unread_at!} /></p>;

function Tickets(props: { tickets: Ticket[]; more: string; label?: string }) {
  return (
    <ul class="assigned">
      <For each={props.tickets.slice(0, SHOWN)}>{(t) => <li><Show when={props.label}><small>{props.label} </small></Show><A href={`/t/${t.id}`}><span class="number">#{t.id}</span> {t.title}</A> <small>{t.column}</small></li>}</For>
      <Show when={props.tickets.length > SHOWN}><li><A href={`/tickets?${props.more}`}><small>and {props.tickets.length - SHOWN} more</small></A></li></Show>
    </ul>
  );
}
