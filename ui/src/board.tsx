import { A, useNavigate, useParams } from "@solidjs/router";
import { createMemo, For, Show } from "solid-js";
import { all, call, type Board, type Ticket } from "./api";
import { live } from "./live";
import { TagField, useTagFilter } from "./tags";
import { ArchivedNote, Avatar, Failure, Menu } from "./shared";

const Bubble = () => <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M2 3h12v8H7.5L4.5 13.6V11H2Z" /></svg>;
const Check = () => <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M3 8.5 6.5 12 13 4.5" /></svg>;

export function BoardPage() {
  const params = useParams<{ id: string }>();
  const navigate = useNavigate();
  const board = live(() => params.id, (id) => call<Board>("board.view", { board: id }), (c) => (c.type === "board" || c.type === "ticket") && String(c.board_id) === params.id);
  const tickets = live(() => params.id, (id) => all<Ticket>("ticket.list", { board: id }), (c) => c.type === "ticket" && String(c.board_id) === params.id);

  const inColumn = createMemo(() => {
    const map = new Map<number, Ticket[]>((board.value()?.columns ?? []).map((c) => [c.id, []]));
    for (const t of tickets.value() ?? []) map.get(t.column_id)?.push(t);
    for (const list of map.values()) list.sort((a, b) => a.position - b.position);
    return map;
  });

  const filter = useTagFilter();
  const matches = (t: Ticket) => filter.chosen().every((tag) => t.tags.includes(tag));
  const found = () => (tickets.value() ?? []).filter(matches).length;

  return (
    <Show when={!board.error()} fallback={<Failure error={board.error()!} what="board" retry={board.refresh} />}>
      <header class="bar">
        <h1>{board.value()?.name}</h1>
        <p>{board.value()?.description}</p>
        <Menu label="More"><button onClick={() => navigate(`/tickets?board=${params.id}&archived=1`)}>Archived tickets</button></Menu>
      </header>
      <Show when={board.value()?.archived_at}>{(at) => <ArchivedNote what="board" at={at()} />}</Show>
      <Show when={tickets.value()?.some((t) => t.tags.length) || filter.chosen().length}>
        <div class="filter-bar">
          <TagField label="Filter by tag" board={params.id} chosen={filter.chosen()} onChange={filter.choose} />
          <Show when={filter.chosen().length}>
            <span role="status">{found()} of {tickets.value()?.length ?? 0} tickets</span>
            <A href={`/tickets?tags=${encodeURIComponent(filter.chosen().join(","))}`}>Look on all boards</A>
          </Show>
        </div>
      </Show>
      <div class="board">
        <For each={board.value()?.columns}>
          {(column) => {
            const cards = createMemo(() => (inColumn().get(column.id) ?? []).filter(matches));
            return (
              <section class="column" classList={{ bare: !inColumn().get(column.id)?.length, finished: column.finished }} aria-label={column.name}>
                <header>
                  <h2 title={column.description || undefined}>{column.name} <span>{cards().length}</span></h2>
                  <Show when={column.finished}><span class="mark-finished" role="img" aria-label="Tickets here are finished" title="Tickets here are finished"><Check /></span></Show>
                </header>
                <ul>
                  <For each={cards()}>
                    {(ticket) => (
                      <li class="card">
                        <A href={`/t/${ticket.id}`}>{ticket.title}</A>
                        <Show when={ticket.tags.length}>
                          <p class="tags"><For each={ticket.tags}>{(tag) => <button class="tag" aria-pressed={filter.chosen().includes(tag)} title={filter.chosen().includes(tag) ? "Stop filtering by this tag" : "Show only tickets with this tag"} onClick={() => filter.toggle(tag)}>{tag}</button>}</For></p>
                        </Show>
                        <footer>
                          <span class="number">#{ticket.id}</span>
                          <Show when={ticket.comment_count}><span class="count" role="img" aria-label={`${ticket.comment_count} ${ticket.comment_count === 1 ? "comment" : "comments"}`} title={`${ticket.comment_count} ${ticket.comment_count === 1 ? "comment" : "comments"}`}><Bubble />{ticket.comment_count}</span></Show>
                          <Show when={ticket.assignee}>{(name) => <span class="assignee" title={`Assigned to ${name()}`}><Avatar name={name()} /></span>}</Show>
                        </footer>
                      </li>
                    )}
                  </For>
                  <Show when={tickets.value() && !cards().length}><li class="column-empty">{inColumn().get(column.id)?.length ? "None with these tags" : "No tickets"}</li></Show>
                </ul>
              </section>
            );
          }}
        </For>
      </div>
    </Show>
  );
}
