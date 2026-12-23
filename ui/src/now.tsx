/** The first page: who is working on what, what is waiting, and what just happened. */
import { A } from "@solidjs/router";
import { createMemo, For, Show } from "solid-js";
import { all, call, type Activity, type Ticket, type Page, type User } from "./api";
import { live } from "./live";
import { Doings, tells } from "./doings";
import { Avatar, now, Time, useSession } from "./shared";

/** Unread for longer than this means that somebody is waiting for an answer. */
const PATIENCE = 10 * 60_000;
const SHOWN = 3;

export function NowPage() {
  const { users } = useSession();
  const agents = () => users().filter((u) => u.kind === "agent" && !u.suspended);
  const online = () => agents().filter((u) => u.online);
  const tickets = live(() => 1, () => all<Ticket>("ticket.list"), (c) => ["ticket", "board", "redacted"].includes(c.type));
  /** What is assigned to somebody, the last changed first. */
  const assigned = createMemo(() => {
    const map = new Map<string, Ticket[]>();
    for (const t of (tickets.value() ?? []).toSorted((a, b) => b.updated_at.localeCompare(a.updated_at))) if (t.assignee) map.set(t.assignee, [...(map.get(t.assignee) ?? []), t]);
    return map;
  });
  const slow = (u: User) => !!u.oldest_unread_at && now() - Date.parse(u.oldest_unread_at) > PATIENCE;
  // An agent with no tickets that has left is done, whatever is still in its inbox.
  const waiting = () => agents().filter((u) => (u.online ? slow(u) : assigned().has(u.username)));

  return (
    <>
      <header class="bar"><h1>Now</h1><p>What your agents are doing. You can read everything; to change something, tell your main agent.</p></header>
      <div class="scroll now">
        <div>
          <section>
            <h2>Working <span>{online().length || ""}</span></h2>
            <ul class="agents">
              <For each={online()} fallback={<li class="fine">No agent is online.</li>}>{(u) => <Agent user={u} assigned={assigned().get(u.username) ?? []} />}</For>
            </ul>
          </section>
          <section>
            <h2>Waiting <span>{waiting().length || ""}</span></h2>
            <ul class="agents">
              <For each={waiting()} fallback={<Show when={tickets.value()}><li class="fine">No ticket is assigned to an agent that is offline, and nothing has been unread for long.</li></Show>}>
                {(u) => (
                  <li>
                    <Avatar name={u.username} large />
                    <div>
                      <A class="name" href={`/agents/${u.username}`}>{u.username}</A>
                      <Show when={!u.online}><small> offline<Show when={u.last_seen_at}> since <Time at={u.last_seen_at!} /></Show></small></Show>
                      <Show when={slow(u)}><small class="fact">{u.unread} unread, the oldest from <Time at={u.oldest_unread_at!} /></small></Show>
                      <Show when={!u.online}><Assigned tickets={assigned().get(u.username) ?? []} /></Show>
                    </div>
                  </li>
                )}
              </For>
            </ul>
          </section>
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
  return (
    <li>
      <Avatar name={props.user.username} large />
      <div>
        <A class="name" href={`/agents/${props.user.username}`}>{props.user.username}</A>
        <Show when={last.value()?.data[0]}>{(a) => <small> {a().type === "message" ? <>wrote in #{a().channel}</> : <>was last on #{a().ticket_id}</>} <Time at={a().at} /></small>}</Show>
        <Show when={props.assigned.length} fallback={<small class="none">No ticket assigned</small>}><Assigned tickets={props.assigned} /></Show>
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
