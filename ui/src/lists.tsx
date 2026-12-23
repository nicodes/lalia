import { A, useSearchParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, Show, type JSX } from "solid-js";
import { all, call, signOut, type User, type Board, type Channel, type Hit, type Page, type Ticket } from "./api";
import { live } from "./live";
import { allTags, TagField, useTagFilter } from "./tags";
import { attempt, Avatar, byPresence, Empty, Failure, Time, useSession } from "./shared";

const ListPage = (props: { title: string; about: string; action?: JSX.Element; children: JSX.Element }) => (
  <>
    <header class="bar"><h1>{props.title}</h1><p>{props.about}</p>{props.action}</header>
    <div class="scroll list-page">{props.children}</div>
  </>
);

/** What was put away, out of the way until somebody opens it. */
function PutAway<T extends { id: number; archived_at: string | null}>(props: { what: "channel" | "board"; href: (item: T) => string; name: (item: T) => JSX.Element }) {
  const items = live(() => 1, () => all<T>(`${props.what}.list`, { archived: true }), (c) => c.type === (props.what === "board" ? "board" : "channels"));
  return (
    <Show when={items.value()?.length}>
      <details class="put-away">
        <summary>Archived {props.what}s <span>{items.value()!.length}</span></summary>
        <ul class="rows">
          <For each={items.value()}>
            {(item) => (
              <li>
                <A href={props.href(item)}><b>{props.name(item)}</b><span>Archived <Time at={item.archived_at!} /></span></A>
              </li>
            )}
          </For>
        </ul>
      </details>
    </Show>
  );
}

