import { A, useNavigate, useParams, useSearchParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js";
import { all, call, type Board, type Ticket, type TicketStatusFilter } from "./api";
import { live } from "./live";
import { TagField, useTagFilter } from "./tags";
import { Crews } from "./crew";
import { ArchivedNote, Dialog, Failure, Menu, useSession } from "./shared";
import { shorts } from "./address";
import { createPostDraft } from "./text-composer";

const linked = (prs: string[]) => `${prs.length === 1 ? "Pull request" : "Pull requests"} ${shorts(prs).join(", ")}`;
const Bubble = () => <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M2 3h12v8H7.5L4.5 13.6V11H2Z" /></svg>;
const said = (comments: number) => `${comments} ${comments === 1 ? "comment" : "comments"}`;

export function useShowClosed() {
  const [query, setQuery] = useSearchParams<{ closed?: string }>();
  const showClosed = () => query.closed === "1";
  const status = (): TicketStatusFilter => showClosed() ? "all" : "open";
  const setShowClosed = (checked: boolean) => setQuery({ closed: checked ? "1" : undefined });
  return { showClosed, setShowClosed, status };
}

export function ShowClosed(props: { checked: boolean; onChange: (checked: boolean) => void }) {
  return <label class="check-filter"><input type="checkbox" checked={props.checked} onChange={(e) => props.onChange(e.currentTarget.checked)} />Show closed</label>;
}

export function TicketCard(props: { ticket: Ticket; boardName?: string; tags?: ReturnType<typeof useTagFilter> }) {
  const ticket = () => props.ticket;
  return (
    <li class="card" onFocusIn={(event) => {
      // The browser can leave part of a card outside the board when the link takes focus.
      if (event.target.matches(":focus-visible")) {
        event.currentTarget.scrollIntoView({ block: "nearest", inline: "nearest" });
      }
    }}>
      <A href={`/t/${ticket().id}`}>
        <Show when={props.boardName}><span class="card-board">{props.boardName}</span></Show>
        <span class={`number ${ticket().status}`}>#{ticket().id}<span class="hidden">{ticket().status === "closed" ? " Closed" : " Open"}</span></span> {ticket().title}
      </A>
      <Show when={ticket().tags.length}>
        <p class="tags"><For each={ticket().tags}>{(tag) => (
          <Show when={props.tags} fallback={<span class="tag">{tag}</span>}>{(filter) => {
            const chosen = () => filter().chosen().includes(tag);
            return <button class="tag" aria-pressed={chosen()} title={chosen() ? "Stop filtering by this tag" : "Show only tickets with this tag"} onClick={() => filter().toggle(tag)}>{tag}</button>;
          }}</Show>
        )}</For></p>
      </Show>
      <Crews ticket={ticket()} />
      <Show when={ticket().comment_count || ticket().prs.length}>
        <p class="counts">
          <Show when={ticket().prs.length}><span role="img" aria-label={linked(ticket().prs)} title={linked(ticket().prs)}>{ticket().prs.length} {ticket().prs.length === 1 ? "PR" : "PRs"}</span></Show>
          <Show when={ticket().comment_count}><span role="img" aria-label={said(ticket().comment_count)} title={said(ticket().comment_count)}><Bubble />{ticket().comment_count}</span></Show>
        </p>
      </Show>
    </li>
  );
}

export function BoardPage() {
  const params = useParams<{ id: string }>();
  const { showClosed, setShowClosed, status } = useShowClosed();
  const navigate = useNavigate();
  const { me } = useSession();
  const board = live(() => params.id, (id) => call<Board>("board.view", { board: id }), (c) => c.type === "board" && String(c.board_id) === params.id);
  const tickets = live(() => ({ board: params.id, status: status() }), (args) => all<Ticket>("ticket.list", args), (c) => (c.type === "board" || c.type === "ticket") && String(c.board_id) === params.id);
  const columns = createMemo(() => board.value()?.columns.filter((column) => !column.finished) ?? []);
  const [creating, setCreating] = createSignal(false);
  const writable = () => me().kind === "human" && !board.value()?.archived_at ? board.value()?.id : undefined;
  createEffect(on(writable, () => setCreating(false), { defer: true }));

  const inColumn = createMemo(() => {
    const map = new Map<number, Ticket[]>(columns().map((c) => [c.id, []]));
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
        <Show when={writable()}><button class="primary" type="button" aria-haspopup="dialog" onClick={() => setCreating(true)}>New ticket</button></Show>
        <A class="bar-link" href={`/b/${params.id}/analytics`}>Analytics</A>
        <Menu label="More"><button onClick={() => navigate(`/tickets?board=${params.id}&archived=1`)}>Archived tickets</button></Menu>
      </header>
      <Show when={creating() && writable()} keyed>{(boardId) => (
        <NewTicket board={boardId} onClose={() => setCreating(false)} onCreated={(id) => {
          setCreating(false);
          navigate(`/t/${id}`);
        }} />
      )}</Show>
      <Show when={board.value()?.archived_at}>{(at) => <ArchivedNote what="board" at={at()} />}</Show>
      <div class="filter-bar">
        <ShowClosed checked={showClosed()} onChange={setShowClosed} />
        <Show when={tickets.value()?.some((t) => t.tags.length) || filter.chosen().length}>
          <TagField label="Filter by tag" board={params.id} status={status()} chosen={filter.chosen()} onChange={filter.choose} />
          <Show when={filter.chosen().length}>
            <Show when={tickets.value()}><span role="status">{found()} of {tickets.value()!.length} tickets</span></Show>
            <A href={`/tickets?tags=${encodeURIComponent(filter.chosen().join(","))}${showClosed() ? "&status=all" : ""}`}>Look on all boards</A>
          </Show>
        </Show>
      </div>
      <Show when={tickets.error()}>{(error) => <Failure error={error()} what="tickets" retry={tickets.refresh} />}</Show>
      <div class="board">
        <For each={columns()}>
          {(column) => {
            const cards = createMemo(() => (inColumn().get(column.id) ?? []).filter(matches));
            return (
              <section class="column" classList={{ bare: !inColumn().get(column.id)?.length }} aria-label={column.name}>
                <header>
                  <h2 title={column.description || undefined}>{column.name} <span>{cards().length}</span></h2>
                </header>
                <ul>
                  <For each={cards()}>{(ticket) => <TicketCard ticket={ticket} tags={filter} />}</For>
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

function ticketFields(text: string) {
  try {
    const fields = JSON.parse(text || "null") as { title?: unknown; description?: unknown } | null;
    if (typeof fields?.title === "string" && typeof fields?.description === "string") {
      return { title: fields.title, description: fields.description };
    }
  } catch { /* No saved draft. */ }
  return { title: "", description: "" };
}

function NewTicket(props: { board: number; onClose: () => void; onCreated: (id: number) => void }) {
  const { me } = useSession();
  const draft = createPostDraft(`${me().username}:new-ticket:${props.board}`, {
    valid: (text) => !!ticketFields(text).title.trim(),
    lost: "Lalia did not confirm the new ticket. Your draft is still here to try again.",
    send: (text, idempotency_key) => {
      const { title, description } = ticketFields(text);
      return call<{ id: number }>("ticket.create", {
        board: String(props.board), title: title.trim(), description: description.trim() ? description : undefined, idempotency_key,
      });
    },
    onSent: (sent) => props.onCreated(sent.id),
  });
  const fields = createMemo(() => ticketFields(draft.text()));
  const edit = (change: Partial<ReturnType<typeof ticketFields>>) => {
    const next = { ...fields(), ...change };
    draft.edit(next.title || next.description ? JSON.stringify(next) : "");
  };

  return (
    <Dialog title="New ticket" onClose={props.onClose}>
      <form class="text-composer" onSubmit={(e) => { e.preventDefault(); void draft.send(); }}>
        <label>Title<input autofocus required value={fields().title} readOnly={draft.busy()} onInput={(e) => edit({ title: e.currentTarget.value })} /></label>
        <label>Description (optional)<textarea rows={4} value={fields().description} readOnly={draft.busy()} onInput={(e) => edit({ description: e.currentTarget.value })} /></label>
        <Show when={draft.problem()}>{(error) => <p class="problem" role="alert">{error()}</p>}</Show>
        <div class="text-composer-actions">
          <button type="button" onClick={props.onClose}>Cancel</button>
          <button class="primary" disabled={!draft.ready()}>{draft.busy() ? "Creating" : "Create ticket"}</button>
        </div>
      </form>
    </Dialog>
  );
}
