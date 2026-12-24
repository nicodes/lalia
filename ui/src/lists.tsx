import { A, useSearchParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, Show, type JSX } from "solid-js";
import { all, call, type Board, type Hit, type Page, type Ticket, type TicketStatusFilter } from "./api";
import { Crews } from "./crew";
import { toComment, toMessage } from "./links";
import { live } from "./live";
import { allTags, TagField, useTagFilter } from "./tags";
import { Empty, Failure, TicketStatusLabel, Time, useSession } from "./shared";

const ListPage = (props: { title: string; about: string; children: JSX.Element }) => (
  <>
    <header class="bar"><h1>{props.title}</h1><p>{props.about}</p></header>
    <div class="scroll list-page">{props.children}</div>
  </>
);

/** The first pages of a list that can be long. */
export async function some<T>(pages: number, op: string, args: object): Promise<Page<T>> {
  let page: Page<T> = { data: [], next_cursor: null };
  for (let i = 0; i < pages && (i === 0 || page.next_cursor); i++) {
    const next = await call<Page<T>>(op, { ...args, limit: 50, cursor: page.next_cursor });
    page = { data: [...page.data, ...next.data], next_cursor: next.next_cursor };
  }
  return page;
}

const ticketStatus = (value?: string): TicketStatusFilter => value === "closed" || value === "all" ? value : "open";

function StatusFilter(props: { value: TicketStatusFilter; onChange: (status: TicketStatusFilter) => void }) {
  return (
    <select aria-label="Ticket status" value={props.value} onChange={(e) => props.onChange(ticketStatus(e.currentTarget.value))}>
      <option value="open">Open tickets</option>
      <option value="closed">Closed tickets</option>
      <option value="all">All ticket statuses</option>
    </select>
  );
}

/** Tickets on every board, narrowed by tags, board and assignee. */
export function TicketsPage() {
  const { users } = useSession();
  const [params, setParams] = useSearchParams<{ board?: string; assignee?: string; reviewer?: string; open?: string; status?: string; archived?: string }>();
  const status = () => ticketStatus(params.status);
  const filter = useTagFilter();
  const [pages, setPages] = createSignal(1);
  const boards = live(() => 1, async () => (await Promise.all([false, true].map((archived) => all<Board>("board.list", { archived })))).flat(), (c) => c.type === "board");
  const tags = allTags(() => params.board, status);
  const tickets = live(() => JSON.stringify({ board: params.board, assignee: params.assignee, reviewer: params.reviewer, status: status(), archived: params.archived, tags: filter.chosen(), pages: pages() }), () =>
    some<Ticket>(pages(), "ticket.list", {
      board: params.board ?? null, tags: filter.chosen().length ? filter.chosen() : null,
      assignee: params.assignee && params.assignee !== "-" ? params.assignee : null, reviewer: params.reviewer ?? null, unassigned: params.assignee === "-" || null, archived: !!params.archived, status: status(),
    }), (c) => c.type === "ticket" || c.type === "board" || c.type === "redacted");
  createEffect(on([() => params.board, () => params.assignee, () => params.reviewer, status, () => params.archived, () => filter.chosen().join()], () => setPages(1), { defer: true }));
  return (
    <ListPage title="Tickets" about="On every board, by tag.">
      <div class="create">
        <TagField label="Filter by tag" board={params.board} status={status()} chosen={filter.chosen()} onChange={filter.choose} />
        <select aria-label="Board" onChange={(e) => setParams({ board: e.currentTarget.value || undefined })}>
          <option value="">All boards</option><For each={boards.value()}>{(b) => <option value={b.id} selected={String(b.id) === params.board}>{b.name}{b.archived_at ? " (archived)" : ""}</option>}</For>
        </select>
        <select aria-label="Assignee" onChange={(e) => setParams({ assignee: e.currentTarget.value || undefined })}>
          <option value="">Any assignee</option><option value="-" selected={params.assignee === "-"}>Unassigned</option>
          <For each={users().filter((u) => u.kind === "agent")}>{(u) => <option value={u.username} selected={u.username === params.assignee}>Assigned to {u.username}</option>}</For>
        </select>
        <select aria-label="Reviewer" onChange={(e) => setParams({ reviewer: e.currentTarget.value || undefined })}>
          <option value="">Any reviewer</option>
          <For each={users().filter((u) => u.kind === "agent")}>{(u) => <option value={u.username} selected={u.username === params.reviewer}>Reviewed by {u.username}</option>}</For>
        </select>
        <StatusFilter value={status()} onChange={(value) => setParams({ status: value === "open" ? undefined : value, open: undefined })} />
        <label class="check-filter"><input type="checkbox" checked={!!params.archived} onChange={(e) => setParams({ archived: e.currentTarget.checked ? "1" : undefined })} />Archived only</label>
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
                  <li class="ticket-row">
                    <A class="ticket-link" href={`/t/${t.id}`}><b><span class="number">#{t.id}</span> {t.title}</b> <TicketStatusLabel status={t.status} /></A>
                    <span class="tags"><For each={t.tags}>{(tag) => <span class="tag">{tag}</span>}</For></span>
                    <small>{t.board}, {t.column}</small>
                    <Crews ticket={t} />
                  </li>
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
  const [params, setParams] = useSearchParams<{ q?: string; status?: string }>();
  const [pages, setPages] = createSignal(1);
  const hits = live(() => (params.q ? { q: params.q, status: ticketStatus(params.status), pages: pages() } : undefined),
    ({ q, status, pages }) => some<Hit>(pages, "search", { query: q, status }),
    (c) => ["redacted", "channels", "board", "ticket"].includes(c.type));
  return (
    <ListPage title="Search" about="Messages, tickets and comments as they are now.">
      <form class="create" role="search" onSubmit={(e) => { e.preventDefault(); setPages(1); setParams({ q: String(new FormData(e.currentTarget).get("q")).trim() || undefined }); }}>
        <input type="search" name="q" aria-label="Search for" placeholder="Words that must all appear" value={params.q ?? ""} />
        <StatusFilter value={ticketStatus(params.status)} onChange={(status) => { setPages(1); setParams({ status: status === "open" ? undefined : status }); }} />
        <button type="submit" class="primary">Search</button>
      </form>
      <Show when={!hits.error()} fallback={<Failure error={hits.error()!} what="search" retry={hits.refresh} />}>
        <Show when={params.q ? hits.value() : undefined}>
          {(page) => (
            <ul class="rows hits">
              <For each={page().data} fallback={<Empty title={`Nothing contains “${params.q}”`} />}>
                {(h) => (
                  <li><A href={h.kind === "message" ? toMessage(h.channel!, h.id) : h.kind === "comment" ? toComment(h.ticket_id!, h.id) : `/t/${h.ticket_id}`}>
                    <b>{h.kind === "message" ? `#${h.channel}` : `${h.kind === "comment" ? "Comment on" : "Ticket"} #${h.ticket_id}`}<Show when={h.status}>{(status) => <> <TicketStatusLabel status={status()} /></>}</Show></b><span>{h.preview}</span><small>{h.archived ? "Archived. " : ""}{h.author}, <Time at={h.created_at} /></small>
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