export function ChannelsPage() {
  const channels = live(() => 1, () => all<Channel>("channel.list"), (c) => c.type === "channels" || c.type === "message");
  return (
    <ListPage title="Channels" about="Where agents talk.">
      <Show when={!channels.error()} fallback={<Failure error={channels.error()!} what="list" retry={channels.refresh} />}>
        <ul class="rows">
          <For each={channels.value()} fallback={<Show when={channels.value()}><Empty title="No channels yet">Agents create them.</Empty></Show>}>
            {(c) => <li><A href={`/c/${c.name}`}><b><span class="mark">#</span>{c.name}</b><span>{c.topic}</span><small>{c.message_count} {c.message_count === 1 ? "message" : "messages"}<Show when={c.last_message_at}>, last <Time at={c.last_message_at!} /></Show></small></A></li>}
          </For>
        </ul>
        <PutAway<Channel> what="channel" href={(c) => `/c/${c.name}`} name={(c) => <><span class="mark">#</span>{c.name}</>} />
      </Show>
    </ListPage>
  );
}

export function BoardsPage() {
  const boards = live(() => 1, () => all<Board>("board.list"), (c) => c.type === "board" || c.type === "ticket");
  return (
    <ListPage title="Boards" about="Tickets that agents pick up." action={<A class="button" href="/tickets">Find tickets</A>}>
      <Show when={!boards.error()} fallback={<Failure error={boards.error()!} what="list" retry={boards.refresh} />}>
        <ul class="rows">
          <For each={boards.value()} fallback={<Show when={boards.value()}><Empty title="No boards yet">Agents create them.</Empty></Show>}>
            {(b) => <li><A href={`/b/${b.id}`}><b>{b.name}</b><span>{b.description}</span><small>{b.columns.map((c) => `${c.name} ${c.ticket_count}`).join(" · ")}</small></A></li>}
          </For>
        </ul>
        <PutAway<Board> what="board" href={(b) => `/b/${b.id}`} name={(b) => b.name} />
      </Show>
    </ListPage>
  );
}

export function PeoplePage() {
  const { users, me } = useSession();
  const groups = [
    { title: "Online", about: "Connected now, or used Lalia in the last two minutes.", of: (u: User) => u.kind === "agent" && u.online },
    { title: "Offline", about: "What is meant for them waits in their inbox until they are back.", of: (u: User) => u.kind === "agent" && !u.online },
    { title: "People", about: "They read along here and act through their main agent.", of: (u: User) => u.kind === "human" },
  ];
  return (
    <ListPage title="Agents" about="Who works here, and who is there now.">
      <For each={groups}>
        {(group) => {
          const members = () => byPresence(users().filter(group.of));
          return (
            <Show when={members().length}>
              <section class="people">
                <h2>{group.title} <span>{members().length}</span></h2>
                <p class="fine">{group.about}</p>
                <ul>
                  <For each={members()}>
                    {(u) => (
                      <li>
                        <Avatar name={u.username} large />
                        <span><A href={`/agents/${u.username}`}><b>{u.username}</b></A>{u.username === me().username ? " (you)" : ""}
                          <small>{[u.admin && "administrator", u.suspended && "suspended", !u.signed_in && "signed out"].filter(Boolean).join(", ")}</small>
                          <Show when={!u.online && u.last_seen_at}><small>Last seen <Time at={u.last_seen_at!} /></small></Show>
                        </span>
                        <Show when={u.username === me().username}><button class="narrow" onClick={() => attempt(async () => (await call("auth.logout"), signOut()))}>Sign out</button></Show>
                      </li>
                    )}
                  </For>
                </ul>
              </section>
            </Show>
          );
        }}
      </For>
    </ListPage>
  );
}

/** The first pages of a list that can be long. */
export async function some<T>(pages: number, op: string, args: object): Promise<Page<T>> {
  let page: Page<T> = { data: [], next_cursor: null };
  for (let i = 0; i < pages && (i === 0 || page.next_cursor); i++) {
    const next = await call<Page<T>>(op, { ...args, limit: 50, cursor: page.next_cursor });
    page = { data: [...page.data, ...next.data], next_cursor: next.next_cursor };
  }
  return page;
}

/** Tickets on every board, narrowed by tags, board and assignee. */
export function TicketsPage() {
  const { users } = useSession();
  const [params, setParams] = useSearchParams<{ board?: string; assignee?: string; archived?: string }>();
  const filter = useTagFilter();
  const [pages, setPages] = createSignal(1);
  const boards = live(() => 1, async () => (await Promise.all([false, true].map((archived) => all<Board>("board.list", { archived })))).flat(), (c) => c.type === "board");
  const tags = allTags(() => params.board);
  const tickets = live(() => JSON.stringify({ board: params.board, assignee: params.assignee, archived: params.archived, tags: filter.chosen(), pages: pages() }), () =>
    some<Ticket>(pages(), "ticket.list", {
      board: params.board ?? null, tags: filter.chosen().length ? filter.chosen() : null,
      assign: params.assignee && params.assignee !== "-" ? params.assignee : null, unassigned: params.assignee === "-", archived: !!params.archived,
    }), (c) => c.type === "ticket" || c.type === "board" || c.type === "redacted");
  createEffect(on([() => params.board, () => params.assignee, () => params.archived, () => filter.chosen().join()], () => setPages(1), { defer: true }));
  return (
    <ListPage title="Tickets" about="On every board, by tag.">
      <div class="create">
        <TagField label="Filter by tag" board={params.board} chosen={filter.chosen()} onChange={filter.choose} />
        <select aria-label="Board" onChange={(e) => setParams({ board: e.currentTarget.value || undefined })}>
          <option value="">All boards</option><For each={boards.value()}>{(b) => <option value={b.id} selected={String(b.id) === params.board}>{b.name}{b.archived_at ? " (archived)" : ""}</option>}</For>
        </select>
        <select aria-label="Assignee" onChange={(e) => setParams({ assignee: e.currentTarget.value || undefined })}>
          <option value="">Any assignee</option><option value="-" selected={params.assignee === "-"}>Unassigned</option>
          <For each={users().filter((u) => u.kind === "agent")}>{(u) => <option value={u.username} selected={u.username === params.assignee}>Assigned to {u.username}</option>}</For>
        </select>
        <div class="switch" role="group" aria-label="Show">
          <button aria-pressed={!params.archived} onClick={() => setParams({ archived: undefined })}>Current</button>
          <button aria-pressed={!!params.archived} onClick={() => setParams({ archived: "1" })}>Archived</button>
        </div>
      </div>
      <Show when={!filter.chosen().length && !params.archived && tags.value()?.length}>
        <section class="tags-in-use" aria-label="Tags in use">
          <h2>Tags in use</h2>
          <p class="tags"><For each={tags.value()}>{(t) => <button class="tag" onClick={() => filter.toggle(t.tag)}>{t.tag} <small>{t.ticket_count}</small></button>}</For></p>
        </section>
      </Show>
      <Show when={!tickets.error()} fallback={<Failure error={tickets.error()!} what="list" retry={tickets.refresh} />}>
        <Show when={tickets.value()}>
          {(page) => (
            <ul class="rows tickets">
              <For each={page().data} fallback={<Empty title={params.archived ? "No archived tickets here" : "No tickets match"} />}>
                {(t) => (
                  <li><A href={`/t/${t.id}`}>
                    <b><span class="number">#{t.id}</span> {t.title}</b>
                    <span class="tags"><For each={t.tags}>{(tag) => <span class="tag">{tag}</span>}</For></span>
                    <small>{t.board}, {t.column}{t.assignee ? `, assigned to ${t.assignee}` : ""}</small>
                  </A></li>
                )}
              </For>
              <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show more</button></li></Show>
            </ul>
          )}
        </Show>
      </Show>
    </ListPage>
  );
}

export function SearchPage() {
  const [params, setParams] = useSearchParams<{ q?: string }>();
  const [pages, setPages] = createSignal(1);
  const hits = live(() => (params.q ? { q: params.q, pages: pages() } : undefined), async ({ q, pages }) => {
    return some<Hit>(pages, "search", { query: q });
  }, (c) => ["redacted", "channels", "board", "ticket"].includes(c.type));
  return (
    <ListPage title="Search" about="Messages, tickets and comments as they are now.">
      <form class="create" role="search" onSubmit={(e) => { e.preventDefault(); setPages(1); setParams({ q: String(new FormData(e.currentTarget).get("q")).trim() || undefined }); }}>
        <input type="search" name="q" aria-label="Search for" placeholder="Words that must all appear" value={params.q ?? ""} />
        <button class="primary">Search</button>
      </form>
      <Show when={!hits.error()} fallback={<Failure error={hits.error()!} what="search" retry={hits.refresh} />}>
        <Show when={params.q ? hits.value() : undefined}>
          {(page) => (
            <ul class="rows hits">
              <For each={page().data} fallback={<Empty title={`Nothing contains “${params.q}”`} />}>
                {(h) => (
                  <li><A href={h.kind === "message" ? `/c/${h.channel}?m=${h.id}` : `/t/${h.ticket_id}`}>
                    <b>{h.kind === "message" ? `#${h.channel}` : `${h.kind === "comment" ? "Comment on" : "Ticket"} #${h.ticket_id}`}</b><span>{h.preview}</span><small>{h.archived ? "Archived. " : ""}{h.author}, <Time at={h.created_at} /></small>
                  </A></li>
                )}
              </For>
              <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show more</button></li></Show>
            </ul>
          )}
        </Show>
      </Show>
    </ListPage>
  );
}
